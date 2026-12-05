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
database/*.dbc                  CAN databases (Rust is generated from them)
database/*.csv                  Modbus maps, one per DBC file (see Modbus map)
scripts/config.sh, .ps1    choose the build options, generate the code, run the tests (BUILD.md)
scripts/build.sh, .ps1     build with those options (BUILD.md)
crates/can2modbus-core/    Bridge, CAN backends, Modbus server, heartbeat and logging, shared by the CLI and the app
crates/can2modbus-cli/     `can2modbus` binary
src-tauri/                 Tauri app (Rust side: commands exposing the bridge)
src/, index.html           TypeScript frontend (Vite)
```

## Command-line usage

```bash
cargo run -- --help
cargo run -- --can-interface can0 --modbus-bind 0.0.0.0:502   # serve the network on the standard port
cargo run -- --can-interface slcan:COM5 --can-bitrate 250000
cargo run -- --can-interface sim          # simulated CAN traffic, no hardware
cargo run -- --can-interface inv-sim      # a simulated HV500 inverter (map inverter.csv)
cargo run -- --json --duration-secs 5     # JSON status lines, exit after 5s
```

The desktop app takes the same options; see [BUILD.md](BUILD.md) to run it
with hot reload (`npm run app:dev`) or the UI alone in a browser (`npm run dev`).

## CAN interfaces

The default interface is chosen at build time (see
[Building](BUILD.md#build-options-can-interface-and-modbus-map)); `--can-interface` (or
`CAN2MODBUS_CAN_INTERFACE`) overrides it at run time. The backends are in
`crates/can2modbus-core/src/can/`:

| Interface | Backend | Platforms |
|---|---|---|
| `can0`, `vcan0`, … | SocketCAN | Linux (default unless chosen otherwise: `can0`) |
| `slcan` | SLCAN, the one CANable adapter plugged in | Linux, macOS, Windows (default on macOS/Windows unless chosen otherwise) |
| `slcan:<port>` | SLCAN on that serial port | Linux, macOS, Windows |
| `sim` | simulated traffic: every signal of the map sweeps through a range | all |
| `bms-sim` | a simulated SimpBMS (map `SimpBMS.csv`) | all |
| `inv-sim` | a simulated DTI HV500 inverter that obeys Modbus commands (map `inverter.csv`) | all |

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

### Simulators

Three interfaces need no hardware (`crates/can2modbus-core/src/can/sim/`):

- **`sim`** works with any map: every mapped signal sweeps slowly up and down
  through its `sim` range (see [Modbus map](#modbus-map)), plus a counter
  frame (ID 0x7FF) every 50 ms. Values don't depend on each other.
- **`bms-sim`** is a SimpBMS on a 16-cell LFP pack (51.2 V, 100 Ah). It drives
  (discharges with a varying load) down to 20 % state of charge, then charges
  up to 95 %, and again; the charge runs 60 times faster than real time, so a
  cycle takes a few minutes. Cell voltages, pack voltage, current,
  temperatures and limits move together. Build with the `SimpBMS.csv` map.
- **`inv-sim`** is a DTI HV500 motor inverter on a 380 V battery. It sends
  its status every 100 ms and obeys the commands written to the holding
  registers and coils of the `inverter.csv` map, as the real one does:

  | To | Write |
  |---|---|
  | allow driving | holding register 0 = 1 |
  | run on a current, e.g. 50 A | holding register 1 = 500 (0.1 A) |
  | hold a speed, e.g. 12000 ERPM | holding registers 3-4 = 0, 12000 |
  | brake, e.g. 30 A | holding register 2 = 300 |
  | switch digital output 1 on | coil 0 = 1 |

  One control command is followed (current, brake, speed, position, relative
  current): the one written last. The bridge keeps repeating every command a
  client ever wrote, so unchanged repeats of the others don't take over (a
  real HV500 would follow whichever frame came last). The maximum AC/DC
  currents (holding registers 8-11) limit the current, and commands lapse
  after 1 s without one (the bridge repeats a written command every 100 ms). The motor accelerates with the current and coasts down
  without it; DC current, battery voltage sag, duty cycle, temperatures and
  the limit flags follow. Above 80 °C the inverter derates, above 100 °C it
  stops with a fault until it cools down.

`bms-sim` and `inv-sim` send the frames of their own DBC file, so build with
the matching map; with another map the program warns at startup.

## Modbus server

By default the bridge serves Modbus TCP on **`0.0.0.0:502`**: every network
interface, on the standard Modbus port, so clients connect to the computer's IP
address (or `127.0.0.1` on the same computer). To accept only clients on the
same computer, use `--modbus-bind 127.0.0.1:502`. The address always includes
the port. The default address is chosen at build time: the build scripts offer
localhost, all interfaces, and the address of each network interface
(Ethernet, Wi-Fi, ...); see
[Building](BUILD.md#build-options-can-interface-and-modbus-map).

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
directory: `database/SimpBMS.csv` maps signals of `database/SimpBMS.dbc`. Only the
signals listed are mapped. One map file is compiled in, chosen at build time
(see [Building](BUILD.md#build-options-can-interface-and-modbus-map)); only that one is
checked. A map file without a DBC file fails the build. The bundled DBC files,
where they come from and the register layout of each map are listed in
[database/README.md](database/README.md).

```csv
table,address,signal,type,scale,word_order,description,sim
INPUT_REGISTER,2,Vector__XXX.SOC,u16,,,State of charge in %,20..95
INPUT_REGISTER,4,Vector__XXX.Voltage,u32,100,,Pack voltage in 0.01 V,48..54
INPUT_STATUS,0,HV500_controller.Digital_input_1,,,,Digital input 1,1
HOLDING_REGISTER,1,HV500_commands.CMD_TargetAcCurrent,i16,10,,Target AC current in 0.1 A,
COIL,0,HV500_commands.CMD_SetDigOutput1,,,,Write 1 to switch digital output 1 on,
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
| `sim` | no | For `--can-interface sim`: a physical value (`56.8`) or range (`20..95`) the signal sweeps through. Default: the DBC range, which is often too wide to look real (or unset, e.g. `[0\|0]`) |

**Direction.** Input registers and input statuses are read-only: received CAN
frames update them. Holding registers and coils are read/write: they show the
value from the bus, and a client write (functions 05, 06, 15, 16) is checked
against the signal's DBC range and then sent in its CAN message, right away and
then every `GenMsgCycleTime` (only on writes if the message has none). Signals
of that message that no client wrote are sent as 0. Writes to addresses that
aren't mapped get exception 02, values out of range exception 03.

**Checks.** The build stops with `database/<name>.csv:<line>: …` for any mistake
in the map (unknown signals, types too small for the DBC range, overlapping
addresses, …); the full list is in
[BUILD.md](BUILD.md#modbus-map-checks-and-generated-code).

The app's **Modbus map** tab documents the map: one table per Modbus table
(coil status, input status, holding registers, input registers), headed with
its direction of data flow (CAN → Modbus for read-only, CAN ⇄ Modbus for
read/write), and every register with its signal (click it for the description,
encoding and CAN details), measured update rate, value and unit.
With `--can-interface sim`, the mapped messages are simulated at their cycle time,
so this works without hardware: each signal sweeps slowly up and down through
its `sim` range (else its DBC range), and signals with value names cycle
through them. The bundled maps set realistic `sim` values (e.g. SOC 20–95 %,
cell voltages around 3.3 V).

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
| `can_interface`   | `string` | as configured  | CAN interface, e.g. `can0`, `slcan:/dev/ttyACM0`, `bms-sim` |
| `modbus_bind`     | `string` | as configured  | Modbus address it is configured for, e.g. `0.0.0.0:502`, even while the server isn't running |
| `dbc`             | `string` | as built       | DBC file of the Modbus map, e.g. `SimpBMS.dbc`; empty without a map |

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
  it on `127.0.0.1:31149` (`--ws-bind` to change, `--no-ws` to disable); the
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

How the code is generated from the `.proto` is in
[BUILD.md](BUILD.md#heartbeat-protobuf).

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

## Project URL

The GitHub URL shown in the app and in `can2modbus --help` comes from
`repository` in the root `Cargo.toml`. Update it there once the repository exists.

