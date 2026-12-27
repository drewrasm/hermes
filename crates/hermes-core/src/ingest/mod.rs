//! Ingest: read a snapshot and save what's in it to the archive (#9).
//!
//! Messages, chats, people and reactions are saved in one transaction, so an
//! interrupted run leaves the archive as it was. Attachment files are copied
//! after that, in small batches.
//!
//! The rules for combining sources and runs are in `docs/schema.md` > Sources.

pub(crate) mod files;
mod matches;
mod merge;
pub(crate) mod parse;
mod people;
pub(crate) mod shape;
pub(crate) mod store;
#[cfg(test)]
pub(crate) mod tests;

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt, fs, io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use imessage_database::{
    chrono::{Local, TimeZone},
    error::table::TableError,
    rusqlite::{self, Connection, TransactionBehavior, params},
    tables::{attachment::Attachment, capabilities::Capabilities},
};

use self::files::{Files, Root};
pub use self::shape::ShapeReport;
use crate::{
    archive::{self, Archive, ArchiveError},
    contacts::{Book, ContactsProblem},
    iphone::{BackupError, Unlocked},
    snapshot::{self, Destination, Snapshot, SnapshotError},
    source::{self, AccessError},
};

/// The version pinned in `Cargo.toml`, saved with every run.
const IMESSAGE_DATABASE_VERSION: &str = "5.0.1";

/// What to read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    /// A Messages database in use. We make a snapshot, and delete it once
    /// everything is in the archive.
    Live(PathBuf),
    /// A snapshot made earlier. Never deleted.
    Snapshot(PathBuf),
}

/// Which Mac the messages are from. Runs of the same one build on each other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mac {
    /// The one we're running on.
    This,
    /// Another, by a name the user gave it.
    Named(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Snapshot,
    Attachments,
    Messages,
    Conversations,
    Files,
    /// Comparing messages with the archive. Only when verifying.
    Checking,
    /// Reading attachment files, in the archive and on this Mac, in bytes. Only
    /// when verifying.
    CheckingFiles,
}

/// How far a stage has got. The unit depends on the stage: bytes for a
/// snapshot, messages for messages, attachments for files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub stage: Stage,
    pub done: u64,
    pub total: u64,
}

impl Progress {
    pub(crate) fn new(stage: Stage, done: usize, total: usize) -> Self {
        Self {
            stage,
            done: done as u64,
            total: total as u64,
        }
    }
}

/// What a run did. Counts and column names only, never content.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Report {
    pub messages_seen: u64,
    pub messages_new: u64,
    /// Edited, read or otherwise different from the copy we had.
    pub messages_changed: u64,
    pub attachments_seen: u64,
    /// Of this source's attachments, those whose file is in the archive.
    pub attachments_stored: u64,
    /// Those that have no file here, by reason. It may still be in iCloud.
    pub attachments_missing: BTreeMap<String, u64>,
    /// Those that may have a file we could not read, by reason.
    pub attachments_unreadable: BTreeMap<String, u64>,
    /// What this run added.
    pub files_copied: u64,
    pub bytes_copied: u64,
    /// Date of the first and last message in this source, in Unix milliseconds.
    pub first_message_ms: Option<i64>,
    pub last_message_ms: Option<i64>,
    pub conversations: u64,
    /// Everyone in the archive, and how many of them have a contact card.
    pub people: u64,
    pub people_in_contacts: u64,
    /// Why names could not be updated, if so. Those we have are kept.
    pub contacts_problem: Option<ContactsProblem>,
    /// Rows that didn't parse, or not completely, by reason. The raw row is
    /// kept, unless it has no guid to keep it under.
    pub problems: BTreeMap<String, u64>,
    pub shape: ShapeReport,
    /// The archive already had a newer copy of this source, so this one could
    /// only add to it.
    pub outdated: bool,
    /// The snapshot we made and could not delete, if so.
    pub leftover_snapshot: Option<PathBuf>,
    /// Time Machine may have copied the snapshot we made.
    pub snapshot_backed_up: bool,
}

impl Report {
    fn problem(&mut self, table: &str, why: &str) {
        *self.problems.entry(format!("{table}.{why}")).or_default() += 1;
    }
}

