mod health;

use std::{
    io::{self, IsTerminal, Write, stderr, stdin, stdout},
    path::{Path, PathBuf},
    process::ExitCode,
};

use clap::{Args, Parser, Subcommand, ValueEnum};
use hermes_core::{
    archive::Archive,
    contacts,
    ingest::{self, IngestError, Input, Mac, Progress, Report, Stage},
    iphone::{self, BackupError, BackupInfo, Unlocked},
    read::{
        self, By, Conversation, Event, File, FileKind, FileState, Filters, Has, Hit, Kind, Message,
        MessageKind, Page, Part, PartKind, Person, Piece, Place, PreviewContent, ReactionKind,
        Reader, Results, Run, Search, Section, Sender, Sort, Start, StickerSource, Tab, Words,
    },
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
        /// Read the newest iPhone backup on this Mac instead of its own
        /// messages. Asks for the backup password, which is never saved
        #[arg(long, conflicts_with_all = ["input", "source_name", "attachment_root"])]
        iphone: bool,
        /// Folder of the backup to read, such as a copy you made, instead of the
        /// newest one on this Mac
        #[arg(long, requires = "iphone")]
        backup: Option<PathBuf>,
        /// Copy of the Messages folder to take attachment files from, if the
        /// messages are from another Mac: the folder with Attachments in it
        #[arg(long)]
        attachment_root: Option<String>,
    },
    /// Check that everything in Messages on this Mac is in a Hermes archive.
    ///
    /// Changes no messages or files in the archive unless you pass --repair. It
    /// only saves its result, for `hermes query health`. Reads every attachment
    /// file, so it can take a while. Fails if anything on this Mac is missing from the archive or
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
    /// Show the messages in a conversation, oldest first: id, time, sender, text.
    #[command(group(clap::ArgGroup::new("place").required(true)))]
    Messages {
        /// The archive's folder
        #[arg(long)]
        archive: PathBuf,
        /// A conversation's id, from `hermes query conversations`
        #[arg(long, group = "place")]
        conversation: Option<i64>,
        /// Messages that belong to no conversation
        #[arg(long, group = "place")]
        no_conversation: bool,
        #[command(flatten)]
        start: StartArgs,
        /// How many messages to show
        #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u16).range(1..))]
        limit: u16,
    },
    /// Show how the archive is doing: when each device was last saved, what was
    /// added, the space used, and problems. Counts only, without --files.
    Health {
        /// The archive's folder
        #[arg(long)]
        archive: PathBuf,
        /// List the files that are not in the archive instead: date, kind, name,
        /// conversation, why
        #[arg(long)]
        files: bool,
    },
    /// Find messages, people and groups.
    Search(SearchArgs),
}

#[derive(Args)]
struct SearchArgs {
    /// What to look for. The last word can be unfinished. Put words in quotes
    /// to find them side by side: '"lake house"'
    text: Vec<String>,
    /// Folder of the archive
    #[arg(long)]
    archive: PathBuf,
    /// Only messages from `me`, or from the person with this id (from
    /// `--tab people`)
    #[arg(long, value_parser = parse_by)]
    from: Option<By>,
    /// Only this conversation, by its id in `hermes query conversations`
    #[arg(long)]
    conversation: Option<i64>,
    /// Only from this day on, like 2024-05-31
    #[arg(long, value_parser = parse_day)]
    since: Option<i64>,
    /// Only up to and including this day
    #[arg(long, value_parser = parse_last_day)]
    until: Option<i64>,
    /// Only messages with one of these. A video counts as a photo
    #[arg(long, value_enum)]
    has: Option<HasArg>,
    /// Show only one kind of result
    #[arg(long, value_enum, default_value_t = TabArg::All)]
    tab: TabArg,
    /// Show the newest first, not the best match
    #[arg(long)]
    newest: bool,
    /// Search junk too
    #[arg(long)]
    junk: bool,
    /// How many conversations to show
    #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u16).range(1..))]
    conversations: u16,
    /// How many results to show from each conversation
    #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u16).range(1..))]
    each: u16,
}

