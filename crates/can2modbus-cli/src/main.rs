//! `can2modbus` — stand-alone command-line binary.

use can2modbus_core::can::{self, slcan, CanInterface};
use can2modbus_core::heartbeat::{
    HeartbeatConfig, HeartbeatReceiver, HeartbeatSender, ReceivedPacket, DEFAULT_PORT,
    DEFAULT_SERVICE_NAME, MULTICAST_GROUP,
};
use can2modbus_core::logging::{self, Level, LogConfig};
use can2modbus_core::modbus;
use can2modbus_core::ws::{WsMessage, WsServer, DEFAULT_WS_PORT};
use can2modbus_core::{error, info, notice, warning};
use can2modbus_core::{
    Bridge, BridgeConfig, Status, CAN_BITRATE_ENV, CAN_INTERFACE_ENV, MODBUS_BIND_ENV, NAME,
    REPOSITORY,
};
use clap::Parser;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Parser, Debug)]
#[command(
    name = "can2modbus",
    version,
    about = "CAN to Modbus bridge",
    after_help = concat!("Project: ", env!("CARGO_PKG_REPOSITORY"))
)]
struct Args {
    /// CAN interface: a SocketCAN interface such as can0 (Linux only),
    /// `slcan` (the CANable adapter plugged in), `slcan:<serial port>`
    /// (e.g. slcan:COM5, slcan:/dev/cu.usbmodem1101, slcan:/dev/ttyACM0),
    /// or a simulator: `sim` (every mapped signal sweeps through a range),
    /// `bms-sim` (a SimpBMS), `inv-sim` (a DTI HV500 inverter that obeys the
    /// Modbus commands). The default is chosen at build time (scripts/config.sh
    /// or scripts/config.ps1)
    #[arg(long, value_name = "IF", env = CAN_INTERFACE_ENV, default_value = can::DEFAULT_INTERFACE)]
    can_interface: CanInterface,

    /// CAN bitrate in bit/s for slcan: 10000 to 1000000 [default: 500000].
    /// SocketCAN interfaces keep the bitrate set with `ip link`
    #[arg(long, value_name = "BPS", env = CAN_BITRATE_ENV, value_parser = parse_bitrate)]
    can_bitrate: Option<u32>,

    /// Print the serial ports (to find an slcan adapter) and exit
    #[arg(long)]
    list_can_ports: bool,

    /// Address and port of the Modbus TCP server, e.g. 0.0.0.0:502 = all
    /// network interfaces, 127.0.0.1:502 = this computer only, or one
    /// interface's address. The default is chosen at build time. On Linux, ports below 1024 (such as
    /// 502) need root or CAP_NET_BIND_SERVICE
    #[arg(long, value_name = "ADDR:PORT", env = MODBUS_BIND_ENV, default_value = modbus::DEFAULT_BIND_TEXT)]
    modbus_bind: SocketAddr,

    /// How often to check the status, in milliseconds. It is logged (notice)
    /// when it changes; with --json it is printed every time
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

    /// Log level: error, warning, notice, info or debug
    #[arg(long, value_name = "LEVEL", env = logging::LEVEL_ENV, default_value_t = Level::Notice)]
    log_level: Level,

    /// Log file [default: can2modbus.log in the per-user log directory]
    #[arg(long, value_name = "PATH", env = logging::FILE_ENV)]
    log_file: Option<PathBuf>,

    /// Log to the console only
    #[arg(long, conflicts_with = "log_file")]
    no_log_file: bool,
}

fn parse_bitrate(s: &str) -> Result<u32, String> {
    let bitrate = s.parse().map_err(|e| format!("{e}"))?;
    slcan::bitrate_command(bitrate).map_err(|e| e.to_string())?;
    Ok(bitrate)
}

/// Log file name in the default log directory.
const LOG_FILE_NAME: &str = "can2modbus.log";

/// Starts the UI WebSocket unless `--no-ws`. Failing to start it is only a
/// warning: the multicast heartbeat is what matters to other machines.
fn start_ws(args: &Args) -> Option<WsServer> {
    if args.no_ws {
        return None;
    }
    match WsServer::start(args.ws_bind, &WsMessage::hello(args.heartbeat_port)) {
        Ok(ws) => Some(ws),
        Err(e) => {
            warning!("no UI WebSocket: cannot listen on {}: {e}", args.ws_bind);
            None
        }
    }
}

fn list_can_ports() -> ExitCode {
    match slcan::list_ports() {
        Ok(ports) if ports.is_empty() => println!("no serial ports found"),
        Ok(ports) => {
            for port in ports {
                let mark = if port.is_canable { "  <- CANable" } else { "" };
                println!("slcan:{:<28} {}{mark}", port.name, port.description);
            }
        }
        Err(e) => {
            // Runs before logging is set up, so no log file is written.
            eprintln!("cannot list serial ports: {e}");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

/// The parts of the status worth logging when they change: not the uptime
/// or the frame and request counters, which change all the time.
fn status_key(status: &Status) -> String {
    format!(
        "{:?} {} {:?} {:?} {:?} {}",
        status.state,
        status.can_connected,
        status.can_error,
        status.modbus_address,
        status.modbus_error,
        status.errors
    )
}

/// Prints the status as a JSON line (--json), or logs it as a notice if it
/// changed since `last`.
fn report_status(status: &Status, json: bool, last: &mut Option<String>) {
    if json {
        println!(
            "{}",
            serde_json::to_string(status).expect("status serializes")
        );
        return;
    }
    let key = status_key(status);
    if last.as_ref() == Some(&key) {
        return;
    }
    *last = Some(key);
    notice!(
        "[{:?}] can={} can_rx={} modbus={} modbus_req={} errors={}",
        status.state,
        if status.can_connected { "up" } else { "down" },
        status.can_frames_rx,
        status
            .modbus_address
            .map_or("down".to_string(), |a| a.to_string()),
        status.modbus_requests,
        status.errors
    );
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
                "modbusAddr": hb.modbus_addr,
                "canInterface": hb.can_interface,
                "modbusBind": hb.modbus_bind,
                "dbc": hb.dbc,
            })
        ),
        Ok(hb) => println!(
            "{} from {}  service={} serial={} seq={} modbus={} can={} bind={} dbc={}",
            time_of_day(received_at_ms),
            packet.source,
            hb.service_name,
            hb.serial_number,
            hb.sequence_number,
            if hb.modbus_addr.is_empty() {
                "down"
            } else {
                hb.modbus_addr.as_str()
            },
            hb.can_interface,
            hb.modbus_bind,
            if hb.dbc.is_empty() {
                "none"
            } else {
                hb.dbc.as_str()
            }
        ),
        Err(e) => warning!(
            "undecodable packet from {} ({} bytes): {e}",
            packet.source,
            packet.payload.len()
        ),
    }
}

