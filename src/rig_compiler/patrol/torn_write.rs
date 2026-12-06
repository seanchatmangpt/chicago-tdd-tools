//! Torn-write persistence model for virtual `NVMe` `io_uring` blocks (Power Bird).
//!
//! A persistence block interrupted mid-write must expose *either* the old
//! committed content *or* the new shadow content, never a byte-wise hybrid of
//! the two. The modeled commit protocol makes hybrids structurally
//! unrepresentable: the new content is staged in a shadow page and becomes
//! observable only through a single atomic commit step. An interruption before
//! the commit point discards the shadow and leaves the old block intact; only
//! a fully completed write commits.
//!
//! [`NaiveInPlaceBlock`] is the negative control: it writes in place at word
//! granularity and therefore *can* tear into a hybrid, demonstrating that the
//! [`NvmeTornWriteBlock`] guarantee is a property of the commit protocol, not
//! of storage in general.

use crate::rig_compiler::patrol::EnduranceError;

/// Fixed virtual `NVMe` block size in bytes (a real 512-byte sector).
pub const BLOCK_BYTES: usize = 512;

/// Fixed word size used for interruption granularity (32 bytes per word).
const WORD_BYTES: usize = 32;

/// Fixed block capacity in words.
pub const BLOCK_WORDS: usize = BLOCK_BYTES / WORD_BYTES;

/// Outcome of an interrupted block write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TornWriteOutcome {
    /// The write reached the atomic commit point; the new content is visible.
    Committed,
    /// The write was interrupted before commit; the old content is retained.
    RolledBack,
}

/// Virtual `NVMe` block with a shadow-page atomic commit protocol.
///
/// Fixed-capacity by construction: two 512-byte pages plus counters, no heap
/// allocation.
#[derive(Debug, Clone)]
pub struct NvmeTornWriteBlock {
    committed: [u8; BLOCK_BYTES],
    shadow: [u8; BLOCK_BYTES],
    torn_writes: u32,
    committed_writes: u32,
}

impl NvmeTornWriteBlock {
    /// Construct a block whose committed content is `initial`.
    #[must_use]
    pub const fn with_block(initial: &[u8; BLOCK_BYTES]) -> Self {
        Self { committed: *initial, shadow: [0; BLOCK_BYTES], torn_writes: 0, committed_writes: 0 }
    }

    /// Model a write of `new_block` interrupted after `words_completed` words.
    ///
    /// Before the commit point the shadow is discarded and the old committed
    /// content is retained ([`TornWriteOutcome::RolledBack`]); at the full
    /// word count the shadow commits atomically
    /// ([`TornWriteOutcome::Committed`]). In both outcomes [`Self::read`]
    /// observes exactly the old or exactly the new block, never a hybrid.
    ///
    /// # Errors
    ///
    /// Returns [`EnduranceError::TornWriteProgressInvalid`] when
    /// `words_completed` exceeds the fixed [`BLOCK_WORDS`] capacity.
    pub const fn write_interrupted(
        &mut self,
        new_block: &[u8; BLOCK_BYTES],
        words_completed: usize,
    ) -> Result<TornWriteOutcome, EnduranceError> {
        if words_completed > BLOCK_WORDS {
            return Err(EnduranceError::TornWriteProgressInvalid {
                progress: words_completed,
                words: BLOCK_WORDS,
            });
        }
        self.shadow = *new_block;
        if words_completed == BLOCK_WORDS {
            self.committed = self.shadow;
            self.committed_writes = self.committed_writes.saturating_add(1);
            Ok(TornWriteOutcome::Committed)
        } else {
            self.shadow = [0; BLOCK_BYTES];
            self.torn_writes = self.torn_writes.saturating_add(1);
            Ok(TornWriteOutcome::RolledBack)
        }
    }

    /// Returns the currently observable committed block content.
    #[must_use]
    pub const fn read(&self) -> &[u8; BLOCK_BYTES] {
        &self.committed
    }

    /// Returns the number of writes interrupted before the commit point.
    #[must_use]
    pub const fn torn_write_count(&self) -> u32 {
        self.torn_writes
    }

    /// Returns the number of atomically committed writes.
    #[must_use]
    pub const fn committed_write_count(&self) -> u32 {
        self.committed_writes
    }
}

/// Negative control: a naive writer that copies in place at word granularity
/// and therefore tears into hybrids when interrupted mid-write.
#[derive(Debug, Clone)]
pub struct NaiveInPlaceBlock {
    data: [u8; BLOCK_BYTES],
}

impl NaiveInPlaceBlock {
    /// Construct a block whose content is `initial`.
    #[must_use]
    pub const fn with_block(initial: &[u8; BLOCK_BYTES]) -> Self {
        Self { data: *initial }
    }

    /// Copy `new_block` in place, stopping after `words_completed` words; the
    /// partial copy is immediately observable as a hybrid.
    ///
    /// # Errors
    ///
    /// Returns [`EnduranceError::TornWriteProgressInvalid`] when
    /// `words_completed` exceeds the fixed [`BLOCK_WORDS`] capacity.
    pub fn write_interrupted_in_place(
        &mut self,
        new_block: &[u8; BLOCK_BYTES],
        words_completed: usize,
    ) -> Result<(), EnduranceError> {
        if words_completed > BLOCK_WORDS {
            return Err(EnduranceError::TornWriteProgressInvalid {
                progress: words_completed,
                words: BLOCK_WORDS,
            });
        }
        let byte_end = words_completed * WORD_BYTES;
        self.data[..byte_end].copy_from_slice(&new_block[..byte_end]);
        Ok(())
    }

    /// Returns the current (possibly torn) block content.
    #[must_use]
    pub const fn read(&self) -> &[u8; BLOCK_BYTES] {
        &self.data
    }
}

/// Fail-closed hybrid detector: refuses unless `observed` equals exactly the
/// old or exactly the new block content.
///
/// # Errors
///
/// Returns [`EnduranceError::TornWriteHybrid`] when `observed` differs from
/// both `old` and `new`.
pub fn verify_discrete_outcome(
    old: &[u8; BLOCK_BYTES],
    new: &[u8; BLOCK_BYTES],
    observed: &[u8; BLOCK_BYTES],
) -> Result<(), EnduranceError> {
    if observed == old || observed == new {
        Ok(())
    } else {
        Err(EnduranceError::TornWriteHybrid)
    }
}
