//! iPhone backups on this Mac: find them, unlock them, and read the Messages
//! database and attachment files in them (#38).
//!
//! A backup is only ever read. Apple's index of it and the Messages database are
//! decrypted into a private folder, which is deleted when the import ends. The
//! password is used once, to unlock the keys, and never saved.

use std::{
    cmp::Reverse,
    collections::BTreeMap,
    env::home_dir,
    fmt, fs,
    io::{self, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use crabapple::{
    Authentication, Backup,
    backup::models::{
        file::{BackupFileEntry, FileKeyPair, MBFile},
        manifest::manifest_plist::{Manifest, ManifestData},
        manifest_db::ManifestDb,
    },
    error::BackupError as LibraryError,
};
use imessage_database::{
    plist::Value,
    rusqlite::{Connection, OptionalExtension},
};

use crate::ingest::IngestError;
use crate::snapshot::{self, SnapshotError, Staging, available_space};

/// Apple names a file in a backup after the SHA-1 of its domain and path. This is
/// `HomeDomain-Library/SMS/sms.db`.
const MESSAGES_DB: &str = "3d0d7e5fb2ce288813306e4d4636395e047a3d28";
/// `HomeDomain-Library/SMS/sms.db-wal`: changes not yet in the database itself.
const MESSAGES_WAL: &str = "cd47480f213dba9bc38ee792775d17e3f5a73a59";
/// What errors call them.
const DB_NAME: &str = "the Messages database";
const WAL_NAME: &str = "the file with recent changes to Messages";
/// Encryption adds up to this many bytes, so an empty file has this many.
const PADDING: u64 = 16;

/// A finished backup of one device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupInfo {
    pub folder: PathBuf,
    /// Apple's ID for the device, which stays the same in every backup of it.
    pub device_id: String,
    /// What the user calls it. For showing to them only.
    pub device_name: String,
    pub ios_version: String,
    pub made_at_ms: i64,
    pub encrypted: bool,
}

/// The backups in a folder.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Found {
    /// The newest one of each device, newest first.
    pub newest: Vec<BackupInfo>,
    /// Those we can't use, by reason.
    pub skipped: BTreeMap<String, u64>,
}

#[derive(Debug)]
pub enum BackupError {
    /// macOS won't let us look: no Full Disk Access.
    Denied,
    NotABackup,
    /// A backup is being made, or was interrupted.
    Unfinished,
    /// It isn't the one we started with any more.
    Changed,
    PasswordNeeded,
    WrongPassword,
    NoMessages,
    /// Something in it isn't as expected.
    Unreadable(String),
    /// Trouble with our own copy of the database.
    Copy(SnapshotError),
    Io(PathBuf, io::Error),
}

impl fmt::Display for BackupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Denied => write!(f, "no access to iPhone backups"),
            Self::NotABackup => write!(f, "not an iPhone backup"),
            Self::Unfinished => write!(f, "the backup isn't finished"),
            Self::Changed => write!(f, "a new backup replaced this one while we were reading it"),
            Self::PasswordNeeded => write!(f, "the backup is encrypted and needs its password"),
            Self::WrongPassword => write!(f, "wrong backup password"),
            Self::NoMessages => write!(f, "the backup has no Messages database"),
            Self::Unreadable(why) => write!(f, "can't read the backup: {why}"),
            Self::Copy(err) => write!(f, "could not copy the Messages database: {err}"),
            Self::Io(path, err) => write!(f, "{}: {err}", path.display()),
        }
    }
}

impl std::error::Error for BackupError {}

impl From<LibraryError> for BackupError {
    fn from(err: LibraryError) -> Self {
        match err {
            LibraryError::PasswordOrKeyIncorrect => Self::WrongPassword,
            LibraryError::PasswordOrKeyRequired => Self::PasswordNeeded,
            LibraryError::Io(err) if err.kind() == io::ErrorKind::PermissionDenied => Self::Denied,
            err => Self::Unreadable(err.to_string()),
        }
    }
}

impl From<SnapshotError> for BackupError {
    fn from(err: SnapshotError) -> Self {
        Self::Copy(err)
    }
}

/// Where Finder keeps iPhone backups, or `None` if there is no home directory.
pub fn default_folder() -> Option<PathBuf> {
    home_dir().map(|home| home.join("Library/Application Support/MobileSync/Backup"))
}

