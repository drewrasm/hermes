use std::path::{Path, PathBuf};

use imessage_database::tables::{
    messages::Message,
    table::{get_connection, Table},
};
use imessage_database::error::table::TableError;
use rusqlite::Connection;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

const HERMES_DB_NAME: &str = "hermes_imessage.sqlite";
const SEARCH_MAX_DEPTH: usize = 8;
const SEARCH_MAX_ENTRIES: usize = 8192;

#[derive(Debug)]
enum StreamError {
    Table(TableError),
    Sql(rusqlite::Error),
}

impl From<TableError> for StreamError {
    fn from(value: TableError) -> Self {
        Self::Table(value)
    }
}

impl From<rusqlite::Error> for StreamError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Sql(value)
    }
}

impl std::fmt::Display for StreamError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Table(e) => write!(f, "{e:?}"),
            Self::Sql(e) => write!(f, "{e}"),
        }
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportProgressPayload {
    pub stage: String,
    pub detail: Option<String>,
    pub messages_imported: Option<u64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewImportResponse {
    pub expanded_source_path: String,
    pub resolved_chat_db: Option<String>,
    pub hermes_db_path: String,
    pub hint: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportResult {
    pub ok: bool,
    pub hermes_db_path: Option<String>,
    pub message_count: Option<u64>,
    pub source_chat_db_path: Option<String>,
    pub error: Option<String>,
}

pub fn expand_user_path(raw: &str) -> PathBuf {
    let s = raw.trim();
    if let Some(rest) = s.strip_prefix('~') {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from));
        if let Some(home) = home {
            if rest.is_empty() || rest == "/" || rest == "\\" {
                return home;
            }
            let rest = rest.trim_start_matches(['/', '\\']);
            return home.join(rest);
        }
    }
    PathBuf::from(s)
}

fn find_chat_db_in_tree(root: &Path) -> Option<PathBuf> {
    let direct = root.join("chat.db");
    if direct.is_file() {
        return Some(direct);
    }

    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    let mut visited = 0usize;

    while let Some((dir, depth)) = stack.pop() {
        visited += 1;
        if visited > SEARCH_MAX_ENTRIES {
            break;
        }
        if depth > SEARCH_MAX_DEPTH {
            continue;
        }
        let read_dir = std::fs::read_dir(&dir).ok()?;
        for entry in read_dir.flatten() {
            let path = entry.path();
            if path.is_file() {
                if path.file_name().and_then(|n| n.to_str()) == Some("chat.db") {
                    return Some(path);
                }
            } else if path.is_dir() {
                stack.push((path, depth + 1));
            }
        }
    }
    None
}

/// Resolves a path to an iMessage `chat.db` file, or `None` if not found.
pub fn resolve_chat_db_path(root: &Path) -> Option<PathBuf> {
    if root.is_file() {
        return (root.file_name().and_then(|n| n.to_str()) == Some("chat.db"))
            .then(|| root.to_path_buf());
    }
    if root.is_dir() {
        return find_chat_db_in_tree(root);
    }
    None
}

pub fn hermes_db_path(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Could not resolve app data directory: {e}"))?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not create app data directory: {e}"))?;
    Ok(dir.join(HERMES_DB_NAME))
}

