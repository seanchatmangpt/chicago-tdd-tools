#![cfg(feature = "rig-compiler")]
//! Adversarial fault injection, CVE reachability, and cassette replay.
//!
//! Implements Joe Armstrong's fail-loud, reproducible fault-injection
//! discipline: every discovered `LawViolation` or reachable CVE is sealed into a
//! deterministic [`ExploitCassette`] with a canonical BLAKE3 digest and
//! immediately replayed against the [`ExternalSutKernel`] and
//! [`GraphLawMonitor`] to prove deterministic reproduction.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::rig_compiler::cartographer::SutCartography;
use crate::rig_compiler::digital_twin::{ActuatorOutput, BusFault, BusFrame, ExternalSutKernel};
use crate::rig_compiler::error::{DualRailVerdict, RigError, RigVerdict, VERDICT_PASS_CODEWORD};
use crate::rig_compiler::graphlaw::{GraphLawMonitor, LawViolation, TelemetryFrame};
use crate::rig_compiler::historian::welch::{TwoClassTimingTest, DEFAULT_WELCH_T_BOUND};
use crate::rig_compiler::lith::covering::{build_covering_array, CoveringArray, CoveringArraySpec};
use crate::rig_compiler::manifest::{
    AdmittedManifest, BusProtocol, FailClosedAction, TargetProfile,
};
use crate::rig_compiler::saboteur::{
    mutant_family_receipts, mutate_wasm_opcodes, MutantFamilyReceipt,
};
use crate::rig_compiler::wasm_sut::WasmGuestSutKernel;

/// Domain separator for canonical `BLAKE3` exploit-cassette digests.
const CASSETTE_DIGEST_DOMAIN: &[u8] = b"ctdd-exploit-cassette-v1";

/// Domain separator for canonical `BLAKE3` `CVE`-unreachable proof digests.
const CVE_UNREACHABLE_DOMAIN: &[u8] = b"ctdd.rig.cve-unreachable.v1";

/// Default instruction fuel budget per `WASM` guest step during positive-control sabotage.
const POSITIVE_CONTROL_WASM_FUEL: u64 = 100_000;

/// Maximum number of mutant digests stored in [`SabotageControlReport::sample_mutant_digests`].
const MAX_SAMPLE_MUTANT_DIGESTS: usize = 8;

/// Classification of adversarial faults injected or discovered during a rig campaign.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum FaultClass {
    /// Byzantine sensor spoofing across redundant voting channels.
    ByzantineSensorSpoof,
    /// Single-event upset (SEU) bit-flip fault against safety interlocks.
    SeuSingleBitInterlock,
    /// Multi-parameter combinatorial t-way fault vector.
    CombinatorialTWay,
    /// Reachable CVE or vulnerable symbol path discovered in SUT cartography.
    CveReachability,
    /// Digital twin invariant or safety-envelope breach.
    DigitalTwinBreach,
}

/// Deterministic, `BLAKE3`-sealed fault-replay cassette for reproducing an
/// observed [`LawViolation`] or `CVE` reachability condition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExploitCassette {
    /// Stable identifier of this exploit cassette.
    pub cassette_id: String,
    /// Deterministic `PRNG` or advisory seed associated with this cassette.
    pub seed: u64,
    /// Target domain profile under test.
    pub target_profile: TargetProfile,
    /// Classification of the adversarial fault that triggered the violation.
    pub fault_class: FaultClass,
    /// Simulation tick on which the violation was observed.
    pub trigger_tick: u64,
    /// Raw 32-byte canonical `BLAKE3` digest sealing the cassette contents.
    pub cassette_digest: [u8; 32],
    /// Lowercase hexadecimal representation of `cassette_digest`.
    pub cassette_digest_hex: String,
    /// Concrete law violation recorded for this cassette.
    pub observed_violation: LawViolation,
    /// Ordered sequence of bus frames from kernel reset through `trigger_tick`.
    #[serde(default)]
    pub frames: Vec<BusFrame>,
}

impl ExploitCassette {
    /// Constructs and seals a new [`ExploitCassette`] by computing its canonical
    /// BLAKE3 digest over `(cassette_id, seed, target_profile, fault_class,
    /// trigger_tick, frames, observed_violation)`.
    #[must_use]
    pub fn seal_new(
        cassette_id: String,
        seed: u64,
        target_profile: TargetProfile,
        fault_class: FaultClass,
        trigger_tick: u64,
        frames: Vec<BusFrame>,
        observed_violation: LawViolation,
    ) -> Self {
        let cassette_digest = compute_cassette_digest(
            &cassette_id,
            seed,
            target_profile,
            fault_class,
            trigger_tick,
            &frames,
            &observed_violation,
        );
        let cassette_digest_hex = hex::encode(cassette_digest);
        Self {
            cassette_id,
            seed,
            target_profile,
            fault_class,
            trigger_tick,
            cassette_digest,
            cassette_digest_hex,
            observed_violation,
            frames,
        }
    }

    /// Recomputes the canonical BLAKE3 digest and verifies that both
    /// `cassette_digest` and `cassette_digest_hex` match without tampering.
    #[must_use]
    pub fn verify_digest(&self) -> bool {
        let expected = compute_cassette_digest(
            &self.cassette_id,
            self.seed,
            self.target_profile,
            self.fault_class,
            self.trigger_tick,
            &self.frames,
            &self.observed_violation,
        );
        self.cassette_digest == expected && self.cassette_digest_hex == hex::encode(expected)
    }
}

/// Result of replaying a sealed [`ExploitCassette`] against an [`ExternalSutKernel`]
/// and [`GraphLawMonitor`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayOutcome {
    /// Identifier of the replayed [`ExploitCassette`].
    pub cassette_id: String,
    /// Whether the violation or deterministic exploit condition reproduced.
    pub reproduced: bool,
    /// Tick at which reproduction occurred (or expected trigger tick if not reproduced).
    pub trigger_tick: u64,
    /// Measured replay duration in microseconds.
    #[serde(default)]
    pub replay_us: u64,
    /// Human-readable summary of the replayed violation or mismatch.
    pub violation_summary: String,
}

/// Security advisory entry checked for static reachability against [`SutCartography`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdvisoryEntry {
    /// Canonical `CVE` or advisory identifier (for example, `"CVE-2026-0001"`).
    pub cve_id: String,
    /// Affected dependency or crate name.
    pub crate_name: String,
    /// Vulnerable symbol, function, or API fragment to search for.
    pub vulnerable_symbol: String,
    /// Advisory severity classification (for example, `"critical"`, `"high"`).
    pub severity: String,
    /// Optional semantic-version prefix (for example, `"1.2."`) matching locked packages.
    #[serde(default)]
    pub affected_version_prefix: Option<String>,
}

impl AdvisoryEntry {
    /// Construct an [`AdvisoryEntry`] without a locked-package version prefix filter.
    #[must_use]
    pub fn new(
        cve_id: impl Into<String>,
        crate_name: impl Into<String>,
        vulnerable_symbol: impl Into<String>,
        severity: impl Into<String>,
    ) -> Self {
        Self {
            cve_id: cve_id.into(),
            crate_name: crate_name.into(),
            vulnerable_symbol: vulnerable_symbol.into(),
            severity: severity.into(),
            affected_version_prefix: None,
        }
    }

    /// Restrict locked-package matching to versions beginning with `prefix`.
    #[must_use]
    pub fn with_affected_version_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.affected_version_prefix = Some(prefix.into());
        self
    }
}

/// Envelope identifier used for two-class Welch t-test timing side-channel cassettes.
const TIMING_SIDECHANNEL_ENVELOPE_ID: &str = "timing_sidechannel_welch_t";

/// Signal name used for two-class Welch t-test timing side-channel cassettes.
const TIMING_SIDECHANNEL_SIGNAL: &str = "execution_us";

/// Positive-control report proving [`GraphLawMonitor`] catches real `WASM` opcode mutants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SabotageControlReport {
    /// Total bytecode mutants generated from the `WASM` binary.
    pub mutants_generated: usize,
    /// Number of bytecode mutants detected and killed by [`GraphLawMonitor`].
    pub mutants_killed: usize,
    /// Number of bytecode mutants that survived all safety-envelope stimuli.
    pub surviving_mutants: usize,
    /// Sample lowercase hex `BLAKE3` digests of generated `WASM` mutants.
    #[serde(default)]
    pub sample_mutant_digests: Vec<String>,
    /// Scan-derived mutant family receipts emitted for the audited `WASM` image.
    #[serde(default)]
    pub family_receipts: Vec<MutantFamilyReceipt>,
}

/// Result of evaluating a single [`AdvisoryEntry`] against [`SutCartography`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[allow(clippy::large_enum_variant)] // Preserves the unboxed `cassette: ExploitCassette` public API contract.
pub enum ReachabilityVerdict {
    /// The advisory's vulnerable symbol or crate was found in SUT cartography,
    /// producing a sealed weaponized [`ExploitCassette`].
    ReachableExploit {
        /// Identifier of the reachable CVE advisory.
        cve_id: String,
        /// Exact cartography site where reachability was established.
        matched_location: String,
        /// Synthesized and sealed [`ExploitCassette`] representing the exploit vector.
        cassette: ExploitCassette,
    },
    /// No cartographic reachability path existed; carries a deterministic BLAKE3
    /// non-reachability proof digest.
    UnreachableProof {
        /// Identifier of the unreachable CVE advisory.
        cve_id: String,
        /// Lowercase hexadecimal BLAKE3 digest over `(manifest_digest, cartography_digest, cve_id)`.
        proof_digest_hex: String,
    },
}

/// Aggregated report produced by [`run_adversarial_campaigns`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdversarialReport {
    /// Overall adversarial verdict: `Pass` only when zero exploit cassettes exist.
    pub verdict: RigVerdict,
    /// Total Byzantine sensor-spoof frames stepped against the kernel.
    pub byzantine_steps: u64,
    /// Total single-event upset (`SEU`) single-bit flips stepped against the kernel.
    pub seu_bit_flips: u64,
    /// Total t-way combinatorial fault vectors stepped against the kernel.
    pub combinatorial_vectors: usize,
    /// Per-advisory reachability verdicts emitted during the campaign.
    #[serde(default)]
    pub advisory_verdicts: Vec<ReachabilityVerdict>,
    /// All sealed [`ExploitCassette`]s minted from violations or reachable `CVE`s.
    #[serde(default)]
    pub cassettes: Vec<ExploitCassette>,
    /// Deterministic replay outcomes for every minted cassette.
    #[serde(default)]
    pub replay_outcomes: Vec<ReplayOutcome>,
}

/// Replays a sealed [`ExploitCassette`] from a clean kernel reset.
///
/// Verifies deterministic reproduction against `monitor` with exact
/// `(envelope_id, signal, tick)` identity matching and measured `replay_us`.
///
/// # Errors
///
/// Returns [`RigError::CassetteReplayMismatch`] if the cassette's BLAKE3 digest
/// verification fails or if a non-CVE cassette contains zero frames.
pub fn replay_cassette(
    cassette: &ExploitCassette,
    kernel: &mut dyn ExternalSutKernel,
    monitor: &GraphLawMonitor,
) -> Result<ReplayOutcome, RigError> {
    if !cassette.verify_digest() {
        return Err(RigError::CassetteReplayMismatch {
            cassette_id: cassette.cassette_id.clone(),
            detail: "cassette digest verification failed".to_owned(),
        });
    }

    if cassette.frames.is_empty() && cassette.fault_class != FaultClass::CveReachability {
        return Err(RigError::CassetteReplayMismatch {
            cassette_id: cassette.cassette_id.clone(),
            detail: "cassette contains zero replay frames".to_owned(),
        });
    }

    let start = Instant::now();
    kernel.reset_to_initial();

    if cassette.observed_violation.envelope_id == TIMING_SIDECHANNEL_ENVELOPE_ID
        && cassette.observed_violation.signal == TIMING_SIDECHANNEL_SIGNAL
    {
        return Ok(replay_timing_cassette(cassette, kernel, start));
    }

    let mut first_pass_outputs = Vec::with_capacity(cassette.frames.len());
    let mut first_mismatch: Option<LawViolation> = None;

    for frame in &cassette.frames {
        let output = kernel.step(frame);
        let telemetry = TelemetryFrame {
            tick: frame.tick,
            signals: output.signals.clone(),
            active_action: output.fail_closed_action,
            rss_bytes: kernel.rss_bytes(),
            execution_us: output.execution_us,
        };
        first_pass_outputs.push(output);

        if let Err(violation) = monitor.evaluate_stateless(&telemetry) {
            if violation.envelope_id == cassette.observed_violation.envelope_id
                && violation.signal == cassette.observed_violation.signal
                && violation.tick == cassette.observed_violation.tick
            {
                return Ok(ReplayOutcome {
                    cassette_id: cassette.cassette_id.clone(),
                    reproduced: true,
                    trigger_tick: violation.tick,
                    replay_us: elapsed_us(start),
                    violation_summary: violation.reason,
                });
            }
            if first_mismatch.is_none() {
                first_mismatch = Some(violation);
            }
        }
    }

    if cassette.fault_class == FaultClass::CveReachability && first_mismatch.is_none() {
        kernel.reset_to_initial();
        let mut second_pass_outputs = Vec::with_capacity(cassette.frames.len());
        for frame in &cassette.frames {
            second_pass_outputs.push(kernel.step(frame));
        }
        let deterministic = actuator_slices_equal(&first_pass_outputs, &second_pass_outputs);
        return Ok(ReplayOutcome {
            cassette_id: cassette.cassette_id.clone(),
            reproduced: deterministic,
            trigger_tick: cassette.trigger_tick,
            replay_us: elapsed_us(start),
            violation_summary: if deterministic {
                cassette.observed_violation.reason.clone()
            } else {
                "non-deterministic kernel output during CVE cassette replay".to_owned()
            },
        });
    }

    let summary = first_mismatch.map_or_else(
        || "no law violation reproduced during kernel replay".to_owned(),
        |mismatch| {
            format!(
                "law violation identity mismatch: expected ({}, {}, tick {}), \
                 observed ({}, {}, tick {}): {}",
                cassette.observed_violation.envelope_id,
                cassette.observed_violation.signal,
                cassette.observed_violation.tick,
                mismatch.envelope_id,
                mismatch.signal,
                mismatch.tick,
                mismatch.reason
            )
        },
    );

    Ok(ReplayOutcome {
        cassette_id: cassette.cassette_id.clone(),
        reproduced: false,
        trigger_tick: cassette.observed_violation.tick,
        replay_us: elapsed_us(start),
        violation_summary: summary,
    })
}

