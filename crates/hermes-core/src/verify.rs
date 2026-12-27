//! Verify: check that everything in this Mac's Messages database is in the
//! archive (#10). Never changes the messages or files in the archive, unless it is
//! asked to repair them. It only adds a line about what it found.
//!
//! It reads the source itself and compares it with what was saved, rather than
//! trusting what ingest reported. What it shares with ingest is how a row is
//! read, which guid it gets, and which of two versions of a message to keep.
//!
//! Every file in the archive is read and compared with the hash we recorded, and
//! so is every original that is still on this Mac.

mod files;

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use imessage_database::{
    rusqlite::{self, Connection, OptionalExtension, params},
    tables::{attachment::Attachment, capabilities::Capabilities, chat::Chat, table::Table as _},
};
use serde_json::{Map, Value, json};

use crate::{
    archive::Archive,
    ingest::{
        self, IngestError, Input, Mac, Progress, Stage,
        files::{NO_FOLDER, Root},
        parse::Content,
        shape::{self, RawRow},
        store::{self, Rank},
    },
    source,
};

/// Why we didn't look for the file of an attachment that doesn't parse.
const UNKNOWN_FORMAT: &str = "unknown format";

/// Rows between progress reports.
const PROGRESS_EVERY: u64 = 250;

/// What we found about one of Apple's tables. Every row is counted in `seen` and
/// in at most one of the others, except `not_understood`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Counts {
    pub seen: u64,
    /// Fine: the archive has a better or newer version, such as a later edit.
    pub kept: u64,
    /// Fine: an attachment we removed because its message was unsent.
    pub unsent: u64,
    /// Not in the archive, probably because it arrived after the last ingest.
    pub not_ingested: u64,
    /// Not in the archive, though ingest should have saved it.
    pub missing: u64,
    /// Different, probably because it changed after the last ingest.
    pub changed: u64,
    /// Different, though ingest read this very version, or not as
    /// the app needs it.
    pub wrong: u64,
    /// Apple's row has no guid, so there is nothing to save it under.
    pub no_guid: u64,
    /// Fine, because Apple's row is saved whole, but the app can't show it yet.
    pub not_understood: u64,
    /// What differs in the `changed` and `wrong` rows. Names only, no content.
    pub differences: BTreeMap<String, u64>,
}

impl Counts {
    /// Whether every row is in the archive as it should be.
    pub fn is_complete(&self) -> bool {
        self.not_ingested + self.missing + self.changed + self.wrong + self.no_guid == 0
    }

    /// Whether something is wrong that a new message or edit can't explain.
    pub fn is_unexplained(&self) -> bool {
        self.missing + self.wrong + self.no_guid > 0
    }
}

/// What we found about attachment files.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FileCounts {
    /// Files in the archive that an attachment uses, whichever source it is from.
    pub archived: u64,
    /// Those that are gone, or not what we saved, by reason.
    pub damaged: BTreeMap<String, u64>,
    /// Those that were, until we put them back from their original.
    pub repaired: u64,
    /// Those we could have put back, but that failed, by reason. They are in
    /// `damaged` too.
    pub not_repaired: BTreeMap<String, u64>,
    /// Attachments whose original is the same as our copy.
    pub matching: u64,
    /// Fine: we have a copy, and the original is gone from this Mac.
    pub only_archived: u64,
    /// The original is here, but not in the archive.
    pub not_copied: u64,
    /// The original has grown: it was still downloading when we copied it.
    pub grown: u64,
    /// The original differs from our copy, and hasn't grown. Ingest won't
    /// replace ours, as we can't tell which one is right.
    pub different: u64,
    /// Fine: an older snapshot names another file than the newer row we kept.
    pub superseded: u64,
    /// No file on this Mac and none in the archive, by reason. It may be in
    /// iCloud, or expired.
    pub missing: BTreeMap<String, u64>,
    /// Those that may have a file we could not read, by reason.
    pub unreadable: BTreeMap<String, u64>,
}

