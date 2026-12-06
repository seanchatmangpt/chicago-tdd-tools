#![cfg(feature = "rig-compiler")]
//! Fail-closed verification-rig manifest parser and typestate admission gate.
//!
//! Implements `parse, don't validate` for `ctdd.rig.v1` manifests:
//! [`RigManifest`] is raw unverified configuration, whereas
//! [`AdmittedManifest`] is a private-field typestate witness whose existence
//! proves every schema, zero-modification, envelope, timing/memory budget,
//! combinatorial-strength, NATO-court, and cryptographic-sealing invariant
//! passed admission.

use core::fmt;
use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::nato::court::CourtId;
use crate::nato::registry::COURT_REGISTRY;
use crate::rig_compiler::error::RigError;

/// Required schema version identifier for verification-rig manifests.
pub const RIG_SCHEMA_VERSION: &str = "ctdd.rig.v1";

/// Required binary record size (in bytes) for `CTRT` receipt entries.
pub const REQUIRED_CTRT_BYTES: usize = 352;

/// Required FIPS 204 post-quantum dossier signature algorithm identifier.
pub const REQUIRED_SEAL_ALG: &str = "ML-DSA-65";

/// Required CNSA 2.0 post-quantum dossier signature algorithm identifier.
pub const REQUIRED_CNSA2_SEAL_ALG: &str = "ML-DSA-87";

/// Admitted post-quantum cryptographic suite used to seal a sovereign dossier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SealSuite {
    /// NIST FIPS 204 `ML-DSA-65` dossier sealing (`3399`-byte wire record, `1952`-byte public key).
    Fips204MlDsa65,
    /// NSA CNSA 2.0 `ML-DSA-87` dossier sealing (`4749`-byte wire record, `2592`-byte public key).
    Cnsa2MlDsa87,
}

impl SealSuite {
    /// Returns the canonical algorithm identifier (`"ML-DSA-65"` or `"ML-DSA-87"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fips204MlDsa65 => REQUIRED_SEAL_ALG,
            Self::Cnsa2MlDsa87 => REQUIRED_CNSA2_SEAL_ALG,
        }
    }
}

impl fmt::Display for SealSuite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Custody classification for the signing key material used to seal a dossier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum KeyCustody {
    /// Signing key held externally across an authenticated `affi` boundary.
    ExternalAffi,
    /// Ephemeral key drawn from OS CSPRNG (`getrandom`) into `zeroize::Zeroizing` storage.
    EphemeralCsprng,
    /// Deterministic test-only seed; forbidden from claiming `GallStanding::Alive`.
    DeterministicTestOnly,
}

impl KeyCustody {
    /// Returns the canonical human-readable custody label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ExternalAffi => "ExternalAffi",
            Self::EphemeralCsprng => "EphemeralCsprng",
            Self::DeterministicTestOnly => "DeterministicTestOnly",
        }
    }
}

impl fmt::Display for KeyCustody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl core::str::FromStr for KeyCustody {
    type Err = RigError;

    /// Parses a canonical custody label (see [`KeyCustody::as_str`]) into a
    /// [`KeyCustody`].
    ///
    /// Parsing is exact and case-sensitive; any other label is refused
    /// fail-closed so a stringly-typed custody value can never reach sealing.
    ///
    /// # Errors
    /// Returns [`RigError::InvalidSealingContract`] naming the offending label
    /// when `s` is not exactly `"ExternalAffi"`, `"EphemeralCsprng"`, or
    /// `"DeterministicTestOnly"`.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "ExternalAffi" => Ok(Self::ExternalAffi),
            "EphemeralCsprng" => Ok(Self::EphemeralCsprng),
            "DeterministicTestOnly" => Ok(Self::DeterministicTestOnly),
            other => Err(RigError::InvalidSealingContract(format!(
                "unknown key custody label, expected ExternalAffi | EphemeralCsprng | \
                 DeterministicTestOnly, got {other}"
            ))),
        }
    }
}

/// `NIST SP 800-208` stateful hash-based signature root-anchor hook kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RootAnchorHook {
    /// Leighton-Micali Signatures (`LMS`) stateful hash-based root anchor.
    #[serde(rename = "LMS")]
    Lms,
    /// eXtended Merkle Signature Scheme (`XMSS`) stateful hash-based root anchor.
    #[serde(rename = "XMSS")]
    Xmss,
}

impl RootAnchorHook {
    /// Returns the canonical identifier (`"LMS"` or `"XMSS"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lms => "LMS",
            Self::Xmss => "XMSS",
        }
    }
}

impl fmt::Display for RootAnchorHook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Canonical telemetry signal key for aircraft angle of attack (degrees).
pub const SIG_AOA_DEG: &str = "aoa_deg";

/// Canonical telemetry signal key for aircraft normal load factor (g).
pub const SIG_LOAD_FACTOR_G: &str = "load_factor_g";

/// Canonical telemetry signal key for flight-control pitch command (degrees).
pub const SIG_PITCH_CMD_DEG: &str = "pitch_cmd_deg";

/// Canonical telemetry signal key for reactor neutron flux (percent rated).
pub const SIG_NEUTRON_FLUX_PCT: &str = "neutron_flux_pct";

/// Canonical telemetry signal key for primary coolant pressure (bar).
pub const SIG_COOLANT_PRESSURE_BAR: &str = "coolant_pressure_bar";

/// Canonical telemetry signal key for reactor core temperature (degrees Celsius).
pub const SIG_CORE_TEMP_C: &str = "core_temp_c";

/// Canonical telemetry signal key for fire-control track error (milliradians).
pub const SIG_TRACK_ERROR_MRAD: &str = "track_error_mrad";

/// Canonical telemetry signal key for minimum safe standoff distance (meters).
pub const SIG_SAFE_STANDOFF_M: &str = "safe_standoff_m";

/// Target operational domain profile for the verification rig.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TargetProfile {
    /// Civil or military aerospace flight-control law (`DO-178C` / `ARINC-653`).
    AerospaceFlightControl,
    /// Naval nuclear propulsion reactor protection (`SUBSAFE`).
    NavalNuclearPropulsion,
    /// User-defined safety-critical profile.
    Custom,
}

/// Governing certification or assurance standard for the rig run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AssuranceStandard {
    /// Airborne software assurance `DO-178C` Design Assurance Level A.
    Do178cLevelA,
    /// U.S. Navy submarine safety certification standard (`SUBSAFE`).
    Subsafe,
    /// NATO `STANAG 4107` mutual government quality assurance standard.
    Stanag4107,
}

/// Artifact packaging kind for the external system under test (`SUT`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SutArtifactKind {
    /// Rust Cargo workspace evaluated via source cartography and kernel traits.
    CargoWorkspace,
    /// Freestanding `#![no_std]` ELF binary image.
    NoStdElf,
    /// Static archive library (`.a`) linked into the harness.
    StaticArchive,
    /// Foreign-function-interface crate boundary.
    FfiCrate,
}

/// Deterministic avionics, tactical, or protection-bus protocol modeled by the twin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BusProtocol {
    /// `ARINC 429` unidirectional mark-33 digital information transfer bus.
    Arinc429,
    /// `ARINC 653` partitioned avionics application executive.
    Arinc653,
    /// `ARINC 664` (`AFDX`) avionics full-duplex switched Ethernet.
    Arinc664,
    /// `MIL-STD-1553B` dual-redundant command/response serial data bus.
    MilStd1553B,
    /// `CAN FD` controller area network with flexible data-rate frames.
    CanFd,
    /// `SpaceWire` high-speed spacecraft onboard link.
    SpaceWire,
    /// Deterministic submarine reactor trip interlock bus.
    ReactorTripBus,
}

