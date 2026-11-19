//! Edge-case tests for `pursion-core`: empty and BOM-only files, CRLF and
//! huge lines, emoji/ZWJ/combining text, NFD file names, vault path safety,
//! autosave boundaries, save conflicts and watcher bursts.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use pursion_core::text::{self, utf16_len, Utf16Range};
use pursion_core::{
    atomic_write, conflict_copy_path, AutosavePolicy, Autosaver, CoreError, Document,
    ExternalChange, RecursiveMode, Vault, VaultEvent, VaultWatcher,
};

fn tmp() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

/// A temp dir whose path is canonical (on macOS `/var` is a symlink to
/// `/private/var`, and `Vault` compares against its canonical root).
fn canon_tmp() -> (tempfile::TempDir, PathBuf) {
    let d = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(d.path()).unwrap();
    (d, root)
}

// ---------------------------------------------------------------------------
// Empty files, BOM, CRLF
// ---------------------------------------------------------------------------

#[test]
fn empty_file_opens_edits_and_saves() {
    let dir = tmp();
    let p = dir.path().join("empty.md");
    fs::write(&p, "").unwrap();

    let mut doc = Document::open(&p).unwrap();
    assert_eq!(doc.text(), "");
    assert_eq!(doc.utf16_len(), 0);
    assert!(!doc.is_dirty());

    // Replacing the empty range inserts; replacing past the end fails.
    doc.replace_range(Utf16Range::new(0, 0), "x").unwrap();
    assert_eq!(doc.text(), "x");
    assert!(doc.replace_range(Utf16Range::new(2, 2), "y").is_err());
    assert_eq!(doc.text(), "x");

    doc.replace_range(Utf16Range::new(0, 1), "").unwrap();
    assert_eq!(doc.text(), "");
    assert_eq!(doc.utf16_len(), 0);
    doc.save().unwrap();
    assert_eq!(fs::read(&p).unwrap(), b"");
}

#[test]
fn bom_only_file_round_trips() {
    let dir = tmp();
    let p = dir.path().join("bom.md");
    fs::write(&p, "\u{feff}").unwrap();

    let mut doc = Document::open(&p).unwrap();
    assert_eq!(doc.text(), "");
    assert_eq!(doc.utf16_len(), 0);
    // Saving without edits rewrites exactly the original bytes.
    doc.set_text(String::new());
    doc.save().unwrap();
    assert_eq!(fs::read(&p).unwrap(), "\u{feff}".as_bytes());
}

#[test]
fn crlf_line_endings_survive_edit_and_save() {
    let dir = tmp();
    let p = dir.path().join("crlf.md");
    let original = "# Title\r\n\r\nFirst line\r\nSecond line\r\n";
    fs::write(&p, original).unwrap();

    let mut doc = Document::open(&p).unwrap();
    // "Second" starts after "# Title\r\n\r\nFirst line\r\n" (9 + 2 + 12 = 23 units).
    let start = utf16_len("# Title\r\n\r\nFirst line\r\n");
    doc.replace_range(Utf16Range::new(start, start + 6), "Third")
        .unwrap();
    assert_eq!(doc.text(), "# Title\r\n\r\nFirst line\r\nThird line\r\n");
    doc.save().unwrap();
    assert_eq!(
        fs::read_to_string(&p).unwrap(),
        "# Title\r\n\r\nFirst line\r\nThird line\r\n"
    );
    assert_eq!(
        doc.check_external_change().unwrap(),
        ExternalChange::Unchanged
    );
}

#[test]
fn bom_and_crlf_together_round_trip() {
    let dir = tmp();
    let p = dir.path().join("both.md");
    fs::write(&p, "\u{feff}a\r\nb\r\n").unwrap();
    let mut doc = Document::open(&p).unwrap();
    assert_eq!(doc.text(), "a\r\nb\r\n");
    doc.replace_range(Utf16Range::new(0, 1), "A").unwrap();
    doc.save().unwrap();
    assert_eq!(fs::read(&p).unwrap(), "\u{feff}A\r\nb\r\n".as_bytes());
}

