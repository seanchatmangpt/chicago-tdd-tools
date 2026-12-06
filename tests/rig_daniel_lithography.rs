//! Zach Daniel lens lithography court for the Sovereign Rig Compiler.
//!
//! Proves, against real collaborators only: byte-identical double projection of
//! the lithography DAG (with fault-injected arena divergence refused by the
//! typed comparator), exhaustive `t`-way coverage of the deterministic covering
//! arrays, completeness of the 4-ISA / 2-compiler lockstep plan data, the exact
//! `UNSUPPORTED(toolchain_absent)` refusal for absent frozen toolchains, and
//! the `sh:order`-derived CTRT/OCEL64 wire layouts.

#![cfg(feature = "rig-compiler")]
#![deny(
    warnings,
    clippy::all,
    clippy::pedantic,
    clippy::nursery,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented
)]

use chicago_tdd_tools::rig_compiler::cartographer::{cartograph_snapshot, SutSnapshot};
use chicago_tdd_tools::rig_compiler::error::RigError;
use chicago_tdd_tools::rig_compiler::graphlaw::{compile_rig_plan, RigPlan};
use chicago_tdd_tools::rig_compiler::lith::{
    attempt_guest_lockstep_build, build_covering_array, double_project, encode_dag,
    full_lockstep_plan, verify_arena_identity, verify_ctrt_layout, verify_field_table,
    verify_ocel64_layout, verify_plan_complete, CodegenBackend, CoveringArraySpec,
    GuestBuildRequest, IsaTarget, LithArtifactKind, LithError, LithStage, LithStep, LockstepPlan,
    LockstepPlanRow, WireField, CTRT_FIELDS, CTRT_RECORD_LEN, OCEL64_FIELDS, OCEL64_WORD_BITS,
    TOOLCHAIN_ABSENT_MESSAGE,
};
use chicago_tdd_tools::rig_compiler::manifest::{naval_reactor_trip_toml, RigManifest};
use chicago_tdd_tools::rig_compiler::TargetProfile;

const VERIFICATION_FAILED: &str = "lithography court assertion failed";

fn verification_failed(detail: &str) -> RigError {
    RigError::VerificationFailed(format!("{VERIFICATION_FAILED}: {detail}"))
}

fn naval_plan() -> Result<RigPlan, RigError> {
    let manifest = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
    let snapshot = SutSnapshot::synthetic_reference(TargetProfile::NavalNuclearPropulsion);
    let cartography = cartograph_snapshot(&snapshot);
    compile_rig_plan(&manifest, &cartography)
}

// --- Double projection -------------------------------------------------------

#[test]
fn double_projection_is_byte_identical_across_runs() -> Result<(), RigError> {
    let dag = chicago_tdd_tools::rig_compiler::lith::LithographyDag::canonical();
    let first = double_project(&dag)?;
    let second = double_project(&dag)?;
    let third = double_project(&dag)?;

    assert_eq!(first.preimage, second.preimage, "arena preimages must be byte-identical");
    assert_eq!(first.digest, second.digest);
    assert_eq!(first.digest_hex, second.digest_hex);
    assert_eq!(first.digest_hex, third.digest_hex, "digest must be identical across runs");
    assert_eq!(first.digest, *blake3::hash(&first.preimage).as_bytes());
    assert_eq!(encode_dag(&dag), encode_dag(&dag));
    // Encoder layout (dag.rs encode_dag): 16B domain tag + 8B plan-digest
    // length prefix (0 when unbound) + 8B step count + 3B per step.
    assert_eq!(first.preimage.len(), 16 + 8 + 8 + 3 * dag.steps().len());
    Ok(())
}

#[test]
fn comparator_refuses_single_bit_arena_divergence() -> Result<(), RigError> {
    let dag = chicago_tdd_tools::rig_compiler::lith::LithographyDag::canonical();
    let arena_a = encode_dag(&dag);
    let mut arena_b = arena_a.clone();
    let last = arena_b.len() - 1;
    arena_b[last] ^= 0b0000_0001; // single-bit fault injected into one arena

    match verify_arena_identity(&arena_a, &arena_b) {
        Err(RigError::NonDeterministicRigPlan { first, second }) => {
            assert_ne!(first, second, "divergent arenas must carry distinct digests");
            assert_eq!(first.len(), 64);
        }
        Ok(_) => return Err(verification_failed("divergent arenas were not refused")),
        Err(other) => return Err(other),
    }

    // Length divergence is also a single-bit-class refusal.
    let mut truncated = arena_a.clone();
    truncated.pop();
    match verify_arena_identity(&arena_a, &truncated) {
        Err(RigError::NonDeterministicRigPlan { .. }) => {}
        Ok(_) => return Err(verification_failed("length-divergent arenas were not refused")),
        Err(other) => return Err(other),
    }

    // Identical arenas agree and yield the BLAKE3 digest.
    let agreed = match verify_arena_identity(&arena_a, &arena_a.clone()) {
        Ok(digest) => digest,
        Err(other) => return Err(other),
    };
    assert_eq!(agreed, *blake3::hash(&arena_a).as_bytes());
    Ok(())
}