/// Mandatory fail-closed protective response when a safety envelope is breached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FailClosedAction {
    /// Command an immediate reactor emergency shutdown (`SCRAM`).
    Scram,
    /// Revert flight control to protected alternate law.
    RevertToAlternateLaw,
    /// Freeze or zeroize physical actuator output channels.
    HaltActuator,
}

/// Top-level manifest header identifying the rig, schema, profile, and standard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RigHeader {
    /// Stable identifier for this verification rig definition.
    pub id: String,
    /// Manifest schema version; must equal [`RIG_SCHEMA_VERSION`].
    pub schema_version: String,
    /// Target domain profile.
    pub profile: TargetProfile,
    /// Governing assurance standard.
    pub standard: AssuranceStandard,
}

/// Description and zero-modification policy for the system under test (`SUT`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SutSpec {
    /// Human- and machine-readable name of the external `SUT`.
    pub name: String,
    /// Optional relative or absolute workspace root for source cartography.
    #[serde(default)]
    pub workspace_root: Option<String>,
    /// Packaging form of the `SUT` artifact.
    pub artifact_kind: SutArtifactKind,
    /// Pinned Rust toolchain identifier required for deterministic verification.
    pub frozen_toolchain: String,
    /// Non-negotiable invariant requiring zero modification to the `SUT` tree.
    pub zero_modification_required: bool,
}

/// Hard real-time, memory, and patrol-rollover contract bounds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContractsSpec {
    /// Deterministic bus protocol enforced across digital-twin frames.
    pub bus_protocol: BusProtocol,
    /// Maximum nominal frame period budget in microseconds (`> 0`).
    pub tick_budget_us: u64,
    /// Worst-case execution time budget in microseconds (`> 0` and `<= tick_budget_us`).
    pub wcet_budget_us: u64,
    /// Maximum stack allocation ceiling in bytes (`> 0`).
    pub max_stack_bytes: u64,
    /// Requires zero dynamic heap allocation after initialization.
    pub zero_heap_after_boot: bool,
    /// Requires zero net resident-set-size (`RSS`) drift across patrol cycles.
    pub zero_rss_drift: bool,
    /// Total patrol cycles defined in the mission envelope.
    pub patrol_cycles: u64,
    /// Patrol cycles actually delivered and exercised (`> 0` and `<= patrol_cycles`).
    pub delivered_patrol_cycles: u64,
}

/// Continuous signal envelope bound paired with its required fail-closed action.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SafetyEnvelope {
    /// Unique identifier for this envelope rule.
    pub id: String,
    /// Telemetry signal name monitored by [`crate::rig_compiler::graphlaw::GraphLawMonitor`].
    pub signal: String,
    /// Inclusive lower finite safety bound (`min_bound < max_bound`).
    pub min_bound: f64,
    /// Inclusive upper finite safety bound (`min_bound < max_bound`).
    pub max_bound: f64,
    /// Action required when the signal breaches `[min_bound, max_bound]`.
    pub fail_closed_action: FailClosedAction,
}

/// Digital-twin "bird" stage and combinatorial test-generation configuration.
///
/// Configures the rig lithography plane (`Iron`/`Copper`/`Power` bird toggles,
/// the `SMALT` loopback, the Aleph adversarial actor budget, and the `t`-way
/// covering-array strength mandated by the campaign contract).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "Matches the four independent bird stage toggles and cross-module contract."
)]
pub struct BirdsSpec {
    /// Enable Iron Bird nominal closed-loop kinematics/control ticks.
    pub iron_bird: bool,
    /// Enable Copper Bird bus fault injection (torn frames, CRC, floods, stale rings).
    pub copper_bird: bool,
    /// Enable Power Bird brownout and reset recovery testing.
    pub power_bird: bool,
    /// Enable `SMALT` loopback verification.
    pub smalt_loopback: bool,
    /// Bounded actor/step budget for Aleph adversarial state exploration.
    pub aleph_actor_budget: u32,
    /// Combinatorial `t`-way interaction strength (`1..=6`).
    pub t_way_strength: u8,
}

/// Adversarial campaign toggles and selected `NATO` assurance courts
/// (`N01`-`N20` registry identifiers) executed by the Plane 6 red-team and
/// Plane 8 attestation stages of the compiled rig.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "Matches the five independent adversarial campaign toggles and cross-module contract."
)]
pub struct AdversarialSpec {
    /// Enable static `CVE` symbol reachability analysis over cartography.
    pub cve_reachability: bool,
    /// Enable Rust undefined-behavior / `unsafe` surface hunting.
    pub rust_ub_hunter: bool,
    /// Enable supply-chain trojan pattern detection (`build.rs`, proc-macros, bidi).
    pub supply_chain_trojan: bool,
    /// Enable Byzantine multi-sensor spoof divergence campaigns.
    pub byzantine_sensor_spoof: bool,
    /// Enable single-event-upset (`SEU`) glitch and side-channel fault injection.
    pub seu_glitch_sidechannel: bool,
    /// Canonical `NATO` court names (`N01`..`N20`) to adjudicate and receipt.
    #[serde(default)]
    pub nato_courts: Vec<String>,
}

/// Cryptographic dossier sealing and `CTRT` ledger record requirements.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealingSpec {
    /// Post-quantum signature algorithm; must equal [`REQUIRED_SEAL_ALG`] or [`REQUIRED_CNSA2_SEAL_ALG`].
    pub algorithm: String,
    /// Fixed byte width of each serialized `CTRT` record; must equal [`REQUIRED_CTRT_BYTES`].
    pub ctrt_record_bytes: usize,
    /// Must be `true` to require a `BLAKE3` Merkle census of the `SUT`.
    pub require_merkle_census: bool,
    /// Declared [`KeyCustody`] classification carried onto the admitted manifest.
    #[serde(default = "default_key_custody")]
    pub key_custody: KeyCustody,
    /// Optional `NIST SP 800-208` stateful hash-based root-anchor hook.
    #[serde(default)]
    pub root_anchor: Option<RootAnchorHook>,
}

/// Serde default for [`SealingSpec::key_custody`]: production-safe CSPRNG custody.
#[must_use]
const fn default_key_custody() -> KeyCustody {
    KeyCustody::EphemeralCsprng
}

impl SealingSpec {
    /// Resolve the declared sealing algorithm string into a strongly typed [`SealSuite`].
    ///
    /// # Errors
    /// Returns [`RigError::InvalidSealingContract`] if `algorithm` is neither
    /// [`REQUIRED_SEAL_ALG`] (`"ML-DSA-65"`) nor [`REQUIRED_CNSA2_SEAL_ALG`] (`"ML-DSA-87"`).
    pub fn seal_suite(&self) -> Result<SealSuite, RigError> {
        match self.algorithm.as_str() {
            REQUIRED_SEAL_ALG => Ok(SealSuite::Fips204MlDsa65),
            REQUIRED_CNSA2_SEAL_ALG => Ok(SealSuite::Cnsa2MlDsa87),
            other => Err(RigError::InvalidSealingContract(format!(
                "expected sealing algorithm {REQUIRED_SEAL_ALG} or {REQUIRED_CNSA2_SEAL_ALG}, got {other}"
            ))),
        }
    }
}

/// Unadmitted verification-rig manifest parsed directly from `TOML`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RigManifest {
    /// Manifest header metadata.
    pub rig: RigHeader,
    /// External `SUT` specification and zero-modification policy.
    pub sut: SutSpec,
    /// Timing, memory, and patrol-cycle contracts.
    pub contracts: ContractsSpec,
    /// Non-empty set of monitored safety envelopes.
    #[serde(default)]
    pub envelopes: Vec<SafetyEnvelope>,
    /// Digital-twin bird toggles and `t`-way strength.
    pub birds: BirdsSpec,
    /// Adversarial campaigns and `NATO` court list.
    pub adversarial: AdversarialSpec,
    /// Cryptographic sealing and `CTRT` ledger parameters.
    pub sealing: SealingSpec,
}

