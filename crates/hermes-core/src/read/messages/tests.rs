//! Tests on made-up databases, saved by a real ingest.

use imessage_database::rusqlite::params;

use super::*;
use crate::{
    ingest::tests::{World, date, edit_summary, guid, ms, plist},
    read::{FileKind, FileState, Section, StickerSource, Words},
};

impl World {
    /// The only conversation there is with this title.
    fn conversation(&self, title: &str) -> Place {
        let reader = Reader::open(self.archive.folder()).unwrap();
        let list = reader.conversations(Section::Main).unwrap();
        let found = list.iter().find(|c| c.title == title);
        Place::Conversation(found.unwrap_or_else(|| panic!("no {title}")).id)
    }

    fn page(&self, place: Place, start: Start, limit: usize) -> Option<Page> {
        let reader = Reader::open(self.archive.folder()).unwrap();
        reader.messages(place, start, limit).unwrap()
    }

    /// Every message with the person in chats 1 and 2.
    fn sam(&self) -> Vec<Message> {
        let place = self.conversation("+15550100");
        self.page(place, Start::Latest, 1000).unwrap().messages
    }

    /// Turn a message into a reaction to a bubble of another.
    fn react(&self, name: &str, code: i64, target: &str) {
        self.apple
            .execute(
                "UPDATE message SET associated_message_type = ?2, associated_message_guid = ?3
                 WHERE guid = ?1",
                params![guid(name), code, format!("p:0/{}", guid(target))],
            )
            .unwrap();
    }

    fn reply(&self, name: &str, target: &str, part: &str) {
        self.apple
            .execute(
                "UPDATE message SET thread_originator_guid = ?2, thread_originator_part = ?3
                 WHERE guid = ?1",
                [&guid(name), &guid(target), part],
            )
            .unwrap();
    }
}

fn texts(page: &Page) -> Vec<&str> {
    page.messages
        .iter()
        .map(|m| m.parts[0].text.as_deref().unwrap())
        .collect()
}

fn kinds(part: &Part) -> Vec<ReactionKind> {
    part.reactions.iter().map(|r| r.kind.clone()).collect()
}

#[test]
fn pages_go_both_ways_through_all_chats() {
    let mut world = World::new();
    // Over iMessage and SMS in turn; c and d at the same moment.
    for (index, name) in ["a", "b", "c", "d", "e", "f"].iter().enumerate() {
        let at = if *name == "d" { 20 } else { index as i64 * 10 };
        world.message(name, 1 + index as i64 % 2, at, name);
    }
    world.message("x", 3, 25, "someone else's");
    world.read(1000);
    let place = world.conversation("+15550100");
    let page = |start, limit| world.page(place, start, limit).unwrap();
    let check = |page: &Page, expected: &[&str], older: bool, newer: bool| {
        assert_eq!(texts(page), expected);
        assert_eq!((page.has_older, page.has_newer), (older, newer));
    };

    let all = page(Start::Latest, 6);
    check(&all, &["a", "b", "c", "d", "e", "f"], false, false);
    let id = |name: &str| all.messages[texts(&all).iter().position(|t| *t == name).unwrap()].id;

    check(&page(Start::Latest, 2), &["e", "f"], true, false);
    check(&page(Start::Before(id("e")), 2), &["c", "d"], true, true);
    // Between two sent at the same time.
    check(
        &page(Start::Before(id("d")), 9),
        &["a", "b", "c"],
        false,
        true,
    );
    check(&page(Start::After(id("c")), 2), &["d", "e"], true, true);
    check(&page(Start::After(id("d")), 2), &["e", "f"], true, false);
    check(&page(Start::After(id("f")), 2), &[], true, false);

    check(
        &page(Start::Around(id("c")), 3),
        &["b", "c", "d"],
        true,
        true,
    );
    check(
        &page(Start::Around(id("a")), 3),
        &["a", "b", "c"],
        false,
        true,
    );
    check(
        &page(Start::Around(id("f")), 3),
        &["d", "e", "f"],
        true,
        false,
    );
    check(&page(Start::Around(id("c")), 1), &["c"], true, true);

    check(&page(Start::Date(ms(20)), 2), &["c", "d"], true, true);
    check(&page(Start::Date(ms(41)), 2), &["e", "f"], true, false);
    check(&page(Start::Date(ms(99)), 2), &["e", "f"], true, false);
    check(&page(Start::Date(0), 2), &["a", "b"], false, true);

    assert_eq!(world.page(Place::Conversation(999), Start::Latest, 5), None);
    let other = world.conversation("Lunch club");
    assert_eq!(world.page(other, Start::Around(id("a")), 5), None);
}

