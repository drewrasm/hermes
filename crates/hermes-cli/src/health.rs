//! `hermes query health`.

use std::{
    collections::BTreeMap,
    io::{self, Write, stdout},
    path::Path,
    process::ExitCode,
};

use hermes_core::{
    ingest,
    read::{
        ActivityKind, Check, Dates, FileKind, FileProblem, Health, Outcome, Reader, Status,
        UnsavedFile,
    },
    source::format_file_size,
    verify::Verdict,
};

use super::{printable, printed};

pub(super) fn show(folder: &Path, files: bool) -> ExitCode {
    let mut out = stdout().lock();
    let result = Reader::open(folder).and_then(|reader| {
        Ok(if files {
            let files = reader.unsaved_files()?;
            if files.is_empty() {
                eprintln!("No file is known to be missing from the archive.");
            }
            files.iter().try_for_each(|file| print_file(&mut out, file))
        } else {
            print(&mut out, &reader.health()?)
        })
    });
    match result {
        Ok(result) => printed(result),
        Err(err) => {
            eprintln!("Could not read the archive: {err}");
            ExitCode::FAILURE
        }
    }
}

fn print(out: &mut impl Write, health: &Health) -> io::Result<()> {
    writeln!(
        out,
        "{}",
        match health.status() {
            Status::NothingSaved => "Nothing is saved yet.",
            Status::LastSaveFailed => "The last save of a device failed.",
            Status::CheckFoundProblem => "The last check found a problem.",
            Status::FilesMissing => "Some files are not in the archive.",
            Status::NotAllShown => "Some of what is saved can't be shown yet.",
            Status::NoKnownProblem => "No known problems as of the last save.",
        }
    )?;
    write!(out, "\nMessages: {}", health.message_count)?;
    print_dates(out, ", ", health.dates)?;
    let space = health.space;
    writeln!(
        out,
        "\nSpace used: {} (files {}, database {})",
        format_file_size(space.total()),
        format_file_size(space.files),
        format_file_size(space.database)
    )?;

    writeln!(out, "\nDevices:")?;
    for device in &health.devices {
        write!(out, "  {}: ", printable(&device.name))?;
        match (device.last_saved_at_ms, device.as_of_ms) {
            (Some(saved), Some(as_of)) => writeln!(
                out,
                "last saved {}, as it was on {}",
                ingest::format_time(saved),
                ingest::format_time(as_of)
            )?,
            _ => writeln!(out, "never saved")?,
        }
        write!(out, "    all messages from it: ")?;
        print_dates(out, "", device.dates)?;
        write!(out, "\n    still on it at the last save: ")?;
        print_dates(out, "", device.dates_on_device)?;
        writeln!(out)?;
        match &device.last_check {
            Some(check) => writeln!(
                out,
                "    last checked {}: {}",
                ingest::format_time(check.at_ms),
                describe_check(check)
            )?,
            None => writeln!(out, "    never checked")?,
        }
    }

    if !health.unsaved_files.is_empty() {
        writeln!(out, "\nFiles not in the archive (list them with --files):")?;
        for files in &health.unsaved_files {
            writeln!(
                out,
                "  {}: {}, {}",
                count(files.count, name_of(files.kind, files.is_background)),
                describe_problem(files.problem),
                printable(&files.reason)
            )?;
        }
    }
    for (what, reasons) in [
        ("Messages and reactions", &health.unread_messages),
        ("Chats", &health.unread_chats),
    ] {
        if !reasons.is_empty() {
            writeln!(out, "\n{what} that are saved, but can't be shown yet:")?;
            for (why, count) in reasons {
                writeln!(out, "  {}: {count}", printable(why))?;
            }
        }
    }

    writeln!(out, "\nRecent activity:")?;
    for activity in &health.activity {
        let device = health.device(activity.device).map_or("", |d| &d.name);
        write!(
            out,
            "  {}  {}: ",
            ingest::format_time(activity.at_ms),
            printable(device)
        )?;
        match &activity.kind {
            ActivityKind::Check(check) => writeln!(out, "checked, {}", describe_check(check))?,
            ActivityKind::Save(save) => {
                let added = describe_added(save.new_messages, &save.new_files);
                match &save.outcome {
                    Outcome::Saved => writeln!(out, "saved {added}")?,
                    Outcome::FilesUnfinished => writeln!(
                        out,
                        "saved {added}, files not finished (still going, or interrupted)"
                    )?,
                    Outcome::FilesFailed(why) => writeln!(
                        out,
                        "saved {added}, then copying files failed: {}",
                        printable(why)
                    )?,
                    Outcome::Failed(why) => writeln!(out, "save failed: {}", printable(why))?,
                    Outcome::Unfinished => {
                        writeln!(out, "save not finished (still going, or interrupted)")?;
                    }
                }
            }
        }
    }
    writeln!(
        out,
        "\nYour devices or iCloud may have more, so don't delete anything because of this."
    )
}

