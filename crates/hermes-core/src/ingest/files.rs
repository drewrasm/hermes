//! Copy attachment files into the archive, once the messages are saved.
//!
//! Finished files are recorded in small batches, so an interrupted run keeps
//! them. The file is always in place before the database says we have it.

use std::{
    collections::HashMap,
    fs,
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

use imessage_database::{
    rusqlite::{Connection, OptionalExtension, params},
    tables::attachment::Attachment,
    util::platform::Platform,
};
use sha2::{Digest, Sha256};

use crabapple::backup::models::file::BackupFileEntry;

use super::{IngestError, Progress, Report, Stage, now_ms};
use crate::{
    archive,
    iphone::{BackupError, Contents},
    snapshot::available_space,
};

const BATCH_FILES: usize = 200;
const BATCH_BYTES: u64 = 1 << 30;
/// Stop before the drive is completely full, which macOS handles badly.
const KEEP_FREE_BYTES: u64 = 1 << 30;

/// Where the files Apple's rows point to are.
#[derive(Clone)]
pub(crate) enum Root<'a> {
    /// In this user's Messages folder.
    Here,
    /// In a copy of another Mac's Messages folder.
    In(String),
    /// In an iPhone backup.
    Backup(&'a Contents),
    /// On another Mac, and we weren't told where. This Mac's own files must not
    /// be taken for them.
    Unknown,
}

/// Where to read one attachment's file.
pub(crate) enum Original<'a> {
    File(PathBuf),
    /// Encrypted, in an iPhone backup.
    Encrypted(&'a Contents, Box<BackupFileEntry>),
}

impl Original<'_> {
    fn open(&self) -> io::Result<Box<dyn Read + '_>> {
        match self {
            Self::File(path) => Ok(Box::new(fs::File::open(path)?)),
            Self::Encrypted(backup, entry) => backup.reader(entry),
        }
    }
}

/// Why we didn't look for a file: nobody said where another Mac's files are.
pub(crate) const NO_FOLDER: &str = "no attachment folder given";
/// The `missing_detail` of an attachment until a run has looked for its file.
pub(crate) const NOT_COPIED_YET: &str = "not copied yet";

/// What we found out about one attachment.
pub(crate) enum Outcome {
    Stored {
        sha256: String,
        extension: Option<String>,
        size: u64,
    },
    Missing(&'static str),
    Unreadable(String),
}

/// Which side a copy failed on. Trouble with one attachment is noted, trouble
/// with the archive stops the run.
pub(crate) enum CopyError {
    Source(io::Error),
    Archive(IngestError),
}

pub(super) struct Files<'a> {
    pub db: &'a mut Connection,
    pub folder: &'a Path,
    pub root: &'a Root<'a>,
    pub run_id: i64,
    /// The archive has a newer look at this source.
    pub outdated: bool,
}

