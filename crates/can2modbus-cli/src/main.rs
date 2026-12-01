//! `can2modbus` — stand-alone command-line binary.

use can2modbus_core::heartbeat::{
    HeartbeatConfig, HeartbeatReceiver, HeartbeatSender, ReceivedPacket, DEFAULT_PORT,
    DEFAULT_SERVICE_NAME, MULTICAST_GROUP,
};
use can2modbus_core::ws::{WsMessage, WsServer, DEFAULT_WS_PORT};
use can2modbus_core::{Bridge, BridgeConfig, Status, NAME, REPOSITORY, VERSION};
use clap::Parser;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr};
use std::process::ExitCode;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

#[derive(Parser, Debug)]
#[command(
    name = "can2modbus",
    version,
    about = "CAN to Modbus bridge",
    after_help = concat!("Project: ", env!("CARGO_PKG_REPOSITORY"))
)]
struct Args {
    /// CAN interface to listen on
    #[arg(long, default_value = "can0")]
    can_interface: String,

    /// Address for the Modbus TCP server
    #[arg(long, default_value = "0.0.0.0:502")]
    modbus_bind: String,

    /// Status print interval in milliseconds
    #[arg(long, default_value_t = 1000)]
    interval_ms: u64,

    /// Print status as JSON lines instead of human-readable text
    #[arg(long)]
    json: bool,

    /// Exit after this many seconds (runs until Ctrl+C if omitted)
    #[arg(long)]
    duration_secs: Option<u64>,

    /// Service name sent in the heartbeat
    #[arg(long, default_value = DEFAULT_SERVICE_NAME)]
    service_name: String,

    /// Serial number sent in the heartbeat (0 to 4294967295)
    #[arg(long, default_value_t = 0)]
    serial_number: u32,

    /// UDP port of the heartbeat multicast group [ff02::eedc:1]
    #[arg(long, default_value_t = DEFAULT_PORT)]
    heartbeat_port: u16,

    /// Network interface index for the heartbeat (0 = OS default)
    #[arg(long, default_value_t = 0)]
    heartbeat_interface: u32,

    /// Don't run the bridge; print heartbeats received from the multicast group
    #[arg(long)]
    listen: bool,

    /// Address of the WebSocket that shows this service's heartbeats in the UI
    #[arg(long, value_name = "ADDR", default_value_t = SocketAddr::from((Ipv4Addr::LOCALHOST, DEFAULT_WS_PORT)))]
    ws_bind: SocketAddr,

    /// Don't serve the WebSocket
    #[arg(long, conflicts_with = "ws_bind")]
    no_ws: bool,
}

/// Starts the UI WebSocket unless `--no-ws`. Failing to start it is only a
/// warning: the multicast heartbeat is what matters to other machines.
fn start_ws(args: &Args) -> Option<WsServer> {
    if args.no_ws {
        return None;
    }
    match WsServer::start(args.ws_bind, &WsMessage::hello(args.heartbeat_port)) {
        Ok(ws) => {
            eprintln!("UI WebSocket at {}", ws.url());
            Some(ws)
        }
        Err(e) => {
            eprintln!(
                "warning: no UI WebSocket, cannot listen on {}: {e}",
                args.ws_bind
            );
            None
        }
    }
}

fn print_status(status: &Status, json: bool) {
    if json {
        println!(
            "{}",
            serde_json::to_string(status).expect("status serializes")
        );
    } else {
        println!(
            "[{:?}] uptime={}s can_rx={} modbus_req={} errors={}",
            status.state,
            status.uptime_secs,
            status.can_frames_rx,
            status.modbus_requests,
            status.errors
        );
    }
}

