//! Tests on made-up databases, saved by a real ingest and then changed.

use super::*;
use crate::ingest::tests::{PHOTO_AND_LINK, TEXT_ONLY, World, bytes, date, edit_summary, guid};

impl World {
    /// Compare the fake `chat.db` as it is now with the archive.
    pub(crate) fn verify(&self, as_of: i64) -> Report {
        self.check(as_of, false)
    }

    fn check(&self, as_of: i64, repair: bool) -> Report {
        let path = self.dir.path().join("apple.db");
        check(
            &self.archive,
            &path,
            "name:a",
            as_of,
            &self.root,
            repair,
            &mut |_| {},
        )
        .unwrap()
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

fn passes(report: &Report) -> bool {
    report.verdict() != Verdict::NotVerified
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
        assert!(passes(&report), "{report:#?}");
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
    assert!(!passes(&report) && report.is_unexplained());
    assert_eq!(
        (report.messages.not_ingested, report.messages.missing),
        (1, 1)
    );
    // Ingest read this one, so it had its chance.
    assert_eq!(world.verify(1000).messages.missing, 2);

    world.read(2000);
    assert!(passes(&world.verify(2000)));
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
    assert!(!passes(&report) && !report.is_unexplained());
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
    assert!(passes(&world.verify(2000)));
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
            "message: not as the app needs it",
        ),
        ("DELETE FROM reaction", "message: not as the app needs it"),
    ] {
        let mut world = world();
        world.read(1000);
        world.break_archive(sql);
        let report = world.verify(1000);
        assert_eq!(report.messages.wrong, 1, "{sql}");
        assert!(
            differences_of(&report.messages).contains(&what),
            "{sql}: {:?}",
            report.messages.differences
        );
        assert!(report.chats.is_complete() && report.attachments.is_complete());
    }
    for (sql, what) in [
        (
            format!("UPDATE chat_raw SET links_json = '{{}}' WHERE guid = {other}"),
            "chat: its members",
        ),
        (
            format!("DELETE FROM chat WHERE guid = {other}"),
            "chat: not as the app needs it",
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
    assert!(passes(&world.verify(1000)));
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
    assert!(passes(&report), "{report:#?}");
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
            assert!(passes(&report), "{parts:?}: {report:#?}");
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
    assert!(passes(&world.verify(1000)));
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
    // Nor is having read a newer snapshot.
    let report = world.verify(500);
    assert!(!passes(&report));
    assert_eq!(report.attachments.unsent, 0);
}

/// Apple shows the photo again, but the archive knows it was taken back.
#[test]
fn a_photo_unsent_in_the_archive_only_is_not_missed() {
    let mut world = World::new();
    world.photo_message();
    world.unsend(&[0]);
    world.read(1000);
    world
        .apple
        .execute(
            "UPDATE message SET date_edited = 0, message_summary_info = NULL,
                                attributedBody = ?1",
            [bytes(PHOTO_AND_LINK)],
        )
        .unwrap();
    let report = world.verify(2000);
    assert!(passes(&report), "{report:#?}");
    assert_eq!((report.messages.kept, report.attachments.unsent), (1, 1));
}

#[test]
fn links_the_app_reads_are_checked() {
    for sql in [
        "UPDATE message SET chat_id = NULL WHERE message_id = 1",
        "UPDATE message SET chat_id = 3 WHERE message_id = 1",
        "UPDATE message SET handle_id = NULL WHERE message_id = 1",
        "UPDATE reaction SET chat_id = NULL",
        "UPDATE reaction SET handle_id = 3",
        "DELETE FROM message_attachment",
    ] {
        let mut world = world();
        world.read(1000);
        world.break_archive(sql);
        // Whatever Apple has done since, this is our own mistake.
        for as_of in [500, 1000, 2000] {
            let messages = world.verify(as_of).messages;
            assert_eq!((messages.wrong, messages.changed), (1, 0), "{sql}");
            assert_eq!(
                differences_of(&messages),
                ["message: not as the app needs it"]
            );
        }
    }
    let mut world = world();
    world.read(1000);
    world.break_archive("UPDATE chat SET conversation_id = NULL WHERE chat_id = 3");
    assert_eq!(world.verify(1000).chats.wrong, 1);
}

#[test]
fn a_newer_look_does_not_excuse_the_wrong_person() {
    let mut world = world();
    world.read(1000);
    world.break_archive(
        "UPDATE message_raw SET handle_id = 3 WHERE raw_id = 1;
         UPDATE message SET handle_id = 3 WHERE message_id = 1;",
    );
    let report = world.verify(500);
    assert!(!passes(&report));
    assert_eq!(
        differences_of(&report.messages),
        ["message.handle_id: person"]
    );
}

#[test]
fn an_empty_chat_guid_is_no_guid() {
    let mut world = world();
    world.apple("INSERT INTO chat (guid, chat_identifier, service_name) VALUES ('', 'x', 'SMS');");
    let report = world.read(1000);
    assert_eq!(report.problems["chat.guid: missing"], 1);
    let chats = world.verify(1000).chats;
    assert_eq!((chats.no_guid, chats.wrong), (1, 0));
}

/// Neither the attachment nor its message says what to call it.
#[test]
fn an_attachment_of_a_message_without_a_guid_is_reported() {
    let mut world = World::new();
    world.apple(
        "INSERT INTO message (ROWID, date) VALUES (1, 1);
         INSERT INTO attachment (ROWID) VALUES (1);
         INSERT INTO message_attachment_join VALUES (1, 1);",
    );
    assert_eq!(world.read(1000).problems["attachment.guid: missing"], 1);
    assert_eq!(world.verify(1000).attachments.no_guid, 1);
}

#[test]
fn a_row_we_do_not_understand_is_still_saved() {
    let mut world = world();
    world.apple("UPDATE message SET date_read = 'yesterday' WHERE ROWID = 1;");
    world.read(1000);
    let report = world.verify(1000);
    assert!(passes(&report));
    assert_eq!(report.messages.not_understood, 1);
}

#[test]
fn a_row_without_a_guid_does_not_pass() {
    let mut world = world();
    world.apple("INSERT INTO message (date) VALUES (1); INSERT INTO attachment DEFAULT VALUES;");
    world.read(1000);
    let report = world.verify(1000);
    assert!(!passes(&report));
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

    let report = run_live(
        &world.archive,
        &db,
        "name:a",
        &folder,
        &world.root,
        false,
        &mut |_| {},
    )
    .unwrap();
    assert!(passes(&report));
    assert_eq!(report.leftover_snapshot, None);
    assert_eq!(left(), 0);

    world.apple("INSERT INTO chat_message_join VALUES (1, 'not a number');");
    assert!(
        run_live(
            &world.archive,
            &db,
            "name:a",
            &folder,
            &world.root,
            false,
            &mut |_| {}
        )
        .is_err()
    );
    assert_eq!(left(), 0);
}

#[test]
fn an_archive_of_another_mac_says_nothing_about_this_one() {
    let mut world = world();
    world.read(1000);
    let input = Input::Snapshot(world.dir.path().join("apple.db"));
    let mac = Mac::Named("b".into());
    assert!(matches!(
        run(&world.archive, &input, &mac, None, false, |_| {}),
        Err(IngestError::NeverIngested)
    ));
}

fn reasons(counts: &BTreeMap<String, u64>) -> Vec<&str> {
    counts.keys().map(String::as_str).collect()
}

#[test]
fn files_are_compared_with_their_originals() {
    let mut world = World::new();
    world.attachment("SAME", "same.png");
    world.file("same.png", "same");
    world.attachment("DELETED", "deleted.png");
    let deleted = world.file("deleted.png", "deleted");
    world.read(1000);
    let report = world.verify(1000);
    assert_eq!(report.verdict(), Verdict::Verified);
    assert_eq!((report.files.archived, report.files.matching), (2, 2));

    // Our copy is enough.
    fs::remove_file(deleted).unwrap();
    let report = world.verify(1000);
    assert_eq!(report.verdict(), Verdict::Verified);
    assert_eq!((report.files.matching, report.files.only_archived), (1, 1));

    world.attachment("NOWHERE", "nowhere.png");
    world.read(2000);
    let report = world.verify(2000);
    assert_eq!(report.verdict(), Verdict::FilesMissing);
    assert_eq!(reasons(&report.files.missing), ["no file at its path"]);

    // Downloaded since.
    world.file("nowhere.png", "found");
    let report = world.verify(2000);
    assert_eq!(report.verdict(), Verdict::NotVerified);
    assert_eq!(report.files.not_copied, 1);
}

#[test]
fn originals_that_changed_do_not_pass() {
    let mut world = World::new();
    world.attachment("ATT", "film.mov");
    world.file("film.mov", "12345");
    world.read(1000);
    for (now, expected) in [("1234567", (1, 0)), ("54321", (0, 1)), ("123", (0, 1))] {
        world.file("film.mov", now);
        let report = world.verify(1000);
        assert_eq!(report.verdict(), Verdict::NotVerified);
        assert_eq!((report.files.grown, report.files.different), expected);
        assert!(report.files.damaged.is_empty());
    }
}

/// Also those of messages that are only in the archive now.
#[test]
fn damaged_files_do_not_pass() {
    use std::os::unix::fs::symlink;
    let mut world = World::new();
    world.attachment("ATT", "a.png");
    let original = world.file("a.png", "hello");
    world.read(1000);
    let blob = world.blobs().remove(0);
    for deleted in [false, true] {
        if deleted {
            world.apple("DELETE FROM attachment;");
            world.read(2000);
        }
        let damage = || {
            let report = world.verify(2000);
            assert_eq!(report.verdict(), Verdict::NotVerified);
            assert_eq!(report.files.matching, u64::from(!deleted));
            reasons(&report.files.damaged).join(" ")
        };
        fs::write(&blob, "HELLO").unwrap();
        assert_eq!(damage(), "wrong contents");
        fs::write(&blob, "hell").unwrap();
        assert_eq!(damage(), "wrong size");
        fs::remove_file(&blob).unwrap();
        assert_eq!(damage(), "not there");
        symlink(&original, &blob).unwrap();
        assert_eq!(damage(), "not a file");
        fs::remove_file(&blob).unwrap();
        fs::write(&blob, "hello").unwrap();
        assert_eq!(world.verify(2000).verdict(), Verdict::Verified);
    }
}

#[test]
fn files_we_cannot_check_do_not_pass() {
    let mut world = World::new();
    world.attachment("ATT", "a.png");
    world.file("a.png", "hello");
    world.attachment("ODD", "b.png");
    world.apple("UPDATE attachment SET uti = x'01' WHERE guid = 'ODD';");
    world.read(1000);
    world.root = Root::Unknown;
    let report = world.verify(1000);
    assert_eq!(report.verdict(), Verdict::NotVerified);
    assert_eq!(
        reasons(&report.files.unreadable),
        ["no attachment folder given", "unknown format"]
    );
}

#[test]
fn repair_puts_back_only_what_it_can_prove() {
    use std::os::unix::fs::symlink;
    let mut world = World::new();
    world.attachment("ATT", "a.png");
    let original = world.file("a.png", "hello");
    // The same file twice is one repair.
    world.attachment("TWIN", "b.png");
    world.file("b.png", "hello");
    world.read(1000);
    let blob = world.blobs().remove(0);
    let elsewhere = world.dir.path().join("elsewhere");
    fs::write(&elsewhere, "not ours").unwrap();
    let break_it: [&dyn Fn(); 4] = [
        &|| fs::write(&blob, "HELLO").unwrap(),
        &|| fs::remove_file(&blob).unwrap(),
        &|| fs::remove_dir_all(blob.parent().unwrap()).unwrap(),
        &|| {
            fs::remove_file(&blob).unwrap();
            symlink(&elsewhere, &blob).unwrap();
        },
    ];
    for damage in break_it {
        damage();
        // Not unless asked.
        assert_eq!(world.verify(1000).verdict(), Verdict::NotVerified);
        let report = world.check(1000, true);
        assert_eq!(report.verdict(), Verdict::Verified, "{:?}", report.files);
        assert_eq!(report.files.repaired, 1);
        assert_eq!(world.blobs_and_leftovers(), std::slice::from_ref(&blob));
        assert!(!blob.is_symlink());
        assert_eq!(fs::read(&blob).unwrap(), b"hello");
        assert_eq!(world.check(1000, true).files.repaired, 0);
    }
    assert_eq!(fs::read(&elsewhere).unwrap(), b"not ours");

    // An original that isn't what we saved is no use, and neither is none.
    world.file("b.png", "HELP!");
    fs::remove_file(&original).unwrap();
    fs::write(&blob, "HELLO").unwrap();
    let report = world.check(1000, true);
    assert_eq!(report.verdict(), Verdict::NotVerified);
    assert_eq!((report.files.repaired, report.files.different), (0, 1));
    assert_eq!(reasons(&report.files.damaged), ["wrong contents"]);
    assert_eq!(fs::read(&blob).unwrap(), b"HELLO");
}

/// A good copy stays, even if the original has changed.
#[test]
fn repair_does_not_touch_good_copies() {
    let mut world = World::new();
    world.attachment("ATT", "a.png");
    world.file("a.png", "hello");
    world.read(1000);
    let blob = world.blobs().remove(0);
    for now in ["HELLO", "hello and more"] {
        world.file("a.png", now);
        let report = world.check(1000, true);
        assert_eq!(report.verdict(), Verdict::NotVerified);
        assert_eq!(report.files.repaired, 0);
        assert_eq!(fs::read(&blob).unwrap(), b"hello");
    }
}

#[test]
fn a_repair_that_fails_is_reported() {
    let mut world = World::new();
    world.attachment("ATT", "a.png");
    world.file("a.png", "hello");
    // Two attachments, but one file.
    world.attachment("TWIN", "b.png");
    world.file("b.png", "hello");
    world.read(1000);
    let blob = world.blobs().remove(0);
    let folder = blob.parent().unwrap();
    // A link in place of the folder could lead anywhere.
    let outside = world.dir.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::remove_dir_all(folder).unwrap();
    std::os::unix::fs::symlink(&outside, folder).unwrap();
    let report = world.check(1000, true);
    assert_eq!(report.verdict(), Verdict::NotVerified);
    assert_eq!(reasons(&report.files.damaged), ["in a linked folder"]);
    assert_eq!(
        report.files.not_repaired,
        BTreeMap::from([("not a directory".into(), 1)])
    );
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
}

impl World {
    /// Every file in the archive's `blobs` folder, however deep.
    fn blobs_and_leftovers(&self) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut folders = vec![self.archive.folder().join("blobs")];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                } else {
                    found.push(path);
                }
            }
        }
        found
    }
}