impl Files<'_> {
    /// Copy the files we don't have yet.
    pub fn copy(
        &mut self,
        wanted: &[(String, Attachment)],
        report: &mut Report,
        on_progress: &mut impl FnMut(Progress),
    ) -> Result<(), IngestError> {
        let incoming = prepare(self.folder)?;
        let mut batch = Vec::new();
        let result = self.copy_all(wanted, &incoming, &mut batch, report, on_progress);
        // Keep what was finished before the trouble.
        let saved = self.record(&mut batch);
        let _ = fs::remove_file(&incoming);
        result.and(saved)
    }

    fn copy_all(
        &mut self,
        wanted: &[(String, Attachment)],
        incoming: &Path,
        batch: &mut Vec<(String, Outcome)>,
        report: &mut Report,
        on_progress: &mut impl FnMut(Progress),
    ) -> Result<(), IngestError> {
        // Files in this batch, which the database doesn't know about yet.
        let mut recent: HashMap<String, Option<String>> = HashMap::new();
        let mut batch_bytes = 0;
        for (index, (guid, attachment)) in wanted.iter().enumerate() {
            on_progress(Progress::new(Stage::Files, index, wanted.len()));
            let known: Option<(Option<u64>, Option<i64>)> = self
                .db
                .prepare_cached(
                    "SELECT f.size_bytes, a.declared_bytes FROM attachment a
                     LEFT JOIN file_blob f ON f.sha256 = a.blob_sha256 WHERE a.guid = ?1",
                )?
                .query_row([guid], |r| {
                    Ok((r.get::<_, Option<i64>>(0)?.map(|n| n as u64), r.get(1)?))
                })
                .optional()?;
            // Not there if its message was unsent.
            let Some((stored, declared)) = known else {
                continue;
            };
            let outcome = match find(self.root, attachment, declared) {
                // An older row may name a different file. Otherwise, one that has
                // grown was still downloading when we copied it.
                Ok((_, size)) if stored.is_some_and(|stored| self.outdated || size <= stored) => {
                    continue;
                }
                Ok((original, _)) => {
                    match self.store(&original, attachment, stored, incoming, &mut recent) {
                        Ok(Some(outcome)) => outcome,
                        Ok(None) => continue,
                        // Then every other file may fail too, or be another one.
                        Err(CopyError::Source(_)) if self.root.changed() => {
                            return Err(IngestError::Backup(BackupError::Changed));
                        }
                        Err(CopyError::Source(err)) => Outcome::Unreadable(err.kind().to_string()),
                        Err(CopyError::Archive(err)) => return Err(err),
                    }
                }
                Err(outcome) => outcome,
            };
            match &outcome {
                Outcome::Stored { size, .. } => {
                    report.files_copied += 1;
                    report.bytes_copied += size;
                    batch_bytes += size;
                }
                // Whatever happened to the original, we have a copy.
                _ if stored.is_some() => continue,
                _ => {}
            }
            batch.push((guid.clone(), outcome));
            if batch.len() >= BATCH_FILES || batch_bytes >= BATCH_BYTES {
                self.record(batch)?;
                recent.clear();
                batch_bytes = 0;
            }
        }
        if !wanted.is_empty() {
            on_progress(Progress::new(Stage::Files, wanted.len(), wanted.len()));
        }
        self.require_same_source()
    }

    /// Copy one file into place, unless we have its bytes already. Returns
    /// `None` if it turned out no larger than the copy we have.
    pub fn store(
        &self,
        original: &Original,
        attachment: &Attachment,
        stored: Option<u64>,
        incoming: &Path,
        recent: &mut HashMap<String, Option<String>>,
    ) -> Result<Option<Outcome>, CopyError> {
        let at = |path: &Path| {
            let path = path.to_path_buf();
            |err| CopyError::Archive(IngestError::Io(path, err))
        };
        remove_if_there(incoming).map_err(at(incoming))?;
        let (sha256, size) = copy_and_hash(original, incoming)?;
        // It may have changed since we looked.
        if stored.is_some_and(|stored| size <= stored) {
            return Ok(None);
        }

        // The same bytes are kept once, under the first extension seen.
        let recorded = || {
            self.db
                .prepare_cached("SELECT extension FROM file_blob WHERE sha256 = ?1")?
                .query_row([&sha256], |r| r.get::<_, Option<String>>(0))
                .optional()
        };
        let known = match recent.get(&sha256) {
            Some(extension) => Some(extension.clone()),
            None => recorded().map_err(|err| CopyError::Archive(err.into()))?,
        };
        let have = known.is_some();
        let extension = known.unwrap_or_else(|| extension(attachment));
        let target = archive::blob_path(self.folder, &sha256, extension.as_deref());
        if have && fs::metadata(&target).is_ok_and(|found| found.len() == size) {
            fs::remove_file(incoming).map_err(at(incoming))?;
        } else {
            make_folder(target.parent().unwrap_or(self.folder)).map_err(CopyError::Archive)?;
            fs::rename(incoming, &target).map_err(at(&target))?;
        }
        recent.insert(sha256.clone(), extension.clone());
        Ok(Some(Outcome::Stored {
            sha256,
            extension,
            size,
        }))
    }

    /// Fail if a new iPhone backup has replaced the one we're reading.
    fn require_same_source(&self) -> Result<(), IngestError> {
        match self.root.changed() {
            true => Err(IngestError::Backup(BackupError::Changed)),
            false => Ok(()),
        }
    }

    /// Save what we found out about a batch of attachments.
    fn record(&mut self, batch: &mut Vec<(String, Outcome)>) -> Result<(), IngestError> {
        if batch.is_empty() {
            return Ok(());
        }
        // What we read may be from another backup than the messages.
        if let Err(changed) = self.require_same_source() {
            batch.clear();
            return Err(changed);
        }
        // Each file has been handed to the drive. This makes the drive write
        // out everything it was handed, which is too slow to do for each.
        let folder = self.folder.join(archive::BLOBS_NAME);
        let marker = folder.join("incoming");
        fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&marker)
            .and_then(|file| file.sync_all())
            .map_err(|err| IngestError::Io(marker, err))?;

        let tx = self.db.transaction()?;
        for (guid, outcome) in batch.iter() {
            let (status, detail, blob) = match outcome {
                Outcome::Stored {
                    sha256,
                    extension,
                    size,
                } => {
                    tx.prepare_cached(
                        "INSERT OR IGNORE INTO file_blob (sha256, extension, size_bytes, stored_at_ms)
                         VALUES (?1, ?2, ?3, ?4)",
                    )?
                    .execute(params![sha256, extension, *size as i64, now_ms()])?;
                    ("stored", None, Some(sha256))
                }
                Outcome::Missing(why) => ("missing", Some(*why), None),
                Outcome::Unreadable(why) => ("unreadable", Some(why.as_str()), None),
            };
            tx.prepare_cached(
                "UPDATE attachment SET copy_status = ?2, missing_detail = ?3, blob_sha256 = ?4,
                                       last_checked_run_id = ?5
                 WHERE guid = ?1",
            )?
            .execute(params![guid, status, detail, blob, self.run_id])?;
        }
        tx.commit()?;
        batch.clear();
        Ok(())
    }

    /// Delete files no attachment uses any more, such as those of unsent
    /// messages. The file goes first: if we stop in between, the next run still
    /// knows about it. One that can't be deleted is left for the next run.
    pub fn remove_unused(&self) -> Result<(), IngestError> {
        let unused = self
            .db
            .prepare("SELECT sha256, extension FROM v_unreferenced_blob")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<(String, Option<String>)>, _>>()?;
        for (sha256, extension) in unused {
            let path = archive::blob_path(self.folder, &sha256, extension.as_deref());
            let linked = path.parent().is_some_and(Path::is_symlink);
            if !linked && remove_if_there(&path).is_ok() {
                self.db
                    .execute("DELETE FROM file_blob WHERE sha256 = ?1", [sha256])?;
            }
        }
        Ok(())
    }
}

