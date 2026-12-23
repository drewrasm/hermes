use std::{
    io::{IsTerminal, stderr},
    path::PathBuf,
    process::ExitCode,
};

use clap::{Parser, Subcommand};
use hermes_core::{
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
}

fn main() -> ExitCode {
    match Cli::parse().command {
        Command::Doctor {
            db,
            attachment_root,
        } => doctor(db, attachment_root),
        Command::Snapshot { db, out } => take_snapshot(db, out),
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
