#![cfg(feature = "rig-compiler")]
//! Fail-closed runtime boundary monitors and deterministic rig-plan lithography.
//!
//! This module compiles admitted [`AdmittedManifest`] specifications into:
//! - [`GraphLawMonitor`], a deterministic runtime monitor enforcing WCET budgets,
//!   zero-RSS-drift invariants, finite IEEE-754 signal values, and safety
//!   envelopes with fail-closed action requirements, guarded by a weaklink
//!   exclusion fuse that latches irreversibly into `SCRAM_TOMBSTONED`;
//! - [`RigPlan`], a canonical BLAKE3-committed projection produced by
//!   [`compile_rig_plan`] and verified for byte-identical determinism by
//!   [`verify_deterministic_lithography`].
//!
//! The monitor holds no ambient state: no wall clocks, no environment reads,
//! and no static or thread-local globals. Every verdict is a pure function of
//! the compiled manifest policy and the frames explicitly supplied to it.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::rig_compiler::cartographer::SutCartography;
use crate::rig_compiler::error::{DualRailVerdict, RigError, RigVerdict};
use crate::rig_compiler::manifest::{
    validate_profile_channel_closure, AdmittedManifest, AssuranceStandard, BusProtocol,
    FailClosedAction, SafetyEnvelope, SutArtifactKind, TargetProfile,
};
use crate::rig_compiler::voter::codebook::{exclude_total, WeakLinkSignals};

/// Single-tick telemetry observation produced by a system under test.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TelemetryFrame {
    /// Monotonic simulation or hardware tick index.
    pub tick: u64,
    /// Observed resident set size (RSS) in bytes.
    pub rss_bytes: u64,
    /// Observed execution duration for this tick in microseconds.
    pub execution_us: u64,
    /// Active fail-closed action emitted on this tick, if any.
    #[serde(default)]
    pub active_action: Option<FailClosedAction>,
    /// Measured signal values keyed by canonical signal name.
    pub signals: BTreeMap<String, f64>,
}

/// Fail-closed violation recorded when a [`TelemetryFrame`] breaches a law.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LawViolation {
    /// Tick index on which the violation occurred.
    pub tick: u64,
    /// Identifier of the breached safety envelope or contract law.
    pub envelope_id: String,
    /// Signal or resource metric name associated with the violation.
    pub signal: String,
    /// Observed numeric value that triggered the violation.
    pub observed: f64,
    /// Lower inclusive bound permitted by the law.
    pub min_bound: f64,
    /// Upper inclusive bound permitted by the law.
    pub max_bound: f64,
    /// Fail-closed action mandated when the envelope is breached.
    pub required_action: FailClosedAction,
    /// Human- and machine-readable reason describing the violated invariant.
    pub reason: String,
    /// Fail-closed action actually observed on the frame, if any.
    #[serde(default)]
    pub observed_action: Option<FailClosedAction>,
}

/// Canonical Plane 4 violation class in total precedence order.
///
/// Variants are declared in ASCENDING-precedence order so the derived [`Ord`]
/// implementation ranks a higher-precedence class as strictly greater:
/// `WeaklinkMemoryIntegrity > WcetCeiling > NonFiniteSignal >
/// MissingChannel > SafetyEnvelopeBreach`. Comparing any two classes with
/// `Ord` therefore reproduces the spec's total deterministic priority order
/// and guarantees identical refusal labels across all platforms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LawClass {
    /// Declared channel breached its safety envelope without the mandated
    /// fail-closed action asserted on the same tick.
    SafetyEnvelopeBreach,
    /// Declared channel absent from the frame (`sh:minCount 1` failure).
    MissingChannel,
    /// Declared channel carried a non-finite IEEE-754 value (`NaN`/`+-Inf`).
    NonFiniteSignal,
    /// Instruction-fuel WCET ceiling exceeded (`ssn-system:Latency` budget).
    WcetCeiling,
    /// Weaklink environmental fuse: guard canaries, monotonic clock
    /// non-regression, control-flow signature, static policy digest, and the
    /// zero-RSS-drift memory invariant. Absorbing zero on trip.
    WeaklinkMemoryIntegrity,
}

/// Ontological range class of a violated law, aligned with the public
/// `SSN-System` / `SHACL` graphlaw ontology (`ontology/public/30-graphlaw.ttl`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RangeClass {
    /// Physical operating bounds of a controlled plant property
    /// (`ssn-system:OperatingRange`), enforced together with an
    /// `odrl:Duty`-modeled `airo:RiskControl` fail-closed action.
    OperatingRange,
    /// Non-negotiable platform survival ceiling (`ssn-system:SurvivalRange`):
    /// instruction-fuel WCET (`ssn-system:Latency`) and zero resident-memory
    /// drift (`ssn-system:Drift`).
    SurvivalRange,
    /// Channel-presence/datatype law (`sh:minCount 1`, `sh:maxCount 1`,
    /// finite numeric datatype): a declared signal is absent or non-finite.
    ChannelPresence,
}

impl LawViolation {
    /// Return the canonical [`LawClass`] of this violation.
    ///
    /// The class is derived from the stable `envelope_id` / `reason` contract
    /// so the total precedence order stays observable on every violation
    /// without breaking existing construction sites.
    #[must_use]
    pub fn class(&self) -> LawClass {
        match self.envelope_id.as_str() {
            "zero_rss_drift" | "weaklink_fuse" => LawClass::WeaklinkMemoryIntegrity,
            "wcet_budget" => LawClass::WcetCeiling,
            _ => match self.reason.as_str() {
                "non-finite NaN/Inf signal" => LawClass::NonFiniteSignal,
                "missing required safety envelope telemetry channel" => LawClass::MissingChannel,
                _ => LawClass::SafetyEnvelopeBreach,
            },
        }
    }

    /// Return the ontological [`RangeClass`] of this violation.
    #[must_use]
    pub fn range_class(&self) -> RangeClass {
        match self.class() {
            LawClass::WeaklinkMemoryIntegrity | LawClass::WcetCeiling => RangeClass::SurvivalRange,
            LawClass::NonFiniteSignal | LawClass::MissingChannel => RangeClass::ChannelPresence,
            LawClass::SafetyEnvelopeBreach => RangeClass::OperatingRange,
        }
    }
}

/// One leg of the weaklink environmental exclusion fuse.
///
/// A trip on any leg latches the monitor irreversibly into
/// `SCRAM_TOMBSTONED` (the Sandia weaklink absorbing zero): every later
/// frame, lawful or not, yields the identical frozen tombstone violation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WeaklinkLeg {
    /// Linear-memory guard canary corrupted.
    GuardCanary,
    /// Monotonic clock regressed: a backward or stalled tick (`tick <= last_tick`),
    /// including an unauthenticated return to tick `0` not preceded by
    /// [`GraphLawMonitor::reset_epoch_on_brownout`].
    ClockNonRegression,
    /// Control-flow signature accumulator failed dual-rail complement parity.
    ControlFlowSignature,
    /// Static policy-table BLAKE3 digest failed live recomputation or dual-rail complement parity.
    StaticPolicyDigest,
}

impl WeaklinkLeg {
    /// Canonical signal name reported on the tombstone violation.
    #[must_use]
    pub const fn signal_name(self) -> &'static str {
        match self {
            Self::GuardCanary => "guard_canary_a",
            Self::ClockNonRegression => "tick_index",
            Self::ControlFlowSignature => "control_flow_signature",
            Self::StaticPolicyDigest => "static_policy_digest",
        }
    }
}

/// Weaklink guard canary sentinel A.
const WEAKLINK_CANARY_A: u64 = 0x5AFE_11AC_CA11_0001;
/// Weaklink guard canary sentinel B.
const WEAKLINK_CANARY_B: u64 = 0x5AFE_11AC_CA11_0002;
/// Initial control-flow signature accumulator seed.
const WEAKLINK_SIGNATURE_SEED: u64 = 0x0DDE_1E5E_EEDC_0001;
/// Domain separator for the static policy-table BLAKE3 digest.
const GRAPHLAW_POLICY_DIGEST_DOMAIN: &[u8] = b"ctdd-graphlaw-policy-v1";

/// Weaklink environmental exclusion fuse state (private).
///
/// All state derives from the compiled manifest policy and observed frames;
/// no clocks, no globals, no environment reads.
#[derive(Debug, Clone)]
struct WeaklinkGuard {
    canary_a: u64,
    canary_b: u64,
    policy_digest: [u8; 32],
    policy_digest_dual: [u8; 32],
    last_tick: Option<u64>,
    brownout_reset_pending: bool,
    signature: u64,
    signature_dual: u64,
    latched: Option<LawViolation>,
}

impl WeaklinkGuard {
    fn new(wcet_budget_us: u64, zero_rss_drift: bool, envelopes: &[SafetyEnvelope]) -> Self {
        let policy_digest = Self::compute_policy_digest(wcet_budget_us, zero_rss_drift, envelopes);
        Self {
            canary_a: WEAKLINK_CANARY_A,
            canary_b: WEAKLINK_CANARY_B,
            policy_digest_dual: Self::dual_digest(&policy_digest),
            policy_digest,
            last_tick: None,
            brownout_reset_pending: false,
            signature: WEAKLINK_SIGNATURE_SEED,
            signature_dual: !WEAKLINK_SIGNATURE_SEED,
            latched: None,
        }
    }

    fn compute_policy_digest(
        wcet_budget_us: u64,
        zero_rss_drift: bool,
        envelopes: &[SafetyEnvelope],
    ) -> [u8; 32] {
        let mut hasher = blake3::Hasher::new();
        hasher.update(GRAPHLAW_POLICY_DIGEST_DOMAIN);
        hasher.update(&wcet_budget_us.to_le_bytes());
        hasher.update(&[u8::from(zero_rss_drift)]);
        // Declared envelope order is normative manifest content, not map iteration.
        for env in envelopes {
            hash_str(&mut hasher, &env.id);
            hash_str(&mut hasher, &env.signal);
            hasher.update(&env.min_bound.to_bits().to_le_bytes());
            hasher.update(&env.max_bound.to_bits().to_le_bytes());
            hasher.update(&[fail_closed_action_tag(env.fail_closed_action)]);
        }
        *hasher.finalize().as_bytes()
    }

    const fn dual_digest(digest: &[u8; 32]) -> [u8; 32] {
        let mut dual = [0_u8; 32];
        let mut index = 0;
        while index < 32 {
            dual[index] = !digest[index];
            index += 1;
        }
        dual
    }

    /// Detect a corrupted fuse leg from live policy recomputation and dual-rail parity.
    fn integrity_fault(
        &self,
        wcet_budget_us: u64,
        zero_rss_drift: bool,
        envelopes: &[SafetyEnvelope],
    ) -> Option<WeaklinkLeg> {
        if self.canary_a != WEAKLINK_CANARY_A || self.canary_b != WEAKLINK_CANARY_B {
            return Some(WeaklinkLeg::GuardCanary);
        }
        if self.signature != !self.signature_dual {
            return Some(WeaklinkLeg::ControlFlowSignature);
        }
        let live_digest = Self::compute_policy_digest(wcet_budget_us, zero_rss_drift, envelopes);
        if live_digest != self.policy_digest
            || Self::dual_digest(&self.policy_digest) != self.policy_digest_dual
        {
            return Some(WeaklinkLeg::StaticPolicyDigest);
        }
        None
    }

