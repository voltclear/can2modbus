//! - Generates Rust types from `proto/heartbeat.proto` with prost.
//! - Generates Rust code from every `database/*.dbc` file with dbc-codegen into
//!   `src/can_messages/generated/` (not committed).
//! - Reads the build options (see [`BuildOptions`]): the default CAN interface
//!   and the Modbus map file, chosen with `scripts/config.sh` / `config.ps1`.
//! - Checks the selected Modbus map file `database/<name>.csv` against its DBC file
//!   and generates `src/modbus_map/generated/` from it (see
//!   `build/modbus_map.rs`).
//! - Records the git commit and build date for the startup log line
//!   (`CAN2MODBUS_GIT_COMMIT`, `CAN2MODBUS_BUILD_DATE`).

use std::collections::BTreeSet;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

#[path = "build/modbus_map.rs"]
mod modbus_map;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let options = BuildOptions::read(&manifest_dir.join("../.."))?;
    compile_protos(&manifest_dir)?;
    generate_dbc_code(&manifest_dir, &options)?;
    get_build_info(&manifest_dir);
    Ok(())
}

fn compile_protos(manifest_dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let proto_dir = manifest_dir.join("../../proto");
    let heartbeat = proto_dir.join("heartbeat.proto");
    println!("cargo:rerun-if-changed={}", heartbeat.display());

    let mut config = prost_build::Config::new();
    config.protoc_executable(protoc_bin_vendored::protoc_bin_path()?);
    config.compile_protos(&[heartbeat], &[proto_dir])?;
    Ok(())
}

/// For every `database/*.dbc` file, generates into `src/can_messages/generated/`:
/// - `<name>.rs`: the Rust code (dbc-codegen), used as `can_messages::<name>`;
/// - `<name>_tests.rs`: round-trip tests for every message in it, so each DBC
///   file is tested by `cargo test` without writing tests by hand;
///
/// plus a `mod.rs` declaring them. Everything in `generated/` is produced here,
/// and only rewritten when its content changes.
fn generate_dbc_code(manifest_dir: &Path, options: &BuildOptions) -> Result<(), Box<dyn Error>> {
    let dbc_dir = manifest_dir.join("../../database");
    let out_dir = manifest_dir.join("src/can_messages/generated");
    // Directories: re-run when any file in them is added, changed or removed.
    println!("cargo:rerun-if-changed={}", dbc_dir.display());
    println!("cargo:rerun-if-changed={}", out_dir.display());

    let mut dbc_files: Vec<PathBuf> = fs::read_dir(&dbc_dir)
        .map_err(|e| format!("cannot read {}: {e}", dbc_dir.display()))?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| {
            path.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("dbc"))
        })
        .collect();
    dbc_files.sort();

    fs::create_dir_all(&out_dir)?;
    let mut modules = BTreeSet::new();
    let mut generated_files = BTreeSet::new();
    let mut read_files = Vec::new();
    let mut mod_rs = String::from(
        "//! Rust code generated from `database/*.dbc` by `build.rs` (dbc-codegen).\n\
         //! Do not edit: regenerated on every build, and not committed.\n",
    );

    for path in &dbc_files {
        let file_name = path.file_name().unwrap_or_default().to_string_lossy();
        let module = module_name(path);
        if !modules.insert(module.clone()) {
            return Err(format!("two DBC files map to the module name `{module}`").into());
        }

        // DBC files are often Windows-1252/Latin-1 rather than UTF-8.
        let bytes = fs::read(path)?;
        let content = match String::from_utf8(bytes) {
            Ok(text) => text,
            Err(e) => e.into_bytes().iter().map(|&b| char::from(b)).collect(),
        };
        let content = sanitize_dbc(&file_name, &content);

        let code = dbc_codegen::Config::builder()
            .dbc_name(&file_name)
            .dbc_content(&content)
            .impl_debug(dbc_codegen::FeatureConfig::Always)
            .impl_error(dbc_codegen::FeatureConfig::Always)
            .build()
            .generate()
            .map_err(|e| format!("cannot generate Rust code from {}: {e}", path.display()))?;
        write_if_changed(&out_dir.join(format!("{module}.rs")), &code)?;
        read_files.push(modbus_map::DbcFile {
            path: path.clone(),
            module: module.clone(),
            content: content.clone(),
        });
        generated_files.insert(module.clone());
        mod_rs.push_str(&format!(
            "\n/// Generated from `database/{file_name}`.\n\
             #[rustfmt::skip]\n\
             #[allow(clippy::all, clippy::pedantic, dead_code, unused)]\n\
             pub mod {module};\n"
        ));

        let messages = message_types(&code);
        if !messages.is_empty() {
            let tests_module = format!("{module}_tests");
            let tests = generate_tests(&module, &file_name, &messages);
            write_if_changed(&out_dir.join(format!("{tests_module}.rs")), &tests)?;
            generated_files.insert(tests_module.clone());
            mod_rs.push_str(&format!(
                "\n/// Generated round-trip tests for `database/{file_name}`.\n\
                 #[cfg(test)]\n\
                 mod {tests_module};\n"
            ));
        }
    }

    // Remove files whose DBC file was deleted or renamed.
    for entry in fs::read_dir(&out_dir)?.flatten() {
        let path = entry.path();
        let stem = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        if path.extension().is_some_and(|e| e == "rs")
            && stem != "mod"
            && !generated_files.contains(&stem)
        {
            fs::remove_file(&path)?;
        }
    }
    write_if_changed(&out_dir.join("mod.rs"), &mod_rs)?;
    // `cfg(can2modbus_dbc = "inverter")` etc.: code that uses one DBC module
    // (the simulators, hand-written tests) compiles only if its file exists.
    println!("cargo::rustc-check-cfg=cfg(can2modbus_dbc, values(any()))");
    for module in &modules {
        println!("cargo:rustc-cfg=can2modbus_dbc=\"{module}\"");
    }

    let map_dir = manifest_dir.join("src/modbus_map/generated");
    println!("cargo:rerun-if-changed={}", map_dir.display());
    // Only the DBC file of the selected map; the others get no Modbus map.
    let selected: Vec<_> = read_files
        .into_iter()
        .filter(|dbc| {
            options
                .modbus_map
                .as_ref()
                .is_some_and(|map| dbc.path.with_extension("csv") == dbc_dir.join(map))
        })
        .collect();
    modbus_map::generate(&dbc_dir, &selected, &map_dir)?;
    Ok(())
}

