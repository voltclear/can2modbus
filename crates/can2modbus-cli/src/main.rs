//! `can2modbus` — stand-alone command-line binary.

use can2modbus_core::{Bridge, BridgeConfig, Status, NAME, REPOSITORY, VERSION};
use clap::Parser;
use std::sync::mpsc;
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

fn main() {
    let args = Args::parse();

    let (tx, rx) = mpsc::channel();
    ctrlc::set_handler(move || {
        let _ = tx.send(());
    })
    .expect("failed to install Ctrl+C handler");

    let bridge = Bridge::new(BridgeConfig {
        can_interface: args.can_interface,
        modbus_bind: args.modbus_bind,
    });

    if !args.json {
        eprintln!("{NAME} v{VERSION} — {REPOSITORY}");
        eprintln!(
            "CAN {} -> Modbus {} (Ctrl+C to stop)",
            bridge.config().can_interface,
            bridge.config().modbus_bind
        );
    }

    bridge.start();
    let deadline = args
        .duration_secs
        .map(|s| Instant::now() + Duration::from_secs(s));
    let interval = Duration::from_millis(args.interval_ms.max(10));

    loop {
        // Wakes early on Ctrl+C.
        if rx.recv_timeout(interval).is_ok() {
            break;
        }
        print_status(&bridge.status(), args.json);
        if deadline.is_some_and(|d| Instant::now() >= d) {
            break;
        }
    }

    bridge.stop();
    print_status(&bridge.status(), args.json);
}
