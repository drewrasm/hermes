//! The archive: a folder the user chose, holding the Hermes database and
//! the attachment files.

use std::{
    fmt, fs, io,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

use imessage_database::rusqlite::{self, Connection, OpenFlags};

use crate::{
    schema::{self, SchemaError},
    snapshot::in_messages_folder,
};

/// Name of the Hermes database in the archive folder.
pub const DATABASE_NAME: &str = "hermes.db";
/// Name of the folder in the archive with the attachment files.
pub(crate) const BLOBS_NAME: &str = "blobs";

/// Where the file with this SHA-256 is kept.
pub(crate) fn blob_path(folder: &Path, sha256: &str, extension: Option<&str>) -> PathBuf {
    let path = folder.join(BLOBS_NAME).join(&sha256[..2]).join(sha256);
    match extension {
        Some(extension) => path.with_extension(extension),
        None => path,
    }
}

/// An open archive. Only one can be open for writing at a time. To show what is
/// in it while another Hermes may be writing, use [`crate::read::Reader`].
#[derive(Debug)]
pub struct Archive {
    pub(crate) db: Connection,
    folder: PathBuf,
    private: bool,
    writes: bool,
    /// The folder, locked for as long as this is open.
    _lock: fs::File,
}

/// Why an archive could not be opened or created.
#[derive(Debug)]
pub enum ArchiveError {
    /// Hermes never writes to the Messages folder.
    InsideMessagesFolder(PathBuf),
    /// The folder has things in it, but no Hermes database.
    NotAnArchive(PathBuf),
    /// We were asked to look at an archive, and there is none here.
    Missing(PathBuf),
    /// Another Hermes is writing to it.
    Busy(PathBuf),
    /// We only create the last folder of the path. A missing parent is more
    /// likely a typo or an external drive that isn't connected.
    NoParent(PathBuf),
    Schema(SchemaError),
    Io(PathBuf, io::Error),
}

impl From<rusqlite::Error> for ArchiveError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Schema(err.into())
    }
}

impl From<SchemaError> for ArchiveError {
    fn from(err: SchemaError) -> Self {
        Self::Schema(err)
    }
}

impl fmt::Display for ArchiveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InsideMessagesFolder(path) => write!(
                f,
                "{} is in the Messages folder, which Hermes never writes to",
                path.display()
            ),
            Self::NotAnArchive(path) => write!(
                f,
                "{} isn't empty and isn't a Hermes archive; choose an empty or new folder",
                path.display()
            ),
            Self::Missing(path) => {
                write!(f, "there is no Hermes archive in {}", path.display())
            }
            Self::Busy(path) => {
                write!(f, "another Hermes is already using {}", path.display())
            }
            Self::NoParent(path) => write!(
                f,
                "the folder that would contain {} doesn't exist",
                path.display()
            ),
            Self::Schema(err) => write!(f, "{err}"),
            Self::Io(path, err) => write!(f, "{}: {err}", path.display()),
        }
    }
}

impl std::error::Error for ArchiveError {}

