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

/// Why Hermes could not read the source database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccessError {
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

impl std::fmt::Display for AccessError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing => write!(f, "not found"),
            Self::Denied => write!(f, "denied"),
            Self::Unusable(why) => write!(f, "unusable\n{why}"),
        }
    }
}

impl std::error::Error for AccessError {}

/// Open the source read-only and confirm it is a Messages database.
///
/// Hands back the open connection so callers don't have to open (and probe)
/// a live, constantly-written database twice.
pub fn connect(path: &Path) -> Result<Connection, AccessError> {
    match open(path) {
        Ok(db) => Ok(db),
        Err(TableError::CannotConnect(why)) => Err(match why {
            TableConnectError::DoesNotExist(..) => AccessError::Missing,
            TableConnectError::Permissions(_) => AccessError::Denied,
            TableConnectError::Inaccessible(_, ref io)
                if io.kind() == std::io::ErrorKind::PermissionDenied =>
            {
                AccessError::Denied
            }
            other => AccessError::Unusable(other.to_string()),
        }),
        Err(other) => Err(AccessError::Unusable(other.to_string())),
    }
}

fn open(path: &Path) -> Result<Connection, TableError> {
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
///
/// `db` is the connection from [`connect`] for `path`. Attachment paths in
/// `chat.db` start with `~/Library/Messages/...`, so by default they are looked
/// up in the current user's Messages folder, even if `path` is a snapshot.
/// Pass `attachment_root` when the files live elsewhere (another Mac, an
/// external drive).
pub fn report(
    db: &Connection,
    path: &Path,
    attachment_root: Option<&str>,
) -> Result<Report, TableError> {
    let platform = Platform::determine(path)?;
    Ok(Report {
        db_size_bytes: get_db_size(path)?,
        handles: Handle::run_diagnostic(db)?,
        messages: Message::run_diagnostic(db)?,
        attachments: Attachment::run_diagnostic(db, path, &platform, attachment_root)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn missing_path_is_missing() {
        let dir = TempDir::new().unwrap();
        assert_eq!(
            connect(&dir.path().join("chat.db")).unwrap_err(),
            AccessError::Missing
        );
    }

    #[test]
    fn directory_is_unusable() {
        let dir = TempDir::new().unwrap();
        assert!(matches!(
            connect(dir.path()).unwrap_err(),
            AccessError::Unusable(_)
        ));
    }

    #[test]
    fn non_sqlite_file_is_unusable() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("chat.db");
        std::fs::write(&file, b"not a database").unwrap();
        assert!(matches!(
            connect(&file).unwrap_err(),
            AccessError::Unusable(_)
        ));
    }

    #[test]
    fn sqlite_without_message_table_is_unusable() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("chat.db");
        Connection::open(&file)
            .unwrap()
            .execute_batch("CREATE TABLE other (id INTEGER);")
            .unwrap();
        assert!(matches!(
            connect(&file).unwrap_err(),
            AccessError::Unusable(_)
        ));
    }

    #[test]
    fn default_path_ends_in_chat_db() {
        if let Some(path) = default_chat_db() {
            assert!(path.ends_with("Library/Messages/chat.db"));
        }
    }
}
