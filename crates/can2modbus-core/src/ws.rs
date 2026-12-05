//! WebSocket server that shows the service's own heartbeats in the UI.
//!
//! The multicast heartbeat is for the outside world (e.g. Modbus clients
//! discovering the service). The UI can't receive UDP multicast, so the service
//! also pushes every heartbeat it sends straight to the UI over this WebSocket.
//! The CLI serves it on `127.0.0.1:31149` by default; the desktop app on a free
//! loopback port that it tells its frontend about.
//!
//! Every message is a JSON text frame tagged by `type`:
//!
//! ```json
//! {"type":"hello","group":"ff02::eedc:1","port":61148,"modbusMap":{"points":[…],"txMessages":[…]}}
//! {"type":"heartbeat","sentAtMs":1764553530717,"payload":[10,10,99,97],"multicastError":null}
//! {"type":"modbusLive","canFramesRx":120,"canFramesTx":3,"points":[{"rx":12,"tx":0,"writes":0,"value":"350.2 V","words":[3502],"rxAgeMs":40}]}
//! ```
//!
//! `hello` is sent once after connecting; it says where the heartbeat is
//! multicast to, and describes the Modbus map (`modbus_map::POINTS`).
//! `modbusLive` is sent every [`MAP_LIVE_INTERVAL`] with the live statistics
//! of each point, in the same order. `payload` is the protobuf `can2modbus.v1.Heartbeat` exactly as
//! multicast, which the UI decodes with the code generated from
//! `proto/heartbeat.proto`. `multicastError` is set if sending it failed.

use crate::heartbeat::{SentHeartbeat, MULTICAST_GROUP};
use crate::modbus_map::{Point, PointLive, TxMessage, POINTS, TX_MESSAGES};
use crate::Bridge;
use serde::Serialize;
use std::io::{self, ErrorKind};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use tungstenite::{Error as WsError, Message};

/// Default WebSocket port of the CLI (`--ws-bind 127.0.0.1:31149`).
///
/// Below Windows' dynamic port range (49152-65535), parts of which Hyper-V
/// reserves (`netsh int ipv4 show excludedportrange protocol=tcp`): WSL can't
/// forward a reserved port to Windows, so a browser there couldn't connect.
/// Also below Linux's ephemeral range (32768-60999).
pub const DEFAULT_WS_PORT: u16 = 31149;

/// How long a client may take to complete the WebSocket handshake.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// How often `modbusLive` is sent (see [`WsServer::send_map_live`]).
pub const MAP_LIVE_INTERVAL: Duration = Duration::from_millis(250);
/// Upper bound on the delay between broadcasting a message and sending it.
const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// A message sent to WebSocket clients.
#[derive(Debug, Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum WsMessage {
    Hello {
        group: String,
        port: u16,
        modbus_map: MapInfo,
    },
    Heartbeat {
        sent_at_ms: u64,
        payload: Vec<u8>,
        multicast_error: Option<String>,
    },
    ModbusLive {
        can_frames_rx: u64,
        can_frames_tx: u64,
        points: Vec<PointLive>,
    },
}

/// The Modbus map, as generated from `database/*.csv`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MapInfo {
    pub points: &'static [Point],
    pub tx_messages: &'static [TxMessage],
}

impl WsMessage {
    pub fn hello(heartbeat_port: u16) -> Self {
        Self::Hello {
            group: MULTICAST_GROUP.to_string(),
            port: heartbeat_port,
            modbus_map: MapInfo {
                points: POINTS,
                tx_messages: TX_MESSAGES,
            },
        }
    }

    pub fn modbus_live(bridge: &Bridge) -> Self {
        let status = bridge.status();
        Self::ModbusLive {
            can_frames_rx: status.can_frames_rx,
            can_frames_tx: status.can_frames_tx,
            points: bridge.map().live(),
        }
    }

    pub fn heartbeat(sent: &SentHeartbeat) -> Self {
        Self::Heartbeat {
            sent_at_ms: sent.sent_at_ms(),
            payload: sent.payload.clone(),
            multicast_error: sent.error.clone(),
        }
    }

    fn to_json(&self) -> Arc<str> {
        serde_json::to_string(self)
            .expect("WebSocket message serializes")
            .into()
    }
}

type Clients = Arc<Mutex<Vec<Sender<Arc<str>>>>>;

/// Running WebSocket server. Cheap to clone; its threads live until the
/// process exits.
#[derive(Clone)]
pub struct WsServer {
    local_addr: SocketAddr,
    clients: Clients,
}

