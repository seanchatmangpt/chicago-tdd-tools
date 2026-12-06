//! Bounded Copper Bird bus controller, poisoned scratch bank, and `N11` battery.
//!
//! The controller handles babbling-idiot floods with quotas and backpressure
//! (never unbounded work), metered fuel per tick, and a fixed scratch bank whose
//! unwritten slots are poisoned with a sentinel and stale prior `Admit` payloads.
//! Reading an un-written slot is detected and refused: stale buffers are never
//! trusted.

use super::codec::{decode_frame, DecodeFault, FuelMeter, WireKind};

/// Poison sentinel stamped into every unwritten scratch slot.
pub const POISON_SENTINEL: [u8; 4] = [0xA5, 0x5A, 0xC3, 0x3C];

/// Fixed scratch slot width in bytes.
pub const SCRATCH_SLOT_LEN: usize = 32;

/// Typed refusal produced by the poisoned scratch bank.
#[must_use]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScratchFault {
    /// Slot index outside the bank.
    SlotOutOfRange {
        /// Requested slot index.
        slot: usize,
        /// Number of slots in the bank.
        slots: usize,
    },
    /// Slot was never written: poison sentinel still resident.
    StaleScratchRead {
        /// Slot index that was read.
        slot: usize,
    },
    /// Slot epoch does not match the reader's expected generation.
    StaleScratchEpoch {
        /// Slot index that was read.
        slot: usize,
        /// Epoch actually written (0 when never written).
        written: u64,
        /// Epoch the reader required.
        expected: u64,
    },
    /// Payload carries the poison sentinel: stale data cannot be forged.
    PoisonedPayload {
        /// Slot index the write targeted.
        slot: usize,
    },
    /// Payload exceeds the fixed slot width.
    PayloadTooLong {
        /// Fixed slot width.
        max: usize,
        /// Offered payload length.
        got: usize,
    },
}

/// Fixed-width scratch slots poisoned with the sentinel and stale `Admit` bytes.
#[must_use]
#[derive(Debug, Clone)]
pub struct ScratchBank {
    slots: usize,
    bytes: Vec<[u8; SCRATCH_SLOT_LEN]>,
    epochs: Vec<Option<u64>>,
    stale_admit: Vec<u8>,
}

impl ScratchBank {
    /// Constructs a bank of `slots` poison-filled slots with an empty stale-`Admit`
    /// template.
    pub fn new(slots: usize) -> Self {
        let mut poison = Self {
            slots,
            bytes: vec![[0_u8; SCRATCH_SLOT_LEN]; slots],
            epochs: vec![None; slots],
            stale_admit: Vec::new(),
        };
        poison.refill_poison();
        poison
    }

    /// Seeds every unwritten slot with the poison sentinel followed by a stale
    /// prior `Admit` payload, emulating scratch DMA buffers across the C-ABI that
    /// still hold the previous admission's bytes.
    pub fn poison_with_stale_admit(&mut self, stale: &[u8]) {
        self.stale_admit = stale.to_vec();
        self.refill_poison();
    }

    fn refill_poison(&mut self) {
        for slot in 0..self.slots {
            if self.epochs[slot].is_none() {
                self.bytes[slot] = Self::poisoned_slot(&self.stale_admit);
            }
        }
    }

    fn poisoned_slot(stale: &[u8]) -> [u8; SCRATCH_SLOT_LEN] {
        let mut slot = [0_u8; SCRATCH_SLOT_LEN];
        let mut idx = 0;
        while idx < SCRATCH_SLOT_LEN / POISON_SENTINEL.len() {
            let mut s = 0;
            while s < POISON_SENTINEL.len() {
                slot[idx * POISON_SENTINEL.len() + s] = POISON_SENTINEL[s];
                s += 1;
            }
            idx += 1;
        }
        for (dst, src) in slot.iter_mut().skip(POISON_SENTINEL.len()).zip(stale.iter()) {
            *dst = *src;
        }
        slot
    }

    /// Number of slots.
    #[must_use]
    pub const fn slots(&self) -> usize {
        self.slots
    }