impl Archive {
    /// Open the archive in `folder`, creating it if the folder is new or empty.
    pub fn open(folder: &Path) -> Result<Self, ArchiveError> {
        let io = |err| ArchiveError::Io(folder.to_path_buf(), err);
        let refuse_messages = |path: &Path| match in_messages_folder(path) {
            Ok(false) => Ok(()),
            Ok(true) => Err(ArchiveError::InsideMessagesFolder(path.to_path_buf())),
            Err(err) => Err(ArchiveError::Io(path.to_path_buf(), err)),
        };
        refuse_messages(folder)?;
        match fs::DirBuilder::new().mode(0o700).create(folder) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(ArchiveError::NoParent(folder.to_path_buf()));
            }
            Err(err) => return Err(io(err)),
        }
        // From here on, a symlink on the way can't be pointed somewhere else.
        let folder = folder.canonicalize().map_err(io)?;
        refuse_messages(&folder)?;
        let (lock, locked) = lock_folder(&folder)?;

        let path = folder.join(DATABASE_NAME);
        if !path.try_exists().map_err(io)? {
            for entry in fs::read_dir(&folder).map_err(io)? {
                // Finder leaves this in any folder it has shown.
                if entry.map_err(io)?.file_name() != ".DS_Store" {
                    return Err(ArchiveError::NotAnArchive(folder));
                }
            }
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
                .map_err(io)?;
        }
        let mut db = open_database(&folder, locked)?;
        schema::migrate(&mut db)?;
        set_journal(&db, locked).map_err(|err| busy_or(&folder, err))?;

        // Only once we know it's ours. Drives formatted for Windows have no
        // permissions to set, so look at the result instead of trusting it.
        let _ = fs::set_permissions(&folder, fs::Permissions::from_mode(0o700));
        Self::opened(db, folder, lock, true)
    }

    /// Open an archive only to check it. Never creates or upgrades one, or
    /// changes the messages and files in it, but keeps others from writing to it while it
    /// is open. SQLite may still undo what an interrupted run left half done.
    pub fn open_to_read(folder: &Path) -> Result<Self, ArchiveError> {
        let found = find(folder)?;
        let (lock, locked) = lock_folder(&found)?;
        // Not opened read-only: SQLite may first have to undo what a killed run
        // left half done.
        let db = open_database(&found, locked)?;
        schema::require_current(&db)?;
        db.pragma_update(None, "query_only", true)?;
        Self::opened(db, found, lock, false)
    }

    fn opened(
        db: Connection,
        folder: PathBuf,
        lock: fs::File,
        writes: bool,
    ) -> Result<Self, ArchiveError> {
        db.set_prepared_statement_cache_capacity(128);
        let mode = fs::metadata(&folder)
            .map_err(|err| ArchiveError::Io(folder.clone(), err))?
            .permissions()
            .mode();
        Ok(Self {
            db,
            folder,
            private: mode & 0o077 == 0,
            writes,
            _lock: lock,
        })
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// False if other users of this Mac may be able to read the archive.
    pub fn is_private(&self) -> bool {
        self.private
    }
}

impl Drop for Archive {
    /// A reader can get in the way of an earlier try, so do it on the way out
    /// too. If this one fails as well, the next writer does it.
    fn drop(&mut self) {
        if self.writes {
            let _ = empty_wal(&self.db);
        }
    }
}

/// Move everything in the `-wal` file into the database and empty it. Content
/// that was removed would otherwise stay in there. Waits a few seconds for
/// readers, and returns false if one was still busy.
pub(crate) fn empty_wal(db: &Connection) -> rusqlite::Result<bool> {
    db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
        Ok(row.get::<_, i64>(0)? == 0)
    })
}

/// The real path of the archive in `folder`, once we know there is one.
fn find(folder: &Path) -> Result<PathBuf, ArchiveError> {
    let missing = || ArchiveError::Missing(folder.to_path_buf());
    let io = |err: io::Error| match err.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => missing(),
        _ => ArchiveError::Io(folder.to_path_buf(), err),
    };
    let found = folder.canonicalize().map_err(io)?;
    if in_messages_folder(&found).map_err(io)? {
        return Err(ArchiveError::InsideMessagesFolder(found));
    }
    let database = found.join(DATABASE_NAME);
    if !database.try_exists().map_err(io)? {
        return Err(missing());
    }
    // SQLite could change the file just by opening it.
    schema::check_header(&database).map_err(|err| match err {
        SchemaError::Io(err) => ArchiveError::Io(database, err),
        err => err.into(),
    })?;
    Ok(found)
}

/// Open the database to read while another Hermes may be writing to it. Returns
/// the archive's real path too.
pub(crate) fn open_shared(folder: &Path) -> Result<(Connection, PathBuf), ArchiveError> {
    let folder = find(folder)?;
    // Not opened read-only, for the same reason as in `open_to_read`, and because
    // even a reader keeps notes in WAL mode.
    let db = open_database(&folder, true)?;
    schema::require_current(&db).map_err(|err| match err {
        SchemaError::Sqlite(err) => busy_or(&folder, err),
        err => err.into(),
    })?;
    db.pragma_update(None, "query_only", true)?;
    Ok((db, folder))
}

