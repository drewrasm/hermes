//! Makes an archive to develop the app with:
//!
//! ```sh
//! cargo run -p hermes-core --features demo --example made-up-archive -- <new folder>
//! ```
//!
//! After the folder, you can say how many conversations and how many messages with
//! Mom to add, such as `5000 100000`.

use std::{
    env,
    error::Error,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

use hermes_core::demo::{Extra, create};

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args_os().skip(1);
    let folder = PathBuf::from(args.next().ok_or("say which new folder to make it in")?);
    let mut number = || match args.next() {
        Some(arg) => arg
            .to_str()
            .and_then(|arg| arg.parse().ok())
            .ok_or("not a number"),
        None => Ok(0),
    };
    let extra = Extra {
        conversations: number()?,
        messages: number()?,
    };
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as i64;
    let report = create(&folder, extra, now)?;
    println!(
        "Made {} with {} messages in {} conversations.",
        folder.display(),
        report.messages_new,
        report.conversations
    );
    Ok(())
}