    /// Check monotonic clock non-regression read-only without mutating fuse state.
    ///
    /// Rejects stalled (`tick == last_tick`) and backward (`tick < last_tick`)
    /// ticks, including `tick == 0` unless preceded by an explicit
    /// [`GraphLawMonitor::reset_epoch_on_brownout`].
    const fn is_clock_regressed_readonly(&self, tick: u64) -> bool {
        match self.last_tick {
            None => false,
            Some(last) => !(self.brownout_reset_pending && tick == 0) && tick <= last,
        }
    }

    /// Enforce monotonic clock non-regression and advance the last tick.
    const fn clock_regressed(&mut self, tick: u64) -> bool {
        if self.is_clock_regressed_readonly(tick) {
            return true;
        }
        self.last_tick = Some(tick);
        self.brownout_reset_pending = false;
        false
    }

    /// Fold one evaluation outcome into the control-flow signature accumulator.
    fn fold(&mut self, tick: u64, outcome: u8) {
        self.signature = self.signature.wrapping_mul(0x1_0000_0167).rotate_left(13)
            ^ tick.rotate_left(7)
            ^ u64::from(outcome);
        self.signature_dual = !self.signature;
    }

    fn tombstone(leg: WeaklinkLeg, tick: u64) -> LawViolation {
        LawViolation {
            tick,
            envelope_id: "weaklink_fuse".to_string(),
            signal: leg.signal_name().to_string(),
            observed: diagnostic_u64_to_f64(tick),
            min_bound: 0.0,
            max_bound: 0.0,
            required_action: FailClosedAction::Scram,
            reason:
                "SCRAM_TOMBSTONED: weaklink fuse tripped; instance absorbed to irreversible scram"
                    .to_string(),
            observed_action: None,
        }
    }

    /// Trip the fuse: an absorbing zero that latches forever.
    fn trip(&mut self, leg: WeaklinkLeg, tick: u64) -> LawViolation {
        self.fold(tick, 2);
        let tombstone = Self::tombstone(leg, tick);
        self.latched = Some(tombstone.clone());
        tombstone
    }
}

/// Runtime boundary monitor compiled from an [`AdmittedManifest`].
///
/// Tracks the initial RSS baseline across [`Self::evaluate`] calls and checks
/// every frame against WCET, RSS drift, and safety-envelope laws fail-closed.
/// A weaklink environmental fuse (guard canaries, monotonic clock
/// non-regression, dual-rail control-flow signature accumulator, dual-rail
/// static policy digest) latches irreversibly into `SCRAM_TOMBSTONED` when
/// tripped; stronglink violations leave later lawful frames available.
///
/// The monitor holds no ambient state: no wall clocks, no globals.
#[derive(Debug, Clone)]
pub struct GraphLawMonitor {
    wcet_budget_us: u64,
    zero_rss_drift: bool,
    envelopes: Vec<SafetyEnvelope>,
    baseline_rss: Option<u64>,
    weaklink: WeaklinkGuard,
}

impl GraphLawMonitor {
    /// Compile a [`GraphLawMonitor`] from an admitted rig manifest.
    #[must_use]
    pub fn compile(manifest: &AdmittedManifest) -> Self {
        let inner = manifest.inner();
        let envelopes = inner.envelopes.clone();
        let weaklink = WeaklinkGuard::new(
            inner.contracts.wcet_budget_us,
            inner.contracts.zero_rss_drift,
            &envelopes,
        );
        Self {
            wcet_budget_us: inner.contracts.wcet_budget_us,
            zero_rss_drift: inner.contracts.zero_rss_drift,
            envelopes,
            baseline_rss: None,
            weaklink,
        }
    }

    /// Evaluate a [`TelemetryFrame`] against all compiled boundary laws.
    ///
    /// On the first call, initializes the RSS baseline to `frame.rss_bytes`.
    /// A weaklink fuse trip (including `zero_rss_drift`, clock regression, or
    /// any integrity fault) latches the monitor irreversibly into
    /// `SCRAM_TOMBSTONED`: every subsequent call returns the identical frozen
    /// `SCRAM_TOMBSTONED` violation regardless of frame content. Stronglink
    /// violations never latch.
    ///
    /// # Errors
    ///
    /// Returns [`LawViolation`] if the weaklink fuse trips or has latched,
    /// `frame.execution_us` exceeds the WCET budget, `zero_rss_drift` is
    /// enabled and `frame.rss_bytes` exceeds the baseline, any monitored
    /// signal is non-finite (`NaN`/`Inf`) or absent, or a signal breaches its
    /// safety envelope without the required [`FailClosedAction`].
    pub fn evaluate(&mut self, frame: &TelemetryFrame) -> Result<(), LawViolation> {
        if let Some(tombstone) = self.weaklink.latched.clone() {
            return Err(tombstone);
        }
        if let Some(leg) =
            self.weaklink
                .integrity_fault(self.wcet_budget_us, self.zero_rss_drift, &self.envelopes)
        {
            return Err(self.weaklink.trip(leg, frame.tick));
        }
        if self.weaklink.clock_regressed(frame.tick) {
            return Err(self.weaklink.trip(WeaklinkLeg::ClockNonRegression, frame.tick));
        }
        let baseline = *self.baseline_rss.get_or_insert(frame.rss_bytes);
        let result = self.evaluate_core(baseline, frame);
        match &result {
            Ok(()) => self.weaklink.fold(frame.tick, 0),
            Err(violation) if violation.envelope_id == "zero_rss_drift" => {
                let _tombstone = self.weaklink.trip(WeaklinkLeg::GuardCanary, frame.tick);
            }
            Err(_) => self.weaklink.fold(frame.tick, 1),
        }
        result
    }

    /// Evaluate a [`TelemetryFrame`] without mutating monitor state or disk.
    ///
    /// Uses the established RSS baseline if [`Self::evaluate`] has previously
    /// observed a frame, or `frame.rss_bytes` otherwise. Weaklink
    /// self-integrity checks, monotonic clock non-regression, and an existing
    /// `SCRAM_TOMBSTONED` latch are honored read-only; stateless evaluation
    /// alone cannot latch the fuse.
    ///
    /// # Errors
    ///
    /// Returns [`LawViolation`] under the same conditions as [`Self::evaluate`].
    pub fn evaluate_stateless(&self, frame: &TelemetryFrame) -> Result<(), LawViolation> {
        if let Some(tombstone) = self.weaklink.latched.clone() {
            return Err(tombstone);
        }
        if let Some(leg) =
            self.weaklink
                .integrity_fault(self.wcet_budget_us, self.zero_rss_drift, &self.envelopes)
        {
            return Err(WeaklinkGuard::tombstone(leg, frame.tick));
        }
        if self.weaklink.is_clock_regressed_readonly(frame.tick) {
            return Err(WeaklinkGuard::tombstone(WeaklinkLeg::ClockNonRegression, frame.tick));
        }
        let baseline = self.baseline_rss.map_or(frame.rss_bytes, |b| b);
        self.evaluate_core(baseline, frame)
    }

    /// Snapshot the four Weaklink environmental fuse legs as [`WeakLinkSignals`].
    #[must_use]
    pub fn weaklink_signals(&self) -> WeakLinkSignals {
        let not_latched = !self.weaklink_latched();
        let live_digest = WeaklinkGuard::compute_policy_digest(
            self.wcet_budget_us,
            self.zero_rss_drift,
            &self.envelopes,
        );
        WeakLinkSignals {
            canary_intact: not_latched
                && self.weaklink.canary_a == WEAKLINK_CANARY_A
                && self.weaklink.canary_b == WEAKLINK_CANARY_B,
            clock_monotonic: not_latched,
            control_flow_signature_ok: not_latched
                && self.weaklink.signature == !self.weaklink.signature_dual,
            policy_digest_ok: not_latched
                && live_digest == self.weaklink.policy_digest
                && WeaklinkGuard::dual_digest(&self.weaklink.policy_digest)
                    == self.weaklink.policy_digest_dual,
        }
    }

    /// Evaluate a [`TelemetryFrame`] and return a 64-bit dual-rail Hamming-spaced
    /// [`DualRailVerdict`] combined with the Weaklink exclusion algebra.
    ///
    /// Any Weaklink fuse fault (canary, clock regression, control-flow
    /// signature, live static policy digest, or `zero_rss_drift`) collapses
    /// the returned verdict to [`DualRailVerdict::scram_tombstoned`]
    /// (`W ^ !W == u64::MAX`).
    #[must_use]
    pub fn evaluate_dual_rail(&mut self, frame: &TelemetryFrame) -> DualRailVerdict {
        let stronglink = match self.evaluate(frame) {
            Ok(()) => DualRailVerdict::encode(RigVerdict::Pass),
            Err(violation) => match violation.class() {
                LawClass::WeaklinkMemoryIntegrity => DualRailVerdict::scram_tombstoned(),
                LawClass::MissingChannel | LawClass::NonFiniteSignal => {
                    DualRailVerdict::encode(RigVerdict::Refused)
                }
                LawClass::WcetCeiling | LawClass::SafetyEnvelopeBreach => {
                    DualRailVerdict::encode(RigVerdict::Fail)
                }
            },
        };
        exclude_total(self.weaklink_signals(), stronglink)
    }

    /// Authorize a single lawful epoch restart at tick `0` following a Power
    /// Bird / cold-iron brownout reset (court N13).
    ///
    /// # Errors
    ///
    /// Returns [`RigError::VerificationFailed`] if the weaklink fuse has
    /// already latched `SCRAM_TOMBSTONED` or fails an integrity check.
    pub fn reset_epoch_on_brownout(&mut self) -> Result<(), RigError> {
        if self.weaklink.latched.is_some() {
            return Err(RigError::VerificationFailed(
                "SCRAM_TOMBSTONED: cannot authorize brownout epoch reset after weaklink latch"
                    .to_owned(),
            ));
        }
        if let Some(leg) =
            self.weaklink
                .integrity_fault(self.wcet_budget_us, self.zero_rss_drift, &self.envelopes)
        {
            let tick = self.weaklink.last_tick.unwrap_or(0);
            let _tombstone = self.weaklink.trip(leg, tick);
            return Err(RigError::VerificationFailed(format!(
                "SCRAM_TOMBSTONED: integrity fault on `{}` blocks brownout epoch reset",
                leg.signal_name()
            )));
        }
        self.weaklink.brownout_reset_pending = true;
        Ok(())
    }

    /// Verify that this compiled monitor enforces all canonical telemetry
    /// channels mandated by `profile` and that its Weaklink fuse is intact.
    ///
    /// # Errors
    ///
    /// Returns [`RigError::VerificationFailed`] if the Weaklink fuse has
    /// latched/corrupted or any required profile channel is omitted, or
    /// [`RigError::EmptyEnvelopes`] if no envelopes are configured.
    pub fn verify_profile_channel_closure(&self, profile: TargetProfile) -> Result<(), RigError> {
        if self.weaklink.latched.is_some()
            || self
                .weaklink
                .integrity_fault(self.wcet_budget_us, self.zero_rss_drift, &self.envelopes)
                .is_some()
        {
            return Err(RigError::VerificationFailed(
                "SCRAM_TOMBSTONED: weaklink integrity fault prevents profile channel closure"
                    .to_owned(),
            ));
        }
        validate_profile_channel_closure(profile, &self.envelopes)
    }

