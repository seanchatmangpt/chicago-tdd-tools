//! Deterministic lithography DAG (`p-plan:Plan` projection) and double-projection
//! byte-identity verification.
//!
//! The addendum's deterministic lithography DAG projects each rig stage
//! (`Cartography`, `Guest Build`, `Saboteur Positive Control`, `Bird Execution`,
//! `Statistical Sentinel`, `Sealing`) as a typed `p-plan:Step` consuming and
//! producing typed `p-plan:Variable` artifacts. Double-projection lithography
//! executes the generator twice across independently allocated arenas, hashes the
//! canonical length-prefixed little-endian preimage with `BLAKE3`, and halts with
//! the typed [`RigError::NonDeterministicRigPlan`] on any single-bit discrepancy.

use crate::rig_compiler::error::RigError;
use crate::rig_compiler::graphlaw::RigPlan;
use crate::rig_compiler::lith::LithError;

/// Domain-separation tag for the canonical DAG preimage.
const DAG_DIGEST_DOMAIN: &[u8] = b"ctdd-lith-dag-v1";

/// Lithography DAG stage, in canonical `p-plan:Step` order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LithStage {
    /// Zero-modification SUT census and static cartography.
    Cartography,
    /// Hermetic out-of-tree guest build inside an ephemeral arena.
    GuestBuild,
    /// WASM saboteur positive control (must violate to count).
    SaboteurPositiveControl,
    /// Iron/Copper/Power bird digital-twin execution.
    BirdExecution,
    /// Statistical sentinel patrol (constant-time and drift bounds).
    StatisticalSentinel,
    /// Sealed dossier bundle with BLAKE3 Merkle chaining.
    Sealing,
}

impl LithStage {
    /// Canonical numeric tag used in the length-prefixed little-endian preimage.
    #[must_use]
    pub const fn tag(self) -> u8 {
        match self {
            Self::Cartography => 0,
            Self::GuestBuild => 1,
            Self::SaboteurPositiveControl => 2,
            Self::BirdExecution => 3,
            Self::StatisticalSentinel => 4,
            Self::Sealing => 5,
        }
    }

    /// Canonical stage name (addendum order).
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Cartography => "cartography",
            Self::GuestBuild => "guest_build",
            Self::SaboteurPositiveControl => "saboteur_positive_control",
            Self::BirdExecution => "bird_execution",
            Self::StatisticalSentinel => "statistical_sentinel",
            Self::Sealing => "sealing",
        }
    }
}

/// Typed artifact kind flowing between DAG steps (`p-plan:Variable`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LithArtifactKind {
    /// Raw, untouched customer SUT snapshot (input only).
    SutSource,
    /// SUT census Merkle root hex.
    CensusMerkleRoot,
    /// Compiled guest binary image (out-of-tree arena output).
    GuestBinary,
    /// Saboteur positive-control violation report.
    SabotageControlReport,
    /// Bird telemetry frame history digest.
    BirdTelemetry,
    /// Sentinel statistics receipt (Welch t, Welford/EWMA/CUSUM).
    SentinelStatistics,
    /// Sealed sovereign dossier bundle.
    SealedDossierBundle,
}

impl LithArtifactKind {
    /// Canonical numeric tag used in the preimage.
    #[must_use]
    pub const fn tag(self) -> u8 {
        match self {
            Self::SutSource => 0,
            Self::CensusMerkleRoot => 1,
            Self::GuestBinary => 2,
            Self::SabotageControlReport => 3,
            Self::BirdTelemetry => 4,
            Self::SentinelStatistics => 5,
            Self::SealedDossierBundle => 6,
        }
    }

    /// Canonical artifact-kind name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::SutSource => "sut_source",
            Self::CensusMerkleRoot => "census_merkle_root",
            Self::GuestBinary => "guest_binary",
            Self::SabotageControlReport => "sabotage_control_report",
            Self::BirdTelemetry => "bird_telemetry",
            Self::SentinelStatistics => "sentinel_statistics",
            Self::SealedDossierBundle => "sealed_dossier_bundle",
        }
    }
}

/// One ordered DAG step: a stage consuming and producing typed artifacts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LithStep {
    /// The lithography stage this step executes.
    pub stage: LithStage,
    /// Typed artifact the step consumes.
    pub consumes: LithArtifactKind,
    /// Typed artifact the step produces.
    pub produces: LithArtifactKind,
}

