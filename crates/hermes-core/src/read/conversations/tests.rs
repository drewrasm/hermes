//! Tests on made-up databases, saved by a real ingest.

use std::time::Instant;

use super::*;
use crate::{
    archive::{Archive, DATABASE_NAME},
    ingest::tests::{World, date, edit_summary, guid, ms},
};

impl World {
    fn reader(&self) -> Reader {
        Reader::open(self.archive.folder()).unwrap()
    }

    fn list(&self) -> Vec<Conversation> {
        self.reader().conversations(Section::Main).unwrap()
    }

    fn titles(&self) -> Vec<String> {
        self.list().into_iter().map(|c| c.title).collect()
    }
}

fn text(text: &str) -> PreviewContent {
    PreviewContent::Text(text.into())
}

#[test]
fn chats_with_one_person_are_one_conversation() {
    let mut world = World::new();
    world.message("a", 1, 10, "over iMessage");
    world.message("b", 2, 30, "over\n  SMS");
    world.message("c", 3, 20, "see you there");
    world.apple("UPDATE message SET is_from_me = 1, handle_id = 0 WHERE text LIKE 'see%'");
    world.read(1000);

    let list = world.list();
    assert_eq!(world.titles(), ["+15550100", "Lunch club"]);
    let (person, group) = (&list[0], &list[1]);
    assert!(!person.is_group);
    assert_eq!(person.message_count, 2);
    assert_eq!(person.last_message_at_ms, Some(ms(30)));
    // One person, though they have a handle for each service.
    assert_eq!(person.people.len(), 1);
    assert_eq!(person.people[0].addresses, ["+15550100"]);
    let preview = person.preview.as_ref().unwrap();
    assert_eq!(preview.content, text("over SMS"));
    assert_eq!(preview.sender, Sender::Person(person.people[0].clone()));

    assert!(group.is_group);
    assert_eq!(group.people.len(), 2);
    assert_eq!(group.preview.as_ref().unwrap().sender, Sender::Me);
}

#[test]
fn a_group_without_a_name_is_called_by_its_people() {
    let person = |n: i64| Person {
        id: n,
        name: None,
        addresses: vec![format!("p{n}")],
    };
    let people: Vec<Person> = (1..=5).map(person).collect();
    let called = |n: usize| title(Some(" ".into()), &people[..n], true, Some("chat1".into()));
    assert_eq!(called(0), "Unnamed group");
    assert_eq!(called(1), "p1");
    assert_eq!(called(2), "p1 & p2");
    assert_eq!(called(3), "p1, p2 & p3");
    assert_eq!(called(4), "p1, p2, p3 + 1 other");
    assert_eq!(called(5), "p1, p2, p3 + 2 others");
    assert_eq!(title(Some("Us".into()), &people, true, None), "Us");
    assert_eq!(
        title(None, &[], false, Some("+15550100".into())),
        "+15550100"
    );
}

#[test]
fn people_are_called_by_their_names() {
    let mut world = World::new();
    world.message("a", 1, 10, "hi");
    world.message("b", 3, 20, "lunch?");
    world.apple("UPDATE chat SET display_name = NULL");
    let titles = |world: &mut World, as_of, cards: &[_]| {
        world.cards(cards);
        world.read(as_of);
        world.titles()
    };
    let kim = |first, last, company| ("kim", first, last, company, &["+15550100"][..]);
    let sam = ("sam", "Sam", "Fox", "", &["sam@example.com"][..]);
    assert_eq!(
        titles(&mut world, 1, &[kim("Kim", "Lee", "Acme"), sam]),
        ["Kim & Sam", "Kim Lee"]
    );
    let sender = |world: &World| {
        let group = world.list().remove(0);
        let Sender::Person(person) = group.preview.clone().unwrap().sender else {
            panic!("{group:?}")
        };
        group.label(&person).to_owned()
    };
    assert_eq!(sender(&world), "Kim");
    assert_eq!(
        titles(&mut world, 2, &[kim("Sam", "Lee", ""), sam]),
        ["Sam Lee & Sam Fox", "Sam Lee"]
    );
    assert_eq!(sender(&world), "Sam Lee");
    assert_eq!(
        titles(&mut world, 3, &[kim("", "", "Acme"), sam]),
        ["Acme & Sam", "Acme"]
    );
}

