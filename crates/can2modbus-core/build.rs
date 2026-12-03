//! - Generates Rust types from `proto/heartbeat.proto` with prost.
//! - Generates Rust code from every `dbc/*.dbc` file with dbc-codegen into
//!   `src/can_messages/generated/` (not committed).
//! - Checks every Modbus map file `dbc/*.csv` against its DBC file and
//!   generates `src/modbus_map/generated/` from them (see `build/modbus_map.rs`).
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
    compile_protos(&manifest_dir)?;
    generate_dbc_code(&manifest_dir)?;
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

/// For every `dbc/*.dbc` file, generates into `src/can_messages/generated/`:
/// - `<name>.rs`: the Rust code (dbc-codegen), used as `can_messages::<name>`;
/// - `<name>_tests.rs`: round-trip tests for every message in it, so each DBC
///   file is tested by `cargo test` without writing tests by hand;
///
/// plus a `mod.rs` declaring them. Everything in `generated/` is produced here,
/// and only rewritten when its content changes.
fn generate_dbc_code(manifest_dir: &Path) -> Result<(), Box<dyn Error>> {
    let dbc_dir = manifest_dir.join("../../dbc");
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
        "//! Rust code generated from `dbc/*.dbc` by `build.rs` (dbc-codegen).\n\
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
            "\n/// Generated from `dbc/{file_name}`.\n\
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
                "\n/// Generated round-trip tests for `dbc/{file_name}`.\n\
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

    let map_dir = manifest_dir.join("src/modbus_map/generated");
    println!("cargo:rerun-if-changed={}", map_dir.display());
    modbus_map::generate(&dbc_dir, &read_files, &map_dir)?;
    Ok(())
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
        "//! Round-trip tests for every message in `dbc/{file_name}`.\n\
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
