//! Tests against databases shaped like Apple's, with made-up rows only.

use std::io::Cursor;

use imessage_database::plist::{Dictionary, Value};

use super::*;
use crate::contacts::tests::{FakeCard, write};

// Message bodies in Apple's `typedstream` format, made with `NSArchiver` from
// invented text.
/// A photo in one bubble, then "menu: https://example.com/menu" in another.
pub(crate) const PHOTO_AND_LINK: &str = "\
    040b73747265616d747970656481e803840140848484194e534d757461626c654174747269627574656453747269\
    6e67008484124e5341747472696275746564537472696e67008484084e534f626a6563740085928484840f4e534d\
    757461626c65537472696e67018484084e53537472696e67019584012b21efbfbc6d656e753a2068747470733a2f\
    2f6578616d706c652e636f6d2f6d656e7586840269490101928484840c4e5344696374696f6e6172790095840169\
    0292849898225f5f6b494d46696c655472616e73666572475549444174747269627574654e616d65869284989809\
    4154542d50484f544f86928498981d5f5f6b494d4d657373616765506172744174747269627574654e616d658692\
    848484084e534e756d626572008484074e5356616c7565009584012a848401719f00868699020692849a9b019284\
    98981d5f5f6b494d4d657373616765506172744174747269627574654e616d658692849f9ea19f01868699031892\
    849a9b0292849898165f5f6b494d4c696e6b4174747269627574654e616d658692848484054e5355524c00958401\
    6300928498981868747470733a2f2f6578616d706c652e636f6d2f6d656e758686928498981d5f5f6b494d4d6573\
    73616765506172744174747269627574654e616d658692a48686";
/// What is left of [`PHOTO_AND_LINK`] when the photo is unsent.
pub(crate) const TEXT_ONLY: &str = "\
    040b73747265616d747970656481e803840140848484194e534d757461626c654174747269627574656453747269\
    6e67008484124e5341747472696275746564537472696e67008484084e534f626a6563740085928484840f4e534d\
    757461626c65537472696e67018484084e53537472696e67019584012b066d656e753a2086840269490106928484\
    840c4e5344696374696f6e617279009584016901928498981d5f5f6b494d4d657373616765506172744174747269\
    627574654e616d658692848484084e534e756d626572008484074e5356616c7565009584012a848401719f018686\
    86";
/// "🎉 Hey Sam, big news", two custom emoji, then "see x.y". It mentions Sam, "big"
/// is bold and italic, "news" is animated, and "x.y" is a link.
pub(crate) const STYLED: &str = "\
    040b73747265616d747970656481e803840140848484194e534d757461626c6541747472696275746564537472696e67\
    008484124e5341747472696275746564537472696e67008484084e534f626a6563740085928484840f4e534d75746162\
    6c65537472696e67018484084e53537472696e67019584012b25f09f8e89204865792053616d2c20626967206e657773\
    20efbfbcefbfbc2073656520782e7986840269490107928484840c4e5344696374696f6e617279009584016901928498\
    981d5f5f6b494d4d657373616765506172744174747269627574654e616d658692848484084e534e756d626572008484\
    074e5356616c7565009584012a849b9b00868699020392849a9b02928498981c5f5f6b494d4d656e74696f6e436f6e66\
    69726d65644d656e74696f6e8692849898092b313535353031303086929b929c8699010299030392849a9b03929b929c\
    928498981c5f5f6b494d546578744974616c69634174747269627574654e616d658692849d9e9f9b0186928498981a5f\
    5f6b494d54657874426f6c644174747269627574654e616d658692a58699010199040492849a9b02928498981c5f5f6b\
    494d546578744566666563744174747269627574654e616d658692849d9e9f9b0586929b929c8699010199050192849a\
    9b03929b929c92849898225f5f6b494d46696c655472616e73666572475549444174747269627574654e616d65869284\
    98980a4154542d454d4f4a493186928498981c5f5f6b494d456d6f6a69496d6167654174747269627574654e616d6586\
    92a58699060192849a9b03929b929c92ab928498980a4154542d454d4f4a49328692ad92a58699010599070392849a9b\
    0292849898165f5f6b494d4c696e6b4174747269627574654e616d658692848484054e5355524c009584016300928498\
    980b68747470733a2f2f782e798686929b929c8686";
pub(crate) const FIRST: &str = "\
    040b73747265616d747970656481e803840140848484194e534d757461626c654174747269627574656453747269\
    6e67008484124e5341747472696275746564537472696e67008484084e534f626a6563740085928484840f4e534d\
    757461626c65537472696e67018484084e53537472696e67019584012b0e6c756e6368206174206e6e6f6e3f8684\
    026949010e928484840c4e5344696374696f6e617279009584016901928498981d5f5f6b494d4d65737361676550\
    6172744174747269627574654e616d658692848484084e534e756d626572008484074e5356616c7565009584012a\
    848401719f00868686";
const SECOND: &str = "\
    040b73747265616d747970656481e803840140848484194e534d757461626c654174747269627574656453747269\
    6e67008484124e5341747472696275746564537472696e67008484084e534f626a6563740085928484840f4e534d\
    757461626c65537472696e67018484084e53537472696e67019584012b0e6c756e6368206174206e6f6f6e3f8684\
    026949010e928484840c4e5344696374696f6e617279009584016901928498981d5f5f6b494d4d65737361676550\
    6172744174747269627574654e616d658692848484084e534e756d626572008484074e5356616c7565009584012a\
    848401719f00868686";

/// Apple's guids are 36 characters, and the crate counts on it.
pub(crate) fn guid(name: &str) -> String {
    format!("00000000-0000-0000-0000-{name:0>12}")
}

pub(crate) fn bytes(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
        .collect()
}

/// What Apple keeps about edits: `parts` bubbles, the texts one of them has had,
/// and the bubbles that were unsent.
pub(crate) fn edit_summary(parts: usize, edited: &[(i64, &str)], unsent: &[i64]) -> Vec<u8> {
    let mut otr = Dictionary::new();
    for part in 0..parts {
        otr.insert(part.to_string(), Value::Dictionary(Dictionary::new()));
    }
    let mut root = Dictionary::new();
    root.insert("otr".into(), Value::Dictionary(otr));
    if !edited.is_empty() {
        let events = edited.iter().map(|(date, body)| {
            let mut event = Dictionary::new();
            event.insert("d".into(), Value::Real(*date as f64));
            event.insert("t".into(), Value::Data(bytes(body)));
            Value::Dictionary(event)
        });
        let mut ec = Dictionary::new();
        ec.insert("0".into(), Value::Array(events.collect()));
        root.insert("ec".into(), Value::Dictionary(ec));
    }
    if !unsent.is_empty() {
        let unsent = unsent.iter().map(|part| (*part).into()).collect();
        root.insert("rp".into(), Value::Array(unsent));
    }
    let mut out = Cursor::new(Vec::new());
    Value::Dictionary(root).to_writer_binary(&mut out).unwrap();
    out.into_inner()
}

/// Nanoseconds since 2001, like Apple's dates. `n` is in seconds.
pub(crate) fn date(n: i64) -> i64 {
    (700_000_000 + n) * 1_000_000_000
}

/// The same moment as we store it.
pub(crate) fn ms(n: i64) -> i64 {
    (978_307_200 + 700_000_000 + n) * 1000
}

/// A fake `chat.db` and an archive to read it into.
pub(crate) struct World {
    pub(crate) dir: tempfile::TempDir,
    pub(crate) apple: Connection,
    pub(crate) archive: Archive,
    /// Where the fake attachment files are. Never this Mac's own.
    pub(crate) root: Root<'static>,
    /// A fake Contacts folder. Never this Mac's own.
    pub(crate) contacts: Option<PathBuf>,
}

