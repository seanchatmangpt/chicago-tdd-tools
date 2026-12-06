#![cfg(feature = "rig-compiler")]
//! Bounded-memory streaming telemetry and tamper-evident `OCEL 2.0` auditability.
//!
//! Computes online Welford statistics and ingests [`TelemetryFrame`](crate::rig_compiler::graphlaw::TelemetryFrame) samples in `O(1)` memory
//! without unbounded trace growth:
//! - Online mean and sample variance of frame execution latency via Welford's
//!   numerically stable recurrence.
//! - Initial, peak, final, and signed-delta resident set size (`RSS`) tracking.
//! - Bounded `OCEL 2.0` event retention (`max_events`) prioritizing initial
//!   context, law/envelope violations, and the trailing ring window.
//! - Deterministic `blake3` digest sealing over all summary metrics and
//!   retained `OCEL 2.0` events via [`TelemetryHistorian::verify_summary_digest`](crate::rig_compiler::telemetry::TelemetryHistorian::verify_summary_digest).
//! - `OCEL64` wire packing ([`Ocel64Word`], [`Ocel64Packer`]): activity
//!   identifier in bits `[7:0]`, strictly sequential tick byte in bits `[15:8]`,
//!   with a typed refusal of any non-sequential tick.
//! - `PIRANHA` `EWMA`/`CUSUM` drift sentinels with a deterministic,
//!   fail-closed trip via [`TelemetryHistorian::drift_tripped`].

use std::collections::{BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};
use wasm4pm_compat::admission::Admit;
use wasm4pm_compat::evidence::Evidence;
use wasm4pm_compat::ocel::{
    EventObjectLink, LinkedOcel, OCELAttributeValue, OCELEvent, OCELEventAttribute, OCELObject,
    OCELRelationship, OCELType, OCELTypeAttribute, Object, OcelEvent as Wasm4pmOcelEvent, OcelLog,
    OCEL,
};
use wasm4pm_compat::state::Admitted;
use wasm4pm_compat::witness::Ocel20;

use crate::rig_compiler::error::RigError;
use crate::rig_compiler::graphlaw::TelemetryFrame;

const SUMMARY_DIGEST_DOMAIN: &[u8] = b"ctdd-telemetry-summary-v1";
const OUTCOME_OK: &str = "ok";
const OUTCOME_VIOLATION: &str = "violation";

/// An `OCEL 2.0` audit event emitted for a recorded rig telemetry frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OcelEvent {
    /// Deterministic event identifier within the telemetry session.
    pub id: String,
    /// Activity or verification stage name (for example `"iron_bird"`).
    pub activity: String,
    /// Bus or simulation tick index at observation time.
    pub tick: u64,
    /// Identifier of the admitted rig manifest under test.
    pub rig_id: String,
    /// Hex-encoded `blake3` Merkle root of the SUT census.
    pub sut_merkle_root_hex: String,
    /// Frame outcome classification (`"ok"` or `"violation"`).
    pub outcome: String,
}

/// Bounded streaming telemetry summary with Welford execution statistics,
/// `RSS` drift metrics, retained `OCEL 2.0` events, and a `blake3` digest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TelemetrySummary {
    /// Total number of telemetry frames processed during the run.
    pub total_frames: u64,
    /// Online Welford sample mean of frame execution time in microseconds.
    pub mean_execution_us: f64,
    /// Online Welford sample variance (`m2 / (n - 1)` when `n > 1`, else `0.0`).
    pub variance_execution_us: f64,
    /// `PIRANHA` Exponentially Weighted Moving Average (`alpha = 0.2`) of frame execution latency in microseconds.
    #[serde(default)]
    pub ewma_execution_us: f64,
    /// `PIRANHA` positive Cumulative Sum (`CUSUM`) latency drift sentinel in microseconds.
    #[serde(default)]
    pub cusum_execution_us: f64,
    /// Maximum observed frame execution time in microseconds.
    pub max_execution_us: u64,
    /// Resident set size in bytes on the first observed frame (`0` if empty).
    pub initial_rss_bytes: u64,
    /// Peak resident set size in bytes observed across all frames.
    pub max_rss_bytes: u64,
    /// Resident set size in bytes on the final observed frame (`0` if empty).
    pub final_rss_bytes: u64,
    /// Signed change in resident set size (`final_rss_bytes - initial_rss_bytes`).
    pub delta_rss_bytes: i64,
    /// Total number of frames recorded with `ok == false`.
    pub violation_count: u64,
    /// Whether the retained `OCEL 2.0` trace passed `wasm4pm_compat::ocel::LinkedOcel::admit`.
    #[serde(default)]
    pub ocel20_admitted: bool,
    /// Number of distinct `OCEL 2.0` objects registered in the admitted `OcelLog`.
    #[serde(default)]
    pub ocel20_object_count: usize,
    /// Number of `OCEL 2.0` event-to-object (`E2O`) links admitted in the `OcelLog`.
    #[serde(default)]
    pub ocel20_e2o_link_count: usize,
    /// Hex-encoded `blake3` digest covering all summary fields and events.
    pub summary_digest_hex: String,
    /// Hex-encoded chained per-chunk `blake3` digest attached by the bounded
    /// stream historian (`""` when no chained historian is present).
    #[serde(default)]
    pub summary_chain_digest_hex: String,
    /// Bounded `OCEL 2.0` audit events preserving head, violations, and tail.
    #[serde(default)]
    pub ocel_events: Vec<OcelEvent>,
}

