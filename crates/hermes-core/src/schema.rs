//! The Hermes database schema and its migrations.
//!
//! Design and reasoning: `docs/schema.md` (#8). The DDL lives in
//! `migrations/NNNN_*.sql`; this module applies it in order and tracks the
//! version in SQLite's `user_version`. Ingest (#9) is not here.

use std::{
    fs,
    io::{self, Read},
    path::Path,
};

use imessage_database::rusqlite::{self, Connection, TransactionBehavior};

/// Ordered, forward-only migrations. Entry `i` takes the database from
/// version `i` to `i + 1`. Never edit a released entry; add a new one.
pub const MIGRATIONS: &[&str] = &[
    include_str!("../migrations/0001_initial.sql"),
    include_str!("../migrations/0002_link_devices.sql"),
    include_str!("../migrations/0003_contacts.sql"),
    include_str!("../migrations/0004_message_details.sql"),
    include_str!("../migrations/0005_checks.sql"),
];

/// The version a database is at after every migration here has run.
pub const SCHEMA_VERSION: i64 = MIGRATIONS.len() as i64;

/// Stored in SQLite's `application_id` so we never migrate someone else's file.
/// ASCII "HRMS".
pub const APPLICATION_ID: i64 = 0x4852_4D53;

/// Why a database could not be opened as, or upgraded to, a Hermes archive.
#[derive(Debug)]
pub enum SchemaError {
    Sqlite(rusqlite::Error),
    Io(io::Error),
    /// The file was written by a newer Hermes. Don't touch it.
    NewerThanSupported {
        found: i64,
        supported: i64,
    },
    /// Made by an older Hermes, or never finished. Only when we may not
    /// upgrade it.
    OutOfDate,
    /// A SQLite database that isn't a Hermes archive, such as `chat.db`.
    NotHermes,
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
            Self::Io(err) => write!(f, "{err}"),
            Self::NewerThanSupported { found, supported } => write!(
                f,
                "archive is schema version {found}, this Hermes only knows up to {supported}"
            ),
            Self::OutOfDate => write!(
                f,
                "this archive needs an update first, which `hermes ingest` does"
            ),
            Self::NotHermes => write!(f, "this database is not a Hermes archive"),
        }
    }
}

impl std::error::Error for SchemaError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Sqlite(err) => Some(err),
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

/// Settings every Hermes connection needs. SQLite keeps these per connection,
/// so this must run on each one.
pub fn configure(conn: &Connection) -> Result<(), SchemaError> {
    conn.pragma_update(None, "foreign_keys", true)?;
    conn.pragma_update(None, "busy_timeout", 5000)?;
    // Overwrite deleted content, so unsent text doesn't linger in free pages.
    conn.pragma_update(None, "secure_delete", true)?;
    Ok(())
}

/// The version the database is at (0 for an empty file).
pub fn current_version(conn: &Connection) -> Result<i64, SchemaError> {
    Ok(conn.pragma_query_value(None, "user_version", |row| row.get(0))?)
}

/// The version of a database we may migrate, or why we may not touch it.
/// Call it inside a transaction, so every read sees the same state.
fn check(conn: &Connection) -> Result<i64, SchemaError> {
    let found = current_version(conn)?;
    let application_id: i64 = conn.pragma_query_value(None, "application_id", |row| row.get(0))?;
    if application_id != APPLICATION_ID {
        let objects: i64 =
            conn.query_row("SELECT COUNT(*) FROM sqlite_master", [], |row| row.get(0))?;
        if application_id != 0 || found != 0 || objects != 0 {
            return Err(SchemaError::NotHermes);
        }
    }
    if found > SCHEMA_VERSION {
        return Err(SchemaError::NewerThanSupported {
            found,
            supported: SCHEMA_VERSION,
        });
    }

    Ok(found)
}

/// Check that a file is a Hermes archive from its first bytes alone. SQLite may
/// have to finish or undo an interrupted write before it can read a file, which
/// we may only let it do to our own.
pub(crate) fn check_header(path: &Path) -> Result<(), SchemaError> {
    // https://www.sqlite.org/fileformat.html#the_database_header
    const LENGTH: u64 = 100;
    const APPLICATION_ID_AT: usize = 68;
    let mut header = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(LENGTH).read_to_end(&mut header))
        .map_err(SchemaError::Io)?;
    if header.is_empty() {
        return Err(SchemaError::OutOfDate);
    }
    let id = header.get(APPLICATION_ID_AT..APPLICATION_ID_AT + 4);
    if !header.starts_with(b"SQLite format 3\0")
        || id != Some(&(APPLICATION_ID as u32).to_be_bytes()[..])
    {
        return Err(SchemaError::NotHermes);
    }
    Ok(())
}

