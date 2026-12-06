#![cfg(feature = "rig-compiler")]
//! Normative international public ontology bindings with zero private namespaces.
//!
//! Projects deterministic runtime artifacts ([`SovereignDossierBundle`]) onto
//! `SPDX 3.0.1`, `PROV-O`, `P-PLAN`, `SOSA`/`SSN`, `QUDT`, `ODRL 2.2`, `AIRO`,
//! `OSLC QM/RM`, `EARL 1.0`, `OMG SACM 2.3`, `IEEE OCEL 2.0`, `DQV`,
//! `W3C Verifiable Credentials 2.0`, and `EDM Council FIBO` using strictly
//! canonical `TOML` and binary wire shapes (`sh:order`) with zero runtime `RDF`
//! parser overhead and zero `serde_json`.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::ledger::signing::signer::PUBLIC_KEY_LEN;
use crate::nato::court::Verdict as NatoVerdict;
use crate::rig_compiler::adversarial::ReachabilityVerdict;
use crate::rig_compiler::error::{GallStanding, RigError, RigVerdict};
use crate::rig_compiler::manifest::{
    KeyCustody, SealSuite, TargetProfile, SIG_AOA_DEG, SIG_COOLANT_PRESSURE_BAR, SIG_CORE_TEMP_C,
    SIG_LOAD_FACTOR_G, SIG_NEUTRON_FLUX_PCT, SIG_PITCH_CMD_DEG,
};
use crate::rig_compiler::pipeline::{SovereignDossierBundle, CNSA2_PK_LEN};

const BLAKE3_HEX_LEN: usize = 64;
const NI_BLAKE3_PREFIX: &str = "ni:///blake3;";
const DID_KEY_Z_PREFIX: &str = "did:key:z";
const MULTICODEC_MLDSA65: [u8; 2] = [0x12, 0x05];
const MULTICODEC_MLDSA87: [u8; 2] = [0x12, 0x06];
const DID_DOMAIN_TAG: &[u8] = b"ctdd-multikey-did-v1";
const BASE58_ALPHABET: &[u8; 58] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";

/// Normative international public ontology prefixes (`v26.11.30` zero-private-namespace `TBox`).
pub const PUBLIC_ONTOLOGY_PREFIXES: &[(&str, &str)] = &[
    ("prov", "http://www.w3.org/ns/prov#"),
    ("p-plan", "http://purl.org/net/p-plan#"),
    ("spdx-core", "https://spdx.org/rdf/3.0.1/terms/Core/"),
    ("spdx-sw", "https://spdx.org/rdf/3.0.1/terms/Software/"),
    ("spdx-sec", "https://spdx.org/rdf/3.0.1/terms/Security/"),
    ("spdx-build", "https://spdx.org/rdf/3.0.1/terms/Build/"),
    ("sosa", "http://www.w3.org/ns/sosa/"),
    ("ssn", "http://www.w3.org/ns/ssn/"),
    ("ssn-system", "http://www.w3.org/ns/ssn/systems/"),
    ("qudt", "http://qudt.org/schema/qudt/"),
    ("unit", "http://qudt.org/vocab/unit/"),
    ("qk", "http://qudt.org/vocab/quantitykind/"),
    ("time", "http://www.w3.org/2006/time#"),
    ("sh", "http://www.w3.org/ns/shacl#"),
    ("odrl", "http://www.w3.org/ns/odrl/2/"),
    ("airo", "https://w3id.org/airo#"),
    ("oslc_qm", "http://open-services.net/ns/qm#"),
    ("oslc_rm", "http://open-services.net/ns/rm#"),
    ("earl", "http://www.w3.org/ns/earl#"),
    ("sacm", "https://www.omg.org/spec/SACM/"),
    ("ocel", "https://ocel-standard.org/ontology/"),
    ("dqv", "http://www.w3.org/ns/dqv#"),
    ("cred", "https://www.w3.org/2018/credentials#"),
    ("sec", "https://w3id.org/security#"),
    ("fibo-ctr", "https://spec.edmcouncil.org/fibo/ontology/FND/Agreements/Contracts/"),
    ("fibo-lcap", "https://spec.edmcouncil.org/fibo/ontology/FND/Law/LegalCapacity/"),
    ("xsd", "http://www.w3.org/2001/XMLSchema#"),
];

/// `sh:order`-indexed fixed byte-offset schema for the `352`-byte `CTRT` binary wire record.
pub const CTRT_SH_ORDER_BYTES: &[(&str, u32, usize)] = &[
    ("spdx-core:standardName", 1, 4),
    ("spdx-core:specVersion", 2, 2),
    ("earl:mode", 3, 10),
    ("p-plan:Variable", 4, 8),
    ("spdx-core:verifiedUsing", 5, 32),
    ("prov:wasDerivedFrom", 6, 32),
    ("time:inXSDDateTimeStamp", 7, 8),
    ("prov:wasGeneratedBy", 8, 8),
    ("dqv:value", 9, 8),
    ("ssn-system:Latency", 10, 8),
    ("ssn-system:Condition", 11, 1),
    ("earl:outcome", 12, 1),
    ("ssn-system:SurvivalRange", 13, 1),
    ("sh:order", 14, 1),
    ("spdx-sec:VexAssessmentRelationship", 15, 32),
    ("spdx-core:creationInfo", 16, 32),
    ("prov:wasRevisionOf", 17, 32),
    ("oslc_qm:title", 18, 84),
    ("sh:closed", 19, 16),
    ("sec:proofValue", 20, 32),
];