/// Streaming telemetry historian computing online Welford statistics and
/// maintaining a strictly bounded `OCEL 2.0` audit trace.
#[derive(Debug, Clone)]
pub struct TelemetryHistorian {
    rig_id: String,
    sut_merkle_root_hex: String,
    max_events: usize,
    head_cap: usize,
    rest_cap: usize,
    max_violations: usize,
    total_frames: u64,
    mean_us: f64,
    m2_us: f64,
    ewma_us: f64,
    cusum_us: f64,
    max_execution_us: u64,
    initial_rss_bytes: Option<u64>,
    max_rss_bytes: u64,
    final_rss_bytes: u64,
    violation_count: u64,
    head_events: Vec<(u64, OcelEvent)>,
    violation_events: VecDeque<(u64, OcelEvent)>,
    tail_events: VecDeque<(u64, OcelEvent)>,
}

impl TelemetryHistorian {
    /// Construct a new [`TelemetryHistorian`] bound to `rig_id` and
    /// `sut_merkle_root_hex`, retaining at most `max_events` `OCEL 2.0` records.
    #[must_use]
    pub fn new(
        rig_id: impl Into<String>,
        sut_merkle_root_hex: impl Into<String>,
        max_events: usize,
    ) -> Self {
        let head_cap =
            if max_events >= 3 { (max_events / 4).max(1) } else { usize::from(max_events == 2) };
        let rest_cap = max_events.saturating_sub(head_cap);
        let tail_min = if rest_cap >= 2 { (rest_cap / 3).max(1) } else { 0 };
        let max_violations = rest_cap.saturating_sub(tail_min);

        Self {
            rig_id: rig_id.into(),
            sut_merkle_root_hex: sut_merkle_root_hex.into(),
            max_events,
            head_cap,
            rest_cap,
            max_violations,
            total_frames: 0,
            mean_us: 0.0,
            m2_us: 0.0,
            ewma_us: 0.0,
            cusum_us: 0.0,
            max_execution_us: 0,
            initial_rss_bytes: None,
            max_rss_bytes: 0,
            final_rss_bytes: 0,
            violation_count: 0,
            head_events: Vec::new(),
            violation_events: VecDeque::new(),
            tail_events: VecDeque::new(),
        }
    }

    /// Record a single [`TelemetryFrame`] for `stage`, updating Welford latency
    /// statistics, `RSS` bounds, violation counts, and the bounded `OCEL 2.0` trace.
    pub fn record_frame(&mut self, stage: &str, frame: &TelemetryFrame, ok: bool) {
        let seq = self.total_frames;
        self.total_frames = self.total_frames.saturating_add(1);

        let x = u64_to_f64(frame.execution_us);
        let n = u64_to_f64(self.total_frames);
        if self.total_frames == 1 {
            self.ewma_us = x;
        } else {
            let prev_ewma = self.ewma_us;
            self.cusum_us = (self.cusum_us + (x - prev_ewma)).max(0.0);
            self.ewma_us = 0.2_f64.mul_add(x, 0.8 * prev_ewma);
        }
        let delta = x - self.mean_us;
        self.mean_us += delta / n;
        let delta2 = x - self.mean_us;
        self.m2_us = delta.mul_add(delta2, self.m2_us);

        self.max_execution_us = self.max_execution_us.max(frame.execution_us);

        if self.initial_rss_bytes.is_none() {
            self.initial_rss_bytes = Some(frame.rss_bytes);
        }
        self.max_rss_bytes = self.max_rss_bytes.max(frame.rss_bytes);
        self.final_rss_bytes = frame.rss_bytes;

        if !ok {
            self.violation_count = self.violation_count.saturating_add(1);
        }

        if self.max_events == 0 {
            return;
        }

        let event = OcelEvent {
            id: format!("ocel-{seq:06}"),
            activity: stage.to_owned(),
            tick: frame.tick,
            rig_id: self.rig_id.clone(),
            sut_merkle_root_hex: self.sut_merkle_root_hex.clone(),
            outcome: if ok { OUTCOME_OK.to_owned() } else { OUTCOME_VIOLATION.to_owned() },
        };

        self.retain_event(seq, event, !ok);
    }

