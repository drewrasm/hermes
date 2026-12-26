//! Ingest: read a snapshot and save what's in it to the archive (#9).
//!
//! Messages, chats, people and reactions are saved in one transaction, so an
//! interrupted run leaves the archive as it was. Attachment files aren't copied
//! yet: their rows are saved as `missing`.
//!
//! The rules for combining sources and runs are in `docs/schema.md` > Sources.

mod merge;
mod parse;
mod shape;
mod store;
#[cfg(test)]
mod tests;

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
    tables::capabilities::Capabilities,
};

pub use self::shape::ShapeReport;
use crate::{
    archive::{Archive, ArchiveError},
    snapshot::{self, Destination, SnapshotError},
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
}

/// How far a stage has got. The unit depends on the stage: bytes for a
/// snapshot, messages for messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub stage: Stage,
    pub done: u64,
    pub total: u64,
}

impl Progress {
    fn new(stage: Stage, done: usize, total: usize) -> Self {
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
    /// Attachments in the archive, from any source, whose file we don't have.
    pub attachments_missing: u64,
    /// Date of the first and last message in this source, in Unix milliseconds.
    pub first_message_ms: Option<i64>,
    pub last_message_ms: Option<i64>,
    pub conversations: u64,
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

/// Why nothing was saved. The archive is as it was before the run.
#[derive(Debug)]
pub enum IngestError {
    Access(AccessError),
    Snapshot(SnapshotError),
    Archive(ArchiveError),
    /// `table.column` that we can't do without.
    MissingColumns(Vec<String>),
    /// Can't tell which Mac this is, so it needs a name.
    UnknownMac,
    /// The crate could not read something.
    Source(TableError),
    Sqlite(rusqlite::Error),
    Io(PathBuf, io::Error),
    /// Something went wrong after we made a snapshot, which is still there.
    AfterSnapshot {
        path: PathBuf,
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
            Self::MissingColumns(names) => write!(
                f,
                "this Messages database is missing columns Hermes needs: {}",
                names.join(", ")
            ),
            Self::UnknownMac => write!(f, "can't tell which Mac these messages are from"),
            Self::Source(err) => write!(f, "can't read the messages: {err}"),
            Self::Sqlite(err) => write!(f, "database error: {err}"),
            Self::Io(path, err) => write!(f, "{}: {err}", path.display()),
            Self::AfterSnapshot { err, .. } => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for IngestError {}

/// Where [`run`] puts the snapshots it makes, apart from those the user made.
/// Each archive and source has its own folder, so that cleaning up after one
/// can't take what another still needs.
fn snapshot_folder(archive: &Path, key: &str) -> Option<PathBuf> {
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
    snapshot::default_folder().map(|folder| folder.join("ingest").join(format!("{hash:016x}")))
}

/// Save everything in `input` to the archive.
///
/// Can be repeated: messages we have already are only updated if they changed.
pub fn run(
    archive: &mut Archive,
    input: &Input,
    mac: &Mac,
    mut on_progress: impl FnMut(Progress),
) -> Result<Report, IngestError> {
    let key = source_key(mac)?;
    let db = match input {
        Input::Snapshot(path) => {
            let as_of = snapshot::taken_at_ms(path).map_err(|err| match err.kind() {
                io::ErrorKind::NotFound => IngestError::Access(AccessError::Missing),
                io::ErrorKind::PermissionDenied => IngestError::Access(AccessError::Denied),
                _ => IngestError::Io(path.clone(), err),
            })?;
            return save(archive, path, &key, as_of, &mut on_progress);
        }
        Input::Live(db) => db,
    };
    let folder = snapshot_folder(archive.folder(), &key).ok_or_else(|| {
        let err = io::Error::new(io::ErrorKind::NotFound, "no home directory");
        IngestError::Io(PathBuf::from("~"), err)
    })?;
    run_live(archive, db, &key, &folder, &mut on_progress)
}

fn run_live(
    archive: &mut Archive,
    db: &Path,
    key: &str,
    folder: &Path,
    on_progress: &mut impl FnMut(Progress),
) -> Result<Report, IngestError> {
    let made = snapshot::create(db, &Destination::Folder(folder.to_path_buf()), |now| {
        on_progress(Progress {
            stage: Stage::Snapshot,
            done: now.copied_bytes,
            total: now.total_bytes,
        });
    })
    .map_err(|err| match err {
        SnapshotError::Access(err) => IngestError::Access(err),
        err => IngestError::Snapshot(err),
    })?;
    let result = save(archive, &made.path, key, made.taken_at_ms, on_progress);
    match result {
        Ok(mut report) => {
            report.snapshot_backed_up = !made.excluded_from_backups;
            // Failed runs leave theirs for a retry, which this was.
            remove_older_snapshots(folder, &made.path);
            if fs::remove_file(&made.path).is_err() {
                report.leftover_snapshot = Some(made.path);
            }
            Ok(report)
        }
        Err(err) => Err(IngestError::AfterSnapshot {
            path: made.path,
            excluded_from_backups: made.excluded_from_backups,
            err: Box::new(err),
        }),
    }
}

/// Remove finished snapshots of earlier runs from the folder only we use.
/// Best effort: a later run will try again.
fn remove_older_snapshots(folder: &Path, newest: &Path) {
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

/// Read a snapshot into the archive.
fn save(
    archive: &mut Archive,
    snapshot: &Path,
    key: &str,
    as_of_ms: i64,
    on_progress: &mut impl FnMut(Progress),
) -> Result<Report, IngestError> {
    let src = source::connect(snapshot).map_err(IngestError::Access)?;
    src.set_prepared_statement_cache_capacity(32);
    let (shape, source_columns) = shape::check(&src)?;
    let db = &mut archive.db;

    // We hold the archive's lock, so whatever is still marked running isn't.
    db.execute(
        "UPDATE ingest_run SET status = 'failed', error = 'interrupted', finished_at_ms = ?1
         WHERE status = 'running'",
        [now_ms()],
    )?;
    db.execute(
        "INSERT OR IGNORE INTO source (kind, source_key) VALUES ('mac', ?1)",
        [key],
    )?;
    let source_id: i64 = db.query_row(
        "SELECT source_id FROM source WHERE kind = 'mac' AND source_key = ?1",
        [key],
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

    let report = Report {
        shape,
        ..Report::default()
    };
    let result = save_all(&src, db, source_id, run_id, as_of_ms, report, on_progress);
    if let Err(err) = &result {
        // The first error is the one that matters.
        let _ = db.execute(
            "UPDATE ingest_run SET status = 'failed', error = ?2, finished_at_ms = ?3
             WHERE run_id = ?1",
            params![run_id, err.to_string(), now_ms()],
        );
    }
    result
}

fn save_all(
    src: &Connection,
    db: &mut Connection,
    source_id: i64,
    run_id: i64,
    as_of_ms: i64,
    mut report: Report,
    on_progress: &mut impl FnMut(Progress),
) -> Result<Report, IngestError> {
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
        outdated: report.outdated,
        // Counting replies means searching every message for every message.
        has_recoverable: Capabilities::determine(src)?.recoverable_messages,
        report,
        handles: HashMap::new(),
        chats: HashMap::new(),
        attachments: HashMap::new(),
        unsent_attachments: HashSet::new(),
        healed: HashSet::new(),
    };
    run.everything(on_progress)?;
    let mut report = run.report;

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
    report.attachments_missing = count("SELECT COUNT(*) FROM v_attachment_problem")?;

    tx.execute(
        "UPDATE ingest_run
         SET status = 'complete', finished_at_ms = ?2, messages_seen = ?3, messages_new = ?4,
             messages_changed = ?5, attachments_missing = ?6, parse_failures = ?7
         WHERE run_id = ?1",
        params![
            run_id,
            now_ms(),
            report.messages_seen as i64,
            report.messages_new as i64,
            report.messages_changed as i64,
            report.attachments_missing as i64,
            report.problems.values().sum::<u64>() as i64
        ],
    )?;
    tx.commit()?;
    Ok(report)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as i64)
}

/// What tells one Mac from another in the `source` table.
fn source_key(mac: &Mac) -> Result<String, IngestError> {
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
    match Local.timestamp_millis_opt(ms).single() {
        Some(time) => time.format("%-d %b %Y").to_string(),
        None => "unknown date".into(),
    }
}