/// Fail-closed typestate proof that a [`RigManifest`] passed every admission gate.
///
/// Fields are intentionally private so no downstream stage can forge or mutate
/// an admitted rig specification without going through [`RigManifest::admit`].
#[derive(Debug, Clone, PartialEq)]
pub struct AdmittedManifest {
    inner: RigManifest,
    nato_court_ids: Vec<CourtId>,
    manifest_digest: [u8; 32],
    seal_suite: SealSuite,
    key_custody: KeyCustody,
}

impl AdmittedManifest {
    /// Borrow the underlying admitted [`RigManifest`].
    #[must_use]
    pub const fn inner(&self) -> &RigManifest {
        &self.inner
    }

    /// Return the declared [`KeyCustody`] classification so the dossier plane
    /// can cap `GallStanding` (`DeterministicTestOnly` can never reach `Alive`).
    #[must_use]
    pub const fn key_custody(&self) -> KeyCustody {
        self.key_custody
    }

    /// Borrow the deduplicated, registry-validated [`CourtId`] sequence.
    #[must_use]
    pub fn nato_court_ids(&self) -> &[CourtId] {
        &self.nato_court_ids
    }

    /// Return the `BLAKE3` digest of the manifest's canonical `TOML` encoding.
    #[must_use]
    pub const fn manifest_digest(&self) -> [u8; 32] {
        self.manifest_digest
    }

    /// Return the admitted post-quantum [`SealSuite`] selected by this manifest.
    #[must_use]
    pub const fn seal_suite(&self) -> SealSuite {
        self.seal_suite
    }

    /// Render this admitted manifest in deterministic canonical `TOML` form.
    ///
    /// # Errors
    /// Returns [`RigError::SerializationFailure`] if `TOML` serialization fails.
    pub fn to_canonical_toml(&self) -> Result<String, RigError> {
        self.inner.to_canonical_toml()
    }

    /// Verify that this admitted manifest declares every mandatory telemetry
    /// channel required by its [`TargetProfile`].
    ///
    /// # Errors
    /// Returns [`RigError::VerificationFailed`] if any mandatory channel for
    /// `inner.rig.profile` is omitted from `inner.envelopes`, or
    /// [`RigError::EmptyEnvelopes`] if `inner.envelopes` is empty.
    pub fn verify_profile_channel_closure(&self) -> Result<(), RigError> {
        validate_profile_channel_closure(self.inner.rig.profile, &self.inner.envelopes)
    }
}

impl RigManifest {
    /// Parse a `TOML` manifest string and execute fail-closed admission.
    ///
    /// # Errors
    /// Returns [`RigError::ManifestParse`] if `TOML` decoding fails, or the
    /// typed admission refusal from [`Self::admit`] if any contract gate fails.
    pub fn from_toml_str(input: &str) -> Result<AdmittedManifest, RigError> {
        let manifest: Self =
            toml::from_str(input).map_err(|err| RigError::ManifestParse(err.to_string()))?;
        manifest.admit()
    }

    /// Admit this manifest into an [`AdmittedManifest`] or refuse fail-closed.
    ///
    /// # Errors
    /// Refuses with:
    /// - [`RigError::UnsupportedSchemaVersion`] if `rig.schema_version != RIG_SCHEMA_VERSION`
    /// - [`RigError::SutModificationForbidden`] if `!sut.zero_modification_required`
    /// - [`RigError::EmptyEnvelopes`] if `envelopes` is empty
    /// - [`RigError::DuplicateEnvelopeId`] if two envelopes share an `id`
    /// - [`RigError::InvalidEnvelopeBounds`] if bounds are non-finite or `min_bound >= max_bound`
    /// - [`RigError::InvalidBudget`] if timing, stack, or patrol budgets are invalid
    /// - [`RigError::InvalidCombinatorialStrength`] if `t_way_strength` is outside `1..=6`
    /// - [`RigError::InvalidSealingContract`] if sealing parameters violate `ML-DSA-65`/`ML-DSA-87`, `352`-byte CTRT, or Merkle requirements
    /// - [`RigError::EmptyNatoCourts`] if `adversarial.nato_courts` is empty
    /// - [`RigError::UnknownNatoCourt`] if any court name fails lookup in [`COURT_REGISTRY`]
    /// - [`RigError::SerializationFailure`] if canonical `TOML` encoding fails
    pub fn admit(self) -> Result<AdmittedManifest, RigError> {
        if self.rig.schema_version != RIG_SCHEMA_VERSION {
            return Err(RigError::UnsupportedSchemaVersion {
                expected: RIG_SCHEMA_VERSION.to_owned(),
                actual: self.rig.schema_version,
            });
        }

        if !self.sut.zero_modification_required {
            return Err(RigError::SutModificationForbidden);
        }

        validate_envelopes(&self.envelopes)?;
        validate_contracts(&self.contracts)?;

        if self.birds.t_way_strength == 0 || self.birds.t_way_strength > 6 {
            return Err(RigError::InvalidCombinatorialStrength(self.birds.t_way_strength));
        }

        let seal_suite = validate_sealing(&self.sealing)?;
        let nato_court_ids = resolve_nato_courts(&self.adversarial.nato_courts)?;

        let canonical = self.to_canonical_toml()?;
        let manifest_digest = *blake3::hash(canonical.as_bytes()).as_bytes();
        let key_custody = self.sealing.key_custody;

        Ok(AdmittedManifest {
            inner: self,
            nato_court_ids,
            manifest_digest,
            seal_suite,
            key_custody,
        })
    }

    /// Admit this manifest into an [`AdmittedManifest`] while enforcing strict
    /// [`TargetProfile`] telemetry channel closure.
    ///
    /// Unlike [`Self::admit`], which requires only at least one valid safety
    /// envelope, strict profile admission refuses manifests under
    /// [`TargetProfile::AerospaceFlightControl`] or
    /// [`TargetProfile::NavalNuclearPropulsion`] that omit any of the three
    /// canonical profile channels.
    ///
    /// # Errors
    /// Returns any refusal from [`Self::admit`], or
    /// [`RigError::VerificationFailed`] when any mandatory profile channel is
    /// missing from `envelopes`.
    pub fn admit_strict_profile(self) -> Result<AdmittedManifest, RigError> {
        let admitted = self.admit()?;
        admitted.verify_profile_channel_closure()?;
        Ok(admitted)
    }

    /// Render this manifest into deterministic canonical `TOML`.
    ///
    /// # Errors
    /// Returns [`RigError::SerializationFailure`] if `TOML` serialization fails.
    pub fn to_canonical_toml(&self) -> Result<String, RigError> {
        toml::to_string_pretty(self).map_err(|err| RigError::SerializationFailure(err.to_string()))
    }
}

/// Returns the canonical telemetry signal keys mandated by `profile`.
///
/// [`TargetProfile::AerospaceFlightControl`] mandates `aoa_deg`,
/// `load_factor_g`, and `pitch_cmd_deg`;
/// [`TargetProfile::NavalNuclearPropulsion`] mandates `neutron_flux_pct`,
/// `coolant_pressure_bar`, and `core_temp_c`; [`TargetProfile::Custom`]
/// requires at least one declared envelope without fixed key names.
#[must_use]
pub const fn required_profile_signals(profile: TargetProfile) -> &'static [&'static str] {
    match profile {
        TargetProfile::AerospaceFlightControl => {
            &[SIG_AOA_DEG, SIG_LOAD_FACTOR_G, SIG_PITCH_CMD_DEG]
        }
        TargetProfile::NavalNuclearPropulsion => {
            &[SIG_NEUTRON_FLUX_PCT, SIG_COOLANT_PRESSURE_BAR, SIG_CORE_TEMP_C]
        }
        TargetProfile::Custom => &[],
    }
}

