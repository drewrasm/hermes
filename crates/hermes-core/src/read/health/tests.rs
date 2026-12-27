//! Tests on made-up databases, saved by a real ingest.

use std::time::Instant;

use imessage_database::rusqlite::params;

use super::*;
use crate::ingest::tests::{World, guid, ms};

impl World {
    fn health(&self) -> Health {
        let reader = Reader::open(self.archive.folder()).unwrap();
        reader.health().unwrap()
    }

    fn unsaved(&self) -> Vec<UnsavedFile> {
        let reader = Reader::open(self.archive.folder()).unwrap();
        reader.unsaved_files().unwrap()
    }

    /// Add the data behind a link preview.
    fn link_data(&self) {
        self.attachment("ATT-DATA", "preview");
        self.apple(
            "UPDATE attachment SET transfer_name = 'A1.pluginPayloadAttachment'
             WHERE guid = 'ATT-DATA'",
        );
    }

    /// Runs in a test are so close together that their times can be the same.
    fn spread_out(&self) {
        self.archive
            .db
            .execute_batch(
                "UPDATE file_blob SET stored_at_ms = 1000 * (
                     SELECT max(run_id) FROM ingest_run WHERE started_at_ms <= stored_at_ms) + 5;
                 UPDATE ingest_run SET started_at_ms = 1000 * run_id,
                                       finished_at_ms = 1000 * run_id + 9;",
            )
            .unwrap();
    }
}

fn range(first: i64, last: i64) -> Option<Dates> {
    dates(Some(ms(first)), Some(ms(last)))
}

fn saves(health: &Health) -> Vec<&Save> {
    let save = |activity: &'_ Activity| matches!(activity.kind, ActivityKind::Save(_));
    let saves = health.activity.iter().filter(|a| save(a));
    saves
        .map(|activity| match &activity.kind {
            ActivityKind::Save(save) => save,
            ActivityKind::Check(_) => unreachable!(),
        })
        .collect()
}

#[test]
fn an_empty_archive_has_nothing_saved() {
    let health = World::new().health();
    assert_eq!(health.status(), Status::NothingSaved);
    assert_eq!((health.message_count, health.dates), (0, None));
    assert!(health.devices.is_empty() && health.activity.is_empty());
    assert_eq!(health.space.files, 0);
    assert!(health.space.database > 0);
}

#[test]
fn each_device_has_its_own_dates() {
    let mut world = World::new();
    world.message("old", 1, 10, "only here now");
    world.message("both", 1, 20, "everywhere");
    world.message("undated", 1, -700_000_000, "no date");
    world.read(1000);
    world.apple("DELETE FROM message WHERE ROWID = 1");
    world.message("new", 1, 30, "later");
    world.read(2000);
    world.other_device();
    world.apple("DELETE FROM message WHERE ROWID != 2");
    world.try_read("name:b", 1500).unwrap();

    let health = world.health();
    assert_eq!(health.status(), Status::NoKnownProblem);
    assert_eq!((health.message_count, health.dates), (4, range(10, 30)));
    let [a, b] = &health.devices[..] else {
        panic!("{health:#?}")
    };
    assert_eq!((a.name.as_str(), b.name.as_str()), ("a", "b"));
    assert_eq!((a.as_of_ms, b.as_of_ms), (Some(2000), Some(1500)));
    // It left the device, and is still in the archive.
    assert_eq!(a.dates, range(10, 30));
    assert_eq!(a.dates_on_device, range(20, 30));
    assert_eq!((b.dates, b.dates_on_device), (range(20, 20), range(20, 20)));
}

#[test]
fn a_run_counts_what_it_added() {
    let mut world = World::new();
    world.message("a", 1, 10, "hi");
    world.message("tap", 1, 20, "Loved");
    world
        .apple
        .execute(
            "UPDATE message SET associated_message_type = 2000, associated_message_guid = ?1
             WHERE guid = ?2",
            [format!("p:0/{}", guid("a")), guid("tap")],
        )
        .unwrap();
    world.read(1000);
    std::thread::sleep(std::time::Duration::from_millis(5));
    world.photo_message();
    world.file("x/p.heic", "a photo");
    world.link_data();
    world.file("preview", "12345");
    world.read(2000);
    std::thread::sleep(std::time::Duration::from_millis(5));
    // Another device adds nothing new.
    world.other_device();
    world.try_read("name:b", 3000).unwrap();
    world.spread_out();

    let health = world.health();
    let [third, second, first] = saves(&health)[..] else {
        panic!("{health:#?}")
    };
    assert_eq!((first.new_messages, first.new_files.len()), (1, 0));
    assert_eq!(second.new_messages, 1);
    assert_eq!(second.new_files, BTreeMap::from([(FileKind::Photo, 1)]));
    assert_eq!((third.new_messages, third.new_files.len()), (0, 0));
    assert_eq!(health.space.files, 7 + 5);
}

