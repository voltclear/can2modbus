//! End-to-end check of the logger: startup line, level filtering, file output,
//! and messages from the `log` crate (as used by Tauri). One test per binary,
//! since the logger is global.

use can2modbus_core::logging::{self, Level, LogConfig, Origin};
use can2modbus_core::{debug, info, notice, warning};

#[test]
fn logs_to_file_with_levels_and_modules() {
    let path = std::env::temp_dir().join(format!("can2modbus-log-test-{}.log", std::process::id()));
    let _ = std::fs::remove_file(&path);

    logging::init(
        "TestApp",
        &LogConfig {
            level: Level::Info,
            file: Some(path.clone()),
        },
    );
    notice!("notice from rust");
    info!("info from rust");
    debug!("debug from rust (filtered)");
    warning!("warning from rust");
    log::warn!(target: "tauri::app", "warning from tauri");
    log::info!(target: "tauri::app", "info from tauri");
    log::debug!(target: "tauri::app", "debug from tauri (filtered)");
    logging::log(
        Level::Info,
        Origin::Web,
        "heartbeats",
        format_args!("info from web"),
    );

    let text = std::fs::read_to_string(&path).unwrap();
    let _ = std::fs::remove_file(&path);
    let lines: Vec<&str> = text.lines().collect();

    // Startup lines first, one titled item per line.
    let startup = [
        "Application : TestApp".to_string(),
        format!("Git commit  : {}", can2modbus_core::GIT_COMMIT),
        format!("Build date  : {}", can2modbus_core::BUILD_DATE),
        format!("Version     : {}", can2modbus_core::VERSION),
        format!("Default CAN : {}", can2modbus_core::can::DEFAULT_INTERFACE),
        format!("Modbus map  : {}", can2modbus_core::MODBUS_MAP_FILE),
        "Log level   : INFO".to_string(),
        format!("Log file    : {}", path.display()),
    ];
    for (line, want) in lines.iter().zip(&startup) {
        assert!(
            line.ends_with(&format!("NOTICE  [rust:startup] {want}")),
            "{line:?} should end with {want:?}"
        );
    }

    let body = &lines[startup.len()..];
    let expect = [
        "NOTICE  [rust:logging] notice from rust",
        "INFO    [rust:logging] info from rust",
        "WARNING [rust:logging] warning from rust",
        "WARNING [rust:tauri::app] warning from tauri",
        "INFO    [rust:tauri::app] info from tauri",
        "INFO    [web:heartbeats] info from web",
    ];
    assert_eq!(body.len(), expect.len(), "{text}");
    for (line, want) in body.iter().zip(expect) {
        // "YYYY-MM-DD HH:MM:SS.mmm+HH:MM " prefix, then the rest.
        assert!(line.ends_with(want), "{line:?} should end with {want:?}");
        assert_eq!(&line[10..11], " ");
        assert_eq!(&line[19..20], ".");
    }
}