#[test]
fn the_last_reaction_of_each_person_counts() {
    let mut world = World::new();
    world.message("a", 1, 10, "lunch?");
    let read = |world: &mut World, as_of| {
        world.read(as_of);
        world.sam()[0].parts[0].clone()
    };
    world.message("r1", 1, 20, "");
    world.react("r1", 2000, "a");
    let part = read(&mut world, 1);
    assert_eq!(kinds(&part), [ReactionKind::Loved]);
    assert_eq!(part.reactions[0].at_ms, ms(20));

    // Apple replaces its row when they change their mind, over SMS here.
    world.apple("DELETE FROM message WHERE associated_message_type != 0");
    world.message("r2", 2, 30, "");
    world.react("r2", 2001, "a");
    world.apple("UPDATE message SET handle_id = 2 WHERE associated_message_type != 0");
    world.message("mine", 1, 25, "");
    world.react("mine", 2003, "a");
    world.apple(
        "UPDATE message SET is_from_me = 1, handle_id = 0 WHERE associated_message_type = 2003",
    );
    let part = read(&mut world, 2);
    assert_eq!(kinds(&part), [ReactionKind::Laughed, ReactionKind::Liked]);
    assert_eq!(part.reactions[0].sender, Sender::Me);

    // Removing it says which one, but whichever it was, it was the last.
    world.message("r3", 1, 40, "");
    world.react("r3", 3000, "a");
    assert_eq!(kinds(&read(&mut world, 3)), [ReactionKind::Laughed]);

    // Placed stickers stay, next to a reaction.
    for (name, at, code) in [("s1", 50, 1000), ("s2", 51, 1000), ("r4", 52, 2004)] {
        world.message(name, 1, at, "");
        world.react(name, code, "a");
    }
    let part = read(&mut world, 4);
    assert_eq!(part.stickers.len(), 2);
    assert_eq!(
        kinds(&part),
        [ReactionKind::Laughed, ReactionKind::Emphasized]
    );
    assert_eq!(world.sam().len(), 1, "reactions are not messages");
}

#[test]
fn replies_quote_the_original() {
    let mut world = World::new();
    world.photo_message();
    world.message("words", 1, 60, "nice photo");
    world.message("link", 1, 61, "nice link");
    world.message("again", 2, 62, "very");
    world.message("lost", 1, 63, "what?");
    world.reply("words", "photo", "0:0:1");
    world.reply("again", "photo", "0:0:1");
    world.reply("link", "words", "0:0:10");
    world.reply("lost", "nothing", "0:0:1");
    world.read(1000);
    let found = world.sam();
    let quote = |at: usize| found[at].reply_to.as_ref().unwrap().original.as_ref();
    assert_eq!(quote(1).unwrap().message_id, found[0].id);
    assert_eq!(quote(1).unwrap().content, PreviewContent::Photo);
    assert_eq!(
        quote(2).unwrap().content,
        PreviewContent::Text("nice photo".into())
    );
    assert_eq!(quote(4), None);
    assert_eq!(found[0].reply_to, None);
    let counts = |m: &Message| m.parts.iter().map(|p| p.reply_count).sum::<u64>();
    assert_eq!(found[0].parts[0].reply_count, 2);
    assert_eq!(
        found.iter().map(counts).collect::<Vec<_>>(),
        [2, 1, 0, 0, 0]
    );
}

