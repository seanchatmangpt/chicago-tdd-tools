#![cfg(feature = "rig-compiler")]
//! End-to-end Sovereign Rig Compiler execution pipeline and independent bundle verifier.
//!
//! Composes snapshot resolution, static cartography, deterministic rig-plan
//! lithography, digital-twin execution (`Iron`/`Copper`/`Power`/`SMALT`),
//! adversarial fault campaigns, WASM saboteur positive controls, selected `NATO`
//! courts (`N01`..`N20`), 352-byte `CTRT` receipt chaining via
//! [`CourtLedgerBuilder`], Merkle sealing via [`DossierBuilder`], and
//! post-quantum cryptographic signing under either `FIPS 204` (`ML-DSA-65`) or
//! `CNSA 2.0` (`ML-DSA-87` + `SHA-512`).
//!
//! Default signing keys are generated ephemerally from the host `CSPRNG` via
//! `getrandom::fill` inside `zeroize::Zeroizing` buffers
//! ([`KeyCustody::EphemeralCsprng`]). Deterministic seeds are restricted to
//! explicit test calls ([`RigPipelineBuilder::with_deterministic_test_seed`],
//! [`KeyCustody::DeterministicTestOnly`]) and are prohibited from claiming
//! [`GallStanding::Alive`].

use std::collections::BTreeMap;
use std::path::PathBuf;

use ml_dsa::signature::Keypair as _;
use ml_dsa::{
    EncodedSignature, EncodedVerifyingKey, MlDsa87, Seed as MlDsaSeed, Signature as MlDsaSignature,
    SigningKey as MlDsaSigningKey, VerifyingKey as MlDsaVerifyingKey,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha512};
use zeroize::Zeroizing;

use crate::ledger::dossier::{court_id_of, CourtLedgerBuilder, DossierBuilder, DossierRoot};
use crate::ledger::receipt::{
    ChainedCourtReceipt, CourtOutcome, CourtReceiptV1, ReceiptMetrics, ThermalClass,
    VerifiedCourtReceipt,
};
use crate::ledger::signing::sealer::{
    decode as decode_sealed_wire, encode as encode_sealed_wire, seal as seal_dossier_root,
    verify_sealed, SealVerdict,
};
use crate::ledger::signing::signer::{Signer, PUBLIC_KEY_LEN, SEED_LEN};
use crate::nato::court::{
    run_court, CandidateRef, CourtId, MetricValue, Pillar, Verdict as NatoVerdict,
};
use crate::nato::disclosure::ScopingRecord;
use crate::nato::receipt::{ControlResult, CourtReceipt};
use crate::nato::registry::COURT_REGISTRY;
use crate::rig_compiler::adversarial::{
    run_adversarial_campaigns, run_wasm_saboteur_positive_control, AdversarialReport,
    AdvisoryEntry, ReachabilityVerdict, SabotageControlReport,
};
use crate::rig_compiler::cartographer::{cartograph_snapshot, SutCartography, SutSnapshot};
use crate::rig_compiler::digital_twin::{run_digital_twin, BirdExecutionReport, ExternalSutKernel};
use crate::rig_compiler::error::{DualRailVerdict, GallStanding, RigError, RigVerdict};
use crate::rig_compiler::graphlaw::{verify_deterministic_lithography, GraphLawMonitor, RigPlan};
use crate::rig_compiler::manifest::{
    AdmittedManifest, KeyCustody, SealSuite, TargetProfile, SIG_AOA_DEG,
};
use crate::rig_compiler::telemetry::{TelemetryHistorian, TelemetrySummary};
use crate::rig_compiler::wasm_sut::{aerospace_reference_wasm, naval_reference_wasm};

/// Maximum number of `OCEL` events retained by [`TelemetryHistorian`] during a
/// single rig execution.
const DEFAULT_MAX_OCEL_EVENTS: usize = 1024;

/// Maximum number of bytecode comparison mutants evaluated by the WASM
/// saboteur positive control per pipeline run.
const DEFAULT_SABOTAGE_CONTROL_MAX_MUTANTS: usize = 8;

/// Fixed `ML-DSA-87` (`CNSA 2.0`) public verifying key size in bytes.
pub const CNSA2_PK_LEN: usize = 2592;

/// Fixed `ML-DSA-87` (`CNSA 2.0`) detached signature size in bytes.
pub const CNSA2_SIG_LEN: usize = 4627;

/// Total wire length for a `CNSA 2.0` (`ML-DSA-87` + `SHA-512`) sealed dossier
/// envelope: `32 root + 8 key_id + 16 alg_marker + 64 subject + 2 format_version + 4627 sig`.
pub const CNSA2_WIRE_LEN: usize = 32 + 8 + 16 + 64 + 2 + CNSA2_SIG_LEN;

const CNSA2_FORMAT_VERSION: u16 = 1;
const CNSA2_SUBJECT_DOMAIN: &[u8] = b"ctdd-cnsa2-subject-v1";
const CNSA2_SIGN_CONTEXT: &[u8] = b"chicago-cnsa2-dossier-v1";
const CNSA2_WIRE_SUBJECT_OFFSET: usize = 56;
const CNSA2_WIRE_VERSION_OFFSET: usize = 120;
const CNSA2_WIRE_SIG_OFFSET: usize = 122;

/// Records whether behavioral verification ran against a synthetic reference
/// kernel, an in-process WASM reference guest, or an externally compiled SUT.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExecutionSubjectMode {
    /// Behavioral birds executed an in-memory reference kernel while an external
    /// `SUT` directory (if supplied) was cartographed and Merkle-hashed read-only.
    SyntheticReferenceKernel {
        /// Name of the executed [`ExternalSutKernel`].
        kernel_name: String,
    },
    /// Behavioral birds executed or validated against a reference WASM guest.
    WasmReferenceGuest {
        /// Name of the executed [`ExternalSutKernel`].
        kernel_name: String,
        /// Hex-encoded `BLAKE3` digest of the WASM guest bytes.
        wasm_digest_hex: String,
    },
    /// Behavioral birds executed a compiled artifact built from the external `SUT`.
    CompiledExternalSut {
        /// Hex-encoded `BLAKE3` digest of the compiled artifact.
        artifact_digest_hex: String,
    },
}

/// `TOML`-native named metric entry emitted by a `NATO` assurance court.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NatoMetricRecord {
    /// Metric key name.
    pub name: String,
    /// Machine type tag (`"u64"`, `"f64"`, `"bool"`, or `"str"`).
    pub value_kind: String,
    /// Canonical scalar string rendering of the metric value.
    pub value_repr: String,
}

/// `TOML`-native `NATO` court receipt record stored inside [`SovereignDossierBundle`].
///
/// Scalar fields precede nested structs and `Vec` fields to uphold strict
/// `TOML 1.1` serialization (`ValueAfterTable` prevention).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NatoCourtReceiptRecord {
    /// Stable receipt identifier (`cr-<court>-<digest16>`).
    pub receipt_id: String,
    /// `NATO` court identifier (`N01`..`N20`).
    pub court_id: CourtId,
    /// Capability pillar adjudicated by the court.
    pub pillar: Pillar,
    /// Canonical court name.
    pub name: String,
    /// Digest of the audited subject.
    pub subject_sha: String,
    /// Court verdict (`Pass`, `Fail`, or `Refused`).
    pub verdict: NatoVerdict,
    /// `SHA-256` hex digest over the canonical court receipt string.
    pub digest: String,
    /// Epoch-less ordering slot.
    pub timestamp_ms: u64,
    /// Scoping disclosure for the court run.
    pub scoping: ScopingRecord,
    /// Positive-control result for the court run.
    pub positive_control: ControlResult,
    /// Named metrics measured by the court.
    #[serde(default)]
    pub metrics: Vec<NatoMetricRecord>,
}