#[test]
fn dag_bound_to_rig_plan_weaves_plan_digest_into_projection() -> Result<(), RigError> {
    let plan = naval_plan()?;
    let bound = chicago_tdd_tools::rig_compiler::lith::LithographyDag::bound_to_plan(&plan)
        .map_err(|err| verification_failed(&err.to_string()))?;
    assert_eq!(bound.plan_digest_hex(), Some(plan.plan_digest_hex.as_str()));
    assert_eq!(bound.steps().len(), 6);

    let canonical = chicago_tdd_tools::rig_compiler::lith::LithographyDag::canonical();
    assert_ne!(
        encode_dag(&bound),
        encode_dag(&canonical),
        "plan binding must change the canonical preimage"
    );
    let projection = double_project(&bound)?;
    let other_plan_projection = double_project(&canonical)?;
    assert_ne!(projection.digest_hex, other_plan_projection.digest_hex);

    // A plan with a corrupt digest encoding is refused (fail closed).
    let mut corrupt = plan.clone();
    corrupt.plan_digest_hex = "nothex".to_string();
    match chicago_tdd_tools::rig_compiler::lith::LithographyDag::bound_to_plan(&corrupt) {
        Err(LithError::DagMalformed { detail }) => {
            assert!(detail.contains("64 hex characters"), "unexpected detail: {detail}");
        }
        Ok(_) => return Err(verification_failed("corrupt plan digest was admitted")),
        Err(other) => return Err(verification_failed(&other.to_string())),
    }
    Ok(())
}

#[test]
fn dag_admission_refuses_malformed_chains() -> Result<(), RigError> {
    let refusal_for = |steps: Vec<LithStep>, label: &str| -> Result<String, RigError> {
        match chicago_tdd_tools::rig_compiler::lith::LithographyDag::admit(steps) {
            Err(LithError::DagMalformed { detail }) => Ok(detail),
            Ok(_) => Err(verification_failed(label)),
            Err(other) => Err(verification_failed(&other.to_string())),
        }
    };

    let empty: Vec<LithStep> = Vec::new();
    let empty_detail = refusal_for(empty, "empty DAG was admitted")?;
    assert!(empty_detail.contains("at least one step"));

    let broken = vec![
        LithStep {
            stage: LithStage::Cartography,
            consumes: LithArtifactKind::SutSource,
            produces: LithArtifactKind::CensusMerkleRoot,
        },
        LithStep {
            stage: LithStage::GuestBuild,
            consumes: LithArtifactKind::GuestBinary,
            produces: LithArtifactKind::GuestBinary,
        },
    ];
    let broken_detail = refusal_for(broken, "broken artifact chain was admitted")?;
    assert!(broken_detail.contains("chain broken"), "unexpected detail: {broken_detail}");

    let out_of_order = vec![LithStep {
        stage: LithStage::Sealing,
        consumes: LithArtifactKind::SutSource,
        produces: LithArtifactKind::SealedDossierBundle,
    }];
    let order_detail = refusal_for(out_of_order, "out-of-order DAG was admitted")?;
    assert!(order_detail.contains("cartography stage"), "unexpected detail: {order_detail}");
    assert_eq!(
        chicago_tdd_tools::rig_compiler::lith::LithographyDag::canonical().steps()[0].stage,
        LithStage::Cartography
    );
    assert_eq!(
        chicago_tdd_tools::rig_compiler::lith::LithographyDag::canonical().steps()[5].stage,
        LithStage::Sealing
    );
    Ok(())
}

// --- Covering arrays ---------------------------------------------------------