impl FileCounts {
    /// Whether every file on this Mac is in the archive, and the archive's are
    /// as we saved them.
    pub fn is_complete(&self) -> bool {
        self.damaged.is_empty()
            && self.unreadable.is_empty()
            && self.not_copied + self.grown + self.different == 0
    }
}

/// What it comes down to. None of these mean it is safe to delete anything: the
/// iPhone or iCloud may have more.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Everything is in the archive.
    Verified,
    /// Everything on this Mac is, but some attachments have no file here.
    FilesMissing,
    /// Something isn't in the archive, or could not be checked.
    NotVerified,
}

impl Verdict {
    /// As in the `verify_check` table.
    fn as_str(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::FilesMissing => "files_missing",
            Self::NotVerified => "not_verified",
        }
    }

    pub(crate) fn from_name(name: &str) -> Self {
        match name {
            "verified" => Self::Verified,
            "files_missing" => Self::FilesMissing,
            _ => Self::NotVerified,
        }
    }
}

/// What verify found. Counts and column names only, never content.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Report {
    /// Reactions included, as in Apple's table.
    pub messages: Counts,
    pub chats: Counts,
    /// Their rows. Their files are in `files`.
    pub attachments: Counts,
    pub files: FileCounts,
    /// The snapshot we made and could not delete, if so.
    pub leftover_snapshot: Option<PathBuf>,
    /// Time Machine may have copied the snapshot we made.
    pub snapshot_backed_up: bool,
    /// What we found could not be saved in the archive, such as on a read-only
    /// drive.
    pub not_recorded: bool,
}

impl Report {
    fn tables(&self) -> [&Counts; 3] {
        [&self.messages, &self.chats, &self.attachments]
    }

    pub fn verdict(&self) -> Verdict {
        if !self.tables().into_iter().all(Counts::is_complete) || !self.files.is_complete() {
            Verdict::NotVerified
        } else if self.files.missing.is_empty() {
            Verdict::Verified
        } else {
            Verdict::FilesMissing
        }
    }

    /// Whether a row is wrong in a way that a new message or edit can't explain.
    pub fn is_unexplained(&self) -> bool {
        self.tables().into_iter().any(Counts::is_unexplained)
    }
}

/// Compare everything in `input` with the archive.
///
/// A snapshot we make is always deleted again. An error that leaves it, or a
/// backup of it, is an [`IngestError::AfterSnapshot`].
///
/// `attachment_root` is as for [`ingest::run`]. `repair` replaces damaged files
/// in the archive whose original is still here and has the hash we recorded.
/// Nothing else is ever changed, but the result is saved for the app to show.
pub fn run(
    archive: &Archive,
    input: &Input,
    mac: &Mac,
    attachment_root: Option<&str>,
    repair: bool,
    mut on_progress: impl FnMut(Progress),
) -> Result<Report, IngestError> {
    let key = ingest::source_key(mac)?;
    let root = ingest::attachment_folder(attachment_root, mac)?;
    // Before spending time on a snapshot.
    last_ingest(&archive.db, &key)?;
    match input {
        Input::Snapshot(path) => {
            let as_of = ingest::taken_at_ms(path)?;
            check(archive, path, &key, as_of, &root, repair, &mut on_progress)
        }
        Input::Live(db) => {
            let folder = ingest::snapshot_folder("verify", archive.folder(), &key)?;
            run_live(archive, db, &key, &folder, &root, repair, &mut on_progress)
        }
    }
}

fn run_live(
    archive: &Archive,
    db: &Path,
    key: &str,
    folder: &Path,
    root: &Root,
    repair: bool,
    on_progress: &mut impl FnMut(Progress),
) -> Result<Report, IngestError> {
    let made = ingest::make_snapshot(db, folder, on_progress)?;
    // Only there if an earlier run was killed.
    ingest::remove_older_snapshots(folder, &made.path);
    let result = check(
        archive,
        &made.path,
        key,
        made.taken_at_ms,
        root,
        repair,
        on_progress,
    );
    let deleted = fs::remove_file(&made.path).is_ok();
    match result {
        Ok(mut report) => {
            report.snapshot_backed_up = !made.excluded_from_backups;
            report.leftover_snapshot = (!deleted).then_some(made.path);
            Ok(report)
        }
        Err(err) => {
            Err(err.after_snapshot((!deleted).then_some(made.path), made.excluded_from_backups))
        }
    }
}

