//! What someone typed, as SQLite's full-text search wants it.

use std::collections::HashSet;

use imessage_database::rusqlite::{self, Connection};

/// Fewer could as well be a year.
const FEWEST_PHONE_DIGITS: usize = 5;

/// Words to look for. There is at least one.
pub(super) struct Query {
    terms: Vec<Term>,
    all: String,
    /// The digits, if it looks like a phone number.
    phone: Option<String>,
}

struct Term {
    text: String,
    /// It may be the start of a longer word.
    is_start: bool,
}

impl Query {
    /// `None` if nothing in it can be looked for. What is typed without a space,
    /// such as "wi-fi" or "don't", has to be side by side in a message too.
    pub(super) fn parse(typed: &str) -> rusqlite::Result<Option<Self>> {
        let index = Index::new()?;
        let mut terms: Vec<Term> = Vec::new();
        // Every second one was in quotes. The last quote may not be closed yet.
        let parts: Vec<&str> = typed.split(['"', '“', '”', '„']).collect();
        for (at, part) in parts.iter().enumerate() {
            let is_quoted = at % 2 == 1;
            let is_last = at + 1 == parts.len();
            let words = if is_quoted {
                vec![*part]
            } else {
                part.split_whitespace().collect()
            };
            let mut found = Vec::new();
            for text in words {
                let words = index.words(text)?;
                // Emoji in a row are one word to SQLite, so only its start can be
                // found. Besides letters and numbers, it only knows symbols.
                let has_emoji = words.iter().any(|w| !w.chars().all(char::is_alphanumeric));
                if !words.is_empty() {
                    found.push(Term {
                        text: text.replace('\0', " "),
                        is_start: has_emoji && !is_quoted,
                    });
                }
            }
            if is_last && let Some(last) = found.last_mut() {
                last.is_start = true;
            }
            terms.append(&mut found);
        }
        if terms.is_empty() {
            return Ok(None);
        }
        let is_phone = typed
            .chars()
            .all(|c| c.is_ascii_digit() || c.is_whitespace() || "+-.()".contains(c));
        let digits: String = typed.chars().filter(char::is_ascii_digit).collect();
        Ok(Some(Self {
            all: join(&terms, " AND "),
            terms,
            phone: Some(digits).filter(|d| is_phone && d.len() >= FEWEST_PHONE_DIGITS),
        }))
    }

    /// All words, anywhere.
    pub(super) fn all(&self) -> &str {
        &self.all
    }

    /// All words in the text and subject, not in file names and link titles.
    pub(super) fn in_text(&self) -> String {
        format!("{{body subject}} : ({})", self.all)
    }

    /// The words side by side. `None` if there is only one.
    pub(super) fn together(&self) -> Option<String> {
        (self.terms.len() > 1).then(|| {
            // Only the end of a phrase can be unfinished.
            let (last, others) = self.terms.split_last().expect("there is a term");
            let others: Vec<String> = others.iter().map(|term| quoted(&term.text)).collect();
            let star = if last.is_start { " *" } else { "" };
            format!("{} + {}{star}", others.join(" + "), quoted(&last.text))
        })
    }

    pub(super) fn phone_digits(&self) -> Option<&str> {
        self.phone.as_deref()
    }
}

fn join(terms: &[Term], between: &str) -> String {
    let terms: Vec<String> = terms
        .iter()
        .map(|term| {
            format!(
                "{}{}",
                quoted(&term.text),
                if term.is_start { " *" } else { "" }
            )
        })
        .collect();
    terms.join(between)
}

/// So that nothing in it means something to SQLite.
fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('"', "\"\""))
}

/// A small copy of the archive's index, kept in memory for one search. It finds
/// words in other texts by the same rules.
pub(super) struct Index(Connection);

impl Index {
    pub(super) fn new() -> rusqlite::Result<Self> {
        let db = Connection::open_in_memory()?;
        // The same words as `message_fts` has.
        db.execute_batch(
            "BEGIN;
             CREATE VIRTUAL TABLE entry USING fts5 (
                 words, tokenize = \"unicode61 remove_diacritics 2 categories 'L* N* Co So'\");
             CREATE VIRTUAL TABLE word USING fts5vocab (entry, instance);",
        )?;
        Ok(Self(db))
    }

    pub(super) fn add(&self, id: i64, text: &str) -> rusqlite::Result<()> {
        self.0
            .prepare_cached("INSERT INTO entry (rowid, words) VALUES (?1, ?2)")?
            .execute((id, text))?;
        Ok(())
    }

    pub(super) fn search(&self, query: &Query) -> rusqlite::Result<HashSet<i64>> {
        self.0
            .prepare("SELECT rowid FROM entry WHERE entry MATCH ?1")?
            .query_map([query.all()], |r| r.get(0))?
            .collect()
    }

    /// The words SQLite sees in a text, in no order. Only for an empty index.
    fn words(&self, text: &str) -> rusqlite::Result<Vec<String>> {
        self.add(1, text)?;
        let words = self
            .0
            .prepare_cached("SELECT term FROM word")?
            .query_map([], |r| r.get(0))?
            .collect();
        self.0.execute("DELETE FROM entry", [])?;
        words
    }
}
