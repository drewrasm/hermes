use std::{
    io::{IsTerminal, stderr},
    path::{Path, PathBuf},
    process::ExitCode,
};

use clap::{Parser, Subcommand};
use hermes_core::{
    archive::Archive,
    ingest::{self, IngestError, Input, Mac, Progress, Report, Stage},
    snapshot::{self, Destination, SnapshotError},
    source::{self, AccessError, format_file_size},
};

/// Hermes: a private, local archive of your iMessages.
#[derive(Parser)]
#[command(name = "hermes", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Check that Hermes can read the Messages database, and summarize it.
    Doctor {
        /// Path to chat.db (default: ~/Library/Messages/chat.db)
        #[arg(long)]
        db: Option<PathBuf>,
        /// Messages folder to use in place of ~/Library/Messages, if the
        /// attachments live elsewhere (another Mac or an external drive).
        /// It must contain the `Attachments/` folder: for files in
        /// /tmp/export/Attachments, pass /tmp/export
        #[arg(long)]
        attachment_root: Option<String>,
    },
    /// Copy the Messages database as it is right now.
    ///
    /// The copy is a full, unencrypted copy of your messages. It stays until
    /// you delete it.
    Snapshot {
        /// Path to chat.db (default: ~/Library/Messages/chat.db)
        #[arg(long)]
        db: Option<PathBuf>,
        /// File to create (default: a new file in
        /// ~/Library/Application Support/Hermes/snapshots)
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Copy your messages into a Hermes archive.
    ///
    /// Safe to repeat: it adds what's new and never removes messages you've
    /// since deleted.
    Ingest {
        /// Folder for the archive: a new or empty one, or an existing archive
        #[arg(long)]
        archive: PathBuf,
        /// Path to chat.db (default: ~/Library/Messages/chat.db)
        #[arg(long, group = "input", requires = "source_name")]
        db: Option<PathBuf>,
        /// Read a snapshot made with `hermes snapshot` instead of making one.
        /// It is not deleted. Taken to be from this Mac unless you pass
        /// --source-name
        #[arg(long, group = "input")]
        snapshot: Option<PathBuf>,
        /// A name for the Mac the messages are from, if it isn't this one. Use
        /// the same name every time
        #[arg(long, requires = "input", value_parser = clap::builder::NonEmptyStringValueParser::new())]
        source_name: Option<String>,
        /// Copy of the Messages folder to take attachment files from, if the
        /// messages are from another Mac: the folder with Attachments in it
        #[arg(long)]
        attachment_root: Option<String>,
    },
}

fn main() -> ExitCode {
    match Cli::parse().command {
        Command::Doctor {
            db,
            attachment_root,
        } => doctor(db, attachment_root),
        Command::Snapshot { db, out } => take_snapshot(db, out),
        Command::Ingest {
            archive,
            db,
            snapshot,
            source_name,
            attachment_root,
        } => {
            let input = match (snapshot, db.or_else(source::default_chat_db)) {
                (Some(snapshot), _) => Input::Snapshot(snapshot),
                (None, Some(db)) => Input::Live(db),
                (None, None) => {
                    eprintln!("Could not find your home directory; pass --db <path>.");
                    return ExitCode::FAILURE;
                }
            };
            let mac = source_name.map_or(Mac::This, Mac::Named);
            run_ingest(&archive, &input, &mac, attachment_root.as_deref())
        }
    }
}

fn access_failed(err: &AccessError) {
    eprintln!("Access: {err}");
    if *err == AccessError::Denied {
        eprintln!(
            "Grant Full Disk Access to the app running Hermes in \
             System Settings > Privacy & Security > Full Disk Access."
        );
    }
}