/// File with the build options, written by `scripts/config.sh` / `config.ps1`:
/// `KEY=value` lines, `#` comments.
const OPTIONS_FILE: &str = "build-options.env";
/// Environment variables that override the file, e.g. for CI.
const CAN_INTERFACE_ENV: &str = "CAN2MODBUS_BUILD_CAN_INTERFACE";
const MODBUS_MAP_ENV: &str = "CAN2MODBUS_BUILD_MODBUS_MAP";
const MODBUS_BIND_ENV: &str = "CAN2MODBUS_BUILD_MODBUS_BIND";
/// The Modbus server address when none is chosen: all interfaces, port 502.
const DEFAULT_MODBUS_BIND: &str = "0.0.0.0:502";
/// The Modbus map when none is chosen and `database/` has several.
const DEFAULT_MODBUS_MAP: &str = "SimpBMS.csv";

/// Choices made at build time, compiled into the binaries.
///
/// - `CAN_INTERFACE`: the default CAN interface (`--can-interface` still
///   overrides it at run time): `can0` etc. (SocketCAN, Linux), `slcan`,
///   `slcan:<port>`, or a simulator: `sim`, `bms-sim`, `inv-sim`. Only passed
///   on to the crate.
/// - `MODBUS_MAP`: the map file below.
/// - `MODBUS_BIND`: the default Modbus server address (`--modbus-bind` still
///   overrides it at run time), always with the port, e.g. `0.0.0.0:502`,
///   `127.0.0.1:502` or one network interface's address. Only passed on to the
///   crate.
struct BuildOptions {
    /// Modbus map file in `database/`, e.g. `SimpBMS.csv`; `None` = no Modbus map.
    modbus_map: Option<String>,
}

