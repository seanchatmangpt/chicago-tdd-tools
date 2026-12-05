//! ERRC-16 boundary/error edges for the `ledger` and `conformance` surfaces.
//!
//! Chicago style: every collaborator is the real one (real BLAKE3, real
//! builders, real validators); assertions are on returned values and typed
//! errors only. Each pinned behavior was verified by reading the source in
//! `src/ledger/{mod,receipt,dossier,proof,error}.rs` and
//! `src/conformance/{validate,loader,model}.rs`.
#![cfg(all(feature = "conformance", feature = "ledger"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::cast_possible_truncation,
    clippy::missing_const_for_fn,
    clippy::similar_names,
    clippy::unreadable_literal
)]

use std::collections::{BTreeMap, BTreeSet};

use chicago_tdd_tools::conformance::error::ConformanceError;
use chicago_tdd_tools::conformance::loader::{ActivityDecl, PowlModel, PowlNode, MAX_POWL_NODES};
use chicago_tdd_tools::conformance::model::{
    Arc, NodeRef, PetriNet, PlaceId, Transition, TransitionId, MAX_PETRI_PLACES,
};
use chicago_tdd_tools::conformance::validate::{validate, validate_petri};
use chicago_tdd_tools::ledger::dossier::{court_id_of, CourtLedgerBuilder, DossierBuilder};
use chicago_tdd_tools::ledger::error::{DossierError, LedgerError, NameError};
use chicago_tdd_tools::ledger::proof::{
    leaf_hash, node_hash, CourtProof, ProofStep, MAX_PROOF_STEPS,
};
use chicago_tdd_tools::ledger::receipt::{
    ChainedCourtReceipt, CourtOutcome, CourtReceiptV1, ReceiptMetrics, ThermalClass,
    VerifiedCourtReceipt, COURT_RECORD_LEN, NAME_MAX,
};
use chicago_tdd_tools::ledger::{
    chain_error_to_ledger, chain_verify, exit_code, validate_receipt, ChainReport, DossierRoot,
    LedgerExitCode,
};
use chicago_tdd_tools::observability::receipt::{Blake3ReceiptEntry, ChainError};

// ─── helpers ────────────────────────────────────────────────────────────────

fn head(seed: u8) -> [u8; 32] {
    *blake3::hash(&[seed]).as_bytes()
}

fn metrics() -> ReceiptMetrics {
    ReceiptMetrics {
        timestamp_ms: 1,
        run_id: 2,
        total_ticks: 3,
        wall_ms: 4,
        thermal: ThermalClass::Cold,
        outcome: CourtOutcome::Pass,
        budget_met: true,
    }
}

fn receipt_named(name: &str, parent: [u8; 32], seed: u8) -> CourtReceiptV1 {
    let mut r =
        CourtReceiptV1::new(head(seed), parent, metrics(), [0u8; 32], [0u8; 32], [0u8; 32], name)
            .expect("test name is lawful");
    r.metrics.run_id = u64::from(seed);
    r
}

fn chained(name: &str, parent: [u8; 32], seed: u8) -> ChainedCourtReceipt {
    ChainedCourtReceipt::from_receipt(&receipt_named(name, parent, seed)).expect("chains")
}

fn record(name: &str) -> [u8; COURT_RECORD_LEN] {
    chained(name, [0u8; 32], 1).encode()
}

/// Recompute the trailing chain hash of a (hand-mutated) 352-byte record the
/// way the wire law defines it: `BLAKE3(parent || record[0..304])`, parent at
/// record offset 16 + 40.
fn rehash(bytes: &mut [u8; COURT_RECORD_LEN]) {
    let mut h = blake3::Hasher::new();
    h.update(&bytes[56..88]);
    h.update(&bytes[..304]);
    let digest: [u8; 32] = h.finalize().into();
    bytes[320..352].copy_from_slice(&digest);
}

