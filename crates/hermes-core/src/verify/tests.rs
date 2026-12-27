//! Tests on made-up databases, saved by a real ingest and then changed.

use super::*;
use crate::ingest::tests::{PHOTO_AND_LINK, TEXT_ONLY, World, bytes, date, edit_summary, guid};

impl World {
    /// Compare the fake `chat.db` as it is now with the archive.
    pub(crate) fn verify(&self, as_of: i64) -> Report {
        let path = self.dir.path().join("apple.db");
        check(&self.archive, &path, "name:a", as_of, &mut |_| {}).unwrap()
    }

    /// Damage the archive, or pretend that ingest got something wrong.
    fn break_archive(&self, sql: &str) {
        self.archive
            .db
            .execute_batch(&format!("PRAGMA foreign_keys = OFF; {sql}"))
            .unwrap();
    }

    /// Take back bubbles of the photo message.
    fn unsend(&self, parts: &[i64]) {
        self.apple
            .execute(
                "UPDATE message SET date_edited = ?1, message_summary_info = ?2",
                params![date(60), edit_summary(2, &[], parts)],
            )
            .unwrap();
        if parts.len() == 2 {
            self.apple("UPDATE message SET attributedBody = NULL, text = NULL;");
        } else {
            self.body("photo", TEXT_ONLY);
        }
    }
}

fn differences_of(counts: &Counts) -> Vec<&str> {
    counts.differences.keys().map(String::as_str).collect()
}

/// A bit of everything: threads, a reaction, a photo and a deleted message.
fn world() -> World {
    let world = World::new();
    world.message("1", 1, 10, "lunch at noon?");
    world.message("2", 3, 20, "hello club");
    world.message("3", 1, 30, "Loved a message");
    world
        .apple
        .execute(
            "UPDATE message SET associated_message_type = 2000, associated_message_guid = ?1
             WHERE guid = ?2",
            [format!("p:0/{}", guid("1")), guid("3")],
        )
        .unwrap();
    world.message("4", 1, 40, "deleted last week");
    world.apple(
        "DELETE FROM chat_message_join WHERE message_id = 4;
         INSERT INTO chat_recoverable_message_join VALUES (1, 4);",
    );
    world.photo_message();
    world
}

#[test]
fn everything_ingested_is_found() {
    let mut world = world();
    world.read(1000);
    // The same snapshot, a later one, and an earlier one.
    for as_of in [1000, 2000, 500] {
        let report = world.verify(as_of);
        assert!(report.is_complete(), "{report:#?}");
        assert!(!report.is_unexplained());
        let seen = [&report.messages, &report.chats, &report.attachments].map(|c| c.seen);
        assert_eq!(seen, [5, 3, 1]);
        assert_eq!(report.messages.kept, 0);
    }
}

#[test]
fn a_new_message_is_not_a_lost_one() {
    let mut world = world();
    world.read(1000);
    world.message("new", 1, 90, "just arrived");
    world.break_archive(&format!(
        "DELETE FROM message_raw WHERE guid = '{}'",
        guid("2")
    ));

    let report = world.verify(2000);
    assert!(!report.is_complete() && report.is_unexplained());
    assert_eq!(
        (report.messages.not_ingested, report.messages.missing),
        (1, 1)
    );
    // Ingest read this one, so it had its chance.
    assert_eq!(world.verify(1000).messages.missing, 2);

    world.read(2000);
    assert!(world.verify(2000).is_complete());
}

#[test]
fn an_older_snapshot_can_have_messages_we_never_saw() {
    let mut world = world();
    world.read(2000);
    world.message("old", 1, 5, "deleted before the first ingest");
    let messages = world.verify(1000).messages;
    assert_eq!((messages.not_ingested, messages.missing), (1, 0));
}

