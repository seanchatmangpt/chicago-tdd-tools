#![cfg(feature = "rig-compiler")]
//! Sovereign Rig Compiler (`ctdd-rig`).
//!
//! Compiles an admitted rig manifest (`ctdd.rig.v1`) and a zero-modification
//! SUT census/cartography into a deterministic `RigPlan`, executes digital-twin
//! birds, WASM reference/compiled guest kernels, and adversarial/saboteur
//! campaigns against an [`ExternalSutKernel`], records OCEL telemetry,
//! evaluates NATO assurance courts, and seals a verifiable
//! [`SovereignDossierBundle`] with BLAKE3 Merkle chaining and post-quantum
//! sealing under `ML-DSA-87` (`CNSA 2.0`, `FIPS 204`) as the primary suite,
//! with `ML-DSA-65` (`FIPS 204`) retained as the interoperable suite.

/// Adversarial fault injection, CVE reachability analysis, WASM saboteur positive control, and exploit cassette replay.
pub mod adversarial;
/// Zero-modification SUT census, Merkle root computation, and static cartography.
pub mod cartographer;
/// Iron/Copper/Power Bird digital twin simulation and reference SUT kernels.
pub mod digital_twin;
/// Typed errors, verdict enums, and Gall standing states for the rig compiler.
pub mod error;
/// Graph-law envelope monitor and deterministic rig-plan lithography.
pub mod graphlaw;
/// Typed manifest schema (`ctdd.rig.v1`), admission gate, and built-in reference manifests.
pub mod manifest;
/// End-to-end dossier pipeline builder, CTRT framing, and ML-DSA-65 / ML-DSA-87 bundle verification.
pub mod pipeline;
/// Zero-private-namespace public ontology bindings.
pub mod public_ontology;
/// Bytecode-aware WASM comparison-opcode saboteur for positive-control verification.
pub mod saboteur;
/// OCEL event historian and bounded-variance telemetry summarization.
pub mod telemetry;
/// Self-contained WASM 1.0 reference guests, pure-Rust bounded interpreter, and read-only SUT builder.
pub mod wasm_sut;

/// Canonical consumer path for the rig-compiler public surface: every public
/// type the modules above expose is re-exported at the root, and the
/// `rig_valim_api_surface` integration test tethers each name so a dropped
/// re-export fails compilation.
/// Adversarial campaign, cassette, and positive-control report types.
pub use adversarial::{
    AdversarialReport, AdvisoryEntry, ExploitCassette, FaultClass, ReachabilityVerdict,
    ReplayOutcome, SabotageControlReport,
};
/// Cartography census, hazard-scan, and reactor/flight surface types.
pub use cartographer::{
    AmbientAuthoritySite, AsyncAwaitPoint, FileDigest, LockedPackage, PanicKind, PanicSurface,
    SutCartography, SutCensus, SutSnapshot, TrojanFinding, TrojanKind, UnsafeKind, UnsafeSite,
};
/// Digital-twin bus frame, defect, kernel, and bird report types.
pub use digital_twin::{
    ActuatorOutput, BirdExecutionReport, BusFault, BusFrame, ExternalSutKernel,
    FlightControlKernel, FlightDefect, ReactorDefect, ReactorTripKernel,
};
/// Typed errors, verdicts, typed refusal reasons, Gall standing, and the
/// Hamming-spaced verdict codebook words (`SCRAM_TOMBSTONED` included).
pub use error::{
    DualRailVerdict, GallStanding, RigError, RigRefusalReason, RigVerdict, VERDICT_FAIL_CODEWORD,
    VERDICT_PASS_CODEWORD, VERDICT_REFUSED_CODEWORD, VERDICT_SCRAM_TOMBSTONED_CODEWORD,
};
/// Graph-law monitor, telemetry frame, fail-closed law violation, and rig plan types.
pub use graphlaw::{GraphLawMonitor, LawViolation, RigPlan, TelemetryFrame};
/// Manifest schema, admission gate, key custody, and sealing contract types.
pub use manifest::{
    AdmittedManifest, AdversarialSpec, AssuranceStandard, BirdsSpec, BusProtocol, ContractsSpec,
    FailClosedAction, KeyCustody, RigHeader, RigManifest, SafetyEnvelope, SealSuite, SealingSpec,
    SutArtifactKind, SutSpec, TargetProfile, REQUIRED_CNSA2_SEAL_ALG, REQUIRED_CTRT_BYTES,
    REQUIRED_SEAL_ALG,
};
/// Dossier pipeline builder, bundle, court receipt, and wire-length types.
pub use pipeline::{
    verify_sovereign_bundle, ExecutionSubjectMode, NatoCourtReceiptRecord, NatoMetricRecord,
    RigPipelineBuilder, SovereignDossierBundle, CNSA2_PK_LEN, CNSA2_SIG_LEN, CNSA2_WIRE_LEN,
};
/// Public ontology projection and vocabulary types.
pub use public_ontology::{
    DqvQualitySection, EarlAssertionRecord, EarlOutcome, FiboLiabilitySection, MultikeyDid,
    NamedInfoUri, PPlanSection, PublicOntologyProjection, QudtUnit, SecDataIntegrityProofSection,
    SpdxSbomSection, SpdxVexRecord, SsnOperatingRangeRecord,
};
/// WASM mutant family and opcode mutation entry point.
pub use saboteur::{mutate_wasm_opcodes, WasmMutant};
/// OCEL event, telemetry summary, and historian types.
pub use telemetry::{OcelEvent, TelemetryHistorian, TelemetrySummary};
/// WASM value model, module type, guest kernel, and reference/readonly builders.
pub use wasm_sut::{
    aerospace_reference_wasm, compile_sut_dir_readonly, naval_reference_wasm, ValType,
    WasmGuestSutKernel, WasmModule, WasmValue,
};
/// Virtual Copper Bird bus, harness, and C-ABI torturer.
pub mod copper_bird;
/// Bounded-memory columnar stream historian (fixed-capacity rings, Welford/CUSUM sentinels, Welch t-test).
pub mod historian;
/// Deterministic rig lithography plane.
pub mod lith;
/// Protocol-exact zero-mock loopback replicas (HSM enclave, tactical data link, sovereign telemetry sink).
pub mod loopback;
/// Submarine patrol endurance plane.
pub mod patrol;
/// Armstrong dissimilar voter.
pub mod voter;
