-- What each `hermes verify` found (#53). Rules: docs/schema.md > Checks.
-- Only this is written: a check never changes messages or files.
CREATE TABLE verify_check (
    check_id        INTEGER PRIMARY KEY,
    source_id       INTEGER NOT NULL REFERENCES source (source_id),
    -- When the snapshot it was compared with was made.
    source_as_of_ms INTEGER NOT NULL,
    finished_at_ms  INTEGER NOT NULL,
    verdict         TEXT NOT NULL CHECK (verdict IN ('verified', 'files_missing', 'not_verified')),
    messages_seen   INTEGER NOT NULL,   -- reactions included
    files_seen      INTEGER NOT NULL,   -- in the archive, whichever source they are from
    -- New or changed since the last ingest, which the next one saves.
    not_saved_yet   INTEGER NOT NULL,
    -- Rows that a new message or edit can't explain.
    rows_wrong      INTEGER NOT NULL,
    -- Files in the archive that are gone or not what we saved. Not those that
    -- this check put back.
    files_damaged   INTEGER NOT NULL,
    files_repaired  INTEGER NOT NULL,
    -- Originals that we could not read, or that differ from our copy.
    files_unsure    INTEGER NOT NULL,
    -- Not looked at: we weren't told where the files are, or don't understand
    -- Apple's row.
    files_unchecked INTEGER NOT NULL,
    files_missing   INTEGER NOT NULL    -- no file in the source, and none in the archive
) STRICT;
