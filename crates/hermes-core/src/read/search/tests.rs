//! Tests on made-up databases, saved by a real ingest.

use super::*;
use crate::{
    ingest::tests::{World, guid, ms},
    read::{Section, Start},
};

impl World {
    fn search(&self, search: &Search) -> Results {
        let reader = Reader::open(self.archive.folder()).unwrap();
        reader.search(search).unwrap()
    }

    /// The names of the messages found, best match first.
    fn find(&self, text: &str) -> Vec<String> {
        self.names(&Search::new(text))
    }

    fn names(&self, search: &Search) -> Vec<String> {
        let results = self.search(&Search {
            each: 1000,
            ..search.clone()
        });
        let hits = results.groups.iter().flat_map(|group| &group.hits);
        hits.map(|hit| {
            let id = hit.message_id;
            let guid: String =
                self.get(&format!("SELECT guid FROM message WHERE message_id = {id}"));
            guid[24..].trim_start_matches('0').to_owned()
        })
        .collect()
    }

    fn give(&self, message: &str, name: &str, columns: &str, values: &str) {
        self.apple(&format!(
            "INSERT INTO attachment (guid, filename, transfer_name, {columns})
                 VALUES ('ATT-{name}', '~/Library/Messages/Attachments/none', '{name}', {values});
             INSERT INTO message_attachment_join
                 SELECT ROWID, last_insert_rowid() FROM message WHERE guid = '{}';",
            guid(message)
        ));
    }

    fn conversation_id(&self, title: &str, section: Section) -> i64 {
        let reader = Reader::open(self.archive.folder()).unwrap();
        let list = reader.conversations(section).unwrap();
        list.iter().find(|c| c.title == title).unwrap().id
    }
}

fn sorted(mut names: Vec<String>) -> Vec<String> {
    names.sort();
    names
}

/// With the matches in brackets.
fn shown(pieces: &[Piece]) -> String {
    let piece = |p: &Piece| match p.is_match {
        true => format!("[{}]", p.text),
        false => p.text.clone(),
    };
    pieces.iter().map(piece).collect()
}

#[test]
fn all_words_have_to_be_there_and_the_last_can_be_unfinished() {
    let mut world = World::new();
    world.message("apart", 1, 10, "a house by the lake");
    world.message(
        "beside",
        1,
        20,
        "back at the Lake House, with everyone we know",
    );
    world.message("one", 1, 30, "lake");
    world.message("cafe", 1, 40, "Café?");
    world.message("start", 1, 50, "lakeside house");
    world.read(1);
    assert_eq!(world.find("lake house"), ["beside", "apart"]);
    assert_eq!(world.find("  lake   hou "), ["beside", "apart"]);
    assert_eq!(world.find("house lake"), ["start", "apart", "beside"]);
    assert_eq!(world.find("\"lake house\""), ["beside"]);
    assert_eq!(world.find("“lake house”"), ["beside"]);
    assert_eq!(world.find("\"lake hou\""), [""; 0]);
    assert_eq!(world.find("\"lake hou"), ["beside"], "not closed yet");
    assert_eq!(world.find("know \"the lake\""), ["beside"]);
    assert_eq!(world.find("cafe"), ["cafe"]);
    assert_eq!(world.find("ake"), [""; 0]);
}

#[test]
fn nothing_typed_means_something_to_sqlite() {
    let mut world = World::new();
    world.message("a", 1, 10, "rock'n'roll and NOT near body: x*y (z)");
    world.read(1);
    for typed in [
        "rock'n'roll",
        "rock’n’roll",
        "NOT",
        "AND",
        "and NOT near",
        "body:",
        "body : x",
        "x*y",
        "(z",
        "^rock",
        "- rock !!",
        "near \0",
        "{body}",
        "z\"\"",
    ] {
        assert_eq!(world.find(typed), ["a"], "{typed:?}");
    }
    for typed in ["", "  ", "-", "\"", "\"\"", "?!…", "’", "\u{FE0F}", "\0"] {
        assert_eq!(
            world.search(&Search::new(typed)),
            Results::default(),
            "{typed:?}"
        );
    }
    // Filters don't turn that into everything.
    let mut search = Search::new("?!");
    search.filters.by = Some(By::Person(1));
    assert_eq!(world.search(&search), Results::default());
}