#[derive(Clone, Copy, ValueEnum)]
enum HasArg {
    Photo,
    Link,
    File,
}

#[derive(Clone, Copy, ValueEnum)]
enum TabArg {
    All,
    Messages,
    Photos,
    Links,
    People,
}

impl SearchArgs {
    fn resolve(&self) -> Search {
        Search {
            text: self.text.join(" "),
            filters: Filters {
                by: self.from,
                place: self.conversation.map(Place::Conversation),
                from_ms: self.since,
                until_ms: self.until,
                has: self.has.map(|has| match has {
                    HasArg::Photo => Has::Photo,
                    HasArg::Link => Has::Link,
                    HasArg::File => Has::File,
                }),
            },
            tab: match self.tab {
                TabArg::All => Tab::All,
                TabArg::Messages => Tab::Messages,
                TabArg::Photos => Tab::Photos,
                TabArg::Links => Tab::Links,
                TabArg::People => Tab::People,
            },
            sort: if self.newest {
                Sort::Newest
            } else {
                Sort::BestMatch
            },
            with_junk: self.junk,
            conversations: self.conversations.into(),
            each: self.each.into(),
        }
    }
}

fn parse_by(by: &str) -> Result<By, &'static str> {
    match by {
        "me" => Ok(By::Me),
        id => id
            .parse()
            .map(By::Person)
            .map_err(|_| "expected `me` or a person's id"),
    }
}

/// Which messages to show. Without any of these, the latest.
#[derive(Args)]
#[group(multiple = false)]
struct StartArgs {
    /// Those before the message with this id
    #[arg(long)]
    before: Option<i64>,
    /// Those after the message with this id
    #[arg(long)]
    after: Option<i64>,
    /// The message with this id, and those around it
    #[arg(long)]
    around: Option<i64>,
    /// Those from this day on, like 2024-05-31
    #[arg(long, value_parser = parse_day)]
    date: Option<i64>,
}

impl StartArgs {
    fn resolve(&self) -> Start {
        let before = self.before.map(Start::Before);
        before
            .or(self.after.map(Start::After))
            .or(self.around.map(Start::Around))
            .or(self.date.map(Start::Date))
            .unwrap_or(Start::Latest)
    }
}

fn parse_day(day: &str) -> Result<i64, &'static str> {
    read::start_of_day(day).ok_or("expected a date like 2024-05-31")
}

fn parse_last_day(day: &str) -> Result<i64, &'static str> {
    read::end_of_day(day).ok_or("expected a date like 2024-05-31")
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
            iphone: true,
            backup,
            ..
        } => ingest_iphone(&archive, backup),
        Command::Ingest {
            archive,
            from,
            attachment_root,
            ..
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
        Command::Query {
            what: Query::Health { archive, files },
        } => health::show(&archive, files),
        Command::Query {
            what:
                Query::Messages {
                    archive,
                    conversation,
                    start,
                    limit,
                    ..
                },
        } => {
            let place = conversation.map_or(Place::NoConversation, Place::Conversation);
            list_messages(&archive, place, start.resolve(), limit.into())
        }
        Command::Query {
            what: Query::Search(args),
        } => search(&args.archive, &args.resolve()),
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
    printed(
        list.iter()
            .try_for_each(|c| print_conversation(&mut out, c)),
    )
}

fn search(folder: &Path, search: &Search) -> ExitCode {
    let results = match Reader::open(folder).and_then(|reader| reader.search(search)) {
        Ok(results) => results,
        Err(err) => {
            eprintln!("Could not read the archive: {err}");
            return ExitCode::FAILURE;
        }
    };
    let counts = results.counts;
    eprintln!(
        "{} found: {} messages, {} photos, {} links, {} people and groups",
        counts.all(),
        counts.messages,
        counts.photos,
        counts.links,
        counts.people
    );
    if results.left_out_junk > 0 {
        eprintln!("Also {} in junk (see --junk)", results.left_out_junk);
    }
    printed(print_results(&mut stdout().lock(), search.tab, &results))
}