/// `sh:order`-indexed bit-offset schema for the packed `64`-bit `OCEL64` event word.
pub const OCEL64_SH_ORDER_BITS: &[(&str, u32, u8)] = &[
    ("ocel:eventType", 1, 8),
    ("earl:outcome", 2, 8),
    ("ocel:eventObjects", 3, 16),
    ("time:numericPosition", 4, 32),
];

/// Returns the total byte width summed from [`CTRT_SH_ORDER_BYTES`] (`352`).
#[must_use]
pub const fn ctrt_sh_order_total_bytes() -> usize {
    let mut sum = 0usize;
    let mut idx = 0usize;
    while idx < CTRT_SH_ORDER_BYTES.len() {
        sum += CTRT_SH_ORDER_BYTES[idx].2;
        idx += 1;
    }
    sum
}

/// Returns the total bit width summed from [`OCEL64_SH_ORDER_BITS`] (`64`).
#[must_use]
pub const fn ocel64_sh_order_total_bits() -> u8 {
    let mut sum = 0u8;
    let mut idx = 0usize;
    while idx < OCEL64_SH_ORDER_BITS.len() {
        sum += OCEL64_SH_ORDER_BITS[idx].2;
        idx += 1;
    }
    sum
}

/// IETF `RFC 6920` Named Information URI (`ni:///blake3;<64-lower-hex>`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct NamedInfoUri(String);

impl NamedInfoUri {
    /// Encodes raw `BLAKE3` digest bytes as `ni:///blake3;<64-lower-hex>`.
    #[must_use]
    pub fn from_blake3_bytes(digest: [u8; 32]) -> Self {
        Self(format!("{NI_BLAKE3_PREFIX}{}", hex::encode(digest)))
    }

    /// Validates a 64-character hex digest and constructs `ni:///blake3;<digest>`.
    ///
    /// # Errors
    /// Returns [`RigError::VerificationFailed`] if `hex_digest` is not 64 ASCII
    /// hexadecimal characters.
    pub fn from_blake3_hex(hex_digest: &str) -> Result<Self, RigError> {
        let trimmed = hex_digest.trim();
        if trimmed.len() != BLAKE3_HEX_LEN || !trimmed.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(RigError::VerificationFailed(format!(
                "invalid blake3 hex digest length or characters for RFC 6920 URI: {trimmed}"
            )));
        }
        Ok(Self(format!("{NI_BLAKE3_PREFIX}{}", trimmed.to_ascii_lowercase())))
    }

    /// Parses and validates an existing `ni:///blake3;<64-hex>` string.
    ///
    /// # Errors
    /// Returns [`RigError::VerificationFailed`] if `raw` does not begin with
    /// `ni:///blake3;` or carries an invalid `BLAKE3` digest.
    pub fn parse(raw: &str) -> Result<Self, RigError> {
        let trimmed = raw.trim();
        let Some(rest) = trimmed.strip_prefix(NI_BLAKE3_PREFIX) else {
            return Err(RigError::VerificationFailed(format!(
                "RFC 6920 URI must begin with {NI_BLAKE3_PREFIX}: {trimmed}"
            )));
        };
        Self::from_blake3_hex(rest)
    }

    /// Returns the canonical URI string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// W3C `did:key:z...` multikey decentralized identifier bound to a post-quantum
/// verifying key.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct MultikeyDid(String);

impl MultikeyDid {
    /// Derives a deterministic `did:key:z...` identifier from an exact-length
    /// `ML-DSA-65` (`1952`B) or `ML-DSA-87` (`2592`B) public key.
    ///
    /// # Errors
    /// Returns [`RigError::SealFailure`] if `public_key_bytes.len()` does not
    /// match the selected [`SealSuite`].
    pub fn from_public_key(suite: SealSuite, public_key_bytes: &[u8]) -> Result<Self, RigError> {
        let (expected_len, codec) = match suite {
            SealSuite::Fips204MlDsa65 => (PUBLIC_KEY_LEN, MULTICODEC_MLDSA65),
            SealSuite::Cnsa2MlDsa87 => (CNSA2_PK_LEN, MULTICODEC_MLDSA87),
        };
        if public_key_bytes.len() != expected_len {
            return Err(RigError::SealFailure(format!(
                "{} multikey DID expects {expected_len}-byte public key, got {}",
                suite.as_str(),
                public_key_bytes.len()
            )));
        }

        let mut hasher = blake3::Hasher::new();
        hasher.update(DID_DOMAIN_TAG);
        hasher.update(&codec);
        hasher.update(public_key_bytes);
        let digest = hasher.finalize();

        let mut payload = [0u8; 34];
        payload[0] = codec[0];
        payload[1] = codec[1];
        payload[2..].copy_from_slice(digest.as_bytes());
        Ok(Self(format!("{DID_KEY_Z_PREFIX}{}", encode_base58btc(&payload))))
    }

