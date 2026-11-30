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
crates/can2modbus-core/    Bridge logic, shared by the CLI and the app
crates/can2modbus-cli/     `can2modbus` binary
src-tauri/                 Tauri app (Rust side: commands exposing the bridge)
src/, index.html           TypeScript frontend (Vite)
.github/workflows/         CI and release builds for all three OSes
```

## Prerequisites

- [Rust](https://rustup.rs) 1.85 or newer, installed via rustup (distro packages such as Ubuntu's `cargo`/`rustc` are usually too old)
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

Run the TypeScript UI without Rust or Tauri. It uses a mock backend that
simulates the bridge, so you can iterate on the UI with hot reload:

```bash
npm install
npm run dev          # http://localhost:1420
```

The page shows "Browser dev mode (mock backend)" so it is clear which backend
is active. `npm run build` type-checks and builds the static frontend to `dist/`.

## 3. Desktop app (Tauri)

```bash
npm install
npm run app:dev      # run the app with hot reload (real Rust backend)
npm run app:build    # package installers -> target/release/bundle/
```

Tauri builds installers for the OS it runs on; use the Release workflow to get all three.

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