#[test]
fn junk_is_listed_apart_and_unknown_senders_are_not() {
    let mut world = World::new();
    world.message("a", 1, 10, "hi");
    world.message("b", 3, 20, "lunch?");
    // Only one of the person's two chats is junk.
    world.apple(
        "UPDATE chat SET is_filtered = 2 WHERE ROWID = 1;
         UPDATE chat SET is_filtered = 1 WHERE ROWID = 3;",
    );
    world.read(1000);
    let kinds = |list: Vec<Conversation>| list.iter().map(|c| c.kind).collect::<Vec<_>>();
    let junk = |world: &World| world.reader().conversations(Section::Junk).unwrap();
    assert_eq!(kinds(world.list()), [Kind::UnknownSender, Kind::Known]);
    assert!(junk(&world).is_empty());

    world.apple("UPDATE chat SET is_filtered = 2 WHERE ROWID = 2");
    world.read(2000);
    assert_eq!(kinds(world.list()), [Kind::UnknownSender]);
    let found = junk(&world);
    assert_eq!(kinds(found.clone()), [Kind::Junk]);
    let by_id = world.reader().conversation(found[0].id).unwrap();
    assert_eq!(by_id.as_ref(), Some(&found[0]));
}

#[test]
fn previews_are_cut_after_tidying() {
    let mut world = World::new();
    world.message("a", 1, 10, &format!("{}visible", " \n".repeat(300)));
    world.message("b", 3, 20, &"é ".repeat(300));
    world.read(1000);
    let previews: Vec<_> = world
        .list()
        .into_iter()
        .map(|c| c.preview.unwrap().content)
        .collect();
    assert_eq!(previews, [text(&"é ".repeat(100)), text("visible")]);
}

#[test]
fn reactions_and_group_events_are_not_previews() {
    let mut world = World::new();
    world.message("a", 3, 10, "lunch?");
    world.message("tap", 3, 20, "Loved");
    world.message("event", 3, 30, "");
    world
        .apple
        .execute(
            "UPDATE message SET associated_message_type = 2000, associated_message_guid = ?2
             WHERE guid = ?1",
            [guid("tap"), format!("p:0/{}", guid("a"))],
        )
        .unwrap();
    world.apple("UPDATE message SET item_type = 2, group_title = 'New' WHERE text = ''");
    world.read(1000);
    let list = world.list();
    assert_eq!(list[0].preview.as_ref().unwrap().content, text("lunch?"));
    // The time belongs to the message next to it.
    assert_eq!(list[0].last_message_at_ms, Some(ms(10)));

    // A group where nothing was ever said.
    let mut quiet = World::new();
    quiet.message("event", 3, 30, "");
    quiet.apple("UPDATE message SET item_type = 2, group_title = 'New'");
    quiet.read(1000);
    let list = quiet.list();
    assert_eq!(list[0].preview, None);
    assert_eq!(list[0].last_message_at_ms, Some(ms(30)));
}

