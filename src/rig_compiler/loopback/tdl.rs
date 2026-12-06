//! Tactical data link loopback replica.
//!
//! Protocol-exact, in-memory data link: fixed-width binary frame
//! encode/decode with sequence numbers and a BLAKE3 frame-check sequence,
//! plus a deterministic fault injector whose loss, duplication, and
//! reordering outcomes are typed values, never silent behavior, and a
//! receiver-side sequence validator that classifies every arrival as an
//! in-order, gap, duplicate, or stale event. No sockets, threads, or wall
//! clock; decode is total (any byte input yields a frame or a typed
//! refusal, never a panic).

use core::fmt;

use crate::rig_compiler::error::RigError;
use crate::rig_compiler::loopback::{fcs4, malformed};

/// Data-link frame magic bytes (`"TDL1"`).
pub const TDL_FRAME_MAGIC: [u8; 4] = [0x54, 0x44, 0x4C, 0x31];
/// Frame-check sequence width in bytes.
pub const TDL_FCS_LEN: usize = 4;
/// Duplicate-detection window width (sequence numbers) at the validator.
pub const TDL_SEQ_WINDOW: u32 = 64;

/// One tactical data link frame: sequence number plus opaque payload.
///
/// Wire layout: `magic[4] | seq: u32 (LE) | payload_len: u16 (LE) | payload
/// | fcs[4]`, where `fcs` is the truncated BLAKE3 check over everything
/// before it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkFrame {
    /// Strictly increasing sender sequence number (wraps at `u32::MAX`).
    pub seq: u32,
    /// Opaque frame body carried verbatim across the link.
    pub payload: Vec<u8>,
}

impl LinkFrame {
    /// Encode this frame into its exact wire representation, appending the
    /// BLAKE3 frame-check sequence computed over the header and payload.
    ///
    /// # Errors
    ///
    /// Refuses payloads that exceed the 16-bit frame width with a typed
    /// serialization error; the wire is never silently truncated.
    pub fn encode(&self) -> Result<Vec<u8>, RigError> {
        let len = u16::try_from(self.payload.len()).map_err(|_| {
            RigError::SerializationFailure("TDL payload exceeds 65535 bytes".into())
        })?;
        let mut wire = Vec::with_capacity(14 + self.payload.len());
        wire.extend_from_slice(&TDL_FRAME_MAGIC);
        wire.extend_from_slice(&self.seq.to_le_bytes());
        wire.extend_from_slice(&len.to_le_bytes());
        wire.extend_from_slice(&self.payload);
        let fcs = fcs4(&wire);
        wire.extend_from_slice(&fcs);
        Ok(wire)
    }

    /// Total wire decode with frame-check verification.
    ///
    /// # Errors
    ///
    /// Returns [`RigError::SerializationFailure`] for truncation, bad
    /// magic, payload-length lies, and any corrupted check sequence: a
    /// single flipped byte anywhere in the frame is refused, which keeps
    /// the FCS non-decorative.
    pub fn decode(wire: &[u8]) -> Result<Self, RigError> {
        if wire.len() < 14 {
            return Err(malformed(&format!("truncated frame: {} bytes", wire.len())));
        }
        if wire[0..4] != TDL_FRAME_MAGIC {
            return Err(malformed("bad frame magic"));
        }
        let declared = 14 + usize::from(u16::from_le_bytes([wire[8], wire[9]]));
        if wire.len() != declared {
            return Err(malformed(&format!(
                "payload length lie: declared {declared}, actual {}",
                wire.len()
            )));
        }
        let (body, fcs) = wire.split_at(wire.len() - TDL_FCS_LEN);
        if fcs != fcs4(body) {
            return Err(malformed("frame check sequence mismatch"));
        }
        Ok(Self {
            seq: u32::from_le_bytes([wire[4], wire[5], wire[6], wire[7]]),
            payload: wire[10..wire.len() - TDL_FCS_LEN].to_vec(),
        })
    }
}

/// Scripted link impairment applied to one transmission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LinkFault {
    /// No impairment: the frame is delivered (after any held reorder frame).
    Clear,
    /// The frame is dropped on the wire.
    Loss,
    /// The frame is emitted twice, byte-identical.
    Duplication,
    /// The frame is held by the link and released only when a later frame
    /// is transmitted.
    Reorder,
}