#[test]
fn files_outside_the_archive_do_not_count() {
    let mut world = World::new();
    world.attachment("ATT", "a.png");
    world.file("a.png", "hello");
    world.read(1000);
    let blob = world.blobs().remove(0);
    let outside = world.dir.path().join("outside");
    for folder in [
        blob.parent().unwrap(),
        &world.archive.folder().join("blobs"),
    ] {
        fs::rename(folder, &outside).unwrap();
        std::os::unix::fs::symlink(&outside, folder).unwrap();
        assert_eq!(fs::read(&blob).unwrap(), b"hello");
        let report = world.verify(1000);
        assert_eq!(report.verdict(), Verdict::NotVerified);
        assert_eq!(reasons(&report.files.damaged), ["in a linked folder"]);
        fs::remove_file(folder).unwrap();
        fs::rename(&outside, folder).unwrap();
    }
    assert_eq!(world.verify(1000).verdict(), Verdict::Verified);
}

/// As ingest would, which keeps the newer file.
#[test]
fn an_older_snapshot_may_name_another_file() {
    let mut world = World::new();
    world.attachment("ATT", "new.png");
    world.file("new.png", "the new one");
    let old = world.file("old.png", "old");
    world.read(2000);
    world.apple("UPDATE attachment SET filename = '~/Library/Messages/Attachments/old.png';");
    let report = world.verify(1000);
    assert_eq!(report.verdict(), Verdict::Verified, "{report:#?}");
    assert_eq!(report.files.superseded, 1);
    // A newer one that names another file is a change we missed.
    assert_eq!(world.verify(3000).verdict(), Verdict::NotVerified);

    // The same file with other contents is no older version.
    world.apple(
        "UPDATE attachment SET filename = '~/Library/Messages/Attachments/new.png', uti = 'x';",
    );
    fs::remove_file(old).unwrap();
    world.file("new.png", "THE NEW ONE");
    let report = world.verify(1000);
    assert_eq!((report.attachments.kept, report.files.different), (1, 1));
}