    /// Validates an existing `did:key:z...` identifier.
    ///
    /// # Errors
    /// Returns [`RigError::SealFailure`] if the string is not a syntactically
    /// valid base58btc `did:key` URI.
    pub fn parse(raw: &str) -> Result<Self, RigError> {
        let trimmed = raw.trim();
        let Some(encoded) = trimmed.strip_prefix(DID_KEY_Z_PREFIX) else {
            return Err(RigError::SealFailure(format!(
                "multikey DID must start with {DID_KEY_Z_PREFIX}: {trimmed}"
            )));
        };
        if encoded.len() < 16 || !encoded.bytes().all(|byte| BASE58_ALPHABET.contains(&byte)) {
            return Err(RigError::SealFailure(format!(
                "invalid base58btc payload in multikey DID: {trimmed}"
            )));
        }
        Ok(Self(trimmed.to_owned()))
    }

    /// Returns the canonical DID string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Normative `QUDT 2.1` unit taxonomy for physical and compute signals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum QudtUnit {
    /// Angular degree (`unit:DEG`, `qk:Angle`).
    Deg,
    /// Gravitational acceleration (`unit:G`, `qk:LinearAcceleration`).
    G,
    /// Bar pressure (`unit:BAR`, `qk:Pressure`).
    Bar,
    /// Degree Celsius (`unit:DEG_C`, `qk:ThermodynamicTemperature`).
    DegC,
    /// Dimensionless percentage (`unit:PERCENT`, `qk:DimensionlessRatio`).
    Percent,
    /// Microsecond duration (`unit:MicroSEC`, `qk:Time`).
    MicroSec,
    /// Byte information size (`unit:BYTE`, `qk:InformationEntropy`).
    Byte,
}

impl QudtUnit {
    /// Returns the exact normative `QUDT` unit IRI.
    #[must_use]
    pub const fn unit_iri(self) -> &'static str {
        match self {
            Self::Deg => "http://qudt.org/vocab/unit/DEG",
            Self::G => "http://qudt.org/vocab/unit/G",
            Self::Bar => "http://qudt.org/vocab/unit/BAR",
            Self::DegC => "http://qudt.org/vocab/unit/DEG_C",
            Self::Percent => "http://qudt.org/vocab/unit/PERCENT",
            Self::MicroSec => "http://qudt.org/vocab/unit/MicroSEC",
            Self::Byte => "http://qudt.org/vocab/unit/BYTE",
        }
    }

    /// Returns the exact normative `QUDT` quantity-kind IRI.
    #[must_use]
    pub const fn quantity_kind_iri(self) -> &'static str {
        match self {
            Self::Deg => "http://qudt.org/vocab/quantitykind/Angle",
            Self::G => "http://qudt.org/vocab/quantitykind/LinearAcceleration",
            Self::Bar => "http://qudt.org/vocab/quantitykind/Pressure",
            Self::DegC => "http://qudt.org/vocab/quantitykind/ThermodynamicTemperature",
            Self::Percent => "http://qudt.org/vocab/quantitykind/DimensionlessRatio",
            Self::MicroSec => "http://qudt.org/vocab/quantitykind/Time",
            Self::Byte => "http://qudt.org/vocab/quantitykind/InformationEntropy",
        }
    }

    /// Maps a canonical telemetry signal identifier to its `QUDT` unit.
    #[must_use]
    pub fn for_signal(signal_name: &str) -> Option<Self> {
        match signal_name {
            SIG_AOA_DEG | SIG_PITCH_CMD_DEG | "alpha_deg" => Some(Self::Deg),
            SIG_LOAD_FACTOR_G => Some(Self::G),
            SIG_COOLANT_PRESSURE_BAR | "primary_pressure_bar" => Some(Self::Bar),
            SIG_CORE_TEMP_C | "core_delta_t_c" => Some(Self::DegC),
            SIG_NEUTRON_FLUX_PCT => Some(Self::Percent),
            "wcet_us" | "mean_execution_us" => Some(Self::MicroSec),
            "rss_delta_bytes" | "delta_rss_bytes" => Some(Self::Byte),
            _ => None,
        }
    }
}

/// Standard `W3C EARL 1.0` outcome classification (`earl:passed` / `earl:failed` /
/// `earl:cantTell`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EarlOutcome {
    /// Maps to `http://www.w3.org/ns/earl#passed`.
    Passed,
    /// Maps to `http://www.w3.org/ns/earl#failed`.
    Failed,
    /// Maps to `http://www.w3.org/ns/earl#cantTell`.
    CantTell,
}

