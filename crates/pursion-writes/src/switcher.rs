//! Quick Open (⌘O): a borderless Spotlight-style panel near the top of the
//! window with a search field and a result list. `FuzzyMatcher` ranks the
//! library's relative paths (the matched characters, `FuzzyHit::positions`,
//! are drawn bold); ↑/↓ move, Return opens, Esc closes. With an empty query
//! the most recently modified notes are listed.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::SystemTime;

use pursion_core::VaultEntry;
use pursion_search::{FuzzyHit, FuzzyMatcher};

use objc2::MainThreadOnly;

use crate::delegate::{with_app, AppDelegate};
use crate::library;
use crate::palette::{runs, styled, Faces, Handlers, Key, Palette, Row, RowStyle};

/// `(location, length)` in UTF-16 units.
type Run = (usize, usize);

const ROW_HEIGHT: f64 = 38.0;
const MAX_VISIBLE_ROWS: usize = 8;
/// Cap on listed results (the list scrolls with the selection).
const MAX_RESULTS: usize = 60;
const FONT_SIZE: f64 = 15.0;

/// Env var: open Quick Open at launch with this query (dev harness).
pub const ENV_QUERY: &str = "PURSION_QUICKOPEN";

struct Switcher {
    palette: Palette,
    faces: Faces,
    matcher: RefCell<FuzzyMatcher>,
    state: RefCell<State>,
}

#[derive(Default)]
struct State {
    entries: Vec<VaultEntry>,
    /// Library-relative path without extension, `/`-separated.
    candidates: Vec<String>,
    /// Entry index per visible row.
    shown: Vec<usize>,
}

thread_local! {
    static SWITCHER: RefCell<Option<Rc<Switcher>>> = const { RefCell::new(None) };
}

fn switcher() -> Option<Rc<Switcher>> {
    SWITCHER.with(|s| s.borrow().clone())
}

/// ⌘O: opens the switcher over the main window.
pub fn show(app: &AppDelegate) {
    show_with_query(app, "");
}

fn show_with_query(app: &AppDelegate, query: &str) {
    if !library::require_library(app) {
        return;
    }
    let Some(entries) = library::entries_snapshot() else {
        return;
    };
    let Some(switcher) = ensure(app) else {
        return;
    };
    {
        let mut state = switcher.state.borrow_mut();
        state.candidates = entries.iter().map(candidate).collect();
        state.entries = entries;
    }
    switcher.palette.show(app.window(), query);
    switcher.refresh(query);
}

