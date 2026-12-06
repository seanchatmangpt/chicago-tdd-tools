//! Sovereign telemetry sink loopback replica.
//!
//! Protocol-exact, in-memory replica of a sovereign telemetry endpoint:
//! it accepts fixed-width binary sample frames under a hard quota, mints a
//! BLAKE3-digest receipt for every accepted frame, and refuses with typed
//! backpressure once the quota is exhausted. Non-finite signal values are
//! refused fail-closed before any quota accounting, mirroring the
//! fail-closed telemetry law of the rig planes. No sockets, threads, or
//! wall clock.

use crate::rig_compiler::error::RigError;
use crate::rig_compiler::loopback::{fcs4, malformed};

/// Sink frame magic bytes (`"TSK1"`).
pub const SINK_FRAME_MAGIC: [u8; 4] = [0x54, 0x53, 0x4B, 0x31];
/// Exact encoded frame width in bytes (header 4 + tick 8 + channel 12 +
/// value 8 + fcs 4).
pub const SINK_FRAME_BYTES: usize = 36;
/// Fixed channel identifier width in bytes.
pub const SINK_CHANNEL_LEN: usize = 12;

/// One telemetry sample and its exact fixed-width wire frame.
///
/// Frame layout: `magic[4] | tick: u64 (LE) | channel[12] |
/// value_bits: u64 (LE, IEEE-754) | fcs[4]`.
#[derive(Debug, Clone, PartialEq)]
pub struct SinkSample {
    /// Sender tick the sample was observed at.
    pub tick: u64,
    /// Opaque channel identifier.
    pub channel: [u8; SINK_CHANNEL_LEN],
    /// IEEE-754 sample value, carried bit-exact across the wire.
    pub value: f64,
}

impl SinkSample {
    /// Encode this sample into its exact 36-byte wire frame.
    ///
    /// # Errors
    ///
    /// Refuses non-finite values at the wire boundary with a typed
    /// serialization error: a sink frame that cannot carry a lawful signal
    /// is never placed on the wire.
    pub fn encode(&self) -> Result<Vec<u8>, RigError> {
        if !self.value.is_finite() {
            return Err(RigError::SerializationFailure(format!(
                "sink frame carries non-finite value ({}) on channel {}",
                self.value,
                hex::encode(self.channel)
            )));
        }
        let mut wire = Vec::with_capacity(SINK_FRAME_BYTES);
        wire.extend_from_slice(&SINK_FRAME_MAGIC);
        wire.extend_from_slice(&self.tick.to_le_bytes());
        wire.extend_from_slice(&self.channel);
        wire.extend_from_slice(&self.value.to_bits().to_le_bytes());
        let fcs = fcs4(&wire);
        wire.extend_from_slice(&fcs);
        Ok(wire)
    }

    /// Total wire decode of an exact 36-byte frame with check verification.
    ///
    /// # Errors
    ///
    /// Returns [`RigError::SerializationFailure`] on wrong length, bad
    /// magic, and corrupted check sequences.
    pub fn decode(wire: &[u8]) -> Result<Self, RigError> {
        if wire.len() != SINK_FRAME_BYTES {
            return Err(malformed(&format!(
                "sink frame must be {SINK_FRAME_BYTES} bytes, got {}",
                wire.len()
            )));
        }
        if wire[0..4] != SINK_FRAME_MAGIC {
            return Err(malformed("bad sink frame magic"));
        }
        let (body, fcs) = wire.split_at(wire.len() - 4);
        if fcs != fcs4(body) {
            return Err(malformed("sink frame check sequence mismatch"));
        }
        let mut channel = [0u8; SINK_CHANNEL_LEN];
        channel.copy_from_slice(&wire[12..24]);
        Ok(Self {
            tick: u64::from_le_bytes([
                wire[4], wire[5], wire[6], wire[7], wire[8], wire[9], wire[10], wire[11],
            ]),
            channel,
            value: f64::from_bits(u64::from_le_bytes([
                wire[24], wire[25], wire[26], wire[27], wire[28], wire[29], wire[30], wire[31],
            ])),
        })
    }
}