impl EarlOutcome {
    /// Returns the normative `W3C EARL 1.0` outcome IRI.
    #[must_use]
    pub const fn iri(self) -> &'static str {
        match self {
            Self::Passed => "http://www.w3.org/ns/earl#passed",
            Self::Failed => "http://www.w3.org/ns/earl#failed",
            Self::CantTell => "http://www.w3.org/ns/earl#cantTell",
        }
    }

    /// Converts a [`RigVerdict`] into [`Self`].
    #[must_use]
    pub const fn from_rig_verdict(verdict: RigVerdict) -> Self {
        match verdict {
            RigVerdict::Pass => Self::Passed,
            RigVerdict::Fail => Self::Failed,
            RigVerdict::Refused => Self::CantTell,
        }
    }

    /// Converts a `NATO` [`NatoVerdict`] into [`Self`].
    #[must_use]
    pub const fn from_nato_verdict(verdict: NatoVerdict) -> Self {
        match verdict {
            NatoVerdict::Pass => Self::Passed,
            NatoVerdict::Fail => Self::Failed,
            NatoVerdict::Refused => Self::CantTell,
        }
    }

    /// Converts [`Self`] back into [`RigVerdict`].
    #[must_use]
    pub const fn to_rig_verdict(self) -> RigVerdict {
        match self {
            Self::Passed => RigVerdict::Pass,
            Self::Failed => RigVerdict::Fail,
            Self::CantTell => RigVerdict::Refused,
        }
    }
}

/// `[spdx_sw]` section projecting cold SUT snapshot Merkle identity & VEX records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpdxSbomSection {
    /// Content-addressed `RFC 6920` subject URI (`ni:///blake3;<root>`).
    pub subject_ni_uri: String,
    /// Canonical algorithm (`"blake3"`).
    pub hash_algorithm: String,
    /// Whether `E_pre` and `E_post` `prov:alternateOf` snapshots matched cleanly.
    pub pre_post_immutable: bool,
    /// Total files hashed into the `spdx-sw:Sbom`.
    pub file_count: usize,
    /// Total bytes across all hashed snapshot files.
    pub total_bytes: u64,
    /// Total locked packages observed in `Cargo.lock`.
    pub locked_package_count: usize,
    /// `SPDX 3.0.1` VEX vulnerability assessment relationships.
    #[serde(default)]
    pub vex_assessments: Vec<SpdxVexRecord>,
}

/// Single `SPDX 3.0.1` `VEX` relationship entry (`Affected` or `NotAffected`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpdxVexRecord {
    /// Vulnerability identifier (`CVE-*` / `RUSTSEC-*`).
    pub cve_id: String,
    /// Normative `SPDX 3.0.1` relationship class IRI.
    pub relationship_class: String,
    /// Normative `VEX` justification or exploit cassette URI.
    pub justification_or_cassette: String,
}

/// `[p_plan]` section capturing deterministic lithography & `OSLC QM` plan identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PPlanSection {
    /// Admitted rig plan URI (`ni:///blake3;<plan_digest>`).
    pub plan_ni_uri: String,
    /// Manifest digest URI (`ni:///blake3;<manifest_digest>`).
    pub manifest_ni_uri: String,
    /// `OSLC RM` governing standard name (`Do178cLevelA` / `Subsafe` / `Stanag4107`).
    pub requirement_collection: String,
    /// `sh:ValidationReport` conformance truth value (`true` for admitted plans).
    pub shacl_conforms: bool,
    /// Enabled digital-twin platform steps (`p-plan:Step`).
    #[serde(default)]
    pub enabled_steps: Vec<String>,
}

/// Single `[[ssn_system_operating_range]]` bound paired with `QUDT` unit & `AIRO` control.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SsnOperatingRangeRecord {
    /// Signal identifier (`sosa:ActuatableProperty`).
    pub signal: String,
    /// Normative `QUDT` unit IRI.
    pub qudt_unit_iri: String,
    /// Normative `QUDT` quantity-kind IRI.
    pub qudt_quantity_kind_iri: String,
    /// Inclusive lower operating bound.
    pub min_inclusive: f64,
    /// Inclusive upper operating bound.
    pub max_inclusive: f64,
    /// Coupled `odrl:obligation` / `airo:RiskControl` mitigation action.
    pub airo_risk_control: String,
}

/// Single `[[earl_assertion]]` entry representing a live `NATO` court execution (`N01`..`N20`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EarlAssertionRecord {
    /// Normative court identifier (`N01`..`N20`).
    pub court_id: String,
    /// Normative `earl:test` IRI suffix.
    pub test_criterion: String,
    /// Content-addressed `earl:subject` URI.
    pub subject_ni_uri: String,
    /// Normative `W3C EARL 1.0` outcome IRI.
    pub outcome_iri: String,
    /// Logical ordering slot (`time:numericPosition`).
    pub timestamp_ms: u64,
}

/// `[dqv_quality]` section holding statistical `Welford`, `PIRANHA`, and `OCEL 2.0` measures.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DqvQualitySection {
    /// Total observed telemetry ticks (`dqv:QualityMeasurement` sample size).
    pub total_frames: u64,
    /// Online Welford latency mean (`unit:MicroSEC`).
    pub mean_execution_us: f64,
    /// Online Welford latency variance.
    pub variance_execution_us: f64,
    /// `PIRANHA` EWMA execution latency (`unit:MicroSEC`).
    pub ewma_execution_us: f64,
    /// `PIRANHA` positive CUSUM drift sentinel (`unit:MicroSEC`).
    pub cusum_execution_us: f64,
    /// Maximum frame latency (`unit:MicroSEC`).
    pub max_execution_us: u64,
    /// Net resident-set-size drift (`unit:BYTE`).
    pub delta_rss_bytes: i64,
    /// Whether `wasm4pm-compat` `OCEL 2.0` graph admission succeeded.
    pub ocel20_admitted: bool,
    /// Summary content-addressed digest (`ni:///blake3;<summary_digest>`).
    pub summary_ni_uri: String,
}