fn init_hermes_schema(db: &Connection) -> Result<(), rusqlite::Error> {
    db.execute_batch(
        r"
        CREATE TABLE IF NOT EXISTS hermes_meta (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS hermes_message (
            rowid INTEGER NOT NULL,
            guid TEXT PRIMARY KEY NOT NULL,
            chat_id INTEGER,
            text TEXT,
            date INTEGER NOT NULL,
            is_from_me INTEGER NOT NULL,
            service TEXT,
            handle_id INTEGER
        );
        CREATE INDEX IF NOT EXISTS idx_hermes_message_date ON hermes_message(date);
        INSERT OR REPLACE INTO hermes_meta (key, value) VALUES ('schema_version', '1');
        ",
    )
}

fn emit_progress(app: &AppHandle, payload: ImportProgressPayload) {
    let _ = app.emit("import-progress", payload);
}

#[tauri::command]
pub fn preview_imessage_import(app: AppHandle, source_path: String) -> Result<PreviewImportResponse, String> {
    let expanded = expand_user_path(&source_path);
    let resolved = resolve_chat_db_path(&expanded);
    let hermes_db = hermes_db_path(&app)?;

    let hint = if resolved.is_none() {
        Some(
            "No chat.db found under that path. On Mac, try ~/Library/Messages (live database). \
             iTunes/Finder device backups usually store files under hashed names, so a plain folder pick \
             from MobileSync/Backup may not contain a discoverable chat.db."
                .to_string(),
        )
    } else {
        None
    };

    Ok(PreviewImportResponse {
        expanded_source_path: expanded.to_string_lossy().to_string(),
        resolved_chat_db: resolved.map(|p| p.to_string_lossy().to_string()),
        hermes_db_path: hermes_db.to_string_lossy().to_string(),
        hint,
    })
}

#[tauri::command]
pub fn run_imessage_import(app: AppHandle, source_path: String) -> ImportResult {
    emit_progress(
        &app,
        ImportProgressPayload {
            stage: "started".to_string(),
            detail: None,
            messages_imported: None,
        },
    );

    match run_imessage_import_inner(&app, &source_path) {
        Ok((count, source_chat, dest_path)) => {
            emit_progress(
                &app,
                ImportProgressPayload {
                    stage: "finished".to_string(),
                    detail: None,
                    messages_imported: Some(count),
                },
            );
            ImportResult {
                ok: true,
                hermes_db_path: Some(dest_path.to_string_lossy().to_string()),
                message_count: Some(count),
                source_chat_db_path: Some(source_chat.to_string_lossy().to_string()),
                error: None,
            }
        }
        Err(e) => {
            emit_progress(
                &app,
                ImportProgressPayload {
                    stage: "failed".to_string(),
                    detail: Some(e.clone()),
                    messages_imported: None,
                },
            );
            ImportResult {
                ok: false,
                hermes_db_path: None,
                message_count: None,
                source_chat_db_path: None,
                error: Some(e),
            }
        }
    }
}

fn run_imessage_import_inner(
    app: &AppHandle,
    source_path: &str,
) -> Result<(u64, PathBuf, PathBuf), String> {
    let expanded = expand_user_path(source_path);
    let chat_db_path = resolve_chat_db_path(&expanded).ok_or_else(|| {
        "Could not find chat.db. Try the folder that contains chat.db (often ~/Library/Messages on macOS)."
            .to_string()
    })?;

    emit_progress(
        app,
        ImportProgressPayload {
            stage: "scanning".to_string(),
            detail: Some(format!("Opened source {}", chat_db_path.display())),
            messages_imported: None,
        },
    );

    let source = get_connection(&chat_db_path).map_err(|e| format!("Could not open source database: {e:?}"))?;

    let dest_path = hermes_db_path(app)?;
    if dest_path.exists() {
        std::fs::remove_file(&dest_path).map_err(|e| format!("Could not replace existing Hermes DB: {e}"))?;
    }

    let mut dest = Connection::open(&dest_path).map_err(|e| format!("Could not create Hermes database: {e}"))?;
    init_hermes_schema(&dest).map_err(|e| format!("Could not initialize Hermes schema: {e}"))?;

    emit_progress(
        app,
        ImportProgressPayload {
            stage: "importing".to_string(),
            detail: Some("Copying messages…".to_string()),
            messages_imported: Some(0),
        },
    );

    let mut count: u64 = 0;
    let tx = dest.transaction().map_err(|e| format!("Could not start import transaction: {e}"))?;

    {
        let mut stmt = tx
            .prepare_cached(
                r"INSERT OR REPLACE INTO hermes_message (
                rowid, guid, chat_id, text, date, is_from_me, service, handle_id
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )
            .map_err(|e| format!("Could not prepare insert: {e}"))?;

        Message::stream(&source, |row| {
            let mut message = row?;
            if message.text.as_ref().map_or(true, |s| s.is_empty()) {
                if let Ok(body) = message.parse_body(&source) {
                    message.apply_body(body);
                }
            }

            stmt.execute(rusqlite::params![
                message.rowid,
                &message.guid,
                message.chat_id,
                message.text.as_deref(),
                message.date,
                message.is_from_me as i32,
                message.service.as_deref(),
                message.handle_id,
            ])?;

            count += 1;
            if count % 500 == 0 {
                emit_progress(
                    app,
                    ImportProgressPayload {
                        stage: "importing".to_string(),
                        detail: None,
                        messages_imported: Some(count),
                    },
                );
            }

            Ok::<_, StreamError>(())
        })
        .map_err(|e| format!("Import failed while reading messages: {e}"))?;
    }

    tx.commit()
        .map_err(|e| format!("Could not finalize import: {e}"))?;

    Ok((count, chat_db_path, dest_path))
}