impl World {
    /// Two threads with one person, over iMessage and SMS, and a group.
    pub(crate) fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let apple = Connection::open(dir.path().join("apple.db")).unwrap();
        apple
            .execute_batch(
                "CREATE TABLE handle (ROWID INTEGER PRIMARY KEY, id TEXT, country TEXT,
                                      service TEXT, person_centric_id TEXT);
                 CREATE TABLE chat (ROWID INTEGER PRIMARY KEY, guid TEXT UNIQUE, style INTEGER,
                                    chat_identifier TEXT, service_name TEXT, display_name TEXT,
                                    is_filtered INTEGER, properties BLOB);
                 CREATE TABLE message (
                     ROWID INTEGER PRIMARY KEY, guid TEXT UNIQUE, text TEXT, attributedBody BLOB,
                     message_summary_info BLOB, payload_data BLOB, service TEXT,
                     handle_id INTEGER DEFAULT 0, other_handle INTEGER DEFAULT 0, subject TEXT,
                     date INTEGER, date_read INTEGER DEFAULT 0, date_delivered INTEGER DEFAULT 0,
                     date_edited INTEGER DEFAULT 0, is_from_me INTEGER DEFAULT 0,
                     is_read INTEGER DEFAULT 0, item_type INTEGER DEFAULT 0,
                     group_title TEXT, group_action_type INTEGER DEFAULT 0,
                     associated_message_guid TEXT, associated_message_type INTEGER DEFAULT 0,
                     associated_message_emoji TEXT, balloon_bundle_id TEXT,
                     thread_originator_guid TEXT, thread_originator_part TEXT,
                     expressive_send_style_id TEXT, error INTEGER DEFAULT 0,
                     share_status INTEGER DEFAULT 0, from_the_future INTEGER);
                 CREATE TABLE attachment (
                     ROWID INTEGER PRIMARY KEY, guid TEXT, filename TEXT, uti TEXT, mime_type TEXT,
                     transfer_name TEXT, total_bytes INTEGER DEFAULT 0,
                     is_sticker INTEGER DEFAULT 0, hide_attachment INTEGER DEFAULT 0,
                     user_info BLOB, sticker_user_info BLOB, attribution_info BLOB,
                     emoji_image_short_description TEXT);
                 CREATE TABLE chat_message_join (chat_id INTEGER, message_id INTEGER);
                 CREATE TABLE chat_handle_join (chat_id INTEGER, handle_id INTEGER);
                 CREATE TABLE message_attachment_join (message_id INTEGER, attachment_id INTEGER);
                 CREATE TABLE chat_recoverable_message_join (chat_id INTEGER, message_id INTEGER);
                 CREATE TABLE chat_lookup (identifier TEXT, domain TEXT, chat INTEGER);

                 INSERT INTO handle (ROWID, id, service) VALUES
                     (1, '+15550100', 'iMessage'), (2, '+15550100', 'SMS'),
                     (3, 'sam@example.com', 'iMessage');
                 INSERT INTO chat (ROWID, guid, style, chat_identifier, service_name, display_name)
                     VALUES (1, 'iMessage;-;+15550100', 45, '+15550100', 'iMessage', ''),
                            (2, 'SMS;-;+15550100', 45, '+15550100', 'SMS', ''),
                            (3, 'iMessage;+;chat1', 43, 'chat1', 'iMessage', 'Lunch club');
                 INSERT INTO chat_handle_join VALUES (1, 1), (2, 2), (3, 1), (3, 3);",
            )
            .unwrap();
        let folder = dir.path().join("archive");
        fs::create_dir(&folder).unwrap();
        let archive = Archive::open(&folder).unwrap();
        let messages = dir.path().join("Messages");
        fs::create_dir_all(messages.join("Attachments")).unwrap();
        let root = Root::In(messages.to_str().unwrap().to_owned());
        Self {
            dir,
            apple,
            archive,
            root,
            contacts: None,
        }
    }

    /// Fill in the fake Contacts.
    pub(crate) fn cards(&mut self, cards: &[FakeCard<'_>]) {
        let folder = self.dir.path().join("AddressBook");
        write(&folder, &[cards]);
        self.contacts = Some(folder);
    }

    pub(crate) fn apple(&self, sql: &str) {
        self.apple.execute_batch(sql).unwrap();
    }

    /// Add a message with plain text to a chat, from handle 1.
    pub(crate) fn message(&self, name: &str, chat: i64, at: i64, text: &str) {
        self.apple
            .execute(
                "INSERT INTO message (guid, text, service, handle_id, date)
                 VALUES (?1, ?2, 'iMessage', 1, ?3)",
                params![guid(name), text, date(at)],
            )
            .unwrap();
        self.apple
            .execute(
                "INSERT INTO chat_message_join VALUES (?1, last_insert_rowid())",
                [chat],
            )
            .unwrap();
    }

    /// Put a file in the fake Attachments folder.
    pub(crate) fn file(&self, name: &str, content: &str) -> PathBuf {
        let path = self.dir.path().join("Messages/Attachments").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
        path
    }

    /// Add an attachment that belongs to no message.
    pub(crate) fn attachment(&self, guid: &str, path: &str) {
        self.apple
            .execute(
                "INSERT INTO attachment (guid, filename, total_bytes)
                 VALUES (?1, '~/Library/Messages/Attachments/' || ?2, 5)",
                [guid, path],
            )
            .unwrap();
    }

    /// Paths of the files in the archive, in its `blobs` folder.
    pub(crate) fn blobs(&self) -> Vec<PathBuf> {
        let mut found = Vec::new();
        for folder in fs::read_dir(self.archive.folder().join("blobs")).unwrap() {
            for file in fs::read_dir(folder.unwrap().path()).unwrap() {
                found.push(file.unwrap().path());
            }
        }
        found.sort();
        found
    }

    pub(crate) fn status(&self, guid: &str) -> String {
        self.get(&format!(
            "SELECT concat_ws(': ', copy_status, missing_detail) FROM attachment
             WHERE guid = '{guid}'"
        ))
    }

    pub(crate) fn body(&self, name: &str, body: &str) {
        self.apple
            .execute(
                "UPDATE message SET attributedBody = ?2 WHERE guid = ?1",
                params![guid(name), bytes(body)],
            )
            .unwrap();
    }

    /// A message with a photo and a link, in two bubbles.
    pub(crate) fn photo_message(&self) {
        self.message("photo", 1, 50, "");
        self.body("photo", PHOTO_AND_LINK);
        self.apple(
            "INSERT INTO attachment (ROWID, guid, filename, mime_type, transfer_name)
                 VALUES (1, 'ATT-PHOTO', '~/Library/Messages/Attachments/x/p.heic', 'image/heic',
                         'salad.heic');
             INSERT INTO message_attachment_join SELECT max(ROWID), 1 FROM message;",
        );
    }

    /// Make `apple.db` another device's: the same messages, but its own chat and
    /// attachment guids.
    pub(crate) fn other_device(&self) {
        self.apple("UPDATE chat SET guid = 'any-' || guid;");
        let theirs = |bytes: Vec<u8>| -> Vec<u8> {
            let (old, new) = (b"ATT-PHOTO", b"PHN-PHOTO");
            match bytes.windows(old.len()).position(|w| w == old) {
                Some(at) => [&bytes[..at], new, &bytes[at + new.len()..]].concat(),
                None => bytes,
            }
        };
        let bodies: Vec<(i64, Vec<u8>)> = self
            .apple
            .prepare("SELECT ROWID, attributedBody FROM message WHERE attributedBody NOT NULL")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        for (id, body) in bodies {
            let update = "UPDATE message SET attributedBody = ?2 WHERE ROWID = ?1";
            self.apple
                .execute(update, params![id, theirs(body)])
                .unwrap();
        }
        self.apple("UPDATE attachment SET guid = 'PHN' || substr(guid, 4);");
    }

    pub(crate) fn try_read(&mut self, mac: &str, as_of: i64) -> Result<Report, IngestError> {
        let path = self.dir.path().join("apple.db");
        save(
            &mut self.archive,
            &path,
            Device::Mac(mac),
            as_of,
            &self.root,
            self.contacts.as_deref(),
            &mut |_| {},
        )
    }

    pub(crate) fn read(&mut self, as_of: i64) -> Report {
        let report = self.try_read("name:a", as_of).unwrap();
        let broken: i64 = self.get("SELECT COUNT(*) FROM pragma_foreign_key_check");
        assert_eq!(broken, 0);
        report
    }

    pub(crate) fn get<T: rusqlite::types::FromSql>(&self, sql: &str) -> T {
        self.archive
            .db
            .query_row(sql, [], |r| r.get(0))
            .unwrap_or_else(|err| panic!("{sql}: {err}"))
    }

    pub(crate) fn all(&self, sql: &str) -> Vec<String> {
        self.archive
            .db
            .prepare(sql)
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    pub(crate) fn text(&self, name: &str) -> Option<String> {
        self.get(&format!(
            "SELECT text FROM message WHERE guid = '{}'",
            guid(name)
        ))
    }

    pub(crate) fn state(&self, name: &str) -> String {
        self.get(&format!(
            "SELECT group_concat(source_state, ' ') FROM
                 (SELECT * FROM message_source WHERE message_guid = '{}' ORDER BY source_id)",
            guid(name)
        ))
    }

    pub(crate) fn archive_contains(&self, text: &str) -> bool {
        fs::read(self.archive.folder().join(crate::archive::DATABASE_NAME))
            .unwrap()
            .windows(text.len())
            .any(|window| window == text.as_bytes())
    }
}

#[test]
fn saves_messages_chats_and_people() {
    let mut world = World::new();
    world.message("1", 1, 10, "lunch at noon?");
    world.message("2", 2, 20, "sent as a text");
    world.message("3", 3, 30, "hello club");
    world.photo_message();
    let report = world.read(1000);

    assert_eq!((report.messages_seen, report.messages_new), (4, 4));
    assert_eq!(report.messages_changed, 0);
    assert!(report.problems.is_empty(), "{:?}", report.problems);
    assert_eq!(report.first_message_ms, Some(ms(10)));
    assert_eq!(report.last_message_ms, Some(ms(50)));

    // One person with two handles, and one conversation from two chats.
    assert_eq!(report.conversations, 2);
    assert_eq!(world.get::<i64>("SELECT COUNT(*) FROM participant"), 2);
    assert_eq!(
        world.all(
            "SELECT concat_ws('|', display_name, is_group, message_count)
             FROM conversation ORDER BY conversation_id"
        ),
        ["0|3", "Lunch club|1|1"]
    );

    // The photo and the text are separate bubbles.
    assert_eq!(
        world.all(
            "SELECT concat_ws('|', part_index, p.kind, p.text) FROM message_part p
             JOIN message m USING (message_id) WHERE m.text LIKE 'menu%' ORDER BY part_index"
        ),
        ["0|attachment", "1|text|menu: https://example.com/menu"]
    );
    assert_eq!(
        world.all("SELECT url || ' ' || host FROM message_link"),
        ["https://example.com/menu example.com"]
    );
    assert_eq!(
        world.get::<i64>("SELECT part_index FROM message_attachment"),
        0
    );
    assert_eq!(report.attachments_missing["no file at its path"], 1);
    assert_eq!(
        world.all("SELECT copy_status || ': ' || missing_detail FROM attachment"),
        ["missing: no file at its path"]
    );

    // Search finds text and attachment names.
    for (query, expected) in [("lunch", ms(10)), ("salad", ms(50))] {
        let found: i64 = world.get(&format!(
            "SELECT sent_at_ms FROM message_fts f JOIN message m ON m.message_id = f.rowid
             WHERE message_fts MATCH '{query}'"
        ));
        assert_eq!(found, expected);
    }
}

#[test]
fn new_columns_are_kept_and_reported() {
    let mut world = World::new();
    world.message("1", 1, 10, "hi");
    world.apple("UPDATE message SET from_the_future = 42");
    let report = world.read(1000);
    assert_eq!(report.shape.unknown_columns, ["message.from_the_future"]);
    assert!(
        report
            .shape
            .missing_columns
            .contains(&"message.share_direction".to_owned())
    );
    assert_eq!(
        world.get::<i64>("SELECT row_json ->> 'from_the_future' FROM message_raw"),
        42
    );
}

#[test]
fn reading_the_same_thing_twice_changes_nothing() {
    let mut world = World::new();
    world.message("1", 1, 10, "one");
    world.message("2", 2, 20, "two");
    world.photo_message();
    world.read(1000);
    let everything = "SELECT group_concat(x) FROM (
        SELECT concat_ws('|', message_id, guid, chat_id, text) AS x FROM message
        UNION ALL SELECT concat_ws('|', handle_id, participant_id) FROM handle
        UNION ALL SELECT concat_ws('|', chat_id, conversation_id) FROM chat
        UNION ALL SELECT concat_ws('|', conversation_id, merged_into, message_count)
                  FROM conversation
        UNION ALL SELECT concat_ws('|', message_id, attachment_id, part_index)
                  FROM message_attachment
        UNION ALL SELECT concat_ws('|', rowid, body, extras) FROM message_fts)";
    let before: String = world.get(everything);
    for as_of in [1000, 2000] {
        let report = world.read(as_of);
        assert_eq!((report.messages_new, report.messages_changed), (0, 0));
        assert_eq!(world.get::<String>(everything), before);
    }
}

