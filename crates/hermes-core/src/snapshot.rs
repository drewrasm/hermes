//! Snapshot: a consistent point-in-time copy of `chat.db` (#7).
//!
//! Messages writes to `chat.db` all the time, so copying the file can catch it
//! half way through a change. We use SQLite's online backup API instead, while
//! holding one read transaction on the source: every page comes from the same
//! moment, Messages can keep writing, and the copy never has to start over.
//!
//! A snapshot is a full, unencrypted copy of the user's messages, so it is
//! readable only by them and left out of Time Machine.

use std::{
    env::home_dir,
    fmt, fs, io,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use imessage_database::{
    chrono::{DateTime, NaiveDateTime, Utc},
    rusqlite::{
        self, Connection, OpenFlags,
        backup::{Backup, StepResult},
    },
};

use crate::source::{self, AccessError, format_file_size};

/// Pages copied between progress reports: 1 MB at SQLite's usual page size.
const PAGES_PER_STEP: i32 = 256;

/// Start of the name of the folder a copy is made in.
const STAGING_PREFIX: &str = ".hermes-partial-";

/// Leave newer staging folders alone: their run may not have locked them yet.
const STALE_AFTER: Duration = Duration::from_secs(60);

/// A finished snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub path: PathBuf,
    /// The moment the copy shows, in Unix milliseconds.
    pub taken_at_ms: i64,
    pub source_path: PathBuf,
    /// Size of the source at that moment, including changes that were still in
    /// its write-ahead log.
    pub source_size_bytes: u64,
    /// False if macOS refused to leave the file out of Time Machine.
    pub excluded_from_backups: bool,
}

/// Where to put a snapshot.
#[derive(Debug, Clone)]
pub enum Destination {
    /// A folder that belongs to Hermes. Created if needed, made private, and
    /// cleared of copies that a killed run left behind. The file is named after the time.
    Folder(PathBuf),
    /// Exactly this file. It must not exist yet, and its folder must.
    ///
    /// Pick a folder other users can't change: one who can rename things in it
    /// could swap our unfinished copy for their own file at the right instant.
    File(PathBuf),
}

/// How far the copy has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub copied_bytes: u64,
    pub total_bytes: u64,
}

/// Why no snapshot was made. Nothing is left behind in any of these cases.
#[derive(Debug)]
pub enum SnapshotError {
    /// The source can't be read.
    Access(AccessError),
    /// Hermes never writes to the Messages folder.
    InsideMessagesFolder(PathBuf),
    AlreadyExists(PathBuf),
    NotEnoughSpace {
        needed: u64,
        available: u64,
    },
    /// The copy failed SQLite's own check. Holds the first problem found.
    Damaged(String),
    /// Something replaced our unfinished copy while we were making it.
    Replaced(PathBuf),
    Sqlite(rusqlite::Error),
    Io(PathBuf, io::Error),
}

impl From<rusqlite::Error> for SnapshotError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Sqlite(err)
    }
}

impl fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Access(err) => write!(f, "can't read the source: {err}"),
            Self::InsideMessagesFolder(path) => write!(
                f,
                "{} is in the Messages folder, which Hermes never writes to",
                path.display()
            ),
            Self::AlreadyExists(path) => write!(f, "{} already exists", path.display()),
            Self::NotEnoughSpace { needed, available } => write!(
                f,
                "not enough disk space: need {}, have {}",
                format_file_size(*needed),
                format_file_size(*available)
            ),
            Self::Damaged(why) => write!(f, "the copy is damaged: {why}"),
            Self::Replaced(path) => write!(
                f,
                "{} was replaced by something else during the copy",
                path.display()
            ),
            Self::Sqlite(err) => write!(f, "database error: {err}"),
            Self::Io(path, err) => write!(f, "{}: {err}", path.display()),
        }
    }
}

impl std::error::Error for SnapshotError {}

