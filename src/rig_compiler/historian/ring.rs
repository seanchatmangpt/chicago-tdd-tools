#![cfg(feature = "rig-compiler")]
//! Fixed-capacity columnar ring batches with chained `BLAKE3` chunk digests.
//!
//! Frames are stored column-major (`fuel`, `pages`, `signals`, `verdicts`,
//! `ticks`) so a consumer scanning one metric never touches the bytes of
//! the others. Capacity is fixed at construction; admission beyond
//! capacity evicts the oldest frame and the eviction count is reported
//! back to the caller as explicit backpressure instead of hidden growth.
//! Every completed chunk of [`CHUNK_DIGEST_LEN`] rows is sealed with a
//! domain-separated `BLAKE3` digest, and the per-chunk digests chain into
//! a tamper-evident summary digest.

use crate::rig_compiler::error::RigError;

/// Domain separator for per-chunk `BLAKE3` column digests.
const CHUNK_DIGEST_DOMAIN: &[u8] = b"ctdd-historian-chunk-v1";
/// Domain separator for the chained summary digest over chunk digests.
const SUMMARY_DIGEST_DOMAIN: &[u8] = b"ctdd-historian-summary-v1";
/// Hard upper bound on retained rows so construction cannot over-commit
/// host memory.
pub const MAX_RING_CAPACITY: usize = 1_048_576;
/// Number of bytes in a `BLAKE3` digest.
pub const CHUNK_DIGEST_LEN: usize = 32;

/// One per-tick telemetry frame admitted into a [`ColumnarRingBatch`].
///
/// Every field is mandatory: a frame with an absent metric is
/// structurally unrepresentable, and a non-finite [`TickFrame::signal_value`]
/// is refused at admission instead of being recorded.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TickFrame {
    /// Monotonic simulation or hardware tick index.
    pub tick: u64,
    /// Instruction fuel consumed by the guest on this tick (`WCET` sample).
    pub fuel_used: u64,
    /// Linear-memory resident pages observed on this tick.
    pub rss_pages: u64,
    /// Primary safety signal value observed on this tick.
    pub signal_value: f64,
    /// Hamming dual-rail verdict codeword emitted on this tick.
    pub verdict_word: u64,
}

impl TickFrame {
    /// Return `true` when every floating-point field is finite.
    #[must_use]
    pub const fn is_finite(&self) -> bool {
        // `f64::is_finite` is not const-stable, so test the bit pattern
        // against the exponent all-ones encoding of NaN and infinities.
        let bits = self.signal_value.to_bits();
        let exponent = (bits >> 52) & 0x7FF;
        exponent != 0x7FF
    }
}

/// Fixed-capacity columnar ring of per-tick frames with chained `BLAKE3`
/// chunk digests.
#[derive(Debug, Clone)]
pub struct ColumnarRingBatch {
    capacity: usize,
    chunk_len: usize,
    chunk_count: usize,
    fuel: Vec<u64>,
    pages: Vec<u64>,
    signals: Vec<f64>,
    verdicts: Vec<u64>,
    ticks: Vec<u64>,
    write_index: usize,
    total_pushed: u64,
    evicted_total: u64,
    chunk_digests: Vec<Option<[u8; CHUNK_DIGEST_LEN]>>,
}

impl ColumnarRingBatch {
    /// Construct a fixed-capacity ring holding `capacity` frames in chunks
    /// of `chunk_len` rows.
    ///
    /// All five column buffers are allocated once, here; no later frame
    /// ever grows the consumer's memory.
    ///
    /// # Errors
    /// Returns [`RigError::InvalidBudget`] when `capacity` is zero or
    /// exceeds [`MAX_RING_CAPACITY`], when `chunk_len` is zero, or when
    /// `capacity` is not an exact multiple of `chunk_len`.
    pub fn new(capacity: usize, chunk_len: usize) -> Result<Self, RigError> {
        if capacity == 0 {
            return Err(RigError::InvalidBudget {
                field: "historian_ring_capacity",
                detail: "capacity must be non-zero".to_owned(),
            });
        }
        if capacity > MAX_RING_CAPACITY {
            return Err(RigError::InvalidBudget {
                field: "historian_ring_capacity",
                detail: format!("capacity {capacity} exceeds bound {MAX_RING_CAPACITY}"),
            });
        }
        if chunk_len == 0 {
            return Err(RigError::InvalidBudget {
                field: "historian_ring_chunk_len",
                detail: "chunk_len must be non-zero".to_owned(),
            });
        }
        if !capacity.is_multiple_of(chunk_len) {
            return Err(RigError::InvalidBudget {
                field: "historian_ring_chunk_len",
                detail: format!("capacity {capacity} is not a multiple of chunk_len {chunk_len}"),
            });
        }
        let chunk_count = capacity / chunk_len;
        Ok(Self {
            capacity,
            chunk_len,
            chunk_count,
            fuel: vec![0; capacity],
            pages: vec![0; capacity],
            signals: vec![0.0; capacity],
            verdicts: vec![0; capacity],
            ticks: vec![0; capacity],
            write_index: 0,
            total_pushed: 0,
            evicted_total: 0,
            chunk_digests: vec![None; chunk_count],
        })
    }

