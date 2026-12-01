//! - Generates Rust types from `proto/heartbeat.proto` with prost.
//! - Records the git commit and build date for the startup log line
//!   (`CAN2MODBUS_GIT_COMMIT`, `CAN2MODBUS_BUILD_DATE`).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    compile_protos(&manifest_dir)?;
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