#[test]
fn files_we_do_not_have_are_listed_once() {
    let mut world = World::new();
    world.photo_message();
    world.link_data();
    world.read(1000);
    world.other_device();
    world.try_read("name:b", 1000).unwrap();

    let health = world.health();
    assert_eq!(health.status(), Status::FilesMissing);
    let shown: Vec<_> = health
        .unsaved_files
        .iter()
        .filter(|files| !files.is_background)
        .collect();
    assert_eq!(shown.len(), 1);
    assert_eq!((shown[0].kind, shown[0].count), (FileKind::Photo, 1));
    assert_eq!(shown[0].problem, FileProblem::Missing);
    assert_eq!(shown[0].reason, "no file at its path");

    let list = world.unsaved();
    let photo = &list[0];
    assert_eq!(photo.name.as_deref(), Some("salad.heic"));
    assert_eq!(photo.sent_at_ms, Some(ms(50)));
    assert_eq!(photo.conversation_title.as_deref(), Some("+15550100"));
    assert!(photo.message.is_some());
    assert!(list[1..].iter().all(|file| file.is_background));

    // Another device has it.
    world.file("x/p.heic", "a photo");
    world.try_read("name:b", 2000).unwrap();
    assert!(world.unsaved().iter().all(|file| file.is_background));
    assert_eq!(world.health().status(), Status::NoKnownProblem);
}

/// Such as a document in a message whose bubbles we don't know.
#[test]
fn a_file_without_a_type_or_bubble_is_not_background() {
    let mut world = World::new();
    world.message("a", 1, 10, "the contract");
    world.attachment("ATT", "contract.pages");
    world.apple(
        "UPDATE attachment SET transfer_name = 'contract.pages';
         INSERT INTO message_attachment_join VALUES (1, 1);",
    );
    world.read(1000);
    assert!(!world.unsaved()[0].is_background);
    assert_eq!(world.health().status(), Status::FilesMissing);
}

#[test]
fn a_message_without_a_date_gives_none() {
    let mut world = World::new();
    world.photo_message();
    world.apple("UPDATE message SET date = 0");
    world.read(1000);
    assert_eq!(world.unsaved()[0].sent_at_ms, None);
    // A later message with it does have one.
    world.message("again", 1, 70, "");
    world.apple("INSERT INTO message_attachment_join SELECT max(ROWID), 1 FROM message");
    world.read(2000);
    assert_eq!(world.unsaved()[0].sent_at_ms, Some(ms(70)));
}

/// The messages are saved first, so a run can end before its files are copied.
#[test]
fn a_save_that_stopped_at_the_files_is_not_finished() {
    let mut world = World::new();
    world.photo_message();
    world.read(1000);
    world
        .archive
        .db
        .execute(
            "UPDATE attachment SET missing_detail = ?1",
            [NOT_COPIED_YET],
        )
        .unwrap();
    let health = world.health();
    assert_eq!(
        health.devices[0].last_outcome,
        Some(Outcome::FilesUnfinished)
    );
    assert_eq!(saves(&health)[0].outcome, Outcome::FilesUnfinished);
    assert_eq!(health.unsaved_files[0].problem, FileProblem::NotCopiedYet);
    assert_eq!(health.status(), Status::FilesMissing);

    world.read(2000);
    let health = world.health();
    assert_eq!(health.devices[0].last_outcome, Some(Outcome::Saved));
    assert_eq!(health.unsaved_files[0].problem, FileProblem::Missing);
}

#[test]
fn an_interrupted_save_has_the_time_it_started() {
    let mut world = World::new();
    world.read(1000);
    world
        .archive
        .db
        .execute_batch("UPDATE ingest_run SET status = 'running', started_at_ms = 5")
        .unwrap();
    world.read(2000);
    assert_eq!(world.health().activity[1].at_ms, 5);
}

#[test]
fn files_a_check_did_not_look_at_are_not_a_problem() {
    let mut world = World::new();
    world.photo_message();
    world.file("x/p.heic", "a photo");
    world.read(1000);
    world.root = crate::ingest::files::Root::Unknown;
    world.verify(1000);
    let health = world.health();
    let check = health.devices[0].last_check.unwrap();
    assert_eq!((check.files_unchecked, check.files_unsure), (1, 0));
    assert_eq!(health.status(), Status::NoKnownProblem);
}

