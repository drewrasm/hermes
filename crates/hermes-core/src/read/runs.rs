//! How the text of a bubble looks.

use std::{collections::BTreeSet, path::Path};

use imessage_database::rusqlite::{self, Connection};

use super::{File, Message, PartKind, Person, conversations::People, files};

/// A piece of a bubble's text.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "app",
    derive(serde::Serialize, ts_rs::TS),
    serde(tag = "type", content = "value", rename_all = "camelCase")
)]
pub enum Run {
    Text(Words),
    /// A Genmoji or other image that sits in the text like an emoji. `None` if we
    /// have no record of it.
    Emoji(Option<File>),
}

/// Text that looks the same from start to end.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(
    feature = "app",
    derive(serde::Serialize, ts_rs::TS),
    serde(rename_all = "camelCase")
)]
pub struct Words {
    pub text: String,
    pub is_bold: bool,
    pub is_italic: bool,
    pub is_underlined: bool,
    pub is_struck: bool,
    /// `big`, `small`, `shake`, `nod`, `explode`, `ripple`, `bloom` or `jitter`.
    /// Anything else is Apple's own number for one we don't know.
    pub animation: Option<String>,
    /// Where it leads. Often a web address, but it can be any kind, such as `tel:`.
    /// Other people chose it, so check before opening it.
    pub link: Option<String>,
    pub mention: Option<Mention>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "app",
    derive(serde::Serialize, ts_rs::TS),
    serde(rename_all = "camelCase")
)]
pub struct Mention {
    /// Their phone number or email.
    pub address: String,
    /// `None` if no one in the archive has that address, such as when it's mine.
    pub person: Option<Person>,
}

struct Span {
    start: usize,
    end: usize,
    kind: String,
    value: Option<String>,
    attachment: Option<i64>,
}

/// Fill in the runs of a message's bubbles. Returns the ids of the files in them.
pub(super) fn add(
    db: &Connection,
    folder: &Path,
    people: &People,
    message: &mut Message,
) -> rusqlite::Result<Vec<i64>> {
    let mut emoji = Vec::new();
    for part in &mut message.parts {
        let spans = db
            .prepare_cached(
                "SELECT start_at, end_at, kind, value, attachment_id FROM message_span
                 WHERE message_id = ?1 AND part_index = ?2 ORDER BY seq",
            )?
            .query_map([message.id, part.index], |r| {
                Ok(Span {
                    start: r.get::<_, i64>(0)? as usize,
                    end: r.get::<_, i64>(1)? as usize,
                    kind: r.get(2)?,
                    value: r.get(3)?,
                    attachment: r.get(4)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        if spans.is_empty() || part.kind == PartKind::Unsent {
            continue;
        }
        let text: Vec<char> = part.text.iter().flat_map(|text| text.chars()).collect();
        // Every place where the look can change.
        let edges: BTreeSet<usize> = spans
            .iter()
            .flat_map(|span| [span.start, span.end])
            .chain([0, text.len()])
            .map(|edge| edge.min(text.len()))
            .collect();
        let edges: Vec<usize> = edges.into_iter().collect();
        for (index, start) in edges.iter().enumerate() {
            for span in spans.iter().filter(|s| s.kind == "emoji") {
                if span.start.min(text.len()) != *start {
                    continue;
                }
                let file = match span.attachment {
                    Some(id) => files::by_id(db, Some(folder), id)?,
                    None => None,
                };
                emoji.extend(file.as_ref().map(|file| file.id));
                part.runs.push(Run::Emoji(file));
            }
            if let Some(end) = edges.get(index + 1) {
                let here = spans.iter().filter(|s| s.start <= *start && s.end >= *end);
                part.runs.push(Run::Text(words(
                    text[*start..*end].iter().collect(),
                    here,
                    people,
                )));
            }
        }
    }
    Ok(emoji)
}

fn words<'a>(text: String, spans: impl Iterator<Item = &'a Span>, people: &People) -> Words {
    let mut words = Words {
        text,
        ..Words::default()
    };
    for span in spans {
        let value = span.value.clone();
        match span.kind.as_str() {
            "bold" => words.is_bold = true,
            "italic" => words.is_italic = true,
            "underline" => words.is_underlined = true,
            "strikethrough" => words.is_struck = true,
            "animation" => words.animation = value,
            "link" => words.link = value,
            "mention" => {
                words.mention = value.map(|address| Mention {
                    person: people.by_address(&address).cloned(),
                    address,
                });
            }
            _ => {}
        }
    }
    words
}