#[test]
fn reactions_are_not_messages() {
    let mut world = World::new();
    world.message("1", 1, 10, "lunch at noon?");
    world.message("2", 1, 20, "Loved a message");
    world.message("3", 1, 30, "Reacted with an emoji");
    world.message("4", 1, 40, "Removed a heart");
    for (name, kind, emoji) in [
        ("2", 2000, None),
        ("3", 2006, Some("🎉")),
        ("4", 3000, None),
    ] {
        world
            .apple
            .execute(
                "UPDATE message SET associated_message_type = ?2, associated_message_emoji = ?3,
                                    associated_message_guid = ?4 WHERE guid = ?1",
                params![guid(name), kind, emoji, format!("p:0/{}", guid("1"))],
            )
            .unwrap();
    }
    world.read(1000);
    assert_eq!(world.get::<i64>("SELECT COUNT(*) FROM message"), 1);
    assert_eq!(
        world.all(
            "SELECT concat_ws('|', r.kind, r.emoji, r.is_removal, r.handle_id, r.chat_id)
             FROM reaction r JOIN message m ON m.guid = r.target_guid ORDER BY reacted_at_ms"
        ),
        ["loved|0|1|1", "emoji|🎉|0|1|1", "loved|1|1|1"]
    );
}

#[test]
fn an_edit_keeps_the_earlier_text() {
    let mut world = World::new();
    world.message("1", 1, 10, "");
    world.body("1", FIRST);
    world.read(1000);
    assert_eq!(world.text("1").as_deref(), Some("lunch at nnon?"));
    let id: i64 = world.get("SELECT message_id FROM message");

    world.body("1", SECOND);
    world
        .apple
        .execute(
            "UPDATE message SET date_edited = ?1, message_summary_info = ?2",
            params![
                date(60),
                edit_summary(1, &[(700_000_010, FIRST), (700_000_060, SECOND)], &[])
            ],
        )
        .unwrap();
    let report = world.read(2000);
    assert_eq!((report.messages_new, report.messages_changed), (0, 1));
    assert_eq!(world.text("1").as_deref(), Some("lunch at noon?"));
    assert_eq!(world.get::<i64>("SELECT message_id FROM message"), id);
    assert_eq!(
        world.all("SELECT concat_ws('|', seq, edited_at_ms, text) FROM message_revision"),
        [format!("0|{}|lunch at nnon?", ms(10))]
    );
    // Only the new text is found.
    for (word, found) in [("nnon", 0), ("noon", 1)] {
        let sql = format!("SELECT COUNT(*) FROM message_fts WHERE message_fts MATCH '{word}'");
        assert_eq!(world.get::<i64>(&sql), found, "{word}");
    }
}

#[test]
fn an_unreadable_edit_history_is_reported() {
    let mut world = World::new();
    world.message("1", 1, 10, "still here");
    world.apple("UPDATE message SET date_edited = 1, message_summary_info = x'00';");
    let report = world.read(1000);
    assert_eq!(
        report.problems["message.message_summary_info: edit history not understood"],
        1
    );
    assert_eq!(world.text("1").as_deref(), Some("still here"));
}

#[test]
fn unsent_content_is_removed() {
    let mut world = World::new();
    world.photo_message();
    world.read(1000);
    assert!(world.archive_contains("salad.heic") && world.archive_contains("menu: "));

    world
        .apple
        .execute(
            "UPDATE message SET attributedBody = NULL, text = NULL, date_edited = ?1,
                                message_summary_info = ?2",
            params![date(60), edit_summary(2, &[], &[0, 1])],
        )
        .unwrap();
    // Apple's attachment row may outlive the message's content.
    for as_of in [2000, 3000] {
        world.read(as_of);
        assert_eq!(world.text("photo"), None);
        assert_eq!(world.get::<i64>("SELECT is_unsent FROM message"), 1);
        for table in [
            "attachment",
            "attachment_raw",
            "attachment_source",
            "message_attachment",
            "message_attachment_raw",
            "message_link",
            "message_fts",
        ] {
            let left: i64 = world.get(&format!("SELECT COUNT(*) FROM {table}"));
            assert_eq!(left, 0, "{table}");
        }
        assert!(!world.archive_contains("salad.heic"));
        assert!(!world.archive_contains("menu: "));
    }
}

#[test]
fn unsending_one_bubble_keeps_the_rest() {
    let mut world = World::new();
    world.photo_message();
    world.read(1000);
    world.body("photo", TEXT_ONLY);
    world
        .apple
        .execute(
            "UPDATE message SET date_edited = ?1, message_summary_info = ?2",
            params![date(60), edit_summary(2, &[], &[0])],
        )
        .unwrap();
    for as_of in [2000, 3000] {
        world.read(as_of);
        assert_eq!(world.text("photo").as_deref(), Some("menu: "));
        assert_eq!(world.get::<i64>("SELECT is_unsent FROM message"), 0);
        assert_eq!(
            world.all("SELECT kind FROM message_part ORDER BY part_index"),
            ["unsent", "text"]
        );
        assert_eq!(world.get::<i64>("SELECT COUNT(*) FROM attachment_raw"), 0);
    }
}

/// The sender took back the photo first, then the rest.
#[test]
fn unsending_the_rest_later_removes_it_too() {
    let mut world = World::new();
    world.photo_message();
    world.body("photo", TEXT_ONLY);
    let update = "UPDATE message SET date_edited = ?1, message_summary_info = ?2";
    world
        .apple
        .execute(update, params![date(60), edit_summary(2, &[], &[0])])
        .unwrap();
    world.read(1000);
    assert_eq!(world.text("photo").as_deref(), Some("menu: "));

    world
        .apple
        .execute(update, params![date(70), edit_summary(2, &[], &[0, 1])])
        .unwrap();
    world.apple("UPDATE message SET attributedBody = NULL, text = NULL;");
    world.read(2000);
    assert_eq!(world.text("photo"), None);
    assert!(!world.archive_contains("menu: "));
}

