//! Logging to the console (stderr) and a log file.
//!
//! Levels, from most to least severe: ERROR, WARNING, NOTICE, INFO, DEBUG.
//! The level is chosen at startup (default NOTICE); messages below it are
//! dropped. Every line has a timestamp, the level and where it came from:
//!
//! ```text
//! 2026-12-01 15:52:08.226+10:00 NOTICE  [rust:can2modbus_core::ws] UI WebSocket listening on ws://127.0.0.1:61149
//! 2026-12-01 15:52:09.104+10:00 INFO    [web:heartbeats] connected to ws://127.0.0.1:61149
//! ```
//!
//! - `rust:<module>`: our Rust code (via the [`error!`](crate::error),
//!   [`warning!`](crate::warning), [`notice!`](crate::notice),
//!   [`info!`](crate::info) and [`debug!`](crate::debug) macros) and libraries
//!   that use the `log` crate, such as Tauri.
//! - `web:<module>`: the TypeScript frontend, forwarded by the desktop app.
//!
//! [`init`] first writes the startup lines: application name, git commit,
//! build date, version, log level and log file, one titled item per line.

use chrono::Local;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Mutex, OnceLock};

/// Log files larger than this are moved to `<file>.1` at startup.
const ROTATE_BYTES: u64 = 10 * 1024 * 1024;

/// Environment variable for the log level (`error`, `warning`, `notice`, `info`, `debug`).
pub const LEVEL_ENV: &str = "CAN2MODBUS_LOG_LEVEL";
/// Environment variable for the log file path.
pub const FILE_ENV: &str = "CAN2MODBUS_LOG_FILE";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Error,
    Warning,
    #[default]
    Notice,
    Info,
    Debug,
}

impl Level {
    pub const ALL: [Level; 5] = [
        Level::Error,
        Level::Warning,
        Level::Notice,
        Level::Info,
        Level::Debug,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Level::Error => "ERROR",
            Level::Warning => "WARNING",
            Level::Notice => "NOTICE",
            Level::Info => "INFO",
            Level::Debug => "DEBUG",
        }
    }

    fn from_log(level: log::Level) -> Option<Self> {
        match level {
            log::Level::Error => Some(Level::Error),
            log::Level::Warn => Some(Level::Warning),
            log::Level::Info => Some(Level::Info),
            log::Level::Debug => Some(Level::Debug),
            log::Level::Trace => None, // below DEBUG: never logged
        }
    }

    fn to_log_filter(self) -> log::LevelFilter {
        match self {
            Level::Error => log::LevelFilter::Error,
            Level::Warning | Level::Notice => log::LevelFilter::Warn,
            Level::Info => log::LevelFilter::Info,
            Level::Debug => log::LevelFilter::Debug,
        }
    }
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // `pad` so `{:<7}` aligns the columns.
        f.pad(self.as_str())
    }
}

impl FromStr for Level {
    type Err = String;

    /// Case-insensitive; also accepts `warn`.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "error" => Ok(Level::Error),
            "warning" | "warn" => Ok(Level::Warning),
            "notice" => Ok(Level::Notice),
            "info" => Ok(Level::Info),
            "debug" => Ok(Level::Debug),
            _ => Err(format!(
                "invalid log level '{s}' (expected error, warning, notice, info or debug)"
            )),
        }
    }
}

/// Where a log message came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Rust,
    Web,
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Origin::Rust => "rust",
            Origin::Web => "web",
        })
    }
}

/// Logging configuration, decided at startup.
#[derive(Debug, Clone)]
pub struct LogConfig {
    pub level: Level,
    /// Log file; `None` logs to the console only.
    pub file: Option<PathBuf>,
}

