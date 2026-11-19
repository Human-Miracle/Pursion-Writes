//! Atomic file writes.

use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::{CoreError, Result};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Writes `contents` to `path` atomically.
///
/// Contract: writes to a temporary file in the *same directory as the real
/// file*, `fsync`s it, then `rename`s it over the target. Readers (and the
/// file watcher) never observe a partially written file.
///
/// If `path` is a symlink, the link is preserved and the file it points to is
/// replaced (the temp file lives next to the target). If the target exists,
/// its Unix mode is applied when the temp file is created (so private files
/// are never briefly world-readable) and its extended attributes (Finder tags
/// etc.) are copied best-effort; attributes the system refuses to set (e.g.
/// `com.apple.provenance`) are skipped silently. Ownership and ACLs are not
/// preserved. The parent directory must exist.
pub fn atomic_write(path: &Path, contents: &[u8]) -> Result<()> {
    let target = resolve_target(path);
    let dir = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = target
        .file_name()
        .ok_or_else(|| CoreError::InvalidPath(path.to_path_buf()))?
        .to_string_lossy();
    let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(
        ".{file_name}.pursion-tmp-{}-{n}",
        std::process::id()
    ));

    let result = (|| -> std::io::Result<()> {
        let existing = fs::metadata(&target).ok();
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        if let Some(meta) = &existing {
            opts.mode(meta.permissions().mode() & 0o7777);
        }
        let mut f = opts.open(&tmp)?;
        if let Some(meta) = &existing {
            // The umask may have masked bits at creation; restore exactly.
            f.set_permissions(meta.permissions())?;
        }
        f.write_all(contents)?;
        f.sync_all()?;
        if existing.is_some() {
            copy_xattrs(&target, &tmp);
        }
        fs::rename(&tmp, &target)
    })();

    if let Err(e) = result {
        let _ = fs::remove_file(&tmp);
        return Err(CoreError::io(path, e));
    }
    Ok(())
}

/// Follows symlinks if the path exists; otherwise returns it unchanged.
pub(crate) fn resolve_target(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn copy_xattrs(from: &Path, to: &Path) {
    let Ok(names) = xattr::list(from) else { return };
    for name in names {
        if let Ok(Some(value)) = xattr::get(from, &name) {
            let _ = xattr::set(to, &name, &value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_and_replaces() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("note.md");
        atomic_write(&p, b"one").unwrap();
        atomic_write(&p, b"two").unwrap();
        assert_eq!(fs::read_to_string(&p).unwrap(), "two");
        // no temp files left behind
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn preserves_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let real_dir = dir.path().join("real");
        fs::create_dir(&real_dir).unwrap();
        let real = real_dir.join("note.md");
        fs::write(&real, "one").unwrap();
        let link = dir.path().join("link.md");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        atomic_write(&link, b"two").unwrap();
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read_to_string(&real).unwrap(), "two");
        assert_eq!(fs::read_dir(&real_dir).unwrap().count(), 1);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn preserves_mode() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("secret.md");
        fs::write(&p, "x").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o600)).unwrap();
        atomic_write(&p, b"y").unwrap();
        let mode = fs::metadata(&p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn preserves_xattrs() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("tagged.md");
        fs::write(&p, "x").unwrap();
        if xattr::set(&p, "user.pursion.test", b"blue").is_err() {
            return; // filesystem without xattr support
        }
        atomic_write(&p, b"y").unwrap();
        assert_eq!(
            xattr::get(&p, "user.pursion.test").unwrap().as_deref(),
            Some(&b"blue"[..])
        );
    }
}