#[test]
fn a_photo_two_devices_have_is_one_file() {
    let mut world = World::new();
    world.photo_message();
    world.read(1);
    let photo = |world: &World| {
        let found = world.sam();
        assert_eq!(found[0].other_files, []);
        assert_eq!(found[0].parts[0].kind, PartKind::File);
        assert_eq!(found[0].parts[0].files.len(), 1);
        assert_eq!(found[0].links.len(), 1);
        found[0].parts[0].files[0].clone()
    };
    let before = photo(&world);
    assert_eq!(before.kind, FileKind::Photo);
    assert_eq!(
        before.state,
        FileState::Missing(Some("no file at its path".into()))
    );

    // The other device has the file.
    world.other_device();
    let original = world.file("x/p.heic", "photo");
    world.try_read("name:b", 2).unwrap();
    let after = photo(&world);
    assert_eq!(
        (after.id, after.name.as_deref()),
        (before.id, Some("salad.heic"))
    );
    let FileState::Stored { path, size } = after.state else {
        panic!("{after:?}")
    };
    assert_eq!(size, 5);
    assert_eq!(
        std::fs::read(path).unwrap(),
        std::fs::read(original).unwrap()
    );

    // The same photo sent twice is two files.
    world.apple(
        "INSERT INTO attachment (ROWID, guid, filename)
             VALUES (2, 'PHN-2', '~/Library/Messages/Attachments/x/p.heic');
         INSERT INTO message_attachment_join VALUES (1, 2);",
    );
    world.try_read("name:b", 3).unwrap();
    assert_eq!(world.sam()[0].other_files.len(), 1);
}

#[test]
fn edits_and_unsent_messages_show_what_is_left() {
    let mut world = World::new();
    world.message("a", 1, 10, "lunch at noon");
    world.message("b", 1, 20, "never mind");
    let edit = |name: &str, summary: Vec<u8>| {
        world
            .apple
            .execute(
                "UPDATE message SET date_edited = ?2, message_summary_info = ?3 WHERE guid = ?1",
                params![guid(name), date(30), summary],
            )
            .unwrap();
    };
    let first = crate::ingest::tests::FIRST;
    edit("a", edit_summary(1, &[(700_000_010, first)], &[]));
    edit("b", edit_summary(1, &[], &[0]));
    world.read(1000);
    let found = world.sam();
    let edited = &found[0].parts[0];
    assert!(edited.is_edited);
    assert_eq!(edited.revisions.len(), 1);
    assert_eq!(edited.revisions[0].text, "lunch at nnon?");
    assert_eq!(edited.revisions[0].at_ms, Some(ms(10)));
    let unsent = &found[1].parts[0];
    assert_eq!((unsent.kind, &unsent.text), (PartKind::Unsent, &None));
}

#[test]
fn what_cannot_be_shown_yet_keeps_its_place() {
    let mut world = World::new();
    world.message("a", 3, 10, "hi");
    world.message("event", 3, 20, "");
    world.message("odd", 3, 30, "");
    world.message("nothing", 3, 40, "");
    let set = |name: &str, change: &str| {
        let update = format!("UPDATE message SET {change} WHERE guid = ?1");
        world.apple.execute(&update, [guid(name)]).unwrap();
    };
    set("event", "item_type = 2, group_title = 'New'");
    set("odd", "associated_message_type = 4000");
    world.read(1000);
    let place = world.conversation("Lunch club");
    let found = world.page(place, Start::Latest, 9).unwrap().messages;
    assert_eq!(
        found.iter().map(|m| m.kind).collect::<Vec<_>>(),
        [
            MessageKind::Message,
            MessageKind::Event,
            MessageKind::Unknown,
            MessageKind::Message
        ]
    );
    assert_eq!(found[3].parts[0].kind, PartKind::Unknown);

    // A file is something to show, also when no body names it.
    world.attachment("ATT-1", "x/a.pdf");
    world.apple("INSERT INTO message_attachment_join VALUES (4, 1)");
    world.read(2000);
    let found = world.page(place, Start::Latest, 1).unwrap().messages;
    assert_eq!(found[0].parts[0].kind, PartKind::File);
    assert_eq!(found[0].parts[0].files.len(), 1);
    assert!(found[0].other_files.is_empty());
}

