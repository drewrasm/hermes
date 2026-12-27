use std::{
    io::{self, IsTerminal, Write, stderr, stdout},
    path::{Path, PathBuf},
    process::ExitCode,
};

use clap::{Args, Parser, Subcommand};
use hermes_core::{
    archive::Archive,
    ingest::{self, IngestError, Input, Mac, Progress, Report, Stage},
    read::{Conversation, Kind, PreviewContent, Reader, Section, Sender},
    snapshot::{self, Destination, SnapshotError},
    source::{self, AccessError, format_file_size},
    verify::{self, Verdict},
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
        #[command(flatten)]
        from: From,
        /// Copy of the Messages folder to take attachment files from, if the
        /// messages are from another Mac: the folder with Attachments in it
        #[arg(long)]
        attachment_root: Option<String>,
    },
    /// Check that everything in Messages on this Mac is in a Hermes archive.
    ///
    /// Changes nothing in the archive unless you pass --repair. Reads every attachment file, so it can take a
    /// while. Fails if anything on this Mac is missing from the archive or
    /// different.
    Verify {
        /// Folder of the archive
        #[arg(long)]
        archive: PathBuf,
        #[command(flatten)]
        from: From,
        /// Put back damaged or deleted files in the archive, if the original is
        /// still on this Mac and is exactly what was saved
        #[arg(long)]
        repair: bool,
        /// Copy of the Messages folder to compare attachment files with, if the
        /// messages are from another Mac: the folder with Attachments in it
        #[arg(long)]
        attachment_root: Option<String>,
    },
    /// Show what is in an archive. Prints your real messages.
    Query {
        #[command(subcommand)]
        what: Query,
    },
}

#[derive(Subcommand)]
enum Query {
    /// List conversations, newest first: id, date, messages, name, last message.
    Conversations {
        /// The archive's folder
        #[arg(long)]
        archive: PathBuf,
        /// List junk instead of everything else
        #[arg(long)]
        junk: bool,
    },
}

/// Where to read messages from.
#[derive(Args)]
struct From {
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
}

impl From {
    fn resolve(self) -> Option<(Input, Mac)> {
        let input = match self.snapshot {
            Some(snapshot) => Input::Snapshot(snapshot),
            None => Input::Live(self.db.or_else(source::default_chat_db)?),
        };
        Some((input, self.source_name.map_or(Mac::This, Mac::Named)))
    }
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
            from,
            attachment_root,
        } => match from.resolve() {
            Some((input, mac)) => run_ingest(&archive, &input, &mac, attachment_root.as_deref()),
            None => no_home(),
        },
        Command::Verify {
            archive,
            from,
            repair,
            attachment_root,
        } => match from.resolve() {
            Some((input, mac)) => {
                run_verify(&archive, &input, &mac, attachment_root.as_deref(), repair)
            }
            None => no_home(),
        },
        Command::Query {
            what: Query::Conversations { archive, junk },
        } => list_conversations(&archive, junk),
    }
}

fn list_conversations(folder: &Path, junk: bool) -> ExitCode {
    let section = if junk { Section::Junk } else { Section::Main };
    let found = Reader::open(folder).and_then(|reader| reader.conversations(section));
    let list = match found {
        Ok(list) => list,
        Err(err) => {
            eprintln!("Could not read the archive: {err}");
            return ExitCode::FAILURE;
        }
    };
    if list.is_empty() {
        eprintln!("No conversations.");
    }
    let mut out = stdout().lock();
    // Such as `| head`, which closes the pipe when it has seen enough.
    match list
        .iter()
        .try_for_each(|c| print_conversation(&mut out, c))
    {
        Err(err) if err.kind() != io::ErrorKind::BrokenPipe => {
            eprintln!("Could not print the list: {err}");
            ExitCode::FAILURE
        }
        _ => ExitCode::SUCCESS,
    }
}