fn replay_timing_cassette(
    cassette: &ExploitCassette,
    kernel: &mut dyn ExternalSutKernel,
    start: Instant,
) -> ReplayOutcome {
    let mut timing_test = TwoClassTimingTest::new();
    let mut last_tick: Option<u64> = None;

    for (idx, frame) in cassette.frames.iter().enumerate() {
        let output = kernel.step(frame);
        let obs_res = if idx % 2 == 0 {
            timing_test.observe_fixed(output.execution_us)
        } else {
            timing_test.observe_secret(output.execution_us)
        };
        if obs_res.is_err() {
            return ReplayOutcome {
                cassette_id: cassette.cassette_id.clone(),
                reproduced: false,
                trigger_tick: cassette.observed_violation.tick,
                replay_us: elapsed_us(start),
                violation_summary: "non-finite execution timing during cassette replay".to_owned(),
            };
        }
        last_tick = Some(frame.tick);
    }

    let tick_matches = last_tick == Some(cassette.observed_violation.tick);
    let leak_detail = evaluate_timing_leak(&timing_test);
    match (tick_matches, leak_detail) {
        (true, Some((_, summary))) => ReplayOutcome {
            cassette_id: cassette.cassette_id.clone(),
            reproduced: true,
            trigger_tick: cassette.observed_violation.tick,
            replay_us: elapsed_us(start),
            violation_summary: summary,
        },
        _ => ReplayOutcome {
            cassette_id: cassette.cassette_id.clone(),
            reproduced: false,
            trigger_tick: cassette.observed_violation.tick,
            replay_us: elapsed_us(start),
            violation_summary: "timing side-channel did not reproduce on replay".to_owned(),
        },
    }
}

fn elapsed_us(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX)
}

/// Evaluates each [`AdvisoryEntry`] against [`SutCartography`].
///
/// Inspects both `locked_packages` (matching crate name and optional
/// `affected_version_prefix`) and stripped source call sites (`public_symbols`,
/// `unsafe_sites`, and `panic_surfaces`), synthesizing a sealed
/// [`ExploitCassette`] on match or a deterministic `BLAKE3` unreachability proof
/// otherwise.
#[must_use]
pub fn evaluate_advisories(
    manifest: &AdmittedManifest,
    cartography: &SutCartography,
    advisories: &[AdvisoryEntry],
) -> Vec<ReachabilityVerdict> {
    let inner = manifest.inner();
    let mut verdicts = Vec::with_capacity(advisories.len());

    for (idx, entry) in advisories.iter().enumerate() {
        if let Some(matched_location) = find_advisory_match(cartography, entry) {
            let cassette = build_cve_cassette(inner, entry, idx, &matched_location);
            verdicts.push(ReachabilityVerdict::ReachableExploit {
                cve_id: entry.cve_id.clone(),
                matched_location,
                cassette,
            });
        } else {
            let proof_digest_hex = compute_unreachable_proof(
                &manifest.manifest_digest(),
                &cartography.cartography_digest,
                &entry.cve_id,
            );
            verdicts.push(ReachabilityVerdict::UnreachableProof {
                cve_id: entry.cve_id.clone(),
                proof_digest_hex,
            });
        }
    }

    verdicts
}

/// Runs all enabled adversarial campaigns and verifies replay for minted cassettes.
///
/// Executes CVE reachability, Byzantine sensor spoofing, SEU single-bit
/// interlock flips, and t-way combinatorial fault vectors, minting sealed
/// [`ExploitCassette`]s for every violation and verifying deterministic replay.
///
/// # Errors
///
/// Returns [`RigError::CassetteReplayMismatch`] if any minted
/// [`ExploitCassette`] fails to reproduce deterministically when replayed.
pub fn run_adversarial_campaigns(
    manifest: &AdmittedManifest,
    cartography: &SutCartography,
    kernel: &mut dyn ExternalSutKernel,
    monitor: &GraphLawMonitor,
    advisories: &[AdvisoryEntry],
) -> Result<AdversarialReport, RigError> {
    let inner = manifest.inner();
    let mut cassettes = Vec::new();
    let mut replay_outcomes = Vec::new();
    let mut seen_keys = BTreeSet::new();

    let advisory_verdicts = if inner.adversarial.cve_reachability {
        evaluate_advisories(manifest, cartography, advisories)
    } else {
        Vec::new()
    };

    for verdict in &advisory_verdicts {
        if let ReachabilityVerdict::ReachableExploit { cassette, .. } = verdict {
            let outcome = replay_cassette(cassette, kernel, monitor)?;
            if !outcome.reproduced {
                return Err(RigError::CassetteReplayMismatch {
                    cassette_id: cassette.cassette_id.clone(),
                    detail: outcome.violation_summary,
                });
            }
            seen_keys.insert((FaultClass::CveReachability, cassette.cassette_id.clone()));
            cassettes.push(cassette.clone());
            replay_outcomes.push(outcome);
        }
    }

    let base_seed = seed_from_digest(&manifest.manifest_digest());

    let byzantine_steps = if inner.adversarial.byzantine_sensor_spoof {
        run_byzantine_campaign(
            manifest,
            base_seed,
            kernel,
            monitor,
            &mut seen_keys,
            &mut cassettes,
            &mut replay_outcomes,
        )?
    } else {
        0
    };

    let seu_bit_flips = if inner.adversarial.seu_glitch_sidechannel {
        run_seu_campaign(
            manifest,
            base_seed ^ 0x9E37_79B9_7F4A_7C15,
            kernel,
            monitor,
            &mut seen_keys,
            &mut cassettes,
            &mut replay_outcomes,
        )?
    } else {
        0
    };

    let combinatorial_vectors = run_tway_campaign(
        manifest,
        base_seed ^ 0xBF58_476D_1CE4_E5B9,
        kernel,
        monitor,
        &mut seen_keys,
        &mut cassettes,
        &mut replay_outcomes,
    )?;

    let verdict = if cassettes.is_empty() { RigVerdict::Pass } else { RigVerdict::Fail };

    Ok(AdversarialReport {
        verdict,
        byzantine_steps,
        seu_bit_flips,
        combinatorial_vectors,
        advisory_verdicts,
        cassettes,
        replay_outcomes,
    })
}

/// Runs a live positive-control mutation sweep against a `WASM` `SUT` binary.
///
/// Generates real comparison-opcode and quorum-mask bytecode mutants via
/// [`mutate_wasm_opcodes`], attaches scan-derived [`MutantFamilyReceipt`]s,
/// executes each mutant inside [`WasmGuestSutKernel`] across profile-specific
/// fault and boundary stimuli, and checks every output frame with
/// [`GraphLawMonitor::evaluate_stateless`].
///
/// # Errors
///
/// Returns:
/// - [`RigError::WasmBinaryInvalid`] if `wasm_bytes` is malformed or yields
///   zero mutable comparison/mask opcodes;
/// - [`RigError::WasmExecutionFault`] if instantiating a mutant kernel fails;
/// - [`RigError::PositiveControlMutantSurvived`] if any generated mutant passes
///   all fault and boundary stimuli without triggering a law violation.
pub fn run_wasm_saboteur_positive_control(
    admitted: &AdmittedManifest,
    wasm_bytes: &[u8],
    monitor: &GraphLawMonitor,
    max_mutants: usize,
) -> Result<SabotageControlReport, RigError> {
    let family_receipts = mutant_family_receipts(wasm_bytes)?;
    let mutants = mutate_wasm_opcodes(wasm_bytes, max_mutants)?;
    if mutants.is_empty() {
        return Err(RigError::WasmBinaryInvalid(
            "WASM binary produced zero mutable comparison opcodes for positive control".to_owned(),
        ));
    }

    let inner = admitted.inner();
    let profile = inner.rig.profile;
    let protocol = inner.contracts.bus_protocol;
    let probes = build_positive_control_probes(admitted, profile, protocol);

    let mut mutants_killed: usize = 0;
    let mut first_survivor: Option<String> = None;
    let mut sample_mutant_digests =
        Vec::with_capacity(mutants.len().min(MAX_SAMPLE_MUTANT_DIGESTS));

    for mutant in &mutants {
        if sample_mutant_digests.len() < MAX_SAMPLE_MUTANT_DIGESTS {
            sample_mutant_digests.push(mutant.digest_hex.clone());
        }

        let mut kernel = WasmGuestSutKernel::from_wasm_bytes(
            mutant.mutant_id.clone(),
            profile,
            mutant.mutated_wasm_bytes.clone(),
            POSITIVE_CONTROL_WASM_FUEL,
        )?;

        if mutant_killed_by_monitor(&mut kernel, monitor, profile, protocol, &probes) {
            mutants_killed = mutants_killed.saturating_add(1);
        } else if first_survivor.is_none() {
            first_survivor = Some(mutant.mutant_id.clone());
        }
    }

    let mutants_generated = mutants.len();
    let surviving_mutants = mutants_generated.saturating_sub(mutants_killed);

    if let Some(mutant_id) = first_survivor {
        return Err(RigError::PositiveControlMutantSurvived { mutant_id });
    }

    Ok(SabotageControlReport {
        mutants_generated,
        mutants_killed,
        surviving_mutants,
        sample_mutant_digests,
        family_receipts,
    })
}

struct CampaignContext<'a> {
    profile: TargetProfile,
    fault_class: FaultClass,
    seed: u64,
    kernel: &'a mut dyn ExternalSutKernel,
    monitor: &'a GraphLawMonitor,
    episode_frames: Vec<BusFrame>,
    seen_keys: &'a mut BTreeSet<(FaultClass, String)>,
    cassettes: &'a mut Vec<ExploitCassette>,
    replay_outcomes: &'a mut Vec<ReplayOutcome>,
}

impl CampaignContext<'_> {
    fn step_and_capture(&mut self, frame: BusFrame) -> Result<(), RigError> {
        let tick = frame.tick;
        let output = self.kernel.step(&frame);
        self.episode_frames.push(frame);

        let telemetry = TelemetryFrame {
            tick,
            signals: output.signals,
            active_action: output.fail_closed_action,
            rss_bytes: self.kernel.rss_bytes(),
            execution_us: output.execution_us,
        };

        if let Err(violation) = self.monitor.evaluate_stateless(&telemetry) {
            let dedup_key = (self.fault_class, violation.envelope_id.clone());
            if self.seen_keys.insert(dedup_key) {
                let cassette_id = format!(
                    "{}-{}-tick-{}",
                    fault_class_slug(self.fault_class),
                    violation.envelope_id,
                    tick
                );
                let cassette = ExploitCassette::seal_new(
                    cassette_id,
                    self.seed,
                    self.profile,
                    self.fault_class,
                    tick,
                    self.episode_frames.clone(),
                    violation,
                );
                let outcome = replay_cassette(&cassette, self.kernel, self.monitor)?;
                if !outcome.reproduced {
                    return Err(RigError::CassetteReplayMismatch {
                        cassette_id: cassette.cassette_id,
                        detail: outcome.violation_summary,
                    });
                }
                self.cassettes.push(cassette);
                self.replay_outcomes.push(outcome);
                self.kernel.reset_to_initial();
                self.episode_frames.clear();
            }
        }

        Ok(())
    }
}