#[test]
fn links_and_apps_keep_their_words() {
    let first = crate::ingest::tests::FIRST;
    let hex = |text: &str| text.bytes().map(|b| format!("{b:02x}")).collect::<String>();
    let address = "https://x.y/ab";
    let link = first.replace(&hex("lunch at nnon?"), &hex(address));
    assert_ne!(link, first);
    let mut world = World::new();
    for (name, at, body, app) in [
        (
            "link",
            10,
            link.as_str(),
            "com.apple.messages.URLBalloonProvider",
        ),
        ("app", 20, first, "com.example.app"),
    ] {
        world.message(name, 1, at, "");
        world.body(name, body);
        let update = "UPDATE message SET balloon_bundle_id = ?2 WHERE guid = ?1";
        world.apple.execute(update, [&guid(name), app]).unwrap();
    }
    world.message("r1", 1, 30, "nice link");
    world.reply("r1", "link", "0:0:14");
    world.message("r2", 1, 40, "nice app");
    world.reply("r2", "app", "0:0:14");
    world.read(1000);
    let found = world.sam();
    let first = |at: usize| (found[at].parts[0].kind, found[at].parts[0].text.as_deref());
    assert_eq!(first(0), (PartKind::Link, Some(address)));
    assert_eq!(found[0].links[0].url, address);
    assert_eq!(first(1), (PartKind::App, Some("lunch at nnon?")));
    let quote = |at: usize| {
        let reply = found[at].reply_to.clone().unwrap();
        reply.original.unwrap().content
    };
    assert_eq!(quote(2), PreviewContent::Text(address.into()));
    assert_eq!(quote(3), PreviewContent::Text("lunch at nnon?".into()));
}

#[test]
fn a_file_the_body_does_not_name_is_still_shown() {
    let mut world = World::new();
    // Only Apple's placeholder says that there is a file.
    world.message("old", 1, 10, "\u{FFFC}");
    world.message("reply", 1, 20, "nice");
    world.reply("reply", "old", "0:0:1");
    world.read(1);
    let look = |world: &World| {
        let found = world.sam();
        let quote = found[1].reply_to.clone().unwrap().original.unwrap();
        (found[0].clone(), quote.content)
    };
    // No record of the file at all, like expired audio.
    let (message, quote) = look(&world);
    assert_eq!(message.parts[0].kind, PartKind::File);
    assert!(message.parts[0].files.is_empty());
    assert_eq!(quote, PreviewContent::File(None));

    world.attachment("ATT-1", "x/p.jpg");
    world.apple(
        "UPDATE attachment SET mime_type = 'image/jpeg';
         INSERT INTO message_attachment_join VALUES (1, 1);",
    );
    world.read(2);
    let (message, quote) = look(&world);
    assert_eq!(message.parts[0].files.len(), 1);
    assert!(message.other_files.is_empty());
    assert_eq!(quote, PreviewContent::Photo);

    // With two, we can't tell which is which.
    world.attachment("ATT-2", "x/q.jpg");
    world.apple("INSERT INTO message_attachment_join VALUES (1, 2)");
    world.read(3);
    let (message, _) = look(&world);
    assert!(message.parts[0].files.is_empty());
    assert_eq!(message.other_files.len(), 2);
}

#[test]
fn a_huge_limit_is_fine() {
    let mut world = World::new();
    world.message("a", 1, 10, "hi");
    world.read(1000);
    let place = world.conversation("+15550100");
    let page = world.page(place, Start::Latest, usize::MAX).unwrap();
    assert_eq!(page.messages.len(), 1);
}

