//! Search in all messages.

mod query;

use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    ops::Range,
    path::Path,
};

use imessage_database::rusqlite::{self, Connection, params};

use super::{
    Conversation, File, FileKind, Kind, Link, Person, Place, PreviewContent, Reader, Sender,
    conversations::{self, Chats, People},
    files, messages,
};
use crate::archive::ArchiveError;
use query::{Index, Query};

/// What to look for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Search {
    /// What was typed. A message has to have all the words, in any order; the
    /// last one can be unfinished. Words in quotes have to be side by side.
    /// If empty, everything the filters let through is found.
    pub text: String,
    pub filters: Filters,
    pub tab: Tab,
    pub sort: Sort,
    /// Without this, junk is only counted, unless it's the conversation in the
    /// filters.
    pub with_junk: bool,
    /// How many conversations to show results from.
    pub conversations: usize,
    /// How many results to show from each. For all of one conversation, set it in
    /// the filters and raise this.
    pub each: usize,
}

/// A message has to pass all of these.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filters {
    pub by: Option<By>,
    pub place: Option<Place>,
    /// From this time on, in Unix milliseconds.
    pub from_ms: Option<i64>,
    /// Up to this time, not including it.
    pub until_ms: Option<i64>,
    pub has: Option<Has>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum By {
    Me,
    /// By [`Person::id`].
    Person(i64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Has {
    /// Or a video.
    Photo,
    Link,
    /// Anything else, such as a document or a voice note.
    File,
}

/// Each message is in one tab: `Photos` if it has a photo or video, or else
/// `Links` if it has a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    All,
    Messages,
    Photos,
    Links,
    People,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sort {
    /// Matches in the text before those in file names and link titles, and words
    /// side by side before those apart. Without words to match, newest first.
    BestMatch,
    Newest,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Results {
    /// The same whichever tab is open.
    pub counts: Counts,
    /// How many messages were found in junk and left out.
    pub left_out_junk: u64,
    /// How many conversations have results in this tab.
    pub conversation_count: u64,
    /// The one with the first result comes first.
    pub groups: Vec<Group>,
    /// People with a matching name or address, by name. The filters don't count.
    pub people: Vec<Person>,
    /// Groups that were given a matching name.
    pub named_groups: Vec<Conversation>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub messages: u64,
    pub photos: u64,
    pub links: u64,
    /// With the groups that have a matching name.
    pub people: u64,
}

impl Counts {
    pub fn all(&self) -> u64 {
        self.messages + self.photos + self.links + self.people
    }
}

/// The results in one conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    /// `None` for messages Apple has linked to no chat.
    pub conversation: Option<Conversation>,
    /// In this tab, with those not in `hits`.
    pub hit_count: u64,
    pub hits: Vec<Hit>,
}

/// A message that was found. To see it among others, start a page
/// [`Around`](super::Start::Around) it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub message_id: i64,
    pub sender: Sender,
    pub sent_at_ms: i64,
    /// What the message is, in short.
    pub content: PreviewContent,
    /// The text around the match, on one line, or the start of it if the match is
    /// elsewhere. Empty if there is no text.
    pub text: Vec<Piece>,
    /// The file with a matching name, or else the first one.
    pub file: Option<FoundFile>,
    /// The link with a matching title, or else the first one.
    pub link: Option<FoundLink>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundFile {
    pub file: File,
    pub name: Vec<Piece>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundLink {
    pub link: Link,
    pub title: Vec<Piece>,
}

/// Some text, all of it a match or none of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    pub text: String,
    pub is_match: bool,
}

impl Search {
    /// Look for this everywhere, best match first.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            filters: Filters::default(),
            tab: Tab::All,
            sort: Sort::BestMatch,
            with_junk: false,
            conversations: 20,
            each: 3,
        }
    }
}

/// `a` is a file whose name Messages never shows: a link preview's data, a
/// sticker or a custom emoji. They are mostly random codes, which would match
/// short words.
macro_rules! unnamed {
    () => {
        "a.is_hidden OR a.is_sticker
         OR coalesce(a.transfer_name LIKE '%.pluginPayloadAttachment', 0)"
    };
}

/// `m` has an attachment that Messages shows, and that is like this.
macro_rules! has_file {
    ($like:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM message_attachment ma JOIN attachment a USING (attachment_id)
                     WHERE ma.message_id = m.message_id AND a.media_kind ",
            $like,
            " AND NOT (",
            unnamed!(),
            "))"
        )
    };
}