/// Why a run failed. The archive is as it was before, except after
/// [`IngestError::Files`].
#[derive(Debug)]
pub enum IngestError {
    Access(AccessError),
    Snapshot(SnapshotError),
    Archive(ArchiveError),
    /// The iPhone backup can't be used.
    Backup(BackupError),
    /// `table.column` that we can't do without.
    MissingColumns(Vec<String>),
    /// Can't tell which Mac this is, so it needs a name.
    UnknownMac,
    /// Nothing from this Mac is in the archive. Only when verifying.
    NeverIngested,
    /// The crate could not read something.
    Source(TableError),
    Sqlite(rusqlite::Error),
    Io(PathBuf, io::Error),
    /// The attachment folder has no `Attachments` folder in it.
    NoAttachments(PathBuf),
    NotEnoughSpace {
        needed: u64,
        available: u64,
    },
    /// Everything but the attachment files was saved, and so were the files
    /// copied before this happened. The next run continues from there.
    Files(Box<IngestError>),
    /// Something went wrong after we made a snapshot, and it or a backup of it
    /// is still there.
    AfterSnapshot {
        /// `None` if we deleted it.
        path: Option<PathBuf>,
        /// False if Time Machine may have copied it.
        excluded_from_backups: bool,
        err: Box<IngestError>,
    },
}

impl From<rusqlite::Error> for IngestError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Sqlite(err)
    }
}

impl From<TableError> for IngestError {
    fn from(err: TableError) -> Self {
        Self::Source(err)
    }
}

impl From<BackupError> for IngestError {
    fn from(err: BackupError) -> Self {
        Self::Backup(err)
    }
}

impl From<ArchiveError> for IngestError {
    fn from(err: ArchiveError) -> Self {
        Self::Archive(err)
    }
}

impl fmt::Display for IngestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Access(err) => write!(f, "can't read the messages: {err}"),
            Self::Snapshot(err) => write!(f, "could not make a snapshot: {err}"),
            Self::Archive(err) => write!(f, "{err}"),
            Self::Backup(err) => write!(f, "{err}"),
            Self::MissingColumns(names) => write!(
                f,
                "this Messages database is missing columns Hermes needs: {}",
                names.join(", ")
            ),
            Self::UnknownMac => write!(f, "can't tell which Mac these messages are from"),
            Self::NeverIngested => write!(f, "the archive has nothing from this Mac yet"),
            Self::Source(err) => write!(f, "can't read the messages: {err}"),
            Self::Sqlite(err) => write!(f, "database error: {err}"),
            Self::Io(path, err) => write!(f, "{}: {err}", path.display()),
            Self::NoAttachments(path) => write!(
                f,
                "{} has no Attachments folder in it; choose a copy of the whole Messages folder",
                path.display()
            ),
            Self::NotEnoughSpace { needed, available } => write!(
                f,
                "not enough disk space: need {}, have {}",
                source::format_file_size(*needed),
                source::format_file_size(*available)
            ),
            Self::Files(err) => write!(f, "could not copy every attachment file: {err}"),
            Self::AfterSnapshot { err, .. } => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for IngestError {}

impl IngestError {
    /// Add what is left of the snapshot we made, if anything.
    pub(crate) fn after_snapshot(
        self,
        leftover: Option<PathBuf>,
        excluded_from_backups: bool,
    ) -> Self {
        if leftover.is_none() && excluded_from_backups {
            return self;
        }
        Self::AfterSnapshot {
            path: leftover,
            excluded_from_backups,
            err: Box::new(self),
        }
    }
}

/// Where [`run`] puts the snapshots it makes, apart from those the user made.
/// Each archive and source has its own folder, so that cleaning up after one
/// can't take what another still needs. `purpose` keeps ingest and verify apart.
pub(crate) fn snapshot_folder(
    purpose: &str,
    archive: &Path,
    key: &str,
) -> Result<PathBuf, IngestError> {
    // FNV-1a, because the standard library's hash may change between versions.
    let hash = archive
        .as_os_str()
        .as_bytes()
        .iter()
        .chain(&[0])
        .chain(key.as_bytes())
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
        });
    snapshot::default_folder()
        .map(|folder| folder.join(purpose).join(format!("{hash:016x}")))
        .ok_or_else(|| {
            let err = io::Error::new(io::ErrorKind::NotFound, "no home directory");
            IngestError::Io(PathBuf::from("~"), err)
        })
}

