//! Chicago round-trip tests for the zero-private-namespace normative public
//! ontology `TBox` and canonical `TOML` projection (`W3C`, `ISO/IEC`, `OASIS`,
//! `OMG`, `IEEE`, `IETF`, `EDM Council`).

#![cfg(feature = "rig-compiler")]
#![deny(
    warnings,
    clippy::all,
    clippy::pedantic,
    clippy::nursery,
    clippy::cargo,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented
)]
#![allow(
    clippy::multiple_crate_versions,
    reason = "Transitive dev-dependencies trigger cargo::multiple_crate_versions on test targets"
)]

use chicago_tdd_tools::rig_compiler::manifest::{
    aerospace_flight_control_toml, naval_reactor_trip_toml, RigManifest, SealSuite, TargetProfile,
    SIG_AOA_DEG, SIG_COOLANT_PRESSURE_BAR, SIG_CORE_TEMP_C, SIG_LOAD_FACTOR_G,
    SIG_NEUTRON_FLUX_PCT, SIG_PITCH_CMD_DEG,
};
use chicago_tdd_tools::rig_compiler::public_ontology::{
    ctrt_sh_order_total_bytes, ocel64_sh_order_total_bits,
    verify_tbox_turtle_zero_private_namespaces, EarlOutcome, MultikeyDid, NamedInfoUri,
    PublicOntologyProjection, QudtUnit, PUBLIC_ONTOLOGY_PREFIXES,
};
use chicago_tdd_tools::rig_compiler::{
    aerospace_reference_wasm, mutate_wasm_opcodes, naval_reference_wasm, verify_sovereign_bundle,
    GallStanding, RigError, RigPipelineBuilder, RigVerdict, WasmGuestSutKernel, CNSA2_PK_LEN,
};

const WASM_TEST_FUEL_BUDGET: u64 = 100_000;
const TEST_CONTRACT_URI: &str = "urn:example:contract:tai-2027-assurance-sla";

#[test]
fn tbox_turtle_parses_with_all_27_public_prefixes_and_refuses_private_namespaces(
) -> Result<(), RigError> {
    let tbox = include_str!("../ontology/rig-compiler-tbox.ttl");
    let count = verify_tbox_turtle_zero_private_namespaces(tbox)?;
    assert_eq!(count, PUBLIC_ONTOLOGY_PREFIXES.len());
    assert_eq!(count, 27);

    let private_prefix_ttl = "@prefix ctdd: <https://vendor.example/ctdd#> .\n";
    let rejected = verify_tbox_turtle_zero_private_namespaces(private_prefix_ttl);
    assert!(rejected.is_err());

    let inline_private_iri = "@prefix sh: <http://www.w3.org/ns/shacl#> .\n<https://private.corp.example/shape1> a sh:NodeShape .\n";
    let rejected_inline = verify_tbox_turtle_zero_private_namespaces(inline_private_iri);
    assert!(rejected_inline.is_err());
    Ok(())
}

#[test]
fn rfc6920_ni_uri_and_multikey_did_roundtrip_and_fail_closed() -> Result<(), RigError> {
    let ni = NamedInfoUri::from_blake3_bytes([0x5A; 32]);
    let parsed_ni = NamedInfoUri::parse(ni.as_str())?;
    assert_eq!(ni, parsed_ni);
    assert!(parsed_ni.as_str().starts_with("ni:///blake3;"));
    assert!(NamedInfoUri::parse("ni:///sha256;5a5a").is_err());
    assert!(NamedInfoUri::from_blake3_hex("not-hex").is_err());

    let pk65 = vec![0x33u8; 1952];
    let did65 = MultikeyDid::from_public_key(SealSuite::Fips204MlDsa65, &pk65)?;
    let parsed_did65 = MultikeyDid::parse(did65.as_str())?;
    assert_eq!(did65, parsed_did65);
    assert!(parsed_did65.as_str().starts_with("did:key:z"));

    let pk87 = vec![0x77u8; CNSA2_PK_LEN];
    let did87 = MultikeyDid::from_public_key(SealSuite::Cnsa2MlDsa87, &pk87)?;
    assert_ne!(did65, did87);
    assert!(MultikeyDid::from_public_key(SealSuite::Cnsa2MlDsa87, &pk65).is_err());
    assert!(MultikeyDid::parse("did:web:vendor.example").is_err());
    Ok(())
}

#[test]
fn qudt_units_and_sh_order_wire_widths_are_exact() {
    assert_eq!(ctrt_sh_order_total_bytes(), 352);
    assert_eq!(ocel64_sh_order_total_bits(), 64);

    assert_eq!(QudtUnit::for_signal(SIG_AOA_DEG), Some(QudtUnit::Deg));
    assert_eq!(QudtUnit::for_signal(SIG_LOAD_FACTOR_G), Some(QudtUnit::G));
    assert_eq!(QudtUnit::for_signal(SIG_PITCH_CMD_DEG), Some(QudtUnit::Deg));
    assert_eq!(QudtUnit::for_signal(SIG_NEUTRON_FLUX_PCT), Some(QudtUnit::Percent));
    assert_eq!(QudtUnit::for_signal(SIG_COOLANT_PRESSURE_BAR), Some(QudtUnit::Bar));
    assert_eq!(QudtUnit::for_signal(SIG_CORE_TEMP_C), Some(QudtUnit::DegC));
    assert_eq!(QudtUnit::for_signal("wcet_us"), Some(QudtUnit::MicroSec));
    assert_eq!(QudtUnit::for_signal("rss_delta_bytes"), Some(QudtUnit::Byte));

    assert_eq!(QudtUnit::Deg.unit_iri(), "http://qudt.org/vocab/unit/DEG");
    assert_eq!(QudtUnit::Bar.quantity_kind_iri(), "http://qudt.org/vocab/quantitykind/Pressure");
}