/// Where snapshots go unless told otherwise, or `None` if there is no home
/// directory. On this Mac rather than in the archive, which may be on an
/// external drive or synced to a cloud service.
pub fn default_folder() -> Option<PathBuf> {
    home_dir().map(|home| home.join("Library/Application Support/Hermes/snapshots"))
}

/// When a snapshot was taken, in Unix milliseconds: from the name [`create`]
/// gave it, which survives being copied, or else from the file's own time.
pub fn taken_at_ms(path: &Path) -> io::Result<i64> {
    let named = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("chat-")?.strip_suffix(".db"))
        .and_then(|stamp| NaiveDateTime::parse_from_str(stamp, "%Y%m%dT%H%M%S%.3fZ").ok());
    if let Some(time) = named {
        return Ok(time.and_utc().timestamp_millis());
    }
    let modified = fs::metadata(path)?.modified()?;
    Ok(DateTime::<Utc>::from(modified).timestamp_millis())
}

/// Copy the Messages database at `source` as it is right now.
///
/// `on_progress` is called after each part of the copy. The file only appears
/// under its final name once it is complete and has passed SQLite's check.
pub fn create(
    source: &Path,
    destination: &Destination,
    mut on_progress: impl FnMut(Progress),
) -> Result<Snapshot, SnapshotError> {
    let src = source::connect(source).map_err(SnapshotError::Access)?;

    // The first read inside the transaction fixes the moment we copy.
    let tx = src.unchecked_transaction()?;
    let page_size: u32 = tx.query_row("PRAGMA page_size", [], |r| r.get(0))?;
    let page_count: u32 = tx.query_row("PRAGMA page_count", [], |r| r.get(0))?;
    let (taken_at_ms, stamp): (i64, String) = tx.query_row(
        "SELECT CAST(round(unixepoch('now', 'subsec') * 1000) AS INTEGER),
                strftime('%Y%m%dT%H%M%fZ', 'now')
         FROM (SELECT count(*) FROM sqlite_schema)",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let bytes = |pages: u32| u64::from(pages) * u64::from(page_size);
    let source_size_bytes = bytes(page_count);

    let (folder, name) = match destination {
        Destination::Folder(folder) => (folder.as_path(), format!("chat-{stamp}.db").into()),
        Destination::File(file) => {
            let name = file.file_name().ok_or_else(|| {
                let err = io::Error::new(io::ErrorKind::InvalidInput, "not a file name");
                SnapshotError::Io(file.clone(), err)
            })?;
            let folder = match file.parent() {
                Some(parent) if !parent.as_os_str().is_empty() => parent,
                _ => Path::new("."),
            };
            (folder, name.to_os_string())
        }
    };
    let in_folder = |err| SnapshotError::Io(folder.to_path_buf(), err);
    // Before creating anything, and again on the folder we really ended up with.
    // The name counts too: a file called Messages would be in Messages' way.
    refuse_messages_folder(&folder.join(&name))?;
    if let Destination::Folder(folder) = destination {
        prepare_folder(folder).map_err(in_folder)?;
    }
    // From here on, a symlink on the way can't be pointed somewhere else.
    let folder = &folder.canonicalize().map_err(in_folder)?;
    refuse_messages_folder(folder)?;
    refuse_staging_folder(folder)?;
    let path = folder.join(name);
    refuse_existing(&path)?;

    let available =
        available_space(folder).map_err(|err| SnapshotError::Io(folder.clone(), err.into()))?;
    if available < source_size_bytes {
        return Err(SnapshotError::NotEnoughSpace {
            needed: source_size_bytes,
            available,
        });
    }

    let staging =
        Staging::create(folder, &stamp).map_err(|err| SnapshotError::Io(folder.clone(), err))?;
    // Before any messages are in it.
    let excluded_from_backups = exclude_from_backups(&[&staging.path]);

    let mut dst = staging.open()?;
    {
        let backup = Backup::new(&tx, &mut dst)?;
        loop {
            let step = backup.step(PAGES_PER_STEP)?;
            let now = backup.progress();
            on_progress(Progress {
                copied_bytes: bytes((now.pagecount - now.remaining).unsigned_abs()),
                total_bytes: bytes(now.pagecount.unsigned_abs()),
            });
            match step {
                StepResult::Done => break,
                StepResult::More => {}
                // We already hold the read lock and nobody else knows the
                // new file, so waiting wouldn't help.
                _ => {
                    return Err(rusqlite::Error::SqliteFailure(
                        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
                        None,
                    )
                    .into());
                }
            }
        }
    }
    drop(tx);
    close(dst)?;
    finish(staging.open()?)?;
    publish(&staging.path, &path)?;

    Ok(Snapshot {
        path,
        taken_at_ms,
        source_path: source.to_path_buf(),
        source_size_bytes,
        excluded_from_backups,
    })
}

/// Turn the copy into a single self-contained file and check it.
///
/// `chat.db` is in WAL mode and the copy inherits that, so just reading it
/// would create `-wal` and `-shm` files next to it.
pub(crate) fn finish(db: Connection) -> Result<(), SnapshotError> {
    let mode: String = db.query_row("PRAGMA journal_mode = DELETE", [], |r| r.get(0))?;
    if mode != "delete" {
        return Err(SnapshotError::Damaged(format!(
            "it is stuck in {mode} journal mode"
        )));
    }
    let check: String = db.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
    if check != "ok" {
        return Err(SnapshotError::Damaged(check));
    }
    close(db)
}

fn close(db: Connection) -> Result<(), SnapshotError> {
    db.close().map_err(|(_, err)| err.into())
}

/// Start a private place for a database that isn't in use, such as one taken out
/// of an iPhone backup. `folder` must be one that only we use.
pub(crate) fn workspace(folder: &Path) -> Result<Staging, SnapshotError> {
    let io = |err| SnapshotError::Io(folder.to_path_buf(), err);
    refuse_messages_folder(folder)?;
    prepare_folder(folder).map_err(io)?;
    let folder = folder.canonicalize().map_err(io)?;
    refuse_messages_folder(&folder)?;
    let stamp = Utc::now().format("%Y%m%dT%H%M%S%.3fZ").to_string();
    Staging::create(&folder, &stamp).map_err(io)
}

fn refuse_existing(path: &Path) -> Result<(), SnapshotError> {
    // Not `exists`, which says no for a dangling symlink.
    match fs::symlink_metadata(path) {
        Ok(_) => Err(SnapshotError::AlreadyExists(path.to_path_buf())),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(SnapshotError::Io(path.to_path_buf(), err)),
    }
}

/// Give the finished copy its real name, unless something already has it.
fn publish(from: &Path, to: &Path) -> Result<(), SnapshotError> {
    use rustix::{
        fs::{CWD, RenameFlags, renameat_with},
        io::Errno,
    };
    // `fs::rename` would replace a file that appeared since we last looked.
    renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE).map_err(|err| match err {
        Errno::EXIST => SnapshotError::AlreadyExists(to.to_path_buf()),
        err => SnapshotError::Io(to.to_path_buf(), err.into()),
    })
}