/// Check that a database can be read as it is, without upgrading it.
pub(crate) fn require_current(conn: &Connection) -> Result<(), SchemaError> {
    if check(conn)? < SCHEMA_VERSION {
        return Err(SchemaError::OutOfDate);
    }
    Ok(())
}

/// Bring the database up to [`SCHEMA_VERSION`].
///
/// Refuses anything that is neither empty nor already a Hermes archive. Each
/// step runs in one transaction with its version bump, so a failure leaves the
/// database at the last good version. Safe to run from two processes at once.
pub fn migrate(conn: &mut Connection) -> Result<(), SchemaError> {
    for (version, sql) in (1_i64..).zip(MIGRATIONS) {
        // Look before taking the write lock, so we never lock a file that isn't
        // ours and an up-to-date archive opens without waiting for a writer.
        if check(&*conn.transaction()?)? >= version {
            continue;
        }
        // Look again under the lock: another process may have just done this step.
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if check(&tx)? >= version {
            continue;
        }
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "application_id", APPLICATION_ID)?;
        tx.pragma_update(None, "user_version", version)?;
        tx.commit()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PHOTO: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const VIDEO: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn fresh() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        configure(&conn).unwrap();
        migrate(&mut conn).unwrap();
        conn
    }

    /// Fake rows only. Numbers, names and text here are made up.
    fn seeded() -> Connection {
        let conn = fresh();
        conn.execute_batch(&format!(
            r#"
            INSERT INTO source (source_id, kind, source_key) VALUES (1, 'mac', 'MAC-A');
            INSERT INTO ingest_run (run_id, source_id, source_as_of_ms, kind, status, started_at_ms,
                                    imessage_database_version, source_columns)
                VALUES (1, 1, 900, 'ingest', 'complete', 1000, '5.0.1',
                        '{{"message": ["guid", "date"]}}');
            INSERT INTO participant (participant_id, created_run_id) VALUES (1, 1), (2, 1);
            INSERT INTO handle (handle_id, address, service, participant_id) VALUES
                (1, '+15550100', 'iMessage', 1),
                (2, '+15550100', 'SMS', 1),
                (3, 'sam@example.com', 'iMessage', 2);

            INSERT INTO chat_raw (guid, captured_run_id, parse_version, row_json, links_json) VALUES
                ('iMessage;-;+15550100', 1, 1, '{{}}',
                 '{{"handles": [["+15550100", "iMessage"]], "linked_chats": ["SMS;-;+15550100"]}}'),
                ('SMS;-;+15550100', 1, 1, '{{}}',
                 '{{"handles": [["+15550100", "SMS"]], "linked_chats": ["iMessage;-;+15550100"]}}');
            INSERT INTO chat_source SELECT guid, 1, 'present', 1, 1 FROM chat_raw;
            INSERT INTO conversation (conversation_id) VALUES (1);
            INSERT INTO chat (chat_id, guid, chat_identifier, service, conversation_id) VALUES
                (1, 'iMessage;-;+15550100', '+15550100', 'iMessage', 1),
                (2, 'SMS;-;+15550100', '+15550100', 'SMS', 1);
            UPDATE conversation SET representative_chat_id = 1;
            INSERT INTO chat_link VALUES (1, 2);
            INSERT INTO chat_participant (chat_id, handle_id) VALUES (1, 1), (2, 2);

            INSERT INTO message_raw (guid, captured_run_id, parse_version, handle_id, row_json) VALUES
                ('MSG-1', 1, 1, 1, '{{"guid": "MSG-1"}}'),
                ('MSG-2', 1, 1, 2, '{{"guid": "MSG-2"}}'),
                ('MSG-3', 1, 1, NULL, '{{"guid": "MSG-3"}}'),
                ('TAP-1', 1, 1, 1, '{{"guid": "TAP-1"}}');
            INSERT INTO message_source
                SELECT guid, 1, iif(guid = 'MSG-3', 'gone', 'present'), NULL, 1, 1 FROM message_raw;
            INSERT INTO message_chat_raw VALUES
                ('MSG-1', 'iMessage;-;+15550100'),
                ('MSG-2', 'SMS;-;+15550100'),
                ('MSG-3', 'iMessage;-;+15550100'),
                ('TAP-1', 'iMessage;-;+15550100');
            INSERT INTO message (message_id, guid, chat_id, handle_id, is_from_me, sent_at_ms,
                                 kind, text) VALUES
                (1, 'MSG-1', 1, 1, 0, 1000, 'message', 'lunch at noon?'),
                (2, 'MSG-2', 2, 2, 0, 2000, 'message', 'see the photo 🎉'),
                (3, 'MSG-3', 1, NULL, 1, 3000, 'message', 'https://example.com/menu');
            INSERT INTO message_part (message_id, part_index, kind, text) VALUES
                (1, 0, 'text', 'lunch at noon?'),
                (2, 0, 'attachment', NULL),
                (2, 1, 'text', 'see the photo 🎉');
            INSERT INTO message_link (message_id, url, host, title)
                VALUES (3, 'https://example.com/menu', 'example.com', 'Lunch menu');
            -- Reacts to a message the source no longer had.
            INSERT INTO reaction (guid, chat_id, target_guid, handle_id, is_from_me, kind,
                                  is_removal, reacted_at_ms)
                VALUES ('TAP-1', 1, 'MSG-OLD', 1, 0, 'loved', 0, 4000);

            INSERT INTO file_blob VALUES ('{PHOTO}', 'heic', 12, 1000);
            INSERT INTO attachment_raw (guid, captured_run_id, parse_version, row_json) VALUES
                ('ATT-1', 1, 1, '{{}}'),
                ('ATT-2', 1, 1, '{{}}');
            INSERT INTO attachment_source SELECT guid, 1, 'present', 1, 1 FROM attachment_raw;
            INSERT INTO attachment (attachment_id, guid, transfer_name, media_kind, copy_status,
                                    missing_detail, blob_sha256, last_checked_run_id) VALUES
                (1, 'ATT-1', 'photo.heic', 'image', 'stored', NULL, '{PHOTO}', 1),
                (2, 'ATT-2', 'movie.mov', 'video', 'missing', 'file not on disk', NULL, 1);
            INSERT INTO message_attachment VALUES (2, 1, 0), (2, 2, NULL);
            INSERT INTO message_attachment_raw VALUES ('MSG-2', 'ATT-1', 0), ('MSG-2', 'ATT-2', 1);

            INSERT INTO message_fts (rowid, body, extras) VALUES
                (1, 'lunch at noon?', NULL),
                (2, 'see the photo 🎉', 'photo.heic movie.mov'),
                (3, 'https://example.com/menu', 'Lunch menu');
            "#
        ))
        .unwrap();
        conn
    }

    fn count(conn: &Connection, sql: &str) -> i64 {
        conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn hits(conn: &Connection, query: &str) -> Vec<i64> {
        conn.prepare("SELECT rowid FROM message_fts WHERE message_fts MATCH ?1 ORDER BY rowid")
            .unwrap()
            .query_map([query], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn assert_rejected(conn: &Connection, sql: &str) {
        let err = conn.execute(sql, []).expect_err(sql);
        assert_eq!(
            err.sqlite_error_code(),
            Some(rusqlite::ErrorCode::ConstraintViolation),
            "{sql}: {err}"
        );
    }

    #[test]
    fn migrates_an_empty_database_and_is_repeatable() {
        let mut conn = fresh();
        assert_eq!(current_version(&conn).unwrap(), SCHEMA_VERSION);
        migrate(&mut conn).unwrap();
        assert_eq!(current_version(&conn).unwrap(), SCHEMA_VERSION);
    }

    /// Archives from before #37 exist, so this one step is worth checking.
    #[test]
    fn upgrades_an_archive_with_attachments_in_it() {
        let mut conn = Connection::open_in_memory().unwrap();
        configure(&conn).unwrap();
        conn.execute_batch(MIGRATIONS[0]).unwrap();
        conn.pragma_update(None, "application_id", APPLICATION_ID)
            .unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();
        conn.execute_batch(
            "INSERT INTO source VALUES (1, 'mac', 'A');
             INSERT INTO ingest_run (run_id, source_id, source_as_of_ms, kind, status,
                                     started_at_ms, imessage_database_version, source_columns)
                 VALUES (1, 1, 900, 'ingest', 'complete', 1000, '5.0.1', '{}');
             INSERT INTO attachment_raw (guid, captured_run_id, parse_version, row_json)
                 VALUES ('A', 1, 1, '{}'), ('B', 1, 1, '{}');
             INSERT INTO attachment (guid, media_kind, copy_status, last_checked_run_id)
                 VALUES ('A', 'image', 'missing', 1), ('B', 'image', 'missing', 1);",
        )
        .unwrap();
        migrate(&mut conn).unwrap();
        assert_eq!(current_version(&conn).unwrap(), SCHEMA_VERSION);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM attachment"), 2);
        assert_eq!(count(&conn, "SELECT COUNT(same_as) FROM attachment"), 0);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM v_attachment_problem"), 2);
        assert_rejected(&conn, "UPDATE attachment SET same_as = 2 WHERE guid = 'A'");
    }

    #[test]
    fn refuses_a_newer_archive() {
        let mut conn = fresh();
        conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .unwrap();
        assert!(matches!(
            migrate(&mut conn),
            Err(SchemaError::NewerThanSupported { .. })
        ));
    }

    /// `chat.db` sets no `application_id`, so an id check alone would let us
    /// write to it.
    #[test]
    fn refuses_and_does_not_touch_a_database_that_is_not_ours() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE message (ROWID INTEGER PRIMARY KEY, guid TEXT)")
            .unwrap();
        assert!(matches!(migrate(&mut conn), Err(SchemaError::NotHermes)));
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sqlite_master"), 1);

        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "application_id", 42).unwrap();
        assert!(matches!(migrate(&mut conn), Err(SchemaError::NotHermes)));
    }

    /// The app and a background sync can open a new archive at the same moment.
    #[test]
    fn concurrent_migrations_both_succeed() {
        for _ in 0..20 {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("hermes.db");
            let start = std::sync::Barrier::new(4);
            std::thread::scope(|scope| {
                for _ in 0..4 {
                    scope.spawn(|| {
                        let mut conn = Connection::open(&path).unwrap();
                        configure(&conn).unwrap();
                        start.wait();
                        migrate(&mut conn).unwrap();
                        assert_eq!(current_version(&conn).unwrap(), SCHEMA_VERSION);
                    });
                }
            });
        }
    }

    #[test]
    fn fake_data_loads_consistently() {
        let conn = seeded();
        assert_eq!(
            count(&conn, "SELECT COUNT(*) FROM pragma_foreign_key_check"),
            0
        );
        let ok: String = conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ok, "ok");
    }

    #[test]
    fn constraints_reject_bad_rows() {
        let conn = seeded();
        for sql in [
            // Same guid twice.
            "INSERT INTO message (guid, is_from_me, sent_at_ms, kind) VALUES ('MSG-1', 0, 1, 'message')",
            // A message without its raw row.
            "INSERT INTO message (guid, is_from_me, sent_at_ms, kind) VALUES ('MSG-9', 0, 1, 'message')",
            // Raw rows must be JSON.
            "UPDATE message_raw SET row_json = 'not json' WHERE guid = 'MSG-1'",
            // Same address and service twice.
            "INSERT INTO handle (address, service, participant_id) VALUES ('+15550100', 'SMS', 1)",
            // The oldest id survives a merge.
            "UPDATE participant SET merged_into = 2 WHERE participant_id = 1",
            // "Stored" without a file.
            "UPDATE attachment SET copy_status = 'stored' WHERE guid = 'ATT-2'",
            // Not a hash, and an extension that could escape the folder.
            "INSERT INTO file_blob VALUES ('XYZ', NULL, 1, 1)",
            "UPDATE file_blob SET extension = '../x'",
            // The same device twice, and a run that names no source.
            "INSERT INTO source (kind, source_key) VALUES ('mac', 'MAC-A')",
            "INSERT INTO ingest_run (source_as_of_ms, kind, status, started_at_ms,
                                     imessage_database_version, source_columns)
             VALUES (1, 'sync', 'running', 1, '5.0.1', '{}')",
            // Sources that don't exist.
            "INSERT INTO ingest_run (source_id, source_as_of_ms, kind, status, started_at_ms,
                                     imessage_database_version, source_columns)
             VALUES (99, 1, 'sync', 'running', 1, '5.0.1', '{}')",
            "UPDATE message_source SET source_id = 99",
            "UPDATE chat_source SET source_id = 99",
            "UPDATE attachment_source SET source_id = 99",
            // Two answers from one source about one row.
            "INSERT INTO chat_source VALUES ('SMS;-;+15550100', 1, 'gone', 1, 1)",
            "INSERT INTO attachment_source VALUES ('ATT-1', 1, 'gone', 1, 1)",
            "INSERT INTO message_source VALUES ('MSG-1', 1, 'gone', NULL, 1, 1)",
            // An unsent bubble can't keep its text.
            "UPDATE message_part SET kind = 'unsent' WHERE message_id = 1",
        ] {
            assert_rejected(&conn, sql);
        }
    }

    /// Reading all of one source must say nothing about the others.
    #[test]
    fn a_message_can_be_gone_from_one_source_and_present_in_another() {
        let conn = seeded();
        conn.execute_batch(
            "INSERT INTO source (source_id, kind, source_key)
                 VALUES (2, 'iphone_backup', 'PHONE-A'), (3, 'iphone_backup', 'PHONE-B');
             INSERT INTO ingest_run (run_id, source_id, source_as_of_ms, kind, status,
                                     started_at_ms, imessage_database_version, source_columns)
                 VALUES (2, 2, 2000, 'ingest', 'complete', 2100, '5.0.1', '{}'),
                        (3, 1, 3000, 'sync', 'complete', 3100, '5.0.1', '{}');
             -- Only the phone has this one.
             INSERT INTO message_raw (guid, captured_run_id, parse_version, row_json)
                 VALUES ('MSG-PHONE', 2, 1, '{}');
             INSERT INTO message_source VALUES
                 ('MSG-1', 2, 'present', NULL, 2, 2), ('MSG-3', 2, 'present', NULL, 2, 2),
                 ('MSG-PHONE', 2, 'present', NULL, 2, 2);
             -- A full sync of the Mac that finds only MSG-2.
             UPDATE message_source SET last_seen_run_id = 3
                 WHERE source_id = 1 AND message_guid = 'MSG-2';
             UPDATE message_source SET source_state = 'gone'
                 WHERE source_id = 1 AND last_seen_run_id < 3;",
        )
        .unwrap();
        let in_source = |state: &str, source: i64| -> Vec<String> {
            conn.prepare(
                "SELECT message_guid FROM message_source
                 WHERE source_state = ?1 AND source_id = ?2 ORDER BY message_guid",
            )
            .unwrap()
            .query_map(rusqlite::params![state, source], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
        };
        assert_eq!(in_source("gone", 1), ["MSG-1", "MSG-3", "TAP-1"]);
        assert_eq!(in_source("present", 1), ["MSG-2"]);
        assert_eq!(in_source("present", 2), ["MSG-1", "MSG-3", "MSG-PHONE"]);
        assert!(in_source("gone", 2).is_empty());
    }

    #[test]
    fn an_unparseable_row_is_kept_and_findable() {
        let conn = seeded();
        conn.execute(
            r#"INSERT INTO message_raw (guid, captured_run_id, parse_version, parse_error, row_json)
               VALUES ('MSG-BAD', 1, 1, 'date: expected integer', '{"date": "?"}')"#,
            [],
        )
        .unwrap();
        assert_eq!(
            count(
                &conn,
                "SELECT COUNT(*) FROM message_raw WHERE parse_error IS NOT NULL"
            ),
            1
        );
    }

    /// Neither the message nor one of its chats parsed. Everything needed to
    /// put them back together must already be saved.
    #[test]
    fn links_survive_rows_that_do_not_parse() {
        let conn = seeded();
        conn.execute_batch(
            r#"INSERT INTO chat_raw (guid, captured_run_id, parse_version, parse_error, row_json, links_json)
                   VALUES ('CHAT-BAD', 1, 1, 'chat_identifier: missing', '{}',
                           '{"handles": [["sam@example.com", "iMessage"]], "linked_chats": []}');
               INSERT INTO message_raw (guid, captured_run_id, parse_version, parse_error, row_json)
                   VALUES ('MSG-BAD', 1, 1, 'date: expected integer', '{}');
               INSERT INTO message_chat_raw VALUES
                   ('MSG-BAD', 'CHAT-BAD'), ('MSG-BAD', 'SMS;-;+15550100');
               INSERT INTO message_attachment_raw VALUES ('MSG-BAD', 'ATT-1', 0);"#,
        )
        .unwrap();
        for (sql, expected) in [
            (
                "SELECT COUNT(*) FROM message_chat_raw WHERE message_guid = 'MSG-BAD'",
                2,
            ),
            (
                "SELECT COUNT(*) FROM message_attachment_raw WHERE message_guid = 'MSG-BAD'",
                1,
            ),
            (
                "SELECT COUNT(*) FROM chat_raw c, json_each(c.links_json, '$.handles') j
                 JOIN handle h ON h.address = j.value ->> 0 AND h.service = j.value ->> 1
                 WHERE c.guid = 'CHAT-BAD'",
                1,
            ),
        ] {
            assert_eq!(count(&conn, sql), expected, "{sql}");
        }
    }

    #[test]
    fn a_reaction_can_arrive_before_its_target() {
        let conn = seeded();
        let joined = "SELECT COUNT(*) FROM reaction r JOIN message m ON m.guid = r.target_guid";
        assert_eq!(count(&conn, joined), 0);
        conn.execute_batch(
            "INSERT INTO message_raw (guid, captured_run_id, parse_version, row_json)
                 VALUES ('MSG-OLD', 1, 1, '{}');
             INSERT INTO message (guid, is_from_me, sent_at_ms, kind)
                 VALUES ('MSG-OLD', 1, 1, 'message');",
        )
        .unwrap();
        assert_eq!(count(&conn, joined), 1);
    }

    #[test]
    fn missing_attachments_heal() {
        let conn = seeded();
        let problems = "SELECT COUNT(*) FROM v_attachment_problem";
        assert_eq!(count(&conn, problems), 1);
        conn.execute_batch(&format!(
            "INSERT INTO file_blob VALUES ('{VIDEO}', 'mov', 99, 2000);
             UPDATE attachment SET copy_status = 'stored', missing_detail = NULL,
                    blob_sha256 = '{VIDEO}' WHERE guid = 'ATT-2';"
        ))
        .unwrap();
        assert_eq!(count(&conn, problems), 0);
    }

    #[test]
    fn an_unparsed_attachment_is_a_problem() {
        let conn = seeded();
        conn.execute(
            "INSERT INTO attachment_raw (guid, captured_run_id, parse_version, parse_error, row_json)
             VALUES ('ATT-BAD', 1, 1, 'total_bytes: expected integer', '{}')",
            [],
        )
        .unwrap();
        let (detail, run): (String, i64) = conn
            .query_row(
                "SELECT missing_detail, last_checked_run_id FROM v_attachment_problem
                 WHERE guid = 'ATT-BAD' AND copy_status = 'unparsed'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(run, 1);
        assert_eq!(detail, "total_bytes: expected integer");
    }

    #[test]
    fn a_file_is_unreferenced_only_when_nothing_uses_it() {
        let conn = seeded();
        let stray = "SELECT COUNT(*) FROM v_unreferenced_blob";
        assert_eq!(count(&conn, stray), 0);
        conn.execute_batch(
            "DELETE FROM message_attachment WHERE attachment_id = 1;
             DELETE FROM attachment WHERE attachment_id = 1;",
        )
        .unwrap();
        assert_eq!(count(&conn, stray), 1);
    }

    #[test]
    fn search_finds_words_prefixes_accents_and_emoji() {
        let conn = seeded();
        assert_eq!(hits(&conn, "lunc*"), [1, 3]);
        assert_eq!(hits(&conn, "extras:movie"), [2]);
        assert_eq!(hits(&conn, "\"🎉\""), [2]);
        // Emoji are word characters, so runs and skin tones need a prefix query.
        conn.execute(
            "INSERT INTO message_fts (rowid, body) VALUES (11, 'congrats 🎉🎉'), (12, 'ok 👍🏽')",
            [],
        )
        .unwrap();
        assert_eq!(hits(&conn, "\"🎉\""), [2]);
        assert_eq!(hits(&conn, "\"🎉\"*"), [2, 11]);
        assert_eq!(hits(&conn, "\"👍\"*"), [12]);
        conn.execute(
            "INSERT INTO message_fts (rowid, body) VALUES (10, 'café')",
            [],
        )
        .unwrap();
        assert_eq!(hits(&conn, "cafe"), [10]);
        let snippet: String = conn
            .query_row(
                "SELECT snippet(message_fts, 0, '[', ']', '...', 8)
                 FROM message_fts WHERE message_fts MATCH 'noon'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(snippet, "lunch at [noon]?");
    }

    /// The promise behind "unsent content is removed": the bytes leave the
    /// file, not just the query results.
    #[test]
    fn unsent_text_leaves_the_database_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hermes.db");
        let secret = "zyxwvsecret";
        let contains = || {
            std::fs::read(&path)
                .unwrap()
                .windows(secret.len())
                .any(|w| w == secret.as_bytes())
        };

        let mut conn = Connection::open(&path).unwrap();
        configure(&conn).unwrap();
        migrate(&mut conn).unwrap();
        conn.execute_batch(&format!(
            r#"INSERT INTO source (source_id, kind, source_key) VALUES (1, 'mac', 'MAC-A');
               INSERT INTO ingest_run (run_id, source_id, source_as_of_ms, kind, status,
                                       started_at_ms, imessage_database_version, source_columns)
                   VALUES (1, 1, 1, 'sync', 'complete', 1, '5.0.1', '{{}}');
               INSERT INTO message_raw (guid, captured_run_id, parse_version, row_json, attributed_body)
                   VALUES ('M', 1, 1, '{{"text": "{secret}"}}',
                           CAST('{secret}' AS BLOB));
               INSERT INTO message (message_id, guid, is_from_me, sent_at_ms, kind, text)
                   VALUES (1, 'M', 0, 1, 'message', '{secret}');
               INSERT INTO message_part (message_id, part_index, kind, text)
                   VALUES (1, 0, 'text', '{secret}');
               INSERT INTO message_revision VALUES (1, 0, 0, NULL, '{secret} v0');
               INSERT INTO message_fts (rowid, body) VALUES (1, '{secret}');"#
        ))
        .unwrap();
        assert!(contains());

        conn.execute_batch(
            r#"BEGIN;
               UPDATE message_raw SET row_json = '{"text": null}', attributed_body = NULL;
               UPDATE message SET text = NULL, is_unsent = 1;
               DELETE FROM message_revision;
               UPDATE message_part SET kind = 'unsent', text = NULL;
               DELETE FROM message_fts WHERE rowid = 1;
               COMMIT;"#,
        )
        .unwrap();
        assert!(!contains());
    }

    #[test]
    fn the_main_queries_use_indexes() {
        let conn = seeded();
        for (expected, sql) in [
            (
                "idx_message_chat_time",
                "SELECT text FROM message WHERE chat_id = 1
                 ORDER BY sent_at_ms DESC, message_id DESC LIMIT 50",
            ),
            // A merged conversation: one ordered query per chat, merged. With
            // `chat_id IN (1, 2)` SQLite would sort every message instead.
            (
                "MERGE (UNION ALL)",
                "SELECT message_id, sent_at_ms, text FROM message WHERE chat_id = 1
                 UNION ALL
                 SELECT message_id, sent_at_ms, text FROM message WHERE chat_id = 2
                 ORDER BY sent_at_ms DESC, message_id DESC LIMIT 50",
            ),
            (
                "idx_conversation_recent",
                "SELECT display_name FROM conversation WHERE merged_into IS NULL
                 ORDER BY last_message_at_ms DESC LIMIT 50",
            ),
            (
                "idx_message_handle",
                "SELECT text FROM message WHERE handle_id = 1 ORDER BY sent_at_ms DESC",
            ),
            (
                "idx_reaction_target",
                "SELECT kind FROM reaction WHERE target_guid = 'MSG-1'",
            ),
            (
                "idx_message_reply",
                "SELECT text FROM message WHERE reply_to_guid = 'MSG-1'",
            ),
            (
                "idx_attachment_not_stored",
                "SELECT COUNT(*) FROM attachment WHERE copy_status != 'stored'",
            ),
            (
                "idx_message_link_host",
                "SELECT url FROM message_link WHERE host = 'example.com'",
            ),
            (
                "idx_message_source_not_present",
                "SELECT message_guid FROM message_source
                 WHERE source_id = 1 AND source_state != 'present'",
            ),
            (
                "idx_message_raw_failed",
                "SELECT guid FROM message_raw WHERE parse_error IS NOT NULL",
            ),
        ] {
            let plan = conn
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap()
                .query_map([], |r| r.get::<_, String>(3))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
                .join(" | ");
            assert!(plan.contains(expected), "{sql}: {plan}");
            assert!(!plan.contains("TEMP B-TREE"), "{sql}: {plan}");
        }
    }
}