/// Validated deterministic lithography DAG.
///
/// Construction is the typestate admission gate: a `LithographyDag` cannot be
/// built from steps that are empty, out of canonical stage order, or whose typed
/// artifact chain is broken — out-of-domain DAGs are refused with
/// [`LithError::DagMalformed`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LithographyDag {
    steps: Vec<LithStep>,
    plan_digest_hex: Option<String>,
}

impl LithographyDag {
    /// Canonical six-stage DAG in addendum order, unbound to a `RigPlan`.
    #[must_use]
    pub fn canonical() -> Self {
        let steps = vec![
            LithStep {
                stage: LithStage::Cartography,
                consumes: LithArtifactKind::SutSource,
                produces: LithArtifactKind::CensusMerkleRoot,
            },
            LithStep {
                stage: LithStage::GuestBuild,
                consumes: LithArtifactKind::CensusMerkleRoot,
                produces: LithArtifactKind::GuestBinary,
            },
            LithStep {
                stage: LithStage::SaboteurPositiveControl,
                consumes: LithArtifactKind::GuestBinary,
                produces: LithArtifactKind::SabotageControlReport,
            },
            LithStep {
                stage: LithStage::BirdExecution,
                consumes: LithArtifactKind::SabotageControlReport,
                produces: LithArtifactKind::BirdTelemetry,
            },
            LithStep {
                stage: LithStage::StatisticalSentinel,
                consumes: LithArtifactKind::BirdTelemetry,
                produces: LithArtifactKind::SentinelStatistics,
            },
            LithStep {
                stage: LithStage::Sealing,
                consumes: LithArtifactKind::SentinelStatistics,
                produces: LithArtifactKind::SealedDossierBundle,
            },
        ];
        Self { steps, plan_digest_hex: None }
    }

    /// Canonical DAG bound to a compiled [`RigPlan`]: the plan digest hex is
    /// woven into the canonical preimage so double-projection covers the plan.
    ///
    /// # Errors
    ///
    /// Returns [`LithError::DagMalformed`] when the plan digest hex is not
    /// exactly 64 lowercase-or-uppercase hex characters (fail closed).
    pub fn bound_to_plan(plan: &RigPlan) -> Result<Self, LithError> {
        let hex = plan.plan_digest_hex.as_str();
        let is_valid = hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit());
        if !is_valid {
            return Err(LithError::DagMalformed {
                detail: format!(
                    "RigPlan digest hex must be 64 hex characters, found {}",
                    hex.len()
                ),
            });
        }
        Ok(Self {
            steps: Self::canonical().steps,
            plan_digest_hex: Some(plan.plan_digest_hex.clone()),
        })
    }

    /// The admitted steps in canonical order.
    #[must_use]
    pub fn steps(&self) -> &[LithStep] {
        &self.steps
    }

    /// The bound `RigPlan` digest hex, if this DAG was bound to a plan.
    #[must_use]
    pub fn plan_digest_hex(&self) -> Option<&str> {
        self.plan_digest_hex.as_deref()
    }

    /// Typestate admission gate: refuse empty DAGs, stages outside the canonical
    /// order, duplicate stages, or a broken typed artifact chain.
    ///
    /// # Errors
    ///
    /// Returns [`LithError::DagMalformed`] with the exact refusal reason.
    pub fn admit(steps: Vec<LithStep>) -> Result<Self, LithError> {
        if steps.is_empty() {
            return Err(LithError::DagMalformed {
                detail: "lithography DAG must contain at least one step".to_string(),
            });
        }
        if steps[0].stage != LithStage::Cartography {
            return Err(LithError::DagMalformed {
                detail: format!(
                    "DAG must begin at the cartography stage, found `{}`",
                    steps[0].stage.name()
                ),
            });
        }
        for pair in steps.windows(2) {
            let stage_gap = pair[1].stage.tag() != pair[0].stage.tag().saturating_add(1);
            if stage_gap {
                return Err(LithError::DagMalformed {
                    detail: format!(
                        "stages must advance in canonical order: `{}` followed by `{}`",
                        pair[0].stage.name(),
                        pair[1].stage.name()
                    ),
                });
            }
            if pair[0].produces != pair[1].consumes {
                return Err(LithError::DagMalformed {
                    detail: format!(
                        "typed artifact chain broken after `{}`: produces `{}` but next step consumes `{}`",
                        pair[0].stage.name(),
                        pair[0].produces.name(),
                        pair[1].consumes.name()
                    ),
                });
            }
        }
        Ok(Self { steps, plan_digest_hex: None })
    }
}