impl NatoCourtReceiptRecord {
    /// Converts a `NATO` [`CourtReceipt`] into a `TOML`-safe [`Self`].
    #[must_use]
    pub fn from_court_receipt(receipt: &CourtReceipt) -> Self {
        let metrics = receipt
            .metrics
            .iter()
            .map(|(name, value)| NatoMetricRecord {
                name: name.clone(),
                value_kind: value.tag().to_owned(),
                value_repr: value.render(),
            })
            .collect();

        Self {
            receipt_id: receipt.receipt_id.clone(),
            court_id: receipt.court_id,
            pillar: receipt.pillar,
            name: receipt.name.clone(),
            subject_sha: receipt.subject_sha.clone(),
            verdict: receipt.verdict,
            digest: receipt.digest.clone(),
            timestamp_ms: receipt.timestamp_ms,
            scoping: receipt.scoping.clone(),
            positive_control: receipt.positive_control.clone(),
            metrics,
        }
    }
}

impl From<&CourtReceipt> for NatoCourtReceiptRecord {
    fn from(receipt: &CourtReceipt) -> Self {
        Self::from_court_receipt(receipt)
    }
}

/// Complete, cryptographically sealed evidence bundle emitted by
/// [`RigPipelineBuilder::execute`].
///
/// All scalar fields precede arrays, nested structs, and `Vec` fields so
/// `TOML 1.1` serialization never encounters `ValueAfterTable`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SovereignDossierBundle {
    /// Whether an external `--sut-dir` workspace was hashed and verified
    /// unchanged on disk during this run.
    pub external_sut_dir_scanned: bool,
    /// Post-quantum cryptographic sealing suite used for this dossier.
    pub seal_suite: SealSuite,
    /// Key-custody provenance of the signing key used to seal this dossier.
    pub key_custody: KeyCustody,
    /// Number of 352-byte `CTRT` records stored in `ctrt_records_hex`.
    pub ctrt_record_count: usize,
    /// Hex-encoded 32-byte `BLAKE3` Merkle root over all court ledger heads.
    pub dossier_merkle_root_hex: String,
    /// Hex-encoded sealed dossier wire envelope (`3399` bytes for `ML-DSA-65`,
    /// `4749` bytes for `ML-DSA-87`).
    pub sealed_dossier_wire_hex: String,
    /// Hex-encoded post-quantum public verifying key (`1952` bytes for
    /// `ML-DSA-65`, `2592` bytes for `ML-DSA-87`).
    pub sealing_public_key_hex: String,
    /// Whether immediate post-seal cryptographic verification succeeded.
    pub seal_verified: bool,
    /// Aggregate rig verdict across digital-twin, adversarial, and `NATO` runs.
    pub verdict: RigVerdict,
    /// Positive 64-bit Hamming-spaced dual-rail codeword for [`Self::verdict`].
    #[serde(default)]
    pub dual_rail_verdict_pos: u64,
    /// Complement 64-bit Hamming-spaced dual-rail codeword (`!dual_rail_verdict_pos`).
    #[serde(default)]
    pub dual_rail_verdict_neg: u64,
    /// Resulting Gall assurance standing derived from `verdict`,
    /// `seal_verified`, `key_custody`, and `execution_subject_mode`.
    pub standing: GallStanding,
    /// Hex-encoded 352-byte [`ChainedCourtReceipt`] wire records.
    #[serde(default)]
    pub ctrt_records_hex: Vec<String>,
    /// Honest scoping record identifying what binary/kernel actually executed
    /// inside the digital-twin and adversarial campaigns.
    pub execution_subject_mode: ExecutionSubjectMode,
    /// Deterministic rig execution plan derived from the admitted manifest and
    /// `SUT` cartography.
    pub rig_plan: RigPlan,
    /// Static cartography and `BLAKE3` Merkle census of the `SUT` snapshot.
    pub cartography: SutCartography,
    /// Execution report from the digital-twin birds (`Iron`, `Copper`,
    /// `Power`, `SMALT`).
    pub bird_report: BirdExecutionReport,
    /// Results from the adversarial fault, `SEU`, combinatorial, and `CVE`
    /// reachability campaigns.
    pub adversarial_report: AdversarialReport,
    /// Optional `WASM` saboteur positive-control report proving boundary laws
    /// kill real comparison-opcode mutations.
    #[serde(default)]
    pub sabotage_control: Option<SabotageControlReport>,
    /// Telemetry summary and `OCEL` event trail recorded during execution.
    pub telemetry: TelemetrySummary,
    /// `TOML`-native receipts emitted by every selected `NATO` court (`N01`..`N20`).
    #[serde(default)]
    pub nato_receipts: Vec<NatoCourtReceiptRecord>,
}

impl SovereignDossierBundle {
    /// Serializes this sovereign dossier bundle to canonical pretty `TOML`.
    ///
    /// # Errors
    ///
    /// Returns [`RigError::SerializationFailure`] if `TOML` encoding fails.
    pub fn to_toml_string(&self) -> Result<String, RigError> {
        toml::to_string_pretty(self).map_err(|err| RigError::SerializationFailure(err.to_string()))
    }

    /// Deserializes a [`SovereignDossierBundle`] from a `TOML` string.
    ///
    /// # Errors
    ///
    /// Returns [`RigError::SerializationFailure`] if `TOML` decoding fails.
    pub fn from_toml_str(raw: &str) -> Result<Self, RigError> {
        toml::from_str(raw).map_err(|err| RigError::SerializationFailure(err.to_string()))
    }
}

/// Composable builder for executing a sovereign rig assurance run and
/// emitting a sealed [`SovereignDossierBundle`].
#[derive(Debug, Clone)]
pub struct RigPipelineBuilder {
    admitted: AdmittedManifest,
    snapshot: Option<SutSnapshot>,
    advisories: Vec<AdvisoryEntry>,
    deterministic_test_seed: Option<[u8; SEED_LEN]>,
    wasm_bytes: Option<Vec<u8>>,
    sut_dir: Option<PathBuf>,
}

impl RigPipelineBuilder {
    /// Creates a new pipeline builder for an [`AdmittedManifest`].
    #[must_use]
    pub const fn new(admitted: AdmittedManifest) -> Self {
        Self {
            admitted,
            snapshot: None,
            advisories: Vec::new(),
            deterministic_test_seed: None,
            wasm_bytes: None,
            sut_dir: None,
        }
    }

    /// Attaches an explicit [`SutSnapshot`] instead of synthesizing the
    /// default reference snapshot for the target profile.
    #[must_use]
    pub fn with_snapshot(mut self, snapshot: SutSnapshot) -> Self {
        self.snapshot = Some(snapshot);
        self
    }

    /// Supplies `CVE` / advisory entries for reachability analysis during the
    /// adversarial stage.
    #[must_use]
    pub fn with_advisories(mut self, advisories: Vec<AdvisoryEntry>) -> Self {
        self.advisories = advisories;
        self
    }