#[test]
fn deleted_messages_stay_and_only_recent_ones_are_marked() {
    let mut world = World::new();
    world.message("a", 1, 10, "keep");
    world.message("b", 1, 20, "delete");
    world.read(1);
    let marks = |world: &World| -> Vec<bool> {
        world.sam().iter().map(|m| m.is_recently_deleted).collect()
    };
    assert_eq!(marks(&world), [false, false]);
    world.apple(
        "DELETE FROM chat_message_join WHERE message_id = 2;
         INSERT INTO chat_recoverable_message_join VALUES (1, 2);",
    );
    world.read(2);
    assert_eq!(marks(&world), [false, true]);
    // It may only have moved to iCloud, for all we know.
    world.apple("DELETE FROM message WHERE ROWID = 2; DELETE FROM chat_recoverable_message_join;");
    world.read(3);
    assert_eq!(marks(&world), [false, false]);
}

#[test]
fn messages_without_a_chat_have_their_own_list() {
    let mut world = World::new();
    world.message("a", 1, 10, "in a chat");
    world.message("b", 1, 20, "lost");
    world.apple("DELETE FROM chat_message_join WHERE message_id = 2");
    world.read(1000);
    let page = world.page(Place::NoConversation, Start::Latest, 5).unwrap();
    assert_eq!(texts(&page), ["lost"]);
    assert_eq!(world.sam().len(), 1);
}

#[test]
fn days_start_at_midnight_here() {
    let start = start_of_day("2024-05-31").unwrap();
    assert_eq!(crate::ingest::format_time(start), "31 May 2024 00:00");
    assert_eq!(start_of_day("2024-02-30"), None);
    assert_eq!(start_of_day("yesterday"), None);
}

/// Not a check, a measurement:
/// `cargo test --release -- --ignored --nocapture large_page`
#[test]
#[ignore = "slow; run it to time a page of a long conversation"]
fn large_page() {
    let mut world = World::new();
    world.apple(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 100000)
         INSERT INTO message (ROWID, guid, text, service, handle_id, date)
         SELECT i, printf('00000000-0000-0000-0000-%012d', i), 'message ' || i, 'iMessage', 1,
                (700000000 + i) * 1000000000 FROM n;
         INSERT INTO chat_message_join SELECT 1 + ROWID % 2, ROWID FROM message;",
    );
    world.read(1000);
    let place = world.conversation("+15550100");
    let reader = Reader::open(world.archive.folder()).unwrap();
    for start in [Start::Latest, Start::Date(ms(50_000)), Start::Before(300)] {
        let began = std::time::Instant::now();
        let page = reader.messages(place, start, 100).unwrap().unwrap();
        println!(
            "{start:?}: {} in {:.1?}",
            page.messages.len(),
            began.elapsed()
        );
        assert_eq!(page.messages.len(), 100);
    }
}

#[test]
fn events_say_what_happened() {
    let mut world = World::new();
    let events = [
        ("item_type = 1, other_handle = 3", "added"),
        ("item_type = 1, other_handle = 0", "added me"),
        ("item_type = 1, other_handle = 9", "added someone"),
        (
            "item_type = 1, group_action_type = 1, other_handle = 3",
            "removed",
        ),
        ("item_type = 1, other_handle = 1", "number"),
        ("item_type = 2, group_title = 'Lunch'", "named"),
        ("item_type = 2", "unnamed"),
        ("item_type = 3", "left"),
        ("item_type = 3, group_action_type = 1", "photo"),
        ("item_type = 3, group_action_type = 3", "unknown"),
        ("item_type = 4, share_status = 1", "location"),
        ("item_type = 5", "audio"),
    ];
    for (at, (change, name)) in events.iter().enumerate() {
        world.message(name, 3, at as i64, "");
        world.change(name, change);
    }
    // The new photo.
    world.attachment("ATT-1", "x/a.png");
    world.apple("INSERT INTO message_attachment_join VALUES (9, 1)");
    world.read(1000);
    let place = world.conversation("Lunch club");
    let found = world.page(place, Start::Latest, 99).unwrap().messages;
    let person = |sender: &Sender| match sender {
        Sender::Person(person) => person.label().to_owned(),
        other => format!("{other:?}"),
    };
    let got: Vec<String> = found
        .iter()
        .map(|m| match &m.event {
            Some(Event::Added(who)) => format!("added {}", person(who)),
            Some(Event::Removed(who)) => format!("removed {}", person(who)),
            other => format!("{other:?}"),
        })
        .collect();
    assert_eq!(
        got,
        [
            "added sam@example.com",
            "added Me",
            "added Unknown",
            "removed sam@example.com",
            "Some(NumberChanged)",
            "Some(Renamed(Some(\"Lunch\")))",
            "Some(Renamed(None))",
            "Some(Left)",
            "Some(PhotoChanged)",
            "None",
            "Some(LocationStopped)",
            "Some(AudioKept)",
        ]
    );
    assert_eq!(found[9].kind, MessageKind::Unknown);
    assert_eq!(found[8].other_files.len(), 1);
    assert!(found.iter().all(|m| person(&m.sender) == "+15550100"));
}