impl BuildOptions {
    /// From the environment, else `build-options.env`, else the defaults:
    /// `can0` on Linux and `slcan` elsewhere; the map file if `database/` has only
    /// one, else `DEFAULT_MODBUS_MAP`; `DEFAULT_MODBUS_BIND`. Sets
    /// `CAN2MODBUS_DEFAULT_CAN_INTERFACE`, `CAN2MODBUS_MODBUS_MAP_FILE` and
    /// `CAN2MODBUS_DEFAULT_MODBUS_BIND` for the crate.
    fn read(root: &Path) -> Result<Self, Box<dyn Error>> {
        let path = root.join(OPTIONS_FILE);
        println!("cargo:rerun-if-changed={}", path.display());
        println!("cargo:rerun-if-env-changed={CAN_INTERFACE_ENV}");
        println!("cargo:rerun-if-env-changed={MODBUS_MAP_ENV}");
        println!("cargo:rerun-if-env-changed={MODBUS_BIND_ENV}");
        let mut file = std::collections::BTreeMap::new();
        if let Ok(text) = fs::read_to_string(&path) {
            for (i, line) in text.lines().enumerate() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                let Some((key, value)) = line.split_once('=') else {
                    return Err(format!("{OPTIONS_FILE}:{}: expected KEY=value", i + 1).into());
                };
                let value = value.trim().trim_matches('"').to_string();
                file.insert(key.trim().to_string(), value);
            }
        }
        // The value and where it came from, for error messages.
        let get = |env: &str, key: &str| {
            let from_env = std::env::var(env).ok().map(|v| (v, env.to_string()));
            from_env
                .or_else(|| {
                    let from_file = file.get(key)?;
                    Some((from_file.clone(), format!("{key} in {OPTIONS_FILE}")))
                })
                .filter(|(v, _)| !v.trim().is_empty())
        };

        let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
        let (can_interface, source) =
            get(CAN_INTERFACE_ENV, "CAN_INTERFACE").unwrap_or_else(|| {
                let default = if target_os == "linux" {
                    "can0"
                } else {
                    "slcan"
                };
                (default.to_string(), "the default".to_string())
            });
        check_can_interface(&can_interface, &target_os)
            .map_err(|e| format!("CAN interface `{can_interface}` ({source}): {e}"))?;

        let dbc_dir = root.join("database");
        let maps = map_files(&dbc_dir)?;
        let modbus_map = match get(MODBUS_MAP_ENV, "MODBUS_MAP") {
            Some((v, _)) if v == "none" => None,
            Some((v, source)) => {
                // Accept `SimpBMS`, `SimpBMS.csv` and `database/SimpBMS.csv`.
                let name = v
                    .trim_start_matches("database/")
                    .trim_start_matches("database\\");
                let name = if name.ends_with(".csv") {
                    name.to_string()
                } else {
                    format!("{name}.csv")
                };
                if !maps.contains(&name) {
                    return Err(format!(
                        "Modbus map `{v}` ({source}): no database/{name} with a DBC file next to it \
                         (choose from: {}, none)",
                        maps.join(", ")
                    )
                    .into());
                }
                Some(name)
            }
            None if maps.len() <= 1 => maps.first().cloned(),
            None if maps.iter().any(|m| m == DEFAULT_MODBUS_MAP) => {
                Some(DEFAULT_MODBUS_MAP.to_string())
            }
            None => {
                return Err(format!(
                    "several Modbus map files ({}): choose one with scripts/config.sh or \
                     scripts/config.ps1 (or set {MODBUS_MAP_ENV})",
                    maps.join(", ")
                )
                .into())
            }
        };

        println!("cargo:rustc-env=CAN2MODBUS_DEFAULT_CAN_INTERFACE={can_interface}");
        let (modbus_bind, source) = get(MODBUS_BIND_ENV, "MODBUS_BIND")
            .unwrap_or_else(|| (DEFAULT_MODBUS_BIND.to_string(), "the default".to_string()));
        let modbus_bind = parse_modbus_bind(&modbus_bind)
            .map_err(|e| format!("Modbus address `{modbus_bind}` ({source}): {e}"))?;
        println!("cargo:rustc-env=CAN2MODBUS_DEFAULT_MODBUS_BIND={modbus_bind}");
        // `cfg(can2modbus_map = "inverter")` etc.: tests written for one map.
        println!("cargo::rustc-check-cfg=cfg(can2modbus_map, values(any()))");
        let stem = modbus_map
            .as_deref()
            .map_or("none", |m| m.trim_end_matches(".csv"));
        println!("cargo:rustc-cfg=can2modbus_map=\"{stem}\"");
        println!(
            "cargo:rustc-env=CAN2MODBUS_MODBUS_MAP_FILE={}",
            modbus_map
                .as_ref()
                .map_or("none".to_string(), |m| format!("database/{m}"))
        );
        Ok(Self { modbus_map })
    }
}

/// Map files `database/<name>.csv` that have a `database/<name>.dbc`, sorted.
fn map_files(dbc_dir: &Path) -> Result<Vec<String>, Box<dyn Error>> {
    let mut maps: Vec<String> = fs::read_dir(dbc_dir)
        .map_err(|e| format!("cannot read {}: {e}", dbc_dir.display()))?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| {
            path.extension().is_some_and(|e| e == "csv") && path.with_extension("dbc").exists()
        })
        .filter_map(|path| path.file_name().map(|n| n.to_string_lossy().into_owned()))
        .collect();
    maps.sort();
    Ok(maps)
}

