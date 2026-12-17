//! The source: Apple's `chat.db`, which Hermes only ever reads.

use std::{
    fs::File,
    io::ErrorKind,
    path::{Path, PathBuf},
};

/// Where Messages keeps `chat.db` for the current user
/// (`~/Library/Messages/chat.db`), or `None` if there is no home directory.
pub fn default_chat_db() -> Option<PathBuf> {
    imessage_database::util::dirs::default_db_path()
}

/// Whether Hermes can read the source database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Access {
    /// The file opened for reading.
    Readable,
    /// No file at that path.
    Missing,
    /// The OS refused. On macOS this almost always means Full Disk Access
    /// has not been granted to the app (or terminal) running Hermes.
    Denied,
    /// Any other I/O failure, with the OS message.
    Other(String),
}

/// Try to open `path` for reading, without touching its contents.
pub fn check_access(path: &Path) -> Access {
    match File::open(path) {
        Ok(_) => Access::Readable,
        Err(e) => match e.kind() {
            ErrorKind::NotFound => Access::Missing,
            ErrorKind::PermissionDenied => Access::Denied,
            _ => Access::Other(e.to_string()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_is_missing() {
        let path = std::env::temp_dir().join("hermes-test-does-not-exist.db");
        assert_eq!(check_access(&path), Access::Missing);
    }

    #[test]
    fn existing_file_is_readable() {
        let path = std::env::temp_dir().join(format!("hermes-test-{}.db", std::process::id()));
        std::fs::write(&path, b"").unwrap();
        assert_eq!(check_access(&path), Access::Readable);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn default_path_ends_in_chat_db() {
        if let Some(path) = default_chat_db() {
            assert!(path.ends_with("Library/Messages/chat.db"));
        }
    }
}