#[test]
fn covering_array_is_deterministic_and_canonically_encodable() -> Result<(), RigError> {
    let spec = CoveringArraySpec::new(2, vec![2; 10])
        .map_err(|err| verification_failed(&err.to_string()))?;
    let first = build_covering_array(&spec).map_err(|err| verification_failed(&err.to_string()))?;
    let second =
        build_covering_array(&spec).map_err(|err| verification_failed(&err.to_string()))?;
    assert_eq!(first.encode(), second.encode(), "construction must be deterministic");
    assert_eq!(first.prime(), 11); // q must be >= k = 10
    assert_eq!(first.row_count(), 11 * 11);
    assert_eq!(first.columns(), 10);
    Ok(())
}

#[test]
fn covering_array_covers_every_way_interaction_exhaustively() -> Result<(), RigError> {
    let cases: [(u8, Vec<u8>); 4] = [
        (1, vec![2; 10]),
        (2, vec![2, 3, 2, 3, 5, 2, 3, 2, 3, 5, 2]),
        (3, vec![2; 10]),
        (6, vec![2; 10]),
    ];
    for (strength, levels) in cases {
        let spec = CoveringArraySpec::new(strength, levels)
            .map_err(|err| verification_failed(&err.to_string()))?;
        let array =
            build_covering_array(&spec).map_err(|err| verification_failed(&err.to_string()))?;
        assert!(array.verifies_t_way_coverage(), "t = {strength} array failed exhaustive coverage");
        assert_eq!(array.levels().len(), spec.columns());
    }
    // Flagship spot checks on the t = 6 binary instance.
    let spec = CoveringArraySpec::new(6, vec![2; 10])
        .map_err(|err| verification_failed(&err.to_string()))?;
    let array = build_covering_array(&spec).map_err(|err| verification_failed(&err.to_string()))?;
    assert_eq!(array.prime(), 11);
    assert!(array.covers_interaction(&[0, 1, 2, 3, 4, 5], &[0, 0, 0, 0, 0, 0]));
    assert!(array.covers_interaction(&[4, 5, 6, 7, 8, 9], &[1, 1, 1, 1, 1, 1]));
    assert!(!array.covers_interaction(&[0, 1, 2, 3, 4, 5], &[2, 0, 0, 0, 0, 0])); // out-of-range value
    assert!(!array.covers_interaction(&[0, 0, 2, 3, 4, 5], &[0, 0, 0, 0, 0, 0])); // duplicate column
    Ok(())
}

#[test]
fn covering_array_refuses_out_of_domain_inputs() -> Result<(), RigError> {
    match CoveringArraySpec::new(7, vec![2; 10]) {
        Err(LithError::CoveringArrayDomain { detail }) => {
            assert!(detail.contains("strength"), "unexpected detail: {detail}");
        }
        Ok(_) => return Err(verification_failed("t = 7 was admitted")),
        Err(other) => return Err(verification_failed(&other.to_string())),
    }
    match CoveringArraySpec::new(0, vec![2; 10]) {
        Err(LithError::CoveringArrayDomain { .. }) => {}
        Ok(_) => return Err(verification_failed("t = 0 was admitted")),
        Err(other) => return Err(verification_failed(&other.to_string())),
    }
    match CoveringArraySpec::new(2, vec![2; 9]) {
        Err(LithError::CoveringArrayDomain { detail }) => {
            assert!(detail.contains("column count"), "unexpected detail: {detail}");
        }
        Ok(_) => return Err(verification_failed("k = 9 was admitted")),
        Err(other) => return Err(verification_failed(&other.to_string())),
    }
    match CoveringArraySpec::new(2, vec![2; 33]) {
        Err(LithError::CoveringArrayDomain { .. }) => {}
        Ok(_) => return Err(verification_failed("k = 33 was admitted")),
        Err(other) => return Err(verification_failed(&other.to_string())),
    }
    let mut degenerate = vec![2_u8; 10];
    degenerate[3] = 1;
    match CoveringArraySpec::new(2, degenerate) {
        Err(LithError::CoveringArrayDomain { detail }) => {
            assert!(detail.contains("at least 2"), "unexpected detail: {detail}");
        }
        Ok(_) => return Err(verification_failed("a 1-level column was admitted")),
        Err(other) => return Err(verification_failed(&other.to_string())),
    }
    match CoveringArraySpec::new(2, vec![32; 10]) {
        Err(LithError::CoveringArrayDomain { detail }) => {
            assert!(detail.contains("admitted maximum"), "unexpected detail: {detail}");
        }
        Ok(_) => return Err(verification_failed("a 32-level column was admitted")),
        Err(other) => return Err(verification_failed(&other.to_string())),
    }
    // Row-budget overflow: t = 6 with 29-level columns forces q = 29 and
    // 29^6 = 594,823,217 rows, far beyond the explicit lattice bound.
    let overflow_spec = CoveringArraySpec::new(6, vec![29; 10])
        .map_err(|err| verification_failed(&err.to_string()))?;
    match build_covering_array(&overflow_spec) {
        Err(LithError::CoveringArrayDomain { detail }) => {
            assert!(detail.contains("row budget"), "unexpected detail: {detail}");
        }
        Ok(array) => {
            return Err(verification_failed(&format!(
                "unbounded lattice admitted {} rows",
                array.row_count()
            )));
        }
        Err(other) => return Err(verification_failed(&other.to_string())),
    }
    Ok(())
}