/// A Modbus server address with its port: `<IPv4>:<port>` or
/// `[<IPv6>]:<port>`, the form `--modbus-bind` takes.
fn parse_modbus_bind(value: &str) -> Result<std::net::SocketAddr, String> {
    use std::net::{IpAddr, SocketAddr};
    let value = value.trim();
    if value.trim_matches(['[', ']']).parse::<IpAddr>().is_ok() {
        return Err(format!("no port; add it, e.g. {value}:502"));
    }
    let address = value.parse::<SocketAddr>().map_err(|_| {
        "expected an address and port, e.g. 0.0.0.0:502 or 127.0.0.1:502".to_string()
    })?;
    if address.port() == 0 {
        return Err("port 0 would pick a random port; use e.g. 502".into());
    }
    Ok(address)
}

/// Same forms as `CanInterface::from_str`; SocketCAN only for Linux targets.
fn check_can_interface(value: &str, target_os: &str) -> Result<(), String> {
    if ["sim", "bms-sim", "inv-sim", "slcan"].contains(&value) {
        return Ok(());
    }
    if let Some(port) = value.strip_prefix("slcan:") {
        return if port.trim().is_empty() {
            Err("no serial port after `slcan:`".into())
        } else {
            Ok(())
        };
    }
    let valid_name = value.len() <= 15
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    if !valid_name {
        return Err(
            "expected a SocketCAN interface such as can0, slcan, slcan:<port>, sim, bms-sim or inv-sim".into(),
        );
    }
    if target_os != "linux" {
        return Err(format!(
            "SocketCAN is only available on Linux, not {target_os}; use slcan or a simulator (sim, bms-sim, inv-sim)"
        ));
    }
    Ok(())
}

/// Works around DBC contents that dbc-codegen turns into Rust that doesn't
/// compile, and says what it changed (cargo warnings):
///
/// - an unset range, `[0|0]`, which dbc-codegen's setters take literally (only
///   0 is accepted): set to what the signal can hold;
/// - a range that doesn't fit a signal with an integer factor and offset
///   (whose Rust type is an integer), e.g. `[0|2.55]` (generated as `2.55_u8`)
///   or `[0|65535]` on an 8-bit signal: rounded outwards, then limited to
///   what the signal can hold;
/// - value names (`VAL_`) on 1-bit signals (generated as a `bool` enum that
///   is matched against integers): removed.
///
/// The map checks (build/modbus_map.rs) see the same changed text.
fn sanitize_dbc(file_name: &str, content: &str) -> String {
    let mut message_id = String::new();
    let mut one_bit = BTreeSet::new();
    let mut ranges = Vec::new();
    let mut values = BTreeSet::new();
    let mut out = String::with_capacity(content.len());
    for line in content.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("BO_ ") {
            message_id = rest
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .to_string();
        } else if let Some(rest) = trimmed.strip_prefix("SG_ ") {
            // SG_ <name> [mux] : <start>|<len>@<order><sign> (<factor>,<offset>) [<min>|<max>] ...
            let name = rest.split_whitespace().next().unwrap_or_default();
            let layout = rest.split(':').nth(1).unwrap_or_default().trim_start();
            let len = layout.split(['|', '@']).nth(1).unwrap_or_default();
            if len == "1" {
                one_bit.insert((message_id.clone(), name.to_string()));
            }
            // `@1+`: byte order 1, unsigned (+) or signed (-).
            let signed = layout
                .split('@')
                .nth(1)
                .is_some_and(|order| order.get(1..2) == Some("-"));
            let factor_offset = rest.split_once('(').and_then(|(_, r)| r.split_once(')'));
            let range = rest.split_once('[').and_then(|(_, r)| r.split_once(']'));
            if let (Some((fo, _)), Some((range, _)), Ok(len)) =
                (factor_offset, range, len.parse::<i32>())
            {
                if let Some(fixed) = signal_range(fo, range, len, signed) {
                    ranges.push(format!("{name} [{range}] -> [{fixed}]"));
                    out.push_str(&line.replacen(&format!("[{range}]"), &format!("[{fixed}]"), 1));
                    continue;
                }
            }
        } else if let Some(rest) = trimmed.strip_prefix("VAL_ ") {
            let mut words = rest.split_whitespace();
            let (id, signal) = (
                words.next().unwrap_or_default(),
                words.next().unwrap_or_default(),
            );
            if one_bit.contains(&(id.to_string(), signal.to_string())) {
                values.insert(signal.to_string());
                continue;
            }
        }
        out.push_str(line);
    }
    if !ranges.is_empty() {
        println!(
            "cargo:warning=database/{file_name}: changed signal ranges for dbc-codegen (unset, or more than the signal can hold): {}",
            ranges.join(", ")
        );
    }
    if !values.is_empty() {
        println!(
            "cargo:warning=database/{file_name}: ignored value names of 1-bit signals (dbc-codegen can't use them): {}",
            values.into_iter().collect::<Vec<_>>().join(", ")
        );
    }
    out
}