/// Save everything in `input` to the archive.
///
/// Can be repeated: messages we have already are only updated if they changed.
///
/// `attachment_root` is a copy of the Messages folder the attachment files are
/// in. Without it, they are looked up in this user's own, but only if the
/// messages are from this Mac.
///
/// `contacts` is the folder with the Contacts to take names from, usually
/// [`crate::contacts::default_folder`]. Without it, names stay as they are.
pub fn run(
    archive: &mut Archive,
    input: &Input,
    mac: &Mac,
    attachment_root: Option<&str>,
    contacts: Option<&Path>,
    mut on_progress: impl FnMut(Progress),
) -> Result<Report, IngestError> {
    let key = source_key(mac)?;
    let root = attachment_folder(attachment_root, mac)?;
    let db = match input {
        Input::Snapshot(path) => {
            let as_of = taken_at_ms(path)?;
            return save(
                archive,
                path,
                Device::Mac(&key),
                as_of,
                &root,
                contacts,
                &mut on_progress,
            );
        }
        Input::Live(db) => db,
    };
    let folder = snapshot_folder("ingest", archive.folder(), &key)?;
    run_live(
        archive,
        db,
        &key,
        &folder,
        &root,
        contacts,
        &mut on_progress,
    )
}

/// Save everything in an iPhone backup to the archive, like [`run`].
///
/// The backup's Messages database is decrypted into a private folder first, and
/// always deleted again: unlike a Mac's messages, a retry can read it again.
pub fn run_iphone(
    archive: &mut Archive,
    backup: &Unlocked,
    contacts: Option<&Path>,
    mut on_progress: impl FnMut(Progress),
) -> Result<Report, IngestError> {
    let key = format!("iphone:{}", backup.info().device_id);
    let folder = snapshot_folder("ingest", archive.folder(), &key)?;
    run_backup(archive, backup, &folder, contacts, &mut on_progress)
}

fn run_backup(
    archive: &mut Archive,
    backup: &Unlocked,
    folder: &Path,
    contacts: Option<&Path>,
    on_progress: &mut impl FnMut(Progress),
) -> Result<Report, IngestError> {
    let info = backup.info();
    let contents = backup.open(folder, |done, total| {
        on_progress(Progress {
            stage: Stage::Snapshot,
            done,
            total,
        });
    })?;
    let excluded_from_backups = contents.excluded_from_backups;
    let result = save(
        archive,
        contents.database(),
        Device::IPhone(&info.device_id),
        info.made_at_ms,
        &Root::Backup(&contents),
        contacts,
        on_progress,
    );
    let leftover = contents.remove();
    match result {
        Ok(mut report) => {
            report.snapshot_backed_up = !excluded_from_backups;
            report.leftover_snapshot = leftover;
            Ok(report)
        }
        Err(err) => Err(err.after_snapshot(leftover, excluded_from_backups)),
    }
}

/// Where to look for the files of a Mac's attachments.
pub(crate) fn attachment_folder(
    given: Option<&str>,
    mac: &Mac,
) -> Result<Root<'static>, IngestError> {
    match (given, mac) {
        (Some(root), _) if !Path::new(root).join("Attachments").is_dir() => {
            Err(IngestError::NoAttachments(root.into()))
        }
        (Some(root), _) => Ok(Root::In(root.trim_end_matches('/').to_owned())),
        (None, Mac::This) => Ok(Root::Here),
        (None, Mac::Named(_)) => Ok(Root::Unknown),
    }
}

/// When a snapshot the user gave us was made.
pub(crate) fn taken_at_ms(path: &Path) -> Result<i64, IngestError> {
    snapshot::taken_at_ms(path).map_err(|err| match err.kind() {
        io::ErrorKind::NotFound => IngestError::Access(AccessError::Missing),
        io::ErrorKind::PermissionDenied => IngestError::Access(AccessError::Denied),
        _ => IngestError::Io(path.to_path_buf(), err),
    })
}

