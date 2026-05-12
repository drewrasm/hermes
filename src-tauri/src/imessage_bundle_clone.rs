//! Clone an Apple `chat.db` bundle: replay schema, copy core/join tables with stable `rowid`s,
//! rewrite `attachment.filename` to real paths under an output `Attachments/` tree, and replay indexes.
//!
//! ## Inputs
//! - **`source_chat_db`**: Path to `chat.db` (expanded `~` supported).
//! - **`output_dir`**: Directory that will contain `chat.db` and `Attachments/`.
//! - **`platform`**: `"macos"` — live macOS Messages paths in `attachment.filename`; `"ios"` — Finder/iTunes
//!   backup layout (hashed files under backup root). Use `ios_backup_root` as the **backup folder** (the
//!   directory that contains hashed files and `3d/...` paths), same as `imessage-database` expects for
//!   [`Platform::iOS`](imessage_database::util::platform::Platform).
//! - **`ios_backup_root`**: Required when `platform` is `ios` (ignored on macOS).
//! - **`custom_attachment_root`**: Optional; forwarded to
//!   [`Attachment::resolved_attachment_path`](imessage_database::tables::attachment::Attachment::resolved_attachment_path)
//!   on macOS only (replaces `~/Library/Messages` or `~/Library/SMS` prefix).

use std::path::{Path, PathBuf};

use imessage_database::tables::attachment::Attachment;
use imessage_database::tables::table::ATTACHMENT;
use imessage_database::util::platform::Platform;
use rusqlite::{Connection, OpenFlags, types::Value};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};

use crate::importer::expand_user_path;

const JOIN_TABLES: &[&str] = &[
    "chat_message_join",
    "chat_handle_join",
    "message_attachment_join",
];
const RECOVERABLE_JOIN: &str = "chat_recoverable_message_join";