fn print_results(out: &mut impl Write, tab: Tab, results: &Results) -> io::Result<()> {
    if matches!(tab, Tab::All | Tab::People) {
        for person in &results.people {
            let addresses = person.addresses.join(", ");
            let line = format!("person {}  {} ({addresses})", person.id, person.label());
            writeln!(out, "{}", printable(&line))?;
        }
        for group in &results.named_groups {
            write!(out, "conversation ")?;
            print_conversation(out, group)?;
        }
    }
    for group in &results.groups {
        let title = match &group.conversation {
            Some(c) => format!("{} (conversation {})", c.title, c.id),
            None => "No conversation".into(),
        };
        writeln!(out, "\n{}: {} found", printable(&title), group.hit_count)?;
        for hit in &group.hits {
            print_hit(out, group.conversation.as_ref(), hit)?;
        }
    }
    let more = results.conversation_count - results.groups.len() as u64;
    if more > 0 {
        writeln!(out, "\nAlso in {more} more conversations")?;
    }
    Ok(())
}

fn print_hit(out: &mut impl Write, place: Option<&Conversation>, hit: &Hit) -> io::Result<()> {
    let sender = match (&hit.sender, place) {
        (Sender::Person(person), Some(place)) => place.label(person).into(),
        (sender, _) => name(sender),
    };
    let mut what = Vec::new();
    if !hit.text.is_empty() {
        what.push(highlighted(&hit.text));
    }
    if let Some(found) = &hit.file {
        what.push(format!("<file: {}>", highlighted(&found.name)));
    }
    if let Some(found) = &hit.link {
        what.push(format!(
            "<{} {}>",
            found.link.url,
            highlighted(&found.title)
        ));
    }
    if what.is_empty() {
        what.push(describe_content(&hit.content).into());
    }
    let time = ingest::format_time(hit.sent_at_ms);
    let line = format!("{sender}: {}", what.join(" "));
    writeln!(out, "{:>7}  {time}  {}", hit.message_id, printable(&line))
}

fn highlighted(pieces: &[Piece]) -> String {
    pieces
        .iter()
        .map(|piece| match piece.is_match {
            true => format!("[{}]", piece.text),
            false => piece.text.clone(),
        })
        .collect()
}

fn printed(result: io::Result<()>) -> ExitCode {
    match result {
        // Such as `| head`, which closes the pipe when it has seen enough.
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
        let content = describe_content(&preview.content);
        let sender = match &preview.sender {
            Sender::Me => "You: ".into(),
            // In a conversation with one person, it's clear who.
            Sender::Person(person) if c.is_group => format!("{}: ", c.label(person)),
            Sender::Person(_) | Sender::Unknown => String::new(),
        };
        write!(out, " | {}", printable(&format!("{sender}{content}")))?;
    }
    writeln!(out)
}

fn describe_content(content: &PreviewContent) -> &str {
    match content {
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
    }
}

fn list_messages(folder: &Path, place: Place, start: Start, limit: usize) -> ExitCode {
    let found = Reader::open(folder).and_then(|reader| reader.messages(place, start, limit));
    let page = match found {
        Ok(Some(page)) => page,
        Ok(None) => {
            eprintln!("There is no such conversation, or the message isn't in it.");
            return ExitCode::FAILURE;
        }
        Err(err) => {
            eprintln!("Could not read the archive: {err}");
            return ExitCode::FAILURE;
        }
    };
    if page.messages.is_empty() {
        eprintln!("No messages.");
    }
    printed(print_page(&mut stdout().lock(), &page))
}