/// Make a snapshot in a folder only we use.
pub(crate) fn make_snapshot(
    db: &Path,
    folder: &Path,
    on_progress: &mut impl FnMut(Progress),
) -> Result<Snapshot, IngestError> {
    snapshot::create(db, &Destination::Folder(folder.to_path_buf()), |now| {
        on_progress(Progress {
            stage: Stage::Snapshot,
            done: now.copied_bytes,
            total: now.total_bytes,
        });
    })
    .map_err(|err| match err {
        SnapshotError::Access(err) => IngestError::Access(err),
        err => IngestError::Snapshot(err),
    })
}

fn run_live(
    archive: &mut Archive,
    db: &Path,
    key: &str,
    folder: &Path,
    root: &Root,
    contacts: Option<&Path>,
    on_progress: &mut impl FnMut(Progress),
) -> Result<Report, IngestError> {
    let made = make_snapshot(db, folder, on_progress)?;
    let result = save(
        archive,
        &made.path,
        Device::Mac(key),
        made.taken_at_ms,
        root,
        contacts,
        on_progress,
    );
    match result {
        Ok(mut report) => {
            report.snapshot_backed_up = !made.excluded_from_backups;
            // Failed runs leave theirs for a retry, which this was.
            remove_older_snapshots(folder, &made.path);
            if fs::remove_file(&made.path).is_err() {
                report.leftover_snapshot = Some(made.path.clone());
            }
            Ok(report)
        }
        // The messages are saved, so the snapshot has nothing more to give, and
        // the drive may be full.
        Err(err @ IngestError::Files(_)) => {
            remove_older_snapshots(folder, &made.path);
            let deleted = fs::remove_file(&made.path).is_ok();
            Err(err.after_snapshot((!deleted).then_some(made.path), made.excluded_from_backups))
        }
        Err(err) => Err(err.after_snapshot(Some(made.path), made.excluded_from_backups)),
    }
}