/// Look for backups in `folder`, which has one folder for each.
pub fn find(folder: &Path) -> Result<Found, BackupError> {
    let failed = |err: io::Error| match err.kind() {
        io::ErrorKind::PermissionDenied => BackupError::Denied,
        _ => BackupError::Io(folder.to_path_buf(), err),
    };
    let mut found = Found::default();
    let entries = match fs::read_dir(folder) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(found),
        entries => entries.map_err(failed)?,
    };
    let mut backups = Vec::new();
    for entry in entries {
        let path = entry.map_err(failed)?.path();
        match read(&path) {
            Ok(backup) => backups.push(backup),
            // Finder's own files, such as .DS_Store.
            Err(BackupError::NotABackup) => {}
            Err(err) => *found.skipped.entry(err.to_string()).or_default() += 1,
        }
    }
    backups.sort_by_key(|backup| Reverse(backup.made_at_ms));
    for backup in backups {
        let known = |other: &BackupInfo| other.device_id == backup.device_id;
        if !found.newest.iter().any(known) {
            found.newest.push(backup);
        }
    }
    Ok(found)
}

/// What the backup in `folder` is of. Needs no password.
pub fn read(folder: &Path) -> Result<BackupInfo, BackupError> {
    let path = folder.join("Manifest.plist");
    match fs::metadata(&path) {
        Ok(_) => {}
        Err(err) => {
            return Err(match err.kind() {
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => BackupError::NotABackup,
                io::ErrorKind::PermissionDenied => BackupError::Denied,
                _ => BackupError::Io(path, err),
            });
        }
    }
    let made_at_ms = made_at_ms(folder)?;
    let manifest = ManifestData::from_plist(&path)?;
    Ok(BackupInfo {
        folder: folder.to_path_buf(),
        device_id: manifest.lockdown.unique_device_id,
        device_name: manifest.lockdown.device_name,
        ios_version: manifest.lockdown.product_version,
        made_at_ms,
        encrypted: manifest.is_encrypted,
    })
}

/// When a finished backup was made. From `Status.plist`, which changes with every
/// backup: the date in `Manifest.plist` can be from an earlier one.
fn made_at_ms(folder: &Path) -> Result<i64, BackupError> {
    let status = Value::from_file(folder.join("Status.plist"))
        .ok()
        .and_then(Value::into_dictionary)
        .ok_or_else(|| BackupError::Unreadable("its status is missing or damaged".into()))?;
    if status.get("SnapshotState").and_then(Value::as_string) != Some("finished") {
        return Err(BackupError::Unfinished);
    }
    status
        .get("Date")
        .and_then(Value::as_date)
        .and_then(|date| SystemTime::from(date).duration_since(UNIX_EPOCH).ok())
        .map(|since| since.as_millis() as i64)
        .ok_or_else(|| BackupError::Unreadable("it has no date".into()))
}

/// A backup whose keys we have, in memory only.
pub struct Unlocked {
    info: BackupInfo,
    manifest: Manifest,
}

/// Unlock a backup. Takes a few seconds: Apple makes guessing passwords slow.
/// The password is ignored if the backup isn't encrypted.
pub fn unlock(info: &BackupInfo, password: Option<&str>) -> Result<Unlocked, BackupError> {
    let data = ManifestData::from_plist(info.folder.join("Manifest.plist"))?;
    let key = match password {
        Some(password) if data.is_encrypted => Authentication::Password(password.to_owned()),
        _ => Authentication::None,
    };
    Ok(Unlocked {
        info: info.clone(),
        manifest: Manifest::from_manifest_data(data, &key)?,
    })
}

impl Unlocked {
    pub fn info(&self) -> &BackupInfo {
        &self.info
    }

    /// Take the Messages database out of the backup, into a private folder in
    /// `folder`. `on_progress` gets the bytes copied and the total.
    pub(crate) fn open(
        &self,
        folder: &Path,
        on_progress: impl FnMut(u64, u64),
    ) -> Result<Contents, IngestError> {
        let workspace = snapshot::workspace(folder).map_err(BackupError::from)?;
        let place = workspace.folder.clone();
        let mut excluded_from_backups = true;
        self.fill(workspace, &mut excluded_from_backups, on_progress)
            .map_err(|err| {
                // Deleted by now, unless that failed too.
                let leftover = fs::symlink_metadata(&place).is_ok().then_some(place);
                IngestError::Backup(err).after_snapshot(leftover, excluded_from_backups)
            })
    }

