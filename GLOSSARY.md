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
- **Source state**: whether a row is still in the source: `present`, `recoverable` (in Apple's 30-day recently-deleted collection) or `gone`. Rows are never deleted from the archive because they left the source.
- **Raw blobs**: the undecoded `attributedBody`, `message_summary_info` and `payload_data` values we keep so a newer parser can re-read old messages.
- **Parse version**: our own counter, per message, for which interpretation of Apple's data produced the parsed columns. Separate from the schema version.
- **Copy status**: whether an attachment's bytes are in the archive: `stored`, `missing` or `unreadable`.
- **Source**: where messages are read from. Today that's `chat.db`; later possibly an iPhone backup.
- **Snapshot**: a consistent point-in-time copy of `chat.db`, made with SQLite's backup API, never a plain file copy (#7).
- **Ingest**: parsing a snapshot and writing it into the Hermes database, copying attachments as we go (#9).
- **Sync**: snapshot plus ingest of only what changed since last time. Runs in the background (#11).
- **Verify**: proving every message and attachment in the source is in the archive (#10).
- **Safe to free up**: what Hermes tells the user only after verify passes with nothing missing. Never shown while iCloud-only items are missing (#28).
- **Doctor**: diagnostics about the source and archive, such as access and counts (`hermes doctor`).

### Apple's data

- **`chat.db`**: the SQLite database Messages keeps at `~/Library/Messages/chat.db`. Apple's, live, constantly written to (WAL mode). Hermes only reads it.
- **Attachments folder**: `~/Library/Messages/Attachments`, where the files `chat.db` points to live. Some referenced files are missing (expired, offloaded to iCloud, or never downloaded).
- **Full Disk Access (FDA)**: the macOS permission needed to read `chat.db` and the Contacts database. Without it, opening the file fails with "permission denied". Granted per app in System Settings > Privacy & Security > Full Disk Access.
- **iCloud-only**: messages or attachments that exist in iCloud but not on this Mac. Hermes cannot read them; the user has to download them first (Messages > conversation Info > download attachments) (#28).
- **guid**: Apple's globally unique ID for a message, chat or attachment. Stable across syncs and devices. Hermes keys its own data on these.
- **ROWID**: SQLite's row number in `chat.db`. Not stable across devices; don't use it as an identity.
- **Handle**: one address (phone number or email) on one service. One person can have many handles.
- **Chat**: one row in Apple's `chat` table. A single conversation can be split across several chats (different services, duplicates).
- **Conversation**: what the user sees as one thread: chats merged after deduplication. In the Hermes database it is a derived table with our own stable id.
- **Participant group**: handles that belong to the same person (same address, same `person_centric_id`, or same Contacts card). Stored as `participant`.
- **Representative chat**: the one chat picked to name a merged conversation.
- **Orphaned message**: a message not linked to any chat. Kept, not dropped.
- **Recoverable message**: a "recently deleted" message still in Apple's 30-day recovery collection.
- **Tapback**: a reaction (heart, thumbs up, emoji, sticker) on a message or one part of it.
- **Multi-part message / component**: one message bubble group made of several parts (text, attachments, stickers). Replies and tapbacks can target a specific part.
- **Expressive / effect**: bubble or screen effects (slam, confetti).
- **Service**: how a message was sent: iMessage, SMS, MMS, RCS or Satellite.

### Libraries

- **`imessage-database`**: Rust crate (by ReagentX, part of `imessage-exporter`) that reads `chat.db` read-only and decodes Apple's formats into Rust types. Pinned to `=5.0.1`.
- **`imessage-exporter`**: the CLI from the same project that writes txt/html exports. A binary only; we don't depend on it.
- **Capabilities**: `imessage-database`'s probe of which columns and tables this `chat.db` has (`Capabilities::determine`). Every message query needs it.
- **QueryContext**: `imessage-database`'s filter for message queries (dates, chats).
- **typedstream / `attributedBody`**: Apple's binary format for message bodies (text, formatting, parts). Decoded by the crate.
- **Message type tiers**: from the canvas. Tier 1 = types rendered fully in v1; Tier 2 = shown as cards; Tier 3 = fallback for anything unknown.

## How it works today

- Cargo workspace with two crates:
  - `crates/hermes-core`: all logic. Today it has `source`: it opens `chat.db` through `imessage-database` (`get_connection` + `Capabilities::determine`), returns the open connection or an `AccessError` (`Missing`, `Denied`, `Unusable`) translated from the library's errors, and counts what's inside with the library's `run_diagnostic` functions.
  - `crates/hermes-cli`: the `hermes` command, a thin wrapper over core. Today: `hermes doctor` (access check plus counts of messages, handles and attachments, including missing attachment files; errors go to stderr; `--attachment-root` for attachments that aren't in `~/Library/Messages`).
- `hermes-core::schema`: the Hermes database DDL (`migrations/0001_initial.sql`) and a migration runner keyed on `PRAGMA user_version`. Tested against in-memory SQLite with fake rows. Nothing writes to it yet.
- No snapshot, ingest, archive or app yet. Those are #7–#11.

Planned flow:

```
chat.db ──snapshot──▶ snapshot.db ──ingest (imessage-database)──▶ Hermes database + attachments ──read API──▶ app / CLI
```

## Decisions

Newest first. Each one says what we chose, why, and what we rejected.

### 2026-12-17: Hermes database schema (#8)

Full design in `docs/schema.md`; DDL in `crates/hermes-core/migrations/0001_initial.sql`.

- **Raw data**: **chose** parsed columns for everything we query, plus raw `attributedBody`, `message_summary_info` and `payload_data` in a separate `message_raw` table (and the chat `properties` plist, attachment `sticker_user_info` / `attribution_info`). **Why**: the parsed forms are the crate's reading of blobs Apple changes every release, and the blobs can't be re-fetched once the user clears their phone. The crate can only parse from a `chat.db`-shaped database (`parse_body` is private), so re-parsing means rebuilding one from our rows; all scalar columns are therefore stored too. **Rejected**: parsed only (a parser bug becomes permanent); mirroring every `chat.db` table (ties us to Apple's columns and ROWIDs, still needs parsed columns); JSON of every scalar column as well (about 0.5 KB a message for an unsized risk); compressing blobs (deferred).
- **Keys**: guid is identity for messages, chats and attachments; handles by (address, service). Integer surrogate ids exist only for FTS5 rowids and small foreign keys. **No foreign keys from a message to another message by guid** (tapbacks, replies): the target may be older than the source or arrive later. **Rejected**: guid as primary key (FTS5 needs an integer rowid); enforcing target foreign keys (would drop tapbacks of old messages).
- **Nothing is deleted when it leaves the source.** Rows carry `source_state` and `last_seen_run_id`. Edits update in place and keep Apple's history; unsends keep the last text we saw as a revision (whether to show it is an open question). **Why**: the point of Hermes is that the source loses things. **Rejected**: mirroring the source's deletes; a ROWID watermark for sync (old rows mutate and ROWIDs differ per device).
- **People and conversations**: reuse `HandleGroups` and `ChatToHandle::dedupe`, but store our own `participant_id` and `conversation_id`, kept stable by matching each new group to existing rows by overlap. `chat` rows are stored unmerged. **Rejected**: storing the crate's group ids (they change with the data, per upstream).
- **Attachments**: content-addressed files by SHA-256 at `blobs/<2 hex>/<64 hex>`, no extension, copied via temp file and rename. A row exists for every Apple attachment with a `copy_status` (`stored`, `missing`, `unreadable`); missing rows are rechecked each sync and heal when the file appears. Verify treats any non-`stored` row as a blocker (#28). **Rejected**: original filenames in paths (untrusted names, duplicates); SHA-1 (collision resistance); skipping rows whose file is missing (hides what #28 needs).
- **Search**: one FTS5 table (`unicode61 remove_diacritics 2`, prefix 2 and 3) that stores its own text so `snippet()` works, written by ingest, not triggers. **Rejected for now**: external-content (needs one source table; we index several), trigram (about 3x size; open question).
- **Versioning**: `PRAGMA user_version` plus `application_id`, forward-only embedded SQL migrations, each in a transaction; refuse newer databases. Schema version and `parse_version` are separate. **Rejected**: an external migration tool (one more dependency for a handful of migrations).
- **Gaps in the crate** (so ingest runs two small `SELECT`s of its own): `Chat` has no `guid`, `Handle` has no `service`, attachment transfer/iCloud state isn't exposed.
- Open questions are listed in `docs/schema.md`; question 1 (keep or honour unsent messages) needs a human decision.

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

- **Chose**: key messages, chats and attachments on Apple `guid`s.
- **Why**: `imessage-database`'s deduplicated conversation IDs "can change when the data or supplied relationships change" (upstream docs), and ROWIDs aren't stable across devices.

### 2026-12-16: Pin `imessage-database` to an exact version

- **Chose**: `=5.0.1`.
- **Why**: its API changed heavily in 5.0 (iterators replaced callbacks; see upstream `docs/migration/speckled-clarkia`) and it targets the latest macOS. Upgrades should be deliberate, with a re-check against a real `chat.db`.

### Open

- **Schema open questions** (#8): see the end of `docs/schema.md`. Unsent-message policy, search tokenizer, `payload_data` size, iCloud-only detection and contact names need decisions or real data.
- **Incremental sync approach** (#11).
- **App shell**: the earlier prototype used Tauri; not formally decided yet.
- Display decisions: #12–#17.
