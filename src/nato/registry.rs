#![cfg(feature = "nato")]
//! Court registry: constructor entries and canonical court names.
//!
//! Real court implementations land in later lanes; this module fixes the
//! registry shape and the canonical `N01`..`N20` naming now so receipts
//! minted by later lanes are stable.

// Lint-scope note: NATO court-harness and ledger wire-format modules use
// domain literals, metric casts, and court-assertion panics by design; the
// style-class lints below are allowed at module scope with this
// justification rather than 300+ inline permits.
#![allow(
    clippy::doc_markdown,
    clippy::must_use_candidate,
    clippy::use_self,
    clippy::missing_const_for_fn,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_lossless,
    clippy::cast_precision_loss,
    clippy::too_long_first_doc_paragraph,
    clippy::doc_overindented_list_items,
    clippy::doc_lazy_continuation,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    clippy::explicit_iter_loop,
    clippy::unusual_byte_groupings,
    clippy::unreadable_literal,
    clippy::similar_names,
    clippy::many_single_char_names,
    clippy::too_many_lines,
    clippy::unused_self,
    clippy::needless_pass_by_value,
    clippy::uninlined_format_args,
    clippy::needless_range_loop,
    clippy::needless_continue,
    clippy::unnecessary_wraps,
    clippy::double_must_use,
    clippy::op_ref,
    clippy::match_same_arms,
    clippy::type_complexity,
    clippy::or_fun_call,
    clippy::nonminimal_bool,
    clippy::unnecessary_map_or,
    clippy::manual_is_multiple_of,
    clippy::manual_midpoint,
    clippy::identity_op,
    clippy::format_collect,
    clippy::trivially_copy_pass_by_ref
)]

use crate::nato::bell_lapadula::BellLapadulaCourt;
use crate::nato::cache::CacheCourt;
use crate::nato::court::{Court, CourtId, Pillar};
use crate::nato::disasm::DisasmCourt;
use crate::nato::dossier_court::DossierCourt;
use crate::nato::entropy::EntropyCourt;
use crate::nato::hamming::HammingProfileCourt;
use crate::nato::kat::KatCourt;
use crate::nato::liveness::LivenessCourt;
use crate::nato::mils::MilSeparationCourt;
use crate::nato::orthogonality::OrthogonalityCourt;
use crate::nato::reproducible::ReproducibleCourt;
use crate::nato::seu::{SeuDoubleBitCourt, SeuSingleBitCourt};
use crate::nato::stackbound::StackBoundCourt;
use crate::nato::thrash::Cast32ThrashCourt;
use crate::nato::tick::ClockGlitchCourt;
use crate::nato::timing::TimingCourt;
use crate::nato::torn::TornWriteCourt;
use crate::nato::wcet::WcetCourt;
use crate::nato::zero_ambient::ZeroAmbientCourt;

/// One registered court: its id, pillar, and a constructor.
#[derive(Clone)]
pub struct CourtEntry {
    /// Court identifier.
    pub id: crate::nato::court::CourtId,
    /// Capability pillar.
    pub pillar: crate::nato::court::Pillar,
    /// Boxed constructor for the concrete court.
    pub ctor: fn() -> Box<dyn Court>,
}

/// Canonical court names, indexed by `court_id_number - 1`.
pub static COURT_NAMES: [&str; 20] = [
    "N01", "N02", "N03", "N04", "N05", "N06", "N07", "N08", "N09", "N10", "N11", "N12", "N13",
    "N14", "N15", "N16", "N17", "N18", "N19", "N20",
];

/// Registry entry constructor helper: keeps the 20-entry table literal
/// readable (`entry(CourtId::Nxx, Pillar::X, || Box::new(XCourt))`).
const fn entry(
    id: crate::nato::court::CourtId,
    pillar: crate::nato::court::Pillar,
    ctor: fn() -> Box<dyn Court>,
) -> CourtEntry {
    CourtEntry { id, pillar, ctor }
}