#[test]
fn emoji_are_found_at_the_start_of_a_row_of_them() {
    let mut world = World::new();
    world.message("one", 1, 10, "party 🎉 tonight");
    world.message("row", 1, 20, "🎉🎉 tonight");
    world.message("skin", 1, 30, "ok 👍🏽");
    world.message("heart", 1, 40, "❤️ you");
    world.message("signs", 1, 50, "hello → world © me");
    world.read(1);
    assert_eq!(world.find("hello → world"), ["signs"]);
    assert_eq!(world.find("©"), ["signs"]);
    assert_eq!(world.find("→"), [""; 0]);
    assert_eq!(sorted(world.find("🎉")), ["one", "row"]);
    assert_eq!(sorted(world.find("🎉 tonight")), ["one", "row"]);
    assert_eq!(world.find("👍"), ["skin"]);
    assert_eq!(world.find("👍🏽"), ["skin"]);
    assert_eq!(world.find("❤️ you"), ["heart"]);
}

#[test]
fn each_result_is_in_one_tab() {
    let mut world = World::new();
    world.photo_message(); // It has a link too, and says "menu".
    world.message("words", 1, 60, "the menu");
    world.message("doc", 1, 70, "see this");
    world.give("doc", "menu.pdf", "mime_type", "'application/pdf'");
    world.message("site", 1, 80, "menu here");
    world.read(1);
    world
        .archive
        .db
        .execute_batch(&format!(
            "INSERT INTO message_link (message_id, url, title)
             SELECT message_id, 'https://x.y', 'Our Menu' FROM message WHERE guid = '{0}';
         UPDATE message_fts SET extras = 'Our Menu'
             WHERE rowid = (SELECT message_id FROM message WHERE guid = '{0}')",
            guid("site")
        ))
        .unwrap();
    let mut search = Search::new("menu");
    let results = world.search(&search);
    let counts = Counts {
        messages: 2,
        photos: 1,
        links: 1,
        people: 0,
    };
    assert_eq!((results.counts, results.counts.all()), (counts, 4));
    for (tab, expected) in [
        (Tab::Messages, &["words", "doc"][..]),
        (Tab::Photos, &["photo"]),
        (Tab::Links, &["site"]),
        (Tab::People, &[]),
    ] {
        search.tab = tab;
        assert_eq!(world.names(&search), expected);
        assert_eq!(world.search(&search).counts, counts);
    }

    search.tab = Tab::Links;
    let hit = world.search(&search).groups.remove(0).hits.remove(0);
    assert_eq!(shown(&hit.text), "[menu] here");
    assert_eq!(shown(&hit.link.unwrap().title), "Our [Menu]");

    // A match in a file's name comes after those in the text.
    search.tab = Tab::All;
    assert_eq!(world.names(&search).last().unwrap(), "doc");
    search.tab = Tab::Messages;
    let hit = world.search(&search).groups.remove(0).hits.remove(1);
    assert_eq!(shown(&hit.text), "see this");
    assert_eq!(shown(&hit.file.unwrap().name), "[menu].pdf");
    let photo = world
        .search(&Search::new("salad"))
        .groups
        .remove(0)
        .hits
        .remove(0);
    assert_eq!(photo.file.unwrap().file.kind, FileKind::Photo);
}

