# CAN2Modbus

A CAN to Modbus bridge written in Rust. It ships two ways:

- **`can2modbus`** – a stand-alone command-line binary for Linux, macOS and Windows.
- **CAN2Modbus desktop app** – the same bridge running inside a [Tauri](https://tauri.app)
  app, with a TypeScript UI that shows its live status. Packaged as
  `.deb`/`.rpm`/`.AppImage` (Linux), `.app`/`.dmg` (macOS) and `.msi`/`.exe` (Windows).

> The bridge currently **simulates** traffic. Real CAN reception and the Modbus
> server go in `run_worker` in `crates/can2modbus-core/src/lib.rs`.

## Layout

```
Cargo.toml                 Rust workspace (version + repository URL live here)
proto/heartbeat.proto      Heartbeat packet definition (Rust + TS are generated from it)
buf.gen.yaml               TypeScript code generation config (-> src/gen/)
dbc/*.dbc                  CAN databases (Rust is generated from them)
crates/can2modbus-core/    Bridge, heartbeat and logging, shared by the CLI and the app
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
cargo run -- --can-interface can0 --modbus-bind 0.0.0.0:502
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
