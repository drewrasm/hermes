//! The archive that is open, if any.

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
};

use hermes_core::{archive::ArchiveError, read::Reader, schema::SchemaError};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
use ts_rs::TS;

use crate::settings::Settings;

/// Sent to the page with the new [`ArchiveState`].
const CHANGED: &str = "archive-changed";

/// What the page shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ArchiveState {
    /// None was ever opened.
    None,
    Open {
        folder: String,
    },
    /// The one that was open last can't be opened now.
    Problem {
        folder: String,
        problem: Problem,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(tag = "type", content = "value", rename_all = "camelCase")]
pub enum Problem {
    /// The folder is gone, or has no archive in it.
    Missing,
    /// There is a database, but it isn't ours.
    NotAnArchive,
    /// Saved by a newer Hermes.
    NeedsNewerHermes,
    /// Saved by an older Hermes. `hermes ingest` updates it.
    NeedsUpdate,
    Busy,
    /// macOS doesn't let us in the folder.
    Denied,
    Other(String),
}

#[derive(Default)]
pub struct Current(Mutex<Inner>);

#[derive(Default)]
struct Inner {
    /// `None` until the page first asks.
    state: Option<ArchiveState>,
    reader: Option<Reader>,
}

/// What to show, after opening the remembered archive if we haven't yet.
pub fn state(app: &AppHandle) -> ArchiveState {
    let current = app.state::<Current>();
    let mut inner = lock(&current);
    if inner.state.is_none() {
        inner.open(app, remembered(app));
    }
    inner.state.clone().unwrap_or(ArchiveState::None)
}

/// Try the remembered archive again.
pub fn open_again(app: &AppHandle) {
    let current = app.state::<Current>();
    let mut inner = lock(&current);
    inner.open(app, remembered(app));
    inner.announce(app);
}

/// Ask for a folder and open the archive in it. If that fails, say why and stay
/// with the one we have.
pub fn choose(app: &AppHandle) {
    let mut dialog = app.dialog().file().set_title("Open Archive");
    if let Some(window) = app.get_webview_window("main") {
        dialog = dialog.set_parent(&window);
    }
    if let Some(parent) = remembered(app).as_deref().and_then(Path::parent) {
        dialog = dialog.set_directory(parent);
    }
    let Some(Ok(folder)) = dialog.blocking_pick_folder().map(|path| path.into_path()) else {
        return;
    };
    match Reader::open(&folder) {
        Ok(reader) => {
            let settings = Settings {
                archive: Some(reader.folder().to_path_buf()),
            };
            // If it can't be saved, they'll be asked again next time.
            let saved = config(app).map(|config| settings.save(&config));
            if let Some(Err(err)) = saved {
                eprintln!("can't remember the archive: {err}");
            }
            let current = app.state::<Current>();
            let mut inner = lock(&current);
            inner.set(app, reader);
            inner.announce(app);
        }
        Err(err) => {
            let (title, text) = explain(&Problem::from(&err));
            app.dialog()
                .message(text)
                .title(title)
                .kind(MessageDialogKind::Warning)
                .blocking_show();
        }
    }
}

/// Read something from the open archive. If that fails because the archive is no
/// longer there, the page is told.
pub fn read<T>(
    app: &AppHandle,
    query: impl FnOnce(&Reader) -> Result<T, ArchiveError>,
) -> Result<T, String> {
    let current = app.state::<Current>();
    let mut inner = lock(&current);
    let reader = inner.reader.as_ref().ok_or("no archive is open")?;
    let err = match query(reader) {
        Ok(found) => return Ok(found),
        Err(err) => err,
    };
    let folder = reader.folder().to_path_buf();
    if Reader::open(&folder).is_err() {
        inner.open(app, Some(folder));
        inner.announce(app);
    }
    Err(err.to_string())
}

impl Inner {
    fn open(&mut self, app: &AppHandle, folder: Option<PathBuf>) {
        self.reader = None;
        let Some(folder) = folder else {
            self.state = Some(ArchiveState::None);
            return;
        };
        match Reader::open(&folder) {
            Ok(reader) => self.set(app, reader),
            Err(err) => {
                self.state = Some(ArchiveState::Problem {
                    folder: display(app, &folder),
                    problem: Problem::from(&err),
                });
            }
        }
    }

    fn set(&mut self, app: &AppHandle, reader: Reader) {
        show_files(app, reader.folder());
        self.state = Some(ArchiveState::Open {
            folder: display(app, reader.folder()),
        });
        self.reader = Some(reader);
    }

    fn announce(&self, app: &AppHandle) {
        if let Err(err) = app.emit(CHANGED, &self.state) {
            eprintln!("can't tell the page: {err}");
        }
    }
}

/// Let the page show the attachment files, and nothing else in the archive. Tauri
/// can't take this back, so it lasts until the app quits.
fn show_files<R: Runtime>(app: &AppHandle<R>, archive: &Path) {
    let blobs = archive.join("blobs");
    // A link could lead to any folder.
    if fs::symlink_metadata(&blobs).is_ok_and(|found| found.is_symlink()) {
        return;
    }
    if let Err(err) = app.asset_protocol_scope().allow_directory(&blobs, true) {
        eprintln!("can't show attachments: {err}");
    }
}

fn lock(current: &Current) -> MutexGuard<'_, Inner> {
    current.0.lock().unwrap_or_else(PoisonError::into_inner)
}