    /// Finalize the streaming session into a digest-sealed [`TelemetrySummary`].
    #[must_use]
    pub fn finish(&self) -> TelemetrySummary {
        let variance_execution_us = if self.total_frames > 1 {
            (self.m2_us / u64_to_f64(self.total_frames - 1)).max(0.0)
        } else {
            0.0
        };

        let initial_rss_bytes = self.initial_rss_bytes.unwrap_or(0);
        let delta_rss_bytes = signed_delta(initial_rss_bytes, self.final_rss_bytes);

        let mut rest: Vec<(u64, OcelEvent)> =
            Vec::with_capacity(self.violation_events.len() + self.tail_events.len());
        rest.extend(self.violation_events.iter().cloned());
        rest.extend(self.tail_events.iter().cloned());
        rest.sort_by_key(|(seq, _)| *seq);

        let mut ocel_events = Vec::with_capacity(self.head_events.len() + rest.len());
        ocel_events.extend(self.head_events.iter().map(|(_, ev)| ev.clone()));
        ocel_events.extend(rest.into_iter().map(|(_, ev)| ev));

        let (ocel20_admitted, ocel20_object_count, ocel20_e2o_link_count) =
            if ocel_events.is_empty() {
                (false, 0_usize, 0_usize)
            } else if let Ok(admitted_log) = admit_ocel_events(&ocel_events) {
                let inner = admitted_log.inner();
                (true, inner.objects().len(), inner.event_object_links().len())
            } else {
                (false, 0_usize, 0_usize)
            };

        let mut summary = TelemetrySummary {
            total_frames: self.total_frames,
            mean_execution_us: self.mean_us,
            variance_execution_us,
            ewma_execution_us: self.ewma_us,
            cusum_execution_us: self.cusum_us,
            max_execution_us: self.max_execution_us,
            initial_rss_bytes,
            max_rss_bytes: self.max_rss_bytes,
            final_rss_bytes: self.final_rss_bytes,
            delta_rss_bytes,
            violation_count: self.violation_count,
            ocel20_admitted,
            ocel20_object_count,
            ocel20_e2o_link_count,
            summary_digest_hex: String::new(),
            summary_chain_digest_hex: String::new(),
            ocel_events,
        };
        summary.summary_digest_hex = compute_summary_digest(&summary);
        summary
    }

    /// Admit an arbitrary raw [`OcelLog`] through `wasm4pm_compat::ocel::LinkedOcel::admit`.
    ///
    /// # Errors
    /// Returns [`RigError::VerificationFailed`] carrying the exact `OcelRefusal`
    /// variant (such as `DanglingEventObjectLink` or `EmptyEventObjectLinks`)
    /// if the log violates `OCEL 2.0` structural object-centricity laws.
    pub fn admit_raw_ocel_log(
        log: OcelLog,
    ) -> Result<Evidence<OcelLog, Admitted, Ocel20>, RigError> {
        LinkedOcel::admit(Evidence::raw(log))
            .map(wasm4pm_compat::admission::Admission::into_evidence)
            .map_err(|refusal| {
                RigError::VerificationFailed(format!(
                    "OCEL 2.0 admission refused: {}",
                    refusal.reason
                ))
            })
    }

    /// Recompute the `blake3` digest over all fields and `ocel_events` of
    /// `summary`, verifying both `summary_digest_hex` and `wasm4pm_compat`
    /// `OCEL 2.0` structural admission invariants.
    ///
    /// # Errors
    /// Returns [`RigError::VerificationFailed`] if the recomputed `blake3`
    /// digest differs from `summary.summary_digest_hex` or if `OCEL 2.0`
    /// admission counts disagree with `summary.ocel_events`.
    pub fn verify_summary_digest(summary: &TelemetrySummary) -> Result<(), RigError> {
        let expected = compute_summary_digest(summary);
        if summary.summary_digest_hex != expected {
            let found = &summary.summary_digest_hex;
            return Err(RigError::VerificationFailed(format!(
                "telemetry summary digest mismatch: expected {expected}, found {found}"
            )));
        }
        if summary.ocel_events.is_empty() {
            if summary.ocel20_admitted
                || summary.ocel20_object_count != 0
                || summary.ocel20_e2o_link_count != 0
            {
                return Err(RigError::VerificationFailed(
                    "empty ocel_events cannot claim admitted OCEL 2.0 object/link counts"
                        .to_owned(),
                ));
            }
        } else {
            let admitted = summary.to_admitted_wasm4pm_ocel_log()?;
            let inner = admitted.inner();
            if !summary.ocel20_admitted
                || summary.ocel20_object_count != inner.objects().len()
                || summary.ocel20_e2o_link_count != inner.event_object_links().len()
            {
                return Err(RigError::VerificationFailed(format!(
                    "OCEL 2.0 admission metadata mismatch: summary claims (admitted={}, objects={}, links={}), recomputed (admitted=true, objects={}, links={})",
                    summary.ocel20_admitted,
                    summary.ocel20_object_count,
                    summary.ocel20_e2o_link_count,
                    inner.objects().len(),
                    inner.event_object_links().len(),
                )));
            }
        }
        Ok(())
    }

    /// Return the total number of frames observed so far.
    #[must_use]
    pub const fn total_frames(&self) -> u64 {
        self.total_frames
    }

    /// Return the total number of violation frames observed so far.
    #[must_use]
    pub const fn violation_count(&self) -> u64 {
        self.violation_count
    }

    /// Return the configured upper bound on retained `OCEL 2.0` events.
    #[must_use]
    pub const fn max_events(&self) -> usize {
        self.max_events
    }

    /// Return the current `PIRANHA` `CUSUM` positive drift accumulator in
    /// microseconds (deterministic across identical frame histories).
    #[must_use]
    pub const fn cusum_execution_us(&self) -> f64 {
        self.cusum_us
    }

    /// Return the current `PIRANHA` `EWMA` of frame execution latency in
    /// microseconds (`alpha = 0.2`).
    #[must_use]
    pub const fn ewma_execution_us(&self) -> f64 {
        self.ewma_us
    }