#[test]
fn changes_since_the_last_ingest_are_named() {
    let mut world = world();
    world.read(1000);
    world.apple(
        "UPDATE message SET date_read = 5, payload_data = x'01' WHERE ROWID = 1;
         UPDATE chat SET display_name = 'Dinner club' WHERE ROWID = 3;",
    );
    let report = world.verify(2000);
    assert!(!report.is_complete() && !report.is_unexplained());
    assert_eq!((report.messages.changed, report.messages.wrong), (1, 0));
    assert_eq!(
        differences_of(&report.messages),
        ["message.date_read", "message.payload_data"]
    );
    assert_eq!(differences_of(&report.chats), ["chat.display_name"]);
    // Had ingest read it like this, there would be no excuse.
    let report = world.verify(1000);
    assert_eq!((report.messages.changed, report.messages.wrong), (0, 1));

    world.read(2000);
    assert!(world.verify(2000).is_complete());
}

#[test]
fn a_damaged_archive_does_not_pass() {
    let other = "'iMessage;+;chat1'";
    for (sql, what) in [
        (
            "UPDATE message_raw SET row_json = json_set(row_json, '$.text', 'x') WHERE raw_id = 1",
            "message.text",
        ),
        (
            "UPDATE message_raw SET row_json = json_remove(row_json, '$.date') WHERE raw_id = 1",
            "message.date",
        ),
        (
            "UPDATE message_raw SET attributed_body = NULL",
            "message.attributedbody",
        ),
        (
            "UPDATE message_raw SET handle_id = 3 WHERE raw_id = 1",
            "message.handle_id: person",
        ),
        (
            "DELETE FROM message_chat_raw WHERE chat_guid = 'iMessage;+;chat1'",
            "message: link to its chat",
        ),
        // The recoverable message has no other link.
        (
            "DELETE FROM message_chat_raw WHERE message_guid LIKE '%4'",
            "message: link to its chat",
        ),
        (
            "DELETE FROM message_attachment_raw",
            "message: link to its attachment",
        ),
        (
            "DELETE FROM message WHERE message_id = 1",
            "message: not where the app looks",
        ),
        ("DELETE FROM reaction", "message: not where the app looks"),
    ] {
        let mut world = world();
        world.read(1000);
        world.break_archive(sql);
        let report = world.verify(1000);
        assert_eq!(report.messages.wrong, 1, "{sql}");
        assert_eq!(differences_of(&report.messages), [what], "{sql}");
        assert!(report.chats.is_complete() && report.attachments.is_complete());
    }
    for (sql, what) in [
        (
            format!("UPDATE chat_raw SET links_json = '{{}}' WHERE guid = {other}"),
            "chat: its members",
        ),
        (
            format!("DELETE FROM chat WHERE guid = {other}"),
            "chat: not where the app looks",
        ),
    ] {
        let mut world = world();
        world.read(1000);
        world.break_archive(&sql);
        assert_eq!(differences_of(&world.verify(1000).chats), [what]);
    }
    let mut world = world();
    world.read(1000);
    world.break_archive("DELETE FROM attachment_raw");
    assert_eq!(world.verify(1000).attachments.missing, 1);
}

#[test]
fn links_between_chats_are_checked() {
    let mut world = world();
    world.apple(
        "INSERT INTO chat_lookup VALUES ('+15550100', 'iMessage', 1), ('+15550100', 'SMS', 2);",
    );
    world.read(1000);
    assert_eq!(world.get::<i64>("SELECT count(*) FROM chat_link"), 1);
    assert!(world.verify(1000).is_complete());
    world.break_archive(
        "UPDATE chat_raw SET links_json = json_remove(links_json, '$.linked_chats')",
    );
    let chats = world.verify(1000).chats;
    assert_eq!(chats.wrong, 2);
    assert_eq!(differences_of(&chats), ["chat: link to another chat"]);
}

/// The archive may rightly have another version than Apple does now.
#[test]
fn a_better_version_in_the_archive_is_fine() {
    let mut world = world();
    world.photo_only_unsent_then_back();
    let report = world.verify(3000);
    assert!(report.is_complete(), "{report:#?}");
    assert_eq!(report.messages.kept, 1);
    assert_eq!(report.attachments.unsent, 1);
}