/// Our id for this source, if it was ever ingested.
fn last_ingest(db: &Connection, key: &str) -> Result<i64, IngestError> {
    db.query_row(
        "SELECT source_id FROM source JOIN ingest_run USING (source_id)
         WHERE source.kind = 'mac' AND source_key = ?1 AND status = 'complete' LIMIT 1",
        [key],
        |r| r.get(0),
    )
    .optional()?
    .ok_or(IngestError::NeverIngested)
}

fn check(
    archive: &Archive,
    snapshot: &Path,
    key: &str,
    as_of_ms: i64,
    root: &Root,
    repair: bool,
    on_progress: &mut impl FnMut(Progress),
) -> Result<Report, IngestError> {
    let src = source::connect(snapshot).map_err(IngestError::Access)?;
    src.set_prepared_statement_cache_capacity(32);
    shape::check(&src)?;
    let db = &archive.db;
    let source_id = last_ingest(db, key)?;
    let (ingested, newest): (bool, i64) = db.query_row(
        "SELECT max(source_as_of_ms = ?2), max(source_as_of_ms) FROM ingest_run
         WHERE source_id = ?1 AND status = 'complete'",
        params![source_id, as_of_ms],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let mut chat_guids = HashMap::new();
    let mut statement = src.prepare("SELECT ROWID, guid FROM chat")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        if let Ok(Some(guid)) = row.get::<_, Option<String>>(1)
            && !guid.is_empty()
        {
            chat_guids.insert(row.get(0)?, guid);
        }
    }
    let verify = Verify {
        src: &src,
        db,
        source_id,
        as_of_ms,
        ingested,
        outdated: as_of_ms < newest,
        chat_guids,
        attachment_guids: store::attachment_guids(&src)?,
        handles: handles(&src)?,
    };
    let (messages, links) = verify.messages(on_progress)?;
    let chats = verify.chats()?;
    let (attachments, wanted) = verify.attachments(&links)?;
    let mut report = Report {
        messages,
        chats,
        attachments,
        files: files::check(db, archive.folder(), root, &wanted, repair, on_progress)?,
        ..Report::default()
    };
    // The check itself is done, and what it found still counts.
    report.not_recorded = record(db, source_id, as_of_ms, &report).is_err();
    Ok(report)
}

/// Save what a check found. The archive is open for reading only, apart from this.
fn record(db: &Connection, source_id: i64, as_of_ms: i64, report: &Report) -> rusqlite::Result<()> {
    let sum = |of: fn(&Counts) -> u64| report.tables().into_iter().map(of).sum::<u64>() as i64;
    let total = |reasons: &BTreeMap<String, u64>| reasons.values().sum::<u64>();
    let files = &report.files;
    let unchecked: u64 = [NO_FOLDER, UNKNOWN_FORMAT]
        .into_iter()
        .filter_map(|why| files.unreadable.get(why))
        .sum();
    let query_only: bool = db.pragma_query_value(None, "query_only", |r| r.get(0))?;
    db.pragma_update(None, "query_only", false)?;
    let saved = db.execute(
        "INSERT INTO verify_check (source_id, source_as_of_ms, finished_at_ms, verdict,
                                   messages_seen, files_seen, not_saved_yet, rows_wrong,
                                   files_damaged, files_repaired, files_unsure, files_missing,
                                   files_unchecked)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            source_id,
            as_of_ms,
            ingest::now_ms(),
            report.verdict().as_str(),
            report.messages.seen as i64,
            files.archived as i64,
            sum(|c| c.not_ingested + c.changed) + (files.not_copied + files.grown) as i64,
            sum(|c| c.missing + c.wrong + c.no_guid),
            total(&files.damaged) as i64,
            files.repaired as i64,
            (total(&files.unreadable) - unchecked + files.different) as i64,
            total(&files.missing) as i64,
            unchecked as i64,
        ],
    );
    db.pragma_update(None, "query_only", query_only)?;
    saved.map(|_| ())
}

