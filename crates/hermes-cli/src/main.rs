use std::{path::PathBuf, process::ExitCode};

use clap::{Parser, Subcommand};
use hermes_core::source::{self, AccessError, format_file_size};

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
}

fn main() -> ExitCode {
    match Cli::parse().command {
        Command::Doctor {
            db,
            attachment_root,
        } => doctor(db, attachment_root),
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
        Err(AccessError::Missing) => {
            eprintln!("Access: not found");
            return ExitCode::FAILURE;
        }
        Err(AccessError::Denied) => {
            eprintln!("Access: denied");
            eprintln!(
                "Grant Full Disk Access to the app running Hermes in \
                 System Settings > Privacy & Security > Full Disk Access."
            );
            return ExitCode::FAILURE;
        }
        Err(AccessError::Unusable(why)) => {
            eprintln!("Access: unusable\n{why}");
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