/// The note's `/`-separated relative path without extension.
fn candidate(entry: &VaultEntry) -> String {
    entry
        .rel_path
        .with_extension("")
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn ensure(app: &AppDelegate) -> Option<Rc<Switcher>> {
    if let Some(existing) = switcher() {
        return Some(existing);
    }
    let colors = library::palette_colors()?;
    let handlers = Handlers {
        on_change: Box::new(|query| {
            if let Some(s) = switcher() {
                s.refresh(&query);
            }
        }),
        on_key: Box::new(|key| with_app(|app| on_key(app, key))),
        on_resign: Box::new(|| {
            if let Some(s) = switcher() {
                if !s.palette.keep_open() {
                    s.palette.hide();
                }
            }
        }),
    };
    let palette = Palette::new(
        app.mtm(),
        "Open note…",
        RowStyle::SingleLine,
        ROW_HEIGHT,
        MAX_VISIBLE_ROWS,
        colors,
        handlers,
    );
    let rc = Rc::new(Switcher {
        palette,
        faces: Faces::new(FONT_SIZE),
        matcher: RefCell::new(FuzzyMatcher::new()),
        state: RefCell::new(State::default()),
    });
    // A click on a row opens it.
    rc.palette.list().set_on_click(|index, _| {
        if let Some(s) = switcher() {
            s.palette.list().select(Some(index));
        }
        with_app(open_selected);
    });
    SWITCHER.with(|s| *s.borrow_mut() = Some(Rc::clone(&rc)));
    Some(rc)
}

fn on_key(app: &AppDelegate, key: Key) {
    let Some(s) = switcher() else { return };
    match key {
        Key::Up => s.palette.list().move_selection(-1),
        Key::Down => s.palette.list().move_selection(1),
        Key::PageUp => s
            .palette
            .list()
            .move_selection(-(MAX_VISIBLE_ROWS as isize)),
        Key::PageDown => s.palette.list().move_selection(MAX_VISIBLE_ROWS as isize),
        Key::Return => open_selected(app),
        Key::Escape => close(app),
    }
}

fn close(app: &AppDelegate) {
    if let Some(s) = switcher() {
        s.palette.hide();
    }
    if let (Some(editor), Some(window)) = (app.editor(), app.window()) {
        window.makeKeyAndOrderFront(None);
        window.makeFirstResponder(Some(&editor.text_view));
    }
}

fn open_selected(app: &AppDelegate) {
    let Some(s) = switcher() else { return };
    let path = s.palette.list().selected().and_then(|row| {
        let state = s.state.borrow();
        state
            .shown
            .get(row)
            .and_then(|&i| state.entries.get(i))
            .map(|e| e.path.clone())
    });
    s.palette.hide();
    match path {
        Some(path) => {
            // Back to the main window first so the confirm/alert path and
            // the focus change land on it.
            if let Some(window) = app.window() {
                window.makeKeyAndOrderFront(None);
            }
            library::open_note(app, &path, None);
        }
        None => close(app),
    }
}

impl Switcher {
    /// Re-ranks for `query` and redraws the list.
    fn refresh(&self, query: &str) {
        let (rows, count) = {
            let mut state = self.state.borrow_mut();
            let ranked = rank(
                &mut self.matcher.borrow_mut(),
                query,
                &state.entries,
                &state.candidates,
            );
            let colors = self.palette.colors();
            let rows: Vec<Row> = ranked
                .iter()
                .map(|(index, positions)| {
                    let entry = &state.entries[*index];
                    let (title_hl, folder_hl) =
                        split_positions(&state.candidates[*index], positions);
                    let folder = folder_of(&state.candidates[*index]);
                    Row {
                        indent: 0.0,
                        glyph: None,
                        primary: styled(
                            &entry.title,
                            &self.faces,
                            &colors.text,
                            &colors.text,
                            &title_hl,
                        ),
                        secondary: (!folder.is_empty()).then(|| {
                            styled(folder, &self.faces, &colors.dim, &colors.text, &folder_hl)
                        }),
                    }
                })
                .collect();
            let count = rows.len();
            state.shown = ranked.into_iter().map(|(i, _)| i).collect();
            (rows, count)
        };
        self.palette.set_rows(rows, (count > 0).then_some(0));
    }
}

/// Entry indices (best first) with matched UTF-16 positions in their
/// candidate string. Empty query: most recently modified first.
fn rank(
    matcher: &mut FuzzyMatcher,
    query: &str,
    entries: &[VaultEntry],
    candidates: &[String],
) -> Vec<(usize, Vec<usize>)> {
    if query.trim().is_empty() {
        let mut order: Vec<usize> = (0..entries.len()).collect();
        order.sort_by_key(|&i| {
            std::cmp::Reverse(entries[i].modified.unwrap_or(SystemTime::UNIX_EPOCH))
        });
        return order
            .into_iter()
            .take(MAX_RESULTS)
            .map(|i| (i, Vec::new()))
            .collect();
    }
    matcher
        .match_list(query, candidates)
        .into_iter()
        .take(MAX_RESULTS)
        .map(
            |FuzzyHit {
                 index, positions, ..
             }| (index, positions),
        )
        .collect()
}

/// The folder part of a candidate (`a/b/Note` -> `a/b`), or "".
fn folder_of(candidate: &str) -> &str {
    candidate.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// Splits UTF-16 `positions` into highlight runs for the title (the part
/// after the last `/`) and for the folder prefix, each relative to its own
/// string.
fn split_positions(candidate: &str, positions: &[usize]) -> (Vec<Run>, Vec<Run>) {
    let folder = folder_of(candidate);
    // Folder length in UTF-16 units, plus the slash.
    let folder_units = if folder.is_empty() {
        0
    } else {
        folder.encode_utf16().count() + 1
    };
    let title: Vec<usize> = positions
        .iter()
        .filter(|&&p| p >= folder_units)
        .map(|&p| p - folder_units)
        .collect();
    let folder_pos: Vec<usize> = positions
        .iter()
        .copied()
        .filter(|&p| p + 1 < folder_units)
        .collect();
    (runs(&title), runs(&folder_pos))
}

/// Result titles in row order (self-checks).
pub fn shown_titles() -> Vec<String> {
    let Some(s) = switcher() else {
        return Vec::new();
    };
    let state = s.state.borrow();
    state
        .shown
        .iter()
        .filter_map(|&i| state.entries.get(i))
        .map(|e| e.title.clone())
        .collect()
}

/// Opens the switcher with `query` as if typed (self-checks and harness).
pub fn show_for_harness(app: &AppDelegate, query: &str, keep_open: bool) {
    show_with_query(app, query);
    if let Some(s) = switcher() {
        s.palette.set_keep_open(keep_open);
    }
}

/// Moves the selection and presses Return (self-checks).
pub fn press_return(app: &AppDelegate) {
    on_key(app, Key::Return);
}

pub fn is_visible() -> bool {
    switcher().is_some_and(|s| s.palette.is_visible())
}

/// `PURSION_QUICKOPEN=<query>` opens the switcher shortly after launch and
/// keeps it up (the snapshot harness photographs it).
pub fn schedule_from_env() {
    let Some(query) = std::env::var(ENV_QUERY).ok() else {
        return;
    };
    crate::library_selftest::after_closure(0.5, move || {
        with_app(|app| show_for_harness(app, &query, true));
    });
    crate::library_selftest::snapshot_view_later("PURSION_SNAPSHOT_PANEL", 1.2, || {
        switcher().and_then(|s| s.palette.panel.contentView())
    });
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn positions_split_between_folder_and_title() {
        // "Projects/Plan": P0..s7, '/'8, P9 l10 a11 n12
        let (title, folder) = split_positions("Projects/Plan", &[0, 1, 9, 10]);
        assert_eq!(title, vec![(0, 2)]);
        assert_eq!(folder, vec![(0, 2)]);
    }

    #[test]
    fn slash_itself_is_not_highlighted() {
        let (title, folder) = split_positions("a/b", &[1]);
        assert!(title.is_empty() && folder.is_empty());
    }

    #[test]
    fn root_notes_have_no_folder() {
        let (title, folder) = split_positions("Plan", &[1, 2]);
        assert_eq!(title, vec![(1, 2)]);
        assert!(folder.is_empty());
        assert_eq!(folder_of("Plan"), "");
        assert_eq!(folder_of("a/b/Plan"), "a/b");
    }

    #[test]
    fn non_bmp_folder_counts_utf16_units() {
        // "😀/x": the emoji is 2 UTF-16 units, '/' at 2, 'x' at 3.
        let (title, folder) = split_positions("😀/x", &[3]);
        assert_eq!(title, vec![(0, 1)]);
        assert!(folder.is_empty());
    }

    #[test]
    fn empty_query_lists_recent_first() {
        let mk = |rel: &str, secs: u64| VaultEntry {
            path: PathBuf::from("/l").join(rel),
            rel_path: PathBuf::from(rel),
            title: rel.trim_end_matches(".md").to_owned(),
            modified: Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs)),
            len: 0,
        };
        let entries = vec![mk("old.md", 1), mk("new.md", 9), mk("mid.md", 5)];
        let cands: Vec<String> = entries.iter().map(candidate).collect();
        let mut m = FuzzyMatcher::new();
        let order: Vec<usize> = rank(&mut m, "", &entries, &cands)
            .into_iter()
            .map(|(i, _)| i)
            .collect();
        assert_eq!(order, vec![1, 2, 0]);
        let hits = rank(&mut m, "mid", &entries, &cands);
        assert_eq!(hits[0].0, 2);
        assert_eq!(hits[0].1, vec![0, 1, 2]);
    }
}