fn reference_root(mut level: Vec<[u8; 32]>) -> [u8; 32] {
    while level.len() > 1 {
        let promoted = (level.len() % 2 == 1).then(|| level[level.len() - 1]);
        let mut next: Vec<[u8; 32]> = (0..level.len() / 2)
            .map(|i| node_hash(&level[2 * i], &level[2 * i + 1]))
            .collect();
        if let Some(p) = promoted {
            next.push(p);
        }
        level = next;
    }
    level[0]
}

// ─── ledger: receipt wire edges ─────────────────────────────────────────────

#[test]
fn validate_receipt_is_the_same_decision_as_from_bytes_verified() {
    let good = record("court-a");
    assert_eq!(
        validate_receipt(&good).expect("verifies"),
        VerifiedCourtReceipt::from_bytes_verified(&good).expect("verifies")
    );

    let short = &good[..COURT_RECORD_LEN - 1];
    let err = validate_receipt(short).unwrap_err();
    assert_eq!(err, LedgerError::InvalidLength { expected: 352, actual: 351 });
    assert_eq!(exit_code(&err), LedgerExitCode::MalformedReceipt as u8);
}

#[test]
fn unknown_flag_bit_is_reserved_nonzero_at_offset_6() {
    let mut bytes = record("court-a");
    bytes[6] |= 0x04;
    assert_eq!(
        validate_receipt(&bytes).unwrap_err(),
        LedgerError::ReservedNonzero { offset: 6, value: 4 }
    );
}

#[test]
fn reserved_body_prefix_and_padding_are_pinned_at_their_record_offsets() {
    let mut bytes = record("court-a");
    bytes[16 + 3] = 1;
    assert_eq!(
        validate_receipt(&bytes).unwrap_err(),
        LedgerError::ReservedNonzero { offset: 19, value: 1 }
    );

    let mut bytes = record("court-a");
    bytes[16 + 107] = 9;
    assert_eq!(
        validate_receipt(&bytes).unwrap_err(),
        LedgerError::ReservedNonzero { offset: 123, value: 9 }
    );
}

#[test]
fn invalid_utf8_name_bytes_are_refused_as_invalid_name() {
    let mut bytes = record("court-a");
    bytes[220] = 0xFF;
    bytes[221] = 0xFE;
    rehash(&mut bytes);
    assert_eq!(
        validate_receipt(&bytes).unwrap_err(),
        LedgerError::InvalidName { offset: 204, reason: NameError::InvalidUtf8 }
    );
}

#[test]
fn bytes_after_the_first_nul_in_the_name_field_are_ignored_by_decode() {
    // Characterization of current behavior: decode stops at the first NUL, so
    // a re-chained record with garbage after the NUL verifies and reads back
    // the NUL-terminated prefix.
    let mut bytes = record("ab");
    bytes[220 + 3] = b'z';
    rehash(&mut bytes);
    let verified = validate_receipt(&bytes).expect("garbage after NUL is within the usable field");
    assert_eq!(verified.receipt().name, "ab");
}

#[test]
fn stale_chain_hash_after_mutation_is_digest_mismatch_with_tamper_exit_code() {
    let mut bytes = record("court-a");
    bytes[16 + 80] ^= 0xFF; // run_id byte, chain hash left stale
    let err = validate_receipt(&bytes).unwrap_err();
    assert!(matches!(err, LedgerError::DigestMismatch { offset: 320, .. }), "got {err}");
    assert_eq!(exit_code(&err), LedgerExitCode::Tampered as u8);
}

#[test]
fn name_boundary_is_measured_in_bytes_not_chars() {
    let ok = "é".repeat(NAME_MAX / 2); // exactly NAME_MAX bytes
    assert_eq!(ok.len(), NAME_MAX);
    let r = receipt_named(&ok, [0u8; 32], 1);
    let back = validate_receipt(&ChainedCourtReceipt::from_receipt(&r).unwrap().encode())
        .expect("boundary record verifies");
    assert_eq!(back.receipt().name, ok);

    let over = "é".repeat(NAME_MAX / 2 + 1);
    assert_eq!(over.chars().count(), NAME_MAX / 2 + 1);
    let err = CourtReceiptV1::new([0; 32], [0; 32], metrics(), [0; 32], [0; 32], [0; 32], &over)
        .unwrap_err();
    assert_eq!(err, LedgerError::InvalidName { offset: 204, reason: NameError::TooLong });
}

