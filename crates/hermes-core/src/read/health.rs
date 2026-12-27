//! What the archive knows about itself (#53).
//!
//! It never says that anything is safe to delete: a device can have newer
//! messages, or some that are only in iCloud, and the archive can't see either.

use std::{
    cmp::Reverse,
    collections::{BTreeMap, HashMap, HashSet},
    fs, io,
    path::Path,
};

use imessage_database::rusqlite::{self, Connection, OptionalExtension, params};

use super::{
    FileKind, Reader,
    conversations::{self, People},
};
use crate::{
    archive::{self, ArchiveError},
    ingest::{self, Mac, files::NOT_COPIED_YET},
    verify::Verdict,
};

/// How many saves and checks to show.
const RECENT: usize = 20;

/// Apple's zero, which stands for "no date".
const NO_DATE_MS: i64 = 978_307_200_000;

/// Whether an attachment is data that Messages doesn't show as a file. Only what
/// we are sure of: hidden ones, and the data behind link previews and apps, which
/// has no type and a name of its own (#28).
const IS_BACKGROUND: &str = "(a.is_hidden OR (
    a.mime_type IS NULL AND coalesce(a.transfer_name, '') LIKE '%.pluginPayloadAttachment'))";

/// Facts about an archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Health {
    /// Every device that messages were saved from, oldest first.
    pub devices: Vec<Device>,
    /// Reactions and group events are not counted.
    pub message_count: u64,
    /// The first and last message in the archive, from any device.
    pub dates: Option<Dates>,
    pub space: Space,
    /// The latest saves and checks, newest first.
    pub activity: Vec<Activity>,
    /// How many files are not in the archive, by what they are and why.
    pub unsaved_files: Vec<UnsavedFiles>,
    /// Messages and reactions that are saved, but that we can't show yet, by
    /// reason. Names of columns only, no content.
    pub unread_messages: BTreeMap<String, u64>,
    /// The same for chats. Their messages are listed without a conversation.
    pub unread_chats: BTreeMap<String, u64>,
}

/// A first and a last date. Says nothing about gaps in between.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dates {
    pub first_ms: i64,
    pub last_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    /// Ours. Stays the same from one run to the next.
    pub id: i64,
    /// "This Mac", "iPhone" or the name that was given for it.
    pub name: String,
    /// When a save of its messages last finished.
    pub last_saved_at_ms: Option<i64>,
    /// How recent what we have from it is: when the newest snapshot or backup
    /// that we saved was made.
    pub as_of_ms: Option<i64>,
    /// How its last save went, not counting one that hasn't finished.
    pub last_outcome: Option<Outcome>,
    /// The messages it has ever given us.
    pub dates: Option<Dates>,
    /// The messages it still had at the last save. The others may have been
    /// deleted, or moved to iCloud: we can't tell.
    pub dates_on_device: Option<Dates>,
    pub last_check: Option<Check>,
}

/// How a save went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Saved,
    /// The messages were saved, but not every file was looked at: it is still
    /// copying, or was interrupted.
    FilesUnfinished,
    /// The messages were saved, but copying files stopped. The reason can name
    /// a folder.
    FilesFailed(String),
    /// Nothing was saved. The reason can name a folder.
    Failed(String),
    /// It is still going, or was interrupted.
    Unfinished,
}

/// One save of a device's messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Save {
    pub outcome: Outcome,
    /// Messages that were not in the archive before, from any device. Reactions
    /// and group events are not counted.
    pub new_messages: u64,
    /// Files that were first copied then. The same file sent twice is one, and
    /// one that was copied again since counts there instead.
    pub new_files: BTreeMap<FileKind, u64>,
}