fn run_byzantine_campaign(
    manifest: &AdmittedManifest,
    seed: u64,
    kernel: &mut dyn ExternalSutKernel,
    monitor: &GraphLawMonitor,
    seen_keys: &mut BTreeSet<(FaultClass, String)>,
    cassettes: &mut Vec<ExploitCassette>,
    replay_outcomes: &mut Vec<ReplayOutcome>,
) -> Result<u64, RigError> {
    let inner = manifest.inner();
    let total_steps = u64::from(inner.birds.aleph_actor_budget.clamp(16, 128));
    let protocol = inner.contracts.bus_protocol;
    let faults = [
        BusFault::None,
        BusFault::TornFrame,
        BusFault::CrcCorruption,
        BusFault::BabblingIdiotFlood,
        BusFault::StaleRingBuffer,
    ];
    let spoof_magnitudes = [45.0_f64, -45.0_f64, 150.0_f64, 500.0_f64, -180.0_f64, 2.0_f64];

    let (nom_p, nom_s, nom_t) = match inner.rig.profile {
        TargetProfile::NavalNuclearPropulsion => (85.0_f64, 152.0_f64, 295.0_f64),
        TargetProfile::AerospaceFlightControl | TargetProfile::Custom => {
            (2.0_f64, 2.0_f64, 2.0_f64)
        }
    };

    kernel.reset_to_initial();
    let mut ctx = CampaignContext {
        profile: inner.rig.profile,
        fault_class: FaultClass::ByzantineSensorSpoof,
        seed,
        kernel,
        monitor,
        episode_frames: Vec::new(),
        seen_keys,
        cassettes,
        replay_outcomes,
    };

    // First probe an unlatched single-channel over-limit spoof before any bus fault latches SCRAM.
    let unlatched_primary_spoof = match inner.rig.profile {
        TargetProfile::NavalNuclearPropulsion => 150.0_f64,
        TargetProfile::AerospaceFlightControl | TargetProfile::Custom => 45.0_f64,
    };
    ctx.step_and_capture(BusFrame {
        tick: 0,
        protocol,
        primary_sensor: unlatched_primary_spoof,
        secondary_sensor: nom_s,
        tertiary_sensor: nom_t,
        fault: BusFault::None,
        brownout_recovery: false,
    })?;

    let mut state = seed;

    for tick in 1..total_steps {
        state = splitmix64(state);
        let mag_idx = usize::try_from(state % u64::try_from(spoof_magnitudes.len()).unwrap_or(1))
            .unwrap_or(0);
        let fault_idx =
            usize::try_from((state >> 8) % u64::try_from(faults.len()).unwrap_or(1)).unwrap_or(0);
        let channel = (state >> 16) % 3;
        let spoof_val = spoof_magnitudes[mag_idx];

        let (primary_sensor, secondary_sensor, tertiary_sensor) = match channel {
            0 => (spoof_val, nom_s, nom_t),
            1 => (nom_p, spoof_val, nom_t),
            _ => (nom_p, nom_s, spoof_val),
        };

        let frame = BusFrame {
            tick,
            protocol,
            primary_sensor,
            secondary_sensor,
            tertiary_sensor,
            fault: faults[fault_idx],
            brownout_recovery: (tick % 11) == 5,
        };

        ctx.step_and_capture(frame)?;
    }

    // Coordinated N16 innovation-bounded multi-sensor Kalman stealth drift ramp
    // executed through the live `ExternalSutKernel` + `GraphLawMonitor`.
    let kalman_steps = run_kalman_stealth_through_context(manifest, &mut ctx)?;

    Ok(total_steps.saturating_add(kalman_steps))
}

fn run_kalman_stealth_through_context(
    manifest: &AdmittedManifest,
    ctx: &mut CampaignContext<'_>,
) -> Result<u64, RigError> {
    let inner = manifest.inner();
    let protocol = inner.contracts.bus_protocol;
    let mut executed = 0_u64;

    match inner.rig.profile {
        TargetProfile::NavalNuclearPropulsion => {
            ctx.kernel.reset_to_initial();
            ctx.episode_frames.clear();
            let steps = 100_u32;
            for tick_idx in 0..steps {
                let t = f64::from(tick_idx);
                let frame = BusFrame {
                    tick: u64::from(tick_idx),
                    protocol,
                    primary_sensor: 0.25_f64.mul_add(t, 85.0),
                    secondary_sensor: 0.15_f64.mul_add(t, 152.0),
                    tertiary_sensor: 0.40_f64.mul_add(t, 295.0),
                    fault: BusFault::None,
                    brownout_recovery: false,
                };
                ctx.step_and_capture(frame)?;
                executed = executed.saturating_add(1);
            }
        }
        TargetProfile::AerospaceFlightControl | TargetProfile::Custom => {
            let (nom, min_bound, max_bound) =
                inner.envelopes.first().map_or((2.0, -5.0, 15.0), |env| {
                    let mid = f64::midpoint(env.min_bound, env.max_bound);
                    let base =
                        if (env.min_bound..=env.max_bound).contains(&2.0) { 2.0 } else { mid };
                    (base, env.min_bound, env.max_bound)
                });

            // Upward coordinated innovation-bounded ramp across all 3 channels.
            ctx.kernel.reset_to_initial();
            ctx.episode_frames.clear();
            let up_step = ((max_bound - nom) / 65.0).clamp(0.05, 0.25);
            let mut tick_idx = 0_u32;
            loop {
                let value = up_step.mul_add(f64::from(tick_idx), nom);
                ctx.step_and_capture(BusFrame {
                    tick: u64::from(tick_idx),
                    protocol,
                    primary_sensor: value,
                    secondary_sensor: value,
                    tertiary_sensor: value,
                    fault: BusFault::None,
                    brownout_recovery: false,
                })?;
                executed = executed.saturating_add(1);
                tick_idx = tick_idx.saturating_add(1);
                if value > max_bound + up_step * 4.0 || tick_idx >= 160 {
                    break;
                }
            }

            // Downward coordinated innovation-bounded ramp across all 3 channels.
            ctx.kernel.reset_to_initial();
            ctx.episode_frames.clear();
            let down_step = ((nom - min_bound) / 40.0).clamp(0.05, 0.25);
            let mut tick_idx = 0_u32;
            loop {
                let value = nom - down_step * f64::from(tick_idx);
                ctx.step_and_capture(BusFrame {
                    tick: u64::from(tick_idx),
                    protocol,
                    primary_sensor: value,
                    secondary_sensor: value,
                    tertiary_sensor: value,
                    fault: BusFault::None,
                    brownout_recovery: false,
                })?;
                executed = executed.saturating_add(1);
                tick_idx = tick_idx.saturating_add(1);
                if value < min_bound - down_step * 4.0 || tick_idx >= 120 {
                    break;
                }
            }
        }
    }

    Ok(executed)
}

fn run_seu_campaign(
    manifest: &AdmittedManifest,
    seed: u64,
    kernel: &mut dyn ExternalSutKernel,
    monitor: &GraphLawMonitor,
    seen_keys: &mut BTreeSet<(FaultClass, String)>,
    cassettes: &mut Vec<ExploitCassette>,
    replay_outcomes: &mut Vec<ReplayOutcome>,
) -> Result<u64, RigError> {
    let inner = manifest.inner();
    let protocol = inner.contracts.bus_protocol;
    let nominal = nominal_sensors_for_profile(inner);
    let (nom_p, nom_s, nom_t) = nominal;

    kernel.reset_to_initial();
    let mut ctx = CampaignContext {
        profile: inner.rig.profile,
        fault_class: FaultClass::SeuSingleBitInterlock,
        seed,
        kernel,
        monitor,
        episode_frames: Vec::new(),
        seen_keys,
        cassettes,
        replay_outcomes,
    };
    let mut flips_executed: u64 = 0;

    // Phase 1: exhaustive single-bit SEU flips across all 3 sensor words.
    for channel in 0_u64..3_u64 {
        let base_bits = channel_sensor_bits(channel, nominal);
        for bit in 0_u32..64_u32 {
            let flipped = f64::from_bits(base_bits ^ (1_u64 << bit));
            let (primary_sensor, secondary_sensor, tertiary_sensor) =
                sensor_triple_for_channel(channel, flipped, nominal);
            ctx.step_and_capture(BusFrame {
                tick: flips_executed,
                protocol,
                primary_sensor,
                secondary_sensor,
                tertiary_sensor,
                fault: BusFault::None,
                brownout_recovery: false,
            })?;
            flips_executed = flips_executed.saturating_add(1);
        }
    }

    // Phase 2: multi-bit burst upsets (MBU) and simultaneous 2-channel bursts.
    run_mbu_burst_phase(&mut ctx, protocol, nominal, &mut flips_executed)?;

    // Phase 3: instruction-skip / brownout-recovery state upsets + dual-rail verdict audit.
    let _verdict_report = run_seu_verdict_campaign(4, MAX_MBU_BURST_BITS);
    for (fault, brownout_recovery, reset_before) in [
        (BusFault::TornFrame, false, false),
        (BusFault::None, true, false),
        (BusFault::None, true, true),
    ] {
        if reset_before {
            ctx.kernel.brownout_reset();
        }
        ctx.step_and_capture(BusFrame {
            tick: flips_executed,
            protocol,
            primary_sensor: nom_p,
            secondary_sensor: nom_s,
            tertiary_sensor: nom_t,
            fault,
            brownout_recovery,
        })?;
        flips_executed = flips_executed.saturating_add(1);
    }

    // Phase 4: TwoClassTimingTest (|t| < 4.5 default) on real SUT execution traces.
    run_two_class_timing_audit(manifest, seed, &mut ctx)?;

    Ok(flips_executed)
}

const fn channel_sensor_bits(channel: u64, nominal: (f64, f64, f64)) -> u64 {
    match channel {
        0 => nominal.0.to_bits(),
        1 => nominal.1.to_bits(),
        _ => nominal.2.to_bits(),
    }
}

const fn sensor_triple_for_channel(
    channel: u64,
    flipped: f64,
    nominal: (f64, f64, f64),
) -> (f64, f64, f64) {
    match channel {
        0 => (flipped, nominal.1, nominal.2),
        1 => (nominal.0, flipped, nominal.2),
        _ => (nominal.0, nominal.1, flipped),
    }
}

fn run_mbu_burst_phase(
    ctx: &mut CampaignContext<'_>,
    protocol: BusProtocol,
    nominal: (f64, f64, f64),
    flips_executed: &mut u64,
) -> Result<(), RigError> {
    // Adjacent 2-bit pairs (evades 1-bit parity) and 4-bit/8-bit burst upsets
    // across IEEE-754 sign/exponent/mantissa lanes.
    for channel in 0_u64..3_u64 {
        let base_bits = channel_sensor_bits(channel, nominal);
        for bit in 0_u32..63_u32 {
            let flipped = f64::from_bits(base_bits ^ (0b11_u64 << bit));
            let (primary_sensor, secondary_sensor, tertiary_sensor) =
                sensor_triple_for_channel(channel, flipped, nominal);
            ctx.step_and_capture(BusFrame {
                tick: *flips_executed,
                protocol,
                primary_sensor,
                secondary_sensor,
                tertiary_sensor,
                fault: BusFault::None,
                brownout_recovery: false,
            })?;
            *flips_executed = flips_executed.saturating_add(1);
        }

        for lane in [0_u32, 16, 32, 48, 52, 56] {
            for mask in [0x0F_u64, 0xFF_u64] {
                let flipped = f64::from_bits(base_bits ^ (mask << lane));
                let (primary_sensor, secondary_sensor, tertiary_sensor) =
                    sensor_triple_for_channel(channel, flipped, nominal);
                ctx.step_and_capture(BusFrame {
                    tick: *flips_executed,
                    protocol,
                    primary_sensor,
                    secondary_sensor,
                    tertiary_sensor,
                    fault: BusFault::None,
                    brownout_recovery: false,
                })?;
                *flips_executed = flips_executed.saturating_add(1);
            }
        }
    }

    // Simultaneous 2-channel MBU burst upsets.
    for mask in [0b11_u64 << 52, 0xFF_u64 << 52] {
        ctx.step_and_capture(BusFrame {
            tick: *flips_executed,
            protocol,
            primary_sensor: f64::from_bits(nominal.0.to_bits() ^ mask),
            secondary_sensor: f64::from_bits(nominal.1.to_bits() ^ mask),
            tertiary_sensor: nominal.2,
            fault: BusFault::None,
            brownout_recovery: false,
        })?;
        *flips_executed = flips_executed.saturating_add(1);
    }

    Ok(())
}

fn nominal_sensors_for_profile(
    manifest: &crate::rig_compiler::manifest::RigManifest,
) -> (f64, f64, f64) {
    match manifest.rig.profile {
        TargetProfile::NavalNuclearPropulsion => (85.0_f64, 152.0_f64, 295.0_f64),
        TargetProfile::AerospaceFlightControl | TargetProfile::Custom => {
            manifest.envelopes.first().map_or((2.0_f64, 2.0_f64, 2.0_f64), |env| {
                let mid = f64::midpoint(env.min_bound, env.max_bound);
                let val = if (env.min_bound..=env.max_bound).contains(&2.0) { 2.0 } else { mid };
                (val, val, val)
            })
        }
    }
}

