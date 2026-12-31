//! The Hermes window. It only reads: saving messages is the CLI's job for now.
//!
//! Everything about messages is in `hermes-core`. This passes it to the page in
//! `app/src`, and remembers which archive was open.

mod archive;
mod settings;

use hermes_core::read::{Conversation, Section};
use tauri::{
    AppHandle, Wry,
    menu::{Menu, MenuItem, MenuItemKind},
};

use archive::{Current, Shown};

const OPEN: &str = "open-archive";

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(only_our_page())
        .manage(Current::default())
        .menu(menu)
        .on_menu_event(|app, event| {
            if event.id() == OPEN {
                // The dialog can't wait on the main thread.
                let app = app.clone();
                tauri::async_runtime::spawn_blocking(move || archive::choose(&app));
            }
        })
        .setup(|app| {
            let app = app.handle().clone();
            tauri::async_runtime::spawn_blocking(move || archive::open_remembered(&app));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            archive_state,
            open_again,
            choose_archive,
            conversations
        ])
        .run(tauri::generate_context!())
        .expect("the window can be opened");
}

/// `(async)` runs a command off the main thread, so a slow drive doesn't freeze
/// the window.
#[tauri::command(async)]
fn archive_state(app: AppHandle) -> Shown {
    archive::shown(&app)
}

#[tauri::command(async)]
fn open_again(app: AppHandle) {
    archive::open_again(&app);
}

#[tauri::command(async)]
fn choose_archive(app: AppHandle) {
    archive::choose(&app);
}

#[tauri::command(async)]
fn conversations(app: AppHandle, section: Section) -> Result<Vec<Conversation>, String> {
    archive::read(&app, |reader| reader.conversations(section))
}

/// The usual Mac menus, with "Open Archive…" in File.
fn menu(app: &AppHandle) -> tauri::Result<Menu<Wry>> {
    let menu = Menu::default(app)?;
    let open = MenuItem::with_id(app, OPEN, "Open Archive…", true, Some("Cmd+O"))?;
    for item in menu.items()? {
        if let MenuItemKind::Submenu(submenu) = item
            && submenu.text()? == "File"
        {
            submenu.prepend(&open)?;
        }
    }
    Ok(menu)
}

/// Never leave our own page. The security policy in `tauri.conf.json` stops it
/// from loading anything, but not from being sent somewhere by a link.
fn only_our_page() -> tauri::plugin::TauriPlugin<Wry> {
    tauri::plugin::Builder::new("only-our-page")
        .on_navigation(|_, url| {
            let vite = tauri::is_dev() && url.port() == Some(1420);
            url.host_str() == Some("localhost") && (url.scheme() == "tauri" || vite)
        })
        .build()
}

#[cfg(test)]
mod tests {
    use hermes_core::read::{Page, Place, Start};
    use ts_rs::{Config, TS};

    use super::*;

    /// Writes the types the page uses to `app/src/bindings`. CI checks that they
    /// are committed as they are here.
    #[test]
    fn bindings() {
        let config = Config::new()
            .with_large_int("number")
            .with_out_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../src/bindings"));
        Shown::export_all(&config).unwrap();
        Section::export_all(&config).unwrap();
        Conversation::export_all(&config).unwrap();
        Place::export_all(&config).unwrap();
        Start::export_all(&config).unwrap();
        Page::export_all(&config).unwrap();
    }
}