    /// Deterministic `PIRANHA` `CUSUM` drift trip: `true` once the positive
    /// drift accumulator exceeds `threshold`. Identical frame histories always
    /// produce an identical trip decision.
    ///
    /// Fail-closed: a non-finite accumulator or a non-finite `threshold` trips
    /// unconditionally; fewer than two observed frames never trip.
    #[must_use]
    pub const fn drift_tripped(&self, threshold: f64) -> bool {
        if self.total_frames < 2 {
            return false;
        }
        if !self.cusum_us.is_finite() || !threshold.is_finite() {
            return true;
        }
        self.cusum_us > threshold
    }

    fn retain_event(&mut self, seq: u64, event: OcelEvent, is_violation: bool) {
        if self.head_events.len() < self.head_cap {
            self.head_events.push((seq, event));
            return;
        }

        let rest_len = self.violation_events.len() + self.tail_events.len();
        if is_violation && self.violation_events.len() < self.max_violations {
            if rest_len >= self.rest_cap {
                let _ = self.tail_events.pop_front();
            }
            self.violation_events.push_back((seq, event));
            return;
        }

        if rest_len >= self.rest_cap && self.tail_events.pop_front().is_none() {
            if is_violation && !self.violation_events.is_empty() {
                let _ = self.violation_events.pop_front();
                self.violation_events.push_back((seq, event));
            }
            return;
        }
        self.tail_events.push_back((seq, event));
    }
}

/// Verify a [`TelemetrySummary`] digest against its recomputed `blake3` hash.
///
/// # Errors
/// Returns [`RigError::VerificationFailed`] if `summary.summary_digest_hex`
/// does not match the recomputed digest.
pub fn verify_summary_digest(summary: &TelemetrySummary) -> Result<(), RigError> {
    TelemetryHistorian::verify_summary_digest(summary)
}

/// Packed 64-bit `OCEL64` telemetry wire word.
///
/// Bit layout fixed by the public wire `TBox` (`ontology/public/60-wire.ttl`,
/// shape `wire-shape-ocel64-word`, `sh:order` 1..3) and spec §2.3: activity
/// identifier in bits `[7:0]`, strictly sequential tick byte in bits `[15:8]`,
/// and reserved zero bits `[63:16]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ocel64Word(u64);

impl Ocel64Word {
    /// Low bit of the activity identifier field (`sh:order 1`, bits `[7:0]`).
    pub const ACTIVITY_OFFSET: u32 = 0;
    /// Low bit of the tick byte field (`sh:order 2`, bits `[15:8]`).
    pub const TICK_OFFSET: u32 = 8;
    /// Low bit of the reserved field (`sh:order 3`, bits `[63:16]`).
    pub const RESERVED_OFFSET: u32 = 16;

    const ACTIVITY_MASK: u64 = 0x0000_0000_0000_00FF;
    const TICK_MASK: u64 = 0x0000_0000_0000_FF00;
    const RESERVED_MASK: u64 = 0xFFFF_FFFF_FFFF_0000;

    /// Pack an activity identifier and an already validated sequential tick byte.
    #[must_use]
    pub const fn from_parts(activity_id: u8, tick_byte: u8) -> Self {
        Self(u64::from_le_bytes([activity_id, tick_byte, 0, 0, 0, 0, 0, 0]))
    }

    /// Return the activity identifier carried in bits `[7:0]`.
    #[must_use]
    pub fn activity_id(self) -> u8 {
        u8::try_from(self.0 & Self::ACTIVITY_MASK).unwrap_or(0)
    }

    /// Return the strictly sequential tick byte carried in bits `[15:8]`.
    #[must_use]
    pub fn tick_byte(self) -> u8 {
        u8::try_from((self.0 & Self::TICK_MASK) >> Self::TICK_OFFSET).unwrap_or(0)
    }

    /// Return the raw 64-bit wire representation.
    #[must_use]
    pub const fn as_u64(self) -> u64 {
        self.0
    }

    /// Return the fixed-width little-endian 8-byte wire encoding.
    #[must_use]
    pub const fn to_le_bytes(self) -> [u8; 8] {
        self.0.to_le_bytes()
    }

    /// Decode raw wire bits, refusing any nonzero reserved bit.
    ///
    /// # Errors
    /// Returns [`RigError::VerificationFailed`] when any reserved bit in
    /// `[63:16]` is set (a corrupted or hostile word).
    pub fn from_raw_bits(bits: u64) -> Result<Self, RigError> {
        if bits & Self::RESERVED_MASK != 0 {
            return Err(RigError::VerificationFailed(format!(
                "OCEL64 reserved bits [63:16] must be zero in word 0x{bits:016X}"
            )));
        }
        Ok(Self(bits))
    }
}

/// Strictly sequential [`Ocel64Word`] packer over a multi-epoch trace.
///
/// The genesis word carries any starting tick; every subsequent word must
/// carry exactly `prev_tick + 1`, which implies the wire `TBox` law that the
/// tick byte equals `prev_tick + 1 mod 256`. A refused word never advances
/// packer state, so a rejected trace replays identically after repair.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ocel64Packer {
    last_tick: Option<u64>,
}

impl Ocel64Packer {
    /// Construct an empty packer with no genesis tick observed yet.
    #[must_use]
    pub const fn new() -> Self {
        Self { last_tick: None }
    }

