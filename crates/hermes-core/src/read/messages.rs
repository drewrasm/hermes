//! The messages in a conversation.

use std::path::Path;

use imessage_database::{
    chrono::{Local, NaiveDate, TimeZone},
    rusqlite::{self, Connection, OptionalExtension, Row, params},
};

use super::{
    File, PreviewContent, Reader, Run, Sender,
    conversations::{self, People},
    files, runs,
};
use crate::archive::ArchiveError;

/// Where to look for messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    feature = "app",
    derive(serde::Deserialize, ts_rs::TS),
    serde(tag = "type", content = "value", rename_all = "camelCase")
)]
pub enum Place {
    Conversation(i64),
    /// Messages Apple has linked to no chat.
    NoConversation,
}

/// Which messages to read. The numbers are [`Message::id`]s.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    feature = "app",
    derive(serde::Deserialize, ts_rs::TS),
    serde(tag = "type", content = "value", rename_all = "camelCase")
)]
pub enum Start {
    Latest,
    Before(i64),
    After(i64),
    /// This one, with others on both sides.
    Around(i64),
    /// The first messages from a time on, in Unix milliseconds. If they don't
    /// fill the page, earlier ones do.
    Date(i64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "app",
    derive(serde::Serialize, ts_rs::TS),
    serde(rename_all = "camelCase")
)]
pub struct Page {
    /// Oldest first.
    pub messages: Vec<Message>,
    pub has_older: bool,
    pub has_newer: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "app",
    derive(serde::Serialize, ts_rs::TS),
    serde(rename_all = "camelCase")
)]
pub struct Message {
    /// Ours. Stays the same from one run to the next.
    pub id: i64,
    pub guid: String,
    pub kind: MessageKind,
    /// What happened, if `kind` is `Event`. `None` in an archive that hasn't seen
    /// the message since Hermes started saving this.
    pub event: Option<Event>,
    pub sender: Sender,
    pub sent_at_ms: i64,
    pub delivered_at_ms: Option<i64>,
    pub read_at_ms: Option<i64>,
    pub edited_at_ms: Option<i64>,
    /// iMessage, SMS, RCS or another name Apple uses.
    pub service: Option<String>,
    pub subject: Option<String>,
    /// How it was sent: `slam`, `loud`, `gentle`, `invisible_ink`, `confetti`,
    /// `echo`, `fireworks`, `balloons`, `heart`, `lasers`, `shooting_star`,
    /// `sparkles` or `spotlight`. Anything else is Apple's own id for one we don't
    /// know.
    pub effect: Option<String>,
    /// Apple couldn't send it. Only for messages from me.
    pub is_failed: bool,
    /// The bubbles. Empty unless `kind` is `Message`.
    pub parts: Vec<Part>,
    /// Files that no bubble names, or an event's, such as the new group photo.
    /// Empty for unknown messages.
    pub other_files: Vec<File>,
    pub links: Vec<Link>,
    pub reply_to: Option<ReplyTo>,
    /// In Apple's Recently Deleted on one device, and on no other device. Once
    /// it is gone from there too, we can't tell why, so this is false again.
    pub is_recently_deleted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    feature = "app",
    derive(serde::Serialize, ts_rs::TS),
    serde(rename_all = "camelCase")
)]
pub enum MessageKind {
    Message,
    /// Something that happened, such as someone leaving. See [`Message::event`].
    Event,
    /// Something we can't show yet, such as a vote in a poll (#54).
    Unknown,
}

/// What the sender of an event did.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "app",
    derive(serde::Serialize, ts_rs::TS),
    serde(tag = "type", content = "value", rename_all = "camelCase")
)]
pub enum Event {
    Added(Sender),
    Removed(Sender),
    Left,
    /// Changed the group's name, or with `None` removed it.
    Renamed(Option<String>),
    PhotoChanged,
    PhotoRemoved,
    BackgroundChanged,
    BackgroundRemoved,
    /// Has a new phone number.
    NumberChanged,
    /// Kept an audio message that would have expired.
    AudioKept,
    SharePlay,
    LocationStarted,
    LocationStopped,
}

