//! One ingest run: from a snapshot into the archive, inside one transaction.

use std::collections::{BTreeMap, HashMap, HashSet};

use imessage_database::{
    message_types::sticker::StickerSource,
    rusqlite::{self, Connection, OptionalExtension, Row, Transaction, params},
    tables::{
        attachment::{Attachment, MediaType},
        chat::Chat,
        chat_handle::ChatToHandle,
        messages::Message,
        table::Table as _,
    },
};
use serde_json::json;

use super::{
    IngestError, Progress, Report, Stage, matches,
    merge::{self, NewHandle},
    parse::{self, Body, Content, Parsed, Reaction},
    shape::{self, RawRow},
};
use crate::contacts::Book;

/// Bumped when the crate or our mapping changes how a row is parsed, so rows
/// saved by an older version are parsed again.
///
/// 2: events, effects, spans, stickers, failed messages (#50).
const PARSE_VERSION: i64 = 2;

/// Messages between progress reports.
const PROGRESS_EVERY: usize = 250;

/// The run in progress, and where Apple's row numbers lead.
pub(super) struct Run<'a> {
    pub src: &'a Connection,
    pub tx: &'a Transaction<'a>,
    pub source_id: i64,
    pub run_id: i64,
    pub as_of_ms: i64,
    /// We already read a newer snapshot of this source. This one can add what
    /// we don't have, but can't tell us what is there now.
    pub outdated: bool,
    pub book: Option<&'a Book>,
    /// Whether the source has Apple's recently-deleted table.
    pub has_recoverable: bool,
    pub report: Report,
    /// Apple's handle ROWID to our handle id.
    pub handles: HashMap<i64, i64>,
    /// Apple's chat and attachment ROWIDs to guids.
    pub chats: HashMap<i64, String>,
    pub attachments: HashMap<i64, String>,
    /// Attachments of unsent messages. Dealt with once every link is known,
    /// because another message may use the same one.
    pub unsent_attachments: HashSet<String>,
    /// Chats and attachments that we could read for the first time in this run,
    /// though we had them before. Their messages need linking again.
    pub healed: HashSet<String>,
    /// Attachments that parsed, whose files are copied afterwards.
    pub wanted: Vec<(String, Attachment)>,
}

/// What we have of a message already.
pub(crate) struct Stored {
    json: String,
    blobs: [Option<Vec<u8>>; 3],
    pub rank: Rank,
    parse_version: i64,
    problem: Option<String>,
}

/// Which copy of a message to keep: the highest. A copy we can read beats one we
/// can't; then unsent wins, then the latest edit, then the newest source.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Rank {
    parsed: bool,
    /// All of it. Apple may not say how many bubbles there were.
    pub unsent: bool,
    pub unsent_parts: i64,
    edited_at_ms: i64,
    as_of_ms: i64,
}

impl Rank {
    pub fn new(parsed: &Result<Parsed, String>, as_of_ms: i64) -> Self {
        Self {
            parsed: parsed.is_ok(),
            unsent: parsed.as_ref().is_ok_and(Parsed::is_unsent),
            unsent_parts: parsed.as_ref().map_or(0, Parsed::unsent_parts),
            edited_at_ms: parsed
                .as_ref()
                .ok()
                .and_then(|p| p.edited_at_ms)
                .unwrap_or(0),
            as_of_ms,
        }
    }
}