fn print_conversation(out: &mut impl Write, c: &Conversation) -> io::Result<()> {
    let day = c.last_message_at_ms.map_or("-".into(), ingest::format_day);
    write!(out, "{:>5}  {day:>11}  {:>6}  ", c.id, c.message_count)?;
    write!(out, "{}", printable(&c.title))?;
    if c.kind == Kind::UnknownSender {
        write!(out, " [unknown sender]")?;
    }
    if let Some(preview) = &c.preview {
        let content = match &preview.content {
            PreviewContent::Text(text) => text,
            PreviewContent::Photo => "Photo",
            PreviewContent::Video => "Video",
            PreviewContent::VoiceNote => "Voice note",
            PreviewContent::Audio => "Audio",
            PreviewContent::Sticker => "Sticker",
            PreviewContent::File(name) => name.as_deref().unwrap_or("File"),
            PreviewContent::App => "Special message",
            PreviewContent::Unsent => "Unsent message",
            PreviewContent::Unknown => "A message Hermes can't show yet",
        };
        let sender = match &preview.sender {
            Sender::Me => "You: ".into(),
            // In a conversation with one person, it's clear who.
            Sender::Person(person) if c.is_group => format!("{}: ", person.label()),
            Sender::Person(_) | Sender::Unknown => String::new(),
        };
        write!(out, " | {}", printable(&format!("{sender}{content}")))?;
    }
    writeln!(out)
}

/// Other people wrote this. Don't let it control the terminal.
fn printable(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect()
}

fn no_home() -> ExitCode {
    eprintln!("Could not find your home directory; pass --db <path>.");
    ExitCode::FAILURE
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
    introduce(&archive, mac);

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
                ask_for_name(input);
            }
            if let IngestError::AfterSnapshot {
                path,
                excluded_from_backups,
                ..
            } = &err
            {
                if let Some(path) = path {
                    eprintln!(
                        "The snapshot, an unencrypted copy of your messages, is still at {}. \
                         The next successful run deletes it.",
                        path.display()
                    );
                }
                if !excluded_from_backups {
                    warn_backed_up();
                }
            }
            ExitCode::FAILURE
        }
    }
}

fn introduce(archive: &Archive, mac: &Mac) {
    println!("Archive: {}", archive.folder().display());
    if !archive.is_private() {
        eprintln!("Warning: other users of this Mac may be able to read this folder.");
    }
    match mac {
        Mac::Named(name) => println!("Messages from: {name}"),
        Mac::This => println!("Messages from: this Mac"),
    }
}

fn ask_for_name(input: &Input) {
    match input {
        Input::Live(db) => eprintln!(
            "Give it a name with --db '{}' --source-name <name>.",
            db.display()
        ),
        Input::Snapshot(_) => eprintln!("Give it a name with --source-name <name>."),
    }
}

fn warn_leftover(path: &Path) {
    eprintln!(
        "Warning: could not delete the snapshot at {}. It is an unencrypted copy of your messages.",
        path.display()
    );
}

fn run_verify(
    folder: &Path,
    input: &Input,
    mac: &Mac,
    attachment_root: Option<&str>,
    repair: bool,
) -> ExitCode {
    let archive = match Archive::open_to_read(folder) {
        Ok(archive) => archive,
        Err(err) => {
            eprintln!("Could not open the archive: {err}");
            return ExitCode::FAILURE;
        }
    };
    introduce(&archive, mac);

    let show_progress = stderr().is_terminal();
    let mut last = None;
    let result = verify::run(&archive, input, mac, attachment_root, repair, |now| {
        if show_progress {
            show(now, &mut last);
        }
    });
    if last.is_some() {
        eprintln!();
    }
    match result {
        Ok(report) => {
            summarize_verify(&report, repair);
            match report.verdict() {
                Verdict::Verified | Verdict::FilesMissing => ExitCode::SUCCESS,
                Verdict::NotVerified => ExitCode::FAILURE,
            }
        }
        Err(err) => {
            let cause = match &err {
                IngestError::AfterSnapshot { err, .. } => err,
                err => err,
            };
            match cause {
                IngestError::Access(err) => access_failed(err),
                IngestError::NeverIngested => {
                    eprintln!("Nothing to check: {cause}. Run `hermes ingest` first.");
                }
                err => eprintln!("Could not check the archive: {err}"),
            }
            if let IngestError::UnknownMac = cause {
                ask_for_name(input);
            }
            if let IngestError::AfterSnapshot {
                path,
                excluded_from_backups,
                ..
            } = &err
            {
                if let Some(path) = path {
                    warn_leftover(path);
                }
                if !excluded_from_backups {
                    warn_backed_up();
                }
            }
            ExitCode::FAILURE
        }
    }
}

