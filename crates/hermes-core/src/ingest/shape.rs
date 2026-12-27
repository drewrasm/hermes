//! Apple's tables as we expect them, and reading whole rows as they are.
//!
//! The crate gives a field its default when the value has a type it didn't
//! expect, so a change by Apple could go unnoticed. We check instead. See
//! `docs/schema.md` > Expected shape.

use std::collections::BTreeSet;

use imessage_database::rusqlite::{self, Connection, Row, types::ValueRef};
use serde_json::{Map, Value, json};

use super::IngestError;

/// What a column we rely on holds, apart from NULL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Int,
    Text,
}

/// One of Apple's tables. All names are lowercase; SQLite ignores case.
pub(crate) struct Table {
    pub name: &'static str,
    /// Without these there is nothing sensible to save: stop.
    pub required: &'static [(&'static str, Kind)],
    /// Read by the crate or by us. Report it if one is missing.
    pub optional: &'static [(&'static str, Kind)],
    /// Blobs that have a column of their own in our raw table, in that order.
    pub blobs: &'static [&'static str],
    /// Known, but only kept in the raw row.
    pub known: &'static [&'static str],
}

pub(crate) const MESSAGE: Table = Table {
    name: "message",
    required: &[
        ("rowid", Kind::Int),
        ("guid", Kind::Text),
        ("date", Kind::Int),
        ("is_from_me", Kind::Int),
    ],
    optional: &[
        ("text", Kind::Text),
        ("service", Kind::Text),
        ("handle_id", Kind::Int),
        ("destination_caller_id", Kind::Text),
        ("subject", Kind::Text),
        ("date_read", Kind::Int),
        ("date_delivered", Kind::Int),
        ("is_read", Kind::Int),
        ("item_type", Kind::Int),
        ("other_handle", Kind::Int),
        ("share_status", Kind::Int),
        ("share_direction", Kind::Int),
        ("group_title", Kind::Text),
        ("group_action_type", Kind::Int),
        ("associated_message_guid", Kind::Text),
        ("associated_message_type", Kind::Int),
        ("balloon_bundle_id", Kind::Text),
        ("expressive_send_style_id", Kind::Text),
        ("thread_originator_guid", Kind::Text),
        ("thread_originator_part", Kind::Text),
        ("date_edited", Kind::Int),
        ("associated_message_emoji", Kind::Text),
        ("error", Kind::Int),
    ],
    blobs: &["attributedbody", "message_summary_info", "payload_data"],
    known: &[
        "account",
        "account_guid",
        "associated_message_range_length",
        "associated_message_range_location",
        "bia_reference_id",
        "cache_has_attachments",
        "cache_roomnames",
        "ck_chat_id",
        "ck_record_change_tag",
        "ck_record_id",
        "ck_sync_state",
        "country",
        "date_played",
        "date_recovered",
        "date_retracted",
        "did_notify_recipient",
        "expire_state",
        "fallback_hash",
        "filter_action",
        "filter_sub_action",
        "has_dd_results",
        "has_unseen_mention",
        "is_archive",
        "is_audio_message",
        "is_auto_reply",
        "is_corrupt",
        "is_critical",
        "is_delayed",
        "is_delivered",
        "is_emote",
        "is_empty",
        "is_expirable",
        "is_finished",
        "is_forward",
        "is_kt_verified",
        "is_pending_satellite_send",
        "is_played",
        "is_prepared",
        "is_sent",
        "is_service_message",
        "is_sos",
        "is_spam",
        "is_stewie",
        "is_system_message",
        "is_time_sensitive",
        "message_action_type",
        "message_source",
        "needs_relay",
        "part_count",
        "replace",
        "reply_to_guid",
        "schedule_state",
        "schedule_type",
        "sent_or_received_off_grid",
        "service_center",
        "sort_id",
        "sr_ck_record_change_tag",
        "sr_ck_record_id",
        "sr_ck_sync_state",
        "synced_syndication_ranges",
        "syndication_ranges",
        "time_expressive_send_played",
        "type",
        "version",
        "was_data_detected",
        "was_deduplicated",
        "was_delivered_quietly",
        "was_detonated",
        "was_downgraded",
    ],
};

