//! Core CAN2Modbus bridge logic.
//!
//! This crate is shared by the stand-alone CLI binary (`can2modbus`) and the
//! Tauri desktop app, so all real work belongs here.
//!
//! The worker loop currently *simulates* traffic so the status plumbing can be
//! exercised end to end. Replace the body of [`run_worker`] with real CAN
//! reception and Modbus serving.

/// CAN messages generated from `dbc/*.dbc` by `build.rs`, one module per file
/// (e.g. `can_messages::example`).
pub mod can_messages;
pub mod heartbeat;
pub mod logging;
pub mod ws;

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
    /// CAN interface name, e.g. `can0` (Linux SocketCAN) or an adapter id.
    pub can_interface: String,
    /// Address the Modbus TCP server binds to.
    pub modbus_bind: String,
}

impl Default for BridgeConfig {
    fn default() -> Self {
        Self {
            can_interface: "can0".into(),
            modbus_bind: "0.0.0.0:502".into(),
        }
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
    pub can_frames_rx: u64,
    pub modbus_requests: u64,
    pub errors: u64,
    pub config: BridgeConfig,
}

#[derive(Default)]
struct Counters {
    running: AtomicBool,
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

/// Worker loop. Runs until `counters.running` is cleared.
///
/// TODO: replace the simulation with real CAN reception and a Modbus server.
fn run_worker(_config: &BridgeConfig, counters: &Counters) {
    let mut tick: u64 = 0;
    while counters.running.load(Ordering::SeqCst) {
        thread::sleep(Duration::from_millis(50));
        tick += 1;
        counters.can_frames_rx.fetch_add(1, Ordering::Relaxed);
        if tick.is_multiple_of(4) {
            counters.modbus_requests.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_and_stop() {
        let bridge = Bridge::new(BridgeConfig::default());
        assert_eq!(bridge.status().state, BridgeState::Stopped);

        bridge.start();
        bridge.start(); // idempotent
        assert_eq!(bridge.status().state, BridgeState::Running);
        thread::sleep(Duration::from_millis(250));
        bridge.stop();

        let status = bridge.status();
        assert_eq!(status.state, BridgeState::Stopped);
        assert!(status.can_frames_rx > 0);
    }
}