#[test]
fn styled_text_comes_in_runs() {
    let mut world = World::new();
    world.styled_message("a", 1, 10);
    world.message("plain", 1, 20, "ok");
    world.read(1000);
    let found = world.sam();
    assert!(found[1].parts[0].runs.is_empty());
    let part = &found[0].parts[0];
    assert_eq!(part.kind, PartKind::Text);
    // The Genmoji are in the text, not next to it.
    assert!(part.files.is_empty() && found[0].other_files.is_empty());

    let mut text = String::new();
    let mut looks = Vec::new();
    for run in &part.runs {
        match run {
            Run::Text(words) => {
                text.push_str(&words.text);
                let plain = Words {
                    text: words.text.clone(),
                    ..Words::default()
                };
                if *words != plain {
                    looks.push(words.clone());
                }
            }
            Run::Emoji(file) => {
                let file = file.as_ref().unwrap();
                assert_eq!(file.sticker_source, Some(StickerSource::Genmoji));
                text.push_str(file.description.as_deref().unwrap_or("?"));
            }
        }
    }
    assert_eq!(text, "🎉 Hey Sam, big news a dancing taco? see x.y");
    let [sam, big, news, link] = &looks[..] else {
        panic!("{looks:?}");
    };
    let mention = sam.mention.as_ref().unwrap();
    assert_eq!((&*sam.text, &*mention.address), ("Sam", "+15550100"));
    assert_eq!(mention.person.as_ref().unwrap().label(), "+15550100");
    assert!(big.text == "big" && big.is_bold && big.is_italic && !big.is_struck);
    assert_eq!(
        (&*news.text, news.animation.as_deref()),
        ("news", Some("big"))
    );
    assert_eq!(
        (&*link.text, link.link.as_deref()),
        ("x.y", Some("https://x.y"))
    );
}

#[test]
fn effects_and_failures_are_marked() {
    let mut world = World::new();
    for (at, name) in ["a", "b", "c", "d"].iter().enumerate() {
        world.message(name, 1, at as i64, name);
    }
    let style = "expressive_send_style_id";
    world.change(
        "a",
        &format!("{style} = 'com.apple.MobileSMS.expressivesend.impact'"),
    );
    world.change(
        "b",
        &format!("{style} = 'com.apple.new', is_from_me = 1, error = 39"),
    );
    // Not one we sent.
    world.change("c", "error = 39");
    world.read(1000);
    let found = world.sam();
    let effects: Vec<_> = found.iter().map(|m| m.effect.as_deref()).collect();
    assert_eq!(effects, [Some("slam"), Some("com.apple.new"), None, None]);
    let failed: Vec<_> = found.iter().map(|m| m.is_failed).collect();
    assert_eq!(failed, [false, true, false, false]);
}

