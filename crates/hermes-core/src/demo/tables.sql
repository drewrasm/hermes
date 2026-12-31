-- Apple's tables in `chat.db`, with the columns we use.
CREATE TABLE handle (ROWID INTEGER PRIMARY KEY, id TEXT, country TEXT,
                     service TEXT, person_centric_id TEXT);
CREATE TABLE chat (ROWID INTEGER PRIMARY KEY, guid TEXT UNIQUE, style INTEGER,
                   chat_identifier TEXT, service_name TEXT, display_name TEXT,
                   is_filtered INTEGER, properties BLOB);
CREATE TABLE message (
    ROWID INTEGER PRIMARY KEY, guid TEXT UNIQUE, text TEXT, attributedBody BLOB,
    message_summary_info BLOB, payload_data BLOB, service TEXT,
    handle_id INTEGER DEFAULT 0, other_handle INTEGER DEFAULT 0, subject TEXT,
    date INTEGER, date_read INTEGER DEFAULT 0, date_delivered INTEGER DEFAULT 0,
    date_edited INTEGER DEFAULT 0, is_from_me INTEGER DEFAULT 0,
    is_read INTEGER DEFAULT 0, item_type INTEGER DEFAULT 0,
    group_title TEXT, group_action_type INTEGER DEFAULT 0,
    associated_message_guid TEXT, associated_message_type INTEGER DEFAULT 0,
    associated_message_emoji TEXT, balloon_bundle_id TEXT,
    thread_originator_guid TEXT, thread_originator_part TEXT,
    expressive_send_style_id TEXT, error INTEGER DEFAULT 0,
    share_status INTEGER DEFAULT 0, from_the_future INTEGER);
CREATE TABLE attachment (
    ROWID INTEGER PRIMARY KEY, guid TEXT, filename TEXT, uti TEXT, mime_type TEXT,
    transfer_name TEXT, total_bytes INTEGER DEFAULT 0,
    is_sticker INTEGER DEFAULT 0, hide_attachment INTEGER DEFAULT 0,
    user_info BLOB, sticker_user_info BLOB, attribution_info BLOB,
    emoji_image_short_description TEXT);
CREATE TABLE chat_message_join (chat_id INTEGER, message_id INTEGER);
CREATE TABLE chat_handle_join (chat_id INTEGER, handle_id INTEGER);
CREATE TABLE message_attachment_join (message_id INTEGER, attachment_id INTEGER);
CREATE TABLE chat_recoverable_message_join (chat_id INTEGER, message_id INTEGER);
CREATE TABLE chat_lookup (identifier TEXT, domain TEXT, chat INTEGER);