fn print_page(out: &mut impl Write, page: &Page) -> io::Result<()> {
    let (first, last) = (page.messages.first(), page.messages.last());
    if let Some(first) = first.filter(|_| page.has_older) {
        writeln!(out, "(older: --before {})", first.id)?;
    }
    for message in &page.messages {
        print_message(out, message)?;
    }
    if let Some(last) = last.filter(|_| page.has_newer) {
        writeln!(out, "(newer: --after {})", last.id)?;
    }
    Ok(())
}

fn print_message(out: &mut impl Write, m: &Message) -> io::Result<()> {
    let time = ingest::format_time(m.sent_at_ms);
    write!(out, "{:>7}  {time:>17}  {}", m.id, name(&m.sender))?;
    if m.is_recently_deleted {
        write!(out, " [recently deleted in Messages]")?;
    }
    if m.is_failed {
        write!(out, " [not delivered]")?;
    }
    if let Some(effect) = &m.effect {
        write!(out, " [sent with {}]", printable(effect).replace('_', " "))?;
    }
    match m.kind {
        MessageKind::Message => writeln!(out)?,
        MessageKind::Event => {
            let what = m.event.as_ref().map(describe_event);
            let what = what.as_deref();
            writeln!(out, " {}", what.unwrap_or("did something in the chat"))?;
            for file in m.other_files.iter().filter(|file| !file.is_hidden) {
                writeln!(out, "{:28}{}", "", printable(&describe_file(file)))?;
            }
            return Ok(());
        }
        MessageKind::Unknown => return writeln!(out, ": [something Hermes can't show yet]"),
    }
    let mut line = |text: &str| writeln!(out, "{:28}{}", "", printable(text));
    if let Some(reply) = &m.reply_to {
        match &reply.original {
            Some(quote) => line(&format!(
                "> {}: {}",
                name(&quote.sender),
                describe_content(&quote.content)
            ))?,
            None => line("> a message that isn't in the archive")?,
        }
    }
    if let Some(subject) = &m.subject {
        line(&format!("Subject: {subject}"))?;
    }
    for part in &m.parts {
        // The address is printed with its title below.
        let is_address = |text: &String| m.links.iter().any(|link| link.url == text.trim());
        let has_emoji = part.runs.iter().any(|run| matches!(run, Run::Emoji(_)));
        let with_text = has_emoji || !part.text.as_ref().is_some_and(is_address);
        print_part(&mut line, part, with_text)?;
    }
    let mut others = m
        .other_files
        .iter()
        .filter(|file| !file.is_hidden)
        .peekable();
    let lacks_file = |part: &Part| part.kind == PartKind::File && part.files.is_empty();
    if others.peek().is_none() && m.parts.iter().any(lacks_file) {
        line("[a file that isn't in the archive]")?;
    }
    for file in others {
        line(&describe_file(file))?;
    }
    for link in &m.links {
        let title = link.title.as_deref().unwrap_or("Link");
        line(&format!("[{title}: {}]", link.url))?;
    }
    Ok(())
}