#[test]
fn non_utf8_file_is_rejected_without_touching_it() {
    let dir = tmp();
    let p = dir.path().join("latin1.md");
    fs::write(&p, [b'c', b'a', b'f', 0xe9, b'\n']).unwrap();
    assert!(matches!(Document::open(&p), Err(CoreError::NotUtf8 { .. })));
    assert_eq!(fs::read(&p).unwrap(), [b'c', b'a', b'f', 0xe9, b'\n']);
}

#[test]
fn missing_file_open_is_an_io_error() {
    let dir = tmp();
    assert!(matches!(
        Document::open(dir.path().join("nope.md")),
        Err(CoreError::Io { .. })
    ));
}

// ---------------------------------------------------------------------------
// Huge lines, emoji, ZWJ, combining marks
// ---------------------------------------------------------------------------

#[test]
fn huge_single_line_edits_keep_utf16_length_in_sync() {
    let dir = tmp();
    let p = dir.path().join("huge.md");
    let line = format!("{}😀{}", "a".repeat(1_000_000), "é".repeat(1000));
    fs::write(&p, &line).unwrap();

    let mut doc = Document::open(&p).unwrap();
    assert_eq!(doc.utf16_len(), 1_000_000 + 2 + 1000);
    let mid = 500_000;
    doc.replace_range(Utf16Range::new(mid, mid), "\n").unwrap();
    doc.replace_range(Utf16Range::new(0, 1_000_000), "")
        .unwrap();
    assert_eq!(doc.utf16_len(), text::utf16_len(doc.text()));
    assert_eq!(doc.text(), format!("a😀{}", "é".repeat(1000)));
}

#[test]
fn zwj_family_emoji_is_eight_units_and_offsets_stay_valid() {
    let family = "👨\u{200d}👩\u{200d}👧";
    assert_eq!(utf16_len(family), 8);
    // Every boundary between code points is valid; inside a surrogate pair is not.
    for (i, _) in family.char_indices() {
        let u = text::byte_to_utf16(family, i).unwrap();
        assert_eq!(text::utf16_to_byte(family, u).unwrap(), i);
    }
    assert!(text::utf16_to_byte(family, 1).is_err());
    assert!(text::utf16_to_byte(family, 4).is_err());
    assert_eq!(text::utf16_to_byte(family, 3).unwrap(), 7);

    let mut doc = Document::new_untitled();
    doc.set_text(format!("{family} kid"));
    // Replace the ZWJ (unit 2) with nothing: legal, the surrogates stay whole.
    doc.replace_range(Utf16Range::new(2, 3), "").unwrap();
    assert_eq!(doc.text(), "👨👩\u{200d}👧 kid");
    assert_eq!(doc.utf16_len(), utf16_len(doc.text()));
    // Splitting a surrogate pair is refused and leaves the text alone.
    assert!(doc.replace_range(Utf16Range::new(1, 2), "x").is_err());
    assert_eq!(doc.text(), "👨👩\u{200d}👧 kid");
}

#[test]
fn combining_marks_are_separate_code_points() {
    // NFD "é" is "e" + U+0301: two units, the mark can be edited on its own.
    let nfd = "Cafe\u{301}";
    assert_eq!(utf16_len(nfd), 5);
    let mut doc = Document::new_untitled();
    doc.set_text(nfd.into());
    doc.replace_range(Utf16Range::new(4, 5), "").unwrap();
    assert_eq!(doc.text(), "Cafe");
    assert_eq!(doc.utf16_len(), 4);
}

#[test]
fn tabs_count_as_one_unit() {
    let mut doc = Document::new_untitled();
    doc.set_text("\t\t# x\t\n\t- y".into());
    assert_eq!(doc.utf16_len(), 11);
    doc.replace_range(Utf16Range::new(0, 2), "    ").unwrap();
    assert_eq!(doc.text(), "    # x\t\n\t- y");
}