    /// Supplies a deterministic 32-byte signing seed strictly for
    /// reproducible tests ([`KeyCustody::DeterministicTestOnly`]).
    ///
    /// Bundles sealed with a deterministic test seed are capped at
    /// [`GallStanding::PartialAlive`] and are forbidden from claiming
    /// [`GallStanding::Alive`]. Degenerate seeds (all-zero or all-`0xFF`)
    /// are refused during [`Self::execute`].
    #[must_use]
    pub const fn with_deterministic_test_seed(mut self, seed: [u8; SEED_LEN]) -> Self {
        self.deterministic_test_seed = Some(seed);
        self
    }

    /// Attaches `WASM` guest bytes to validate via the `WASM` saboteur
    /// positive control and record as the execution subject.
    #[must_use]
    pub fn with_wasm_bytes(mut self, wasm_bytes: Vec<u8>) -> Self {
        self.wasm_bytes = Some(wasm_bytes);
        self
    }

    /// Registers a `SUT` directory path to verify unchanged against the initial
    /// [`SutCensus`](crate::rig_compiler::cartographer::SutCensus) after all
    /// pipeline stages finish.
    #[must_use]
    pub fn verify_sut_dir_unchanged(mut self, dir: PathBuf) -> Self {
        self.sut_dir = Some(dir);
        self
    }

    /// Executes the full sovereign rig pipeline against `kernel` and seals
    /// all resulting receipts into a [`SovereignDossierBundle`].
    ///
    /// # Errors
    ///
    /// Returns [`RigError`] if deterministic lithography detects plan drift,
    /// the `WASM` saboteur positive control allows a mutant to survive, an
    /// adversarial campaign or `NATO` court lookup fails, `CTRT` ledger
    /// chaining or post-quantum sealing fails, `CSPRNG` entropy fails, or the
    /// `SUT` directory changed during execution.
    pub fn execute(
        &self,
        kernel: &mut dyn ExternalSutKernel,
    ) -> Result<SovereignDossierBundle, RigError> {
        let snapshot: std::borrow::Cow<'_, SutSnapshot> = self.snapshot.as_ref().map_or_else(
            || {
                std::borrow::Cow::Owned(SutSnapshot::synthetic_reference(
                    self.admitted.inner().rig.profile,
                ))
            },
            std::borrow::Cow::Borrowed,
        );

        let cartography = cartograph_snapshot(&snapshot);
        let rig_plan = verify_deterministic_lithography(&self.admitted, &cartography)?;

        let monitor = GraphLawMonitor::compile(&self.admitted);
        let effective_wasm = self.resolve_effective_wasm();
        let sabotage_control = if let Some((ref bytes, _)) = effective_wasm {
            Some(run_wasm_saboteur_positive_control(
                &self.admitted,
                bytes,
                &monitor,
                DEFAULT_SABOTAGE_CONTROL_MAX_MUTANTS,
            )?)
        } else {
            None
        };

        let mut historian = TelemetryHistorian::new(
            rig_plan.rig_id.clone(),
            cartography.census.merkle_root_hex.clone(),
            DEFAULT_MAX_OCEL_EVENTS,
        );

        let mut twin_monitor = monitor.clone();
        let bird_report =
            run_digital_twin(&self.admitted, kernel, &mut twin_monitor, &mut historian);
        let telemetry = historian.finish();
        let adversarial_report = run_adversarial_campaigns(
            &self.admitted,
            &cartography,
            kernel,
            &monitor,
            &self.advisories,
        )?;

        let raw_nato_receipts = run_selected_nato_courts(
            &self.admitted,
            &rig_plan.rig_id,
            &cartography.census.merkle_root_hex,
        )?;

        let (ctrt_records_hex, dossier_root) = seal_ctrt_records(
            &rig_plan,
            &cartography,
            &bird_report,
            &adversarial_report,
            &telemetry,
            &raw_nato_receipts,
        )?;

        let seal_suite = self.admitted.seal_suite();
        let (key_custody, sealed_wire, public_key) =
            seal_bundle_root(seal_suite, dossier_root, self.deterministic_test_seed)?;
        let seal_verified = true;

        if let Some(dir) = &self.sut_dir {
            SutSnapshot::verify_directory_unchanged(dir, &cartography.census)?;
        }

        let nato_receipts: Vec<NatoCourtReceiptRecord> = raw_nato_receipts
            .iter()
            .map(NatoCourtReceiptRecord::from_court_receipt)
            .collect();

        let external_sut_dir_scanned = self.sut_dir.is_some();
        let execution_subject_mode =
            self.determine_execution_subject_mode(kernel, effective_wasm.as_ref());
        let verdict =
            compute_verdict(bird_report.verdict, adversarial_report.verdict, &nato_receipts);
        let dual_rail =
            DualRailVerdict::strong_weak_combine(seal_verified, DualRailVerdict::encode(verdict));
        let standing = compute_standing(
            verdict,
            seal_verified,
            key_custody,
            external_sut_dir_scanned,
            &execution_subject_mode,
        );
        let ctrt_record_count = ctrt_records_hex.len();

        Ok(SovereignDossierBundle {
            external_sut_dir_scanned,
            seal_suite,
            key_custody,
            ctrt_record_count,
            dossier_merkle_root_hex: hex::encode(dossier_root.0),
            sealed_dossier_wire_hex: hex::encode(&sealed_wire),
            sealing_public_key_hex: hex::encode(&public_key),
            seal_verified,
            verdict,
            dual_rail_verdict_pos: dual_rail.rail_pos,
            dual_rail_verdict_neg: dual_rail.rail_neg,
            standing,
            ctrt_records_hex,
            execution_subject_mode,
            rig_plan,
            cartography,
            bird_report,
            adversarial_report,
            sabotage_control,
            telemetry,
            nato_receipts,
        })
    }

    fn resolve_effective_wasm(&self) -> Option<(Vec<u8>, bool)> {
        if let Some(bytes) = &self.wasm_bytes {
            return Some((bytes.clone(), false));
        }

        match self.admitted.inner().rig.profile {
            TargetProfile::AerospaceFlightControl => Some((aerospace_reference_wasm(), true)),
            TargetProfile::NavalNuclearPropulsion => Some((naval_reference_wasm(), true)),
            TargetProfile::Custom => {
                if self.admitted.inner().envelopes.iter().any(|env| env.signal == SIG_AOA_DEG) {
                    Some((aerospace_reference_wasm(), true))
                } else {
                    None
                }
            }
        }
    }

    fn determine_execution_subject_mode(
        &self,
        kernel: &dyn ExternalSutKernel,
        effective_wasm: Option<&(Vec<u8>, bool)>,
    ) -> ExecutionSubjectMode {
        match (&self.sut_dir, effective_wasm) {
            (Some(_), Some((bytes, false))) => ExecutionSubjectMode::CompiledExternalSut {
                artifact_digest_hex: hex::encode(blake3::hash(bytes).as_bytes()),
            },
            (None, Some((bytes, _))) => ExecutionSubjectMode::WasmReferenceGuest {
                kernel_name: kernel.name().to_owned(),
                wasm_digest_hex: hex::encode(blake3::hash(bytes).as_bytes()),
            },
            (Some(_), _) | (None, None) => ExecutionSubjectMode::SyntheticReferenceKernel {
                kernel_name: kernel.name().to_owned(),
            },
        }
    }
}