fn print_part(
    line: &mut impl FnMut(&str) -> io::Result<()>,
    part: &Part,
    with_text: bool,
) -> io::Result<()> {
    for file in part.files.iter().filter(|file| !file.is_hidden) {
        line(&describe_file(file))?;
    }
    if with_text {
        let text = match &part.runs[..] {
            [] => part.text.clone().unwrap_or_default(),
            runs => runs.iter().map(describe_run).collect(),
        };
        for text in text.lines() {
            line(text)?;
        }
    }
    for run in &part.runs {
        if let Run::Text(words) = run
            && let Some(look) = describe_look(words)
        {
            line(&format!("  \"{}\": {look}", words.text.trim()))?;
        }
    }
    match part.kind {
        PartKind::Text | PartKind::File | PartKind::Link => {}
        PartKind::App => line("[special message]")?,
        PartKind::Unsent => line("[unsent]")?,
        PartKind::Unknown => line("[a message Hermes can't show yet]")?,
    }
    for revision in &part.revisions {
        line(&format!("  before editing: {}", revision.text))?;
    }
    for reaction in &part.reactions {
        let what = match &reaction.kind {
            ReactionKind::Loved => "loved this",
            ReactionKind::Liked => "liked this",
            ReactionKind::Disliked => "disliked this",
            ReactionKind::Laughed => "laughed at this",
            ReactionKind::Emphasized => "emphasized this",
            ReactionKind::Questioned => "questioned this",
            ReactionKind::Emoji(emoji) => emoji.as_deref().unwrap_or("reacted with an emoji"),
            ReactionKind::Sticker(_) => "reacted with a sticker",
        };
        line(&format!("  {} {what}", name(&reaction.sender)))?;
    }
    for sticker in &part.stickers {
        let sender = name(&sticker.sender);
        let file = sticker.file.as_ref().map(describe_file);
        let file = file.as_deref().unwrap_or("[Sticker]");
        line(&format!("  {sender} placed {file}"))?;
    }
    match part.reply_count {
        0 => Ok(()),
        1 => line("  1 reply"),
        count => line(&format!("  {count} replies")),
    }
}

fn describe_event(event: &Event) -> String {
    match event {
        Event::Added(who) => format!("added {}", name(who)),
        Event::Removed(who) => format!("removed {}", name(who)),
        Event::Left => "left the conversation".into(),
        Event::Renamed(Some(new)) => format!("named the conversation {}", printable(new)),
        Event::Renamed(None) => "removed the conversation's name".into(),
        Event::PhotoChanged => "changed the group photo".into(),
        Event::PhotoRemoved => "removed the group photo".into(),
        Event::BackgroundChanged => "changed the chat background".into(),
        Event::BackgroundRemoved => "removed the chat background".into(),
        Event::NumberChanged => "changed their phone number".into(),
        Event::AudioKept => "kept an audio message".into(),
        Event::SharePlay => "used SharePlay".into(),
        Event::LocationStarted => "started sharing their location".into(),
        Event::LocationStopped => "stopped sharing their location".into(),
    }
}

fn describe_run(run: &Run) -> String {
    match run {
        Run::Text(words) => words.text.clone(),
        Run::Emoji(file) => {
            let what = file.as_ref().and_then(|file| file.description.as_deref());
            format!("[{}]", what.unwrap_or("custom emoji"))
        }
    }
}

/// How words look, if they aren't plain.
fn describe_look(words: &Words) -> Option<String> {
    let mut look: Vec<String> = [
        (words.is_bold, "bold"),
        (words.is_italic, "italic"),
        (words.is_underlined, "underlined"),
        (words.is_struck, "crossed out"),
    ]
    .into_iter()
    .filter(|(is_so, _)| *is_so)
    .map(|(_, name)| name.to_owned())
    .collect();
    look.extend(
        words
            .animation
            .iter()
            .map(|name| format!("animated ({name})")),
    );
    look.extend(words.mention.iter().map(|mention| {
        let person = mention.person.as_ref().map(Person::label);
        format!("mentions {}", person.unwrap_or(&mention.address))
    }));
    // Most links are their own address.
    let link = words.link.iter().filter(|link| **link != words.text);
    look.extend(link.map(|link| format!("links to {link}")));
    (!look.is_empty()).then(|| look.join(", "))
}