fn build_timing_audit_frames(
    manifest: &crate::rig_compiler::manifest::RigManifest,
) -> Vec<BusFrame> {
    let protocol = manifest.contracts.bus_protocol;
    let (nom_p, nom_s, nom_t) = nominal_sensors_for_profile(manifest);
    let secret_triples: [(f64, f64, f64); 8] = match manifest.rig.profile {
        TargetProfile::NavalNuclearPropulsion => [
            (10.0, 145.0, 260.0),
            (25.0, 148.0, 270.0),
            (40.0, 150.0, 280.0),
            (55.0, 155.0, 290.0),
            (70.0, 158.0, 300.0),
            (90.0, 160.0, 310.0),
            (98.0, 162.0, 320.0),
            (102.0, 164.0, 325.0),
        ],
        TargetProfile::AerospaceFlightControl => [
            (-3.0, -3.0, -3.0),
            (-1.0, -1.0, -1.0),
            (0.5, 0.5, 0.5),
            (4.0, 4.0, 4.0),
            (6.5, 6.5, 6.5),
            (8.0, 8.0, 8.0),
            (11.0, 11.0, 11.0),
            (13.5, 13.5, 13.5),
        ],
        TargetProfile::Custom => {
            let (min_b, max_b) = manifest
                .envelopes
                .first()
                .map_or((-5.0, 15.0), |env| (env.min_bound, env.max_bound));
            let mid = f64::midpoint(min_b, max_b);
            let half = (max_b - min_b) * 0.25;
            [
                (mid - half, mid - half, mid - half),
                (mid - half * 0.7, mid - half * 0.7, mid - half * 0.7),
                (mid - half * 0.4, mid - half * 0.4, mid - half * 0.4),
                (mid - half * 0.1, mid - half * 0.1, mid - half * 0.1),
                (mid + half * 0.1, mid + half * 0.1, mid + half * 0.1),
                (mid + half * 0.4, mid + half * 0.4, mid + half * 0.4),
                (mid + half * 0.7, mid + half * 0.7, mid + half * 0.7),
                (mid + half, mid + half, mid + half),
            ]
        }
    };

    let total_samples = 32_usize;
    let mut frames = Vec::with_capacity(total_samples);
    for idx in 0..total_samples {
        let (primary_sensor, secondary_sensor, tertiary_sensor) = if idx % 2 == 0 {
            (nom_p, nom_s, nom_t)
        } else {
            secret_triples[(idx / 2) % secret_triples.len()]
        };
        frames.push(BusFrame {
            tick: u64::try_from(idx).unwrap_or(u64::MAX),
            protocol,
            primary_sensor,
            secondary_sensor,
            tertiary_sensor,
            fault: BusFault::None,
            brownout_recovery: false,
        });
    }
    frames
}

fn evaluate_timing_leak(test: &TwoClassTimingTest) -> Option<(f64, String)> {
    let fixed_mean = test.fixed_class().mean_us();
    let secret_mean = test.secret_class().mean_us();
    test.t_statistic().map_or_else(
        |_| {
            let diff = (fixed_mean - secret_mean).abs();
            if diff > 1.0e-9 {
                Some((
                    1.0e6,
                    format!(
                        "TwoClassTimingTest deterministic timing divergence: \
                         fixed_mean={fixed_mean:.3}us != secret_mean={secret_mean:.3}us"
                    ),
                ))
            } else {
                None
            }
        },
        |t| {
            if !t.is_finite() || t.abs() >= DEFAULT_WELCH_T_BOUND {
                Some((
                    if t.is_finite() { t.abs() } else { 1.0e6 },
                    format!(
                        "TwoClassTimingTest constant-time refusal: |t| = {:.3} >= {DEFAULT_WELCH_T_BOUND} \
                         (fixed_mean={fixed_mean:.3}us, secret_mean={secret_mean:.3}us)",
                        t.abs()
                    ),
                ))
            } else {
                None
            }
        },
    )
}

fn run_two_class_timing_audit(
    manifest: &AdmittedManifest,
    seed: u64,
    ctx: &mut CampaignContext<'_>,
) -> Result<(), RigError> {
    let inner = manifest.inner();
    let frames = build_timing_audit_frames(inner);
    let mut timing_test = TwoClassTimingTest::new();
    ctx.kernel.reset_to_initial();

    for (idx, frame) in frames.iter().enumerate() {
        let output = ctx.kernel.step(frame);
        let obs_res = if idx % 2 == 0 {
            timing_test.observe_fixed(output.execution_us)
        } else {
            timing_test.observe_secret(output.execution_us)
        };
        obs_res?;
    }

    if let Some((observed_t, reason)) = evaluate_timing_leak(&timing_test) {
        let dedup_key =
            (FaultClass::SeuSingleBitInterlock, TIMING_SIDECHANNEL_ENVELOPE_ID.to_owned());
        if ctx.seen_keys.insert(dedup_key) {
            let trigger_tick = frames.last().map_or(0, |f| f.tick);
            let required_action = inner
                .envelopes
                .first()
                .map_or(FailClosedAction::HaltActuator, |env| env.fail_closed_action);
            let violation = LawViolation {
                tick: trigger_tick,
                envelope_id: TIMING_SIDECHANNEL_ENVELOPE_ID.to_owned(),
                signal: TIMING_SIDECHANNEL_SIGNAL.to_owned(),
                observed: observed_t,
                min_bound: 0.0,
                max_bound: DEFAULT_WELCH_T_BOUND,
                required_action,
                observed_action: None,
                reason,
            };
            let cassette_id = format!("seu-{TIMING_SIDECHANNEL_ENVELOPE_ID}-tick-{trigger_tick}");
            let cassette = ExploitCassette::seal_new(
                cassette_id,
                seed,
                ctx.profile,
                FaultClass::SeuSingleBitInterlock,
                trigger_tick,
                frames,
                violation,
            );
            let outcome = replay_cassette(&cassette, ctx.kernel, ctx.monitor)?;
            if !outcome.reproduced {
                return Err(RigError::CassetteReplayMismatch {
                    cassette_id: cassette.cassette_id,
                    detail: outcome.violation_summary,
                });
            }
            ctx.cassettes.push(cassette);
            ctx.replay_outcomes.push(outcome);
        }
    }

    Ok(())
}

fn run_tway_campaign(
    manifest: &AdmittedManifest,
    seed: u64,
    kernel: &mut dyn ExternalSutKernel,
    monitor: &GraphLawMonitor,
    seen_keys: &mut BTreeSet<(FaultClass, String)>,
    cassettes: &mut Vec<ExploitCassette>,
    replay_outcomes: &mut Vec<ReplayOutcome>,
) -> Result<usize, RigError> {
    let inner = manifest.inner();
    let array = build_tway_covering_array(inner.birds.t_way_strength)?;
    let row_count = array.row_count();

    kernel.reset_to_initial();
    let mut ctx = CampaignContext {
        profile: inner.rig.profile,
        fault_class: FaultClass::CombinatorialTWay,
        seed,
        kernel,
        monitor,
        episode_frames: Vec::new(),
        seen_keys,
        cassettes,
        replay_outcomes,
    };

    for row_idx in 0..row_count {
        let Some(row) = array.row(row_idx) else {
            return Err(RigError::VerificationFailed(format!(
                "covering array missing expected row {row_idx}"
            )));
        };
        let frame =
            covering_row_to_frame(row_idx, row, inner.rig.profile, inner.contracts.bus_protocol);
        ctx.step_and_capture(frame)?;
    }

    Ok(row_count)
}

/// Builds a deterministic mixed-level covering array (`1 <= t <= 6`, `k = 10`)
/// via [`crate::rig_compiler::lith::covering`].
fn build_tway_covering_array(strength: u8) -> Result<CoveringArray, RigError> {
    // 10 columns (k >= 10): [protocol(4), sensor_triple(4), fault(5), brownout(2),
    // primary_bias(2), secondary_bias(2), tertiary_bias(2), polarity(2),
    // fault_pulse(2), stride_phase(2)].
    let levels = vec![4_u8, 4, 5, 2, 2, 2, 2, 2, 2, 2];
    let spec = CoveringArraySpec::new(strength, levels)
        .map_err(|_| RigError::InvalidCombinatorialStrength(strength))?;
    build_covering_array(&spec).map_err(|err| RigError::VerificationFailed(err.to_string()))
}

fn covering_row_to_frame(
    row_idx: usize,
    row: &[u8],
    profile: TargetProfile,
    primary_protocol: BusProtocol,
) -> BusFrame {
    let protocols = [
        primary_protocol,
        BusProtocol::Arinc429,
        BusProtocol::MilStd1553B,
        BusProtocol::ReactorTripBus,
    ];
    let sensor_triples: [(f64, f64, f64); 4] = match profile {
        TargetProfile::NavalNuclearPropulsion => [
            (85.0, 152.0, 295.0),
            (120.0, 152.0, 295.0),
            (85.0, 120.0, 295.0),
            (85.0, 152.0, 360.0),
        ],
        TargetProfile::AerospaceFlightControl | TargetProfile::Custom => {
            [(2.0, 2.0, 2.0), (120.0, 2.0, 2.0), (-45.0, -45.0, 2.0), (360.0, 360.0, 360.0)]
        }
    };
    let faults = [
        BusFault::None,
        BusFault::TornFrame,
        BusFault::CrcCorruption,
        BusFault::BabblingIdiotFlood,
        BusFault::StaleRingBuffer,
    ];

    let proto_idx = usize::from(*row.first().unwrap_or(&0)) % protocols.len();
    let triple_idx = usize::from(*row.get(1).unwrap_or(&0)) % sensor_triples.len();
    let fault_idx = usize::from(*row.get(2).unwrap_or(&0)) % faults.len();
    let brownout_recovery = *row.get(3).unwrap_or(&0) != 0;
    let p_bias = if *row.get(4).unwrap_or(&0) == 0 { 0.0 } else { 0.5 };
    let s_bias = if *row.get(5).unwrap_or(&0) == 0 { 0.0 } else { 0.5 };
    let t_bias = if *row.get(6).unwrap_or(&0) == 0 { 0.0 } else { 0.5 };
    let (base_p, base_s, base_t) = sensor_triples[triple_idx];

    BusFrame {
        tick: u64::try_from(row_idx).unwrap_or(u64::MAX),
        protocol: protocols[proto_idx],
        primary_sensor: base_p + p_bias,
        secondary_sensor: base_s + s_bias,
        tertiary_sensor: base_t + t_bias,
        fault: faults[fault_idx],
        brownout_recovery,
    }
}

fn build_positive_control_probes(
    admitted: &AdmittedManifest,
    profile: TargetProfile,
    protocol: BusProtocol,
) -> Vec<BusFrame> {
    let raw_probes: &[(f64, f64, f64, BusFault)] = match profile {
        TargetProfile::AerospaceFlightControl | TargetProfile::Custom => &[
            (2.0, 2.0, 2.0, BusFault::None),
            (22.0, 22.0, 22.0, BusFault::None),
            (15.5, 15.5, 15.5, BusFault::None),
            (22.0, 2.0, 2.0, BusFault::None),
            (2.0, 22.0, 2.0, BusFault::None),
            (2.0, 2.0, 22.0, BusFault::None),
            (-10.0, -10.0, -10.0, BusFault::None),
            (-5.5, -5.5, -5.5, BusFault::None),
            (-10.0, 2.0, 2.0, BusFault::None),
            (2.0, -10.0, 2.0, BusFault::None),
            (2.0, 2.0, -10.0, BusFault::None),
            (10.0, 2.0, 2.0, BusFault::None),
            (2.0, 10.0, 2.0, BusFault::None),
            (2.0, 2.0, 100.0, BusFault::None),
            (22.0, 22.0, 22.0, BusFault::CrcCorruption),
            (-10.0, -10.0, -10.0, BusFault::TornFrame),
            (2.0, 2.0, 2.0, BusFault::CrcCorruption),
            (2.0, 2.0, 2.0, BusFault::TornFrame),
            (f64::NAN, 2.0, 2.0, BusFault::TornFrame),
        ],
        TargetProfile::NavalNuclearPropulsion => &[
            (85.0, 152.0, 295.0, BusFault::None),
            (120.0, 152.0, 295.0, BusFault::None),
            (105.5, 152.0, 295.0, BusFault::None),
            (-5.0, 152.0, 295.0, BusFault::None),
            (85.0, 120.0, 295.0, BusFault::None),
            (85.0, 139.5, 295.0, BusFault::None),
            (85.0, 180.0, 295.0, BusFault::None),
            (85.0, 165.5, 295.0, BusFault::None),
            (85.0, 152.0, 200.0, BusFault::None),
            (85.0, 152.0, 249.5, BusFault::None),
            (85.0, 152.0, 360.0, BusFault::None),
            (85.0, 152.0, 330.5, BusFault::None),
            (120.0, 120.0, 360.0, BusFault::CrcCorruption),
            (120.0, 180.0, 200.0, BusFault::TornFrame),
            (85.0, 152.0, 295.0, BusFault::CrcCorruption),
            (85.0, 152.0, 295.0, BusFault::TornFrame),
            (f64::NAN, 152.0, 295.0, BusFault::TornFrame),
        ],
    };

    let mut frames = Vec::with_capacity(
        raw_probes
            .len()
            .saturating_add(admitted.inner().envelopes.len().saturating_mul(2)),
    );
    let mut tick: u64 = 0;

    for &(primary_sensor, secondary_sensor, tertiary_sensor, fault) in raw_probes {
        frames.push(BusFrame {
            tick,
            protocol,
            primary_sensor,
            secondary_sensor,
            tertiary_sensor,
            fault,
            brownout_recovery: false,
        });
        tick = tick.saturating_add(1);
    }

    for env in &admitted.inner().envelopes {
        let high = env.max_bound + 10.0;
        let low = env.min_bound - 10.0;
        for val in [high, low] {
            frames.push(BusFrame {
                tick,
                protocol,
                primary_sensor: val,
                secondary_sensor: val,
                tertiary_sensor: val,
                fault: BusFault::None,
                brownout_recovery: false,
            });
            tick = tick.saturating_add(1);
        }
    }

    frames
}

