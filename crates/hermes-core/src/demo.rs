//! A made-up archive, to develop the app with. Never real messages.
//!
//! It writes a fake `chat.db`, Contacts and attachments to a temporary folder and
//! runs an ordinary ingest on them, so the app sees what ingest really saves.
//! There is something of every Tier 1 message type in it. Tests use the parts.

mod body;
pub(crate) mod contacts;

use std::{error::Error, fs, io::Cursor, path::Path};

use imessage_database::{
    plist::{Dictionary, Value},
    rusqlite::{self, Connection, ToSql, params},
};

use self::body::{FILE, Mark, body};
use crate::{
    archive::Archive,
    ingest::{self, Input, Mac, Report},
};

pub(crate) const APPLE_TABLES: &str = include_str!("demo/tables.sql");

const MINUTE: i64 = 60;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;

/// How much to add to the conversations that are always there.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Extra {
    /// Short ones, to try a long list with.
    pub conversations: usize,
    /// In the conversation with Mom, to try a long history with.
    pub messages: usize,
}

/// Make an archive in `folder`, which must not exist yet, as if it were `now_ms`.
pub fn create(folder: &Path, extra: Extra, now_ms: i64) -> Result<Report, Box<dyn Error>> {
    if folder.symlink_metadata().is_ok() {
        // It could be a real archive.
        return Err(format!("{} already exists", folder.display()).into());
    }
    let temp = tempfile::tempdir()?;
    let db = temp.path().join("chat.db");
    let mut phone = Phone::new(temp.path(), Connection::open(&db)?, now_ms / 1000)?;
    phone.db.execute_batch("BEGIN")?;
    phone.fill(extra)?;
    phone.db.execute_batch("COMMIT")?;
    let messages = phone.folder.clone();
    drop(phone);

    let cards = temp.path().join("AddressBook");
    contacts::write(&cards, &[CARDS]);
    ingest::run(
        &mut Archive::open(folder)?,
        &Input::Snapshot(db),
        &Mac::Named("Made-up Mac".into()),
        Some(
            messages
                .to_str()
                .ok_or("the temporary folder has an odd name")?,
        ),
        Some(&cards),
        |_| {},
    )
    .map_err(|err| err.to_string().into())
}

const CARDS: &[contacts::FakeCard<'_>] = &[
    ("mom", "Mom", "", "", &[MOM]),
    ("sam", "Sam", "Park", "", &[SAM]),
    ("jordan", "Jordan", "Lee", "", &[JORDAN]),
    ("alex", "Alex", "Rivera", "", &[ALEX]),
    ("priya", "Priya", "Shah", "", &[PRIYA]),
    ("dad", "Dad", "", "", &[DAD]),
    ("taylor", "Taylor", "Quinn", "", &[TAYLOR]),
    ("grandma", "Grandma", "", "", &[GRANDMA]),
];

// Numbers that are never given to anyone.
const MOM: &str = "+12025550101";
const SAM: &str = "+12025550102";
const JORDAN: &str = "jordan@example.com";
const ALEX: &str = "+12025550104";
const PRIYA: &str = "+12025550105";
const DAD: &str = "+12025550106";
const TAYLOR: &str = "+12025550107";
const GRANDMA: &str = "+12025550108";
const STRANGER: &str = "+12025550150";
const SPAM: &str = "prizes@example.net";

const SUNSET: Media = Media(
    "sunset.heic",
    "image/heic",
    include_bytes!("../demo/sunset.heic"),
);
const HILLS: Media = Media(
    "hills.jpg",
    "image/jpeg",
    include_bytes!("../demo/hills.jpg"),
);
const CLIP: Media = Media(
    "clip.mov",
    "video/quicktime",
    include_bytes!("../demo/clip.mov"),
);
const VOICE: Media = Media(
    "Audio Message.caf",
    "audio/x-caf",
    include_bytes!("../demo/voice.caf"),
);
const STICKER: Media = Media(
    "sticker.png",
    "image/png",
    include_bytes!("../demo/sticker.png"),
);
const GENMOJI: Media = Media(
    "genmoji.png",
    "image/png",
    include_bytes!("../demo/genmoji.png"),
);
const NOTES: Media = Media("packing list.txt", "text/plain", b"tent\nstove\nsocks\n");
/// Its file was never on the Mac.
const LOST: Media = Media("beach.jpg", "image/jpeg", b"");