/// Validates that `envelopes` covers every mandatory signal channel for `profile`.
///
/// # Errors
/// Returns [`RigError::EmptyEnvelopes`] if `envelopes` is empty, or
/// [`RigError::VerificationFailed`] if any signal in
/// [`required_profile_signals(profile)`] is omitted from `envelopes`.
pub fn validate_profile_channel_closure(
    profile: TargetProfile,
    envelopes: &[SafetyEnvelope],
) -> Result<(), RigError> {
    if envelopes.is_empty() {
        return Err(RigError::EmptyEnvelopes);
    }
    for &required_signal in required_profile_signals(profile) {
        if !envelopes.iter().any(|env| env.signal == required_signal) {
            return Err(RigError::VerificationFailed(format!(
                "profile {profile:?} strict channel closure requires safety envelope for `{required_signal}`"
            )));
        }
    }
    Ok(())
}

fn validate_envelopes(envelopes: &[SafetyEnvelope]) -> Result<(), RigError> {
    if envelopes.is_empty() {
        return Err(RigError::EmptyEnvelopes);
    }

    let mut seen_ids = BTreeSet::new();
    for envelope in envelopes {
        if !seen_ids.insert(envelope.id.as_str()) {
            return Err(RigError::DuplicateEnvelopeId(envelope.id.clone()));
        }
        if !envelope.min_bound.is_finite()
            || !envelope.max_bound.is_finite()
            || envelope.min_bound >= envelope.max_bound
        {
            return Err(RigError::InvalidEnvelopeBounds {
                id: envelope.id.clone(),
                min: envelope.min_bound,
                max: envelope.max_bound,
            });
        }
    }

    Ok(())
}

fn validate_contracts(contracts: &ContractsSpec) -> Result<(), RigError> {
    if contracts.tick_budget_us == 0 {
        return Err(RigError::InvalidBudget {
            field: "tick_budget_us",
            detail: "tick_budget_us must be greater than zero".to_owned(),
        });
    }
    if contracts.wcet_budget_us == 0 {
        return Err(RigError::InvalidBudget {
            field: "wcet_budget_us",
            detail: "wcet_budget_us must be greater than zero".to_owned(),
        });
    }
    if contracts.wcet_budget_us > contracts.tick_budget_us {
        return Err(RigError::InvalidBudget {
            field: "wcet_budget_us",
            detail: format!(
                "wcet_budget_us ({}) exceeds tick_budget_us ({})",
                contracts.wcet_budget_us, contracts.tick_budget_us
            ),
        });
    }
    if contracts.max_stack_bytes == 0 {
        return Err(RigError::InvalidBudget {
            field: "max_stack_bytes",
            detail: "max_stack_bytes must be greater than zero".to_owned(),
        });
    }
    if contracts.delivered_patrol_cycles == 0 {
        return Err(RigError::InvalidBudget {
            field: "delivered_patrol_cycles",
            detail: "delivered_patrol_cycles must be greater than zero".to_owned(),
        });
    }
    if contracts.delivered_patrol_cycles > contracts.patrol_cycles {
        return Err(RigError::InvalidBudget {
            field: "delivered_patrol_cycles",
            detail: format!(
                "delivered_patrol_cycles ({}) exceeds patrol_cycles ({})",
                contracts.delivered_patrol_cycles, contracts.patrol_cycles
            ),
        });
    }

    Ok(())
}

fn validate_sealing(sealing: &SealingSpec) -> Result<SealSuite, RigError> {
    let suite = sealing.seal_suite()?;
    if sealing.ctrt_record_bytes != REQUIRED_CTRT_BYTES {
        return Err(RigError::InvalidSealingContract(format!(
            "expected ctrt_record_bytes {REQUIRED_CTRT_BYTES}, got {}",
            sealing.ctrt_record_bytes
        )));
    }
    if !sealing.require_merkle_census {
        return Err(RigError::InvalidSealingContract(
            "require_merkle_census must be true".to_owned(),
        ));
    }

    Ok(suite)
}

fn resolve_nato_courts(court_names: &[String]) -> Result<Vec<CourtId>, RigError> {
    if court_names.is_empty() {
        return Err(RigError::EmptyNatoCourts);
    }

    let mut resolved = Vec::with_capacity(court_names.len());
    for raw in court_names {
        let trimmed = raw.trim();
        let court_id = COURT_REGISTRY
            .iter()
            .find(|entry| entry.id.canonical().eq_ignore_ascii_case(trimmed))
            .map(|entry| entry.id)
            .ok_or_else(|| RigError::UnknownNatoCourt(raw.clone()))?;
        if !resolved.contains(&court_id) {
            resolved.push(court_id);
        }
    }

    Ok(resolved)
}

/// Built-in reference `TOML` manifest for Airbus-style Sidekick/`PsyC` flight control.
///
/// Uses `Arinc653`, `Do178cLevelA`, `ML-DSA-65`, envelopes on `aoa_deg`,
/// `load_factor_g`, and `pitch_cmd_deg` with `RevertToAlternateLaw`, and
/// fast hermetic `NATO` courts `N01, N02, N04, N08, N09, N11, N12, N13, N16, N17, N18, N20`.
#[must_use]
pub const fn aerospace_flight_control_toml() -> &'static str {
    r#"[rig]
id = "airbus-psyc-flight-control-rig"
schema_version = "ctdd.rig.v1"
profile = "AerospaceFlightControl"
standard = "Do178cLevelA"

[sut]
name = "sidekick-psyc-prim-law"
artifact_kind = "NoStdElf"
frozen_toolchain = "nightly-2026-06-22"
zero_modification_required = true

[contracts]
bus_protocol = "Arinc653"
tick_budget_us = 10000
wcet_budget_us = 4500
max_stack_bytes = 65536
zero_heap_after_boot = true
zero_rss_drift = true
patrol_cycles = 1000
delivered_patrol_cycles = 1000

[[envelopes]]
id = "env-aoa"
signal = "aoa_deg"
min_bound = -5.0
max_bound = 15.0
fail_closed_action = "RevertToAlternateLaw"

[[envelopes]]
id = "env-load-factor"
signal = "load_factor_g"
min_bound = -1.0
max_bound = 2.5
fail_closed_action = "RevertToAlternateLaw"

[[envelopes]]
id = "env-pitch-cmd"
signal = "pitch_cmd_deg"
min_bound = -30.0
max_bound = 30.0
fail_closed_action = "RevertToAlternateLaw"

[birds]
iron_bird = true
copper_bird = true
power_bird = true
smalt_loopback = true
aleph_actor_budget = 64
t_way_strength = 3

[adversarial]
cve_reachability = true
rust_ub_hunter = true
supply_chain_trojan = true
byzantine_sensor_spoof = true
seu_glitch_sidechannel = true
nato_courts = ["N01", "N02", "N04", "N08", "N09", "N11", "N12", "N13", "N16", "N17", "N18", "N20"]

[sealing]
algorithm = "ML-DSA-65"
ctrt_record_bytes = 352
require_merkle_census = true
"#
}