impl World {
    /// Ingest an unsent message, then have Apple show it as it was before.
    fn photo_only_unsent_then_back(&mut self) {
        self.apple("DELETE FROM message WHERE ROWID < 5;");
        self.unsend(&[0, 1]);
        self.read(2000);
        self.apple
            .execute(
                "UPDATE message SET date_edited = 0, message_summary_info = NULL,
                                    attributedBody = ?1",
                [bytes(PHOTO_AND_LINK)],
            )
            .unwrap();
    }
}

#[test]
fn attachments_of_unsent_bubbles_are_not_missed() {
    for parts in [&[0, 1][..], &[0]] {
        let mut world = World::new();
        world.photo_message();
        world.read(1000);
        world.unsend(parts);
        world.read(2000);
        for as_of in [2000, 3000] {
            let report = world.verify(as_of);
            assert!(report.is_complete(), "{parts:?}: {report:#?}");
            assert_eq!(report.attachments.unsent, 1);
        }
    }
}

/// Taking back the text is no excuse for losing the photo.
#[test]
fn a_remaining_photo_is_missed() {
    let mut world = World::new();
    world.photo_message();
    world
        .apple
        .execute(
            "UPDATE message SET date_edited = ?1, message_summary_info = ?2",
            params![date(60), edit_summary(2, &[], &[1])],
        )
        .unwrap();
    world.read(1000);
    assert!(world.verify(1000).is_complete());
    world.break_archive("DELETE FROM message_attachment_raw; DELETE FROM attachment_raw;");
    let report = world.verify(1000);
    assert_eq!(
        differences_of(&report.messages),
        ["message: link to its attachment"]
    );
    assert_eq!(
        (report.attachments.missing, report.attachments.unsent),
        (1, 0)
    );
}

#[test]
fn a_row_we_do_not_understand_is_still_saved() {
    let mut world = world();
    world.apple("UPDATE message SET date_read = 'yesterday' WHERE ROWID = 1;");
    world.read(1000);
    let report = world.verify(1000);
    assert!(report.is_complete());
    assert_eq!(report.messages.not_understood, 1);
}

#[test]
fn a_row_without_a_guid_does_not_pass() {
    let mut world = world();
    world.apple("INSERT INTO message (date) VALUES (1); INSERT INTO attachment DEFAULT VALUES;");
    world.read(1000);
    let report = world.verify(1000);
    assert!(!report.is_complete());
    assert_eq!(
        (report.messages.no_guid, report.attachments.no_guid),
        (1, 1)
    );
}

#[test]
fn a_live_run_never_leaves_its_snapshot() {
    let mut world = world();
    let db = world.dir.path().join("apple.db");
    let folder = world.dir.path().canonicalize().unwrap().join("snapshots");
    let left = || fs::read_dir(&folder).unwrap().count();
    world.read(1000);
    // From a run that was killed.
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("chat-20200101T000000.000Z.db"), "old").unwrap();

    let report = run_live(&world.archive, &db, "name:a", &folder, &mut |_| {}).unwrap();
    assert!(report.is_complete());
    assert_eq!(report.leftover_snapshot, None);
    assert_eq!(left(), 0);

    world.apple("INSERT INTO chat_message_join VALUES (1, 'not a number');");
    assert!(run_live(&world.archive, &db, "name:a", &folder, &mut |_| {}).is_err());
    assert_eq!(left(), 0);
}

#[test]
fn an_archive_of_another_mac_says_nothing_about_this_one() {
    let mut world = world();
    world.read(1000);
    let input = Input::Snapshot(world.dir.path().join("apple.db"));
    let mac = Mac::Named("b".into());
    assert!(matches!(
        run(&world.archive, &input, &mac, |_| {}),
        Err(IngestError::NeverIngested)
    ));
}