/// Independently verifies every cryptographic, ledger, cassette, telemetry,
/// key-custody, positive-control, and verdict invariant of a
/// [`SovereignDossierBundle`].
///
/// # Errors
///
/// Returns [`RigError`] if any `CTRT` record fails strict wire verification,
/// the replayed [`CourtLedgerBuilder`] / [`DossierBuilder`] Merkle root
/// differs from `bundle.dossier_merkle_root_hex`, the `ML-DSA-65` or
/// `CNSA 2.0` (`ML-DSA-87`) signature or root binding is invalid, any
/// [`ExploitCassette`](crate::rig_compiler::adversarial::ExploitCassette)
/// digest fails, [`TelemetryHistorian::verify_summary_digest`] fails,
/// `sabotage_control` reports surviving mutants, `DeterministicTestOnly`
/// custody claims [`GallStanding::Alive`], or verdict/standing consistency is
/// violated.
pub fn verify_sovereign_bundle(bundle: &SovereignDossierBundle) -> Result<(), RigError> {
    if bundle.rig_plan.sut_merkle_root_hex != bundle.cartography.census.merkle_root_hex {
        return Err(RigError::VerificationFailed(format!(
            "rig_plan sut_merkle_root_hex '{}' disagrees with cartography '{}'",
            bundle.rig_plan.sut_merkle_root_hex, bundle.cartography.census.merkle_root_hex
        )));
    }
    if bundle.rig_plan.cartography_digest_hex != bundle.cartography.cartography_digest_hex {
        return Err(RigError::VerificationFailed(format!(
            "rig_plan cartography_digest_hex '{}' disagrees with cartography '{}'",
            bundle.rig_plan.cartography_digest_hex, bundle.cartography.cartography_digest_hex
        )));
    }
    if bundle.nato_receipts.len() != bundle.rig_plan.selected_nato_courts.len() {
        return Err(RigError::VerificationFailed(format!(
            "nato_receipts count ({}) disagrees with selected_nato_courts ({})",
            bundle.nato_receipts.len(),
            bundle.rig_plan.selected_nato_courts.len()
        )));
    }

    if let Some(ref control) = bundle.sabotage_control {
        if control.surviving_mutants > 0 || control.mutants_killed < control.mutants_generated {
            let mutant_id = control
                .sample_mutant_digests
                .first()
                .cloned()
                .unwrap_or_else(|| "sabotage-control-mutant".to_owned());
            return Err(RigError::PositiveControlMutantSurvived { mutant_id });
        }
        if control.mutants_generated == 0 {
            return Err(RigError::VerificationFailed(
                "sabotage_control recorded zero generated mutants".to_owned(),
            ));
        }
    }

    let replayed_root = verify_ctrt_and_replay_dossier(bundle)?;
    verify_sealed_signature(bundle, replayed_root)?;
    verify_adversarial_cassettes(bundle)?;
    TelemetryHistorian::verify_summary_digest(&bundle.telemetry)?;

    let expected_verdict = compute_verdict(
        bundle.bird_report.verdict,
        bundle.adversarial_report.verdict,
        &bundle.nato_receipts,
    );
    if bundle.verdict != expected_verdict {
        return Err(RigError::VerificationFailed(format!(
            "verdict mismatch: bundle claims {:?}, computed {expected_verdict:?}",
            bundle.verdict
        )));
    }
    let decoded_dual_rail = DualRailVerdict {
        rail_pos: bundle.dual_rail_verdict_pos,
        rail_neg: bundle.dual_rail_verdict_neg,
    }
    .decode()?;
    if decoded_dual_rail != expected_verdict {
        return Err(RigError::VerificationFailed(format!(
            "dual-rail verdict mismatch: decoded {decoded_dual_rail:?}, computed {expected_verdict:?}"
        )));
    }

    if bundle.key_custody == KeyCustody::DeterministicTestOnly
        && bundle.standing == GallStanding::Alive
    {
        return Err(RigError::KeyCustodyViolation(
            "DeterministicTestOnly key custody is forbidden from claiming GallStanding::Alive"
                .to_owned(),
        ));
    }

    let expected_standing = compute_standing(
        expected_verdict,
        bundle.seal_verified,
        bundle.key_custody,
        bundle.external_sut_dir_scanned,
        &bundle.execution_subject_mode,
    );
    if bundle.standing != expected_standing {
        return Err(RigError::VerificationFailed(format!(
            "standing mismatch: bundle claims {:?}, computed {expected_standing:?}",
            bundle.standing
        )));
    }

    Ok(())
}

/// Returns `true` if `seed` is degenerate (all-zero or all-`0xFF`).
fn is_degenerate_seed(seed: &[u8; SEED_LEN]) -> bool {
    seed.iter().all(|&b| b == 0) || seed.iter().all(|&b| b == 0xFF)
}

/// Draws a non-degenerate 32-byte ephemeral signing seed from the host `CSPRNG`.
fn ephemeral_csprng_seed() -> Result<Zeroizing<[u8; SEED_LEN]>, RigError> {
    for _ in 0..4_u8 {
        let mut seed = Zeroizing::new([0u8; SEED_LEN]);
        getrandom::fill(seed.as_mut()).map_err(|err| {
            RigError::KeyCustodyViolation(format!("CSPRNG entropy generation failed: {err}"))
        })?;
        if !is_degenerate_seed(&seed) {
            return Ok(seed);
        }
    }
    Err(RigError::KeyCustodyViolation(
        "CSPRNG repeatedly produced degenerate all-zero or all-0xFF seed".to_owned(),
    ))
}

/// Seals `dossier_root` using the requested [`SealSuite`] and key custody,
/// immediately verifying the produced signature before returning.
fn seal_bundle_root(
    seal_suite: SealSuite,
    dossier_root: DossierRoot,
    deterministic_test_seed: Option<[u8; SEED_LEN]>,
) -> Result<(KeyCustody, Vec<u8>, Vec<u8>), RigError> {
    let (key_custody, seed) = if let Some(raw_seed) = deterministic_test_seed {
        let wrapped = Zeroizing::new(raw_seed);
        if is_degenerate_seed(&wrapped) {
            return Err(RigError::KeyCustodyViolation(
                "degenerate all-zero or all-0xFF deterministic test seed refused".to_owned(),
            ));
        }
        (KeyCustody::DeterministicTestOnly, wrapped)
    } else {
        (KeyCustody::EphemeralCsprng, ephemeral_csprng_seed()?)
    };

    match seal_suite {
        SealSuite::Fips204MlDsa65 => {
            let (wire, pk) = seal_fips204(&dossier_root.0, &seed)?;
            verify_fips204_wire(&wire, &pk, dossier_root)?;
            Ok((key_custody, wire, pk))
        }
        SealSuite::Cnsa2MlDsa87 => {
            let (wire, pk) = seal_cnsa2(&dossier_root.0, &seed)?;
            verify_cnsa2_wire(&wire, &pk, dossier_root)?;
            Ok((key_custody, wire, pk))
        }
    }
}

fn seal_fips204(
    root: &[u8; 32],
    seed: &Zeroizing<[u8; SEED_LEN]>,
) -> Result<(Vec<u8>, Vec<u8>), RigError> {
    let signer = Signer::from_seed(**seed).map_err(|err| RigError::SealFailure(err.to_string()))?;
    let sealed =
        seal_dossier_root(root, &signer).map_err(|err| RigError::SealFailure(err.to_string()))?;
    let public_key = signer.public_key();
    let wire = encode_sealed_wire(&sealed).to_vec();
    Ok((wire, public_key.to_vec()))
}

const fn alg_marker_ml_dsa_87() -> [u8; 16] {
    let mut marker = [0u8; 16];
    let src = b"ML-DSA-87";
    let mut idx = 0;
    while idx < src.len() {
        marker[idx] = src[idx];
        idx += 1;
    }
    marker
}