/// Ingest stopped between deleting a file nothing uses and its row.
#[test]
fn a_file_nothing_uses_may_be_gone() {
    let mut world = World::new();
    world.read(1000);
    world.break_archive(&format!(
        "INSERT INTO file_blob VALUES ('{}', NULL, 5, 0)",
        "a".repeat(64)
    ));
    let report = world.verify(1000);
    assert_eq!(report.verdict(), Verdict::Verified);
    assert_eq!(report.files.archived, 0);
}

/// The file may be fine, so replacing it could lose a good copy.
#[test]
fn repair_leaves_what_may_be_intact() {
    use std::os::unix::fs::PermissionsExt;
    let mut world = World::new();
    world.attachment("ATT", "a.png");
    world.file("a.png", "hello");
    world.read(1000);
    let blob = world.blobs().remove(0);
    let mode = |mode| fs::set_permissions(&blob, fs::Permissions::from_mode(mode)).unwrap();
    mode(0);
    let report = world.check(1000, true);
    assert_eq!(report.verdict(), Verdict::NotVerified);
    assert_eq!(reasons(&report.files.damaged), ["permission denied"]);
    assert_eq!(
        reasons(&report.files.not_repaired),
        ["it may not be damaged"]
    );
    assert_eq!(fs::metadata(&blob).unwrap().permissions().mode() & 0o777, 0);
    mode(0o600);
    assert_eq!(world.check(1000, true).verdict(), Verdict::Verified);

    // A new copy can't fix our record of its size, there or not.
    world.break_archive("UPDATE file_blob SET size_bytes = 6");
    for _ in 0..2 {
        let report = world.check(1000, true);
        assert_eq!(report.verdict(), Verdict::NotVerified);
        assert_eq!(report.files.repaired, 0);
        assert_eq!(reasons(&report.files.damaged), ["wrong size on record"]);
        fs::remove_file(&blob).unwrap();
    }
}

