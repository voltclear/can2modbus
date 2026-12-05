//! Heartbeat over IPv6 multicast.
//!
//! [`HeartbeatSender`] sends a protobuf [`Heartbeat`] (defined in
//! `proto/heartbeat.proto`) once per second to [`MULTICAST_GROUP`]:[`DEFAULT_PORT`],
//! including the current Modbus server address, so clients know where to connect.
//! Every packet is also handed to an optional observer, which the service uses
//! to push it to the UI over WebSocket (see [`crate::ws`]).
//! [`HeartbeatReceiver`] joins the group and returns the raw datagrams; it is
//! what an external client (e.g. a Modbus client discovering the service) does.

use prost::Message;
use socket2::{Domain, Protocol, Socket, Type};
use std::io;
use std::net::{Ipv6Addr, SocketAddr, SocketAddrV6, UdpSocket};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

/// Types generated from `proto/heartbeat.proto` by `build.rs`.
#[allow(clippy::all, missing_docs)]
pub mod proto {
    include!(concat!(env!("OUT_DIR"), "/can2modbus.v1.rs"));
}

pub use proto::Heartbeat;

/// Link-local multicast group the heartbeat is sent to.
pub const MULTICAST_GROUP: Ipv6Addr = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0xeedc, 1);
/// Default UDP port (0xEEDC).
pub const DEFAULT_PORT: u16 = 61148;
/// Time between two heartbeats.
pub const INTERVAL: Duration = Duration::from_secs(1);
/// Default `service_name` field.
pub const DEFAULT_SERVICE_NAME: &str = "can2modbus";

#[derive(Debug, Clone)]
pub struct HeartbeatConfig {
    pub service_name: String,
    pub serial_number: u32,
    /// Destination UDP port.
    pub port: u16,
    /// Network interface index to send on / join the group on. 0 lets the OS choose.
    pub interface: u32,
    /// Sent as `can_interface`, e.g. `can0`; see [`Self::describe`].
    pub can_interface: String,
    /// Sent as `modbus_bind`, the configured Modbus address, e.g. `0.0.0.0:502`.
    pub modbus_bind: String,
    /// Sent as `dbc`, the DBC file of the Modbus map, e.g. `SimpBMS.dbc`.
    pub dbc: String,
}

impl Default for HeartbeatConfig {
    fn default() -> Self {
        Self {
            service_name: DEFAULT_SERVICE_NAME.into(),
            serial_number: 0,
            port: DEFAULT_PORT,
            interface: 0,
            can_interface: String::new(),
            modbus_bind: String::new(),
            dbc: String::new(),
        }
    }
}

impl HeartbeatConfig {
    /// Fills `can_interface`, `modbus_bind` and `dbc` from the bridge's
    /// configuration and the Modbus map compiled in.
    pub fn describe(mut self, bridge: &crate::BridgeConfig) -> Self {
        self.can_interface = bridge.can_interface.to_string();
        self.modbus_bind = bridge.modbus_bind.to_string();
        self.dbc = crate::dbc_file().unwrap_or_default();
        self
    }
}

#[derive(Default)]
struct SenderStats {
    sent: AtomicU64,
    errors: AtomicU64,
    last_error: Mutex<Option<String>>,
}

/// One heartbeat as sent by [`HeartbeatSender`], passed to its observer.
#[derive(Debug, Clone)]
pub struct SentHeartbeat {
    pub sent_at: SystemTime,
    /// The packet's `sequence_number`.
    pub sequence_number: u32,
    /// Protobuf-encoded [`Heartbeat`].
    pub payload: Vec<u8>,
    /// Why the multicast send failed, if it did.
    pub error: Option<String>,
}

impl SentHeartbeat {
    /// Milliseconds since the Unix epoch at which the packet was sent.
    pub fn sent_at_ms(&self) -> u64 {
        unix_ms(self.sent_at)
    }
}