/// Remove finished snapshots of earlier runs from the folder only we use.
/// Best effort: a later run will try again.
pub(crate) fn remove_older_snapshots(folder: &Path, newest: &Path) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    let newest = newest.file_name().unwrap_or_default();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let text = name.to_string_lossy();
        // The names have the time in them, so their order is their age.
        if text.starts_with("chat-") && text.ends_with(".db") && name.as_os_str() < newest {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// The device a database is from, with what tells it from others of its kind.
#[derive(Clone, Copy)]
pub(crate) enum Device<'a> {
    Mac(&'a str),
    IPhone(&'a str),
}

impl<'a> Device<'a> {
    /// `kind` and `source_key` in the `source` table.
    fn row(self) -> (&'static str, &'a str) {
        match self {
            Self::Mac(key) => ("mac", key),
            Self::IPhone(key) => ("iphone_backup", key),
        }
    }
}

/// Read a snapshot into the archive.
fn save(
    archive: &mut Archive,
    snapshot: &Path,
    device: Device,
    as_of_ms: i64,
    root: &Root,
    contacts: Option<&Path>,
    on_progress: &mut impl FnMut(Progress),
) -> Result<Report, IngestError> {
    let src = source::connect(snapshot).map_err(IngestError::Access)?;
    src.set_prepared_statement_cache_capacity(32);
    let (shape, source_columns) = shape::check(&src)?;
    let archive_folder = archive.folder().to_path_buf();
    let db = &mut archive.db;

    // We hold the archive's lock, so whatever is still marked running isn't.
    db.execute(
        "UPDATE ingest_run SET status = 'failed', error = 'interrupted', finished_at_ms = ?1
         WHERE status = 'running'",
        [now_ms()],
    )?;
    db.execute(
        "INSERT OR IGNORE INTO source (kind, source_key) VALUES (?1, ?2)",
        device.row(),
    )?;
    let source_id: i64 = db.query_row(
        "SELECT source_id FROM source WHERE kind = ?1 AND source_key = ?2",
        device.row(),
        |r| r.get(0),
    )?;
    db.execute(
        "INSERT INTO ingest_run (source_id, source_as_of_ms, kind, status, started_at_ms,
                                 imessage_database_version, source_columns)
         VALUES (?1, ?2, 'ingest', 'running', ?3, ?4, ?5)",
        params![
            source_id,
            as_of_ms,
            now_ms(),
            IMESSAGE_DATABASE_VERSION,
            source_columns
        ],
    )?;
    let run_id = db.last_insert_rowid();

    let book = contacts.map(Book::read).transpose();
    let report = Report {
        shape,
        contacts_problem: book.as_ref().err().copied(),
        ..Report::default()
    };
    let run = SourceRun {
        source_id,
        run_id,
        as_of_ms,
    };
    let book = book.ok().flatten();
    let result = save_all(&src, db, run, book.as_ref(), report, on_progress);
    let (mut report, wanted) = match result {
        Ok(saved) => saved,
        Err(err) => {
            // The first error is the one that matters.
            let _ = db.execute(
                "UPDATE ingest_run SET status = 'failed', error = ?2, finished_at_ms = ?3
                 WHERE run_id = ?1",
                params![run_id, err.to_string(), now_ms()],
            );
            return Err(err);
        }
    };

    // Unsent text is gone from the database, but not yet from its `-wal` file.
    // If a reader is in the way, closing the archive tries again.
    let _ = archive::empty_wal(db);

    let mut files = Files {
        db: &mut *db,
        folder: &archive_folder,
        root,
        run_id,
        outdated: report.outdated,
    };
    let copied = files
        .copy(&wanted, &mut report, on_progress)
        .and_then(|()| files.remove_unused())
        .and_then(|()| count_attachments(db, source_id, run_id, &mut report));
    if let Err(err) = copied {
        let err = IngestError::Files(Box::new(err));
        // Still a complete run: we know everything this source has.
        let _ = db.execute(
            "UPDATE ingest_run SET error = ?2, finished_at_ms = ?3 WHERE run_id = ?1",
            params![run_id, err.to_string(), now_ms()],
        );
        return Err(err);
    }
    Ok(report)
}

/// Count which of this source's attachments we have, from any device, and why not
/// the others.
fn count_attachments(
    db: &Connection,
    source_id: i64,
    run_id: i64,
    report: &mut Report,
) -> Result<(), IngestError> {
    let mut statement = db.prepare(
        "SELECT CASE WHEN EXISTS (
                         SELECT 1 FROM attachment o
                         WHERE coalesce(o.same_as, o.attachment_id) =
                               coalesce(a.same_as, a.attachment_id)
                           AND o.copy_status = 'stored')
                     THEN 'stored' ELSE coalesce(a.copy_status, 'unparsed') END,
                coalesce(a.missing_detail, 'unknown format'), COUNT(*)
         FROM attachment_source s LEFT JOIN attachment a ON a.guid = s.attachment_guid
         WHERE s.source_id = ?1 AND s.source_state != 'gone' GROUP BY 1, 2",
    )?;
    let mut rows = statement.query([source_id])?;
    while let Some(row) = rows.next()? {
        let (status, why): (String, String) = (row.get(0)?, row.get(1)?);
        let count = row.get::<_, i64>(2)? as u64;
        match status.as_str() {
            "stored" => report.attachments_stored += count,
            "missing" => *report.attachments_missing.entry(why).or_default() += count,
            _ => *report.attachments_unreadable.entry(why).or_default() += count,
        }
    }
    let without = report.attachments_missing.values().sum::<u64>()
        + report.attachments_unreadable.values().sum::<u64>();
    db.execute(
        "UPDATE ingest_run SET attachments_stored = ?2, attachments_missing = ?3,
                               finished_at_ms = ?4
         WHERE run_id = ?1",
        params![
            run_id,
            report.attachments_stored as i64,
            without as i64,
            now_ms()
        ],
    )?;
    Ok(())
}

/// Which run this is, of what, from when.
struct SourceRun {
    source_id: i64,
    run_id: i64,
    as_of_ms: i64,
}