// --- Lockstep plan -----------------------------------------------------------

#[test]
fn lockstep_plan_emits_complete_data() -> Result<(), RigError> {
    let plan = full_lockstep_plan();
    let rows = verify_plan_complete(&plan).map_err(|err| verification_failed(&err.to_string()))?;
    assert_eq!(rows, 10);
    assert_eq!(plan.encode(), plan.encode(), "plan emission must be deterministic");
    // Encoder layout (lockstep.rs LockstepPlan::encode): 21B domain tag
    // `ctdd-lith-lockstep-v1` + 8B u64 LE row count + 2B per row.
    assert_eq!(plan.encode().len(), 21 + 8 + 2 * plan.rows().len());
    assert_eq!(
        plan.rows()[0],
        LockstepPlanRow { target: IsaTarget::Wasm32, codegen: CodegenBackend::Llvm }
    );
    assert_eq!(
        plan.rows()[9],
        LockstepPlanRow { target: IsaTarget::S390x, codegen: CodegenBackend::Cranelift }
    );
    Ok(())
}

#[test]
fn lockstep_plan_refuses_incomplete_and_duplicated_data() -> Result<(), RigError> {
    let complete = full_lockstep_plan();
    let starved =
        LockstepPlan::from_unchecked_rows(complete.rows().iter().copied().take(9).collect());
    match verify_plan_complete(&starved) {
        Err(LithError::PlanIncomplete { detail }) => {
            assert!(detail.contains("missing s390x x Cranelift"), "unexpected detail: {detail}");
        }
        Ok(count) => {
            return Err(verification_failed(&format!("starved plan admitted with {count} rows")));
        }
        Err(other) => return Err(verification_failed(&other.to_string())),
    }

    let duplicated = LockstepPlan::from_unchecked_rows(
        complete
            .rows()
            .iter()
            .copied()
            .chain(std::iter::once(LockstepPlanRow {
                target: IsaTarget::Wasm32,
                codegen: CodegenBackend::Llvm,
            }))
            .collect(),
    );
    match verify_plan_complete(&duplicated) {
        Err(LithError::PlanIncomplete { detail }) => {
            assert!(detail.contains("duplicate"), "unexpected detail: {detail}");
        }
        Ok(count) => {
            return Err(verification_failed(&format!(
                "duplicated plan admitted with {count} rows"
            )));
        }
        Err(other) => return Err(verification_failed(&other.to_string())),
    }
    Ok(())
}

// --- Toolchain gate ----------------------------------------------------------

#[test]
fn guest_lockstep_build_refuses_absent_toolchain() -> Result<(), RigError> {
    let scratch = std::env::temp_dir().join(format!("ctdd-lith-d4-{}", std::process::id()));
    let sandbox = scratch.join("absent-toolchain");
    std::fs::create_dir_all(sandbox.join("bin")).map_err(|err| RigError::IoFailure {
        path: sandbox.display().to_string(),
        detail: err.to_string(),
    })?;
    let snapshot: &[u8] = b"// customer snapshot (read-only)\nfn main() {}\n";
    let snapshot_owned = snapshot.to_vec();
    let request = GuestBuildRequest {
        toolchain_root: sandbox.display().to_string(),
        snapshot_bytes: snapshot_owned.clone(),
    };
    match attempt_guest_lockstep_build(&request) {
        Err(LithError::ToolchainAbsent { message }) => {
            assert_eq!(message, TOOLCHAIN_ABSENT_MESSAGE);
            assert!(message.starts_with("UNSUPPORTED(toolchain_absent)"));
        }
        Ok(receipt) => {
            return Err(verification_failed(&format!(
                "absent toolchain fabricated a receipt: {:?}",
                receipt.rows_compiled
            )));
        }
        Err(other) => return Err(verification_failed(&other.to_string())),
    }
    assert_eq!(snapshot_owned.as_slice(), snapshot, "customer snapshot must remain untouched");
    std::fs::remove_dir_all(&scratch).ok();
    Ok(())
}