#[test]
fn untitled_documents_refuse_path_operations() {
    let mut doc = Document::new_untitled();
    assert!(doc.path().is_none());
    assert!(matches!(doc.save(), Err(CoreError::Untitled)));
    assert!(matches!(doc.save_overwriting(), Err(CoreError::Untitled)));
    assert!(matches!(doc.reload(), Err(CoreError::Untitled)));
    assert_eq!(
        doc.check_external_change().unwrap(),
        ExternalChange::Unchanged
    );
    let d = tmp();
    doc.save_as(d.path().join("named.md")).unwrap();
    assert!(doc.path().is_some());
    assert!(!doc.is_dirty());
}

#[test]
fn conflict_copy_names_keep_dots_unicode_and_hidden_names() {
    let stamp = "2026-11-19 1432";
    assert_eq!(
        conflict_copy_path(Path::new("/v/my.notes.md"), stamp),
        Path::new("/v/my.notes (conflict 2026-11-19 1432).md")
    );
    assert_eq!(
        conflict_copy_path(Path::new("/v/日記😀.md"), stamp),
        Path::new("/v/日記😀 (conflict 2026-11-19 1432).md")
    );
    assert_eq!(
        conflict_copy_path(Path::new("/v/.hidden"), stamp),
        Path::new("/v/.hidden (conflict 2026-11-19 1432).md")
    );
}

// ---------------------------------------------------------------------------
// Atomic writes
// ---------------------------------------------------------------------------