impl Run<'_> {
    pub fn everything(
        &mut self,
        on_progress: &mut impl FnMut(Progress),
    ) -> Result<(), IngestError> {
        self.save_handles()?;
        self.save_chats()?;
        on_progress(Progress::new(Stage::Attachments, 0, 1));
        self.save_attachments()?;
        self.save_messages(on_progress)?;
        self.link_healed()?;
        for guid in &self.unsent_attachments {
            self.forget_attachment(guid)?;
        }
        matches::save(self.tx)?;
        on_progress(Progress::new(Stage::Conversations, 0, 1));
        self.mark_gone()?;
        merge::save_conversations(self.tx)?;
        on_progress(Progress::new(Stage::Conversations, 1, 1));
        Ok(())
    }

    // ------------------------------------------------------------ people, chats

    fn save_handles(&mut self) -> Result<(), IngestError> {
        let mut found = Vec::new();
        let mut rowids = Vec::new();
        let mut statement = self.src.prepare("SELECT * FROM handle ORDER BY ROWID")?;
        let has_person = statement.column_index("person_centric_id").is_ok();
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let address = row.get::<_, Option<String>>("id");
            let service = row.get::<_, Option<String>>("service");
            let (Ok(Some(address)), Ok(service)) = (address, service) else {
                self.report.problem("handle", "id or service: unreadable");
                continue;
            };
            rowids.push(row.get::<_, i64>("ROWID")?);
            found.push(NewHandle {
                address,
                service: service.unwrap_or_default(),
                person: if has_person {
                    row.get("person_centric_id").unwrap_or(None)
                } else {
                    None
                },
            });
        }
        let ids = merge::save_handles(self.tx, self.run_id, &found, self.outdated, self.book)?;
        self.handles = rowids.into_iter().zip(ids).collect();
        Ok(())
    }

    fn save_chats(&mut self) -> Result<(), IngestError> {
        let mut members: HashMap<i64, Vec<i64>> = HashMap::new();
        for (chat, handle) in joined(self.src, "chat_handle_join", "chat_id", "handle_id")? {
            members.entry(chat).or_default().push(handle);
        }
        // All of them first, so chats can name each other.
        let mut statement = self.src.prepare("SELECT ROWID, guid FROM chat")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            match row.get::<_, Option<String>>(1) {
                Ok(Some(guid)) if !guid.is_empty() => {
                    self.chats.insert(row.get(0)?, guid);
                }
                _ => self.report.problem("chat", "guid: missing"),
            }
        }
        let linked = linked_chats(self.src)?;

        let mut statement = self.src.prepare("SELECT * FROM chat ORDER BY ROWID")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let rowid: i64 = row.get("ROWID")?;
            if let Some(guid) = self.chats.get(&rowid).cloned() {
                let none = Vec::new();
                self.save_chat(
                    row,
                    &guid,
                    members.get(&rowid).unwrap_or(&none),
                    linked.get(&rowid).unwrap_or(&none),
                )?;
            }
        }

        // Both sides exist now, if they parsed.
        for (chat, others) in &linked {
            for other in others {
                if let (Some(a), Some(b)) = (self.chats.get(chat), self.chats.get(other)) {
                    self.tx
                        .prepare_cached(
                            "INSERT OR IGNORE INTO chat_link
                             SELECT a.chat_id, b.chat_id FROM chat a JOIN chat b
                             WHERE a.guid = ?1 AND b.guid = ?2 AND a.chat_id < b.chat_id",
                        )?
                        .execute([a, b])?;
                }
            }
        }
        Ok(())
    }

    fn save_chat(
        &mut self,
        row: &Row<'_>,
        guid: &str,
        members: &[i64],
        linked: &[i64],
    ) -> Result<(), IngestError> {
        let raw = shape::CHAT.read(row)?;
        let parsed = match &raw.problem {
            Some(problem) => Err(problem.clone()),
            None => Chat::from_row(row).map_err(|err| err.to_string()),
        };
        let stored: Option<(i64, bool, String)> = self
            .tx
            .prepare_cached(
                "SELECT r.source_as_of_ms, c.parse_error IS NULL, c.links_json
                 FROM chat_raw c JOIN ingest_run r ON r.run_id = c.captured_run_id
                 WHERE c.guid = ?1",
            )?
            .query_row([guid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()?;
        let members: Vec<i64> = members
            .iter()
            .filter_map(|rowid| self.handles.get(rowid).copied())
            .collect();
        let links = self.chat_links(stored.as_ref().map(|s| s.2.as_str()), &members, linked)?;

        if let Err(problem) = &parsed {
            self.report.problem("chat", problem);
        }
        let keep = stored.as_ref().is_some_and(|(as_of, was_parsed, _)| {
            (*was_parsed, *as_of) > (parsed.is_ok(), self.as_of_ms)
        });
        if keep {
            self.tx
                .prepare_cached("UPDATE chat_raw SET links_json = ?2 WHERE guid = ?1")?
                .execute([guid, &links])?;
        } else {
            self.tx
                .prepare_cached(
                    "INSERT INTO chat_raw (guid, captured_run_id, parse_version, parse_error,
                                           row_json, links_json, properties)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                     ON CONFLICT (guid) DO UPDATE SET
                         captured_run_id = excluded.captured_run_id,
                         parse_version = excluded.parse_version,
                         parse_error = excluded.parse_error,
                         row_json = excluded.row_json,
                         links_json = excluded.links_json,
                         properties = excluded.properties",
                )?
                .execute(params![
                    guid,
                    self.run_id,
                    PARSE_VERSION,
                    parsed.as_ref().err(),
                    raw.json,
                    links,
                    raw.blobs[0]
                ])?;
            if let Ok(chat) = &parsed {
                self.tx
                    .prepare_cached(
                        "INSERT INTO chat (guid, chat_identifier, service, display_name,
                                           filter_status)
                         VALUES (?1, ?2, ?3, ?4, ?5)
                         ON CONFLICT (guid) DO UPDATE SET
                             chat_identifier = excluded.chat_identifier,
                             service = excluded.service,
                             display_name = excluded.display_name,
                             filter_status = excluded.filter_status",
                    )?
                    .execute(params![
                        guid,
                        chat.chat_identifier,
                        chat.service_name,
                        chat.display_name(),
                        chat.is_filtered
                    ])?;
            }
        }
        if parsed.is_ok() && stored.is_some_and(|(_, was_parsed, _)| !was_parsed) {
            self.healed.insert(guid.to_owned());
        }
        self.saw("chat", guid, "present")?;

        // The newest copy says who is in the chat now. Others only add people.
        if !keep {
            self.tx
                .prepare_cached(
                    "UPDATE chat_participant SET is_current = 0
                     WHERE chat_id = (SELECT chat_id FROM chat WHERE guid = ?1)",
                )?
                .execute([guid])?;
        }
        for handle in members {
            self.tx
                .prepare_cached(
                    "INSERT INTO chat_participant (chat_id, handle_id, is_current)
                     SELECT chat_id, ?2, ?3 FROM chat WHERE guid = ?1
                     ON CONFLICT DO UPDATE SET is_current = max(is_current, excluded.is_current)",
                )?
                .execute(params![guid, handle, !keep])?;
        }
        Ok(())
    }

    /// Members and linked chats as JSON, added to what we had.
    fn chat_links(
        &self,
        stored: Option<&str>,
        members: &[i64],
        linked: &[i64],
    ) -> Result<String, IngestError> {
        let stored: serde_json::Value = stored
            .and_then(|json| serde_json::from_str(json).ok())
            .unwrap_or_default();
        let had = |key: &str| stored[key].as_array().cloned().unwrap_or_default();
        let mut handles = had("handles");
        for handle in members {
            let (address, service): (String, String) = self
                .tx
                .prepare_cached("SELECT address, service FROM handle WHERE handle_id = ?1")?
                .query_row([handle], |r| Ok((r.get(0)?, r.get(1)?)))?;
            let entry = json!([address, service]);
            if !handles.contains(&entry) {
                handles.push(entry);
            }
        }
        let mut chats = had("linked_chats");
        for guid in linked.iter().filter_map(|rowid| self.chats.get(rowid)) {
            let entry = json!(guid);
            if !chats.contains(&entry) {
                chats.push(entry);
            }
        }
        // Tidy order, so an unchanged chat stays unchanged.
        handles.sort_by_key(ToString::to_string);
        chats.sort_by_key(ToString::to_string);
        Ok(json!({ "handles": handles, "linked_chats": chats }).to_string())
    }

    // ------------------------------------------------------------ attachments

    /// Save every attachment's row. Its file is copied later.
    fn save_attachments(&mut self) -> Result<(), IngestError> {
        self.attachments = attachment_guids(self.src)?;
        let mut statement = self
            .src
            .prepare("SELECT * FROM attachment ORDER BY ROWID")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            self.report.attachments_seen += 1;
            let rowid: i64 = row.get("ROWID")?;
            let raw = shape::ATTACHMENT.read(row)?;
            let parsed = match &raw.problem {
                Some(problem) => Err(problem.clone()),
                None => Attachment::from_row(row).map_err(|err| err.to_string()),
            };
            let Some(guid) = self.attachments.get(&rowid).cloned() else {
                self.report.problem("attachment", "guid: missing");
                continue;
            };
            if let Err(problem) = &parsed {
                self.report.problem("attachment", problem);
            }
            self.save_attachment(&guid, &raw, &parsed)?;
            if let Ok(attachment) = parsed {
                self.wanted.push((guid, attachment));
            }
        }
        Ok(())
    }

    fn save_attachment(
        &mut self,
        guid: &str,
        raw: &RawRow,
        parsed: &Result<Attachment, String>,
    ) -> Result<(), IngestError> {
        let stored: Option<(bool, i64)> = self
            .tx
            .prepare_cached(
                "SELECT r.source_as_of_ms, a.parse_error IS NULL
                 FROM attachment_raw a JOIN ingest_run r ON r.run_id = a.captured_run_id
                 WHERE a.guid = ?1",
            )?
            .query_row([guid], |r| Ok((r.get(1)?, r.get(0)?)))
            .optional()?;
        let keep = stored.is_some_and(|stored| stored > (parsed.is_ok(), self.as_of_ms));
        if parsed.is_ok() && stored.is_some_and(|(was_parsed, _)| !was_parsed) {
            self.healed.insert(guid.to_owned());
        }
        if !keep {
            self.tx
                .prepare_cached(
                    "INSERT INTO attachment_raw (guid, captured_run_id, parse_version, parse_error,
                                                 row_json, sticker_user_info, attribution_info)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                     ON CONFLICT (guid) DO UPDATE SET
                         captured_run_id = excluded.captured_run_id,
                         parse_version = excluded.parse_version,
                         parse_error = excluded.parse_error,
                         row_json = excluded.row_json,
                         sticker_user_info = excluded.sticker_user_info,
                         attribution_info = excluded.attribution_info",
                )?
                .execute(params![
                    guid,
                    self.run_id,
                    PARSE_VERSION,
                    parsed.as_ref().err(),
                    raw.json,
                    raw.blobs[0],
                    raw.blobs[1]
                ])?;
            if let Ok(attachment) = parsed {
                let media_kind = match attachment.mime_type() {
                    MediaType::Image(_) => "image",
                    MediaType::Video(_) => "video",
                    MediaType::Audio(_) => "audio",
                    MediaType::Text(_) => "text",
                    MediaType::Application(_) => "application",
                    MediaType::Other(_) => "other",
                    MediaType::Unknown => "unknown",
                };
                let description = attachment.emoji_description.as_ref();
                let description = description.filter(|text| !text.trim().is_empty());
                let (sticker_source, sticker_app) = match attachment.get_sticker_source(self.src) {
                    None => (None, None),
                    Some(StickerSource::Genmoji) => (Some("genmoji"), None),
                    Some(StickerSource::Memoji) => (Some("memoji"), None),
                    Some(StickerSource::UserGenerated) => (Some("photo"), None),
                    Some(StickerSource::App(id)) => {
                        let name = attachment.get_sticker_source_application_name(self.src);
                        (Some("app"), Some(name.unwrap_or(id)))
                    }
                };
                // The copy columns are only ours to set the first time.
                self.tx
                    .prepare_cached(
                        "INSERT INTO attachment (guid, transfer_name, mime_type, media_kind,
                                                 declared_bytes, is_sticker, is_hidden,
                                                 description, sticker_source, sticker_app,
                                                 copy_status, missing_detail, last_checked_run_id)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10,
                                 'missing', 'not copied yet', ?11)
                         ON CONFLICT (guid) DO UPDATE SET
                             transfer_name = excluded.transfer_name,
                             mime_type = excluded.mime_type,
                             media_kind = excluded.media_kind,
                             declared_bytes = excluded.declared_bytes,
                             is_sticker = excluded.is_sticker,
                             is_hidden = excluded.is_hidden,
                             description = excluded.description,
                             sticker_source = excluded.sticker_source,
                             sticker_app = excluded.sticker_app",
                    )?
                    .execute(params![
                        guid,
                        attachment.transfer_name,
                        attachment.mime_type,
                        media_kind,
                        attachment.total_bytes,
                        attachment.is_sticker,
                        attachment.hide_attachment != 0,
                        description,
                        sticker_source,
                        sticker_app,
                        self.run_id
                    ])?;
            }
        }
        self.saw("attachment", guid, "present")
    }

    /// Remove an attachment whose message was unsent, unless another uses it.
    fn forget_attachment(&self, guid: &str) -> rusqlite::Result<()> {
        let used: bool = self
            .tx
            .prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM message_attachment_raw WHERE attachment_guid = ?1)",
            )?
            .query_row([guid], |r| r.get(0))?;
        if used {
            return Ok(());
        }
        for sql in [
            "UPDATE reaction SET attachment_id = NULL
             WHERE attachment_id = (SELECT attachment_id FROM attachment WHERE guid = ?1)",
            "UPDATE message_span SET attachment_id = NULL
             WHERE attachment_id = (SELECT attachment_id FROM attachment WHERE guid = ?1)",
            "DELETE FROM message_attachment
             WHERE attachment_id = (SELECT attachment_id FROM attachment WHERE guid = ?1)",
            // They are matched again at the end of the run.
            "UPDATE attachment SET same_as = NULL
             WHERE same_as = (SELECT attachment_id FROM attachment WHERE guid = ?1)",
            "DELETE FROM attachment WHERE guid = ?1",
            "DELETE FROM attachment_source WHERE attachment_guid = ?1",
            "DELETE FROM attachment_raw WHERE guid = ?1",
        ] {
            self.tx.prepare_cached(sql)?.execute([guid])?;
        }
        Ok(())
    }

    // ------------------------------------------------------------ messages

    fn save_messages(&mut self, on_progress: &mut impl FnMut(Progress)) -> Result<(), IngestError> {
        let mut chats: HashMap<i64, Vec<i64>> = HashMap::new();
        for (message, chat) in joined(self.src, "chat_message_join", "message_id", "chat_id")? {
            chats.entry(message).or_default().push(chat);
        }
        let mut recoverable = HashSet::new();
        if self.has_recoverable {
            let table = "chat_recoverable_message_join";
            for (message, chat) in joined(self.src, table, "message_id", "chat_id")? {
                // Its only link to the chat it was deleted from.
                chats.entry(message).or_default().push(chat);
                recoverable.insert(message);
            }
        }
        let mut attachments: HashMap<i64, Vec<i64>> = HashMap::new();
        for (message, attachment) in joined(
            self.src,
            "message_attachment_join",
            "message_id",
            "attachment_id",
        )? {
            attachments.entry(message).or_default().push(attachment);
        }

        // Oldest first, so that our ids follow the dates.
        let rowids: Vec<i64> = self
            .src
            .prepare("SELECT ROWID FROM message ORDER BY date, ROWID")?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        let none = Vec::new();
        for (index, rowid) in rowids.iter().enumerate() {
            if index % PROGRESS_EVERY == 0 {
                on_progress(Progress::new(Stage::Messages, index, rowids.len()));
            }
            self.save_message(
                *rowid,
                chats.get(rowid).unwrap_or(&none),
                attachments.get(rowid).unwrap_or(&none),
                recoverable.contains(rowid),
            )?;
        }
        on_progress(Progress::new(Stage::Messages, rowids.len(), rowids.len()));
        Ok(())
    }

    fn save_message(
        &mut self,
        rowid: i64,
        chats: &[i64],
        attachments: &[i64],
        recoverable: bool,
    ) -> Result<(), IngestError> {
        self.report.messages_seen += 1;
        let (guid, handle, other_handle, has_error, raw) = self
            .src
            .prepare_cached("SELECT * FROM message WHERE ROWID = ?1")?
            .query_row([rowid], |row| {
                Ok((
                    row.get::<_, Option<String>>("guid").ok().flatten(),
                    row.get::<_, Option<i64>>("handle_id").unwrap_or(None),
                    row.get::<_, Option<i64>>("other_handle").unwrap_or(None),
                    // The crate doesn't read this one.
                    matches!(row.get::<_, Option<i64>>("error"), Ok(Some(error)) if error != 0),
                    shape::MESSAGE.read(row)?,
                ))
            })?;
        let Some(guid) = guid.filter(|guid| !guid.is_empty()) else {
            self.report.problem("message", "guid: missing");
            return Ok(());
        };
        let stored = stored_message(self.tx, &guid)?;
        let same_row = stored
            .as_ref()
            .is_some_and(|stored| stored.json == raw.json && stored.blobs[..] == raw.blobs[..]);
        let unchanged = same_row
            && stored
                .as_ref()
                .is_some_and(|stored| stored.parse_version == PARSE_VERSION);
        // Only the parsed message says which bubble an attachment is in, so parse
        // it again for one that we can read now, or that wasn't there before.
        let mut healed = false;
        for attachment in attachments.iter().filter_map(|id| self.attachments.get(id)) {
            healed =
                healed || self.healed.contains(attachment) || !self.is_linked(&guid, attachment)?;
        }

        let mut written = None;
        // Which bubble each attachment is in. We need that from every device, as
        // the copy we keep names only the attachments of its own.
        let mut part_of = HashMap::new();
        if unchanged && !healed {
            let stored = stored.as_ref();
            if let Some(problem) = stored.and_then(|s| s.problem.as_ref()) {
                self.report.problem("message", problem);
            }
            // The same copy, seen later. Something older can't replace it now.
            if stored.is_some_and(|stored| stored.rank.as_of_ms < self.as_of_ms) {
                self.tx
                    .prepare_cached("UPDATE message_raw SET captured_run_id = ?2 WHERE guid = ?1")?
                    .execute(params![guid, self.run_id])?;
            }
        } else {
            let parsed = match &raw.problem {
                Some(problem) => Err(problem.clone()),
                None => parse_row(self.src, rowid)?,
            };
            match &parsed {
                Err(problem) => self.report.problem("message", problem),
                // Saved all the same.
                Ok(parsed) if parsed.unknown_edit => self.report.problem(
                    "message",
                    "message_summary_info: edit history not understood",
                ),
                Ok(_) => {}
            }
            if let Ok(Parsed {
                content: Content::Message(body),
                ..
            }) = &parsed
            {
                for (index, part) in body.parts.iter().enumerate() {
                    for attachment in &part.attachment_guids {
                        part_of.insert(attachment.clone(), index);
                    }
                }
            }
            let rank = Rank::new(&parsed, self.as_of_ms);
            match &stored {
                Some(stored) if stored.rank > rank => {}
                _ => {
                    if stored.is_none() {
                        self.report.messages_new += 1;
                    } else if !same_row {
                        self.report.messages_changed += 1;
                    }
                    let handles = [handle, other_handle]
                        .map(|rowid| rowid.and_then(|rowid| self.handles.get(&rowid).copied()));
                    self.write_raw(&guid, &raw, parsed.as_ref().err(), handles)?;
                    written = Some((parsed, handles[0]));
                }
            }
        }
        self.saw(
            "message",
            &guid,
            if recoverable {
                "recoverable"
            } else {
                "present"
            },
        )?;

        let mut new_links = 0;
        for chat in chats.iter().filter_map(|rowid| self.chats.get(rowid)) {
            new_links += self
                .tx
                .prepare_cached("INSERT OR IGNORE INTO message_chat_raw VALUES (?1, ?2)")?
                .execute([&guid, chat])?;
        }
        let was_written = written.is_some();
        if let Some((Ok(parsed), handle)) = &written {
            self.write_model(&guid, parsed, *handle, has_error)?;
        }
        new_links += self.link_attachments(&guid, attachments, &part_of, was_written)?;
        if was_written || new_links > 0 {
            self.link_model(&guid)?;
        }
        Ok(())
    }

    fn is_linked(&self, message: &str, attachment: &str) -> rusqlite::Result<bool> {
        self.tx
            .prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM message_attachment_raw
                                WHERE message_guid = ?1 AND attachment_guid = ?2)",
            )?
            .query_row([message, attachment], |r| r.get(0))
    }

    fn write_raw(
        &self,
        guid: &str,
        raw: &RawRow,
        problem: Option<&String>,
        [handle, other_handle]: [Option<i64>; 2],
    ) -> rusqlite::Result<()> {
        self.tx
            .prepare_cached(
                "INSERT INTO message_raw (guid, captured_run_id, parse_version, parse_error,
                                          handle_id, other_handle_id, row_json, attributed_body,
                                          message_summary_info, payload_data)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT (guid) DO UPDATE SET
                     captured_run_id = excluded.captured_run_id,
                     parse_version = excluded.parse_version,
                     parse_error = excluded.parse_error,
                     handle_id = excluded.handle_id,
                     other_handle_id = excluded.other_handle_id,
                     row_json = excluded.row_json,
                     attributed_body = excluded.attributed_body,
                     message_summary_info = excluded.message_summary_info,
                     payload_data = excluded.payload_data",
            )?
            .execute(params![
                guid,
                self.run_id,
                PARSE_VERSION,
                problem,
                handle,
                other_handle,
                raw.json,
                raw.blobs[0],
                raw.blobs[1],
                raw.blobs[2]
            ])?;
        Ok(())
    }

    fn write_model(
        &self,
        guid: &str,
        parsed: &Parsed,
        handle: Option<i64>,
        has_error: bool,
    ) -> rusqlite::Result<()> {
        match &parsed.content {
            Content::Reaction(reaction) => self.write_reaction(guid, parsed, reaction, handle),
            Content::Message(body) => self.write_message(guid, parsed, body, handle, has_error),
        }
    }

    fn write_reaction(
        &self,
        guid: &str,
        parsed: &Parsed,
        reaction: &Reaction,
        handle: Option<i64>,
    ) -> rusqlite::Result<()> {
        self.tx
            .prepare_cached(
                "INSERT INTO reaction (guid, target_guid, target_part, handle_id, is_from_me, kind,
                                       emoji, is_removal, reacted_at_ms, is_placed)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT (guid) DO UPDATE SET
                     target_guid = excluded.target_guid,
                     target_part = excluded.target_part,
                     handle_id = excluded.handle_id,
                     is_from_me = excluded.is_from_me,
                     kind = excluded.kind,
                     emoji = excluded.emoji,
                     is_removal = excluded.is_removal,
                     reacted_at_ms = excluded.reacted_at_ms,
                     is_placed = excluded.is_placed",
            )?
            .execute(params![
                guid,
                reaction.target_guid,
                reaction.target_part,
                handle,
                parsed.is_from_me,
                reaction.kind,
                reaction.emoji,
                reaction.is_removal,
                parsed.sent_at_ms,
                reaction.is_placed
            ])?;
        Ok(())
    }

    fn write_message(
        &self,
        guid: &str,
        parsed: &Parsed,
        body: &Body,
        handle: Option<i64>,
        has_error: bool,
    ) -> rusqlite::Result<()> {
        let id: i64 = self
            .tx
            .prepare_cached(
                "INSERT INTO message (guid, handle_id, is_from_me, service, sent_at_ms,
                                      delivered_at_ms, read_at_ms, edited_at_ms, kind, text,
                                      subject, reply_to_guid, reply_to_part, is_edited, is_unsent,
                                      effect, is_failed)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)
                 ON CONFLICT (guid) DO UPDATE SET
                     handle_id = excluded.handle_id,
                     is_from_me = excluded.is_from_me,
                     service = excluded.service,
                     sent_at_ms = excluded.sent_at_ms,
                     delivered_at_ms = excluded.delivered_at_ms,
                     read_at_ms = excluded.read_at_ms,
                     edited_at_ms = excluded.edited_at_ms,
                     kind = excluded.kind,
                     text = excluded.text,
                     subject = excluded.subject,
                     reply_to_guid = excluded.reply_to_guid,
                     reply_to_part = excluded.reply_to_part,
                     is_edited = excluded.is_edited,
                     is_unsent = excluded.is_unsent,
                     effect = excluded.effect,
                     is_failed = excluded.is_failed
                 RETURNING message_id",
            )?
            .query_row(
                params![
                    guid,
                    handle,
                    parsed.is_from_me,
                    body.service,
                    parsed.sent_at_ms,
                    parsed.delivered_at_ms,
                    parsed.read_at_ms,
                    parsed.edited_at_ms,
                    body.kind,
                    body.text,
                    body.subject,
                    body.reply_to_guid,
                    body.reply_to_part,
                    body.is_edited,
                    body.is_unsent,
                    body.effect,
                    has_error && parsed.is_from_me
                ],
                |r| r.get(0),
            )?;
        // Revisions and spans go with their parts.
        for sql in [
            "DELETE FROM message_part WHERE message_id = ?1",
            "DELETE FROM message_link WHERE message_id = ?1",
            "DELETE FROM message_event WHERE message_id = ?1",
        ] {
            self.tx.prepare_cached(sql)?.execute([id])?;
        }
        for (index, part) in body.parts.iter().enumerate() {
            let index = index as i64;
            self.tx
                .prepare_cached("INSERT INTO message_part VALUES (?1, ?2, ?3, ?4, ?5)")?
                .execute(params![id, index, part.kind, part.text, part.is_edited])?;
            for (seq, revision) in part.revisions.iter().enumerate() {
                self.tx
                    .prepare_cached("INSERT INTO message_revision VALUES (?1, ?2, ?3, ?4, ?5)")?
                    .execute(params![
                        id,
                        index,
                        seq as i64,
                        revision.edited_at_ms,
                        revision.text
                    ])?;
            }
            for (seq, span) in part.spans.iter().enumerate() {
                self.tx
                    .prepare_cached(
                        "INSERT INTO message_span VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7,
                             (SELECT attachment_id FROM attachment WHERE guid = ?8))",
                    )?
                    .execute(params![
                        id,
                        index,
                        seq as i64,
                        span.start as i64,
                        span.end as i64,
                        span.kind,
                        span.value,
                        span.attachment_guid
                    ])?;
            }
        }
        if let Some(event) = &body.event {
            // The crate, too, takes 0 for the owner of the database.
            let about = event.about.filter(|rowid| *rowid != 0);
            self.tx
                .prepare_cached("INSERT INTO message_event VALUES (?1, ?2, ?3, ?4, ?5)")?
                .execute(params![
                    id,
                    event.kind,
                    about.and_then(|rowid| self.handles.get(&rowid)),
                    event.about == Some(0),
                    event.name
                ])?;
        }
        for (position, link) in body.links.iter().enumerate() {
            self.tx
                .prepare_cached(
                    "INSERT INTO message_link (message_id, position, url, host, title)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                )?
                .execute(params![
                    id,
                    position as i64,
                    link.url,
                    link.host,
                    link.title
                ])?;
        }
        Ok(())
    }

    /// Save which attachments a message has, and forget those it unsent.
    /// Returns how many links changed.
    fn link_attachments(
        &mut self,
        guid: &str,
        rowids: &[i64],
        part_of: &HashMap<String, usize>,
        was_written: bool,
    ) -> rusqlite::Result<usize> {
        let mut found: Vec<&String> = rowids
            .iter()
            .filter_map(|rowid| self.attachments.get(rowid))
            .collect();
        let mut had: BTreeMap<String, Option<i64>> = BTreeMap::new();
        if was_written || !found.is_empty() {
            let mut statement = self.tx.prepare_cached(
                "SELECT l.attachment_guid, ma.part_index
                 FROM message_attachment_raw l
                 LEFT JOIN message m ON m.guid = l.message_guid
                 LEFT JOIN attachment a ON a.guid = l.attachment_guid
                 LEFT JOIN message_attachment ma
                        ON ma.message_id = m.message_id AND ma.attachment_id = a.attachment_id
                 WHERE l.message_guid = ?1",
            )?;
            let mut rows = statement.query([guid])?;
            while let Some(row) = rows.next()? {
                had.insert(row.get(0)?, row.get(1)?);
            }
        }
        if found.is_empty() && had.is_empty() {
            return Ok(0);
        }

        let unsent: Vec<i64> = self
            .tx
            .prepare_cached(
                "SELECT p.part_index FROM message m JOIN message_part p USING (message_id)
                 WHERE m.guid = ?1 AND p.kind = 'unsent'",
            )?
            .query_map([guid], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        let all_unsent: bool = self
            .tx
            .prepare_cached("SELECT is_unsent FROM message WHERE guid = ?1")?
            .query_row([guid], |r| r.get(0))
            .optional()?
            .unwrap_or(false);
        let mut changed = 0;
        let mut forget = Vec::new();
        if all_unsent || !unsent.is_empty() {
            // This copy only names its own device's attachments. For another's, go
            // by the bubble it was in.
            let mut others = HashSet::new();
            for (attachment, part) in &had {
                let ours: bool = self
                    .tx
                    .prepare_cached(
                        "SELECT EXISTS (SELECT 1 FROM attachment_source
                                        WHERE attachment_guid = ?1 AND source_id = ?2)",
                    )?
                    .query_row(params![attachment, self.source_id], |r| r.get(0))?;
                // Not just any bubble that is left: the two may count differently.
                let shows_one = |part: i64| part_of.values().any(|shown| *shown as i64 == part);
                if !ours && part.is_some_and(shows_one) {
                    others.insert(attachment.clone());
                }
            }
            // Keep only what a remaining bubble shows.
            let shown = |attachment: &str| {
                !all_unsent
                    && if was_written {
                        part_of.contains_key(attachment) || others.contains(attachment)
                    } else {
                        had.contains_key(attachment)
                    }
            };
            for attachment in had.keys().filter(|guid| !shown(guid)) {
                changed += self
                    .tx
                    .prepare_cached(
                        "DELETE FROM message_attachment_raw
                         WHERE message_guid = ?1 AND attachment_guid = ?2",
                    )?
                    .execute([guid, attachment])?;
                self.tx
                    .prepare_cached(
                        "DELETE FROM message_attachment
                         WHERE message_id = (SELECT message_id FROM message WHERE guid = ?1)
                           AND attachment_id =
                               (SELECT attachment_id FROM attachment WHERE guid = ?2)",
                    )?
                    .execute([guid, attachment])?;
                forget.push(attachment.clone());
            }
            forget.extend(
                found
                    .iter()
                    .filter(|guid| !shown(guid))
                    .map(|g| (*g).clone()),
            );
            found.retain(|guid| shown(guid));
        }

        for (position, attachment) in found.into_iter().enumerate() {
            changed += self
                .tx
                .prepare_cached("INSERT OR IGNORE INTO message_attachment_raw VALUES (?1, ?2, ?3)")?
                .execute(params![guid, attachment, position as i64])?;
        }
        if was_written || changed > 0 {
            self.show_attachments(guid)?;
        }
        // Archives from before we matched devices lack these for the copies we
        // didn't keep. What the copy we did keep says comes first.
        for (attachment, part) in part_of {
            self.tx
                .prepare_cached(
                    "UPDATE message_attachment SET part_index = ?3
                     WHERE message_id = (SELECT message_id FROM message WHERE guid = ?1)
                       AND attachment_id =
                           (SELECT attachment_id FROM attachment WHERE guid = ?2)
                       AND (?4 OR part_index IS NULL)",
                )?
                .execute(params![guid, attachment, *part as i64, was_written])?;
        }
        self.unsent_attachments.extend(forget);
        Ok(changed)
    }

    /// Link messages to the chats and attachments we can read now, including
    /// messages this source no longer has.
    fn link_healed(&self) -> rusqlite::Result<()> {
        for healed in &self.healed {
            let messages: Vec<String> = self
                .tx
                .prepare_cached(
                    "SELECT message_guid FROM message_chat_raw WHERE chat_guid = ?1
                     UNION
                     SELECT message_guid FROM message_attachment_raw WHERE attachment_guid = ?1",
                )?
                .query_map([healed], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            for message in messages {
                self.show_attachments(&message)?;
                self.link_model(&message)?;
            }
        }
        Ok(())
    }

    /// Give a message the attachments it is linked to, whether or not this
    /// source still has the links.
    fn show_attachments(&self, guid: &str) -> rusqlite::Result<usize> {
        self.tx
            .prepare_cached(
                "INSERT OR IGNORE INTO message_attachment (message_id, attachment_id)
                 SELECT m.message_id, a.attachment_id
                 FROM message_attachment_raw l
                 JOIN message m ON m.guid = l.message_guid
                 JOIN attachment a ON a.guid = l.attachment_guid
                 WHERE l.message_guid = ?1",
            )?
            .execute([guid])
    }

    /// Fill in what depends on a message's links: its chat, a sticker reaction's
    /// image, and the search text.
    fn link_model(&self, guid: &str) -> rusqlite::Result<()> {
        // The lowest chat that parsed, so it doesn't change between runs.
        for table in ["message", "reaction"] {
            self.tx
                .prepare_cached(&format!(
                    "UPDATE {table} SET chat_id = (
                         SELECT MIN(c.chat_id) FROM message_chat_raw l
                         JOIN chat c ON c.guid = l.chat_guid WHERE l.message_guid = ?1)
                     WHERE guid = ?1"
                ))?
                .execute([guid])?;
        }
        self.tx
            .prepare_cached(
                "UPDATE reaction SET attachment_id = (
                     SELECT MIN(a.attachment_id) FROM message_attachment_raw l
                     JOIN attachment a ON a.guid = l.attachment_guid WHERE l.message_guid = ?1)
                 WHERE guid = ?1 AND kind = 'sticker'",
            )?
            .execute([guid])?;
        self.index_text(guid)
    }

    /// Make a message searchable. Replacing an entry is slow, because the old text
    /// is overwritten, so leave one that is right alone.
    fn index_text(&self, guid: &str) -> rusqlite::Result<()> {
        type Entry = [Option<String>; 3];
        let entry = |row: &Row<'_>| -> rusqlite::Result<Entry> {
            Ok([row.get(1)?, row.get(2)?, row.get(3)?])
        };
        let Some((id, kind, new)) = self
            .tx
            .prepare_cached(
                "SELECT m.message_id, m.text, m.subject, (
                     SELECT group_concat(name, ' ') FROM (
                         SELECT a.transfer_name AS name FROM message_attachment ma
                         JOIN attachment a USING (attachment_id)
                         WHERE ma.message_id = m.message_id
                         UNION ALL
                         SELECT title FROM message_link l WHERE l.message_id = m.message_id
                     )), m.kind
                 FROM message m WHERE m.guid = ?1",
            )?
            .query_row([guid], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(4)?, entry(r)?))
            })
            .optional()?
        else {
            return Ok(());
        };
        let new = Some(new).filter(|new| kind != "other" && new.iter().any(Option::is_some));
        let old = self
            .tx
            .prepare_cached(
                "SELECT rowid, body, subject, extras FROM message_fts WHERE rowid = ?1",
            )?
            .query_row([id], entry)
            .optional()?;
        if old == new {
            return Ok(());
        }
        if old.is_some() {
            self.tx
                .prepare_cached("DELETE FROM message_fts WHERE rowid = ?1")?
                .execute([id])?;
        }
        if let Some([body, subject, extras]) = new {
            self.tx
                .prepare_cached(
                    "INSERT INTO message_fts (rowid, body, subject, extras)
                     VALUES (?1, ?2, ?3, ?4)",
                )?
                .execute(params![id, body, subject, extras])?;
        }
        Ok(())
    }

    // ------------------------------------------------------------ presence

    /// Record that this source has a row.
    fn saw(&self, table: &str, guid: &str, state: &str) -> Result<(), IngestError> {
        let sql = if self.outdated {
            // A newer read of this source didn't have it, or we'd have a row.
            // (?3 is only there to take the parameter.)
            format!(
                "INSERT INTO {table}_source ({table}_guid, source_id, source_state,
                                             first_seen_run_id, last_seen_run_id)
                 SELECT ?1, ?2, 'gone', ?4, ?4 WHERE ?3 IS NOT NULL
                 ON CONFLICT DO NOTHING"
            )
        } else {
            format!(
                "INSERT INTO {table}_source ({table}_guid, source_id, source_state,
                                             first_seen_run_id, last_seen_run_id)
                 VALUES (?1, ?2, ?3, ?4, ?4)
                 ON CONFLICT DO UPDATE SET source_state = excluded.source_state,
                                           last_seen_run_id = excluded.last_seen_run_id"
            )
        };
        self.tx
            .prepare_cached(&sql)?
            .execute(params![guid, self.source_id, state, self.run_id])?;
        Ok(())
    }

    /// We read all of this source, so what we didn't see has left it.
    fn mark_gone(&self) -> rusqlite::Result<()> {
        if self.outdated {
            return Ok(());
        }
        for table in ["message", "chat", "attachment"] {
            self.tx.execute(
                &format!(
                    "UPDATE {table}_source SET source_state = 'gone'
                     WHERE source_id = ?1 AND last_seen_run_id != ?2 AND source_state != 'gone'"
                ),
                [self.source_id, self.run_id],
            )?;
        }
        Ok(())
    }
}