/// `[sec_data_integrity_proof]` section capturing `W3C VC 2.0` / `CNSA 2.0` attestation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecDataIntegrityProofSection {
    /// Cryptosuite (`"ML-DSA-65"` or `"ML-DSA-87"`).
    pub cryptosuite: String,
    /// `W3C` multikey verification method (`did:key:z...`).
    pub verification_method_did: String,
    /// Key custody provenance classification.
    pub key_custody: String,
    /// `Dossier` Merkle root URI (`ni:///blake3;<dossier_merkle_root>`).
    pub dossier_ni_uri: String,
    /// Whether cryptographic proof verification passed.
    pub proof_verified: bool,
    /// Whether the top-level `OMG SACM 2.3` claim is accredited (`true` forbids test custody).
    pub sacm_claim_accredited: bool,
}

/// `[fibo_lcap]` balance-sheet liability section under `EDM Council FIBO`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FiboLiabilitySection {
    /// Referenced `fibo-ctr:Contract` URI.
    pub contract_uri: String,
    /// Aggregate `W3C EARL 1.0` outcome IRI.
    pub aggregate_outcome_iri: String,
    /// `true` whenever an unmitigated failure triggers `fibo-lcap:ContingentLiability`.
    pub contingent_liability_crystallized: bool,
    /// Identifiers of failed `earl:Assertion`s contributing to liability.
    #[serde(default)]
    pub failed_assertion_ids: Vec<String>,
}

/// Complete zero-private-namespace canonical `TOML` projection of a
/// [`SovereignDossierBundle`].
///
/// All scalar fields precede nested tables and `Vec` arrays to preserve strict
/// `TOML 1.1` serialization (`ValueAfterTable` avoidance).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PublicOntologyProjection {
    /// Projection schema version (`"w3c-iso-omg-26.11.30"`).
    pub ontology_profile: String,
    /// Normative `SACM 2.3` top-level `earl:outcome` IRI.
    pub aggregate_outcome_iri: String,
    /// Byte width derived from `CTRT` `sh:order` (`352`).
    pub ctrt_wire_bytes: usize,
    /// Bit width derived from `OCEL64` `sh:order` (`64`).
    pub ocel64_word_bits: u8,
    /// `SPDX 3.0.1` + `PROV-O` cold SUT census and VEX assessments.
    pub spdx_sw: SpdxSbomSection,
    /// `P-PLAN` + `OSLC QM/RM` + `SHACL` lithography plan.
    pub p_plan: PPlanSection,
    /// `SOSA`/`SSN-System` + `QUDT` + `ODRL` + `AIRO` signal operating ranges.
    #[serde(default)]
    pub ssn_system_operating_range: Vec<SsnOperatingRangeRecord>,
    /// `W3C EARL 1.0` live `NATO` court assertions (`N01`..`N20`).
    #[serde(default)]
    pub earl_assertion: Vec<EarlAssertionRecord>,
    /// `W3C DQV` statistical quality measurements & `OCEL 2.0` status.
    pub dqv_quality: DqvQualitySection,
    /// `W3C VC 2.0` Data Integrity proof and `SACM` claim accreditation.
    pub sec_data_integrity_proof: SecDataIntegrityProofSection,
    /// `EDM Council FIBO` contract SLA & contingent liability projection.
    pub fibo_lcap: FiboLiabilitySection,
}

