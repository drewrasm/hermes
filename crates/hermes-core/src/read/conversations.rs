//! The conversation list.

use std::{
    cmp::Reverse,
    collections::{BTreeMap, HashMap, HashSet},
};

use imessage_database::{
    rusqlite::{self, Connection, OptionalExtension, params},
    tables::chat::ChatFilterStatus,
};

use super::{
    Name, Person, Reader,
    files::{self, FileKind},
};
use crate::archive::ArchiveError;

/// How much of a message the list gets, in characters.
const PREVIEW_LENGTH: usize = 200;

/// One row of the conversation list.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "app",
    derive(serde::Serialize, ts_rs::TS),
    serde(rename_all = "camelCase")
)]
pub struct Conversation {
    /// Ours. Stays the same from one run to the next.
    pub id: i64,
    /// The name the group was given, or its people.
    pub title: String,
    pub is_group: bool,
    pub kind: Kind,
    /// Who is in it now or, if everyone has left, who used to be.
    pub people: Vec<Person>,
    pub message_count: u64,
    /// When the message in `preview` was sent. If there is none, when the last
    /// group event was.
    pub last_message_at_ms: Option<i64>,
    /// The last message. Reactions and group events don't count.
    pub preview: Option<Preview>,
}

/// Where Messages puts a conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(
    feature = "app",
    derive(serde::Serialize, ts_rs::TS),
    serde(rename_all = "camelCase")
)]
pub enum Kind {
    Known,
    UnknownSender,
    Junk,
}

/// Which conversations to list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    feature = "app",
    derive(serde::Deserialize, ts_rs::TS),
    serde(rename_all = "camelCase")
)]
pub enum Section {
    /// Everything but junk.
    Main,
    Junk,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "app",
    derive(serde::Serialize, ts_rs::TS),
    serde(rename_all = "camelCase")
)]
pub struct Preview {
    pub sender: Sender,
    pub content: PreviewContent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "app",
    derive(serde::Serialize, ts_rs::TS),
    serde(tag = "type", content = "value", rename_all = "camelCase")
)]
pub enum Sender {
    Me,
    Person(Person),
    /// Apple didn't record who.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "app",
    derive(serde::Serialize, ts_rs::TS),
    serde(tag = "type", content = "value", rename_all = "camelCase")
)]
pub enum PreviewContent {
    /// The start of the text, on one line.
    Text(String),
    Photo,
    Video,
    VoiceNote,
    Audio,
    Sticker,
    /// Any other file, with its name.
    File(Option<String>),
    /// From an iMessage app, such as a poll or a payment.
    App,
    Unsent,
    /// Something we can't show yet.
    Unknown,
}

/// The last message of a chat.
struct Last {
    order: (i64, i64),
    preview: Preview,
}

impl Reader {
    /// List every conversation that has messages, newest first.
    pub fn conversations(&self, section: Section) -> Result<Vec<Conversation>, ArchiveError> {
        let mut found = self.at_one_moment(|db| load(db, &People::load(db)?, None))?;
        found.retain(|c| (c.kind == Kind::Junk) == (section == Section::Junk));
        Ok(found)
    }

    /// One conversation, junk or not. An id that has since been merged into
    /// another gives that other one.
    pub fn conversation(&self, id: i64) -> Result<Option<Conversation>, ArchiveError> {
        self.at_one_moment(|db| match survivor(db, id)? {
            Some(id) => Ok(load(db, &People::load(db)?, Some(&[id]))?.pop()),
            None => Ok(None),
        })
    }
}

/// The conversation an id stands for now, if there is one.
pub(super) fn survivor(db: &Connection, id: i64) -> rusqlite::Result<Option<i64>> {
    db.query_row(
        "SELECT coalesce(merged_into, conversation_id) FROM conversation
         WHERE conversation_id = ?1",
        [id],
        |r| r.get(0),
    )
    .optional()
}