impl LogConfig {
    /// Reads `--log-level <LEVEL>`, `--log-file <PATH>` and `--no-log-file`
    /// from `args` (both `--opt value` and `--opt=value`), falling back to the
    /// `CAN2MODBUS_LOG_LEVEL` / `CAN2MODBUS_LOG_FILE` environment variables and
    /// then to NOTICE and [`default_log_file`]. Unknown arguments are ignored.
    /// Used by the desktop app; the CLI parses the same options with clap.
    pub fn from_args_and_env(
        args: impl IntoIterator<Item = String>,
        default_file_name: &str,
    ) -> Result<Self, String> {
        let mut level = std::env::var(LEVEL_ENV).ok();
        let mut file = std::env::var(FILE_ENV).ok();
        let mut no_file = false;

        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            let (name, inline) = match arg.split_once('=') {
                Some((n, v)) => (n.to_string(), Some(v.to_string())),
                None => (arg, None),
            };
            match name.as_str() {
                "--log-level" => level = inline.or_else(|| args.next()),
                "--log-file" => file = inline.or_else(|| args.next()),
                "--no-log-file" => no_file = true,
                _ => {}
            }
        }

        Ok(Self {
            level: level.as_deref().map_or(Ok(Level::default()), str::parse)?,
            file: if no_file {
                None
            } else {
                file.map(PathBuf::from)
                    .or_else(|| default_log_file(default_file_name))
            },
        })
    }
}

/// Default log file location:
/// - Linux: `~/.local/share/can2modbus/logs/<file_name>`
/// - macOS: `~/Library/Application Support/can2modbus/logs/<file_name>`
/// - Windows: `%LOCALAPPDATA%\can2modbus\logs\<file_name>`
pub fn default_log_file(file_name: &str) -> Option<PathBuf> {
    dirs::data_local_dir().map(|d| d.join("can2modbus").join("logs").join(file_name))
}

struct Logger {
    level: Level,
    file: Mutex<Option<File>>,
}

static LOGGER: OnceLock<Logger> = OnceLock::new();

/// Bridges the `log` crate (used by Tauri and other libraries) into this logger.
struct LogBridge;

impl log::Log for LogBridge {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        Level::from_log(metadata.level()).is_some_and(enabled)
    }

    fn log(&self, record: &log::Record<'_>) {
        if let Some(level) = Level::from_log(record.level()) {
            log(level, Origin::Rust, record.target(), *record.args());
        }
    }

    fn flush(&self) {}
}

/// Starts logging and writes the startup lines. Call once, first thing in
/// `main`. If the log file can't be opened, logs to the console only and says so.
pub fn init(app_name: &str, config: &LogConfig) {
    let mut file_error = None;
    let file = config.file.as_deref().and_then(|path| {
        open_log_file(path)
            .map_err(|e| file_error = Some(format!("cannot open log file {}: {e}", path.display())))
            .ok()
    });
    let logger = Logger {
        level: config.level,
        file: Mutex::new(file),
    };
    if LOGGER.set(logger).is_err() {
        return; // already initialised
    }
    if log::set_logger(&LogBridge).is_ok() {
        log::set_max_level(config.level.to_log_filter());
    }

    // Startup lines, one titled item per line, written whatever the level.
    let log_file = match (&file_error, &config.file) {
        (None, Some(path)) => path.display().to_string(),
        _ => "none (console only)".into(),
    };
    let level = config.level.as_str();
    for (title, value) in [
        ("Application", app_name),
        ("Git commit", crate::GIT_COMMIT),
        ("Build date", crate::BUILD_DATE),
        ("Version", crate::VERSION),
        ("Default CAN", crate::can::DEFAULT_INTERFACE),
        ("Modbus map", crate::MODBUS_MAP_FILE),
        ("Log level", level),
        ("Log file", &log_file),
    ] {
        write_line(
            Level::Notice,
            Origin::Rust,
            "startup",
            format_args!("{title:<11} : {value}"),
        );
    }
    if let Some(e) = file_error {
        write_line(Level::Error, Origin::Rust, "startup", format_args!("{e}"));
    }
}

