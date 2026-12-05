//! W4 lane 14: session tick wraparound ordering + `guest_receipt_checked`
//! host policy rejection. Real session, real receipt codec, real seal gate.
#![cfg(feature = "conformance")]
#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
// JUSTIFICATION: integration-test code; panics are the failure channel.

use chicago_tdd_tools::conformance::loader::{ActivityDecl, PowlModel, PowlNode};
use chicago_tdd_tools::conformance::{
    ConformanceError, ConformanceSession, Phase, ReportOutcome, YieldStatus,
};
use std::collections::BTreeMap;

fn three_atom_model() -> PowlModel {
    let mut activities = BTreeMap::new();
    for name in ["handle", "fork", "approve"] {
        activities.insert(
            name.to_string(),
            ActivityDecl { source: "log".to_string(), event: name.to_string() },
        );
    }
    PowlModel {
        activities,
        declaration_order: vec!["handle".into(), "fork".into(), "approve".into()],
        root: PowlNode::Sequence(vec![
            PowlNode::Activity("handle".into()),
            PowlNode::Activity("fork".into()),
            PowlNode::Activity("approve".into()),
        ]),
    }
}

/// OCEL64 word: activity in bits [7:0], tick in bits [15:8].
fn event(tid: u8, tick: u8) -> u64 {
    u64::from(tid) | (u64::from(tick) << 8)
}

fn run(words: &[u64]) -> (ConformanceSession, YieldStatus) {
    let mut s = ConformanceSession::from_model(&three_atom_model()).unwrap();
    s.attach_stream(words).unwrap();
    let status = s.step_budget(16);
    (s, status)
}

#[test]
fn wrap_255_to_0_then_1_completes_all_three_steps() {
    let (s, status) = run(&[event(0, 254), event(1, 255), event(2, 0)]);
    match status {
        YieldStatus::Complete(report) => {
            assert_eq!(report.steps_executed, 3);
            assert_eq!(report.outcome, ReportOutcome::Complete);
        }
        other => panic!("expected Complete across wrap, got {other:?}"),
    }
    assert_eq!(*s.phase(), Phase::Complete);
}

#[test]
fn after_wrap_repeating_zero_is_out_of_order() {
    let (s, status) = run(&[event(0, 255), event(1, 0), event(2, 0)]);
    match status {
        YieldStatus::Violation(ConformanceError::OutOfOrder { prev_tick: 0, tick: 0, .. }) => {}
        other => panic!("expected OutOfOrder 0->0, got {other:?}"),
    }
    assert_eq!(s.steps_done(), 2);
}

#[test]
fn wrap_skipping_zero_is_not_lawful() {
    // 255 -> 1 jumps ahead modularly (expected 0): must latch a violation.
    let (s, status) = run(&[event(0, 255), event(1, 1)]);
    assert!(matches!(status, YieldStatus::Violation(_)), "got {status:?}");
    assert!(matches!(s.phase(), Phase::Faulted(_)));
    assert_eq!(s.steps_done(), 1);
}

#[test]
fn backward_step_across_high_ticks_is_out_of_order() {
    let (_s, status) = run(&[event(0, 255), event(1, 254)]);
    match status {
        YieldStatus::Violation(ConformanceError::OutOfOrder {
            prev_tick: 255, tick: 254, ..
        }) => {}
        other => panic!("expected OutOfOrder 255->254, got {other:?}"),
    }
}

#[cfg(all(feature = "wasm-guest", feature = "ledger"))]
mod host_policy {
    use super::*;
    use chicago_tdd_tools::conformance::guest_seal::{
        encode_receipt_wire, guest_receipt_checked, seal_wire, SealError,
    };
    use chicago_tdd_tools::ledger::receipt::CourtOutcome;

    const SUBJECT: [u8; 32] = [0x5A; 32];
    const DIGEST: [u8; 32] = [0x11; 32];
    const COMPLETE: u8 = 1;

    #[test]
    fn matching_terminal_marking_seals_as_pass() {
        let r = guest_receipt_checked(SUBJECT, 3, 3, COMPLETE, DIGEST, 1 << 3, 1 << 3);
        assert_eq!(r.metrics.outcome, CourtOutcome::Pass);
        let sealed = seal_wire(&encode_receipt_wire(&r)).unwrap();
        assert_eq!(sealed.receipt().metrics.outcome, CourtOutcome::Pass);
    }

    #[test]
    fn mismatched_terminal_marking_is_refused_by_host_seal() {
        let r = guest_receipt_checked(SUBJECT, 3, 3, COMPLETE, DIGEST, 1 << 2, 1 << 3);
        assert_eq!(r.metrics.outcome, CourtOutcome::Skip);
        match seal_wire(&encode_receipt_wire(&r)) {
            Err(SealError::NotAdmitted { outcome: CourtOutcome::Skip }) => {}
            other => panic!("expected NotAdmitted(Skip), got {:?}", other.map(|_| ())),
        }
    }

    #[test]
    fn truncated_replay_is_refused_even_with_matching_marking() {
        let r = guest_receipt_checked(SUBJECT, 2, 3, COMPLETE, DIGEST, 1 << 3, 1 << 3);
        assert_eq!(r.metrics.outcome, CourtOutcome::Skip);
        assert!(!r.metrics.budget_met);
        assert!(matches!(
            seal_wire(&encode_receipt_wire(&r)),
            Err(SealError::NotAdmitted { outcome: CourtOutcome::Skip })
        ));
    }

    #[test]
    fn marking_mismatch_does_not_upgrade_a_fault() {
        // Faulted byte (2) stays Fail regardless of marking; sealed refuses Fail.
        let r = guest_receipt_checked(SUBJECT, 1, 3, 2, DIGEST, 1 << 3, 1 << 3);
        assert_eq!(r.metrics.outcome, CourtOutcome::Fail);
        assert!(matches!(
            seal_wire(&encode_receipt_wire(&r)),
            Err(SealError::NotAdmitted { outcome: CourtOutcome::Fail })
        ));
    }

    #[test]
    fn real_session_final_marking_feeds_checked_receipt_to_pass() {
        let (s, status) = run(&[event(0, 255), event(1, 0), event(2, 1)]);
        assert!(matches!(status, YieldStatus::Complete(_)));
        let r = guest_receipt_checked(SUBJECT, 3, 3, COMPLETE, DIGEST, s.marking(), 1 << 3);
        assert_eq!(r.metrics.outcome, CourtOutcome::Pass);
    }
}