/// Ctrl+C asks the program to stop; a second Ctrl+C exits at once, in case
/// stopping hangs.
fn ctrl_c_channel() -> Receiver<()> {
    let (tx, rx) = mpsc::channel();
    let mut pressed = false;
    ctrlc::set_handler(move || {
        if pressed {
            warning!("second Ctrl+C: exiting without finishing the shutdown");
            std::process::exit(130);
        }
        pressed = true;
        let _ = tx.send(());
    })
    .expect("failed to install Ctrl+C handler");
    rx
}

fn listen(args: &Args, stop: &Receiver<()>, deadline: Option<Instant>) -> ExitCode {
    let receiver = match HeartbeatReceiver::bind(args.heartbeat_port, args.heartbeat_interface) {
        Ok(r) => r,
        Err(e) => {
            error!(
                "cannot join [{MULTICAST_GROUP}]:{}: {e}",
                args.heartbeat_port
            );
            return ExitCode::FAILURE;
        }
    };
    receiver
        .set_read_timeout(Some(Duration::from_millis(200)))
        .expect("set read timeout");
    notice!(
        "listening for heartbeats on [{MULTICAST_GROUP}]:{} (Ctrl+C to stop)",
        args.heartbeat_port
    );

    loop {
        if !matches!(stop.try_recv(), Err(TryRecvError::Empty))
            || deadline.is_some_and(|d| Instant::now() >= d)
        {
            notice!("stopped listening");
            return ExitCode::SUCCESS;
        }
        match receiver.recv() {
            Ok(packet) => print_packet(&packet, args.json),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(e) => {
                error!("receive failed: {e}");
                return ExitCode::FAILURE;
            }
        }
    }
}

fn run(args: &Args, stop: &Receiver<()>, deadline: Option<Instant>) -> ExitCode {
    // Started first, so the first heartbeat already carries the Modbus address.
    let bridge = Arc::new(Bridge::new(BridgeConfig {
        can_interface: args.can_interface.clone(),
        can_bitrate: args.can_bitrate,
        modbus_bind: args.modbus_bind,
    }));
    bridge.start();

    let ws = start_ws(args);
    if let Some(ws) = &ws {
        ws.send_map_live(Arc::clone(&bridge));
    }
    let config = HeartbeatConfig {
        service_name: args.service_name.clone(),
        serial_number: args.serial_number,
        port: args.heartbeat_port,
        interface: args.heartbeat_interface,
        ..HeartbeatConfig::default()
    }
    .describe(bridge.config());
    let (addr_bridge, sent_bridge) = (Arc::clone(&bridge), Arc::clone(&bridge));
    let heartbeat = match HeartbeatSender::start_with(
        config,
        move || addr_bridge.modbus_address(),
        move |sent| {
            // Heartbeat sequence number -> Modbus input registers 0–1.
            sent_bridge.record_heartbeat(sent);
            if let Some(ws) = &ws {
                ws.broadcast(&WsMessage::heartbeat(sent));
            }
        },
    ) {
        Ok(h) => h,
        Err(e) => {
            error!("cannot start heartbeat: {e}");
            return ExitCode::FAILURE;
        }
    };

    notice!("running (Ctrl+C to stop)");
    let interval = Duration::from_millis(args.interval_ms.max(10));
    let mut last_status = None;

    loop {
        // Wakes early on Ctrl+C, and never sleeps past the deadline.
        let wait = deadline.map_or(interval, |d| {
            interval.min(d.saturating_duration_since(Instant::now()))
        });
        if stop.recv_timeout(wait).is_ok() {
            notice!("Ctrl+C received, shutting down (Ctrl+C again to exit at once)");
            break;
        }
        report_status(&bridge.status(), args.json, &mut last_status);
        if deadline.is_some_and(|d| Instant::now() >= d) {
            info!("--duration-secs reached, shutting down");
            break;
        }
    }

    bridge.stop();
    report_status(&bridge.status(), args.json, &mut last_status);
    notice!(
        "exiting; {} heartbeat(s) sent, {} failed",
        heartbeat.sent(),
        heartbeat.errors()
    );
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    let args = Args::parse();
    if args.list_can_ports {
        return list_can_ports();
    }
    logging::init(
        NAME,
        &LogConfig {
            level: args.log_level,
            file: if args.no_log_file {
                None
            } else {
                args.log_file
                    .clone()
                    .or_else(|| logging::default_log_file(LOG_FILE_NAME))
            },
        },
    );
    info!("project {REPOSITORY}");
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