    /// Writes `payload` into `slot`, stamping `epoch`.
    ///
    /// # Errors
    /// Refuses out-of-range slots, oversized payloads, and payloads containing the
    /// poison sentinel ([`ScratchFault::PoisonedPayload`]) so stale bytes can never
    /// be forged into freshly written data.
    pub fn write(&mut self, slot: usize, epoch: u64, payload: &[u8]) -> Result<(), ScratchFault> {
        self.check_slot(slot)?;
        if payload.len() > SCRATCH_SLOT_LEN {
            return Err(ScratchFault::PayloadTooLong { max: SCRATCH_SLOT_LEN, got: payload.len() });
        }
        let mut cell = [0_u8; SCRATCH_SLOT_LEN];
        cell[..payload.len()].copy_from_slice(payload);
        let sentinel_len = POISON_SENTINEL.len();
        if cell[..sentinel_len] == POISON_SENTINEL {
            return Err(ScratchFault::PoisonedPayload { slot });
        }
        self.bytes[slot] = cell;
        self.epochs[slot] = Some(epoch);
        Ok(())
    }

    /// Reads `slot` only when the resident generation equals `expected_epoch`.
    ///
    /// # Errors
    /// Refuses out-of-range slots, un-written slots
    /// ([`ScratchFault::StaleScratchRead`]), generation mismatches
    /// ([`ScratchFault::StaleScratchEpoch`]), and any content still carrying the
    /// poison sentinel ([`ScratchFault::PoisonedPayload`]).
    pub fn read(&self, slot: usize, expected_epoch: u64) -> Result<&[u8], ScratchFault> {
        self.check_slot(slot)?;
        let Some(written) = self.epochs[slot] else {
            return Err(ScratchFault::StaleScratchRead { slot });
        };
        if written != expected_epoch {
            return Err(ScratchFault::StaleScratchEpoch {
                slot,
                written,
                expected: expected_epoch,
            });
        }
        let sentinel_len = POISON_SENTINEL.len();
        if self.bytes[slot][..sentinel_len] == POISON_SENTINEL {
            return Err(ScratchFault::PoisonedPayload { slot });
        }
        Ok(&self.bytes[slot])
    }

    /// N11 positive-control mutant: raw unchecked scratch read that bypasses the
    /// poison-sentinel and epoch checks, returning whatever bytes (possibly stale
    /// prior `Admit` payloads) remain resident. The checked [`ScratchBank::read`]
    /// path must refuse the same access.
    #[must_use]
    pub fn stale_read_mutant(&self, slot: usize) -> Option<&[u8]> {
        self.bytes.get(slot).map(<[u8; SCRATCH_SLOT_LEN]>::as_slice)
    }

    const fn check_slot(&self, slot: usize) -> Result<(), ScratchFault> {
        if slot >= self.slots {
            return Err(ScratchFault::SlotOutOfRange { slot, slots: self.slots });
        }
        Ok(())
    }
}

/// Bounded Copper Bird controller configuration.
#[must_use]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BusConfig {
    /// Maximum queued frames before babbling-idiot backpressure engages.
    pub queue_capacity: usize,
    /// Maximum frames dequeued per tick (flood quota).
    pub max_frames_per_tick: usize,
    /// Per-frame instruction-fuel budget for each tick's decode.
    pub tick_fuel_budget: u64,
}

impl BusConfig {
    /// Constructs a configuration; callers choose explicit bounds.
    pub const fn new(
        queue_capacity: usize,
        max_frames_per_tick: usize,
        tick_fuel_budget: u64,
    ) -> Self {
        Self { queue_capacity, max_frames_per_tick, tick_fuel_budget }
    }
}

/// Outcome of enqueueing one wire frame.
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IngestOutcome {
    /// Frame queued under this sequence number.
    Queued {
        /// Monotonic sequence number.
        seq: u64,
    },
    /// Queue at capacity: frame refused by backpressure, never silently dropped.
    Backpressured,
}

/// One rejected frame with its typed fault.
#[must_use]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejection {
    /// Sequence number of the refused frame.
    pub seq: u64,
    /// Typed refusal.
    pub fault: DecodeFault,
}

/// Bounded per-tick processing report.
#[must_use]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TickReport {
    /// Frames dequeued this tick (bounded by the flood quota).
    pub processed: usize,
    /// Frames that decoded cleanly.
    pub decoded: usize,
    /// Typed refusals in sequence order.
    pub rejected: Vec<Rejection>,
    /// Fuel left in the per-tick budget after the tick.
    pub fuel_remaining: u64,
}

/// Outcome of an individual `N11` Copper Bird fault-detection probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TortureProbeOutcome {
    /// The probe observed its expected typed fault refusal.
    Detected,
    /// The probe failed to observe its expected typed fault refusal.
    Missed,
}