/// Address and service of each of Apple's handles. Those without an address are
/// left out, as in ingest.
fn handles(src: &Connection) -> Result<HashMap<i64, (String, String)>, IngestError> {
    let mut handles = HashMap::new();
    let mut statement = src.prepare("SELECT ROWID, id, service FROM handle")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let address = row.get::<_, Option<String>>(1);
        let service = row.get::<_, Option<String>>(2);
        if let (Ok(Some(address)), Ok(service)) = (address, service) {
            handles.insert(row.get(0)?, (address, service.unwrap_or_default()));
        }
    }
    Ok(handles)
}

/// Where one of Apple's tables is in the archive.
struct Place {
    apple: &'static shape::Table,
    /// Its row, blobs in the order of [`shape::Table::blobs`], when it was
    /// captured, whether it parsed, and whether the tables the app reads have it
    /// with the same links.
    lookup: &'static str,
    /// Apple's highest ROWID that a source gave us.
    highest: &'static str,
}

const MESSAGE: Place = Place {
    apple: &shape::MESSAGE,
    lookup: "SELECT w.row_json, r.source_as_of_ms, w.parse_error IS NULL,
                    EXISTS (
                        SELECT 1 FROM message m
                        WHERE m.guid = w.guid AND m.handle_id IS w.handle_id
                          AND m.chat_id IS (
                              SELECT min(c.chat_id) FROM message_chat_raw l
                              JOIN chat c ON c.guid = l.chat_guid WHERE l.message_guid = w.guid)
                          AND NOT EXISTS (
                              SELECT 1 FROM message_attachment_raw l
                              JOIN attachment a ON a.guid = l.attachment_guid
                              WHERE l.message_guid = w.guid AND NOT EXISTS (
                                  SELECT 1 FROM message_attachment s
                                  WHERE s.message_id = m.message_id
                                    AND s.attachment_id = a.attachment_id)))
                    OR EXISTS (
                        SELECT 1 FROM reaction x
                        WHERE x.guid = w.guid AND x.handle_id IS w.handle_id
                          AND x.chat_id IS (
                              SELECT min(c.chat_id) FROM message_chat_raw l
                              JOIN chat c ON c.guid = l.chat_guid WHERE l.message_guid = w.guid)
                          AND (x.kind != 'sticker' OR x.attachment_id IS (
                              SELECT min(a.attachment_id) FROM message_attachment_raw l
                              JOIN attachment a ON a.guid = l.attachment_guid
                              WHERE l.message_guid = w.guid))),
                    w.attributed_body, w.message_summary_info, w.payload_data
             FROM message_raw w JOIN ingest_run r ON r.run_id = w.captured_run_id
             WHERE w.guid = ?1",
    highest: "SELECT max(row_json ->> 'ROWID') FROM message_raw w
              JOIN ingest_run r ON r.run_id = w.captured_run_id WHERE r.source_id = ?1",
};

const CHAT: Place = Place {
    apple: &shape::CHAT,
    lookup: "SELECT w.row_json, r.source_as_of_ms, w.parse_error IS NULL,
                    EXISTS (SELECT 1 FROM chat c
                            WHERE c.guid = w.guid AND c.conversation_id IS NOT NULL),
                    w.properties
             FROM chat_raw w JOIN ingest_run r ON r.run_id = w.captured_run_id
             WHERE w.guid = ?1",
    highest: "SELECT max(row_json ->> 'ROWID') FROM chat_raw w
              JOIN ingest_run r ON r.run_id = w.captured_run_id WHERE r.source_id = ?1",
};

