//! GridCraft's app-private Android storage. Android gives an app exactly one writable directory
//! (the activity's internal data path, `…/files`); `HOME` and `XDG_CONFIG_HOME` are unset there, so
//! the settings folder (`ui.json`, `prefs.json`; the control token is desktop-only), the log files
//! and the in-app browser's Documents folder all hang off that one base. The desktop resolves its
//! settings folder from the environment instead (see `app_dirs`).
//!
//! The split is pure path logic, compiled on every platform and unit-tested on the host, so the
//! resolution is verified without a phone. An Android launch records the activity's internal data
//! directory once, before anything reads it (the `ANDROID_STORAGE` cell in `lib.rs`); [`ensure`]
//! then creates the folders the split names. GridCraft has no recovery folder of its own: AutoSave
//! (`ui-egui`'s `autosave`) writes a dirty workbook back to its own `.xlsx` path, so there is
//! nothing else to route here.

use std::path::{Path, PathBuf};

/// Android's shared internal storage: the folder the browser's "Shared storage" switcher enters
/// while the "All files access" grant holds. Every app sees the same tree here, so the browser is
/// offered it whether or not the grant holds — the switcher re-asks at every tap.
pub const SHARED_ROOT: &str = "/storage/emulated/0";

/// The folders GridCraft keeps under the activity's internal data directory.
#[derive(Clone, Debug)]
pub struct Layout {
    /// The app-private root the activity resolved (its internal data path, `…/files`). Everything
    /// below hangs off it, so nothing the app writes can land outside the root Android gave it.
    pub base: PathBuf,
    /// The settings folder: `ui.json`, `prefs.json` and `logs/` — the Android answer to the
    /// desktop's settings directory (`app_dirs::config_dir`), so `load_prefs` and the log file
    /// need no further branch of their own. The control token is desktop-only: the phone writes
    /// no token file.
    pub config: PathBuf,
    /// The presentations the app offers to open and save: the in-app file browser's start folder (a
    /// later part). Created at launch so the first file request starts here rather than at the
    /// storage root.
    pub documents: PathBuf,
}

/// Split the activity's internal data directory into the folders GridCraft uses.
pub fn layout(base: impl AsRef<Path>) -> Layout {
    let base = base.as_ref().to_path_buf();
    Layout { config: base.join("config"), documents: base.join("Documents"), base }
}

/// Create every folder [`layout`] names, so the first settings write and the first file request
/// find them. Idempotent: a folder that already exists is not an error, and the launch calls this
/// once per start.
pub fn ensure(layout: &Layout) -> std::io::Result<()> {
    std::fs::create_dir_all(&layout.config)?;
    std::fs::create_dir_all(&layout.documents)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh, empty directory standing in for the activity's internal data root: unique per run
    /// and removed when the test ends, so no earlier run's leftovers can touch these assertions.
    fn fresh_root() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().expect("a writable temp directory");
        let root = dir.path().join("files");
        (dir, root)
    }

    /// The split is a function of the base alone: every folder hangs under it and the two are
    /// distinct, so a settings write and a saved presentation can never collide.
    #[test]
    fn the_layout_puts_each_folder_under_the_base() {
        let (_keep, base) = fresh_root();
        let l = layout(&base);
        assert!(l.config.starts_with(&base), "the settings folder is under the app-private root");
        assert!(l.documents.starts_with(&base), "Documents is under the app-private root");
        assert_ne!(l.config, l.documents, "the settings folder and Documents are distinct");
        assert_eq!(l.base, base, "the base is carried through unchanged");
    }

    /// [`ensure`] creates the folders it names under a real base, and a second pass is not an
    /// error: the launch calls it on every start, including the ones after the first.
    #[test]
    fn ensure_creates_every_folder_the_layout_names() {
        let (_keep, base) = fresh_root();
        let l = layout(&base);
        ensure(&l).expect("ensure creates the folders under a writable base");
        assert!(l.config.is_dir(), "the settings folder exists for load_prefs and the log file");
        assert!(l.documents.is_dir(), "the browser's Documents folder exists");
        ensure(&l).expect("ensure is idempotent: a second pass is not an error");
    }

    /// Documents is the browser's default root: a sibling of the settings folder under the
    /// app-private root, not nested inside it, so the browser can start there while the settings
    /// stay in their own folder.
    #[test]
    fn documents_is_the_browsers_default_root_beside_settings() {
        let (_keep, base) = fresh_root();
        let l = layout(&base);
        assert!(l.documents.starts_with(&l.base), "Documents is under the app-private root");
        assert!(!l.documents.starts_with(&l.config), "Documents sits beside the settings folder, not inside it");
    }
}