#[test]
fn names_nobody_sees_are_not_matches() {
    let mut world = World::new();
    for (name, at) in [
        ("hidden", 10),
        ("preview", 20),
        ("sticker", 30),
        ("shown", 40),
    ] {
        world.message(name, 1, at, "hello");
    }
    world.give(
        "hidden",
        "DAD1-A.jpeg",
        "mime_type, hide_attachment",
        "'image/jpeg', 1",
    );
    world.give(
        "preview",
        "DAD2-B.pluginPayloadAttachment",
        "mime_type",
        "NULL",
    );
    world.give(
        "sticker",
        "DAD3-C.heic",
        "mime_type, is_sticker",
        "'image/heic', 1",
    );
    world.give("shown", "dad.pdf", "mime_type", "'application/pdf'");
    // One of each: the match in the name that is shown counts.
    world.message("both", 1, 50, "hello");
    world.give(
        "both",
        "DAD4-D.pluginPayloadAttachment",
        "mime_type",
        "NULL",
    );
    world.give("both", "dad and me.pdf", "mime_type", "'application/pdf'");
    world.message("text", 1, 60, "dad!");
    world.give(
        "text",
        "DAD5-E.pluginPayloadAttachment",
        "mime_type",
        "NULL",
    );
    // A hidden name inside one that is shown.
    world.message("inside", 1, 70, "hello");
    world.give(
        "inside",
        "gift.pdf",
        "mime_type, hide_attachment",
        "NULL, 1",
    );
    world.give("inside", "gift.pdfx", "mime_type", "NULL");
    world.read(1);
    assert_eq!(world.find("gift"), ["inside"]);
    let found = world.find("dad");
    assert_eq!(found[0], "text");
    assert_eq!(sorted(found), ["both", "shown", "text"]);
    assert_eq!(sorted(world.find("hello dad")), ["both", "shown"]);
    assert_eq!(world.search(&Search::new("dad")).counts.photos, 0);
    assert_eq!(world.find("plugin"), [""; 0]);
    // Every word has to be in something that is shown.
    assert_eq!(world.find("dad4 me"), [""; 0]);
    assert_eq!(world.find("\"hello dad\""), [""; 0]);

    let mut search = Search::new("");
    search.filters.has = Some(Has::File);
    assert_eq!(world.names(&search), ["inside", "both", "shown"]);
    search.filters.has = Some(Has::Photo);
    assert_eq!(world.names(&search), [""; 0]);
}

#[test]
fn results_are_grouped_by_conversation() {
    let mut world = World::new();
    world.message(
        "long",
        1,
        10,
        "lunch, but only after all of the other things are done",
    );
    world.message("best", 3, 20, "lunch");
    world.message("sms", 2, 30, "lunch? or maybe something later in the day");
    world.message(
        "lost",
        1,
        5,
        "a lunch that is in no chat at all, whatever that may mean",
    );
    world.apple("DELETE FROM chat_message_join WHERE message_id = 4");
    world.read(1);
    let titles = |results: &Results| {
        let title = |c: &Conversation| c.title.clone();
        let titles = results
            .groups
            .iter()
            .map(|g| (g.conversation.as_ref().map(title), g.hit_count));
        titles.collect::<Vec<_>>()
    };
    let (sam, club) = (Some("+15550100".to_owned()), Some("Lunch club".to_owned()));
    let mut search = Search::new("lunch");
    let results = world.search(&search);
    assert_eq!(titles(&results)[0], (club.clone(), 1));
    assert_eq!(results.counts.messages, 4);
    search.sort = Sort::Newest;
    let newest = world.search(&search);
    assert_eq!(titles(&newest), [(sam.clone(), 2), (club, 1), (None, 1)]);
    assert_eq!(newest.groups[0].hits[0].sent_at_ms, ms(30));

    (search.conversations, search.each) = (1, 1);
    let results = world.search(&search);
    assert_eq!(titles(&results), [(sam, 2)]);
    assert_eq!(
        (results.groups[0].hits.len(), results.conversation_count),
        (1, 3)
    );
    assert_eq!(results.counts.messages, 4);

    // The messages around it.
    let place = Place::Conversation(results.groups[0].conversation.as_ref().unwrap().id);
    let reader = Reader::open(world.archive.folder()).unwrap();
    let around = Start::Around(results.groups[0].hits[0].message_id);
    assert_eq!(
        reader
            .messages(place, around, 5)
            .unwrap()
            .unwrap()
            .messages
            .len(),
        2
    );
}