/// Conversations that have messages, newest first: all of them, or only these.
pub(super) fn load(
    db: &Connection,
    people: &People,
    only: Option<&[i64]>,
) -> rusqlite::Result<Vec<Conversation>> {
    let mut chats = match only {
        Some([]) => return Ok(vec![]),
        Some([one]) => chats(db, Some(*one))?,
        _ => chats(db, None)?,
    };
    let members = members(db)?;

    let mut statement = db.prepare(
        "SELECT v.conversation_id, v.display_name, v.is_group, v.message_count,
                v.last_message_at_ms, v.representative_chat_id, c.chat_identifier
         FROM conversation v LEFT JOIN chat c ON c.chat_id = v.representative_chat_id
         WHERE v.merged_into IS NULL AND v.message_count > 0
           AND (?1 IS NULL OR v.conversation_id IN (SELECT value FROM json_each(?1)))",
    )?;
    let mut rows = statement.query([only.map(json)])?;
    let mut found = Vec::new();
    while let Some(row) = rows.next()? {
        let id = row.get(0)?;
        let chats = chats.remove(&id).unwrap_or_default();
        let representative: Option<i64> = row.get(5)?;
        // The other chats have the same people, unless this one lost them.
        let handles = representative
            .iter()
            .chain(&chats.ids)
            .find_map(|chat| members.get(chat))
            .map_or(&[][..], Vec::as_slice);
        let people_here = people.of(handles);
        let is_group = row.get(2)?;
        let last = latest(db, &chats.ids, people)?;
        found.push(Conversation {
            id,
            title: title(row.get(1)?, &people_here, is_group, row.get(6)?),
            is_group,
            kind: chats.kind.unwrap_or(Kind::Known),
            people: people_here,
            message_count: row.get::<_, i64>(3)? as u64,
            last_message_at_ms: match &last {
                Some(last) => Some(last.order.0),
                None => row.get(4)?,
            },
            preview: last.map(|last| last.preview),
        });
    }
    found.sort_by_key(|c| Reverse((c.last_message_at_ms, c.id)));
    Ok(found)
}

/// Ids as a list that SQLite can read.
pub(super) fn json(ids: &[i64]) -> String {
    let ids: Vec<String> = ids.iter().map(i64::to_string).collect();
    format!("[{}]", ids.join(","))
}

/// What to call someone among these people: their first name, unless someone
/// else has the same one.
fn among<'a>(people: &[Person], person: &'a Person) -> &'a str {
    let short = person.short_label();
    let is_shared = people
        .iter()
        .any(|other| other.id != person.id && other.short_label() == short);
    if is_shared { person.label() } else { short }
}

impl Conversation {
    /// What to call someone in this conversation, such as who sent the preview.
    pub fn label<'a>(&self, person: &'a Person) -> &'a str {
        among(&self.people, person)
    }
}

/// The name a group was given or, without one, its people.
fn title(
    given: Option<String>,
    people: &[Person],
    is_group: bool,
    address: Option<String>,
) -> String {
    if let Some(name) = given.map(|name| one_line(&name)).filter(|n| !n.is_empty()) {
        return name;
    }
    let names: Vec<&str> = match people {
        [one] => vec![one.label()],
        _ => people.iter().map(|person| among(people, person)).collect(),
    };
    match names[..] {
        // A group's address is a code, which says nothing.
        [] => address
            .filter(|_| !is_group)
            .unwrap_or_else(|| "Unnamed group".into()),
        [one] => one.into(),
        [a, b] => format!("{a} & {b}"),
        [a, b, c] => format!("{a}, {b} & {c}"),
        [a, b, c, _] => format!("{a}, {b}, {c} + 1 other"),
        [a, b, c, ref more @ ..] => format!("{a}, {b}, {c} + {} others", more.len()),
    }
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) struct People {
    by_handle: HashMap<i64, i64>,
    by_id: HashMap<i64, Person>,
}

