//! Core CAN2Modbus bridge logic.
//!
//! This crate is shared by the stand-alone CLI binary (`can2modbus`) and the
//! Tauri desktop app, so all real work belongs here.
//!
//! The worker receives CAN frames through [`can`] (SocketCAN, SLCAN or
//! simulated); the [`modbus_map`] (generated from `database/*.csv`) puts the mapped
//! signals into the Modbus tables, which the [`modbus`] TCP server serves.
//! Client writes to coils and holding registers become CAN frames that the
//! worker sends. Input registers 0–1 hold the heartbeat sequence number
//! ([`Bridge::record_heartbeat`]).

/// CAN bus access: SocketCAN (Linux) and SLCAN adapters (all platforms).
pub mod can;
/// CAN messages generated from `database/*.dbc` by `build.rs`, one module per file
/// (e.g. `can_messages::example`).
pub mod can_messages;
pub mod heartbeat;
pub mod logging;
/// Modbus TCP server.
pub mod modbus;
/// DBC signals ↔ Modbus tables, from `database/*.csv`.
pub mod modbus_map;
pub mod ws;

use can::{CanBus, CanInterface};
use modbus::{ModbusServer, Registers};
use modbus_map::ModbusMap;
use serde::Serialize;
use std::net::SocketAddr;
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
/// Modbus map file compiled in, chosen at build time (`MODBUS_MAP` in
/// `build-options.env`): e.g. `database/SimpBMS.csv`, or `none`.
pub const MODBUS_MAP_FILE: &str = env!("CAN2MODBUS_MODBUS_MAP_FILE");

/// The DBC file of the Modbus map compiled in, e.g. `SimpBMS.dbc`; `None` if
/// the build has no map.
pub fn dbc_file() -> Option<String> {
    let map = MODBUS_MAP_FILE.strip_suffix(".csv")?;
    let name = map.rsplit(['/', '\\']).next().unwrap_or(map);
    Some(format!("{name}.dbc"))
}

/// Bridge configuration.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeConfig {
    /// CAN interface: `can0` (Linux SocketCAN), `slcan`, `slcan:<port>`, or a
    /// simulator: `sim`, `bms-sim`, `inv-sim` (see [`can`]).
    #[serde(serialize_with = "serialize_display")]
    pub can_interface: CanInterface,
    /// Bus bitrate in bit/s for SLCAN; `None` for the default
    /// ([`can::DEFAULT_BITRATE`]). SocketCAN keeps the system's setting.
    pub can_bitrate: Option<u32>,
    /// Address the Modbus TCP server listens on; `0.0.0.0` means every network
    /// interface of this computer.
    pub modbus_bind: SocketAddr,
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
/// Environment variable with the Modbus server address, like `--modbus-bind`.
pub const MODBUS_BIND_ENV: &str = "CAN2MODBUS_MODBUS_BIND";

impl Default for BridgeConfig {
    fn default() -> Self {
        Self {
            can_interface: can::DEFAULT_INTERFACE
                .parse()
                .expect("valid default interface"),
            can_bitrate: None,
            modbus_bind: modbus::default_bind(),
        }
    }
}