/// Counts and column names only: this may end up in a bug report.
fn summarize_verify(report: &verify::Report, repair: bool) {
    for (name, counts) in [
        ("Messages and reactions", &report.messages),
        ("Chats", &report.chats),
        ("Attachment records", &report.attachments),
    ] {
        println!("{name} checked: {}", counts.seen);
        for (what, count) in [
            ("not ingested yet", counts.not_ingested),
            ("MISSING from the archive", counts.missing),
            ("changed since the last ingest", counts.changed),
            ("WRONG in the archive", counts.wrong),
            ("without an ID, so they can't be saved", counts.no_guid),
            ("kept in a better or newer version", counts.kept),
            ("removed because they were unsent", counts.unsent),
            ("saved, but not fully understood", counts.not_understood),
        ] {
            if count > 0 {
                println!("  {what}: {count}");
            }
        }
        if !counts.differences.is_empty() {
            println!("  what differs:");
            for (what, count) in &counts.differences {
                println!("    {what}: {count}");
            }
        }
    }
    summarize_files(&report.files);
    if report.snapshot_backed_up {
        warn_backed_up();
    }
    if let Some(path) = &report.leftover_snapshot {
        warn_leftover(path);
    }
    let elsewhere = "Your iPhone or iCloud may have more, so don't delete anything yet.";
    match report.verdict() {
        Verdict::Verified => {
            println!("Verified: everything in Messages on this Mac is in the archive. {elsewhere}");
        }
        Verdict::FilesMissing => println!(
            "Verified, with files missing from this Mac: everything that is here is in the \
             archive, but {} attachments have no file here. They may be in iCloud, or expired. \
             {elsewhere}",
            report.files.missing.values().sum::<u64>()
        ),
        Verdict::NotVerified => {
            println!("Not verified. Run `hermes ingest` again, then verify.");
            if report.is_unexplained() {
                println!("If it still says missing or wrong, that is a bug in Hermes.");
            }
            if !report.files.damaged.is_empty() {
                println!(
                    "{}",
                    if repair {
                        "Some damaged files could not be put back: that needs the same original on this Mac."
                    } else {
                        "Ingest does not fix damaged files. Try `hermes verify --repair`."
                    }
                );
            }
            if report.files.different > 0 {
                println!("Hermes keeps its own copy where the original differs.");
            }
        }
    }
}

fn summarize_files(files: &verify::FileCounts) {
    println!("Files in the archive checked: {}", files.archived);
    for (why, count) in &files.damaged {
        println!("  DAMAGED, {why}: {count}");
    }
    if files.repaired > 0 {
        println!("  repaired: {}", files.repaired);
    }
    for (why, count) in &files.not_repaired {
        println!("  repair failed, {why}: {count}");
    }
    println!(
        "Originals on this Mac that match the archive: {}",
        files.matching
    );
    for (what, count) in [
        ("only in the archive now", files.only_archived),
        ("replaced by a newer one in the archive", files.superseded),
        ("not copied yet", files.not_copied),
        ("grown since they were copied", files.grown),
        ("DIFFERENT from the archive's copy", files.different),
    ] {
        if count > 0 {
            println!("  {what}: {count}");
        }
    }
    for (what, reasons) in [
        ("No file on this Mac", &files.missing),
        ("Could not be read", &files.unreadable),
    ] {
        if !reasons.is_empty() {
            println!("{what}:");
            for (why, count) in reasons {
                println!("  {why}: {count}");
            }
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
        Stage::Checking => "Checking messages",
        Stage::CheckingFiles => "Checking attachment files",
    };
    match now.stage {
        Stage::Snapshot
        | Stage::Messages
        | Stage::Files
        | Stage::Checking
        | Stage::CheckingFiles => {
            eprint!("\r{stage}: {percent}%")
        }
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
        warn_leftover(path);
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
