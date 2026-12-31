//! The files in a message.

use std::path::{Path, PathBuf};

use imessage_database::rusqlite::{self, Connection, Row};

use crate::archive;

/// One photo, video or other file. The same one from a Mac and an iPhone is one
/// file here, though each device has its own row for it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "app",
    derive(serde::Serialize, ts_rs::TS),
    serde(rename_all = "camelCase")
)]
pub struct File {
    /// Ours. Stays the same from one run to the next.
    pub id: i64,
    pub name: Option<String>,
    pub mime_type: Option<String>,
    pub kind: FileKind,
    /// Messages doesn't show it either, such as the data behind a link preview.
    pub is_hidden: bool,
    pub state: FileState,
    /// Apple's description, such as what a Genmoji was made from.
    pub description: Option<String>,
    /// Where a sticker is from, if Apple says.
    pub sticker_source: Option<StickerSource>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "app",
    derive(serde::Serialize, ts_rs::TS),
    serde(tag = "type", content = "value", rename_all = "camelCase")
)]
pub enum StickerSource {
    Genmoji,
    Memoji,
    /// Cut out of a photo.
    Photo,
    /// A sticker app, by its name or, without one, its id.
    App(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(
    feature = "app",
    derive(serde::Serialize, ts_rs::TS),
    serde(rename_all = "camelCase")
)]
pub enum FileKind {
    Photo,
    Video,
    VoiceNote,
    Audio,
    Sticker,
    Other,
}

impl FileKind {
    /// From the `media_kind`, `is_sticker`, `transfer_name` and `mime_type` columns.
    pub(super) fn new(
        media: &str,
        is_sticker: bool,
        name: Option<&str>,
        mime_type: Option<&str>,
    ) -> Self {
        match media {
            _ if is_sticker => Self::Sticker,
            "image" => Self::Photo,
            "video" => Self::Video,
            "audio" if is_voice_note(name, mime_type) => Self::VoiceNote,
            "audio" => Self::Audio,
            _ => Self::Other,
        }
    }
}

/// Whether we have the file.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "app",
    derive(serde::Serialize, ts_rs::TS),
    serde(tag = "type", content = "value", rename_all = "camelCase")
)]
pub enum FileState {
    Stored {
        path: PathBuf,
        size: u64,
    },
    /// It wasn't on the device: in iCloud, expired, or never downloaded.
    Missing(Option<String>),
    /// It was there, but reading it failed.
    Unreadable(Option<String>),
}

const COLUMNS: &str = "coalesce(a.same_as, a.attachment_id), a.transfer_name, a.mime_type,
    a.media_kind, a.is_sticker, a.is_hidden, a.copy_status, a.missing_detail, f.sha256,
    f.extension, f.size_bytes, a.description, a.sticker_source, a.sticker_app";
/// How many those are.
const COLUMN_COUNT: usize = 14;

/// A message's files, each with its bubble, in order. Ones that no bubble names
/// come last. `folder` is the archive's; without it, paths are relative to it.
pub(super) fn of_message(
    db: &Connection,
    folder: Option<&Path>,
    message: i64,
) -> rusqlite::Result<Vec<(Option<i64>, File)>> {
    let mut statement = db.prepare_cached(&format!(
        "SELECT {COLUMNS}, ma.part_index
         FROM message_attachment ma JOIN attachment a USING (attachment_id)
                                    LEFT JOIN file_blob f ON f.sha256 = a.blob_sha256
         WHERE ma.message_id = ?1 ORDER BY a.attachment_id"
    ))?;
    let mut rows = statement.query([message])?;
    let mut found: Vec<(Option<i64>, File)> = Vec::new();
    while let Some(row) = rows.next()? {
        let (part, file) = (row.get(COLUMN_COUNT)?, read(row, folder)?);
        match found.iter_mut().find(|(_, other)| other.id == file.id) {
            Some((known, other)) => {
                *known = known.or(part);
                other.improve(file);
            }
            None => found.push((part, file)),
        }
    }
    found.sort_by_key(|(part, file)| (part.is_none(), *part, file.id));
    Ok(found)
}

/// One file, by the id of any device's row for it.
pub(super) fn by_id(
    db: &Connection,
    folder: Option<&Path>,
    id: i64,
) -> rusqlite::Result<Option<File>> {
    let mut statement = db.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM attachment a LEFT JOIN file_blob f ON f.sha256 = a.blob_sha256
         WHERE coalesce(a.same_as, a.attachment_id) =
             (SELECT coalesce(same_as, attachment_id) FROM attachment WHERE attachment_id = ?1)
         ORDER BY a.attachment_id"
    ))?;
    let mut rows = statement.query([id])?;
    let mut found: Option<File> = None;
    while let Some(row) = rows.next()? {
        let file = read(row, folder)?;
        match &mut found {
            Some(known) => known.improve(file),
            None => found = Some(file),
        }
    }
    Ok(found)
}

impl File {
    /// Take the copy from another device's row, if this one has none.
    fn improve(&mut self, other: Self) {
        if !matches!(self.state, FileState::Stored { .. })
            && matches!(other.state, FileState::Stored { .. })
        {
            self.state = other.state;
        }
        self.name = self.name.take().or(other.name);
        self.mime_type = self.mime_type.take().or(other.mime_type);
        self.description = self.description.take().or(other.description);
        self.sticker_source = self.sticker_source.take().or(other.sticker_source);
    }
}

fn read(row: &Row<'_>, folder: Option<&Path>) -> rusqlite::Result<File> {
    let (name, mime_type): (Option<String>, Option<String>) = (row.get(1)?, row.get(2)?);
    let (media, detail): (String, _) = (row.get(3)?, row.get(7)?);
    let (status, sha256): (String, Option<String>) = (row.get(6)?, row.get(8)?);
    let kind = FileKind::new(&media, row.get(4)?, name.as_deref(), mime_type.as_deref());
    let state = match sha256 {
        Some(sha256) => {
            let extension: Option<String> = row.get(9)?;
            let folder = folder.unwrap_or(Path::new(""));
            FileState::Stored {
                path: archive::blob_path(folder, &sha256, extension.as_deref()),
                size: row.get::<_, i64>(10)? as u64,
            }
        }
        None if status == "missing" => FileState::Missing(detail),
        None => FileState::Unreadable(detail),
    };
    Ok(File {
        id: row.get(0)?,
        name,
        mime_type,
        kind,
        is_hidden: row.get(5)?,
        state,
        description: row.get(11)?,
        sticker_source: match row.get::<_, Option<String>>(12)?.as_deref() {
            Some("genmoji") => Some(StickerSource::Genmoji),
            Some("memoji") => Some(StickerSource::Memoji),
            Some("photo") => Some(StickerSource::Photo),
            Some(_) => row.get::<_, Option<String>>(13)?.map(StickerSource::App),
            None => None,
        },
    })
}

/// Messages records these as Core Audio files, which people don't usually send.
fn is_voice_note(name: Option<&str>, mime_type: Option<&str>) -> bool {
    name.is_some_and(|name| name.to_lowercase().ends_with(".caf"))
        || mime_type.is_some_and(|mime| mime.contains("x-caf"))
}