/// The canonical 20-court registry, in `N01`..`N20` order. Every entry's
/// `id`/`pillar` are the landed court's own `ID`/`PILLAR` consts (the consts
/// are the law); the ctor is zero-arg for all 20 courts.
pub static COURT_REGISTRY: [CourtEntry; 20] = [
    entry(CourtId::N01, Pillar::Security, || Box::new(MilSeparationCourt)),
    entry(CourtId::N02, Pillar::Proof, || Box::new(OrthogonalityCourt)),
    entry(CourtId::N03, Pillar::Security, || Box::new(BellLapadulaCourt)),
    entry(CourtId::N04, Pillar::Dossier, || Box::new(ZeroAmbientCourt)),
    entry(CourtId::N05, Pillar::Timing, || Box::new(TimingCourt)),
    entry(CourtId::N06, Pillar::Timing, || Box::new(DisasmCourt)),
    entry(CourtId::N07, Pillar::Timing, || Box::new(CacheCourt)),
    entry(CourtId::N08, Pillar::Security, || Box::new(HammingProfileCourt)),
    entry(CourtId::N09, Pillar::Resilience, || Box::new(SeuSingleBitCourt)),
    entry(CourtId::N10, Pillar::Resilience, || Box::new(SeuDoubleBitCourt)),
    entry(CourtId::N11, Pillar::Resilience, || Box::new(TornWriteCourt)),
    entry(CourtId::N12, Pillar::Resilience, || Box::new(ClockGlitchCourt)),
    entry(CourtId::N13, Pillar::Timing, || Box::new(WcetCourt)),
    entry(CourtId::N14, Pillar::Resilience, || Box::new(Cast32ThrashCourt)),
    entry(CourtId::N15, Pillar::Proof, || Box::new(LivenessCourt)),
    entry(CourtId::N16, Pillar::Dossier, || Box::new(StackBoundCourt)),
    entry(CourtId::N17, Pillar::Security, || Box::new(KatCourt)),
    entry(CourtId::N18, Pillar::Security, || Box::new(EntropyCourt)),
    entry(CourtId::N19, Pillar::Proof, || Box::new(ReproducibleCourt)),
    entry(CourtId::N20, Pillar::Dossier, || Box::new(DossierCourt::control_default())),
];

/// Resolve a court id from its numeric value (`1..=20`); `None` for anything
/// else — unknown ids are refused, never wrapped or truncated.
#[must_use]
pub const fn court_id_from_number(n: u8) -> Option<CourtId> {
    match n {
        1 => Some(CourtId::N01),
        2 => Some(CourtId::N02),
        3 => Some(CourtId::N03),
        4 => Some(CourtId::N04),
        5 => Some(CourtId::N05),
        6 => Some(CourtId::N06),
        7 => Some(CourtId::N07),
        8 => Some(CourtId::N08),
        9 => Some(CourtId::N09),
        10 => Some(CourtId::N10),
        11 => Some(CourtId::N11),
        12 => Some(CourtId::N12),
        13 => Some(CourtId::N13),
        14 => Some(CourtId::N14),
        15 => Some(CourtId::N15),
        16 => Some(CourtId::N16),
        17 => Some(CourtId::N17),
        18 => Some(CourtId::N18),
        19 => Some(CourtId::N19),
        20 => Some(CourtId::N20),
        _ => None,
    }
}

/// Resolve a court id from its canonical name (`N01`..`N20`); `None` for any
/// other string — unknown court identifiers are refused fail-closed, so a
/// typo'd or forged court id can never enter the registry, receipts, or the
/// dossier pipeline.
#[must_use]
pub fn court_id_from_canonical(name: &str) -> Option<CourtId> {
    let idx = COURT_NAMES.iter().position(|c| *c == name)?;
    court_id_from_number(u8::try_from(idx + 1).ok()?)
}

