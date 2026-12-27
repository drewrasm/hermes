-- What a message looks like, and what an event was (#50). Rules: docs/schema.md
-- > Messages.

-- 'slam', 'confetti' and so on, or Apple's own id for one we don't know.
ALTER TABLE message ADD COLUMN effect TEXT;
-- One of ours that Apple has an error for. Incoming ones are never marked.
ALTER TABLE message ADD COLUMN is_failed INTEGER NOT NULL DEFAULT 0
    CHECK (is_failed IN (0, 1) AND is_failed <= is_from_me);

-- What happened, for a message of kind 'announcement'. Who did it is the
-- message's sender.
CREATE TABLE message_event (
    message_id INTEGER PRIMARY KEY REFERENCES message (message_id) ON DELETE CASCADE,
    kind       TEXT NOT NULL CHECK (kind IN
                   ('added', 'removed', 'left', 'renamed', 'photo_changed', 'photo_removed',
                    'background_changed', 'background_removed', 'number_changed',
                    'audio_kept', 'shareplay', 'location_started', 'location_stopped')),
    -- Who was added or removed. NULL = Apple didn't say.
    handle_id  INTEGER REFERENCES handle (handle_id),
    is_about_me INTEGER NOT NULL DEFAULT 0 CHECK (is_about_me IN (0, 1)),
    name       TEXT,   -- the new name. NULL when 'renamed' = the name was removed
    CHECK (kind IN ('added', 'removed') OR (handle_id IS NULL AND is_about_me = 0)),
    CHECK (handle_id IS NULL OR is_about_me = 0),
    CHECK (name IS NULL OR kind = 'renamed')
) STRICT;
CREATE INDEX idx_message_event_handle ON message_event (handle_id) WHERE handle_id IS NOT NULL;

-- A stretch of a bubble's text that isn't plain, or a custom emoji in it.
-- Stretches can overlap. Positions count Unicode characters in
-- message_part.text, from 0; the end is not included.
CREATE TABLE message_span (
    message_id    INTEGER NOT NULL,
    part_index    INTEGER NOT NULL,
    seq           INTEGER NOT NULL,   -- reading order
    start_at      INTEGER NOT NULL CHECK (start_at >= 0),
    end_at        INTEGER NOT NULL,
    kind          TEXT NOT NULL CHECK (kind IN
                      ('bold', 'italic', 'underline', 'strikethrough',
                       'animation', 'link', 'mention', 'emoji')),
    -- The animation's name, the link's address, or the address of the person.
    value         TEXT,
    -- The emoji's image, which goes before the character at start_at.
    -- NULL = we have no record of it.
    attachment_id INTEGER REFERENCES attachment (attachment_id),
    PRIMARY KEY (message_id, part_index, seq),
    FOREIGN KEY (message_id, part_index)
        REFERENCES message_part (message_id, part_index) ON DELETE CASCADE,
    CHECK (iif(kind = 'emoji', end_at = start_at, end_at > start_at)),
    CHECK ((value IS NOT NULL) = (kind IN ('animation', 'link', 'mention'))),
    CHECK (attachment_id IS NULL OR kind = 'emoji')
) STRICT, WITHOUT ROWID;
CREATE INDEX idx_message_span_attachment ON message_span (attachment_id)
    WHERE attachment_id IS NOT NULL;

-- Apple's description of a Genmoji or other custom emoji.
ALTER TABLE attachment ADD COLUMN description TEXT;
-- NULL = not a sticker, or Apple didn't say. 'photo' = cut out of a photo.
ALTER TABLE attachment ADD COLUMN sticker_source TEXT
    CHECK (sticker_source IN ('genmoji', 'memoji', 'photo', 'app'));
-- The app's name, or its id if Apple has no name for it.
ALTER TABLE attachment ADD COLUMN sticker_app TEXT
    CHECK (sticker_app IS NULL OR sticker_source = 'app');

-- A sticker put on a bubble, rather than used as a reaction. A person can place
-- several, and removing a reaction doesn't remove them.
ALTER TABLE reaction ADD COLUMN is_placed INTEGER NOT NULL DEFAULT 0
    CHECK (is_placed IN (0, 1) AND (is_placed = 0 OR kind = 'sticker'));

-- The next ingest fills all this in for messages still in the source that
-- supplied our copy.
-- These two are plain in Apple's row, so messages that left get them now.
UPDATE message SET is_failed = 1
WHERE is_from_me = 1 AND guid IN (
    SELECT guid FROM message_raw WHERE json_extract(row_json, '$.error') != 0);
UPDATE reaction SET is_placed = 1
WHERE kind = 'sticker' AND guid IN (
    SELECT guid FROM message_raw WHERE json_extract(row_json, '$.associated_message_type') = 1000);
