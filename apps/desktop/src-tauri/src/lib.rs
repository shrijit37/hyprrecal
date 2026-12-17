mod config_cmd;
mod dashboard;
mod health;
mod ipc;
mod snapshot;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![
            snapshot::ui_snapshot,
            config_cmd::get_config,
            config_cmd::save_config,
            health::daemon_health,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
