//! Compare attachment files: ours with the hashes we recorded, and the originals
//! with ours.

use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
};

use imessage_database::rusqlite::{Connection, OptionalExtension};

use super::{FileCounts, Wanted};
use crate::{
    archive,
    ingest::{
        IngestError, Progress, Stage,
        files::{self, CopyError, Original, Outcome, Root},
    },
};

/// An original to read.
struct Source<'a> {
    guid: String,
    original: Original<'a>,
    size: u64,
    /// Hash and size of our copy.
    ours: Option<(String, u64)>,
    superseded: bool,
}

/// A file in the archive that isn't as we saved it.
struct Damaged {
    path: PathBuf,
    size: u64,
    why: Damage,
    /// Why we could not put it back, if we tried.
    not_repaired: Option<String>,
}

enum Damage {
    /// It is gone, or has other contents. A new copy loses nothing.
    Certain(&'static str),
    /// It may well be intact, so it must not be replaced.
    Unsure(String),
}

pub(super) fn check(
    db: &Connection,
    folder: &Path,
    root: &Root,
    wanted: &[Wanted],
    repair: bool,
    on_progress: &mut impl FnMut(Progress),
) -> Result<FileCounts, IngestError> {
    let mut counts = FileCounts::default();
    let mut note = |what: Outcome| match what {
        Outcome::Missing(why) => *counts.missing.entry(why.into()).or_default() += 1,
        Outcome::Unreadable(why) => *counts.unreadable.entry(why).or_default() += 1,
        Outcome::Stored { .. } => {}
    };
    let mut only_archived = 0;
    let mut originals = Vec::new();
    for Wanted {
        guid,
        attachment,
        superseded,
    } in wanted
    {
        let ours: Option<(String, u64)> = db
            .prepare_cached(
                "SELECT f.sha256, f.size_bytes FROM attachment a
                 JOIN file_blob f ON f.sha256 = a.blob_sha256 WHERE a.guid = ?1",
            )?
            .query_row([guid], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64)))
            .optional()?;
        let Some(attachment) = attachment else {
            note(Outcome::Unreadable(super::UNKNOWN_FORMAT.into()));
            continue;
        };
        match files::find(root, attachment, Some(attachment.total_bytes)) {
            Ok((original, size)) => originals.push(Source {
                guid: guid.clone(),
                original,
                size,
                ours,
                superseded: *superseded,
            }),
            Err(Outcome::Missing(_)) if ours.is_some() || saved_elsewhere(db, guid)? => {
                only_archived += 1;
            }
            Err(why) => note(why),
        }
    }
    counts.only_archived = only_archived;

    let blobs = db
        // Ingest deletes a file nothing uses before its row, so one of those may
        // rightly be gone.
        .prepare(
            "SELECT sha256, extension, size_bytes FROM file_blob
             WHERE sha256 NOT IN (SELECT sha256 FROM v_unreferenced_blob) ORDER BY sha256",
        )?
        .query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? as u64))
        })?
        .collect::<Result<Vec<(String, Option<String>, u64)>, _>>()?;
    let total = blobs.iter().map(|(_, _, size)| size).sum::<u64>()
        + originals.iter().map(|source| source.size).sum::<u64>();
    let mut done = 0;
    let mut progress = |read: u64| {
        done += read;
        on_progress(Progress {
            stage: Stage::CheckingFiles,
            done,
            total,
        });
    };
    if total > 0 {
        progress(0);
    }

    let mut damaged: HashMap<String, Damaged> = HashMap::new();
    for (sha256, extension, size) in blobs {
        counts.archived += 1;
        let path = archive::blob_path(folder, &sha256, extension.as_deref());
        if let Err(why) = check_blob(&path, &sha256, size) {
            let damage = Damaged {
                path,
                size,
                why,
                not_repaired: None,
            };
            damaged.insert(sha256, damage);
        }
        progress(size);
    }

    for Source {
        guid,
        original,
        size,
        ours,
        superseded,
    } in originals
    {
        match ours {
            // Another device may have given us the same file.
            None => match files::hash_original(&original) {
                Ok((found, _)) if have_elsewhere(db, &guid, &found)? => counts.matching += 1,
                _ => counts.not_copied += 1,
            },
            Some((sha256, saved)) => match files::hash_original(&original) {
                Ok((found, _)) if found == sha256 => {
                    counts.matching += 1;
                    if repair
                        && let Some(damage) = damaged.get_mut(&sha256)
                        && put_back(folder, &original, &sha256, damage)
                    {
                        damaged.remove(&sha256);
                        counts.repaired += 1;
                    }
                }
                Ok(_) if superseded => counts.superseded += 1,
                Ok((_, now)) if now > saved => counts.grown += 1,
                Ok(_) => counts.different += 1,
                // Deleted since we looked for it.
                Err(err) if err.kind() == io::ErrorKind::NotFound => counts.only_archived += 1,
                Err(err) => {
                    *counts.unreadable.entry(err.kind().to_string()).or_default() += 1;
                }
            },
        }
        progress(size);
    }
    for damage in damaged.into_values() {
        let why = match damage.why {
            Damage::Certain(why) => why.to_owned(),
            Damage::Unsure(why) => why,
        };
        *counts.damaged.entry(why).or_default() += 1;
        if let Some(why) = damage.not_repaired {
            *counts.not_repaired.entry(why).or_default() += 1;
        }
    }
    Ok(counts)
}