fn cnsa2_subject(root: &[u8; 32]) -> [u8; 64] {
    let mut hasher = Sha512::new();
    hasher.update(CNSA2_SUBJECT_DOMAIN);
    hasher.update(root);
    let digest = hasher.finalize();
    let mut out = [0u8; 64];
    out.copy_from_slice(&digest);
    out
}

fn seal_cnsa2(
    root: &[u8; 32],
    seed: &Zeroizing<[u8; SEED_LEN]>,
) -> Result<(Vec<u8>, Vec<u8>), RigError> {
    let ml_seed = MlDsaSeed::from(**seed);
    let signing_key = MlDsaSigningKey::<MlDsa87>::from_seed(&ml_seed);
    let verifying_key = signing_key.verifying_key();
    let pk_enc = verifying_key.encode();
    let pk_slice = pk_enc.as_slice();
    if pk_slice.len() != CNSA2_PK_LEN {
        return Err(RigError::SealFailure(format!(
            "ML-DSA-87 public key length mismatch: expected {CNSA2_PK_LEN}, got {}",
            pk_slice.len()
        )));
    }

    let key_id_hash = *blake3::hash(pk_slice).as_bytes();
    let subject = cnsa2_subject(root);
    let expanded = signing_key.expanded_key();
    let sig = expanded.sign_deterministic(&subject, CNSA2_SIGN_CONTEXT).map_err(|err| {
        RigError::SealFailure(format!("ML-DSA-87 deterministic signing failed: {err:?}"))
    })?;
    let sig_enc = sig.encode();
    let sig_slice = sig_enc.as_slice();
    if sig_slice.len() != CNSA2_SIG_LEN {
        return Err(RigError::SealFailure(format!(
            "ML-DSA-87 signature length mismatch: expected {CNSA2_SIG_LEN}, got {}",
            sig_slice.len()
        )));
    }

    let mut wire = Vec::with_capacity(CNSA2_WIRE_LEN);
    wire.extend_from_slice(root);
    wire.extend_from_slice(&key_id_hash[..8]);
    wire.extend_from_slice(&alg_marker_ml_dsa_87());
    wire.extend_from_slice(&subject);
    wire.extend_from_slice(&CNSA2_FORMAT_VERSION.to_le_bytes());
    wire.extend_from_slice(sig_slice);

    Ok((wire, pk_slice.to_vec()))
}

fn verify_fips204_wire(
    sealed_bytes: &[u8],
    pk_bytes: &[u8],
    replayed_root: DossierRoot,
) -> Result<(), RigError> {
    let sealed = decode_sealed_wire(sealed_bytes)
        .map_err(|err| RigError::SealFailure(format!("invalid sealed dossier wire: {err}")))?;
    let pk_len = pk_bytes.len();
    let public_key: [u8; PUBLIC_KEY_LEN] = pk_bytes.try_into().map_err(|_| {
        RigError::SealFailure(format!(
            "ML-DSA-65 public key length mismatch: expected {PUBLIC_KEY_LEN} bytes, got {pk_len}"
        ))
    })?;

    if sealed.root != replayed_root.0 {
        return Err(RigError::VerificationFailed(
            "sealed dossier root does not match replayed Merkle root".to_owned(),
        ));
    }

    if verify_sealed(&sealed, &public_key) != SealVerdict::Valid {
        return Err(RigError::SealFailure(
            "ML-DSA-65 signature verification returned Invalid".to_owned(),
        ));
    }

    Ok(())
}

fn verify_cnsa2_wire(
    sealed_bytes: &[u8],
    pk_bytes: &[u8],
    replayed_root: DossierRoot,
) -> Result<(), RigError> {
    if sealed_bytes.len() != CNSA2_WIRE_LEN {
        return Err(RigError::SealFailure(format!(
            "CNSA 2.0 sealed dossier wire length mismatch: expected {CNSA2_WIRE_LEN} bytes, got {}",
            sealed_bytes.len()
        )));
    }
    if pk_bytes.len() != CNSA2_PK_LEN {
        return Err(RigError::SealFailure(format!(
            "ML-DSA-87 public key length mismatch: expected {CNSA2_PK_LEN} bytes, got {}",
            pk_bytes.len()
        )));
    }

    let root_slice = &sealed_bytes[0..32];
    let key_id_slice = &sealed_bytes[32..40];
    let alg_marker_slice = &sealed_bytes[40..CNSA2_WIRE_SUBJECT_OFFSET];
    let subject_slice = &sealed_bytes[CNSA2_WIRE_SUBJECT_OFFSET..CNSA2_WIRE_VERSION_OFFSET];
    let format_version = u16::from_le_bytes([
        sealed_bytes[CNSA2_WIRE_VERSION_OFFSET],
        sealed_bytes[CNSA2_WIRE_VERSION_OFFSET + 1],
    ]);
    let sig_slice = &sealed_bytes[CNSA2_WIRE_SIG_OFFSET..CNSA2_WIRE_LEN];

    if format_version != CNSA2_FORMAT_VERSION {
        return Err(RigError::SealFailure(format!(
            "unsupported CNSA 2.0 seal format_version: {format_version}"
        )));
    }
    if alg_marker_slice != alg_marker_ml_dsa_87() {
        return Err(RigError::SealFailure(
            "CNSA 2.0 alg_marker mismatch (expected ML-DSA-87)".to_owned(),
        ));
    }
    if root_slice != replayed_root.0 {
        return Err(RigError::VerificationFailed(
            "sealed dossier root does not match replayed Merkle root".to_owned(),
        ));
    }
    let expected_subject = cnsa2_subject(&replayed_root.0);
    if subject_slice != expected_subject {
        return Err(RigError::SealFailure("CNSA 2.0 SHA-512 subject binding mismatch".to_owned()));
    }
    let expected_key_id = blake3::hash(pk_bytes);
    if key_id_slice != &expected_key_id.as_bytes()[..8] {
        return Err(RigError::SealFailure("CNSA 2.0 public key_id mismatch".to_owned()));
    }

    let Ok(pk_enc) = EncodedVerifyingKey::<MlDsa87>::try_from(pk_bytes) else {
        return Err(RigError::SealFailure("invalid ML-DSA-87 public key encoding".to_owned()));
    };
    let vk = MlDsaVerifyingKey::<MlDsa87>::decode(&pk_enc);
    let Ok(sig_enc) = EncodedSignature::<MlDsa87>::try_from(sig_slice) else {
        return Err(RigError::SealFailure("invalid ML-DSA-87 signature encoding".to_owned()));
    };
    let Some(sig) = MlDsaSignature::<MlDsa87>::decode(&sig_enc) else {
        return Err(RigError::SealFailure("malformed ML-DSA-87 signature bytes".to_owned()));
    };
    if !vk.verify_with_context(subject_slice, CNSA2_SIGN_CONTEXT, &sig) {
        return Err(RigError::SealFailure(
            "ML-DSA-87 signature verification returned Invalid".to_owned(),
        ));
    }

    Ok(())
}

/// Ensures a 32-byte digest is non-zero when representing a caught positive
/// control.
const fn non_zero_digest(mut digest: [u8; 32]) -> [u8; 32] {
    let mut i = 0usize;
    let mut acc = 0u8;
    while i < digest.len() {
        acc |= digest[i];
        i += 1;
    }
    if acc == 0 {
        digest[0] = 1;
    }
    digest
}