#[test]
fn messages_without_text_say_what_they_are() {
    let mut world = World::new();
    world.message("a", 1, 10, "");
    world.apple(
        "INSERT INTO attachment (ROWID, guid, mime_type, transfer_name)
             VALUES (1, 'ATT-1', 'image/heic', 'salad.heic');
         INSERT INTO message_attachment_join VALUES (1, 1);",
    );
    let file = |name: &str| PreviewContent::File(Some(name.into()));
    for (as_of, change, expected) in [
        (1, "is_sticker = 0", PreviewContent::Photo),
        (2, "is_sticker = 1", PreviewContent::Sticker),
        (
            3,
            "is_sticker = 0, mime_type = 'video/quicktime'",
            PreviewContent::Video,
        ),
        (4, "mime_type = 'audio/mpeg'", PreviewContent::Audio),
        (
            5,
            "mime_type = NULL, uti = 'com.apple.coreaudio-format', transfer_name = 'Audio.caf'",
            PreviewContent::VoiceNote,
        ),
        (
            6,
            "mime_type = 'application/pdf', transfer_name = 'menu.pdf'",
            file("menu.pdf"),
        ),
    ] {
        world.apple(&format!("UPDATE attachment SET {change}"));
        world.read(as_of);
        assert_eq!(world.list()[0].preview.as_ref().unwrap().content, expected);
    }

    let mut world = World::new();
    world.message("a", 1, 10, "");
    world.read(1);
    let content = |world: &World| world.list()[0].preview.clone().unwrap().content;
    assert_eq!(content(&world), PreviewContent::Unknown);
    world
        .apple
        .execute(
            "UPDATE message SET date_edited = ?1, message_summary_info = ?2",
            imessage_database::rusqlite::params![date(20), edit_summary(1, &[], &[0])],
        )
        .unwrap();
    world.read(2);
    assert_eq!(content(&world), PreviewContent::Unsent);
}

#[test]
fn empty_conversations_are_left_out_and_deleted_messages_are_not() {
    let mut world = World::new();
    world.message("a", 1, 10, "hi");
    world.read(1000);
    assert_eq!(world.titles(), ["+15550100"]);
    world.apple(
        "DELETE FROM message; DELETE FROM chat_message_join; DELETE FROM chat_handle_join;
         DELETE FROM chat; DELETE FROM handle;",
    );
    world.read(2000);
    assert_eq!(world.titles(), ["+15550100"]);
    assert_eq!(world.list()[0].people.len(), 1);
}

#[test]
fn an_old_id_finds_what_it_was_merged_into() {
    let mut world = World::new();
    // Another address, not yet known to be the same person.
    world.apple(
        "INSERT INTO chat (ROWID, guid, style, chat_identifier, service_name)
             VALUES (4, 'iMessage;-;sam@example.com', 45, 'sam@example.com', 'iMessage');
         INSERT INTO chat_handle_join VALUES (4, 3);",
    );
    world.message("a", 1, 10, "hi");
    world.message("b", 4, 20, "it's me");
    world.read(1000);
    let ids: Vec<i64> = world.list().iter().map(|c| c.id).collect();
    assert_eq!(ids.len(), 2);

    world.apple("UPDATE handle SET person_centric_id = 'P'");
    world.read(2000);
    let list = world.list();
    assert_eq!(list.len(), 1);
    assert_eq!(
        list[0].people[0].addresses,
        ["+15550100", "sam@example.com"]
    );
    for id in ids {
        let found = world.reader().conversation(id).unwrap().unwrap();
        assert_eq!(found, list[0]);
    }
    assert_eq!(world.reader().conversation(999).unwrap(), None);
}

/// The reason for WAL mode.
#[test]
fn reading_works_while_another_hermes_writes() {
    let mut world = World::new();
    world.message("a", 1, 10, "hi");
    world.read(1000);
    let (reader, second) = (world.reader(), world.reader());
    let before = reader.conversations(Section::Main).unwrap();

    world
        .archive
        .db
        .execute_batch("BEGIN EXCLUSIVE; UPDATE message SET text = 'changed';")
        .unwrap();
    assert_eq!(reader.conversations(Section::Main).unwrap(), before);
    assert_eq!(second.conversations(Section::Main).unwrap(), before);
    assert_eq!(world.list(), before, "opening one works too");
    world.archive.db.execute_batch("COMMIT").unwrap();
    let after = reader.conversations(Section::Main).unwrap();
    assert_eq!(after[0].preview.as_ref().unwrap().content, text("changed"));

    assert!(reader.db.execute("DELETE FROM source", []).is_err());
}