/// Tell "someone else is using it" from other trouble with the database.
pub(crate) fn busy_or(folder: &Path, err: rusqlite::Error) -> ArchiveError {
    match err.sqlite_error_code() {
        Some(rusqlite::ErrorCode::DatabaseBusy) => ArchiveError::Busy(folder.to_path_buf()),
        _ => err.into(),
    }
}

/// With a write-ahead log, others can read the last finished state while we
/// write. It needs shared memory, which doesn't work on a network drive, so a
/// drive that can't lock its folder doesn't get one.
fn set_journal(db: &Connection, folder_locked: bool) -> rusqlite::Result<()> {
    let mode = if folder_locked { "wal" } else { "delete" };
    // SQLite answers with the mode it is in now, which may still be the old one
    // if this drive can't do it. That is safe, only less convenient.
    db.query_row(&format!("PRAGMA journal_mode = {mode}"), [], |_| Ok(()))
}

/// Lock the folder, or return false if this drive can't do that, as some network
/// drives can't.
fn lock_folder(folder: &Path) -> Result<(fs::File, bool), ArchiveError> {
    let lock = fs::File::open(folder).map_err(|err| ArchiveError::Io(folder.to_path_buf(), err))?;
    let locked = match lock.try_lock() {
        Ok(()) => true,
        Err(fs::TryLockError::WouldBlock) => {
            return Err(ArchiveError::Busy(folder.to_path_buf()));
        }
        Err(fs::TryLockError::Error(_)) => false,
    };
    Ok((lock, locked))
}