/// What a `hermes verify` found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Check {
    pub at_ms: i64,
    pub verdict: Verdict,
    /// Reactions included.
    pub messages_seen: u64,
    pub files_seen: u64,
    /// Rows and files that were new or changed since the last save.
    pub not_saved_yet: u64,
    /// Rows that were missing or different, though they had been saved.
    pub rows_wrong: u64,
    /// Files in the archive that are damaged or gone, whichever device they are
    /// from.
    pub files_damaged: u64,
    pub files_repaired: u64,
    /// Files on the device that could not be read, or differ from our copy.
    pub files_unsure: u64,
    /// Files we didn't look at: nobody said where they are, or we don't
    /// understand Apple's record of them.
    pub files_unchecked: u64,
    /// Files that were neither on the device nor in the archive.
    pub files_missing: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Activity {
    /// When it finished or, if it didn't, started.
    pub at_ms: i64,
    /// The [`Device::id`].
    pub device: i64,
    pub kind: ActivityKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActivityKind {
    Save(Save),
    Check(Check),
}

/// Sizes in bytes. A copy on the same drive as Messages can share its space with
/// the original, so the drive may have lost less than this.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Space {
    pub files: u64,
    pub database: u64,
}

impl Space {
    pub fn total(&self) -> u64 {
        self.files + self.database
    }
}

/// Why we don't have a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum FileProblem {
    /// It wasn't on the device. We can't tell if it is in iCloud (#28).
    Missing,
    /// We haven't looked for it: a save is still going, or stopped early.
    NotCopiedYet,
    /// It was there, but reading it failed.
    Unreadable,
    /// We don't understand Apple's record of it, so we didn't look.
    Unknown,
}

/// Files that are not in the archive for the same reason.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct UnsavedFiles {
    /// Data that Messages doesn't show as a file, such as that behind a link
    /// preview.
    pub is_background: bool,
    pub kind: FileKind,
    pub problem: FileProblem,
    pub reason: String,
    pub count: u64,
}

/// One file that is not in the archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsavedFile {
    pub name: Option<String>,
    pub kind: FileKind,
    pub is_background: bool,
    pub problem: FileProblem,
    pub reason: String,
    /// When the first message or reaction with it was sent.
    pub sent_at_ms: Option<i64>,
    /// That message, unless it was a reaction.
    pub message: Option<i64>,
    pub conversation: Option<i64>,
    /// The conversation's title.
    pub conversation_title: Option<String>,
}

/// What it comes down to, worst first. The best one is only that we know of no
/// problem, as of the last save.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    NothingSaved,
    /// The last save of a device failed, or could not copy every file. One that
    /// failed before it could read the messages leaves no trace in the archive.
    LastSaveFailed,
    /// The last check found something wrong, not only something new.
    CheckFoundProblem,
    /// Some files that people would miss were never copied.
    FilesMissing,
    /// Everything we found is saved, but some of it can't be shown yet.
    NotAllShown,
    NoKnownProblem,
}

impl Health {
    pub fn status(&self) -> Status {
        let failed = |device: &Device| {
            matches!(
                device.last_outcome,
                Some(Outcome::Failed(_) | Outcome::FilesFailed(_))
            )
        };
        let checks = || self.devices.iter().filter_map(|device| device.last_check);
        // Every check looks at all files in the archive, whatever the device.
        let damaged = checks()
            .max_by_key(|check| check.at_ms)
            .is_some_and(|check| check.files_damaged > 0);
        if self.devices.iter().all(|d| d.last_saved_at_ms.is_none()) {
            Status::NothingSaved
        } else if self.devices.iter().any(failed) {
            Status::LastSaveFailed
        } else if damaged || checks().any(|check| check.rows_wrong + check.files_unsure > 0) {
            Status::CheckFoundProblem
        } else if self.unsaved_files.iter().any(|files| !files.is_background) {
            Status::FilesMissing
        } else if !self.unread_messages.is_empty() || !self.unread_chats.is_empty() {
            Status::NotAllShown
        } else {
            Status::NoKnownProblem
        }
    }

    pub fn device(&self, id: i64) -> Option<&Device> {
        self.devices.iter().find(|device| device.id == id)
    }
}