impl BridgeConfig {
    /// Defaults, overridden by the environment ([`CAN_INTERFACE_ENV`],
    /// [`CAN_BITRATE_ENV`], [`MODBUS_BIND_ENV`]) and then by
    /// `--can-interface <IF>`, `--can-bitrate <BPS>` and `--modbus-bind <ADDR:PORT>`
    /// in `args`. Other arguments are ignored. For the desktop app; the CLI
    /// parses its options with clap.
    pub fn from_args_and_env(args: impl IntoIterator<Item = String>) -> Result<Self, String> {
        let mut interface = std::env::var(CAN_INTERFACE_ENV).ok();
        let mut bitrate = std::env::var(CAN_BITRATE_ENV).ok();
        let mut modbus_bind = std::env::var(MODBUS_BIND_ENV).ok();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            let (name, inline) = match arg.split_once('=') {
                Some((n, v)) => (n.to_string(), Some(v.to_string())),
                None => (arg, None),
            };
            match name.as_str() {
                "--can-interface" => interface = inline.or_else(|| args.next()),
                "--can-bitrate" => bitrate = inline.or_else(|| args.next()),
                "--modbus-bind" => modbus_bind = inline.or_else(|| args.next()),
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
        if let Some(bind) = modbus_bind {
            config.modbus_bind = bind.parse().map_err(|_| {
                format!("invalid Modbus address `{bind}` (expected an address and port, e.g. 0.0.0.0:502)")
            })?;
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
    /// CAN frames sent (from Modbus writes).
    pub can_frames_tx: u64,
    /// Address the Modbus server is listening on, while it is.
    pub modbus_address: Option<SocketAddr>,
    /// Why the Modbus server could not start, if it didn't.
    pub modbus_error: Option<String>,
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
    can_frames_tx: AtomicU64,
    /// Shared with the Modbus server, which counts the requests it answers.
    modbus_requests: Arc<AtomicU64>,
    errors: AtomicU64,
}

/// The bridge. Cheap to share: all methods take `&self` and it is `Send + Sync`.
pub struct Bridge {
    config: BridgeConfig,
    counters: Arc<Counters>,
    started_at: Mutex<Option<Instant>>,
    worker: Mutex<Option<JoinHandle<()>>>,
    map: Arc<ModbusMap>,
    modbus: Mutex<Option<ModbusServer>>,
    modbus_error: Mutex<Option<String>>,
}

impl Bridge {
    pub fn new(config: BridgeConfig) -> Self {
        Self {
            config,
            counters: Arc::default(),
            started_at: Mutex::new(None),
            worker: Mutex::new(None),
            map: Arc::new(ModbusMap::new(Arc::default())),
            modbus: Mutex::new(None),
            modbus_error: Mutex::new(None),
        }
    }

    /// Address the Modbus server is listening on, while it is.
    pub fn modbus_address(&self) -> Option<SocketAddr> {
        self.modbus
            .lock()
            .unwrap()
            .as_ref()
            .map(ModbusServer::local_addr)
    }

    /// Puts a sent heartbeat's sequence number into input registers 0–1
    /// ([`modbus::SEQUENCE_REGISTER`]); call it from the heartbeat observer.
    pub fn record_heartbeat(&self, heartbeat: &heartbeat::SentHeartbeat) {
        self.map
            .registers()
            .set_input_u32(modbus::SEQUENCE_REGISTER, heartbeat.sequence_number);
    }

    /// The registers served to Modbus clients.
    pub fn registers(&self) -> &Arc<Registers> {
        self.map.registers()
    }

    /// The Modbus map, e.g. for its live statistics.
    pub fn map(&self) -> &Arc<ModbusMap> {
        &self.map
    }

    pub fn config(&self) -> &BridgeConfig {
        &self.config
    }

    pub fn is_running(&self) -> bool {
        self.counters.running.load(Ordering::SeqCst)
    }

    /// Start the Modbus server and the worker thread. Does nothing if already
    /// running. If the Modbus server can't listen (see
    /// [`Status::modbus_error`]), the bridge runs without it.
    pub fn start(&self) {
        let mut worker = self.worker.lock().unwrap();
        if worker.is_some() {
            return;
        }
        self.counters.running.store(true, Ordering::SeqCst);
        *self.started_at.lock().unwrap() = Some(Instant::now());
        crate::notice!(
            "bridge started: CAN {} -> Modbus {}",
            self.config.can_interface,
            self.config.modbus_bind
        );
        self.start_modbus();
        let counters = Arc::clone(&self.counters);
        let config = self.config.clone();
        let map = Arc::clone(&self.map);
        *worker = Some(thread::spawn(move || run_worker(&config, &counters, &map)));
    }

    fn start_modbus(&self) {
        let bind = self.config.modbus_bind;
        let result = ModbusServer::start(
            bind,
            Arc::clone(self.map.registers()),
            Some(Arc::clone(&self.map) as Arc<dyn modbus::WriteHandler>),
            Arc::clone(&self.counters.modbus_requests),
        );
        let (server, error) = match result {
            Ok(server) => {
                crate::notice!(
                    "Modbus TCP server listening on {}{}",
                    server.local_addr(),
                    if bind.ip().is_unspecified() {
                        " (all network interfaces)"
                    } else {
                        ""
                    }
                );
                (Some(server), None)
            }
            Err(e) => {
                crate::error!("Modbus server not started: {e}");
                self.counters.errors.fetch_add(1, Ordering::Relaxed);
                (None, Some(e.to_string()))
            }
        };
        *self.modbus.lock().unwrap() = server;
        *self.modbus_error.lock().unwrap() = error;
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
            // Closes the listener and all client connections.
            *self.modbus.lock().unwrap() = None;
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
            can_frames_tx: self.counters.can_frames_tx.load(Ordering::Relaxed),
            modbus_address: self.modbus_address(),
            modbus_error: self.modbus_error.lock().unwrap().clone(),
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

/// Longest wait for a CAN frame before checking whether to stop.
const RECV_TIMEOUT: Duration = Duration::from_millis(100);
/// How long to wait before opening the CAN interface again after a failure.
const REOPEN_DELAY: Duration = Duration::from_secs(1);

/// Worker loop. Runs until `counters.running` is cleared.
///
/// Keeps the CAN interface open: if opening fails or the connection breaks
/// (e.g. a USB adapter is unplugged), it retries every [`REOPEN_DELAY`].
/// Received frames update the Modbus map; frames the map wants sent (after
/// client writes) are sent when due.
fn run_worker(config: &BridgeConfig, counters: &Counters, map: &ModbusMap) {
    let interface = &config.can_interface;
    let mut bus: Option<Box<dyn CanBus>> = None;
    let mut retry_at = Instant::now();
    let mut tx_error: Option<String> = None;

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

        let timeout = map
            .next_due(Instant::now())
            .map_or(RECV_TIMEOUT, |due| due.min(RECV_TIMEOUT));
        let result = open_bus.recv(timeout);
        if let Ok(Some(frame)) = &result {
            counters.can_frames_rx.fetch_add(1, Ordering::Relaxed);
            crate::debug!("CAN rx {frame}");
            map.on_frame(frame);
        }
        for frame in map.due_frames(Instant::now()) {
            crate::debug!("CAN tx {frame}");
            match open_bus.send(&frame) {
                Ok(()) => {
                    counters.can_frames_tx.fetch_add(1, Ordering::Relaxed);
                    tx_error = None;
                }
                Err(e) => {
                    // E.g. no other node acknowledging; log each new problem once.
                    let message = e.to_string();
                    if tx_error.as_deref() != Some(message.as_str()) {
                        crate::warning!("CAN {interface}: cannot send {frame}: {message}");
                        counters.errors.fetch_add(1, Ordering::Relaxed);
                        tx_error = Some(message);
                    }
                }
            }
        }
        match result {
            Ok(_) => {}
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

    /// Modbus on a free loopback port, so tests don't need port 502.
    fn test_config() -> BridgeConfig {
        BridgeConfig {
            modbus_bind: "127.0.0.1:0".parse().unwrap(),
            ..BridgeConfig::default()
        }
    }

    #[test]
    fn start_and_stop() {
        let bridge = Bridge::new(BridgeConfig {
            can_interface: CanInterface::Simulated,
            ..test_config()
        });
        assert_eq!(bridge.status().state, BridgeState::Stopped);

        bridge.start();
        bridge.start(); // idempotent
        assert_eq!(bridge.status().state, BridgeState::Running);
        thread::sleep(Duration::from_millis(250));
        let running = bridge.status();
        assert!(running.modbus_address.is_some_and(|a| a.port() != 0));
        assert_eq!(running.modbus_error, None);
        bridge.stop();

        let status = bridge.status();
        assert_eq!(status.state, BridgeState::Stopped);
        assert!(status.can_frames_rx > 0);
        assert!(!status.can_connected);
        assert_eq!(status.can_error, None);
        assert_eq!(status.modbus_address, None);
    }

    #[test]
    fn heartbeat_sequence_in_input_registers() {
        let bridge = Bridge::new(test_config());
        bridge.record_heartbeat(&heartbeat::SentHeartbeat {
            sent_at: std::time::SystemTime::now(),
            sequence_number: 0x0001_0002,
            payload: Vec::new(),
            error: None,
        });
        let registers = bridge.registers();
        assert_eq!(
            registers.read_input(modbus::SEQUENCE_REGISTER, 2),
            Ok(vec![1, 2])
        );
    }

    #[test]
    fn reports_open_failure() {
        let bridge = Bridge::new(BridgeConfig {
            can_interface: CanInterface::Slcan(Some("/no/such/port".into())),
            ..test_config()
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
    fn dbc_file_names_the_maps_dbc() {
        match dbc_file() {
            None => assert_eq!(MODBUS_MAP_FILE, "none"),
            Some(dbc) => {
                let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../database");
                assert!(dir.join(&dbc).is_file(), "{dbc}");
                assert_eq!(
                    MODBUS_MAP_FILE,
                    format!("database/{}", dbc.replace(".dbc", ".csv"))
                );
            }
        }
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