const HAS_PHOTO: &str = has_file!("IN ('image', 'video')");
const HAS_FILE: &str = has_file!("NOT IN ('image', 'video')");
const HAS_LINK: &str = "EXISTS (SELECT 1 FROM message_link l WHERE l.message_id = m.message_id)";

/// Around a match in what SQLite gives us.
const MARKS: [char; 2] = ['\u{1}', '\u{2}'];
/// How long the text around a match is, in words.
const SNIPPET_LENGTH: u8 = 24;

/// A message that was found, before we know if it will be shown.
struct Found {
    id: i64,
    sent_at_ms: i64,
    conversation: Option<i64>,
    tab: Tab,
    /// Lower is better.
    score: f64,
    is_apart: bool,
    is_outside_text: bool,
}

impl Reader {
    pub fn search(&self, search: &Search) -> Result<Results, ArchiveError> {
        let query = match Query::parse(&search.text)? {
            // There is nothing in it to look for.
            None if !search.text.trim().is_empty() => return Ok(Results::default()),
            query => query,
        };
        if query.is_none() && search.filters == Filters::default() {
            return Ok(Results::default());
        }
        self.at_one_moment(|db| run(db, &self.folder, search, query.as_ref()))
    }
}

fn run(
    db: &Connection,
    folder: &Path,
    search: &Search,
    query: Option<&Query>,
) -> rusqlite::Result<Results> {
    let people = People::load(db)?;
    let chats = conversations::chats(db, None)?;
    let is_junk =
        |id: i64| !search.with_junk && chats.get(&id).and_then(Chats::kind) == Some(Kind::Junk);
    let mut results = Results::default();
    if let Some(query) = query {
        (results.people, results.named_groups) = who(db, &people, query, is_junk)?;
        results.counts.people = (results.people.len() + results.named_groups.len()) as u64;
    }

    let mut found = find(db, &search.filters, query)?;
    if search.filters.place.is_none() {
        let before = found.len();
        found.retain(|hit| !hit.conversation.is_some_and(is_junk));
        results.left_out_junk = (before - found.len()) as u64;
    }
    for hit in &found {
        *match hit.tab {
            Tab::Photos => &mut results.counts.photos,
            Tab::Links => &mut results.counts.links,
            _ => &mut results.counts.messages,
        } += 1;
    }
    found.retain(|hit| search.tab == Tab::All || hit.tab == search.tab);
    let newest = |hit: &Found| Reverse((hit.sent_at_ms, hit.id));
    match search.sort {
        Sort::Newest => found.sort_by_key(newest),
        Sort::BestMatch => found.sort_by(|a, b| {
            (a.is_outside_text, a.is_apart)
                .cmp(&(b.is_outside_text, b.is_apart))
                .then(a.score.total_cmp(&b.score))
                .then(newest(a).cmp(&newest(b)))
        }),
    }

    let mut groups: Vec<(Option<i64>, u64, Vec<i64>)> = Vec::new();
    let mut places: HashMap<Option<i64>, usize> = HashMap::new();
    for hit in &found {
        let at = *places.entry(hit.conversation).or_insert_with(|| {
            groups.push((hit.conversation, 0, vec![]));
            groups.len() - 1
        });
        let (_, count, ids) = &mut groups[at];
        *count += 1;
        if at < search.conversations && ids.len() < search.each {
            ids.push(hit.id);
        }
    }
    results.conversation_count = groups.len() as u64;
    groups.truncate(search.conversations);

    let shown: Vec<i64> = groups.iter().filter_map(|(id, ..)| *id).collect();
    let mut shown: HashMap<i64, Conversation> = conversations::load(db, &people, Some(&shown))?
        .into_iter()
        .map(|c| (c.id, c))
        .collect();
    let ids: Vec<i64> = groups.iter().flat_map(|(.., ids)| ids).copied().collect();
    let matches = match query {
        Some(query) => matches(db, query, &ids)?,
        None => HashMap::new(),
    };
    for (id, hit_count, ids) in groups {
        results.groups.push(Group {
            conversation: id.and_then(|id| shown.remove(&id)),
            hit_count,
            hits: ids
                .into_iter()
                .map(|id| load(db, folder, &people, id, matches.get(&id)))
                .collect::<Result<_, _>>()?,
        });
    }
    Ok(results)
}

