//! Core CAN2Modbus bridge logic.
//!
//! This crate is shared by the stand-alone CLI binary (`can2modbus`) and the
//! Tauri desktop app, so all real work belongs here.
//!
//! The worker receives CAN frames through [`can`] (SocketCAN, SLCAN or
//! simulated); the Modbus server is still to be added (see TODO.md).

/// CAN bus access: SocketCAN (Linux) and SLCAN adapters (all platforms).
pub mod can;
/// CAN messages generated from `dbc/*.dbc` by `build.rs`, one module per file
/// (e.g. `can_messages::example`).
pub mod can_messages;
pub mod heartbeat;
pub mod logging;
pub mod ws;

use can::{CanBus, CanInterface};
use serde::Serialize;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const NAME: &str = "CAN2Modbus";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
/// Git commit the binary was built from (`-dirty` if there were uncommitted changes).
pub const GIT_COMMIT: &str = env!("CAN2MODBUS_GIT_COMMIT");
/// UTC time of the build, `YYYY-MM-DDTHH:MM:SSZ`.
pub const BUILD_DATE: &str = env!("CAN2MODBUS_BUILD_DATE");

/// Bridge configuration.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeConfig {
    /// CAN interface: `can0` (Linux SocketCAN), `slcan`, `slcan:<port>` or
    /// `sim` (see [`can`]).
    #[serde(serialize_with = "serialize_display")]
    pub can_interface: CanInterface,
    /// Bus bitrate in bit/s for SLCAN; `None` for the default
    /// ([`can::DEFAULT_BITRATE`]). SocketCAN keeps the system's setting.
    pub can_bitrate: Option<u32>,
    /// Address the Modbus TCP server binds to.
    pub modbus_bind: String,
}

fn serialize_display<S: serde::Serializer>(
    value: &impl std::fmt::Display,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_str(value)
}

/// Environment variable with the CAN interface, like `--can-interface`.
pub const CAN_INTERFACE_ENV: &str = "CAN2MODBUS_CAN_INTERFACE";
/// Environment variable with the SLCAN bitrate, like `--can-bitrate`.
pub const CAN_BITRATE_ENV: &str = "CAN2MODBUS_CAN_BITRATE";

impl Default for BridgeConfig {
    fn default() -> Self {
        Self {
            can_interface: can::DEFAULT_INTERFACE
                .parse()
                .expect("valid default interface"),
            can_bitrate: None,
            modbus_bind: "0.0.0.0:502".into(),
        }
    }
}

impl BridgeConfig {
    /// Defaults, overridden by the environment ([`CAN_INTERFACE_ENV`],
    /// [`CAN_BITRATE_ENV`]) and then by `--can-interface <IF>` and
    /// `--can-bitrate <BPS>` in `args`. Other arguments are ignored. For the
    /// desktop app; the CLI parses its options with clap.
    pub fn from_args_and_env(args: impl IntoIterator<Item = String>) -> Result<Self, String> {
        let mut interface = std::env::var(CAN_INTERFACE_ENV).ok();
        let mut bitrate = std::env::var(CAN_BITRATE_ENV).ok();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            let (name, inline) = match arg.split_once('=') {
                Some((n, v)) => (n.to_string(), Some(v.to_string())),
                None => (arg, None),
            };
            match name.as_str() {
                "--can-interface" => interface = inline.or_else(|| args.next()),
                "--can-bitrate" => bitrate = inline.or_else(|| args.next()),
                _ => {}
            }
        }

        let mut config = Self::default();
        if let Some(interface) = interface {
            config.can_interface = interface.parse()?;
        }
        if let Some(bitrate) = bitrate {
            let bitrate = bitrate
                .parse()
                .map_err(|_| format!("invalid CAN bitrate `{bitrate}`"))?;
            can::slcan::bitrate_command(bitrate).map_err(|e| e.to_string())?;
            config.can_bitrate = Some(bitrate);
        }
        Ok(config)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BridgeState {
    Stopped,
    Running,
}

/// Snapshot of the bridge status. Serialized as camelCase JSON for the UI.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub state: BridgeState,
    pub uptime_secs: u64,
    /// The CAN interface is open.
    pub can_connected: bool,
    /// Why the CAN interface could not be opened or failed, while it is down.
    pub can_error: Option<String>,
    pub can_frames_rx: u64,
    pub modbus_requests: u64,
    pub errors: u64,
    pub config: BridgeConfig,
}

#[derive(Default)]
struct Counters {
    running: AtomicBool,
    can_connected: AtomicBool,
    can_error: Mutex<Option<String>>,
    can_frames_rx: AtomicU64,
    modbus_requests: AtomicU64,
    errors: AtomicU64,
}