/// Receipt minted by the sink for one accepted frame.
///
/// The digest is a real consequence record: recomputing the BLAKE3 hash of
/// the accepted frame bytes must reproduce it exactly, and any tampered
/// byte diverges from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SinkReceipt {
    /// Monotonic receipt number starting at 1 per sink instance.
    pub receipt_no: u64,
    /// BLAKE3 digest over the exact accepted frame bytes.
    pub frame_digest: [u8; 32],
    /// Fill level after acceptance (accepted count including this frame).
    pub fill: usize,
    /// Hard quota the sink enforces.
    pub quota: usize,
}

/// Typed refusal returned by [`TelemetrySink::accept`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SinkRefusal {
    /// Quota exhausted: the sink is full and the frame was not accepted.
    Backpressure {
        /// Hard quota of the sink.
        quota: usize,
        /// Frames already accepted when the refusal fired.
        accepted: usize,
    },
    /// Non-finite signal value refused fail-closed before any accounting.
    NonFiniteSignal {
        /// Channel the non-finite value arrived on.
        channel: [u8; SINK_CHANNEL_LEN],
        /// Raw IEEE-754 bits of the refused value.
        value_bits: u64,
    },
}

/// Sovereign telemetry sink replica with a hard acceptance quota.
#[derive(Debug, Clone)]
pub struct TelemetrySink {
    /// Hard frame quota (at least one).
    quota: usize,
    /// BLAKE3 digests of accepted frames in acceptance order.
    digests: Vec<[u8; 32]>,
    /// Monotonic receipt counter.
    next_receipt_no: u64,
}

impl TelemetrySink {
    /// Create a sink with the given hard quota.
    ///
    /// # Errors
    ///
    /// Refuses a zero quota: a sink that accepts nothing cannot mint
    /// receipts, and a silent always-refusing endpoint would fabricate
    /// backpressure as success.
    pub fn new(quota: usize) -> Result<Self, RigError> {
        if quota == 0 {
            return Err(RigError::SerializationFailure(
                "telemetry sink quota must be at least one frame".into(),
            ));
        }
        Ok(Self { quota, digests: Vec::with_capacity(quota), next_receipt_no: 1 })
    }

    /// Hard quota of this sink.
    #[must_use]
    pub const fn quota(&self) -> usize {
        self.quota
    }

    /// Frames accepted so far.
    #[must_use]
    pub const fn accepted(&self) -> usize {
        self.digests.len()
    }

    /// Frames still admissible before backpressure.
    #[must_use]
    pub const fn remaining(&self) -> usize {
        self.quota.saturating_sub(self.digests.len())
    }

    /// Accepted-frame digests in acceptance order (receipt replay corpus).
    #[must_use]
    pub fn digests(&self) -> &[[u8; 32]] {
        &self.digests
    }

    /// Accept `sample`, minting a receipt or refusing with a typed outcome.
    ///
    /// Non-finite values are refused before quota accounting; an exhausted
    /// quota refuses with [`SinkRefusal::Backpressure`] and accepts nothing.
    ///
    /// # Errors
    ///
    /// Returns [`SinkRefusal::NonFiniteSignal`] for a non-finite sample
    /// value and [`SinkRefusal::Backpressure`] once
    /// [`TelemetrySink::accepted`] has reached [`TelemetrySink::quota`].
    pub fn accept(&mut self, sample: &SinkSample) -> Result<SinkReceipt, SinkRefusal> {
        if !sample.value.is_finite() {
            return Err(SinkRefusal::NonFiniteSignal {
                channel: sample.channel,
                value_bits: sample.value.to_bits(),
            });
        }
        if self.digests.len() >= self.quota {
            return Err(SinkRefusal::Backpressure {
                quota: self.quota,
                accepted: self.digests.len(),
            });
        }
        let Ok(frame) = sample.encode() else {
            return Err(SinkRefusal::NonFiniteSignal {
                channel: sample.channel,
                value_bits: sample.value.to_bits(),
            });
        };
        let digest: [u8; 32] = *blake3::hash(&frame).as_bytes();
        let receipt = SinkReceipt {
            receipt_no: self.next_receipt_no,
            frame_digest: digest,
            fill: self.digests.len().saturating_add(1),
            quota: self.quota,
        };
        self.next_receipt_no = self.next_receipt_no.saturating_add(1);
        self.digests.push(digest);
        Ok(receipt)
    }
}
