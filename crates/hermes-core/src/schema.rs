//! The Hermes database schema and its migrations.
//!
//! Design and reasoning: `docs/schema.md` (#8). The DDL lives in
//! `migrations/NNNN_*.sql`; this module applies it in order and tracks the
//! version in SQLite's `user_version`. Ingest (#9) is not here.

use std::time::{SystemTime, UNIX_EPOCH};

use imessage_database::rusqlite::{self, Connection};

/// Ordered, forward-only migrations. Entry `i` takes the database from
/// version `i` to `i + 1`. Never edit a shipped entry; add a new one.
pub const MIGRATIONS: &[&str] = &[include_str!("../migrations/0001_initial.sql")];

/// The version a database is at after every migration here has run.
pub const SCHEMA_VERSION: i64 = MIGRATIONS.len() as i64;

/// Stored in SQLite's `application_id` so we never migrate someone else's file.
/// ASCII "HRMS".
pub const APPLICATION_ID: i64 = 0x4852_4D53;

#[derive(Debug)]
pub enum SchemaError {
    Sqlite(rusqlite::Error),
    /// The file was written by a newer Hermes. Don't touch it.
    NewerThanSupported {
        found: i64,
        supported: i64,
    },
    /// A SQLite database that isn't a Hermes archive.
    NotHermes {
        application_id: i64,
    },
}

impl From<rusqlite::Error> for SchemaError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Sqlite(err)
    }
}

impl std::fmt::Display for SchemaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Sqlite(err) => write!(f, "database error: {err}"),
            Self::NewerThanSupported { found, supported } => write!(
                f,
                "archive is schema version {found}, this Hermes only knows up to {supported}"
            ),
            Self::NotHermes { application_id } => {
                write!(f, "not a Hermes archive (application_id {application_id})")
            }
        }
    }
}

impl std::error::Error for SchemaError {}

/// Per-connection settings every Hermes connection needs. Foreign keys are
/// off by default in SQLite and are per connection, so this must run on each.
pub fn configure(conn: &Connection) -> Result<(), SchemaError> {
    conn.pragma_update(None, "foreign_keys", true)?;
    conn.pragma_update(None, "busy_timeout", 5000)?;
    Ok(())
}

/// The version the database is at (0 for an empty file).
pub fn current_version(conn: &Connection) -> Result<i64, SchemaError> {
    Ok(conn.pragma_query_value(None, "user_version", |row| row.get(0))?)
}