impl Root<'_> {
    /// Whether the files we're reading may have been replaced by others.
    fn changed(&self) -> bool {
        matches!(self, Self::Backup(backup) if backup.changed())
    }
}

/// Where an attachment's file is and its size, or why there isn't one.
pub(crate) fn find<'a>(
    root: &Root<'a>,
    attachment: &Attachment,
    declared: Option<i64>,
) -> Result<(Original<'a>, u64), Outcome> {
    let missing_bytes = |size: u64| size == 0 && declared.is_some_and(|size| size > 0);
    let root = match root {
        Root::Backup(backup) => {
            let filename = attachment.filename.as_deref().unwrap_or_default();
            if filename.is_empty() {
                return Err(Outcome::Missing("no path"));
            }
            let entry = backup
                .attachment(filename)
                .map_err(|_| Outcome::Unreadable("unreadable entry in the backup".into()))?
                .ok_or(Outcome::Missing("not in the backup"))?;
            let size = entry.metadata.size;
            if missing_bytes(size) {
                return Err(Outcome::Missing("empty file"));
            }
            let original = match backup.plain_path(&entry) {
                Some(path) => {
                    let failed = |err: io::Error| Outcome::Unreadable(err.kind().to_string());
                    // It could be a link to any file on this Mac.
                    let real = path.canonicalize().map_err(failed)?;
                    if !real.starts_with(backup.folder().canonicalize().map_err(failed)?) {
                        return Err(Outcome::Unreadable("outside the backup".into()));
                    }
                    if fs::metadata(&real).map_err(failed)?.len() != size {
                        return Err(Outcome::Unreadable("not as long as the backup says".into()));
                    }
                    Original::File(real)
                }
                None => Original::Encrypted(backup, Box::new(entry)),
            };
            return Ok((original, size));
        }
        Root::Here => None,
        Root::In(root) => Some(root.as_str()),
        Root::Unknown => {
            return Err(Outcome::Unreadable(NO_FOLDER.into()));
        }
    };
    let path = attachment
        .resolved_attachment_path(&Platform::macOS, Path::new(""), root)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .ok_or(Outcome::Missing("no path"))?;
    let trouble = |err: io::Error| match err.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => {
            Outcome::Missing("no file at its path")
        }
        kind => Outcome::Unreadable(kind.to_string()),
    };
    if let Some(root) = root {
        // The row could name any file on this Mac.
        let real = path.canonicalize().map_err(trouble)?;
        if !real.starts_with(Path::new(root).canonicalize().map_err(trouble)?) {
            return Err(Outcome::Unreadable("outside the attachment folder".into()));
        }
    }
    let found = fs::metadata(&path).map_err(trouble)?;
    if !found.is_file() {
        return Err(Outcome::Unreadable("not a file".into()));
    }
    if missing_bytes(found.len()) {
        return Err(Outcome::Missing("empty file"));
    }
    Ok((Original::File(path), found.len()))
}