#[test]
fn empty_name_roundtrips() {
    let r = receipt_named("", [0u8; 32], 3);
    let back = validate_receipt(&ChainedCourtReceipt::from_receipt(&r).unwrap().encode())
        .expect("empty name is lawful");
    assert_eq!(back.receipt(), r);
    assert_eq!(court_id_of(&chained("", [0u8; 32], 3)), "");
}

#[test]
fn fail_closed_and_positive_control_flags_roundtrip_independently() {
    let mut r = receipt_named("court-a", [0u8; 32], 1);
    r.fail_closed = true;
    let bytes = ChainedCourtReceipt::from_receipt(&r).unwrap().encode();
    assert_eq!(bytes[6], 0b10);
    let back = validate_receipt(&bytes).unwrap().receipt();
    assert!(back.fail_closed);
    assert_eq!(back, r);

    r.positive_control = [0x77; 32];
    let bytes = ChainedCourtReceipt::from_receipt(&r).unwrap().encode();
    assert_eq!(bytes[6], 0b11);
    assert_eq!(validate_receipt(&bytes).unwrap().receipt(), r);

    r.fail_closed = false;
    let bytes = ChainedCourtReceipt::from_receipt(&r).unwrap().encode();
    assert_eq!(bytes[6], 0b01);
}

#[test]
fn extreme_metric_values_roundtrip() {
    let mut r = receipt_named("court-a", [0u8; 32], 1);
    r.metrics = ReceiptMetrics {
        timestamp_ms: u64::MAX,
        run_id: u64::MAX,
        total_ticks: u64::MAX,
        wall_ms: u64::MAX,
        thermal: ThermalClass::Hot,
        outcome: CourtOutcome::Refused,
        budget_met: false,
    };
    let back = validate_receipt(&ChainedCourtReceipt::from_receipt(&r).unwrap().encode())
        .unwrap()
        .receipt();
    assert_eq!(back, r);
}

#[test]
fn enum_tags_decode_exactly_their_range() {
    for b in 0..=2u8 {
        assert_eq!(ThermalClass::from_u8(b).map(ThermalClass::to_u8), Some(b));
    }
    assert_eq!(ThermalClass::from_u8(3), None);
    for b in 0..=4u8 {
        assert_eq!(CourtOutcome::from_u8(b).map(CourtOutcome::to_u8), Some(b));
    }
    assert_eq!(CourtOutcome::from_u8(5), None);
    assert_eq!(CourtOutcome::from_u8(255), None);
}

// ─── ledger: chain_verify / exit codes ──────────────────────────────────────

#[test]
fn chain_verify_on_empty_court_chain_is_exactly_too_short() {
    let err = chain_verify::<ChainedCourtReceipt>(&[]).unwrap_err();
    assert_eq!(err, LedgerError::TooShort { need: 1, got: 0 });
}

#[test]
fn chain_verify_accepts_real_court_chain_and_reports_head() {
    let g = chained("court-a", [0u8; 32], 1);
    let c = chained("court-a", g.stored_hash(), 2);
    let report = chain_verify(&[g, c.clone()]).expect("valid chain");
    assert_eq!(report, ChainReport { count: 2, head: c.stored_hash() });
}

#[test]
fn chain_verify_refuses_reordered_and_repeated_genesis() {
    let g = chained("court-a", [0u8; 32], 1);
    let c = chained("court-a", g.stored_hash(), 2);
    assert_eq!(
        chain_verify(&[c, g.clone()]).unwrap_err(),
        LedgerError::ChainLinkMismatch { index: 0 }
    );
    assert_eq!(
        chain_verify(&[g.clone(), g]).unwrap_err(),
        LedgerError::ChainLinkMismatch { index: 1 }
    );
}