/// Keep finished snapshots out of folders that cleanup may remove.
fn refuse_staging_folder(folder: &Path) -> Result<(), SnapshotError> {
    let reserved = folder.components().any(|part| {
        part.as_os_str()
            .to_string_lossy()
            .starts_with(STAGING_PREFIX)
    });
    if reserved {
        let err = io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("folders named {STAGING_PREFIX}* are for unfinished copies"),
        );
        return Err(SnapshotError::Io(folder.to_path_buf(), err));
    }
    Ok(())
}

fn refuse_messages_folder(folder: &Path) -> Result<(), SnapshotError> {
    match in_messages_folder(folder) {
        Ok(false) => Ok(()),
        Ok(true) => Err(SnapshotError::InsideMessagesFolder(folder.to_path_buf())),
        Err(err) => Err(SnapshotError::Io(folder.to_path_buf(), err)),
    }
}

/// Whether `path` is the Messages folder or in it. Hermes never writes there.
pub(crate) fn in_messages_folder(path: &Path) -> io::Result<bool> {
    match source::default_chat_db() {
        Some(db) => is_inside(path, db.parent().unwrap_or(&db)),
        None => Ok(false),
    }
}

/// Whether `folder` is `other` or in it, once symlinks are followed. Neither
/// has to exist.
fn is_inside(folder: &Path, other: &Path) -> io::Result<bool> {
    Ok(resolve(folder)?.starts_with(resolve(other)?))
}