/// Seeing the same thing again makes what we have as new as the last look.
#[test]
fn a_snapshot_from_between_two_runs_does_not_override() {
    let mut world = World::new();
    world.message("1", 1, 10, "as it is");
    world.read(1000);
    world.read(3000);
    world.apple("UPDATE message SET text = 'as it never was at 3000'");
    world.read(2000);
    assert_eq!(world.text("1").as_deref(), Some("as it is"));
}

#[test]
fn messages_are_linked_when_their_chat_or_attachment_heals() {
    let mut world = World::new();
    world.photo_message();
    world.apple(
        "UPDATE chat SET is_filtered = 'x' WHERE ROWID = 1; UPDATE attachment SET uti = x'01';",
    );
    world.read(1000);
    assert_eq!(
        world.get::<Option<i64>>("SELECT chat_id FROM message"),
        None
    );
    assert_eq!(
        world.get::<i64>("SELECT COUNT(*) FROM message_attachment"),
        0
    );

    world.apple(
        "UPDATE chat SET is_filtered = 0 WHERE ROWID = 1; UPDATE attachment SET uti = NULL;",
    );
    world.read(2000);
    assert!(
        world
            .get::<Option<i64>>("SELECT chat_id FROM message")
            .is_some()
    );
    assert_eq!(
        world.get::<Option<i64>>("SELECT part_index FROM message_attachment"),
        Some(0)
    );
    assert_eq!(
        world.get::<i64>("SELECT COUNT(*) FROM message_fts WHERE message_fts MATCH 'salad'"),
        1
    );
}

#[test]
fn totals_are_right_when_a_conversation_splits() {
    let mut world = World::new();
    world.apple(
        "INSERT INTO chat (ROWID, guid, style, chat_identifier, service_name, display_name)
             VALUES (4, 'SMS;+;chat2', 43, 'chat2', 'SMS', 'Lunch club');
         INSERT INTO chat_handle_join VALUES (4, 1), (4, 3);",
    );
    world.message("1", 3, 10, "one");
    world.message("2", 4, 20, "two");
    assert_eq!(world.read(1000).conversations, 1);
    world.apple("UPDATE chat SET display_name = 'Dinner club' WHERE ROWID = 4;");
    assert_eq!(world.read(2000).conversations, 2);
    assert_eq!(
        world.all(
            "SELECT concat_ws('|', display_name, message_count, last_message_at_ms)
             FROM conversation WHERE message_count > 0 ORDER BY display_name"
        ),
        [
            format!("Dinner club|1|{}", ms(20)),
            format!("Lunch club|1|{}", ms(10))
        ]
    );
}

#[test]
fn deleted_messages_stay_in_the_archive() {
    let mut world = World::new();
    world.message("1", 1, 10, "keep me");
    world.message("2", 1, 20, "me too");
    world.read(1000);

    world.apple(
        "DELETE FROM chat_message_join WHERE message_id = 1;
         INSERT INTO chat_recoverable_message_join VALUES (1, 1);",
    );
    let report = world.read(2000);
    assert_eq!(world.state("1"), "recoverable");
    assert_eq!(report.messages_changed, 0);

    world.apple(
        "DELETE FROM message WHERE ROWID = 1;
                 DELETE FROM chat_recoverable_message_join;",
    );
    let report = world.read(3000);
    assert_eq!(
        (world.state("1"), world.state("2")),
        ("gone".into(), "present".into())
    );
    assert_eq!(world.text("1").as_deref(), Some("keep me"));
    assert_eq!(report.first_message_ms, Some(ms(20)));
}

/// A message that was already deleted the first time we looked.
#[test]
fn a_recoverable_message_keeps_its_chat() {
    let mut world = World::new();
    world.message("1", 3, 10, "deleted");
    world.apple(
        "DELETE FROM chat_message_join; INSERT INTO chat_recoverable_message_join VALUES (3, 1);",
    );
    world.read(1000);
    assert_eq!(world.state("1"), "recoverable");
    assert_eq!(
        world.get::<String>("SELECT c.guid FROM chat c JOIN message m USING (chat_id)"),
        "iMessage;+;chat1"
    );
}

#[test]
fn one_mac_says_nothing_about_another() {
    let mut world = World::new();
    world.message("1", 1, 10, "on both");
    world.message("2", 1, 20, "on the first");
    world.read(1000);
    world.apple("DELETE FROM message WHERE ROWID = 2;");
    world.message("3", 1, 30, "on the second");
    world.try_read("name:b", 2000).unwrap();
    assert_eq!(world.state("1"), "present present");
    assert_eq!(world.state("2"), "present");
    assert_eq!(world.state("3"), "present");
    assert_eq!(world.get::<i64>("SELECT COUNT(*) FROM source"), 2);
}

#[test]
fn an_older_snapshot_adds_but_never_overrides() {
    let mut world = World::new();
    world.message("1", 1, 10, "newer text");
    let newest = world.read(2000);
    assert!(!newest.outdated);

    world.apple("UPDATE message SET text = 'older text'; UPDATE chat SET display_name = 'Old';");
    world.message("2", 1, 20, "deleted before the newer one");
    let report = world.read(1000);
    assert!(report.outdated);
    assert_eq!(world.text("1").as_deref(), Some("newer text"));
    assert_eq!(
        (world.state("1"), world.state("2")),
        ("present".into(), "gone".into())
    );
    assert!(world.text("2").is_some());
    assert_eq!(
        world.get::<i64>("SELECT COUNT(*) FROM chat WHERE display_name = 'Old'"),
        0
    );
}

#[test]
fn a_row_that_does_not_parse_is_kept_and_can_heal() {
    let mut world = World::new();
    world.message("1", 1, 10, "fine");
    world.message("2", 1, 20, "broken");
    world.apple("UPDATE message SET date_read = 'yesterday' WHERE ROWID = 2;");
    for as_of in [1000, 2000] {
        let report = world.read(as_of);
        assert_eq!(
            report.problems,
            BTreeMap::from([("message.date_read: expected integer, found text".into(), 1)])
        );
        assert_eq!(world.get::<i64>("SELECT COUNT(*) FROM message"), 1);
        assert_eq!(world.get::<i64>("SELECT COUNT(*) FROM message_raw"), 2);
        assert_eq!(world.get::<i64>("SELECT COUNT(*) FROM message_chat_raw"), 2);
    }
    world.apple("UPDATE message SET date_read = 0 WHERE ROWID = 2;");
    assert!(world.read(3000).problems.is_empty());
    assert_eq!(world.text("2").as_deref(), Some("broken"));

    // The other way round, the copy we could read stays.
    world.apple("UPDATE message SET date_read = 'yesterday', text = 'x' WHERE ROWID = 2;");
    assert_eq!(world.read(4000).problems.len(), 1);
    assert_eq!(world.text("2").as_deref(), Some("broken"));
}

#[test]
fn a_missing_column_we_need_stops_before_writing() {
    let mut world = World::new();
    world.message("1", 1, 10, "hi");
    world.apple("ALTER TABLE message RENAME COLUMN is_from_me TO sender_is_me;");
    match world.try_read("name:a", 1000) {
        Err(IngestError::MissingColumns(names)) => assert_eq!(names, ["message.is_from_me"]),
        other => panic!("{other:?}"),
    }
    assert_eq!(world.get::<i64>("SELECT COUNT(*) FROM ingest_run"), 0);
}

#[test]
fn a_failed_run_saves_nothing() {
    let mut world = World::new();
    world.message("1", 1, 10, "first");
    world.read(1000);
    world.message("2", 1, 20, "second");
    // Only read once chats and attachments have been saved.
    world.apple("INSERT INTO chat_message_join VALUES (1, 'not a number');");
    assert!(world.try_read("name:a", 2000).is_err());
    assert_eq!(world.get::<i64>("SELECT COUNT(*) FROM message_raw"), 1);
    assert_eq!(
        world.all("SELECT status FROM ingest_run ORDER BY run_id"),
        ["complete", "failed"]
    );

    // It didn't count as the newest, either.
    world.apple("DELETE FROM chat_message_join WHERE message_id = 'not a number';");
    let report = world.read(1500);
    assert!(!report.outdated);
    assert_eq!(report.messages_new, 1);
}

#[test]
fn an_interrupted_run_is_marked_failed() {
    let mut world = World::new();
    world.read(1000);
    world
        .archive
        .db
        .execute("UPDATE ingest_run SET status = 'running'", [])
        .unwrap();
    world.read(2000);
    assert_eq!(
        world.all("SELECT concat_ws(' ', status, error) FROM ingest_run ORDER BY run_id"),
        ["failed interrupted", "complete"]
    );
}