/// Have the crate read one message. `Message::from_guid` would also look up its
/// chats, attachments and replies, which we have already or don't need, and
/// which is slow without the right indexes.
pub(crate) fn parse_row(src: &Connection, rowid: i64) -> rusqlite::Result<Result<Parsed, String>> {
    let mut statement = src.prepare_cached(
        "SELECT m.*, NULL AS chat_id, NULL AS deleted_from,
                0 AS num_attachments, 0 AS num_replies
         FROM message m WHERE m.ROWID = ?1",
    )?;
    Ok(Message::row(&mut statement, [rowid])
        .map_err(|err| err.to_string())
        .and_then(|message| parse::parse(src, &message)))
}

/// The copy of a message the archive has.
pub(crate) fn stored_message(db: &Connection, guid: &str) -> rusqlite::Result<Option<Stored>> {
    db.prepare_cached(
        "SELECT w.row_json, w.attributed_body, w.message_summary_info, w.payload_data,
                w.parse_error,
                (SELECT COUNT(*) FROM message_part p
                 WHERE p.message_id = m.message_id AND p.kind = 'unsent'),
                coalesce(m.edited_at_ms, 0), r.source_as_of_ms, w.parse_version,
                coalesce(m.is_unsent, 0)
         FROM message_raw w
         JOIN ingest_run r ON r.run_id = w.captured_run_id
         LEFT JOIN message m ON m.guid = w.guid
         WHERE w.guid = ?1",
    )?
    .query_row([guid], |r| {
        let problem: Option<String> = r.get(4)?;
        Ok(Stored {
            json: r.get(0)?,
            blobs: [r.get(1)?, r.get(2)?, r.get(3)?],
            rank: Rank {
                parsed: problem.is_none(),
                unsent: r.get(9)?,
                unsent_parts: r.get(5)?,
                edited_at_ms: r.get(6)?,
                as_of_ms: r.get(7)?,
            },
            parse_version: r.get(8)?,
            problem,
        })
    })
    .optional()
}