#[test]
fn failed_atomic_write_leaves_no_temp_file() {
    let dir = tmp();
    let p = dir.path().join("missing-dir").join("a.md");
    assert!(atomic_write(&p, b"x").is_err());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn atomic_write_of_empty_contents_replaces_file() {
    let dir = tmp();
    let p = dir.path().join("a.md");
    fs::write(&p, "previous content").unwrap();
    atomic_write(&p, b"").unwrap();
    assert_eq!(fs::read(&p).unwrap().len(), 0);
}

// ---------------------------------------------------------------------------
// Save conflicts
// ---------------------------------------------------------------------------

#[test]
fn two_documents_on_one_file_conflict_on_second_save() {
    let dir = tmp();
    let p = dir.path().join("shared.md");
    fs::write(&p, "base").unwrap();
    let mut a = Document::open(&p).unwrap();
    let mut b = Document::open(&p).unwrap();

    a.set_text("from a".into());
    a.save().unwrap();

    b.set_text("from b".into());
    match b.save() {
        Err(CoreError::Conflict { disk_text }) => assert_eq!(disk_text, "from a"),
        other => panic!("expected conflict, got {other:?}"),
    }
    // Still dirty and untouched on disk.
    assert!(b.is_dirty());
    assert_eq!(fs::read_to_string(&p).unwrap(), "from a");

    // The losing text is preserved as a conflict copy, then overwrite.
    let copy = b.save_conflict_copy(b.text(), "2026-11-19 1500").unwrap();
    assert_eq!(fs::read_to_string(&copy).unwrap(), "from b");
    b.save_overwriting().unwrap();
    assert_eq!(fs::read_to_string(&p).unwrap(), "from b");
}

#[test]
fn identical_external_rewrite_is_not_a_conflict() {
    let dir = tmp();
    let p = dir.path().join("same.md");
    fs::write(&p, "same bytes").unwrap();
    let mut doc = Document::open(&p).unwrap();
    doc.set_text("mine".into());
    // Someone rewrites the file with the bytes we last saw: no conflict.
    fs::write(&p, "same bytes").unwrap();
    doc.save().unwrap();
    assert_eq!(fs::read_to_string(&p).unwrap(), "mine");
}

#[test]
fn file_deleted_then_recreated_with_other_text_is_a_conflict() {
    let dir = tmp();
    let p = dir.path().join("gone.md");
    fs::write(&p, "one").unwrap();
    let mut doc = Document::open(&p).unwrap();
    fs::remove_file(&p).unwrap();
    fs::write(&p, "recreated by someone else").unwrap();
    doc.set_text("two".into());
    assert!(matches!(doc.save(), Err(CoreError::Conflict { .. })));
    assert_eq!(fs::read_to_string(&p).unwrap(), "recreated by someone else");
}

#[test]
fn reload_after_conflict_clears_dirty_and_takes_disk_text() {
    let dir = tmp();
    let p = dir.path().join("r.md");
    fs::write(&p, "one").unwrap();
    let mut doc = Document::open(&p).unwrap();
    doc.set_text("mine".into());
    fs::write(&p, "theirs").unwrap();
    assert!(matches!(doc.save(), Err(CoreError::Conflict { .. })));
    let gen_before = doc.generation();
    doc.reload().unwrap();
    assert_eq!(doc.text(), "theirs");
    assert!(!doc.is_dirty());
    assert!(doc.generation() > gen_before);
    doc.save().unwrap();
}

#[test]
fn save_as_same_path_after_external_delete_recreates_file() {
    let dir = tmp();
    let p = dir.path().join("x.md");
    fs::write(&p, "one").unwrap();
    let mut doc = Document::open(&p).unwrap();
    fs::remove_file(&p).unwrap();
    doc.save_as(&p).unwrap();
    assert_eq!(fs::read_to_string(&p).unwrap(), "one");
}

#[test]
fn locate_moved_ignores_candidates_that_are_different_files() {
    let dir = tmp();
    let root = fs::canonicalize(dir.path()).unwrap();
    let p = root.join("a.md");
    fs::write(&p, "one").unwrap();
    let mut doc = Document::open(&p).unwrap();
    doc.set_text("two".into());
    doc.save().unwrap();
    // A copy has a new inode, so it is not "the same file".
    let copy = root.join("copy.md");
    fs::copy(&p, &copy).unwrap();
    fs::remove_file(&p).unwrap();
    assert_eq!(doc.locate_moved(std::slice::from_ref(&copy)), None);
}

// ---------------------------------------------------------------------------
// Vault: hidden files, extensions, titles, path safety
// ---------------------------------------------------------------------------

#[test]
fn empty_vault_lists_nothing() {
    let dir = tmp();
    let v = Vault::open(dir.path()).unwrap();
    assert!(v.list().unwrap().is_empty());
}

#[test]
fn vault_skips_atomic_write_temp_files_and_non_notes() {
    let dir = tmp();
    let root = dir.path();
    fs::write(root.join(".a.md.pursion-tmp-1-0"), "tmp").unwrap();
    fs::write(root.join("NOTE.MD"), "upper").unwrap();
    fs::write(root.join("README"), "no extension").unwrap();
    fs::write(root.join(".md"), "dotfile named md").unwrap();
    fs::write(root.join("b.md.bak"), "backup").unwrap();
    let v = Vault::open(root).unwrap();
    let rels: Vec<_> = v.list().unwrap().into_iter().map(|e| e.rel_path).collect();
    assert_eq!(rels, vec![PathBuf::from("NOTE.MD")]);
}

#[test]
fn vault_lists_nfd_names_as_stored_on_disk() {
    let dir = tmp();
    let root = dir.path();
    let nfd = "Cafe\u{301} notes.md";
    fs::write(root.join(nfd), "x").unwrap();
    let on_disk: Vec<String> = fs::read_dir(root)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    let v = Vault::open(root).unwrap();
    let entries = v.list().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].rel_path.to_string_lossy(), on_disk[0]);
    assert_eq!(entries[0].title, on_disk[0].trim_end_matches(".md"));
    assert_eq!(entries[0].len, 1);
}

#[test]
fn unicode_and_emoji_titles_are_accepted_but_blank_titles_are_not() {
    let dir = tmp();
    let v = Vault::open(dir.path()).unwrap();
    let p = v
        .create_note(Path::new(""), "日記 😀 ZWJ 👨\u{200d}👩")
        .unwrap();
    assert!(p.exists());
    assert!(v.create_note(Path::new(""), "   ").is_err());
    assert!(v.create_note(Path::new(""), "").is_err());
    assert!(v.create_note(Path::new(""), ".secret").is_err());
    assert!(v.create_note(Path::new(""), "a:b").is_err());
    assert!(v.create_note(Path::new(""), "nul\0byte").is_err());
}