    fn fill(
        &self,
        workspace: Staging,
        excluded_from_backups: &mut bool,
        mut on_progress: impl FnMut(u64, u64),
    ) -> Result<Contents, BackupError> {
        let index = self.info.folder.join("Manifest.db");
        let index_size = file_size(&index)?;
        let index = workspace.folder.join("Manifest.db");
        let wal_path = workspace.folder.join("chat.db-wal");
        let index_file = create(&index)?;
        let wal_file = create(&wal_path)?;
        // Before anything is in them.
        *excluded_from_backups =
            snapshot::exclude_from_backups(&[&workspace.path, &wal_path, &index]);
        // Not `Backup::open`: it would decrypt the index to a shared temporary
        // folder, and open one that isn't encrypted for writing.
        let mut contents = Contents {
            backup: Backup {
                backup_path: self.info.folder.clone(),
                manifest: self.manifest.clone(),
                manifest_db: ManifestDb {
                    db_path: index.clone(),
                    is_temporary: false, // Deleting it is up to us.
                    connection_string: String::new(),
                    decryption_key: None,
                    conn: None,
                },
            },
            made_at_ms: self.info.made_at_ms,
            excluded_from_backups: *excluded_from_backups,
            workspace,
        };
        contents.require_space(index_size)?;
        contents.copy(
            &self.index_entry(index_size)?,
            "its index",
            index_size,
            &index_file,
            &index,
            &mut |_| {},
        )?;
        let db = Connection::open(&index).map_err(LibraryError::from)?;
        // Side files wouldn't be left out of Time Machine.
        db.pragma_update(None, "journal_mode", "MEMORY")
            .map_err(LibraryError::from)?;
        // Apple's index has one on the path too, but we can't count on it.
        db.execute_batch("CREATE INDEX IF NOT EXISTS hermes_path ON Files (relativePath, domain)")
            .map_err(LibraryError::from)?;
        contents.backup.manifest_db.conn = Some(db);

        let get = |id| match contents.backup.get_file(id) {
            Ok(entry) => Ok(Some(entry)),
            Err(LibraryError::FileNotFoundInBackup(_)) => Ok(None),
            Err(err) => Err(BackupError::from(err)),
        };
        let messages = get(MESSAGES_DB)?.ok_or(BackupError::NoMessages)?;
        let wal = match get(MESSAGES_WAL)? {
            Some(wal) if wal.metadata.size == 0 => {
                contents.require_empty(&wal, WAL_NAME)?;
                None
            }
            wal => wal,
        };
        // Not the sizes in the index: the database's can be wrong.
        let messages_stored = contents.stored_size(&messages)?;
        let wal_stored = match &wal {
            Some(wal) => contents.stored_size(wal)?,
            None => 0,
        };
        let total = messages_stored + wal_stored;
        contents.require_space(total)?;
        let mut done = 0;
        let mut progress = |copied: u64| {
            done += copied;
            on_progress(done, total);
        };
        let path = &contents.workspace.path;
        let to = &contents.workspace.file;
        let size = contents.copy(&messages, DB_NAME, messages_stored, to, path, &mut progress)?;
        if size != messages.metadata.size {
            let wrong = wrong_size(DB_NAME, size, messages.metadata.size);
            // They may be from different moments, and SQLite skips changes that
            // don't fit without saying so.
            if wal.is_some() {
                return Err(BackupError::Unreadable(format!(
                    "{wrong}, so {WAL_NAME} may not belong to it"
                )));
            }
            if !is_whole_database(path, size)
                .map_err(|err| BackupError::Io(path.to_path_buf(), err))?
            {
                return Err(BackupError::Unreadable(wrong));
            }
        }
        match wal {
            Some(wal) => {
                let size = contents.copy(
                    &wal,
                    WAL_NAME,
                    wal_stored,
                    &wal_file,
                    &wal_path,
                    &mut progress,
                )?;
                if size != wal.metadata.size {
                    let wrong = wrong_size(WAL_NAME, size, wal.metadata.size);
                    return Err(BackupError::Unreadable(wrong));
                }
            }
            None => fs::remove_file(&wal_path).map_err(|err| BackupError::Io(wal_path, err))?,
        }
        // Files are a little smaller once decrypted.
        on_progress(total, total);
        snapshot::finish(contents.workspace.open()?)?;
        if contents.changed() {
            return Err(BackupError::Changed);
        }
        Ok(contents)
    }