#[test]
fn chain_error_mapping_preserves_index_and_empty_semantics() {
    assert_eq!(
        chain_error_to_ledger(ChainError::HashMismatch {
            index: 7,
            stored: [0; 32],
            computed: [1; 32]
        }),
        LedgerError::ChainLinkMismatch { index: 7 }
    );
    assert_eq!(
        chain_error_to_ledger(ChainError::PrevHashMismatch {
            index: 9,
            expected: [0; 32],
            actual: [1; 32]
        }),
        LedgerError::ChainLinkMismatch { index: 9 }
    );
    assert_eq!(chain_error_to_ledger(ChainError::Empty), LedgerError::TooShort { need: 1, got: 0 });
}

#[test]
fn exit_code_classes_for_remaining_variants() {
    let cases: [(LedgerError, LedgerExitCode); 3] = [
        (LedgerError::ControlFlagMismatch { offset: 6 }, LedgerExitCode::MalformedReceipt),
        (
            LedgerError::ChainDiscontinuity { expected_parent: [0; 32], actual: [1; 32] },
            LedgerExitCode::ChainBroken,
        ),
        (LedgerError::EmptyChain { court_id: "x".into() }, LedgerExitCode::NonMonotonic),
    ];
    for (err, want) in cases {
        assert_eq!(exit_code(&err), u8::from(want), "{err}");
    }
    assert_eq!(u8::from(LedgerExitCode::Ok), 0);
}

// ─── ledger: dossier / proof edges ──────────────────────────────────────────

#[test]
fn every_dossier_size_from_1_to_33_seals_the_reference_root_and_all_proofs_verify() {
    for n in 1..=33usize {
        let mut b = DossierBuilder::new();
        let mut leaves = Vec::new();
        for i in 0..n {
            let id = format!("c{i:03}");
            b.add_court(id.clone(), head(i as u8)).unwrap();
            leaves.push(leaf_hash(&id, &head(i as u8)));
        }
        // ids are zero-padded so insertion order == byte-lexicographic order.
        let (root, proofs) = b.seal_with_proofs().unwrap();
        assert_eq!(root, DossierRoot(reference_root(leaves)), "n={n}");
        assert_eq!(b.seal().unwrap(), root, "seal == seal_with_proofs root, n={n}");
        assert_eq!(proofs.len(), n);
        for p in &proofs {
            assert_eq!(p.verify(&root), Ok(()), "n={n} court {}", p.court_id);
        }
    }
}

#[test]
fn court_ids_sort_by_bytes_prefix_first_and_empty_id_is_admitted() {
    let mut b = DossierBuilder::new();
    b.add_court("ab", head(1)).unwrap();
    b.add_court("", head(2)).unwrap();
    b.add_court("a", head(3)).unwrap();
    let (root, proofs) = b.seal_with_proofs().unwrap();
    let order: Vec<&str> = proofs.iter().map(|p| p.court_id.as_str()).collect();
    assert_eq!(order, ["", "a", "ab"]);
    let expect = reference_root(vec![
        leaf_hash("", &head(2)),
        leaf_hash("a", &head(3)),
        leaf_hash("ab", &head(1)),
    ]);
    assert_eq!(root, DossierRoot(expect));
}

#[test]
fn court_ids_are_case_sensitive_for_duplicate_detection() {
    let mut b = DossierBuilder::new();
    b.add_court("Court", head(1)).unwrap();
    b.add_court("court", head(1)).unwrap();
    assert_eq!(b.add_court("Court", head(9)), Err(DossierError::DuplicateCourt("Court".into())));
}

#[test]
fn proof_with_wrong_court_id_or_head_fails_with_the_claimed_court_named() {
    let mut b = DossierBuilder::new();
    b.add_court("a", head(1)).unwrap();
    b.add_court("b", head(2)).unwrap();
    let (root, proofs) = b.seal_with_proofs().unwrap();

    let mut renamed = proofs[0].clone();
    renamed.court_id = "z".into();
    assert_eq!(renamed.verify(&root), Err(DossierError::VerificationFailed("z".into())));

    let mut rehead = proofs[0].clone();
    rehead.head = head(99);
    assert_eq!(rehead.verify(&root), Err(DossierError::VerificationFailed("a".into())));
}