impl People {
    pub(super) fn load(db: &Connection) -> rusqlite::Result<Self> {
        let mut people = Self {
            by_handle: HashMap::new(),
            by_id: HashMap::new(),
        };
        let mut statement = db.prepare(
            "SELECT h.handle_id, h.participant_id, h.address, l.is_shared,
                    c.given_name, c.family_name, c.organization
             FROM handle h LEFT JOIN handle_contact l USING (handle_id)
                           LEFT JOIN contact c USING (contact_id)
             ORDER BY h.handle_id",
        )?;
        // Whose name is from a card with an address that others have too.
        let mut unsure: HashSet<i64> = HashSet::new();
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let (id, address) = (row.get(1)?, row.get(2)?);
            people.by_handle.insert(row.get(0)?, id);
            let person = people.by_id.entry(id).or_insert_with(|| Person {
                id,
                name: None,
                addresses: Vec::new(),
            });
            let is_shared = row.get::<_, Option<bool>>(3)?.unwrap_or(false);
            if (person.name.is_none() || (unsure.contains(&id) && !is_shared))
                && let Some(name) = Name::new(row.get(4)?, row.get(5)?, row.get(6)?)
            {
                person.name = Some(name);
                if is_shared {
                    unsure.insert(id);
                } else {
                    unsure.remove(&id);
                }
            }
            // The same address on iMessage and SMS is two handles.
            if !person.addresses.contains(&address) {
                person.addresses.push(address);
            }
        }
        Ok(people)
    }

    pub(super) fn all(&self) -> impl Iterator<Item = &Person> {
        self.by_id.values()
    }

    fn who(&self, handle: i64) -> Option<&Person> {
        self.by_id.get(self.by_handle.get(&handle)?)
    }

    pub(super) fn sender(&self, is_from_me: bool, handle: Option<i64>) -> Sender {
        if is_from_me {
            return Sender::Me;
        }
        let person = handle.and_then(|handle| self.who(handle));
        person.cloned().map_or(Sender::Unknown, Sender::Person)
    }

    pub(super) fn by_address(&self, address: &str) -> Option<&Person> {
        self.by_id
            .values()
            .filter(|person| person.addresses.iter().any(|known| known == address))
            .min_by_key(|person| person.id)
    }

    /// The people behind some handles, each once.
    fn of(&self, handles: &[i64]) -> Vec<Person> {
        let mut seen = HashSet::new();
        handles
            .iter()
            .filter_map(|handle| self.who(*handle))
            .filter(|person| seen.insert(person.id))
            .cloned()
            .collect()
    }
}

/// The chats that make up a conversation.
#[derive(Default)]
pub(super) struct Chats {
    pub(super) ids: Vec<i64>,
    /// Junk only if every chat is, so nothing real gets hidden.
    kind: Option<Kind>,
}

impl Chats {
    pub(super) fn kind(&self) -> Option<Kind> {
        self.kind
    }
}

pub(super) fn chats(db: &Connection, only: Option<i64>) -> rusqlite::Result<HashMap<i64, Chats>> {
    let mut found: HashMap<i64, Chats> = HashMap::new();
    let mut statement = db.prepare(
        "SELECT conversation_id, chat_id, filter_status FROM chat
         WHERE conversation_id IS NOT NULL AND (?1 IS NULL OR conversation_id = ?1)
         ORDER BY chat_id",
    )?;
    let mut rows = statement.query([only])?;
    while let Some(row) = rows.next()? {
        let kind = match ChatFilterStatus::from_code(row.get(2)?) {
            None | Some(ChatFilterStatus::Unfiltered) => Kind::Known,
            Some(ChatFilterStatus::Junk) => Kind::Junk,
            Some(ChatFilterStatus::UnknownSenders | ChatFilterStatus::Unknown(_)) => {
                Kind::UnknownSender
            }
        };
        let chats = found.entry(row.get(0)?).or_default();
        chats.ids.push(row.get(1)?);
        chats.kind = Some(chats.kind.map_or(kind, |so_far| so_far.min(kind)));
    }
    Ok(found)
}