#[test]
fn chats_can_merge_later() {
    let mut world = World::new();
    world.apple(
        "INSERT INTO chat (ROWID, guid, chat_identifier, service_name)
                     VALUES (4, 'iMessage;-;sam@example.com', 'sam@example.com', 'iMessage');
                 INSERT INTO chat_handle_join VALUES (4, 3);",
    );
    world.message("1", 1, 10, "from the phone number");
    world.message("2", 4, 20, "from the email address");
    assert_eq!(world.read(1000).conversations, 2);
    let first: i64 =
        world.get("SELECT conversation_id FROM chat WHERE guid = 'iMessage;-;+15550100'");

    // Apple works out that they are one person.
    world.apple("UPDATE handle SET person_centric_id = 'SAM';");
    assert_eq!(world.read(2000).conversations, 1);
    assert_eq!(
        world.all("SELECT DISTINCT conversation_id || '' FROM chat WHERE guid NOT LIKE '%chat1'"),
        [first.to_string()]
    );
    assert_eq!(
        world.get::<i64>("SELECT merged_into FROM conversation WHERE merged_into IS NOT NULL"),
        first
    );
    assert_eq!(
        world.get::<i64>("SELECT COUNT(*) FROM participant WHERE merged_into = 1"),
        1
    );
}

/// One direct chat for each of two addresses, to see who is who. The group has
/// someone else in it too, or it would become a chat with one person.
fn phone_and_email() -> World {
    let world = World::new();
    world.apple(
        "INSERT INTO handle (ROWID, id, service) VALUES (4, '+15550177', 'iMessage');
         INSERT INTO chat_handle_join VALUES (3, 4);
         INSERT INTO chat (ROWID, guid, style, chat_identifier, service_name)
             VALUES (4, 'iMessage;-;sam@example.com', 45, 'sam@example.com', 'iMessage');
         INSERT INTO chat_handle_join VALUES (4, 3);",
    );
    world.message("a", 1, 10, "from my phone");
    world.message("b", 4, 20, "from my laptop");
    world
}

const DIRECT: &str = "SELECT COUNT(*) FROM conversation
                      WHERE merged_into IS NULL AND message_count > 0 AND is_group = 0";
const NAMES: &str = "SELECT concat_ws(' ', given_name, family_name) FROM contact
                     ORDER BY contact_id";

#[test]
fn a_contact_card_joins_a_phone_and_an_email() {
    let mut world = phone_and_email();
    let report = world.read(1);
    assert_eq!((report.people, report.people_in_contacts), (3, 0));
    assert_eq!(world.get::<i64>(DIRECT), 2);

    world.cards(&[
        ("sam", "Sam", "Lee", "", &["555-0100", "sam@example.com"]),
        ("other", "Not", "Saved", "", &["555-0199"]),
    ]);
    let report = world.read(2);
    // Too short for a phone number with its country code left out.
    assert_eq!(report.people_in_contacts, 1);
    assert_eq!(world.get::<i64>(DIRECT), 2);

    world.cards(&[
        ("sam", "Sam", "Lee", "", &["+1 555 0100", "sam@example.com"]),
        ("other", "Not", "Saved", "", &["555-0199"]),
    ]);
    let report = world.read(3);
    assert_eq!((report.people, report.people_in_contacts), (2, 1));
    assert_eq!(world.get::<i64>(DIRECT), 1);
    assert_eq!(world.all(NAMES), ["Sam Lee"], "nobody else is saved");
}

#[test]
fn a_group_of_one_persons_addresses_is_a_chat_with_them() {
    let mut world = World::new();
    world.message("a", 1, 10, "direct");
    world.message("b", 3, 20, "in the group");
    world.read(1);
    let count = "SELECT COUNT(*) FROM conversation WHERE merged_into IS NULL AND message_count > 0";
    assert_eq!(world.get::<i64>(count), 2);
    world.cards(&[("sam", "Sam", "", "", &["+15550100", "sam@example.com"])]);
    world.read(2);
    // The crate's rule: the same people is the same conversation.
    assert_eq!(world.get::<i64>(count), 1);
    // Without the card's phone number, still: what we know is kept.
    world.cards(&[]);
    world.read(3);
    assert_eq!(world.get::<i64>(count), 1);
}

#[test]
fn a_shared_address_gets_a_name_but_joins_nobody() {
    let mut world = phone_and_email();
    world.cards(&[
        ("sam", "Sam", "", "", &["+15550100", "sam@example.com"]),
        ("kim", "Kim", "Lee", "", &["+15550100"]),
    ]);
    world.read(1);
    assert_eq!(world.get::<i64>(DIRECT), 2);
    assert_eq!(world.all(NAMES).len(), 2);

    // Once Kim has another number, it is only Sam's.
    world.cards(&[
        ("sam", "Sam", "", "", &["+15550100", "sam@example.com"]),
        ("kim", "Kim", "Lee", "", &["+15550123"]),
    ]);
    world.read(2);
    assert_eq!(world.get::<i64>(DIRECT), 1);
    assert_eq!(world.all(NAMES), ["Sam"]);

    // And the other way around, they split again.
    world.cards(&[
        ("sam", "Sam", "", "", &["sam@example.com"]),
        ("kim", "Kim", "Lee", "", &["+15550100"]),
    ]);
    world.read(3);
    assert_eq!(world.get::<i64>(DIRECT), 2);
}

#[test]
fn names_follow_contacts_but_are_never_lost() {
    let mut world = phone_and_email();
    let both: &[&str] = &["+15550100", "sam@example.com"];
    world.cards(&[("sam", "Sam", "", "", both)]);
    world.read(1);
    // The new name is for all of them, also the number the card no longer has.
    world.cards(&[("sam", "Samantha", "", "", &["sam@example.com"])]);
    world.read(2);
    assert_eq!(world.all(NAMES), ["Samantha"]);
    assert_eq!(world.get::<i64>(DIRECT), 1);

    world.cards(&[("sam", "", "", "", both)]);
    world.read(3);
    assert_eq!(world.all(NAMES), ["Samantha"]);
    world.cards(&[]);
    assert_eq!(world.read(4).contacts_problem, None);
    let folder = world.contacts.clone().unwrap();
    fs::remove_dir_all(&folder).unwrap();
    let report = world.read(5);
    assert_eq!(report.contacts_problem, Some(ContactsProblem::Missing));
    world.contacts = None;
    world.read(6);
    assert_eq!(world.all(NAMES), ["Samantha"]);
    assert_eq!(world.get::<i64>(DIRECT), 1);
}

#[test]
fn old_attachments_without_a_guid_get_one() {
    let mut world = World::new();
    world.message("1", 1, 10, "two files");
    world.apple(
        "INSERT INTO attachment (ROWID, transfer_name) VALUES (7, 'a.pdf'), (8, 'b.pdf'),
                                                                     (9, 'nowhere.pdf');
                 INSERT INTO message_attachment_join VALUES (1, 7), (1, 8);",
    );
    let report = world.read(1000);
    assert_eq!(
        world.all("SELECT guid || ' ' || transfer_name FROM attachment ORDER BY guid"),
        [
            format!("hermes:{}:0 a.pdf", guid("1")),
            format!("hermes:{}:1 b.pdf", guid("1"))
        ]
    );
    // Reported, not dropped silently.
    assert_eq!(report.problems["attachment.guid: missing"], 1);
}

#[test]
fn a_live_run_cleans_up_its_snapshot_only_when_it_worked() {
    let mut world = World::new();
    world.message("1", 1, 10, "hi");
    let db = world.dir.path().join("apple.db");
    let folder = world.dir.path().canonicalize().unwrap().join("snapshots");
    let snapshots = || {
        fs::read_dir(&folder)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect::<Vec<_>>()
    };

    world.apple("INSERT INTO chat_message_join VALUES (1, 'not a number');");
    let mut kept = Vec::new();
    for _ in 0..2 {
        let result = run_live(
            &mut world.archive,
            &db,
            "name:a",
            &folder,
            &world.root,
            None,
            &mut |_| {},
        );
        let Err(IngestError::AfterSnapshot {
            path: Some(path), ..
        }) = result
        else {
            panic!("{result:?}");
        };
        // The first may have messages the second no longer does.
        kept.push(path);
        let mut found = snapshots();
        found.sort();
        assert_eq!(found, kept);
    }

    world.apple("DELETE FROM chat_message_join WHERE message_id = 'not a number';");
    let mut stages = Vec::new();
    let report = run_live(
        &mut world.archive,
        &db,
        "name:a",
        &folder,
        &world.root,
        None,
        &mut |now| {
            if stages.last() != Some(&now.stage) {
                stages.push(now.stage);
            }
        },
    )
    .unwrap();
    assert_eq!(report.messages_new, 1);
    assert_eq!(report.leftover_snapshot, None);
    assert!(snapshots().is_empty());
    assert_eq!(
        stages,
        [
            Stage::Snapshot,
            Stage::Attachments,
            Stage::Messages,
            Stage::Conversations
        ]
    );
}

#[test]
fn each_archive_and_source_has_its_own_snapshots() {
    let folders = [("/a", "name:x"), ("/b", "name:x"), ("/a", "name:y")]
        .map(|(archive, key)| snapshot_folder("ingest", Path::new(archive), key).unwrap());
    assert!(folders[0] != folders[1] && folders[0] != folders[2] && folders[1] != folders[2]);
}