/// One typed wire event produced by [`DataLink::transmit`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Emission {
    /// A single frame placed on the wire.
    Delivered(LinkFrame),
    /// Two byte-identical copies placed on the wire.
    Duplicated(LinkFrame),
    /// A previously held frame flushed to the wire ahead of this transmit.
    Released(LinkFrame),
    /// Nothing was placed on the wire for this sequence number.
    Lost {
        /// Sequence number of the dropped frame.
        seq: u32,
    },
    /// The frame was swallowed into the reorder buffer.
    Held {
        /// Sequence number of the held frame.
        seq: u32,
    },
}

impl fmt::Display for Emission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Delivered(frame) => write!(f, "delivered(seq={})", frame.seq),
            Self::Duplicated(frame) => write!(f, "duplicated(seq={})", frame.seq),
            Self::Released(frame) => write!(f, "released(seq={})", frame.seq),
            Self::Lost { seq } => write!(f, "lost(seq={seq})"),
            Self::Held { seq } => write!(f, "held(seq={seq})"),
        }
    }
}

/// Typed outcome of one transmit: the ordered wire emissions it produced
/// plus any frame still held in the reorder buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransmitReport {
    /// Wire events in the exact order they entered the link output.
    pub emissions: Vec<Emission>,
    /// Sequence number still held by the reorder buffer, if any.
    pub held_seq: Option<u32>,
}

/// Deterministic tactical data link with a single-slot reorder buffer.
///
/// The link never fabricates delivery: loss emits nothing, reorder holds
/// the frame, and every emission is a decodable wire frame or a typed
/// `Lost`/`Held` marker.
#[derive(Debug, Clone, Default)]
pub struct DataLink {
    held: Option<LinkFrame>,
}

impl DataLink {
    /// Create an empty link with no held frames.
    #[must_use]
    pub const fn new() -> Self {
        Self { held: None }
    }

    /// Sequence number currently held by the reorder buffer.
    #[must_use]
    pub const fn held_seq(&self) -> Option<u32> {
        match &self.held {
            Some(frame) => Some(frame.seq),
            None => None,
        }
    }

    /// Transmit `frame` under `fault`, returning the typed outcome.
    ///
    /// Reorder semantics: at most one frame is held at a time. Holding a
    /// second frame releases the first (as [`Emission::Released`]) and
    /// holds the newer one; any delivered-or-duplicated transmit first
    /// releases a held frame ahead of the current frame.
    #[must_use]
    pub fn transmit(&mut self, frame: LinkFrame, fault: LinkFault) -> TransmitReport {
        let mut emissions = Vec::new();
        match fault {
            LinkFault::Loss => emissions.push(Emission::Lost { seq: frame.seq }),
            LinkFault::Reorder => {
                if let Some(previous) = self.held.take() {
                    emissions.push(Emission::Released(previous));
                }
                emissions.push(Emission::Held { seq: frame.seq });
                self.held = Some(frame);
            }
            LinkFault::Clear | LinkFault::Duplication => {
                if let Some(previous) = self.held.take() {
                    emissions.push(Emission::Released(previous));
                }
                if fault == LinkFault::Duplication {
                    emissions.push(Emission::Duplicated(frame));
                } else {
                    emissions.push(Emission::Delivered(frame));
                }
            }
        }
        TransmitReport { emissions, held_seq: self.held_seq() }
    }
}

/// Receiver-side sequence classification for arrivals decoded off the wire.
///
/// Bounded duplicate memory: the validator remembers at most
/// [`TDL_SEQ_WINDOW`] recent sequence numbers and evicts entries below the
/// moving low-water mark.
#[derive(Debug, Clone)]
pub struct SeqValidator {
    /// Next sequence number expected in strict order.
    next_expected: u32,
    /// Recently observed sequence numbers inside the duplicate window.
    window: std::collections::BTreeSet<u32>,
}

/// Typed classification of one observed sequence number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeqCheck {
    /// Arrival was exactly the next expected sequence number.
    InOrder {
        /// Observed sequence number.
        seq: u32,
    },
    /// Arrival skipped one or more sequence numbers (loss evidence).
    GapDetected {
        /// Sequence number expected before the arrival.
        expected: u32,
        /// Sequence number actually received.
        received: u32,
    },
    /// Arrival repeats a sequence number inside the duplicate window.
    Duplicate {
        /// Sequence number received more than once.
        seq: u32,
    },
    /// Arrival is below the expected sequence number but was not tracked
    /// as a duplicate (reorder or stale retransmission evidence).
    Stale {
        /// Sequence number received.
        seq: u32,
        /// Sequence number the receiver is waiting for.
        next_expected: u32,
    },
}