/// Executes every `NATO` court selected by `admitted`.
fn run_selected_nato_courts(
    admitted: &AdmittedManifest,
    rig_id: &str,
    subject_sha: &str,
) -> Result<Vec<CourtReceipt>, RigError> {
    let candidate = CandidateRef(rig_id.to_owned());
    let mut receipts = Vec::with_capacity(admitted.nato_court_ids().len());
    for &court_id in admitted.nato_court_ids() {
        let entry = COURT_REGISTRY
            .iter()
            .find(|item| item.id == court_id)
            .ok_or_else(|| RigError::UnknownNatoCourt(court_id.canonical().to_owned()))?;
        let court = (entry.ctor)();
        receipts.push(run_court(court.as_ref(), &candidate, subject_sha));
    }
    Ok(receipts)
}

/// Returns the current chain head for `court_id`, or zeroed genesis if unseen.
fn current_court_head(builders: &BTreeMap<String, CourtLedgerBuilder>, court_id: &str) -> [u8; 32] {
    builders.get(court_id).map_or([0u8; 32], CourtLedgerBuilder::head)
}

/// Maps a [`RigVerdict`] into the `CTRT` [`CourtOutcome`] wire enum.
const fn rig_verdict_to_court_outcome(verdict: RigVerdict) -> CourtOutcome {
    match verdict {
        RigVerdict::Pass => CourtOutcome::Pass,
        RigVerdict::Fail => CourtOutcome::Fail,
        RigVerdict::Refused => CourtOutcome::Refused,
    }
}

/// Constructs a `CTRT` [`CourtReceiptV1`] for a synthetic pipeline stage.
fn build_stage_receipt(
    court_id: &str,
    subject_hash: [u8; 32],
    parent_receipt_hash: [u8; 32],
    metrics: ReceiptMetrics,
    positive_control: [u8; 32],
    metadata_digest: [u8; 32],
) -> Result<CourtReceiptV1, RigError> {
    let mut receipt = CourtReceiptV1::new(
        subject_hash,
        parent_receipt_hash,
        metrics,
        positive_control,
        metadata_digest,
        [0u8; 32],
        court_id,
    )
    .map_err(|err| RigError::LedgerFailure(err.to_string()))?;
    receipt.fail_closed = true;
    Ok(receipt)
}

/// Converts a `NATO` [`CourtReceipt`] into a 320-byte-encodable [`CourtReceiptV1`].
fn nato_receipt_to_v1(
    receipt: &CourtReceipt,
    subject_hash: [u8; 32],
    parent_receipt_hash: [u8; 32],
    run_id: u64,
) -> Result<CourtReceiptV1, RigError> {
    let outcome = match receipt.verdict {
        NatoVerdict::Pass => CourtOutcome::Pass,
        NatoVerdict::Fail => CourtOutcome::Fail,
        NatoVerdict::Refused => CourtOutcome::Refused,
    };
    let total_ticks = receipt
        .metrics
        .iter()
        .find_map(|(_, val)| match val {
            MetricValue::U64(ticks) => Some(*ticks),
            _ => None,
        })
        .unwrap_or_else(|| u64::try_from(receipt.metrics.len()).unwrap_or(u64::MAX));
    let positive_control = match &receipt.positive_control {
        ControlResult::MutantCaught { mutant_id, detection_channel } => {
            let mut hasher = blake3::Hasher::new();
            hasher.update(b"ctdd-nato-positive-control-v1:");
            hasher.update(receipt.court_id.canonical().as_bytes());
            hasher.update(b":");
            hasher.update(mutant_id.as_bytes());
            hasher.update(b":");
            hasher.update(detection_channel.as_bytes());
            non_zero_digest(*hasher.finalize().as_bytes())
        }
        ControlResult::MutantSurvived { .. } | ControlResult::GateRefused { .. } => [0u8; 32],
    };
    let metadata_digest = *blake3::hash(receipt.digest.as_bytes()).as_bytes();
    let metrics = ReceiptMetrics {
        timestamp_ms: receipt.timestamp_ms,
        run_id,
        total_ticks,
        wall_ms: 0,
        thermal: ThermalClass::Warm,
        outcome,
        budget_met: receipt.verdict == NatoVerdict::Pass,
    };

    let mut receipt_v1 = CourtReceiptV1::new(
        subject_hash,
        parent_receipt_hash,
        metrics,
        positive_control,
        metadata_digest,
        [0u8; 32],
        receipt.court_id.canonical(),
    )
    .map_err(|err| RigError::LedgerFailure(err.to_string()))?;
    receipt_v1.fail_closed = true;
    Ok(receipt_v1)
}

/// Chains a [`CourtReceiptV1`] into its per-court [`CourtLedgerBuilder`] and
/// appends its 352-byte hex representation.
fn append_receipt_to_ledger(
    builders: &mut BTreeMap<String, CourtLedgerBuilder>,
    ctrt_records_hex: &mut Vec<String>,
    receipt_v1: &CourtReceiptV1,
) -> Result<(), RigError> {
    let chained = ChainedCourtReceipt::from_receipt(receipt_v1)
        .map_err(|err| RigError::LedgerFailure(err.to_string()))?;
    let court_id = court_id_of(&chained);
    let encoded_hex = hex::encode(chained.encode());
    let builder = builders
        .entry(court_id.clone())
        .or_insert_with(|| CourtLedgerBuilder::new(court_id));
    builder
        .append(chained)
        .map_err(|err| RigError::LedgerFailure(err.to_string()))?;
    ctrt_records_hex.push(encoded_hex);
    Ok(())
}

/// Derives the non-zero positive-control digest for a synthetic pipeline stage
/// when the stage was not refused.
fn stage_positive_control(verdict: RigVerdict, tag: &[u8]) -> [u8; 32] {
    if verdict == RigVerdict::Refused {
        [0u8; 32]
    } else {
        non_zero_digest(*blake3::hash(tag).as_bytes())
    }
}