    /// Return the slice of safety envelopes enforced by this monitor.
    #[must_use]
    pub fn envelopes(&self) -> &[SafetyEnvelope] {
        &self.envelopes
    }

    /// Report whether the weaklink fuse has latched `SCRAM_TOMBSTONED`.
    #[must_use]
    pub const fn weaklink_latched(&self) -> bool {
        self.weaklink.latched.is_some()
    }

    /// Return the current control-flow signature accumulator.
    ///
    /// The accumulator folds every evaluation outcome deterministically; two
    /// monitors fed identical frame sequences always report identical
    /// signature sequences, and no signature depends on wall-clock or
    /// ambient state.
    #[must_use]
    pub const fn control_flow_signature(&self) -> u64 {
        self.weaklink.signature
    }

    /// Return the static policy-table BLAKE3 digest compiled into the fuse.
    #[must_use]
    pub const fn static_policy_digest(&self) -> [u8; 32] {
        self.weaklink.policy_digest
    }

    /// Inject a deliberate weaklink fault for positive-control verification.
    ///
    /// This is the monitor-side analog of the out-of-band saboteur: it
    /// corrupts exactly one fuse leg so tests can prove the fuse is
    /// non-vacuous (a gate that actually refuses). The next evaluation trips
    /// the fuse and latches `SCRAM_TOMBSTONED` irreversibly.
    pub const fn inject_weaklink_fault(&mut self, leg: WeaklinkLeg) {
        match leg {
            WeaklinkLeg::GuardCanary => {
                self.weaklink.canary_a = !self.weaklink.canary_a;
            }
            WeaklinkLeg::ClockNonRegression => {
                self.weaklink.last_tick = Some(u64::MAX);
                self.weaklink.brownout_reset_pending = false;
            }
            WeaklinkLeg::ControlFlowSignature => {
                self.weaklink.signature = self.weaklink.signature.swap_bytes();
            }
            WeaklinkLeg::StaticPolicyDigest => {
                self.weaklink.policy_digest[0] ^= 0x80;
            }
        }
    }

    fn default_fail_closed_action(&self) -> FailClosedAction {
        self.envelopes
            .first()
            .map_or(FailClosedAction::HaltActuator, |env| env.fail_closed_action)
    }

    fn evaluate_core(&self, baseline: u64, frame: &TelemetryFrame) -> Result<(), LawViolation> {
        // Canonical Plane 4 precedence:
        // 1. WeaklinkMemoryIntegrity > 2. WcetCeiling > 3. NonFiniteSignal >
        // 4. MissingChannel > 5. SafetyEnvelopeBreach
        if self.zero_rss_drift && frame.rss_bytes > baseline {
            return Err(LawViolation {
                tick: frame.tick,
                envelope_id: "zero_rss_drift".to_string(),
                signal: "rss_bytes".to_string(),
                observed: diagnostic_u64_to_f64(frame.rss_bytes),
                min_bound: 0.0,
                max_bound: diagnostic_u64_to_f64(baseline),
                required_action: self.default_fail_closed_action(),
                observed_action: frame.active_action,
                reason: "RSS memory drift exceeded zero-growth invariant".to_string(),
            });
        }

        if frame.execution_us > self.wcet_budget_us {
            return Err(LawViolation {
                tick: frame.tick,
                envelope_id: "wcet_budget".to_string(),
                signal: "execution_us".to_string(),
                observed: diagnostic_u64_to_f64(frame.execution_us),
                min_bound: 0.0,
                max_bound: diagnostic_u64_to_f64(self.wcet_budget_us),
                required_action: self.default_fail_closed_action(),
                observed_action: frame.active_action,
                reason: "WCET budget exceeded".to_string(),
            });
        }

        for env in &self.envelopes {
            if let Some(&val) = frame.signals.get(&env.signal) {
                if !val.is_finite() {
                    return Err(LawViolation {
                        tick: frame.tick,
                        envelope_id: env.id.clone(),
                        signal: env.signal.clone(),
                        observed: val,
                        min_bound: env.min_bound,
                        max_bound: env.max_bound,
                        required_action: env.fail_closed_action,
                        observed_action: frame.active_action,
                        reason: "non-finite NaN/Inf signal".to_string(),
                    });
                }
            }
        }

        // Dedicated full-slice MissingChannel pre-pass before SafetyEnvelopeBreach.
        for env in &self.envelopes {
            if !frame.signals.contains_key(&env.signal) {
                return Err(LawViolation {
                    tick: frame.tick,
                    envelope_id: env.id.clone(),
                    signal: env.signal.clone(),
                    observed: f64::NAN,
                    min_bound: env.min_bound,
                    max_bound: env.max_bound,
                    required_action: env.fail_closed_action,
                    observed_action: frame.active_action,
                    reason: "missing required safety envelope telemetry channel".to_string(),
                });
            }
        }

        for env in &self.envelopes {
            let Some(&val) = frame.signals.get(&env.signal) else {
                continue;
            };
            if (val < env.min_bound || val > env.max_bound)
                && frame.active_action != Some(env.fail_closed_action)
            {
                return Err(LawViolation {
                    tick: frame.tick,
                    envelope_id: env.id.clone(),
                    signal: env.signal.clone(),
                    observed: val,
                    min_bound: env.min_bound,
                    max_bound: env.max_bound,
                    required_action: env.fail_closed_action,
                    observed_action: frame.active_action,
                    reason: "safety envelope breached without required fail-closed action"
                        .to_string(),
                });
            }
        }

        Ok(())
    }
}

/// Tag byte for a [`FailClosedAction`] in the static policy digest preimage.
const fn fail_closed_action_tag(action: FailClosedAction) -> u8 {
    match action {
        FailClosedAction::Scram => 0,
        FailClosedAction::RevertToAlternateLaw => 1,
        FailClosedAction::HaltActuator => 2,
    }
}

/// Convert a `u64` telemetry metric into `f64` for diagnostic [`LawViolation`] reporting.
const fn diagnostic_u64_to_f64(value: u64) -> f64 {
    // Mathematically bounded: all threshold comparisons occur in `u64` integer space;
    // IEEE-754 rounding above 2^53 affects only diagnostic telemetry reporting.
    #[allow(clippy::cast_precision_loss)]
    {
        value as f64
    }
}

const RIG_PLAN_DIGEST_DOMAIN: &[u8] = b"ctdd-rig-plan-v1";

/// Deterministic, BLAKE3-committed projection of an [`AdmittedManifest`] and [`SutCartography`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RigPlan {
    /// Rig identifier from the manifest header.
    pub rig_id: String,
    /// Target domain profile.
    pub profile: TargetProfile,
    /// Governing assurance standard.
    pub standard: AssuranceStandard,
    /// Deterministic fieldbus protocol under test.
    pub bus_protocol: BusProtocol,
    /// Hex-encoded BLAKE3 Merkle root of the system under test census.
    pub sut_merkle_root_hex: String,
    /// Hex-encoded BLAKE3 digest of the SUT cartography.
    pub cartography_digest_hex: String,
    /// Hex-encoded BLAKE3 digest of the admitted manifest in canonical
    /// insertion-order-independent form: envelope and NATO-court declaration
    /// permutations of one manifest produce the identical digest (see
    /// [`normalized_manifest_digest`]).
    pub manifest_digest_hex: String,
    /// Number of safety envelopes enforced by the rig.
    pub envelope_count: usize,
    /// Combinatorial t-way interaction testing strength.
    pub t_way_strength: u8,
    /// Hex-encoded [`Self::plan_digest`].
    pub plan_digest_hex: String,
    /// Raw 32-byte BLAKE3 digest over the canonical pre-digest fields.
    pub plan_digest: [u8; 32],
    /// Canonically ordered list of enabled digital-twin birds.
    #[serde(default)]
    pub enabled_birds: Vec<String>,
    /// Canonically ordered list of selected NATO court names (`N01`..`N20`).
    #[serde(default)]
    pub selected_nato_courts: Vec<String>,
}

struct RigPlanPreimage<'a> {
    rig_id: &'a str,
    profile: TargetProfile,
    standard: AssuranceStandard,
    bus_protocol: BusProtocol,
    sut_merkle_root_hex: &'a str,
    cartography_digest_hex: &'a str,
    manifest_digest_hex: &'a str,
    enabled_birds: &'a [String],
    selected_nato_courts: &'a [String],
    envelope_count: usize,
    t_way_strength: u8,
}

impl RigPlanPreimage<'_> {
    fn digest(&self) -> [u8; 32] {
        let mut hasher = blake3::Hasher::new();
        hasher.update(RIG_PLAN_DIGEST_DOMAIN);
        hash_str(&mut hasher, self.rig_id);
        hasher.update(&[target_profile_tag(self.profile)]);
        hasher.update(&[assurance_standard_tag(self.standard)]);
        hasher.update(&[bus_protocol_tag(self.bus_protocol)]);
        hash_str(&mut hasher, self.sut_merkle_root_hex);
        hash_str(&mut hasher, self.cartography_digest_hex);
        hash_str(&mut hasher, self.manifest_digest_hex);
        hash_str_slice(&mut hasher, self.enabled_birds);
        hash_str_slice(&mut hasher, self.selected_nato_courts);
        hasher.update(&u64::try_from(self.envelope_count).unwrap_or(u64::MAX).to_le_bytes());
        hasher.update(&[self.t_way_strength]);
        *hasher.finalize().as_bytes()
    }
}

fn hash_str(hasher: &mut blake3::Hasher, text: &str) {
    let bytes = text.as_bytes();
    hasher.update(&u64::try_from(bytes.len()).unwrap_or(u64::MAX).to_le_bytes());
    hasher.update(bytes);
}

fn hash_str_slice(hasher: &mut blake3::Hasher, items: &[String]) {
    hasher.update(&u64::try_from(items.len()).unwrap_or(u64::MAX).to_le_bytes());
    for item in items {
        hash_str(hasher, item);
    }
}

const fn target_profile_tag(profile: TargetProfile) -> u8 {
    match profile {
        TargetProfile::AerospaceFlightControl => 0,
        TargetProfile::NavalNuclearPropulsion => 1,
        TargetProfile::Custom => 2,
    }
}

