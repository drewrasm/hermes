-- Hermes database, schema version 1. Design and rationale: docs/schema.md (#8).
--
-- Conventions
--   * Apple guids are the identity of messages, chats and attachments (UNIQUE).
--     The integer `*_id` primary keys are archive-local surrogates: never
--     exported, never taken from Apple's ROWIDs, rebuildable from guids.
--   * Times are Unix epoch milliseconds (UTC). NULL means "not set" (Apple
--     stores 0 for that; the ingest converts).
--   * Booleans are INTEGER 0/1.
--   * Nothing is deleted because it vanished from the source. Rows carry
--     `source_state` and `last_seen_run_id` instead.
--   * No foreign key points from one message to another by guid (tapbacks,
--     replies): the target may be missing from the source or arrive later.

-- ---------------------------------------------------------------- archive

CREATE TABLE archive_meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
) STRICT, WITHOUT ROWID;

CREATE TABLE schema_history (
    version        INTEGER PRIMARY KEY,
    applied_at_ms  INTEGER NOT NULL,
    hermes_version TEXT NOT NULL
) STRICT;

-- One row per `hermes ingest` / `hermes sync`. Rows point at it to say when
-- they were first and last seen in the source.
CREATE TABLE ingest_run (
    run_id                     INTEGER PRIMARY KEY,
    kind                       TEXT NOT NULL CHECK (kind IN ('ingest', 'sync')),
    status                     TEXT NOT NULL CHECK (status IN ('running', 'complete', 'failed')),
    started_at_ms              INTEGER NOT NULL,
    finished_at_ms             INTEGER,
    imessage_database_version  TEXT NOT NULL,
    source_label               TEXT,
    messages_seen              INTEGER NOT NULL DEFAULT 0,
    messages_new               INTEGER NOT NULL DEFAULT 0,
    messages_changed           INTEGER NOT NULL DEFAULT 0,
    attachments_stored         INTEGER NOT NULL DEFAULT 0,
    attachments_missing        INTEGER NOT NULL DEFAULT 0,
    error                      TEXT
) STRICT;

-- ---------------------------------------------------------------- people

-- A person: all handles that HandleGroups puts together. Our own id, because
-- the crate's group ids are labels that change between runs. When two groups
-- merge, the loser keeps its row with `merged_into` set so references survive.
CREATE TABLE participant (
    participant_id INTEGER PRIMARY KEY,
    display_name   TEXT,
    merged_into    INTEGER REFERENCES participant (participant_id),
    created_run_id INTEGER NOT NULL REFERENCES ingest_run (run_id)
) STRICT;

-- One address on one service. Apple's handle has no guid; (address, service)
-- is its natural key. "Me" is not a handle: messages from me have NULL handle_id.
CREATE TABLE handle (
    handle_id         INTEGER PRIMARY KEY,
    address           TEXT NOT NULL,
    service           TEXT NOT NULL,
    person_centric_id TEXT,
    participant_id    INTEGER NOT NULL REFERENCES participant (participant_id),
    UNIQUE (address, service)
) STRICT;
CREATE INDEX idx_handle_participant ON handle (participant_id);

-- ---------------------------------------------------------------- chats

-- What the user sees as one thread: chats merged by ChatToHandle::dedupe.
-- Derived: rebuilt at the end of every ingest, inside its transaction.
-- `conversation_id` is kept stable by matching each new group to the existing
-- conversation that already holds most of its chats.
CREATE TABLE conversation (
    conversation_id       INTEGER PRIMARY KEY,
    representative_chat_id INTEGER REFERENCES chat (chat_id) DEFERRABLE INITIALLY DEFERRED,
    display_name          TEXT,
    is_group              INTEGER NOT NULL DEFAULT 0 CHECK (is_group IN (0, 1)),
    message_count         INTEGER NOT NULL DEFAULT 0,
    last_message_at_ms    INTEGER,
    merged_into           INTEGER REFERENCES conversation (conversation_id)
) STRICT;
CREATE INDEX idx_conversation_recent ON conversation (last_message_at_ms DESC);

-- Apple's chat rows, kept as they are. Several chats can make one conversation.
CREATE TABLE chat (
    chat_id           INTEGER PRIMARY KEY,
    guid              TEXT NOT NULL UNIQUE,
    chat_identifier   TEXT NOT NULL,
    service           TEXT,
    display_name      TEXT,
    group_photo_guid  TEXT,
    filter_status     INTEGER,
    is_blackholed     INTEGER CHECK (is_blackholed IN (0, 1)),
    is_pending_review INTEGER CHECK (is_pending_review IN (0, 1)),
    properties_raw    BLOB,
    conversation_id   INTEGER REFERENCES conversation (conversation_id),
    source_state      TEXT NOT NULL DEFAULT 'present' CHECK (source_state IN ('present', 'gone')),
    first_seen_run_id INTEGER NOT NULL REFERENCES ingest_run (run_id),
    last_seen_run_id  INTEGER NOT NULL REFERENCES ingest_run (run_id)
) STRICT;
CREATE INDEX idx_chat_conversation ON chat (conversation_id);