/// Bring the database up to [`SCHEMA_VERSION`]. Each step runs in its own
/// transaction together with its version bump, so a failure leaves the
/// database at the last good version.
pub fn migrate(conn: &mut Connection) -> Result<(), SchemaError> {
    let found = current_version(conn)?;
    if found > SCHEMA_VERSION {
        return Err(SchemaError::NewerThanSupported {
            found,
            supported: SCHEMA_VERSION,
        });
    }

    let application_id: i64 = conn.pragma_query_value(None, "application_id", |row| row.get(0))?;
    if application_id != 0 && application_id != APPLICATION_ID {
        return Err(SchemaError::NotHermes { application_id });
    }

    for (index, sql) in MIGRATIONS.iter().enumerate().skip(found as usize) {
        let version = index as i64 + 1;
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.execute(
            "INSERT INTO schema_history (version, applied_at_ms, hermes_version) VALUES (?1, ?2, ?3)",
            (version, now_ms(), env!("CARGO_PKG_VERSION")),
        )?;
        tx.pragma_update(None, "application_id", APPLICATION_ID)?;
        tx.pragma_update(None, "user_version", version)?;
        tx.commit()?;
    }
    Ok(())
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        configure(&conn).unwrap();
        migrate(&mut conn).unwrap();
        conn
    }

    /// Fake rows only. Names, numbers and text here are made up.
    fn seed(conn: &Connection) {
        conn.execute_batch(
            "
            INSERT INTO ingest_run (run_id, kind, status, started_at_ms, imessage_database_version)
                VALUES (1, 'ingest', 'complete', 1000, '5.0.1');
            INSERT INTO participant (participant_id, created_run_id) VALUES (1, 1), (2, 1);
            INSERT INTO handle (handle_id, address, service, participant_id) VALUES
                (1, '+15550100', 'iMessage', 1),
                (2, '+15550100', 'SMS', 1),
                (3, 'sam@example.com', 'iMessage', 2);
            INSERT INTO conversation (conversation_id, is_group) VALUES (1, 0);
            INSERT INTO chat (chat_id, guid, chat_identifier, service, conversation_id,
                              first_seen_run_id, last_seen_run_id) VALUES
                (1, 'iMessage;-;+15550100', '+15550100', 'iMessage', 1, 1, 1),
                (2, 'SMS;-;+15550100', '+15550100', 'SMS', 1, 1, 1);
            UPDATE conversation SET representative_chat_id = 1 WHERE conversation_id = 1;
            INSERT INTO chat_participant (chat_id, handle_id) VALUES (1, 1), (2, 2);

            INSERT INTO message (message_id, guid, chat_id, handle_id, is_from_me, sent_at_ms,
                                 kind, text, parse_version, first_seen_run_id, last_seen_run_id)
                VALUES
                (1, 'MSG-0001', 1, 1, 0, 1000, 'message', 'lunch at noon?', 1, 1, 1),
                (2, 'MSG-0002', 2, 2, 0, 2000, 'message', 'sounds good, see the photo', 1, 1, 1),
                (3, 'MSG-0003', 1, NULL, 1, 3000, 'message', 'check https://example.com/menu', 1, 1, 1);
            -- A tapback whose target is NOT in the archive (older than the source).
            INSERT INTO message (message_id, guid, chat_id, handle_id, is_from_me, sent_at_ms,
                                 kind, associated_message_guid, target_guid, target_part,
                                 associated_message_type, tapback_kind, tapback_is_removal,
                                 parse_version, first_seen_run_id, last_seen_run_id)
                VALUES (4, 'MSG-0004', 1, 1, 0, 4000, 'tapback', 'p:0/MSG-GONE', 'MSG-GONE', 0,
                        2000, 'love', 0, 1, 1, 1);

            INSERT INTO file_blob (sha256, size_bytes, stored_at_ms)
                VALUES (replace(hex(zeroblob(32)), '0', 'a'), 12, 1000);
            INSERT INTO attachment (attachment_id, guid, transfer_name, mime_type, media_kind,
                                    declared_bytes, copy_status, blob_sha256, stored_bytes,
                                    first_seen_run_id, last_checked_run_id)
                VALUES (1, 'ATT-0001', 'photo.heic', 'image/heic', 'image', 12, 'stored',
                        replace(hex(zeroblob(32)), '0', 'a'), 12, 1, 1);
            INSERT INTO attachment (attachment_id, guid, transfer_name, mime_type, media_kind,
                                    declared_bytes, copy_status, missing_detail,
                                    first_seen_run_id, last_checked_run_id)
                VALUES (2, 'ATT-0002', 'movie.mov', 'video/quicktime', 'video', 9999, 'missing',
                        'file not on disk', 1, 1);
            INSERT INTO message_attachment (message_id, attachment_id, position)
                VALUES (2, 1, 0), (2, 2, 1);
            INSERT INTO message_link (message_id, url, host, title, origin)
                VALUES (3, 'https://example.com/menu', 'example.com', 'Lunch menu', 'text');

            INSERT INTO message_fts (rowid, body, subject, extras) VALUES
                (1, 'lunch at noon?', NULL, NULL),
                (2, 'sounds good, see the photo', NULL, 'photo.heic movie.mov'),
                (3, 'check https://example.com/menu', NULL, 'Lunch menu');
            ",
        )
        .unwrap();
    }

    #[test]
    fn migrates_an_empty_database_and_records_the_version() {
        let conn = fresh();
        assert_eq!(current_version(&conn).unwrap(), SCHEMA_VERSION);
        let app: i64 = conn
            .pragma_query_value(None, "application_id", |r| r.get(0))
            .unwrap();
        assert_eq!(app, APPLICATION_ID);
        let history: i64 = conn
            .query_row("SELECT COUNT(*) FROM schema_history", [], |r| r.get(0))
            .unwrap();
        assert_eq!(history, SCHEMA_VERSION);
    }

    #[test]
    fn migrating_twice_changes_nothing() {
        let mut conn = fresh();
        migrate(&mut conn).unwrap();
        let history: i64 = conn
            .query_row("SELECT COUNT(*) FROM schema_history", [], |r| r.get(0))
            .unwrap();
        assert_eq!(history, SCHEMA_VERSION);
    }

    #[test]
    fn refuses_a_newer_or_foreign_database() {
        let mut newer = Connection::open_in_memory().unwrap();
        newer
            .pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .unwrap();
        assert!(matches!(
            migrate(&mut newer),
            Err(SchemaError::NewerThanSupported { .. })
        ));

        let mut foreign = Connection::open_in_memory().unwrap();
        foreign.pragma_update(None, "application_id", 42).unwrap();
        assert!(matches!(
            migrate(&mut foreign),
            Err(SchemaError::NotHermes { .. })
        ));
    }

    #[test]
    fn seeded_fake_data_is_consistent() {
        let conn = fresh();
        seed(&conn);
        let bad: i64 = conn
            .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(bad, 0);
        let ok: String = conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ok, "ok");
    }

    #[test]
    fn guid_is_unique_and_foreign_keys_are_enforced() {
        let conn = fresh();
        seed(&conn);
        let dup = conn.execute(
            "INSERT INTO message (guid, is_from_me, sent_at_ms, kind, parse_version,
                                  first_seen_run_id, last_seen_run_id)
             VALUES ('MSG-0001', 0, 1, 'message', 1, 1, 1)",
            [],
        );
        assert!(dup.is_err());
        let orphan_chat = conn.execute(
            "INSERT INTO message (guid, chat_id, is_from_me, sent_at_ms, kind, parse_version,
                                  first_seen_run_id, last_seen_run_id)
             VALUES ('MSG-9', 999, 0, 1, 'message', 1, 1, 1)",
            [],
        );
        assert!(orphan_chat.is_err());
    }

    #[test]
    fn a_tapback_can_be_stored_before_or_without_its_target() {
        let conn = fresh();
        seed(&conn);
        // MSG-0004 targets MSG-GONE, which is not in the archive.
        let target_rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM message t JOIN message r ON r.target_guid = t.guid",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(target_rows, 0);
        // The target arriving later joins up without touching the tapback.
        conn.execute(
            "INSERT INTO message (guid, chat_id, is_from_me, sent_at_ms, kind, parse_version,
                                  first_seen_run_id, last_seen_run_id)
             VALUES ('MSG-GONE', 1, 0, 1, 'message', 1, 1, 1)",
            [],
        )
        .unwrap();
        let target_rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM message t JOIN message r ON r.target_guid = t.guid",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(target_rows, 1);
    }

    #[test]
    fn attachment_status_must_agree_with_blob() {
        let conn = fresh();
        seed(&conn);
        let stored_without_blob = conn.execute(
            "INSERT INTO attachment (guid, media_kind, copy_status, first_seen_run_id,
                                     last_checked_run_id)
             VALUES ('ATT-X', 'image', 'stored', 1, 1)",
            [],
        );
        assert!(stored_without_blob.is_err());
        let bad_hash = conn.execute(
            "INSERT INTO file_blob (sha256, size_bytes, stored_at_ms) VALUES ('XYZ', 1, 1)",
            [],
        );
        assert!(bad_hash.is_err());
    }

    #[test]
    fn missing_attachments_are_listed_and_heal() {
        let conn = fresh();
        seed(&conn);
        let missing: Vec<String> = conn
            .prepare("SELECT guid FROM v_attachment_problem")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(missing, vec!["ATT-0002"]);

        // The user downloads it from iCloud; the next sync stores it.
        conn.execute(
            "INSERT INTO file_blob (sha256, size_bytes, stored_at_ms)
             VALUES (replace(hex(zeroblob(32)), '0', 'b'), 9999, 2000)",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE attachment SET copy_status = 'stored', missing_detail = NULL,
                    blob_sha256 = replace(hex(zeroblob(32)), '0', 'b'), stored_bytes = 9999
             WHERE guid = 'ATT-0002'",
            [],
        )
        .unwrap();
        let left: i64 = conn
            .query_row("SELECT COUNT(*) FROM v_attachment_problem", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn full_text_search_finds_prefixes_and_snippets() {
        let conn = fresh();
        seed(&conn);
        let (id, snippet): (i64, String) = conn
            .query_row(
                "SELECT rowid, snippet(message_fts, 0, '[', ']', '...', 8)
                 FROM message_fts WHERE message_fts MATCH 'lunc*' AND rowid = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(id, 1);
        assert_eq!(snippet, "[lunch] at noon?");

        // Matches text that only appears in an attachment name or link title.
        let by_extras: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM message_fts WHERE message_fts MATCH 'extras:movie'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(by_extras, 1);

        // Diacritics fold.
        conn.execute(
            "INSERT INTO message_fts (rowid, body) VALUES (10, 'caf\u{e9} tomorrow')",
            [],
        )
        .unwrap();
        let folded: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM message_fts WHERE message_fts MATCH 'cafe'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(folded, 1);
    }

    #[test]
    fn fts_rows_update_when_a_message_is_edited() {
        let conn = fresh();
        seed(&conn);
        conn.execute("DELETE FROM message_fts WHERE rowid = 1", [])
            .unwrap();
        conn.execute(
            "INSERT INTO message_fts (rowid, body) VALUES (1, 'dinner at six?')",
            [],
        )
        .unwrap();
        let hits = |q: &str| -> i64 {
            conn.query_row(
                "SELECT COUNT(*) FROM message_fts WHERE message_fts MATCH ?1",
                [q],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(hits("lunch"), 1); // MSG-0003 still says lunch (menu title)
        assert_eq!(hits("dinner"), 1);
    }

    fn plan(conn: &Connection, sql: &str) -> String {
        conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap()
            .query_map([], |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .join(" | ")
    }

    #[test]
    fn the_main_queries_use_indexes() {
        let conn = fresh();
        seed(&conn);

        // Conversation timeline, newest page first.
        let timeline = "SELECT message_id FROM message
                        WHERE chat_id = 1 AND kind = 'message'
                        ORDER BY sent_at_ms DESC, message_id DESC LIMIT 50";
        let p = plan(&conn, timeline);
        assert!(p.contains("idx_message_chat_time"), "{p}");
        assert!(!p.contains("TEMP B-TREE"), "{p}");

        // Conversation list.
        let p = plan(
            &conn,
            "SELECT conversation_id FROM conversation ORDER BY last_message_at_ms DESC LIMIT 50",
        );
        assert!(p.contains("idx_conversation_recent"), "{p}");

        // Tapbacks and replies for a message, by guid.
        let p = plan(
            &conn,
            "SELECT 1 FROM message WHERE target_guid = 'MSG-0001'",
        );
        assert!(p.contains("idx_message_target"), "{p}");
        let p = plan(
            &conn,
            "SELECT 1 FROM message WHERE thread_originator_guid = 'MSG-0001'",
        );
        assert!(p.contains("idx_message_thread"), "{p}");

        // Photos in a conversation, newest first.
        let p = plan(
            &conn,
            "SELECT a.attachment_id FROM message m
               JOIN message_attachment ma ON ma.message_id = m.message_id
               JOIN attachment a ON a.attachment_id = ma.attachment_id
             WHERE m.chat_id = 1 AND a.media_kind = 'image'
             ORDER BY m.sent_at_ms DESC",
        );
        assert!(p.contains("idx_message_chat_time"), "{p}");

        // Count of things not safely copied.
        let p = plan(
            &conn,
            "SELECT COUNT(*) FROM attachment WHERE copy_status != 'stored'",
        );
        assert!(p.contains("idx_attachment_not_stored"), "{p}");

        // Links by site.
        let p = plan(
            &conn,
            "SELECT url FROM message_link WHERE host = 'example.com'",
        );
        assert!(p.contains("idx_message_link_host"), "{p}");
    }

    #[test]
    fn conversation_merges_two_services_and_one_person_has_many_handles() {
        let conn = fresh();
        seed(&conn);
        let chats: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM chat WHERE conversation_id = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(chats, 2);
        let handles: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM handle WHERE participant_id = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(handles, 2);
        // Same address on a new service is a new handle; the same pair is not.
        assert!(
            conn.execute(
                "INSERT INTO handle (address, service, participant_id)
                 VALUES ('+15550100', 'iMessage', 1)",
                [],
            )
            .is_err()
        );
    }

    #[test]
    fn raw_blobs_live_apart_and_go_with_their_message() {
        let conn = fresh();
        seed(&conn);
        conn.execute(
            "INSERT INTO message_raw (message_id, attributed_body, message_summary_info, payload_data)
             VALUES (1, x'0102', x'0304', NULL)",
            [],
        )
        .unwrap();
        conn.execute("DELETE FROM message WHERE message_id = 1", [])
            .unwrap();
        let left: i64 = conn
            .query_row("SELECT COUNT(*) FROM message_raw", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 0);
    }
}