impl Reader {
    /// How the archive is doing.
    pub fn health(&self) -> Result<Health, ArchiveError> {
        let mut health = self.at_one_moment(|db| {
            let (message_count, dates) = db.query_row(
                "SELECT count(*) FILTER (WHERE kind = 'message'),
                        min(sent_at_ms) FILTER (WHERE sent_at_ms > ?1),
                        max(sent_at_ms) FILTER (WHERE sent_at_ms > ?1) FROM message",
                [NO_DATE_MS],
                |r| Ok((r.get::<_, i64>(0)? as u64, dates(r.get(1)?, r.get(2)?))),
            )?;
            let files: i64 = db.query_row(
                "SELECT coalesce(sum(size_bytes), 0) FROM file_blob",
                [],
                |r| r.get(0),
            )?;
            let mut unsaved: BTreeMap<_, u64> = BTreeMap::new();
            for (_, file) in unsaved_files(db)? {
                let key = (file.is_background, file.kind, file.problem, file.reason);
                *unsaved.entry(key).or_default() += 1;
            }
            Ok(Health {
                devices: devices(db)?,
                message_count,
                dates,
                space: Space {
                    files: files as u64,
                    database: 0,
                },
                activity: activity(db)?,
                unsaved_files: unsaved
                    .into_iter()
                    .map(
                        |((is_background, kind, problem, reason), count)| UnsavedFiles {
                            is_background,
                            kind,
                            problem,
                            reason,
                            count,
                        },
                    )
                    .collect(),
                unread_messages: unread(db, "message_raw")?,
                unread_chats: unread(db, "chat_raw")?,
            })
        })?;
        health.space.database = database_size(&self.folder)?;
        Ok(health)
    }

    /// The files that are not in the archive: first those that people would
    /// miss, then by date, newest first.
    pub fn unsaved_files(&self) -> Result<Vec<UnsavedFile>, ArchiveError> {
        self.at_one_moment(|db| {
            let titles: HashMap<i64, String> = conversations::load(db, &People::load(db)?, None)?
                .into_iter()
                .map(|c| (c.id, c.title))
                .collect();
            let mut found = Vec::new();
            for (row, mut file) in unsaved_files(db)? {
                if let Some((sent, message, conversation)) = place(db, &row)? {
                    file.sent_at_ms = sent;
                    file.message = message;
                    file.conversation = conversation;
                    file.conversation_title = conversation.and_then(|id| titles.get(&id).cloned());
                }
                found.push(file);
            }
            found.sort_by_key(|file| (file.is_background, Reverse(file.sent_at_ms)));
            Ok(found)
        })
    }
}

fn dates(first: Option<i64>, last: Option<i64>) -> Option<Dates> {
    Some(Dates {
        first_ms: first?,
        last_ms: last?,
    })
}

/// The database with what SQLite keeps next to it.
fn database_size(folder: &Path) -> Result<u64, ArchiveError> {
    let mut total = 0;
    for ending in ["", "-wal", "-shm"] {
        let path = folder.join(format!("{}{ending}", archive::DATABASE_NAME));
        total += match fs::metadata(&path) {
            Ok(found) => found.len(),
            Err(err) if err.kind() == io::ErrorKind::NotFound => 0,
            Err(err) => return Err(ArchiveError::Io(path, err)),
        };
    }
    Ok(total)
}

/// Rows we could not parse, by reason.
fn unread(db: &Connection, table: &str) -> rusqlite::Result<BTreeMap<String, u64>> {
    db.prepare(&format!(
        "SELECT parse_error, count(*) FROM {table} WHERE parse_error IS NOT NULL GROUP BY 1"
    ))?
    .query_map([], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64)))?
    .collect()
}

