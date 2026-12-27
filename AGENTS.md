# Agent guide

Hermes is a Mac app that keeps a private, local copy of a user's iMessages. Rust backend, UI later.

## Before you start

1. Read `GLOSSARY.md`: terms, how things work today, and why decisions were made.
2. Find your issue on the [project board](https://github.com/users/drewrasm/projects/2). Work is grouped into epics (issues labeled `epic`). Only issues in **Now** are in scope.
3. Screens are designed on the [Hermes canvas](https://claude.ai/artifact/JqWfivUxD4NMVXWZysX1Mf). Follow it for anything user-facing.

## Rules

- **Never write to `chat.db`** or anything under `~/Library/Messages`. Read only, and read from a snapshot where possible.
- **This repo is public.** Never commit secrets, personal details or real message data.
- **Never commit real message data**: no `chat.db`, snapshots, archives, attachments, contact names or numbers, not even in tests or fixtures. Tests build their own synthetic databases.
- Before writing code that reads, parses or checks Apple's data, look in `imessage-database` first (see `GLOSSARY.md` > Decisions). Don't reimplement what it already does.
- Put logic in `hermes-core`. `hermes-cli` only parses arguments and prints.
- Key stored data on Apple `guid`s, never on ROWIDs or `imessage-database`'s computed group IDs.
- Keep `imessage-database` and `crabapple` pinned to exact versions. Upgrading is its own PR.
- When you make or change a decision, or a term's meaning changes, update `GLOSSARY.md` in the same PR.
- CodeRabbit doesn't review this repo automatically. When a PR is ready, comment `@coderabbitai review` once. Fix what it finds and merge when CI passes; don't ask for a second review. Our plan allows about one review an hour. If a PR would have to wait for that, have a fresh agent that didn't write the code review it, fix what it finds, and merge when CI passes. Still ask CodeRabbit; if its findings come after the merge, fix them in a follow-up PR.
- New open questions go on the board as issues (label `decision` or `backlog`), not as TODO comments.

## Commands

```sh
cargo build
cargo test
cargo fmt --all
cargo clippy --all-targets -- -D warnings
cargo run -p hermes-cli -- doctor     # can we read chat.db?
cargo run -p hermes-cli -- snapshot   # copy chat.db (real messages: delete it after)
cargo run -p hermes-cli -- ingest --archive <folder>   # copy messages and attachments to an archive (real messages)
cargo run -p hermes-cli -- ingest --iphone --archive <folder>   # the same, from the newest iPhone backup (asks for its password)
cargo run -p hermes-cli -- verify --archive <folder>   # check that everything is in the archive (--repair fixes damaged files)
cargo run -p hermes-cli -- query conversations --archive <folder>   # list conversations (prints real messages)
cargo run -p hermes-cli -- query messages --archive <folder> --conversation <id>   # show its messages (prints real messages)
cargo run -p hermes-cli -- query health --archive <folder>   # last saves, space used and problems (--files lists real file names)
cargo run -p hermes-cli -- query search --archive <folder> <words>   # find messages and people (prints real messages)
```

Reading `chat.db` or an iPhone backup needs Full Disk Access for whatever runs the command (terminal, IDE or agent app). `hermes doctor` says when it's missing.

## Layout

```
crates/hermes-core/   all logic (source access, diagnostics, schema, contacts, snapshot, archive, ingest, iPhone backups, verify, read)
crates/hermes-cli/    the `hermes` binary, a thin wrapper
docs/schema.md        Hermes database design
GLOSSARY.md           terms, current behavior, decisions
```