fn open_log_file(path: &Path) -> io::Result<File> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(dir)?;
    }
    if fs::metadata(path).is_ok_and(|m| m.len() > ROTATE_BYTES) {
        let mut old = path.as_os_str().to_owned();
        old.push(".1");
        fs::rename(path, old)?;
    }
    OpenOptions::new().create(true).append(true).open(path)
}

/// The level chosen at startup (NOTICE before [`init`]).
pub fn level() -> Level {
    LOGGER.get().map_or(Level::default(), |l| l.level)
}

/// Whether messages at `level` are logged.
pub fn enabled(level: Level) -> bool {
    level <= self::level()
}

/// Logs one message. Prefer the macros, which fill in the Rust module.
pub fn log(level: Level, origin: Origin, module: &str, args: fmt::Arguments<'_>) {
    if enabled(level) {
        write_line(level, origin, module, args);
    }
}

fn write_line(level: Level, origin: Origin, module: &str, args: fmt::Arguments<'_>) {
    let line = format!(
        "{} {level:<7} [{origin}:{module}] {args}\n",
        Local::now().format("%Y-%m-%d %H:%M:%S%.3f%:z")
    );
    let _ = io::stderr().lock().write_all(line.as_bytes());
    if let Some(logger) = LOGGER.get() {
        if let Some(file) = logger.file.lock().unwrap().as_mut() {
            let _ = file.write_all(line.as_bytes());
        }
    }
}

/// Logs at ERROR from the current Rust module.
#[macro_export]
macro_rules! error {
    ($($arg:tt)+) => {
        $crate::logging::log($crate::logging::Level::Error, $crate::logging::Origin::Rust, module_path!(), format_args!($($arg)+))
    };
}

/// Logs at WARNING from the current Rust module.
#[macro_export]
macro_rules! warning {
    ($($arg:tt)+) => {
        $crate::logging::log($crate::logging::Level::Warning, $crate::logging::Origin::Rust, module_path!(), format_args!($($arg)+))
    };
}

/// Logs at NOTICE from the current Rust module.
#[macro_export]
macro_rules! notice {
    ($($arg:tt)+) => {
        $crate::logging::log($crate::logging::Level::Notice, $crate::logging::Origin::Rust, module_path!(), format_args!($($arg)+))
    };
}

/// Logs at INFO from the current Rust module.
#[macro_export]
macro_rules! info {
    ($($arg:tt)+) => {
        $crate::logging::log($crate::logging::Level::Info, $crate::logging::Origin::Rust, module_path!(), format_args!($($arg)+))
    };
}

/// Logs at DEBUG from the current Rust module.
#[macro_export]
macro_rules! debug {
    ($($arg:tt)+) => {
        $crate::logging::log($crate::logging::Level::Debug, $crate::logging::Origin::Rust, module_path!(), format_args!($($arg)+))
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn level_order_and_parse() {
        assert!(Level::Error < Level::Warning && Level::Notice < Level::Debug);
        assert_eq!("WARN".parse::<Level>(), Ok(Level::Warning));
        assert_eq!("Notice".parse::<Level>(), Ok(Level::Notice));
        assert!("verbose".parse::<Level>().is_err());
        assert_eq!(format!("[{:<7}]", Level::Info), "[INFO   ]");
    }

    #[test]
    fn config_from_args() {
        let c =
            LogConfig::from_args_and_env(args(&["app", "--log-level", "debug"]), "x.log").unwrap();
        assert_eq!(c.level, Level::Debug);
        let c = LogConfig::from_args_and_env(
            args(&["--log-level=error", "--log-file=/tmp/a.log"]),
            "x.log",
        )
        .unwrap();
        assert_eq!((c.level, c.file), (Level::Error, Some("/tmp/a.log".into())));
        let c = LogConfig::from_args_and_env(args(&["--no-log-file"]), "x.log").unwrap();
        assert_eq!(c.file, None);
        assert!(LogConfig::from_args_and_env(args(&["--log-level", "loud"]), "x.log").is_err());
    }
}