#[test]
fn opening_to_read_never_creates_an_archive() {
    let dir = tempfile::tempdir().unwrap();
    for folder in [dir.path().to_path_buf(), dir.path().join("nothing")] {
        assert!(matches!(
            Reader::open(&folder),
            Err(ArchiveError::Missing(_))
        ));
    }
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

/// Unsent text must leave the `-wal` file too, also when a reader was in the way
/// at first.
#[test]
fn unsent_text_leaves_every_file() {
    let secret = "zyxwvsecret";
    let mut world = World::new();
    world.message("a", 1, 10, secret);
    world.read(1000);
    let folder = world.archive.folder().to_path_buf();
    let holds_secret = || -> Vec<String> {
        let found = std::fs::read_dir(&folder).unwrap().map(Result::unwrap);
        found
            .filter(|file| file.file_type().unwrap().is_file())
            .filter(|file| {
                let content = std::fs::read(file.path()).unwrap();
                content
                    .windows(secret.len())
                    .any(|window| window == secret.as_bytes())
            })
            .map(|file| file.file_name().into_string().unwrap())
            .collect()
    };
    assert_eq!(holds_secret(), [DATABASE_NAME]);

    world
        .apple
        .execute(
            "UPDATE message SET text = NULL, date_edited = ?1, message_summary_info = ?2",
            imessage_database::rusqlite::params![date(20), edit_summary(1, &[], &[0])],
        )
        .unwrap();
    // Don't wait seconds for a reader that won't move.
    let hurry = |db: &Connection| db.pragma_update(None, "busy_timeout", 0).unwrap();
    hurry(&world.archive.db);
    let reader = world.reader();
    reader
        .at_one_moment(|db| {
            db.query_row("SELECT COUNT(*) FROM message", [], |_| Ok(()))?;
            world.read(2000);
            Ok(())
        })
        .unwrap();
    assert!(!holds_secret().is_empty(), "the reader was in the way");
    // The reader is still open, but idle. Closing the archive tries again.
    let World { archive, .. } = world;
    drop(archive);
    assert_eq!(holds_secret(), [""; 0]);

    drop(Archive::open(&folder).unwrap());
    assert_eq!(reader.conversations(Section::Main).unwrap().len(), 1);
}

/// Not a check, a measurement:
/// `cargo test --release -- --ignored --nocapture large_list`
#[test]
#[ignore = "slow; run it to time a long conversation list"]
fn large_list() {
    let mut world = World::new();
    world
        .apple
        .execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 10 UNION ALL SELECT i + 1 FROM n WHERE i < 5009)
             INSERT INTO handle (ROWID, id, service)
             SELECT i, printf('p%d@example.com', i), 'iMessage' FROM n;
             INSERT INTO chat (ROWID, guid, style, chat_identifier, service_name)
             SELECT ROWID, 'iMessage;-;' || id, 45, id, 'iMessage' FROM handle WHERE ROWID >= 10;
             INSERT INTO chat_handle_join SELECT ROWID, ROWID FROM chat WHERE ROWID >= 10;
             WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 99999)
             INSERT INTO message (ROWID, guid, text, service, handle_id, date)
             SELECT i + 1, printf('00000000-0000-0000-0000-%012d', i), 'message ' || i,
                    'iMessage', 10 + i % 5000, (700000000 + i) * 1000000000 FROM n;
             INSERT INTO chat_message_join SELECT handle_id, ROWID FROM message;",
        )
        .unwrap();
    world.read(1000);
    let reader = world.reader();
    for what in ["first", "again"] {
        let start = Instant::now();
        let list = reader.conversations(Section::Main).unwrap();
        println!(
            "{what}: {} conversations in {:.1?}",
            list.len(),
            start.elapsed()
        );
    }
}