fn devices(db: &Connection) -> rusqlite::Result<Vec<Device>> {
    let mut ranges: HashMap<i64, (Option<Dates>, Option<Dates>)> = HashMap::new();
    let mut statement = db.prepare(
        "SELECT s.source_id, min(m.sent_at_ms), max(m.sent_at_ms),
                min(m.sent_at_ms) FILTER (WHERE s.source_state != 'gone'),
                max(m.sent_at_ms) FILTER (WHERE s.source_state != 'gone')
         FROM message m JOIN message_source s ON s.message_guid = m.guid
         WHERE m.sent_at_ms > ?1 GROUP BY 1",
    )?;
    let mut rows = statement.query([NO_DATE_MS])?;
    while let Some(row) = rows.next()? {
        let ever = dates(row.get(1)?, row.get(2)?);
        ranges.insert(row.get(0)?, (ever, dates(row.get(3)?, row.get(4)?)));
    }

    let unfinished = unfinished(db)?;
    let mut last_run = db.prepare(
        "SELECT run_id, status, error FROM ingest_run
         WHERE source_id = ?1 AND status != 'running' ORDER BY run_id DESC LIMIT 1",
    )?;
    let mut last_check = db.prepare(&format!(
        "SELECT {CHECK} FROM verify_check WHERE source_id = ?1 ORDER BY check_id DESC LIMIT 1"
    ))?;
    let mut statement = db.prepare(
        "SELECT s.source_id, s.kind, s.source_key, max(r.finished_at_ms), max(r.source_as_of_ms)
         FROM source s LEFT JOIN ingest_run r
             ON r.source_id = s.source_id AND r.status = 'complete'
         GROUP BY 1 ORDER BY 1",
    )?;
    let mut found = Vec::new();
    let mut keys = Vec::new();
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let id = row.get(0)?;
        let (dates, dates_on_device) = ranges.remove(&id).unwrap_or_default();
        keys.push((row.get(1)?, row.get(2)?));
        found.push(Device {
            id,
            name: String::new(),
            last_saved_at_ms: row.get(3)?,
            as_of_ms: row.get(4)?,
            last_outcome: last_run
                .query_row([id], |r| {
                    Ok(outcome(
                        r.get(1)?,
                        r.get(2)?,
                        unfinished.contains(&r.get(0)?),
                    ))
                })
                .optional()?,
            dates,
            dates_on_device,
            last_check: last_check.query_row([id], |r| check(r, 0)).optional()?,
        });
    }
    for (device, name) in found.iter_mut().zip(names(&keys)) {
        device.name = name;
    }
    Ok(found)
}

/// What to call each device, from its `kind` and `source_key`. Never shows the
/// key itself, unless it is a name that was given.
fn names(keys: &[(String, String)]) -> Vec<String> {
    // Asking for this Mac's own key starts another program.
    let this = keys
        .iter()
        .any(|(_, key)| key.starts_with("hardware:"))
        .then(|| ingest::source_key(&Mac::This).ok())
        .flatten();
    let mut names: Vec<String> = keys
        .iter()
        .map(|(kind, key)| match key.strip_prefix("name:") {
            _ if kind == "iphone_backup" => "iPhone".into(),
            Some(name) => name.into(),
            None if this.as_ref() == Some(key) => "This Mac".into(),
            None => "Mac".into(),
        })
        .collect();
    for name in ["iPhone", "Mac"] {
        let same: Vec<usize> = (0..names.len()).filter(|at| names[*at] == name).collect();
        if same.len() > 1 {
            for (number, at) in (1..).zip(same) {
                names[at] = format!("{name} {number}");
            }
        }
    }
    names
}

/// The last run of each device that saved its messages, if it hasn't looked at
/// every file yet. Runs look at all of a device's files, so older ones no longer
/// matter.
fn unfinished(db: &Connection) -> rusqlite::Result<HashSet<i64>> {
    db.prepare(
        "SELECT max(r.run_id) FROM ingest_run r
         WHERE r.status = 'complete' AND r.source_id IN (
             SELECT s.source_id
             FROM attachment a JOIN attachment_source s ON s.attachment_guid = a.guid
             WHERE a.copy_status = 'missing' AND a.missing_detail = ?1
               AND s.source_state != 'gone')
         GROUP BY r.source_id",
    )?
    .query_map([NOT_COPIED_YET], |r| r.get(0))?
    .collect()
}

fn outcome(status: String, error: Option<String>, files_unfinished: bool) -> Outcome {
    match (status.as_str(), error) {
        ("running", _) => Outcome::Unfinished,
        ("complete", None) if files_unfinished => Outcome::FilesUnfinished,
        ("complete", None) => Outcome::Saved,
        ("complete", Some(error)) => Outcome::FilesFailed(error),
        (_, error) => Outcome::Failed(error.unwrap_or_else(|| "unknown reason".into())),
    }
}

/// The columns that [`check`] reads.
const CHECK: &str = "finished_at_ms, verdict, messages_seen, files_seen, not_saved_yet,
    rows_wrong, files_damaged, files_repaired, files_unsure, files_missing, files_unchecked";