#[test]
fn filters_work_together_and_without_words() {
    let mut world = World::new();
    world.message("a", 1, 10, "lunch one");
    world.message("b", 2, 20, "lunch two");
    world.message("mine", 1, 30, "lunch three");
    world.message("sam", 3, 40, "lunch four");
    world.message("event", 3, 50, "");
    world.photo_message();
    world.change("mine", "is_from_me = 1, handle_id = 0");
    world.change("sam", "handle_id = 3");
    world.change("event", "item_type = 2, group_title = 'New'");
    world.read(1);
    let person = |address: &str| -> i64 {
        world.get(&format!(
            "SELECT participant_id FROM handle WHERE address = '{address}'"
        ))
    };
    let club = world.conversation_id("Lunch club", Section::Main);
    let check = |text: &str, filters: Filters, expected: &[&str]| {
        let search = Search {
            filters,
            sort: Sort::Newest,
            ..Search::new(text)
        };
        assert_eq!(world.names(&search), expected, "{search:?}");
    };
    let none = Filters::default();
    let by = |by| Filters {
        by: Some(by),
        ..none.clone()
    };
    check("lunch", by(By::Me), &["mine"]);
    // Over iMessage and SMS.
    check("lunch", by(By::Person(person("+15550100"))), &["b", "a"]);
    check("", by(By::Person(person("sam@example.com"))), &["sam"]);
    check("", by(By::Person(999)), &[]);
    let place = Some(Place::Conversation(club));
    check(
        "",
        Filters {
            place,
            ..none.clone()
        },
        &["sam"],
    );
    check(
        "",
        Filters {
            place: Some(Place::Conversation(999)),
            ..none.clone()
        },
        &[],
    );
    check(
        "",
        Filters {
            place: Some(Place::NoConversation),
            ..none.clone()
        },
        &[],
    );
    let (from_ms, until_ms) = (Some(ms(20)), Some(ms(40)));
    check(
        "",
        Filters {
            from_ms,
            until_ms,
            ..none.clone()
        },
        &["mine", "b"],
    );
    check(
        "",
        Filters {
            from_ms,
            until_ms,
            ..by(By::Me)
        },
        &["mine"],
    );
    check(
        "",
        Filters {
            has: Some(Has::Photo),
            ..none.clone()
        },
        &["photo"],
    );
    check(
        "",
        Filters {
            has: Some(Has::Link),
            ..none.clone()
        },
        &["photo"],
    );
    check(
        "lunch",
        Filters {
            has: Some(Has::Photo),
            ..none.clone()
        },
        &[],
    );
    check("", none, &[]);
}

#[test]
fn junk_is_counted_but_left_out() {
    let mut world = World::new();
    world.message("real", 1, 10, "you won lunch");
    world.message("junk", 3, 20, "you won a prize");
    world.apple("UPDATE chat SET is_filtered = 2, display_name = 'Prizes' WHERE ROWID = 3");
    world.read(1);
    let mut search = Search::new("won");
    assert_eq!(world.names(&search), ["real"]);
    let results = world.search(&search);
    assert_eq!((results.counts.messages, results.left_out_junk), (1, 1));
    search.with_junk = true;
    assert_eq!(sorted(world.names(&search)), ["junk", "real"]);
    assert_eq!(world.search(&search).left_out_junk, 0);
    search.with_junk = false;
    let junk = world.conversation_id("Prizes", Section::Junk);
    search.filters.place = Some(Place::Conversation(junk));
    assert_eq!(world.names(&search), ["junk"]);

    // Sam is only in the junk.
    assert_eq!(world.search(&Search::new("prizes")).counts.people, 0);
    assert_eq!(world.search(&Search::new("sam")).counts.people, 0);
    search = Search {
        with_junk: true,
        ..Search::new("sam")
    };
    assert_eq!(world.search(&search).counts.people, 1);
}

#[test]
fn people_and_named_groups_are_found_by_name() {
    let mut world = World::new();
    world.message("a", 1, 10, "hi");
    world.message("b", 3, 20, "zoë is here");
    world.cards(&[("kim", "Zoë", "Lee", "", &["+15550100"][..])]);
    world.read(1);
    let found = |text: &str| {
        let results = world.search(&Search::new(text));
        let people = results.people.iter().map(|p| p.label().to_owned());
        let groups = results.named_groups.iter().map(|c| c.title.clone());
        let found: Vec<String> = people.chain(groups).collect();
        assert_eq!(results.counts.people, found.len() as u64);
        (found.join(", "), results.counts.messages)
    };
    assert_eq!(found("zoe"), ("Zoë Lee".into(), 1));
    assert_eq!(found("lee zo"), ("Zoë Lee".into(), 0));
    assert_eq!(found("lunch"), ("Lunch club".into(), 0));
    assert_eq!(found("sam@example"), ("sam@example.com".into(), 0));
    assert_eq!(found("555-0100"), ("Zoë Lee".into(), 0));
    assert_eq!(found("0100"), (String::new(), 0));
    assert_eq!(found("(555) 0199"), (String::new(), 0));
}