/// The fixed range `min|max` of a signal (`factor_offset` is `factor,offset`),
/// or None if `range` is fine: an unset range (`0|0`) becomes what the signal
/// can hold; so does a range an integer signal (integer factor and offset)
/// can't hold.
fn signal_range(factor_offset: &str, range: &str, len: i32, signed: bool) -> Option<String> {
    let number = |text: &str| text.trim().parse::<f64>().ok();
    let (min, max) = range.split_once('|')?;
    let (min, max) = (number(min)?, number(max)?);
    let (factor_text, offset_text) = factor_offset.split_once(',')?;
    let (factor, offset) = (number(factor_text)?, number(offset_text)?);
    if !(1..=64).contains(&len) || factor == 0.0 {
        return None;
    }
    let (raw_min, raw_max) = if signed {
        (-(2f64.powi(len - 1)), 2f64.powi(len - 1) - 1.0)
    } else {
        (0.0, 2f64.powi(len) - 1.0)
    };
    let (a, b) = (raw_min * factor + offset, raw_max * factor + offset);
    // Rounded to 9 decimals: 0.01 * 65535 is 655.35, not 655.3500000000001.
    let round = |v: f64| (v * 1e9).round() / 1e9;
    let (lowest, highest) = (round(a.min(b)), round(a.max(b)));
    // `[0|0]` means "no range" in DBC files, but dbc-codegen's setters reject
    // anything but 0.
    if (min, max) == (0.0, 0.0) {
        return Some(format!("{lowest}|{highest}"));
    }
    if factor.fract() != 0.0 || offset.fract() != 0.0 {
        return None;
    }
    let fixed_min = min.floor().clamp(lowest, highest);
    let fixed_max = max.ceil().clamp(lowest, highest);
    if (fixed_min, fixed_max) == (min, max) {
        return None;
    }
    Some(format!("{fixed_min}|{fixed_max}"))
}

/// Message type names in the generated code, read from the variants of its
/// `pub enum Messages { Name(Name), ... }`.
fn message_types(code: &str) -> Vec<String> {
    let Some(start) = code.find("pub enum Messages {") else {
        return Vec::new();
    };
    let body = &code[start..];
    let body = &body[..body.find("\n}").unwrap_or(body.len())];
    body.lines()
        .filter_map(|line| {
            let (variant, rest) = line.trim().split_once('(')?;
            let is_ident = !variant.is_empty()
                && variant
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_');
            (is_ident && rest.starts_with(variant)).then(|| variant.to_string())
        })
        .collect()
}

/// Tests that work for any DBC: for each message type, with several payload
/// patterns, the raw bytes round-trip, `Messages::from_can_message` dispatches
/// on the CAN ID to the right type, every signal can be read (via the
/// alternate `Debug` output), and payloads of the wrong size are rejected.
fn generate_tests(module: &str, file_name: &str, messages: &[String]) -> String {
    let mut out = format!(
        "//! Round-trip tests for every message in `database/{file_name}`.\n\
         //! Generated by `build.rs`; do not edit.\n\
         \n\
         use super::{module}::*;\n\
         use embedded_can::Frame;\n\
         \n\
         const PATTERNS: [u8; 4] = [0x00, 0xFF, 0x55, 0xAA];\n"
    );
    for message in messages {
        let test_name = snake_case(message);
        out.push_str(&format!(
            r#"
#[test]
fn {test_name}_round_trip() {{
    for fill in PATTERNS {{
        let payload = [fill; {message}::MESSAGE_SIZE];
        let msg = {message}::try_from(&payload[..]).expect("payload of MESSAGE_SIZE is accepted");
        assert_eq!(msg.raw(), &payload);
        assert_eq!(msg.id(), {message}::MESSAGE_ID);
        assert_eq!(msg.data(), &payload[..]);
        match Messages::from_can_message({message}::MESSAGE_ID, &payload) {{
            Ok(Messages::{message}(decoded)) => assert_eq!(decoded.raw(), &payload),
            #[allow(unreachable_patterns)] // a DBC file with one message
            Ok(other) => panic!("{message}::MESSAGE_ID decoded as {{other:?}}"),
            Err(e) => panic!("{message} did not decode: {{e:?}}"),
        }}
        // Reads every (non-multiplexed) signal.
        let _ = format!("{{msg:#?}}");
    }}
    assert!({message}::try_from(&[0u8; {message}::MESSAGE_SIZE + 1][..]).is_err());
}}
"#
        ));
    }
    out
}