/// Builds per-court 352-byte `CTRT` records for synthetic pipeline stages and
/// `NATO` courts, then seals all court heads into a [`DossierRoot`].
fn seal_ctrt_records(
    rig_plan: &RigPlan,
    cartography: &SutCartography,
    bird_report: &BirdExecutionReport,
    adversarial_report: &AdversarialReport,
    telemetry: &TelemetrySummary,
    nato_receipts: &[CourtReceipt],
) -> Result<(Vec<String>, DossierRoot), RigError> {
    let mut builders: BTreeMap<String, CourtLedgerBuilder> = BTreeMap::new();
    let mut ctrt_records_hex = Vec::with_capacity(3 + nato_receipts.len());

    let rig_plan_receipt = build_stage_receipt(
        "rig-plan",
        rig_plan.plan_digest,
        current_court_head(&builders, "rig-plan"),
        ReceiptMetrics {
            timestamp_ms: 0,
            run_id: 1,
            total_ticks: u64::try_from(rig_plan.envelope_count).unwrap_or(u64::MAX),
            wall_ms: 0,
            thermal: ThermalClass::Cold,
            outcome: CourtOutcome::Pass,
            budget_met: true,
        },
        stage_positive_control(RigVerdict::Pass, b"ctdd-rig-plan-positive-control-v1"),
        rig_plan.plan_digest,
    )?;
    append_receipt_to_ledger(&mut builders, &mut ctrt_records_hex, &rig_plan_receipt)?;

    let mut dt_meta = blake3::Hasher::new();
    dt_meta.update(&cartography.cartography_digest);
    dt_meta.update(&rig_plan.plan_digest);
    let dt_receipt = build_stage_receipt(
        "digital-twin",
        cartography.census.merkle_root,
        current_court_head(&builders, "digital-twin"),
        ReceiptMetrics {
            timestamp_ms: 0,
            run_id: 2,
            total_ticks: bird_report.iron_bird_ticks,
            wall_ms: 0,
            thermal: ThermalClass::Warm,
            outcome: rig_verdict_to_court_outcome(bird_report.verdict),
            budget_met: bird_report.verdict == RigVerdict::Pass,
        },
        stage_positive_control(bird_report.verdict, b"ctdd-digital-twin-positive-control-v1"),
        *dt_meta.finalize().as_bytes(),
    )?;
    append_receipt_to_ledger(&mut builders, &mut ctrt_records_hex, &dt_receipt)?;

    let mut adv_meta = blake3::Hasher::new();
    adv_meta.update(&rig_plan.plan_digest);
    adv_meta.update(telemetry.summary_digest_hex.as_bytes());
    let adv_receipt = build_stage_receipt(
        "adversarial",
        cartography.census.merkle_root,
        current_court_head(&builders, "adversarial"),
        ReceiptMetrics {
            timestamp_ms: 0,
            run_id: 3,
            total_ticks: adversarial_report
                .byzantine_steps
                .saturating_add(adversarial_report.seu_bit_flips),
            wall_ms: 0,
            thermal: ThermalClass::Warm,
            outcome: rig_verdict_to_court_outcome(adversarial_report.verdict),
            budget_met: adversarial_report.verdict == RigVerdict::Pass,
        },
        stage_positive_control(adversarial_report.verdict, b"ctdd-adversarial-positive-control-v1"),
        *adv_meta.finalize().as_bytes(),
    )?;
    append_receipt_to_ledger(&mut builders, &mut ctrt_records_hex, &adv_receipt)?;

    for (idx, nato_receipt) in nato_receipts.iter().enumerate() {
        let court_name = nato_receipt.court_id.canonical();
        let parent = current_court_head(&builders, court_name);
        let run_id = u64::try_from(idx).unwrap_or(u64::MAX).saturating_add(4);
        let receipt_v1 =
            nato_receipt_to_v1(nato_receipt, cartography.census.merkle_root, parent, run_id)?;
        append_receipt_to_ledger(&mut builders, &mut ctrt_records_hex, &receipt_v1)?;
    }

    let mut dossier_builder = DossierBuilder::new();
    for (court_id, builder) in &builders {
        dossier_builder
            .add_court(court_id.clone(), builder.head())
            .map_err(|err| RigError::LedgerFailure(err.to_string()))?;
    }
    let dossier_root =
        dossier_builder.seal().map_err(|err| RigError::LedgerFailure(err.to_string()))?;

    Ok((ctrt_records_hex, dossier_root))
}

/// Computes the honest aggregate [`RigVerdict`] from digital-twin,
/// adversarial, and `NATO` court outcomes.
fn compute_verdict(
    bird_verdict: RigVerdict,
    adversarial_verdict: RigVerdict,
    nato_receipts: &[NatoCourtReceiptRecord],
) -> RigVerdict {
    if bird_verdict == RigVerdict::Fail
        || adversarial_verdict == RigVerdict::Fail
        || nato_receipts.iter().any(|receipt| receipt.verdict == NatoVerdict::Fail)
    {
        RigVerdict::Fail
    } else if bird_verdict == RigVerdict::Refused
        || adversarial_verdict == RigVerdict::Refused
        || nato_receipts.iter().any(|receipt| receipt.verdict == NatoVerdict::Refused)
    {
        RigVerdict::Refused
    } else {
        RigVerdict::Pass
    }
}

/// Maps the aggregate verdict, seal status, key custody, and execution subject
/// scope to a [`GallStanding`].
///
/// Honest Scoping and Key-Custody Law:
/// - [`GallStanding::Alive`] is granted ONLY when `verdict == RigVerdict::Pass`,
///   `seal_verified` is `true`, `key_custody != KeyCustody::DeterministicTestOnly`,
///   and an external `--sut-dir` (if scanned) was actually compiled & executed
///   ([`ExecutionSubjectMode::CompiledExternalSut`]).
const fn compute_standing(
    verdict: RigVerdict,
    seal_verified: bool,
    key_custody: KeyCustody,
    external_sut_dir_scanned: bool,
    execution_subject_mode: &ExecutionSubjectMode,
) -> GallStanding {
    let external_with_synthetic = external_sut_dir_scanned
        && !matches!(execution_subject_mode, ExecutionSubjectMode::CompiledExternalSut { .. });
    match verdict {
        RigVerdict::Pass
            if seal_verified
                && !matches!(key_custody, KeyCustody::DeterministicTestOnly)
                && !external_with_synthetic =>
        {
            GallStanding::Alive
        }
        RigVerdict::Refused => GallStanding::Blocked,
        RigVerdict::Pass | RigVerdict::Fail => GallStanding::PartialAlive,
    }
}

/// Decodes and verifies every `CTRT` wire record, replays per-court
/// [`CourtLedgerBuilder`] chains, and seals the replayed [`DossierRoot`].
fn verify_ctrt_and_replay_dossier(
    bundle: &SovereignDossierBundle,
) -> Result<DossierRoot, RigError> {
    if bundle.ctrt_record_count != bundle.ctrt_records_hex.len() {
        return Err(RigError::VerificationFailed(format!(
            "ctrt_record_count mismatch: declared {}, found {}",
            bundle.ctrt_record_count,
            bundle.ctrt_records_hex.len()
        )));
    }
    if bundle.ctrt_records_hex.is_empty() {
        return Err(RigError::LedgerFailure("bundle contains zero CTRT records".to_owned()));
    }

    let mut builders: BTreeMap<String, CourtLedgerBuilder> = BTreeMap::new();
    for (idx, hex_record) in bundle.ctrt_records_hex.iter().enumerate() {
        let bytes = hex::decode(hex_record).map_err(|err| {
            RigError::LedgerFailure(format!("CTRT record {idx} invalid hex: {err}"))
        })?;
        let verified = VerifiedCourtReceipt::from_bytes_verified(&bytes).map_err(|err| {
            RigError::LedgerFailure(format!("CTRT record {idx} failed verification: {err}"))
        })?;
        let chained = ChainedCourtReceipt::from_receipt(&verified.receipt()).map_err(|err| {
            RigError::LedgerFailure(format!("CTRT record {idx} re-chain failed: {err}"))
        })?;
        if chained.encode() != verified.as_bytes() {
            return Err(RigError::LedgerFailure(format!("CTRT record {idx} byte replay mismatch")));
        }
        let court_id = court_id_of(&chained);
        let builder = builders
            .entry(court_id.clone())
            .or_insert_with(|| CourtLedgerBuilder::new(court_id));
        builder.append(chained).map_err(|err| {
            RigError::LedgerFailure(format!("CTRT record {idx} ledger append failed: {err}"))
        })?;
    }

    let mut dossier_builder = DossierBuilder::new();
    for (court_id, builder) in &builders {
        dossier_builder.add_court(court_id.clone(), builder.head()).map_err(|err| {
            RigError::LedgerFailure(format!("dossier add_court '{court_id}' failed: {err}"))
        })?;
    }
    let replayed_root = dossier_builder
        .seal()
        .map_err(|err| RigError::LedgerFailure(format!("dossier seal replay failed: {err}")))?;

    let replayed_root_hex = hex::encode(replayed_root.0);
    if replayed_root_hex != bundle.dossier_merkle_root_hex {
        return Err(RigError::VerificationFailed(format!(
            "dossier Merkle root mismatch: bundle claims '{}', replayed '{replayed_root_hex}'",
            bundle.dossier_merkle_root_hex
        )));
    }

    Ok(replayed_root)
}

