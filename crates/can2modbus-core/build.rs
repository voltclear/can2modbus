//! Generates Rust types from `proto/heartbeat.proto` with prost.

use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let proto_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../proto");
    let heartbeat = proto_dir.join("heartbeat.proto");
    println!("cargo:rerun-if-changed={}", heartbeat.display());

    let mut config = prost_build::Config::new();
    config.protoc_executable(protoc_bin_vendored::protoc_bin_path()?);
    config.compile_protos(&[heartbeat], &[proto_dir])?;
    Ok(())
}