#[test]
fn a_check_that_cannot_be_saved_still_counts() {
    let mut world = World::new();
    world.message("a", 1, 10, "hi");
    world.read(1000);
    let db = &world.archive.db;
    db.execute_batch("DROP TABLE verify_check").unwrap();
    let report = world.verify(1000);
    assert!(report.not_recorded);
    assert_eq!(report.verdict(), Verdict::Verified);
}

#[test]
fn a_sticker_used_as_a_reaction_has_a_place_too() {
    let mut world = World::new();
    world.message("a", 1, 10, "hi");
    world.photo_message();
    world.read(1000);
    world
        .archive
        .db
        .execute_batch(
            "DELETE FROM message_attachment;
             INSERT INTO message_raw (guid, captured_run_id, parse_version, row_json)
                 VALUES ('TAP', 1, 1, '{}');",
        )
        .unwrap();
    world
        .archive
        .db
        .execute(
            "INSERT INTO reaction (guid, chat_id, target_guid, is_from_me, kind, is_removal,
                                   reacted_at_ms, attachment_id)
             SELECT 'TAP', chat_id, guid, 1, 'sticker', 0, ?1, 1 FROM message WHERE text = 'hi'",
            [ms(60)],
        )
        .unwrap();
    let file = world.unsaved().remove(0);
    assert_eq!((file.sent_at_ms, file.message), (Some(ms(60)), None));
    assert_eq!(file.conversation_title.as_deref(), Some("+15550100"));
}

#[test]
fn what_did_not_parse_is_counted() {
    let mut world = World::new();
    world.message("a", 1, 10, "hi");
    world.message("b", 1, 20, "broken");
    world.apple("UPDATE message SET date_read = 'soon' WHERE text = 'broken'");
    world.read(1000);
    let health = world.health();
    assert_eq!(health.status(), Status::NotAllShown);
    assert_eq!(health.unread_messages.values().sum::<u64>(), 1);
    assert_eq!(health.message_count, 1);

    world.photo_message();
    world.apple("UPDATE attachment SET total_bytes = 'big'");
    world.read(2000);
    let list = world.unsaved();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].problem, FileProblem::Unknown);
    assert_eq!(list[0].sent_at_ms, Some(ms(50)));
    assert_eq!(world.health().status(), Status::FilesMissing);
}

#[test]
fn a_failed_save_is_shown() {
    let mut world = World::new();
    world.message("a", 1, 10, "hi");
    world.read(1000);
    let run = |sql: &str| world.archive.db.execute_batch(sql).unwrap();
    let last = |health: &Health| health.devices[0].last_outcome.clone();
    let add = |status: &str, error: &str| {
        run(&format!(
            "INSERT INTO ingest_run (source_id, source_as_of_ms, kind, status, started_at_ms,
                                     imessage_database_version, source_columns, error)
             VALUES (1, 5000, 'ingest', '{status}', 5000, '5', '{{}}', {error})"
        ));
    };
    // It may still be going, so that isn't bad news.
    add("running", "NULL");
    let health = world.health();
    assert_eq!(last(&health), Some(Outcome::Saved));
    assert_eq!(health.status(), Status::NoKnownProblem);
    assert!(
        saves(&health)
            .iter()
            .any(|s| s.outcome == Outcome::Unfinished)
    );

    add("failed", "'disk full'");
    let health = world.health();
    assert_eq!(last(&health), Some(Outcome::Failed("disk full".into())));
    assert_eq!(health.status(), Status::LastSaveFailed);
    assert_eq!(health.devices[0].as_of_ms, Some(1000));

    add("complete", "'drive gone'");
    let health = world.health();
    let expected = Outcome::FilesFailed("drive gone".into());
    assert_eq!(last(&health), Some(expected));
    assert_eq!(health.status(), Status::LastSaveFailed);

    add("complete", "NULL");
    assert_eq!(world.health().status(), Status::NoKnownProblem);
}

#[test]
fn a_first_save_that_failed_saved_nothing() {
    let world = World::new();
    world
        .archive
        .db
        .execute_batch(
            "INSERT INTO source (source_id, kind, source_key) VALUES (1, 'mac', 'name:a');
             INSERT INTO ingest_run (source_id, source_as_of_ms, kind, status, started_at_ms,
                                     imessage_database_version, source_columns, error)
             VALUES (1, 5000, 'ingest', 'failed', 5000, '5', '{}', 'disk full')",
        )
        .unwrap();
    let health = world.health();
    assert_eq!(health.status(), Status::NothingSaved);
    assert_eq!(health.devices[0].last_saved_at_ms, None);
}