fn config(app: &AppHandle) -> Option<PathBuf> {
    app.path().app_config_dir().ok()
}

fn remembered(app: &AppHandle) -> Option<PathBuf> {
    Settings::load(&config(app)?).archive
}

/// Like `~/Hermes Archive`.
fn display(app: &AppHandle, folder: &Path) -> String {
    let home = app.path().home_dir().ok();
    match home.and_then(|home| folder.strip_prefix(home).ok().map(Path::to_path_buf)) {
        Some(rest) => format!("~/{}", rest.display()),
        None => folder.display().to_string(),
    }
}

impl From<&ArchiveError> for Problem {
    fn from(err: &ArchiveError) -> Self {
        match err {
            ArchiveError::Missing(_) | ArchiveError::NoParent(_) => Self::Missing,
            ArchiveError::NotAnArchive(_)
            | ArchiveError::InsideMessagesFolder(_)
            | ArchiveError::Schema(SchemaError::NotHermes) => Self::NotAnArchive,
            ArchiveError::Schema(SchemaError::NewerThanSupported { .. }) => Self::NeedsNewerHermes,
            ArchiveError::Schema(SchemaError::OutOfDate) => Self::NeedsUpdate,
            ArchiveError::Busy(_) => Self::Busy,
            ArchiveError::Io(_, err) | ArchiveError::Schema(SchemaError::Io(err))
                if err.kind() == io::ErrorKind::PermissionDenied =>
            {
                Self::Denied
            }
            ArchiveError::Schema(_) | ArchiveError::Io(..) => Self::Other(err.to_string()),
        }
    }
}

/// For the folder someone just chose. The page has its own words for the
/// remembered one.
fn explain(problem: &Problem) -> (&'static str, String) {
    let (title, text) = match problem {
        Problem::Missing => (
            "There’s no Hermes archive in this folder",
            "Choose the folder that has “hermes.db” in it.",
        ),
        Problem::NotAnArchive => (
            "This isn’t a Hermes archive",
            "Choose the folder that Hermes saved your messages in.",
        ),
        Problem::NeedsNewerHermes => (
            "This archive needs a newer Hermes",
            "A newer version of Hermes saved it. Update Hermes on this Mac to open it.",
        ),
        Problem::NeedsUpdate => (
            "This archive needs an update first",
            "An older version of Hermes saved it. Run “hermes ingest” in Terminal to update it.",
        ),
        Problem::Busy => (
            "Hermes is busy with this archive",
            "Wait until it has finished saving, then try again.",
        ),
        Problem::Denied => (
            "Hermes isn’t allowed to open this folder",
            "Check its access in System Settings › Privacy & Security › Files and Folders.",
        ),
        Problem::Other(why) => return ("This archive can’t be opened", why.clone()),
    };
    (title, text.into())
}

#[cfg(test)]
mod tests {
    use hermes_core::demo::{Extra, create};

    use super::*;

    fn problem(folder: &Path) -> Problem {
        Problem::from(&Reader::open(folder).unwrap_err())
    }

    #[test]
    fn trouble_is_told_apart() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(problem(&dir.path().join("gone")), Problem::Missing);
        assert_eq!(problem(dir.path()), Problem::Missing);

        let folder = dir.path().join("archive");
        create(&folder, Extra::default(), 1_800_000_000_000).unwrap();
        let database = folder.join("hermes.db");
        let saved = fs::read(&database).unwrap();
        // Where SQLite keeps `user_version`, as four bytes.
        let version = |version: u8| {
            let mut changed = saved.clone();
            changed[60..64].copy_from_slice(&[0, 0, 0, version]);
            fs::write(&database, changed).unwrap();
        };
        version(200);
        assert_eq!(problem(&folder), Problem::NeedsNewerHermes);
        version(1);
        assert_eq!(problem(&folder), Problem::NeedsUpdate);
        fs::write(&database, "nonsense").unwrap();
        assert_eq!(problem(&folder), Problem::NotAnArchive);
    }

    #[test]
    fn only_attachments_can_be_shown() {
        let dir = tempfile::tempdir().unwrap();
        let (folder, other) = (dir.path().join(".archive"), dir.path().join("other"));
        create(&folder, Extra::default(), 1_800_000_000_000).unwrap();
        let folder = folder.canonicalize().unwrap();
        fs::create_dir(&other).unwrap();
        fs::write(other.join("secret.txt"), "secret").unwrap();

        let app = tauri::test::mock_app();
        let app = app.handle();
        show_files(app, &folder);
        let scope = app.asset_protocol_scope();
        let first = |folder: &Path| fs::read_dir(folder).unwrap().next().unwrap().unwrap();
        let blob = first(&first(&folder.join("blobs")).path()).path();
        assert!(scope.is_allowed(&blob));
        assert!(!scope.is_allowed(folder.join("hermes.db")));
        assert!(!scope.is_allowed(folder.join("blobs/../hermes.db")));
        assert!(!scope.is_allowed(other.join("secret.txt")));
        // Not through a link either.
        let link = folder.join("blobs/link");
        std::os::unix::fs::symlink(&other, &link).unwrap();
        assert!(!scope.is_allowed(link.join("secret.txt")));

        let linked = dir.path().join("linked");
        fs::create_dir(&linked).unwrap();
        std::os::unix::fs::symlink(&other, linked.join("blobs")).unwrap();
        show_files(app, &linked);
        assert!(!scope.is_allowed(linked.join("blobs/secret.txt")));
    }
}