/// One bubble.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "app",
    derive(serde::Serialize, ts_rs::TS),
    serde(rename_all = "camelCase")
)]
pub struct Part {
    pub index: i64,
    pub kind: PartKind,
    pub text: Option<String>,
    /// The text in pieces, with how each looks and the custom emoji between them.
    /// Empty if all of it is plain.
    pub runs: Vec<Run>,
    /// Not the custom emoji in `runs`. Empty for a `File` if we have no record of it, such as expired audio.
    pub files: Vec<File>,
    pub is_edited: bool,
    /// What it said before, oldest first.
    pub revisions: Vec<Revision>,
    /// As they are now, oldest first.
    pub reactions: Vec<Reaction>,
    /// Put on the bubble, oldest first. One used as a reaction is in `reactions`.
    pub stickers: Vec<PlacedSticker>,
    /// How many messages reply to it.
    pub reply_count: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    feature = "app",
    derive(serde::Serialize, ts_rs::TS),
    serde(rename_all = "camelCase")
)]
pub enum PartKind {
    Text,
    File,
    /// A web address with a preview. See [`Message::links`].
    Link,
    /// From an iMessage app, such as a poll or a payment.
    App,
    Unsent,
    /// There is nothing we can show.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "app",
    derive(serde::Serialize, ts_rs::TS),
    serde(rename_all = "camelCase")
)]
pub struct Revision {
    pub at_ms: Option<i64>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "app",
    derive(serde::Serialize, ts_rs::TS),
    serde(rename_all = "camelCase")
)]
pub struct Reaction {
    pub sender: Sender,
    pub kind: ReactionKind,
    pub at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "app",
    derive(serde::Serialize, ts_rs::TS),
    serde(rename_all = "camelCase")
)]
pub struct PlacedSticker {
    pub sender: Sender,
    pub file: Option<File>,
    pub at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "app",
    derive(serde::Serialize, ts_rs::TS),
    serde(tag = "type", content = "value", rename_all = "camelCase")
)]
pub enum ReactionKind {
    Loved,
    Liked,
    Disliked,
    Laughed,
    Emphasized,
    Questioned,
    /// `None` if Apple didn't record which.
    Emoji(Option<String>),
    Sticker(Option<File>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "app",
    derive(serde::Serialize, ts_rs::TS),
    serde(rename_all = "camelCase")
)]
pub struct Link {
    pub url: String,
    pub host: Option<String>,
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "app",
    derive(serde::Serialize, ts_rs::TS),
    serde(rename_all = "camelCase")
)]
pub struct ReplyTo {
    /// Which bubble of the original, by [`Part::index`]. If it has no such
    /// bubble, the reply counts for its first one.
    pub part: i64,
    /// `None` if we don't have it.
    pub original: Option<Quote>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "app",
    derive(serde::Serialize, ts_rs::TS),
    serde(rename_all = "camelCase")
)]
pub struct Quote {
    pub message_id: i64,
    pub sender: Sender,
    pub content: PreviewContent,
}

/// More than anyone needs on a page.
const MOST_MESSAGES: usize = 100_000;

/// When a message was sent, and its id for those sent at the same time.
type Position = (i64, i64);

impl Reader {
    /// Read up to `limit` messages. `None` if there is no such conversation, or
    /// the message to start from isn't in it.
    pub fn messages(
        &self,
        place: Place,
        start: Start,
        limit: usize,
    ) -> Result<Option<Page>, ArchiveError> {
        self.at_one_moment(|db| {
            let chats: Vec<Option<i64>> = match place {
                Place::NoConversation => vec![None],
                Place::Conversation(id) => {
                    let Some(id) = conversations::survivor(db, id)? else {
                        return Ok(None);
                    };
                    let chats = conversations::chats(db, Some(id))?.remove(&id);
                    chats
                        .unwrap_or_default()
                        .ids
                        .into_iter()
                        .map(Some)
                        .collect()
                }
            };
            let Some(page) = find(db, &chats, start, limit.clamp(1, MOST_MESSAGES))? else {
                return Ok(None);
            };
            let people = People::load(db)?;
            let messages = page
                .ids
                .iter()
                .map(|id| load(db, &self.folder, &people, *id))
                .collect::<Result<_, _>>()?;
            Ok(Some(Page {
                messages,
                has_older: page.has_older,
                has_newer: page.has_newer,
            }))
        })
    }
}