#[test]
fn aerospace_mldsa65_and_naval_mldsa87_project_to_canonical_toml_roundtrip() -> Result<(), RigError>
{
    let aero_admitted = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
    let aero_wasm = aerospace_reference_wasm();
    let mut aero_kernel = WasmGuestSutKernel::from_wasm_bytes(
        "aero-wasm-ref",
        TargetProfile::AerospaceFlightControl,
        aero_wasm.clone(),
        WASM_TEST_FUEL_BUDGET,
    )?;
    let aero_bundle = RigPipelineBuilder::new(aero_admitted)
        .with_wasm_bytes(aero_wasm)
        .execute(&mut aero_kernel)?;
    verify_sovereign_bundle(&aero_bundle)?;
    assert_eq!(aero_bundle.standing, GallStanding::Alive);

    let aero_proj = PublicOntologyProjection::from_bundle(&aero_bundle, TEST_CONTRACT_URI)?;
    let aero_toml = aero_proj.to_toml_string()?;
    let aero_roundtrip = PublicOntologyProjection::from_toml_str(&aero_toml)?;
    assert_eq!(aero_proj, aero_roundtrip);
    assert!(aero_roundtrip.sec_data_integrity_proof.sacm_claim_accredited);
    assert!(!aero_roundtrip.fibo_lcap.contingent_liability_crystallized);
    assert_eq!(aero_roundtrip.sec_data_integrity_proof.cryptosuite, "ML-DSA-65");

    let naval_admitted = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
    let naval_wasm = naval_reference_wasm();
    let mut naval_kernel = WasmGuestSutKernel::from_wasm_bytes(
        "naval-wasm-ref",
        TargetProfile::NavalNuclearPropulsion,
        naval_wasm.clone(),
        WASM_TEST_FUEL_BUDGET,
    )?;
    let naval_bundle = RigPipelineBuilder::new(naval_admitted)
        .with_wasm_bytes(naval_wasm)
        .execute(&mut naval_kernel)?;
    verify_sovereign_bundle(&naval_bundle)?;
    assert_eq!(naval_bundle.standing, GallStanding::Alive);

    let naval_proj = PublicOntologyProjection::from_bundle(&naval_bundle, TEST_CONTRACT_URI)?;
    let naval_toml = naval_proj.to_toml_string()?;
    let naval_roundtrip = PublicOntologyProjection::from_toml_str(&naval_toml)?;
    assert_eq!(naval_proj, naval_roundtrip);
    assert!(naval_roundtrip.sec_data_integrity_proof.sacm_claim_accredited);
    assert!(!naval_roundtrip.fibo_lcap.contingent_liability_crystallized);
    assert_eq!(naval_roundtrip.sec_data_integrity_proof.cryptosuite, "ML-DSA-87");
    Ok(())
}

#[test]
fn positive_control_sabotage_crystallizes_fibo_contingent_liability() -> Result<(), RigError> {
    let admitted = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
    let base_wasm = aerospace_reference_wasm();
    let mutants = mutate_wasm_opcodes(&base_wasm, 16)?;
    let fp_mutant = mutants
        .into_iter()
        .find(|mutant| (0x63..=0x66).contains(&mutant.original_op))
        .ok_or_else(|| {
            RigError::VerificationFailed(String::from("missing f64 comparison mutant"))
        })?;

    let mut sabotaged_kernel = WasmGuestSutKernel::from_wasm_bytes(
        "aero-sabotaged",
        TargetProfile::AerospaceFlightControl,
        fp_mutant.mutated_wasm_bytes,
        WASM_TEST_FUEL_BUDGET,
    )?;
    let bundle = RigPipelineBuilder::new(admitted)
        .with_wasm_bytes(base_wasm)
        .execute(&mut sabotaged_kernel)?;
    assert_eq!(bundle.verdict, RigVerdict::Fail);

    let projection = PublicOntologyProjection::from_bundle(&bundle, TEST_CONTRACT_URI)?;
    assert_eq!(projection.aggregate_outcome_iri, EarlOutcome::Failed.iri());
    assert!(projection.fibo_lcap.contingent_liability_crystallized);
    assert!(!projection.sec_data_integrity_proof.sacm_claim_accredited);
    assert!(!projection.fibo_lcap.failed_assertion_ids.is_empty());
    Ok(())
}

#[test]
fn deterministic_test_key_custody_blocks_sacm_claim_accreditation() -> Result<(), RigError> {
    let admitted = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
    let base_wasm = aerospace_reference_wasm();
    let mut kernel = WasmGuestSutKernel::from_wasm_bytes(
        "aero-wasm-ref",
        TargetProfile::AerospaceFlightControl,
        base_wasm.clone(),
        WASM_TEST_FUEL_BUDGET,
    )?;
    let bundle = RigPipelineBuilder::new(admitted)
        .with_wasm_bytes(base_wasm)
        .with_deterministic_test_seed([0x42; 32])
        .execute(&mut kernel)?;
    verify_sovereign_bundle(&bundle)?;
    assert_eq!(bundle.verdict, RigVerdict::Pass);
    assert_eq!(bundle.standing, GallStanding::PartialAlive);

    let projection = PublicOntologyProjection::from_bundle(&bundle, TEST_CONTRACT_URI)?;
    assert!(!projection.sec_data_integrity_proof.sacm_claim_accredited);
    assert_eq!(projection.sec_data_integrity_proof.key_custody, "DeterministicTestOnly");
    Ok(())
}