fn check(row: &rusqlite::Row<'_>, from: usize) -> rusqlite::Result<Check> {
    let count = |at: usize| row.get::<_, i64>(from + at).map(|n| n as u64);
    Ok(Check {
        at_ms: row.get(from)?,
        verdict: Verdict::from_name(&row.get::<_, String>(from + 1)?),
        messages_seen: count(2)?,
        files_seen: count(3)?,
        not_saved_yet: count(4)?,
        rows_wrong: count(5)?,
        files_damaged: count(6)?,
        files_repaired: count(7)?,
        files_unsure: count(8)?,
        files_missing: count(9)?,
        files_unchecked: count(10)?,
    })
}

fn activity(db: &Connection) -> rusqlite::Result<Vec<Activity>> {
    let mut messages = new_messages(db)?;
    let mut files = new_files(db)?;
    let unfinished = unfinished(db)?;
    let mut found = Vec::new();
    let mut statement = db.prepare(
        // The next run notices an interrupted one, and marks it finished only then.
        "SELECT run_id, source_id, iif(error = 'interrupted', started_at_ms,
                                       coalesce(finished_at_ms, started_at_ms)), status, error
         FROM ingest_run ORDER BY run_id DESC LIMIT ?1",
    )?;
    let mut rows = statement.query([RECENT as i64])?;
    while let Some(row) = rows.next()? {
        let run: i64 = row.get(0)?;
        found.push(Activity {
            at_ms: row.get(2)?,
            device: row.get(1)?,
            kind: ActivityKind::Save(Save {
                outcome: outcome(row.get(3)?, row.get(4)?, unfinished.contains(&run)),
                new_messages: messages.remove(&run).unwrap_or_default(),
                new_files: files.remove(&run).unwrap_or_default(),
            }),
        });
    }
    let mut statement = db.prepare(&format!(
        "SELECT source_id, {CHECK} FROM verify_check ORDER BY check_id DESC LIMIT ?1"
    ))?;
    let mut rows = statement.query([RECENT as i64])?;
    while let Some(row) = rows.next()? {
        let check = check(row, 1)?;
        found.push(Activity {
            at_ms: check.at_ms,
            device: row.get(0)?,
            kind: ActivityKind::Check(check),
        });
    }
    found.sort_by_key(|activity| Reverse(activity.at_ms));
    found.truncate(RECENT);
    Ok(found)
}

/// How many messages each run was the first to find, on any device.
fn new_messages(db: &Connection) -> rusqlite::Result<HashMap<i64, u64>> {
    db.prepare(
        "SELECT run, count(*) FROM (
             SELECT min(s.first_seen_run_id) AS run
             FROM message m JOIN message_source s ON s.message_guid = m.guid
             WHERE m.kind = 'message' GROUP BY m.message_id)
         GROUP BY run",
    )?
    .query_map([], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64)))?
    .collect()
}

/// The files each run was the first to copy. Only one run can be going at a time,
/// so a file is from the last one that started before it was stored.
fn new_files(db: &Connection) -> rusqlite::Result<HashMap<i64, BTreeMap<FileKind, u64>>> {
    let runs: Vec<(i64, i64)> = db
        .prepare("SELECT started_at_ms, run_id FROM ingest_run ORDER BY 1, 2")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let mut found: HashMap<i64, BTreeMap<FileKind, u64>> = HashMap::new();
    // With min(), SQLite takes the other columns from the same row.
    let mut statement = db.prepare(&format!(
        "SELECT f.stored_at_ms, {KIND}, min({IS_BACKGROUND})
         FROM file_blob f JOIN attachment a ON a.blob_sha256 = f.sha256 GROUP BY f.sha256"
    ))?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let stored_at: i64 = row.get(0)?;
        let after = runs.partition_point(|(started_at, _)| *started_at <= stored_at);
        let is_background: bool = row.get(5)?;
        if let Some((_, run)) = after.checked_sub(1).map(|at| runs[at])
            && !is_background
        {
            let kinds = found.entry(run).or_default();
            *kinds.entry(kind(row, 1)?).or_default() += 1;
        }
    }
    Ok(found)
}

/// The columns that [`kind`] reads.
const KIND: &str = "a.media_kind, a.is_sticker, a.transfer_name, a.mime_type";