/// `CamelCase`/`kebab-case`/`Mixed_Names` -> `snake_case`.
fn snake_case(text: &str) -> String {
    let mut name = String::new();
    let mut prev_lower = false;
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            if c.is_ascii_uppercase() && prev_lower {
                name.push('_');
            }
            prev_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
            name.push(c.to_ascii_lowercase());
        } else {
            if !name.ends_with('_') {
                name.push('_');
            }
            prev_lower = false;
        }
    }
    name.trim_matches('_').to_string()
}

/// Rust module name for a DBC file: its file name in snake_case.
fn module_name(path: &Path) -> String {
    let name = snake_case(&path.file_stem().unwrap_or_default().to_string_lossy());
    const KEYWORDS: &[&str] = &[
        "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum",
        "extern", "false", "fn", "for", "gen", "if", "impl", "in", "let", "loop", "match", "mod",
        "move", "mut", "pub", "ref", "return", "self", "static", "struct", "super", "trait",
        "true", "type", "unsafe", "use", "where", "while",
    ];
    if name.is_empty() || name.starts_with(|c: char| c.is_ascii_digit()) {
        format!("dbc_{name}")
    } else if KEYWORDS.contains(&name.as_str()) || name == "mod" {
        format!("{name}_dbc")
    } else {
        name
    }
}

/// Writes `content` to `path` unless the file already has exactly that content,
/// so unchanged generated files keep their timestamps.
fn write_if_changed(path: &Path, content: &str) -> std::io::Result<()> {
    if fs::read_to_string(path).is_ok_and(|old| old == content) {
        return Ok(());
    }
    fs::write(path, content)
}

/// Runs `git <args>` in `dir` and returns its trimmed output, or `None` if git
/// is missing or fails. Used for the commit hash and the related git queries.
fn run_git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn get_build_info(dir: &Path) {
    // Short commit hash, with "-dirty" if tracked files had uncommitted changes.
    let commit = run_git(dir, &["rev-parse", "--short=10", "HEAD"])
        .map(|hash| {
            let dirty = run_git(dir, &["status", "--porcelain", "--untracked-files=no"])
                .is_some_and(|s| !s.is_empty());
            if dirty {
                format!("{hash}-dirty")
            } else {
                hash
            }
        })
        .or_else(|| {
            std::env::var("GITHUB_SHA")
                .ok()
                .map(|s| s.chars().take(10).collect())
        })
        .unwrap_or_else(|| "unknown".into());
    println!("cargo:rustc-env=CAN2MODBUS_GIT_COMMIT={commit}");

    // Re-run when the checked-out commit or the index changes.
    if let Some(git_dir) = run_git(dir, &["rev-parse", "--absolute-git-dir"]) {
        let git_dir = PathBuf::from(git_dir);
        for file in ["HEAD", "index", "packed-refs"] {
            println!("cargo:rerun-if-changed={}", git_dir.join(file).display());
        }
        if let Some(head_ref) = run_git(dir, &["symbolic-ref", "-q", "HEAD"]) {
            println!(
                "cargo:rerun-if-changed={}",
                git_dir.join(head_ref).display()
            );
        }
    }

    // Build date in UTC; SOURCE_DATE_EPOCH allows reproducible builds.
    println!("cargo:rerun-if-env-changed=SOURCE_DATE_EPOCH");
    let secs = std::env::var("SOURCE_DATE_EPOCH")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs())
        });
    println!(
        "cargo:rustc-env=CAN2MODBUS_BUILD_DATE={}",
        get_utc_timestamp(secs)
    );
}

/// `YYYY-MM-DDTHH:MM:SSZ` for seconds since the Unix epoch.
fn get_utc_timestamp(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Civil-from-days (Howard Hinnant), valid for all dates after 1970.
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    )
}