/// Encode a [`LithographyDag`] into the canonical length-prefixed little-endian
/// preimage.
///
/// Layout: 16-byte domain tag `ctdd-lith-dag-v1`, then the plan-digest string
/// (u64 LE length prefix + bytes, length 0 when unbound), then the u64 LE step
/// count, then per step one u8 stage tag + u8 consumes tag + u8 produces tag.
#[must_use]
pub fn encode_dag(dag: &LithographyDag) -> Vec<u8> {
    let mut out = Vec::with_capacity(32 + dag.steps.len() * 3);
    out.extend_from_slice(DAG_DIGEST_DOMAIN);
    let digest_bytes = dag.plan_digest_hex.as_deref().unwrap_or("").as_bytes();
    out.extend_from_slice(&u64::try_from(digest_bytes.len()).unwrap_or(u64::MAX).to_le_bytes());
    out.extend_from_slice(digest_bytes);
    out.extend_from_slice(&u64::try_from(dag.steps.len()).unwrap_or(u64::MAX).to_le_bytes());
    for step in &dag.steps {
        out.push(step.stage.tag());
        out.push(step.consumes.tag());
        out.push(step.produces.tag());
    }
    out
}

/// Projection of one arena: canonical preimage bytes plus `BLAKE3` digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DagProjection {
    /// Canonical length-prefixed little-endian preimage from this arena.
    pub preimage: Vec<u8>,
    /// `BLAKE3` digest over the preimage.
    pub digest: [u8; 32],
    /// Lowercase hex of [`Self::digest`].
    pub digest_hex: String,
}

/// Project the DAG in a single freshly allocated arena.
///
/// The DAG is deep-cloned into a new allocation before encoding so each arena
/// owns its step data independently.
#[must_use]
pub fn project_arena(dag: &LithographyDag) -> DagProjection {
    let arena_steps = dag.steps.clone();
    let arena_digest_hex = dag.plan_digest_hex.clone();
    let arena = LithographyDag { steps: arena_steps, plan_digest_hex: arena_digest_hex };
    let preimage = encode_dag(&arena);
    let digest = *blake3::hash(&preimage).as_bytes();
    DagProjection { digest_hex: hex::encode(digest), digest, preimage }
}

/// Comparator: hash two arena preimages and refuse any single-bit divergence.
///
/// # Errors
///
/// Returns [`RigError::NonDeterministicRigPlan`] carrying both arena digest hexes
/// when the preimages differ in any byte or length; otherwise returns the
/// `BLAKE3` digest over the agreed preimage.
pub fn verify_arena_identity(a: &[u8], b: &[u8]) -> Result<[u8; 32], RigError> {
    let digest_a = blake3::hash(a);
    let digest_b = blake3::hash(b);
    if a != b || digest_a.as_bytes() != digest_b.as_bytes() {
        return Err(RigError::NonDeterministicRigPlan {
            first: digest_a.to_hex().to_string(),
            second: digest_b.to_hex().to_string(),
        });
    }
    Ok(*digest_a.as_bytes())
}

/// Double-projection lithography: compile the DAG across two independently
/// allocated arenas and verify byte-identical preimages and digests.
///
/// # Errors
///
/// Returns [`RigError::NonDeterministicRigPlan`] when the two arena projections
/// diverge in any single bit.
pub fn double_project(dag: &LithographyDag) -> Result<DagProjection, RigError> {
    let arena_a = project_arena(dag);
    let arena_b = project_arena(dag);
    if arena_a.preimage != arena_b.preimage || arena_a.digest != arena_b.digest {
        return Err(RigError::NonDeterministicRigPlan {
            first: arena_a.digest_hex,
            second: arena_b.digest_hex,
        });
    }
    Ok(arena_a)
}