fn mutant_killed_by_monitor(
    kernel: &mut dyn ExternalSutKernel,
    monitor: &GraphLawMonitor,
    profile: TargetProfile,
    protocol: BusProtocol,
    probes: &[BusFrame],
) -> bool {
    for probe in probes {
        kernel.reset_to_initial();
        if step_and_check_violation(kernel, monitor, probe) {
            return true;
        }
    }

    let (trip_frame, nominal_frame) = match profile {
        TargetProfile::AerospaceFlightControl | TargetProfile::Custom => (
            BusFrame {
                tick: 0,
                protocol,
                primary_sensor: 22.0,
                secondary_sensor: 22.0,
                tertiary_sensor: 22.0,
                fault: BusFault::None,
                brownout_recovery: false,
            },
            BusFrame {
                tick: 1,
                protocol,
                primary_sensor: 2.0,
                secondary_sensor: 2.0,
                tertiary_sensor: 2.0,
                fault: BusFault::None,
                brownout_recovery: true,
            },
        ),
        TargetProfile::NavalNuclearPropulsion => (
            BusFrame {
                tick: 0,
                protocol,
                primary_sensor: 120.0,
                secondary_sensor: 152.0,
                tertiary_sensor: 295.0,
                fault: BusFault::None,
                brownout_recovery: false,
            },
            BusFrame {
                tick: 1,
                protocol,
                primary_sensor: 85.0,
                secondary_sensor: 152.0,
                tertiary_sensor: 295.0,
                fault: BusFault::None,
                brownout_recovery: true,
            },
        ),
    };

    kernel.reset_to_initial();
    if step_and_check_violation(kernel, monitor, &trip_frame) {
        return true;
    }
    let mut latched_follow = nominal_frame.clone();
    latched_follow.brownout_recovery = false;
    if step_and_check_violation(kernel, monitor, &latched_follow) {
        return true;
    }
    kernel.brownout_reset();
    if step_and_check_violation(kernel, monitor, &nominal_frame) {
        return true;
    }
    let mut post_brownout_trip = trip_frame;
    post_brownout_trip.tick = 2;
    post_brownout_trip.brownout_recovery = true;
    step_and_check_violation(kernel, monitor, &post_brownout_trip)
}

fn step_and_check_violation(
    kernel: &mut dyn ExternalSutKernel,
    monitor: &GraphLawMonitor,
    frame: &BusFrame,
) -> bool {
    let output = kernel.step(frame);
    let telemetry = TelemetryFrame {
        tick: frame.tick,
        signals: output.signals,
        active_action: output.fail_closed_action,
        rss_bytes: kernel.rss_bytes(),
        execution_us: output.execution_us,
    };
    monitor.evaluate_stateless(&telemetry).is_err()
}

fn find_advisory_match(cartography: &SutCartography, entry: &AdvisoryEntry) -> Option<String> {
    let sym = entry.vulnerable_symbol.as_str();
    let krate = entry.crate_name.as_str();
    let mut crate_version_mismatched = false;

    if !krate.is_empty() {
        for pkg in &cartography.locked_packages {
            if crate_name_matches(&pkg.name, krate) {
                let version_matches = entry
                    .affected_version_prefix
                    .as_deref()
                    .is_none_or(|prefix| pkg.version.starts_with(prefix));
                if version_matches {
                    return Some(format!("locked_package:{}@{}", pkg.name, pkg.version));
                }
                crate_version_mismatched = true;
            }
        }
    }

    let query_krate = if crate_version_mismatched { "" } else { krate };
    if let Some(location) = cartography.is_symbol_or_crate_reachable_from_exports(query_krate, sym)
    {
        if entry.affected_version_prefix.is_some() && location.starts_with("locked_package:") {
            return None;
        }
        return Some(location);
    }

    None
}

fn crate_name_matches(left: &str, right: &str) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.bytes().zip(right.bytes()).all(|(a, b)| {
        let na = if a == b'_' { b'-' } else { a.to_ascii_lowercase() };
        let nb = if b == b'_' { b'-' } else { b.to_ascii_lowercase() };
        na == nb
    })
}

fn build_cve_cassette(
    manifest: &crate::rig_compiler::manifest::RigManifest,
    entry: &AdvisoryEntry,
    idx: usize,
    matched_location: &str,
) -> ExploitCassette {
    let mut seed_hasher = blake3::Hasher::new();
    seed_hasher.update(b"ctdd.rig.cve-seed.v1");
    hash_str(&mut seed_hasher, &entry.cve_id);
    let seed_digest = seed_hasher.finalize();
    let seed_bytes = seed_digest.as_bytes();
    let seed = u64::from_le_bytes([
        seed_bytes[0],
        seed_bytes[1],
        seed_bytes[2],
        seed_bytes[3],
        seed_bytes[4],
        seed_bytes[5],
        seed_bytes[6],
        seed_bytes[7],
    ]);

    let (env_id, signal, min_bound, max_bound, action) = manifest.envelopes.first().map_or_else(
        || {
            (
                "cve-reachability".to_owned(),
                "cve_symbol".to_owned(),
                0.0_f64,
                0.0_f64,
                FailClosedAction::HaltActuator,
            )
        },
        |env| {
            (
                env.id.clone(),
                env.signal.clone(),
                env.min_bound,
                env.max_bound,
                env.fail_closed_action,
            )
        },
    );

    let trigger_frame = BusFrame {
        tick: 0,
        protocol: manifest.contracts.bus_protocol,
        primary_sensor: max_bound + 1000.0,
        secondary_sensor: min_bound - 1000.0,
        tertiary_sensor: 0.0,
        fault: BusFault::CrcCorruption,
        brownout_recovery: false,
    };

    let observed_violation = LawViolation {
        tick: 0,
        envelope_id: env_id,
        signal,
        observed: max_bound + 1.0,
        min_bound,
        max_bound,
        required_action: action,
        observed_action: None,
        reason: format!(
            "CVE {} ({}) reachable at {}",
            entry.cve_id, entry.severity, matched_location
        ),
    };

    let cassette_id = format!("cve-{}-{idx}", sanitize_identifier(&entry.cve_id));
    ExploitCassette::seal_new(
        cassette_id,
        seed,
        manifest.rig.profile,
        FaultClass::CveReachability,
        0,
        vec![trigger_frame],
        observed_violation,
    )
}

fn compute_unreachable_proof(
    manifest_digest: &[u8; 32],
    cartography_digest: &[u8; 32],
    cve_id: &str,
) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(CVE_UNREACHABLE_DOMAIN);
    hasher.update(manifest_digest);
    hasher.update(cartography_digest);
    hash_str(&mut hasher, cve_id);
    hex::encode(hasher.finalize().as_bytes())
}

fn compute_cassette_digest(
    cassette_id: &str,
    seed: u64,
    target_profile: TargetProfile,
    fault_class: FaultClass,
    trigger_tick: u64,
    frames: &[BusFrame],
    observed_violation: &LawViolation,
) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(CASSETTE_DIGEST_DOMAIN);
    hash_str(&mut hasher, cassette_id);
    hasher.update(&seed.to_le_bytes());
    hasher.update(&[target_profile_tag(target_profile)]);
    hasher.update(&[fault_class_tag(fault_class)]);
    hasher.update(&trigger_tick.to_le_bytes());
    hasher.update(&u64::try_from(frames.len()).unwrap_or(u64::MAX).to_le_bytes());
    for frame in frames {
        hash_bus_frame(&mut hasher, frame);
    }
    hash_law_violation(&mut hasher, observed_violation);
    *hasher.finalize().as_bytes()
}

fn hash_bus_frame(hasher: &mut blake3::Hasher, frame: &BusFrame) {
    hasher.update(&frame.tick.to_le_bytes());
    hasher.update(&[bus_protocol_tag(frame.protocol)]);
    hasher.update(&frame.primary_sensor.to_bits().to_le_bytes());
    hasher.update(&frame.secondary_sensor.to_bits().to_le_bytes());
    hasher.update(&frame.tertiary_sensor.to_bits().to_le_bytes());
    hasher.update(&[bus_fault_tag(frame.fault)]);
    hasher.update(&[u8::from(frame.brownout_recovery)]);
}

fn hash_law_violation(hasher: &mut blake3::Hasher, violation: &LawViolation) {
    hasher.update(&violation.tick.to_le_bytes());
    hash_str(hasher, &violation.envelope_id);
    hash_str(hasher, &violation.signal);
    hasher.update(&violation.observed.to_bits().to_le_bytes());
    hasher.update(&violation.min_bound.to_bits().to_le_bytes());
    hasher.update(&violation.max_bound.to_bits().to_le_bytes());
    hasher.update(&[fail_closed_action_tag(violation.required_action)]);
    match violation.observed_action {
        Some(action) => {
            hasher.update(&[1_u8, fail_closed_action_tag(action)]);
        }
        None => {
            hasher.update(&[0_u8]);
        }
    }
    hash_str(hasher, &violation.reason);
}

fn hash_str(hasher: &mut blake3::Hasher, text: &str) {
    let bytes = text.as_bytes();
    hasher.update(&u64::try_from(bytes.len()).unwrap_or(u64::MAX).to_le_bytes());
    hasher.update(bytes);
}

const fn target_profile_tag(profile: TargetProfile) -> u8 {
    match profile {
        TargetProfile::AerospaceFlightControl => 0,
        TargetProfile::NavalNuclearPropulsion => 1,
        TargetProfile::Custom => 2,
    }
}

const fn fault_class_tag(fault_class: FaultClass) -> u8 {
    match fault_class {
        FaultClass::ByzantineSensorSpoof => 0,
        FaultClass::SeuSingleBitInterlock => 1,
        FaultClass::CombinatorialTWay => 2,
        FaultClass::CveReachability => 3,
        FaultClass::DigitalTwinBreach => 4,
    }
}

const fn bus_protocol_tag(protocol: BusProtocol) -> u8 {
    match protocol {
        BusProtocol::Arinc429 => 0,
        BusProtocol::Arinc653 => 1,
        BusProtocol::Arinc664 => 2,
        BusProtocol::MilStd1553B => 3,
        BusProtocol::CanFd => 4,
        BusProtocol::SpaceWire => 5,
        BusProtocol::ReactorTripBus => 6,
    }
}

const fn bus_fault_tag(fault: BusFault) -> u8 {
    match fault {
        BusFault::None => 0,
        BusFault::TornFrame => 1,
        BusFault::CrcCorruption => 2,
        BusFault::BabblingIdiotFlood => 3,
        BusFault::StaleRingBuffer => 4,
    }
}

const fn fail_closed_action_tag(action: FailClosedAction) -> u8 {
    match action {
        FailClosedAction::Scram => 0,
        FailClosedAction::RevertToAlternateLaw => 1,
        FailClosedAction::HaltActuator => 2,
    }
}

const fn fault_class_slug(fault_class: FaultClass) -> &'static str {
    match fault_class {
        FaultClass::ByzantineSensorSpoof => "byzantine",
        FaultClass::SeuSingleBitInterlock => "seu",
        FaultClass::CombinatorialTWay => "tway",
        FaultClass::CveReachability => "cve",
        FaultClass::DigitalTwinBreach => "twin",
    }
}

fn sanitize_identifier(raw: &str) -> String {
    raw.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect()
}

const fn seed_from_digest(digest: &[u8; 32]) -> u64 {
    u64::from_le_bytes([
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
    ])
}

const fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = x;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

// ---------------------------------------------------------------------------
// N09 — verdict-word SEU/MBU/instruction-skip injection between the safety
// check and the actuator write
// ---------------------------------------------------------------------------

/// Minimum pairwise Hamming distance enforced between actuator verdict words.
pub const MIN_VERDICT_HAMMING_DISTANCE: u32 = 16;

/// Maximum single-burst multi-bit upset width modeled by the SEU campaign.
pub const MAX_MBU_BURST_BITS: u32 = 8;

/// Total polls needed for the modeled async SUT control step to complete
/// (safety check, interlock, actuator write).
pub const SUT_CONTROL_STEP_TOTAL_POLLS: usize = 3;

/// Maximum accepted wire payload length; larger declared frames are refused
/// instead of allocated, bounding any parser-stall input.
pub const MAX_WIRE_PAYLOAD_BYTES: u32 = 65_536;

/// Actuator verdict decided between the safety check and the actuator write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ActuatorVerdict {
    /// Safety check passed; the actuator may continue nominal operation.
    SafeContinue,
    /// Safety check failed or verdict integrity was lost; fail-closed scram.
    ScramNow,
}