    /// Pack one word, refusing any tick that is not exactly `prev_tick + 1`.
    ///
    /// # Errors
    /// Returns [`RigError::VerificationFailed`] naming both the expected and
    /// the found tick when `tick` is not strictly sequential. Packer state is
    /// not advanced by a refused word.
    pub fn pack(&mut self, activity_id: u8, tick: u64) -> Result<Ocel64Word, RigError> {
        if let Some(prev) = self.last_tick {
            let expected = prev.wrapping_add(1);
            if tick != expected {
                return Err(RigError::VerificationFailed(format!(
                    "OCEL64 non-sequential tick: expected {expected}, found {tick}"
                )));
            }
        }
        self.last_tick = Some(tick);
        Ok(Ocel64Word::from_parts(activity_id, u8::try_from(tick & 0xFF).unwrap_or(0)))
    }

    /// Pack a whole `(activity_id, tick)` trace in order.
    ///
    /// # Errors
    /// Returns [`RigError::VerificationFailed`] at the first non-sequential
    /// tick; words packed before the refusal remain valid.
    pub fn pack_trace(&mut self, trace: &[(u8, u64)]) -> Result<Vec<Ocel64Word>, RigError> {
        let mut words = Vec::with_capacity(trace.len());
        for &(activity_id, tick) in trace {
            words.push(self.pack(activity_id, tick)?);
        }
        Ok(words)
    }

    /// Pack one retained [`OcelEvent`], deriving the activity identifier
    /// deterministically via [`activity_identifier`].
    ///
    /// # Errors
    /// Same as [`Ocel64Packer::pack`]: a non-sequential event tick is refused.
    pub fn pack_event(&mut self, event: &OcelEvent) -> Result<Ocel64Word, RigError> {
        self.pack(activity_identifier(&event.activity), event.tick)
    }
}

/// Derive the deterministic one-byte `OCEL64` activity identifier for an
/// activity name: the first byte of the `blake3` digest of the name.
#[must_use]
pub fn activity_identifier(activity: &str) -> u8 {
    blake3::hash(activity.as_bytes()).as_bytes()[0]
}

impl TelemetrySummary {
    /// Admit this summary's retained `ocel_events` through `wasm4pm_compat::ocel::LinkedOcel`.
    ///
    /// # Errors
    /// Returns [`RigError::VerificationFailed`] if `ocel_events` is empty or fails
    /// `LinkedOcel::admit` structural object-centricity checks.
    pub fn to_admitted_wasm4pm_ocel_log(
        &self,
    ) -> Result<Evidence<OcelLog, Admitted, Ocel20>, RigError> {
        admit_ocel_events(&self.ocel_events)
    }

    /// Project this summary's retained trace into a standard `wasm4pm_compat::ocel::OCEL` 2.0 document.
    #[must_use]
    pub fn to_standard_ocel20(&self) -> OCEL {
        let mut activity_names = BTreeSet::new();
        let mut rig_ids = BTreeSet::new();
        let mut sut_roots = BTreeSet::new();

        for ev in &self.ocel_events {
            activity_names.insert(ev.activity.as_str());
            rig_ids.insert(ev.rig_id.as_str());
            sut_roots.insert(ev.sut_merkle_root_hex.as_str());
        }

        let event_types: Vec<OCELType> = activity_names
            .into_iter()
            .map(|name| OCELType {
                name: name.to_owned(),
                attributes: vec![
                    OCELTypeAttribute { name: "tick".to_owned(), value_type: "integer".to_owned() },
                    OCELTypeAttribute {
                        name: "outcome".to_owned(),
                        value_type: "string".to_owned(),
                    },
                ],
            })
            .collect();

        let object_types = vec![
            OCELType { name: "AssuranceRig".to_owned(), attributes: Vec::new() },
            OCELType { name: "SystemUnderTest".to_owned(), attributes: Vec::new() },
        ];

        let mut objects = Vec::with_capacity(rig_ids.len() + sut_roots.len());
        for rig_id in rig_ids {
            objects.push(OCELObject {
                id: format!("rig:{rig_id}"),
                object_type: "AssuranceRig".to_owned(),
                attributes: Vec::new(),
                relationships: Vec::new(),
            });
        }
        for sut_root in sut_roots {
            objects.push(OCELObject {
                id: format!("sut:{sut_root}"),
                object_type: "SystemUnderTest".to_owned(),
                attributes: Vec::new(),
                relationships: Vec::new(),
            });
        }

        let events = self
            .ocel_events
            .iter()
            .map(|ev| {
                let tick_i64 = i64::try_from(ev.tick).unwrap_or(i64::MAX / 2);
                let utc =
                    chrono::DateTime::from_timestamp(1_700_000_000_i64.saturating_add(tick_i64), 0)
                        .unwrap_or(chrono::DateTime::UNIX_EPOCH);
                OCELEvent {
                    id: ev.id.clone(),
                    event_type: ev.activity.clone(),
                    time: utc.fixed_offset(),
                    attributes: vec![
                        OCELEventAttribute {
                            name: "tick".to_owned(),
                            value: OCELAttributeValue::Integer(tick_i64),
                        },
                        OCELEventAttribute {
                            name: "outcome".to_owned(),
                            value: OCELAttributeValue::String(ev.outcome.clone()),
                        },
                    ],
                    relationships: vec![
                        OCELRelationship {
                            object_id: format!("rig:{}", ev.rig_id),
                            qualifier: "executed_by".to_owned(),
                        },
                        OCELRelationship {
                            object_id: format!("sut:{}", ev.sut_merkle_root_hex),
                            qualifier: "verifies_sut".to_owned(),
                        },
                    ],
                }
            })
            .collect();

        OCEL { event_types, object_types, events, objects }
    }
}

