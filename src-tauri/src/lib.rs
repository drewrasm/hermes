use std::{
    fs::File,
    io::{copy, Read},
    path::{Path, PathBuf},
    time::Instant,
};

use crabapple::{backup::models::file::BackupFileEntry, Authentication, Backup};
use imessage_database::{
    error::table::TableError,
    tables::{
        messages::Message,
        table::{get_connection, Table, DEFAULT_PATH_IOS},
    },
};
use tempfile::NamedTempFile;

const SQLITE_MAGIC: &[u8; 16] = b"SQLite format 3\0";

/// SHA1 of `HomeDomain-Library/SMS/sms.db` — the iOS backup file ID for the
/// Messages database.
const SMS_DB_FILE_ID: &str = "3d0d7e5fb2ce288813306e4d4636395e047a3d28";

#[tauri::command]
fn greet(name: &str) -> String {
    format!("Hello, {}! You've been greeted from Rust!", name)
}

#[derive(Debug)]
enum MessageSampleError {
    Table(TableError),
    LimitReached,
}

impl From<TableError> for MessageSampleError {
    fn from(error: TableError) -> Self {
        Self::Table(error)
    }
}

fn expand_tilde(path: &str) -> PathBuf {
    if path == "~" {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home);
        }
    }

    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }

    PathBuf::from(path)
}

fn resolve_input_path(path: &str) -> Result<PathBuf, String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("Enter an iOS backup directory or message database path.".to_string());
    }
    Ok(expand_tilde(trimmed))
}

/// Returns `Ok(())` if the file starts with the SQLite magic header, otherwise
/// an error explaining the most likely cause (an encrypted iOS backup).
fn ensure_unencrypted_sqlite(path: &Path) -> Result<(), String> {
    let mut header = [0u8; 16];
    let mut file = File::open(path)
        .map_err(|error| format!("Unable to open `{}`: {error}", path.display()))?;
    let read = file
        .read(&mut header)
        .map_err(|error| format!("Unable to read `{}`: {error}", path.display()))?;

    if read == header.len() && &header == SQLITE_MAGIC {
        return Ok(());
    }

    Err(format!(
        "`{}` is not a plain SQLite database. The iOS backup is most likely encrypted \
         (a password was set in Finder/iTunes). Provide the backup password and try again.",
        path.display()
    ))
}

/// Decrypt the SMS database out of an encrypted iOS backup into a temp file.
///
/// The returned `NamedTempFile` must stay alive until the SQLite connection is
/// dropped, otherwise the file will be removed on disk.
fn decrypt_sms_db(backup_root: &Path, password: &str) -> Result<(PathBuf, NamedTempFile), String> {
    // #region agent log
    debug_log(
        "H1",
        "before Backup::open (PBKDF2 stage)",
        serde_json::json!({
            "backup_root": backup_root.display().to_string(),
            "password_len": password.len(),
        }),
    );
    // #endregion
    let open_start = Instant::now();
    let backup = Backup::open(backup_root, &Authentication::Password(password.to_string()))
        .map_err(|error| format!("Failed to open backup: {error}"))?;
    // #region agent log
    debug_log(
        "H1",
        "after Backup::open (PBKDF2 done)",
        serde_json::json!({
            "elapsed_ms": open_start.elapsed().as_millis() as u64,
            "is_encrypted": backup.is_encrypted(),
        }),
    );
    // #endregion

    let entry: BackupFileEntry = backup
        .get_file(SMS_DB_FILE_ID)
        .map_err(|error| format!("Backup does not contain an SMS database: {error}"))?;

    // #region agent log
    debug_log(
        "H2",
        "before decrypt_entry_stream + copy",
        serde_json::json!({
            "file_id": SMS_DB_FILE_ID,
        }),
    );
    // #endregion
    let decrypt_start = Instant::now();
    let mut reader = backup
        .decrypt_entry_stream(&entry)
        .map_err(|error| format!("Failed to decrypt sms.db: {error}"))?;

    let temp = NamedTempFile::with_prefix("hermes-sms-")
        .map_err(|error| format!("Failed to create temp file: {error}"))?;
    let mut out = File::create(temp.path())
        .map_err(|error| format!("Failed to open temp file for writing: {error}"))?;
    let bytes = copy(&mut reader, &mut out)
        .map_err(|error| format!("Failed to write decrypted sms.db: {error}"))?;
    drop(out);
    // #region agent log
    debug_log(
        "H2",
        "after decrypt copy done",
        serde_json::json!({
            "bytes": bytes,
            "elapsed_ms": decrypt_start.elapsed().as_millis() as u64,
            "out_path": temp.path().display().to_string(),
        }),
    );
    // #endregion

    Ok((temp.path().to_path_buf(), temp))
}