/// The handles in each chat: who is in it now, or everyone who was if nobody is.
/// Ingest groups chats by the same rule.
fn members(db: &Connection) -> rusqlite::Result<HashMap<i64, Vec<i64>>> {
    let mut all: BTreeMap<i64, (Vec<i64>, Vec<i64>)> = BTreeMap::new();
    let mut statement = db.prepare(
        "SELECT chat_id, handle_id, is_current FROM chat_participant ORDER BY handle_id",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let (now, before) = all.entry(row.get(0)?).or_default();
        if row.get(2)? { now } else { before }.push(row.get(1)?);
    }
    Ok(all
        .into_iter()
        .map(|(chat, (now, before))| (chat, if now.is_empty() { before } else { now }))
        .collect())
}

/// The last message in any of these chats.
fn latest(db: &Connection, chats: &[i64], people: &People) -> rusqlite::Result<Option<Last>> {
    // One chat at a time, so each can use the index.
    let mut statement = db.prepare_cached(
        "SELECT message_id, sent_at_ms, is_from_me, handle_id, is_unsent,
                coalesce(text, subject)
         FROM message WHERE chat_id = ?1 AND kind = 'message'
         ORDER BY sent_at_ms DESC, message_id DESC LIMIT 1",
    )?;
    let mut newest: Option<Last> = None;
    for chat in chats {
        let last = statement
            .query_row([*chat], |row| {
                Ok(Last {
                    order: (row.get(1)?, row.get(0)?),
                    preview: Preview {
                        sender: people.sender(row.get(2)?, row.get(3)?),
                        content: content(db, row.get(0)?, None, row.get(4)?, row.get(5)?)?,
                    },
                })
            })
            .optional()?;
        if let Some(last) = last
            && newest
                .as_ref()
                .is_none_or(|so_far| so_far.order < last.order)
        {
            newest = Some(last);
        }
    }
    Ok(newest)
}

/// What a message is, in short, or one bubble of it.
pub(super) fn content(
    db: &Connection,
    message: i64,
    part: Option<i64>,
    is_unsent: bool,
    text: Option<String>,
) -> rusqlite::Result<PreviewContent> {
    if is_unsent {
        return Ok(PreviewContent::Unsent);
    }
    let text = text.map(|text| one_line(&text));
    if let Some(text) = text.filter(|text| !text.is_empty()) {
        // Not cut in the query, where leading spaces would count too.
        let start = text.chars().take(PREVIEW_LENGTH).collect();
        return Ok(PreviewContent::Text(start));
    }
    // An app's own files say less than that it was an app.
    let is_app: bool = db
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM message_part WHERE message_id = ?1 AND kind = 'app'
                                AND (?2 IS NULL OR part_index = ?2))",
        )?
        .query_row(params![message, part], |r| r.get(0))?;
    if is_app {
        return Ok(PreviewContent::App);
    }
    // One that no bubble names may be this one's, if this one has none.
    let first = files::of_message(db, None, message)?
        .into_iter()
        .filter(|(at, _)| part.is_none() || at.is_none() || *at == part)
        .min_by_key(|(at, file)| (file.is_hidden, at.is_none()))
        .map(|(_, file)| file);
    let had_file = || {
        db.prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM message_part WHERE message_id = ?1
                                AND kind = 'attachment' AND (?2 IS NULL OR part_index = ?2))",
        )?
        .query_row(params![message, part], |r| r.get(0))
    };
    Ok(match first {
        None if had_file()? => PreviewContent::File(None),
        None => PreviewContent::Unknown,
        Some(file) => match file.kind {
            FileKind::Photo => PreviewContent::Photo,
            FileKind::Video => PreviewContent::Video,
            FileKind::VoiceNote => PreviewContent::VoiceNote,
            FileKind::Audio => PreviewContent::Audio,
            FileKind::Sticker => PreviewContent::Sticker,
            FileKind::Other => PreviewContent::File(file.name),
        },
    })
}

#[cfg(test)]
mod tests;