impl PublicOntologyProjection {
    /// Projects a verified or failed [`SovereignDossierBundle`] into the
    /// zero-private-namespace canonical public-ontology schema.
    ///
    /// # Errors
    /// Returns [`RigError`] if any Merkle hex digest, public key hex encoding,
    /// or `MultikeyDid` derivation fails validation.
    pub fn from_bundle(
        bundle: &SovereignDossierBundle,
        contract_uri: &str,
    ) -> Result<Self, RigError> {
        let sut_ni = NamedInfoUri::from_blake3_hex(&bundle.cartography.census.merkle_root_hex)?;
        let plan_ni = NamedInfoUri::from_blake3_hex(&bundle.rig_plan.plan_digest_hex)?;
        let manifest_ni = NamedInfoUri::from_blake3_hex(&bundle.rig_plan.manifest_digest_hex)?;
        let dossier_ni = NamedInfoUri::from_blake3_hex(&bundle.dossier_merkle_root_hex)?;
        let summary_ni = NamedInfoUri::from_blake3_hex(&bundle.telemetry.summary_digest_hex)?;

        let pk_bytes = hex::decode(&bundle.sealing_public_key_hex).map_err(|err| {
            RigError::SealFailure(format!("invalid sealing_public_key_hex in bundle: {err}"))
        })?;
        let did = MultikeyDid::from_public_key(bundle.seal_suite, &pk_bytes)?;

        let vex_assessments = build_vex_records(&bundle.adversarial_report.advisory_verdicts);
        let ssn_system_operating_range = default_ranges_for_profile(bundle.rig_plan.profile);
        let earl_assertion: Vec<EarlAssertionRecord> = bundle
            .nato_receipts
            .iter()
            .map(|receipt| EarlAssertionRecord {
                court_id: receipt.court_id.canonical().to_owned(),
                test_criterion: receipt.name.clone(),
                subject_ni_uri: sut_ni.as_str().to_owned(),
                outcome_iri: EarlOutcome::from_nato_verdict(receipt.verdict).iri().to_owned(),
                timestamp_ms: receipt.timestamp_ms,
            })
            .collect();

        let aggregate_outcome = EarlOutcome::from_rig_verdict(bundle.verdict);
        let mut failed_assertion_ids: Vec<String> = bundle
            .nato_receipts
            .iter()
            .filter(|receipt| receipt.verdict != NatoVerdict::Pass)
            .map(|receipt| receipt.receipt_id.clone())
            .collect();
        if aggregate_outcome == EarlOutcome::Failed && failed_assertion_ids.is_empty() {
            failed_assertion_ids.push(plan_ni.as_str().to_owned());
        }
        let contingent_liability_crystallized =
            aggregate_outcome == EarlOutcome::Failed || !failed_assertion_ids.is_empty();

        let sacm_claim_accredited = bundle.standing == GallStanding::Alive
            && bundle.key_custody != KeyCustody::DeterministicTestOnly
            && bundle.verdict == RigVerdict::Pass
            && bundle.seal_verified
            && bundle.rig_plan.sut_merkle_root_hex == bundle.cartography.census.merkle_root_hex;

        Ok(Self {
            ontology_profile: String::from("w3c-iso-omg-26.11.30"),
            aggregate_outcome_iri: aggregate_outcome.iri().to_owned(),
            ctrt_wire_bytes: ctrt_sh_order_total_bytes(),
            ocel64_word_bits: ocel64_sh_order_total_bits(),
            spdx_sw: SpdxSbomSection {
                subject_ni_uri: sut_ni.as_str().to_owned(),
                hash_algorithm: String::from("blake3"),
                pre_post_immutable: bundle.rig_plan.sut_merkle_root_hex
                    == bundle.cartography.census.merkle_root_hex,
                file_count: bundle.cartography.census.file_count,
                total_bytes: bundle.cartography.census.total_bytes,
                locked_package_count: bundle.cartography.locked_packages.len(),
                vex_assessments,
            },
            p_plan: PPlanSection {
                plan_ni_uri: plan_ni.as_str().to_owned(),
                manifest_ni_uri: manifest_ni.as_str().to_owned(),
                requirement_collection: format!("{:?}", bundle.rig_plan.standard),
                shacl_conforms: true,
                enabled_steps: bundle.rig_plan.enabled_birds.clone(),
            },
            ssn_system_operating_range,
            earl_assertion,
            dqv_quality: DqvQualitySection {
                total_frames: bundle.telemetry.total_frames,
                mean_execution_us: bundle.telemetry.mean_execution_us,
                variance_execution_us: bundle.telemetry.variance_execution_us,
                ewma_execution_us: bundle.telemetry.ewma_execution_us,
                cusum_execution_us: bundle.telemetry.cusum_execution_us,
                max_execution_us: bundle.telemetry.max_execution_us,
                delta_rss_bytes: bundle.telemetry.delta_rss_bytes,
                ocel20_admitted: bundle.telemetry.ocel20_admitted,
                summary_ni_uri: summary_ni.as_str().to_owned(),
            },
            sec_data_integrity_proof: SecDataIntegrityProofSection {
                cryptosuite: bundle.seal_suite.as_str().to_owned(),
                verification_method_did: did.as_str().to_owned(),
                key_custody: bundle.key_custody.as_str().to_owned(),
                dossier_ni_uri: dossier_ni.as_str().to_owned(),
                proof_verified: bundle.seal_verified,
                sacm_claim_accredited,
            },
            fibo_lcap: FiboLiabilitySection {
                contract_uri: contract_uri.to_owned(),
                aggregate_outcome_iri: aggregate_outcome.iri().to_owned(),
                contingent_liability_crystallized,
                failed_assertion_ids,
            },
        })
    }

    /// Serializes [`Self`] into canonical pretty `TOML`.
    ///
    /// # Errors
    /// Returns [`RigError::SerializationFailure`] if `TOML` serialization fails.
    pub fn to_toml_string(&self) -> Result<String, RigError> {
        toml::to_string_pretty(self).map_err(|err| RigError::SerializationFailure(err.to_string()))
    }

    /// Deserializes [`Self`] from canonical `TOML`.
    ///
    /// # Errors
    /// Returns [`RigError::SerializationFailure`] if `TOML` decoding fails.
    pub fn from_toml_str(raw: &str) -> Result<Self, RigError> {
        toml::from_str(raw).map_err(|err| RigError::SerializationFailure(err.to_string()))
    }
}