/// Make the folder for files, and return where to put one until we know its name.
fn prepare(archive: &Path) -> Result<PathBuf, IngestError> {
    let folder = archive.join(archive::BLOBS_NAME);
    make_folder(&folder)?;
    let incoming = folder.join("incoming");
    remove_if_there(&incoming).map_err(|err| IngestError::Io(incoming.clone(), err))?;
    Ok(incoming)
}

/// Put a file back in the archive from its original. The database already has
/// it. Returns false, and changes nothing, if the original isn't the same any
/// more.
pub(crate) fn restore(
    archive: &Path,
    original: &Original,
    target: &Path,
    sha256: &str,
) -> Result<bool, CopyError> {
    let incoming = prepare(archive).map_err(CopyError::Archive)?;
    let put_back = || {
        if copy_and_hash(original, &incoming)?.0 != sha256 {
            return Ok(false);
        }
        make_folder(target.parent().unwrap_or(archive)).map_err(CopyError::Archive)?;
        fs::rename(&incoming, target)
            // Make the drive write it out now.
            .and_then(|()| fs::File::open(target)?.sync_all())
            .map_err(|err| CopyError::Archive(IngestError::Io(target.to_path_buf(), err)))?;
        Ok(true)
    };
    let result = put_back();
    let _ = remove_if_there(&incoming);
    result
}

/// The extension to keep, so Quick Look can open the file without us.
fn extension(attachment: &Attachment) -> Option<String> {
    let from_name = || {
        Path::new(attachment.transfer_name.as_deref()?)
            .extension()?
            .to_str()
    };
    [attachment.extension(), from_name()]
        .into_iter()
        .flatten()
        .map(str::to_ascii_lowercase)
        .find(|found| {
            (1..=10).contains(&found.len()) && found.bytes().all(|c| c.is_ascii_alphanumeric())
        })
}

/// Copy a file to `to`, which must not exist, and return its SHA-256 and size.
fn copy_and_hash(from: &Original, to: &Path) -> Result<(String, u64), CopyError> {
    match from {
        Original::File(path) => copy_file(path, to),
        Original::Encrypted(_, entry) => write_and_hash(
            from.open().map_err(CopyError::Source)?,
            entry.metadata.size,
            to,
        ),
    }
}

fn copy_file(from: &Path, to: &Path) -> Result<(String, u64), CopyError> {
    let archive = |err| CopyError::Archive(IngestError::Io(to.to_path_buf(), err));
    let source = fs::File::open(from).map_err(CopyError::Source)?;
    if clone(&source, to) {
        fs::set_permissions(to, fs::Permissions::from_mode(0o600)).map_err(archive)?;
        // Hash the clone, which can't change under us like the original.
        let mut copy = fs::File::open(to).map_err(archive)?;
        let hashed = pump(&mut copy, None, to).map_err(|err| match err {
            CopyError::Source(err) => archive(err),
            err => err,
        })?;
        rustix::fs::fsync(&copy).map_err(|err| archive(err.into()))?;
        return Ok(hashed);
    }

    let size = source.metadata().map_err(CopyError::Source)?.len();
    // No more than we check there is space for. If the file is growing, the next
    // run copies it again.
    write_and_hash(source.take(size), size, to)
}