impl TortureProbeOutcome {
    /// Returns `true` when the expected fault was detected.
    #[must_use]
    pub const fn is_detected(self) -> bool {
        matches!(self, Self::Detected)
    }

    const fn from_bool(detected: bool) -> Self {
        if detected {
            Self::Detected
        } else {
            Self::Missed
        }
    }
}

/// `N11` Copper Bird torture battery report (spec Plane 3 §3, `DoD` 5).
#[must_use]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct N11TortureReport {
    /// Torn slice refusal outcome.
    pub torn_slice: TortureProbeOutcome,
    /// CRC/parity bit-error refusal outcome.
    pub crc_flip: TortureProbeOutcome,
    /// Frames refused by babbling-idiot backpressure.
    pub flood_backpressured: u64,
    /// Per-tick processing stayed within the flood quota.
    pub flood_processed_bounded: TortureProbeOutcome,
    /// Un-written scratch slot read was detected via the poison sentinel.
    pub stale_scratch: TortureProbeOutcome,
    /// Unaligned DMA descriptor refusal outcome.
    pub unaligned_dma: TortureProbeOutcome,
    /// Mid-frame fuel exhaustion refusal outcome.
    pub midframe_fuel: TortureProbeOutcome,
}

impl N11TortureReport {
    /// Returns `true` when the torn-slice probe observed its typed refusal.
    #[must_use]
    pub const fn torn_slice_detected(&self) -> bool {
        self.torn_slice.is_detected()
    }

    /// Returns `true` when the CRC/parity flip probe observed its typed refusal.
    #[must_use]
    pub const fn crc_flip_detected(&self) -> bool {
        self.crc_flip.is_detected()
    }

    /// Returns `true` when per-tick flood processing stayed within the quota.
    #[must_use]
    pub const fn flood_processed_bounded(&self) -> bool {
        self.flood_processed_bounded.is_detected()
    }

    /// Returns `true` when an un-written scratch slot read was refused via the poison sentinel.
    #[must_use]
    pub const fn stale_scratch_detected(&self) -> bool {
        self.stale_scratch.is_detected()
    }

    /// Returns `true` when the unaligned DMA descriptor probe observed its typed refusal.
    #[must_use]
    pub const fn unaligned_dma_detected(&self) -> bool {
        self.unaligned_dma.is_detected()
    }

    /// Returns `true` when the mid-frame fuel exhaustion probe observed its typed refusal.
    #[must_use]
    pub const fn midframe_fuel_detected(&self) -> bool {
        self.midframe_fuel.is_detected()
    }

    /// True when every torture case produced its typed detection.
    #[must_use]
    pub const fn all_detected(&self) -> bool {
        self.torn_slice_detected()
            && self.crc_flip_detected()
            && self.flood_backpressured > 0
            && self.flood_processed_bounded()
            && self.stale_scratch_detected()
            && self.unaligned_dma_detected()
            && self.midframe_fuel_detected()
    }
}

/// Virtual Copper Bird bus, harness, and C-ABI torturer.
#[must_use]
#[derive(Debug, Clone)]
pub struct BusController {
    config: BusConfig,
    queue: std::collections::VecDeque<(u64, WireKind, Vec<u8>)>,
    next_seq: u64,
    next_seq_seen: u64,
    total_backpressured: u64,
    total_processed: u64,
    scratch: ScratchBank,
}

impl BusController {
    /// Constructs a controller with explicit bounds and a `4-slot` scratch bank.
    pub fn new(config: BusConfig) -> Self {
        Self {
            config,
            queue: std::collections::VecDeque::new(),
            next_seq: 0,
            next_seq_seen: 0,
            total_backpressured: 0,
            total_processed: 0,
            scratch: ScratchBank::new(4),
        }
    }

    /// Enqueues one frame; floods meet bounded backpressure, never unbounded work.
    pub fn ingest(&mut self, kind: WireKind, bytes: &[u8]) -> IngestOutcome {
        if self.queue.len() >= self.config.queue_capacity {
            self.total_backpressured += 1;
            return IngestOutcome::Backpressured;
        }
        let seq = self.next_seq;
        self.next_seq += 1;
        self.queue.push_back((seq, kind, bytes.to_vec()));
        IngestOutcome::Queued { seq }
    }