fn admit_ocel_events(
    events: &[OcelEvent],
) -> Result<Evidence<OcelLog, Admitted, Ocel20>, RigError> {
    let mut rig_ids = BTreeSet::new();
    let mut sut_roots = BTreeSet::new();
    for ev in events {
        rig_ids.insert(ev.rig_id.as_str());
        sut_roots.insert(ev.sut_merkle_root_hex.as_str());
    }

    let mut objects = Vec::with_capacity(rig_ids.len() + sut_roots.len());
    for rig_id in rig_ids {
        objects.push(Object::new(&format!("rig:{rig_id}"), "AssuranceRig"));
    }
    for sut_root in sut_roots {
        objects.push(Object::new(&format!("sut:{sut_root}"), "SystemUnderTest"));
    }

    let mut wasm4pm_events = Vec::with_capacity(events.len());
    let mut e2o_links = Vec::with_capacity(events.len().saturating_mul(2));
    for ev in events {
        wasm4pm_events
            .push(Wasm4pmOcelEvent::new(&ev.id, &ev.activity).at_ns(ev.tick.saturating_add(1)));
        e2o_links.push(
            EventObjectLink::new(&ev.id, &format!("rig:{}", ev.rig_id)).qualified("executed_by"),
        );
        e2o_links.push(
            EventObjectLink::new(&ev.id, &format!("sut:{}", ev.sut_merkle_root_hex))
                .qualified("verifies_sut"),
        );
    }

    let raw_log = OcelLog::new(objects, wasm4pm_events, e2o_links, [], []);
    TelemetryHistorian::admit_raw_ocel_log(raw_log)
}

fn compute_summary_digest(summary: &TelemetrySummary) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(SUMMARY_DIGEST_DOMAIN);
    hasher.update(&summary.total_frames.to_le_bytes());
    hasher.update(&canonical_f64_bits(summary.mean_execution_us).to_le_bytes());
    hasher.update(&canonical_f64_bits(summary.variance_execution_us).to_le_bytes());
    hasher.update(&canonical_f64_bits(summary.ewma_execution_us).to_le_bytes());
    hasher.update(&canonical_f64_bits(summary.cusum_execution_us).to_le_bytes());
    hasher.update(&summary.max_execution_us.to_le_bytes());
    hasher.update(&summary.initial_rss_bytes.to_le_bytes());
    hasher.update(&summary.max_rss_bytes.to_le_bytes());
    hasher.update(&summary.final_rss_bytes.to_le_bytes());
    hasher.update(&summary.delta_rss_bytes.to_le_bytes());
    hasher.update(&summary.violation_count.to_le_bytes());
    hasher.update(&[u8::from(summary.ocel20_admitted)]);
    hasher.update(&u64::try_from(summary.ocel20_object_count).unwrap_or(u64::MAX).to_le_bytes());
    hasher.update(&u64::try_from(summary.ocel20_e2o_link_count).unwrap_or(u64::MAX).to_le_bytes());
    hash_len_str(&mut hasher, &summary.summary_chain_digest_hex);

    let event_count = u64::try_from(summary.ocel_events.len()).unwrap_or(u64::MAX);
    hasher.update(&event_count.to_le_bytes());

    for event in &summary.ocel_events {
        hash_len_str(&mut hasher, &event.id);
        hash_len_str(&mut hasher, &event.activity);
        hasher.update(&event.tick.to_le_bytes());
        hash_len_str(&mut hasher, &event.rig_id);
        hash_len_str(&mut hasher, &event.sut_merkle_root_hex);
        hash_len_str(&mut hasher, &event.outcome);
    }

    hasher.finalize().to_hex().to_string()
}

fn hash_len_str(hasher: &mut blake3::Hasher, value: &str) {
    let len = u64::try_from(value.len()).unwrap_or(u64::MAX);
    hasher.update(&len.to_le_bytes());
    hasher.update(value.as_bytes());
}

#[must_use]
const fn canonical_f64_bits(value: f64) -> u64 {
    if value.to_bits() == (-0.0_f64).to_bits() {
        0.0_f64.to_bits()
    } else {
        value.to_bits()
    }
}

#[must_use]
fn u64_to_f64(value: u64) -> f64 {
    let high = u32::try_from(value >> 32).unwrap_or(u32::MAX);
    let low = u32::try_from(value & 0xFFFF_FFFF).unwrap_or(u32::MAX);
    f64::from(high).mul_add(4_294_967_296.0, f64::from(low))
}