#[test]
fn a_file_saved_from_another_device_is_not_missing() {
    let mut world = World::new();
    world.photo_message();
    world.read(1000);
    let missing = |report: &Report| report.files.missing.values().sum::<u64>();
    assert_eq!(missing(&world.verify(1000)), 1);

    // The other device has the file. Then look at the first one again.
    let apple = world.dir.path().join("apple.db");
    let first = std::fs::read(&apple).unwrap();
    world.other_device();
    let photo = world.file("x/p.heic", "a photo");
    world.try_read("name:b", 500).unwrap();
    std::fs::remove_file(photo).unwrap();
    std::fs::write(&apple, first).unwrap();
    let report = world.verify(1000);
    assert_eq!((missing(&report), report.files.only_archived), (0, 1));
    assert_eq!(report.verdict(), Verdict::Verified);

    // It has been downloaded here since. The same bytes are saved, others aren't.
    world.file("x/p.heic", "a photo");
    let report = world.verify(1000);
    assert_eq!((report.files.matching, report.files.not_copied), (1, 0));
    assert_eq!(report.verdict(), Verdict::Verified);
    world.file("x/p.heic", "another");
    let report = world.verify(1000);
    assert_eq!((report.files.matching, report.files.not_copied), (0, 1));
    assert_eq!(report.verdict(), Verdict::NotVerified);
}