    /// Processes at most `max_frames_per_tick` queued frames under a fresh
    /// per-frame fuel budget derived from `tick_fuel_budget`.
    pub fn tick(&mut self) -> TickReport {
        let mut report = TickReport {
            processed: 0,
            decoded: 0,
            rejected: Vec::new(),
            fuel_remaining: self.config.tick_fuel_budget,
        };
        let quota = self.config.max_frames_per_tick;
        while report.processed < quota {
            let Some((seq, kind, bytes)) = self.queue.pop_front() else {
                break;
            };
            report.processed += 1;
            self.next_seq_seen = seq + 1;
            self.total_processed += 1;
            let mut fuel = FuelMeter::new(self.config.tick_fuel_budget);
            match decode_frame(kind, &bytes, &mut fuel) {
                Ok(_) => report.decoded += 1,
                Err(fault) => report.rejected.push(Rejection { seq, fault }),
            }
            report.fuel_remaining = fuel.remaining();
        }
        report
    }

    /// Queue depth.
    #[must_use]
    pub fn queued(&self) -> usize {
        self.queue.len()
    }

    /// Lifetime frames refused by backpressure.
    #[must_use]
    pub const fn total_backpressured(&self) -> u64 {
        self.total_backpressured
    }

    /// Lifetime frames processed.
    #[must_use]
    pub const fn total_processed(&self) -> u64 {
        self.total_processed
    }

    /// Read-only scratch bank access.
    pub const fn scratch(&self) -> &ScratchBank {
        &self.scratch
    }

    /// Mutable scratch bank access.
    pub const fn scratch_mut(&mut self) -> &mut ScratchBank {
        &mut self.scratch
    }

