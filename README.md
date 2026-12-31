# Hermes

The undying catalog of your iMessages.

A private Mac app that keeps a local copy of your iMessages so you can free up iCloud without losing anything. Everything stays on your Mac.

License: [GPL-3.0-or-later](LICENSE). Hermes builds on [`imessage-database`](https://github.com/ReagentX/imessage-exporter) (GPL-3.0).

Status: early. Messages are saved with the `hermes` command. The app only reads them for now.

- `GLOSSARY.md`: what everything means and why decisions were made
- `AGENTS.md`: how to work in this repo
- [Project board](https://github.com/users/drewrasm/projects/2) (private)

```sh
cargo run -p hermes-cli -- doctor
```

The previous prototype (Tauri + React) is preserved at the git tag `pre-reset-2026-12-16`.