/// Write `size` bytes from `from` to a new file.
fn write_and_hash(mut from: impl Read, size: u64, to: &Path) -> Result<(String, u64), CopyError> {
    let archive = |err| CopyError::Archive(IngestError::Io(to.to_path_buf(), err));
    let folder = to.parent().unwrap_or(to);
    let available = available_space(folder).map_err(|err| archive(err.into()))?;
    if available < size.saturating_add(KEEP_FREE_BYTES) {
        return Err(CopyError::Archive(IngestError::NotEnoughSpace {
            needed: size.saturating_add(KEEP_FREE_BYTES),
            available,
        }));
    }
    let mut copy = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(to)
        .map_err(archive)?;
    let hashed = pump(&mut from, Some(&mut copy), to)?;
    rustix::fs::fsync(&copy).map_err(|err| archive(err.into()))?;
    Ok(hashed)
}

/// The SHA-256 and size of a file.
pub(crate) fn hash(path: &Path) -> io::Result<(String, u64)> {
    hash_original(&Original::File(path.to_path_buf()))
}

pub(crate) fn hash_original(original: &Original) -> io::Result<(String, u64)> {
    pump(&mut original.open()?, None, Path::new("")).map_err(|err| match err {
        CopyError::Source(err) => err,
        // There is nothing to write.
        CopyError::Archive(err) => io::Error::other(err),
    })
}

/// Read `from` to the end, hashing it and copying it to `into`, if given.
fn pump(
    from: &mut impl Read,
    mut into: Option<&mut fs::File>,
    into_path: &Path,
) -> Result<(String, u64), CopyError> {
    let mut hash = Sha256::new();
    let mut size = 0;
    let mut buffer = vec![0; 1 << 20];
    loop {
        let read = match from.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(CopyError::Source(err)),
        };
        hash.update(&buffer[..read]);
        if let Some(into) = into.as_deref_mut() {
            into.write_all(&buffer[..read])
                .map_err(|err| CopyError::Archive(IngestError::Io(into_path.to_path_buf(), err)))?;
        }
        size += read as u64;
    }
    let hex = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok((hex, size))
}

/// Make `to` a copy that shares the original's disk space until one of them
/// changes. Only works within one APFS drive; false if it didn't.
#[cfg(target_os = "macos")]
fn clone(from: &fs::File, to: &Path) -> bool {
    use rustix::fs::{CWD, CloneFlags, fclonefileat};
    fclonefileat(from, CWD, to, CloneFlags::empty()).is_ok()
}

#[cfg(not(target_os = "macos"))]
fn clone(_: &fs::File, _: &Path) -> bool {
    false
}

/// Make a folder in the archive, or check that it is one. A link in its place
/// could lead anywhere, even to the Messages folder.
fn make_folder(folder: &Path) -> Result<(), IngestError> {
    let made = match fs::DirBuilder::new().mode(0o700).create(folder) {
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            match fs::symlink_metadata(folder) {
                Ok(found) if !found.is_dir() => Err(io::ErrorKind::NotADirectory.into()),
                found => found.map(|_| ()),
            }
        }
        made => made,
    };
    made.map_err(|err| IngestError::Io(folder.to_path_buf(), err))
}

fn remove_if_there(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests on a Mac clone, so check the ordinary way separately.
    #[test]
    fn a_plain_copy_and_a_clone_hash_the_same() {
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (dir.path().join("from"), dir.path().join("to"));
        let content = vec![7; (1 << 20) + 3];
        fs::write(&from, &content).unwrap();
        let Ok(copied) = copy_file(&from, &to) else {
            panic!("copy failed");
        };
        assert_eq!(fs::read(&to).unwrap(), content);

        let plain = dir.path().join("plain");
        let mut into = fs::File::create(&plain).unwrap();
        let Ok(pumped) = pump(&mut fs::File::open(&from).unwrap(), Some(&mut into), &plain) else {
            panic!("copy failed");
        };
        assert_eq!(fs::read(&plain).unwrap(), content);
        assert_eq!(copied, pumped);
        assert_eq!(copied.1, content.len() as u64);
    }
}