/// The guid we know each attachment by, by ROWID. Very old databases have none;
/// then it's the attachment's place in its message. One with neither is left out.
pub(crate) fn attachment_guids(src: &Connection) -> rusqlite::Result<HashMap<i64, String>> {
    let mut place: HashMap<i64, (i64, usize)> = HashMap::new();
    let mut seen: HashMap<i64, usize> = HashMap::new();
    for (message, attachment) in joined(
        src,
        "message_attachment_join",
        "message_id",
        "attachment_id",
    )? {
        let position = seen.entry(message).or_default();
        place.entry(attachment).or_insert((message, *position));
        *position += 1;
    }
    let mut guids = HashMap::new();
    let mut statement = src.prepare("SELECT * FROM attachment")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let rowid: i64 = row.get("ROWID")?;
        let own = row.get::<_, Option<String>>("guid").ok().flatten();
        if let Some(guid) = own.filter(|guid| !guid.is_empty()) {
            guids.insert(rowid, guid);
        } else if let Some((message, position)) = place.get(&rowid) {
            let message: Option<String> = src
                .prepare_cached("SELECT guid FROM message WHERE ROWID = ?1")?
                .query_row([message], |r| r.get(0))
                .optional()?
                .flatten();
            if let Some(message) = message {
                guids.insert(rowid, format!("hermes:{message}:{position}"));
            }
        }
    }
    Ok(guids)
}

/// Chats Apple says are the same, by ROWID, both ways round.
pub(crate) fn linked_chats(src: &Connection) -> Result<HashMap<i64, Vec<i64>>, IngestError> {
    let mut linked: HashMap<i64, Vec<i64>> = HashMap::new();
    for (chat, canonical) in ChatToHandle::get_chat_lookup_map(src)? {
        if chat != canonical {
            let (chat, canonical) = (chat.into(), canonical.into());
            linked.entry(chat).or_default().push(canonical);
            linked.entry(canonical).or_default().push(chat);
        }
    }
    Ok(linked)
}

/// Two columns of one of Apple's join tables, in the order it has them.
pub(crate) fn joined(
    src: &Connection,
    table: &str,
    a: &str,
    b: &str,
) -> rusqlite::Result<Vec<(i64, i64)>> {
    src.prepare(&format!(
        "SELECT {a}, {b} FROM {table}
         WHERE {a} IS NOT NULL AND {b} IS NOT NULL ORDER BY {a}, {b}"
    ))?
    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
    .collect()
}