fn take_snapshot(db: Option<PathBuf>, out: Option<PathBuf>) -> ExitCode {
    let Some(source) = db.or_else(source::default_chat_db) else {
        eprintln!("Could not find your home directory; pass --db <path>.");
        return ExitCode::FAILURE;
    };
    let Some(destination) = out
        .map(Destination::File)
        .or_else(|| snapshot::default_folder().map(Destination::Folder))
    else {
        eprintln!("Could not find your home directory; pass --out <path>.");
        return ExitCode::FAILURE;
    };
    println!("Messages database: {}", source.display());

    let show_progress = stderr().is_terminal();
    let result = snapshot::create(&source, &destination, |now| {
        if show_progress {
            let percent = now.copied_bytes * 100 / now.total_bytes.max(1);
            eprint!("\rCopying: {percent}%");
            if now.copied_bytes == now.total_bytes {
                eprintln!("\nChecking the copy...");
            }
        }
    });
    match result {
        Ok(made) => {
            println!("Snapshot: {}", made.path.display());
            println!("Size: {}", format_file_size(made.source_size_bytes));
            if !made.excluded_from_backups {
                eprintln!("Warning: could not exclude the snapshot from Time Machine.");
            }
            println!("This is an unencrypted copy of your messages. Delete it when you're done.");
            ExitCode::SUCCESS
        }
        Err(SnapshotError::Access(err)) => {
            access_failed(&err);
            ExitCode::FAILURE
        }
        Err(err) => {
            eprintln!("Could not make a snapshot: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run_ingest(folder: &Path, input: &Input, mac: &Mac, attachment_root: Option<&str>) -> ExitCode {
    let mut archive = match Archive::open(folder) {
        Ok(archive) => archive,
        Err(err) => {
            eprintln!("Could not open the archive: {err}");
            return ExitCode::FAILURE;
        }
    };
    println!("Archive: {}", archive.folder().display());
    if !archive.is_private() {
        eprintln!("Warning: other users of this Mac may be able to read this folder.");
    }
    match mac {
        Mac::Named(name) => println!("Messages from: {name}"),
        Mac::This => println!("Messages from: this Mac"),
    }

    let show_progress = stderr().is_terminal();
    let mut last = None;
    let result = ingest::run(&mut archive, input, mac, attachment_root, |now| {
        if show_progress {
            show(now, &mut last);
        }
    });
    if last.is_some() {
        eprintln!();
    }
    match result {
        Ok(report) => {
            summarize(&report);
            ExitCode::SUCCESS
        }
        Err(err) => {
            let cause = match &err {
                IngestError::AfterSnapshot { err, .. } => err,
                err => err,
            };
            match cause {
                IngestError::Access(err) => access_failed(err),
                IngestError::Files(err) => eprintln!(
                    "Your messages were saved, but not every attachment file: {err}\n\
                     Run it again to continue from here."
                ),
                err => eprintln!("Nothing was saved: {err}"),
            }
            if let IngestError::UnknownMac = cause {
                match input {
                    Input::Live(db) => eprintln!(
                        "Give it a name with --db '{}' --source-name <name>.",
                        db.display()
                    ),
                    Input::Snapshot(_) => eprintln!("Give it a name with --source-name <name>."),
                }
            }
            if let IngestError::AfterSnapshot {
                path,
                excluded_from_backups,
                ..
            } = &err
            {
                eprintln!(
                    "The snapshot, an unencrypted copy of your messages, is still at {}. \
                     The next successful run deletes it.",
                    path.display()
                );
                if !excluded_from_backups {
                    warn_backed_up();
                }
            }
            ExitCode::FAILURE
        }
    }
}

/// Redraw the progress line, starting a new one for each stage.
fn show(now: Progress, last: &mut Option<(Stage, u64)>) {
    let percent = now.done * 100 / now.total.max(1);
    if *last == Some((now.stage, percent)) {
        return;
    }
    if last.is_some_and(|(stage, _)| stage != now.stage) {
        eprintln!();
    }
    *last = Some((now.stage, percent));
    let stage = match now.stage {
        Stage::Snapshot => "Copying the Messages database",
        Stage::Attachments => "Reading attachments",
        Stage::Messages => "Saving messages",
        Stage::Conversations => "Grouping conversations",
        Stage::Files => "Copying attachment files",
    };
    match now.stage {
        Stage::Snapshot | Stage::Messages | Stage::Files => eprint!("\r{stage}: {percent}%"),
        _ => eprint!("\r{stage}..."),
    }
}

fn warn_backed_up() {
    eprintln!(
        "Warning: could not exclude the snapshot from Time Machine, so a backup may have a copy."
    );
}

/// Counts and column names only: this may end up in a bug report.
fn summarize(report: &Report) {
    println!(
        "Messages: {} ({} new, {} changed)",
        report.messages_seen, report.messages_new, report.messages_changed
    );
    if let (Some(first), Some(last)) = (report.first_message_ms, report.last_message_ms) {
        println!(
            "  from {} to {}",
            ingest::format_day(first),
            ingest::format_day(last)
        );
    }
    println!("Conversations: {}", report.conversations);
    println!(
        "Attachments: {}, with {} files in the archive ({} copied now, {})",
        report.attachments_seen,
        report.attachments_stored,
        report.files_copied,
        source::format_file_size(report.bytes_copied)
    );
    for (what, reasons) in [
        (
            "No file found (may be in iCloud, or expired)",
            &report.attachments_missing,
        ),
        ("Could not be read", &report.attachments_unreadable),
    ] {
        if !reasons.is_empty() {
            println!("{what}:");
            for (why, count) in reasons {
                println!("  {why}: {count}");
            }
        }
    }
    if !report.problems.is_empty() {
        println!("Not fully understood:");
        for (why, count) in &report.problems {
            println!("  {why}: {count}");
        }
    }
    for (what, columns) in [
        ("Columns Hermes doesn't know", &report.shape.unknown_columns),
        ("Columns this database lacks", &report.shape.missing_columns),
    ] {
        if !columns.is_empty() {
            println!("{what}: {}", columns.join(", "));
        }
    }
    if report.outdated {
        println!("The archive already has a newer copy, so this one only added to it.");
    }
    if report.snapshot_backed_up {
        warn_backed_up();
    }
    if let Some(path) = &report.leftover_snapshot {
        eprintln!(
            "Warning: could not delete the snapshot at {}. It is an unencrypted copy of your messages.",
            path.display()
        );
    }
    println!(
        "{} Your iPhone or iCloud may have more, so don't delete anything yet.",
        if report.attachments_unreadable.is_empty() {
            "Everything readable was copied."
        } else {
            "Messages were copied, but not every attachment."
        }
    );
}

fn doctor(db: Option<PathBuf>, attachment_root: Option<String>) -> ExitCode {
    let Some(path) = db.or_else(source::default_chat_db) else {
        eprintln!("Could not find your home directory; pass --db <path>.");
        return ExitCode::FAILURE;
    };
    println!("Messages database: {}", path.display());

    let conn = match source::connect(&path) {
        Ok(conn) => conn,
        Err(err) => {
            access_failed(&err);
            return ExitCode::FAILURE;
        }
    };
    println!("Access: OK");

    match source::report(&conn, &path, attachment_root.as_deref()) {
        Ok(r) => {
            println!("Database size: {}", format_file_size(r.db_size_bytes));
            println!("Messages: {}", r.messages.total_messages);
            println!("  not in any chat: {}", r.messages.messages_without_chat);
            if let Some(n) = r.messages.recoverable_messages {
                println!("  recently deleted, recoverable: {n}");
            }
            println!("Handles: {}", r.handles.total_handles);
            println!("Attachments: {}", r.attachments.total_attachments);
            println!(
                "  referenced: {}, on disk: {}",
                format_file_size(r.attachments.total_bytes_referenced),
                format_file_size(r.attachments.total_bytes_on_disk)
            );
            println!(
                "  missing files: {} (no path: {}, file not found: {})",
                r.attachments.missing_files,
                r.attachments.no_path_provided,
                r.attachments.no_file_located()
            );
            ExitCode::SUCCESS
        }
        Err(why) => {
            eprintln!("Could not summarize the database: {why}");
            ExitCode::FAILURE
        }
    }
}