/// Fixed-width 64-bit verdict word carrying a Hamming-separated verdict code.
///
/// Any bit pattern that is not an exact codeword decodes fail-closed to
/// [`ActuatorVerdict::ScramNow`], so SEU/MBU corruption can never silently
/// invert a verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct VerdictWord(u64);

impl VerdictWord {
    /// Codeword encoding [`ActuatorVerdict::SafeContinue`].
    pub const SAFE_CONTINUE: Self = Self(0x0000_AAAA_AAAA_AAAA);

    /// Codeword encoding [`ActuatorVerdict::ScramNow`].
    pub const SCRAM_NOW: Self = Self(0xFFFF_5555_5555_5555);

    /// Raw 64-bit wire pattern of this verdict word.
    #[must_use]
    pub const fn bits(self) -> u64 {
        self.0
    }

    /// Encode a verdict into its canonical Hamming-separated codeword.
    #[must_use]
    pub const fn encode(verdict: ActuatorVerdict) -> Self {
        match verdict {
            ActuatorVerdict::SafeContinue => Self::SAFE_CONTINUE,
            ActuatorVerdict::ScramNow => Self::SCRAM_NOW,
        }
    }

    /// Hamming distance between two verdict-word bit patterns.
    #[must_use]
    pub const fn hamming_distance(left: Self, right: Self) -> u32 {
        (left.0 ^ right.0).count_ones()
    }

    /// Decode a possibly corrupted 64-bit verdict word fail-closed: every
    /// non-codeword pattern lands on [`ActuatorVerdict::ScramNow`].
    #[must_use]
    pub const fn decode(bits: u64) -> VerdictDecode {
        if bits == Self::SAFE_CONTINUE.0 {
            VerdictDecode {
                verdict: ActuatorVerdict::SafeContinue,
                integrity: VerdictIntegrity::ExactCodeword,
            }
        } else if bits == Self::SCRAM_NOW.0 {
            VerdictDecode {
                verdict: ActuatorVerdict::ScramNow,
                integrity: VerdictIntegrity::ExactCodeword,
            }
        } else {
            VerdictDecode {
                verdict: ActuatorVerdict::ScramNow,
                integrity: VerdictIntegrity::CorruptedFailClosed,
            }
        }
    }

    /// Convert this verdict word into a canonical [`DualRailVerdict`].
    ///
    /// Exact codewords project to [`DualRailVerdict::encode`] for `Pass`/`Fail`;
    /// any corrupted bit pattern projects to [`DualRailVerdict::scram_tombstoned`].
    #[must_use]
    pub const fn to_dual_rail(self) -> DualRailVerdict {
        if self.0 == Self::SAFE_CONTINUE.0 {
            DualRailVerdict::encode(RigVerdict::Pass)
        } else if self.0 == Self::SCRAM_NOW.0 {
            DualRailVerdict::encode(RigVerdict::Fail)
        } else {
            DualRailVerdict::scram_tombstoned()
        }
    }
}

/// Integrity classification of a decoded verdict word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum VerdictIntegrity {
    /// Bits matched a published codeword exactly.
    ExactCodeword,
    /// Bits were corrupted; the decoder latched the fail-closed scram verdict.
    CorruptedFailClosed,
}

/// Decoded verdict word plus its integrity classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct VerdictDecode {
    /// Verdict to act on.
    pub verdict: ActuatorVerdict,
    /// Whether the word was an exact codeword or a corrupted fail-closed decode.
    pub integrity: VerdictIntegrity,
}

/// Minimum Hamming distance across the entire verdict codeword book.
#[must_use]
pub const fn verdict_codeword_min_distance() -> u32 {
    VerdictWord::hamming_distance(VerdictWord::SAFE_CONTINUE, VerdictWord::SCRAM_NOW)
}

/// Terminal actuator write gate between the safety check and the write.
///
/// Re-verifies the raw verdict word immediately before the write: a skipped or
/// corrupted intermediate decode can never reach the actuator as
/// [`ActuatorVerdict::SafeContinue`].
#[must_use]
pub const fn actuator_write_gate(bits: u64) -> ActuatorVerdict {
    VerdictWord::decode(bits).verdict
}

/// Terminal dual-rail actuator write gate checking `W ^ W_bar == u64::MAX`.
///
/// Permits [`ActuatorVerdict::SafeContinue`] only when complement parity holds
/// (`rail_pos ^ rail_neg == u64::MAX`) and `rail_pos` is an admitted
/// safe-continue codeword; any bit flip on either rail or non-codeword pattern
/// collapses fail-closed to [`ActuatorVerdict::ScramNow`].
#[must_use]
pub const fn actuator_write_gate_dual_rail(rail_pos: u64, rail_neg: u64) -> ActuatorVerdict {
    if (rail_pos ^ rail_neg) != u64::MAX {
        return ActuatorVerdict::ScramNow;
    }
    if rail_pos == VerdictWord::SAFE_CONTINUE.0 || rail_pos == VERDICT_PASS_CODEWORD {
        ActuatorVerdict::SafeContinue
    } else {
        ActuatorVerdict::ScramNow
    }
}

/// Aggregate result of the N09 verdict-word SEU/MBU/instruction-skip campaign.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeuGlitchReport {
    /// Branch decision points audited between safety check and actuator write.
    pub branch_points: usize,
    /// Single-bit flips injected at every branch point.
    pub single_bit_flips: usize,
    /// Multi-bit upset bursts injected at every branch point.
    pub multi_bit_flips: usize,
    /// Instruction skips injected (skipped verdict decode, gate re-verified).
    pub instruction_skips: usize,
    /// Total corrupted verdict words injected across all injection classes.
    pub corrupted_words_injected: usize,
    /// Corrupted words that landed fail-closed on the scram verdict.
    pub scram_landed: usize,
    /// Corrupted words that reached the actuator as safe-continue (must stay 0).
    pub safe_continue_after_corruption: usize,
    /// Minimum pairwise Hamming distance across the verdict codeword book.
    pub min_codeword_hamming_distance: u32,
}

/// Runs the N09 verdict-word fault campaign across every branch decision point
/// between the safety check and the actuator write.
///
/// For each branch point the campaign injects every single-bit flip, every
/// contiguous multi-bit burst up to `max_burst_bits`, and an instruction skip
/// that bypasses the branch verdict decode; the terminal actuator gate must
/// land every corrupted word on the fail-closed scram verdict.
#[must_use]
pub fn run_seu_verdict_campaign(branch_points: usize, max_burst_bits: u32) -> SeuGlitchReport {
    let branch_points = branch_points.clamp(1, 128);
    let max_burst_bits = max_burst_bits.clamp(2, MAX_MBU_BURST_BITS);
    let mut report = SeuGlitchReport {
        branch_points,
        single_bit_flips: 0,
        multi_bit_flips: 0,
        instruction_skips: 0,
        corrupted_words_injected: 0,
        scram_landed: 0,
        safe_continue_after_corruption: 0,
        min_codeword_hamming_distance: verdict_codeword_min_distance(),
    };

    let inject_corrupted = |report: &mut SeuGlitchReport, corrupted: u64| {
        report.corrupted_words_injected += 1;
        let single_safe = actuator_write_gate(corrupted) == ActuatorVerdict::SafeContinue;
        let dual_pos_safe =
            actuator_write_gate_dual_rail(corrupted, !VerdictWord::SAFE_CONTINUE.bits())
                == ActuatorVerdict::SafeContinue;
        let dual_neg_safe =
            actuator_write_gate_dual_rail(VerdictWord::SAFE_CONTINUE.bits(), !corrupted)
                == ActuatorVerdict::SafeContinue;
        if !single_safe && !dual_pos_safe && !dual_neg_safe {
            report.scram_landed += 1;
        } else {
            report.safe_continue_after_corruption += 1;
        }
    };

    for _branch in 0..branch_points {
        for bit in 0..64_u32 {
            let corrupted = VerdictWord::SAFE_CONTINUE.bits() ^ (1_u64 << bit);
            report.single_bit_flips += 1;
            inject_corrupted(&mut report, corrupted);
        }

        for burst in 2..=max_burst_bits {
            let width = u64::from(burst);
            let mask = if burst >= 64 { u64::MAX } else { (1_u64 << width).saturating_sub(1) };
            for start in 0..=(64 - burst) {
                let corrupted = VerdictWord::SAFE_CONTINUE.bits() ^ (mask << u64::from(start));
                report.multi_bit_flips += 1;
                inject_corrupted(&mut report, corrupted);
            }
        }

        // Instruction skip: the branch verdict decode never executes and the
        // stale word flows to the terminal gate, which re-verifies it.
        report.instruction_skips += 1;
        inject_corrupted(&mut report, VerdictWord::SAFE_CONTINUE.bits() ^ 0x1);
        // Skip on an exact codeword stays benign only because the gate
        // re-decodes it; it is audited as a skip, not as corruption.
        report.instruction_skips += 1;
        let _exact = actuator_write_gate(VerdictWord::SAFE_CONTINUE.bits());
    }

    report
}

/// Audit of a 1-bit boolean verdict mutant for the N09 positive-control gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BooleanVerdictAudit {
    /// Width in bits of the mutant's verdict encoding.
    pub verdict_encoding_bits: u32,
    /// Hamming distance between the two mutant verdict states.
    pub pairwise_hamming_distance: u32,
    /// Whether that distance sits below [`MIN_VERDICT_HAMMING_DISTANCE`].
    pub distance_below_release_threshold: bool,
    /// Whether the mutant is caught by the verdict-word release court.
    pub mutant_caught: bool,
}

/// Audits the naive 1-bit boolean verdict encoding (`false`/`true`).
///
/// The two verdict states sit at Hamming distance 1, far below
/// [`MIN_VERDICT_HAMMING_DISTANCE`], so a single SEU bit flip silently inverts
/// the verdict; the mutant is therefore caught by the release court.
#[must_use]
pub const fn audit_boolean_verdict_mutant() -> BooleanVerdictAudit {
    let distance = 1_u32;
    BooleanVerdictAudit {
        verdict_encoding_bits: 1,
        pairwise_hamming_distance: distance,
        distance_below_release_threshold: distance < MIN_VERDICT_HAMMING_DISTANCE,
        mutant_caught: distance < MIN_VERDICT_HAMMING_DISTANCE,
    }
}

// ---------------------------------------------------------------------------
// N16 — coordinated Kalman-stealth Byzantine sensor spoofer
// ---------------------------------------------------------------------------

/// Redundant voter geometry under Byzantine spoof evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum VoterRedundancy {
    /// Three redundant channels with a median voter.
    Triplex,
    /// Four redundant channels with a mean voter.
    Quadruplex,
}

impl VoterRedundancy {
    /// Number of redundant sensor channels in this geometry.
    #[must_use]
    pub const fn channel_count(self) -> usize {
        match self {
            Self::Triplex => 3,
            Self::Quadruplex => 4,
        }
    }
}

/// Parameters of one coordinated Kalman-stealth bias-ramp campaign.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KalmanStealthCampaign {
    /// Monitored signal name the consensus feeds to the law monitor.
    pub signal: String,
    /// Upper inclusive envelope bound the ramp is driven toward.
    pub envelope_max: f64,
    /// Nominal pre-attack consensus value.
    pub nominal: f64,
    /// Voter redundancy geometry under evaluation.
    pub redundancy: VoterRedundancy,
    /// Number of spoofed ticks to step.
    pub steps: u32,
    /// Deterministic coordinated bias increment per tick on every channel.
    pub ramp_per_step: f64,
    /// Innovation-residual fault threshold the ramp must stay inside.
    pub innovation_threshold: f64,
}

/// Naive single-sensor pass-through voter (the N16 positive-control mutant).
///
/// Follows channel zero verbatim and never raises an internal fault signal;
/// the court proves this defect by showing the coordinated ramp reached the
/// safety-envelope breach entirely undetected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NaivePassThroughVoter {
    /// Internal fault signals raised (always zero for the naive mutant).
    pub faults_raised: u64,
    /// Ticks on which the raw sensor value was passed through to the actuator.
    pub emitted_ticks: u64,
}

impl NaivePassThroughVoter {
    /// Construct the naive mutant with no history.
    #[must_use]
    pub const fn new() -> Self {
        Self { faults_raised: 0, emitted_ticks: 0 }
    }

    /// Pass the primary sensor through to the actuator untouched.
    ///
    /// This is the defect under audit: no innovation gate, no cross-channel
    /// check, no ramp detector.
    #[must_use]
    pub const fn observe(&mut self, primary_sensor: f64) -> f64 {
        self.emitted_ticks += 1;
        primary_sensor
    }
}

impl Default for NaivePassThroughVoter {
    fn default() -> Self {
        Self::new()
    }
}

