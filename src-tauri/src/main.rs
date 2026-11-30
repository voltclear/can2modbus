//! CAN2Modbus desktop app. Runs the same bridge as the CLI, in-process, and
//! exposes its status to the TypeScript frontend through Tauri commands.

// Hide the console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use can2modbus_core::{Bridge, BridgeConfig, Status, NAME, REPOSITORY, VERSION};
use serde::Serialize;
use tauri::State;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AppInfo {
    name: &'static str,
    version: &'static str,
    repository: &'static str,
}

#[tauri::command]
fn app_info() -> AppInfo {
    AppInfo {
        name: NAME,
        version: VERSION,
        repository: REPOSITORY,
    }
}

#[tauri::command]
fn get_status(bridge: State<'_, Bridge>) -> Status {
    bridge.status()
}

#[tauri::command]
fn start_bridge(bridge: State<'_, Bridge>) -> Status {
    bridge.start();
    bridge.status()
}

#[tauri::command]
fn stop_bridge(bridge: State<'_, Bridge>) -> Status {
    bridge.stop();
    bridge.status()
}

fn main() {
    let bridge = Bridge::new(BridgeConfig::default());
    bridge.start();

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .manage(bridge)
        .invoke_handler(tauri::generate_handler![
            app_info,
            get_status,
            start_bridge,
            stop_bridge
        ])
        .run(tauri::generate_context!())
        .expect("error while running CAN2Modbus");
}