/// Follow symlinks as far as the path exists, and keep the rest as written.
fn resolve(path: &Path) -> io::Result<PathBuf> {
    let path = std::path::absolute(path)?;
    for existing in path.ancestors() {
        match fs::symlink_metadata(existing) {
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err),
        }
        // It's there, so this only fails if we can't follow it, such as a
        // symlink to nothing.
        let real = existing.canonicalize()?;
        let rest = path.strip_prefix(existing).unwrap_or(Path::new(""));
        if rest.components().any(|part| part.as_os_str() == "..") {
            break; // We can't tell where that leads.
        }
        return Ok(real.join(rest));
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        "can't tell where this path leads",
    ))
}

/// Create our snapshots folder, keep others out of it, and remove copies that a
/// killed run left behind.
fn prepare_folder(folder: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)?;
    fs::set_permissions(folder, fs::Permissions::from_mode(0o700))?;

    for entry in fs::read_dir(folder)? {
        match remove_if_dead(&entry?) {
            // Another run is cleaning up too, and got to it first.
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            done => done?,
        }
    }
    Ok(())
}

/// Remove a staging folder whose run is gone. Leaves everything else alone.
fn remove_if_dead(entry: &fs::DirEntry) -> io::Result<()> {
    let name = entry.file_name();
    // Finished snapshots are files, so whatever their name they stay.
    if !name.to_string_lossy().starts_with(STAGING_PREFIX) || !entry.file_type()?.is_dir() {
        return Ok(());
    }
    let modified = entry.metadata()?.modified()?;
    if modified.elapsed().is_ok_and(|age| age > STALE_AFTER) {
        // A run holds the lock for as long as it lives, even if suspended.
        let staging = fs::File::open(entry.path())?;
        if staging.try_lock().is_ok() {
            fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}

pub(crate) fn available_space(folder: &Path) -> rustix::io::Result<u64> {
    let stats = rustix::fs::statvfs(folder)?;
    Ok(stats.f_bavail.saturating_mul(stats.f_frsize))
}

/// Mark files so Time Machine skips them. The mark is on the file itself, so it
/// stays when the file is renamed. Takes a second, and much longer for a folder.
#[cfg(target_os = "macos")]
pub(crate) fn exclude_from_backups(files: &[&Path]) -> bool {
    use std::process::{Command, Stdio};
    let running: Vec<_> = files
        .iter()
        .map(|file| {
            Command::new("/usr/bin/tmutil")
                .arg("addexclusion")
                .arg(file)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
        })
        .collect();
    // Wait for every one, even if another has failed.
    running
        .into_iter()
        .filter_map(|started| started.ok()?.wait().ok())
        .filter(|status| status.success())
        .count()
        == files.len()
}

/// There is no Time Machine elsewhere.
#[cfg(not(target_os = "macos"))]
pub(crate) fn exclude_from_backups(_: &[&Path]) -> bool {
    true
}

/// The copy while it is being made: a file in a private folder of its own, next
/// to where it will end up. SQLite's side files land in there too, so dropping
/// this cleans up everything of ours and nothing else.
pub(crate) struct Staging {
    pub(crate) folder: PathBuf,
    pub(crate) path: PathBuf,
    /// Our file, kept open so we can tell if the path stops leading to it.
    pub(crate) file: fs::File,
    /// The folder, locked so that other runs know this one is alive. Not the
    /// file, because SQLite has its own locks on that.
    _lock: fs::File,
}

impl Staging {
    fn create(parent: &Path, stamp: &str) -> io::Result<Self> {
        // Two copies can start in the same process and the same millisecond.
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let folder = parent.join(format!(
            "{STAGING_PREFIX}{stamp}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&folder)?;
        let path = folder.join("chat.db");
        let start = || {
            let lock = fs::File::open(&folder)?;
            match lock.try_lock() {
                Ok(()) => {}
                // Cleanup got here first and is removing the folder.
                Err(fs::TryLockError::WouldBlock) => {
                    return Err(io::ErrorKind::WouldBlock.into());
                }
                // Some network drives can't lock. Only our own folder is ever
                // cleaned up, and there cleanup would need the same lock.
                Err(fs::TryLockError::Error(_)) => {}
            }
            let file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)?;
            Ok((file, lock))
        };
        match start() {
            Ok((file, lock)) => Ok(Self {
                folder,
                path,
                file,
                _lock: lock,
            }),
            Err(err) => {
                let _ = fs::remove_dir_all(&folder);
                Err(err)
            }
        }
    }

    /// Open our file as a database. Never creates one: an empty database would
    /// pass every later check. Fails if the path leads to another file, which
    /// someone else who can write to the parent folder could arrange.
    pub(crate) fn open(&self) -> Result<Connection, SnapshotError> {
        let db = Connection::open_with_flags(
            &self.path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        let io = |err| SnapshotError::Io(self.path.clone(), err);
        let ours = self.file.metadata().map_err(io)?;
        let there = fs::symlink_metadata(&self.path).map_err(io)?;
        if (ours.dev(), ours.ino()) != (there.dev(), there.ino()) {
            return Err(SnapshotError::Replaced(self.path.clone()));
        }
        Ok(db)
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.folder);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;
    use tempfile::TempDir;

    const ROWS: i64 = 1000;

    /// A made-up source in WAL mode, a few steps long. The connection stays
    /// open, as Messages' does, so the rows are still in the `-wal` file.
    fn fake_source(dir: &TempDir) -> (PathBuf, Connection) {
        let path = dir.path().join("chat.db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(&format!(
            "PRAGMA journal_mode = WAL;
             PRAGMA wal_autocheckpoint = 0;
             CREATE TABLE message (ROWID INTEGER PRIMARY KEY, body BLOB);
             WITH RECURSIVE n (i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {ROWS})
             INSERT INTO message SELECT i, randomblob(4000) FROM n;"
        ))
        .unwrap();
        (path, db)
    }

    fn count(path: &Path) -> i64 {
        Connection::open(path)
            .unwrap()
            .query_row("SELECT count(*) FROM message", [], |r| r.get(0))
            .unwrap()
    }

    fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(folder)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn copies_rows_still_in_the_wal_into_one_private_file() {
        let dir = TempDir::new().unwrap();
        let (source, _db) = fake_source(&dir);
        let folder = dir.path().join("Hermes/snapshots");

        let made = create(&source, &Destination::Folder(folder.clone()), |_| {}).unwrap();

        assert_eq!(count(&made.path), ROWS);
        assert_eq!(
            made.source_size_bytes,
            fs::metadata(&made.path).unwrap().len()
        );
        assert!(made.taken_at_ms > 1_700_000_000_000);
        assert_eq!(made.source_path, source);
        // Reading it left no -wal or -shm behind, and no partial file remains.
        assert_eq!(
            names(&folder),
            [made.path.file_name().unwrap().to_str().unwrap()]
        );
        assert_eq!(mode(&made.path), 0o600);
        assert_eq!(mode(&folder), 0o700);
    }

    #[test]
    fn writes_during_the_copy_neither_show_up_nor_restart_it() {
        let dir = TempDir::new().unwrap();
        let (source, writer) = fake_source(&dir);
        let out = dir.path().join("out.db");

        let mut seen: Vec<Progress> = Vec::new();
        create(&source, &Destination::File(out.clone()), |now| {
            seen.push(now);
            writer
                .execute_batch(
                    "INSERT INTO message (body) VALUES (randomblob(4000));
                     UPDATE message SET body = NULL;",
                )
                .unwrap();
        })
        .unwrap();

        assert!(seen.len() > 2, "the copy should take several steps");
        assert!(
            seen.windows(2)
                .all(|w| w[0].copied_bytes < w[1].copied_bytes
                    && w[0].total_bytes == w[1].total_bytes)
        );
        let last = seen.last().unwrap();
        assert_eq!(last.copied_bytes, last.total_bytes);

        assert_eq!(count(&source), ROWS + seen.len() as i64);
        assert_eq!(count(&out), ROWS);
        let emptied: i64 = Connection::open(&out)
            .unwrap()
            .query_row("SELECT count(*) FROM message WHERE body IS NULL", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(emptied, 0);
    }

    #[test]
    fn never_overwrites() {
        let dir = TempDir::new().unwrap();
        let (source, _db) = fake_source(&dir);
        let out = dir.path().join("out.db");
        fs::write(&out, "mine").unwrap();

        for taken in [&out, &source] {
            assert!(matches!(
                create(&source, &Destination::File(taken.clone()), |_| {}),
                Err(SnapshotError::AlreadyExists(_))
            ));
        }
        assert_eq!(fs::read(&out).unwrap(), b"mine");
    }

    #[test]
    fn an_interrupted_copy_leaves_nothing() {
        let dir = TempDir::new().unwrap();
        let (source, _db) = fake_source(&dir);
        let folder = dir.path().join("snapshots");

        let result = std::panic::catch_unwind(|| {
            create(&source, &Destination::Folder(folder.clone()), |_| {
                panic!("stop")
            })
        });

        assert!(result.is_err());
        assert!(names(&folder).is_empty());
    }

    #[test]
    fn a_damaged_copy_is_reported() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("copy.db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE message (ROWID INTEGER PRIMARY KEY, body TEXT);
             CREATE INDEX by_body ON message (body);
             INSERT INTO message (body) VALUES ('a'), ('b');",
        )
        .unwrap();
        let root: u64 = db
            .query_row(
                "SELECT rootpage FROM sqlite_schema WHERE name = 'message'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
            .unsigned_abs();
        let page_size: u64 = db
            .query_row("PRAGMA page_size", [], |r| r.get::<_, i64>(0))
            .unwrap()
            .unsigned_abs();
        drop(db);
        finish(Connection::open(&path).unwrap()).unwrap();

        let mut bytes = fs::read(&path).unwrap();
        let start = usize::try_from((root - 1) * page_size).unwrap();
        bytes[start..start + 100].fill(0xff);
        fs::write(&path, bytes).unwrap();

        assert!(finish(Connection::open(&path).unwrap()).is_err());
    }

    #[test]
    fn clears_only_what_a_dead_run_left() {
        let dir = TempDir::new().unwrap();
        let (source, _db) = fake_source(&dir);
        let folder = dir.path().join("snapshots");
        fs::create_dir(&folder).unwrap();
        let long_ago = SystemTime::now() - 2 * STALE_AFTER;
        let staging = |name: &str| {
            let path = folder.join(name);
            fs::create_dir(&path).unwrap();
            fs::write(path.join("chat.db"), "partial").unwrap();
            fs::File::open(path).unwrap()
        };
        staging(".hermes-partial-dead")
            .set_modified(long_ago)
            .unwrap();
        staging(".hermes-partial-new");
        let suspended = staging(".hermes-partial-suspended");
        suspended.set_modified(long_ago).unwrap();
        suspended.try_lock().unwrap();
        // A finished snapshot, named by someone unlucky.
        fs::File::create(folder.join(".hermes-partial-kept.db"))
            .unwrap()
            .set_modified(long_ago)
            .unwrap();

        let made = create(&source, &Destination::Folder(folder.clone()), |_| {}).unwrap();

        assert_eq!(
            names(&folder),
            [
                ".hermes-partial-kept.db",
                ".hermes-partial-new",
                ".hermes-partial-suspended",
                made.path.file_name().unwrap().to_str().unwrap(),
            ]
        );
    }

    #[test]
    fn copies_started_at_the_same_moment_do_not_clash() {
        let dir = TempDir::new().unwrap();
        let first = Staging::create(dir.path(), "now").unwrap();
        let second = Staging::create(dir.path(), "now").unwrap();
        assert_ne!(first.path, second.path);
    }

    #[test]
    fn a_leftover_another_run_removed_is_not_found() {
        let dir = TempDir::new().unwrap();
        let folder = dir.path().join(".hermes-partial-dead");
        fs::create_dir(&folder).unwrap();
        let entry = fs::read_dir(dir.path()).unwrap().next().unwrap().unwrap();
        fs::remove_dir(&folder).unwrap();
        assert_eq!(
            remove_if_dead(&entry).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn a_live_run_holds_its_lock() {
        let dir = TempDir::new().unwrap();
        let staging = Staging::create(dir.path(), "now").unwrap();
        assert!(fs::File::open(&staging.folder).unwrap().try_lock().is_err());
    }

    #[test]
    fn a_copy_that_was_removed_or_replaced_is_not_used() {
        let dir = TempDir::new().unwrap();
        let staging = Staging::create(dir.path(), "now").unwrap();
        staging.open().unwrap();

        fs::remove_file(&staging.path).unwrap();
        assert!(staging.open().is_err());
        assert!(!staging.path.exists(), "it must not be created again");

        let other = dir.path().join("other.db");
        fs::write(&other, "").unwrap();
        std::os::unix::fs::symlink(&other, &staging.path).unwrap();
        assert!(matches!(staging.open(), Err(SnapshotError::Replaced(_))));
    }

    #[test]
    fn a_file_that_appears_during_the_copy_is_kept() {
        let dir = TempDir::new().unwrap();
        let (from, to) = (dir.path().join("from"), dir.path().join("to"));
        fs::write(&from, "copy").unwrap();
        fs::write(&to, "mine").unwrap();
        assert!(matches!(
            publish(&from, &to),
            Err(SnapshotError::AlreadyExists(_))
        ));
        assert_eq!(fs::read(&to).unwrap(), b"mine");
    }

    #[test]
    fn recognizes_a_protected_folder_that_does_not_exist_yet() {
        let dir = TempDir::new().unwrap();
        let protected = dir.path().join("Library/Messages");
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(dir.path(), &link).unwrap();

        assert!(is_inside(&protected, &protected).unwrap());
        assert!(is_inside(&protected.join("a/b"), &protected).unwrap());
        assert!(is_inside(&link.join("Library/Messages/a"), &protected).unwrap());
        assert!(!is_inside(&dir.path().join("Library/Other"), &protected).unwrap());
        assert!(is_inside(&dir.path().join("new/../Library/Messages"), &protected).is_err());

        // A link to nothing could lead to the very folder we'd create.
        let target = dir.path().join("target");
        let dangling = dir.path().join("dangling");
        std::os::unix::fs::symlink(&target, &dangling).unwrap();
        assert!(is_inside(&target.join("snapshots"), &dangling).is_err());
    }

    #[test]
    fn refuses_to_finish_in_a_folder_cleanup_may_remove() {
        let dir = TempDir::new().unwrap();
        let (source, _db) = fake_source(&dir);
        let folder = dir.path().join(".hermes-partial-keep");
        fs::create_dir(&folder).unwrap();
        assert!(create(&source, &Destination::File(folder.join("out.db")), |_| {}).is_err());
        assert!(names(&folder).is_empty());
    }

    #[test]
    fn missing_source_is_an_access_error() {
        let dir = TempDir::new().unwrap();
        let folder = dir.path().join("snapshots");
        assert!(matches!(
            create(
                &dir.path().join("chat.db"),
                &Destination::Folder(folder.clone()),
                |_| {}
            ),
            Err(SnapshotError::Access(AccessError::Missing))
        ));
        assert!(!folder.exists());
    }
}