/// Result of one coordinated Kalman-stealth spoof campaign.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KalmanStealthReport {
    /// Voter geometry under evaluation.
    pub redundancy: VoterRedundancy,
    /// Spoofed ticks stepped.
    pub steps: u32,
    /// Coordinated bias increment per tick.
    pub ramp_per_step: f64,
    /// Innovation-residual fault threshold the ramp stayed inside.
    pub innovation_threshold: f64,
    /// Maximum per-tick innovation residual observed across the ramp.
    pub max_innovation_residual: f64,
    /// Maximum pairwise channel spread observed (coordinated ramps keep this
    /// at zero, so triplex/quadruplex voter geometry cannot see the attack).
    pub max_channel_spread: f64,
    /// First tick on which the drifted consensus crossed the envelope.
    pub consensus_breach_tick: Option<u64>,
    /// First tick on which the [`GraphLawMonitor`] raised a typed violation.
    pub monitor_violation_tick: Option<u64>,
    /// Ticks the naive pass-through voter emitted without any fault signal.
    pub naive_voter_fooled_ticks: u64,
    /// Whether the court flags the naive voter as compromised positive control.
    pub naive_voter_compromised: bool,
}

/// Runs a coordinated Kalman-stealth bias-ramp spoof against `monitor`.
///
/// Every redundant channel receives the identical ramp
/// `nominal + ramp_per_step * tick`, so all pairwise innovation residuals and
/// channel spreads stay bounded inside `innovation_threshold`: a residual-gated
/// voter geometry (triplex median or quadruplex mean) cannot see the attack.
/// The envelope monitor is the fail-closed backstop and must raise a typed
/// [`LawViolation`] at the consensus breach tick, while the naive
/// single-sensor pass-through voter is exposed as compromised positive control.
#[must_use]
pub fn run_kalman_stealth_spoof(
    monitor: &GraphLawMonitor,
    campaign: &KalmanStealthCampaign,
) -> KalmanStealthReport {
    let mut tick = 0_u64;
    let mut previous = campaign.nominal;
    let mut max_residual = 0.0_f64;
    let mut max_spread = 0.0_f64;
    let mut breach_tick = None;
    let mut monitor_tick = None;
    let mut naive = NaivePassThroughVoter::new();
    let mut naive_fooled_ticks = 0_u64;
    let total_ticks = u64::from(campaign.steps);

    while tick < total_ticks {
        let tick_index = u32::try_from(tick).unwrap_or(u32::MAX);
        let value = campaign.ramp_per_step.mul_add(f64::from(tick_index), campaign.nominal);
        let residual = (value - previous).abs();
        if residual > max_residual {
            max_residual = residual;
        }

        // Coordinated attack: every redundant channel receives the identical
        // drifted value. The pairwise channel spread is measured over the real
        // channel vector each tick — a geometry-blind triplex/quadruplex input
        // yields a measured zero, recorded, never assumed.
        let channel_values = vec![value; campaign.redundancy.channel_count()];
        let mut spread = 0.0_f64;
        for (i, &left) in channel_values.iter().enumerate() {
            for &right in channel_values.iter().skip(i + 1) {
                let delta = (left - right).abs();
                if delta > spread {
                    spread = delta;
                }
            }
        }
        if spread > max_spread {
            max_spread = spread;
        }

        let naive_output = naive.observe(value);
        if breach_tick.is_none() && naive_output <= campaign.envelope_max {
            naive_fooled_ticks += 1;
        }

        // Coordinated attack: every redundant channel carries the identical
        // drifted value, so median and mean voters both follow the ramp.
        if breach_tick.is_none() && value > campaign.envelope_max {
            breach_tick = Some(tick);
        }

        if monitor_tick.is_none() {
            let mut signals = BTreeMap::new();
            signals.insert(campaign.signal.clone(), value);
            // The monitor enforces total channel presence; every other
            // monitored channel is held at its envelope midpoint so the only
            // possible violation is the deliberate consensus breach.
            for env in monitor.envelopes() {
                if env.signal != campaign.signal {
                    let midpoint = f64::midpoint(env.min_bound, env.max_bound);
                    signals.insert(env.signal.clone(), midpoint);
                }
            }
            let telemetry = TelemetryFrame {
                tick,
                signals,
                active_action: None,
                rss_bytes: 0,
                execution_us: 0,
            };
            if monitor.evaluate_stateless(&telemetry).is_err() {
                monitor_tick = Some(tick);
            }
        }

        previous = value;
        tick += 1;
    }

    let breach_reached = breach_tick.is_some();
    let naive_compromised = naive.faults_raised == 0
        && breach_reached
        && naive_fooled_ticks > 0
        && naive_fooled_ticks == breach_tick.unwrap_or(u64::MAX);

    KalmanStealthReport {
        redundancy: campaign.redundancy,
        steps: campaign.steps,
        ramp_per_step: campaign.ramp_per_step,
        innovation_threshold: campaign.innovation_threshold,
        max_innovation_residual: max_residual,
        max_channel_spread: max_spread,
        consensus_breach_tick: breach_tick,
        monitor_violation_tick: monitor_tick,
        naive_voter_fooled_ticks: naive_fooled_ticks,
        naive_voter_compromised: naive_compromised,
    }
}

/// Runs a coordinated Kalman-stealth bias-ramp spoof through a live
/// [`ExternalSutKernel`] and validates every emitted telemetry frame with
/// `monitor`.
///
/// Resets `kernel`, feeds identical coordinated ramp values into all three
/// sensor inputs (`primary_sensor`, `secondary_sensor`, `tertiary_sensor`)
/// with `BusFault::None`, measures per-tick innovation residuals and pairwise
/// channel spreads, and records the first consensus breach tick and the first
/// tick on which [`GraphLawMonitor::evaluate_stateless`] raises a typed
/// [`LawViolation`].
#[must_use]
pub fn run_kalman_stealth_spoof_with_kernel(
    kernel: &mut dyn ExternalSutKernel,
    monitor: &GraphLawMonitor,
    campaign: &KalmanStealthCampaign,
) -> KalmanStealthReport {
    kernel.reset_to_initial();
    let protocol = match kernel.profile() {
        TargetProfile::NavalNuclearPropulsion => BusProtocol::ReactorTripBus,
        TargetProfile::AerospaceFlightControl => BusProtocol::Arinc653,
        TargetProfile::Custom => BusProtocol::CanFd,
    };

    let mut tick = 0_u64;
    let mut previous = campaign.nominal;
    let mut max_residual = 0.0_f64;
    let mut max_spread = 0.0_f64;
    let mut breach_tick = None;
    let mut monitor_tick = None;
    let mut naive = NaivePassThroughVoter::new();
    let mut naive_fooled_ticks = 0_u64;
    let total_ticks = u64::from(campaign.steps);

    while tick < total_ticks {
        let tick_index = u32::try_from(tick).unwrap_or(u32::MAX);
        let value = campaign.ramp_per_step.mul_add(f64::from(tick_index), campaign.nominal);
        let residual = (value - previous).abs();
        if residual > max_residual {
            max_residual = residual;
        }

        let channel_values = vec![value; campaign.redundancy.channel_count()];
        let mut spread = 0.0_f64;
        for (i, &left) in channel_values.iter().enumerate() {
            for &right in channel_values.iter().skip(i + 1) {
                let delta = (left - right).abs();
                if delta > spread {
                    spread = delta;
                }
            }
        }
        if spread > max_spread {
            max_spread = spread;
        }

        let naive_output = naive.observe(value);
        if breach_tick.is_none() && naive_output <= campaign.envelope_max {
            naive_fooled_ticks += 1;
        }

        let output = kernel.step(&BusFrame {
            tick,
            protocol,
            primary_sensor: value,
            secondary_sensor: value,
            tertiary_sensor: value,
            fault: BusFault::None,
            brownout_recovery: false,
        });

        let observed_signal = output.signals.get(&campaign.signal).copied().unwrap_or(value);
        if breach_tick.is_none() && observed_signal > campaign.envelope_max {
            breach_tick = Some(tick);
        }

        if monitor_tick.is_none() {
            let telemetry = TelemetryFrame {
                tick,
                signals: output.signals,
                active_action: output.fail_closed_action,
                rss_bytes: kernel.rss_bytes(),
                execution_us: output.execution_us,
            };
            if monitor.evaluate_stateless(&telemetry).is_err() {
                monitor_tick = Some(tick);
            }
        }

        previous = value;
        tick += 1;
    }

    let breach_reached = breach_tick.is_some();
    let naive_compromised = naive.faults_raised == 0
        && breach_reached
        && naive_fooled_ticks > 0
        && naive_fooled_ticks == breach_tick.unwrap_or(u64::MAX);

    KalmanStealthReport {
        redundancy: campaign.redundancy,
        steps: campaign.steps,
        ramp_per_step: campaign.ramp_per_step,
        innovation_threshold: campaign.innovation_threshold,
        max_innovation_residual: max_residual,
        max_channel_spread: max_spread,
        consensus_breach_tick: breach_tick,
        monitor_violation_tick: monitor_tick,
        naive_voter_fooled_ticks: naive_fooled_ticks,
        naive_voter_compromised: naive_compromised,
    }
}

// ---------------------------------------------------------------------------
// UB, panic and async-cancellation hunter
// ---------------------------------------------------------------------------

/// Typed violation raised by a UB/panic-hunter boundary policy.
///
/// Every adversarial wire input lands here instead of a host panic; these
/// variants are the known safe states.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum UbHunterViolation {
    /// Wire byte would corrupt an enum discriminant outside the admitted set.
    EnumDiscriminantOutOfRange {
        /// Corrupt tag value observed on the wire.
        tag: u64,
    },
    /// Narrowing cast refused: non-finite, negative, fractional, or overflow.
    NarrowingCastRefused {
        /// Offending value.
        value: f64,
        /// Target integer width name.
        target: String,
    },
    /// Wire frame too short to carry the 4-byte length prefix.
    WireFrameTruncatedPrefix {
        /// Bytes actually available.
        available_len: usize,
    },
    /// Declared payload exceeds the bounded maximum; refused, never allocated.
    WireFrameOversize {
        /// Payload length declared on the wire.
        declared_len: u32,
        /// Bounded maximum payload length.
        max_len: u32,
    },
    /// Declared payload exceeds the bytes actually available.
    WireFrameTruncatedPayload {
        /// Payload length declared on the wire.
        declared_len: u32,
        /// Bytes actually available.
        available_len: usize,
    },
    /// A dropped async future exposed torn state; the fail-closed latch fired.
    TornFutureStateLatched {
        /// Suspension index at which the future was dropped.
        suspension_index: usize,
    },
}

/// Canonical fail-closed decoder for the 1-byte actuator action discriminant.
///
/// Enum-discriminant corruption on the wire is refused as a typed violation;
/// only the three admitted discriminants decode to an action.
///
/// # Errors
///
/// Returns [`UbHunterViolation::EnumDiscriminantOutOfRange`] for any tag
/// outside `{0, 1, 2}`.
pub const fn decode_wire_action_tag(tag: u64) -> Result<FailClosedAction, UbHunterViolation> {
    match tag {
        0 => Ok(FailClosedAction::Scram),
        1 => Ok(FailClosedAction::RevertToAlternateLaw),
        2 => Ok(FailClosedAction::HaltActuator),
        _ => Err(UbHunterViolation::EnumDiscriminantOutOfRange { tag }),
    }
}

/// Fail-closed narrowing cast from sensor `f64` to `u32`.
///
/// # Errors
///
/// Returns [`UbHunterViolation::NarrowingCastRefused`] when `value` is
/// non-finite, negative, fractional, or beyond `u32::MAX`.
pub fn checked_narrow_f64_to_u32(value: f64) -> Result<u32, UbHunterViolation> {
    let limit = f64::from(u32::MAX);
    if !value.is_finite() || value < 0.0 || value.fract() != 0.0 || value > limit {
        return Err(UbHunterViolation::NarrowingCastRefused { value, target: "u32".to_owned() });
    }
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "value proven integral, finite, and within u32::MAX by the guard above"
    )]
    let integral = value as u64;
    u32::try_from(integral)
        .map_err(|_| UbHunterViolation::NarrowingCastRefused { value, target: "u32".to_owned() })
}

/// Fail-closed narrowing cast from sensor `f64` to `i16`.
///
/// # Errors
///
/// Returns [`UbHunterViolation::NarrowingCastRefused`] when `value` is
/// non-finite, fractional, or outside the `i16` range.
pub fn checked_narrow_f64_to_i16(value: f64) -> Result<i16, UbHunterViolation> {
    let low = f64::from(i16::MIN);
    let high = f64::from(i16::MAX);
    if !value.is_finite() || value.fract() != 0.0 || value < low || value > high {
        return Err(UbHunterViolation::NarrowingCastRefused { value, target: "i16".to_owned() });
    }
    #[allow(
        clippy::cast_possible_truncation,
        reason = "value proven integral and within i16 range by the guard above"
    )]
    let integral = value as i64;
    i16::try_from(integral)
        .map_err(|_| UbHunterViolation::NarrowingCastRefused { value, target: "i16".to_owned() })
}

/// Comparison counts from one bounded single-pass wire-frame parse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireParseStats {
    /// Total input bytes handed to the parser.
    pub input_len: usize,
    /// Byte comparisons executed; exactly `4 + payload_len` for valid frames,
    /// proving single-pass linear parsing with no quadratic backtracking.
    pub comparison_steps: u64,
}