/// The bridge. Cheap to share: all methods take `&self` and it is `Send + Sync`.
pub struct Bridge {
    config: BridgeConfig,
    counters: Arc<Counters>,
    started_at: Mutex<Option<Instant>>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl Bridge {
    pub fn new(config: BridgeConfig) -> Self {
        Self {
            config,
            counters: Arc::default(),
            started_at: Mutex::new(None),
            worker: Mutex::new(None),
        }
    }

    pub fn config(&self) -> &BridgeConfig {
        &self.config
    }

    pub fn is_running(&self) -> bool {
        self.counters.running.load(Ordering::SeqCst)
    }

    /// Start the worker thread. Does nothing if already running.
    pub fn start(&self) {
        let mut worker = self.worker.lock().unwrap();
        if worker.is_some() {
            return;
        }
        self.counters.running.store(true, Ordering::SeqCst);
        *self.started_at.lock().unwrap() = Some(Instant::now());
        let counters = Arc::clone(&self.counters);
        let config = self.config.clone();
        crate::notice!(
            "bridge started: CAN {} -> Modbus {}",
            config.can_interface,
            config.modbus_bind
        );
        *worker = Some(thread::spawn(move || run_worker(&config, &counters)));
    }

    /// Stop the worker thread and wait for it to exit. Does nothing if stopped.
    pub fn stop(&self) {
        let handle = self.worker.lock().unwrap().take();
        if let Some(handle) = handle {
            self.counters.running.store(false, Ordering::SeqCst);
            if handle.join().is_err() {
                self.counters.errors.fetch_add(1, Ordering::Relaxed);
                crate::error!("bridge worker panicked");
            }
            *self.started_at.lock().unwrap() = None;
            crate::notice!("bridge stopped");
        }
    }

    pub fn status(&self) -> Status {
        let uptime_secs = self
            .started_at
            .lock()
            .unwrap()
            .map(|t| t.elapsed().as_secs())
            .unwrap_or(0);
        Status {
            state: if self.is_running() {
                BridgeState::Running
            } else {
                BridgeState::Stopped
            },
            uptime_secs,
            can_connected: self.counters.can_connected.load(Ordering::Relaxed),
            can_error: self.counters.can_error.lock().unwrap().clone(),
            can_frames_rx: self.counters.can_frames_rx.load(Ordering::Relaxed),
            modbus_requests: self.counters.modbus_requests.load(Ordering::Relaxed),
            errors: self.counters.errors.load(Ordering::Relaxed),
            config: self.config.clone(),
        }
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.stop();
    }
}

/// How long to wait for a CAN frame before checking whether to stop.
const RECV_TIMEOUT: Duration = Duration::from_millis(100);
/// How long to wait before opening the CAN interface again after a failure.
const REOPEN_DELAY: Duration = Duration::from_secs(1);

/// Worker loop. Runs until `counters.running` is cleared.
///
/// Keeps the CAN interface open: if opening fails or the connection breaks
/// (e.g. a USB adapter is unplugged), it retries every [`REOPEN_DELAY`].
///
/// TODO: map received frames to Modbus registers and serve them (TODO.md).
fn run_worker(config: &BridgeConfig, counters: &Counters) {
    let interface = &config.can_interface;
    let mut bus: Option<Box<dyn CanBus>> = None;
    let mut retry_at = Instant::now();

    while counters.running.load(Ordering::SeqCst) {
        let Some(open_bus) = bus.as_mut() else {
            if Instant::now() < retry_at {
                thread::sleep(RECV_TIMEOUT);
                continue;
            }
            match can::open(interface, config.can_bitrate) {
                Ok(b) => {
                    crate::notice!("CAN {interface} open");
                    *counters.can_error.lock().unwrap() = None;
                    counters.can_connected.store(true, Ordering::Relaxed);
                    bus = Some(b);
                }
                Err(e) => {
                    let message = e.to_string();
                    let mut last = counters.can_error.lock().unwrap();
                    // Log and count each new problem once, not every retry.
                    if last.as_deref() != Some(message.as_str()) {
                        crate::warning!(
                            "cannot open CAN {message}; retrying every {REOPEN_DELAY:?}"
                        );
                        counters.errors.fetch_add(1, Ordering::Relaxed);
                        *last = Some(message);
                    }
                    retry_at = Instant::now() + REOPEN_DELAY;
                }
            }
            continue;
        };

        match open_bus.recv(RECV_TIMEOUT) {
            Ok(Some(frame)) => {
                counters.can_frames_rx.fetch_add(1, Ordering::Relaxed);
                crate::debug!("CAN rx {frame}");
            }
            Ok(None) => {}
            Err(e) => {
                crate::warning!("CAN {interface} failed: {e}; reopening");
                counters.errors.fetch_add(1, Ordering::Relaxed);
                counters.can_connected.store(false, Ordering::Relaxed);
                *counters.can_error.lock().unwrap() = Some(format!("{interface}: {e}"));
                bus = None;
                retry_at = Instant::now() + REOPEN_DELAY;
            }
        }
    }
    counters.can_connected.store(false, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_and_stop() {
        let bridge = Bridge::new(BridgeConfig {
            can_interface: CanInterface::Simulated,
            ..BridgeConfig::default()
        });
        assert_eq!(bridge.status().state, BridgeState::Stopped);

        bridge.start();
        bridge.start(); // idempotent
        assert_eq!(bridge.status().state, BridgeState::Running);
        thread::sleep(Duration::from_millis(250));
        bridge.stop();

        let status = bridge.status();
        assert_eq!(status.state, BridgeState::Stopped);
        assert!(status.can_frames_rx > 0);
        assert!(!status.can_connected);
        assert_eq!(status.can_error, None);
    }

    #[test]
    fn reports_open_failure() {
        let bridge = Bridge::new(BridgeConfig {
            can_interface: CanInterface::Slcan(Some("/no/such/port".into())),
            ..BridgeConfig::default()
        });
        bridge.start();
        thread::sleep(Duration::from_millis(250));
        let status = bridge.status();
        bridge.stop();
        assert!(!status.can_connected);
        assert!(status.can_error.unwrap().contains("/no/such/port"));
        assert_eq!(status.errors, 1);
    }

    #[test]
    fn config_from_args() {
        let args = [
            "--can-interface",
            "sim",
            "--log-level",
            "debug",
            "--can-bitrate=250000",
        ];
        let config = BridgeConfig::from_args_and_env(args.map(String::from)).unwrap();
        assert_eq!(config.can_interface, CanInterface::Simulated);
        assert_eq!(config.can_bitrate, Some(250_000));
        assert!(BridgeConfig::from_args_and_env(["--can-bitrate=fast".to_string()]).is_err());
        assert!(BridgeConfig::from_args_and_env(["--can-bitrate=1".to_string()]).is_err());
    }
}