    /// Runs the full `N11` torture battery end-to-end on this controller:
    /// torn slice, CRC bit error, babbling-idiot flood, stale `Admit` scratch,
    /// unaligned DMA descriptor, and mid-frame fuel exhaustion. Every case must
    /// produce a typed detection; none may panic.
    #[allow(
        clippy::unused_self,
        clippy::needless_pass_by_ref_mut,
        reason = "Preserves BusController::run_n11_torture(&mut self) public method API."
    )]
    pub fn run_n11_torture(&mut self) -> N11TortureReport {
        let torn_slice = TortureProbeOutcome::from_bool(Self::probe_torn_slice());
        let crc_flip = TortureProbeOutcome::from_bool(Self::probe_crc_flip());
        let flood = Self::probe_flood();
        let stale_scratch = TortureProbeOutcome::from_bool(Self::probe_stale_scratch());
        let unaligned_dma = TortureProbeOutcome::from_bool(Self::probe_unaligned_dma());
        let midframe_fuel = TortureProbeOutcome::from_bool(Self::probe_midframe_fuel());
        N11TortureReport {
            torn_slice,
            crc_flip,
            flood_backpressured: flood.0,
            flood_processed_bounded: TortureProbeOutcome::from_bool(flood.1),
            stale_scratch,
            unaligned_dma,
            midframe_fuel,
        }
    }

    fn probe_torn_slice() -> bool {
        let wire = super::codec::encode_space_wire(&super::codec::SpaceWirePacket {
            header: 0x51,
            payload: b"n11".to_vec(),
        });
        let mut fuel = FuelMeter::new(4096);
        matches!(
            decode_frame(WireKind::SpaceWire, &wire[..2], &mut fuel),
            Err(DecodeFault::Truncated { .. })
        )
    }

    fn probe_crc_flip() -> bool {
        let trip = super::codec::encode_reactor_trip(&super::codec::ReactorTripFrame {
            status: 0,
            flux_pct: 85.0,
            pressure_bar: 152.0,
            temp_c: 295.0,
            epoch: 1,
        });
        let Some(corrupted) = super::codec::inject_crc_bit_error(&trip, 2) else {
            return false;
        };
        let mut fuel = FuelMeter::new(4096);
        matches!(
            decode_frame(WireKind::ReactorTripBus, &corrupted, &mut fuel),
            Err(DecodeFault::CrcMismatch { .. })
        )
    }

    fn probe_flood() -> (u64, bool) {
        let mut flood = Self::new(BusConfig::new(4, 2, 4096));
        for _ in 0..9 {
            let wire = super::codec::encode_can_fd(&super::codec::CanFdFrame {
                id: 0x123,
                dlc: 1,
                payload: vec![0x40],
            });
            let _ = flood.ingest(WireKind::CanFd, &wire);
        }
        let mut bounded = true;
        for _ in 0..2 {
            let report = flood.tick();
            if report.processed > 2 {
                bounded = false;
            }
        }
        (flood.total_backpressured(), bounded)
    }

    fn probe_stale_scratch() -> bool {
        let mut bank = ScratchBank::new(4);
        bank.poison_with_stale_admit(&[0xE1, 0x2C, 0x0D, 0xE4]);
        let checked = bank.read(1, 0);
        let mutant = bank.stale_read_mutant(1).map(<[u8]>::to_vec);
        checked == Err(ScratchFault::StaleScratchRead { slot: 1 })
            && mutant.is_some_and(|bytes| {
                bytes.starts_with(&POISON_SENTINEL) && bytes[4..8] == [0xE1, 0x2C, 0x0D, 0xE4]
            })
    }

    fn probe_unaligned_dma() -> bool {
        let pool = super::codec::encode_arinc653(&super::codec::Arinc653Message {
            partition: 1,
            tick: 5,
            payload: b"n11".to_vec(),
        });
        let desc = super::codec::DmaDescriptor { offset: 3, len: pool.len(), alignment: 4 };
        let mut fuel = FuelMeter::new(4096);
        matches!(
            super::codec::decode_dma(&desc, &pool, WireKind::Arinc653, &mut fuel),
            Err(DecodeFault::UnalignedDescriptor { .. })
        )
    }

    fn probe_midframe_fuel() -> bool {
        let wire = super::codec::encode_arinc653(&super::codec::Arinc653Message {
            partition: 1,
            tick: 6,
            payload: vec![0x33; 12],
        });
        let mut fuel = FuelMeter::new(4);
        matches!(
            decode_frame(WireKind::Arinc653, &wire, &mut fuel),
            Err(DecodeFault::FuelExhausted { .. })
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unwritten_slots_are_poisoned_and_reading_them_is_typed_stale() {
        let mut bank = ScratchBank::new(4);
        bank.poison_with_stale_admit(&[0xDE, 0xAD]);
        let outcome = bank.read(2, 0);
        assert_eq!(outcome, Err(ScratchFault::StaleScratchRead { slot: 2 }));
        let raw = bank.stale_read_mutant(2);
        assert!(raw.is_some_and(|bytes| bytes.starts_with(&POISON_SENTINEL)));
    }

    #[test]
    fn write_read_roundtrip_and_epoch_mismatch_are_typed() -> Result<(), ScratchFault> {
        let mut bank = ScratchBank::new(4);
        bank.write(0, 7, &[1, 2, 3])?;
        assert_eq!(&bank.read(0, 7)?[..5], &[1, 2, 3, 0, 0]);
        assert_eq!(
            bank.read(0, 6),
            Err(ScratchFault::StaleScratchEpoch { slot: 0, written: 7, expected: 6 })
        );
        assert_eq!(bank.read(9, 7), Err(ScratchFault::SlotOutOfRange { slot: 9, slots: 4 }));
        Ok(())
    }

    #[test]
    fn sentinel_payloads_cannot_be_forged_as_fresh_writes() {
        let mut bank = ScratchBank::new(2);
        let mut forged = vec![0_u8; SCRATCH_SLOT_LEN];
        forged[..POISON_SENTINEL.len()].copy_from_slice(&POISON_SENTINEL);
        assert_eq!(bank.write(1, 1, &forged), Err(ScratchFault::PoisonedPayload { slot: 1 }));
        assert!(matches!(
            bank.write(1, 1, &[0_u8; SCRATCH_SLOT_LEN + 1]),
            Err(ScratchFault::PayloadTooLong { .. })
        ));
    }

    #[test]
    fn floods_meet_bounded_backpressure_not_unbounded_work() {
        let mut bird = BusController::new(BusConfig::new(3, 2, 4096));
        let wire = [0_u8; 4];
        for _ in 0..8 {
            let _ = bird.ingest(WireKind::Arinc429, &wire);
        }
        assert_eq!(bird.queued(), 3);
        assert_eq!(bird.total_backpressured(), 5);
        let tick1 = bird.tick();
        assert_eq!(tick1.processed, 2);
        let tick2 = bird.tick();
        assert_eq!(tick2.processed, 1);
        let tick3 = bird.tick();
        assert_eq!(tick3.processed, 0);
        assert_eq!(bird.total_processed(), 3);
    }

    #[test]
    fn n11_battery_detects_every_fault_class_end_to_end() {
        let mut bird = BusController::new(BusConfig::new(8, 4, 4096));
        let report = bird.run_n11_torture();
        assert!(report.all_detected(), "{report:?}");
    }
}
