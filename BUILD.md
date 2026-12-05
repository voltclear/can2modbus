# Building CAN2Modbus

How to build, test and release the CLI and the desktop app. What they do and
how to run them is in the [README](README.md).

## Prerequisites

- [Rust](https://rustup.rs) 1.89 or newer, installed via rustup (distro packages such as Ubuntu's `cargo`/`rustc` are usually too old)
- [Node.js](https://nodejs.org) 20+ (only for the frontend / desktop app)
- For the desktop app, the Tauri system dependencies for your OS:
  <https://tauri.app/start/prerequisites/>
  (on Debian/Ubuntu: `libwebkit2gtk-4.1-dev libappindicator3-dev librsvg2-dev patchelf`)

## Build options: CAN interface and Modbus map

Three options are chosen at build time and compiled in:

- **CAN interface**: the one the CLI and the app open by default
  (`--can-interface` still overrides it at run time, e.g. `sim` for a test);
- **Modbus map**: which `database/<name>.csv` (with its `database/<name>.dbc`) is served
  over Modbus, or `none` for the heartbeat registers only;
- **Modbus address**: where the Modbus TCP server listens by default, always
  as address and port, e.g. `0.0.0.0:502` (`--modbus-bind` still overrides it
  at run time). The scripts offer:

  | Address | Who can connect |
  |---|---|
  | `0.0.0.0` (all interfaces, the default) | every network the computer is on, and localhost; keeps working when addresses change |
  | `127.0.0.1` (localhost) | programs on this computer only; in WSL, Windows programs too (WSL forwards localhost) |
  | an interface's address, labelled Ethernet, Wi-Fi, WSL or Virtual (VM, container, VPN) | clients on that network only; the address can change (DHCP) |

  then the port (502, the Modbus TCP standard, by default). On Linux, ports
  below 1024 need root or `CAP_NET_BIND_SERVICE` (see the
  [README](README.md#modbus-server)); `config.sh` says so.

Building takes two scripts, `.sh` on Linux and macOS, `.ps1` on Windows:

1. **`scripts/config.sh`** / **`scripts\config.ps1`** asks for all three
   options, offering the serial ports, map files and network addresses found,
   and saves the answers in `build-options.env` (the next run offers them as
   defaults). Then build.rs checks the map against its DBC file and generates
   the Rust code, and the tests run
   (`cargo test -p can2modbus-core -p can2modbus-cli`). Every
   `database/<name>.dbc` needs its map file `database/<name>.csv`: if one is
   missing, the script stops before asking anything, with a notice naming it
   (write it first, see the [README](README.md#modbus-map)).
2. **`scripts/build.sh`** / **`scripts\build.ps1`** builds with the saved
   options, stopping at the first failure: the core and the CLI
   (`cargo build --release`), then the desktop app (`npm run app:build`),
   unless `--no-app` / `-NoApp`. Without `build-options.env` it stops and
   says to run the config script first. On Linux, `build.sh` first checks for
   the Tauri system libraries (WebKitGTK, GTK, librsvg, patchelf) and, if any
   are missing, prints the `apt` command and offers to build without the app.

Run the config script again only to change the options; the build script can
be run as often as needed.

```bash
scripts/config.sh
scripts/build.sh

scripts/config.sh --can-interface slcan --modbus-map inverter.csv --modbus-bind 0.0.0.0:502 --yes
scripts/build.sh --no-app --yes
```

```powershell
scripts\config.ps1
scripts\build.ps1

scripts\config.ps1 -CanInterface slcan:COM5 -ModbusMap inverter.csv -ModbusBind 0.0.0.0:502 -Yes
scripts\build.ps1 -NoApp
```

`--yes` / `-Yes` means "don't ask": the config script takes the options given
on the command line, else the saved ones, else the defaults; `build.sh`
stops (instead of asking) if the app's system libraries are missing.
Both scripts also don't ask when there is no terminal (e.g. CI).

Plain `cargo` commands use the saved options too. Without `build-options.env`
the defaults are `can0` on Linux and `slcan` elsewhere, and `SimpBMS.csv` as
the map (or the only map file, if `database/` has exactly one), and
`0.0.0.0:502` as the Modbus address. `CAN2MODBUS_BUILD_CAN_INTERFACE`,
`CAN2MODBUS_BUILD_MODBUS_MAP` and `CAN2MODBUS_BUILD_MODBUS_BIND` override the
file (e.g. in CI). An invalid choice stops the build with a message saying
where the value came from. The startup log shows the CAN interface and map
(`Default CAN`, `Modbus map`); `--help` shows the default Modbus address.

## Building by hand

The scripts run these steps; they can also be run one by one (with the options
saved in `build-options.env`, or the defaults).

### Command-line binary

Needs only Rust; the root `cargo` commands skip the Tauri crate.

```bash
cargo build --release                     # -> target/release/can2modbus(.exe)
```

Build the binary for every OS natively on that OS (or let the Release workflow do it).
How to run it is in the [README](README.md#command-line-usage).

### Frontend only, in the browser (developer mode)

Run the TypeScript UI in a normal browser, without Tauri, with hot reload:

```bash
npm install
npm run dev          # http://localhost:1420
cargo run            # in a second terminal: the Rust service, for live heartbeats
```

The bridge status card uses a mock backend; the page shows "Browser dev mode
(mock backend)" so it is clear which backend is active. The heartbeat is
real, and so are the CAN interface and Modbus address shown, which come from
it: the page connects to the running service's WebSocket on
`ws://127.0.0.1:31149` (override with `VITE_HEARTBEAT_WS_URL`) and reconnects
automatically whenever the service is (re)started.

With the service and `npm run dev` in WSL and the browser on Windows, WSL
forwards both ports to Windows' `127.0.0.1`. It can't forward a port that
Windows has reserved (`netsh int ipv4 show excludedportrange protocol=tcp`,
mostly within 49152-65535); the page then stays "not connected". Run the
service with another `--ws-bind` port and set `VITE_HEARTBEAT_WS_URL` to
match.

`npm run build` type-checks and builds the static frontend to `dist/`.

### Desktop app (Tauri)

```bash
npm install
npm run app:dev      # run the app with hot reload (real Rust backend)
npm run app:build    # package installers -> target/release/bundle/
```

Tauri builds installers for the OS it runs on; use the Release workflow to get all three.

**WSL (WSLg): the app runs but no window appears.** The log shows the bridge
starting, but no window opens. GTK is waiting for WSLg's display server, which
has stopped responding; the same would happen to any Linux GUI app. Check with
`gdb -p $(pgrep -x can2modbus-app) -batch -ex bt`: a stack ending in
`wl_display_roundtrip` under `gtk_init_check` means WSLg's Wayland connection is
stuck. Restart WSL from Windows PowerShell, which stops everything running in
WSL:

```powershell
wsl --shutdown
```

Then open the WSL terminal again and start the app. A related sign is
`xdg-desktop-portal` failing with a timeout (`systemctl --user status
xdg-desktop-portal`), which delays the window by 25 s.
`libEGL warning: DRI3 error` is harmless: WSL has no GPU device for WebKit,
which then renders in software.

## Tests

```bash
cargo test -p can2modbus-core -p can2modbus-cli   # what the build script runs
scripts/run-test.sh                               # the whole workspace, regenerating the DBC code first
```

`cargo test --workspace` (and `scripts/run-test.sh`) also builds the Tauri
crate, so on Linux it needs the desktop app's system libraries.

The tests run with the map selected at build time. Every map in `database/` is
checked against its DBC file whatever is selected, and the tests that pin
down exact register values run with `database/inverter.csv` (the map with every
table; CI runs them too):

```bash
CAN2MODBUS_BUILD_MODBUS_MAP=inverter.csv cargo test -p can2modbus-core
```

The map checks' own tests use `tests/fixtures/example.dbc` and `example.csv`,
a BMS/charger pair that uses every map feature.

## Generated code

Generated files are never edited or committed; they are rebuilt from their
sources on every build.

### Heartbeat protobuf

Code is generated from [proto/heartbeat.proto](proto/heartbeat.proto):

- **Rust:** `crates/can2modbus-core/build.rs` runs prost on every `cargo build`
  (`protoc` is bundled via `protoc-bin-vendored`).
- **TypeScript:** `npm run dev`, `npm run build` and the Tauri commands run
  `npm run proto:gen` (buf + protobuf-es) into `src/gen/`. After editing the
  `.proto` while `npm run dev` is running, restart it or run `npm run proto:gen`.

### CAN messages from DBC files

Every `.dbc` file in [database/](database/) is turned into a Rust module at build time by
`crates/can2modbus-core/build.rs`, using [dbc-codegen](https://github.com/oxibus/dbc-codegen):

```
crates/can2modbus-core/src/can_messages/
  mod.rs               re-exports the generated modules
  generated/           never edit:
    mod.rs
    <name>.rs            one module per DBC, regenerated when database/ changes
    <name>_tests.rs      generated round-trip tests for every message in it
  test/                hand-written tests, run by `cargo test`
    mod.rs, dbc_simp_bms.rs, dbc_inverter.rs
```

The DBC files and their sources are listed in [database/README.md](database/README.md).
Some third-party DBC files contain things dbc-codegen turns into Rust that
doesn't compile; `build.rs` changes them before generating the code (and the
map checks see the same changes), printing a `cargo:warning` for each file:

- an unset range, `[0|0]` (dbc-codegen's setters would accept only 0), is set
  to what the signal can hold;
- a range that an integer signal (integer factor and offset) can't hold, e.g.
  `[0|2.55]` or `[0|65535]` on an 8-bit signal, is rounded outwards and limited
  to what the signal can hold;
- value names (`VAL_`) of 1-bit signals are ignored.

To add, change or remove DBC files, just edit `database/` and run:

```bash
cargo test -p can2modbus-core
```

Tests for specific signal values are hand-written in `test/` (declare each file
in `test/mod.rs`): `test/dbc_simp_bms.rs` and `test/dbc_inverter.rs` check
known frames of `SimpBMS.dbc` and `inverter.dbc`.

### Modbus map: checks and generated code

The map file format is in the [README](README.md#modbus-map).

**Checks.** `build.rs` checks the selected map file against its DBC file before
generating code, and fails the build with `database/<name>.csv:<line>: …` for:

- a signal that isn't in the DBC (with a "did you mean"), or an ambiguous one;
- a non-boolean signal (not 1-bit unsigned) in `COIL`/`INPUT_STATUS`, or a
  missing or wrong `type`;
- a DBC range × scale that doesn't fit the type (e.g. `PackCurrent`
  −3276.8…3276.7 A × 10 needs `i16`, not `u16`);
- overlapping addresses in a table (each table has its own addresses),
  addresses past 65535, or input registers 0–1 (reserved for the heartbeat
  sequence number);
- a multiplexed signal in a writable table (readable ones update when their
  group arrives), float or extended-multiplexed signals, CAN FD messages.

Losing resolution (e.g. 0.1 V steps with scale 1) is only a warning.

The generated code (`crates/can2modbus-core/src/modbus_map/generated/`, not
committed) reads and writes the signals with the dbc-codegen code, so it
can't get out of step with the DBC file.

## Releases

Push a tag to build everything on GitHub Actions and attach it to a draft release:

```bash
git tag v0.1.0
git push origin v0.1.0
```

To bump the version, run `scripts/bump-version.sh` (or `scripts/bump-version.sh
1.2.3`): it updates `Cargo.toml` (`[workspace.package]`),
`src-tauri/tauri.conf.json`, `package.json` and their lock files.