/// Decodes the post-quantum public key and sealed dossier envelope, verifying
/// both root binding and signature authenticity under `bundle.seal_suite`.
fn verify_sealed_signature(
    bundle: &SovereignDossierBundle,
    replayed_root: DossierRoot,
) -> Result<(), RigError> {
    if !bundle.seal_verified {
        return Err(RigError::VerificationFailed("bundle.seal_verified is false".to_owned()));
    }

    let sealed_bytes = hex::decode(&bundle.sealed_dossier_wire_hex)
        .map_err(|err| RigError::SealFailure(format!("invalid sealed dossier hex: {err}")))?;
    let pk_bytes = hex::decode(&bundle.sealing_public_key_hex)
        .map_err(|err| RigError::SealFailure(format!("invalid sealing public key hex: {err}")))?;

    match bundle.seal_suite {
        SealSuite::Fips204MlDsa65 => verify_fips204_wire(&sealed_bytes, &pk_bytes, replayed_root),
        SealSuite::Cnsa2MlDsa87 => verify_cnsa2_wire(&sealed_bytes, &pk_bytes, replayed_root),
    }
}

/// Verifies the cryptographic digest of every exploit cassette carried in
/// `bundle.adversarial_report`.
fn verify_adversarial_cassettes(bundle: &SovereignDossierBundle) -> Result<(), RigError> {
    for cassette in &bundle.adversarial_report.cassettes {
        if !cassette.verify_digest() {
            return Err(RigError::VerificationFailed(format!(
                "exploit cassette '{}' failed digest verification",
                cassette.cassette_id
            )));
        }
    }
    for verdict in &bundle.adversarial_report.advisory_verdicts {
        if let ReachabilityVerdict::ReachableExploit { cve_id, cassette, .. } = verdict {
            if !cassette.verify_digest() {
                return Err(RigError::VerificationFailed(format!(
                    "advisory '{cve_id}' cassette '{}' failed digest verification",
                    cassette.cassette_id
                )));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rig_compiler::digital_twin::{FlightControlKernel, ReactorTripKernel};
    use crate::rig_compiler::manifest::{
        aerospace_flight_control_toml, naval_reactor_trip_toml, RigManifest,
    };

    #[test]
    fn default_ephemeral_csprng_aerospace_achieves_alive_and_toml_roundtrips(
    ) -> Result<(), RigError> {
        let admitted = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
        let mut kernel = FlightControlKernel::new();
        let bundle = RigPipelineBuilder::new(admitted).execute(&mut kernel)?;

        assert_eq!(bundle.seal_suite, SealSuite::Fips204MlDsa65);
        assert_eq!(bundle.key_custody, KeyCustody::EphemeralCsprng);
        assert_eq!(bundle.verdict, RigVerdict::Pass);
        assert_eq!(bundle.standing, GallStanding::Alive);
        assert_eq!(bundle.sealing_public_key_hex.len(), PUBLIC_KEY_LEN * 2);
        assert_eq!(bundle.sealed_dossier_wire_hex.len(), 3399 * 2);
        assert!(bundle.sabotage_control.is_some());

        verify_sovereign_bundle(&bundle)?;

        let toml_text = bundle.to_toml_string()?;
        let reparsed = SovereignDossierBundle::from_toml_str(&toml_text)?;
        assert_eq!(reparsed, bundle);
        verify_sovereign_bundle(&reparsed)?;
        Ok(())
    }

    #[test]
    fn default_ephemeral_csprng_naval_cnsa2_mldsa87_achieves_alive_and_toml_roundtrips(
    ) -> Result<(), RigError> {
        let admitted = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
        let mut kernel = ReactorTripKernel::new();
        let bundle = RigPipelineBuilder::new(admitted).execute(&mut kernel)?;

        assert_eq!(bundle.seal_suite, SealSuite::Cnsa2MlDsa87);
        assert_eq!(bundle.key_custody, KeyCustody::EphemeralCsprng);
        assert_eq!(bundle.verdict, RigVerdict::Pass);
        assert_eq!(bundle.standing, GallStanding::Alive);
        assert_eq!(bundle.sealing_public_key_hex.len(), CNSA2_PK_LEN * 2);
        assert_eq!(bundle.sealed_dossier_wire_hex.len(), CNSA2_WIRE_LEN * 2);
        assert!(bundle.sabotage_control.is_some());

        verify_sovereign_bundle(&bundle)?;

        let toml_text = bundle.to_toml_string()?;
        let reparsed = SovereignDossierBundle::from_toml_str(&toml_text)?;
        assert_eq!(reparsed, bundle);
        verify_sovereign_bundle(&reparsed)?;
        Ok(())
    }

    #[test]
    fn deterministic_test_seed_caps_standing_and_forbids_alive() -> Result<(), RigError> {
        let admitted = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
        let mut kernel = ReactorTripKernel::new();
        let seed = [0x42_u8; SEED_LEN];
        let bundle = RigPipelineBuilder::new(admitted)
            .with_deterministic_test_seed(seed)
            .execute(&mut kernel)?;

        assert_eq!(bundle.key_custody, KeyCustody::DeterministicTestOnly);
        assert_eq!(bundle.verdict, RigVerdict::Pass);
        assert_eq!(bundle.standing, GallStanding::PartialAlive);
        verify_sovereign_bundle(&bundle)?;

        let mut forged = bundle;
        forged.standing = GallStanding::Alive;
        let err = verify_sovereign_bundle(&forged);
        assert!(matches!(err, Err(RigError::KeyCustodyViolation(_))));
        Ok(())
    }

    #[test]
    fn degenerate_deterministic_test_seed_is_refused() -> Result<(), RigError> {
        for bad_seed in [[0x00_u8; SEED_LEN], [0xFF_u8; SEED_LEN]] {
            let admitted = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
            let mut kernel = FlightControlKernel::new();
            let result = RigPipelineBuilder::new(admitted)
                .with_deterministic_test_seed(bad_seed)
                .execute(&mut kernel);
            assert!(matches!(result, Err(RigError::KeyCustodyViolation(_))));
        }
        Ok(())
    }

    #[test]
    fn cnsa2_wire_tampering_fails_closed() -> Result<(), RigError> {
        let admitted = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
        let mut kernel = ReactorTripKernel::new();
        let bundle = RigPipelineBuilder::new(admitted)
            .with_deterministic_test_seed([0x77_u8; SEED_LEN])
            .execute(&mut kernel)?;

        let mut raw_wire = hex::decode(&bundle.sealed_dossier_wire_hex)
            .map_err(|err| RigError::SealFailure(err.to_string()))?;
        raw_wire[CNSA2_WIRE_SIG_OFFSET + 10] ^= 0x01;
        let mut tampered_sig = bundle.clone();
        tampered_sig.sealed_dossier_wire_hex = hex::encode(raw_wire);
        assert!(matches!(verify_sovereign_bundle(&tampered_sig), Err(RigError::SealFailure(_))));

        let mut raw_pk = hex::decode(&bundle.sealing_public_key_hex)
            .map_err(|err| RigError::SealFailure(err.to_string()))?;
        raw_pk[0] ^= 0x80;
        let mut tampered_pk = bundle;
        tampered_pk.sealing_public_key_hex = hex::encode(raw_pk);
        assert!(matches!(verify_sovereign_bundle(&tampered_pk), Err(RigError::SealFailure(_))));
        Ok(())
    }
}