    /// The index as if it were a file in the backup, so the library decrypts it.
    fn index_entry(&self, size: u64) -> Result<BackupFileEntry, BackupError> {
        // A protection class, then the file's own key.
        let key = match &self.manifest.manifest_data.manifest_key {
            Some(key) => {
                let (class, key) = key
                    .split_first_chunk::<4>()
                    .ok_or_else(|| BackupError::Unreadable("its key is too short".into()))?;
                Some(FileKeyPair {
                    protection_class_id: u32::from_le_bytes(*class),
                    file_key: key.to_vec().into(),
                })
            }
            None => None,
        };
        Ok(BackupFileEntry {
            // The library looks in a folder named after the first two characters,
            // which makes this `././Manifest.db`.
            file_id: "./Manifest.db".into(),
            domain: String::new(),
            relative_path: String::new(),
            flags: 1,
            metadata: MBFile {
                last_modified: 0,
                flags: 0,
                group_id: 0,
                last_status_change: 0,
                birth: 0,
                size,
                mode: 0,
                user_id: None,
                inode_number: 0,
                protection_class: key.as_ref().map_or(0, |key| key.protection_class_id),
                encryption_key: key,
            },
        })
    }
}

/// An unlocked backup being read. Dropping it deletes what was decrypted.
pub(crate) struct Contents {
    // First, so that the index is closed before its folder goes.
    backup: Backup,
    made_at_ms: i64,
    /// False if Time Machine may copy the decrypted database.
    pub excluded_from_backups: bool,
    workspace: Staging,
}

impl Contents {
    /// The decrypted Messages database.
    pub fn database(&self) -> &Path {
        &self.workspace.path
    }

    /// Delete what was decrypted. Returns the folder if that failed.
    pub fn remove(self) -> Option<PathBuf> {
        let folder = self.workspace.folder.clone();
        drop(self);
        fs::symlink_metadata(&folder).is_ok().then_some(folder)
    }

    /// Whether a new backup has been made, or started, since we began.
    pub fn changed(&self) -> bool {
        !made_at_ms(&self.backup.backup_path).is_ok_and(|now| now == self.made_at_ms)
    }

    /// The file an attachment's `filename` names, if the backup has it.
    ///
    /// `imessage-database` finds these too, but only for paths that start with
    /// `~`. Some have the iPhone's full path.
    pub fn attachment(&self, filename: &str) -> Result<Option<BackupFileEntry>, BackupError> {
        let path = match (filename.strip_prefix("~/"), filename.find("/Library/SMS/")) {
            (Some(path), _) => path,
            (None, Some(at)) => &filename[at + 1..],
            (None, None) => return Ok(None),
        };
        let id: Option<String> = self
            .backup
            .manifest_db
            .db()?
            .prepare_cached(
                "SELECT fileID FROM Files
                 WHERE relativePath = ?1 AND domain = 'MediaDomain' AND flags = 1",
            )
            .and_then(|mut find| find.query_row([path], |r| r.get(0)).optional())
            .map_err(LibraryError::from)?;
        match id {
            // It becomes a path, so it must not lead out of the backup.
            Some(id) if id.len() > 2 && id.bytes().all(|c| c.is_ascii_hexdigit()) => {
                Ok(Some(self.backup.get_file(&id)?))
            }
            _ => Ok(None),
        }
    }

    pub fn folder(&self) -> &Path {
        &self.backup.backup_path
    }

    /// Where a file is, if it can be read as it is.
    pub fn plain_path(&self, entry: &BackupFileEntry) -> Option<PathBuf> {
        (!self.backup.is_encrypted()).then(|| self.backup.backup_path.join(entry.source()))
    }

