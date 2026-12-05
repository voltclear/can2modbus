//! CAN2Modbus desktop app. Runs the same bridge as the CLI, in-process, and
//! exposes its status to the TypeScript frontend through Tauri commands.
//!
//! Like the CLI, it multicasts the heartbeat and pushes every heartbeat it sends
//! to the frontend over a WebSocket (see `can2modbus_core::ws`), here on a free
//! loopback port. The frontend gets the URL from the `heartbeat_info` command
//! and decodes the packets with the TypeScript code generated from
//! `proto/heartbeat.proto`.

// Hide the console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use can2modbus_core::heartbeat::{HeartbeatConfig, HeartbeatSender};
use can2modbus_core::logging::{self, Level, LogConfig, Origin};
use can2modbus_core::ws::{WsMessage, WsServer};
use can2modbus_core::{error, info, notice};
use can2modbus_core::{
    Bridge, BridgeConfig, Status, BUILD_DATE, GIT_COMMIT, NAME, REPOSITORY, VERSION,
};
use serde::Serialize;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use tauri::{RunEvent, State};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AppInfo {
    name: &'static str,
    version: &'static str,
    repository: &'static str,
    git_commit: &'static str,
    build_date: &'static str,
}

/// Heartbeat sender / WebSocket state, reported to the UI.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct HeartbeatInfo {
    /// WebSocket URL that delivers the sent heartbeats, if it started.
    ws_url: Option<String>,
    /// Why sending heartbeats failed to start, if it did.
    sender_error: Option<String>,
    /// Why the WebSocket failed to start, if it did.
    ws_error: Option<String>,
}

struct HeartbeatState {
    info: HeartbeatInfo,
    // Kept alive for the lifetime of the app; dropping it stops the heartbeat.
    _sender: Option<HeartbeatSender>,
}

#[tauri::command]
fn app_info() -> AppInfo {
    AppInfo {
        name: NAME,
        version: VERSION,
        repository: REPOSITORY,
        git_commit: GIT_COMMIT,
        build_date: BUILD_DATE,
    }
}

#[tauri::command]
fn get_status(bridge: State<'_, Arc<Bridge>>) -> Status {
    bridge.status()
}

#[tauri::command]
fn start_bridge(bridge: State<'_, Arc<Bridge>>) -> Status {
    bridge.start();
    bridge.status()
}

#[tauri::command]
fn stop_bridge(bridge: State<'_, Arc<Bridge>>) -> Status {
    bridge.stop();
    bridge.status()
}

/// Log level chosen at startup, so the frontend can skip messages below it.
#[tauri::command]
fn log_level() -> Level {
    logging::level()
}

/// Writes a frontend log message to the app's log as `[web:<module>]`.
#[tauri::command]
fn log_message(level: Level, module: String, message: String) {
    logging::log(level, Origin::Web, &module, format_args!("{message}"));
}

#[tauri::command]
fn heartbeat_info(heartbeat: State<'_, HeartbeatState>) -> HeartbeatInfo {
    heartbeat.info.clone()
}

/// Starts the heartbeat; each one carries `bridge`'s current Modbus address,
/// and its sequence number goes into the bridge's Modbus input registers 0–1.
fn start_heartbeat(bridge: Arc<Bridge>) -> HeartbeatState {
    let config = HeartbeatConfig::default().describe(bridge.config());
    // Port 0: the OS picks a free port, so the app never clashes with the CLI.
    let ws_bind = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
    let (ws, ws_error) = match WsServer::start(ws_bind, &WsMessage::hello(config.port)) {
        Ok(ws) => (Some(ws), None),
        Err(e) => {
            error!("cannot start the UI WebSocket: {e}");
            (None, Some(e.to_string()))
        }
    };
    let ws_url = ws.as_ref().map(WsServer::url);
    if let Some(ws) = &ws {
        ws.send_map_live(Arc::clone(&bridge));
    }
    let addr_bridge = Arc::clone(&bridge);
    let (sender, sender_error) = match HeartbeatSender::start_with(
        config,
        move || addr_bridge.modbus_address(),
        move |sent| {
            // Heartbeat sequence number -> Modbus input registers 0–1.
            bridge.record_heartbeat(sent);
            if let Some(ws) = &ws {
                ws.broadcast(&WsMessage::heartbeat(sent));
            }
        },
    ) {
        Ok(s) => (Some(s), None),
        Err(e) => {
            error!("cannot start the heartbeat: {e}");
            (None, Some(e.to_string()))
        }
    };
    HeartbeatState {
        info: HeartbeatInfo {
            ws_url,
            sender_error,
            ws_error,
        },
        _sender: sender,
    }
}

/// Log file name in the default log directory.
const LOG_FILE_NAME: &str = "can2modbus-app.log";

fn main() {
    // Options: --log-level <LEVEL>, --log-file <PATH>, --no-log-file, or the
    // CAN2MODBUS_LOG_LEVEL / CAN2MODBUS_LOG_FILE environment variables.
    let log_config = LogConfig::from_args_and_env(std::env::args().skip(1), LOG_FILE_NAME)
        .unwrap_or_else(|e| {
            eprintln!("{e}; using the default log level");
            LogConfig {
                level: Level::default(),
                file: logging::default_log_file(LOG_FILE_NAME),
            }
        });
    logging::init(&format!("{NAME} desktop app"), &log_config);
    info!("project {REPOSITORY}");

    // Options: --can-interface <IF>, --can-bitrate <BPS>, --modbus-bind <ADDR:PORT>,
    // or the CAN2MODBUS_CAN_INTERFACE / CAN2MODBUS_CAN_BITRATE /
    // CAN2MODBUS_MODBUS_BIND environment variables.
    let bridge_config =
        BridgeConfig::from_args_and_env(std::env::args().skip(1)).unwrap_or_else(|e| {
            error!("{e}; using the default bridge settings");
            BridgeConfig::default()
        });
    let bridge = Arc::new(Bridge::new(bridge_config));
    bridge.start();
    let heartbeat = start_heartbeat(Arc::clone(&bridge));

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .manage(bridge)
        .manage(heartbeat)
        .invoke_handler(tauri::generate_handler![
            app_info,
            get_status,
            start_bridge,
            stop_bridge,
            heartbeat_info,
            log_level,
            log_message
        ])
        .build(tauri::generate_context!())
        .unwrap_or_else(|e| {
            error!("cannot start the app: {e}");
            std::process::exit(1);
        })
        .run(|_app, event| {
            if let RunEvent::Exit = event {
                notice!("exiting");
            }
        });
}
