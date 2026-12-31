use std::collections::BTreeSet;

use super::*;
use crate::read::{
    Event, FileKind, FileState, Message, MessageKind, PartKind, Place, ReactionKind, Reader, Run,
    Section, Start,
};

const NOW: i64 = 1_800_000_000_000;

fn messages(reader: &Reader, title: &str) -> Vec<Message> {
    let list = reader.conversations(Section::Main).unwrap();
    let found = list.iter().find(|c| c.title == title);
    let id = found.unwrap_or_else(|| panic!("no {title}")).id;
    let page = reader.messages(Place::Conversation(id), Start::Latest, 1000);
    page.unwrap().unwrap().messages
}

#[test]
fn has_every_tier_1_type() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("archive");
    let extra = Extra {
        conversations: 5,
        messages: 20,
    };
    let report = create(&folder, extra, NOW).unwrap();
    assert!(report.problems.is_empty(), "{:?}", report.problems);
    // `beach.jpg`.
    assert_eq!(report.attachments_missing.values().sum::<u64>(), 1);

    let reader = Reader::open(&folder).unwrap();
    let main = reader.conversations(Section::Main).unwrap();
    let titles: Vec<&str> = main.iter().map(|c| c.title.as_str()).collect();
    assert_eq!(
        titles[..4],
        ["Mom", "Sam & Jordan", "Alex Rivera", "person0@example.com"]
    );
    assert_eq!(main.len(), 9 - 1 + 5);
    assert_eq!(reader.conversations(Section::Junk).unwrap().len(), 1);
    let lost = reader.messages(Place::NoConversation, Start::Latest, 9);
    assert_eq!(lost.unwrap().unwrap().messages.len(), 1);

    let mom = messages(&reader, "Mom");
    assert_eq!(mom.len(), 20 + 8);
    let part = |message: &Message| message.parts[0].clone();
    assert!(mom.iter().any(|m| part(m).revisions.len() == 1));
    assert!(mom.iter().any(|m| part(m).kind == PartKind::Unsent));
    let emoji = ReactionKind::Emoji(Some("🥹".into()));
    assert!(mom.iter().any(|m| {
        let part = part(m);
        part.files.iter().any(|f| f.kind == FileKind::VoiceNote)
            && part.reactions.iter().any(|r| r.kind == emoji)
    }));

    let group = messages(&reader, "Sam & Jordan");
    assert!(group.iter().any(|m| part(m).reply_count == 3));
    assert_eq!(group.iter().filter(|m| m.effect.is_some()).count(), 3);
    let words: Vec<_> = group
        .iter()
        .flat_map(|m| part(m).runs)
        .filter_map(|run| match run {
            Run::Text(words) => Some(words),
            Run::Emoji(_) => None,
        })
        .collect();
    assert!(words.iter().any(|w| w.is_bold) && words.iter().any(|w| w.is_struck));
    assert!(words.iter().any(|w| w.animation.as_deref() == Some("big")));
    assert!(
        words
            .iter()
            .any(|w| w.mention.as_ref().is_some_and(|m| m.person.is_some()))
    );

    let alex = messages(&reader, "Alex Rivera");
    let files: Vec<_> = alex
        .iter()
        .flat_map(|m| m.parts.iter().flat_map(|p| p.files.clone()))
        .collect();
    let kinds: BTreeSet<_> = files.iter().map(|f| f.kind).collect();
    assert_eq!(
        kinds,
        BTreeSet::from([FileKind::Photo, FileKind::Video, FileKind::Other])
    );
    assert!(
        files
            .iter()
            .any(|f| matches!(f.state, FileState::Missing(_)))
    );

    let club = messages(&reader, "Book club");
    let events: Vec<_> = club.iter().filter_map(|m| m.event.as_ref()).collect();
    assert!(matches!(
        events[..],
        [
            Event::Added(_),
            Event::Renamed(Some(_)),
            Event::PhotoChanged,
            Event::Left
        ]
    ));
    assert!(
        club.iter()
            .any(|m| m.parts.len() == 2 && m.parts[1].kind == PartKind::Unsent)
    );
    assert!(club.iter().all(|m| m.kind != MessageKind::Unknown));

    let dad = messages(&reader, "Dad");
    let services: BTreeSet<_> = dad.iter().filter_map(|m| m.service.as_deref()).collect();
    assert_eq!(services.len(), 4);
    assert_eq!(dad.iter().filter(|m| m.is_failed).count(), 1);

    let taylor = messages(&reader, "Taylor Quinn");
    assert!(taylor.iter().any(|m| {
        let part = part(m);
        part.stickers.len() == 1 && matches!(part.reactions[0].kind, ReactionKind::Sticker(Some(_)))
    }));
    assert!(
        taylor
            .iter()
            .any(|m| matches!(part(m).runs.last(), Some(Run::Emoji(Some(_)))))
    );
}

#[test]
fn never_touches_a_folder_that_exists() {
    let dir = tempfile::tempdir().unwrap();
    assert!(create(dir.path(), Extra::default(), NOW).is_err());
}
