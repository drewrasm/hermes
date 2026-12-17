//! The source: Apple's `chat.db`, which Hermes only ever reads.
//!
//! Everything here is a thin layer over `imessage-database`. The crate already
//! knows how to find `chat.db`, tell "missing" from "not a database" from
//! "Full Disk Access not granted", and count what's inside. We only translate
//! its results into types the onboarding screens can switch on.

use std::path::{Path, PathBuf};

use imessage_database::{
    error::table::{TableConnectError, TableError},
    rusqlite::Connection,
    tables::{
        attachment::Attachment,
        capabilities::Capabilities,
        diagnostic::{AttachmentDiagnostic, HandleDiagnostic, MessageDiagnostic},
        handle::Handle,
        messages::Message,
        table::{get_connection, get_db_size},
    },
    util::{dirs::default_db_path, platform::Platform},
};

pub use imessage_database::util::size::format_file_size;

/// Where Messages keeps `chat.db` for the current user
/// (`~/Library/Messages/chat.db`), or `None` if there is no home directory.
pub fn default_chat_db() -> Option<PathBuf> {
    default_db_path()
}

/// Whether Hermes can read the source database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Access {
    /// Opened, and it is a Messages database.
    Readable,
    /// Nothing at that path.
    Missing,
    /// The OS refused. On macOS this almost always means Full Disk Access
    /// has not been granted to the app (or terminal) running Hermes.
    Denied,
    /// Something is there but it isn't usable (a directory, not a SQLite
    /// file, no `message` table, ...). Holds the library's own explanation,
    /// which may include hints about the path.
    Unusable(String),
}

/// Open `path` the way the rest of Hermes will and report what happened.
pub fn check_access(path: &Path) -> Access {
    match open(path) {
        Ok(_) => Access::Readable,
        Err(TableError::CannotConnect(why)) => match why {
            TableConnectError::DoesNotExist(..) => Access::Missing,
            TableConnectError::Permissions(_) => Access::Denied,
            TableConnectError::Inaccessible(_, ref io)
                if io.kind() == std::io::ErrorKind::PermissionDenied =>
            {
                Access::Denied
            }
            other => Access::Unusable(other.to_string()),
        },
        Err(other) => Access::Unusable(other.to_string()),
    }
}

/// Open the source read-only and confirm it is a Messages database.
pub fn open(path: &Path) -> Result<Connection, TableError> {
    let db = get_connection(path)?;
    // Fails with `NotMessagesDatabase` if the `message` table is missing.
    Capabilities::determine(&db)?;
    Ok(db)
}

/// What is in the source database, as counted by `imessage-database`.
#[derive(Debug)]
pub struct Report {
    pub db_size_bytes: u64,
    pub handles: HandleDiagnostic,
    pub messages: MessageDiagnostic,
    pub attachments: AttachmentDiagnostic,
}

/// Count messages, handles and attachments (including how many attachment
/// files are missing from disk) without changing anything.
pub fn report(path: &Path) -> Result<Report, TableError> {
    let db = open(path)?;
    let platform = Platform::determine(path)?;
    Ok(Report {
        db_size_bytes: get_db_size(path)?,
        handles: Handle::run_diagnostic(&db)?,
        messages: Message::run_diagnostic(&db)?,
        attachments: Attachment::run_diagnostic(&db, path, &platform, None)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hermes-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn missing_path_is_missing() {
        let dir = temp("missing");
        assert_eq!(check_access(&dir.join("chat.db")), Access::Missing);
    }

    #[test]
    fn directory_is_unusable() {
        let dir = temp("dir");
        assert!(matches!(check_access(&dir), Access::Unusable(_)));
    }

    #[test]
    fn non_sqlite_file_is_unusable() {
        let dir = temp("junk");
        let file = dir.join("chat.db");
        fs::write(&file, b"not a database").unwrap();
        assert!(matches!(check_access(&file), Access::Unusable(_)));
    }

    #[test]
    fn sqlite_without_message_table_is_unusable() {
        let dir = temp("empty-sqlite");
        let file = dir.join("chat.db");
        Connection::open(&file)
            .unwrap()
            .execute_batch("CREATE TABLE other (id INTEGER);")
            .unwrap();
        assert!(matches!(check_access(&file), Access::Unusable(_)));
    }

    #[test]
    fn default_path_ends_in_chat_db() {
        if let Some(path) = default_chat_db() {
            assert!(path.ends_with("Library/Messages/chat.db"));
        }
    }
}