#[must_use]
fn signed_delta(initial: u64, final_val: u64) -> i64 {
    if final_val >= initial {
        i64::try_from(final_val - initial).unwrap_or(i64::MAX)
    } else {
        i64::try_from(initial - final_val).map_or(i64::MIN, |diff| -diff)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn sample_frame(tick: u64, execution_us: u64, rss_bytes: u64) -> TelemetryFrame {
        TelemetryFrame {
            tick,
            signals: BTreeMap::new(),
            active_action: None,
            rss_bytes,
            execution_us,
        }
    }

    #[test]
    fn empty_historian_produces_zero_summary_and_valid_digest() {
        let historian = TelemetryHistorian::new("rig-empty", "00".repeat(32), 8);
        let summary = historian.finish();

        assert_eq!(summary.total_frames, 0);
        assert!(summary.mean_execution_us.abs() < 1e-12);
        assert!(summary.variance_execution_us.abs() < 1e-12);
        assert_eq!(summary.max_execution_us, 0);
        assert_eq!(summary.initial_rss_bytes, 0);
        assert_eq!(summary.max_rss_bytes, 0);
        assert_eq!(summary.final_rss_bytes, 0);
        assert_eq!(summary.delta_rss_bytes, 0);
        assert_eq!(summary.violation_count, 0);
        assert!(summary.ocel_events.is_empty());
        assert!(TelemetryHistorian::verify_summary_digest(&summary).is_ok());
        assert!(verify_summary_digest(&summary).is_ok());
    }

    #[test]
    fn welford_online_mean_variance_and_rss_delta_are_accurate() {
        let mut historian = TelemetryHistorian::new("rig-welford", "ab".repeat(32), 16);
        let samples =
            [(4_u64, 1000_u64, true), (7, 1500, true), (13, 1200, false), (16, 900, true)];

        for (idx, (exec_us, rss, ok)) in samples.into_iter().enumerate() {
            let tick = u64::try_from(idx).unwrap_or(0);
            historian.record_frame("iron_bird", &sample_frame(tick, exec_us, rss), ok);
        }

        let summary = historian.finish();
        assert_eq!(summary.total_frames, 4);
        assert!((summary.mean_execution_us - 10.0).abs() < 1e-9);
        assert!((summary.variance_execution_us - 30.0).abs() < 1e-9);
        assert_eq!(summary.max_execution_us, 16);
        assert_eq!(summary.initial_rss_bytes, 1000);
        assert_eq!(summary.max_rss_bytes, 1500);
        assert_eq!(summary.final_rss_bytes, 900);
        assert_eq!(summary.delta_rss_bytes, -100);
        assert_eq!(summary.violation_count, 1);
        assert_eq!(summary.ocel_events.len(), 4);
        assert!(TelemetryHistorian::verify_summary_digest(&summary).is_ok());
    }

    #[test]
    fn single_frame_has_zero_sample_variance() {
        let mut historian = TelemetryHistorian::new("rig-single", "cd".repeat(32), 4);
        historian.record_frame("copper_bird", &sample_frame(0, 42, 4096), true);

        let summary = historian.finish();
        assert_eq!(summary.total_frames, 1);
        assert!((summary.mean_execution_us - 42.0).abs() < 1e-9);
        assert!(summary.variance_execution_us.abs() < 1e-12);
        assert_eq!(summary.delta_rss_bytes, 0);
        assert!(TelemetryHistorian::verify_summary_digest(&summary).is_ok());
    }

    #[test]
    fn bounded_ocel_cap_retains_first_violations_and_last_in_order() {
        let mut historian = TelemetryHistorian::new("rig-bounded", "ef".repeat(32), 8);

        for tick in 0_u64..50 {
            let ok = tick != 15 && tick != 30;
            historian.record_frame("power_bird", &sample_frame(tick, 10 + (tick % 5), 2048), ok);
        }

        let summary = historian.finish();
        assert_eq!(summary.total_frames, 50);
        assert_eq!(summary.violation_count, 2);
        assert_eq!(summary.ocel_events.len(), 8);
        assert_eq!(summary.ocel_events.first().map(|ev| ev.tick), Some(0));
        assert_eq!(summary.ocel_events.last().map(|ev| ev.tick), Some(49));

        assert!(summary
            .ocel_events
            .iter()
            .any(|ev| ev.tick == 15 && ev.outcome == OUTCOME_VIOLATION));
        assert!(summary
            .ocel_events
            .iter()
            .any(|ev| ev.tick == 30 && ev.outcome == OUTCOME_VIOLATION));

        for pair in summary.ocel_events.windows(2) {
            assert!(pair[0].tick < pair[1].tick);
        }
        assert!(TelemetryHistorian::verify_summary_digest(&summary).is_ok());
    }

    #[test]
    fn zero_max_events_retains_no_events_but_tracks_metrics() {
        let mut historian = TelemetryHistorian::new("rig-zero-cap", "11".repeat(32), 0);
        historian.record_frame("iron_bird", &sample_frame(0, 12, 512), false);
        historian.record_frame("iron_bird", &sample_frame(1, 18, 768), true);

        let summary = historian.finish();
        assert_eq!(summary.total_frames, 2);
        assert_eq!(summary.violation_count, 1);
        assert_eq!(summary.delta_rss_bytes, 256);
        assert!(summary.ocel_events.is_empty());
        assert!(TelemetryHistorian::verify_summary_digest(&summary).is_ok());
    }

    #[test]
    fn verify_summary_digest_detects_tampering() {
        let mut historian = TelemetryHistorian::new("rig-tamper", "22".repeat(32), 8);
        historian.record_frame("iron_bird", &sample_frame(1, 20, 4096), true);
        historian.record_frame("iron_bird", &sample_frame(2, 30, 8192), false);
        let base = historian.finish();

        assert!(TelemetryHistorian::verify_summary_digest(&base).is_ok());

        let mut tampered_frames = base.clone();
        tampered_frames.total_frames += 1;
        assert!(matches!(
            TelemetryHistorian::verify_summary_digest(&tampered_frames),
            Err(RigError::VerificationFailed(_))
        ));

        let mut tampered_mean = base.clone();
        tampered_mean.mean_execution_us += 0.01;
        assert!(matches!(
            TelemetryHistorian::verify_summary_digest(&tampered_mean),
            Err(RigError::VerificationFailed(_))
        ));

        let mut tampered_rss = base.clone();
        tampered_rss.delta_rss_bytes += 1;
        assert!(matches!(
            TelemetryHistorian::verify_summary_digest(&tampered_rss),
            Err(RigError::VerificationFailed(_))
        ));

        let mut tampered_event = base.clone();
        if let Some(first) = tampered_event.ocel_events.first_mut() {
            first.outcome = "tampered".to_owned();
        }
        assert!(matches!(
            TelemetryHistorian::verify_summary_digest(&tampered_event),
            Err(RigError::VerificationFailed(_))
        ));

        let mut tampered_digest = base;
        tampered_digest.summary_digest_hex = "00".repeat(32);
        assert!(matches!(
            TelemetryHistorian::verify_summary_digest(&tampered_digest),
            Err(RigError::VerificationFailed(_))
        ));
    }

    #[test]
    fn telemetry_summary_roundtrips_through_toml_without_value_after_table() -> Result<(), RigError>
    {
        let mut historian = TelemetryHistorian::new("rig-toml", "33".repeat(32), 8);
        historian.record_frame("iron_bird", &sample_frame(0, 12, 4096), true);
        historian.record_frame("copper_bird", &sample_frame(1, 24, 4096), false);
        let summary = historian.finish();

        let encoded = toml::to_string_pretty(&summary)
            .map_err(|err| RigError::SerializationFailure(err.to_string()))?;
        let decoded: TelemetrySummary = toml::from_str(&encoded)
            .map_err(|err| RigError::SerializationFailure(err.to_string()))?;
        assert_eq!(decoded, summary);
        assert!(summary.ocel20_admitted);
        assert!(summary.ewma_execution_us > 0.0);
        assert!(summary.cusum_execution_us > 0.0);
        TelemetryHistorian::verify_summary_digest(&decoded)?;

        let mut tampered_cusum = decoded;
        tampered_cusum.cusum_execution_us += 1.0;
        assert!(matches!(
            TelemetryHistorian::verify_summary_digest(&tampered_cusum),
            Err(RigError::VerificationFailed(_))
        ));
        Ok(())
    }

    #[test]
    fn non_finite_cusum_or_threshold_trips_fail_closed() {
        let mut historian = TelemetryHistorian::new("rig-nan", "44".repeat(32), 4);
        historian.record_frame("iron_bird", &sample_frame(0, 10, 512), true);
        assert!(!historian.drift_tripped(0.0), "one frame must never trip");
        historian.record_frame("iron_bird", &sample_frame(1, 12, 512), true);
        assert!(!historian.drift_tripped(50.0));
        historian.cusum_us = f64::NAN;
        assert!(historian.drift_tripped(50.0), "non-finite accumulator must trip");
        historian.cusum_us = f64::INFINITY;
        assert!(historian.drift_tripped(50.0));
        historian.cusum_us = 4.0;
        assert!(historian.drift_tripped(f64::NAN), "non-finite threshold must trip");
        assert!(historian.drift_tripped(f64::NEG_INFINITY));
    }

    #[test]
    fn activity_identifier_is_deterministic_one_byte() {
        assert_eq!(activity_identifier("iron_bird"), activity_identifier("iron_bird"));
        assert_ne!(activity_identifier("iron_bird"), activity_identifier("copper_bird"));
    }

    #[test]
    fn ocel64_packer_replays_identically_and_refuses_gaps() -> Result<(), RigError> {
        let mut packer = Ocel64Packer::new();
        let word = packer.pack(0x1C, 9)?;
        assert_eq!(word, Ocel64Word::from_parts(0x1C, 9));
        assert!(packer.pack(0x1C, 10).is_ok());

        let mut gap = Ocel64Packer::new();
        gap.pack(0x2B, 41)?;
        let Err(gap_err) = gap.pack(0x2B, 44) else {
            return Err(RigError::VerificationFailed(
                "expected OCEL64 non-sequential tick refusal".to_owned(),
            ));
        };
        assert!(gap_err.to_string().contains("non-sequential tick"));
        assert!(gap_err.to_string().contains("expected 42"));
        assert!(gap_err.to_string().contains("found 44"));
        // Refused words must not advance packer state (fail-closed replay).
        assert!(gap.pack(0x2B, 42).is_ok());
        Ok(())
    }

    #[test]
    fn ocel64_decode_refuses_any_corrupted_reserved_bit() -> Result<(), RigError> {
        let clean = Ocel64Word::from_parts(0x5C, 0x03).as_u64();
        for bit in 16_u32..64 {
            let corrupted = clean | (1_u64 << bit);
            let Err(err) = Ocel64Word::from_raw_bits(corrupted) else {
                return Err(RigError::VerificationFailed(format!(
                    "expected reserved-bit refusal for corrupted word at bit {bit}"
                )));
            };
            assert!(err.to_string().contains("reserved"));
        }
        assert!(Ocel64Word::from_raw_bits(clean).is_ok());
        Ok(())
    }
}
