mod importer;
mod imessage_bundle_clone;

use imessage_bundle_clone::clone_imessage_bundle;
use importer::{preview_imessage_import, run_imessage_import};

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            preview_imessage_import,
            run_imessage_import,
            clone_imessage_bundle
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