fn describe_file(file: &File) -> String {
    let kind = match file.kind {
        FileKind::Photo => "Photo",
        FileKind::Video => "Video",
        FileKind::VoiceNote => "Voice note",
        FileKind::Audio => "Audio",
        FileKind::Sticker => "Sticker",
        FileKind::Other => "File",
    };
    let name = file.description.as_deref().or(file.name.as_deref());
    let mut name = name.unwrap_or("no name").to_owned();
    match &file.sticker_source {
        Some(StickerSource::Genmoji) => name.push_str(" (Genmoji)"),
        Some(StickerSource::Memoji) => name.push_str(" (Memoji)"),
        Some(StickerSource::Photo) => name.push_str(" (from a photo)"),
        Some(StickerSource::App(app)) => name.push_str(&format!(" ({app})")),
        None => {}
    }
    let (what, why) = match &file.state {
        FileState::Stored { size, .. } => {
            return format!("[{kind}: {name}, {}]", format_file_size(*size));
        }
        FileState::Missing(why) => ("missing", why),
        FileState::Unreadable(why) => ("unreadable", why),
    };
    let why = why.as_deref().unwrap_or("no reason known");
    format!("[{kind}: {name}, {what}: {why}]")
}

fn name(sender: &Sender) -> String {
    match sender {
        Sender::Me => "You".into(),
        Sender::Person(person) => printable(person.label()),
        Sender::Unknown => "Unknown".into(),
    }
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
        suggest_full_disk_access();
    }
}

fn suggest_full_disk_access() {
    eprintln!(
        "Grant Full Disk Access to the app running Hermes in \
         System Settings > Privacy & Security > Full Disk Access."
    );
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
    let mut archive = match open_archive(folder) {
        Ok(archive) => archive,
        Err(failed) => return failed,
    };
    introduce(&archive, mac_name(mac));
    let contacts = contacts::default_folder();
    let result = with_progress(|on_progress| {
        ingest::run(
            &mut archive,
            input,
            mac,
            attachment_root,
            contacts.as_deref(),
            on_progress,
        )
    });
    if let Err(IngestError::UnknownMac) = result {
        eprintln!("Nothing was saved: {}", IngestError::UnknownMac);
        ask_for_name(input);
        return ExitCode::FAILURE;
    }
    finish_ingest(result)
}

fn open_archive(folder: &Path) -> Result<Archive, ExitCode> {
    Archive::open(folder).map_err(|err| {
        eprintln!("Could not open the archive: {err}");
        ExitCode::FAILURE
    })
}

/// Run something, showing how far it is if someone is watching.
fn with_progress<T>(run: impl FnOnce(&mut dyn FnMut(Progress)) -> T) -> T {
    let show_progress = stderr().is_terminal();
    let mut last = None;
    let result = run(&mut |now| {
        if show_progress {
            show(now, &mut last);
        }
    });
    if last.is_some() {
        eprintln!();
    }
    result
}

fn ingest_iphone(folder: &Path, backup: Option<PathBuf>) -> ExitCode {
    let info = match backup {
        Some(folder) => iphone::read(&folder).map_err(|err| backup_failed(&err)),
        None => choose_backup(),
    };
    let info = match info {
        Ok(info) => info,
        Err(failed) => return failed,
    };
    println!("iPhone backup: {}", describe(&info));
    println!(
        "Connecting the iPhone can start a new backup that replaces this one, \
         so leave it disconnected until this is done."
    );
    let mut archive = match open_archive(folder) {
        Ok(archive) => archive,
        Err(failed) => return failed,
    };
    let backup = match unlock(&info) {
        Ok(backup) => backup,
        Err(failed) => return failed,
    };
    introduce(&archive, "this iPhone backup");
    let contacts = contacts::default_folder();
    finish_ingest(with_progress(|on_progress| {
        ingest::run_iphone(&mut archive, &backup, contacts.as_deref(), on_progress)
    }))
}