pub(crate) const CHAT: Table = Table {
    name: "chat",
    required: &[
        ("rowid", Kind::Int),
        ("guid", Kind::Text),
        ("chat_identifier", Kind::Text),
        ("service_name", Kind::Text),
    ],
    optional: &[("display_name", Kind::Text), ("is_filtered", Kind::Int)],
    blobs: &["properties"],
    known: &[
        "account_id",
        "account_login",
        "ck_sync_state",
        "cloudkit_record_id",
        "engram_id",
        "group_id",
        "is_archived",
        "is_blackholed",
        "is_deleting_incoming_messages",
        "is_pending_review",
        "is_recovered",
        "last_addressed_handle",
        "last_addressed_sim_id",
        "last_read_message_timestamp",
        "original_group_id",
        "room_name",
        "server_change_token",
        "sr_ck_sync_state",
        "sr_cloudkit_record_id",
        "sr_server_change_token",
        "state",
        "style",
        "successful_query",
        "syndication_date",
        "syndication_type",
    ],
};

pub(crate) const ATTACHMENT: Table = Table {
    name: "attachment",
    required: &[("rowid", Kind::Int)],
    optional: &[
        ("guid", Kind::Text),
        ("filename", Kind::Text),
        ("uti", Kind::Text),
        ("mime_type", Kind::Text),
        ("transfer_name", Kind::Text),
        ("total_bytes", Kind::Int),
        ("is_sticker", Kind::Int),
        ("hide_attachment", Kind::Int),
        ("emoji_image_short_description", Kind::Text),
    ],
    blobs: &["sticker_user_info", "attribution_info"],
    known: &[
        "ck_record_id",
        "ck_server_change_token_blob",
        "ck_sync_state",
        "created_date",
        "emoji_image_content_identifier",
        "is_commsafety_sensitive",
        "is_outgoing",
        "original_guid",
        "preview_generation_state",
        "sr_ck_record_id",
        "sr_ck_server_change_token_blob",
        "sr_ck_sync_state",
        "start_date",
        "transfer_state",
        "user_info",
    ],
};

/// Handles have no raw table: we keep the address, service and person.
pub(crate) const HANDLE: Table = Table {
    name: "handle",
    required: &[
        ("rowid", Kind::Int),
        ("id", Kind::Text),
        ("service", Kind::Text),
    ],
    optional: &[("person_centric_id", Kind::Text)],
    blobs: &[],
    known: &["country", "uncanonicalized_id"],
};

/// Tables that only link others. The crate needs the first two.
const JOINS: [(&str, [&str; 2]); 3] = [
    ("chat_message_join", ["chat_id", "message_id"]),
    ("message_attachment_join", ["message_id", "attachment_id"]),
    ("chat_handle_join", ["chat_id", "handle_id"]),
];

/// How this database differs from what we expected. Names only, no content.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ShapeReport {
    /// `table.column` we don't know. Kept in the raw row, except for `handle`.
    pub unknown_columns: Vec<String>,
    /// `table.column` we would have used.
    pub missing_columns: Vec<String>,
}

/// Compare the source's tables with what we expect. Returns the differences and
/// every column seen, as JSON for `ingest_run.source_columns`.
pub(crate) fn check(src: &Connection) -> Result<(ShapeReport, String), IngestError> {
    let mut report = ShapeReport::default();
    let mut missing = Vec::new();
    let mut seen = Map::new();
    for table in [&MESSAGE, &CHAT, &ATTACHMENT, &HANDLE] {
        let columns = columns(src, table.name)?;
        let named = |name: &str| format!("{}.{name}", table.name);
        let absent = |names: &[(&str, Kind)]| -> Vec<String> {
            names
                .iter()
                .filter(|(name, _)| !columns.contains(*name))
                .map(|(name, _)| named(name))
                .collect()
        };
        missing.extend(absent(table.required));
        report.missing_columns.extend(absent(table.optional));
        report.missing_columns.extend(
            table
                .blobs
                .iter()
                .filter(|name| !columns.contains(**name))
                .map(|name| named(name)),
        );
        report.unknown_columns.extend(
            columns
                .iter()
                .filter(|name| !table.knows(name))
                .map(|name| named(name)),
        );
        seen.insert(table.name.into(), json!(columns));
    }
    for (table, needed) in JOINS {
        let columns = columns(src, table)?;
        missing.extend(
            needed
                .iter()
                .filter(|name| !columns.contains(**name))
                .map(|name| format!("{table}.{name}")),
        );
        seen.insert(table.into(), json!(columns));
    }
    if !missing.is_empty() {
        return Err(IngestError::MissingColumns(missing));
    }
    Ok((report, Value::Object(seen).to_string()))
}