#[test]
fn checks_are_saved_and_shown() {
    let mut world = World::new();
    world.message("a", 1, 10, "hi");
    world.photo_message();
    world.file("x/p.heic", "a photo");
    world.read(1000);
    assert_eq!(world.health().devices[0].last_check, None);
    assert!(!world.verify(1000).not_recorded);
    let last = |world: &World| world.health().devices[0].last_check.unwrap();
    let check = last(&world);
    assert_eq!(check.verdict, Verdict::Verified);
    assert_eq!((check.messages_seen, check.files_seen), (2, 1));
    assert_eq!(world.health().status(), Status::NoKnownProblem);

    // New messages are not a problem.
    world.message("new", 1, 90, "just arrived");
    world.verify(2000);
    let check = last(&world);
    assert_eq!(
        (check.verdict, check.not_saved_yet),
        (Verdict::NotVerified, 1)
    );
    assert_eq!(check.rows_wrong, 0);
    assert_eq!(world.health().status(), Status::NoKnownProblem);

    fs::write(&world.blobs()[0], "damaged").unwrap();
    world.verify(1000);
    let health = world.health();
    assert_eq!(last(&world).files_damaged, 1);
    assert_eq!(health.status(), Status::CheckFoundProblem);
    let checks = health.activity.iter();
    let checks = checks.filter(|a| matches!(a.kind, ActivityKind::Check(_)));
    assert_eq!(checks.count(), 3);
}

/// Every check reads all files, so the newest one knows best.
#[test]
fn damage_is_judged_by_the_newest_check_of_any_device() {
    let mut world = World::new();
    world.message("a", 1, 10, "hi");
    world.read(1000);
    world.try_read("name:b", 1000).unwrap();
    let add = |source: i64, at: i64, damaged: i64, wrong: i64| {
        world
            .archive
            .db
            .execute(
                "INSERT INTO verify_check VALUES
                     (NULL, ?1, 1, ?2, 'not_verified', 1, 1, 0, ?4, ?3, 0, 0, 0, 0)",
                params![source, at, damaged, wrong],
            )
            .unwrap();
    };
    add(1, 10, 1, 0);
    assert_eq!(world.health().status(), Status::CheckFoundProblem);
    add(2, 20, 0, 0);
    assert_eq!(world.health().status(), Status::NoKnownProblem);
    // Its messages are only checked against that device.
    add(1, 30, 0, 1);
    add(2, 40, 0, 0);
    assert_eq!(world.health().status(), Status::CheckFoundProblem);
}

/// `hermes verify` opens the archive so that nothing can be written to it.
#[test]
fn a_check_leaves_the_archive_read_only() {
    let mut world = World::new();
    world.message("a", 1, 10, "hi");
    world.read(1000);
    world
        .archive
        .db
        .pragma_update(None, "query_only", true)
        .unwrap();
    assert!(!world.verify(1000).not_recorded);
    assert!(world.archive.db.execute("DELETE FROM message", []).is_err());
}

#[test]
fn devices_are_called_by_what_they_are() {
    let key = |kind: &str, key: &str| (kind.to_owned(), key.to_owned());
    let (mac, phone) = ("mac", "iphone_backup");
    assert_eq!(
        names(&[key(mac, "hardware:not-this-one"), key(phone, "secret")]),
        ["Mac", "iPhone"]
    );
    assert_eq!(
        names(&[key(phone, "x"), key(mac, "name:Studio"), key(phone, "y")]),
        ["iPhone 1", "Studio", "iPhone 2"]
    );
    if let Ok(this) = ingest::source_key(&Mac::This) {
        assert_eq!(names(&[key(mac, &this)]), ["This Mac"]);
    }
}

#[test]
#[ignore = "slow; run it to time a large archive"]
fn large_archive() {
    let mut world = World::new();
    world.apple("BEGIN");
    for n in 0..200_000 {
        world.message(&n.to_string(), 1 + n % 3, n, "hello there");
    }
    world.apple(
        "INSERT INTO attachment (guid, filename, mime_type)
             SELECT 'ATT-' || ROWID, '~/Library/Messages/Attachments/none', 'image/png'
             FROM message WHERE ROWID % 10 = 0;
         INSERT INTO message_attachment_join SELECT substr(guid, 5), ROWID FROM attachment;
         COMMIT;",
    );
    world.read(1000);
    let started = Instant::now();
    world.health();
    println!(
        "200,000 messages, 20,000 missing files: {:?}",
        started.elapsed()
    );
    let started = Instant::now();
    assert_eq!(world.unsaved().len(), 20_000);
    println!("listing the files: {:?}", started.elapsed());
}