const fn assurance_standard_tag(standard: AssuranceStandard) -> u8 {
    match standard {
        AssuranceStandard::Do178cLevelA => 0,
        AssuranceStandard::Subsafe => 1,
        AssuranceStandard::Stanag4107 => 2,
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

/// Tag byte for a [`SutArtifactKind`] in the canonical manifest digest preimage.
const fn artifact_kind_tag(kind: SutArtifactKind) -> u8 {
    match kind {
        SutArtifactKind::CargoWorkspace => 0,
        SutArtifactKind::NoStdElf => 1,
        SutArtifactKind::StaticArchive => 2,
        SutArtifactKind::FfiCrate => 3,
    }
}

/// Domain separator for the canonical insertion-independent manifest digest.
const GRAPHLAW_MANIFEST_DIGEST_DOMAIN: &[u8] = b"ctdd-graphlaw-manifest-v1";

/// Compute the canonical, insertion-order-independent BLAKE3 fingerprint of an
/// [`AdmittedManifest`].
///
/// Every manifest field folds into a fixed field order with length-prefixed
/// strings and little-endian integers; the safety-envelope set is sorted by
/// the stable key `(id, signal, min_bound bits, max_bound bits, action)` and
/// the NATO court set is sorted by canonical court number, so reordering the
/// declaration of envelopes or courts in the source manifest cannot change
/// the digest. This is the manifest commitment carried by [`RigPlan`].
fn normalized_manifest_digest(manifest: &AdmittedManifest) -> [u8; 32] {
    let inner = manifest.inner();
    let mut hasher = blake3::Hasher::new();
    hasher.update(GRAPHLAW_MANIFEST_DIGEST_DOMAIN);

    hash_str(&mut hasher, &inner.rig.id);
    hash_str(&mut hasher, &inner.rig.schema_version);
    hasher.update(&[target_profile_tag(inner.rig.profile)]);
    hasher.update(&[assurance_standard_tag(inner.rig.standard)]);

    hash_str(&mut hasher, &inner.sut.name);
    match &inner.sut.workspace_root {
        Some(root) => {
            hasher.update(&[1_u8]);
            hash_str(&mut hasher, root);
        }
        None => {
            hasher.update(&[0_u8]);
        }
    }
    hasher.update(&[artifact_kind_tag(inner.sut.artifact_kind)]);
    hash_str(&mut hasher, &inner.sut.frozen_toolchain);
    hasher.update(&[u8::from(inner.sut.zero_modification_required)]);

    hasher.update(&[bus_protocol_tag(inner.contracts.bus_protocol)]);
    hasher.update(&inner.contracts.tick_budget_us.to_le_bytes());
    hasher.update(&inner.contracts.wcet_budget_us.to_le_bytes());
    hasher.update(&inner.contracts.max_stack_bytes.to_le_bytes());
    hasher.update(&[
        u8::from(inner.contracts.zero_heap_after_boot),
        u8::from(inner.contracts.zero_rss_drift),
    ]);
    hasher.update(&inner.contracts.patrol_cycles.to_le_bytes());
    hasher.update(&inner.contracts.delivered_patrol_cycles.to_le_bytes());

    let mut envelopes = inner.envelopes.clone();
    envelopes.sort_by(|a, b| {
        (
            &a.id,
            &a.signal,
            a.min_bound.to_bits(),
            a.max_bound.to_bits(),
            fail_closed_action_tag(a.fail_closed_action),
        )
            .cmp(&(
                &b.id,
                &b.signal,
                b.min_bound.to_bits(),
                b.max_bound.to_bits(),
                fail_closed_action_tag(b.fail_closed_action),
            ))
    });
    hasher.update(&u64::try_from(envelopes.len()).unwrap_or(u64::MAX).to_le_bytes());
    for env in &envelopes {
        hash_str(&mut hasher, &env.id);
        hash_str(&mut hasher, &env.signal);
        hasher.update(&env.min_bound.to_bits().to_le_bytes());
        hasher.update(&env.max_bound.to_bits().to_le_bytes());
        hasher.update(&[fail_closed_action_tag(env.fail_closed_action)]);
    }

    hasher.update(&[
        u8::from(inner.birds.iron_bird),
        u8::from(inner.birds.copper_bird),
        u8::from(inner.birds.power_bird),
        u8::from(inner.birds.smalt_loopback),
    ]);
    hasher.update(&inner.birds.aleph_actor_budget.to_le_bytes());
    hasher.update(&[inner.birds.t_way_strength]);

    hasher.update(&[
        u8::from(inner.adversarial.cve_reachability),
        u8::from(inner.adversarial.rust_ub_hunter),
        u8::from(inner.adversarial.supply_chain_trojan),
        u8::from(inner.adversarial.byzantine_sensor_spoof),
        u8::from(inner.adversarial.seu_glitch_sidechannel),
    ]);
    let mut courts = manifest.nato_court_ids().to_vec();
    courts.sort_by_key(|court| court.id_number());
    let court_names: Vec<String> =
        courts.into_iter().map(|court| court.canonical().to_string()).collect();
    hash_str_slice(&mut hasher, &court_names);

    hash_str(&mut hasher, manifest.seal_suite().as_str());
    hasher
        .update(&u64::try_from(inner.sealing.ctrt_record_bytes).unwrap_or(u64::MAX).to_le_bytes());
    hasher.update(&[u8::from(inner.sealing.require_merkle_census)]);
    hash_str(&mut hasher, inner.sealing.key_custody.as_str());
    match inner.sealing.root_anchor {
        Some(anchor) => {
            hasher.update(&[1_u8]);
            hash_str(&mut hasher, anchor.as_str());
        }
        None => {
            hasher.update(&[0_u8]);
        }
    }

    *hasher.finalize().as_bytes()
}

/// Compile a deterministic [`RigPlan`] from an admitted manifest and SUT cartography.
///
/// Computes [`RigPlan::plan_digest`] from a length-prefixed little-endian binary
/// `BLAKE3` preimage under domain `ctdd-rig-plan-v1`. The plan is a pure function
/// of `(manifest, cartography)`: the manifest commitment
/// ([`RigPlan::manifest_digest_hex`]) is [`normalized_manifest_digest`], NATO
/// court declarations are sorted by canonical court number, and birds project
/// in fixed order, so declaration insertion order in the manifest can never
/// leak into the canonical encoding.
///
/// # Errors
///
/// Reserved for future fallible plan lithography checks (schema drift,
/// cartography census mismatch); the current release always returns
/// `Ok(plan)`, and the `Result` is preserved so downstream callers can
/// compose this constructor with fallible admission without an API break.
#[allow(
    clippy::unnecessary_wraps,
    reason = "Public API preserves Result<RigPlan, RigError> for fallible plan lithography"
)]
pub fn compile_rig_plan(
    manifest: &AdmittedManifest,
    cartography: &SutCartography,
) -> Result<RigPlan, RigError> {
    let inner = manifest.inner();

    let mut enabled_birds = Vec::with_capacity(4);
    if inner.birds.iron_bird {
        enabled_birds.push("iron_bird".to_string());
    }
    if inner.birds.copper_bird {
        enabled_birds.push("copper_bird".to_string());
    }
    if inner.birds.power_bird {
        enabled_birds.push("power_bird".to_string());
    }
    if inner.birds.smalt_loopback {
        enabled_birds.push("smalt_loopback".to_string());
    }

    let mut courts = manifest.nato_court_ids().to_vec();
    courts.sort_by_key(|court| court.id_number());
    courts.dedup();
    let selected_nato_courts: Vec<String> =
        courts.into_iter().map(|court| court.canonical().to_string()).collect();

    let rig_id = inner.rig.id.clone();
    let profile = inner.rig.profile;
    let standard = inner.rig.standard;
    let bus_protocol = inner.contracts.bus_protocol;
    let sut_merkle_root_hex = cartography.census.merkle_root_hex.clone();
    let cartography_digest_hex = cartography.cartography_digest_hex.clone();
    let manifest_digest = normalized_manifest_digest(manifest);
    let manifest_digest_hex = hex::encode(manifest_digest);
    let envelope_count = inner.envelopes.len();
    let t_way_strength = inner.birds.t_way_strength;

    let preimage = RigPlanPreimage {
        rig_id: &rig_id,
        profile,
        standard,
        bus_protocol,
        sut_merkle_root_hex: &sut_merkle_root_hex,
        cartography_digest_hex: &cartography_digest_hex,
        manifest_digest_hex: &manifest_digest_hex,
        enabled_birds: &enabled_birds,
        selected_nato_courts: &selected_nato_courts,
        envelope_count,
        t_way_strength,
    };

    let plan_digest = preimage.digest();
    let plan_digest_hex = hex::encode(plan_digest);

    Ok(RigPlan {
        rig_id,
        profile,
        standard,
        bus_protocol,
        sut_merkle_root_hex,
        cartography_digest_hex,
        manifest_digest_hex,
        envelope_count,
        t_way_strength,
        plan_digest_hex,
        plan_digest,
        enabled_birds,
        selected_nato_courts,
    })
}