#[test]
fn a_match_far_into_a_long_text_is_shown() {
    let mut world = World::new();
    let long = format!(
        "{}the  lake\nhouse is {}",
        "before ".repeat(200),
        "after ".repeat(200)
    );
    world.message("a", 1, 10, &long);
    world.message("b", 3, 10, "plain");
    world.change("b", "subject = 'lake house', text = NULL");
    world.read(1);
    let results = world.search(&Search::new("\"lake house\""));
    let texts: Vec<String> = results
        .groups
        .iter()
        .map(|g| shown(&g.hits[0].text))
        .collect();
    let long = texts.iter().find(|text| text.contains("before")).unwrap();
    assert!(long.starts_with('…') && long.ends_with('…'), "{long}");
    assert!(long.contains("before the [lake house] is after"), "{long}");
    assert!(texts.contains(&"[lake house]".to_owned()), "{texts:?}");
}

#[test]
fn pieces_are_on_one_line() {
    let marked = |text: &str| shown(&Marked::read(text).pieces());
    assert_eq!(marked("  a \n\u{1}b\t c\u{2}\n d  "), "a [b c] d");
    assert_eq!(marked("\u{1}a\u{2} \u{1}b\u{2}"), "[a] [b]");
    assert_eq!(marked("\u{1}é\u{2}é"), "[é]é");
    assert_eq!(marked(""), "");
}

/// Not a check, a measurement:
/// `cargo test --release -- --ignored --nocapture large_search`
#[test]
#[ignore = "slow; run it to time a search in many messages"]
fn large_search() {
    let mut world = World::new();
    world.apple(
        "WITH RECURSIVE n(i) AS (SELECT 10 UNION ALL SELECT i + 1 FROM n WHERE i < 2009)
         INSERT INTO handle (ROWID, id, service)
         SELECT i, printf('p%d@example.com', i), 'iMessage' FROM n;
         INSERT INTO chat (ROWID, guid, style, chat_identifier, service_name)
         SELECT ROWID, 'iMessage;-;' || id, 45, id, 'iMessage' FROM handle WHERE ROWID >= 10;
         INSERT INTO chat_handle_join SELECT ROWID, ROWID FROM chat WHERE ROWID >= 10;
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 100000)
         INSERT INTO message (ROWID, guid, text, service, handle_id, date)
         SELECT i, printf('00000000-0000-0000-0000-%012d', i),
                'the message ' || i || ' about word' || (i % 1000) || ' and thing' || (i % 77),
                'iMessage', 10 + i % 2000, (700000000 + i) * 1000000000 FROM n;
         INSERT INTO chat_message_join SELECT handle_id, ROWID FROM message;
         INSERT INTO attachment (ROWID, guid, filename, transfer_name)
         SELECT ROWID, 'ATT-' || ROWID, '~/Library/Messages/Attachments/none',
                hex(randomblob(4)) || '-' || hex(randomblob(6)) || '.pluginPayloadAttachment'
         FROM message WHERE ROWID % 10 = 0;
         INSERT INTO message_attachment_join SELECT ROWID, ROWID FROM attachment;",
    );
    world.read(1);
    let reader = Reader::open(world.archive.folder()).unwrap();
    let everything = Filters {
        from_ms: Some(0),
        ..Filters::default()
    };
    for (text, filters, expected) in [
        ("word500", Filters::default(), 100),
        ("message word5", Filters::default(), 11_100),
        ("the message", Filters::default(), 100_000),
        ("t", Filters::default(), 100_000),
        ("a", Filters::default(), 100_000),
        ("", everything, 100_000),
    ] {
        let search = Search {
            filters,
            ..Search::new(text)
        };
        let start = std::time::Instant::now();
        let results = reader.search(&search).unwrap();
        println!(
            "{text:?}: {} in {:.1?}",
            results.counts.all(),
            start.elapsed()
        );
        assert_eq!(results.counts.all(), expected);
    }
}