fn save_all(
    src: &Connection,
    db: &mut Connection,
    SourceRun {
        source_id,
        run_id,
        as_of_ms,
    }: SourceRun,
    book: Option<&Book>,
    mut report: Report,
    on_progress: &mut impl FnMut(Progress),
) -> Result<(Report, Vec<(String, Attachment)>), IngestError> {
    // Some drives can't lock the archive's folder. Taking SQLite's lock before
    // looking keeps another run from finishing between that and our changes.
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let newest: Option<i64> = tx.query_row(
        "SELECT MAX(source_as_of_ms) FROM ingest_run
         WHERE source_id = ?1 AND status = 'complete'",
        [source_id],
        |r| r.get(0),
    )?;
    report.outdated = newest.is_some_and(|newest| newest > as_of_ms);
    let mut run = store::Run {
        src,
        tx: &tx,
        source_id,
        run_id,
        as_of_ms,
        book,
        outdated: report.outdated,
        // Counting replies means searching every message for every message.
        has_recoverable: Capabilities::determine(src)?.recoverable_messages,
        report,
        handles: HashMap::new(),
        chats: HashMap::new(),
        attachments: HashMap::new(),
        unsent_attachments: HashSet::new(),
        healed: HashSet::new(),
        wanted: Vec::new(),
    };
    run.everything(on_progress)?;
    let (mut report, wanted) = (run.report, run.wanted);

    (report.first_message_ms, report.last_message_ms) = tx.query_row(
        "SELECT MIN(m.sent_at_ms), MAX(m.sent_at_ms)
         FROM message m JOIN message_source s ON s.message_guid = m.guid
         WHERE s.source_id = ?1 AND s.source_state != 'gone'
           AND m.sent_at_ms > 978307200000", // Apple's zero: no date
        [source_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let count = |sql: &str| {
        tx.query_row(sql, [], |r| r.get::<_, i64>(0))
            .map(|n| n as u64)
    };
    report.conversations =
        count("SELECT COUNT(*) FROM conversation WHERE merged_into IS NULL AND message_count > 0")?;
    report.people = count("SELECT COUNT(DISTINCT participant_id) FROM handle")?;
    report.people_in_contacts = count(
        "SELECT COUNT(DISTINCT participant_id) FROM handle JOIN handle_contact USING (handle_id)",
    )?;

    tx.execute(
        "UPDATE ingest_run
         SET status = 'complete', finished_at_ms = ?2, messages_seen = ?3, messages_new = ?4,
             messages_changed = ?5, parse_failures = ?6
         WHERE run_id = ?1",
        params![
            run_id,
            now_ms(),
            report.messages_seen as i64,
            report.messages_new as i64,
            report.messages_changed as i64,
            report.problems.values().sum::<u64>() as i64
        ],
    )?;
    tx.commit()?;
    Ok((report, wanted))
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as i64)
}

/// What tells one Mac from another in the `source` table.
pub(crate) fn source_key(mac: &Mac) -> Result<String, IngestError> {
    match mac {
        Mac::Named(name) => Ok(format!("name:{}", name.trim())),
        Mac::This => hardware_id()
            .map(|id| format!("hardware:{id}"))
            .ok_or(IngestError::UnknownMac),
    }
}

/// The hardware UUID, which stays the same when macOS is reinstalled. It is only
/// ever stored in the archive.
#[cfg(target_os = "macos")]
fn hardware_id() -> Option<String> {
    let out = std::process::Command::new("/usr/sbin/ioreg")
        .args(["-rd1", "-c", "IOPlatformExpertDevice"])
        .output()
        .ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    let line = text
        .lines()
        .find(|line| line.contains("\"IOPlatformUUID\""))?;
    let id = line.split_once('=')?.1.trim().trim_matches('"');
    (!id.is_empty()).then(|| id.to_owned())
}

#[cfg(not(target_os = "macos"))]
fn hardware_id() -> Option<String> {
    None
}

/// A date for people to read, in this Mac's time zone, such as `4 Mar 2025`.
pub fn format_day(ms: i64) -> String {
    format(ms, "%-d %b %Y")
}

/// The same with the time, like `31 May 2024 14:05`.
pub fn format_time(ms: i64) -> String {
    format(ms, "%-d %b %Y %H:%M")
}

fn format(ms: i64, pattern: &str) -> String {
    match Local.timestamp_millis_opt(ms).single() {
        Some(time) => time.format(pattern).to_string(),
        None => "unknown date".into(),
    }
}
