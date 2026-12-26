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

/// An open archive. Only one can be open for writing at a time.
#[derive(Debug)]
pub struct Archive {
    pub(crate) db: Connection,
    folder: PathBuf,
    private: bool,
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

        let lock = fs::File::open(&folder).map_err(io)?;
        let locked = match lock.try_lock() {
            Ok(()) => true,
            Err(fs::TryLockError::WouldBlock) => return Err(ArchiveError::Busy(folder)),
            // Some network drives can't.
            Err(fs::TryLockError::Error(_)) => false,
        };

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
        let mut db = Connection::open_with_flags(
            &path,
            // Following a link could write outside the folder we checked.
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        schema::configure(&db)?;
        if !locked {
            lock_database(&db).map_err(|err| match err.sqlite_error_code() {
                Some(rusqlite::ErrorCode::DatabaseBusy) => ArchiveError::Busy(folder.clone()),
                _ => err.into(),
            })?;
        }
        schema::migrate(&mut db)?;
        db.set_prepared_statement_cache_capacity(128);

        // Only once we know it's ours. Drives formatted for Windows have no
        // permissions to set, so look at the result instead of trusting it.
        let _ = fs::set_permissions(&folder, fs::Permissions::from_mode(0o700));
        let mode = fs::metadata(&folder).map_err(io)?.permissions().mode();

        Ok(Self {
            db,
            folder,
            private: mode & 0o077 == 0,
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
}