struct Found {
    ids: Vec<i64>,
    has_older: bool,
    has_newer: bool,
}

/// Which messages are on a page.
fn find(
    db: &Connection,
    chats: &[Option<i64>],
    start: Start,
    limit: usize,
) -> rusqlite::Result<Option<Found>> {
    let anchor = match start {
        Start::Latest => (i64::MAX, i64::MAX),
        Start::Date(at_ms) => (at_ms, i64::MIN),
        Start::Before(id) | Start::After(id) | Start::Around(id) => {
            let found: Option<(i64, Option<i64>)> = db
                .prepare_cached("SELECT sent_at_ms, chat_id FROM message WHERE message_id = ?1")?
                .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            match found {
                Some((sent_at_ms, chat)) if chats.contains(&chat) => {
                    // What is at the anchor counts as newer, so go just past it.
                    let past = matches!(start, Start::After(_));
                    (sent_at_ms, id + i64::from(past))
                }
                _ => return Ok(None),
            }
        }
    };
    // One more than needed on each side, to know if there are others.
    let mut older = beside(db, chats, anchor, true, limit + 1)?;
    let mut newer = beside(db, chats, anchor, false, limit + 1)?;
    let (keep_older, keep_newer) = match start {
        Start::Latest | Start::Before(_) => (limit, 0),
        Start::After(_) => (0, limit),
        Start::Around(_) | Start::Date(_) => {
            let wanted = if matches!(start, Start::Date(_)) {
                0
            } else {
                limit / 2
            };
            let newer = newer.len().min(limit - older.len().min(wanted));
            (limit - newer, newer)
        }
    };
    let has_older = older.len() > keep_older;
    let has_newer = newer.len() > keep_newer;
    older.truncate(keep_older);
    newer.truncate(keep_newer);
    older.reverse();
    Ok(Some(Found {
        ids: older.into_iter().chain(newer).map(|(_, id)| id).collect(),
        has_older,
        has_newer,
    }))
}

