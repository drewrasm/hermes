use std::{path::PathBuf, process::ExitCode};

use clap::{Parser, Subcommand};
use hermes_core::source::{self, Access, format_file_size};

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
    },
}

fn main() -> ExitCode {
    match Cli::parse().command {
        Command::Doctor { db } => doctor(db),
    }
}

fn doctor(db: Option<PathBuf>) -> ExitCode {
    let Some(path) = db.or_else(source::default_chat_db) else {
        eprintln!("Could not find your home directory; pass --db <path>.");
        return ExitCode::FAILURE;
    };
    println!("Messages database: {}", path.display());

    match source::check_access(&path) {
        Access::Readable => println!("Access: OK"),
        Access::Missing => {
            println!("Access: not found");
            return ExitCode::FAILURE;
        }
        Access::Denied => {
            println!("Access: denied");
            println!(
                "Grant Full Disk Access to the app running Hermes in \
                 System Settings > Privacy & Security > Full Disk Access."
            );
            return ExitCode::FAILURE;
        }
        Access::Unusable(why) => {
            println!("Access: unusable\n{why}");
            return ExitCode::FAILURE;
        }
    }

    match source::report(&path) {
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
            println!("Could not summarize the database: {why}");
            ExitCode::FAILURE
        }
    }
}
