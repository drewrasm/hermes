//! The archive that is open, if any.

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

use hermes_core::{archive::ArchiveError, read::Reader, schema::SchemaError};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
use ts_rs::TS;

use crate::settings::Settings;

/// Sent to the page with the new [`Shown`].
const CHANGED: &str = "archive-changed";

/// What the page shows. A higher revision is newer, and each opening has its own.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, TS)]
pub struct Shown {
    revision: u32,
    state: ArchiveState,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, TS)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ArchiveState {
    /// None was ever opened.
    #[default]
    None,
    /// A drive can take a while to wake up.
    Opening {
        folder: String,
    },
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
pub struct Current {
    inner: Mutex<Inner>,
    choosing: AtomicBool,
}

#[derive(Default)]
struct Inner {
    shown: Shown,
    /// The archive we show, or tried to.
    folder: Option<PathBuf>,
    reader: Option<Reader>,
}

pub fn shown(app: &AppHandle) -> Shown {
    lock(&app.state::<Current>()).shown.clone()
}

/// Open the archive that was open last time.
pub fn open_remembered(app: &AppHandle) {
    if let Some(folder) = config(app).and_then(|config| Settings::load(&config).archive) {
        let state = ArchiveState::Opening {
            folder: display(app, &folder),
        };
        lock(&app.state::<Current>()).show(app, state);
        open(app, folder);
    }
}

/// Try the same archive again. The page keeps what it shows until this is done.
pub fn open_again(app: &AppHandle) {
    let folder = lock(&app.state::<Current>()).folder.clone();
    if let Some(folder) = folder {
        open(app, folder);
    }
}

/// Doesn't hold the lock while it opens, so a slow drive doesn't stop them from
/// choosing another archive. If they do, theirs wins.
fn open(app: &AppHandle, folder: PathBuf) {
    let current = app.state::<Current>();
    let mine = {
        let mut inner = lock(&current);
        inner.reader = None;
        inner.folder = Some(folder.clone());
        inner.shown.revision += 1;
        inner.shown.revision
    };
    let opened = Reader::open(&folder);
    let mut inner = lock(&current);
    if inner.shown.revision != mine {
        return;
    }
    match opened {
        Ok(reader) => inner.set(app, reader),
        Err(err) => {
            let state = ArchiveState::Problem {
                folder: display(app, &folder),
                problem: Problem::from(&err),
            };
            inner.show(app, state);
        }
    }
}

/// Ask for a folder and open the archive in it. If that fails, say why and stay
/// with the one we have.
pub fn choose(app: &AppHandle) {
    let current = app.state::<Current>();
    // One dialog at a time.
    if current.choosing.swap(true, Ordering::AcqRel) {
        return;
    }
    if let Some(folder) = ask(app) {
        open_chosen(app, &folder);
    }
    current.choosing.store(false, Ordering::Release);
}

fn ask(app: &AppHandle) -> Option<PathBuf> {
    let mut dialog = app.dialog().file().set_title("Open Archive");
    if let Some(window) = app.get_webview_window("main") {
        dialog = dialog.set_parent(&window);
    }
    let folder = lock(&app.state::<Current>()).folder.clone();
    if let Some(parent) = folder.as_deref().and_then(Path::parent) {
        dialog = dialog.set_directory(parent);
    }
    dialog.blocking_pick_folder()?.into_path().ok()
}

fn open_chosen(app: &AppHandle, folder: &Path) {
    // It may be the same archive, on a drive that was unplugged and is back.
    if !connected(app) {
        open_again(app);
    }
    let reader = match Reader::open(folder) {
        Ok(reader) => reader,
        Err(err) => {
            let (title, text) = explain(&Problem::from(&err));
            return warn(app, title, text);
        }
    };
    let settings = Settings {
        archive: Some(reader.folder().to_path_buf()),
    };
    lock(&app.state::<Current>()).set(app, reader);
    let saved = config(app).map(|config| settings.save(&config));
    if let Some(Err(err)) = saved {
        warn(
            app,
            "Hermes can’t remember this archive",
            format!("You’ll have to open it again next time. ({err})"),
        );
    }
}

fn warn(app: &AppHandle, title: &str, text: String) {
    app.dialog()
        .message(text)
        .title(title)
        .kind(MessageDialogKind::Warning)
        .blocking_show();
}

/// Read something from the open archive. If that fails because the archive is no
/// longer there, the page is told.
pub fn read<T>(
    app: &AppHandle,
    query: impl FnOnce(&Reader) -> Result<T, ArchiveError>,
) -> Result<T, String> {
    let (err, folder) = {
        let current = app.state::<Current>();
        let inner = lock(&current);
        let reader = inner.reader.as_ref().ok_or("no archive is open")?;
        if reader.is_connected() {
            match query(reader) {
                Ok(found) => return Ok(found),
                Err(err) => (err.to_string(), reader.folder().to_path_buf()),
            }
        } else {
            let gone = "the archive’s drive was disconnected".into();
            (gone, reader.folder().to_path_buf())
        }
    };
    if !connected(app) || Reader::open(&folder).is_err() {
        open_again(app);
    }
    Err(err)
}

/// Whether the archive that is open, if any, can still be used.
fn connected(app: &AppHandle) -> bool {
    let current = app.state::<Current>();
    let inner = lock(&current);
    inner.reader.as_ref().is_none_or(Reader::is_connected)
}

impl Inner {
    fn set(&mut self, app: &AppHandle, reader: Reader) {
        show_files(app, reader.folder());
        let state = ArchiveState::Open {
            folder: display(app, reader.folder()),
        };
        self.folder = Some(reader.folder().to_path_buf());
        self.reader = Some(reader);
        self.show(app, state);
    }

    fn show(&mut self, app: &AppHandle, state: ArchiveState) {
        self.shown.revision += 1;
        self.shown.state = state;
        if let Err(err) = app.emit(CHANGED, &self.shown) {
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
    current.inner.lock().unwrap_or_else(PoisonError::into_inner)
}

fn config(app: &AppHandle) -> Option<PathBuf> {
    app.path().app_config_dir().ok()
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
    use hermes_core::{
        demo::{Extra, create},
        read::Section,
    };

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

    /// Slow, and needs `hdiutil`, so it only runs when asked:
    /// `cargo test -p hermes-app -- --ignored`
    #[test]
    #[ignore = "makes and removes a disk image"]
    fn an_unplugged_drive_is_noticed() {
        let hdiutil = |args: &[&str]| {
            let done = std::process::Command::new("hdiutil").args(args).output();
            assert!(done.unwrap().status.success(), "{args:?}");
        };
        let dir = tempfile::tempdir().unwrap();
        let (image, drive) = (
            dir.path().join("drive.sparseimage"),
            dir.path().join("drive"),
        );
        let (image, drive_name) = (image.to_str().unwrap(), drive.to_str().unwrap());
        let plug_in = || hdiutil(&["attach", "-nobrowse", "-mountpoint", drive_name, image]);
        let unplug = || hdiutil(&["detach", "-force", drive_name]);
        // Only takes the space it uses. Ingest wants 1 GB free.
        let kind = ["-type", "SPARSE", "-fs", "APFS", "-volname", "Hermes test"];
        hdiutil(&[&["create", "-size", "3g"], &kind[..], &[image]].concat());
        plug_in();
        let folder = drive.join("archive");
        create(&folder, Extra::default(), 1_800_000_000_000).unwrap();

        let reader = Reader::open(&folder).unwrap();
        assert!(reader.is_connected());
        reader.conversations(Section::Main).unwrap();
        unplug();
        let unplugged = reader.is_connected();
        let missing = problem(&folder);
        plug_in();
        let back = reader.is_connected();
        drop(reader);
        let count = Reader::open(&folder).and_then(|reader| reader.conversations(Section::Main));
        unplug();
        assert!(!unplugged);
        assert_eq!(missing, Problem::Missing);
        assert!(!back);
        assert!(!count.unwrap().is_empty());
    }
}