const ATTACHMENT: Place = Place {
    apple: &shape::ATTACHMENT,
    lookup: "SELECT w.row_json, r.source_as_of_ms, w.parse_error IS NULL,
                    EXISTS (SELECT 1 FROM attachment a WHERE a.guid = w.guid),
                    w.sticker_user_info, w.attribution_info
             FROM attachment_raw w JOIN ingest_run r ON r.run_id = w.captured_run_id
             WHERE w.guid = ?1",
    highest: "SELECT max(row_json ->> 'ROWID') FROM attachment_raw w
              JOIN ingest_run r ON r.run_id = w.captured_run_id WHERE r.source_id = ?1",
};

/// The archive's copy of a row.
struct Saved {
    json: String,
    blobs: Vec<Option<Vec<u8>>>,
    as_of_ms: i64,
    understood: bool,
    /// The tables the app reads have it, with the same links.
    shown: bool,
}

/// Which attachments messages still need, and which they took back.
#[derive(Default)]
struct Links {
    needed: HashSet<i64>,
    unsent: HashSet<i64>,
}

/// An attachment whose file we should have.
struct Wanted {
    guid: String,
    /// `None` if we can't read its row.
    attachment: Option<Attachment>,
    /// The archive rightly has a newer row, which names another file.
    superseded: bool,
}

struct Verify<'a> {
    src: &'a Connection,
    db: &'a Connection,
    source_id: i64,
    as_of_ms: i64,
    /// Ingest read this very snapshot, so nothing can have changed since.
    ingested: bool,
    /// Ingest read a newer one.
    outdated: bool,
    /// By Apple's ROWID.
    chat_guids: HashMap<i64, String>,
    attachment_guids: HashMap<i64, String>,
    handles: HashMap<i64, (String, String)>,
}