impl SeqValidator {
    /// Create a validator expecting `first_seq` as its first arrival.
    #[must_use]
    pub const fn new(first_seq: u32) -> Self {
        Self { next_expected: first_seq, window: std::collections::BTreeSet::new() }
    }

    /// Sequence number this validator is currently waiting for.
    #[must_use]
    pub const fn next_expected(&self) -> u32 {
        self.next_expected
    }

    /// Classify one arrival and advance the validator state.
    ///
    /// Precedence rule: window membership dominates. A sequence number
    /// tracked in the duplicate window is a [`SeqCheck::Duplicate`]
    /// retransmission even when it sits below `next_expected` — the
    /// original arrival is on record, so the re-seen frame is duplication
    /// evidence, never reorder evidence. [`SeqCheck::Stale`] is reserved
    /// for a below-`next_expected` arrival that was never tracked: the
    /// signature of a reordered or lost-then-late frame. In-order and gap
    /// arrivals advance `next_expected` past the observed sequence number;
    /// duplicates and stale arrivals leave it unchanged.
    pub fn observe(&mut self, seq: u32) -> SeqCheck {
        if seq == self.next_expected {
            self.advance_past(seq);
            return SeqCheck::InOrder { seq };
        }
        if seq > self.next_expected {
            let expected = self.next_expected;
            self.advance_past(seq);
            return SeqCheck::GapDetected { expected, received: seq };
        }
        if self.window.contains(&seq) {
            return SeqCheck::Duplicate { seq };
        }
        SeqCheck::Stale { seq, next_expected: self.next_expected }
    }

    /// Record `seq` as seen and move the expectation past it, evicting
    /// window entries that fell below the new low-water mark.
    fn advance_past(&mut self, seq: u32) {
        self.next_expected = seq.saturating_add(1);
        self.window.insert(seq);
        let low_water = self.next_expected.saturating_sub(TDL_SEQ_WINDOW);
        while let Some(oldest) = self.window.first().copied() {
            if oldest >= low_water {
                break;
            }
            self.window.remove(&oldest);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{DataLink, Emission, LinkFault, LinkFrame, SeqCheck, SeqValidator};

    #[test]
    fn reorder_holds_then_releases_ahead_of_later_frame() {
        let mut link = DataLink::new();
        let first = LinkFrame { seq: 1, payload: vec![0x01] };
        let second = LinkFrame { seq: 2, payload: vec![0x02] };
        let held_report = link.transmit(first.clone(), LinkFault::Reorder);
        assert_eq!(held_report.emissions, vec![Emission::Held { seq: 1 }]);
        assert_eq!(held_report.held_seq, Some(1));
        let release_report = link.transmit(second, LinkFault::Clear);
        assert_eq!(
            release_report.emissions,
            vec![
                Emission::Released(first),
                Emission::Delivered(LinkFrame { seq: 2, payload: vec![0x02] }),
            ]
        );
        assert_eq!(release_report.held_seq, None);
    }

    #[test]
    fn validator_types_gap_duplicate_and_stale() {
        let mut validator = SeqValidator::new(1);
        assert_eq!(validator.observe(1), SeqCheck::InOrder { seq: 1 });
        assert_eq!(validator.observe(2), SeqCheck::InOrder { seq: 2 });
        assert_eq!(validator.observe(5), SeqCheck::GapDetected { expected: 3, received: 5 });
        assert_eq!(validator.observe(5), SeqCheck::Duplicate { seq: 5 });
        // Re-seen below next_expected: window membership (Duplicate) takes
        // precedence over staleness — the original arrival is on record, so
        // this is a duplicate retransmission, not reorder evidence.
        assert_eq!(validator.observe(2), SeqCheck::Duplicate { seq: 2 });
        // Untracked below next_expected: the reorder/loss signature (seq 4
        // was never transmitted and is outside the tracked window).
        assert_eq!(validator.observe(4), SeqCheck::Stale { seq: 4, next_expected: 6 });
    }
}