fn unix_ms(t: SystemTime) -> u64 {
    t.duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Sends a heartbeat every [`INTERVAL`] on a background thread until stopped or dropped.
pub struct HeartbeatSender {
    stop_tx: Option<Sender<()>>,
    worker: Option<JoinHandle<()>>,
    stats: Arc<SenderStats>,
}

impl HeartbeatSender {
    /// Opens the socket (so configuration errors are returned here) and starts
    /// sending, without a Modbus address. The first heartbeat goes out
    /// immediately with sequence number 0.
    pub fn start(config: HeartbeatConfig) -> io::Result<Self> {
        Self::start_with(config, || None, |_| {})
    }

    /// Like [`start`](Self::start), and:
    /// - calls `modbus_addr` before each packet for its `modbus_addr` field
    ///   (e.g. `move || bridge.modbus_address()`; `None` = not running);
    /// - calls `observer` on the sender thread right after each multicast send,
    ///   whether it succeeded or not.
    pub fn start_with(
        config: HeartbeatConfig,
        modbus_addr: impl Fn() -> Option<SocketAddr> + Send + 'static,
        mut observer: impl FnMut(&SentHeartbeat) + Send + 'static,
    ) -> io::Result<Self> {
        let socket = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP))?;
        if config.interface != 0 {
            socket.set_multicast_if_v6(config.interface)?;
        }
        socket.set_multicast_loop_v6(true)?; // let receivers on this host see it
        socket.set_multicast_hops_v6(1)?;
        socket.bind(&SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0)).into())?;
        let socket: UdpSocket = socket.into();
        let dest = SocketAddrV6::new(MULTICAST_GROUP, config.port, 0, config.interface);
        crate::notice!(
            "sending heartbeat to [{MULTICAST_GROUP}]:{} every {} s (service={}, serial={}, interface={})",
            config.port,
            INTERVAL.as_secs(),
            config.service_name,
            config.serial_number,
            config.interface
        );

        let stats = Arc::new(SenderStats::default());
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let worker = {
            let stats = Arc::clone(&stats);
            thread::spawn(move || {
                let mut sequence_number: u32 = 0;
                let mut failing = false;
                let mut next = Instant::now();
                loop {
                    let packet = Heartbeat {
                        service_name: config.service_name.clone(),
                        serial_number: config.serial_number,
                        sequence_number,
                        modbus_addr: modbus_addr().map(|a| a.to_string()).unwrap_or_default(),
                        can_interface: config.can_interface.clone(),
                        modbus_bind: config.modbus_bind.clone(),
                        dbc: config.dbc.clone(),
                    }
                    .encode_to_vec();
                    let sent_at = SystemTime::now();
                    let error = match socket.send_to(&packet, dest) {
                        Ok(_) => {
                            stats.sent.fetch_add(1, Ordering::Relaxed);
                            crate::debug!("heartbeat sent, seq={sequence_number}");
                            if std::mem::take(&mut failing) {
                                crate::notice!(
                                    "heartbeat sending works again (seq={sequence_number})"
                                );
                            }
                            None
                        }
                        Err(e) => {
                            stats.errors.fetch_add(1, Ordering::Relaxed);
                            *stats.last_error.lock().unwrap() = Some(e.to_string());
                            // Log the first failure, not one per second.
                            if !std::mem::replace(&mut failing, true) {
                                crate::warning!("heartbeat send to {dest} failed: {e}");
                            } else {
                                crate::debug!(
                                    "heartbeat send failed again, seq={sequence_number}: {e}"
                                );
                            }
                            Some(e.to_string())
                        }
                    };
                    observer(&SentHeartbeat {
                        sent_at,
                        sequence_number,
                        payload: packet,
                        error,
                    });
                    sequence_number = sequence_number.wrapping_add(1);

                    // Fixed schedule so the period does not drift.
                    next += INTERVAL;
                    let wait = next.saturating_duration_since(Instant::now());
                    match stop_rx.recv_timeout(wait) {
                        Err(RecvTimeoutError::Timeout) => {}
                        _ => break, // stop requested or sender dropped
                    }
                }
            })
        };

        Ok(Self {
            stop_tx: Some(stop_tx),
            worker: Some(worker),
            stats,
        })
    }

    /// Number of heartbeats sent successfully.
    pub fn sent(&self) -> u64 {
        self.stats.sent.load(Ordering::Relaxed)
    }

    /// Number of failed sends.
    pub fn errors(&self) -> u64 {
        self.stats.errors.load(Ordering::Relaxed)
    }

    /// Message of the most recent send error, if any.
    pub fn last_error(&self) -> Option<String> {
        self.stats.last_error.lock().unwrap().clone()
    }

    /// Stops the thread and waits for it. Also done on drop.
    pub fn stop(&mut self) {
        self.stop_tx.take(); // disconnects the channel, waking the worker
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for HeartbeatSender {
    fn drop(&mut self) {
        self.stop();
    }
}

/// A datagram received on the heartbeat group, not yet decoded.
#[derive(Debug, Clone)]
pub struct ReceivedPacket {
    pub source: SocketAddr,
    pub received_at: SystemTime,
    pub payload: Vec<u8>,
}

impl ReceivedPacket {
    /// Decodes the payload as a [`Heartbeat`].
    pub fn decode(&self) -> Result<Heartbeat, prost::DecodeError> {
        Heartbeat::decode(self.payload.as_slice())
    }

    /// Milliseconds since the Unix epoch at which the packet was received.
    pub fn received_at_ms(&self) -> u64 {
        unix_ms(self.received_at)
    }
}

/// Listens on the heartbeat multicast group. Several receivers (e.g. the CLI in
/// `--listen` mode and the desktop app) can run on the same host.
pub struct HeartbeatReceiver {
    socket: UdpSocket,
}

impl HeartbeatReceiver {
    pub fn bind(port: u16, interface: u32) -> io::Result<Self> {
        let socket = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP))?;
        socket.set_reuse_address(true)?;
        #[cfg(all(
            unix,
            not(any(target_os = "solaris", target_os = "illumos", target_os = "cygwin"))
        ))]
        socket.set_reuse_port(true)?;
        socket.set_only_v6(true)?;
        socket.bind(&SocketAddr::from((Ipv6Addr::UNSPECIFIED, port)).into())?;
        socket.join_multicast_v6(&MULTICAST_GROUP, interface)?;
        crate::info!("joined [{MULTICAST_GROUP}]:{port} (interface {interface})");
        Ok(Self {
            socket: socket.into(),
        })
    }

    /// `None` blocks forever; otherwise `recv` fails with `WouldBlock`/`TimedOut`
    /// after the timeout.
    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.socket.set_read_timeout(timeout)
    }

    /// Waits for the next datagram.
    pub fn recv(&self) -> io::Result<ReceivedPacket> {
        let mut buf = [0u8; 2048];
        let (len, source) = self.socket.recv_from(&mut buf)?;
        Ok(ReceivedPacket {
            source,
            received_at: SystemTime::now(),
            payload: buf[..len].to_vec(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_decode_roundtrip() {
        let hb = Heartbeat {
            service_name: DEFAULT_SERVICE_NAME.into(),
            serial_number: 42,
            sequence_number: u32::MAX,
            modbus_addr: "0.0.0.0:1502".into(),
            can_interface: "bms-sim".into(),
            modbus_bind: "0.0.0.0:1502".into(),
            dbc: "SimpBMS.dbc".into(),
        };
        assert_eq!(
            Heartbeat::decode(hb.encode_to_vec().as_slice()).unwrap(),
            hb
        );
    }

    #[test]
    fn group_address() {
        assert_eq!(MULTICAST_GROUP.to_string(), "ff02::eedc:1");
    }
}