#[test]
fn a_snapshot_the_user_made_is_kept() {
    let mut world = World::new();
    world.message("1", 1, 10, "hi");
    let path = world.dir.path().join("chat-20250304T050607.089Z.db");
    fs::copy(world.dir.path().join("apple.db"), &path).unwrap();
    let mac = Mac::Named("old laptop".into());
    run(
        &mut world.archive,
        &Input::Snapshot(path.clone()),
        &mac,
        None,
        None,
        |_| {},
    )
    .unwrap();
    assert!(path.exists());
    assert_eq!(
        world.all("SELECT source_key FROM source"),
        ["name:old laptop"]
    );
    // The time in its name, not when it was copied.
    assert_eq!(
        world.get::<i64>("SELECT source_as_of_ms FROM ingest_run"),
        1_741_064_767_089
    );
}

#[test]
fn the_recorded_library_version_is_the_pinned_one() {
    let manifest = include_str!("../../../../Cargo.toml");
    assert!(manifest.contains(&format!(
        "imessage-database = \"={IMESSAGE_DATABASE_VERSION}\""
    )));
}

#[test]
fn files_are_copied_once_and_can_be_opened() {
    let mut world = World::new();
    world.photo_message();
    let original = world.file("x/p.heic", "hello");
    world.file("y/same.JPG", "hello");
    world.attachment("ATT-SAME", "y/same.JPG");
    let report = world.read(1000);

    assert_eq!((report.attachments_stored, report.files_copied), (2, 2));
    assert_eq!(report.bytes_copied, 10);
    assert!(report.attachments_missing.is_empty() && report.attachments_unreadable.is_empty());
    // SHA-256 of "hello".
    let hash = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
    let blobs = world.blobs();
    assert_eq!(blobs.len(), 1);
    assert!(blobs[0].ends_with(format!("blobs/2c/{hash}.heic")));
    assert_eq!(fs::read(&blobs[0]).unwrap(), b"hello");
    let mode = |path: &Path| {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    };
    assert_eq!(mode(&blobs[0]), 0o600);
    assert_eq!(mode(blobs[0].parent().unwrap()), 0o700);

    // Our copy doesn't depend on Apple's.
    fs::write(&original, "HELLO, but changed").unwrap();
    assert_eq!(fs::read(&blobs[0]).unwrap(), b"hello");
    fs::remove_file(&original).unwrap();
    let report = world.read(2000);
    assert_eq!((report.attachments_stored, report.files_copied), (2, 0));
    assert_eq!(world.status("ATT-PHOTO"), "stored");
}

#[test]
fn missing_files_are_explained_and_retried() {
    let mut world = World::new();
    world.attachment("LATER", "later.png");
    world.attachment("EMPTY", "empty.png");
    world.file("empty.png", "");
    world.attachment("FOLDER", "folder");
    world.file("folder/inside", "x");
    world.attachment("OUTSIDE", "../../secret.txt");
    fs::write(world.dir.path().join("secret.txt"), "not an attachment").unwrap();
    world.apple("INSERT INTO attachment (guid) VALUES ('NOWHERE');");
    let report = world.read(1000);
    assert_eq!(world.status("LATER"), "missing: no file at its path");
    assert_eq!(world.status("EMPTY"), "missing: empty file");
    assert_eq!(world.status("NOWHERE"), "missing: no path");
    assert_eq!(world.status("FOLDER"), "unreadable: not a file");
    assert_eq!(
        world.status("OUTSIDE"),
        "unreadable: outside the attachment folder"
    );
    assert_eq!(report.attachments_missing.values().sum::<u64>(), 3);
    assert_eq!(report.attachments_unreadable.values().sum::<u64>(), 2);
    assert!(world.blobs().is_empty());

    // Downloaded since.
    world.file("later.png", "12345");
    let report = world.read(2000);
    assert_eq!(report.files_copied, 1);
    assert_eq!(world.status("LATER"), "stored");
}

#[test]
fn a_file_copied_while_downloading_is_copied_again() {
    let mut world = World::new();
    world.attachment("ATT", "film.mov");
    world.file("film.mov", "123");
    world.read(1000);
    let half = world.blobs();
    world.file("film.mov", "12345");
    assert_eq!(world.read(2000).files_copied, 1);
    let whole = world.blobs();
    assert_eq!(whole.len(), 1);
    assert_ne!(half, whole);
    // One that shrank or went empty isn't better than what we have.
    world.file("film.mov", "1");
    assert_eq!(world.read(3000).files_copied, 0);
    assert_eq!(world.blobs(), whole);
}

/// The file can change between looking at it and copying it.
#[test]
fn a_file_that_shrinks_while_we_copy_does_not_replace_ours() {
    use imessage_database::tables::table::Table;
    let mut world = World::new();
    world.attachment("ATT", "film.mov");
    let path = world.file("film.mov", "12345");
    world.read(1000);
    let before = world.blobs();

    fs::write(&path, "1").unwrap();
    let attachment = world
        .apple
        .query_row("SELECT * FROM attachment", [], Attachment::from_row)
        .unwrap();
    let folder = world.archive.folder().to_path_buf();
    let incoming = folder.join("blobs/incoming");
    let files = Files {
        db: &mut world.archive.db,
        folder: &folder,
        root: &world.root,
        run_id: 1,
        outdated: false,
    };
    let stored = files.store(
        &files::Original::File(path),
        &attachment,
        Some(5),
        &incoming,
        &mut HashMap::new(),
    );
    assert!(matches!(stored, Ok(None)));
    fs::remove_file(incoming).unwrap();
    assert_eq!(world.blobs(), before);
}

#[test]
fn an_older_snapshot_does_not_replace_a_file() {
    let mut world = World::new();
    world.attachment("ATT", "right.png");
    world.file("right.png", "12345");
    world.file("wrong.png", "larger, but not it");
    world.read(2000);
    let before = world.blobs();
    world.apple("UPDATE attachment SET filename = '~/Library/Messages/Attachments/wrong.png'");
    assert_eq!(world.read(1000).files_copied, 0);
    assert_eq!(world.blobs(), before);
}

/// It could lead to the Messages folder, which we never write to.
#[test]
fn links_in_the_archive_are_not_followed() {
    use std::os::unix::fs::symlink;
    let mut world = World::new();
    // SHA-256 of "hello" starts with 2c.
    world.attachment("ATT", "a.png");
    world.file("a.png", "hello");
    let outside = world.dir.path().join("outside");
    fs::create_dir(&outside).unwrap();
    let blobs = world.archive.folder().join("blobs");

    symlink(&outside, &blobs).unwrap();
    assert!(matches!(
        world.try_read("name:a", 1000),
        Err(IngestError::Files(_))
    ));
    fs::remove_file(&blobs).unwrap();
    fs::create_dir(&blobs).unwrap();
    symlink(&outside, blobs.join("2c")).unwrap();
    assert!(matches!(
        world.try_read("name:a", 2000),
        Err(IngestError::Files(_))
    ));
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
}

#[test]
fn files_of_unsent_messages_are_deleted() {
    let mut world = World::new();
    world.photo_message();
    world.file("x/p.heic", "hello");
    world.read(1000);
    assert_eq!(world.blobs().len(), 1);
    world
        .apple
        .execute(
            "UPDATE message SET attributedBody = NULL, text = NULL, date_edited = ?1,
                                message_summary_info = ?2",
            params![date(60), edit_summary(2, &[], &[0, 1])],
        )
        .unwrap();
    world.read(2000);
    assert!(world.blobs().is_empty());
    assert_eq!(world.get::<i64>("SELECT COUNT(*) FROM file_blob"), 0);
}

/// Another Mac's rows look the same as ours, and must not match our files.
#[test]
fn another_macs_files_are_only_read_where_we_are_told() {
    let mut world = World::new();
    world.attachment("ATT", "a.png");
    world.file("a.png", "12345");
    let root = std::mem::replace(&mut world.root, Root::Unknown);
    let report = world.read(1000);
    assert_eq!(
        report.attachments_unreadable["no attachment folder given"],
        1
    );
    world.root = root;
    assert_eq!(world.read(2000).attachments_stored, 1);
}

#[test]
fn trouble_with_the_archive_keeps_the_messages_and_finished_files() {
    let mut world = World::new();
    world.message("1", 1, 10, "hi");
    // SHA-256 of "hello" starts with 2c, and of "world" with 48.
    world.attachment("ONE", "one.png");
    world.file("one.png", "hello");
    world.attachment("TWO", "two.png");
    world.file("two.png", "world");
    let blobs = world.archive.folder().join("blobs");
    fs::create_dir(&blobs).unwrap();
    fs::write(blobs.join("48"), "in the way").unwrap();
    let db = world.dir.path().join("apple.db");
    let snapshots = world.dir.path().canonicalize().unwrap().join("snapshots");
    let result = run_live(
        &mut world.archive,
        &db,
        "name:a",
        &snapshots,
        &world.root,
        None,
        &mut |_| {},
    );
    assert!(matches!(result, Err(IngestError::Files(_))), "{result:?}");
    // It has done its job, and the drive may be full.
    assert_eq!(fs::read_dir(&snapshots).unwrap().count(), 0);
    assert_eq!(world.text("1").as_deref(), Some("hi"));
    assert_eq!(world.status("ONE"), "stored");
    assert_eq!(world.status("TWO"), "missing: not copied yet");

    fs::remove_file(blobs.join("48")).unwrap();
    assert_eq!(world.read(4_000_000_000_000).files_copied, 1);
    assert_eq!(world.status("TWO"), "stored");
}

