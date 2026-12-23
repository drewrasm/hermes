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
    ffi::OsString,
    fmt, fs, io,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

use imessage_database::rusqlite::{
    self, Connection,
    backup::{Backup, StepResult},
};

use crate::source::{self, AccessError, format_file_size};

/// Pages copied between progress reports: 1 MB at SQLite's usual page size.
const PAGES_PER_STEP: i32 = 256;

/// Unfinished copies older than this were left by a run that was killed.
const STALE_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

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
    /// cleared of old unfinished copies. The file is named after the time.
    Folder(PathBuf),
    /// Exactly this file. It must not exist yet, and its folder must.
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

    let path = match destination {
        Destination::Folder(folder) => folder.join(format!("chat-{stamp}.db")),
        Destination::File(file) => file.clone(),
    };
    let folder = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    refuse_messages_folder(&path, folder)?;
    if let Destination::Folder(folder) = destination {
        prepare_folder(folder).map_err(|err| SnapshotError::Io(folder.clone(), err))?;
    }
    refuse_existing(&path)?;

    let available = available_space(folder)
        .map_err(|err| SnapshotError::Io(folder.to_path_buf(), err.into()))?;
    if available < source_size_bytes {
        return Err(SnapshotError::NotEnoughSpace {
            needed: source_size_bytes,
            available,
        });
    }

    let partial =
        Partial::create(&path).map_err(|err| SnapshotError::Io(folder.to_path_buf(), err))?;
    // Before any messages are in it.
    let excluded_from_backups = exclude_from_backups(&partial.0);

    let mut dst = Connection::open(&partial.0)?;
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
    finish(&partial.0)?;

    refuse_existing(&path)?;
    fs::rename(&partial.0, &path).map_err(|err| SnapshotError::Io(path.clone(), err))?;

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
fn finish(path: &Path) -> Result<(), SnapshotError> {
    let db = Connection::open(path)?;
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

fn refuse_existing(path: &Path) -> Result<(), SnapshotError> {
    // Not `exists`, which says no for a dangling symlink.
    match fs::symlink_metadata(path) {
        Ok(_) => Err(SnapshotError::AlreadyExists(path.to_path_buf())),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(SnapshotError::Io(path.to_path_buf(), err)),
    }
}

fn refuse_messages_folder(path: &Path, folder: &Path) -> Result<(), SnapshotError> {
    let messages = source::default_chat_db().and_then(|db| db.parent()?.canonicalize().ok());
    // The folder may not exist yet, so look at the closest one that does.
    let real = folder.ancestors().find_map(|dir| dir.canonicalize().ok());
    match (messages, real) {
        (Some(messages), Some(real)) if real.starts_with(&messages) => {
            Err(SnapshotError::InsideMessagesFolder(path.to_path_buf()))
        }
        _ => Ok(()),
    }
}

/// Create our snapshots folder, keep others out of it, and remove unfinished
/// copies left by a run that was killed.
fn prepare_folder(folder: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)?;
    fs::set_permissions(folder, fs::Permissions::from_mode(0o700))?;

    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let ours = name.starts_with(".chat-") && name.contains(".db.partial");
        let old = || {
            let modified = entry.metadata().and_then(|meta| meta.modified());
            modified.is_ok_and(|at| at.elapsed().is_ok_and(|age| age > STALE_AFTER))
        };
        if ours && old() {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

fn available_space(folder: &Path) -> rustix::io::Result<u64> {
    let stats = rustix::fs::statvfs(folder)?;
    Ok(stats.f_bavail.saturating_mul(stats.f_frsize))
}

/// Mark a file so Time Machine skips it. The mark is on the file itself, so it
/// stays when the file is renamed.
#[cfg(target_os = "macos")]
fn exclude_from_backups(path: &Path) -> bool {
    // tmutil reads a relative path that starts with "-" as an option.
    let Ok(path) = std::path::absolute(path) else {
        return false;
    };
    std::process::Command::new("/usr/bin/tmutil")
        .arg("addexclusion")
        .arg(path)
        .output()
        .is_ok_and(|out| out.status.success())
}

/// There is no Time Machine elsewhere.
#[cfg(not(target_os = "macos"))]
fn exclude_from_backups(_: &Path) -> bool {
    true
}

/// The copy while it is being made, next to where it will end up. Dropping it
/// removes whatever is still under the temporary name.
struct Partial(PathBuf);

impl Partial {
    fn create(path: &Path) -> io::Result<Self> {
        let name = path
            .file_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "not a file name"))?;
        let mut hidden = OsString::from(".");
        hidden.push(name);
        hidden.push(".partial");
        let partial = path.with_file_name(hidden);
        // Private from the start. SQLite gives its side files the same mode.
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&partial)?;
        Ok(Self(partial))
    }
}

impl Drop for Partial {
    fn drop(&mut self) {
        for suffix in ["", "-journal", "-wal", "-shm"] {
            let mut file = self.0.clone().into_os_string();
            file.push(suffix);
            // Already gone if the snapshot was finished.
            let _ = fs::remove_file(file);
        }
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
        finish(&path).unwrap();

        let mut bytes = fs::read(&path).unwrap();
        let start = usize::try_from((root - 1) * page_size).unwrap();
        bytes[start..start + 100].fill(0xff);
        fs::write(&path, bytes).unwrap();

        assert!(finish(&path).is_err());
    }

    #[test]
    fn clears_only_old_unfinished_copies() {
        let dir = TempDir::new().unwrap();
        let (source, _db) = fake_source(&dir);
        let folder = dir.path().join("snapshots");
        fs::create_dir(&folder).unwrap();
        let long_ago = SystemTime::now() - 2 * STALE_AFTER;
        for (name, old) in [
            (".chat-1.db.partial", true),
            (".chat-1.db.partial-journal", true),
            (".chat-2.db.partial", false),
            ("chat-3.db", true),
        ] {
            let file = fs::File::create(folder.join(name)).unwrap();
            if old {
                file.set_modified(long_ago).unwrap();
            }
        }

        create(&source, &Destination::Folder(folder.clone()), |_| {}).unwrap();

        let left = names(&folder);
        assert_eq!(left.len(), 3, "{left:?}");
        assert!(left.contains(&".chat-2.db.partial".into()));
        assert!(left.contains(&"chat-3.db".into()));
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
