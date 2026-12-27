//! Read API: what the app and `hermes query` show from the archive (#2).
//!
//! Everything is listed by conversation, never by one of Apple's chats, since a
//! conversation can combine several.

mod conversations;

use std::path::{Path, PathBuf};

use imessage_database::rusqlite::{self, Connection, Transaction};

use crate::archive::{self, ArchiveError};

pub use conversations::{Conversation, Kind, Preview, PreviewContent, Section, Sender};

/// An archive opened to show what is in it. Several can be open at once, also
/// while another Hermes writes: each call sees the last finished save.
#[derive(Debug)]
pub struct Reader {
    db: Connection,
    folder: PathBuf,
}

/// Someone in a conversation. "Me" is not one of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Person {
    /// Ours. Stays the same from one run to the next.
    pub id: i64,
    /// Every phone number and email we know they use, oldest first.
    pub addresses: Vec<String>,
}

impl Person {
    /// What to call them. Names come with #32.
    pub fn label(&self) -> &str {
        self.addresses.first().map_or("Unknown", String::as_str)
    }
}

impl Reader {
    /// Open the archive in `folder`. Never creates or upgrades one.
    pub fn open(folder: &Path) -> Result<Self, ArchiveError> {
        let (db, folder) = archive::open_shared(folder)?;
        Ok(Self { db, folder })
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