#[test]
fn placed_stickers_are_not_reactions() {
    let mut world = World::new();
    world.message("a", 1, 10, "lunch?");
    for (at, (name, code)) in [("s1", 1000), ("s2", 1000), ("r1", 2007)]
        .iter()
        .enumerate()
    {
        world.message(name, 1, 20 + at as i64, "");
        world.react(name, *code, "a");
        world
            .apple
            .execute(
                "INSERT INTO attachment (guid, filename, is_sticker, sticker_user_info,
                                         attribution_info)
                 VALUES (?1, '~/Library/Messages/Attachments/none', 1, ?2, ?3)",
                params![
                    name,
                    plist(&[("pid", "com.example.stickers")]),
                    plist(&[("bundle-id", "com.example.stickers"), ("name", "Fun Pack")])
                ],
            )
            .unwrap();
        world.apple(
            "INSERT INTO message_attachment_join VALUES (
                         (SELECT max(ROWID) FROM message), last_insert_rowid());",
        );
    }
    world.read(1000);
    let part = world.sam()[0].parts[0].clone();
    assert_eq!(part.stickers.len(), 2);
    let file = part.stickers[0].file.as_ref().unwrap();
    assert_eq!(file.kind, FileKind::Sticker);
    let app = StickerSource::App("Fun Pack".into());
    assert_eq!(file.sticker_source, Some(app));
    assert!(matches!(
        &kinds(&part)[..],
        [ReactionKind::Sticker(Some(_))]
    ));

    // Taking the reaction back leaves the placed ones.
    world.message("r2", 1, 40, "");
    world.react("r2", 3007, "a");
    world.read(2000);
    let part = world.sam()[0].parts[0].clone();
    assert_eq!((part.stickers.len(), part.reactions.len()), (2, 0));
}

#[test]
fn custom_emoji_are_never_files_too() {
    // Two alike, so the other device's can't be matched to them.
    let mut world = World::new();
    world.styled_message("a", 1, 10);
    world.apple("UPDATE attachment SET emoji_image_short_description = NULL");
    world.read(1000);
    let theirs = crate::ingest::tests::STYLED
        .replace(['\\', '\n', ' '], "")
        // "ATT-EMOJI" to "PHN-EMOJI".
        .replace("4154542d454d4f4a49", "50484e2d454d4f4a49");
    world.body("a", &theirs);
    world.apple("UPDATE attachment SET guid = 'PHN' || substr(guid, 4)");
    world.try_read("name:b", 2000).unwrap();
    let rows: i64 = world.get("SELECT COUNT(*) FROM message_attachment WHERE part_index = 0");
    assert_eq!(rows, 4);
    let message = world.sam().remove(0);
    assert!(message.parts[0].files.is_empty() && message.other_files.is_empty());

    // Edited out, though Apple still has the images.
    let second = crate::ingest::tests::FIRST;
    world.body("a", second);
    let summary = edit_summary(1, &[(700_000_010, second)], &[]);
    world
        .apple
        .execute(
            "UPDATE message SET date_edited = ?1, message_summary_info = ?2",
            params![date(30), summary],
        )
        .unwrap();
    world.try_read("name:b", 3000).unwrap();
    let part = world.sam()[0].parts[0].clone();
    assert!(part.is_edited && part.runs.is_empty() && part.files.is_empty());
}

#[test]
fn an_emoji_whose_image_comes_later_is_filled_in() {
    let mut world = World::new();
    world.styled_message("a", 1, 10);
    world.apple(
        "CREATE TABLE later AS SELECT * FROM attachment;
         CREATE TABLE links AS SELECT * FROM message_attachment_join;
         DELETE FROM attachment; DELETE FROM message_attachment_join;",
    );
    world.read(1000);
    let images = |world: &World| {
        let runs = world.sam()[0].parts[0].runs.clone();
        runs.iter()
            .filter(|run| matches!(run, Run::Emoji(Some(_))))
            .count()
    };
    assert_eq!(images(&world), 0);
    world.apple(
        "INSERT INTO attachment SELECT * FROM later;
         INSERT INTO message_attachment_join SELECT * FROM links;",
    );
    world.read(2000);
    assert_eq!(images(&world), 2);
    assert!(world.sam()[0].other_files.is_empty());
}
