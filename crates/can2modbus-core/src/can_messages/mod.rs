//! CAN messages from the DBC files in `database/`.
//!
//! `build.rs` generates one Rust module per `database/*.dbc` file into `generated/`
//! with dbc-codegen, e.g. `database/SimpBMS.dbc` -> `can_messages::simp_bms`. That
//! folder is regenerated on every build and not committed; never edit it.
//! Hand-written tests for the generated code live in `test/`.

// Skipped by rustfmt so `cargo fmt` also works before the first build, when
// `generated/` doesn't exist yet.
#[rustfmt::skip]
mod generated;
pub use generated::*;

#[cfg(test)]
mod test;
