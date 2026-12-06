//! Deterministic rig lithography plane.
//!
//! Models ontology-projected wire layouts, the lithography DAG with
//! double-projection byte-identity, covering arrays, and the 4-ISA /
//! 2-compiler lockstep plan.
//!
//! Per the v26.11.30 ontology addendum, this plane projects the public-ontology
//! `SHACL` TBox (`ontology/public/60-wire.ttl` `sh:order` facts, foreign-owned,
//! consumed as normative reference only) into typed layout tables, and models
//! the lithography DAG as ordered `p-plan:Step`s with typed artifact inputs and
//! outputs. Every public constructor is a typestate admission gate: inputs
//! outside the declared domain are refused with typed errors, never coerced.

#![allow(
    clippy::module_name_repetitions,
    reason = "public names deliberately mirror their module family (CoveringArray in covering, LockstepPlan in lockstep)"
)]

pub mod covering;
pub mod dag;
pub mod lockstep;
pub mod wire;

pub use covering::{
    build_covering_array, CoveringArray, CoveringArraySpec, MAX_CELLS, MAX_COLUMNS, MAX_LEVEL,
    MAX_ROWS, MAX_STRENGTH, MIN_COLUMNS, MIN_STRENGTH,
};
pub use dag::{
    double_project, encode_dag, project_arena, verify_arena_identity, DagProjection,
    LithArtifactKind, LithStage, LithStep, LithographyDag,
};
pub use lockstep::{
    attempt_guest_lockstep_build, full_lockstep_plan, verify_plan_complete, CodegenBackend,
    GuestBuildRequest, IsaTarget, LockstepBuildReceipt, LockstepPlan, LockstepPlanRow,
    TOOLCHAIN_ABSENT_MESSAGE,
};
pub use wire::{
    ctrt_field_offset, field_offset, ocel64_field_bit_offset, verify_ctrt_layout,
    verify_field_table, verify_ocel64_layout, LayoutReport, WireField, CTRT_FIELDS,
    CTRT_RECORD_LEN, OCEL64_FIELDS, OCEL64_WORD_BITS,
};

use std::fmt;

/// Typed refusals of the lithography plane.
///
/// Divergent double projections use the canonical
/// [`RigError::NonDeterministicRigPlan`]; every other out-of-domain input is
/// refused here with the failing fact recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LithError {
    /// Covering-array input outside the admitted domain
    /// (`1 <= t <= 6`, `k >= 10`, levels `2..=31`, bounded lattice).
    CoveringArrayDomain {
        /// Exact refused fact.
        detail: String,
    },
    /// Lithography DAG outside the canonical shape (empty, out-of-order
    /// stages, or broken typed artifact chain), or a plan binding with an
    /// invalid digest encoding.
    DagMalformed {
        /// Exact refused fact.
        detail: String,
    },
    /// Lockstep plan data missing or duplicating a target x backend row.
    PlanIncomplete {
        /// Exact missing or duplicated combination.
        detail: String,
    },
    /// Wire-layout projection diverges from the transcribed ontology totals.
    LayoutViolation {
        /// Exact layout defect.
        detail: String,
    },
    /// Pinned `frozen-rust` toolchain bundle absent; cross-compilation is
    /// refused, never faked.
    ToolchainAbsent {
        /// Exact `UNSUPPORTED(toolchain_absent)` message.
        message: String,
    },
}

impl fmt::Display for LithError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CoveringArrayDomain { detail } => {
                write!(formatter, "CTDD-LITH-001 covering array domain refusal: {detail}")
            }
            Self::DagMalformed { detail } => {
                write!(formatter, "CTDD-LITH-002 malformed lithography DAG: {detail}")
            }
            Self::PlanIncomplete { detail } => {
                write!(formatter, "CTDD-LITH-003 incomplete lockstep plan: {detail}")
            }
            Self::LayoutViolation { detail } => {
                write!(formatter, "CTDD-LITH-004 wire layout violation: {detail}")
            }
            Self::ToolchainAbsent { message } => {
                write!(formatter, "CTDD-LITH-005 {message}")
            }
        }
    }
}

impl std::error::Error for LithError {}