-- Current membership. A person who leaves keeps their row with is_current = 0;
-- the leave itself is an announcement message.
CREATE TABLE chat_participant (
    chat_id    INTEGER NOT NULL REFERENCES chat (chat_id),
    handle_id  INTEGER NOT NULL REFERENCES handle (handle_id),
    is_current INTEGER NOT NULL DEFAULT 1 CHECK (is_current IN (0, 1)),
    PRIMARY KEY (chat_id, handle_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX idx_chat_participant_handle ON chat_participant (handle_id);

-- ---------------------------------------------------------------- messages

CREATE TABLE message (
    message_id            INTEGER PRIMARY KEY,
    guid                  TEXT NOT NULL UNIQUE,
    -- NULL for orphaned messages. For recoverable ("recently deleted") ones it
    -- is the chat they were deleted from (Message::chat_rowid()).
    chat_id               INTEGER REFERENCES chat (chat_id),
    -- Sender when received; recipient when is_from_me in a 1:1 chat.
    handle_id             INTEGER REFERENCES handle (handle_id),
    other_handle_id       INTEGER REFERENCES handle (handle_id),
    is_from_me            INTEGER NOT NULL CHECK (is_from_me IN (0, 1)),
    service               TEXT,
    destination_caller_id TEXT,
    sent_at_ms            INTEGER NOT NULL,
    delivered_at_ms       INTEGER,
    read_at_ms            INTEGER,
    edited_at_ms          INTEGER,
    is_read               INTEGER NOT NULL DEFAULT 0 CHECK (is_read IN (0, 1)),

    -- Structural category for queries; `variant` is the crate's finer label.
    kind                  TEXT NOT NULL CHECK (kind IN ('message', 'tapback', 'announcement', 'other')),
    variant               TEXT,
    text                  TEXT,
    subject               TEXT,
    item_type             INTEGER NOT NULL DEFAULT 0,
    group_action_type     INTEGER NOT NULL DEFAULT 0,
    group_title           TEXT,

    -- Tapbacks, stickers and app reactions point at an older message by guid.
    associated_message_guid TEXT,   -- Apple's value as stored, e.g. 'p:0/<guid>'
    target_guid             TEXT,   -- cleaned by Message::clean_associated_guid
    target_part             INTEGER,
    associated_message_type INTEGER,
    tapback_kind            TEXT,
    tapback_is_removal      INTEGER CHECK (tapback_is_removal IN (0, 1)),
    associated_emoji        TEXT,

    -- Inline replies.
    thread_originator_guid  TEXT,
    thread_originator_part  TEXT,

    balloon_bundle_id        TEXT,
    expressive_send_style_id TEXT,
    is_edited                INTEGER NOT NULL DEFAULT 0 CHECK (is_edited IN (0, 1)),
    is_unsent                INTEGER NOT NULL DEFAULT 0 CHECK (is_unsent IN (0, 1)),

    -- Sync bookkeeping (#11). Nothing is deleted when the source drops a row.
    source_state      TEXT NOT NULL DEFAULT 'present'
                      CHECK (source_state IN ('present', 'recoverable', 'gone')),
    change_token      TEXT,
    parse_version     INTEGER NOT NULL,
    first_seen_run_id INTEGER NOT NULL REFERENCES ingest_run (run_id),
    last_seen_run_id  INTEGER NOT NULL REFERENCES ingest_run (run_id)
) STRICT;

CREATE INDEX idx_message_chat_time ON message (chat_id, sent_at_ms, message_id);
CREATE INDEX idx_message_handle ON message (handle_id, sent_at_ms);
CREATE INDEX idx_message_target ON message (target_guid) WHERE target_guid IS NOT NULL;
CREATE INDEX idx_message_thread ON message (thread_originator_guid) WHERE thread_originator_guid IS NOT NULL;
CREATE INDEX idx_message_not_present ON message (source_state) WHERE source_state != 'present';
CREATE INDEX idx_message_parse_version ON message (parse_version);

-- Raw source values, kept so a newer crate can re-parse after chat.db is gone.
-- Separate table so message scans never read blobs, and so it can be
-- compacted or dropped without touching message.
CREATE TABLE message_raw (
    message_id           INTEGER PRIMARY KEY REFERENCES message (message_id) ON DELETE CASCADE,
    text_raw             TEXT,
    attributed_body      BLOB,
    message_summary_info BLOB,
    payload_data         BLOB
) STRICT;

-- Body parts (bubbles). Replies and tapbacks target a part by index.
CREATE TABLE message_part (
    message_id  INTEGER NOT NULL REFERENCES message (message_id) ON DELETE CASCADE,
    part_index  INTEGER NOT NULL,
    kind        TEXT NOT NULL CHECK (kind IN ('text', 'attachment', 'app', 'retracted')),
    text        TEXT,
    edit_status TEXT NOT NULL DEFAULT 'original' CHECK (edit_status IN ('original', 'edited', 'unsent')),
    PRIMARY KEY (message_id, part_index)
) STRICT, WITHOUT ROWID;

-- Every text a part has had. seq 0 is the original. 'archive_prior' rows are
-- text we archived before the source overwrote it (an unsend clears it).
CREATE TABLE message_revision (
    message_id   INTEGER NOT NULL REFERENCES message (message_id) ON DELETE CASCADE,
    part_index   INTEGER NOT NULL,
    seq          INTEGER NOT NULL,
    edited_at_ms INTEGER,
    text         TEXT NOT NULL,
    origin       TEXT NOT NULL CHECK (origin IN ('apple_history', 'archive_prior')),
    PRIMARY KEY (message_id, part_index, seq)
) STRICT, WITHOUT ROWID;

-- ---------------------------------------------------------------- files

-- One row per distinct file in the archive, named by its SHA-256.
-- Path on disk: <archive>/blobs/<hex[0..2]>/<hex>   (no extension).
CREATE TABLE file_blob (
    sha256       TEXT PRIMARY KEY CHECK (length(sha256) = 64 AND sha256 NOT GLOB '*[^0-9a-f]*'),
    size_bytes   INTEGER NOT NULL CHECK (size_bytes >= 0),
    stored_at_ms INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

CREATE TABLE attachment (
    attachment_id     INTEGER PRIMARY KEY,
    guid              TEXT NOT NULL UNIQUE,
    guid_is_synthetic INTEGER NOT NULL DEFAULT 0 CHECK (guid_is_synthetic IN (0, 1)),
    transfer_name     TEXT,
    source_path       TEXT,
    mime_type         TEXT,
    uti               TEXT,
    media_kind        TEXT NOT NULL CHECK (media_kind IN
                          ('image', 'video', 'audio', 'text', 'application', 'other', 'unknown')),
    declared_bytes    INTEGER,
    is_sticker        INTEGER NOT NULL DEFAULT 0 CHECK (is_sticker IN (0, 1)),
    hide_attachment   INTEGER NOT NULL DEFAULT 0,
    emoji_description TEXT,

    -- Did we get the bytes? (#28: never "safe to free up" while any row is not 'stored'.)
    copy_status       TEXT NOT NULL CHECK (copy_status IN ('stored', 'missing', 'unreadable')),
    missing_detail    TEXT,
    blob_sha256       TEXT REFERENCES file_blob (sha256),
    stored_bytes      INTEGER,
    -- Apple's own state columns, recorded as-is for later classification (#28).
    source_transfer_state INTEGER,
    source_ck_sync_state  INTEGER,

    first_seen_run_id   INTEGER NOT NULL REFERENCES ingest_run (run_id),
    last_checked_run_id INTEGER NOT NULL REFERENCES ingest_run (run_id),
    CHECK ((copy_status = 'stored') = (blob_sha256 IS NOT NULL))
) STRICT;
CREATE INDEX idx_attachment_media ON attachment (media_kind);
CREATE INDEX idx_attachment_blob ON attachment (blob_sha256);
CREATE INDEX idx_attachment_not_stored ON attachment (copy_status) WHERE copy_status != 'stored';

CREATE TABLE attachment_raw (
    attachment_id     INTEGER PRIMARY KEY REFERENCES attachment (attachment_id) ON DELETE CASCADE,
    sticker_user_info BLOB,
    attribution_info  BLOB
) STRICT;

CREATE TABLE message_attachment (
    message_id    INTEGER NOT NULL REFERENCES message (message_id) ON DELETE CASCADE,
    attachment_id INTEGER NOT NULL REFERENCES attachment (attachment_id),
    position      INTEGER,
    PRIMARY KEY (message_id, attachment_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX idx_message_attachment_attachment ON message_attachment (attachment_id);

-- Links, extracted at ingest from URL previews and from links in the text.
CREATE TABLE message_link (
    link_id    INTEGER PRIMARY KEY,
    message_id INTEGER NOT NULL REFERENCES message (message_id) ON DELETE CASCADE,
    position   INTEGER NOT NULL DEFAULT 0,
    url        TEXT NOT NULL,
    host       TEXT,
    title      TEXT,
    summary    TEXT,
    site_name  TEXT,
    origin     TEXT NOT NULL CHECK (origin IN ('preview', 'text')),
    UNIQUE (message_id, position)
) STRICT;
CREATE INDEX idx_message_link_host ON message_link (host);

-- ---------------------------------------------------------------- search

-- rowid = message.message_id. Written by ingest in the same transaction as the
-- message (not by triggers: `extras` joins attachment names and link titles).
-- Holds its own copy of the text so snippet() and highlight() work.
-- Tapbacks and announcements are not indexed.
CREATE VIRTUAL TABLE message_fts USING fts5 (
    body,
    subject,
    extras,
    tokenize = 'unicode61 remove_diacritics 2',
    prefix = '2 3'
);

-- ---------------------------------------------------------------- views

-- For #28 and verify: everything we could not copy.
CREATE VIEW v_attachment_problem AS
SELECT attachment_id, guid, transfer_name, mime_type, copy_status, missing_detail,
       declared_bytes, first_seen_run_id, last_checked_run_id
FROM attachment
WHERE copy_status != 'stored';