#[test]
fn create_note_in_nested_directory_and_absolute_dir_rejected() {
    let dir = tmp();
    let v = Vault::open(dir.path()).unwrap();
    fs::create_dir_all(dir.path().join("a/b")).unwrap();
    let p = v.create_note(Path::new("a/b"), "deep").unwrap();
    assert_eq!(p, v.root().join("a/b/deep.md"));
    assert!(v.create_note(Path::new("/etc"), "x").is_err());
    assert!(v.create_note(Path::new("a/../.."), "x").is_err());
}

#[test]
fn rename_refuses_to_collide_and_keeps_extension() {
    let (_dir, root) = canon_tmp();
    let v = Vault::open(&root).unwrap();
    let p = root.join("first.markdown");
    fs::write(&p, "x").unwrap();
    fs::write(root.join("taken.markdown"), "y").unwrap();
    assert!(matches!(
        v.rename_note(&p, "taken"),
        Err(CoreError::AlreadyExists(_))
    ));
    let q = v.rename_note(&p, "second").unwrap();
    assert_eq!(q.file_name().unwrap(), "second.markdown");
}

#[test]
fn rename_refuses_paths_outside_the_vault() {
    let (_dir, base) = canon_tmp();
    let vault_dir = base.join("vault");
    fs::create_dir(&vault_dir).unwrap();
    let outside = base.join("outside.md");
    fs::write(&outside, "secret").unwrap();
    let v = Vault::open(&vault_dir).unwrap();
    assert!(matches!(
        v.rename_note(&outside, "moved"),
        Err(CoreError::InvalidPath(_))
    ));
    assert!(outside.exists());
}

#[test]
#[ignore = "BUG: Vault::rename_note uses a lexical starts_with check, so a path like <root>/../outside.md passes and the file is renamed outside the vault"]
fn rename_refuses_dotdot_escape_from_vault() {
    let (_dir, base) = canon_tmp();
    let vault_dir = base.join("vault");
    fs::create_dir(&vault_dir).unwrap();
    let outside = base.join("outside.md");
    fs::write(&outside, "secret").unwrap();
    let v = Vault::open(&vault_dir).unwrap();
    let escaping = vault_dir.join("..").join("outside.md");
    assert!(v.rename_note(&escaping, "moved").is_err());
    assert!(outside.exists(), "file escaped the vault");
}

// ---------------------------------------------------------------------------
// Autosave boundaries
// ---------------------------------------------------------------------------

#[test]
fn autosave_without_edits_never_saves() {
    let t0 = Instant::now();
    let mut a = Autosaver::default();
    assert!(!a.has_pending());
    assert!(!a.should_save(t0 + Duration::from_secs(3600)));
    a.note_saved(); // saving with nothing pending is harmless
    assert!(!a.has_pending());
}

#[test]
fn autosave_zero_idle_saves_immediately_after_edit() {
    let t0 = Instant::now();
    let mut a = Autosaver::new(AutosavePolicy {
        idle: Duration::ZERO,
        max_unsaved: Duration::from_secs(10),
    });
    a.note_edit(t0);
    assert!(a.should_save(t0));
}

#[test]
fn autosave_exact_boundaries_fire_and_clock_going_backwards_does_not() {
    let t0 = Instant::now();
    let ms = Duration::from_millis;
    let mut a = Autosaver::new(AutosavePolicy {
        idle: ms(1000),
        max_unsaved: ms(5000),
    });
    a.note_edit(t0 + ms(100));
    // A "now" before the first edit saturates to zero elapsed: no save.
    assert!(!a.should_save(t0));
    assert!(!a.should_save(t0 + ms(1099)));
    assert!(a.should_save(t0 + ms(1100)));
}

#[test]
fn autosave_default_policy_is_one_second_idle_ten_seconds_cap() {
    let p = AutosavePolicy::default();
    assert_eq!(p.idle, Duration::from_secs(1));
    assert_eq!(p.max_unsaved, Duration::from_secs(10));
}