fn print_dates(out: &mut impl Write, before: &str, dates: Option<Dates>) -> io::Result<()> {
    match dates {
        Some(dates) => write!(
            out,
            "{before}{} to {}",
            ingest::format_day(dates.first_ms),
            ingest::format_day(dates.last_ms)
        ),
        None => write!(out, "{before}none with a date"),
    }
}

fn describe_added(messages: u64, files: &BTreeMap<FileKind, u64>) -> String {
    let mut added = vec![count(messages, "new message")];
    added.extend(
        files
            .iter()
            .map(|(kind, number)| count(*number, name_of(*kind, false))),
    );
    added.join(", ")
}

fn describe_check(check: &Check) -> String {
    let found: Vec<String> = [
        (check.rows_wrong, "missing or wrong in the archive"),
        (check.files_damaged, "damaged files in the archive"),
        (check.files_unsure, "files unreadable or different on it"),
        (check.not_saved_yet, "new or changed since the last save"),
        (check.files_unchecked, "files not checked"),
        (check.files_missing, "files in neither place"),
        (check.files_repaired, "files repaired"),
    ]
    .into_iter()
    .filter(|(number, _)| *number > 0)
    .map(|(number, what)| format!("{what}: {number}"))
    .collect();
    let verdict = match check.verdict {
        Verdict::Verified => "everything matched",
        Verdict::FilesMissing => "everything that was there matched",
        Verdict::NotVerified => "not everything matched",
    };
    if found.is_empty() {
        verdict.into()
    } else {
        format!("{verdict} ({})", found.join(", "))
    }
}

fn describe_problem(problem: FileProblem) -> &'static str {
    match problem {
        FileProblem::Missing => "not found on the device",
        FileProblem::NotCopiedYet => "waiting for a save to finish",
        FileProblem::Unreadable => "could not be read",
        FileProblem::Unknown => "not understood",
    }
}

fn name_of(kind: FileKind, is_background: bool) -> &'static str {
    match kind {
        _ if is_background => "background file",
        FileKind::Photo => "photo",
        FileKind::Video => "video",
        FileKind::VoiceNote => "voice note",
        FileKind::Audio => "audio file",
        FileKind::Sticker => "sticker",
        FileKind::Other => "other file",
    }
}

fn count(number: u64, what: &str) -> String {
    let ending = if number == 1 { "" } else { "s" };
    format!("{number} {what}{ending}")
}

/// Date, kind, name, conversation, why.
fn print_file(out: &mut impl Write, file: &UnsavedFile) -> io::Result<()> {
    writeln!(
        out,
        "{:>11}  {}  {} | {} | {}, {}",
        file.sent_at_ms.map_or("-".into(), ingest::format_day),
        name_of(file.kind, file.is_background),
        printable(file.name.as_deref().unwrap_or("(no name)")),
        printable(
            file.conversation_title
                .as_deref()
                .unwrap_or("no conversation")
        ),
        describe_problem(file.problem),
        printable(&file.reason)
    )
}