/// The messages closest to a position, on one side of it, closest first.
fn beside(
    db: &Connection,
    chats: &[Option<i64>],
    (at_ms, id): Position,
    older: bool,
    limit: usize,
) -> rusqlite::Result<Vec<Position>> {
    let (compare, order) = if older { ("<", "DESC") } else { (">=", "ASC") };
    // One chat at a time, so each can use the index.
    let mut statement = db.prepare_cached(&format!(
        "SELECT sent_at_ms, message_id FROM message
         WHERE chat_id IS ?1 AND (sent_at_ms, message_id) {compare} (?2, ?3)
         ORDER BY sent_at_ms {order}, message_id {order} LIMIT ?4"
    ))?;
    let mut found: Vec<Position> = Vec::new();
    for chat in chats {
        let rows = statement.query_map(params![chat, at_ms, id, limit as i64], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
        for row in rows {
            found.push(row?);
        }
    }
    found.sort_unstable();
    if older {
        found.reverse();
    }
    found.truncate(limit);
    Ok(found)
}

fn load(db: &Connection, folder: &Path, people: &People, id: i64) -> rusqlite::Result<Message> {
    let mut statement = db.prepare_cached(
        "SELECT guid, kind, is_from_me, handle_id, sent_at_ms, delivered_at_ms, read_at_ms,
                edited_at_ms, service, subject, text, is_unsent, reply_to_guid, reply_to_part,
                EXISTS (SELECT 1 FROM message_source s
                        WHERE s.message_guid = m.guid AND s.source_state = 'recoverable')
                AND NOT EXISTS (SELECT 1 FROM message_source s
                                WHERE s.message_guid = m.guid AND s.source_state = 'present'),
                effect, is_failed
         FROM message m WHERE message_id = ?1",
    )?;
    statement.query_row([id], |row| {
        let guid: String = row.get(0)?;
        let kind = match row.get::<_, String>(1)?.as_str() {
            "message" => MessageKind::Message,
            "announcement" => MessageKind::Event,
            _ => MessageKind::Unknown,
        };
        let mut message = Message {
            id,
            kind,
            event: None,
            sender: people.sender(row.get(2)?, row.get(3)?),
            sent_at_ms: row.get(4)?,
            delivered_at_ms: row.get(5)?,
            read_at_ms: row.get(6)?,
            edited_at_ms: row.get(7)?,
            service: row.get(8)?,
            subject: row.get(9)?,
            effect: row.get(15)?,
            is_failed: row.get(16)?,
            parts: vec![],
            other_files: vec![],
            links: links(db, id)?,
            reply_to: reply_to(db, people, row)?,
            is_recently_deleted: row.get(14)?,
            guid,
        };
        if kind == MessageKind::Message {
            message.parts = parts(db, id, row.get(10)?, row.get(11)?)?;
            if !message.links.is_empty() {
                // An app's bubble has no links of its own, so it's a preview.
                for part in message.parts.iter_mut().filter(|p| p.kind == PartKind::App) {
                    part.kind = PartKind::Link;
                }
            }
            let emoji = runs::add(db, folder, people, &mut message)?;
            add_files(db, folder, &mut message, &emoji)?;
            add_reactions(db, folder, people, &mut message)?;
            add_reply_counts(db, &mut message)?;
        } else if kind == MessageKind::Event {
            message.event = event(db, people, id)?;
            let files = files::of_message(db, Some(folder), id)?;
            message.other_files = files.into_iter().map(|(_, file)| file).collect();
        }
        Ok(message)
    })
}

fn event(db: &Connection, people: &People, message: i64) -> rusqlite::Result<Option<Event>> {
    db.prepare_cached(
        "SELECT kind, is_about_me, handle_id, name FROM message_event WHERE message_id = ?1",
    )?
    .query_row([message], |row| {
        let about = || Ok::<_, rusqlite::Error>(people.sender(row.get(1)?, row.get(2)?));
        Ok(match row.get::<_, String>(0)?.as_str() {
            "added" => Event::Added(about()?),
            "removed" => Event::Removed(about()?),
            "left" => Event::Left,
            "renamed" => Event::Renamed(row.get(3)?),
            "photo_changed" => Event::PhotoChanged,
            "photo_removed" => Event::PhotoRemoved,
            "background_changed" => Event::BackgroundChanged,
            "background_removed" => Event::BackgroundRemoved,
            "number_changed" => Event::NumberChanged,
            "audio_kept" => Event::AudioKept,
            "shareplay" => Event::SharePlay,
            "location_started" => Event::LocationStarted,
            _ => Event::LocationStopped,
        })
    })
    .optional()
}

/// The bubbles, with what they said before.
fn parts(
    db: &Connection,
    message: i64,
    text: Option<String>,
    is_unsent: bool,
) -> rusqlite::Result<Vec<Part>> {
    let part = |index, kind, text, is_edited| Part {
        index,
        kind,
        text,
        runs: vec![],
        files: vec![],
        is_edited,
        revisions: vec![],
        reactions: vec![],
        stickers: vec![],
        reply_count: 0,
    };
    let mut parts = db
        .prepare_cached(
            "SELECT part_index, kind, text, is_edited FROM message_part
             WHERE message_id = ?1 ORDER BY part_index",
        )?
        .query_map([message], |r| {
            let kind = match r.get::<_, String>(1)?.as_str() {
                "text" => PartKind::Text,
                "attachment" => PartKind::File,
                "app" => PartKind::App,
                _ => PartKind::Unsent,
            };
            Ok(part(r.get(0)?, kind, r.get(2)?, r.get(3)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    if parts.is_empty() {
        let kind = match &text {
            _ if is_unsent => PartKind::Unsent,
            Some(_) => PartKind::Text,
            None => PartKind::Unknown,
        };
        parts.push(part(0, kind, text, false));
    } else if let [only] = &mut parts[..]
        && only.kind == PartKind::App
    {
        // The words of an app or link are only saved with the whole message.
        only.text = only.text.take().or(text);
    }
    let mut statement = db.prepare_cached(
        "SELECT part_index, edited_at_ms, text FROM message_revision
         WHERE message_id = ?1 ORDER BY part_index, seq",
    )?;
    let mut rows = statement.query([message])?;
    while let Some(row) = rows.next()? {
        at(&mut parts, row.get(0)?).revisions.push(Revision {
            at_ms: row.get(1)?,
            text: row.get(2)?,
        });
    }
    Ok(parts)
}

/// A bubble by its index. One we don't know is taken to be the first, so nothing
/// gets lost.
fn at(parts: &mut [Part], index: i64) -> &mut Part {
    let found = parts.iter().position(|part| part.index == index);
    &mut parts[found.unwrap_or(0)]
}

/// Give the bubbles their files, except custom emoji, which are in the text.
/// `emoji` has the ones there, but another device's row for the same emoji may
/// not be matched to it, and an edit may have removed one. All files that a
/// bubble of text names are emoji.
fn add_files(
    db: &Connection,
    folder: &Path,
    message: &mut Message,
    emoji: &[i64],
) -> rusqlite::Result<()> {
    for (index, file) in files::of_message(db, Some(folder), message.id)? {
        if emoji.contains(&file.id) {
            continue;
        }
        let has_emoji = |part: &Part| {
            let is_emoji = |run: &Run| matches!(run, Run::Emoji(Some(_)));
            part.is_edited || part.runs.iter().any(is_emoji)
        };
        match message.parts.iter_mut().find(|p| Some(p.index) == index) {
            Some(part) if part.kind == PartKind::Text && has_emoji(part) => {}
            Some(part) => part.files.push(file),
            None => message.other_files.push(file),
        }
    }
    // Without a body to name them, such as in old messages, they are all there is.
    if let [part] = &mut message.parts[..]
        && part.kind == PartKind::Unknown
        && message.other_files.iter().any(|file| !file.is_hidden)
    {
        part.kind = PartKind::File;
        part.files.append(&mut message.other_files);
    }
    // The body may only say that there is a file. With one of each, it's clear
    // which; Apple's order isn't reliable enough to match more.
    let mut nameless = message
        .parts
        .iter_mut()
        .filter(|part| part.kind == PartKind::File && part.files.is_empty());
    if let (Some(part), None) = (nameless.next(), nameless.next()) {
        let (mut shown, hidden): (Vec<_>, Vec<_>) = std::mem::take(&mut message.other_files)
            .into_iter()
            .partition(|file| !file.is_hidden);
        if shown.len() == 1 {
            part.files.append(&mut shown);
        }
        message.other_files = shown.into_iter().chain(hidden).collect();
    }
    Ok(())
}

/// Apple keeps one reaction for each person and bubble, and replaces it when they
/// change or remove it. We keep them all, so the last one counts. Placed stickers
/// are apart: people can put several on a bubble.
fn add_reactions(
    db: &Connection,
    folder: &Path,
    people: &People,
    message: &mut Message,
) -> rusqlite::Result<()> {
    let mut statement = db.prepare_cached(
        "SELECT target_part, is_from_me, handle_id, kind, emoji, is_removal, reacted_at_ms,
                attachment_id, is_placed
         FROM reaction WHERE target_guid = ?1
         -- Of two at the same time, the one that is still there.
         ORDER BY reacted_at_ms, is_removal DESC, reaction_id",
    )?;
    let mut rows = statement.query([&message.guid])?;
    while let Some(row) = rows.next()? {
        let sender = people.sender(row.get(1)?, row.get(2)?);
        let part = at(&mut message.parts, row.get(0)?);
        let sticker = || match row.get(7)? {
            Some(id) => files::by_id(db, Some(folder), id),
            None => Ok(None),
        };
        if row.get(8)? {
            part.stickers.push(PlacedSticker {
                sender,
                file: sticker()?,
                at_ms: row.get(6)?,
            });
            continue;
        }
        let reactions = &mut part.reactions;
        let kind = match row.get::<_, String>(3)?.as_str() {
            "loved" => ReactionKind::Loved,
            "liked" => ReactionKind::Liked,
            "disliked" => ReactionKind::Disliked,
            "laughed" => ReactionKind::Laughed,
            "emphasized" => ReactionKind::Emphasized,
            "questioned" => ReactionKind::Questioned,
            "emoji" => ReactionKind::Emoji(row.get(4)?),
            _ => ReactionKind::Sticker(sticker()?),
        };
        // Two unknown senders may be two people.
        if sender != Sender::Unknown {
            reactions.retain(|other| other.sender != sender);
        }
        if !row.get::<_, bool>(5)? {
            reactions.push(Reaction {
                sender,
                kind,
                at_ms: row.get(6)?,
            });
        }
    }
    Ok(())
}

fn add_reply_counts(db: &Connection, message: &mut Message) -> rusqlite::Result<()> {
    let mut statement = db.prepare_cached(
        "SELECT coalesce(reply_to_part, 0), COUNT(*) FROM message
         WHERE reply_to_guid = ?1 GROUP BY 1",
    )?;
    let mut rows = statement.query([&message.guid])?;
    while let Some(row) = rows.next()? {
        at(&mut message.parts, row.get(0)?).reply_count += row.get::<_, i64>(1)? as u64;
    }
    Ok(())
}

pub(super) fn links(db: &Connection, message: i64) -> rusqlite::Result<Vec<Link>> {
    db.prepare_cached(
        "SELECT url, host, title FROM message_link WHERE message_id = ?1 ORDER BY position",
    )?
    .query_map([message], |r| {
        Ok(Link {
            url: r.get(0)?,
            host: r.get(1)?,
            title: r.get(2)?,
        })
    })?
    .collect()
}

fn reply_to(
    db: &Connection,
    people: &People,
    reply: &Row<'_>,
) -> rusqlite::Result<Option<ReplyTo>> {
    let Some(guid) = reply.get::<_, Option<String>>(12)? else {
        return Ok(None);
    };
    let part = reply.get::<_, Option<i64>>(13)?.unwrap_or(0);
    let original = db
        .prepare_cached(
            "SELECT m.message_id, m.is_from_me, m.handle_id, p.part_index,
                    m.is_unsent OR coalesce(p.kind = 'unsent', 0),
                    iif(p.part_index IS NULL OR p.kind = 'app', coalesce(m.text, m.subject), p.text)
             FROM message m
             LEFT JOIN message_part p ON p.message_id = m.message_id AND p.part_index = ?2
             WHERE m.guid = ?1",
        )?
        .query_row(params![guid, part], |r| {
            let id = r.get(0)?;
            Ok(Quote {
                message_id: id,
                sender: people.sender(r.get(1)?, r.get(2)?),
                content: conversations::content(db, id, r.get(3)?, r.get(4)?, r.get(5)?)?,
            })
        })
        .optional()?;
    Ok(Some(ReplyTo { part, original }))
}

/// When a day like `2024-05-31` starts on this Mac, for [`Start::Date`].
pub fn start_of_day(day: &str) -> Option<i64> {
    start(NaiveDate::parse_from_str(day, "%Y-%m-%d").ok()?)
}

/// When the day after it starts.
pub fn end_of_day(day: &str) -> Option<i64> {
    let day = NaiveDate::parse_from_str(day, "%Y-%m-%d").ok()?;
    // A place that moves across the date line can skip a whole day.
    day.iter_days().skip(1).take(3).find_map(start)
}

fn start(day: NaiveDate) -> Option<i64> {
    // In a few places the clock skips midnight once a year.
    (0..3)
        .filter_map(|hour| day.and_hms_opt(hour, 0, 0))
        .find_map(|time| Local.from_local_datetime(&time).earliest())
        .map(|time| time.timestamp_millis())
}

#[cfg(test)]
mod tests;
