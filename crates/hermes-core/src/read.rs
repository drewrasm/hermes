//! Read API: what the app and `hermes query` show from the archive (#2).
//!
//! Everything is listed by conversation, never by one of Apple's chats, since a
//! conversation can combine several.

mod conversations;
mod files;
mod health;
mod messages;
mod runs;
mod search;

use std::{
    fs,
    path::{Path, PathBuf},
};

use imessage_database::rusqlite::{self, Connection, Transaction, config::DbConfig};

use crate::archive::{self, ArchiveError};

pub use conversations::{Conversation, Kind, Preview, PreviewContent, Section, Sender};
pub use files::{File, FileKind, FileState, StickerSource};
pub use health::{
    Activity, ActivityKind, Check, Dates, Device, FileProblem, Health, Outcome, Save, Space,
    Status, UnsavedFile, UnsavedFiles,
};
pub use messages::{
    Event, Link, Message, MessageKind, Page, Part, PartKind, Place, PlacedSticker, Quote, Reaction,
    ReactionKind, ReplyTo, Revision, Start, end_of_day, start_of_day,
};
pub use runs::{Mention, Run, Words};
pub use search::{
    By, Counts, Filters, FoundFile, FoundLink, Group, Has, Hit, Piece, Results, Search, Sort, Tab,
};

/// An archive opened to show what is in it. Several can be open at once, also
/// while another Hermes writes: each call sees the last finished save.
#[derive(Debug)]
pub struct Reader {
    db: Connection,
    folder: PathBuf,
    /// The folder, held open to notice when its drive goes away. Not `hermes.db`:
    /// closing a second handle on that would drop SQLite's locks.
    handle: fs::File,
}

/// Someone in a conversation. "Me" is not one of them.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "app",
    derive(serde::Serialize, ts_rs::TS),
    serde(rename_all = "camelCase")
)]
pub struct Person {
    /// Ours. Stays the same from one run to the next.
    pub id: i64,
    /// From Contacts, or the last one it had there.
    pub name: Option<Name>,
    /// Every phone number and email we know they use, oldest first.
    pub addresses: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "app",
    derive(serde::Serialize, ts_rs::TS),
    serde(rename_all = "camelCase")
)]
pub struct Name {
    pub full: String,
    /// The first name, for where it's clear who is meant.
    pub short: String,
}

impl Name {
    /// A company only counts for a card without a person's name.
    fn new(
        given: Option<String>,
        family: Option<String>,
        organization: Option<String>,
    ) -> Option<Self> {
        let full = match (&given, &family) {
            (Some(given), Some(family)) => format!("{given} {family}"),
            _ => given.clone().or(family).or(organization)?,
        };
        Some(Self {
            short: given.unwrap_or_else(|| full.clone()),
            full,
        })
    }
}

impl Person {
    /// What to call them.
    pub fn label(&self) -> &str {
        match &self.name {
            Some(name) => &name.full,
            None => self.address(),
        }
    }

    /// What to call them among others in a conversation.
    pub fn short_label(&self) -> &str {
        match &self.name {
            Some(name) => &name.short,
            None => self.address(),
        }
    }

    fn address(&self) -> &str {
        self.addresses.first().map_or("Unknown", String::as_str)
    }
}

impl Drop for Reader {
    /// Closing the last connection tidies the database, which would also use the
    /// mapped file. If the drive is back, SQLite can't tell that it was away.
    fn drop(&mut self) {
        if !self.is_connected() {
            let setting = DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE;
            let _ = self.db.set_db_config(setting, true);
        }
    }
}

impl Reader {
    /// Open the archive in `folder`. Never creates or upgrades one.
    pub fn open(folder: &Path) -> Result<Self, ArchiveError> {
        let (db, folder) = archive::open_shared(folder)?;
        let handle =
            fs::File::open(&folder).map_err(|err| ArchiveError::Io(folder.clone(), err))?;
        Ok(Self { db, folder, handle })
    }

    /// Whether the drive the archive is on is still connected. Once it isn't,
    /// drop this and open the archive again, even if the drive is back: SQLite has
    /// a file mapped into memory, and using it would crash the process.
    pub fn is_connected(&self) -> bool {
        self.handle.metadata().is_ok()
    }

    /// Where the archive really is, with any links followed.
    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// Run some queries that all see the same moment. Keep it short: until it
    /// ends, a writer can't clear removed content from the `-wal` file.
    fn at_one_moment<T>(
        &self,
        queries: impl FnOnce(&Transaction<'_>) -> rusqlite::Result<T>,
    ) -> Result<T, ArchiveError> {
        self.db
            .unchecked_transaction()
            .and_then(|tx| queries(&tx))
            .map_err(|err| archive::busy_or(&self.folder, err))
    }
}
