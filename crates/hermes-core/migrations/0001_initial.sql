-- Hermes database, schema version 1. Design and rationale: docs/schema.md (#8).
--
-- Two layers:
--   *_raw tables   Apple's rows as we found them, one per Apple guid. The
--                  *_source tables say which sources have each one. Only
--                  ingest, sync, verify and re-parse read them.
--   the rest       our own model: what the app shows and queries.
--
-- Conventions
--   * Apple guids are the identity of messages, reactions, chats and
--     attachments. Integer `*_id` keys are archive-local: never Apple's ROWIDs,
--     never exported. Chat and attachment guids differ between devices, so they
--     identify a row only within one source (#37).
--   * Times are Unix epoch milliseconds (UTC). NULL means "not set".
--   * Booleans are INTEGER 0/1.
--   * A row is not deleted because it vanished from a source; its `source_state`
--     for that source changes. The exception is unsent content, which we remove.
--   * Replies and reactions name their target by guid with no foreign key: the
--     target may be missing from the source or arrive later.

-- ------------------------------------------------------------ bookkeeping

-- A place we read messages from. Two Macs, or two iPhones, are two sources; two
-- backups of one iPhone are the same source at different times.
CREATE TABLE source (
    source_id  INTEGER PRIMARY KEY,
    kind       TEXT NOT NULL CHECK (kind IN ('mac', 'iphone_backup')),
    source_key TEXT NOT NULL,        -- tells two devices of one kind apart
    UNIQUE (kind, source_key)
) STRICT;

-- One row per `hermes ingest` / `hermes sync`. A run reads one source.
CREATE TABLE ingest_run (
    run_id                    INTEGER PRIMARY KEY,
    source_id                 INTEGER NOT NULL REFERENCES source (source_id),
    -- When the snapshot or backup was made, not when we read it. An older one
    -- must not override what a newer one from the same source said.
    source_as_of_ms           INTEGER NOT NULL,
    kind                      TEXT NOT NULL CHECK (kind IN ('ingest', 'sync')),
    status                    TEXT NOT NULL CHECK (status IN ('running', 'complete', 'failed')),
    started_at_ms             INTEGER NOT NULL,
    finished_at_ms            INTEGER,
    imessage_database_version TEXT NOT NULL,
    -- {"message": ["guid", ...], ...}: the columns Apple's tables had. Tells an
    -- empty field from one that didn't exist, and when Apple changed something.
    source_columns            TEXT NOT NULL CHECK (json_valid(source_columns)),
    messages_seen             INTEGER NOT NULL DEFAULT 0,
    messages_new              INTEGER NOT NULL DEFAULT 0,
    messages_changed          INTEGER NOT NULL DEFAULT 0,
    attachments_stored        INTEGER NOT NULL DEFAULT 0,
    attachments_missing       INTEGER NOT NULL DEFAULT 0,
    parse_failures            INTEGER NOT NULL DEFAULT 0,
    error                     TEXT
) STRICT;

-- ------------------------------------------------------------ people

-- A person: the handles HandleGroups puts together. Our own id, because the
-- crate's group ids change between runs. When two people merge, the oldest id
-- survives and `merged_into` points straight at it, never through a chain.
CREATE TABLE participant (
    participant_id INTEGER PRIMARY KEY,
    merged_into    INTEGER REFERENCES participant (participant_id),
    created_run_id INTEGER NOT NULL REFERENCES ingest_run (run_id),
    CHECK (merged_into < participant_id)
) STRICT;

-- One address on one service. Apple's handle has no guid; this pair is its
-- identity. "Me" is not a handle: messages from me have is_from_me = 1.
CREATE TABLE handle (
    handle_id         INTEGER PRIMARY KEY,
    address           TEXT NOT NULL,
    service           TEXT NOT NULL,
    person_centric_id TEXT,
    participant_id    INTEGER NOT NULL REFERENCES participant (participant_id),
    UNIQUE (address, service)
) STRICT;
CREATE INDEX idx_handle_participant ON handle (participant_id);

-- ------------------------------------------------------------ chats

CREATE TABLE chat_raw (
    guid              TEXT PRIMARY KEY,
    captured_run_id   INTEGER NOT NULL REFERENCES ingest_run (run_id), -- supplied this copy
    parse_version     INTEGER NOT NULL,
    parse_error       TEXT,          -- NULL = parsed fine
    row_json          TEXT NOT NULL CHECK (json_valid(row_json)),
    -- Members and linked chats, from Apple's join tables, which only have ROWIDs:
    -- {"handles": [["address", "service"], ...], "linked_chats": ["guid", ...]}.
    -- Kept here so they survive a chat that doesn't parse.
    links_json        TEXT NOT NULL CHECK (json_valid(links_json)),
    properties        BLOB
) STRICT;

-- Which sources have a chat, like message_source. The same chat has another guid
-- on another device, so expect one source per row until #37.
CREATE TABLE chat_source (
    chat_guid         TEXT NOT NULL REFERENCES chat_raw (guid),
    source_id         INTEGER NOT NULL REFERENCES source (source_id),
    source_state      TEXT NOT NULL CHECK (source_state IN ('present', 'gone')),
    first_seen_run_id INTEGER NOT NULL REFERENCES ingest_run (run_id),
    last_seen_run_id  INTEGER NOT NULL REFERENCES ingest_run (run_id),
    PRIMARY KEY (chat_guid, source_id)
) STRICT, WITHOUT ROWID;

-- What the user sees as one thread: chats merged by ChatToHandle::dedupe, run
-- over our own rows at the end of every ingest. Same merge rules as participant.
CREATE TABLE conversation (
    conversation_id        INTEGER PRIMARY KEY,
    representative_chat_id INTEGER REFERENCES chat (chat_id) DEFERRABLE INITIALLY DEFERRED,
    display_name           TEXT,
    is_group               INTEGER NOT NULL DEFAULT 0 CHECK (is_group IN (0, 1)),
    message_count          INTEGER NOT NULL DEFAULT 0,
    last_message_at_ms     INTEGER,
    merged_into            INTEGER REFERENCES conversation (conversation_id),
    CHECK (merged_into < conversation_id)
) STRICT;
CREATE INDEX idx_conversation_recent ON conversation (last_message_at_ms DESC)
    WHERE merged_into IS NULL;

-- Apple's chats, unmerged, so the merge can always be redone.
CREATE TABLE chat (
    chat_id         INTEGER PRIMARY KEY,
    guid            TEXT NOT NULL UNIQUE REFERENCES chat_raw (guid),
    chat_identifier TEXT NOT NULL,
    service         TEXT,
    display_name    TEXT,
    filter_status   INTEGER,         -- junk / unknown sender, as ChatFilterStatus codes
    conversation_id INTEGER REFERENCES conversation (conversation_id)
) STRICT;
CREATE INDEX idx_chat_conversation ON chat (conversation_id);

-- Chats Apple itself says are the same (its chat_lookup table). Saved because
-- the merge runs on our rows, after the source may have dropped them.
CREATE TABLE chat_link (
    chat_id        INTEGER NOT NULL REFERENCES chat (chat_id),
    linked_chat_id INTEGER NOT NULL REFERENCES chat (chat_id),
    PRIMARY KEY (chat_id, linked_chat_id),
    CHECK (chat_id < linked_chat_id)
) STRICT, WITHOUT ROWID;

CREATE TABLE chat_participant (
    chat_id    INTEGER NOT NULL REFERENCES chat (chat_id),
    handle_id  INTEGER NOT NULL REFERENCES handle (handle_id),
    is_current INTEGER NOT NULL DEFAULT 1 CHECK (is_current IN (0, 1)),
    PRIMARY KEY (chat_id, handle_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX idx_chat_participant_handle ON chat_participant (handle_id);

-- ------------------------------------------------------------ messages

-- One row per row of Apple's `message` table, tapbacks included, so sync and
-- verify compare a single list of guids. Blobs come last so reading the
-- tracking columns doesn't walk through them.
CREATE TABLE message_raw (
    raw_id            INTEGER PRIMARY KEY,
    guid              TEXT NOT NULL UNIQUE,
    captured_run_id   INTEGER NOT NULL REFERENCES ingest_run (run_id), -- supplied this copy
    parse_version     INTEGER NOT NULL,
    parse_error       TEXT,          -- NULL = parsed fine; else no message/reaction row may exist
    -- Apple's row refers to these by ROWID, which means nothing once the source
    -- is gone, so they are resolved when the row is captured. Its chats are in
    -- message_chat_raw, its attachments in message_attachment_raw.
    handle_id         INTEGER REFERENCES handle (handle_id),
    other_handle_id   INTEGER REFERENCES handle (handle_id),
    row_json          TEXT NOT NULL CHECK (json_valid(row_json)),
    attributed_body      BLOB,
    message_summary_info BLOB,
    payload_data         BLOB
) STRICT;
CREATE INDEX idx_message_raw_parse_version ON message_raw (parse_version);
CREATE INDEX idx_message_raw_failed ON message_raw (raw_id) WHERE parse_error IS NOT NULL;

-- Which sources have a message, and what state it is in there. No row means that
-- source never had it. A run only changes rows for its own source, so a message
-- that is only on the iPhone isn't marked gone by a read of the Mac.
CREATE TABLE message_source (
    message_guid      TEXT NOT NULL REFERENCES message_raw (guid),
    source_id         INTEGER NOT NULL REFERENCES source (source_id),
    source_state      TEXT NOT NULL CHECK (source_state IN ('present', 'recoverable', 'gone')),
    change_token      TEXT,          -- cheap fingerprint of mutable columns, defined by #11
    first_seen_run_id INTEGER NOT NULL REFERENCES ingest_run (run_id),
    last_seen_run_id  INTEGER NOT NULL REFERENCES ingest_run (run_id),
    PRIMARY KEY (message_guid, source_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX idx_message_source_not_present ON message_source (source_id, source_state)
    WHERE source_state != 'present';

-- Every chat Apple links a message to; there can be several. By guid and to the
-- raw rows, so a link survives when either side doesn't parse.
CREATE TABLE message_chat_raw (
    message_guid TEXT NOT NULL REFERENCES message_raw (guid),
    chat_guid    TEXT NOT NULL REFERENCES chat_raw (guid),
    PRIMARY KEY (message_guid, chat_guid)
) STRICT, WITHOUT ROWID;
CREATE INDEX idx_message_chat_raw_chat ON message_chat_raw (chat_guid);

-- What the app shows and queries. Everything else Apple has is in message_raw.
CREATE TABLE message (
    message_id      INTEGER PRIMARY KEY,
    guid            TEXT NOT NULL UNIQUE REFERENCES message_raw (guid),
    chat_id         INTEGER REFERENCES chat (chat_id),     -- NULL = no parsed chat; see message_chat_raw
    handle_id       INTEGER REFERENCES handle (handle_id), -- as Apple has it; the sender unless is_from_me
    is_from_me      INTEGER NOT NULL CHECK (is_from_me IN (0, 1)),
    service         TEXT,
    sent_at_ms      INTEGER NOT NULL,
    delivered_at_ms INTEGER,
    read_at_ms      INTEGER,
    edited_at_ms    INTEGER,
    kind            TEXT NOT NULL CHECK (kind IN ('message', 'announcement', 'other')),
    text            TEXT,
    subject         TEXT,
    reply_to_guid   TEXT,
    reply_to_part   INTEGER,
    is_edited       INTEGER NOT NULL DEFAULT 0 CHECK (is_edited IN (0, 1)),
    is_unsent       INTEGER NOT NULL DEFAULT 0 CHECK (is_unsent IN (0, 1))
) STRICT;
CREATE INDEX idx_message_chat_time ON message (chat_id, sent_at_ms, message_id);
CREATE INDEX idx_message_handle ON message (handle_id, sent_at_ms);
CREATE INDEX idx_message_reply ON message (reply_to_guid) WHERE reply_to_guid IS NOT NULL;

-- Bubbles. Replies and reactions point at one by index.
CREATE TABLE message_part (
    message_id  INTEGER NOT NULL REFERENCES message (message_id) ON DELETE CASCADE,
    part_index  INTEGER NOT NULL,
    kind        TEXT NOT NULL CHECK (kind IN ('text', 'attachment', 'app', 'unsent')),
    text        TEXT,
    is_edited   INTEGER NOT NULL DEFAULT 0 CHECK (is_edited IN (0, 1)),
    PRIMARY KEY (message_id, part_index),
    CHECK (kind != 'unsent' OR text IS NULL)
) STRICT, WITHOUT ROWID;

-- Earlier texts of an edited bubble, from Apple's own edit history. seq 0 is
-- the original. Removed when the bubble is unsent.
CREATE TABLE message_revision (
    message_id   INTEGER NOT NULL,
    part_index   INTEGER NOT NULL,
    seq          INTEGER NOT NULL,
    edited_at_ms INTEGER,
    text         TEXT NOT NULL,
    PRIMARY KEY (message_id, part_index, seq),
    FOREIGN KEY (message_id, part_index)
        REFERENCES message_part (message_id, part_index) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

CREATE TABLE message_link (
    link_id    INTEGER PRIMARY KEY,
    message_id INTEGER NOT NULL REFERENCES message (message_id) ON DELETE CASCADE,
    position   INTEGER NOT NULL DEFAULT 0,
    url        TEXT NOT NULL,
    host       TEXT,
    title      TEXT,
    UNIQUE (message_id, position)
) STRICT;
CREATE INDEX idx_message_link_host ON message_link (host);

-- ------------------------------------------------------------ files

-- One row per distinct file. On disk: <archive>/blobs/<hex[0..2]>/<hex>[.<ext>]
CREATE TABLE file_blob (
    sha256       TEXT PRIMARY KEY CHECK (length(sha256) = 64 AND sha256 NOT GLOB '*[^0-9a-f]*'),
    extension    TEXT CHECK (length(extension) BETWEEN 1 AND 10 AND extension NOT GLOB '*[^0-9a-z]*'),
    size_bytes   INTEGER NOT NULL CHECK (size_bytes >= 0),
    stored_at_ms INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

-- Apple's iCloud and transfer state columns stay in row_json until we know
-- what their values mean (#28).
CREATE TABLE attachment_raw (
    guid              TEXT PRIMARY KEY,
    captured_run_id   INTEGER NOT NULL REFERENCES ingest_run (run_id), -- supplied this copy
    parse_version     INTEGER NOT NULL,
    parse_error       TEXT,
    row_json          TEXT NOT NULL CHECK (json_valid(row_json)),
    sticker_user_info BLOB,
    attribution_info  BLOB
) STRICT;

-- Which sources have an attachment's row, like message_source. Whether we have
-- its file is attachment.copy_status. Guids differ between devices here too.
CREATE TABLE attachment_source (
    attachment_guid   TEXT NOT NULL REFERENCES attachment_raw (guid),
    source_id         INTEGER NOT NULL REFERENCES source (source_id),
    source_state      TEXT NOT NULL CHECK (source_state IN ('present', 'gone')),
    first_seen_run_id INTEGER NOT NULL REFERENCES ingest_run (run_id),
    last_seen_run_id  INTEGER NOT NULL REFERENCES ingest_run (run_id),
    PRIMARY KEY (attachment_guid, source_id)
) STRICT, WITHOUT ROWID;

-- Every attachment Apple links a message to, like message_chat_raw. `position`
-- is Apple's join order, which is not reliable for matching bubbles.
CREATE TABLE message_attachment_raw (
    message_guid    TEXT NOT NULL REFERENCES message_raw (guid),
    attachment_guid TEXT NOT NULL REFERENCES attachment_raw (guid),
    position        INTEGER NOT NULL,
    PRIMARY KEY (message_guid, attachment_guid)
) STRICT, WITHOUT ROWID;
CREATE INDEX idx_message_attachment_raw_attachment ON message_attachment_raw (attachment_guid);

CREATE TABLE attachment (
    attachment_id       INTEGER PRIMARY KEY,
    guid                TEXT NOT NULL UNIQUE REFERENCES attachment_raw (guid),
    transfer_name       TEXT,
    mime_type           TEXT,
    media_kind          TEXT NOT NULL CHECK (media_kind IN
                            ('image', 'video', 'audio', 'text', 'application', 'other', 'unknown')),
    declared_bytes      INTEGER,
    is_sticker          INTEGER NOT NULL DEFAULT 0 CHECK (is_sticker IN (0, 1)),
    is_hidden           INTEGER NOT NULL DEFAULT 0 CHECK (is_hidden IN (0, 1)),
    -- Never "safe to free up" while any row is not 'stored' (#28). 'stored' never
    -- goes back to 'missing', whatever another source or a later run finds.
    copy_status         TEXT NOT NULL CHECK (copy_status IN ('stored', 'missing', 'unreadable')),
    missing_detail      TEXT,
    blob_sha256         TEXT REFERENCES file_blob (sha256),
    last_checked_run_id INTEGER NOT NULL REFERENCES ingest_run (run_id),
    CHECK ((copy_status = 'stored') = (blob_sha256 IS NOT NULL))
) STRICT;
CREATE INDEX idx_attachment_media ON attachment (media_kind);
CREATE INDEX idx_attachment_blob ON attachment (blob_sha256);
CREATE INDEX idx_attachment_not_stored ON attachment (copy_status) WHERE copy_status != 'stored';

-- part_index is NULL when no bubble in the body names the attachment.
CREATE TABLE message_attachment (
    message_id    INTEGER NOT NULL REFERENCES message (message_id) ON DELETE CASCADE,
    attachment_id INTEGER NOT NULL REFERENCES attachment (attachment_id),
    part_index    INTEGER,
    PRIMARY KEY (message_id, attachment_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX idx_message_attachment_attachment ON message_attachment (attachment_id);

-- ------------------------------------------------------------ reactions

-- Every tapback event Apple recorded, adds and removes. What a message shows
-- now is worked out by the reader.
CREATE TABLE reaction (
    reaction_id   INTEGER PRIMARY KEY,
    guid          TEXT NOT NULL UNIQUE REFERENCES message_raw (guid),
    chat_id       INTEGER REFERENCES chat (chat_id),
    target_guid   TEXT NOT NULL,
    target_part   INTEGER NOT NULL DEFAULT 0,
    handle_id     INTEGER REFERENCES handle (handle_id),
    is_from_me    INTEGER NOT NULL CHECK (is_from_me IN (0, 1)),
    kind          TEXT NOT NULL CHECK (kind IN
                      ('loved', 'liked', 'disliked', 'laughed', 'emphasized', 'questioned',
                       'emoji', 'sticker')),
    emoji         TEXT,
    is_removal    INTEGER NOT NULL CHECK (is_removal IN (0, 1)),
    reacted_at_ms INTEGER NOT NULL,
    attachment_id INTEGER REFERENCES attachment (attachment_id),  -- the sticker image
    CHECK (emoji IS NULL OR kind = 'emoji')
) STRICT;
CREATE INDEX idx_reaction_target ON reaction (target_guid);
CREATE INDEX idx_reaction_attachment ON reaction (attachment_id) WHERE attachment_id IS NOT NULL;

-- ------------------------------------------------------------ search

-- rowid = message.message_id. Written by ingest with the message, not by
-- triggers: `extras` joins attachment names and link titles. Keeps its own copy
-- of the text so snippet() works. 'So' in categories makes emoji searchable.
CREATE VIRTUAL TABLE message_fts USING fts5 (
    body,
    subject,
    extras,
    tokenize = "unicode61 remove_diacritics 2 categories 'L* N* Co So'",
    prefix = '2 3'
);
-- Unsent text must leave the index, not just be marked deleted in it.
INSERT INTO message_fts (message_fts, rank) VALUES ('secure-delete', 1);

-- ------------------------------------------------------------ views

-- Everything we could not copy, for verify and #28. A raw row with no
-- attachment row was never copied either, so it counts as 'unparsed'.
CREATE VIEW v_attachment_problem AS
SELECT attachment_id, guid, transfer_name, mime_type, copy_status, missing_detail,
       declared_bytes, last_checked_run_id
FROM attachment
WHERE copy_status != 'stored'
UNION ALL
SELECT NULL, r.guid, NULL, NULL, 'unparsed', r.parse_error, NULL, r.captured_run_id
FROM attachment_raw r
WHERE NOT EXISTS (SELECT 1 FROM attachment a WHERE a.guid = r.guid);

-- Files nothing refers to. Cleaned up after a successful sync.
CREATE VIEW v_unreferenced_blob AS
SELECT sha256, extension, size_bytes
FROM file_blob f
WHERE NOT EXISTS (SELECT 1 FROM attachment a WHERE a.blob_sha256 = f.sha256);