/// Spec-matrix court domain (release oracle Part IV), indexed by
/// `court_id_number - 1`. The registry holds exactly `N01`..`N20` and each
/// slot carries the domain the spec assigns that court.
pub static COURT_DOMAINS: [&str; 20] = [
    "Structural & Object MC/DC",
    "Symbolic Safety Exhaustion",
    "Panic, Trap & Unwind Absence",
    "Hard Real-Time WCET Ceiling",
    "Stack Depth & Guard Arena",
    "Zero-Allocation & ΔRSS = 0",
    "Weak-Memory & ISR Permutation",
    "Constant-Time Non-Interference",
    "Heavy-Ion SEU/MBU & Glitch",
    "Dissimilar Compiler & 4-ISA",
    "Copper Bird Bus & ABI Torture",
    "Power Bird Cold-Iron & Scram",
    "Patrol Rollover & NaN Immunity",
    "Dual-Kernel POWL Conformance",
    "Out-of-Band Saboteur Court",
    "Byzantine Kalman Sensor Spoof",
    "Concolic CVE & unsafe UB",
    "Supply-Chain & Trojan Census",
    "Cryptographic KAT & Wire Law",
    "Sovereign STANAG 4107 Dossier",
];

/// Governing standard per court (release oracle Part IV), indexed by
/// `court_id_number - 1`, paired with [`COURT_DOMAINS`].
pub static COURT_STANDARDS: [&str; 20] = [
    "DO-178C DAL-A / DO-330",
    "DO-333 / EAL7",
    "SUBSAFE / SIL-4",
    "Airbus FBW Frame Law",
    "DO-178C / RTOS Safety",
    "SUBSAFE Patrol Law",
    "MCM / Loom Exhaustion",
    "STANAG 4107 / TEMPEST",
    "DO-254 / Spaceflight",
    "Shuttle PASS/BFS",
    "ARINC 664 / 1553B",
    "SUBSAFE / IEEE 603",
    "90-Day Submarine Soak",
    "IEEE OCEL 2.0 / PN64",
    "Sandia Positive Control",
    "ARP4754A / AHDCLT",
    "DARPA TRACTOR / NSA",
    "Hermetic Build Law",
    "FIPS 204 / CNSA 2.0",
    "STANAG 4107 / CALS",
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nato::court::{CandidateRef, ControlProbe, CourtOutcome, Verdict};
    use crate::nato::disclosure::ScopingRecord;
    use crate::nato::receipt::ControlResult;

    /// Real registry court with its positive control forced to fail: models a
    /// court whose control no longer catches its known-bad input.
    struct BrokenControl(Box<dyn Court>);

    impl Court for BrokenControl {
        fn id(&self) -> CourtId {
            self.0.id()
        }
        fn pillar(&self) -> Pillar {
            self.0.pillar()
        }
        fn name(&self) -> &'static str {
            self.0.name()
        }
        fn positive_control(&self) -> ControlProbe {
            || false
        }
        fn run(&self, candidate: &CandidateRef) -> CourtOutcome {
            self.0.run(candidate)
        }
    }

    #[test]
    fn every_registered_court_refuses_when_its_control_fails() {
        assert_eq!(COURT_REGISTRY.len(), 20);
        for e in &COURT_REGISTRY {
            let court = BrokenControl((e.ctor)());
            let receipt = crate::nato::court::run_court(
                &court,
                &CandidateRef("broken-control".to_string()),
                "sha-broken-control",
            );
            let name = e.id.canonical();
            assert_eq!(receipt.verdict, Verdict::Refused, "{name} must refuse on failed control");
            assert!(
                matches!(receipt.positive_control, ControlResult::GateRefused { .. }),
                "{name} control result must be GateRefused, got {:?}",
                receipt.positive_control
            );
            assert!(receipt.metrics.is_empty(), "{name} refused run must carry no metrics");
            assert_eq!(receipt.scoping, ScopingRecord::refused_scope(), "{name} scoping");
            assert_eq!(receipt.court_id, e.id, "{name} receipt id");
            assert_eq!(receipt.pillar, e.pillar, "{name} receipt pillar");
        }
    }

    #[test]
    fn registry_ids_and_names_round_trip() {
        for (i, e) in COURT_REGISTRY.iter().enumerate() {
            assert_eq!(e.id.id_number() as usize, i + 1);
            assert_eq!(court_id_from_canonical(e.id.canonical()), Some(e.id));
        }
        // Negative: forged or out-of-range ids are refused.
        assert_eq!(court_id_from_canonical("N21"), None);
        assert_eq!(court_id_from_canonical("n01"), None);
        assert_eq!(court_id_from_number(0), None);
        assert_eq!(court_id_from_number(21), None);
    }
}