// --- Wire layout projection --------------------------------------------------

#[test]
fn ctrt_layout_matches_shacl_order_transcription() -> Result<(), RigError> {
    let report = verify_ctrt_layout().map_err(|err| verification_failed(&err.to_string()))?;
    assert_eq!(report.fields, 22);
    assert_eq!(report.total, 352);
    assert_eq!(CTRT_RECORD_LEN, 352);

    // Offsets transcribed from 60-wire.ttl CTRT comments (lines ~50-117).
    let expected_offsets: [u16; 22] = [
        0, 4, 6, 7, 8, 16, 24, 56, 88, 96, 104, 112, 120, 121, 122, 123, 124, 156, 188, 220, 304,
        320,
    ];
    let expected_widths: [u16; 22] =
        [4, 2, 1, 1, 8, 8, 32, 32, 8, 8, 8, 8, 1, 1, 1, 1, 32, 32, 32, 84, 16, 32];
    for (index, expected_offset) in expected_offsets.iter().enumerate() {
        let order = u8::try_from(index + 1).map_err(|_| verification_failed("order overflow"))?;
        let derived = chicago_tdd_tools::rig_compiler::lith::ctrt_field_offset(order)
            .map_err(|err| verification_failed(&err.to_string()))?;
        assert_eq!(derived, *expected_offset, "offset drift at sh:order {order}");
        assert_eq!(CTRT_FIELDS[index].width, expected_widths[index]);
    }
    assert_eq!(CTRT_FIELDS[0].name, "magic");
    assert_eq!(CTRT_FIELDS[21].name, "chain_hash");
    Ok(())
}

#[test]
fn ocel64_layout_matches_shacl_order_transcription() -> Result<(), RigError> {
    let report = verify_ocel64_layout().map_err(|err| verification_failed(&err.to_string()))?;
    assert_eq!(report.fields, 3);
    assert_eq!(report.total, 64);
    assert_eq!(OCEL64_WORD_BITS, 64);
    let expected_bit_offsets: [u16; 3] = [0, 8, 16];
    for (index, expected) in expected_bit_offsets.iter().enumerate() {
        let order = u8::try_from(index + 1).map_err(|_| verification_failed("order overflow"))?;
        let derived = chicago_tdd_tools::rig_compiler::lith::ocel64_field_bit_offset(order)
            .map_err(|err| verification_failed(&err.to_string()))?;
        assert_eq!(derived, *expected, "bit offset drift at sh:order {order}");
    }
    assert_eq!(OCEL64_FIELDS[2].width, 48);
    Ok(())
}

#[test]
fn wire_table_verifier_refuses_corrupt_layouts() -> Result<(), RigError> {
    let gap = vec![
        WireField { order: 1, name: "magic", width: 4 },
        WireField { order: 3, name: "flags", width: 1 },
    ];
    match verify_field_table(&gap, 5, "bytes") {
        Err(LithError::LayoutViolation { detail }) => {
            assert!(detail.contains("non-contiguous"), "unexpected detail: {detail}");
        }
        Ok(report) => {
            return Err(verification_failed(&format!(
                "gapped layout admitted: {} fields",
                report.fields
            )));
        }
        Err(other) => return Err(verification_failed(&other.to_string())),
    }

    let duplicate = vec![
        WireField { order: 1, name: "magic", width: 4 },
        WireField { order: 1, name: "magic-again", width: 4 },
    ];
    match verify_field_table(&duplicate, 8, "bytes") {
        Err(LithError::LayoutViolation { detail }) => {
            assert!(detail.contains("duplicate"), "unexpected detail: {detail}");
        }
        Ok(_) => return Err(verification_failed("duplicate order admitted")),
        Err(other) => return Err(verification_failed(&other.to_string())),
    }

    let short = vec![WireField { order: 1, name: "magic", width: 4 }];
    match verify_field_table(&short, 5, "bytes") {
        Err(LithError::LayoutViolation { detail }) => {
            assert!(detail.contains("total mismatch"), "unexpected detail: {detail}");
        }
        Ok(_) => return Err(verification_failed("wrong total admitted")),
        Err(other) => return Err(verification_failed(&other.to_string())),
    }
    Ok(())
}