/// Whether we have the file from another device.
fn saved_elsewhere(db: &Connection, guid: &str) -> Result<bool, IngestError> {
    Ok(db
        .prepare_cached(
            "SELECT EXISTS (
                 SELECT 1 FROM attachment a JOIN attachment o
                   ON coalesce(o.same_as, o.attachment_id) = coalesce(a.same_as, a.attachment_id)
                 WHERE a.guid = ?1 AND o.copy_status = 'stored')",
        )?
        .query_row([guid], |r| r.get(0))?)
}

/// Whether another device's row for the same item has a file with this hash.
fn have_elsewhere(db: &Connection, guid: &str, sha256: &str) -> Result<bool, IngestError> {
    Ok(db
        .prepare_cached(
            "SELECT EXISTS (
                 SELECT 1 FROM attachment a JOIN attachment o
                   ON coalesce(o.same_as, o.attachment_id) = coalesce(a.same_as, a.attachment_id)
                 WHERE a.guid = ?1 AND o.copy_status = 'stored' AND o.blob_sha256 = ?2)",
        )?
        .query_row([guid, sha256], |r| r.get(0))?)
}

/// Replace a damaged file with its original. False if it is still damaged.
fn put_back(folder: &Path, original: &Original, sha256: &str, damage: &mut Damaged) -> bool {
    if let Damage::Unsure(_) = damage.why {
        damage.not_repaired = Some("it may not be damaged".into());
        return false;
    }
    match files::restore(folder, original, &damage.path, sha256) {
        Ok(true) => match check_blob(&damage.path, sha256, damage.size) {
            Ok(()) => return true,
            Err(why) => damage.why = why,
        },
        Ok(false) => damage.not_repaired = Some("the original changed just now".into()),
        Err(err) => damage.not_repaired = Some(reason(&err)),
    }
    false
}

/// Why a copy failed, without the file's name.
fn reason(err: &CopyError) -> String {
    match err {
        CopyError::Source(err) | CopyError::Archive(IngestError::Io(_, err)) => {
            err.kind().to_string()
        }
        CopyError::Archive(IngestError::NotEnoughSpace { .. }) => "not enough disk space".into(),
        CopyError::Archive(_) => "trouble with the archive".into(),
    }
}

/// Whether a file in the archive is what we saved, or what is wrong with it.
fn check_blob(path: &Path, sha256: &str, size: u64) -> Result<(), Damage> {
    let failed = |err: io::Error| match err.kind() {
        io::ErrorKind::NotFound => Damage::Certain("not there"),
        kind => Damage::Unsure(kind.to_string()),
    };
    // Ingest never makes links. One could lead to the original, or anywhere
    // else outside the archive.
    for folder in path.ancestors().skip(1).take(2) {
        if fs::symlink_metadata(folder).map_err(failed)?.is_symlink() {
            return Err(Damage::Certain("in a linked folder"));
        }
    }
    let found = fs::symlink_metadata(path).map_err(failed)?;
    if !found.is_file() {
        return Err(Damage::Certain("not a file"));
    }
    let (contents, _) = files::hash(path).map_err(failed)?;
    match (contents == sha256, found.len() == size) {
        (true, true) => Ok(()),
        (false, false) => Err(Damage::Certain("wrong size")),
        (false, true) => Err(Damage::Certain("wrong contents")),
        // The database is wrong, not the file.
        (true, false) => Err(Damage::Unsure("wrong size on record".into())),
    }
}