/// Validates that a Turtle `TBox` document declares at least one normative `@prefix`
/// and introduces **zero** private or unapproved namespace prefixes.
///
/// # Errors
/// Returns [`RigError::VerificationFailed`] if any `@prefix` maps outside
/// [`PUBLIC_ONTOLOGY_PREFIXES`], if an inline `http://`/`https://` IRI sits outside
/// the approved public namespaces, or if no `@prefix` directives exist.
pub fn verify_tbox_turtle_zero_private_namespaces(turtle: &str) -> Result<usize, RigError> {
    let mut verified_prefixes = BTreeSet::new();

    for raw_line in turtle.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("@prefix") {
            let Some((prefix_part, iri_part)) = rest.split_once(':') else {
                return Err(RigError::VerificationFailed(format!(
                    "malformed @prefix directive in TBox: {line}"
                )));
            };
            let prefix = prefix_part.trim();
            let Some(start) = iri_part.find('<') else {
                return Err(RigError::VerificationFailed(format!(
                    "missing <IRI> in @prefix directive: {line}"
                )));
            };
            let Some(rel_end) = iri_part[start + 1..].find('>') else {
                return Err(RigError::VerificationFailed(format!(
                    "unterminated <IRI> in @prefix directive: {line}"
                )));
            };
            let iri = &iri_part[start + 1..start + 1 + rel_end];
            if !PUBLIC_ONTOLOGY_PREFIXES.iter().any(|(allowed_prefix, allowed_iri)| {
                *allowed_prefix == prefix && *allowed_iri == iri
            }) {
                return Err(RigError::VerificationFailed(format!(
                    "forbidden private or unapproved ontology namespace: {prefix}: <{iri}>"
                )));
            }
            verified_prefixes.insert(prefix.to_owned());
        } else {
            verify_inline_iris(line)?;
        }
    }

    if verified_prefixes.is_empty() {
        return Err(RigError::VerificationFailed(String::from(
            "empty Turtle TBox: zero @prefix declarations found",
        )));
    }
    Ok(verified_prefixes.len())
}

fn verify_inline_iris(line: &str) -> Result<(), RigError> {
    let mut cursor = 0usize;
    while let Some(open_rel) = line[cursor..].find('<') {
        let open = cursor + open_rel;
        let Some(close_rel) = line[open + 1..].find('>') else {
            break;
        };
        let iri = &line[open + 1..open + 1 + close_rel];
        if (iri.starts_with("http://") || iri.starts_with("https://"))
            && !PUBLIC_ONTOLOGY_PREFIXES.iter().any(|(_, base)| iri.starts_with(base))
        {
            return Err(RigError::VerificationFailed(format!(
                "inline IRI outside normative public ontology namespaces: <{iri}>"
            )));
        }
        cursor = open + 1 + close_rel + 1;
    }
    Ok(())
}

fn build_vex_records(verdicts: &[ReachabilityVerdict]) -> Vec<SpdxVexRecord> {
    verdicts
        .iter()
        .map(|entry| match entry {
            ReachabilityVerdict::ReachableExploit { cve_id, matched_location, cassette } => {
                SpdxVexRecord {
                    cve_id: cve_id.clone(),
                    relationship_class: String::from(
                        "https://spdx.org/rdf/3.0.1/terms/Security/VexAffectedVulnAssessmentRelationship",
                    ),
                    justification_or_cassette: format!(
                        "{matched_location}#{}",
                        cassette.cassette_id
                    ),
                }
            }
            ReachabilityVerdict::UnreachableProof { cve_id, proof_digest_hex } => SpdxVexRecord {
                cve_id: cve_id.clone(),
                relationship_class: String::from(
                    "https://spdx.org/rdf/3.0.1/terms/Security/VexNotAffectedVulnAssessmentRelationship",
                ),
                justification_or_cassette: format!(
                    "vulnerableCodeNotInExecutePath#{proof_digest_hex}"
                ),
            },
        })
        .collect()
}

fn default_ranges_for_profile(profile: TargetProfile) -> Vec<SsnOperatingRangeRecord> {
    match profile {
        TargetProfile::AerospaceFlightControl | TargetProfile::Custom => vec![
            make_range(SIG_AOA_DEG, -5.0, 15.0, "RevertToAlternateLaw"),
            make_range(SIG_LOAD_FACTOR_G, -1.0, 4.5, "HaltActuator"),
        ],
        TargetProfile::NavalNuclearPropulsion => vec![
            make_range(SIG_NEUTRON_FLUX_PCT, 0.0, 105.0, "Scram"),
            make_range(SIG_COOLANT_PRESSURE_BAR, 140.0, 175.0, "Scram"),
            make_range(SIG_CORE_TEMP_C, 250.0, 330.0, "Scram"),
        ],
    }
}

fn make_range(
    signal: &str,
    min_inclusive: f64,
    max_inclusive: f64,
    action: &str,
) -> SsnOperatingRangeRecord {
    let unit = QudtUnit::for_signal(signal).unwrap_or(QudtUnit::Percent);
    SsnOperatingRangeRecord {
        signal: signal.to_owned(),
        qudt_unit_iri: unit.unit_iri().to_owned(),
        qudt_quantity_kind_iri: unit.quantity_kind_iri().to_owned(),
        min_inclusive,
        max_inclusive,
        airo_risk_control: action.to_owned(),
    }
}