#[test]
fn an_attachment_on_two_devices_is_one_item() {
    let mut world = World::new();
    world.photo_message();
    let first = world.read(1000);
    assert_eq!(first.attachments_stored, 0);
    assert_eq!(
        world.get::<i64>("SELECT COUNT(*) FROM v_attachment_problem"),
        1
    );

    // Older, so the message we keep is still the first device's.
    world.other_device();
    world.file("x/p.heic", "a photo");
    let second = world.try_read("name:b", 500).unwrap();
    assert_eq!(second.attachments_stored, 1);
    assert_eq!(
        world.all(
            "SELECT concat_ws(' ', a.guid, o.guid, part_index) FROM attachment a
             JOIN message_attachment USING (attachment_id)
             LEFT JOIN attachment o ON o.attachment_id = a.same_as ORDER BY a.attachment_id"
        ),
        ["ATT-PHOTO 0", "PHN-PHOTO ATT-PHOTO 0"]
    );
    // One device's file is enough.
    assert_eq!(
        world.get::<i64>("SELECT COUNT(*) FROM v_attachment_problem"),
        0
    );

    // The first device still has no file, and the match stays.
    fs::remove_file(world.dir.path().join("Messages/Attachments/x/p.heic")).unwrap();
    let again = world.try_read("name:b", 3000).unwrap();
    assert_eq!(again.attachments_stored, 1);
    assert_eq!(world.get::<i64>("SELECT COUNT(same_as) FROM attachment"), 1);
}

/// The copy we keep names only the attachments of the device it is from.
#[test]
fn unsending_a_bubble_keeps_what_the_other_device_has_in_the_rest() {
    let unsend = |part: i64, seen_in: i64| {
        let mut world = World::new();
        world.photo_message();
        world.file("x/p.heic", "a photo");
        world.read(1000);
        world
            .archive
            .db
            .execute("UPDATE message_attachment SET part_index = ?1", [seen_in])
            .unwrap();
        world.other_device();
        if part == 0 {
            world.body("photo", TEXT_ONLY);
        }
        world
            .apple
            .execute(
                "UPDATE message SET date_edited = ?1, message_summary_info = ?2",
                params![date(60), edit_summary(2, &[], &[part])],
            )
            .unwrap();
        world.try_read("name:b", 2000).unwrap();
        world.all("SELECT guid FROM attachment_raw ORDER BY guid")
    };
    assert_eq!(unsend(1, 0), ["ATT-PHOTO", "PHN-PHOTO"]);
    assert_eq!(unsend(0, 0), [""; 0]);
    // The devices count bubbles differently, and only text is left here.
    assert_eq!(unsend(0, 1), [""; 0]);
}

/// Archives made before devices were matched don't have them.
#[test]
fn bubbles_of_an_older_copy_are_filled_in() {
    let mut world = World::new();
    world.photo_message();
    world.read(1000);
    world.other_device();
    world.try_read("name:b", 500).unwrap();
    let bubbles = "SELECT coalesce(CAST(part_index AS TEXT), 'unknown') FROM message_attachment
                   JOIN attachment USING (attachment_id) ORDER BY guid";
    world
        .archive
        .db
        .execute_batch(
            "UPDATE message_attachment SET part_index = NULL WHERE attachment_id =
                 (SELECT attachment_id FROM attachment WHERE guid = 'PHN-PHOTO')",
        )
        .unwrap();
    assert_eq!(world.all(bubbles), ["0", "unknown"]);
    world.try_read("name:b", 500).unwrap();
    assert_eq!(world.all(bubbles), ["0", "0"]);
}

#[test]
fn chats_on_two_devices_join_when_they_share_a_message() {
    let mut world = World::new();
    world.message("1", 3, 10, "on both");
    world.read(1000);
    // Someone has left the group on this one, and it has another name.
    world.other_device();
    world.apple(
        "UPDATE chat SET display_name = 'Lunch' WHERE ROWID = 3;
         DELETE FROM chat_handle_join WHERE chat_id = 3 AND handle_id = 3;",
    );
    let groups = "SELECT COUNT(DISTINCT conversation_id) FROM chat WHERE guid LIKE '%;+;%'";
    world.message("2", 3, 20, "only here");
    world.try_read("name:b", 2000).unwrap();
    assert_eq!(world.get::<i64>(groups), 1);
    assert_eq!(
        world.get::<i64>(
            "SELECT message_count FROM conversation
             WHERE conversation_id = (SELECT conversation_id FROM chat WHERE guid LIKE 'any-%;+;%')"
        ),
        2
    );
    // It is worked out from what we have, so it lasts.
    world.apple("DELETE FROM chat_message_join; DELETE FROM message;");
    world.try_read("name:b", 3000).unwrap();
    assert_eq!(world.get::<i64>(groups), 1);
}

#[test]
fn a_message_in_several_chats_does_not_join_them() {
    let mut world = World::new();
    world.message("1", 1, 10, "forwarded, in a way");
    world.apple("INSERT INTO chat_message_join VALUES (3, 1);");
    world.read(1000);
    let threads = "SELECT COUNT(DISTINCT conversation_id) FROM chat";
    let before: i64 = world.get(threads);
    world.other_device();
    world.try_read("name:b", 2000).unwrap();
    assert_eq!(world.get::<i64>(threads), before);
}

/// Not a check, a measurement:
/// `cargo test --release -- --ignored --nocapture large_import`
#[test]
#[ignore = "slow; run it to time a large import"]
fn large_import() {
    let mut world = World::new();
    world
        .apple
        .execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 100000)
             INSERT INTO message (ROWID, guid, attributedBody, service, handle_id, date)
             SELECT i, printf('00000000-0000-0000-0000-%012d', i), ?1, 'iMessage', 1,
                    (700000000 + i) * 1000000000 FROM n",
            [bytes(PHOTO_AND_LINK)],
        )
        .unwrap();
    world.apple("INSERT INTO chat_message_join SELECT 1 + ROWID % 3, ROWID FROM message;");
    for (what, as_of) in [("first import", 1000), ("nothing new", 2000)] {
        let start = std::time::Instant::now();
        let report = world.read(as_of);
        println!(
            "{what}: {} messages in {:.1?}",
            report.messages_seen,
            start.elapsed()
        );
    }
    world.apple("UPDATE chat SET guid = 'any-' || guid;");
    let start = std::time::Instant::now();
    world.try_read("name:b", 2500).unwrap();
    println!("a second device: {:.1?}", start.elapsed());
    world.apple("UPDATE chat SET guid = substr(guid, 5);");
    let start = std::time::Instant::now();
    assert_eq!(
        world.verify(3000).verdict(),
        crate::verify::Verdict::Verified
    );
    println!("verify: {:.1?}", start.elapsed());
}