const PROGRESS_EVENT: &str = "bundle-clone-progress";

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BundleCloneProgressPayload {
    pub stage: String,
    pub detail: Option<String>,
    pub rows_processed: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloneBundleRequest {
    /// Path to the source `chat.db`.
    pub source_chat_db: String,
    /// Output directory (will receive `chat.db` and `Attachments/`).
    pub output_dir: String,
    /// `"macos"` or `"ios"` (case-insensitive).
    pub platform: String,
    /// Backup root directory; required when `platform` is iOS.
    #[serde(default)]
    pub ios_backup_root: Option<String>,
    #[serde(default)]
    pub custom_attachment_root: Option<String>,
    #[serde(default)]
    pub include_recoverable_join: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CloneBundleResult {
    pub ok: bool,
    pub output_chat_db_path: Option<String>,
    pub output_attachments_dir: Option<String>,
    pub error: Option<String>,
    pub handles_copied: u64,
    pub chats_copied: u64,
    pub messages_copied: u64,
    pub attachments_rows: u64,
    pub attachments_files_copied: u64,
    pub attachments_missing: u64,
}

fn emit(app: &AppHandle, stage: &str, detail: Option<String>, rows: Option<u64>) {
    let _ = app.emit(
        PROGRESS_EVENT,
        BundleCloneProgressPayload {
            stage: stage.to_string(),
            detail,
            rows_processed: rows,
        },
    );
}

fn parse_platform(s: &str) -> Result<Platform, String> {
    Platform::from_cli(s.trim()).ok_or_else(|| {
        format!("Invalid platform {s:?}: expected \"macos\" or \"ios\" (any case).")
    })
}

fn sql_string_literal(path: &Path) -> Result<String, String> {
    let s = path.to_str().ok_or_else(|| "Path is not valid UTF-8".to_string())?;
    Ok(s.replace('\'', "''"))
}

fn table_exists(conn: &Connection, schema: &str, name: &str) -> rusqlite::Result<bool> {
    let q = format!(
        "SELECT 1 FROM {schema}.sqlite_master WHERE type='table' AND name=?1 LIMIT 1"
    );
    let mut stmt = conn.prepare(&q)?;
    stmt.exists(rusqlite::params![name])
}

fn fetch_create_table_sqls(src: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut stmt = src.prepare(
        "SELECT sql FROM sqlite_master \
         WHERE type='table' AND name NOT LIKE 'sqlite_%' AND sql IS NOT NULL \
         ORDER BY rootpage",
    )?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    let mut out = Vec::new();
    for sql in rows {
        let sql = sql?;
        if sql.to_ascii_uppercase().contains("CREATE VIRTUAL") {
            continue;
        }
        out.push(sql);
    }
    Ok(out)
}

fn fetch_create_index_sqls(src: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut stmt = src.prepare(
        "SELECT sql FROM sqlite_master \
         WHERE type='index' AND sql IS NOT NULL \
         AND name NOT LIKE 'sqlite_autoindex_%' \
         ORDER BY name",
    )?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    let mut out = Vec::new();
    for sql in rows {
        let sql = sql?;
        out.push(sql);
    }
    Ok(out)
}

/// Declared column names for `schema.table` in `PRAGMA` order (excludes `rowid`).
fn table_column_names(conn: &Connection, schema: &str, table: &str) -> rusqlite::Result<Vec<String>> {
    let pragma = format!("PRAGMA {schema}.table_info({table})");
    let mut stmt = conn.prepare(&pragma)?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
    let mut names = Vec::new();
    for n in rows {
        names.push(n?);
    }
    Ok(names)
}

fn copy_join_table(dest: &Connection, table: &str) -> rusqlite::Result<usize> {
    let sql = format!("INSERT INTO main.{table} SELECT * FROM src.{table}");
    dest.execute(&sql, [])
}

fn copy_table_preserving_rowid(dest: &Connection, table: &str, cols: &[String]) -> rusqlite::Result<usize> {
    let col_list = cols.join(", ");
    let sql = format!(
        "INSERT INTO main.{table} (rowid, {col_list}) SELECT rowid, {col_list} FROM src.{table}"
    );
    dest.execute(&sql, [])
}

fn strip_attachments_suffix(raw: &str) -> Option<String> {
    let lower = raw.to_ascii_lowercase();
    let needle = "/attachments/";
    if let Some(i) = lower.find(needle) {
        let start = i + needle.len();
        return Some(raw[start..].trim_start_matches('/').to_string());
    }
    let needle2 = "\\attachments\\";
    if let Some(i) = lower.find(needle2) {
        let start = i + needle2.len();
        return Some(raw[start..].trim_start_matches(['/', '\\']).to_string());
    }
    None
}

fn relative_under_attachments(
    platform: &Platform,
    raw_filename: Option<&str>,
    resolved_src: Option<&Path>,
    ios_backup_root: Option<&Path>,
    rowid: i64,
) -> PathBuf {
    if let Some(raw) = raw_filename {
        if let Some(suffix) = strip_attachments_suffix(raw) {
            if !suffix.is_empty() {
                return PathBuf::from(suffix);
            }
        }
    }
    if *platform == Platform::iOS {
        if let (Some(root), Some(path)) = (ios_backup_root, resolved_src) {
            if let Ok(rest) = path.strip_prefix(root) {
                let p = rest
                    .to_string_lossy()
                    .trim_start_matches(['/', '\\'])
                    .to_string();
                if !p.is_empty() {
                    return PathBuf::from(p);
                }
            }
        }
        if let Some(path) = resolved_src {
            if let (Some(name), Some(parent)) = (path.file_name(), path.parent().and_then(|p| p.file_name()))
            {
                return PathBuf::from(parent).join(name);
            }
        }
    }
    PathBuf::from("orphan").join(format!("attachment_{rowid}"))
}

fn attachment_from_row(row: &rusqlite::Row, cols: &[String]) -> rusqlite::Result<Attachment> {
    let rid: i64 = row.get(0)?;
    let mut filename = None;
    for (i, cname) in cols.iter().enumerate() {
        let v: Value = row.get(i + 1)?;
        if cname == "filename" {
            if let Value::Text(s) = v {
                filename = Some(s);
            }
        }
    }
    Ok(Attachment {
        rowid: i32::try_from(rid).unwrap_or(0),
        filename,
        uti: None,
        mime_type: None,
        transfer_name: None,
        total_bytes: 0,
        is_sticker: false,
        hide_attachment: 0,
        emoji_description: None,
        copied_path: None,
    })
}

fn copy_attachments_phase(
    dest: &Connection,
    bundle_root: &Path,
    platform: &Platform,
    ios_backup_root: Option<&Path>,
    custom_attachment_root: Option<&str>,
    cols: &[String],
) -> Result<(u64, u64, u64), String> {
    let attachments_root = bundle_root.join("Attachments");
    std::fs::create_dir_all(&attachments_root)
        .map_err(|e| format!("Could not create Attachments directory: {e}"))?;

    let col_list = cols.join(", ");
    let placeholders: String = (0..cols.len() + 1).map(|_| "?").collect::<Vec<_>>().join(", ");
    let insert_sql = format!(
        "INSERT INTO main.{ATTACHMENT} (rowid, {col_list}) VALUES ({placeholders})"
    );

    let select_sql = format!("SELECT rowid, {col_list} FROM src.{ATTACHMENT}");
    let mut select = dest
        .prepare(&select_sql)
        .map_err(|e| format!("Prepare attachment SELECT: {e}"))?;
    let mut ins = dest
        .prepare_cached(&insert_sql)
        .map_err(|e| format!("Prepare attachment INSERT: {e}"))?;

    let ncols = cols.len() + 1;
    let filename_idx = cols.iter().position(|c| c == "filename");

    let mut rows = select
        .query([])
        .map_err(|e| format!("Query attachments: {e}"))?;
    let mut inserted: u64 = 0;
    let mut copied: u64 = 0;
    let mut missing: u64 = 0;

    let backup_path_for_resolve = ios_backup_root.unwrap_or_else(|| Path::new("."));

    while let Some(row) = rows.next().map_err(|e| e.to_string())? {
        let mut values: Vec<Value> = Vec::with_capacity(ncols);
        values.push(row.get(0).map_err(|e| e.to_string())?);
        for i in 1..ncols {
            values.push(row.get::<_, Value>(i).map_err(|e| e.to_string())?);
        }

        let rowid_i64 = match &values[0] {
            Value::Integer(x) => *x,
            _ => 0,
        };

        let att = attachment_from_row(&row, cols).map_err(|e| e.to_string())?;

        let raw_filename = filename_idx.and_then(|fi| match &values[1 + fi] {
            Value::Text(s) => Some(s.as_str()),
            _ => None,
        });

        let resolved_src: Option<PathBuf> = att.filename.as_ref().and_then(|_| {
            att.resolved_attachment_path(
                platform,
                backup_path_for_resolve,
                custom_attachment_root,
            )
            .map(PathBuf::from)
        });

        let mut new_values = values.clone();
        if let Some(fi) = filename_idx {
            let idx = 1 + fi;
            if let Some(src_path) = resolved_src.as_ref().filter(|p| p.is_file()) {
                let rel = relative_under_attachments(
                    platform,
                    raw_filename,
                    Some(src_path.as_path()),
                    ios_backup_root,
                    rowid_i64,
                );
                let dest_path = attachments_root.join(&rel);
                if let Some(parent) = dest_path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                match std::fs::copy(src_path.as_path(), &dest_path) {
                    Ok(_) => {
                        copied += 1;
                        new_values[idx] = Value::Text(dest_path.to_string_lossy().to_string());
                    }
                    Err(_) => {
                        missing += 1;
                    }
                }
            } else if att.filename.is_some() {
                missing += 1;
            }
        }

        ins.execute(rusqlite::params_from_iter(new_values))
            .map_err(|e| format!("Insert attachment rowid {rowid_i64}: {e}"))?;
        inserted += 1;
    }

    Ok((inserted, copied, missing))
}

fn run_clone_inner(app: &AppHandle, req: CloneBundleRequest) -> Result<CloneBundleResult, String> {
    let platform = parse_platform(&req.platform)?;
    if platform == Platform::iOS && req.ios_backup_root.as_ref().map_or(true, |s| s.trim().is_empty()) {
        return Err("ios_backup_root is required when platform is \"ios\".".to_string());
    }

    let source_path = expand_user_path(&req.source_chat_db);
    if !source_path.is_file() {
        return Err(format!(
            "Source chat.db does not exist or is not a file: {}",
            source_path.display()
        ));
    }

    let output_dir = expand_user_path(&req.output_dir);
    std::fs::create_dir_all(&output_dir)
        .map_err(|e| format!("Could not create output directory: {e}"))?;

    let dest_db_path = output_dir.join("chat.db");
    if dest_db_path.exists() {
        std::fs::remove_file(&dest_db_path)
            .map_err(|e| format!("Could not remove existing output chat.db: {e}"))?;
    }

    let ios_backup = req
        .ios_backup_root
        .as_ref()
        .map(|s| expand_user_path(s))
        .filter(|p| !p.as_os_str().is_empty());

    emit(
        app,
        "schema",
        Some(format!("Reading schema from {}", source_path.display())),
        None,
    );

    let src = Connection::open_with_flags(&source_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| format!("Could not open source database: {e}"))?;

    for required in ["handle", "chat", "message"]
        .iter()
        .chain(JOIN_TABLES.iter())
        .chain(std::iter::once(&ATTACHMENT))
    {
        if !table_exists(&src, "main", *required).map_err(|e| e.to_string())? {
            return Err(format!(
                "Source database is missing required table `{required}`."
            ));
        }
    }

    let create_tables = fetch_create_table_sqls(&src).map_err(|e| e.to_string())?;
    let create_indexes = fetch_create_index_sqls(&src).map_err(|e| e.to_string())?;

    drop(src);

    let dest = Connection::open(&dest_db_path).map_err(|e| format!("Could not create output database: {e}"))?;

    let src_canon = source_path
        .canonicalize()
        .map_err(|e| format!("Could not canonicalize source path: {e}"))?;
    let src_lit = sql_string_literal(&src_canon)?;

    dest.execute_batch("PRAGMA foreign_keys=OFF;")
        .map_err(|e| format!("Could not set PRAGMA on destination: {e}"))?;

    let mut handles_copied = 0u64;
    let mut chats_copied = 0u64;
    let mut messages_copied = 0u64;

    let (attachments_rows, attachments_files_copied, attachments_missing) = {
        let tx = dest
            .unchecked_transaction()
            .map_err(|e| format!("Could not start transaction: {e}"))?;

        for sql in &create_tables {
            tx.execute_batch(sql)
                .map_err(|e| format!("Failed to apply CREATE TABLE: {e}\nSQL: {sql}"))?;
        }

        tx.execute_batch(&format!("ATTACH DATABASE '{src_lit}' AS src"))
            .map_err(|e| format!("Could not ATTACH source database: {e}"))?;
        let _ = tx.execute_batch("PRAGMA src.query_only = ON");

        emit(app, "joins", Some("Copying join tables…".to_string()), None);

        for jt in JOIN_TABLES {
            let n = copy_join_table(&tx, jt).map_err(|e| format!("Copy join {jt}: {e}"))?;
            emit(
                app,
                "joins",
                Some(format!("Copied {jt} ({n} rows)")),
                Some(n as u64),
            );
        }

        if req.include_recoverable_join {
            if table_exists(&tx, "src", RECOVERABLE_JOIN).map_err(|e| e.to_string())? {
                let n = copy_join_table(&tx, RECOVERABLE_JOIN)
                    .map_err(|e| format!("Copy {RECOVERABLE_JOIN}: {e}"))?;
                emit(
                    app,
                    "joins",
                    Some(format!("Copied {RECOVERABLE_JOIN} ({n} rows)")),
                    Some(n as u64),
                );
            }
        }

        emit(app, "core", Some("Copying handle, chat, message…".to_string()), None);

        for &t in &["handle", "chat", "message"] {
            let cols = table_column_names(&tx, "main", t).map_err(|e| e.to_string())?;
            let n = copy_table_preserving_rowid(&tx, t, &cols).map_err(|e| format!("Copy {t}: {e}"))?;
            match t {
                "handle" => handles_copied = n as u64,
                "chat" => chats_copied = n as u64,
                "message" => messages_copied = n as u64,
                _ => {}
            }
            emit(app, "core", Some(format!("Copied {t} ({n} rows)")), Some(n as u64));
        }

        emit(
            app,
            "attachments",
            Some("Copying attachment rows and files…".to_string()),
            None,
        );

        let attachment_cols = table_column_names(&tx, "main", ATTACHMENT).map_err(|e| e.to_string())?;
        let att_stats = copy_attachments_phase(
            &tx,
            &output_dir,
            &platform,
            ios_backup.as_deref(),
            req.custom_attachment_root.as_deref(),
            &attachment_cols,
        )?;

        tx.commit()
            .map_err(|e| format!("Could not commit clone transaction: {e}"))?;
        att_stats
    };

    emit(
        app,
        "indexes",
        Some("Creating indexes…".to_string()),
        None,
    );

    for (i, sql) in create_indexes.iter().enumerate() {
        if let Err(e) = dest.execute_batch(sql) {
            let _ = dest.execute("DETACH DATABASE src", []);
            return Err(format!("Failed to create index: {e}\nSQL: {sql}"));
        }
        if (i + 1) % 10 == 0 {
            emit(
                app,
                "indexes",
                Some(format!("Applied {} indexes…", i + 1)),
                Some((i + 1) as u64),
            );
        }
    }

    dest.execute("DETACH DATABASE src", [])
        .map_err(|e| format!("Could not DETACH source: {e}"))?;

    emit(
        app,
        "finished",
        Some(dest_db_path.to_string_lossy().to_string()),
        Some(attachments_rows),
    );

    Ok(CloneBundleResult {
        ok: true,
        output_chat_db_path: Some(dest_db_path.to_string_lossy().to_string()),
        output_attachments_dir: Some(output_dir.join("Attachments").to_string_lossy().to_string()),
        error: None,
        handles_copied,
        chats_copied,
        messages_copied,
        attachments_rows,
        attachments_files_copied,
        attachments_missing,
    })
}

/// Clone `chat.db` and attachment files into `output_dir` per the bundle-clone plan.
#[tauri::command]
pub fn clone_imessage_bundle(app: AppHandle, request: CloneBundleRequest) -> CloneBundleResult {
    emit(&app, "started", None, None);
    match run_clone_inner(&app, request) {
        Ok(r) => r,
        Err(e) => {
            emit(&app, "failed", Some(e.clone()), None);
            CloneBundleResult {
                ok: false,
                output_chat_db_path: None,
                output_attachments_dir: None,
                error: Some(e),
                handles_copied: 0,
                chats_copied: 0,
                messages_copied: 0,
                attachments_rows: 0,
                attachments_files_copied: 0,
                attachments_missing: 0,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    #[test]
    fn copy_preserves_rowid_for_message_and_join() {
        let dir = tempfile::tempdir().unwrap();
        let src_path = dir.path().join("source.db");
        let dest_path = dir.path().join("dest.db");

        {
            let src = Connection::open(&src_path).unwrap();
            src.execute_batch(
                r"
                CREATE TABLE message (guid TEXT);
                CREATE TABLE chat_message_join (chat_id INTEGER, message_id INTEGER);
                INSERT INTO message (rowid, guid) VALUES (42, 'g');
                INSERT INTO chat_message_join VALUES (1, 42);
                ",
            )
            .unwrap();
        }

        let dest = Connection::open(&dest_path).unwrap();
        dest.execute_batch(
            r"
            CREATE TABLE message (guid TEXT);
            CREATE TABLE chat_message_join (chat_id INTEGER, message_id INTEGER);
            ",
        )
        .unwrap();

        let lit = sql_string_literal(&src_path.canonicalize().unwrap()).unwrap();
        dest.execute_batch(&format!("ATTACH DATABASE '{lit}' AS src")).unwrap();

        let cols = table_column_names(&dest, "main", "message").unwrap();
        assert_eq!(cols, vec!["guid"]);
        copy_table_preserving_rowid(&dest, "message", &cols).unwrap();
        copy_join_table(&dest, "chat_message_join").unwrap();

        let mid: i64 = dest
            .query_row("SELECT message_id FROM chat_message_join", [], |r| r.get(0))
            .unwrap();
        let rid: i64 = dest
            .query_row("SELECT rowid FROM message WHERE guid = 'g'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mid, rid);
        assert_eq!(rid, 42);
    }

    #[test]
    fn strip_attachments_suffix_macos_path() {
        let raw = "~/Library/Messages/Attachments/ab/cd/file.png";
        assert_eq!(
            strip_attachments_suffix(raw).as_deref(),
            Some("ab/cd/file.png")
        );
    }

    #[test]
    fn ios_resolved_attachment_matches_backup_sha1_layout() {
        let dir = tempfile::tempdir().unwrap();
        let backup = dir.path().join("backup");
        let hex = "41746ffc65924078eae42725c979305626f57cca";
        let blob = backup.join("41").join(hex);
        std::fs::create_dir_all(blob.parent().unwrap()).unwrap();
        std::fs::write(&blob, b"x").unwrap();

        let att = Attachment {
            rowid: 1,
            filename: Some("a/b/c.png".to_string()),
            uti: None,
            mime_type: None,
            transfer_name: None,
            total_bytes: 0,
            is_sticker: false,
            hide_attachment: 0,
            emoji_description: None,
            copied_path: None,
        };
        let resolved = att
            .resolved_attachment_path(&Platform::iOS, &backup, None)
            .expect("resolved path");
        assert_eq!(resolved, blob.to_string_lossy());
        assert!(Path::new(&resolved).is_file());
    }
}