/// Resolve the input into a path to a plaintext SQLite file, decrypting via
/// crabapple if needed. The optional [`NamedTempFile`] keeps the on-disk
/// plaintext alive for the lifetime of the SQLite connection.
fn obtain_messages_db(
    input: &str,
    password: Option<&str>,
) -> Result<(PathBuf, Option<NamedTempFile>), String> {
    let resolved = resolve_input_path(input)?;

    if resolved.is_dir() {
        let direct = resolved.join(DEFAULT_PATH_IOS);
        let password = password.unwrap_or("").trim();

        if password.is_empty() && ensure_unencrypted_sqlite(&direct).is_ok() {
            return Ok((direct, None));
        }

        let (path, keepalive) = decrypt_sms_db(&resolved, password)?;
        return Ok((path, Some(keepalive)));
    }

    ensure_unencrypted_sqlite(&resolved)?;
    Ok((resolved, None))
}

#[tauri::command(async)]
fn log_backup_messages(
    path: String,
    password: Option<String>,
    limit: Option<usize>,
) -> Result<usize, String> {
    let total_start = Instant::now();
    // #region agent log
    debug_log(
        "H3",
        "log_backup_messages invoked",
        serde_json::json!({
            "path_len": path.len(),
            "has_password": password.as_deref().map(str::is_empty) == Some(false),
            "limit": limit,
        }),
    );
    // #endregion
    let (db_path, _keepalive) = obtain_messages_db(&path, password.as_deref())?;
    // #region agent log
    debug_log(
        "H4",
        "before get_connection on plaintext db",
        serde_json::json!({
            "db_path": db_path.display().to_string(),
        }),
    );
    // #endregion
    let db = get_connection(&db_path).map_err(|error| error.to_string())?;
    let limit = limit.unwrap_or(5);
    let mut count = 0;

    if limit == 0 {
        return Ok(0);
    }

    // #region agent log
    debug_log(
        "H4",
        "before Message::stream",
        serde_json::json!({ "limit": limit }),
    );
    // #endregion
    let stream_result = Message::stream(&db, |message| {
        match message {
            Ok(mut message) => {
                if let Ok(body) = message.parse_body(&db) {
                    message.apply_body(body);
                }

                println!("{message:#?}");
                count += 1;

                if count >= limit {
                    return Err(MessageSampleError::LimitReached);
                }
            }
            Err(error) => eprintln!("Unable to read message row: {error:?}"),
        }

        Ok(())
    });

    match stream_result {
        Ok(()) | Err(MessageSampleError::LimitReached) => {
            // #region agent log
            debug_log(
                "H5",
                "log_backup_messages returning Ok",
                serde_json::json!({
                    "count": count,
                    "total_elapsed_ms": total_start.elapsed().as_millis() as u64,
                }),
            );
            // #endregion
            Ok(count)
        }
        Err(MessageSampleError::Table(error)) => {
            // #region agent log
            debug_log(
                "H4",
                "log_backup_messages returning Err",
                serde_json::json!({ "error": error.to_string() }),
            );
            // #endregion
            Err(error.to_string())
        }
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![greet, log_backup_messages])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