fn encode_base58btc(input: &[u8]) -> String {
    let leading_zeros = input.iter().take_while(|byte| **byte == 0).count();
    let mut digits: Vec<u8> = Vec::with_capacity(input.len() * 2);

    for &byte in input {
        let mut carry = u32::from(byte);
        for digit in &mut digits {
            carry += u32::from(*digit) * 256;
            *digit = u8::try_from(carry % 58).unwrap_or(0);
            carry /= 58;
        }
        while carry > 0 {
            digits.push(u8::try_from(carry % 58).unwrap_or(0));
            carry /= 58;
        }
    }

    let mut out = String::with_capacity(leading_zeros + digits.len());
    for _ in 0..leading_zeros {
        out.push('1');
    }
    for &digit in digits.iter().rev() {
        let idx = usize::from(digit);
        out.push(char::from(BASE58_ALPHABET[idx]));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{
        ctrt_sh_order_total_bytes, ocel64_sh_order_total_bits,
        verify_tbox_turtle_zero_private_namespaces, EarlOutcome, MultikeyDid, NamedInfoUri,
        QudtUnit, PUBLIC_ONTOLOGY_PREFIXES,
    };
    use crate::ledger::signing::signer::PUBLIC_KEY_LEN;
    use crate::rig_compiler::manifest::{
        SealSuite, SIG_AOA_DEG, SIG_COOLANT_PRESSURE_BAR, SIG_CORE_TEMP_C, SIG_LOAD_FACTOR_G,
        SIG_NEUTRON_FLUX_PCT, SIG_PITCH_CMD_DEG,
    };
    use crate::rig_compiler::pipeline::CNSA2_PK_LEN;

    #[test]
    fn sh_order_totals_match_ctrt_352_and_ocel64() {
        assert_eq!(ctrt_sh_order_total_bytes(), 352);
        assert_eq!(ocel64_sh_order_total_bits(), 64);
    }

    #[test]
    fn named_info_and_multikey_did_validate_and_reject_bad_inputs() {
        let ni = NamedInfoUri::from_blake3_bytes([0xAB; 32]);
        assert!(NamedInfoUri::parse(ni.as_str()).is_ok());
        assert!(NamedInfoUri::parse("ni:///sha256;abcd").is_err());
        assert!(NamedInfoUri::from_blake3_hex("abcd").is_err());

        let pk65 = vec![0x11u8; PUBLIC_KEY_LEN];
        let did65 = MultikeyDid::from_public_key(SealSuite::Fips204MlDsa65, &pk65);
        assert!(did65.is_ok());
        if let Ok(parsed) = did65 {
            assert!(MultikeyDid::parse(parsed.as_str()).is_ok());
        }

        let pk87 = vec![0x22u8; CNSA2_PK_LEN];
        let did87 = MultikeyDid::from_public_key(SealSuite::Cnsa2MlDsa87, &pk87);
        assert!(did87.is_ok());
        assert!(MultikeyDid::from_public_key(SealSuite::Cnsa2MlDsa87, &pk65).is_err());
    }

    #[test]
    fn qudt_units_and_earl_outcomes_map_completely() {
        assert_eq!(QudtUnit::for_signal(SIG_AOA_DEG), Some(QudtUnit::Deg));
        assert_eq!(QudtUnit::for_signal(SIG_LOAD_FACTOR_G), Some(QudtUnit::G));
        assert_eq!(QudtUnit::for_signal(SIG_PITCH_CMD_DEG), Some(QudtUnit::Deg));
        assert_eq!(QudtUnit::for_signal(SIG_NEUTRON_FLUX_PCT), Some(QudtUnit::Percent));
        assert_eq!(QudtUnit::for_signal(SIG_COOLANT_PRESSURE_BAR), Some(QudtUnit::Bar));
        assert_eq!(QudtUnit::for_signal(SIG_CORE_TEMP_C), Some(QudtUnit::DegC));
        assert_eq!(QudtUnit::for_signal("wcet_us"), Some(QudtUnit::MicroSec));
        assert_eq!(QudtUnit::for_signal("rss_delta_bytes"), Some(QudtUnit::Byte));
        assert_eq!(EarlOutcome::Passed.iri(), "http://www.w3.org/ns/earl#passed");
        assert_eq!(EarlOutcome::Failed.iri(), "http://www.w3.org/ns/earl#failed");
        assert_eq!(EarlOutcome::CantTell.iri(), "http://www.w3.org/ns/earl#cantTell");
        assert_eq!(PUBLIC_ONTOLOGY_PREFIXES.len(), 27);
    }

    #[test]
    fn tbox_verifier_accepts_normative_tbox_and_refuses_private_prefix() {
        let tbox = include_str!("../../ontology/rig-compiler-tbox.ttl");
        let count = verify_tbox_turtle_zero_private_namespaces(tbox);
        assert_eq!(count.ok(), Some(27));

        let bad = "@prefix ctdd: <https://vendor.example/ctdd#> .\n";
        assert!(verify_tbox_turtle_zero_private_namespaces(bad).is_err());
    }
}