impl Verify<'_> {
    fn messages(
        &self,
        on_progress: &mut impl FnMut(Progress),
    ) -> Result<(Counts, Links), IngestError> {
        let mut chats: HashMap<i64, Vec<i64>> = HashMap::new();
        let mut tables = vec!["chat_message_join"];
        if Capabilities::determine(self.src)?.recoverable_messages {
            tables.push("chat_recoverable_message_join");
        }
        for table in tables {
            for (message, chat) in store::joined(self.src, table, "message_id", "chat_id")? {
                chats.entry(message).or_default().push(chat);
            }
        }
        let mut attachments: HashMap<i64, Vec<i64>> = HashMap::new();
        for (message, attachment) in store::joined(
            self.src,
            "message_attachment_join",
            "message_id",
            "attachment_id",
        )? {
            attachments.entry(message).or_default().push(attachment);
        }

        let total: i64 = self
            .src
            .query_row("SELECT count(*) FROM message", [], |r| r.get(0))?;
        let progress = |done: u64| Progress {
            stage: Stage::Checking,
            done,
            total: total as u64,
        };
        let highest = self.highest(&MESSAGE)?;
        let none = Vec::new();
        let mut counts = Counts::default();
        let mut links = Links::default();
        let mut statement = self.src.prepare("SELECT * FROM message")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            if counts.seen.is_multiple_of(PROGRESS_EVERY) {
                on_progress(progress(counts.seen));
            }
            counts.seen += 1;
            let rowid: i64 = row.get("ROWID")?;
            let attachments = attachments.get(&rowid).unwrap_or(&none);
            let guid = row.get::<_, Option<String>>("guid").ok().flatten();
            let Some(guid) = guid.filter(|guid| !guid.is_empty()) else {
                counts.no_guid += 1;
                links.needed.extend(attachments);
                continue;
            };
            let raw = MESSAGE.apple.read(row)?;
            let Some(saved) = self.find(&MESSAGE, &guid)? else {
                self.absent(&mut counts, rowid, highest);
                links.needed.extend(attachments);
                continue;
            };

            let mut differs = differences(MESSAGE.apple, &raw, &saved);
            let kept = !differs.is_empty() && self.better(rowid, &raw, &guid)?;
            if kept {
                differs.clear();
            } else {
                for column in ["handle_id", "other_handle"] {
                    let handle = row.get::<_, Option<i64>>(column).unwrap_or(None);
                    if !self.same_handle(&guid, column, handle)? {
                        differs.push(format!("message.{column}: person"));
                    }
                }
            }

            // Links are only ever added, whichever version we kept.
            let linked = chats.get(&rowid).unwrap_or(&none);
            for chat in linked.iter().filter_map(|id| self.chat_guids.get(id)) {
                if !self.exists(
                    "SELECT 1 FROM message_chat_raw WHERE message_guid = ?1 AND chat_guid = ?2",
                    [&guid, chat],
                )? {
                    differs.push("message: link to its chat".into());
                }
            }
            let mut unlinked = Vec::new();
            for id in attachments {
                let linked = match self.attachment_guids.get(id) {
                    Some(attachment) => self.exists(
                        "SELECT 1 FROM message_attachment_raw
                         WHERE message_guid = ?1 AND attachment_guid = ?2",
                        [&guid, attachment],
                    )?,
                    // Counted with the attachments.
                    None => true,
                };
                if linked {
                    links.needed.insert(*id);
                } else {
                    unlinked.push(*id);
                }
            }
            if !unlinked.is_empty() {
                let unsent = self.unsent_attachments(rowid, &raw, &guid, &unlinked)?;
                for id in unlinked {
                    if unsent.contains(&id) {
                        links.unsent.insert(id);
                    } else {
                        links.needed.insert(id);
                        differs.push("message: link to its attachment".into());
                    }
                }
            }
            self.count(&mut counts, &MESSAGE, &saved, kept, differs);
        }
        on_progress(progress(counts.seen));
        Ok((counts, links))
    }

    fn chats(&self) -> Result<Counts, IngestError> {
        let mut members: HashMap<i64, Vec<i64>> = HashMap::new();
        for (chat, handle) in store::joined(self.src, "chat_handle_join", "chat_id", "handle_id")? {
            members.entry(chat).or_default().push(handle);
        }
        let linked = store::linked_chats(self.src)?;

        let highest = self.highest(&CHAT)?;
        let none = Vec::new();
        let mut counts = Counts::default();
        let mut statement = self.src.prepare("SELECT * FROM chat")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            counts.seen += 1;
            let rowid: i64 = row.get("ROWID")?;
            let Some(guid) = self.chat_guids.get(&rowid) else {
                counts.no_guid += 1;
                continue;
            };
            let raw = CHAT.apple.read(row)?;
            let Some(saved) = self.find(&CHAT, guid)? else {
                self.absent(&mut counts, rowid, highest);
                continue;
            };
            let mut differs = differences(CHAT.apple, &raw, &saved);
            let kept = !differs.is_empty()
                && self.newer(&saved, raw.problem.is_none() && Chat::from_row(row).is_ok());
            if kept {
                differs.clear();
            }

            let links: String = self
                .db
                .prepare_cached("SELECT links_json FROM chat_raw WHERE guid = ?1")?
                .query_row([guid], |r| r.get(0))?;
            let links: Value = serde_json::from_str(&links).unwrap_or_default();
            let has = |key: &str, entry: &Value| {
                links[key]
                    .as_array()
                    .is_some_and(|entries| entries.contains(entry))
            };
            let people = members.get(&rowid).unwrap_or(&none).iter();
            if !people
                .filter_map(|id| self.handles.get(id))
                .all(|(address, service)| has("handles", &json!([address, service])))
            {
                differs.push("chat: its members".into());
            }
            let others = linked.get(&rowid).unwrap_or(&none).iter();
            if !others
                .filter_map(|id| self.chat_guids.get(id))
                .all(|guid| has("linked_chats", &json!(guid)))
            {
                differs.push("chat: link to another chat".into());
            }
            self.count(&mut counts, &CHAT, &saved, kept, differs);
        }
        Ok(counts)
    }

    /// Also returns the attachments whose files we should have.
    fn attachments(&self, links: &Links) -> Result<(Counts, Vec<Wanted>), IngestError> {
        let mut wanted = Vec::new();
        let highest = self.highest(&ATTACHMENT)?;
        let mut counts = Counts::default();
        let mut statement = self.src.prepare("SELECT * FROM attachment")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            counts.seen += 1;
            let rowid: i64 = row.get("ROWID")?;
            let Some(guid) = self.attachment_guids.get(&rowid) else {
                counts.no_guid += 1;
                continue;
            };
            let raw = ATTACHMENT.apple.read(row)?;
            let parsed = match raw.problem {
                Some(_) => None,
                None => Attachment::from_row(row).ok(),
            };
            let parses = parsed.is_some();
            let Some(saved) = self.find(&ATTACHMENT, guid)? else {
                if links.unsent.contains(&rowid) && !links.needed.contains(&rowid) {
                    counts.unsent += 1;
                } else {
                    self.absent(&mut counts, rowid, highest);
                    wanted.push(Wanted {
                        guid: guid.clone(),
                        attachment: parsed,
                        superseded: false,
                    });
                }
                continue;
            };
            let mut differs = differences(ATTACHMENT.apple, &raw, &saved);
            let kept = !differs.is_empty() && self.newer(&saved, parses);
            wanted.push(Wanted {
                guid: guid.clone(),
                attachment: parsed,
                superseded: kept && differs.iter().any(|name| name == "attachment.filename"),
            });
            if kept {
                differs.clear();
            }
            self.count(&mut counts, &ATTACHMENT, &saved, kept, differs);
        }
        Ok((counts, wanted))
    }

    // ------------------------------------------------------------ the archive

    fn find(&self, place: &Place, guid: &str) -> Result<Option<Saved>, IngestError> {
        Ok(self
            .db
            .prepare_cached(place.lookup)?
            .query_row([guid], |r| {
                Ok(Saved {
                    json: r.get(0)?,
                    as_of_ms: r.get(1)?,
                    understood: r.get(2)?,
                    shown: r.get(3)?,
                    blobs: (0..place.apple.blobs.len())
                        .map(|blob| r.get(4 + blob))
                        .collect::<Result<_, _>>()?,
                })
            })
            .optional()?)
    }

    fn highest(&self, place: &Place) -> Result<i64, IngestError> {
        let highest: Option<i64> = self
            .db
            .query_row(place.highest, [self.source_id], |r| r.get(0))?;
        Ok(highest.unwrap_or(0))
    }

    fn exists(&self, sql: &str, values: [&str; 2]) -> Result<bool, IngestError> {
        Ok(self.db.prepare_cached(sql)?.exists(values)?)
    }

    /// Whether the archive has a message's `handle_id` or `other_handle` as the
    /// same address and service as Apple. Apple's own number is in the row.
    fn same_handle(
        &self,
        guid: &str,
        column: &str,
        apples: Option<i64>,
    ) -> Result<bool, IngestError> {
        let ours = match column {
            "handle_id" => "handle_id",
            _ => "other_handle_id",
        };
        let saved: Option<(String, String)> = self
            .db
            .prepare_cached(&format!(
                "SELECT h.address, h.service FROM message_raw w
                 JOIN handle h ON h.handle_id = w.{ours} WHERE w.guid = ?1"
            ))?
            .query_row([guid], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        Ok(saved.as_ref() == apples.and_then(|id| self.handles.get(&id)))
    }

    // ------------------------------------------------------------ judging

    /// Count a row that isn't in the archive. Apple's row numbers only go up, so
    /// a higher one than we have seen is new. That is a guess, which is why both
    /// count against us.
    fn absent(&self, counts: &mut Counts, rowid: i64, highest: i64) {
        if !self.ingested && (self.outdated || rowid > highest) {
            counts.not_ingested += 1;
        } else {
            counts.missing += 1;
        }
    }

    fn count(
        &self,
        counts: &mut Counts,
        place: &Place,
        saved: &Saved,
        kept: bool,
        mut differs: Vec<String>,
    ) {
        let lost = saved.understood && !saved.shown;
        if lost {
            differs.push(format!("{}: not as the app needs it", place.apple.name));
        }
        if !saved.understood {
            counts.not_understood += 1;
        }
        if differs.is_empty() {
            counts.kept += u64::from(kept);
            return;
        }
        // Nothing Apple does later can cause the second.
        if self.ingested || lost {
            counts.wrong += 1;
        } else {
            counts.changed += 1;
        }
        differs.sort();
        differs.dedup();
        for what in differs {
            *counts.differences.entry(what).or_default() += 1;
        }
    }

    /// Whether ingest would keep the chat or attachment we have over this one.
    fn newer(&self, saved: &Saved, parses: bool) -> bool {
        (saved.understood, saved.as_of_ms) > (parses, self.as_of_ms)
    }

    /// The same for messages, where unsent and edited versions win.
    fn better(&self, rowid: i64, raw: &RawRow, guid: &str) -> Result<bool, IngestError> {
        let Some(stored) = store::stored_message(self.db, guid)? else {
            return Ok(false);
        };
        let parsed = match &raw.problem {
            Some(problem) => Err(problem.clone()),
            None => store::parse_row(self.src, rowid)?,
        };
        Ok(stored.rank > Rank::new(&parsed, self.as_of_ms))
    }

    /// Which of these attachments, all without a link in the archive, belong to
    /// a bubble that was unsent.
    fn unsent_attachments(
        &self,
        rowid: i64,
        raw: &RawRow,
        guid: &str,
        unlinked: &[i64],
    ) -> Result<HashSet<i64>, IngestError> {
        match store::stored_message(self.db, guid)?.map(|stored| stored.rank) {
            Some(rank) if rank.unsent => return Ok(unlinked.iter().copied().collect()),
            Some(rank) if rank.unsent_parts > 0 => {}
            _ => return Ok(HashSet::new()),
        }
        // The bubbles that were unsent in our version.
        let gone: HashSet<usize> = self
            .db
            .prepare_cached(
                "SELECT part_index FROM message m JOIN message_part p USING (message_id)
                 WHERE m.guid = ?1 AND p.kind = 'unsent'",
            )?
            .query_map([guid], |r| r.get::<_, i64>(0))?
            .map(|part| part.map(|part| part as usize))
            .collect::<Result<_, _>>()?;
        let parsed = match &raw.problem {
            Some(_) => return Ok(HashSet::new()),
            None => store::parse_row(self.src, rowid)?,
        };
        let Ok(Content::Message(body)) = parsed.map(|parsed| parsed.content) else {
            return Ok(HashSet::new());
        };
        // Those in any other bubble should have been kept.
        let remaining: HashSet<&String> = body
            .parts
            .iter()
            .enumerate()
            .filter(|(part, _)| !gone.contains(part))
            .flat_map(|(_, part)| &part.attachment_guids)
            .collect();
        Ok(unlinked
            .iter()
            .copied()
            .filter(|id| {
                self.attachment_guids
                    .get(id)
                    .is_none_or(|guid| !remaining.contains(guid))
            })
            .collect())
    }
}

/// The columns in which Apple's row and ours differ.
fn differences(table: &shape::Table, raw: &RawRow, saved: &Saved) -> Vec<String> {
    let named = |column: &str| format!("{}.{}", table.name, column.to_ascii_lowercase());
    let mut differs: Vec<String> = table
        .blobs
        .iter()
        .zip(raw.blobs.iter().zip(&saved.blobs))
        .filter(|(_, (apples, ours))| apples != ours)
        .map(|(name, _)| named(name))
        .collect();
    if raw.json != saved.json {
        let fields = |json: &str| serde_json::from_str::<Map<String, Value>>(json);
        let (apples, ours) = (
            fields(&raw.json).unwrap_or_default(),
            fields(&saved.json).unwrap_or_default(),
        );
        differs.extend(
            apples
                .iter()
                .filter(|(name, value)| ours.get(*name) != Some(value))
                .map(|(name, _)| named(name)),
        );
        differs.extend(
            ours.keys()
                .filter(|name| !apples.contains_key(*name))
                .map(|name| named(name)),
        );
    }
    differs
}

#[cfg(test)]
mod tests;
