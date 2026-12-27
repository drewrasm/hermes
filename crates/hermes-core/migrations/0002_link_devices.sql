-- Hermes database, schema version 2: the same attachment from two devices (#37).
-- Rules: docs/schema.md > Matching across devices.

-- Another device's row for the same item in the same message. Points straight at
-- the oldest row, never through a chain. Worked out again on every ingest.
-- NULL: this is the oldest row, or we can't tell what it matches.
ALTER TABLE attachment ADD COLUMN same_as INTEGER
    REFERENCES attachment (attachment_id) CHECK (same_as < attachment_id);

-- An item is every row with the same value here. Show one, not one per row.
CREATE INDEX idx_attachment_item ON attachment (coalesce(same_as, attachment_id));

-- As before, but a file we have from another device is not a problem.
DROP VIEW v_attachment_problem;
CREATE VIEW v_attachment_problem AS
SELECT attachment_id, guid, transfer_name, mime_type, copy_status, missing_detail,
       declared_bytes, last_checked_run_id
FROM attachment a
WHERE copy_status != 'stored'
  AND NOT EXISTS (
      SELECT 1 FROM attachment o
      WHERE coalesce(o.same_as, o.attachment_id) = coalesce(a.same_as, a.attachment_id)
        AND o.copy_status = 'stored')
UNION ALL
SELECT NULL, r.guid, NULL, NULL, 'unparsed', r.parse_error, NULL, r.captured_run_id
FROM attachment_raw r
WHERE NOT EXISTS (SELECT 1 FROM attachment a WHERE a.guid = r.guid);