fn kind(row: &rusqlite::Row<'_>, from: usize) -> rusqlite::Result<FileKind> {
    let (name, mime_type): (Option<String>, Option<String>) =
        (row.get(from + 2)?, row.get(from + 3)?);
    Ok(FileKind::new(
        &row.get::<_, String>(from)?,
        row.get(from + 1)?,
        name.as_deref(),
        mime_type.as_deref(),
    ))
}

/// Where an attachment's row is.
enum Row {
    /// The id shared by every device's row for it.
    Item(i64),
    /// Only Apple's row, by its guid.
    Raw(String),
}

/// Every file we don't have, each once, without where it was sent.
fn unsaved_files(db: &Connection) -> rusqlite::Result<Vec<(Row, UnsavedFile)>> {
    let mut found = Vec::new();
    let mut statement = db.prepare(&format!(
        "SELECT coalesce(a.same_as, a.attachment_id), {KIND}, p.copy_status, p.missing_detail,
                min({IS_BACKGROUND})
         FROM v_attachment_problem p JOIN attachment a USING (attachment_id) GROUP BY 1"
    ))?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let detail: Option<String> = row.get(6)?;
        let problem = match row.get::<_, String>(5)?.as_str() {
            "missing" if detail.as_deref() == Some(NOT_COPIED_YET) => FileProblem::NotCopiedYet,
            "missing" => FileProblem::Missing,
            _ => FileProblem::Unreadable,
        };
        let file = UnsavedFile {
            name: row.get(3)?,
            kind: kind(row, 1)?,
            is_background: row.get(7)?,
            ..unsaved(problem, detail)
        };
        found.push((Row::Item(row.get(0)?), file));
    }
    let mut statement = db.prepare(
        "SELECT guid, missing_detail FROM v_attachment_problem WHERE copy_status = 'unparsed'",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let file = unsaved(FileProblem::Unknown, row.get(1)?);
        found.push((Row::Raw(row.get(0)?), file));
    }
    Ok(found)
}

fn unsaved(problem: FileProblem, reason: Option<String>) -> UnsavedFile {
    UnsavedFile {
        name: None,
        kind: FileKind::Other,
        is_background: false,
        problem,
        reason: reason.unwrap_or_else(|| "unknown reason".into()),
        sent_at_ms: None,
        message: None,
        conversation: None,
        conversation_title: None,
    }
}

/// When a file was first sent, in which message, and in which conversation.
type Sent = (Option<i64>, Option<i64>, Option<i64>);

fn place(db: &Connection, row: &Row) -> rusqlite::Result<Option<Sent>> {
    let read = |r: &rusqlite::Row<'_>| Ok((r.get(0)?, r.get(1)?, r.get(2)?));
    match row {
        // A sticker can also be a reaction.
        Row::Item(item) => db
            .prepare_cached(
                "WITH same AS (SELECT attachment_id FROM attachment a
                               WHERE coalesce(a.same_as, a.attachment_id) = ?1),
                      sent AS (
                          SELECT nullif(m.sent_at_ms, ?2) AS at, m.message_id AS message, m.chat_id AS chat_id
                          FROM same JOIN message_attachment USING (attachment_id)
                                    JOIN message m USING (message_id)
                          UNION ALL
                          SELECT nullif(r.reacted_at_ms, ?2), NULL, r.chat_id
                          FROM same JOIN reaction r USING (attachment_id))
                 SELECT at, message, conversation_id FROM sent LEFT JOIN chat USING (chat_id)
                 ORDER BY at NULLS LAST, message LIMIT 1",
            )?
            .query_row(params![item, NO_DATE_MS], read),
        Row::Raw(guid) => db
            .prepare_cached(
                "SELECT nullif(m.sent_at_ms, ?2), m.message_id, c.conversation_id
                 FROM message_attachment_raw l JOIN message m ON m.guid = l.message_guid
                                               LEFT JOIN chat c USING (chat_id)
                 WHERE l.attachment_guid = ?1 ORDER BY 1 NULLS LAST, 2 LIMIT 1",
            )?
            .query_row(params![guid, NO_DATE_MS], read),
    }
    .optional()
}

#[cfg(test)]
mod tests;