    /// Admit `frame` into the ring.
    ///
    /// Admission is fail-closed: a frame carrying a non-finite signal value
    /// is refused with a typed error and leaves the ring untouched. When
    /// the ring is full the oldest frame is evicted and the eviction is
    /// counted as explicit backpressure on [`Self::evicted_total`].
    ///
    /// # Errors
    /// Returns [`RigError::VerificationFailed`] when
    /// `frame.signal_value` is `NaN` or infinite.
    pub fn push(&mut self, frame: TickFrame) -> Result<u64, RigError> {
        if !frame.is_finite() {
            return Err(RigError::VerificationFailed(format!(
                "historian refused non-finite signal at tick {}",
                frame.tick
            )));
        }
        if self.total_pushed >= u64::try_from(self.capacity).unwrap_or(u64::MAX) {
            self.evicted_total = self.evicted_total.saturating_add(1);
        }
        let slot = self.write_index;
        self.fuel[slot] = frame.fuel_used;
        self.pages[slot] = frame.rss_pages;
        self.signals[slot] = frame.signal_value;
        self.verdicts[slot] = frame.verdict_word;
        self.ticks[slot] = frame.tick;
        self.total_pushed = self.total_pushed.saturating_add(1);
        self.write_index = (slot + 1) % self.capacity;

        if self.write_index.is_multiple_of(self.chunk_len) {
            let completed =
                (self.write_index + self.capacity - 1) / self.chunk_len % self.chunk_count;
            let digest = self.chunk_digest(completed);
            self.chunk_digests[completed] = Some(digest);
        }
        Ok(self.total_pushed)
    }

    /// Total number of frames admitted (including evicted ones).
    #[must_use]
    pub const fn total_pushed(&self) -> u64 {
        self.total_pushed
    }

    /// Total number of oldest frames evicted once the ring filled.
    #[must_use]
    pub const fn evicted_total(&self) -> u64 {
        self.evicted_total
    }

    /// Fixed row capacity chosen at construction.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    /// Rows currently retained: `min(total_pushed, capacity)`.
    #[must_use]
    pub fn retained(&self) -> u64 {
        let capacity = u64::try_from(self.capacity).unwrap_or(u64::MAX);
        self.total_pushed.min(capacity)
    }

    /// Tick index of the newest retained frame, if any.
    #[must_use]
    pub fn latest_tick(&self) -> Option<u64> {
        if self.total_pushed == 0 {
            None
        } else {
            let newest = (self.write_index + self.capacity - 1) % self.capacity;
            Some(self.ticks[newest])
        }
    }

    /// Tick index of the oldest retained frame, if any.
    #[must_use]
    pub fn oldest_tick(&self) -> Option<u64> {
        if self.total_pushed == 0 {
            None
        } else {
            Some(self.ticks[self.write_index])
        }
    }

    /// Read-only view of the physical `fuel` column.
    #[must_use]
    pub fn fuel_column(&self) -> &[u64] {
        &self.fuel
    }

    /// Read-only view of the physical resident-pages column.
    #[must_use]
    pub fn pages_column(&self) -> &[u64] {
        &self.pages
    }

    /// Read-only view of the physical signal-value column.
    #[must_use]
    pub fn signal_column(&self) -> &[f64] {
        &self.signals
    }

    /// Read-only view of the physical verdict-codeword column.
    #[must_use]
    pub fn verdict_column(&self) -> &[u64] {
        &self.verdicts
    }

    /// Read-only view of the physical tick column.
    #[must_use]
    pub fn tick_column(&self) -> &[u64] {
        &self.ticks
    }

    /// Hex-encoded `BLAKE3` digest of completed chunk `chunk_index`.
    ///
    /// Chunks are sealed when fully written; a chunk still collecting rows
    /// returns `None`.
    #[must_use]
    pub fn chunk_digest_hex(&self, chunk_index: usize) -> Option<String> {
        self.chunk_digests.get(chunk_index).copied().flatten().map(hex_encode)
    }

    /// Hex-encoded chained summary digest over every sealed chunk digest.
    ///
    /// Unsealed chunks contribute a zero digest so the chain is
    /// deterministic at every fill level, and recomputation after an
    /// overwrite keeps the chain bound to the exact retained bytes.
    #[must_use]
    pub fn summary_digest_hex(&self) -> String {
        let mut hasher = blake3::Hasher::new();
        hasher.update(SUMMARY_DIGEST_DOMAIN);
        for chunk_digest in &self.chunk_digests {
            hasher.update(&chunk_digest.unwrap_or([0; CHUNK_DIGEST_LEN]));
        }
        hex_encode(*hasher.finalize().as_bytes())
    }

    fn chunk_digest(&self, chunk_index: usize) -> [u8; CHUNK_DIGEST_LEN] {
        let start = chunk_index * self.chunk_len;
        let end = start + self.chunk_len;
        let mut hasher = blake3::Hasher::new();
        hasher.update(CHUNK_DIGEST_DOMAIN);
        hasher.update(&u64::try_from(chunk_index).unwrap_or(u64::MAX).to_le_bytes());
        hasher.update(&u64::try_from(self.chunk_len).unwrap_or(u64::MAX).to_le_bytes());
        for cell in &self.fuel[start..end] {
            hasher.update(&cell.to_le_bytes());
        }
        for cell in &self.pages[start..end] {
            hasher.update(&cell.to_le_bytes());
        }
        for cell in &self.signals[start..end] {
            hasher.update(&canonical_f64_bits(*cell).to_le_bytes());
        }
        for cell in &self.verdicts[start..end] {
            hasher.update(&cell.to_le_bytes());
        }
        for cell in &self.ticks[start..end] {
            hasher.update(&cell.to_le_bytes());
        }
        *hasher.finalize().as_bytes()
    }
}

#[must_use]
fn hex_encode(digest: [u8; CHUNK_DIGEST_LEN]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(CHUNK_DIGEST_LEN * 2);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[must_use]
const fn canonical_f64_bits(value: f64) -> u64 {
    if value.to_bits() == (-0.0_f64).to_bits() {
        0.0_f64.to_bits()
    } else {
        value.to_bits()
    }
}