#[test]
fn proof_path_at_exactly_max_steps_is_a_verdict_not_malformed() {
    let path = vec![ProofStep { sibling: [0u8; 32], is_left: true }; MAX_PROOF_STEPS];
    let proof = CourtProof { court_id: "x".into(), head: [0u8; 32], path };
    assert_eq!(
        proof.verify(&DossierRoot([0u8; 32])),
        Err(DossierError::VerificationFailed("x".into()))
    );
}

#[test]
fn court_ledger_builder_returns_receipts_in_append_order_and_names_its_court() {
    let mut ledger = CourtLedgerBuilder::new("court-a");
    assert_eq!(ledger.court_id(), "court-a");
    let r1 = chained("court-a", [0u8; 32], 1);
    ledger.append(r1.clone()).unwrap();
    let h1 = ledger.head();
    let r2 = chained("court-a", h1, 2);
    ledger.append(r2.clone()).unwrap();
    assert_eq!(ledger.build().unwrap(), vec![r1, r2]);
}

#[test]
fn court_id_of_reads_a_name_at_the_name_max_boundary() {
    let name = "n".repeat(NAME_MAX);
    assert_eq!(court_id_of(&chained(&name, [0u8; 32], 1)), name);
}

// ─── conformance: validate (POWL) ───────────────────────────────────────────

fn model_with(root: PowlNode, declared: &[&str]) -> PowlModel {
    PowlModel {
        activities: declared
            .iter()
            .map(|n| ((*n).to_string(), ActivityDecl { source: "s".into(), event: "e".into() }))
            .collect::<BTreeMap<_, _>>(),
        declaration_order: declared.iter().map(|n| (*n).to_string()).collect(),
        root,
    }
}

#[test]
fn nested_empty_block_is_found_by_the_walk() {
    let root = PowlNode::Sequence(vec![PowlNode::Xor(vec![])]);
    assert_eq!(
        validate(&model_with(root, &[])),
        Err(ConformanceError::ArityBelowMinimum { constructor: "xor", minimum: 1, found: 0 })
    );
}

#[test]
fn unknown_activity_in_loop_body_and_redo_is_refused_with_zero_position() {
    let in_redo = PowlNode::Loop {
        body: Box::new(PowlNode::Activity("a".into())),
        redo: Box::new(PowlNode::Activity("ghost".into())),
        max: 3,
    };
    assert_eq!(
        validate(&model_with(in_redo, &["a"])),
        Err(ConformanceError::UnknownActivity { name: "ghost".into(), line: 0, col: 0 })
    );
    let in_body = PowlNode::Loop {
        body: Box::new(PowlNode::Activity("ghost2".into())),
        redo: Box::new(PowlNode::Silent),
        max: 0,
    };
    assert_eq!(
        validate(&model_with(in_body, &[])),
        Err(ConformanceError::UnknownActivity { name: "ghost2".into(), line: 0, col: 0 })
    );
}

#[test]
fn silent_root_is_admitted_with_no_declared_activities() {
    assert_eq!(validate(&model_with(PowlNode::Silent, &[])), Ok(()));
}

#[test]
fn size_layer_fires_before_structure_layer() {
    // 65 nodes (root + 64 silents) AND an empty xor would also be arity-bad;
    // the size verdict must win because it is the cheaper layer.
    let mut kids = vec![PowlNode::Silent; MAX_POWL_NODES];
    kids.push(PowlNode::Xor(vec![]));
    let model = model_with(PowlNode::Sequence(kids), &[]);
    let found = model.node_count();
    assert!(found > MAX_POWL_NODES);
    assert_eq!(
        validate(&model),
        Err(ConformanceError::ModelTooLarge { found, limit: MAX_POWL_NODES })
    );
}

#[test]
fn node_count_boundary_counts_blocks_and_loop_children() {
    // Sequence(1) + 63 silents = 64 nodes: admitted at the limit.
    let at = model_with(PowlNode::Sequence(vec![PowlNode::Silent; MAX_POWL_NODES - 1]), &[]);
    assert_eq!(at.node_count(), MAX_POWL_NODES);
    assert_eq!(validate(&at), Ok(()));
    // A loop adds itself + body + redo.
    let lp = PowlNode::Loop {
        body: Box::new(PowlNode::Silent),
        redo: Box::new(PowlNode::Silent),
        max: 1,
    };
    assert_eq!(model_with(lp, &[]).node_count(), 3);
}