/// Compile a [`RigPlan`] twice and verify byte-identical, digest-identical determinism.
///
/// # Errors
///
/// Returns [`RigError::SerializationFailure`] if canonical TOML serialization fails, or
/// [`RigError::NonDeterministicRigPlan`] if the two compilations differ in [`RigPlan`]
/// equality, canonical TOML bytes, or `plan_digest`.
pub fn verify_deterministic_lithography(
    manifest: &AdmittedManifest,
    cartography: &SutCartography,
) -> Result<RigPlan, RigError> {
    let first = compile_rig_plan(manifest, cartography)?;
    let second = compile_rig_plan(manifest, cartography)?;

    let first_toml =
        toml::to_string(&first).map_err(|err| RigError::SerializationFailure(err.to_string()))?;
    let second_toml =
        toml::to_string(&second).map_err(|err| RigError::SerializationFailure(err.to_string()))?;

    if first != second
        || first_toml.as_bytes() != second_toml.as_bytes()
        || first.plan_digest != second.plan_digest
    {
        return Err(RigError::NonDeterministicRigPlan {
            first: first.plan_digest_hex,
            second: second.plan_digest_hex,
        });
    }

    Ok(first)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rig_compiler::cartographer::{cartograph_snapshot, SutSnapshot};
    use crate::rig_compiler::manifest::{
        aerospace_flight_control_toml, naval_reactor_trip_toml, RigManifest,
    };

    fn nominal_frame(manifest: &AdmittedManifest, tick: u64, rss_bytes: u64) -> TelemetryFrame {
        let mut signals = BTreeMap::new();
        for env in &manifest.inner().envelopes {
            signals.insert(env.signal.clone(), 0.5 * (env.min_bound + env.max_bound));
        }
        TelemetryFrame {
            tick,
            signals,
            active_action: None,
            rss_bytes,
            execution_us: manifest.inner().contracts.wcet_budget_us,
        }
    }

    /// Assert a typed refusal and return the violation, or a typed verification error.
    fn expect_violation(
        result: Result<(), LawViolation>,
        context: &str,
    ) -> Result<LawViolation, RigError> {
        match result {
            Err(violation) => Ok(violation),
            Ok(()) => Err(RigError::VerificationFailed(format!(
                "{context}: expected LawViolation, got Ok"
            ))),
        }
    }

    #[test]
    fn monitor_accepts_nominal_frames_and_rejects_wcet_exceedance() -> Result<(), RigError> {
        let manifest = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
        let mut monitor = GraphLawMonitor::compile(&manifest);
        assert_eq!(monitor.envelopes().len(), manifest.inner().envelopes.len());

        let nominal = nominal_frame(&manifest, 0, 4096);
        assert!(monitor.evaluate(&nominal).is_ok());

        let mut slow = nominal_frame(&manifest, 1, 4096);
        slow.execution_us = manifest.inner().contracts.wcet_budget_us.saturating_add(1);
        match monitor.evaluate(&slow) {
            Err(violation) => {
                assert_eq!(violation.tick, 1);
                assert_eq!(violation.signal, "execution_us");
                assert_eq!(violation.reason, "WCET budget exceeded");
            }
            Ok(()) => {
                return Err(RigError::VerificationFailed(
                    "WCET breach was not rejected".to_string(),
                ))
            }
        }
        Ok(())
    }

    #[test]
    fn monitor_enforces_zero_rss_drift_statefully_and_statelessly() -> Result<(), RigError> {
        let mut raw = RigManifest::from_toml_str(aerospace_flight_control_toml())?.inner().clone();
        raw.contracts.zero_rss_drift = true;
        let manifest = raw.admit()?;

        let mut monitor = GraphLawMonitor::compile(&manifest);
        let baseline = nominal_frame(&manifest, 0, 8192);
        assert!(monitor.evaluate(&baseline).is_ok());

        let drifted = nominal_frame(&manifest, 1, 8193);
        match monitor.evaluate(&drifted) {
            Err(violation) => {
                assert_eq!(violation.signal, "rss_bytes");
                assert_eq!(violation.reason, "RSS memory drift exceeded zero-growth invariant");
            }
            Ok(()) => {
                return Err(RigError::VerificationFailed("RSS drift was not rejected".to_string()))
            }
        }

        // Stateless evaluation honors the baseline captured by `evaluate`.
        assert!(monitor.evaluate_stateless(&drifted).is_err());

        // An uncalibrated monitor defaults baseline to the frame itself during stateless evaluation.
        let uncalibrated = GraphLawMonitor::compile(&manifest);
        assert!(uncalibrated.evaluate_stateless(&drifted).is_ok());
        Ok(())
    }

    #[test]
    fn monitor_rejects_nan_and_unmitigated_envelope_breach() -> Result<(), RigError> {
        let manifest = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
        let mut monitor = GraphLawMonitor::compile(&manifest);
        let env = monitor.envelopes().first().cloned().ok_or(RigError::EmptyEnvelopes)?;

        // Non-finite values must always be rejected, even when a fail-closed action is active.
        let mut nan_frame = nominal_frame(&manifest, 1, 2048);
        nan_frame.signals.insert(env.signal.clone(), f64::NAN);
        nan_frame.active_action = Some(env.fail_closed_action);
        match monitor.evaluate(&nan_frame) {
            Err(violation) => {
                assert_eq!(violation.envelope_id, env.id);
                assert_eq!(violation.reason, "non-finite NaN/Inf signal");
            }
            Ok(()) => {
                return Err(RigError::VerificationFailed("NaN signal was not rejected".to_string()))
            }
        }

        // Out-of-bounds without required fail-closed action must be rejected.
        let mut breached = nominal_frame(&manifest, 2, 2048);
        breached.signals.insert(env.signal.clone(), env.max_bound + 10.0);
        match monitor.evaluate(&breached) {
            Err(violation) => {
                assert_eq!(violation.envelope_id, env.id);
                assert_eq!(violation.required_action, env.fail_closed_action);
                assert_eq!(
                    violation.reason,
                    "safety envelope breached without required fail-closed action"
                );
            }
            Ok(()) => {
                return Err(RigError::VerificationFailed(
                    "unmitigated envelope breach was not rejected".to_string(),
                ))
            }
        }

        // Out-of-bounds WITH the required fail-closed action is compliant.
        breached.tick = 3;
        breached.active_action = Some(env.fail_closed_action);
        assert!(monitor.evaluate(&breached).is_ok());

        // Missing a required envelope telemetry channel must fail closed.
        let mut missing = nominal_frame(&manifest, 4, 2048);
        missing.signals.remove(&env.signal);
        missing.active_action = Some(env.fail_closed_action);
        match monitor.evaluate(&missing) {
            Err(violation) => {
                assert_eq!(violation.envelope_id, env.id);
                assert_eq!(violation.signal, env.signal);
                assert!(!violation.observed.is_finite());
                assert_eq!(violation.reason, "missing required safety envelope telemetry channel");
            }
            Ok(()) => {
                return Err(RigError::VerificationFailed(
                    "missing required signal channel was not rejected".to_string(),
                ))
            }
        }
        Ok(())
    }

    /// Channel-presence law: each declared signal removed in turn must yield
    /// a typed missing-channel violation, even when the frame asserts the
    /// mandated fail-closed action. Pass-on-missing is unrepresentable.
    #[test]
    fn missing_channel_rejected_for_every_declared_signal_in_turn() -> Result<(), RigError> {
        for toml_fixture in [naval_reactor_trip_toml(), aerospace_flight_control_toml()] {
            let manifest = RigManifest::from_toml_str(toml_fixture)?;
            let mut monitor = GraphLawMonitor::compile(&manifest);

            for (tick, env) in (0_u64..).zip(&manifest.inner().envelopes) {
                let mut frame = nominal_frame(&manifest, tick, 2048);
                frame.signals.remove(&env.signal);
                frame.active_action = Some(env.fail_closed_action);
                let violation = expect_violation(
                    monitor.evaluate(&frame),
                    "missing declared signal with fail-closed action asserted",
                )?;
                assert_eq!(violation.envelope_id, env.id);
                assert_eq!(violation.signal, env.signal);
                assert_eq!(violation.reason, "missing required safety envelope telemetry channel");
                assert_eq!(violation.class(), LawClass::MissingChannel);
                assert_eq!(violation.range_class(), RangeClass::ChannelPresence);
            }
        }
        Ok(())
    }

    /// Non-finite law: NaN, +Inf, and -Inf on any declared signal are typed
    /// violations that a simultaneously asserted fail-closed action cannot mitigate.
    #[test]
    fn non_finite_nan_plus_inf_minus_inf_rejected_on_every_declared_signal() -> Result<(), RigError>
    {
        let non_finite_values = [f64::NAN, f64::INFINITY, f64::NEG_INFINITY];
        let manifest = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
        let mut monitor = GraphLawMonitor::compile(&manifest);

        let mut tick = 0_u64;
        for env in &manifest.inner().envelopes {
            for value in non_finite_values {
                let mut frame = nominal_frame(&manifest, tick, 2048);
                frame.signals.insert(env.signal.clone(), value);
                frame.active_action = Some(env.fail_closed_action);
                let violation =
                    expect_violation(monitor.evaluate(&frame), "non-finite signal with action")?;
                assert_eq!(violation.envelope_id, env.id);
                assert_eq!(violation.signal, env.signal);
                assert_eq!(violation.observed.to_bits(), value.to_bits());
                assert_eq!(violation.reason, "non-finite NaN/Inf signal");
                assert_eq!(violation.class(), LawClass::NonFiniteSignal);
                assert_eq!(violation.range_class(), RangeClass::ChannelPresence);
                tick += 1;
            }
        }
        Ok(())
    }

    /// Envelope/action coupling: a breach must carry the exact mandated
    /// `FailClosedAction` within the same tick budget and `RSS(tau) <= RSS(0)`;
    /// any decoupling is a typed violation.
    #[test]
    fn envelope_breach_coupled_to_action_wcet_budget_and_rss_baseline() -> Result<(), RigError> {
        let manifest = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
        let env = manifest.inner().envelopes[0].clone();

        let mut monitor = GraphLawMonitor::compile(&manifest);
        assert!(monitor.evaluate(&nominal_frame(&manifest, 0, 4096)).is_ok());

        // Breach at the inclusive upper bound needs no action.
        let mut edge = nominal_frame(&manifest, 1, 4096);
        edge.signals.insert(env.signal.clone(), env.max_bound);
        assert!(monitor.evaluate(&edge).is_ok());

        // Mitigated breach inside the tick budget at zero RSS growth is lawful.
        let mut mitigated = nominal_frame(&manifest, 2, 4096);
        mitigated.signals.insert(env.signal.clone(), env.max_bound + 10.0);
        mitigated.active_action = Some(env.fail_closed_action);
        assert!(monitor.evaluate(&mitigated).is_ok());

        // Unmitigated breach is a violation.
        let mut unmitigated = nominal_frame(&manifest, 3, 4096);
        unmitigated.signals.insert(env.signal.clone(), env.max_bound + 10.0);
        let violation = expect_violation(monitor.evaluate(&unmitigated), "unmitigated breach")?;
        assert_eq!(
            violation.reason,
            "safety envelope breached without required fail-closed action"
        );
        assert_eq!(violation.class(), LawClass::SafetyEnvelopeBreach);
        assert_eq!(violation.range_class(), RangeClass::OperatingRange);

        // A WRONG fail-closed action does not satisfy the odrl:Duty coupling.
        let mut wrong_action = nominal_frame(&manifest, 4, 4096);
        wrong_action.signals.insert(env.signal.clone(), env.max_bound + 10.0);
        wrong_action.active_action = Some(FailClosedAction::HaltActuator);
        let violation = expect_violation(monitor.evaluate(&wrong_action), "wrong action")?;
        assert_eq!(violation.class(), LawClass::SafetyEnvelopeBreach);
        assert_eq!(violation.observed_action, Some(FailClosedAction::HaltActuator));

        // The mandated action must land within the SAME tick budget: a breach
        // mitigated by `Scram` but over the WCET ceiling is a WcetCeiling violation.
        let mut over_budget = nominal_frame(&manifest, 5, 4096);
        over_budget.signals.insert(env.signal.clone(), env.max_bound + 10.0);
        over_budget.active_action = Some(env.fail_closed_action);
        over_budget.execution_us = manifest.inner().contracts.wcet_budget_us + 1;
        let violation = expect_violation(monitor.evaluate(&over_budget), "breach over WCET")?;
        assert_eq!(violation.envelope_id, "wcet_budget");
        assert_eq!(violation.class(), LawClass::WcetCeiling);
        assert_eq!(violation.range_class(), RangeClass::SurvivalRange);

        // The mandated action must hold `RSS(tau) <= RSS(0)`: a breach
        // mitigated by `Scram` with RSS growth is a weaklink memory violation.
        let mut monitor_b = GraphLawMonitor::compile(&manifest);
        assert!(monitor_b.evaluate(&nominal_frame(&manifest, 0, 8192)).is_ok());
        let mut growing = nominal_frame(&manifest, 1, 8193);
        growing.signals.insert(env.signal.clone(), env.max_bound + 10.0);
        growing.active_action = Some(env.fail_closed_action);
        let violation = expect_violation(monitor_b.evaluate(&growing), "breach with RSS growth")?;
        assert_eq!(violation.envelope_id, "zero_rss_drift");
        assert_eq!(violation.class(), LawClass::WeaklinkMemoryIntegrity);
        assert_eq!(violation.range_class(), RangeClass::SurvivalRange);
        Ok(())
    }

    /// Total precedence: a frame violating all five laws simultaneously yields
    /// exactly the highest-priority class, and clearing faults one at a time
    /// walks the ladder deterministically, identically on every run.
    #[test]
    fn all_five_faults_yield_strict_total_precedence_identically() -> Result<(), RigError> {
        // Ascending variant declaration order: derived `Ord` ranks higher precedence greater.
        assert!(LawClass::WeaklinkMemoryIntegrity > LawClass::WcetCeiling);
        assert!(LawClass::WcetCeiling > LawClass::NonFiniteSignal);
        assert!(LawClass::NonFiniteSignal > LawClass::MissingChannel);
        assert!(LawClass::MissingChannel > LawClass::SafetyEnvelopeBreach);

        let manifest = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
        let envelopes = manifest.inner().envelopes.clone();

        let all_faults = |manifest: &AdmittedManifest, tick: u64| {
            let mut frame = nominal_frame(manifest, tick, 4096);
            frame.rss_bytes = 4160; // (1) weaklink RSS drift over the 4096 baseline
            frame.execution_us = manifest.inner().contracts.wcet_budget_us + 10; // (2) WCET
            frame.signals.remove(&envelopes[0].signal); // (4) missing channel
            frame.signals.insert(envelopes[1].signal.clone(), f64::NAN); // (3) non-finite
            frame.signals.insert(envelopes[2].signal.clone(), envelopes[2].max_bound + 10.0); // (5) breach
            frame
        };

        // Two independent monitors must produce the identical verdict for the
        // identical all-five-faults frame ("identically on every run").
        let mut monitor_a = GraphLawMonitor::compile(&manifest);
        let mut monitor_b = GraphLawMonitor::compile(&manifest);
        assert!(monitor_a.evaluate(&nominal_frame(&manifest, 0, 4096)).is_ok());
        assert!(monitor_b.evaluate(&nominal_frame(&manifest, 0, 4096)).is_ok());

        let top_stateless = monitor_a.evaluate_stateless(&all_faults(&manifest, 1)).err().ok_or(
            RigError::VerificationFailed(
                "stateless all-five evaluation did not refuse".to_string(),
            ),
        )?;
        let top_a = expect_violation(monitor_a.evaluate(&all_faults(&manifest, 1)), "monitor A")?;
        let top_b = expect_violation(monitor_b.evaluate(&all_faults(&manifest, 1)), "monitor B")?;
        assert!(monitor_a.weaklink_latched());
        assert!(monitor_b.weaklink_latched());
        assert_eq!(top_a, top_b);
        assert_eq!(top_a, top_stateless);
        assert_eq!(top_a.envelope_id, "zero_rss_drift");
        assert_eq!(top_a.class(), LawClass::WeaklinkMemoryIntegrity);
        assert_eq!(top_a.range_class(), RangeClass::SurvivalRange);

        // Walk the ladder downward: rank 1 latches weaklink irreversibly, while
        // stronglink ranks 2..=5 walk deterministically on an unlatched monitor.
        let mut monitor_weak = GraphLawMonitor::compile(&manifest);
        assert!(monitor_weak.evaluate(&nominal_frame(&manifest, 0, 4096)).is_ok());
        let frame_weak = all_faults(&manifest, 1);
        let violation = expect_violation(monitor_weak.evaluate(&frame_weak), "ladder rank 1")?;
        assert_eq!(violation.class(), LawClass::WeaklinkMemoryIntegrity);
        assert!(monitor_weak.weaklink_latched());

        let mut monitor = GraphLawMonitor::compile(&manifest);
        assert!(monitor.evaluate(&nominal_frame(&manifest, 0, 4096)).is_ok());

        let mut frame = all_faults(&manifest, 1);
        frame.rss_bytes = 4096; // clear (1): WCET now tops
        let violation = expect_violation(monitor.evaluate(&frame), "ladder rank 2")?;
        assert_eq!(violation.envelope_id, "wcet_budget");
        assert_eq!(violation.class(), LawClass::WcetCeiling);

        frame.tick = 2;
        frame.execution_us = manifest.inner().contracts.wcet_budget_us; // clear (2): NaN tops
        let violation = expect_violation(monitor.evaluate(&frame), "ladder rank 3")?;
        assert_eq!(violation.signal, envelopes[1].signal);
        assert_eq!(violation.class(), LawClass::NonFiniteSignal);
        assert_eq!(violation.range_class(), RangeClass::ChannelPresence);

        frame.tick = 3;
        frame.signals.insert(envelopes[1].signal.clone(), 150.0); // clear (3): missing tops
        let violation = expect_violation(monitor.evaluate(&frame), "ladder rank 4")?;
        assert_eq!(violation.signal, envelopes[0].signal);
        assert_eq!(violation.class(), LawClass::MissingChannel);

        frame.tick = 4;
        frame.signals.insert(envelopes[0].signal.clone(), 50.0); // clear (4): breach tops
        let violation = expect_violation(monitor.evaluate(&frame), "ladder rank 5")?;
        assert_eq!(violation.signal, envelopes[2].signal);
        assert_eq!(violation.class(), LawClass::SafetyEnvelopeBreach);
        assert_eq!(violation.range_class(), RangeClass::OperatingRange);
        Ok(())
    }

    /// The weaklink fuse is an absorbing zero: any tripped leg latches
    /// `SCRAM_TOMBSTONED` irreversibly and every later frame, lawful or not,
    /// yields the identical frozen tombstone.
    #[test]
    fn weaklink_fuse_latches_scram_tombstoned_absorbingly() -> Result<(), RigError> {
        // Leg: monotonic clock non-regression, tripped purely by frames.
        let manifest = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
        let mut monitor = GraphLawMonitor::compile(&manifest);
        assert!(monitor.evaluate(&nominal_frame(&manifest, 5, 2048)).is_ok());
        assert!(!monitor.weaklink_latched());

        let regressed = nominal_frame(&manifest, 4, 2048);
        let tombstone = expect_violation(monitor.evaluate(&regressed), "clock regression")?;
        assert_eq!(tombstone.envelope_id, "weaklink_fuse");
        assert_eq!(tombstone.signal, "tick_index");
        assert_eq!(tombstone.tick, 4);
        assert_eq!(
            tombstone.reason,
            "SCRAM_TOMBSTONED: weaklink fuse tripped; instance absorbed to irreversible scram"
        );
        assert_eq!(tombstone.class(), LawClass::WeaklinkMemoryIntegrity);
        assert_eq!(tombstone.range_class(), RangeClass::SurvivalRange);
        assert!(monitor.weaklink_latched());
        let signature_after_trip = monitor.control_flow_signature();

        // Absorbing zero: lawful later frames still yield the identical tombstone.
        let later = nominal_frame(&manifest, 6, 2048);
        let repeated = expect_violation(monitor.evaluate(&later), "absorbed later frame")?;
        let stateless =
            monitor.evaluate_stateless(&later).err().ok_or(RigError::VerificationFailed(
                "stateless evaluation after latch did not refuse".to_string(),
            ))?;
        assert_eq!(tombstone, repeated);
        assert_eq!(tombstone, stateless);
        // The signature accumulator is frozen once latched.
        assert_eq!(signature_after_trip, monitor.control_flow_signature());

        // Remaining fuse legs trip via positive-control injection.
        let legs = [
            WeaklinkLeg::GuardCanary,
            WeaklinkLeg::ControlFlowSignature,
            WeaklinkLeg::StaticPolicyDigest,
            WeaklinkLeg::ClockNonRegression,
        ];
        for leg in legs {
            let mut monitor = GraphLawMonitor::compile(&manifest);
            assert!(!monitor.weaklink_latched());
            monitor.inject_weaklink_fault(leg);
            let injected = expect_violation(
                monitor.evaluate(&nominal_frame(&manifest, 1, 2048)),
                "injected weaklink fault",
            )?;
            assert_eq!(injected.envelope_id, "weaklink_fuse");
            assert_eq!(injected.signal, leg.signal_name());
            assert!(monitor.weaklink_latched());
        }
        Ok(())
    }

    /// Epoch restart law (court N13 + GAP-008): a nominal first tick `0` and
    /// a return to tick `0` preceded by [`GraphLawMonitor::reset_epoch_on_brownout`]
    /// are lawful, while an unauthenticated tick `0` reset, a stalled tick
    /// (`tick == last`), or a smaller non-zero regression trips the fuse and
    /// latches `SCRAM_TOMBSTONED` irreversibly.
    #[test]
    fn tick_zero_restart_is_lawful_and_nonzero_regression_trips() -> Result<(), RigError> {
        for toml_fixture in [aerospace_flight_control_toml(), naval_reactor_trip_toml()] {
            let manifest = RigManifest::from_toml_str(toml_fixture)?;
            let envelopes = manifest.inner().envelopes.clone();

            // A nominal FIRST tick 0 passes on a fresh monitor.
            let mut monitor = GraphLawMonitor::compile(&manifest);
            assert!(monitor.evaluate(&nominal_frame(&manifest, 0, 2048)).is_ok());
            assert!(!monitor.weaklink_latched());

            // Ticks 0, 1, 2 then an authenticated brownout-reset replay of tick 0:
            // the epoch restart is lawful and the monitor stays available.
            assert!(monitor.evaluate(&nominal_frame(&manifest, 1, 2048)).is_ok());
            assert!(monitor.evaluate(&nominal_frame(&manifest, 2, 2048)).is_ok());
            monitor.reset_epoch_on_brownout()?;
            assert!(monitor.evaluate(&nominal_frame(&manifest, 0, 2048)).is_ok());
            assert!(!monitor.weaklink_latched());
            assert!(monitor.evaluate(&nominal_frame(&manifest, 1, 2048)).is_ok());
            assert!(monitor.evaluate(&nominal_frame(&manifest, 2, 2048)).is_ok());

            // A genuine smaller NON-ZERO regression (2 -> 1 inside the epoch) trips.
            let regressed = nominal_frame(&manifest, 1, 2048);
            let tombstone = expect_violation(monitor.evaluate(&regressed), "mid-epoch regression")?;
            assert_eq!(tombstone.envelope_id, "weaklink_fuse");
            assert_eq!(tombstone.signal, WeaklinkLeg::ClockNonRegression.signal_name());
            assert!(monitor.weaklink_latched());
            assert!(monitor.reset_epoch_on_brownout().is_err());

            // Absorbing zero: the envelope set is untouched by the latch.
            assert_eq!(monitor.envelopes().len(), envelopes.len());

            // Unauthenticated [10, 0, 5] without reset_epoch_on_brownout tombstones.
            let mut monitor_unauth = GraphLawMonitor::compile(&manifest);
            assert!(monitor_unauth.evaluate(&nominal_frame(&manifest, 10, 2048)).is_ok());
            let unauth_zero = expect_violation(
                monitor_unauth.evaluate(&nominal_frame(&manifest, 0, 2048)),
                "unauthenticated tick 0 reset",
            )?;
            assert_eq!(unauth_zero.envelope_id, "weaklink_fuse");
            assert_eq!(unauth_zero.signal, WeaklinkLeg::ClockNonRegression.signal_name());
            assert!(monitor_unauth.weaklink_latched());
            let follow = expect_violation(
                monitor_unauth.evaluate(&nominal_frame(&manifest, 5, 2048)),
                "post-tombstone tick 5",
            )?;
            assert_eq!(follow, unauth_zero);

            // Stalled [10, 10] tombstones.
            let mut monitor_stalled = GraphLawMonitor::compile(&manifest);
            assert!(monitor_stalled.evaluate(&nominal_frame(&manifest, 10, 2048)).is_ok());
            let stalled = expect_violation(
                monitor_stalled.evaluate(&nominal_frame(&manifest, 10, 2048)),
                "stalled tick",
            )?;
            assert_eq!(stalled.envelope_id, "weaklink_fuse");
            assert_eq!(stalled.signal, WeaklinkLeg::ClockNonRegression.signal_name());
            assert!(monitor_stalled.weaklink_latched());
        }
        Ok(())
    }

    /// Stronglink violations never latch: after every typed stronglink
    /// refusal the monitor remains available to later lawful frames.
    #[test]
    fn stronglink_violations_leave_monitor_available() -> Result<(), RigError> {
        let manifest = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
        let envelopes = manifest.inner().envelopes.clone();
        let mut monitor = GraphLawMonitor::compile(&manifest);
        assert!(monitor.evaluate(&nominal_frame(&manifest, 0, 4096)).is_ok());

        let mut tick = 1_u64;
        let mut hostile = |monitor: &mut GraphLawMonitor, mutate: &dyn Fn(&mut TelemetryFrame)| {
            let mut frame = nominal_frame(&manifest, tick, 4096);
            mutate(&mut frame);
            tick += 1;
            monitor.evaluate(&frame)
        };

        let breach = hostile(&mut monitor, &|frame: &mut TelemetryFrame| {
            frame.signals.insert(envelopes[0].signal.clone(), envelopes[0].max_bound + 10.0);
        })
        .err()
        .ok_or(RigError::VerificationFailed("unmitigated breach was accepted".to_string()))?;
        assert_eq!(breach.class(), LawClass::SafetyEnvelopeBreach);

        let over_wcet = hostile(&mut monitor, &|frame: &mut TelemetryFrame| {
            frame.execution_us += 1;
        })
        .err()
        .ok_or(RigError::VerificationFailed("WCET overrun was accepted".to_string()))?;
        assert_eq!(over_wcet.class(), LawClass::WcetCeiling);

        let nan = hostile(&mut monitor, &|frame: &mut TelemetryFrame| {
            frame.signals.insert(envelopes[1].signal.clone(), f64::NAN);
        })
        .err()
        .ok_or(RigError::VerificationFailed("NaN signal was accepted".to_string()))?;
        assert_eq!(nan.class(), LawClass::NonFiniteSignal);

        let missing = hostile(&mut monitor, &|frame: &mut TelemetryFrame| {
            frame.signals.remove(&envelopes[2].signal);
        })
        .err()
        .ok_or(RigError::VerificationFailed("missing channel was accepted".to_string()))?;
        assert_eq!(missing.class(), LawClass::MissingChannel);

        assert!(!monitor.weaklink_latched());
        assert!(monitor.evaluate(&nominal_frame(&manifest, 5, 4096)).is_ok());
        Ok(())
    }

    /// The control-flow signature accumulator is a deterministic function of
    /// the evaluated frame sequence: identical sequences agree, different
    /// sequences diverge, and every evaluation advances the accumulator.
    #[test]
    fn control_flow_signature_is_deterministic_and_law_derived() -> Result<(), RigError> {
        let manifest = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
        let first_signal = manifest.inner().envelopes[0].signal.clone();

        let sequence = |monitor: &mut GraphLawMonitor, hostile: bool| {
            let mut trace = Vec::new();
            for tick in 0_u64..5 {
                let mut frame = nominal_frame(&manifest, tick, 4096);
                if hostile && tick == 2 {
                    frame.signals.insert(first_signal.clone(), f64::NAN);
                }
                let _unused = monitor.evaluate(&frame);
                trace.push(monitor.control_flow_signature());
            }
            trace
        };

        let mut monitor_a = GraphLawMonitor::compile(&manifest);
        let mut monitor_b = GraphLawMonitor::compile(&manifest);
        let trace_a = sequence(&mut monitor_a, false);
        let trace_b = sequence(&mut monitor_b, false);
        assert_eq!(trace_a, trace_b, "identical frame sequences must agree");
        for window in trace_a.windows(2) {
            assert_ne!(window[0], window[1], "accumulator must advance per evaluation");
        }

        let mut monitor_c = GraphLawMonitor::compile(&manifest);
        let trace_c = sequence(&mut monitor_c, true);
        assert_ne!(trace_a, trace_c, "different frames must produce different signatures");
        Ok(())
    }

    /// The static policy digest binds the compiled law: identical manifests
    /// agree, any policy change (bounds, WCET, drift mandate) diverges.
    #[test]
    fn static_policy_digest_binds_compiled_law() -> Result<(), RigError> {
        let naval = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
        let aerospace = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
        let naval_a = GraphLawMonitor::compile(&naval);
        let naval_b = GraphLawMonitor::compile(&naval);
        let aero = GraphLawMonitor::compile(&aerospace);

        assert_eq!(naval_a.static_policy_digest(), naval_b.static_policy_digest());
        assert_ne!(naval_a.static_policy_digest(), aero.static_policy_digest());

        // Flipping a single policy fact (zero_rss_drift) must change the digest.
        let mut raw = naval.inner().clone();
        raw.contracts.zero_rss_drift = false;
        let no_drift = GraphLawMonitor::compile(&raw.admit()?);
        assert_ne!(naval_a.static_policy_digest(), no_drift.static_policy_digest());
        Ok(())
    }

    /// RigPlan lithography is a pure function of the manifest's semantic
    /// content: reordering envelope and NATO-court declarations must produce
    /// byte-identical canonical encodings (no unstable map iteration).
    #[test]
    fn rig_plan_lithography_is_independent_of_declaration_insertion_order() -> Result<(), RigError>
    {
        let base = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
        let snapshot = SutSnapshot::synthetic_reference(TargetProfile::NavalNuclearPropulsion);
        let cartography = cartograph_snapshot(&snapshot);
        let reference = verify_deterministic_lithography(&base, &cartography)?;

        // Permutation A: envelopes reversed, courts reversed.
        let mut permuted = base.inner().clone();
        permuted.envelopes.reverse();
        permuted.adversarial.nato_courts.reverse();
        let plan_a = compile_rig_plan(&permuted.admit()?, &cartography)?;

        // Permutation B: envelopes rotated, courts rotated the other way.
        let mut rotated = base.inner().clone();
        rotated.envelopes.rotate_left(2);
        rotated.adversarial.nato_courts.rotate_right(1);
        let plan_b = compile_rig_plan(&rotated.admit()?, &cartography)?;

        assert_eq!(reference, plan_a, "reversed insertion order changed the plan");
        assert_eq!(reference, plan_b, "rotated insertion order changed the plan");
        assert_eq!(reference.plan_digest, plan_a.plan_digest);
        assert_eq!(reference.plan_digest, plan_b.plan_digest);

        let reference_toml = toml::to_string(&reference)
            .map_err(|err| RigError::SerializationFailure(err.to_string()))?;
        let plan_a_toml = toml::to_string(&plan_a)
            .map_err(|err| RigError::SerializationFailure(err.to_string()))?;
        let plan_b_toml = toml::to_string(&plan_b)
            .map_err(|err| RigError::SerializationFailure(err.to_string()))?;
        assert_eq!(reference_toml.as_bytes(), plan_a_toml.as_bytes());
        assert_eq!(reference_toml.as_bytes(), plan_b_toml.as_bytes());

        // Canonical court ordering remains sorted regardless of declaration order.
        let mut sorted_courts = plan_a.selected_nato_courts.clone();
        sorted_courts.sort();
        assert_eq!(plan_a.selected_nato_courts, sorted_courts);
        Ok(())
    }

    /// The monitor holds no ambient state: independent monitors on the same
    /// manifest never observe each other's frames, baselines, or latches.
    #[test]
    fn graphlaw_monitor_holds_no_ambient_state() -> Result<(), RigError> {
        let manifest = RigManifest::from_toml_str(naval_reactor_trip_toml())?;

        // Monitor A establishes a baseline and then tombstones itself.
        let mut monitor_a = GraphLawMonitor::compile(&manifest);
        assert!(monitor_a.evaluate(&nominal_frame(&manifest, 7, 4096)).is_ok());
        let regressed = nominal_frame(&manifest, 6, 4096);
        let _unused = monitor_a.evaluate(&regressed);
        assert!(monitor_a.weaklink_latched());

        // Monitor B on the same manifest is completely unaffected by A.
        let mut monitor_b = GraphLawMonitor::compile(&manifest);
        assert!(!monitor_b.weaklink_latched());
        assert!(monitor_b.evaluate(&nominal_frame(&manifest, 7, 4096)).is_ok());

        // B's own baseline is frame-derived: the RSS frame monitor C (baseline
        // 1000) rejects as drift is accepted by B (baseline 4096).
        let mut monitor_c = GraphLawMonitor::compile(&manifest);
        assert!(monitor_c.evaluate(&nominal_frame(&manifest, 0, 1000)).is_ok());
        let drifted_c = nominal_frame(&manifest, 1, 4096);
        assert!(monitor_c.evaluate(&drifted_c).is_err());
        assert!(monitor_b.evaluate(&nominal_frame(&manifest, 8, 4096)).is_ok());
        assert!(!monitor_b.weaklink_latched());
        Ok(())
    }

    #[test]
    fn compile_and_verify_deterministic_lithography_succeeds() -> Result<(), RigError> {
        let manifest = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
        let snapshot = SutSnapshot::synthetic_reference(TargetProfile::NavalNuclearPropulsion);
        let cartography = cartograph_snapshot(&snapshot);

        let plan = verify_deterministic_lithography(&manifest, &cartography)?;
        let recompiled = compile_rig_plan(&manifest, &cartography)?;

        assert_eq!(plan, recompiled);
        assert_eq!(plan.rig_id, manifest.inner().rig.id);
        assert_eq!(plan.profile, TargetProfile::NavalNuclearPropulsion);
        assert_eq!(plan.envelope_count, manifest.inner().envelopes.len());
        assert_eq!(plan.plan_digest_hex.len(), 64);
        assert!(!plan.selected_nato_courts.is_empty());

        let mut sorted_courts = plan.selected_nato_courts.clone();
        sorted_courts.sort();
        assert_eq!(plan.selected_nato_courts, sorted_courts);
        Ok(())
    }

    #[test]
    fn toml_roundtrip_respects_value_after_table_and_plan_digest_domain() -> Result<(), RigError> {
        let manifest = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
        let snapshot = SutSnapshot::synthetic_reference(TargetProfile::AerospaceFlightControl);
        let cartography = cartograph_snapshot(&snapshot);

        let plan = verify_deterministic_lithography(&manifest, &cartography)?;
        assert_eq!(hex::encode(plan.plan_digest), plan.plan_digest_hex);

        let plan_toml = toml::to_string(&plan)
            .map_err(|err| RigError::SerializationFailure(err.to_string()))?;
        let decoded_plan: RigPlan = toml::from_str(&plan_toml)
            .map_err(|err| RigError::SerializationFailure(err.to_string()))?;
        assert_eq!(plan, decoded_plan);

        let mut frame = nominal_frame(&manifest, 7, 4096);
        frame.active_action = Some(FailClosedAction::RevertToAlternateLaw);
        let frame_toml = toml::to_string(&frame)
            .map_err(|err| RigError::SerializationFailure(err.to_string()))?;
        let decoded_frame: TelemetryFrame = toml::from_str(&frame_toml)
            .map_err(|err| RigError::SerializationFailure(err.to_string()))?;
        assert_eq!(frame, decoded_frame);

        let violation = LawViolation {
            tick: 7,
            envelope_id: "aoa_limit".to_string(),
            signal: "aoa_deg".to_string(),
            observed: 21.0,
            min_bound: -5.0,
            max_bound: 15.0,
            required_action: FailClosedAction::RevertToAlternateLaw,
            reason: "safety envelope breached without required fail-closed action".to_string(),
            observed_action: Some(FailClosedAction::HaltActuator),
        };
        let violation_toml = toml::to_string(&violation)
            .map_err(|err| RigError::SerializationFailure(err.to_string()))?;
        let decoded_violation: LawViolation = toml::from_str(&violation_toml)
            .map_err(|err| RigError::SerializationFailure(err.to_string()))?;
        assert_eq!(violation, decoded_violation);

        let mut mutated_raw = manifest.inner().clone();
        mutated_raw.rig.id = format!("{}-mutated", mutated_raw.rig.id);
        let mutated_manifest = mutated_raw.admit()?;
        let mutated_plan = compile_rig_plan(&mutated_manifest, &cartography)?;
        assert_ne!(plan.plan_digest, mutated_plan.plan_digest);
        Ok(())
    }

    #[test]
    fn canonical_multi_fault_precedence_orders_weaklink_wcet_nan_missing_breach(
    ) -> Result<(), RigError> {
        let manifest = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
        let mut weak_monitor = GraphLawMonitor::compile(&manifest);
        assert!(weak_monitor.evaluate(&nominal_frame(&manifest, 0, 4096)).is_ok());

        let first_sig = manifest.inner().envelopes[0].signal.clone();
        let second_sig = manifest.inner().envelopes[1].signal.clone();

        // 1. RSS drift outranks WCET overrun + NaN + missing channel and latches weaklink.
        let mut all_faults = nominal_frame(&manifest, 1, 8192);
        all_faults.execution_us = manifest.inner().contracts.wcet_budget_us.saturating_add(50);
        all_faults.signals.insert(second_sig.clone(), f64::NAN);
        all_faults.signals.remove(&first_sig);
        match weak_monitor.evaluate(&all_faults) {
            Err(v) => assert_eq!(v.envelope_id, "zero_rss_drift"),
            Ok(()) => return Err(RigError::VerificationFailed("expected rss drift".to_owned())),
        }
        assert!(weak_monitor.weaklink_latched());

        // 2. WCET overrun outranks NaN + missing channel.
        let mut monitor = GraphLawMonitor::compile(&manifest);
        assert!(monitor.evaluate(&nominal_frame(&manifest, 0, 4096)).is_ok());
        all_faults.rss_bytes = 4096;
        match monitor.evaluate(&all_faults) {
            Err(v) => assert_eq!(v.envelope_id, "wcet_budget"),
            Ok(()) => {
                return Err(RigError::VerificationFailed("expected wcet violation".to_owned()))
            }
        }

        // 3. Non-finite NaN/Inf on later envelope outranks missing channel on earlier envelope.
        all_faults.tick = 2;
        all_faults.execution_us = manifest.inner().contracts.wcet_budget_us;
        match monitor.evaluate(&all_faults) {
            Err(v) => {
                assert_eq!(v.signal, second_sig);
                assert_eq!(v.reason, "non-finite NaN/Inf signal");
            }
            Ok(()) => {
                return Err(RigError::VerificationFailed("expected NaN violation".to_owned()))
            }
        }

        // 4. Missing channel outranks out-of-range breach regardless of envelope order.
        all_faults.tick = 3;
        all_faults.signals.insert(second_sig, 9999.0);
        match monitor.evaluate(&all_faults) {
            Err(v) => {
                assert_eq!(v.signal, first_sig);
                assert_eq!(v.reason, "missing required safety envelope telemetry channel");
            }
            Ok(()) => {
                return Err(RigError::VerificationFailed("expected missing channel".to_owned()))
            }
        }
        Ok(())
    }

    /// GAP-007: `MissingChannel` on a later envelope beats `SafetyEnvelopeBreach` on an earlier envelope.
    #[test]
    fn missing_channel_on_later_envelope_beats_earlier_envelope_breach() -> Result<(), RigError> {
        let manifest = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
        let mut monitor = GraphLawMonitor::compile(&manifest);

        let first_sig = manifest.inner().envelopes[0].signal.clone();
        let second_sig = manifest.inner().envelopes[1].signal.clone();

        let mut frame = nominal_frame(&manifest, 0, 4096);
        frame.signals.insert(first_sig, 150.0); // envelopes[0] breach
        frame.signals.remove(&second_sig); // envelopes[1] missing

        let stateless_err = expect_violation(
            monitor.evaluate_stateless(&frame),
            "stateless missing channel beats earlier breach",
        )?;
        assert_eq!(stateless_err.class(), LawClass::MissingChannel);
        assert_eq!(stateless_err.signal, second_sig);

        let err = expect_violation(
            monitor.evaluate(&frame),
            "stateful missing channel beats earlier breach",
        )?;
        assert_eq!(err.class(), LawClass::MissingChannel);
        assert_eq!(err.signal, second_sig);
        Ok(())
    }

    /// GAP-008: Live `StaticPolicyDigest` detects post-compile mutations to `wcet_budget_us`,
    /// `zero_rss_drift`, or envelope bounds, and `evaluate_stateless` catches integrity + clock faults.
    #[test]
    fn live_policy_mutation_and_stateless_clock_faults_tombstone() -> Result<(), RigError> {
        let manifest = RigManifest::from_toml_str(naval_reactor_trip_toml())?;

        // 1. Mutate wcet_budget_us post-compile -> StaticPolicyDigest tombstones.
        let mut mut_wcet = GraphLawMonitor::compile(&manifest);
        mut_wcet.wcet_budget_us = mut_wcet.wcet_budget_us.saturating_add(1);
        let stateless_wcet = expect_violation(
            mut_wcet.evaluate_stateless(&nominal_frame(&manifest, 0, 4096)),
            "stateless wcet mutation",
        )?;
        assert_eq!(stateless_wcet.envelope_id, "weaklink_fuse");
        assert_eq!(stateless_wcet.signal, WeaklinkLeg::StaticPolicyDigest.signal_name());
        let stateful_wcet = expect_violation(
            mut_wcet.evaluate(&nominal_frame(&manifest, 0, 4096)),
            "stateful wcet mutation",
        )?;
        assert_eq!(stateful_wcet.envelope_id, "weaklink_fuse");
        assert_eq!(stateful_wcet.signal, WeaklinkLeg::StaticPolicyDigest.signal_name());
        assert!(mut_wcet.weaklink_latched());

        // 2. Mutate envelopes[0].max_bound post-compile -> StaticPolicyDigest tombstones.
        let mut mut_bound = GraphLawMonitor::compile(&manifest);
        mut_bound.envelopes[0].max_bound += 50.0;
        let bound_v = expect_violation(
            mut_bound.evaluate(&nominal_frame(&manifest, 0, 4096)),
            "envelope bound mutation",
        )?;
        assert_eq!(bound_v.envelope_id, "weaklink_fuse");
        assert_eq!(bound_v.signal, WeaklinkLeg::StaticPolicyDigest.signal_name());
        assert!(mut_bound.weaklink_latched());

        // 3. Mutate zero_rss_drift post-compile -> StaticPolicyDigest tombstones.
        let mut mut_rss = GraphLawMonitor::compile(&manifest);
        mut_rss.zero_rss_drift = false;
        let rss_v = expect_violation(
            mut_rss.evaluate(&nominal_frame(&manifest, 0, 4096)),
            "zero_rss_drift mutation",
        )?;
        assert_eq!(rss_v.envelope_id, "weaklink_fuse");
        assert_eq!(rss_v.signal, WeaklinkLeg::StaticPolicyDigest.signal_name());
        assert!(mut_rss.weaklink_latched());

        // 4. evaluate_stateless catches stalled/regressed clock without mutating monitor.
        let mut clock_mon = GraphLawMonitor::compile(&manifest);
        assert!(clock_mon.evaluate(&nominal_frame(&manifest, 10, 4096)).is_ok());
        for bad_tick in [10_u64, 0, 5] {
            let v = expect_violation(
                clock_mon.evaluate_stateless(&nominal_frame(&manifest, bad_tick, 4096)),
                "stateless clock fault",
            )?;
            assert_eq!(v.envelope_id, "weaklink_fuse");
            assert_eq!(v.signal, WeaklinkLeg::ClockNonRegression.signal_name());
            assert!(!clock_mon.weaklink_latched());
        }
        assert!(clock_mon.evaluate_stateless(&nominal_frame(&manifest, 11, 4096)).is_ok());
        Ok(())
    }

    /// GAP-009 & GAP-010: Profile channel closure and active DualRailVerdict evaluation.
    #[test]
    fn profile_channel_closure_and_dual_rail_verdict_algebra() -> Result<(), RigError> {
        let full_aero = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
        let mut aero_mon = GraphLawMonitor::compile(&full_aero);
        aero_mon.verify_profile_channel_closure(TargetProfile::AerospaceFlightControl)?;

        let mut truncated_raw = full_aero.inner().clone();
        truncated_raw.envelopes.truncate(1);
        let truncated_admitted = truncated_raw.admit()?;
        let truncated_mon = GraphLawMonitor::compile(&truncated_admitted);
        assert!(matches!(
            truncated_mon.verify_profile_channel_closure(TargetProfile::AerospaceFlightControl),
            Err(RigError::VerificationFailed(_))
        ));

        // Dual-rail evaluation: Pass -> Fail -> Refused -> SCRAM_TOMBSTONED.
        let pass_rail = aero_mon.evaluate_dual_rail(&nominal_frame(&full_aero, 0, 4096));
        assert_eq!(pass_rail.rail_pos ^ pass_rail.rail_neg, u64::MAX);
        assert_eq!(pass_rail.decode(), Ok(RigVerdict::Pass));

        let mut breach_frame = nominal_frame(&full_aero, 1, 4096);
        let first_sig = full_aero.inner().envelopes[0].signal.clone();
        breach_frame.signals.insert(first_sig.clone(), 99.0);
        let fail_rail = aero_mon.evaluate_dual_rail(&breach_frame);
        assert_eq!(fail_rail.rail_pos ^ fail_rail.rail_neg, u64::MAX);
        assert_eq!(fail_rail.decode(), Ok(RigVerdict::Fail));
        assert!(!aero_mon.weaklink_latched());

        let mut missing_frame = nominal_frame(&full_aero, 2, 4096);
        missing_frame.signals.remove(&first_sig);
        let refused_rail = aero_mon.evaluate_dual_rail(&missing_frame);
        assert_eq!(refused_rail.rail_pos ^ refused_rail.rail_neg, u64::MAX);
        assert_eq!(refused_rail.decode(), Ok(RigVerdict::Refused));
        assert!(!aero_mon.weaklink_latched());

        // Weaklink fault (zero_rss_drift) latches SCRAM_TOMBSTONED with W ^ W_bar == u64::MAX.
        let scram_rail = aero_mon.evaluate_dual_rail(&nominal_frame(&full_aero, 3, 4097));
        assert_eq!(scram_rail, DualRailVerdict::scram_tombstoned());
        assert_eq!(scram_rail.rail_pos ^ scram_rail.rail_neg, u64::MAX);
        assert!(scram_rail.decode().is_err());
        assert!(aero_mon.weaklink_latched());
        Ok(())
    }
}