/// UTC time of day, `HH:MM:SS.mmmZ`.
fn time_of_day(ms_since_epoch: u64) -> String {
    let ms = ms_since_epoch % 86_400_000;
    format!(
        "{:02}:{:02}:{:02}.{:03}Z",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

fn print_packet(packet: &ReceivedPacket, json: bool) {
    let received_at_ms = packet.received_at_ms();
    match packet.decode() {
        Ok(hb) if json => println!(
            "{}",
            serde_json::json!({
                "receivedAtMs": received_at_ms,
                "source": packet.source.to_string(),
                "serviceName": hb.service_name,
                "serialNumber": hb.serial_number,
                "sequenceNumber": hb.sequence_number,
            })
        ),
        Ok(hb) => println!(
            "{} from {}  service={} serial={} seq={}",
            time_of_day(received_at_ms),
            packet.source,
            hb.service_name,
            hb.serial_number,
            hb.sequence_number
        ),
        Err(e) => eprintln!(
            "{} from {}  undecodable packet ({} bytes): {e}",
            time_of_day(received_at_ms),
            packet.source,
            packet.payload.len()
        ),
    }
}

fn ctrl_c_channel() -> Receiver<()> {
    let (tx, rx) = mpsc::channel();
    ctrlc::set_handler(move || {
        let _ = tx.send(());
    })
    .expect("failed to install Ctrl+C handler");
    rx
}

fn listen(args: &Args, stop: &Receiver<()>, deadline: Option<Instant>) -> ExitCode {
    let receiver = match HeartbeatReceiver::bind(args.heartbeat_port, args.heartbeat_interface) {
        Ok(r) => r,
        Err(e) => {
            eprintln!(
                "error: cannot join [{MULTICAST_GROUP}]:{}: {e}",
                args.heartbeat_port
            );
            return ExitCode::FAILURE;
        }
    };
    receiver
        .set_read_timeout(Some(Duration::from_millis(200)))
        .expect("set read timeout");
    if !args.json {
        eprintln!(
            "Listening for heartbeats on [{MULTICAST_GROUP}]:{} (Ctrl+C to stop)",
            args.heartbeat_port
        );
    }

    loop {
        if !matches!(stop.try_recv(), Err(TryRecvError::Empty))
            || deadline.is_some_and(|d| Instant::now() >= d)
        {
            return ExitCode::SUCCESS;
        }
        match receiver.recv() {
            Ok(packet) => print_packet(&packet, args.json),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(e) => {
                eprintln!("error: receive failed: {e}");
                return ExitCode::FAILURE;
            }
        }
    }
}

fn run(args: &Args, stop: &Receiver<()>, deadline: Option<Instant>) -> ExitCode {
    let ws = start_ws(args);
    let config = HeartbeatConfig {
        service_name: args.service_name.clone(),
        serial_number: args.serial_number,
        port: args.heartbeat_port,
        interface: args.heartbeat_interface,
    };
    let heartbeat = match HeartbeatSender::start_with_observer(config, move |sent| {
        if let Some(ws) = &ws {
            ws.broadcast(&WsMessage::heartbeat(sent));
        }
    }) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("error: cannot start heartbeat: {e}");
            return ExitCode::FAILURE;
        }
    };

    let bridge = Bridge::new(BridgeConfig {
        can_interface: args.can_interface.clone(),
        modbus_bind: args.modbus_bind.clone(),
    });

    if !args.json {
        eprintln!("{NAME} v{VERSION} — {REPOSITORY}");
        eprintln!(
            "CAN {} -> Modbus {} (Ctrl+C to stop)",
            bridge.config().can_interface,
            bridge.config().modbus_bind
        );
        eprintln!(
            "Heartbeat to [{MULTICAST_GROUP}]:{} every second (service={}, serial={})",
            args.heartbeat_port, args.service_name, args.serial_number
        );
    }

    bridge.start();
    let interval = Duration::from_millis(args.interval_ms.max(10));
    let mut reported_errors = 0;

    loop {
        // Wakes early on Ctrl+C, and never sleeps past the deadline.
        let wait = deadline.map_or(interval, |d| {
            interval.min(d.saturating_duration_since(Instant::now()))
        });
        if stop.recv_timeout(wait).is_ok() {
            break;
        }
        print_status(&bridge.status(), args.json);
        if heartbeat.errors() > reported_errors {
            reported_errors = heartbeat.errors();
            eprintln!(
                "warning: {reported_errors} heartbeat send error(s), last: {}",
                heartbeat.last_error().unwrap_or_default()
            );
        }
        if deadline.is_some_and(|d| Instant::now() >= d) {
            break;
        }
    }

    bridge.stop();
    print_status(&bridge.status(), args.json);
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    let args = Args::parse();
    let stop = ctrl_c_channel();
    let deadline = args
        .duration_secs
        .map(|s| Instant::now() + Duration::from_secs(s));

    if args.listen {
        listen(&args, &stop, deadline)
    } else {
        run(&args, &stop, deadline)
    }
}
