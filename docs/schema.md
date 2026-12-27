# Hermes database schema

Design for [#8](https://github.com/drewrasm/hermes/issues/8), agreed table by table. The DDL is
in [`migrations/`](../crates/hermes-core/migrations), loaded in tests by
`crates/hermes-core/src/schema.rs` with made-up rows only. [`GLOSSARY.md`](../GLOSSARY.md) has the
short version of each decision.

Ingest (#9) and verify (#10) are built. Sync (#11) isn't yet. Rules marked **ingest** below are kept by code; the schema alone doesn't enforce
them.

## Two layers

- **Raw tables** (`message_raw`, `chat_raw`, `attachment_raw`): Apple's rows as we found them, one
  per guid. `message_source`, `chat_source` and `attachment_source` say which sources have each one.
  `message_chat_raw` and `message_attachment_raw` hold the links
  between them. Only ingest, sync, verify and re-parse read them.
- **Our model** (everything else): what the app shows and queries, shaped for us.

So we do keep a copy of Apple's rows, but the app never depends on their shape.

```
participant ◀─ handle ◀─ chat_participant ─▶ chat ─▶ conversation      chat ─ chat_raw
                                              ▲ └─ chat_link
message ─▶ chat, handle                       │                        message ─ message_raw
  ├─ message_part ─ message_revision, _span   │                        reaction ─ message_raw
  ├─ message_link, message_event              │                        attachment ─ attachment_raw
  ├─ message_attachment ─▶ attachment ─▶ file_blob
  └─ message_fts                    ▲
reaction ─▶ chat, handle, (sticker) ┘        ingest_run ─▶ source

handle ◀─ handle_contact ─▶ contact

verify_check ─▶ source

message_raw ◀─ message_source ─▶ source      (same for chat_source, attachment_source)

message_raw ◀─ message_chat_raw ─▶ chat_raw
message_raw ◀─ message_attachment_raw ─▶ attachment_raw
```

## Raw tables

The three row tables each have `row_json` (every non-blob column of Apple's row), Apple's blobs as
real columns, `parse_version`, `parse_error`, and `captured_run_id`: the run whose copy this is.

**Why keep raw data**: the parsed fields are the crate's reading of formats Apple keeps changing.
Once the user clears their iPhone we can't fetch the originals again, so a parsing bug would be
permanent.

**Why JSON for the other columns**: a later crate version may need a field we don't use today, and
new Apple columns need no migration.

**One raw row per Apple row, tapbacks included**, so sync and verify compare one list of guids.

### Links between raw rows

Apple links rows by ROWID, which means nothing once the source is gone, so ingest resolves every
link when it captures a row. Links between raw rows never depend on either side parsing:

| Link | Saved in |
|---|---|
| Message to chats (there can be several) | `message_chat_raw`, by guid |
| Message to attachments, with Apple's order | `message_attachment_raw`, by guid |
| Message to its handles | `message_raw`, as our handle ids |
| Chat to members and to linked chats | `chat_raw.links_json`, by address and service, and by guid |

**Ingest**: recoverable messages have no normal chat link; save the chat they were deleted from.
Membership and linked chats only grow, so a later sync adds to `links_json` and never drops entries.

`message.chat_id` is the one chat the app shows the message in. If Apple links several, use the
lowest `chat_id` that parsed, so it doesn't change between runs. The crate's chat join returns such
a message once per chat; write it once. Showing it in every linked thread is up to the read API.

### Expected shape (ingest)

Unexpected fields must not break us, and missing fields must not go unnoticed. Before writing
anything, compare the source's columns with a list kept in code:

| Found | Then |
|---|---|
| Unknown column | Keep it in the JSON, report it, continue |
| Optional column missing | Report it, continue |
| Required column missing (`guid`, `date`, ...) | Stop with a clear error, write nothing |

The columns seen are saved in `ingest_run.source_columns`, which tells an empty field from one that
didn't exist. `Capabilities` already probes what the crate needs; use it for that part.

Each row is then saved whole and every value checked against the type the list gives its column. If one
is wrong, the raw row is still saved with `parse_error` set, and the run continues. We check because
the crate quietly uses a default for most fields it can't read. A blob in a column we don't expect is
kept in the JSON as `{"$blob": "<hex>"}`. The list and the check are in `ingest/shape.rs`.

### Re-parsing

The crate can only parse from a `chat.db`-shaped database (`parse_body` is private). So a re-parse
builds a temporary one from the raw tables and runs the crate over it, for rows whose
`parse_version` is old. `parse_version` is our own counter, bumped when the crate or our mapping
changes; it is separate from the schema version.

## Sources

A `source` is a device we read messages from: a Mac's `chat.db`, or an iPhone through its backups.
Two backups of one iPhone are one source at two times. Each `ingest_run` reads one source, and
`source_as_of_ms` is when its snapshot or backup was made.

`message_source`, `chat_source` and `attachment_source` hold `source_state`, `first_seen_run_id` and
`last_seen_run_id` **per source**. No row means that source never had it.

Message guids nearly always match between a Mac and an iPhone, so one message has a `message_source`
row for each. Chat and attachment guids don't match, so the same chat or attachment from two devices is
two rows, each present in one source. The next section says how they are linked.

**Why**: a Mac may hold only part of the history, so messages can exist on the iPhone alone. With one
state per message, a full read of the Mac would mark those `gone`.

**Rules (ingest)**:

1. A run only changes presence for its own source, and marks rows `gone` only after reading all of it.
2. An older snapshot or backup never overrides what a newer one from the same source said. It can
   still add messages we don't have. Those are saved as `gone`, since the newer one didn't have them.
3. We keep one raw copy per guid, not one per source. One that parses beats one that doesn't, then
   unsent wins (all of it, then the most bubbles), then the latest edit, then the newest `source_as_of_ms`. The parsed rows come from that
   copy. Seeing the same copy again makes it as new as the last look.
4. An attachment that is `stored` never goes back to `missing` or `unreadable`. One without a file counts
   as stored if another device's row for the same item has it.

**Rejected**: a raw copy per source (nearly doubles the raw data for messages both devices have, for
little benefit).

An iPhone's `kind` is `iphone_backup` and its `source_key` is the device ID in the backup, so backups
of one iPhone are one source wherever they are kept.

## Matching across devices

Both are worked out again from the archive at the end of every ingest, so they need no upkeep.

**Chats**: two chats from different devices that share a message go in one conversation, whatever their
names and members. This adds to the crate's rules, which already join most of them. A message that one
device has in several chats is ignored here, because it doesn't say which of them is the same. So is one
whose chats are all on one device: if that device keeps them apart, so do we.

**Attachments**: `attachment.same_as` points at the oldest row for the same item, never through a chain.
An item is every row with the same `coalesce(same_as, attachment_id)`. Show one per item, and count it as
saved if any of its rows is `stored`. For one message on two devices, attachments of the same kind match if:

1. it is the only one on each device; or
2. they have a name, or a size, that only one attachment has on each device; or
3. they have the same name as others, equally many on both devices, and are in the same bubble.

With three devices, two rows can also match through a third. If anything speaks against that, none of
them match. If the name points at one and the size at another, or an attachment of the message didn't parse, nothing
is matched. **Why so strict**: a wrong match could report a missing photo as saved. An absent one only shows
a duplicate, or a missing file that we have. **Rejected**: Apple's join order (wrong for most messages with
several attachments); the bubble alone (wrong for about 1 in 20); two rows of one device (sending a photo
twice is two items).

## Identity

- Apple's `guid` for messages, reactions, chats and attachments; `(address, service)` for handles.
  Chat and attachment guids identify a row only within one source (see Sources).
- Integer `*_id` keys are local to the archive. FTS5 needs an integer rowid, and they keep foreign
  keys small. They are never Apple's ROWIDs and never exported.
- Replies and reactions name their target by guid **without a foreign key**: the target may be gone
  from the source, or arrive later.
- Times are Unix milliseconds, converted by the crate's date helpers. Ties sort by `message_id`.

## People and conversations

- `handle`: one address on one service. `participant`: one person, from the crate's `HandleGroups`.
- `chat`: Apple's chats, never merged. `conversation`: one thread in the app, from
  `ChatToHandle::dedupe`. Its message count and last-message time are refreshed each sync.
- To page through a conversation with several chats, run one ordered query per chat and join them
  with `UNION ALL ... ORDER BY ... LIMIT`. SQLite then merges them from the index. `chat_id IN (...)`
  sorts every message for each page.
- `chat_link`: chats Apple itself says are the same (`chat_lookup`). Chats that share a message are not in it. `dedupe` takes one canonical
  chat per linked set, so ingest collapses the pairs before calling it.
- The crate's group ids change between runs, so we keep our own.

**Merge rules (ingest)**, for both people and conversations:

- Run the merge on **our** rows, not the snapshot. The source may already have dropped some.
- Match each group to existing ids by shared members. The oldest id survives.
- `merged_into` points straight at the final survivor, never through a chain.
- If a group splits, the part with the oldest member keeps the id.

Merging never changes `handle` or `chat` rows apart from which person or conversation they point to,
so it can always be redone.

### Contacts

Apple stopped issuing `person_centric_id` to new senders, so a person's phone and email would usually
stay two people. Contacts (#32) joins them and gives them a name.

- `contact`: the name on a contact card that matched one of our handles, keyed on Contacts' own id.
  Other cards are never saved.
- `handle_contact`: which card a handle is on, and `is_shared` if several cards have the address.

**Rules (ingest)**:

- Handles on the same card are one person, unless `is_shared`. This adds to the crate's
  `HandleGroups`, before the merge rules above.
- An address that is on no card now keeps the link and name it had. One that moved to another card
  follows it.
- Contacts are read as they are now, also when the snapshot is old or the
  messages are from another Mac or an iPhone.
- A person whose cards differ gets the name from the oldest handle that isn't shared.

**Consequence**: a group whose members turn out to be one person becomes part of the conversation
with that person, by the crate's rule that the same people are the same conversation.

## Messages

- `message` has only what the app shows and queries. App cards are still in `message_raw` (#54).
- `message.effect` is a name such as `slam`, or Apple's own id for one we don't know.
  `is_failed` is Apple's `error`, for our own messages only.
- `message_event` says what happened, for a message of kind `announcement`. Every one has a row once
  ingest has read it with `parse_version` 2.
- `message_part` is one bubble. Replies, reactions and attachments point at one.
- `message_revision` is Apple's own edit history for a bubble.
- `message_span` is a stretch of a bubble's text that isn't plain, or a custom emoji in it. Positions
  count Unicode characters, not bytes or UTF-16 units. `message_part.text` leaves out the character
  Apple puts where an emoji goes, so an emoji has a place but no length.
- `message_link` holds URLs from previews and text.
- `reaction` keeps every add and remove. Working out what a message shows now is the read API's job.
  `is_placed` marks stickers put on a bubble, which are not reactions.
  Votes and other messages that point at a message are `kind = 'other'` in `message`.

### How changes land

| In the source | In the archive |
|---|---|
| Edit (same guid) | Update the raw row and parsed rows, add `message_revision` rows |
| Read or delivered later | Update the raw row and the times |
| Tapback removed | A new `reaction` row with `is_removal = 1` |
| Deleted by the user | `source_state` for that source becomes `recoverable`, then `gone`. Nothing is removed |
| **Unsent by the sender** | Content is removed: see below |

Old rows change, and ROWIDs differ between devices, so sync can't just read past the last ROWID.
Mark rows `gone` only after a run that read the whole source, and only for that source.
Every sync reads all of it (#11), so each complete run can do this, unless its snapshot is older than one
we already read from that source (see Sources).

`gone` means the row left that source, not that the user deleted it. With Messages in iCloud on, a
device may keep only some messages locally, so don't show `gone` as "deleted".

### Unsent content is removed

If we saved a message before it was unsent, ingest removes its text, revisions, spans, effect, links, search row
and attachments (including their raw rows and links), and overwrites the raw row. Apple only allows this for about two minutes, so it
will be rare.

Delete what points at a raw row (its `*_source` rows and links) before the row itself. There is no
`ON DELETE CASCADE`, so forgetting one is an error rather than a silent loss.

`secure_delete` and FTS5's `secure-delete` are on, so the bytes leave the database file too; a test
checks this. In WAL mode the old pages also stay in the `-wal` file until a checkpoint,
so ingest runs `wal_checkpoint(TRUNCATE)` right after saving messages, and any writer does when it closes the
archive. A reader in the middle of a query can block that; the next writer then does it.

## Attachments

- Files live at `<archive>/blobs/<2 hex>/<sha256>.<ext>`. The extension lets Quick Look open them
  without Hermes; it must be 1–10 lowercase letters or digits, or it's left off. The same bytes are
  stored once, with the first extension seen.
- Ingest copies to a temporary file, hashes it, renames it, and then records a batch of files at once.
  On one APFS drive the copy is a clone, which takes no extra space until the original changes.
- If the database doesn't know a file in `blobs`, leave it alone. It may be left from a run that was
  killed, but the database may also be an older copy that was put back.
- Every Apple attachment that parses gets a row, with `copy_status`:

| Status | Meaning |
|---|---|
| `stored` | We have the file |
| `missing` | No path, nothing there, or an empty file that shouldn't be: in iCloud, expired, or never downloaded |
| `unreadable` | It's there but reading failed, or it's from another Mac and we weren't told where its files are |

- One that doesn't parse has only its raw row. `v_attachment_problem` lists it as `unparsed`, since
  its file was never copied.
- Each sync retries `missing` and `unreadable`, so downloading from iCloud heals the row. Verify must not say
  "safe to free up" while `v_attachment_problem` has rows (#28).
- A `stored` file whose original has since grown is copied again: it was still downloading. An older snapshot never
  replaces one.
- Ingest doesn't notice a stored file that was damaged or deleted later. `hermes verify` does, and `--repair` puts it back
  if the original still has the same hash.
- `message_attachment.part_index` says which bubble. Match on the file-transfer guid: the crate
  says Apple's join order isn't reliable.
- Very old databases have no attachment guid. Those get
  `hermes:<message guid>:<position>` and are marked by the prefix.
- Files nothing refers to (`v_unreferenced_blob`) are deleted after a **successful** ingest or sync only.
  The file goes before its row, so one that was missed is found again.

## Checks

`verify_check` has a row for each finished `hermes verify`: which source it compared, the verdict, and
counts (#53). No names or content. It is the only thing a check writes, unless it repairs files, and one
that stops with an error saves nothing. If the row can't be written, verify warns and its result still
stands.

`files_damaged` is about every file in the archive, whichever source was compared, so only the newest check
counts for it. The other counts are about that check's own source. `files_unchecked` is for files it didn't look at, such as
when nobody said where another Mac's files are, and is not a problem it found.

## Archive health

The read API works all of this out from what other tables already have, so ingest does nothing for it:

- **New messages in a run**: those whose earliest `first_seen_run_id`, over all sources, is that run.
  Reactions and group events don't count.
- **New files in a run**: those whose `file_blob.stored_at_ms` falls after it started and before the next
  one did. Only one run can be going at a time.
- **Dates per device**: from `message_source`, once with and once without rows that are `gone`. A row that
  is `gone` is never called deleted: it may only have moved to iCloud.
- **Background files**: attachments that are hidden, or have no MIME type and a name that ends in
  `.pluginPayloadAttachment`, which is what link previews are made of (#28). They are counted apart and don't
  change the status. Anything less certain counts as a file people would miss.
- **Files not finished**: a run is `complete` once its messages are saved, before it copies files. While any
  attachment still in the source is `not copied yet`, its last run is shown as not finished.

## Search

`message_fts` indexes text, subject, and `extras` (attachment names, link titles). Ingest writes it
with the message; triggers can't, because `extras` spans tables. It can be rebuilt at any time.

| Search | Works? |
|---|---|
| Prefixes ("lunc"), accents ("cafe" finds "café") | Yes |
| Emoji at the start of a word ("🎉", "🎉🎉", "👍🏽" for "👍") | Yes, with a prefix query (`"🎉"*`). An exact query finds only a lone "🎉" |
| Emoji right after a letter or another emoji ("nice🎉", "😂🎉" for "🎉") | No. They are one word |
| Middle of a word ("irthd") | No. A trigram index would do it, for more space |
| A word inside a Japanese or Chinese sentence | No |

The index has the names of all attachments, also ones Messages never shows, such as
`<random code>.pluginPayloadAttachment`. `read/search.rs` leaves out messages that only match one of those.

## Versions and migrations

- `PRAGMA user_version` is the schema version. Migrations are embedded SQL, forward only, each in
  one transaction with its version bump. The version is checked again under the write lock, so the
  app and a sync can open a new archive at the same time. `0001` can change until the first release.
- `migrate` refuses an archive from a newer Hermes, and any non-empty database without our
  `application_id`. That includes `chat.db`, which we must never write to.

## Reading while writing

The database is in WAL mode, so the app can read the last finished save while a sync writes. There is one
writer at a time, which locks the archive's folder. Verify takes that lock too; other readers don't. They keep
each transaction short, so the `-wal` file can be emptied.

WAL needs shared memory, which network drives don't have. Where the folder can't be locked, a writer switches
back to a rollback journal and locks the whole database, so there it is one at a time, readers included.

## SQLite, unencrypted

SQLite is one file with no server, has search built in, will be readable for decades, and already
comes with the crate (which also sets its version). DuckDB is built for analytics rather than many
small updates; Postgres would need a server on the user's Mac.

v1 isn't encrypted and relies on FileVault. The archive can live on a drive FileVault doesn't cover,
so the app should warn about that. Encryption is #33.

## Gaps in `imessage-database` 5.0.1

- `Chat` has no `guid` and `Handle` has no `service`. Reading whole rows for the raw tables covers
  chats; handles need a small query.
- `Message` doesn't expose `attributedBody` or `message_summary_info` bytes; `open_blob` reads them.

## To check against a real `chat.db`

These need real data, and none blocks the schema:

1. How large `payload_data` gets, and whether `message_raw` should be compressed.
2. What `transfer_state` and `ck_sync_state` mean, and if they tell "in iCloud" from "gone" (#28).
3. ~~How Apple orders a reaction being added, switched and removed.~~ Checked on one Mac: it keeps one row per
   person and bubble, and replaces it. A removal can be the only row left.
4. Whether Apple's own row still holds the original text after an unsend.
5. Whether a macOS upgrade changes chat guids on the same Mac. Newer Apple software may start them with
   `any;` instead of the service name, and sync would then see every chat as new (#11, #37).
