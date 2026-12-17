use std::{path::PathBuf, process::ExitCode};

use clap::{Parser, Subcommand};
use hermes_core::source::{self, Access};

/// Hermes: a private, local archive of your iMessages.
#[derive(Parser)]
#[command(name = "hermes", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Check that Hermes can read the Messages database.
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
        Access::Readable => {
            println!("Access: OK");
            ExitCode::SUCCESS
        }
        Access::Missing => {
            println!("Access: not found");
            ExitCode::FAILURE
        }
        Access::Denied => {
            println!("Access: denied");
            println!(
                "Grant Full Disk Access to the app running Hermes in \
                 System Settings > Privacy & Security > Full Disk Access."
            );
            ExitCode::FAILURE
        }
        Access::Other(why) => {
            println!("Access: failed ({why})");
            ExitCode::FAILURE
        }
    }
}