    /// Read a file, decrypting it if needed. Fails at the end if it isn't as long
    /// as the index says: the wrong key can go unnoticed otherwise.
    pub fn reader(&self, entry: &BackupFileEntry) -> io::Result<Box<dyn Read + '_>> {
        let left = entry.metadata.size;
        if left == 0 && self.backup.is_encrypted() {
            return Ok(Box::new(io::empty()));
        }
        let from = self.reader_of_any_size(entry)?;
        Ok(Box::new(Exactly { from, left }))
    }

    /// The same, for a caller that checks the size itself.
    fn reader_of_any_size(&self, entry: &BackupFileEntry) -> io::Result<Box<dyn Read + '_>> {
        if let Some(path) = self.plain_path(entry) {
            return Ok(Box::new(fs::File::open(path)?));
        }
        let from = self
            .backup
            .decrypt_entry_stream(entry)
            .map_err(|err| match err {
                LibraryError::Io(err) => err,
                err => io::Error::new(io::ErrorKind::InvalidData, err),
            })?;
        Ok(Box::new(from))
    }

    /// How much space a file takes in the backup, encrypted or not.
    fn stored_size(&self, entry: &BackupFileEntry) -> Result<u64, BackupError> {
        file_size(&self.backup.backup_path.join(entry.source()))
    }

    /// Check a file that the index says is empty.
    fn require_empty(&self, entry: &BackupFileEntry, name: &str) -> Result<(), BackupError> {
        let size = match self.stored_size(entry) {
            Err(BackupError::Io(_, err)) if err.kind() == io::ErrorKind::NotFound => 0,
            size => size?,
        };
        let padding = if self.backup.is_encrypted() {
            PADDING
        } else {
            0
        };
        if size > padding {
            return Err(BackupError::Unreadable(format!(
                "{name} takes up {size} bytes, but the backup says it is empty"
            )));
        }
        Ok(())
    }

    fn require_space(&self, needed: u64) -> Result<(), BackupError> {
        let folder = &self.workspace.folder;
        let available =
            available_space(folder).map_err(|err| BackupError::Io(folder.clone(), err.into()))?;
        if available < needed {
            return Err(SnapshotError::NotEnoughSpace { needed, available }.into());
        }
        Ok(())
    }

    /// Returns the size, for the caller to check. Errors call the file `name`.
    /// Stops after `stored` bytes, the space it takes in the backup, so that it
    /// can't fill the disk if it grows.
    fn copy(
        &self,
        entry: &BackupFileEntry,
        name: &str,
        stored: u64,
        mut to: &fs::File,
        to_path: &Path,
        on_progress: &mut impl FnMut(u64),
    ) -> Result<u64, BackupError> {
        let unreadable = |err: io::Error| match err.kind() {
            io::ErrorKind::PermissionDenied => BackupError::Denied,
            _ => BackupError::Unreadable(format!("{name}: {err}")),
        };
        let mut from = self.reader_of_any_size(entry).map_err(unreadable)?;
        let mut size = 0;
        let mut buffer = vec![0; 1 << 20];
        loop {
            let read = match from.read(&mut buffer) {
                Ok(0) => return Ok(size),
                Ok(read) => read,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(unreadable(err)),
            };
            size += read as u64;
            if size > stored {
                return Err(BackupError::Unreadable(format!(
                    "{name} grew while we were reading it"
                )));
            }
            to.write_all(&buffer[..read])
                .map_err(|err| BackupError::Io(to_path.to_path_buf(), err))?;
            on_progress(read as u64);
        }
    }
}

/// The size of an ordinary file. A link in a crafted backup could lead to a
/// device that never ends.
fn file_size(path: &Path) -> Result<u64, BackupError> {
    match fs::metadata(path) {
        Ok(found) if found.is_file() => Ok(found.len()),
        Ok(_) => Err(BackupError::Unreadable(
            "something in it isn't an ordinary file".into(),
        )),
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => Err(BackupError::Denied),
        Err(err) => Err(BackupError::Io(path.to_path_buf(), err)),
    }
}

fn wrong_size(name: &str, found: u64, recorded: u64) -> String {
    format!("{name} is {found} bytes, but the backup says {recorded}")
}

/// Whether a database that is `size` bytes long is as long as its own header says.
/// iOS can record another size in the index than that of the copy it made.
fn is_whole_database(path: &Path, size: u64) -> io::Result<bool> {
    // https://sqlite.org/fileformat.html#the_database_header
    let mut header = [0; 100];
    match fs::File::open(path)?.read_exact(&mut header) {
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(false),
        read => read?,
    }
    let page_size = match u16::from_be_bytes([header[16], header[17]]) {
        1 => 65536,
        size => u64::from(size),
    };
    let pages = u32::from_be_bytes([header[28], header[29], header[30], header[31]]);
    // Old versions of SQLite don't update the number of pages. It counts only if
    // the last change to the database is also the last one that did.
    let current = header[24..28] == header[92..96];
    Ok(header.starts_with(b"SQLite format 3\0")
        && current
        && pages > 0
        && u64::from(pages) * page_size == size)
}

/// Make an empty file only the user can read.
fn create(path: &Path) -> Result<fs::File, BackupError> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|err| BackupError::Io(path.to_path_buf(), err))
}

/// Fails unless `from` has exactly `left` more bytes.
struct Exactly<R> {
    from: R,
    left: u64,
}

impl<R: Read> Read for Exactly<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let read = self.from.read(buffer)?;
        let ended = read == 0 && !buffer.is_empty();
        match self.left.checked_sub(read as u64) {
            Some(left) if left == 0 || !ended => {
                self.left = left;
                Ok(read)
            }
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "not as long as the backup says",
            )),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