fn open_database(folder: &Path, folder_locked: bool) -> Result<Connection, ArchiveError> {
    let db = Connection::open_with_flags(
        folder.join(DATABASE_NAME),
        // Following a link could write outside the folder we checked.
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    schema::configure(&db)?;
    if !folder_locked {
        lock_database(&db).map_err(|err| busy_or(folder, err))?;
    }
    Ok(db)
}

/// Keep everyone else out of the database until it is closed, which also guards
/// the attachment files. SQLite has ways to lock where the system can't.
fn lock_database(db: &Connection) -> rusqlite::Result<()> {
    db.pragma_update(None, "locking_mode", "exclusive")?;
    // It only takes the lock with the next transaction.
    db.execute_batch("BEGIN EXCLUSIVE; COMMIT;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_locked_database_stays_locked() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DATABASE_NAME);
        let (first, second) = (
            Connection::open(&path).unwrap(),
            Connection::open(&path).unwrap(),
        );
        second.pragma_update(None, "busy_timeout", 0).unwrap();
        lock_database(&first).unwrap();
        first.execute_batch("CREATE TABLE t (x)").unwrap();
        let err = lock_database(&second).unwrap_err();
        assert_eq!(
            err.sqlite_error_code(),
            Some(rusqlite::ErrorCode::DatabaseBusy)
        );
        drop(first);
        lock_database(&second).unwrap();
    }

    #[test]
    fn creates_a_private_archive_and_opens_it_again() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("archive");
        let archive = Archive::open(&folder).unwrap();
        assert!(archive.is_private());
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&folder), 0o700);
        assert_eq!(mode(&folder.join(DATABASE_NAME)), 0o600);
        drop(archive);
        Archive::open(&folder).unwrap();
    }

    #[test]
    fn only_one_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        let _open = Archive::open(dir.path()).unwrap();
        assert!(matches!(
            Archive::open(dir.path()),
            Err(ArchiveError::Busy(_))
        ));
    }

    #[test]
    fn leaves_other_folders_alone() {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(dir.path().join("notes.txt"), "mine").unwrap();
        assert!(matches!(
            Archive::open(dir.path()),
            Err(ArchiveError::NotAnArchive(_))
        ));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        let mode = fs::metadata(dir.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
    }

    /// A drive that can't lock folders gets no `-wal` file, even if the archive
    /// was moved there from one that can.
    #[test]
    fn a_drive_without_locks_does_not_use_wal() {
        let dir = tempfile::tempdir().unwrap();
        // The temporary folder is behind a link on a Mac.
        let folder = dir.path().canonicalize().unwrap();
        drop(Archive::open(&folder).unwrap());
        let mode = |db: &Connection| -> String {
            db.query_row("PRAGMA journal_mode", [], |r| r.get(0))
                .unwrap()
        };
        let db = open_database(&folder, true).unwrap();
        assert_eq!(mode(&db), "wal");
        drop(db);

        let db = open_database(&folder, false).unwrap();
        set_journal(&db, false).unwrap();
        assert_eq!(mode(&db), "delete");
        // Nobody can read in the meantime, and they are told why.
        let other = Connection::open(folder.join(DATABASE_NAME)).unwrap();
        other.pragma_update(None, "busy_timeout", 0).unwrap();
        let err = schema::current_version(&other).unwrap_err();
        let SchemaError::Sqlite(err) = err else {
            panic!("{err}")
        };
        assert!(matches!(busy_or(&folder, err), ArchiveError::Busy(_)));
    }

    /// Such as an external drive that isn't connected.
    #[test]
    fn does_not_create_missing_parents() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("drive/archive");
        assert!(matches!(
            Archive::open(&folder),
            Err(ArchiveError::NoParent(_))
        ));
        assert!(!dir.path().join("drive").exists());
    }

    #[test]
    fn does_not_follow_a_link_out_of_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let (real, linked) = (dir.path().join("real"), dir.path().join("linked"));
        drop(Archive::open(&real).unwrap());
        fs::create_dir(&linked).unwrap();
        std::os::unix::fs::symlink(real.join(DATABASE_NAME), linked.join(DATABASE_NAME)).unwrap();
        assert!(matches!(
            Archive::open(&linked),
            Err(ArchiveError::Schema(_))
        ));
    }

    #[test]
    fn refuses_a_database_that_is_not_ours() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DATABASE_NAME);
        Connection::open(&path)
            .unwrap()
            .execute_batch("CREATE TABLE message (guid TEXT)")
            .unwrap();
        assert!(matches!(
            Archive::open(dir.path()),
            Err(ArchiveError::Schema(SchemaError::NotHermes))
        ));
    }

    #[test]
    fn refuses_the_messages_folder() {
        let messages = crate::source::default_chat_db().unwrap();
        let folder = messages.with_file_name("hermes-test-must-not-exist");
        assert!(matches!(
            Archive::open(&folder),
            Err(ArchiveError::InsideMessagesFolder(_) | ArchiveError::Io(..))
        ));
        assert!(!folder.exists());
    }

    #[test]
    fn looking_never_creates_or_changes_anything() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("archive");
        let missing =
            |folder: &Path| matches!(Archive::open_to_read(folder), Err(ArchiveError::Missing(_)));
        assert!(missing(&folder));
        assert!(!folder.exists());
        fs::create_dir(&folder).unwrap();
        assert!(missing(&folder));
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);

        // Left by a run that was killed before it got anywhere.
        fs::write(folder.join(DATABASE_NAME), "").unwrap();
        assert!(matches!(
            Archive::open_to_read(&folder),
            Err(ArchiveError::Schema(SchemaError::OutOfDate))
        ));
        assert_eq!(fs::metadata(folder.join(DATABASE_NAME)).unwrap().len(), 0);

        // Someone else's.
        let other = folder.join(DATABASE_NAME);
        Connection::open(&other)
            .unwrap()
            .execute_batch("CREATE TABLE t (a)")
            .unwrap();
        for content in [fs::read(&other).unwrap(), b"not a database".to_vec()] {
            fs::write(&other, &content).unwrap();
            assert!(matches!(
                Archive::open_to_read(&folder),
                Err(ArchiveError::Schema(SchemaError::NotHermes))
            ));
            assert_eq!(fs::read(&other).unwrap(), content);
        }
        fs::remove_file(&other).unwrap();

        drop(Archive::open(&folder).unwrap());
        let archive = Archive::open_to_read(&folder).unwrap();
        assert!(matches!(Archive::open(&folder), Err(ArchiveError::Busy(_))));
        assert!(archive.db.execute("DELETE FROM source", []).is_err());
    }
}