/// Name, type and content.
#[derive(Clone, Copy)]
struct Media(&'static str, &'static str, &'static [u8]);

/// Who sent a message: a handle, or `None` for me.
type From = Option<i64>;

/// A message that was sent.
struct Sent {
    row: i64,
    guid: String,
}

/// Where the made-up messages are.
struct Phone {
    db: Connection,
    /// Like `~/Library/Messages`.
    folder: std::path::PathBuf,
    now: i64,
    /// When the next message is sent, in Unix seconds. Each takes a minute.
    clock: i64,
    service: &'static str,
}

type Done<T = ()> = rusqlite::Result<T>;

impl Phone {
    fn new(temp: &Path, db: Connection, now: i64) -> Result<Self, Box<dyn Error>> {
        db.execute_batch(APPLE_TABLES)?;
        let folder = temp.join("Messages");
        fs::create_dir_all(folder.join("Attachments"))?;
        Ok(Self {
            db,
            folder,
            now,
            clock: now,
            service: "iMessage",
        })
    }

    /// The next messages were sent this many seconds ago.
    fn ago(&mut self, seconds: i64) {
        self.clock = self.now - seconds;
    }

    fn handle(&self, address: &str) -> Done<i64> {
        self.db.execute(
            "INSERT INTO handle (id, service) VALUES (?1, ?2)",
            [address, self.service],
        )?;
        Ok(self.db.last_insert_rowid())
    }

    /// A chat, with one person or a group.
    fn chat(&self, handles: &[i64], name: &str) -> Done<i64> {
        let row: i64 = self
            .db
            .query_row("SELECT COUNT(*) + 1 FROM chat", [], |r| r.get(0))?;
        let (style, sign, id) = match handles {
            [one] => {
                let address = "SELECT id FROM handle WHERE ROWID = ?1";
                (45, '-', self.db.query_row(address, [one], |r| r.get(0))?)
            }
            _ => (43, '+', format!("chat{row}")),
        };
        self.db.execute(
            "INSERT INTO chat (ROWID, guid, style, chat_identifier, service_name, display_name)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                row,
                format!("{};{sign};{id}", self.service),
                style,
                id,
                self.service,
                name
            ],
        )?;
        for handle in handles {
            self.db.execute(
                "INSERT INTO chat_handle_join VALUES (?1, ?2)",
                [row, *handle],
            )?;
        }
        Ok(row)
    }

    fn send(&mut self, chat: i64, from: From, text: &str) -> Done<Sent> {
        self.db
            .prepare_cached(
                "INSERT INTO message (text, service, handle_id, is_from_me, date, date_delivered,
                                      is_read)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?5, 1)",
            )?
            .execute(params![
                text,
                self.service,
                from.unwrap_or(0),
                from.is_none(),
                apple_date(self.clock)
            ])?;
        let row = self.db.last_insert_rowid();
        // As long as Apple's, which the crate counts on.
        let guid = format!("00000000-0000-0000-0000-{row:012}");
        self.db
            .prepare_cached("UPDATE message SET guid = ?2 WHERE ROWID = ?1")?
            .execute(params![row, guid])?;
        self.db
            .prepare_cached("INSERT INTO chat_message_join VALUES (?1, ?2)")?
            .execute([chat, row])?;
        self.clock += MINUTE;
        Ok(Sent { row, guid })
    }

    /// A message with bubbles or styles.
    fn send_body(&mut self, chat: i64, from: From, pieces: &[(&str, &[Mark<'_>])]) -> Done<Sent> {
        let text: String = pieces.iter().map(|(text, _)| *text).collect();
        let sent = self.send(chat, from, &text)?;
        self.set(&sent, "attributedBody", body(pieces))?;
        Ok(sent)
    }

    /// A message with files, each in a bubble, and then some text.
    fn send_files(&mut self, chat: i64, from: From, files: &[Media], text: &str) -> Done<Sent> {
        let guids: Vec<String> = (0..files.len())
            .map(|index| format!("at_{index}_{}", self.clock))
            .collect();
        let marks: Vec<[Mark<'_>; 2]> = guids
            .iter()
            .enumerate()
            .map(|(part, guid)| [Mark::File(guid), Mark::Part(part as i64)])
            .collect();
        let mut pieces: Vec<(&str, &[Mark<'_>])> =
            marks.iter().map(|marks| (FILE, &marks[..])).collect();
        let last = [Mark::Part(files.len() as i64)];
        if !text.is_empty() {
            pieces.push((text, &last));
        }
        let sent = self.send_body(chat, from, &pieces)?;
        for (guid, file) in guids.iter().zip(files) {
            self.attach(&sent, guid, file)?;
        }
        Ok(sent)
    }

    fn attach(&self, to: &Sent, guid: &str, Media(name, mime, content): &Media) -> Done<i64> {
        self.db.execute(
            "INSERT INTO attachment (guid, filename, mime_type, transfer_name, total_bytes)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                guid,
                format!("~/Library/Messages/Attachments/{guid}/{name}"),
                mime,
                name,
                content.len() as i64
            ],
        )?;
        let row = self.db.last_insert_rowid();
        self.db.execute(
            "INSERT INTO message_attachment_join VALUES (?1, ?2)",
            [to.row, row],
        )?;
        if !content.is_empty() {
            let folder = self.folder.join("Attachments").join(guid);
            fs::create_dir_all(&folder)
                .and_then(|()| fs::write(folder.join(name), content))
                .map_err(|err| rusqlite::Error::ToSqlConversionFailure(err.into()))?;
        }
        Ok(row)
    }

    /// Make an attachment a sticker. A Genmoji comes with a description.
    fn sticker(&self, attachment: i64, app: &str, name: &str, description: &str) -> Done {
        self.db.execute(
            "UPDATE attachment SET is_sticker = 1, sticker_user_info = ?2, attribution_info = ?3,
                                   emoji_image_short_description = nullif(?4, '')
             WHERE ROWID = ?1",
            params![
                attachment,
                plist(&[("pid", app)]),
                plist(&[("bundle-id", app), ("name", name)]),
                description
            ],
        )?;
        Ok(())
    }

    fn set(&self, sent: &Sent, column: &str, value: impl ToSql) -> Done {
        self.db.execute(
            &format!("UPDATE message SET {column} = ?2 WHERE ROWID = ?1"),
            params![sent.row, value],
        )?;
        Ok(())
    }

    /// React to the first bubble of a message. The codes are Apple's: 2000 is a
    /// heart, 2006 an emoji, 2007 a sticker, and 1000 a sticker put on it.
    fn react(&mut self, chat: i64, from: From, to: &Sent, code: i64) -> Done<Sent> {
        let sent = self.send(chat, from, "")?;
        self.set(&sent, "associated_message_type", code)?;
        let target = format!("p:0/{}", to.guid);
        self.set(&sent, "associated_message_guid", target)?;
        Ok(sent)
    }

    fn reply(&mut self, chat: i64, from: From, to: &Sent, text: &str) -> Done<Sent> {
        let sent = self.send(chat, from, text)?;
        self.set(&sent, "thread_originator_guid", &to.guid)?;
        self.set(&sent, "thread_originator_part", "0:0:1")?;
        Ok(sent)
    }

    /// Something that happened in a group, in Apple's numbers.
    fn event(&mut self, chat: i64, from: From, item: i64, action: i64) -> Done<Sent> {
        let sent = self.send(chat, from, "")?;
        self.set(&sent, "item_type", item)?;
        self.set(&sent, "group_action_type", action)?;
        Ok(sent)
    }

    fn fill(&mut self, extra: Extra) -> Done {
        self.mom(extra.messages)?;
        self.sam_and_jordan()?;
        self.alex()?;
        self.book_club()?;
        self.dad()?;
        self.taylor()?;
        self.others()?;
        self.more(extra.conversations)
    }

    /// A long history, with reactions, a voice note, and edited and unsent messages.
    fn mom(&mut self, extra: usize) -> Done {
        let mom = self.handle(MOM)?;
        let chat = self.chat(&[mom], "")?;
        for index in 0..extra {
            // The oldest are ten years old, and the newest a hundred days.
            let days = 100 + (10 * 365 - 100) * (extra - index) as i64 / extra as i64;
            self.ago(days * DAY - index as i64 % 600 * MINUTE);
            let from = (index % 3 != 0).then_some(mom);
            self.send(chat, from, SMALL_TALK[index % SMALL_TALK.len()])?;
        }
        self.ago(3650 * DAY);
        self.send(
            chat,
            Some(mom),
            "Merry Christmas sweetheart! Grandpa loved the call",
        )?;
        let photo = self.send_files(chat, Some(mom), &[SUNSET], "")?;
        self.react(chat, None, &photo, 2000)?;
        let thanks = "Merry Christmas! Miss you all. That sweater is amazing";
        let sent = self.send(chat, None, thanks)?;
        self.react(chat, Some(mom), &sent, 2000)?;

        self.ago(60 * DAY);
        let voice = self.send_files(chat, Some(mom), &[VOICE], "")?;
        let smile = self.react(chat, None, &voice, 2006)?;
        self.set(&smile, "associated_message_emoji", "🥹")?;
        let unsent = self.send(chat, Some(mom), "")?;
        self.set(&unsent, "date_edited", apple_date(self.clock))?;
        self.set(&unsent, "message_summary_info", edit_summary(1, &[], &[0]))?;

        self.ago(HOUR);
        self.send(chat, Some(mom), "Are you free to talk today?")?;
        let sent = self.edited(
            chat,
            "I’ll call you after work",
            "I’ll call you after work tonight",
        )?;
        self.react(chat, Some(mom), &sent, 2001)?;
        let sent = self.send(chat, None, "Love you")?;
        let hands = self.react(chat, Some(mom), &sent, 2006)?;
        self.set(&hands, "associated_message_emoji", "🙏")
    }

    /// A message from me that said something else first.
    fn edited(&mut self, chat: i64, before: &str, after: &str) -> Done<Sent> {
        let marks = [Mark::Part(0)];
        // Apple counts these from 2001, in seconds.
        let sent_at = (apple_date(self.clock) / 1_000_000_000) as f64;
        let versions = [
            (sent_at, body(&[(before, &marks)])),
            (sent_at + 90.0, body(&[(after, &marks)])),
        ];
        let sent = self.send_body(chat, None, &[(after, &marks)])?;
        self.set(&sent, "date_edited", apple_date(self.clock + 30))?;
        self.set(
            &sent,
            "message_summary_info",
            edit_summary(1, &versions, &[]),
        )?;
        Ok(sent)
    }

    /// A group without a name, with replies, a mention, text styles and effects.
    fn sam_and_jordan(&mut self) -> Done {
        let (sam, jordan) = (self.handle(SAM)?, self.handle(JORDAN)?);
        let chat = self.chat(&[sam, jordan], "")?;
        self.ago(30 * DAY);
        let part = Mark::Part(0);
        self.send_body(
            chat,
            Some(sam),
            &[
                ("Bold", &[part, Mark::Bold]),
                (", ", &[part]),
                ("italic", &[part, Mark::Italic]),
                (", ", &[part]),
                ("underline", &[part, Mark::Underline]),
                (" and ", &[part]),
                ("strikethrough", &[part, Mark::Strikethrough]),
            ],
        )?;
        self.send_body(
            chat,
            Some(jordan),
            &[("NO WAY", &[part, Mark::Animation(5)])],
        )?;
        for (from, text, effect) in [
            (
                None,
                "WE GOT THE HOUSE",
                "com.apple.MobileSMS.expressivesend.impact",
            ),
            (
                Some(sam),
                "guess who’s moving in next door",
                "com.apple.MobileSMS.expressivesend.invisibleink",
            ),
            (
                Some(jordan),
                "Happy New Year!!",
                "com.apple.messages.effect.CKFireworksEffect",
            ),
        ] {
            let sent = self.send(chat, from, text)?;
            self.set(&sent, "expressive_send_style_id", effect)?;
        }
        self.ago(DAY);
        let speaker = self.send(chat, Some(jordan), "Who’s bringing the speaker?")?;
        self.reply(chat, None, &speaker, "I’ve got it")?;
        self.reply(chat, Some(sam), &speaker, "You’re the best")?;
        self.reply(chat, Some(jordan), &speaker, "Perfect")?;
        self.send_body(
            chat,
            None,
            &[
                ("@Jordan", &[part, Mark::Mention(JORDAN)]),
                (" can you grab ice?", &[part]),
            ],
        )?;
        self.send(chat, Some(jordan), "are we still on for Friday?")?;
        Ok(())
    }

    /// Photos, video, a document, a missing file and links.
    fn alex(&mut self) -> Done {
        let alex = self.handle(ALEX)?;
        let chat = self.chat(&[alex], "")?;
        self.ago(5 * DAY);
        let link = "https://example.com/trails";
        self.send_body(
            chat,
            Some(alex),
            &[
                ("This one looks good: ", &[Mark::Part(0)]),
                (link, &[Mark::Link(link), Mark::Part(0)]),
            ],
        )?;
        self.send_files(chat, None, &[NOTES], "Here’s what to bring")?;
        self.send_files(chat, Some(alex), &[CLIP], "")?;
        self.send_files(chat, Some(alex), &[LOST], "Last year")?;
        self.send_files(chat, Some(alex), &[HILLS, SUNSET], "")?;
        Ok(())
    }

    /// A group with a name, events and a partly unsent message.
    fn book_club(&mut self) -> Done {
        let sam = "SELECT ROWID FROM handle WHERE id = ?1";
        let sam: i64 = self.db.query_row(sam, [SAM], |r| r.get(0))?;
        let (priya, guest) = (self.handle(PRIYA)?, self.handle("+12025550109")?);
        let chat = self.chat(&[sam, priya, guest], "Book club")?;
        self.ago(40 * DAY);
        let added = self.event(chat, Some(sam), 1, 0)?;
        self.set(&added, "other_handle", priya)?;
        let named = self.event(chat, Some(sam), 2, 0)?;
        self.set(&named, "group_title", "Book club")?;
        let photo = self.event(chat, Some(priya), 3, 1)?;
        self.attach(&photo, "at_group_photo", &HILLS)?;
        self.event(chat, Some(guest), 3, 0)?;
        self.ago(20 * DAY);
        let marks = [Mark::Part(0)];
        let text = [("Happy birthday!!", &marks[..])];
        let sent = self.send_body(chat, Some(priya), &text)?;
        self.set(&sent, "date_edited", apple_date(self.clock))?;
        self.set(&sent, "message_summary_info", edit_summary(2, &[], &[1]))?;
        let poll = self.send(chat, Some(sam), "")?;
        let app = "com.apple.messages.MSMessageExtensionBalloonPlugin:0000000000:com.apple.messages.Polls";
        self.set(&poll, "balloon_bundle_id", app)?;
        self.send(chat, Some(priya), "next pick is up to you")?;
        Ok(())
    }

    /// Sent in other ways than iMessage, and one that failed.
    fn dad(&mut self) -> Done {
        for (service, days, from_me, text) in [
            ("SMS", 32, true, "Running 5 min late"),
            (
                "iMessageLite",
                31,
                false,
                "Made it to camp, no service here",
            ),
            ("RCS", 30, false, "Got your photo, thanks!"),
            ("iMessage", 29, false, "Did the package arrive?"),
        ] {
            self.service = service;
            let dad = self.handle(DAD)?;
            let chat = self.chat(&[dad], "")?;
            self.ago(days * DAY);
            let sent = self.send(chat, (!from_me).then_some(dad), text)?;
            if service == "SMS" {
                self.set(&sent, "subject", "Dinner")?;
                let failed = self.send(chat, None, "Can you hear me?")?;
                self.set(&failed, "error", 22)?;
            }
        }
        Ok(())
    }

    /// Stickers and Genmoji: alone, in text, put on a bubble and as a reaction.
    fn taylor(&mut self) -> Done {
        let taylor = self.handle(TAYLOR)?;
        let chat = self.chat(&[taylor], "")?;
        self.ago(45 * DAY);
        let sent = self.send_body(
            chat,
            Some(taylor),
            &[(FILE, &[Mark::File("at_sticker"), Mark::Part(0)])],
        )?;
        let pack = "com.example.stickers";
        let row = self.attach(&sent, "at_sticker", &STICKER)?;
        self.sticker(row, pack, "Fun Pack", "")?;

        let genmoji = [Mark::File("at_genmoji"), Mark::Emoji, Mark::Part(0)];
        let pieces: [(&str, &[Mark<'_>]); 2] =
            [("party time ", &[Mark::Part(0)]), (FILE, &genmoji)];
        let sent = self.send_body(chat, None, &pieces)?;
        let row = self.attach(&sent, "at_genmoji", &GENMOJI)?;
        let app = "com.apple.messages.genmoji";
        self.sticker(row, app, "", "cat wearing a party hat")?;

        let here = self.send(chat, Some(taylor), "We’re here!")?;
        for (code, guid) in [(2007, "at_reaction"), (1000, "at_placed")] {
            let sticker = self.react(chat, None, &here, code)?;
            let row = self.attach(&sticker, guid, &STICKER)?;
            self.sticker(row, pack, "Fun Pack", "")?;
        }
        self.send(chat, Some(taylor), "haha yes exactly")?;
        Ok(())
    }

    /// An old conversation, a stranger, junk, and a message that is in no chat.
    fn others(&mut self) -> Done {
        let grandma = self.handle(GRANDMA)?;
        let chat = self.chat(&[grandma], "")?;
        self.ago(2600 * DAY);
        self.send(chat, None, "How do I make your soup?")?;
        self.send_files(chat, Some(grandma), &[VOICE], "")?;

        for (address, filter, text) in [
            (STRANGER, 1, "Hi, is the bike still for sale?"),
            (SPAM, 2, "You have won! Claim your prize now"),
        ] {
            let handle = self.handle(address)?;
            let chat = self.chat(&[handle], "")?;
            self.ago(12 * DAY);
            self.send(chat, Some(handle), text)?;
            let filtered = "UPDATE chat SET is_filtered = ?2 WHERE ROWID = ?1";
            self.db.execute(filtered, [chat, filter])?;
        }
        let lost = self.send(0, Some(grandma), "This one lost its conversation")?;
        self.db.execute(
            "DELETE FROM chat_message_join WHERE message_id = ?1",
            [lost.row],
        )?;
        Ok(())
    }

    fn more(&mut self, conversations: usize) -> Done {
        for index in 0..conversations {
            let handle = self.handle(&format!("person{index}@example.com"))?;
            let chat = self.chat(&[handle], "")?;
            // The newest is six days old, and there are eight a day before it.
            self.ago(6 * DAY + index as i64 * 3 * HOUR);
            for turn in 0..3 {
                let text = SMALL_TALK[(index + turn) % SMALL_TALK.len()];
                self.send(chat, (turn != 1).then_some(handle), text)?;
            }
        }
        Ok(())
    }
}

const SMALL_TALK: &[&str] = &[
    "How was your day?",
    "Pretty good! Went for a walk by the river after work",
    "ok",
    "Do you want anything from the store?",
    "Bread and maybe some of those little oranges, if they have them. We’re out of coffee too",
    "On my way",
    "😂😂",
    "Did you see the moon tonight?",
    "Call me when you get a chance, nothing urgent",
    "See you at 7",
    "Sounds good to me",
];

/// Nanoseconds since 2001, from Unix seconds.
fn apple_date(unix: i64) -> i64 {
    (unix - 978_307_200) * 1_000_000_000
}

/// What Apple keeps about edits: `parts` bubbles, the bodies the first has had
/// with when, in seconds since 2001, and the bubbles that were unsent.
pub(crate) fn edit_summary(parts: usize, edited: &[(f64, Vec<u8>)], unsent: &[i64]) -> Vec<u8> {
    let mut otr = Dictionary::new();
    for part in 0..parts {
        otr.insert(part.to_string(), Value::Dictionary(Dictionary::new()));
    }
    let mut root = Dictionary::new();
    root.insert("otr".into(), Value::Dictionary(otr));
    if !edited.is_empty() {
        let events = edited.iter().map(|(date, body)| {
            let mut event = Dictionary::new();
            event.insert("d".into(), Value::Real(*date));
            event.insert("t".into(), Value::Data(body.clone()));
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
    binary(root)
}

/// A property list with only text in it.
pub(crate) fn plist(pairs: &[(&str, &str)]) -> Vec<u8> {
    let mut dictionary = Dictionary::new();
    for (key, value) in pairs {
        dictionary.insert((*key).into(), Value::String((*value).into()));
    }
    binary(dictionary)
}

/// In Apple's binary format.
fn binary(dictionary: Dictionary) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    let value = Value::Dictionary(dictionary);
    value.to_writer_binary(&mut out).expect("a list in memory");
    out.into_inner()
}

#[cfg(test)]
mod tests;