/// Lowercase column names, empty if there is no such table.
pub(crate) fn columns(src: &Connection, table: &str) -> rusqlite::Result<BTreeSet<String>> {
    src.prepare("SELECT lower(name) FROM pragma_table_info(?1)")?
        .query_map([table], |r| r.get(0))?
        .collect()
}

impl Table {
    fn knows(&self, column: &str) -> bool {
        self.kind(column).is_some() || self.blobs.contains(&column) || self.known.contains(&column)
    }

    fn kind(&self, column: &str) -> Option<Kind> {
        self.required
            .iter()
            .chain(self.optional)
            .find(|(name, _)| *name == column)
            .map(|(_, kind)| *kind)
    }

    /// Read a whole row from a `SELECT *` on this table.
    pub fn read(&self, row: &Row<'_>) -> rusqlite::Result<RawRow> {
        let statement: &rusqlite::Statement<'_> = row.as_ref();
        let mut fields = Map::new();
        let mut blobs = vec![None; self.blobs.len()];
        let mut problem = None;
        for (index, name) in statement.column_names().enumerate() {
            let value = row.get_ref(index)?;
            let lower = name.to_ascii_lowercase();
            if let Some(slot) = self.blobs.iter().position(|blob| *blob == lower) {
                match value {
                    ValueRef::Null => {}
                    ValueRef::Blob(bytes) | ValueRef::Text(bytes) => {
                        blobs[slot] = Some(bytes.to_vec());
                    }
                    other => {
                        note(&mut problem, &lower, "blob", other);
                        fields.insert(name.into(), to_json(other));
                    }
                }
                continue;
            }
            match (self.kind(&lower), value) {
                (Some(Kind::Int), ValueRef::Null | ValueRef::Integer(_))
                | (Some(Kind::Text), ValueRef::Null | ValueRef::Text(_))
                | (None, _) => {}
                (Some(Kind::Int), other) => note(&mut problem, &lower, "integer", other),
                (Some(Kind::Text), other) => note(&mut problem, &lower, "text", other),
            }
            if value == ValueRef::Null && self.required.iter().any(|(name, _)| *name == lower) {
                problem.get_or_insert(format!("{lower}: missing"));
            }
            fields.insert(name.into(), to_json(value));
        }
        Ok(RawRow {
            json: Value::Object(fields).to_string(),
            blobs,
            problem,
        })
    }
}

fn note(problem: &mut Option<String>, column: &str, expected: &str, found: ValueRef<'_>) {
    let found = found.data_type().to_string().to_ascii_lowercase();
    problem.get_or_insert(format!("{column}: expected {expected}, found {found}"));
}

/// JSON for a value, without losing anything it can't express: those become an
/// object with a `$` key.
fn to_json(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(n) => n.into(),
        ValueRef::Real(n) => serde_json::Number::from_f64(n)
            .map_or_else(|| json!({ "$real": n.to_string() }), Value::Number),
        ValueRef::Text(bytes) => match std::str::from_utf8(bytes) {
            Ok(text) => text.into(),
            Err(_) => json!({ "$text": hex(bytes) }),
        },
        ValueRef::Blob(bytes) => json!({ "$blob": hex(bytes) }),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// One of Apple's rows, ready for a `*_raw` table.
pub(crate) struct RawRow {
    pub json: String,
    /// In the order of [`Table::blobs`].
    pub blobs: Vec<Option<Vec<u8>>>,
    /// The first field we rely on that isn't what we expect. No content.
    pub problem: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_json_cannot_hold_are_marked_not_lost() {
        assert_eq!(to_json(ValueRef::Integer(i64::MAX)), json!(i64::MAX));
        assert_eq!(to_json(ValueRef::Real(1.5)), json!(1.5));
        assert_eq!(
            to_json(ValueRef::Real(f64::INFINITY)),
            json!({"$real": "inf"})
        );
        assert_eq!(to_json(ValueRef::Text(b"hi")), json!("hi"));
        assert_eq!(to_json(ValueRef::Text(&[0xff])), json!({"$text": "ff"}));
        assert_eq!(to_json(ValueRef::Blob(&[0, 171])), json!({"$blob": "00ab"}));
    }
}