impl WsServer {
    /// Serves clients on `bind` (port 0 picks a free port). `hello` is sent to
    /// each client right after it connects.
    ///
    /// Bind to a loopback address: clients are not authenticated.
    pub fn start(bind: SocketAddr, hello: &WsMessage) -> io::Result<Self> {
        let listener = TcpListener::bind(bind)?;
        let server = Self {
            local_addr: listener.local_addr()?,
            clients: Clients::default(),
        };
        crate::notice!("UI WebSocket listening on {}", server.url());
        let clients = Arc::clone(&server.clients);
        let hello = hello.to_json();
        thread::spawn(move || accept_loop(&listener, &clients, &hello));
        Ok(server)
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// `ws://` URL clients connect to.
    pub fn url(&self) -> String {
        format!("ws://{}", self.local_addr)
    }

    /// Sends `bridge`'s live Modbus map statistics to every client every
    /// [`MAP_LIVE_INTERVAL`], for as long as the process runs.
    pub fn send_map_live(&self, bridge: Arc<Bridge>) {
        let server = self.clone();
        let spawned = thread::Builder::new()
            .name("ws-map-live".into())
            .spawn(move || loop {
                thread::sleep(MAP_LIVE_INTERVAL);
                if !server.clients.lock().unwrap().is_empty() {
                    server.broadcast(&WsMessage::modbus_live(&bridge));
                }
            });
        if let Err(e) = spawned {
            crate::error!("cannot start sending Modbus map statistics: {e}");
        }
    }

    /// Sends `message` to every connected client.
    pub fn broadcast(&self, message: &WsMessage) {
        let json = message.to_json();
        // Clients whose connection has ended are dropped here.
        self.clients
            .lock()
            .unwrap()
            .retain(|tx| tx.send(Arc::clone(&json)).is_ok());
    }
}

fn accept_loop(listener: &TcpListener, clients: &Clients, hello: &Arc<str>) {
    for stream in listener.incoming().flatten() {
        let (tx, rx) = mpsc::channel();
        clients.lock().unwrap().push(tx);
        let hello = Arc::clone(hello);
        let peer = stream
            .peer_addr()
            .map_or_else(|_| "?".into(), |a| a.to_string());
        thread::spawn(move || match serve_client(stream, &rx, &hello) {
            Ok(()) => crate::info!("WebSocket client {peer} disconnected"),
            Err(e) => crate::info!("WebSocket client {peer} disconnected: {e}"),
        });
    }
}

/// Runs one client connection until it closes or fails.
fn serve_client(stream: TcpStream, rx: &Receiver<Arc<str>>, hello: &str) -> Result<(), WsError> {
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    let mut ws =
        tungstenite::accept(stream).map_err(|e| WsError::Io(io::Error::other(e.to_string())))?;
    // Short read timeout from now on, so queued messages are sent promptly.
    ws.get_ref().set_read_timeout(Some(POLL_INTERVAL))?;
    ws.send(Message::text(hello))?;
    crate::info!(
        "WebSocket client {} connected",
        ws.get_ref()
            .peer_addr()
            .map_or_else(|_| "?".into(), |a| a.to_string())
    );

    loop {
        loop {
            match rx.try_recv() {
                Ok(json) => ws.send(Message::text(&*json))?,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Ok(()),
            }
        }
        // Reading handles pings and the close handshake; clients send no data.
        match ws.read() {
            Ok(_) => {}
            Err(WsError::Io(e))
                if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(WsError::ConnectionClosed) => return Ok(()),
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_json_format() {
        let hello = WsMessage::hello(61148).to_json();
        assert!(
            hello.starts_with(
                r#"{"type":"hello","group":"ff02::eedc:1","port":61148,"modbusMap":{"points":["#
            ),
            "{hello}"
        );
        // The map compiled in (chosen at build time).
        if let Some(point) = crate::modbus_map::POINTS.first() {
            assert!(hello.contains(r#""points":[{"table":"#), "{hello}");
            assert!(
                hello.contains(&format!(r#""name":"{}""#, point.name)),
                "{hello}"
            );
        }
        if let Some(tx) = crate::modbus_map::TX_MESSAGES.first() {
            assert!(
                hello.contains(&format!(r#""txMessages":[{{"name":"{}""#, tx.name)),
                "{hello}"
            );
        }
        if crate::MODBUS_MAP_FILE == "none" {
            assert!(
                hello.contains(r#""modbusMap":{"points":[],"txMessages":[]}"#),
                "{hello}"
            );
        }
        let hb = WsMessage::Heartbeat {
            sent_at_ms: 5,
            payload: vec![1, 2],
            multicast_error: None,
        };
        assert_eq!(
            &*hb.to_json(),
            r#"{"type":"heartbeat","sentAtMs":5,"payload":[1,2],"multicastError":null}"#
        );
    }
}