/// Every message that matches, in no order.
fn find(db: &Connection, filters: &Filters, query: Option<&Query>) -> rusqlite::Result<Vec<Found>> {
    let place = match filters.place {
        Some(Place::Conversation(id)) => match conversations::survivor(db, id)? {
            None => return Ok(vec![]),
            id => id,
        },
        _ => None,
    };
    let (is_from_me, person) = match filters.by {
        Some(By::Me) => (Some(true), None),
        Some(By::Person(id)) => (Some(false), Some(id)),
        None => (None, None),
    };
    let has = match filters.has {
        Some(Has::Photo) => HAS_PHOTO,
        Some(Has::Link) => HAS_LINK,
        Some(Has::File) => HAS_FILE,
        None => "1",
    };
    let (from, matches, score) = match query {
        // The other way around, SQLite would search once for each message.
        Some(_) => (
            "message_fts CROSS JOIN message m ON m.message_id = message_fts.rowid",
            "message_fts MATCH ?1",
            "bm25(message_fts)",
        ),
        None => ("message m", "?1 IS NULL", "0.0"),
    };
    let mut found = db
        .prepare(&format!(
            "SELECT m.message_id, m.sent_at_ms, c.conversation_id, {HAS_PHOTO}, {HAS_LINK}, {score}
             FROM {from} LEFT JOIN chat c ON c.chat_id = m.chat_id
             WHERE {matches} AND m.kind = 'message' AND NOT m.is_unsent
               AND (?2 IS NULL OR m.is_from_me = ?2)
               AND (?3 IS NULL OR m.handle_id IN (
                       SELECT h.handle_id FROM handle h JOIN participant p ON p.participant_id = ?3
                       WHERE h.participant_id = coalesce(p.merged_into, p.participant_id)))
               AND (NOT ?4 OR c.conversation_id IS ?5)
               AND (?6 IS NULL OR m.sent_at_ms >= ?6) AND (?7 IS NULL OR m.sent_at_ms < ?7)
               AND {has}"
        ))?
        .query_map(
            params![
                query.map(Query::all),
                is_from_me,
                person,
                filters.place.is_some(),
                place,
                filters.from_ms,
                filters.until_ms
            ],
            |r| {
                Ok(Found {
                    id: r.get(0)?,
                    sent_at_ms: r.get(1)?,
                    conversation: r.get(2)?,
                    tab: match (r.get(3)?, r.get(4)?) {
                        (true, _) => Tab::Photos,
                        (_, true) => Tab::Links,
                        _ => Tab::Messages,
                    },
                    score: r.get(5)?,
                    is_apart: false,
                    is_outside_text: false,
                })
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;
    if let Some(query) = query {
        let in_text = ids(db, &query.in_text())?;
        let together = match query.together() {
            Some(together) => Some(ids(db, &together)?),
            None => None,
        };
        let mistaken = mistaken(db, query, &in_text)?;
        found.retain(|hit| !mistaken.contains(&hit.id));
        for hit in &mut found {
            hit.is_outside_text = !in_text.contains(&hit.id);
            hit.is_apart = together.as_ref().is_some_and(|ids| !ids.contains(&hit.id));
        }
    }
    Ok(found)
}

fn ids(db: &Connection, expression: &str) -> rusqlite::Result<HashSet<i64>> {
    db.prepare_cached("SELECT rowid FROM message_fts WHERE message_fts MATCH ?1")?
        .query_map([expression], |r| r.get(0))?
        .collect()
}

/// Messages that only match because of a file name that nobody gets to see.
fn mistaken(
    db: &Connection,
    query: &Query,
    in_text: &HashSet<i64>,
) -> rusqlite::Result<HashSet<i64>> {
    const UNNAMED: &str = unnamed!();
    // The + makes SQLite go through the matches once, not once for each message.
    let mut statement = db.prepare(&format!(
        "SELECT rowid, body, subject FROM message_fts
         WHERE message_fts MATCH ?1 AND +rowid IN (
             SELECT ma.message_id FROM message_attachment ma JOIN attachment a USING (attachment_id)
             WHERE {UNNAMED})"
    ))?;
    let mut others = db.prepare(&format!(
        "SELECT a.transfer_name FROM message_attachment ma JOIN attachment a USING (attachment_id)
         WHERE ma.message_id = ?1 AND a.transfer_name IS NOT NULL AND NOT ({UNNAMED})
         UNION ALL
         SELECT title FROM message_link WHERE message_id = ?1 AND title IS NOT NULL"
    ))?;
    // Search those again, in only what is shown.
    let shown = Index::new()?;
    let mut unsure = HashSet::new();
    let mut rows = statement.query([query.all()])?;
    while let Some(row) = rows.next()? {
        let id = row.get(0)?;
        if in_text.contains(&id) {
            continue;
        }
        let texts: [Option<String>; 2] = [row.get(1)?, row.get(2)?];
        let mut texts: Vec<String> = texts.into_iter().flatten().collect();
        for other in others.query_map([id], |r| r.get(0))? {
            texts.push(other?);
        }
        // Something nobody types, so that no phrase goes from one to the next.
        shown.add(id, &texts.join(" \u{E000} "))?;
        unsure.insert(id);
    }
    let matching = shown.search(query)?;
    unsure.retain(|id| !matching.contains(id));
    Ok(unsure)
}

/// Where the matches are in a message.
struct Matches {
    /// The text around it, or else the subject.
    text: Marked,
    /// All file names and link titles.
    extras: Marked,
}

fn matches(db: &Connection, query: &Query, ids: &[i64]) -> rusqlite::Result<HashMap<i64, Matches>> {
    db.prepare(&format!(
        "SELECT rowid, snippet(message_fts, 0, char(1), char(2), '…', {SNIPPET_LENGTH}),
                snippet(message_fts, 1, char(1), char(2), '…', {SNIPPET_LENGTH}),
                highlight(message_fts, 2, char(1), char(2))
         FROM message_fts
         WHERE message_fts MATCH ?1 AND +rowid IN (SELECT value FROM json_each(?2))"
    ))?
    .query_map([query.all(), &conversations::json(ids)], |r| {
        let column = |at| {
            let text: Option<String> = r.get(at)?;
            Ok::<_, rusqlite::Error>(Marked::read(&text.unwrap_or_default()))
        };
        let (body, subject) = (column(1)?, column(2)?);
        let is_in_subject = body.marks.is_empty() && !subject.marks.is_empty();
        let text = if is_in_subject || body.text.trim().is_empty() {
            subject
        } else {
            body
        };
        let extras = column(3)?;
        Ok((r.get(0)?, Matches { text, extras }))
    })?
    .collect()
}

fn load(
    db: &Connection,
    folder: &Path,
    people: &People,
    id: i64,
    matches: Option<&Matches>,
) -> rusqlite::Result<Hit> {
    let (sender, sent_at_ms, text) = db
        .prepare_cached(
            "SELECT is_from_me, handle_id, sent_at_ms, coalesce(text, subject)
             FROM message WHERE message_id = ?1",
        )?
        .query_row([id], |r| {
            Ok((people.sender(r.get(0)?, r.get(1)?), r.get(2)?, r.get(3)?))
        })?;
    let content = conversations::content(db, id, None, false, text)?;
    let text = match (matches, &content) {
        (Some(matches), _) => matches.text.pieces(),
        (None, PreviewContent::Text(text)) => Marked::plain(text).pieces(),
        (None, _) => vec![],
    };
    // One without a match, if it isn't there.
    let within = |name: &Option<String>| {
        let name = name.as_deref().unwrap_or_default();
        match matches {
            Some(matches) => matches.extras.part(name).pieces(),
            None => Marked::plain(name).pieces(),
        }
    };
    let is_match = |pieces: &[Piece]| pieces.iter().any(|piece| piece.is_match);
    let file = files::of_message(db, Some(folder), id)?
        .into_iter()
        .map(|(_, file)| file)
        .filter(|file| !file.is_hidden && file.kind != FileKind::Sticker)
        .filter(|file| !is_preview_data(file))
        .map(|file| FoundFile {
            name: within(&file.name),
            file,
        })
        .min_by_key(|found| {
            let is_visual = matches!(found.file.kind, FileKind::Photo | FileKind::Video);
            (!is_match(&found.name), !is_visual)
        });
    let link = messages::links(db, id)?
        .into_iter()
        .map(|link| FoundLink {
            title: within(&link.title),
            link,
        })
        .min_by_key(|found| !is_match(&found.title));
    Ok(Hit {
        message_id: id,
        sender,
        sent_at_ms,
        content,
        text,
        file,
        link,
    })
}

fn is_preview_data(file: &File) -> bool {
    let name = file.name.as_deref().unwrap_or_default();
    name.to_ascii_lowercase()
        .ends_with(".pluginpayloadattachment")
}

/// The people and named groups that match, except those only in junk.
fn who(
    db: &Connection,
    people: &People,
    query: &Query,
    is_junk: impl Fn(i64) -> bool,
) -> rusqlite::Result<(Vec<Person>, Vec<Conversation>)> {
    let mut listed: HashSet<i64> = HashSet::new();
    let mut statement = db.prepare(
        "SELECT DISTINCT h.participant_id, c.conversation_id
         FROM chat_participant p JOIN handle h USING (handle_id) JOIN chat c USING (chat_id)
         WHERE c.conversation_id IS NOT NULL",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        if !is_junk(row.get(1)?) {
            listed.insert(row.get(0)?);
        }
    }
    let known: Vec<&Person> = people.all().filter(|p| listed.contains(&p.id)).collect();
    let named: Vec<(i64, String)> = db
        .prepare(
            "SELECT conversation_id, display_name FROM conversation
             WHERE merged_into IS NULL AND is_group AND display_name IS NOT NULL
               AND message_count > 0",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;

    // Names match by the same rules as messages if SQLite does it.
    let names = Index::new()?;
    for person in &known {
        let name = person.name.as_ref().map_or("", |name| &name.full);
        names.add(person.id, &format!("{name} {}", person.addresses.join(" ")))?;
    }
    let mut matching = names.search(query)?;
    if let Some(digits) = query.phone_digits() {
        let has_digits = |address: &String| {
            let digits_only: String = address.chars().filter(char::is_ascii_digit).collect();
            !address.contains('@') && digits_only.contains(digits)
        };
        let has_number = |person: &&&Person| person.addresses.iter().any(has_digits);
        matching.extend(known.iter().filter(has_number).map(|person| person.id));
    }
    let mut found: Vec<Person> = known
        .into_iter()
        .filter(|person| matching.contains(&person.id))
        .cloned()
        .collect();
    found.sort_by_cached_key(|person| (person.label().to_lowercase(), person.id));

    let names = Index::new()?;
    for (id, name) in named.iter().filter(|(id, _)| !is_junk(*id)) {
        names.add(*id, name)?;
    }
    let groups: Vec<i64> = names.search(query)?.into_iter().collect();
    Ok((found, conversations::load(db, people, Some(&groups))?))
}

/// Text with the matches in it.
struct Marked {
    text: String,
    /// In bytes, in order.
    marks: Vec<Range<usize>>,
}

impl Marked {
    fn plain(text: &str) -> Self {
        Self {
            text: text.into(),
            marks: vec![],
        }
    }

    /// Take the [`MARKS`] out of what SQLite gave us.
    fn read(marked: &str) -> Self {
        let mut read = Self::plain("");
        let mut start = None;
        for char in marked.chars() {
            match char {
                _ if char == MARKS[0] => start = Some(read.text.len()),
                _ if char == MARKS[1] => {
                    if let Some(start) = start.take() {
                        read.marks.push(start..read.text.len());
                    }
                }
                _ => read.text.push(char),
            }
        }
        read
    }

    /// The first place that has this text and a match, or else no match at all.
    fn part(&self, text: &str) -> Self {
        let mut part = Self::plain(text);
        if text.is_empty() {
            return part;
        }
        for (at, _) in self.text.match_indices(text) {
            let end = at + text.len();
            let inside = |mark: &&Range<usize>| at <= mark.start && mark.end <= end;
            let marks = self.marks.iter().filter(inside);
            part.marks = marks.map(|m| m.start - at..m.end - at).collect();
            if !part.marks.is_empty() {
                break;
            }
        }
        part
    }

    /// Cut it up, and put it on one line.
    fn pieces(&self) -> Vec<Piece> {
        fn add(pieces: &mut Vec<Piece>, char: char, is_match: bool) {
            match pieces.last_mut() {
                Some(last) if last.is_match == is_match => last.text.push(char),
                _ => pieces.push(Piece {
                    text: char.into(),
                    is_match,
                }),
            }
        }
        let mut pieces = Vec::new();
        let mut marks = self.marks.iter().peekable();
        let mut space = None;
        for (at, char) in self.text.char_indices() {
            while marks.next_if(|mark| mark.end <= at).is_some() {}
            let is_match = marks.peek().is_some_and(|mark| mark.contains(&at));
            if char.is_whitespace() {
                space = Some(is_match);
                continue;
            }
            if let Some(is_match) = space.take()
                && !pieces.is_empty()
            {
                add(&mut pieces, ' ', is_match);
            }
            add(&mut pieces, char, is_match);
        }
        pieces
    }
}

#[cfg(test)]
mod tests;