#[test]
fn invalid_json_is_typed_not_panicked() {
    let err = PowlModel::from_powl_json("{not json").unwrap_err();
    assert!(matches!(err, ConformanceError::InvalidJson { .. }), "got {err:?}");
}

#[test]
fn unknown_activity_display_carries_name_and_position() {
    let msg =
        ConformanceError::UnknownActivity { name: "ghost".into(), line: 0, col: 0 }.to_string();
    assert_eq!(msg, "unknown activity 'ghost' at line 0, column 0");
}

// ─── conformance: validate_petri / PetriNet::try_new ────────────────────────

fn two_places_one_transition() -> (Vec<String>, Vec<Transition>) {
    (
        vec!["p0".into(), "p1".into()],
        vec![Transition { name: "t0".into(), label: Some("a".into()) }],
    )
}

fn arc(from: NodeRef, to: NodeRef) -> Arc {
    Arc { from, to, weight: 1 }
}

#[test]
fn try_new_enforces_place_budget_boundary_and_weights() {
    let places = |n: u16| (0..n).map(|i| format!("p{i}")).collect::<Vec<_>>();
    assert!(PetriNet::try_new(places(MAX_PETRI_PLACES), vec![], vec![], BTreeSet::new()).is_ok());
    assert_eq!(
        PetriNet::try_new(places(MAX_PETRI_PLACES + 1), vec![], vec![], BTreeSet::new())
            .unwrap_err(),
        ConformanceError::TooManyPlaces { limit: usize::from(MAX_PETRI_PLACES) }
    );

    let (p, t) = two_places_one_transition();
    let zero = Arc {
        from: NodeRef::Place(PlaceId(0)),
        to: NodeRef::Transition(TransitionId(0)),
        weight: 0,
    };
    assert_eq!(
        PetriNet::try_new(p, t, vec![zero], BTreeSet::new()).unwrap_err(),
        ConformanceError::WeightedArc { weight: 0 }
    );
}

#[test]
fn undeclared_source_is_reported_before_undeclared_target() {
    let (p, t) = two_places_one_transition();
    let net = PetriNet::try_new(
        p,
        t,
        vec![arc(NodeRef::Place(PlaceId(5)), NodeRef::Transition(TransitionId(9)))],
        BTreeSet::new(),
    )
    .unwrap();
    assert_eq!(
        validate_petri(&net),
        Err(ConformanceError::UnknownNodeRef { side: "source", id: "place 5".into() })
    );
}

#[test]
fn undeclared_transition_target_names_the_transition() {
    let (p, t) = two_places_one_transition();
    let net = PetriNet::try_new(
        p,
        t,
        vec![arc(NodeRef::Place(PlaceId(0)), NodeRef::Transition(TransitionId(1)))],
        BTreeSet::new(),
    )
    .unwrap();
    assert_eq!(
        validate_petri(&net),
        Err(ConformanceError::UnknownNodeRef { side: "target", id: "transition 1".into() })
    );
}

#[test]
fn initial_marking_boundary_is_places_len_exclusive() {
    let (p, t) = two_places_one_transition();
    let ok = PetriNet::try_new(p.clone(), t.clone(), vec![], BTreeSet::from([PlaceId(1)])).unwrap();
    assert_eq!(validate_petri(&ok), Ok(()));
    let bad = PetriNet::try_new(p, t, vec![], BTreeSet::from([PlaceId(2)])).unwrap();
    assert_eq!(
        validate_petri(&bad),
        Err(ConformanceError::UnknownNodeRef { side: "initial-marking", id: "place 2".into() })
    );
}

#[test]
fn empty_net_is_admitted() {
    let net = PetriNet::try_new(vec![], vec![], vec![], BTreeSet::new()).unwrap();
    assert_eq!(validate_petri(&net), Ok(()));
}
