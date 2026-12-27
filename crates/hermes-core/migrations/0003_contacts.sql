-- Names and matches from the Mac's Contacts (#32). Rules: docs/schema.md >
-- People and conversations.

-- A contact card that matched one of our handles. Others are never saved. Kept
-- when the card is deleted, so the name stays.
CREATE TABLE contact (
    contact_id   INTEGER PRIMARY KEY,
    card_key     TEXT NOT NULL UNIQUE,   -- Contacts' own id for the card
    given_name   TEXT,
    family_name  TEXT,
    organization TEXT
) STRICT;

CREATE TABLE handle_contact (
    handle_id  INTEGER PRIMARY KEY REFERENCES handle (handle_id),
    contact_id INTEGER NOT NULL REFERENCES contact (contact_id),
    -- The address is on several cards, such as a family's phone. It gets the
    -- name of one, but doesn't make its handle the same person as any other.
    is_shared  INTEGER NOT NULL CHECK (is_shared IN (0, 1))
) STRICT;
CREATE INDEX idx_handle_contact_contact ON handle_contact (contact_id);