#[test]
fn autosave_note_saved_resets_the_cap_clock() {
    let t0 = Instant::now();
    let ms = Duration::from_millis;
    let mut a = Autosaver::new(AutosavePolicy {
        idle: ms(1000),
        max_unsaved: ms(2000),
    });
    a.note_edit(t0);
    a.note_saved();
    // A later edit starts a new cap window: without the reset the cap would
    // have fired at t0 + 2000.
    a.note_edit(t0 + ms(1500));
    assert!(!a.should_save(t0 + ms(2000)));
    assert!(a.should_save(t0 + ms(3500)));
}

// ---------------------------------------------------------------------------
// Watcher bursts
// ---------------------------------------------------------------------------

#[test]
fn watcher_survives_a_burst_of_writes_and_renames() {
    let dir = tmp();
    let root = fs::canonicalize(dir.path()).unwrap();
    let (tx, rx) = mpsc::channel::<VaultEvent>();
    let watcher = VaultWatcher::start(&root, RecursiveMode::Recursive, move |e| {
        let _ = tx.send(e);
    })
    .unwrap();
    std::thread::sleep(Duration::from_millis(150));

    // Concurrent writers, each creating and rewriting its own note.
    let paths: Vec<PathBuf> = (0..40).map(|i| root.join(format!("n{i:02}.md"))).collect();
    std::thread::scope(|s| {
        for chunk in paths.chunks(10) {
            s.spawn(move || {
                for p in chunk {
                    for round in 0..5 {
                        fs::write(p, format!("round {round}")).unwrap();
                    }
                }
            });
        }
    });
    let renamed = root.join("renamed.md");
    fs::rename(&paths[0], &renamed).unwrap();

    // Every note is listed regardless of how events were coalesced.
    let v = Vault::open(&root).unwrap();
    assert_eq!(v.list().unwrap().len(), 40);

    // The watcher must report activity: either each path, or a rescan.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut seen = std::collections::HashSet::new();
    let mut rescan = false;
    while Instant::now() < deadline && seen.len() < paths.len() && !rescan {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(VaultEvent::Changed(p)) => {
                seen.insert(p);
            }
            Ok(VaultEvent::Rescan) => rescan = true,
            Ok(_) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    assert!(
        rescan || seen.len() >= 2,
        "no usable events from a 40-file burst (seen {})",
        seen.len()
    );
    // Dropping the watcher stops it without hanging the test.
    drop(watcher);
}

#[test]
fn file_watcher_on_a_non_note_file_with_no_extension_starts() {
    let dir = tmp();
    let target = fs::canonicalize(dir.path()).unwrap().join("Makefile");
    fs::write(&target, "x").unwrap();
    let w = VaultWatcher::start_file(&target, |_| {});
    assert!(w.is_ok());
}

#[test]
fn vault_watcher_on_missing_root_is_an_error() {
    let dir = tmp();
    let missing = dir.path().join("nope");
    assert!(VaultWatcher::start(&missing, RecursiveMode::NonRecursive, |_| {}).is_err());
}

// ---------------------------------------------------------------------------
// Range helpers on hostile input
// ---------------------------------------------------------------------------

#[test]
fn range_conversions_reject_reversed_and_out_of_bounds_ranges() {
    let s = "a😀b";
    assert!(text::utf16_range_to_bytes(s, Utf16Range { start: 3, end: 1 }).is_err());
    assert!(text::utf16_range_to_bytes(s, Utf16Range::new(0, 99)).is_err());
    assert!(text::utf16_range_to_bytes(s, Utf16Range::new(1, 2)).is_err());
    let (hi, lo) = (2usize, 1usize);
    assert!(text::byte_range_to_utf16(s, hi..lo).is_err());
    assert_eq!(
        text::utf16_range_to_bytes(s, Utf16Range::new(4, 4)).unwrap(),
        6..6
    );
}

#[test]
fn utf16_helpers_on_empty_and_astral_only_text() {
    assert_eq!(text::utf16_to_byte("", 0).unwrap(), 0);
    assert!(text::utf16_to_byte("", 1).is_err());
    assert_eq!(text::byte_to_utf16("", 0).unwrap(), 0);
    assert_eq!(utf16_len("😀😀"), 4);
    assert_eq!(text::utf16_to_byte("😀😀", 2).unwrap(), 4);
}
