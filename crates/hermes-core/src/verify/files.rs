//! Compare attachment files: ours with the hashes we recorded, and the originals
//! with ours.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use imessage_database::rusqlite::{Connection, OptionalExtension};

use super::{FileCounts, Wanted};
use crate::{
    archive,
    ingest::{
        IngestError, Progress, Stage,
        files::{self, Outcome, Root},
    },
};

/// An original to read.
struct Original {
    path: PathBuf,
    size: u64,
    /// Hash and size of our copy.
    ours: Option<(String, u64)>,
}

pub(super) fn check(
    db: &Connection,
    folder: &Path,
    root: &Root,
    wanted: &[Wanted],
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
    for (guid, attachment) in wanted {
        let ours: Option<(String, u64)> = db
            .prepare_cached(
                "SELECT f.sha256, f.size_bytes FROM attachment a
                 JOIN file_blob f ON f.sha256 = a.blob_sha256 WHERE a.guid = ?1",
            )?
            .query_row([guid], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64)))
            .optional()?;
        let Some(attachment) = attachment else {
            note(Outcome::Unreadable("unknown format".into()));
            continue;
        };
        match files::find(root, attachment, Some(attachment.total_bytes)) {
            Ok((path, size)) => originals.push(Original { path, size, ours }),
            Err(Outcome::Missing(_)) if ours.is_some() => only_archived += 1,
            Err(why) => note(why),
        }
    }
    counts.only_archived = only_archived;

    let blobs = db
        .prepare("SELECT sha256, extension, size_bytes FROM file_blob ORDER BY sha256")?
        .query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? as u64))
        })?
        .collect::<Result<Vec<(String, Option<String>, u64)>, _>>()?;
    let total = blobs.iter().map(|(_, _, size)| size).sum::<u64>()
        + originals.iter().map(|original| original.size).sum::<u64>();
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

    for (sha256, extension, size) in blobs {
        counts.archived += 1;
        let path = archive::blob_path(folder, &sha256, extension.as_deref());
        if let Err(why) = check_blob(&path, &sha256, size) {
            *counts.damaged.entry(why).or_default() += 1;
        }
        progress(size);
    }

    for Original { path, size, ours } in originals {
        match ours {
            None => counts.not_copied += 1,
            Some((sha256, saved)) => match files::hash(&path) {
                Ok((found, _)) if found == sha256 => counts.matching += 1,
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
    Ok(counts)
}

/// Whether a file in the archive is what we saved, or what is wrong with it.
fn check_blob(path: &Path, sha256: &str, size: u64) -> Result<(), String> {
    let failed = |err: io::Error| match err.kind() {
        io::ErrorKind::NotFound => "not there".to_owned(),
        kind => kind.to_string(),
    };
    // Ingest never makes links, and one could lead to the original.
    let found = fs::symlink_metadata(path).map_err(failed)?;
    if !found.is_file() {
        return Err("not a file".into());
    }
    if found.len() != size {
        return Err("wrong size".into());
    }
    if files::hash(path).map_err(failed)?.0 != sha256 {
        return Err("wrong contents".into());
    }
    Ok(())
}