/// Built-in reference `TOML` manifest for `SUBSAFE` naval nuclear reactor trip logic.
///
/// Uses `ReactorTripBus`, `Subsafe`, CNSA 2.0 `ML-DSA-87`, envelopes on
/// `neutron_flux_pct`, `coolant_pressure_bar`, and `core_temp_c` with `Scram`,
/// and fast hermetic `NATO` courts `N01, N03, N04, N08, N09, N11, N12, N13, N14, N15, N16, N20`.
#[must_use]
pub const fn naval_reactor_trip_toml() -> &'static str {
    r#"[rig]
id = "subsafe-reactor-trip-rig"
schema_version = "ctdd.rig.v1"
profile = "NavalNuclearPropulsion"
standard = "Subsafe"

[sut]
name = "subsafe-reactor-trip-interlock"
artifact_kind = "StaticArchive"
frozen_toolchain = "nightly-2026-06-22"
zero_modification_required = true

[contracts]
bus_protocol = "ReactorTripBus"
tick_budget_us = 5000
wcet_budget_us = 2000
max_stack_bytes = 32768
zero_heap_after_boot = true
zero_rss_drift = true
patrol_cycles = 2000
delivered_patrol_cycles = 2000

[[envelopes]]
id = "env-neutron-flux"
signal = "neutron_flux_pct"
min_bound = 0.0
max_bound = 105.0
fail_closed_action = "Scram"

[[envelopes]]
id = "env-coolant-pressure"
signal = "coolant_pressure_bar"
min_bound = 140.0
max_bound = 165.0
fail_closed_action = "Scram"

[[envelopes]]
id = "env-core-temp"
signal = "core_temp_c"
min_bound = 250.0
max_bound = 330.0
fail_closed_action = "Scram"

[birds]
iron_bird = true
copper_bird = true
power_bird = true
smalt_loopback = true
aleph_actor_budget = 64
t_way_strength = 3

[adversarial]
cve_reachability = true
rust_ub_hunter = true
supply_chain_trojan = true
byzantine_sensor_spoof = true
seu_glitch_sidechannel = true
nato_courts = ["N01", "N03", "N04", "N08", "N09", "N11", "N12", "N13", "N14", "N15", "N16", "N20"]

[sealing]
algorithm = "ML-DSA-87"
ctrt_record_bytes = 352
require_merkle_census = true
"#
}

/// Built-in reference `TOML` manifest for Mission Profile Charlie: combat
/// systems and legacy C/Ada-to-Rust tactical ports (`STANAG 4107`, CNSA 2.0,
/// `EAL7`, `DARPA TRACTOR`).
///
/// Uses `Custom` profile with `Stanag4107` standard, `CanFd` bus, `t = 6`
/// combinatorial strength, envelopes on `track_error_mrad` and
/// `safe_standoff_m` all carrying the mandatory `HaltActuator` fail-closed
/// action, CNSA 2.0 `ML-DSA-87` sealing with `EphemeralCsprng` custody and an
/// `XMSS` root anchor, and fast hermetic `NATO` courts
/// `N03, N07, N08, N09, N10, N14, N15, N17, N18, N20`.
#[must_use]
pub const fn combat_systems_charlie_toml() -> &'static str {
    r#"[rig]
id = "stanag-combat-systems-rig"
schema_version = "ctdd.rig.v1"
profile = "Custom"
standard = "Stanag4107"

[sut]
name = "legacy-c2-fire-control-port"
artifact_kind = "CargoWorkspace"
frozen_toolchain = "nightly-2026-06-22"
zero_modification_required = true

[contracts]
bus_protocol = "CanFd"
tick_budget_us = 20000
wcet_budget_us = 8000
max_stack_bytes = 131072
zero_heap_after_boot = true
zero_rss_drift = true
patrol_cycles = 500
delivered_patrol_cycles = 500

[[envelopes]]
id = "env-track-error"
signal = "track_error_mrad"
min_bound = -25.0
max_bound = 25.0
fail_closed_action = "HaltActuator"

[[envelopes]]
id = "env-safe-standoff"
signal = "safe_standoff_m"
min_bound = 100.0
max_bound = 50000.0
fail_closed_action = "HaltActuator"

[birds]
iron_bird = true
copper_bird = true
power_bird = true
smalt_loopback = true
aleph_actor_budget = 64
t_way_strength = 6

[adversarial]
cve_reachability = true
rust_ub_hunter = true
supply_chain_trojan = true
byzantine_sensor_spoof = true
seu_glitch_sidechannel = true
nato_courts = ["N03", "N07", "N08", "N09", "N10", "N14", "N15", "N17", "N18", "N20"]

[sealing]
algorithm = "ML-DSA-87"
ctrt_record_bytes = 352
require_merkle_census = true
key_custody = "EphemeralCsprng"
root_anchor = "XMSS"
"#
}

/// `sh:resultSeverity` IRI carried by every manifest admission refusal result.
pub const SHACL_VIOLATION_SEVERITY: &str = "http://www.w3.org/ns/shacl#Violation";

/// Standard SHACL constraint components referenced by `ontology/public/25-manifest-admission.ttl`.
mod shacl_component {
    /// `sh:SPARQLConstraintComponent` (budget positivity, WCET <= tick, envelope presence).
    pub const SPARQL: &str = "http://www.w3.org/ns/shacl#SPARQLConstraintComponent";
    /// `sh:LessThanConstraintComponent` (strict `min < max` envelope ordering).
    pub const LESS_THAN: &str = "http://www.w3.org/ns/shacl#LessThanConstraintComponent";
    /// `sh:MinInclusiveConstraintComponent` (finite lower envelope range).
    pub const MIN_INCLUSIVE: &str = "http://www.w3.org/ns/shacl#MinInclusiveConstraintComponent";
    /// `sh:MaxInclusiveConstraintComponent` (finite upper envelope range).
    pub const MAX_INCLUSIVE: &str = "http://www.w3.org/ns/shacl#MaxInclusiveConstraintComponent";
    /// `sh:InConstraintComponent` (court identifiers restricted to `N01`..`N20`).
    pub const IN: &str = "http://www.w3.org/ns/shacl#InConstraintComponent";
    /// `sh:MinCountConstraintComponent` (at least one court reference required).
    pub const MIN_COUNT: &str = "http://www.w3.org/ns/shacl#MinCountConstraintComponent";
}

/// The `sh:ValidationResult` projection of a manifest admission refusal.
///
/// Mirrors the addendum contract: every refusal is a standard validation result
/// with `sh:resultSeverity` [`SHACL_VIOLATION_SEVERITY`], a public
/// `sh:sourceConstraintComponent` IRI, an `sh:focusNode` IRI from the
/// `ni:///blake3;PLACEHOLDER-manifest-<slug>` namespace, and the typed refusal
/// message. Refusal classes with no modeling constraint component in
/// `ontology/public/25-manifest-admission.ttl` yield `None` (alignment mismatch,
/// never a fabricated component).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmissionValidationResult {
    /// `sh:focusNode` IRI of the refused manifest or envelope node.
    pub focus_node: String,
    /// `sh:sourceConstraintComponent` IRI from the admission `TBox`.
    pub source_constraint_component: &'static str,
    /// `sh:resultSeverity` IRI; always [`SHACL_VIOLATION_SEVERITY`].
    pub result_severity: &'static str,
    /// `sh:resultMessage`; the typed refusal diagnostic.
    pub result_message: String,
}

