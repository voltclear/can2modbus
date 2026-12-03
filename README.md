# CAN2Modbus

A CAN to Modbus bridge written in Rust. It ships two ways:

- **`can2modbus`** – a stand-alone command-line binary for Linux, macOS and Windows.
- **CAN2Modbus desktop app** – the same bridge running inside a [Tauri](https://tauri.app)
  app, with a TypeScript UI that shows its live status. Packaged as
  `.deb`/`.rpm`/`.AppImage` (Linux), `.app`/`.dmg` (macOS) and `.msi`/`.exe` (Windows).

> The bridge receives CAN frames (SocketCAN or SLCAN, see [CAN interfaces](#can-interfaces))
> and runs a [Modbus TCP server](#modbus-server). The DBC signals listed in a
> [Modbus map](#modbus-map) file are served as registers, and client writes are
> sent as CAN frames. What's still missing is in [TODO.md](TODO.md).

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

## Modbus server

By default the bridge serves Modbus TCP on **`127.0.0.1:502`** (the standard
Modbus port), so only clients on the same computer can connect (to `127.0.0.1`,
port 502). To accept clients from the network, listen on all interfaces with
`--modbus-bind 0.0.0.0:502`; clients then connect to the computer's IP address.

**Ports below 1024 on Linux**, including the default 502,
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

## Modbus map

Which DBC signals the Modbus server serves, and where, is defined per DBC
file in a **map file** with the same name and the extension `.csv`, in the same
directory: `dbc/example.csv` maps signals of `dbc/example.dbc`. Only the
signals listed are mapped. A DBC file without a map file maps nothing; a map
file without a DBC file fails the build.

```csv
table,address,signal,type,scale,word_order,description
INPUT_REGISTER,2,BMS.PackVoltage,u16,10,,Pack voltage in 0.1 V
INPUT_REGISTER,7,BMS.MaxChargeVoltage,f32,,,Maximum charge voltage in V
INPUT_STATUS,0,CHARGER.Enable,,,,Charger enable as last seen on the bus
COIL,0,CHARGER.Enable,,,,Write 1 to enable the charger
HOLDING_REGISTER,0,CHARGER.RequestedVoltage,u16,10,,Requested voltage in 0.1 V
```

Lines starting with `#` are comments; fields containing commas are quoted.

| Column | Required | Meaning |
|---|---|---|
| `table` | yes | `COIL`, `INPUT_STATUS`, `HOLDING_REGISTER` or `INPUT_REGISTER` |
| `address` | yes | First address, 0-based as sent on the wire (0–65535, or `0x` hex). Client software often shows input register 0 as 30001, holding register 0 as 40001 |
| `signal` | yes | `Source.Signal`, where Source is the node that sends the message (`BO_ … BMS`), e.g. `BMS.PackVoltage`. If that is ambiguous, `Source.Message.Signal` |
| `type` | registers | `u16`, `i16` (one register); `u32`, `i32`, `f32` (two consecutive registers). Empty or `bool` for coils and input statuses |
| `scale` | no | Register = physical value × scale, rounded; default 1. `raw` = the raw CAN value |
| `word_order` | no | For 32-bit types: `high_first` (default) or `low_first` |
| `description` | no | Shown in the app; defaults to the DBC comment |

**Direction.** Input registers and input statuses are read-only: received CAN
frames update them. Holding registers and coils are read/write: they show the
value from the bus, and a client write (functions 05, 06, 15, 16) is checked
against the signal's DBC range and then sent in its CAN message, right away and
then every `GenMsgCycleTime` (only on writes if the message has none). Signals
of that message that no client wrote are sent as 0. Writes to addresses that
aren't mapped get exception 02, values out of range exception 03.

**Checks.** `build.rs` checks every map file against its DBC file before
generating code, and fails the build with `dbc/<name>.csv:<line>: …` for:

- a signal that isn't in the DBC (with a "did you mean"), or an ambiguous one;
- a non-boolean signal (not 1-bit unsigned) in `COIL`/`INPUT_STATUS`, or a
  missing or wrong `type`;
- a DBC range × scale that doesn't fit the type (e.g. `PackCurrent`
  −3276.8…3276.7 A × 10 needs `i16`, not `u16`);
- overlapping addresses in a table, across all map files (each table has its
  own addresses), addresses past 65535, or input registers 0–1 (reserved for
  the heartbeat sequence number);
- a multiplexed signal in a writable table (readable ones update when their
  group arrives), float or extended-multiplexed signals, CAN FD messages.

Losing resolution (e.g. 0.1 V steps with scale 1) is only a warning.

The generated code (`crates/can2modbus-core/src/modbus_map/generated/`, not
committed) reads and writes the signals with the dbc-codegen code, so it
can't get out of step with the DBC file.

The app's **Modbus map** tab documents the map: one table per Modbus table
(coil status, input status, holding registers, input registers), headed with
its direction of data flow (CAN → Modbus for read-only, CAN ⇄ Modbus for
read/write), and every register with its signal (click it for the description,
encoding and CAN details), measured update rate, value and unit.
With `--can-interface sim`, the mapped messages are simulated at their cycle time,
so this works without hardware.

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

[dbc/example.dbc](dbc/example.dbc) is an example (a BMS/charger pair)
To add, change or remove DBC files, just edit `dbc/` and run:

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