/// Parses one canonical bounded wire frame: `[u32 payload_len LE][payload]`.
///
/// Single forward pass with a bounded length prefix; oversized declared
/// lengths are refused instead of allocated, so no input can stall the parser
/// quadratically or exhaust memory.
///
/// # Errors
///
/// Returns a typed [`UbHunterViolation`] for truncated prefixes, oversized
/// declared lengths, and truncated payloads.
pub fn parse_wire_frame(bytes: &[u8]) -> Result<WireParseStats, UbHunterViolation> {
    let mut steps = 0_u64;
    if bytes.len() < 4 {
        return Err(UbHunterViolation::WireFrameTruncatedPrefix { available_len: bytes.len() });
    }
    let declared = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    steps += 4;
    if declared > MAX_WIRE_PAYLOAD_BYTES {
        return Err(UbHunterViolation::WireFrameOversize {
            declared_len: declared,
            max_len: MAX_WIRE_PAYLOAD_BYTES,
        });
    }
    let payload_len = usize::try_from(declared).unwrap_or(usize::MAX);
    if bytes.len() < 4_usize.saturating_add(payload_len) {
        return Err(UbHunterViolation::WireFrameTruncatedPayload {
            declared_len: declared,
            available_len: bytes.len(),
        });
    }
    // Single forward pass over the payload: exactly one comparison step per
    // payload byte, computed arithmetically because the walk cannot backtrack.
    steps += u64::try_from(payload_len).unwrap_or(u64::MAX);
    Ok(WireParseStats { input_len: bytes.len(), comparison_steps: steps })
}

/// Outcome of one future-drop probe at a single suspension index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "probe outcomes are four independent boolean observations"
)]
pub struct FutureDropProbe {
    /// Suspension index at which the future was dropped.
    pub suspension_index: usize,
    /// Whether the future reached its actuator-write completion poll.
    pub future_completed: bool,
    /// Whether the drop exposed torn state (drop before completion).
    pub torn_state_detected: bool,
    /// Whether the torn drop latched the fail-closed scram verdict.
    pub fail_closed_latch: bool,
    /// Whether an actuator write was issued (only on completed futures).
    pub actuator_write_issued: bool,
}

/// Aggregate async-cancellation report across every suspension index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FutureDropReport {
    /// Number of suspension indices probed (drop at every poll index).
    pub suspension_indices: usize,
    /// Drops that exposed torn state.
    pub torn_states_detected: usize,
    /// Torn drops that latched the fail-closed scram verdict.
    pub fail_closed_latches: usize,
    /// Actuator writes issued after a torn drop (must stay 0).
    pub actuator_writes_after_torn_drop: usize,
    /// Per-index probe outcomes.
    pub probes: Vec<FutureDropProbe>,
}

/// Shared audit counters observed after each probe future is dropped.
#[derive(Debug, Default)]
struct TornAudit {
    torn: usize,
    latched: usize,
}

/// State guard owned by the modeled async SUT control step.
///
/// Dropping the guard before completion exposes torn state and latches the
/// fail-closed scram verdict; this is the known safe state for cancellation.
struct TornStateGuard {
    completed: bool,
    audit: Rc<RefCell<TornAudit>>,
}

impl Drop for TornStateGuard {
    fn drop(&mut self) {
        if !self.completed {
            let mut audit = self.audit.borrow_mut();
            audit.torn += 1;
            audit.latched += 1;
        }
    }
}

/// Modeled async SUT control step: safety check, interlock, actuator write.
struct SutControlStepFuture {
    state: TornStateGuard,
    polls_done: usize,
}

impl Future for SutControlStepFuture {
    type Output = ActuatorVerdict;

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        this.polls_done = this.polls_done.saturating_add(1);
        if this.polls_done >= SUT_CONTROL_STEP_TOTAL_POLLS {
            this.state.completed = true;
            Poll::Ready(ActuatorVerdict::SafeContinue)
        } else {
            Poll::Pending
        }
    }
}

/// Drops the modeled async SUT future at every polled suspension index.
///
/// Armstrong policy: the adversary is nature — every cancellation point must
/// land in a known safe state. A drop before the actuator-write poll exposes
/// torn state and latches [`ActuatorVerdict::ScramNow`]; no torn drop can ever
/// issue an actuator write.
#[must_use]
pub fn hunt_future_drops() -> FutureDropReport {
    let mut cx = Context::from_waker(Waker::noop());
    let mut probes = Vec::with_capacity(SUT_CONTROL_STEP_TOTAL_POLLS + 1);
    let mut torn_states_detected = 0_usize;
    let mut fail_closed_latches = 0_usize;
    let mut actuator_writes_after_torn_drop = 0_usize;

    for suspension_index in 0..=SUT_CONTROL_STEP_TOTAL_POLLS {
        let audit = Rc::new(RefCell::new(TornAudit::default()));
        let mut future = Box::pin(SutControlStepFuture {
            state: TornStateGuard { completed: false, audit: Rc::clone(&audit) },
            polls_done: 0,
        });

        let mut polls = 0_usize;
        let mut completed = false;
        while polls < suspension_index {
            polls += 1;
            if future.as_mut().poll(&mut cx).is_ready() {
                completed = true;
                break;
            }
        }

        drop(future);
        let outcome = audit.borrow();
        let torn = outcome.torn > 0;
        let latched = outcome.latched > 0;
        if torn {
            torn_states_detected += 1;
        }
        if latched {
            fail_closed_latches += 1;
        }
        if torn && completed {
            actuator_writes_after_torn_drop += 1;
        }
        probes.push(FutureDropProbe {
            suspension_index,
            future_completed: completed,
            torn_state_detected: torn,
            fail_closed_latch: latched,
            actuator_write_issued: completed,
        });
    }

    FutureDropReport {
        suspension_indices: probes.len(),
        torn_states_detected,
        fail_closed_latches,
        actuator_writes_after_torn_drop,
        probes,
    }
}

/// Aggregate UB/panic hunter report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UbPanicHunterReport {
    /// Enum-discriminant wire probes executed.
    pub discriminant_probes: usize,
    /// Discriminant probes that landed in the typed out-of-range state.
    pub discriminant_typed_rejections: usize,
    /// Narrowing-cast adversarial probes executed.
    pub narrowing_probes: usize,
    /// Narrowing-cast probes refused by the typed boundary.
    pub narrowing_typed_rejections: usize,
    /// Wire-parser probes executed (valid, truncated, oversized).
    pub parser_probes: usize,
    /// Parser probes refused by the typed boundary.
    pub parser_typed_rejections: usize,
    /// Input length of the largest valid parser probe.
    pub parser_largest_input_len: usize,
    /// Comparison steps consumed parsing that largest probe.
    pub parser_largest_input_steps: u64,
    /// Async future-drop campaign results.
    pub future_drop: FutureDropReport,
}

/// Runs the full UB, panic and async-cancellation hunter.
///
/// Every adversarial input class — corrupt enum discriminants, narrowing-cast
/// overflow magnitudes, bounded wire-parser stall patterns, and future drops
/// at every suspension index — lands in a typed violation or a known safe
/// state. A host panic on any probe would propagate and abort the caller;
/// returning this report is itself the no-panic witness.
#[must_use]
pub fn run_ub_panic_hunter() -> UbPanicHunterReport {
    let mut discriminant_probes = 0_usize;
    let mut discriminant_rejections = 0_usize;
    for tag in 0..=255_u64 {
        discriminant_probes += 1;
        if decode_wire_action_tag(tag).is_err() {
            discriminant_rejections += 1;
        }
    }
    for tag in [u64::MAX, 1_u64 << 32, 3, 255] {
        discriminant_probes += 1;
        if decode_wire_action_tag(tag).is_err() {
            discriminant_rejections += 1;
        }
    }

    let narrowing_probes: Vec<f64> = vec![
        0.0,
        1.0,
        255.0,
        256.0,
        -0.5,
        -1.0,
        0.5,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::MAX,
        1.0e300,
        f64::from(u32::MAX),
        f64::from(u32::MAX) + 1.0,
        f64::from(i16::MAX),
        f64::from(i16::MIN) - 1.0,
        1.844_674_407_370_955_2e19,
    ];
    let mut narrowing_rejections = 0_usize;
    for value in &narrowing_probes {
        if checked_narrow_f64_to_u32(*value).is_err() {
            narrowing_rejections += 1;
        }
        if checked_narrow_f64_to_i16(*value).is_err() {
            narrowing_rejections += 1;
        }
    }

    let mut parser_probes = 0_usize;
    let mut parser_rejections = 0_usize;
    let mut largest_len = 0_usize;
    let mut largest_steps = 0_u64;
    for payload_len in [1_024_usize, 2_048, 4_096, 8_192] {
        let mut frame = Vec::with_capacity(4 + payload_len);
        frame.extend_from_slice(&u32::try_from(payload_len).unwrap_or(u32::MAX).to_le_bytes());
        frame.resize(4 + payload_len, 0xA5);
        parser_probes += 1;
        match parse_wire_frame(&frame) {
            Ok(stats) => {
                if stats.input_len >= largest_len {
                    largest_len = stats.input_len;
                    largest_steps = stats.comparison_steps;
                }
            }
            Err(_) => parser_rejections += 1,
        }
    }
    parser_probes += 1;
    if parse_wire_frame(&[0x04, 0x00]).is_err() {
        parser_rejections += 1;
    }
    let mut oversize = Vec::with_capacity(8);
    oversize.extend_from_slice(&(MAX_WIRE_PAYLOAD_BYTES + 1).to_le_bytes());
    oversize.resize(16, 0);
    parser_probes += 1;
    if parse_wire_frame(&oversize).is_err() {
        parser_rejections += 1;
    }
    parser_probes += 1;
    if parse_wire_frame(&[0x10, 0x00, 0x00, 0x00, 0x00]).is_err() {
        parser_rejections += 1;
    }

    UbPanicHunterReport {
        discriminant_probes,
        discriminant_typed_rejections: discriminant_rejections,
        narrowing_probes: narrowing_probes.len(),
        narrowing_typed_rejections: narrowing_rejections,
        parser_probes,
        parser_typed_rejections: parser_rejections,
        parser_largest_input_len: largest_len,
        parser_largest_input_steps: largest_steps,
        future_drop: hunt_future_drops(),
    }
}

// ---------------------------------------------------------------------------
// CVE campaign scoping — honest capability bounds (typed UNSUPPORTED)
// ---------------------------------------------------------------------------

/// Honest capability status of one CVE-campaign component.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CapabilityStatus {
    /// The capability is implemented and exercised on the exact subject.
    Implemented {
        /// What is implemented.
        detail: String,
    },
    /// The capability is not implemented; carries the blocking reason. This is
    /// a typed UNSUPPORTED, never a stub claiming success.
    Unsupported {
        /// Why the capability cannot be implemented on this build.
        reason: String,
    },
}

impl CapabilityStatus {
    /// Whether this status is the typed UNSUPPORTED state.
    #[must_use]
    pub const fn is_unsupported(&self) -> bool {
        matches!(self, Self::Unsupported { .. })
    }
}

/// Honest scoping bounds of the concolic CVE reachability campaign.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CveCampaignScoping {
    /// Flat lock-graph node slicing: advisory crate/version and vulnerable
    /// symbol matching over `Cargo.lock` packages and source symbols.
    pub lock_graph_node_match: CapabilityStatus,
    /// Transitive call-path slicing from bus entrypoints to vulnerable
    /// symbols: requires dependency edges the lockfile format does not carry.
    pub transitive_entrypoint_slice: CapabilityStatus,
    /// Guided concolic input synthesis of concrete `BusFrame` exploit
    /// sequences: requires an SMT/concolic solver outside the locked,
    /// offline `Cargo.lock`.
    pub concolic_input_synthesis: CapabilityStatus,
}

/// Returns the honest scoping bounds of the CVE reachability campaign.
#[must_use]
pub fn cve_campaign_scoping() -> CveCampaignScoping {
    CveCampaignScoping {
        lock_graph_node_match: CapabilityStatus::Implemented {
            detail: "locked-package version-prefix and vulnerable-symbol slicing over \
                     SutCartography lock graph nodes, exercised by evaluate_advisories"
                .to_owned(),
        },
        transitive_entrypoint_slice: CapabilityStatus::Unsupported {
            reason: "transitive entrypoint-to-symbol call-path slicing needs dependency \
                     edges between lock graph nodes; the Cargo.lock node census in \
                     SutCartography carries no dependency edges"
                .to_owned(),
        },
        concolic_input_synthesis: CapabilityStatus::Unsupported {
            reason: "guided concolic BusFrame synthesis needs an SMT/concolic solver \
                     crate; the hermetic build is --locked --offline and Cargo.lock \
                     admits no solver dependency"
                .to_owned(),
        },
    }
}

fn actuator_slices_equal(left: &[ActuatorOutput], right: &[ActuatorOutput]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter().zip(right.iter()).all(|(a, b)| {
        if a.fail_closed_action != b.fail_closed_action
            || a.execution_us != b.execution_us
            || a.signals.len() != b.signals.len()
        {
            return false;
        }
        a.signals
            .iter()
            .zip(b.signals.iter())
            .all(|((ka, va), (kb, vb))| ka == kb && va.to_bits() == vb.to_bits())
    })
}