/// Read an iPhone backup made of `apple.db` as it is now.
fn read_backup(world: &mut World, fake: &mut crate::iphone::tests::Fake) -> Report {
    fake.messages(fs::read(world.dir.path().join("apple.db")).unwrap());
    fake.write();
    let work = world.dir.path().join("work");
    let report = run_backup(
        &mut world.archive,
        &fake.unlock(),
        &work,
        world.contacts.as_deref(),
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(fs::read_dir(work).unwrap().count(), 0, "left something");
    report
}

#[test]
fn an_iphone_backup_adds_what_the_mac_lacks() {
    use crate::iphone::tests::Fake;
    for encrypted in [true, false] {
        let mut world = World::new();
        world.message("both", 1, 10, "on both");
        world.photo_message();
        world.read(1);
        assert_eq!(world.status("ATT-PHOTO"), "missing: no file at its path");

        world.other_device();
        world.message("phone", 1, 20, "only on the iPhone");
        world.apple(
            "UPDATE attachment SET filename = '~/Library/SMS/Attachments/x/p.heic';
             INSERT INTO attachment (guid, filename, total_bytes) VALUES
                 ('PHN-CLOUD', '~/Library/SMS/Attachments/x/cloud.heic', 5),
                 ('PHN-BROKEN', '~/Library/SMS/Attachments/x/broken.heic', 6);",
        );
        let mut fake = Fake::new(world.dir.path().join("backup"), encrypted);
        fake.attachment("x/p.heic", b"photo");
        // Names are this Mac's, whichever device the messages are from.
        world.cards(&[("sam", "Sam", "", "", &["+15550100"])]);
        let report = read_backup(&mut world, &mut fake);

        assert_eq!((report.people, report.people_in_contacts), (2, 1));
        assert_eq!((report.messages_seen, report.messages_new), (3, 1));
        assert_eq!(world.state("both"), "present present");
        assert_eq!(world.state("phone"), "present");
        assert_eq!(world.status("PHN-PHOTO"), "stored");
        assert_eq!(world.status("PHN-CLOUD"), "missing: not in the backup");
        assert_eq!(fs::read(&world.blobs()[0]).unwrap(), b"photo");
        // The Mac's row is the same photo, so it is no longer a problem.
        assert_eq!(
            world.get::<i64>("SELECT count(*) FROM v_attachment_problem WHERE guid = 'ATT-PHOTO'"),
            0
        );
        assert_eq!(
            world.all("SELECT kind || ' ' || source_key FROM source ORDER BY source_id"),
            ["mac name:a", "iphone_backup DEVICE-1"]
        );
    }
}

#[test]
fn a_file_that_cannot_be_decrypted_is_noted_and_tried_again() {
    let mut world = World::new();
    world.message("one", 1, 10, "hello");
    world.apple(
        "INSERT INTO attachment (guid, filename, total_bytes)
         VALUES ('PHN-1', '~/Library/SMS/Attachments/p.heic', 5)",
    );
    let mut fake = crate::iphone::tests::Fake::new(world.dir.path().join("backup"), true);
    fake.attachment("p.heic", b"photo");
    let id = fake.files[0].0.clone();
    fake.messages(fs::read(world.dir.path().join("apple.db")).unwrap());
    fake.write();
    fs::write(fake.path(&id), [0; 32]).unwrap();
    let work = world.dir.path().join("work");
    run_backup(&mut world.archive, &fake.unlock(), &work, None, &mut |_| {}).unwrap();
    assert_eq!(world.status("PHN-1"), "unreadable: invalid data");
    assert!(world.blobs().is_empty());

    read_backup(&mut world, &mut fake);
    assert_eq!(world.status("PHN-1"), "stored");
}

#[test]
fn a_backup_replaced_while_copying_stops_the_run() {
    // Whether or not the file can still be read.
    for damaged in [true, false] {
        let mut world = World::new();
        world.apple(
            "INSERT INTO attachment (guid, filename, total_bytes)
             VALUES ('PHN-1', '~/Library/SMS/Attachments/p.heic', 5)",
        );
        let mut fake = crate::iphone::tests::Fake::new(world.dir.path().join("backup"), true);
        fake.attachment("p.heic", b"photo");
        let id = fake.files[0].0.clone();
        fake.messages(fs::read(world.dir.path().join("apple.db")).unwrap());
        fake.write();
        let unlocked = fake.unlock();
        let work = world.dir.path().join("work");
        let result = run_backup(&mut world.archive, &unlocked, &work, None, &mut |now| {
            if now.stage == Stage::Files && now.done == 0 {
                fake.status("new");
                if damaged {
                    fs::write(fake.path(&id), [0; 32]).unwrap();
                }
            }
        });
        let Err(IngestError::Files(err)) = result else {
            panic!("{result:?}");
        };
        assert!(matches!(*err, IngestError::Backup(BackupError::Changed)));
        assert_ne!(world.status("PHN-1"), "stored");
        assert_eq!(fs::read_dir(work).unwrap().count(), 0);
    }
}

#[test]
fn files_of_an_unencrypted_backup_are_checked() {
    let mut world = World::new();
    world.apple(
        "INSERT INTO attachment (guid, filename, total_bytes) VALUES
             ('LINK', '~/Library/SMS/Attachments/link.heic', 5),
             ('SHORT', '~/Library/SMS/Attachments/short.heic', 5)",
    );
    let mut fake = crate::iphone::tests::Fake::new(world.dir.path().join("backup"), false);
    fake.attachment("link.heic", b"photo");
    fake.attachment("short.heic", b"photo");
    fake.messages(fs::read(world.dir.path().join("apple.db")).unwrap());
    fake.write();
    let outside = world.dir.path().join("outside");
    fs::write(&outside, "other").unwrap();
    let link = fake.path(&fake.files[0].0);
    fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(outside, link).unwrap();
    fs::write(fake.path(&fake.files[1].0), "pho").unwrap();
    let work = world.dir.path().join("work");
    run_backup(&mut world.archive, &fake.unlock(), &work, None, &mut |_| {}).unwrap();
    assert_eq!(world.status("LINK"), "unreadable: outside the backup");
    assert_eq!(
        world.status("SHORT"),
        "unreadable: not as long as the backup says"
    );
    assert!(world.blobs().is_empty());
}

/// A property list with one text value, in Apple's binary format.
pub(crate) fn plist(pairs: &[(&str, &str)]) -> Vec<u8> {
    let mut dictionary = Dictionary::new();
    for (key, value) in pairs {
        dictionary.insert((*key).into(), Value::String((*value).into()));
    }
    let mut out = Cursor::new(Vec::new());
    let value = Value::Dictionary(dictionary);
    value.to_writer_binary(&mut out).unwrap();
    out.into_inner()
}

impl World {
    pub(crate) fn change(&self, name: &str, change: &str) {
        let update = format!("UPDATE message SET {change} WHERE guid = ?1");
        assert_eq!(self.apple.execute(&update, [guid(name)]).unwrap(), 1);
    }

    /// A message with [`STYLED`] text and its two Genmoji, one described.
    pub(crate) fn styled_message(&self, name: &str, chat: i64, at: i64) {
        self.message(name, chat, at, "");
        self.body(name, STYLED);
        for (index, description) in [Some("a dancing taco"), None].iter().enumerate() {
            self.apple
                .execute(
                    "INSERT INTO attachment (guid, filename, mime_type, is_sticker,
                                             sticker_user_info, emoji_image_short_description)
                     VALUES (?1, '~/Library/Messages/Attachments/none', 'image/heic', 1, ?2, ?3)",
                    params![
                        format!("ATT-EMOJI{}", index + 1),
                        plist(&[("pid", "com.apple.messages.genmoji")]),
                        description
                    ],
                )
                .unwrap();
            self.apple(
                "INSERT INTO message_attachment_join VALUES (
                            (SELECT max(ROWID) FROM message), last_insert_rowid());",
            );
        }
    }
}

#[test]
fn styles_count_characters_in_the_saved_text() {
    let mut world = World::new();
    world.styled_message("a", 1, 10);
    world.read(1000);
    assert_eq!(
        world.text("a").as_deref(),
        Some("🎉 Hey Sam, big news  see x.y")
    );
    let spans = world.all(
        "SELECT concat_ws('|', s.kind, substr(p.text, start_at + 1, end_at - start_at), s.value,
                          start_at, a.description)
         FROM message_span s JOIN message_part p USING (message_id, part_index)
                             LEFT JOIN attachment a USING (attachment_id) ORDER BY seq",
    );
    assert_eq!(
        spans,
        [
            "mention|Sam|+15550100|6",
            "italic|big|11",
            "bold|big|11",
            "animation|news|big|15",
            "emoji||20|a dancing taco",
            "emoji||20",
            "link|x.y|https://x.y|25",
        ]
    );
}

#[test]
fn unsending_a_styled_message_removes_its_spans() {
    let mut world = World::new();
    world.styled_message("a", 1, 10);
    world.change(
        "a",
        "expressive_send_style_id = 'com.apple.messages.effect.CKHeartEffect'",
    );
    world.read(1000);
    let summary = edit_summary(1, &[], &[0]);
    world
        .apple
        .execute(
            "UPDATE message SET attributedBody = NULL, date_edited = ?1, message_summary_info = ?2",
            params![date(20), summary],
        )
        .unwrap();
    world.read(2000);
    for table in [
        "message_span",
        "attachment",
        "message WHERE effect NOT NULL",
    ] {
        let left: i64 = world.get(&format!("SELECT COUNT(*) FROM {table}"));
        assert_eq!(left, 0, "{table}");
    }
}

#[test]
fn rows_from_an_older_version_are_parsed_again() {
    let mut world = World::new();
    world.styled_message("a", 1, 10);
    world.change(
        "a",
        "expressive_send_style_id = 'com.apple.messages.effect.CKHappyBirthdayEffect'",
    );
    world.read(1000);
    // As an archive from before spans and effects.
    let old = "DELETE FROM message_span; UPDATE message SET effect = NULL;
               UPDATE attachment SET description = NULL, sticker_source = NULL;
               UPDATE message_raw SET parse_version = 1;";
    world.archive.db.execute_batch(old).unwrap();
    let report = world.read(1000);
    // Our reading of it changed, not the message.
    assert_eq!((report.messages_new, report.messages_changed), (0, 0));
    let effect: String = world.get("SELECT effect FROM message");
    assert_eq!(effect, "balloons");
    let count: i64 = world.get("SELECT COUNT(*) FROM message_span");
    assert_eq!(count, 7);
    let described: i64 = world.get("SELECT COUNT(description) FROM attachment");
    assert_eq!(described, 1);
}
