//! Mirror of the `chicago-tdd-tools` module tree restricted to the pure assurance organ
//! families, via `#[path]` includes of the existing sources (single source of truth, no copies):
//! `rig_compiler::{error, manifest, digital_twin, cartographer, graphlaw, telemetry,
//! historian::{ring, stats, welch}, voter::codebook, copper_bird::{bus, codec}}`,
//! plus `nato::disclosure` and minimal `nato::{court, registry}` identifiers (`CourtId`,
//! `Verdict`, `COURT_REGISTRY`) required by `manifest` and `graphlaw`.
//!
//! Deliberately EXCLUDED (they are the broken or heavy surface): `nato/zero_ambient.rs`,
//! `rig_compiler/wasm_sut.rs`, `core/alert.rs`, full `nato::Court` trait wiring across all 20
//! court implementations, and the `conformance`/`ledger` kernel trees.

/// Minimal NATO court identifier and scoping disclosure surface required by `rig_compiler`.
#[cfg(feature = "nato")]
pub mod nato;

/// Pure assurance organ families from `chicago-tdd-tools::rig_compiler`.
#[cfg(feature = "rig-compiler")]
pub mod rig_compiler;