/// Returns the `sh:sourceConstraintComponent` modeling an admission refusal, or
/// `None` when `ontology/public/25-manifest-admission.ttl` does not model the
/// refusal class.
///
/// Envelope bounds are classified exactly like the `TBox` property shape:
/// non-finite values violate the inclusive numeric range, inverted ordering
/// violates `sh:lessThan`.
#[must_use]
pub const fn admission_constraint_component(refusal: &RigError) -> Option<&'static str> {
    match refusal {
        RigError::EmptyEnvelopes | RigError::InvalidBudget { .. } => Some(shacl_component::SPARQL),
        RigError::InvalidEnvelopeBounds { min, max, .. } => {
            if !min.is_finite() {
                Some(shacl_component::MIN_INCLUSIVE)
            } else if !max.is_finite() {
                Some(shacl_component::MAX_INCLUSIVE)
            } else {
                Some(shacl_component::LESS_THAN)
            }
        }
        RigError::UnknownNatoCourt(_) => Some(shacl_component::IN),
        RigError::EmptyNatoCourts => Some(shacl_component::MIN_COUNT),
        _ => None,
    }
}

/// Builds the [`AdmissionValidationResult`] projection of an admission refusal.
///
/// `plan_id` is the [`RigHeader::id`] slug; envelope-scoped refusals focus the
/// envelope's own node (`ni:///blake3;PLACEHOLDER-manifest-<envelope id>`),
/// plan-scoped refusals focus the plan node
/// (`ni:///blake3;PLACEHOLDER-manifest-<plan id>`). Returns `None` for refusal
/// classes the admission `TBox` does not model (reported as alignment mismatches).
#[must_use]
pub fn admission_validation_result(
    plan_id: &str,
    refusal: &RigError,
) -> Option<AdmissionValidationResult> {
    let component = admission_constraint_component(refusal)?;
    let focus_node = match refusal {
        RigError::InvalidEnvelopeBounds { id, .. } | RigError::DuplicateEnvelopeId(id) => {
            format!("ni:///blake3;PLACEHOLDER-manifest-{id}")
        }
        _ => format!("ni:///blake3;PLACEHOLDER-manifest-{plan_id}"),
    };
    Some(AdmissionValidationResult {
        focus_node,
        source_constraint_component: component,
        result_severity: SHACL_VIOLATION_SEVERITY,
        result_message: refusal.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn admit_err(manifest: RigManifest) -> Option<RigError> {
        manifest.admit().err()
    }

    #[test]
    fn aerospace_flight_control_admits_and_roundtrips() -> Result<(), RigError> {
        let admitted = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
        let inner = admitted.inner();

        assert_eq!(inner.rig.profile, TargetProfile::AerospaceFlightControl);
        assert_eq!(inner.rig.standard, AssuranceStandard::Do178cLevelA);
        assert_eq!(inner.contracts.bus_protocol, BusProtocol::Arinc653);
        assert_eq!(inner.envelopes.len(), 3);
        assert_eq!(admitted.seal_suite(), SealSuite::Fips204MlDsa65);
        assert_eq!(inner.sealing.seal_suite()?, SealSuite::Fips204MlDsa65);
        assert_eq!(inner.sealing.algorithm, REQUIRED_SEAL_ALG);
        assert_eq!(
            admitted.nato_court_ids(),
            &[
                CourtId::N01,
                CourtId::N02,
                CourtId::N04,
                CourtId::N08,
                CourtId::N09,
                CourtId::N11,
                CourtId::N12,
                CourtId::N13,
                CourtId::N16,
                CourtId::N17,
                CourtId::N18,
                CourtId::N20,
            ]
        );

        let canonical = admitted.to_canonical_toml()?;
        let reparsed = RigManifest::from_toml_str(&canonical)?;
        assert_eq!(admitted.manifest_digest(), reparsed.manifest_digest());
        assert_eq!(admitted.inner(), reparsed.inner());
        assert_eq!(admitted.seal_suite(), reparsed.seal_suite());
        Ok(())
    }

    #[test]
    fn naval_reactor_trip_admits_and_roundtrips() -> Result<(), RigError> {
        let admitted = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
        let inner = admitted.inner();

        assert_eq!(inner.rig.profile, TargetProfile::NavalNuclearPropulsion);
        assert_eq!(inner.rig.standard, AssuranceStandard::Subsafe);
        assert_eq!(inner.contracts.bus_protocol, BusProtocol::ReactorTripBus);
        assert_eq!(inner.envelopes.len(), 3);
        assert_eq!(admitted.seal_suite(), SealSuite::Cnsa2MlDsa87);
        assert_eq!(inner.sealing.seal_suite()?, SealSuite::Cnsa2MlDsa87);
        assert_eq!(inner.sealing.algorithm, REQUIRED_CNSA2_SEAL_ALG);
        assert_eq!(
            admitted.nato_court_ids(),
            &[
                CourtId::N01,
                CourtId::N03,
                CourtId::N04,
                CourtId::N08,
                CourtId::N09,
                CourtId::N11,
                CourtId::N12,
                CourtId::N13,
                CourtId::N14,
                CourtId::N15,
                CourtId::N16,
                CourtId::N20,
            ]
        );

        let canonical = admitted.to_canonical_toml()?;
        let reparsed = RigManifest::from_toml_str(&canonical)?;
        assert_eq!(admitted.manifest_digest(), reparsed.manifest_digest());
        assert_eq!(admitted.inner(), reparsed.inner());
        assert_eq!(admitted.seal_suite(), reparsed.seal_suite());
        Ok(())
    }

    #[test]
    fn refuses_malformed_toml() {
        let result = RigManifest::from_toml_str("not = [valid");
        assert!(matches!(result, Err(RigError::ManifestParse(_))));
    }

    #[test]
    fn refuses_unsupported_schema_version() -> Result<(), RigError> {
        let mut manifest =
            RigManifest::from_toml_str(aerospace_flight_control_toml())?.inner().clone();
        manifest.rig.schema_version = "ctdd.rig.v0".to_owned();
        assert!(matches!(admit_err(manifest), Some(RigError::UnsupportedSchemaVersion { .. })));
        Ok(())
    }

    #[test]
    fn refuses_sut_modification_allowed() -> Result<(), RigError> {
        let mut manifest =
            RigManifest::from_toml_str(aerospace_flight_control_toml())?.inner().clone();
        manifest.sut.zero_modification_required = false;
        assert!(matches!(admit_err(manifest), Some(RigError::SutModificationForbidden)));
        Ok(())
    }

    #[test]
    fn refuses_empty_and_duplicate_envelopes() -> Result<(), RigError> {
        let base = RigManifest::from_toml_str(aerospace_flight_control_toml())?.inner().clone();

        let mut empty = base.clone();
        empty.envelopes.clear();
        assert!(matches!(admit_err(empty), Some(RigError::EmptyEnvelopes)));

        let mut dup = base;
        if let Some(first) = dup.envelopes.first().cloned() {
            dup.envelopes.push(first);
        }
        assert!(matches!(admit_err(dup), Some(RigError::DuplicateEnvelopeId(_))));
        Ok(())
    }

    #[test]
    fn refuses_invalid_envelope_bounds() -> Result<(), RigError> {
        let base = RigManifest::from_toml_str(naval_reactor_trip_toml())?.inner().clone();

        for (min, max) in [
            (10.0, 10.0),
            (20.0, 10.0),
            (f64::NAN, 10.0),
            (0.0, f64::INFINITY),
            (f64::NEG_INFINITY, 10.0),
        ] {
            let mut m = base.clone();
            if let Some(first) = m.envelopes.first_mut() {
                first.min_bound = min;
                first.max_bound = max;
            }
            assert!(matches!(admit_err(m), Some(RigError::InvalidEnvelopeBounds { .. })));
        }
        Ok(())
    }

    #[test]
    fn refuses_invalid_budgets() -> Result<(), RigError> {
        let base = RigManifest::from_toml_str(naval_reactor_trip_toml())?.inner().clone();

        let mut m = base.clone();
        m.contracts.tick_budget_us = 0;
        assert!(matches!(
            admit_err(m),
            Some(RigError::InvalidBudget { field: "tick_budget_us", .. })
        ));

        let mut m = base.clone();
        m.contracts.wcet_budget_us = 0;
        assert!(matches!(
            admit_err(m),
            Some(RigError::InvalidBudget { field: "wcet_budget_us", .. })
        ));

        let mut m = base.clone();
        m.contracts.wcet_budget_us = m.contracts.tick_budget_us + 1;
        assert!(matches!(
            admit_err(m),
            Some(RigError::InvalidBudget { field: "wcet_budget_us", .. })
        ));

        let mut m = base.clone();
        m.contracts.max_stack_bytes = 0;
        assert!(matches!(
            admit_err(m),
            Some(RigError::InvalidBudget { field: "max_stack_bytes", .. })
        ));

        let mut m = base.clone();
        m.contracts.delivered_patrol_cycles = 0;
        assert!(matches!(
            admit_err(m),
            Some(RigError::InvalidBudget { field: "delivered_patrol_cycles", .. })
        ));

        let mut m = base;
        m.contracts.delivered_patrol_cycles = m.contracts.patrol_cycles + 1;
        assert!(matches!(
            admit_err(m),
            Some(RigError::InvalidBudget { field: "delivered_patrol_cycles", .. })
        ));
        Ok(())
    }

    #[test]
    fn refuses_invalid_combinatorial_strength() -> Result<(), RigError> {
        let base = RigManifest::from_toml_str(aerospace_flight_control_toml())?.inner().clone();

        for invalid in [0_u8, 7_u8] {
            let mut m = base.clone();
            m.birds.t_way_strength = invalid;
            assert!(matches!(
                admit_err(m),
                Some(RigError::InvalidCombinatorialStrength(v)) if v == invalid
            ));
        }

        for valid in [1_u8, 6_u8] {
            let mut m = base.clone();
            m.birds.t_way_strength = valid;
            assert!(m.admit().is_ok());
        }
        Ok(())
    }

    #[test]
    fn refuses_invalid_sealing_contract() -> Result<(), RigError> {
        let base = RigManifest::from_toml_str(aerospace_flight_control_toml())?.inner().clone();

        let mut m = base.clone();
        m.sealing.algorithm = "Ed25519".to_owned();
        assert!(matches!(admit_err(m), Some(RigError::InvalidSealingContract(_))));

        let mut m = base.clone();
        m.sealing.ctrt_record_bytes = 351;
        assert!(matches!(admit_err(m), Some(RigError::InvalidSealingContract(_))));

        let mut m = base;
        m.sealing.require_merkle_census = false;
        assert!(matches!(admit_err(m), Some(RigError::InvalidSealingContract(_))));
        Ok(())
    }

    #[test]
    fn refuses_empty_and_unknown_nato_courts_and_dedups_case_insensitively() -> Result<(), RigError>
    {
        let base = RigManifest::from_toml_str(aerospace_flight_control_toml())?.inner().clone();

        let mut empty = base.clone();
        empty.adversarial.nato_courts.clear();
        assert!(matches!(admit_err(empty), Some(RigError::EmptyNatoCourts)));

        let mut unknown = base.clone();
        unknown.adversarial.nato_courts.push("N99".to_owned());
        assert!(matches!(
            admit_err(unknown),
            Some(RigError::UnknownNatoCourt(ref name)) if name == "N99"
        ));

        let mut dedup = base;
        dedup.adversarial.nato_courts = vec!["n01".to_owned(), "N01".to_owned(), "n20".to_owned()];
        let admitted = dedup.admit()?;
        assert_eq!(admitted.nato_court_ids(), &[CourtId::N01, CourtId::N20]);
        Ok(())
    }

    #[test]
    fn seal_suite_and_key_custody_contracts() -> Result<(), RigError> {
        assert_eq!(SealSuite::Fips204MlDsa65.as_str(), "ML-DSA-65");
        assert_eq!(SealSuite::Cnsa2MlDsa87.as_str(), "ML-DSA-87");
        assert_eq!(SealSuite::Fips204MlDsa65.to_string(), "ML-DSA-65");
        assert_eq!(SealSuite::Cnsa2MlDsa87.to_string(), "ML-DSA-87");

        assert_eq!(KeyCustody::ExternalAffi.as_str(), "ExternalAffi");
        assert_eq!(KeyCustody::EphemeralCsprng.as_str(), "EphemeralCsprng");
        assert_eq!(KeyCustody::DeterministicTestOnly.as_str(), "DeterministicTestOnly");

        let mut aerospace =
            RigManifest::from_toml_str(aerospace_flight_control_toml())?.inner().clone();
        aerospace.sealing.algorithm = REQUIRED_CNSA2_SEAL_ALG.to_owned();
        let admitted_cnsa2 = aerospace.admit()?;
        assert_eq!(admitted_cnsa2.seal_suite(), SealSuite::Cnsa2MlDsa87);
        Ok(())
    }

    #[test]
    fn charlie_combat_systems_reference_carries_halt_actuator() -> Result<(), RigError> {
        let admitted = RigManifest::from_toml_str(combat_systems_charlie_toml())?;
        let inner = admitted.inner();

        assert_eq!(inner.rig.profile, TargetProfile::Custom);
        assert_eq!(inner.rig.standard, AssuranceStandard::Stanag4107);
        assert_eq!(inner.birds.t_way_strength, 6);
        assert!(!inner.envelopes.is_empty());
        assert!(inner
            .envelopes
            .iter()
            .all(|env| env.fail_closed_action == FailClosedAction::HaltActuator));
        assert_eq!(admitted.seal_suite(), SealSuite::Cnsa2MlDsa87);
        assert_eq!(admitted.key_custody(), KeyCustody::EphemeralCsprng);
        assert_eq!(inner.sealing.root_anchor, Some(RootAnchorHook::Xmss));

        let canonical = admitted.to_canonical_toml()?;
        let reparsed = RigManifest::from_toml_str(&canonical)?;
        assert_eq!(admitted.manifest_digest(), reparsed.manifest_digest());
        Ok(())
    }

    #[test]
    fn root_anchor_typed_option_parses_and_refuses_unknown_values() -> Result<(), RigError> {
        let base = RigManifest::from_toml_str(combat_systems_charlie_toml())?.inner().clone();
        assert_eq!(base.sealing.root_anchor, Some(RootAnchorHook::Xmss));

        let mut lms = base.clone();
        lms.sealing.root_anchor = Some(RootAnchorHook::Lms);
        assert_eq!(lms.admit()?.inner().sealing.root_anchor, Some(RootAnchorHook::Lms));
        assert_eq!(RootAnchorHook::Lms.to_string(), "LMS");
        assert_eq!(RootAnchorHook::Xmss.to_string(), "XMSS");

        let mut detached = base;
        detached.sealing.root_anchor = None;
        assert!(detached.admit()?.inner().sealing.root_anchor.is_none());

        let bad_toml = combat_systems_charlie_toml().replacen(
            "root_anchor = \"XMSS\"",
            "root_anchor = \"SPHINCS\"",
            1,
        );
        assert!(matches!(RigManifest::from_toml_str(&bad_toml), Err(RigError::ManifestParse(_))));
        Ok(())
    }

    #[test]
    fn key_custody_parses_and_is_carried_on_admitted_manifest() -> Result<(), RigError> {
        assert_eq!("ExternalAffi".parse::<KeyCustody>()?, KeyCustody::ExternalAffi);
        assert_eq!("EphemeralCsprng".parse::<KeyCustody>()?, KeyCustody::EphemeralCsprng);
        assert_eq!(
            "DeterministicTestOnly".parse::<KeyCustody>()?,
            KeyCustody::DeterministicTestOnly
        );
        assert!(matches!(
            "deterministic-test-only".parse::<KeyCustody>(),
            Err(RigError::InvalidSealingContract(_))
        ));

        // Omitted field defaults to production-safe CSPRNG custody.
        let aero = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
        assert_eq!(aero.key_custody(), KeyCustody::EphemeralCsprng);

        // Declared custody is carried verbatim onto the admitted manifest.
        let mut test_only =
            RigManifest::from_toml_str(combat_systems_charlie_toml())?.inner().clone();
        test_only.sealing.key_custody = KeyCustody::DeterministicTestOnly;
        assert_eq!(test_only.admit()?.key_custody(), KeyCustody::DeterministicTestOnly);

        let mut external =
            RigManifest::from_toml_str(combat_systems_charlie_toml())?.inner().clone();
        external.sealing.key_custody = KeyCustody::ExternalAffi;
        assert_eq!(external.admit()?.key_custody(), KeyCustody::ExternalAffi);
        Ok(())
    }

    #[test]
    fn mission_profiles_alpha_bravo_charlie_carry_mandatory_fail_closed_actions(
    ) -> Result<(), RigError> {
        let mandatory = [
            (aerospace_flight_control_toml(), FailClosedAction::RevertToAlternateLaw),
            (naval_reactor_trip_toml(), FailClosedAction::Scram),
            (combat_systems_charlie_toml(), FailClosedAction::HaltActuator),
        ];
        for (raw_toml, action) in mandatory {
            let admitted = RigManifest::from_toml_str(raw_toml)?;
            assert!(!admitted.inner().envelopes.is_empty());
            assert!(admitted.inner().envelopes.iter().all(|env| env.fail_closed_action == action));
        }
        Ok(())
    }

    #[test]
    fn shacl_validation_results_carry_tbox_components_and_focus_nodes() -> Result<(), RigError> {
        let plan_id = "airbus-psyc-flight-control-rig";
        let plan_node = "ni:///blake3;PLACEHOLDER-manifest-airbus-psyc-flight-control-rig";

        let mut bounds =
            RigManifest::from_toml_str(aerospace_flight_control_toml())?.inner().clone();
        if let Some(first) = bounds.envelopes.first_mut() {
            first.max_bound = f64::INFINITY;
        }
        let bounds_err = admit_err(bounds).ok_or_else(|| {
            RigError::VerificationFailed("expected InvalidEnvelopeBounds refusal".to_owned())
        })?;
        let bounds_result = admission_validation_result(plan_id, &bounds_err).ok_or_else(|| {
            RigError::VerificationFailed(
                "expected SHACL result for envelope bounds refusal".to_owned(),
            )
        })?;
        assert_eq!(
            bounds_result.source_constraint_component,
            "http://www.w3.org/ns/shacl#MaxInclusiveConstraintComponent"
        );
        assert_eq!(bounds_result.result_severity, SHACL_VIOLATION_SEVERITY);
        assert!(
            bounds_result.focus_node.starts_with("ni:///blake3;PLACEHOLDER-manifest-env-"),
            "envelope refusals focus the envelope node, got {}",
            bounds_result.focus_node
        );

        let mut inverted =
            RigManifest::from_toml_str(aerospace_flight_control_toml())?.inner().clone();
        if let Some(first) = inverted.envelopes.first_mut() {
            first.min_bound = 10.0;
            first.max_bound = -10.0;
        }
        let inverted_err = admit_err(inverted).ok_or_else(|| {
            RigError::VerificationFailed("expected inverted-bounds refusal".to_owned())
        })?;
        assert!(
            matches!(
                admission_constraint_component(&inverted_err),
                Some("http://www.w3.org/ns/shacl#LessThanConstraintComponent")
            ),
            "inverted bounds map onto sh:lessThan"
        );

        let mut budgets =
            RigManifest::from_toml_str(aerospace_flight_control_toml())?.inner().clone();
        budgets.contracts.wcet_budget_us = budgets.contracts.tick_budget_us + 1;
        let budget_err = admit_err(budgets).ok_or_else(|| {
            RigError::VerificationFailed("expected InvalidBudget refusal".to_owned())
        })?;
        let budget_result = admission_validation_result(plan_id, &budget_err).ok_or_else(|| {
            RigError::VerificationFailed("expected SHACL result for budget refusal".to_owned())
        })?;
        assert_eq!(
            budget_result.source_constraint_component,
            "http://www.w3.org/ns/shacl#SPARQLConstraintComponent"
        );
        assert_eq!(budget_result.focus_node, plan_node);

        let mut courts =
            RigManifest::from_toml_str(aerospace_flight_control_toml())?.inner().clone();
        courts.adversarial.nato_courts.push("N99".to_owned());
        let court_err = admit_err(courts).ok_or_else(|| {
            RigError::VerificationFailed("expected UnknownNatoCourt refusal".to_owned())
        })?;
        assert!(
            matches!(
                admission_constraint_component(&court_err),
                Some("http://www.w3.org/ns/shacl#InConstraintComponent")
            ),
            "unknown courts map onto sh:in"
        );

        let mut empty_courts =
            RigManifest::from_toml_str(aerospace_flight_control_toml())?.inner().clone();
        empty_courts.adversarial.nato_courts.clear();
        let empty_courts_err = admit_err(empty_courts).ok_or_else(|| {
            RigError::VerificationFailed("expected EmptyNatoCourts refusal".to_owned())
        })?;
        assert!(
            matches!(
                admission_constraint_component(&empty_courts_err),
                Some("http://www.w3.org/ns/shacl#MinCountConstraintComponent")
            ),
            "empty court lists map onto sh:minCount"
        );

        // Refusal classes with no modeling TBox component yield None (alignment
        // mismatch is reported, never a fabricated component).
        let mut schema =
            RigManifest::from_toml_str(aerospace_flight_control_toml())?.inner().clone();
        schema.rig.schema_version = "ctdd.rig.v0".to_owned();
        let schema_err = admit_err(schema).ok_or_else(|| {
            RigError::VerificationFailed("expected UnsupportedSchemaVersion refusal".to_owned())
        })?;
        assert!(admission_constraint_component(&schema_err).is_none());
        assert!(admission_validation_result(plan_id, &schema_err).is_none());

        Ok(())
    }

    #[test]
    fn admit_strict_profile_refuses_omitted_profile_channels_while_admit_stays_compatible(
    ) -> Result<(), RigError> {
        let mut aero_truncated =
            RigManifest::from_toml_str(aerospace_flight_control_toml())?.inner().clone();
        aero_truncated.envelopes.truncate(1);
        assert!(aero_truncated.clone().admit().is_ok());
        assert!(matches!(
            aero_truncated.admit_strict_profile(),
            Err(RigError::VerificationFailed(_))
        ));

        let mut naval_truncated =
            RigManifest::from_toml_str(naval_reactor_trip_toml())?.inner().clone();
        naval_truncated.envelopes.truncate(2);
        assert!(naval_truncated.clone().admit().is_ok());
        assert!(matches!(
            naval_truncated.admit_strict_profile(),
            Err(RigError::VerificationFailed(_))
        ));

        let aero_full =
            RigManifest::from_toml_str(aerospace_flight_control_toml())?.inner().clone();
        assert!(aero_full.admit_strict_profile().is_ok());

        let naval_full = RigManifest::from_toml_str(naval_reactor_trip_toml())?.inner().clone();
        assert!(naval_full.admit_strict_profile().is_ok());

        let charlie_full =
            RigManifest::from_toml_str(combat_systems_charlie_toml())?.inner().clone();
        assert!(charlie_full.admit_strict_profile().is_ok());
        Ok(())
    }
}
