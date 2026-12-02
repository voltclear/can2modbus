# CAN2Modbus

A CAN to Modbus bridge written in Rust. It ships two ways:

- **`can2modbus`** – a stand-alone command-line binary for Linux, macOS and Windows.
- **CAN2Modbus desktop app** – the same bridge running inside a [Tauri](https://tauri.app)
  app, with a TypeScript UI that shows its live status. Packaged as
  `.deb`/`.rpm`/`.AppImage` (Linux), `.app`/`.dmg` (macOS) and `.msi`/`.exe` (Windows).

> The bridge receives CAN frames (SocketCAN or SLCAN, see [CAN interfaces](#can-interfaces))
> and runs a read-only [Modbus TCP server](#modbus-server). CAN signals are not
> mapped to registers yet; see [TODO.md](TODO.md).

## Layout

```
Cargo.toml                 Rust workspace (version + repository URL live here)
proto/heartbeat.proto      Heartbeat packet definition (Rust + TS are generated from it)
buf.gen.yaml               TypeScript code generation config (-> src/gen/)
dbc/*.dbc                  CAN databases (Rust is generated from them)
crates/can2modbus-core/    Bridge, CAN backends, Modbus server, heartbeat and logging, shared by the CLI and the app
crates/can2modbus-cli/     `can2modbus` binary
src-tauri/                 Tauri app (Rust side: commands exposing the bridge)
src/, index.html           TypeScript frontend (Vite)
```

## Prerequisites

- [Rust](https://rustup.rs) 1.89 or newer, installed via rustup (distro packages such as Ubuntu's `cargo`/`rustc` are usually too old)
- [Node.js](https://nodejs.org) 20+ (only for the frontend / desktop app)
- For the desktop app, the Tauri system dependencies for your OS:
  <https://tauri.app/start/prerequisites/>
  (on Debian/Ubuntu: `libwebkit2gtk-4.1-dev libappindicator3-dev librsvg2-dev patchelf`)

## 1. Command-line binary

Needs only Rust; the root `cargo` commands skip the Tauri crate.

```bash
cargo run -- --help
cargo run -- --can-interface can0 --modbus-bind 0.0.0.0:502   # serve the network on the standard port
cargo run -- --can-interface slcan:COM5 --can-bitrate 250000
cargo run -- --can-interface sim          # simulated CAN traffic, no hardware
cargo run -- --json --duration-secs 5     # JSON status lines, exit after 5s
cargo build --release                     # -> target/release/can2modbus(.exe)
```

Build the binary for every OS natively on that OS (or let the Release workflow do it).

## 2. Frontend only, in the browser (developer mode)

Run the TypeScript UI in a normal browser, without Tauri, with hot reload:

```bash
npm install
npm run dev          # http://localhost:1420
cargo run            # in a second terminal: the Rust service, for live heartbeats
```

The bridge status card uses a mock backend; the page shows "Browser dev mode
(mock backend)" so it is clear which backend is active. The heartbeat table is
real: the page connects to the running service's WebSocket on
`ws://127.0.0.1:61149` (override with `VITE_HEARTBEAT_WS_URL`) and reconnects
automatically whenever the service is (re)started.

`npm run build` type-checks and builds the static frontend to `dist/`.

## 3. Desktop app (Tauri)

```bash
npm install
npm run app:dev      # run the app with hot reload (real Rust backend)
npm run app:build    # package installers -> target/release/bundle/
```

Tauri builds installers for the OS it runs on; use the Release workflow to get all three.

## CAN interfaces

`--can-interface` (or `CAN2MODBUS_CAN_INTERFACE`) chooses the backend
(`crates/can2modbus-core/src/can/`):

| Interface | Backend | Platforms |
|---|---|---|
| `can0`, `vcan0`, … | SocketCAN | Linux (default: `can0`) |
| `slcan` | SLCAN, the one CANable adapter plugged in | Linux, macOS, Windows (default on macOS/Windows) |
| `slcan:<port>` | SLCAN on that serial port | Linux, macOS, Windows |
| `sim` | simulated frames (ID 0x7FF every 50 ms) | all |

**SocketCAN** is for Linux, including the embedded target. The interface must
already be configured and up; this program doesn't change its bitrate:

```bash
sudo ip link set can0 type can bitrate 500000
sudo ip link set can0 up
```

**SLCAN** is for CANable-style USB adapters such as the MKS CANable 2.0 with
its stock (slcan) firmware. The adapter shows up as a serial port and needs no
driver. The bitrate is set by this program with `--can-bitrate` (or
`CAN2MODBUS_CAN_BITRATE`): 10000, 20000, 50000, 100000, 125000, 250000,
500000 (default), 750000 or 1000000.

```bash
cargo run -- --list-can-ports                         # find the adapter's port
cargo run -- --can-interface slcan:COM5               # Windows
cargo run -- --can-interface slcan:/dev/cu.usbmodem1101   # macOS
cargo run -- --can-interface slcan:/dev/ttyACM0       # Linux
```

The desktop app takes the same `--can-interface` / `--can-bitrate` options and
environment variables, e.g. `CAN2MODBUS_CAN_INTERFACE=sim npm run app:dev`.

If the interface can't be opened, or breaks (e.g. the adapter is unplugged),
the bridge keeps running and retries every second. The status shows the CAN
link state and the reason (`canConnected`, `canError`), and each new failure
counts as an error. Received frames are logged at `--log-level debug`. Only
classic CAN is supported for now; see [TODO.md](TODO.md) for CAN FD and the
SLCAN speed limit.

## Modbus server

By default the bridge serves Modbus TCP on **`127.0.0.1:512`**, so only clients
on the same computer can connect (to `127.0.0.1`, port 512). To accept clients
from the network, listen on all interfaces, e.g. `--modbus-bind 0.0.0.0:512`
(or the standard Modbus port, `0.0.0.0:502`); clients then connect to the
computer's IP address. The UI
shows the address and whether the server is listening, and every heartbeat
carries it in `modbus_addr`. In browser dev mode the UI takes it from the
service's heartbeats, since the mock backend can't know it. Change it
with `--modbus-bind <ADDR>` or `CAN2MODBUS_MODBUS_BIND` (CLI and desktop app).

| Function | Registers | Content |
|---|---|---|
| 04 Read Input Registers | 0–1 (30001–30002) | heartbeat `sequence_number`, 32-bit unsigned, high word first (goes up once per second) |
| 04 Read Input Registers | 2–15 (30003–30016) | 0 for now (CAN signals go here) |
| anything else | | exception 01 (Illegal Function) |

Register 0 is the high word and register 1 the low word, so the value is
`reg0 × 65536 + reg1`. In most Modbus tools that is "32-bit unsigned, big-endian"
(also called ABCD). The registers match the `sequence_number` of the latest
heartbeat, so they keep counting while the bridge is stopped and started, and
start again from 0 when the service restarts. Reads outside 0–15 get exception
02 (Illegal Data Address). Any unit ID is
accepted. The server starts and stops with the bridge (Start/Stop in the app).

**Ports below 1024 on Linux**, including the default 512 and the standard 502,
are privileged: as a normal user, starting the server fails with "Permission
denied". The bridge keeps running and reports the
error. Either run as root (typical for the embedded target), allow the binary
to use low ports, or use a port of 1024 or above for development:

```bash
sudo setcap cap_net_bind_service=+ep target/release/can2modbus
cargo run -- --modbus-bind 0.0.0.0:1502
```

Windows and macOS allow these ports without extra rights (Windows may ask to
allow the program through the firewall when listening on the network).

## Heartbeat

Every running instance (CLI or desktop app) sends a heartbeat once per second as
a UDP datagram to the IPv6 link-local multicast group **`[ff02::eedc:1]:61148`**.
The payload is the protobuf message `Heartbeat` from
[proto/heartbeat.proto](proto/heartbeat.proto):

| Field             | Type     | Default        |                              |
|-------------------|----------|----------------|------------------------------|
| `service_name`    | `string` | `"can2modbus"` | `--service-name`             |
| `serial_number`   | `uint32` | `0`            | `--serial-number`            |
| `sequence_number` | `uint32` | starts at `0`  | +1 per packet, wraps at 2³²  |
| `modbus_addr`     | `string` | `""`           | Modbus server address, e.g. `0.0.0.0:1502`; empty while it isn't running |

A Modbus client can find the service from the heartbeat: connect to the
packet's source IP on the port in `modbus_addr` (`0.0.0.0` or `::` means the
server listens on every interface).

The service delivers each heartbeat two ways:

```
                   ┌─ UDP multicast [ff02::eedc:1]:61148 ──► other machines (e.g. Modbus
Rust service ──────┤                                         clients discovering the service)
(CLI or app)       └─ WebSocket ws://127.0.0.1:… ──────────► UI (visualization only)
```

- **Multicast** exposes the service on the network.
- **WebSocket** (`crates/can2modbus-core/src/ws.rs`) pushes the same packets
  straight to the UI, because browsers can't receive UDP multicast. The UI
  decodes them and shows them with the time it received them. The CLI serves
  it on `127.0.0.1:61149` (`--ws-bind` to change, `--no-ws` to disable); the
  desktop app on a free loopback port it passes to its frontend. There is no
  authentication, so keep it on a loopback address.

WebSocket messages are JSON; `payload` is the protobuf `Heartbeat` exactly as
multicast:

```json
{"type":"hello","group":"ff02::eedc:1","port":61148}
{"type":"heartbeat","sentAtMs":1764553530717,"payload":[10,10,…],"multicastError":null}
```

From a terminal:

```bash
cargo run -- --listen                     # see what the network sees: print received multicast heartbeats
cargo run -- --heartbeat-interface 2      # multicast on a specific interface index (0 = OS default)
```

Code is generated from the `.proto` automatically; you never edit generated files:

- **Rust:** `crates/can2modbus-core/build.rs` runs prost on every `cargo build`
  (`protoc` is bundled via `protoc-bin-vendored`).
- **TypeScript:** `npm run dev`, `npm run build` and the Tauri commands run
  `npm run proto:gen` (buf + protobuf-es) into `src/gen/`. After editing the
  `.proto` while `npm run dev` is running, restart it or run `npm run proto:gen`.

## CAN messages from DBC files

Every `.dbc` file in [dbc/](dbc/) is turned into a Rust module at build time by
`crates/can2modbus-core/build.rs`, using [dbc-codegen](https://github.com/oxibus/dbc-codegen):

```
crates/can2modbus-core/src/can_messages/
  mod.rs               re-exports the generated modules
  generated/           never edit:
    mod.rs
    <name>.rs            one module per DBC, regenerated when dbc/ changes
    <name>_tests.rs      generated round-trip tests for every message in it
  test/                hand-written tests, run by `cargo test`
    mod.rs, dbc_example.rs
```

[dbc/example.dbc](dbc/example.dbc) is an example (a BMS/charger pair) that
becomes `can2modbus_core::can_messages::example`:

```rust
use can2modbus_core::can_messages::example::*;
use embedded_can::Frame;

// Build a message to send: physical values in, range-checked against the DBC.
let tx = BmsStatus::new(400.0, -12.5, 80.0, BmsStatusState::Charging, -10)?;
let (id, bytes) = (tx.id(), tx.data());

// Decode a received frame by CAN ID + payload.
match Messages::from_can_message(id, bytes)? {
    Messages::BmsStatus(m) => println!("{} V, {} A", m.pack_voltage(), m.pack_current()),
    other => println!("{other:?}"),
}
```

Per message you get a struct with getters/setters per signal (scaled values and
`*_raw_val` variants), `MESSAGE_ID`, `MESSAGE_SIZE`, `MESSAGE_CYCLE_TIME_MS`
(from `GenMsgCycleTime`), enums for value tables (`VAL_`), multiplexed signal
groups, and the `embedded_can::Frame` trait. Module names are the file name in
snake_case, e.g. `dbc/BmsV2.dbc` -> `can_messages::bms_v2`.
Every DBC file is tested automatically: `build.rs` generates `<name>_tests.rs`
with one test per message, which checks that the raw bytes round-trip, that
`Messages::from_can_message` decodes the message's CAN ID to the right type,
that every signal can be read, and that wrong-size payloads are rejected. To
add, change or remove DBC files, just edit `dbc/` and run:

```bash
cargo test -p can2modbus-core
```

Tests for specific signal values are hand-written in `test/` (declare each file
in `test/mod.rs`); `test/dbc_example.rs` covers `dbc/example.dbc`.

## Logging

Logs go to the console (stderr) and to a log file. Levels, most to least
severe: **ERROR, WARNING, NOTICE, INFO, DEBUG**. The default is **NOTICE**;
messages below the chosen level are dropped. The level is set at startup:

| | CLI | Desktop app |
|---|---|---|
| Level | `--log-level debug` | `--log-level debug` |
| File | `--log-file <path>` / `--no-log-file` | `--log-file <path>` / `--no-log-file` |
| Environment | `CAN2MODBUS_LOG_LEVEL`, `CAN2MODBUS_LOG_FILE` | same |
| Default file | `can2modbus.log` | `can2modbus-app.log` |

Default log directory: `~/.local/share/can2modbus/logs/` (Linux),
`~/Library/Application Support/can2modbus/logs/` (macOS),
`%LOCALAPPDATA%\can2modbus\logs\` (Windows). A file over 10 MB is moved to
`<file>.1` at startup. During development, the environment variable is the
easiest way to set the desktop app's level, e.g.
`CAN2MODBUS_LOG_LEVEL=debug npm run app:dev`.

## Releases

Push a tag to build everything on GitHub Actions and attach it to a draft release:

```bash
git tag v0.1.0
git push origin v0.1.0
```

When bumping the version, update `Cargo.toml` (`[workspace.package]`),
`src-tauri/tauri.conf.json` and `package.json`.

## Project URL

The GitHub URL shown in the app and in `can2modbus --help` comes from
`repository` in the root `Cargo.toml`. Update it there once the repository exists.

## License

MIT – see [LICENSE](LICENSE). Free to use, modify and redistribute; provided
without warranty.
