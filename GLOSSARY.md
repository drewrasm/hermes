# Hermes glossary

What words mean in this project, how things work today, and why decisions were made.
Agents: read this before working, and update it in the same PR when a term, behavior or decision changes.

- Designs: [Hermes canvas](https://claude.ai/artifact/JqWfivUxD4NMVXWZysX1Mf) (source of truth for screens)
- Work: [project board](https://github.com/users/drewrasm/projects/2)

## Terms

### Hermes

- **Hermes**: a Mac app that keeps a private, local copy of all your iMessages so you can clear old messages from your iPhone and iCloud without losing them.
- **Archive**: Hermes' own copy of your messages: the Hermes database plus the copied attachment files, in a folder the user chooses. Nothing is uploaded.
- **Hermes database**: our SQLite database inside the archive. Its schema is ours, not Apple's (#8). Design: `docs/schema.md`.
- **Surrogate id**: the integer `*_id` primary key on our tables. Archive-local, never Apple's ROWID, never exported; identity is the guid.
- **Source state**: whether a row is still in one particular source: `present`, `recoverable` (in Apple's 30-day recently-deleted collection) or `gone`. Kept per source, so a message can be gone from the Mac and present on the iPhone. Rows are never deleted from the archive because they left a source; unsent content is the exception.
- **Raw row**: Apple's original row (JSON plus undecoded blobs) in a `*_raw` table, kept so a newer parser can re-read it. Links between raw rows are saved by guid too, so they survive a row that doesn't parse.
- **Reaction**: a tapback event, added or removed, in our `reaction` table.
- **Parse version**: our own counter, per message, for which interpretation of Apple's data produced the parsed columns. Separate from the schema version.
- **Copy status**: whether an attachment's bytes are in the archive: `stored`, `missing` or `unreadable`. One whose row didn't parse is reported as `unparsed`.
- **Source**: a device messages are read from. A Mac's `chat.db`, or an iPhone, through its backups. Two backups of one iPhone are one source.
- **Snapshot**: a consistent point-in-time copy of `chat.db`, made with SQLite's backup API, never a plain file copy (#7). A full, unencrypted copy of the messages, so it is kept only as long as needed.
- **iPhone backup**: a copy of an iPhone that Finder makes on the Mac, in `~/Library/Application Support/MobileSync/Backup`. Usually encrypted with a password of its own. A new backup replaces the previous one of the same iPhone.
- **Ingest**: parsing a snapshot and writing it into the Hermes database, copying attachments as we go (#9).
- **Sync**: a repeat ingest into an archive that already exists. Reads the whole source, writes only what changed (#11). Not built yet.
- **Verify**: proving every message and attachment in the source is in the archive (#10). It says nothing about what is only on an iPhone or in iCloud.
- **Safe to free up**: what Hermes tells the user only after verify passes with nothing missing, and the iPhone was compared too (#38). Never shown while iCloud-only items are missing (#28). `hermes verify` never says it.
- **Check**: one finished verify, with its result saved in the archive.
- **Archive health**: what the archive knows about itself: when each device was last saved, what was added, the space used, and problems (#53). It can't see what a device has now, so the best it says is "no known problems".
- **Background file**: an attachment Messages doesn't show as a file, such as the data behind a link preview. Counted apart from files people would miss.
- **Doctor**: diagnostics about the source and archive, such as access and counts (`hermes doctor`).

### Apple's data

- **`chat.db`**: the SQLite database Messages keeps at `~/Library/Messages/chat.db`. Apple's, live, constantly written to (WAL mode). Hermes only reads it.
- **Attachments folder**: `~/Library/Messages/Attachments`, where the files `chat.db` points to live. Some referenced files are missing (expired, offloaded to iCloud, or never downloaded).
- **Full Disk Access (FDA)**: the macOS permission needed to read `chat.db` and the Contacts database. Without it, opening the file fails with "permission denied". Granted per app in System Settings > Privacy & Security > Full Disk Access.
- **iCloud-only**: messages or attachments that exist in iCloud but not on this device. With Messages in iCloud on, a device (iPhone or Mac) may store only the most recently accessed messages, according to Apple. Hermes cannot read the rest; the user has to download them first (Messages > conversation Info > download attachments) (#28).
- **guid**: Apple's ID for a message, chat or attachment. Message guids nearly always match between a Mac and an iPhone. Chat and attachment guids don't, so they identify a row only within one source (#37). Stable across syncs. Hermes keys its own data on these.
- **ROWID**: SQLite's row number in `chat.db`. Not stable across devices; don't use it as an identity.
- **Handle**: one address (phone number or email) on one service. One person can have many handles.
- **Chat**: one row in Apple's `chat` table. A single conversation can be split across several chats (different services, duplicates).
- **Conversation**: what the user sees as one thread: chats merged after deduplication. In the Hermes database it is a derived table with our own stable id.
- **Participant group**: handles that belong to the same person (same address, same `person_centric_id`, or same Contacts card). Stored as `participant`.
- **Contact card**: one entry in the Mac's Contacts, with a name and addresses. Hermes saves the names of the ones that match a handle, in `contact`.
- **Shared address**: a phone number or email on several contact cards, such as a family's phone. It gets a name, but joins nobody.
- **Representative chat**: the one chat picked to name a merged conversation.
- **Orphaned message**: a message not linked to any chat. Kept, not dropped.
- **Recoverable message**: a "recently deleted" message still in Apple's 30-day recovery collection.
- **Tapback**: a reaction (heart, thumbs up, emoji, sticker) on a message or one part of it.
- **Multi-part message / component**: one message bubble group made of several parts (text, attachments, stickers). Replies and tapbacks can target a specific part.
- **Expressive / effect**: bubble or screen effects (slam, confetti).
- **Event**: something that happened in a conversation, such as someone leaving. The crate calls it an announcement.
- **Span**: a stretch of a bubble's text that is bold, a link, a mention and so on, or a custom emoji in it. The read API turns them into **runs**: pieces that each look the same.
- **Genmoji / custom emoji**: an image that sits in a line of text like an emoji. Apple keeps it as a sticker attachment, often with a description.
- **Placed sticker**: one put on a bubble, not used as a reaction.
- **Service**: how a message was sent: iMessage, SMS, MMS, RCS or Satellite.

### Libraries

- **`imessage-database`**: Rust crate (by ReagentX, part of `imessage-exporter`) that reads `chat.db` read-only and decodes Apple's formats into Rust types. Pinned to `=5.0.1`.
- **`imessage-exporter`**: the CLI from the same project that writes txt/html exports. A binary only; we don't depend on it.
- **Capabilities**: `imessage-database`'s probe of which columns and tables this `chat.db` has (`Capabilities::determine`). Every message query needs it.
- **QueryContext**: `imessage-database`'s filter for message queries (dates, chats).
- **typedstream / `attributedBody`**: Apple's binary format for message bodies (text, formatting, parts). Decoded by the crate.
- **Message type tiers**: from the canvas. Tier 1 = types rendered fully in v1; Tier 2 = shown as cards; Tier 3 = fallback for anything unknown.

## How it works today

- Cargo workspace with three crates:
  - `crates/hermes-core`: all logic. Today it has `source`: it opens `chat.db` through `imessage-database` (`get_connection` + `Capabilities::determine`), returns the open connection or an `AccessError` (`Missing`, `Denied`, `Unusable`) translated from the library's errors, and counts what's inside with the library's `run_diagnostic` functions.
  - `crates/hermes-cli`: the `hermes` command, a thin wrapper over core. Today: `hermes snapshot` and `hermes doctor` (access check plus counts of messages, handles and attachments, including missing attachment files; errors go to stderr; `--attachment-root` for attachments that aren't in `~/Library/Messages`).
  - `app/src-tauri`: the app's window, menu and commands, a thin wrapper over `hermes-core::read`. Its page is in `app/src`.
- `hermes-core::schema`: the Hermes database DDL (`migrations/`) and a migration runner keyed on `PRAGMA user_version`. Tested against in-memory SQLite with fake rows.
- `hermes-core::snapshot`: `create` copies `chat.db` with the backup API and returns a `Snapshot` (path, time, source path and size). `hermes snapshot` runs it (`--db`, `--out`).
- `hermes-core::archive`: opens or creates an archive folder (`hermes.db`, readable only by the user) and locks it, so only one run writes at a time.
- `hermes-core::ingest`: saves a snapshot's messages, reactions, chats, people and attachments to the archive, regroups conversations, copies attachment files into `blobs/`, and returns a `Report` of counts. `hermes ingest --archive <folder>` runs it.
- `hermes-core::iphone`: finds iPhone backups, unlocks them with `crabapple`, and reads the Messages database and attachment files in them. `hermes ingest --iphone --archive <folder>` saves the newest one to the archive.
- `hermes-core::contacts`: reads names, phone numbers and emails from the Mac's Contacts. Ingest saves the names it can match and joins people's handles with them.
- `hermes-core::verify`: compares a snapshot with the archive, row by row, and returns a `Report` of counts. `hermes verify --archive <folder>` runs it and fails unless everything is there. It checks messages, chats, attachments and their files.
- `hermes-core::read`: what the app shows. `Reader` opens an archive without locking it. Today it lists conversations, pages through their messages and searches them; `hermes query conversations`, `messages` and `search` print the results. `hermes query health` prints how the archive is doing. The rest is #2.
- The app: opens an archive that `hermes ingest` made and remembers it for next time. If it can't be opened, the app says why. File > Open Archive… opens another. It only counts the conversations so far; the list is #63 and the messages are #64.
- `hermes-core::demo` (feature `demo`): builds a made-up `chat.db` with contacts and attachments and saves it with the real ingest, for working on the app and testing it.
- No sync yet (#45).

Planned flow:

```
chat.db ──snapshot──▶ snapshot.db ──ingest (imessage-database)──▶ Hermes database + attachments ──read API──▶ app / CLI
```

## Decisions

Newest first. Each one says what we chose, why, and what we rejected.

### 2026-12-30: The app (#62)

- **Tauri, React and shadcn, calling `hermes-core` directly.** **Why**: the logic is already in Rust, and the canvas maps onto shadcn. **Rejected**: SwiftUI, which would need a bridge to Rust.
- **The first version only reads an archive.** Saving stays in the CLI. **Why**: the app doesn't need Full Disk Access. An archive from an older Hermes has to be updated with `hermes ingest` first.
- **Suggested place for an archive: `~/Hermes Archive`.** **Why**: iCloud can sync Documents and Desktop, and Hermes is for freeing up iCloud.
- **The page's types are generated from the Rust ones** with `ts-rs`, behind core's `app` feature, and CI fails if they are out of date. **Rejected**: a second set of types in the app; `tauri-specta`, which has no stable release for Tauri 2.
- **Attachments are shown through Tauri's asset protocol**, limited to the open archive's `blobs` folder. **Why**: it already handles seeking in video. **Rejected**: our own protocol by file id. **Limit**: Tauri can't take access back, so the attachments of an archive opened earlier stay readable until the app quits, and the page sees file paths.
- **The page can't reach the network.** The content security policy blocks it, and the fonts are in the app.
- **The app never changes what's saved.** **Limit**: SQLite may still make or tidy its helper files next to `hermes.db`, and finish writing a save that was interrupted, as with `hermes query`.
- **If the archive's drive is unplugged, the app notices before the next read** and says so. **Limit**: if it's unplugged during a read, the app can crash, because SQLite has a file mapped into memory. Nothing saved is lost.
- **Made-up archives go through the real ingest**, from a made-up `chat.db`. **Why**: the app then sees what ingest really writes. **Rejected**: writing rows straight into a Hermes database.
- **Screens show only what works.** Sidebar items appear with their screens. Light mode only for now.

### 2026-12-27: Archive health (#53)

Details: `docs/schema.md` > Checks and > Archive health.

- **Every verify saves its result**, in its own table. **Why**: the screen shows the last check and past ones. **Rejected**: keeping only the latest.
- **What a run added is worked out from what we already store.** **Why**: it works for past runs, and ingest stays as it is. **Rejected**: the count in `ingest_run`, which includes reactions; recording it at each ingest. **Limit**: the same file sent twice counts once, and one that was copied again counts in the later run.
- **Each device shows two date ranges**: everything it ever gave us, and what it still had at its last save. The archive has one of its own. **Limit**: a range says nothing about gaps.
- **A status, worst first**: nothing saved, last save failed, last check found a problem, files missing, some of it can't be shown yet, no known problems. **Why**: the app and CLI say the same. **Rejected**: "You're protected, every message is saved", which the archive can't know. **Limit**: a save that failed before it could read the messages, such as without Full Disk Access, leaves no trace in the archive.
- **Files not copied are listed one by one**, with their conversation, and never called "in iCloud" (#28). Background files are counted apart and don't change the status.
- **Space is the size of the files plus the database.** **Rejected**: measuring the drive, since macOS doesn't easily tell which space is shared with the originals.
- **Devices are called "This Mac", "Mac", "iPhone" or the name given with `--source-name`**, with a number if there are several. **Later**: their real names, which ingest would have to save.

### 2026-12-27: Events, effects and text styles (#50)

Checked on one Mac. Details: `docs/schema.md` > Messages.

- **Each group event is a row that says what happened, to whom, and the new name.** Who did it is the message's sender. **Why**: the app can build any sentence from it. **Rejected**: columns on `message`, empty for almost every row. **Limit**: when someone adds or removes *you*, it shows your own phone number or email, unless Apple marks it as you.
- **Styles, animations, links and mentions are stretches of a bubble's text**, and a Genmoji is a place in it. The saved text stays plain, so search doesn't change. The read API hands the app ready pieces. **Rejected**: saving what Apple detects, such as flights and tracking numbers (nothing shows them; they stay in the raw rows).
- **An effect is saved by name**, or by Apple's own id if we don't know it. Happy Birthday is `balloons`, as in the crate. Whether to replay it is still #16.
- **A sticker placed on a bubble is not a reaction.** People can place several, and changing a reaction leaves them. **Rejected**: saving a sticker's look, such as shiny (it's only inside the image file).
- **A message is "not delivered" if it's yours and Apple has an error for it.** Apple's "delivered" can't tell: many messages that were sent never get it. A reaction that failed isn't marked.
- **Scheduled messages wait until one turns up.** Apple's fields for them are in the raw rows.
- **The next ingest fills this in** for messages still in Messages. Ones that have left it wait for a re-parse, also if an older iPhone backup still has them (an older copy never replaces a newer one), except failed messages and placed stickers, which the migration can tell from the raw row.

### 2026-12-27: Messages in a conversation (#49)

- **Deleted messages stay where they were.** Those in Apple's Recently Deleted are marked; once they are gone from there, the mark goes too. **Why**: a message that left a device may only have moved to iCloud. **Rejected**: marking all of them; hiding them.
- **What we can't show yet keeps its place**, as an unknown message. **Why**: nothing disappears silently. **Rejected**: leaving them out until #54.
- **Messages in no chat have their own list.** **Rejected**: guessing the conversation from the sender (a group message could end up in a private chat).
- **Of each person's reactions to a bubble, the last one counts.** **Why**: Apple keeps one row per person and replaces it; we keep the replaced ones. Placed stickers are apart (#50).
- **A message shows in one conversation**, also if Apple links it to chats in several: the one ingest chose. **Why**: none were found on the one Mac checked. **Later**: show it in each, if they turn up.
- **Pages start from a message or a date**, not a page number. **Why**: a sync can add older messages while the app is open.

### 2026-12-27: iPhone backups (#38)

- **The password is asked for every time and never saved.** **Why**: it opens everything in the backup, not only messages, and importing is rare. **Rejected**: the Keychain.
- **`hermes ingest --iphone` reads the newest finished backup** and shows its date first. With backups of several devices, it asks which. `--backup <folder>` reads a particular one, such as a copy.
- **It warns that connecting the iPhone can start a new backup**, which replaces this one. If that happens during an import, the import stops.
- **`crabapple` decrypts**, by the author of `imessage-database` and pinned like it. Its `Backup::open` isn't used, because it decrypts Apple's index of the backup to a shared temporary folder, and opens one that isn't encrypted for writing.
- **The decrypted database is always deleted**, also after a failure. **Why**: unlike a Mac's messages, the backup is still there for a retry. Attachments are decrypted straight into the archive.
- **A file must be as long as the backup says, and inside the backup.** **Why**: about 1 in 256 files decrypted with the wrong key looks valid otherwise, and `--backup` could be given a folder made to lead elsewhere.
- **Except the Messages database, which can vouch for itself** (2026-12-30). If its size isn't the one in the backup's index, Hermes accepts it only if it is exactly as long as its own header says, that header is current, and SQLite's check passes. **Why**: in a real iOS 27 backup the index had the wrong size for a database that was whole, while every attachment's was right. A wrong key or a cut-off file still fails. **Rejected**: relying on SQLite's check alone (its page count can be out of date, and a wrong length is the clearest sign of damage); asking for a new backup (it could have the same problem).
- **Recent changes in a backup are never skipped silently.** The `-wal` file must be exactly as long as the index says, also if that is empty. If there is one and the database's size is off, the import stops. **Why**: the two could be from different moments, and SQLite ignores changes that don't fit without an error, so the newest messages would be missing.
- **An attachment's file is looked up by its path in Apple's index.** **Why**: `imessage-database` works out its name in the backup only for paths that start with `~`, and some have the iPhone's full path.
- **Later**: `hermes verify` for iPhone backups.

### 2026-12-27: Search (#51)

- **A message has to have every word, in any order, and the last word can be unfinished.** Quotes mean side by side, and a closing quote means that the last word is finished. Words typed without a space, such as "wi-fi", have to be side by side too. **Why**: results appear while typing. **Rejected**: only words side by side (misses "the house by the lake").
- **Best match**: text and subject before file names and link titles, then words side by side before words apart, then SQLite's own score, then the newest.
- **Each result is in one tab**, so the counts add up: Photos if it has a photo or video, or else Links, or else Messages. **Rejected**: counting it in both.
- **A person's name finds people and named groups, not their messages.** Choosing one sets a filter. **Later**: understanding "photos from Mom" or "2019". **Rejected for now**: guessing that someone means a filter (wrong when they want those words).
- **Results are grouped by conversation**, the one with the first result first, with a few from each and how many there are.
- **Junk is left out but counted**. It can be included, and always is when searching in one junk conversation.
- **Names that Messages never shows don't match**: those of stickers, custom emoji and the data behind link previews. They are mostly random codes, which short words would match. The index does have them; reading leaves them out.

### 2026-12-27: Matching chats and attachments across devices (#37)

Checked on one Mac and one iPhone. Rules: `docs/schema.md` > Matching across devices.

- **Chats that share a message are one conversation.** **Why**: message guids match across devices, chat guids don't. The crate's rules already join chats with the same people; this adds groups whose name or members differ.
- **Attachments match within a message, by a unique name or size**, or when each device has only one. **Why**: a wrong match could report a missing photo as saved, so anything unclear stays unmatched. **Rejected**: position (wrong for most messages with several); bubble alone (wrong for about 1 in 20).
- **An attachment is saved if we have the file from any device.**

### 2026-12-27: Names from Contacts (#32)

- **Names come from this Mac's Contacts and are saved in the archive** at each ingest, only for cards that match a handle. Details: `docs/schema.md` > Contacts. **Why**: the archive has to make sense without this Mac. **Rejected**: looking names up when showing them (lost with the Mac).
- **A changed name is updated; a deleted card keeps its last name.** The same goes for which handles belong together. **Why**: tidying up Contacts shouldn't turn old conversations back into numbers.
- **Two addresses are one person only if exactly one card has both.** A shared address gets the name of its fullest card and joins nobody. **Why**: wrongly mixing two people's messages is worse than showing one person twice. **Cost**: someone with a card in two accounts, such as iCloud and Google, usually counts as shared, so their phone and email stay apart.
- **If any account in Contacts can't be read, none is used**, and ingest goes on with a warning. **Why**: an address could look like it has one owner when it has two.
- **The matching code is ours, adapted from `imessage-exporter`**, because the crate doesn't have it. **Limit**: a number saved without its country code only matches if it is American.

### 2026-12-27: Conversation list (#48)

- **Readers don't lock the archive, and the database uses WAL mode.** Details: `docs/schema.md` > Reading while writing. **Why**: the app can stay open while a sync runs. **Rejected**: opening the archive briefly for each query (the app would stall during a long sync).
- **A group without a name is called by its people**, such as "Sam, Jordan, Priya + 2 others". The library builds it, so the app and CLI match. **Rejected**: leaving it to each screen.
- **Junk is listed apart; unknown senders are in the main list, marked.** A conversation is junk only if all its chats are. **Why**: unknown senders are often real. **Rejected**: mixing junk in; hiding both.
- **The whole list is loaded at once.** 5,000 made-up conversations take about 0.1 s. **Rejected for now**: pages (more work for the app, and the list can shift between them).
- **The preview and time are the last message's.** Reactions and group events don't count. A group with only events has no preview, and the time of the last event. Empty conversations are left out.

### 2026-12-27: Sync (#11)

Agreed, not built yet.

- **Every sync reads the whole source**, using ingest's code, and writes only what changed. **Why**: edits, unsends, tapbacks and deletions change old rows, and a repeat run over 100,000 made-up messages takes about 5 s. **Rejected**: reading only what changed (easy to miss something, for little gain).
- **`hermes sync` never creates an archive**; it stops if there isn't one. **Why**: with the archive's drive unplugged, a background `ingest` could start a second archive in its place. **Rejected**: scheduling `ingest`.
- **Weekly, plus "Sync now"**, and after waking if the Mac was asleep. **Why**: deleted messages usually stay recoverable for about 30 days, which leaves room for a missed run. **Rejected**: daily, hourly or on every change (more work than a partial source is worth). **Cost**: short-lived content, such as expiring voice messages, is more likely to be missed.
- **Notify only when the user has to act**: at once if Full Disk Access is lost or the disk is full; after 2 weeks without a successful sync if the drive is unplugged. **Rejected**: after every failure (noisy).
- **A Mac's `chat.db` is never assumed to be complete.** Sync catches new messages; an iPhone backup (#38) adds what the Mac lacks. A backup may be incomplete too: see iCloud-only.
- **The background job waits for the app shell decision**, because that decides how it gets Full Disk Access.

### 2026-12-27: Verify (#10)

- **Compares with a fresh snapshot**, always deleted afterwards, or one passed with `--snapshot`, never deleted. **Why**: it checks the messages as they are now. Giving ingest and verify the same file makes the comparison exact. **Rejected**: keeping ingest's snapshot (a full copy of the messages, and an older moment); running ingest first (a check shouldn't change what it checks).
- **Compares Apple's whole row, not only its guid**, plus its people, chats and attachments, and that the tables the app reads have it with the same links. **Rejected**: guids only (misses wrong content); parsing everything again (repeats the parser's own mistakes).
- **A better version in the archive is fine**, by ingest's own rule for which one to keep. Anything else that is absent or different fails, sorted into "probably new since the last ingest" and "unexplained". If ingest read the same snapshot, everything is unexplained.
- **A row we saved but don't understand passes**, with a count: Apple's row is safe. One without a guid can't be saved, so it fails.
- **Every file in the archive is read and hashed, and so is every original still on this Mac.** **Why**: it is the only way to know the bytes are the same. A clone shares its original's disk space, so this doesn't prove there are two physical copies. **Rejected**: comparing sizes (misses damage); checking only our own copies (misses a wrong or outdated one).
- **Three results**: verified; verified, with files missing from this Mac; not verified. **Why**: some attachments have no file here, and nothing can be done about that on this Mac. The first two count as success. An original we can't read, or that differs from our copy, is not verified.
- **Reasons for missing files are only what we can see** (no path, no file, empty file). Telling iCloud from expired is #28.
- **`--repair` puts back damaged or deleted files in the archive**, only from an original whose hash is the one we recorded. One it can't read is left alone, as it may be intact. **Why**: ingest doesn't look at files it has already stored, and verify has just read both. **Rejected**: ingest checking every file (makes each run slow); replacing our copy when the original differs without having grown (we can't tell which is right, so it is only reported).
- **Plain verify never changes what is in the archive.** If an ingest was interrupted, SQLite first undoes its unfinished changes. Since #53 it does save its own result.

### 2026-12-25: Ingest (#9)

- **All messages in one transaction, then attachment files in small batches**. **Why**: an interrupted run leaves the archive as it was, but doesn't have to copy finished files again. **Rejected**: saving messages in batches (a half-read source can't say what is gone).
- **Each row is saved raw, checked by us, then parsed by the crate**. **Why**: the crate quietly uses a default for most fields it can't read, so we compare types with our own column list and report what differs. **Rejected**: trusting the crate's result; parsing Apple's rows ourselves.
- **This Mac is known by its hardware ID**; messages from another Mac need a name (`--source-name`). **Why**: moving or renaming the archive, user or computer doesn't start a second source. A `--snapshot` without a name is taken to be from this Mac.
- **`--archive` is always required**. **Later**: once there is an app with settings, ask the first time and remember the answer. **Rejected**: a default folder (the user should choose where a full copy of their messages goes).
- **Ingest makes its own snapshot and deletes it on success**. After a failure it stays, and the next success removes it. One passed with `--snapshot` is never deleted.
- **Files are cloned when the archive is on the same APFS drive**, and copied otherwise. **Why**: a clone is instant and shares the original's disk space. An ordinary copy stops while 1 GB is still free, rather than filling the drive.
- **Files of another Mac need `--attachment-root`**, a copy of its Messages folder. **Why**: its rows point to `~/Library/Messages`, which here means this Mac's own files. Without it, only the messages are saved.
- **A failure while copying files doesn't undo the messages**, so the snapshot is deleted then too. The next run copies what is left, and tries missing files again.
- **The summary has counts and column names only**, so it is safe to share. It says what was copied from this Mac and never "safe to free up": the iPhone may have messages this Mac doesn't.

### 2026-12-25: Presence is tracked per source (#9)

- **Chose**: a `source` table, and `source_state` per source for messages, chats and attachments. Every run names its source and when that snapshot or backup was made. Rules for ingest: `docs/schema.md` > Sources.
- **Why**: a Mac may have only part of the history, so an iPhone backup will be a second source. With one state per message, reading the Mac would mark iPhone-only messages `gone`.
- **One raw copy per message**: unsent wins, then the latest edit, then the newest snapshot or backup. **Rejected**: a copy per source (nearly doubles the raw data for messages both devices have).
- Message guids nearly always match between a Mac and an iPhone, but chat and attachment guids don't, so the same chat or attachment from two devices is two rows. #37 links them.

### 2026-12-23: Snapshots (#7)

- **One read transaction, copied in steps**: every page comes from one moment, Messages can keep writing, and we can show progress. **Rejected**: the backup API's usual loop (starts over whenever Messages writes); one big step (no progress).
- **Stored in `~/Library/Application Support/Hermes/snapshots`**, readable only by the user and excluded from Time Machine. **Rejected**: the archive folder (may be external or synced to a cloud service); the system temp folder (macOS may clear it while we need it).
- **Kept only until the work using them finishes** (for #9 and #11 to follow): ingest and sync delete their snapshot on success. After a failure it stays for a retry, and the next success removes it. First-time setup keeps it through verify. One made by hand with `hermes snapshot` stays until the user deletes it. **Rejected**: always keeping the latest (a second full copy of the messages, when the raw tables already keep Apple's rows).
- **Metadata is a returned value**, not a file. **Rejected**: a JSON file beside it (can get separated); a table inside it (no longer Apple's data only).
- **Finished means checked**: made in a private, locked folder next to its destination, switched out of WAL mode so it is one file, passed through `quick_check`, then renamed without ever replacing a file. The lock tells a live run from a killed one, whose leftovers the next run in the default folder removes. A source that is itself damaged fails here.

### 2026-12-23: Hermes database schema (#8)

Reviewed table by table. Full design in `docs/schema.md`; DDL in `crates/hermes-core/migrations/0001_initial.sql`.

- **SQLite, unencrypted in v1**: one file, no server, built-in search, already included through the crate. **Rejected**: DuckDB (built for analytics); Postgres (needs a server); encryption for now (losing the key loses the messages; #33).
- **Apple's rows kept apart from our model**: `message`, `chat` and `attachment` hold what the app shows and queries. `*_raw` tables hold Apple's whole row as JSON plus its blobs, with sync tracking. **Why**: a newer parser can re-read old messages after `chat.db` is gone, and Apple's shape stays out of the app. **Rejected**: parsed fields only (a parser bug becomes permanent); one wide table; a typed column per Apple field (misses fields we don't know we need).
- **Links are saved raw as well**: every message-to-chat and message-to-attachment link, plus chat members and linked chats. **Why**: Apple links by ROWID, and a message can be in several chats. **Rejected**: links only between parsed rows (one row that doesn't parse loses its links for good).
- **Expected shape**: ingest checks Apple's columns before writing. Unknown columns are kept and reported, missing optional ones reported, missing required ones stop the run. A row that doesn't parse is kept and marked. Uses `serde_json`, from #9.
- **Keys**: guid is the identity, with archive-local integer ids beside it for search and small foreign keys. Replies and reactions have no foreign key to their target, which may be missing. **Rejected**: guid as the only key (FTS5 needs integers).
- **Reactions get their own table**, one row per add or remove. **Rejected**: tapbacks as message rows (every query has to filter them); current state only (we haven't checked how Apple orders events).
- **Nothing is removed because it left the source, except unsent content**, which is removed everywhere, including raw data and search. **Why**: matches Messages and respects the sender. **Rejected**: keeping text the sender took back.
- **People and conversations have our own stable ids**, merged by the crate's `HandleGroups` and `ChatToHandle::dedupe` over our rows, with `merged_into` from day one. **Rejected**: the crate's group ids (they change); merging from the snapshot (it forgets deleted chats); manual splitting in v1. Contacts matching and names came later, with #32.
- **Attachments**: stored once by SHA-256 as `blobs/<2 hex>/<hash>.<ext>`; every attachment has a row even when the file is missing. Unreferenced files are deleted after a successful sync. **Rejected**: no extension (Finder can't preview); readable folders (names clash, folders move on merges).
- **Search**: one FTS5 table with emoji enabled (searched by prefix). **Rejected for now**: a trigram index for matches inside words (more space; can be added later).

### 2026-12-16: GPL-3.0-or-later, public repo (closes #5)

- **Chose**: license Hermes under GPL-3.0-or-later and make the repo public.
- **Why**: `imessage-database` is GPL-3.0, so a program that links it has to be GPL-3.0-compatible when distributed. Publishing the source under GPL is the simplest way to comply. It also lets us use free review tooling (CodeRabbit) on a public repo.
- **Rejected**: writing our own `chat.db` parser to avoid the GPL (large effort, and we'd lose upstream's tracking of Apple's format changes); staying private (doesn't remove the constraint, only delays it).
- **Consequence**: a closed-source or App Store release would need the parser replaced first. Keep real message data and personal details out of the repo (see `AGENTS.md`); history is public.

### 2026-12-16: Reuse `imessage-database` before writing our own

- **Chose**: for anything about Apple's data (finding and opening `chat.db`, telling "missing" from "not a database" from "Full Disk Access denied", schema probing, counts, attachment paths, platform detection, dates, file sizes), call the crate. Our code only translates its results into types the app can switch on.
- **Why**: the crate already handles macOS and iOS-backup edge cases and tracks Apple's format changes. A first draft of `source::check_access` used `File::open`; it would have reported a directory as readable, and it couldn't tell a non-database or a non-Messages database from a good one.
- **Gaps we know of** (the crate doesn't cover these, so we write them): consistent snapshot of a live database (needs rusqlite's `backup` feature, which the crate doesn't enable), our own schema, ingest of attachment files, verify, incremental sync.

### 2026-12-16: Logic in a library, CLI as a thin wrapper

- **Chose**: `hermes-core` (library) holds everything; `hermes-cli` and the app both call it.
- **Why**: every step can be run and tested from the terminal by people and agents before any UI exists; the app gets typed results instead of parsing CLI output; the CLI doubles as the background sync job.
- **Rejected**: the app shelling out to CLIs (process management, output parsing, worse errors).

### 2026-12-16: Hermes keeps its own database, not a view over `chat.db`

- **Chose**: copy everything into our own SQLite database and attachment store.
- **Why**: the point of Hermes is that the user can delete messages from their iPhone and iCloud afterwards, so `chat.db` will stop having them. We also need our own search index, health checks and verification.
- **Rejected**: reading `chat.db` live; keeping `imessage-exporter`'s txt/html output as the archive (no search, no incremental updates; the exporter refuses to write into a folder that already has exports).

### 2026-12-16: Identity is Apple's guid

- **Chose**: key messages, chats and attachments on Apple `guid`s. Chat and attachment guids turned out to differ between devices, so across sources this only matches messages (#37).
- **Why**: `imessage-database`'s deduplicated conversation IDs "can change when the data or supplied relationships change" (upstream docs), and ROWIDs aren't stable across devices.

### 2026-12-16: Pin `imessage-database` to an exact version

- **Chose**: `=5.0.1`.
- **Why**: its API changed heavily in 5.0 (iterators replaced callbacks; see upstream `docs/migration/speckled-clarkia`) and it targets the latest macOS. Upgrades should be deliberate, with a re-check against a real `chat.db`.

### Open

- **Schema facts to check on a real `chat.db`** (#8): listed at the end of `docs/schema.md`.
- **How complete a Mac and an iPhone backup are** with Messages in iCloud on (#28, #38).
- Display decisions: #12–#17.