/// The newest backup on this Mac, or if it has backups of several devices, the
/// newest of the one the user picks.
fn choose_backup() -> Result<BackupInfo, ExitCode> {
    let Some(folder) = iphone::default_folder() else {
        eprintln!("Could not find your home directory; pass --backup <folder>.");
        return Err(ExitCode::FAILURE);
    };
    let mut found = iphone::find(&folder).map_err(|err| backup_failed(&err))?;
    for (why, count) in &found.skipped {
        eprintln!("Skipped {count} backup(s): {why}");
    }
    match found.newest.len() {
        0 => {
            eprintln!(
                "No iPhone backup found on this Mac. To make one, connect the iPhone, select it \
                 in Finder, choose \"Back up all of the data on your iPhone to this Mac\", and \
                 click Back Up Now."
            );
            return Err(ExitCode::FAILURE);
        }
        1 => return Ok(found.newest.remove(0)),
        _ => {}
    }
    println!("This Mac has backups of more than one device:");
    for (index, info) in found.newest.iter().enumerate() {
        println!("  {}. {}", index + 1, describe(info));
    }
    if !stdin().is_terminal() {
        eprintln!("Choose one with --backup <folder>.");
        return Err(ExitCode::FAILURE);
    }
    loop {
        print!("Which one? [1-{}] ", found.newest.len());
        let _ = stdout().flush();
        let mut answer = String::new();
        if !stdin().read_line(&mut answer).is_ok_and(|read| read > 0) {
            eprintln!("No backup chosen.");
            return Err(ExitCode::FAILURE);
        }
        match answer.trim().parse::<usize>() {
            Ok(chosen) if (1..=found.newest.len()).contains(&chosen) => {
                return Ok(found.newest.remove(chosen - 1));
            }
            _ => {}
        }
    }
}

fn describe(info: &BackupInfo) -> String {
    // Anyone could have named the device anything.
    let name = printable(&info.device_name);
    format!(
        "{}, iOS {}, made on {}{}",
        name.trim(),
        printable(&info.ios_version),
        ingest::format_day(info.made_at_ms),
        if info.encrypted {
            ""
        } else {
            ", not encrypted"
        }
    )
}

/// Ask for the password, if the backup has one. It is never saved.
fn unlock(info: &BackupInfo) -> Result<Unlocked, ExitCode> {
    if !info.encrypted {
        return iphone::unlock(info, None).map_err(|err| backup_failed(&err));
    }
    for _ in 0..3 {
        let prompt = "Backup password (not shown, never saved): ";
        let password = rpassword::prompt_password(prompt).map_err(|err| {
            eprintln!("Could not ask for the backup password: {err}");
            ExitCode::FAILURE
        })?;
        eprintln!("Unlocking the backup...");
        match iphone::unlock(info, Some(&password)) {
            Err(BackupError::WrongPassword) => eprintln!("That isn't this backup's password."),
            result => return result.map_err(|err| backup_failed(&err)),
        }
    }
    eprintln!(
        "It is the password chosen when backup encryption was turned on. It may differ from \
         your iPhone's passcode and Apple Account password."
    );
    Err(ExitCode::FAILURE)
}

fn backup_failed(err: &BackupError) -> ExitCode {
    eprintln!("Could not use the iPhone backup: {err}.");
    if let BackupError::Denied = err {
        suggest_full_disk_access();
    }
    ExitCode::FAILURE
}

fn finish_ingest(result: Result<Report, IngestError>) -> ExitCode {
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

fn introduce(archive: &Archive, from: &str) {
    println!("Archive: {}", archive.folder().display());
    if !archive.is_private() {
        eprintln!("Warning: other users of this Mac may be able to read this folder.");
    }
    println!("Messages from: {from}");
}

fn mac_name(mac: &Mac) -> &str {
    match mac {
        Mac::Named(name) => name,
        Mac::This => "this Mac",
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
    introduce(&archive, mac_name(mac));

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
    if report.not_recorded {
        eprintln!("Warning: this result could not be saved in the archive.");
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
        "People: {} ({} in Contacts)",
        report.people, report.people_in_contacts
    );
    if let Some(problem) = report.contacts_problem {
        eprintln!("Warning: names from Contacts were not updated: {problem}.");
    }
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
