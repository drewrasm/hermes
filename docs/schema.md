# Hermes database schema

Design for [#8](https://github.com/drewrasm/hermes/issues/8). The DDL is in
[`crates/hermes-core/migrations/0001_initial.sql`](../crates/hermes-core/migrations/0001_initial.sql)
and is loaded by tests in `crates/hermes-core/src/schema.rs` using made-up rows only.
Decisions are also recorded, with dates, in [`GLOSSARY.md`](../GLOSSARY.md).

This is a design plus DDL. Ingest (#9), verify (#10) and sync (#11) are separate work and
may find reasons to change this; if they do, add migration `0002`, don't edit `0001` once
a release ships.

## What the schema has to do

- Hold a full copy of the user's messages after `chat.db` stops having them.
- Be written by `hermes ingest` / `sync` (parsed by `imessage-database` `=5.0.1`) and read by
  a read API: conversations, a message timeline, files/photos, links, search.
- Be safe to re-run: ingesting the same source twice changes nothing.
- Survive a crate upgrade: we should be able to re-parse old messages with a newer parser.

## What the crate gives us, and what it doesn't

Checked against `imessage-database` 5.0.1. These shape the design.

| Need | Crate | Consequence |
|---|---|---|
| Message guid, text, dates, tapback/reply fields, edit status | `Message` fields and methods | Map all of it. |
| Raw `attributedBody` / `message_summary_info` / `payload_data` | Not on `Message`. `tables::table::open_blob` reads one blob by rowid; `Message::raw_payload_data` reads `payload_data`. | Ingest reads the blobs with `open_blob`; no parsing of ours. |
| Re-parse a body from bytes | `Message::parse_body` and `tables::messages::body` are crate-private. Only `Message::rows` over a `chat.db`-shaped database parses. | Re-parse means building a temporary `chat.db`-shaped database from our stored rows and running the crate over it. So we store every column the crate reads (all in `message`, plus the blobs in `message_raw`). |
| Handle merging | `HandleGroups::from_db(..).finalize()` | Reuse. Its group ids are labels, not stable: we map them to our own `participant_id`. |
| Chat dedupe | `ChatToHandle::participants_by_chat`, `get_chat_lookup_map`, `dedupe` | Reuse. Same: ids are not stable, we keep our own `conversation_id`. |
| Chat guid | `Chat` has no `guid` field | Ingest needs one extra `SELECT ROWID, guid FROM chat`. |
| Handle service | `Handle` has no `service` field | Ingest needs one extra `SELECT ROWID, service FROM handle`. Apple's uniqueness is (id, service). |
| Attachment guid | `Attachment.guid` is `Option` (older schemas lack it) | Synthetic fallback, see Attachments. |
| Attachment transfer/iCloud state | Not exposed | Recorded as opaque integers, see Attachments. |
| Attachment media class, path resolution, file size | `Attachment::mime_type()`, `resolved_attachment_path`, `file_size` | Reuse. |
| Edit history, unsent parts | `Message::edited_parts` (`EditedMessage`, `EditedEvent`) | Reuse. Stored in `message_part` / `message_revision`. |
| Tapback kind, add vs remove, target guid and part | `Message::variant()`, `clean_associated_guid()` | Reuse. |

The extra `SELECT`s only copy a column the crate drops; they don't interpret Apple's data.
If we'd rather not have them, the alternative is an upstream PR (open question 8).

## Decision 1: how much raw data to keep

**Recommendation: parsed columns for everything we query, plus the three raw blobs
(`attributedBody`, `message_summary_info`, `payload_data`) in a separate `message_raw`
table, plus Apple's chat `properties` plist and the attachment `sticker_user_info` /
`attribution_info` blobs.** Each parsed row records `parse_version`, and `ingest_run`
records the crate version, so we can find rows parsed by an older parser.

Why: the parsed forms (text, components, edit history, link previews) are the crate's
interpretation of those blobs, and Apple changes the blobs every macOS release. The
blobs are the only thing that can't be re-fetched once the user clears their iPhone. Every
scalar column is already stored in parsed form, so nothing else needs preserving to
rebuild a `Message` later (see the re-parse row above).

Cost: `payload_data` can be large (link-preview images, handwriting). It lives in its own
table so timelines and search never read it, and it can be compacted or dropped without
touching `message`. Size is open question 3.

Rejected:

- **Parsed only.** Smallest, but a bug or a new Apple format means old messages are wrong
  forever, and the thing we'd need to fix them has been deleted. This breaks the point of
  Hermes.
- **Mirror every `chat.db` table verbatim and build our schema as a view over it.** Ties our
  schema to Apple's columns and ROWIDs (against the guid rule), carries tables we don't need
  (spotlight, sync state), and makes the archive unreadable without Apple's quirks. We'd
  still need parsed columns for FTS and queries.
- **Raw rows as JSON for every scalar column too.** Insurance against a future Apple column
  the crate starts reading. Roughly 0.5 KB a message (about 500 MB per million) for a risk we
  can't size. Not now; revisit if an upgrade needs a column we didn't store (open question 4).
- **Compress blobs.** Deferred; `message_raw` can be rewritten later without schema changes
  elsewhere.

## Keys and identity

- **Messages, chats, attachments**: Apple `guid`, `UNIQUE NOT NULL`. Handles have no guid;
  their identity is `(address, service)`.
- Each table also has an integer `*_id` primary key. These are archive-local surrogates: they
  give FTS5 an integer rowid and keep foreign keys small. They are never Apple's ROWIDs, never
  exported, and can be rebuilt from guids. The AGENTS rule is about Apple's ids; this
  doesn't weaken it.
- **No guid foreign keys between messages.** A tapback or reply names its target by guid in
  `target_guid` / `thread_originator_guid`, indexed but not enforced. The target may be older
  than anything the source still has, or arrive in a later sync.
- **Participants and conversations** are ours (`participant_id`, `conversation_id`), because
  the crate's group and dedupe ids change when the data does.
- Times are Unix milliseconds, UTC, converted by the crate's date helpers. Apple's `0` is
  stored as `NULL`.

### How each kind of change lands (feeds #11)

| In the source | In the archive |
|---|---|
| New message | Insert. |
| **Edit** (same guid, `date_edited` set, new text, `message_summary_info` changed) | Update `message`, `message_raw`, `message_part`; add `message_revision` rows from Apple's edit history (seq 0 is the original). |
| **Unsend** (parts retracted, text cleared) | Set `is_unsent` and the part's `edit_status = 'unsent'`. Before overwriting text we already hold, copy it to `message_revision` with `origin = 'archive_prior'`. Whether to keep it visible is open question 1. |
| **Tapback** | A normal message row, `kind = 'tapback'`, with `target_guid`, `target_part`, `tapback_kind`, `tapback_is_removal`. A removal is its own row (Apple sends one), not a delete of the original. Resolving "current reactions" is a read-API job (open question 6). |
| **Reply** | Normal message with `thread_originator_guid` + `_part`. The reply count is a query, not a column. |
| **Read receipt, delivered** on an old message | Same guid, `read_at_ms` / `delivered_at_ms` change. Update. |
| **User deletes a message** | It moves to Apple's recently-deleted collection (30 days): `source_state = 'recoverable'`. Later it disappears from the source: `source_state = 'gone'`. The row is **never deleted** from the archive. |
| **User deletes a conversation** | Its chats and messages go the same way (`gone`). |
| Orphaned message (no chat) | Kept with `chat_id NULL`. |

Consequences for #11, which owns the algorithm:

- A `ROWID > last` watermark can't work: old messages change (read receipts, edits, unsends),
  and ROWIDs differ between devices and restores. The schema gives sync `change_token`
  (cheap fingerprint of mutable columns, defined by #11), `last_seen_run_id`, and
  `source_state`.
- Marking rows `gone` needs a full list of source guids each run (`SELECT guid FROM message`
  is cheap). Only mark `gone` after a run that read the whole source successfully.
- Every write for one run, including the `conversation` / `participant` rebuild, goes in one
  transaction, and `ingest_run.status` records whether the run finished.

## Handles, people and conversations

```
handle (address, service) ──▶ participant   (a person: HandleGroups)
chat (guid)               ──▶ conversation  (a thread: ChatToHandle::dedupe)
```

- `handle` mirrors Apple's handle rows. `participant` is one person, from `HandleGroups`
  (same address, same `person_centric_id`).
- `chat` mirrors Apple's chat rows, unmerged, so nothing is lost if dedupe changes later.
  `conversation` is what the user sees. It is **derived**: rebuilt at the end of each ingest
  from `ChatToHandle::dedupe`, in the same transaction.
- **Stable ids across rebuilds.** The crate's labels aren't stable, so after computing groups
  we match each to existing rows by overlap: a group whose members already belong to one
  `participant` / `conversation` keeps that id; a new group gets a new id; a group that joins
  several keeps the lowest id and the others get `merged_into` (rows are kept so references
  survive). Matching code is part of #9.
- `conversation.message_count` and `last_message_at_ms` are denormalized so the conversation
  list is one index scan. They are recomputed in the rebuild.
- "Me" is not a handle. `is_from_me = 1` messages have no sender handle; `handle_id` is the
  recipient in a 1:1 chat.
- Contact names (from the Contacts database) are not in v1. `participant.display_name` is
  there for them. Where names come from is open question 7.

## Attachments

**Files** are content-addressed: SHA-256 of the bytes, stored once, at
`<archive>/blobs/<first 2 hex>/<64 hex>`, no extension.

- The extension, name and type are metadata in `attachment`. Keeping the filename out of the
  path avoids an untrusted `transfer_name` becoming a path, and identical files (a photo sent
  twice) share one copy.
- Copy through a temp file in `<archive>/blobs/tmp/`, hashing while streaming, then `fsync`
  and rename to the final path. Insert `file_blob` and the `attachment` row after the file
  exists. An orphan file is harmless and can be garbage-collected; a row without a file is not.
- Originals are copied untouched. No transcoding, no thumbnails here.
- SHA-256 rather than the SHA-1 the crate uses internally: collision resistance matters for
  content addressing.

**One `attachment` row per Apple attachment**, linked to messages through
`message_attachment` (Apple models it many-to-many; `position` is not Apple's join order,
which the crate says is unreliable. Ingest matches on the file-transfer guid).

**`copy_status`** (the answer to #28):

| Status | Meaning | `blob_sha256` |
|---|---|---|
| `stored` | We have the bytes. | set |
| `missing` | The row exists but there is no file we can read: no path recorded, or the file isn't there (offloaded to iCloud, expired, never downloaded). `missing_detail` says which we saw. | NULL |
| `unreadable` | The file is there but reading failed (permissions, I/O). | NULL |

- A CHECK keeps `copy_status = 'stored'` and `blob_sha256 IS NOT NULL` in step.
- We can't reliably tell "iCloud-only" from "gone" from the path alone. Apple's own state
  columns (`transfer_state`, `ck_sync_state`) probably can, so ingest records them as-is in
  `source_transfer_state` / `source_ck_sync_state`. **We haven't verified what their values
  mean**; that needs a real database, and is open question 5.
- **Missing attachments heal.** Each sync rechecks every non-`stored` attachment. When the
  user downloads from iCloud and the file appears, the row becomes `stored`. `last_checked_run_id`
  shows how fresh the answer is.
- **Safe to free up**: verify (#10) must treat any attachment row that isn't `stored` as a
  blocker. `v_attachment_problem` lists them and `idx_attachment_not_stored` makes the count
  cheap.
- A size mismatch between `declared_bytes` and `stored_bytes` is recorded, not fatal.
- Missing guid (very old databases): `guid_is_synthetic = 1` and
  `guid = 'hermes:' || message_guid || ':' || position`. Probably never hit on macOS 10.12+;
  kept so ingest never has to skip a row.
- `media_kind` (image, video, audio, ...) comes from the crate's MIME classification and is
  indexed so "photos in this conversation" doesn't scan.
- **Links** are extracted at ingest into `message_link` (URL previews from `payload_data`,
  plus links in the text), with the host split out for "links from example.com".

## Search

One FTS5 table, `message_fts`, `rowid = message.message_id`, columns `body`, `subject`,
`extras` (attachment names, link titles and domains).

- Tokenizer `unicode61 remove_diacritics 2`; prefix indexes for 2 and 3 characters so
  type-ahead is fast. "cafe" finds "café".
- Written by ingest in the same transaction as the message, **not by triggers**, because
  `extras` combines several tables.
- It stores its own copy of the text so `snippet()` and `highlight()` work. External-content
  tables would avoid the copy, but they can only point at one table's columns and need
  careful delete/update bookkeeping; the text is small next to attachments.
- Tapbacks and announcements aren't indexed. Only current text is indexed in v1, not old
  revisions.
- Known limits: unicode61 treats emoji as separators (searching for an emoji finds
  nothing), and it can't find substrings inside a word. A `trigram` table fixes both at
  about 3x the index size. Open question 2.
- A message edit is `DELETE` + `INSERT` for that rowid. A `gone` message stays searchable:
  it's still in the archive, which is the point.

## Indexes

Chosen from the queries the read API will run. The timeline, conversation list, tapback and
reply lookups, photos, not-stored and links-by-site queries are asserted in a test with
`EXPLAIN QUERY PLAN`.

| Query | Index |
|---|---|
| Conversation timeline, newest page | `message(chat_id, sent_at_ms, message_id)`; no temp sort. |
| Conversation list | `conversation(last_message_at_ms DESC)` |
| Tapbacks / replies for a message | partial indexes on `target_guid`, `thread_originator_guid` |
| Photos / files in a conversation | timeline index, then `message_attachment`, `attachment(media_kind)` |
| Messages from a person | `message(handle_id, sent_at_ms)` |
| Things we couldn't copy | partial `attachment(copy_status) WHERE != 'stored'` |
| Links by site | `message_link(host)` |
| Rows needing re-parse | `message(parse_version)` |
| Rows not `present` | partial `message(source_state)` |

Tables are `STRICT`. Foreign keys are on (per connection: `schema::configure`). `PRAGMA
journal_mode=WAL` is the writer's job when it opens a file database.

## Versioning and migrations

- `PRAGMA user_version` is the schema version; `application_id` is `0x48524D53` ("HRMS") so we
  never migrate a foreign SQLite file. `schema_history` records when each version was applied
  and by which Hermes version.
- Migrations are ordered SQL files embedded with `include_str!`, forward-only. Each runs with
  its version bump in one transaction, so a failure leaves the last good version.
- A database newer than the app is refused, not "best effort" opened.
- Migrations that rewrite large tables (a new column that needs a backfill) should copy the
  database file first; that is a runner feature to add when the first one needs it.
- **Two kinds of version**: schema version (the table layout, above) and `parse_version` (how
  we interpreted Apple's data). A crate upgrade bumps `parse_version`, not the schema; a
  re-parse job selects rows with an older value and rewrites the parsed columns from
  `message_raw`.

## Table map

```
ingest_run
participant ◀── handle ◀── chat_participant ──▶ chat ──▶ conversation
                    ▲                              ▲
                    └──────────── message ─────────┘
                                    │  ├─ message_raw        (blobs)
                                    │  ├─ message_part ─ message_revision
                                    │  ├─ message_link
                                    │  └─ message_attachment ──▶ attachment ──▶ file_blob
                                    │                                │
                                    └─ message_fts (rowid)           └─ attachment_raw
```

## Open questions (need a human)

1. **Unsent messages: keep or honour?** The archive's job is to not lose things, but "unsend"
   means the sender wanted it gone. The schema keeps the last text we saw
   (`message_revision.origin = 'archive_prior'`) and marks the message unsent; the UI can hide
   it. Options: show it, hide it behind a click, or purge it on the next sync. Needs a product
   and privacy call. This should be a `decision` issue.
2. **Search tokenizer.** Ship `unicode61` only (small, no emoji, no substring), or also a
   `trigram` index (about 3x size, substring and emoji work)? Can be added later with a
   migration and a rebuild, so it needn't block.
3. **How big can `message_raw` get, and do we compress or cap `payload_data`?** Needs numbers
   from a real database (counts and sizes of `payload_data`). Plan: measure with `hermes doctor`.
4. **Store every scalar column as raw JSON too?** See Decision 1. Not recommended now.
5. **iCloud-only vs gone.** What do `transfer_state` and `ck_sync_state` actually mean, and can
   they separate "in iCloud" from "deleted"? Needs a look at a real `chat.db`. Blocks the
   wording in #28, not the schema.
6. **Current reactions.** "Latest event per (target, part, sender)" is the obvious rule but we
   haven't checked how Apple orders an add, a switch and a remove, or whether iOS 18 allows
   several emoji from one sender. Check with real data before the read API builds a view.
7. **Contact names.** Read the Contacts database (needs Full Disk Access, which we already
   ask for) or let the user label people? Affects `participant`. Probably its own issue.
8. **Extra `SELECT`s or an upstream PR** for chat guid and handle service. Recommend the
   `SELECT`s now; the glossary says upgrades are their own PR.
9. **Multiple sources into one archive.** A later iPhone-backup source could contain the same
   guids. The schema merges by guid, which is right, but `ingest_run.source_label` is the only
   provenance. Is that enough?
10. **Manual conversation split or merge.** v1 trusts the crate's dedupe. If a user needs to
    override it, `conversation` needs an override table.
