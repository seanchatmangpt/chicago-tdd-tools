//! Minimal NATO court identifier and scoping disclosure surface required by `rig_compiler`.

/// Court identifier and verdict value types mirroring `src/nato/court.rs`.
pub mod court {
    use serde::{Deserialize, Serialize};

    use crate::nato::registry::COURT_NAMES;

    /// Verdict of a court run.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub enum Verdict {
        /// The candidate satisfied the court's law.
        Pass,
        /// The candidate violated the court's law.
        Fail,
        /// The court did not evaluate the candidate at all.
        Refused,
    }

    /// Court identifier. 20 courts, N01..N20.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
    #[repr(u8)]
    pub enum CourtId {
        /// Court 01.
        N01 = 1,
        /// Court 02.
        N02 = 2,
        /// Court 03.
        N03 = 3,
        /// Court 04.
        N04 = 4,
        /// Court 05.
        N05 = 5,
        /// Court 06.
        N06 = 6,
        /// Court 07.
        N07 = 7,
        /// Court 08.
        N08 = 8,
        /// Court 09.
        N09 = 9,
        /// Court 10.
        N10 = 10,
        /// Court 11.
        N11 = 11,
        /// Court 12.
        N12 = 12,
        /// Court 13.
        N13 = 13,
        /// Court 14.
        N14 = 14,
        /// Court 15.
        N15 = 15,
        /// Court 16.
        N16 = 16,
        /// Court 17.
        N17 = 17,
        /// Court 18.
        N18 = 18,
        /// Court 19.
        N19 = 19,
        /// Court 20.
        N20 = 20,
    }

    impl CourtId {
        /// Numeric court number (1..=20).
        pub fn id_number(self) -> u8 {
            self as u8
        }

        /// Canonical name (`N01`..`N20`), read from [`COURT_NAMES`].
        pub fn canonical(self) -> &'static str {
            COURT_NAMES[(self.id_number() - 1) as usize]
        }
    }
}

/// Canonical 20-court identifier registry mirroring `src/nato/registry.rs` without
/// pulling in the full `nato::Court` implementations.
pub mod registry {
    use crate::nato::court::CourtId;

    /// Registered court identifier entry.
    #[derive(Clone, Copy)]
    pub struct CourtEntry {
        /// Court identifier.
        pub id: CourtId,
    }

    /// Canonical court names, indexed by `court_id_number - 1`.
    pub static COURT_NAMES: [&str; 20] = [
        "N01", "N02", "N03", "N04", "N05", "N06", "N07", "N08", "N09", "N10", "N11", "N12", "N13",
        "N14", "N15", "N16", "N17", "N18", "N19", "N20",
    ];

    /// Canonical 20-court registry in `N01`..`N20` order.
    pub static COURT_REGISTRY: [CourtEntry; 20] = [
        CourtEntry { id: CourtId::N01 },
        CourtEntry { id: CourtId::N02 },
        CourtEntry { id: CourtId::N03 },
        CourtEntry { id: CourtId::N04 },
        CourtEntry { id: CourtId::N05 },
        CourtEntry { id: CourtId::N06 },
        CourtEntry { id: CourtId::N07 },
        CourtEntry { id: CourtId::N08 },
        CourtEntry { id: CourtId::N09 },
        CourtEntry { id: CourtId::N10 },
        CourtEntry { id: CourtId::N11 },
        CourtEntry { id: CourtId::N12 },
        CourtEntry { id: CourtId::N13 },
        CourtEntry { id: CourtId::N14 },
        CourtEntry { id: CourtId::N15 },
        CourtEntry { id: CourtId::N16 },
        CourtEntry { id: CourtId::N17 },
        CourtEntry { id: CourtId::N18 },
        CourtEntry { id: CourtId::N19 },
        CourtEntry { id: CourtId::N20 },
    ];
}

#[path = "../../../../src/nato/disclosure.rs"]
pub mod disclosure;
