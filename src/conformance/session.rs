//! Conformance session: a compiled POWL net replayed against an OCEL64
//! event stream under a step quota.
//!
//! This is lane C8 of the conformance fan-out (plan P3/P5). It owns the
//! replay state machine only: loading ([`super::loader`]) and model
//! validation (`super::validate`, sibling lane) are consumed, never
//! re-implemented here.
//!
//! # Sibling contracts (reconciled per E1; canonical homes)
//!
//! * `super::loader::PowlModel` — the canonical POWL model (public fields
//!   `activities`, `declaration_order`, `root: PowlNode` with
//!   `Activity(String)` leaves); loaded via
//!   `PowlModel::from_powl_file(path)` (E1 item 7).
//! * `super::validate::validate(&PowlModel) -> Result<(), ConformanceError>`
//!   — the canonical validator entry point (E1 item 6).
//! * Error field spellings follow error.rs exactly (`line`/`col` on
//!   `MalformedSource`/`UnknownActivity`/`DuplicateActivity`); this file
//!   only constructs errors defined verbatim in error.rs
//!   (`Skipped`/`OutOfOrder`/`Undeclared`/`ForbiddenBit`/`TraceMalformed`/
//!   `TooManyPlaces`/`ModelTooLarge`/`Io`).
//! * Report vocabulary lives in `super::report` (`ConformanceReport`,
//!   `ReplaySummary`, `ReportOutcome`, `YieldStatus`, `Phase`) and is
//!   re-exported here (E1 item 2); this module's replay-summary struct was
//!   renamed `ReplaySummary` and moved there.
//!
//! # Event word (OCEL64) layout used by the session
//!
//!   * bits `7:0`   : activity id (verb); matched against transition `tid`
//!   * bits `15:8`  : tick — must be exactly `prev_tick + 1 (mod 256)`
//!     (modular: after 255 the next lawful tick is 0). Classification uses
//!     the half-range rule on `d = tick - prev (mod 256)`: `d == 1` lawful;
//!     `2..=127` forward jump is `Skipped`; `d == 0` (repeat), `129..=255`
//!     (backward) and the ambiguous `d == 128` are `OutOfOrder`.
//!
//! # Model-relative trajectory identity
//!
//! The Model-Log Law is per-net: `tid` is the DFS index of the atom in the
//! compiled net (positional), never an absolute or cross-model identifier —
//! a trajectory is identified only relative to the net it was compiled
//! against.
//!
//! # Step semantics (P3)
//!
//! One event word is consumed per step. Lane selection scans every
//! transition with constant-time (`ct_eq`) folds — that scan has no branch,
//! lookup, or early exit depending on event values — and the commit goes
//! through the branchless PN64 step ([`super::pn64::step_branchless`]).
//! The per-step classification around it (tick order, undeclared, not
//! enabled, forbidden bit) is explicit and branches on event values, so the
//! step as a whole is NOT constant-time. Violations are classified
//! exactly and latch the session into [`Phase::Faulted`]; a faulted session
//! is frozen (marking, cursor, and tick never advance again).
//!
//! Zero heap allocation per step; no `unwrap`/`panic!` in production paths.

use super::error::ConformanceError;
use super::pn64;

/// Result alias for the conformance subsystem.
pub type ConformanceResult<T> = Result<T, ConformanceError>;

// ---------------------------------------------------------------------------
// Compiled net
// ---------------------------------------------------------------------------

/// A compiled marking: the live token set in the low 16 bits of a `u64`
/// (PN64 marking field width).
///
/// Distinct by design from the struct `super::state::Marking64`: this alias
/// is the raw PN64 marking field, not the token-set struct.
pub type Marking64 = u64;

/// A linear transition net lowered from a POWL atom sequence.
///
/// Atom `i` becomes transition `tid = i` consuming place `i` and producing
/// place `i + 1`; the initial marking is place 0. Each entry of `words` is a
/// PN64 word carrying that transition's `W-`/`W+`/`tid`; the marking field
/// stores `1 << i` (the transition's pre-place) and is NEVER READ —
/// `classify_and_commit` strips it (`& !pn64::MASK16`) and substitutes the
/// live marking before evaluating any lane (W27 doc-truth fix); the live
/// marking travels in [`ConformanceSession::marking`].
///
/// Session-local linear net, distinct by design from the canonical
/// `super::net::CompiledNet` (which `super::state` consumes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledNet {
    /// One PN64 word per atom transition (marking field = `1 << i` pre-place mask; dead payload, replaced by the live marking at step time).
    pub words: Vec<u64>,
    /// Transition ids declared by this net (== `0..words.len()`).
    pub tids: Vec<u8>,
}

impl CompiledNet {
    /// Number of transitions in the net.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.words.len()
    }

    /// Whether the net declares no transitions at all.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.words.is_empty()
    }
}

// ---------------------------------------------------------------------------
// Report vocabulary (canonical home: super::report, E1 item 2)
// ---------------------------------------------------------------------------

pub use super::report::{
    ConformanceReport, Deviation, Phase, ReplaySummary, ReportOutcome, YieldStatus,
};

// ---------------------------------------------------------------------------
// Session
// ---------------------------------------------------------------------------

/// Upper bound on POWL atoms compilable into one linear net: transition ids
/// are a single byte.
const MAX_ATOMS: usize = u8::MAX as usize + 1;

/// Bound inherited from the PN64 16-bit marking field: a linear chain over
/// `n` atoms needs `n + 1` places.
const fn max_atoms_for_places() -> usize {
    super::model::MAX_PETRI_PLACES as usize - 1
}

/// A compiled POWL net mid-replay against an OCEL64 stream.
///
/// Construct with [`ConformanceSession::from_powl_file`] (or
/// [`ConformanceSession::from_model`]), bind events with
/// [`ConformanceSession::attach_stream`], then drive with
/// [`ConformanceSession::step_budget`] / [`ConformanceSession::resume`].
#[derive(Debug, Clone)]
pub struct ConformanceSession {
    net: CompiledNet,
    initial_marking: Marking64,
    /// Forbidden-bit mask: no post-fire marking may intersect it.
    forbidden_mask: u64,
    /// Marking of the net's terminal place (SX8-F1): the last post target of
    /// the lowered linear chain, `1 << n` for `n` atoms. Completion law:
    /// `Phase::Complete` is conforming only when the final marking equals
    /// this — an exhausted stream that stopped short latches `Complete`
    /// (the trace played lawfully) but is NOT conforming.
    terminal_marking: Marking64,
    stream: Vec<u64>,
    cursor: usize,
    steps_done: u32,
    prev_tick: Option<u8>,
    marking: Marking64,
    phase: Phase,
}

impl ConformanceSession {
    /// Loads a POWL model from `path`, validates it, and compiles it into a
    /// linear conformance net.
    ///
    /// # Errors
    ///
    /// Propagates loader/validator errors, and [`ConformanceError::
    /// ModelTooLarge`]/[`ConformanceError::TooManyPlaces`] when the atom
    /// sequence exceeds the transition-id byte or the 16-bit place budget.
    pub fn from_powl_file(path: &std::path::Path) -> ConformanceResult<Self> {
        let model = super::loader::PowlModel::from_powl_file(path)?;
        Self::from_model(&model)
    }

    /// Validates an already-loaded model and compiles it.
    ///
    /// # Errors
    ///
    /// As [`ConformanceSession::from_powl_file`].
    pub fn from_model(model: &super::loader::PowlModel) -> ConformanceResult<Self> {
        super::validate::validate(model)?;

        let n = atom_count(model);
        if n > MAX_ATOMS {
            return Err(ConformanceError::ModelTooLarge { found: n, limit: MAX_ATOMS });
        }
        let place_limit = max_atoms_for_places();
        if n > place_limit {
            return Err(ConformanceError::TooManyPlaces {
                limit: super::model::MAX_PETRI_PLACES as usize,
            });
        }

        // JUSTIFICATION: n <= MAX_PETRI_PLACES = 16 is enforced above, so the
        // usize shifts and the tid narrowing are total.
        #[allow(clippy::cast_possible_truncation)]
        let words = (0..n)
            .map(|i| {
                pn64::pack(
                    1u16 << i, // pre-place mask; dead payload (overwritten with the live marking at step time)
                    1u16 << i, // W-: consume place i
                    1u16 << (i + 1), // W+: produce place i+1
                    i as u8,   // tid = atom index
                    0,         // flags unused
                )
            })
            .collect::<Vec<_>>();

        // JUSTIFICATION: n <= MAX_PETRI_PLACES = 16 is enforced above, so
        // the usize -> u8 narrowing is total.
        #[allow(clippy::cast_possible_truncation)]
        let tid_count = n as u8;
        Ok(Self {
            net: CompiledNet { words, tids: (0..tid_count).collect() },
            initial_marking: 1, // place 0
            // SX8-F1: the terminal place is the last post target of the
            // linear chain — place n for n atoms.
            terminal_marking: 1u64 << n,
            forbidden_mask: 0,
            stream: Vec::new(),
            cursor: 0,
            steps_done: 0,
            prev_tick: None,
            marking: 1, // place 0
            phase: Phase::Idle,
        })
    }

    /// Installs the forbidden-bit policy mask: any post-fire marking that
    /// intersects it is classified [`ConformanceError::ForbiddenBit`].
    ///
    /// The mask is read on every step, so installing it mid-stream (between
    /// `Yielded` and `resume`) changes the classification of subsequent
    /// steps; terminal-phase sessions never step again, so the write is
    /// inert there. Callers wanting a fixed policy should install it before
    /// [`Self::attach_stream`].
    pub const fn set_forbidden_mask(&mut self, mask: u64) {
        self.forbidden_mask = mask & 0xFFFF;
    }

    /// Binds the OCEL64 event stream to replay and rewinds the cursor to
    /// its first event. Attaching a new stream unfreezes a `Yielded`
    /// session only from the new stream's start; `Complete`/`Faulted`
    /// remain frozen: attaching into a terminal phase is refused.
    ///
    /// A zero-length stream is rejected eagerly as
    /// [`ConformanceError::TraceMalformed`], as is an attach attempt into a
    /// terminal (`Complete`/`Faulted`) phase.
    ///
    /// # Errors
    ///
    /// [`ConformanceError::TraceMalformed`] when `words.is_empty()`, when
    /// `words.len() > u32::MAX` (the step counter is `u32`), or the
    /// session is already in a terminal phase (`Complete`/`Faulted`).
    pub fn attach_stream(&mut self, words: &[u64]) -> ConformanceResult<()> {
        if matches!(self.phase, Phase::Complete | Phase::Faulted(_)) {
            return Err(ConformanceError::TraceMalformed { len: words.len() });
        }
        if words.is_empty() {
            return Err(ConformanceError::TraceMalformed { len: 0 });
        }
        // The step counter is u32: a longer stream could overflow it.
        if u32::try_from(words.len()).is_err() {
            return Err(ConformanceError::TraceMalformed { len: words.len() });
        }
        self.stream = words.to_vec();
        self.cursor = 0;
        // Fresh-start replay law (audit W4): a new stream replays from its
        // own start — the previous stream's tick chain, step count, and
        // marking do not carry over, or the first word of the new stream
        // latches OutOfOrder against a stale prev_tick.
        self.prev_tick = None;
        self.steps_done = 0;
        self.marking = self.initial_marking;
        Ok(())
    }

    /// Replays at most `quota` events, returning early on violation or
    /// trace exhaustion.
    ///
    /// A session with no attached (or an empty) stream is refused, not
    /// completed: stepping an unattached session latches
    /// `Phase::Faulted(ConformanceError::TraceMalformed { len: 0 })` and
    /// reports `YieldStatus::Violation` — the same trace law `attach_stream`
    /// enforces, applied at step time so a never-attached session can never
    /// reach `Complete` on a zero-event trajectory.
    pub fn step_budget(&mut self, quota: u32) -> YieldStatus {
        // Trace law at step time (X2): an empty bound stream is malformed,
        // never a vacuous Complete. A session that attached a nonempty
        // stream keeps its Complete-on-exhaustion behavior below.
        if self.stream.is_empty() {
            let err = ConformanceError::TraceMalformed { len: 0 };
            self.phase = Phase::Faulted(err.clone());
            return YieldStatus::Violation(err);
        }
        match self.phase {
            Phase::Faulted(ref e) => return YieldStatus::Violation(e.clone()),
            Phase::Complete => return YieldStatus::Complete(self.report(ReportOutcome::Complete)),
            // Idle / Yielded (re)enter the replay loop; a Yielded session
            // resumed via step_budget behaves like resume. The session never
            // latches `Phase::Running`; a caller-constructed one is treated
            // like Idle.
            _ => {}
        }

        let mut remaining_quota = quota;
        while remaining_quota > 0 {
            if self.cursor >= self.stream.len() {
                self.phase = Phase::Complete;
                return YieldStatus::Complete(self.report(ReportOutcome::Complete));
            }
            let word = self.stream[self.cursor];
            match self.classify_and_commit(word) {
                Ok(()) => {
                    self.cursor += 1;
                    // attach_stream caps the stream at u32::MAX events, so
                    // this cannot saturate; saturating_add is the belt.
                    self.steps_done = self.steps_done.saturating_add(1);
                    remaining_quota -= 1;
                }
                Err(err) => {
                    self.phase = Phase::Faulted(err.clone());
                    return YieldStatus::Violation(err);
                }
            }
        }

        // Quota exhausted: the session yields unless the trace is also
        // exhausted, in which case it completes (exhaustion wins over yield).
        if self.cursor >= self.stream.len() {
            self.phase = Phase::Complete;
            return YieldStatus::Complete(self.report(ReportOutcome::Complete));
        }
        self.phase = Phase::Yielded;
        YieldStatus::Yielded { remaining_events: self.stream.len() - self.cursor }
    }

    /// Continues a yielded session with a fresh quota (P3 resume).
    pub fn resume(&mut self, quota: u32) -> YieldStatus {
        self.step_budget(quota)
    }

    /// The latching phase of this session.
    #[must_use]
    pub const fn phase(&self) -> &Phase {
        &self.phase
    }

    /// Events successfully replayed so far.
    #[must_use]
    pub const fn steps_done(&self) -> u32 {
        self.steps_done
    }

    /// Events still unconsumed (0 once the trace is exhausted).
    #[must_use]
    pub const fn remaining_events(&self) -> usize {
        self.stream.len().saturating_sub(self.cursor)
    }

    /// The live marking.
    #[must_use]
    pub const fn marking(&self) -> Marking64 {
        self.marking
    }

    /// The compiled initial marking (place 0 tokenized).
    #[must_use]
    pub const fn initial_marking(&self) -> Marking64 {
        self.initial_marking
    }

    /// The net's terminal-place marking (SX8-F1): `1 << n` for `n` atoms —
    /// the place the token rests in iff the whole linear chain played.
    #[must_use]
    pub const fn terminal_marking(&self) -> Marking64 {
        self.terminal_marking
    }

    /// The compiled net (read-only view).
    #[must_use]
    pub const fn net(&self) -> &CompiledNet {
        &self.net
    }

    /// Terminal report; safe to call in any phase (`Incomplete` /
    /// `Faulted` / `Complete` reflects the latched phase).
    #[must_use]
    pub fn finish(&self) -> ReplaySummary {
        match &self.phase {
            Phase::Complete => self.report(ReportOutcome::Complete),
            Phase::Faulted(e) => self.report(ReportOutcome::Faulted(e.clone())),
            _ => self.report(ReportOutcome::Incomplete),
        }
    }

    /// Structured verdict report over the session's final replay state
    /// (macro seam, E5 finding 3).
    ///
    /// Builds the canonical [`super::report::ConformanceReport`] from the
    /// replayed step count, the bound stream length, and every classified
    /// violation; an unfinished trace records its `Unfinished` deviation
    /// automatically via [`ConformanceReport::new`]. A faulted session
    /// contributes the error that latched it.
    ///
    /// SX8-F1 completion law: a stream that exhausts before the net's
    /// terminal place still latches `Phase::Complete` (the trace played
    /// lawfully — it is unfinished, not malformed), but its report records
    /// an `Unfinished` deviation, so `is_conforming()` is `false` unless
    /// `final_marking == terminal_marking`.
    #[must_use]
    pub fn conformance_report(&self) -> ConformanceReport {
        self.try_conformance_report().unwrap_or_else(|_| {
            // Internal invariant broken (a latched error with no report
            // twin): fail closed as an unfinished, non-conforming report.
            // `ConformanceReport::new` appends its own `Unfinished` when
            // `steps < total_events`; supply ours only when it would not,
            // so the report carries exactly one `Unfinished`.
            let steps = self.steps_done as usize;
            let total = self.stream.len();
            let seed = if steps < total {
                Vec::new()
            } else {
                vec![Deviation::Unfinished { steps_done: steps, total_events: total }]
            };
            ConformanceReport::new(steps, total, seed)
        })
    }

    /// Like [`Self::conformance_report`], but surfaces a broken internal
    /// invariant (a latched error variant with no report twin) as a typed
    /// [`ConformanceError::BcinrValidation`] instead of fabricating a
    /// deviation.
    ///
    /// # Errors
    ///
    /// `BcinrValidation { message: "internal invariant: ..." }` when the
    /// session latched an error no replay path is known to produce.
    pub fn try_conformance_report(&self) -> ConformanceResult<ConformanceReport> {
        let mut deviations = Vec::new();
        if let Phase::Faulted(err) = &self.phase {
            deviations.push(conformance_error_deviation(err, self.steps_done)?);
        }
        if matches!(self.phase, Phase::Complete) && self.marking != self.terminal_marking {
            deviations.push(Deviation::Unfinished {
                steps_done: self.steps_done as usize,
                total_events: self.stream.len(),
            });
        }
        Ok(ConformanceReport::new(self.steps_done as usize, self.stream.len(), deviations))
    }

    // -- internals ----------------------------------------------------------

    const fn report(&self, outcome: ReportOutcome) -> ReplaySummary {
        ReplaySummary {
            steps_executed: self.steps_done,
            events_total: self.stream.len(),
            final_marking: self.marking,
            outcome,
        }
    }

    /// Classifies one event word exactly and, if lawful, commits it.
    ///
    /// Classification order (each class is checked explicitly, never
    /// inferred from a silent PN64 refusal):
    ///   1. tick order — accepted when the tick is `prev + 1 (mod 256)`;
    ///      otherwise the half-range rule (`classify_tick`): `Skipped` for a
    ///      modular forward jump of `2..=127`, `OutOfOrder` for a repeat, a
    ///      backward step, or the ambiguous distance `128`;
    ///   2. `Undeclared` — the activity byte matches no compiled `tid`;
    ///   3. `Skipped` — declared but not enabled at the cursor (the event is
    ///      out of the model's linear order);
    ///   4. `ForbiddenBit` — the post-fire marking of an enabled transition
    ///      intersects the mask (a disabled transition has no meaningful
    ///      post-fire marking, so it is never classified here).
    ///
    /// On any violation the session state is left bit-exact untouched; the
    /// caller latches the phase.
    fn classify_and_commit(&mut self, word: u64) -> ConformanceResult<()> {
        let activity = (word & 0xFF) as u8;
        let tick = ((word >> 8) & 0xFF) as u8;

        // 1. Tick order: exact +1 mod-256 sequence, classified by the
        //    half-range rule (see `classify_tick`), never by raw numeric
        //    comparison (which misreads wraparound).
        if let Some(prev) = self.prev_tick {
            match classify_tick(prev, tick) {
                TickStep::Next => {}
                TickStep::Ahead => {
                    return Err(ConformanceError::Skipped { step: self.steps_done });
                }
                TickStep::NotAhead => {
                    return Err(ConformanceError::OutOfOrder {
                        step: self.steps_done,
                        prev_tick: prev,
                        tick,
                    });
                }
            }
        }

        // Constant-time lane/tid select: fold ct_eq over every declared tid.
        let mut sel = 0u64;
        let mut declared = 0u64;
        for (i, &tid) in self.net.tids.iter().enumerate() {
            declared |= pn64::ct_eq(u64::from(tid), u64::from(activity));
            let w = (self.net.words[i] & !pn64::MASK16) | self.marking;
            let hit = pn64::ct_eq(u64::from(pn64::tid(w)), u64::from(activity));
            // branch-free accumulate: keep the hit lane's word
            let mask = hit.wrapping_neg();
            sel = (sel & !mask) | (w & mask);
        }
        if declared == 0 {
            return Err(ConformanceError::Undeclared { step: self.steps_done, tid: activity });
        }

        // 3. Enabledness: a declared lane that is not enabled is out of the
        //    model's linear order.
        //
        // The refusal predicate is computed from the same arithmetic
        // predicates `step_branchless` uses internally (verb match + token
        // availability; the invariant law was already enforced above), NOT
        // from word identity. A word-identity sentinel (`committed == sel`)
        // misclassifies lawful self-loop firings — `W- == W+` leaves the
        // marking bit-exact unchanged, so the fired word equals the
        // unfired word — as a refusal. The token-availability predicate
        // keeps the original law intact: an unchanged word on a
        // NON-enabled firing still refuses, because `token_ok == 0` is
        // exactly the not-enabled condition.
        let verb_ok = pn64::ct_eq(u64::from(pn64::tid(sel)), u64::from(activity));
        let token_ok =
            pn64::ct_eq(u64::from(pn64::marking(sel) & pn64::pre(sel)), u64::from(pn64::pre(sel)));
        let fired = verb_ok & token_ok;
        if fired == 0 {
            return Err(ConformanceError::Skipped { step: self.steps_done });
        }

        // 4. Forbidden-bit law on the post-fire marking of the enabled lane.
        let next_m = (pn64::marking(sel) ^ pn64::pre(sel)) | pn64::post(sel);
        // The marking is 16-bit (places <= 16) and `set_forbidden_mask`
        // truncates the policy mask to 0xFFFF, so bits 16..63 of the mask
        // are never set and the reported `mask` is the 16-bit policy mask.
        if u64::from(next_m) & (self.forbidden_mask & 0xFFFF) != 0 {
            return Err(ConformanceError::ForbiddenBit {
                step: self.steps_done,
                marking: u64::from(next_m),
                mask: self.forbidden_mask,
            });
        }

        let committed = pn64::step_branchless(sel, word, self.forbidden_mask);

        self.marking = Marking64::from(pn64::marking(committed));
        self.prev_tick = Some(tick);
        Ok(())
    }
}

/// Classification of a tick relative to the previous tick (mod 256).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TickStep {
    /// Exactly `prev + 1 (mod 256)`: lawful.
    Next,
    /// A forward jump of `2..=127` (mod 256): ticks were skipped.
    Ahead,
    /// Repeat (`0`), backward step (`129..=255`), or the exactly-opposite
    /// ambiguous distance `128`: reported as `OutOfOrder`.
    NotAhead,
}

/// Half-range rule (serial-number arithmetic, RFC 1982 style) over the
/// modular forward distance `d = tick - prev (mod 256)`:
///
/// * `d == 1`          -> [`TickStep::Next`]
/// * `2 <= d <= 127`   -> [`TickStep::Ahead`] (forward, within half range)
/// * `d == 0`          -> [`TickStep::NotAhead`] (repeat)
/// * `d == 128`        -> [`TickStep::NotAhead`] (ambiguous: forward and
///   backward are equidistant, so it fails closed)
/// * `129 <= d <= 255` -> [`TickStep::NotAhead`] (backward within half range)
///
/// Pure, total, allocation-free; no panics.
///
/// ```ignore
/// assert_eq!(classify_tick(255, 0), TickStep::Next);
/// assert_eq!(classify_tick(0, 128), TickStep::NotAhead);
/// ```
const fn classify_tick(prev: u8, tick: u8) -> TickStep {
    match tick.wrapping_sub(prev) {
        1 => TickStep::Next,
        2..=127 => TickStep::Ahead,
        _ => TickStep::NotAhead,
    }
}

// ---------------------------------------------------------------------------
// Atom sequence (loader-model DFS)
// ---------------------------------------------------------------------------

/// Depth-first, left-to-right atom sequence of a loader-lane model: every
/// `PowlNode::Activity` leaf in traversal order (`Silent` leaves contribute
/// no transition).
///
/// Coded against `super::loader::PowlNode` (see module docs for the
/// loader/model.rs duplication note).
fn atom_count(model: &super::loader::PowlModel) -> usize {
    // The atom *identities* are not needed beyond ordering: the linear net
    // assigns tid = DFS index. Collect only the count, bounded by the model
    // node budget so traversal stays fixed-cost.
    fn count_activities(node: &super::loader::PowlNode) -> usize {
        match node {
            super::loader::PowlNode::Activity(_) => 1,
            super::loader::PowlNode::Silent => 0,
            super::loader::PowlNode::Sequence(children)
            | super::loader::PowlNode::Xor(children)
            | super::loader::PowlNode::Parallel(children) => {
                children.iter().map(count_activities).sum()
            }
            super::loader::PowlNode::Loop { body, redo, .. } => {
                count_activities(body) + count_activities(redo)
            }
        }
    }
    count_activities(&model.root)
}

/// Maps a classified replay violation onto the report vocabulary's
/// [`super::report::Deviation`] surface. Every replay-classified violation
/// carries its real data into the report; nothing is fabricated as a
/// phantom `NotEnabled { tid: 0, marking: 0 }`.
fn conformance_error_deviation(
    err: &ConformanceError,
    step: u32,
) -> ConformanceResult<super::report::Deviation> {
    use super::report::Deviation;
    Ok(match err {
        ConformanceError::ForbiddenBit { marking, .. } => {
            // Report vocabulary (`Deviation::ForbiddenBit`, JSON wire) fixes
            // marking at 16 bits: truncation is explicit here; the lossless
            // u64 marking stays on `ConformanceError::ForbiddenBit`.
            #[allow(clippy::cast_possible_truncation)]
            Deviation::ForbiddenBit { step, marking: (*marking & 0xFFFF) as u16 }
        }
        ConformanceError::OutOfOrder { prev_tick, tick, .. } => {
            Deviation::OutOfOrder { step, prev_tick: *prev_tick, tick: *tick }
        }
        ConformanceError::Undeclared { tid, .. } => Deviation::Undeclared { step, tid: *tid },
        ConformanceError::Skipped { .. } => Deviation::Skipped { step },
        // Terminal-before-start latch (never-attached session): the
        // trajectory never played, which the vocabulary expresses as an
        // unfinished trajectory of zero replayed steps.
        ConformanceError::TraceMalformed { .. } => {
            Deviation::Unfinished { steps_done: step as usize, total_events: 0 }
        }
        // No replay path latches Io / model errors into Phase::Faulted; a
        // new session-side variant without a report twin is a broken
        // internal invariant, surfaced typed rather than fabricated.
        other => {
            return Err(ConformanceError::BcinrValidation {
                message: format!(
                    "internal invariant: no report deviation for latched error: {other}"
                ),
            });
        }
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// Three-atom linear model: handle -> fork -> approve.
    fn three_atom_model() -> super::super::loader::PowlModel {
        use super::super::loader::{ActivityDecl, PowlModel as M, PowlNode as N};
        let mut activities = BTreeMap::new();
        activities.insert(
            "handle".to_string(),
            ActivityDecl { source: "log".to_string(), event: "handle".to_string() },
        );
        activities.insert(
            "fork".to_string(),
            ActivityDecl { source: "robot".to_string(), event: "fork".to_string() },
        );
        activities.insert(
            "approve".to_string(),
            ActivityDecl { source: "log".to_string(), event: "approve".to_string() },
        );
        M {
            activities,
            declaration_order: vec![
                "handle".to_string(),
                "fork".to_string(),
                "approve".to_string(),
            ],
            root: N::Sequence(vec![
                N::Activity("handle".to_string()),
                N::Activity("fork".to_string()),
                N::Silent,
                N::Activity("approve".to_string()),
            ]),
        }
    }

    /// OCEL64 event word: activity in bits [7:0], tick in bits [15:8].
    fn event(tid: u8, tick: u8) -> u64 {
        u64::from(tid) | (u64::from(tick) << 8)
    }

    /// Golden trajectory: a 3-atom sequence replayed in order completes.
    #[test]
    fn golden_trajectory_completes() {
        let mut s = ConformanceSession::from_model(&three_atom_model())
            .unwrap_or_else(|e| panic!("compile: {e}"));
        s.attach_stream(&[event(0, 1), event(1, 2), event(2, 3)])
            .unwrap_or_else(|e| panic!("attach: {e}"));
        match s.step_budget(10) {
            YieldStatus::Complete(report) => {
                assert_eq!(report.steps_executed, 3);
                assert_eq!(report.events_total, 3);
                assert_eq!(report.outcome, ReportOutcome::Complete);
                assert_eq!(report.final_marking, 1 << 3);
            }
            other => panic!("expected Complete, got {other:?}"),
        }
        assert_eq!(*s.phase(), Phase::Complete);
        // Frozen: further budget is idempotent Complete.
        assert!(matches!(s.resume(5), YieldStatus::Complete(_)));
    }

    #[test]
    fn out_of_order_repeating_tick_latches_faulted() {
        let mut s = ConformanceSession::from_model(&three_atom_model())
            .unwrap_or_else(|e| panic!("compile: {e}"));
        s.attach_stream(&[event(0, 1), event(1, 1)])
            .unwrap_or_else(|e| panic!("attach: {e}"));
        match s.step_budget(10) {
            YieldStatus::Violation(ConformanceError::OutOfOrder { prev_tick, tick, .. }) => {
                assert_eq!(prev_tick, 1);
                assert_eq!(tick, 1);
            }
            other => panic!("expected OutOfOrder violation, got {other:?}"),
        }
        // Latch semantics: frozen marking/cursor/phase; replay reports same.
        assert_eq!(s.marking(), 1 << 1);
        assert_eq!(s.steps_done(), 1);
        assert_eq!(s.remaining_events(), 1);
        assert!(matches!(s.resume(5), YieldStatus::Violation(_)));
        assert!(matches!(s.phase(), Phase::Faulted(ConformanceError::OutOfOrder { .. })));
        let r = s.finish();
        assert!(matches!(r.outcome, ReportOutcome::Faulted(_)));
    }

    /// Regressing tick (3 -> 2) is OutOfOrder, not Skipped.
    #[test]
    fn regressing_tick_is_out_of_order() {
        let mut s = ConformanceSession::from_model(&three_atom_model())
            .unwrap_or_else(|e| panic!("compile: {e}"));
        s.attach_stream(&[event(0, 5), event(1, 3)])
            .unwrap_or_else(|e| panic!("attach: {e}"));
        match s.step_budget(10) {
            YieldStatus::Violation(ConformanceError::OutOfOrder {
                prev_tick: 5, tick: 3, ..
            }) => {}
            other => panic!("expected OutOfOrder, got {other:?}"),
        }
    }

    /// The lawful 255 -> 0 wrap is accepted.
    #[test]
    fn tick_wrap_255_to_0_is_lawful() {
        let mut s = ConformanceSession::from_model(&three_atom_model())
            .unwrap_or_else(|e| panic!("compile: {e}"));
        s.attach_stream(&[event(0, 255), event(1, 0)])
            .unwrap_or_else(|e| panic!("attach: {e}"));
        assert!(matches!(s.step_budget(10), YieldStatus::Complete(_)));
        assert_eq!(s.steps_done(), 2);
    }

    /// Half-range rule: wraparound-aware classification, ambiguity fails closed.
    #[test]
    fn tick_half_range_rule() {
        assert_eq!(classify_tick(255, 0), TickStep::Next);
        assert_eq!(classify_tick(10, 11), TickStep::Next);
        assert_eq!(classify_tick(10, 10), TickStep::NotAhead);
        // Forward jump across the wrap (250 -> 3, d = 9) is Ahead, not a regression.
        assert_eq!(classify_tick(250, 3), TickStep::Ahead);
        assert_eq!(classify_tick(0, 127), TickStep::Ahead);
        // d == 128 is ambiguous: fails closed.
        assert_eq!(classify_tick(0, 128), TickStep::NotAhead);
        assert_eq!(classify_tick(200, 72), TickStep::NotAhead);
        // Backward within half range.
        assert_eq!(classify_tick(0, 255), TickStep::NotAhead);
        assert_eq!(classify_tick(5, 3), TickStep::NotAhead);
    }

    /// A forward jump across the wrap is Skipped; the ambiguous half-range
    /// distance is a typed OutOfOrder.
    #[test]
    fn wrap_forward_jump_skipped_and_ambiguous_out_of_order() {
        let mut s = ConformanceSession::from_model(&three_atom_model())
            .unwrap_or_else(|e| panic!("compile: {e}"));
        s.attach_stream(&[event(0, 250), event(1, 3)])
            .unwrap_or_else(|e| panic!("attach: {e}"));
        assert!(matches!(
            s.step_budget(10),
            YieldStatus::Violation(ConformanceError::Skipped { step: 1 })
        ));
        let mut s = ConformanceSession::from_model(&three_atom_model())
            .unwrap_or_else(|e| panic!("compile: {e}"));
        s.attach_stream(&[event(0, 0), event(1, 128)])
            .unwrap_or_else(|e| panic!("attach: {e}"));
        assert!(matches!(
            s.step_budget(10),
            YieldStatus::Violation(ConformanceError::OutOfOrder { prev_tick: 0, tick: 128, .. })
        ));
    }

    /// A disabled declared transition whose would-be post marking hits the
    /// forbidden mask is Skipped, not ForbiddenBit.
    #[test]
    fn disabled_transition_with_forbidden_post_is_skipped() {
        let mut s = ConformanceSession::from_model(&three_atom_model())
            .unwrap_or_else(|e| panic!("compile: {e}"));
        // tid 1 is not enabled at place 0; its post place is place 2.
        s.set_forbidden_mask(0b0100);
        s.attach_stream(&[event(1, 1)]).unwrap_or_else(|e| panic!("attach: {e}"));
        match s.step_budget(10) {
            YieldStatus::Violation(ConformanceError::Skipped { step: 0 }) => {}
            other => panic!("expected Skipped, got {other:?}"),
        }
    }

    /// A latched error with no report twin surfaces as a typed invariant
    /// error, never a fabricated deviation.
    #[test]
    fn unmapped_latched_error_is_typed_invariant_error() {
        let mut s = ConformanceSession::from_model(&three_atom_model())
            .unwrap_or_else(|e| panic!("compile: {e}"));
        s.phase = Phase::Faulted(ConformanceError::UnboundedLoop);
        assert!(matches!(
            s.try_conformance_report(),
            Err(ConformanceError::BcinrValidation { .. })
        ));
        let cr = s.conformance_report();
        assert!(!cr.is_conforming());
        assert_eq!(
            cr.deviations()
                .iter()
                .filter(|d| matches!(d, Deviation::Unfinished { .. }))
                .count(),
            1,
            "fallback report must carry exactly one Unfinished"
        );
        assert_eq!(cr.deviations().len(), 1);
        assert!(!cr.deviations().iter().any(|d| matches!(d, Deviation::NotEnabled { .. })));
    }

    #[test]
    fn skipped_gap_tick_latches_faulted() {
        let mut s = ConformanceSession::from_model(&three_atom_model())
            .unwrap_or_else(|e| panic!("compile: {e}"));
        // tick jumps 1 -> 3: not prev, not prev+1 => Skipped.
        s.attach_stream(&[event(0, 1), event(1, 3)])
            .unwrap_or_else(|e| panic!("attach: {e}"));
        match s.step_budget(10) {
            YieldStatus::Violation(ConformanceError::Skipped { step }) => assert_eq!(step, 1),
            other => panic!("expected Skipped violation, got {other:?}"),
        }
        assert!(matches!(s.phase(), Phase::Faulted(ConformanceError::Skipped { .. })));
    }

    #[test]
    fn undeclared_tid_latches_faulted() {
        let mut s = ConformanceSession::from_model(&three_atom_model())
            .unwrap_or_else(|e| panic!("compile: {e}"));
        s.attach_stream(&[event(0, 1), event(9, 2)])
            .unwrap_or_else(|e| panic!("attach: {e}"));
        match s.step_budget(10) {
            YieldStatus::Violation(ConformanceError::Undeclared { step, tid }) => {
                assert_eq!(step, 1);
                assert_eq!(tid, 9);
            }
            other => panic!("expected Undeclared violation, got {other:?}"),
        }
    }

    #[test]
    fn forbidden_bit_latches_faulted() {
        let mut s = ConformanceSession::from_model(&three_atom_model())
            .unwrap_or_else(|e| panic!("compile: {e}"));
        // After firing tid 0 the marking is 0b0010; forbid bit 1 (place 1).
        s.set_forbidden_mask(0b0010);
        s.attach_stream(&[event(0, 1)]).unwrap_or_else(|e| panic!("attach: {e}"));
        match s.step_budget(10) {
            YieldStatus::Violation(ConformanceError::ForbiddenBit { step, marking, mask }) => {
                assert_eq!(step, 0);
                assert_eq!(marking, 0b0010);
                assert_eq!(mask, 0b0010);
            }
            other => panic!("expected ForbiddenBit violation, got {other:?}"),
        }
        // Frozen before the violating step committed.
        assert_eq!(s.marking(), 1);
        assert_eq!(s.steps_done(), 0);
    }

    #[test]
    fn declared_but_out_of_linear_order_is_skipped() {
        let mut s = ConformanceSession::from_model(&three_atom_model())
            .unwrap_or_else(|e| panic!("compile: {e}"));
        // tid 1 is declared but place 1 holds no token yet => Skipped.
        s.attach_stream(&[event(1, 1)]).unwrap_or_else(|e| panic!("attach: {e}"));
        match s.step_budget(10) {
            YieldStatus::Violation(ConformanceError::Skipped { step }) => assert_eq!(step, 0),
            other => panic!("expected Skipped violation, got {other:?}"),
        }
    }

    // -- SX8-F1: prefix exhaustion is Complete but NOT conforming ----------

    /// A prefix of the golden trajectory (2 of 3 events) exhausts the stream
    /// lawfully: the phase latches `Complete` and the replay summary reports
    /// `Complete` (the trace played, it is not malformed), but the structured
    /// verdict carries an `Unfinished` deviation because the final marking
    /// (place 2) never reached the terminal place (place 3) — so
    /// `is_conforming()` is `false`.
    #[test]
    fn sx8f1_prefix_trace_is_complete_but_not_conforming() {
        let mut s = ConformanceSession::from_model(&three_atom_model())
            .unwrap_or_else(|e| panic!("compile: {e}"));
        s.attach_stream(&[event(0, 1), event(1, 2)])
            .unwrap_or_else(|e| panic!("attach: {e}"));
        match s.step_budget(10) {
            YieldStatus::Complete(summary) => {
                assert_eq!(summary.steps_executed, 2);
                assert_eq!(summary.events_total, 2);
                assert_eq!(summary.outcome, ReportOutcome::Complete);
                assert_eq!(summary.final_marking, 1 << 2, "token stopped mid-chain");
            }
            other => panic!("expected Complete, got {other:?}"),
        }
        assert_eq!(*s.phase(), Phase::Complete);
        assert_eq!(s.marking(), s.terminal_marking() >> 1, "prefix stops one place short");
        let cr = s.conformance_report();
        assert!(
            cr.deviations()
                .iter()
                .any(|d| matches!(d, Deviation::Unfinished { steps_done: 2, total_events: 2 })),
            "expected Unfinished deviation on the exhausted prefix, got {cr:?}"
        );
        assert!(!cr.is_conforming(), "a lawful prefix is unfinished, never conforming");
    }

    /// The full golden trajectory still conforms unchanged: final marking
    /// equals the terminal-place marking.
    #[test]
    fn sx8f1_full_trace_conforming_unchanged() {
        let mut s = ConformanceSession::from_model(&three_atom_model())
            .unwrap_or_else(|e| panic!("compile: {e}"));
        s.attach_stream(&[event(0, 1), event(1, 2), event(2, 3)])
            .unwrap_or_else(|e| panic!("attach: {e}"));
        let _ = s.step_budget(10);
        assert_eq!(*s.phase(), Phase::Complete);
        assert_eq!(s.marking(), s.terminal_marking());
        let cr = s.conformance_report();
        assert!(cr.is_conforming(), "full trajectory conforms: {cr:?}");
        assert_eq!(cr.open_deviations(), 0);
    }

    // -- Self-loop sentinel regressions (SK8) -------------------------------

    /// Direct-constructor helper (in-module: session fields are private).
    /// `words` carry the initial marking in their PN64 marking field, as
    /// `from_model` builds them; the live marking starts at `initial`.
    fn session_with_net(words: Vec<u64>, initial: Marking64) -> ConformanceSession {
        ConformanceSession {
            net: CompiledNet { words, tids: vec![0] },
            initial_marking: initial,
            // SX8-F1: hand-built test nets have no lowered terminal place;
            // the self-loop fixtures end where they start (marking == the
            // stationary place), so the terminal is the initial marking.
            terminal_marking: initial,
            forbidden_mask: 0,
            stream: Vec::new(),
            cursor: 0,
            steps_done: 0,
            prev_tick: None,
            marking: initial,
            phase: Phase::Idle,
        }
    }

    /// SK8 fix: a lawful self-loop firing (W- == W+, net word of the
    /// 0x0000_0000_0001_0001 class) leaves the marking bit-exact unchanged,
    /// so the old word-identity sentinel misread it as a refusal. It must
    /// fire and reach Complete.
    #[test]
    fn self_loop_firing_completes_not_skipped() {
        // One transition, self-loop on place 0: consumes and produces place 0.
        let mut s = session_with_net(vec![pn64::pack(1, 1, 1, 0, 0)], 1);
        s.attach_stream(&[event(0, 1), event(0, 2)])
            .unwrap_or_else(|e| panic!("attach: {e}"));
        match s.step_budget(10) {
            YieldStatus::Complete(report) => {
                assert_eq!(report.steps_executed, 2);
                assert_eq!(report.final_marking, 1);
            }
            other => panic!("expected Complete, got {other:?}"),
        }
        assert_eq!(*s.phase(), Phase::Complete);
        assert_eq!(s.marking(), 1);
    }

    /// SK8 companion: the original non-self-loop unchanged-word case — a
    /// declared transition whose pre-place holds no token — must STILL be
    /// refused as `Skipped`. The refusal now comes from the token
    /// availability predicate, not word identity.
    #[test]
    fn unchanged_word_refusal_still_fires_for_not_enabled() {
        // Transition 0 consumes place 1 only; the live marking is place 0.
        let mut s = session_with_net(vec![pn64::pack(1, 0b0010, 0b0100, 0, 0)], 1);
        s.attach_stream(&[event(0, 1)]).unwrap_or_else(|e| panic!("attach: {e}"));
        match s.step_budget(10) {
            YieldStatus::Violation(ConformanceError::Skipped { step }) => assert_eq!(step, 0),
            other => panic!("expected Skipped violation, got {other:?}"),
        }
        // Frozen before any commit: the unfired word survives bit-exact.
        assert!(matches!(s.phase(), Phase::Faulted(ConformanceError::Skipped { step: 0 })));
        assert_eq!(s.marking(), 1);
        assert_eq!(s.steps_done(), 0);
    }

    #[test]
    fn quota_yield_then_resume_completes() {
        let mut s = ConformanceSession::from_model(&three_atom_model())
            .unwrap_or_else(|e| panic!("compile: {e}"));
        s.attach_stream(&[event(0, 1), event(1, 2), event(2, 3)])
            .unwrap_or_else(|e| panic!("attach: {e}"));

        match s.step_budget(2) {
            YieldStatus::Yielded { remaining_events } => assert_eq!(remaining_events, 1),
            other => panic!("expected Yielded, got {other:?}"),
        }
        assert_eq!(*s.phase(), Phase::Yielded);
        assert_eq!(s.steps_done(), 2);

        match s.resume(1) {
            YieldStatus::Complete(report) => assert_eq!(report.steps_executed, 3),
            other => panic!("expected Complete, got {other:?}"),
        }
    }

    /// Audit W4: finish() is safe + idempotent on a Complete-phase session.
    #[test]
    fn finish_on_complete_phase_is_idempotent() {
        let mut s = ConformanceSession::from_model(&three_atom_model())
            .unwrap_or_else(|e| panic!("compile: {e}"));
        s.attach_stream(&[event(0, 1), event(1, 2), event(2, 3)])
            .unwrap_or_else(|e| panic!("attach: {e}"));
        assert!(matches!(s.step_budget(10), YieldStatus::Complete(_)));
        let first = s.finish();
        let second = s.finish();
        assert_eq!(first, second, "finish must be idempotent on Complete");
        assert_eq!(first.outcome, ReportOutcome::Complete);
    }

    /// Audit W4: attaching a new stream onto a Yielded session rewinds to
    /// the new stream's start (doc-promised path).
    #[test]
    fn attach_on_yielded_session_rewinds_to_new_stream_start() {
        let mut s = ConformanceSession::from_model(&three_atom_model())
            .unwrap_or_else(|e| panic!("compile: {e}"));
        s.attach_stream(&[event(0, 1), event(1, 2), event(2, 3)])
            .unwrap_or_else(|e| panic!("attach: {e}"));
        assert!(matches!(s.step_budget(2), YieldStatus::Yielded { .. }));
        // New stream: tids 0,1,2 ticks 1,2,3 again — replay must start over.
        let new_words: Vec<u64> = vec![event(0, 1), event(1, 2), event(2, 3)];
        s.attach_stream(&new_words).unwrap_or_else(|e| panic!("re-attach: {e}"));
        assert_eq!(s.remaining_events(), 3, "rewound to the new stream");
        assert!(matches!(s.step_budget(10), YieldStatus::Complete(_)));
    }

    #[test]
    fn zero_quota_yields_without_stepping() {
        let mut s = ConformanceSession::from_model(&three_atom_model())
            .unwrap_or_else(|e| panic!("compile: {e}"));
        s.attach_stream(&[event(0, 1)]).unwrap_or_else(|e| panic!("attach: {e}"));
        match s.step_budget(0) {
            YieldStatus::Yielded { remaining_events } => assert_eq!(remaining_events, 1),
            other => panic!("expected Yielded, got {other:?}"),
        }
        assert_eq!(s.steps_done(), 0);
    }

    #[test]
    fn empty_trace_completes_immediately() {
        let mut s = ConformanceSession::from_model(&three_atom_model())
            .unwrap_or_else(|e| panic!("compile: {e}"));
        s.attach_stream(&[event(0, 1)]).unwrap_or_else(|e| panic!("attach: {e}"));
        // Drain the one event, then the trace is exhausted.
        let _ = s.step_budget(1);
        match s.step_budget(1) {
            YieldStatus::Complete(report) => {
                assert_eq!(report.outcome, ReportOutcome::Complete);
                assert_eq!(report.events_total, 1);
            }
            other => panic!("expected Complete, got {other:?}"),
        }
    }

    #[test]
    fn empty_stream_rejected_as_malformed() {
        let mut s = ConformanceSession::from_model(&three_atom_model())
            .unwrap_or_else(|e| panic!("compile: {e}"));
        assert!(matches!(s.attach_stream(&[]), Err(ConformanceError::TraceMalformed { len: 0 })));
    }

    // -- S3 exploit-closure regressions (X1/X2/X3/X4) ----------------------

    /// X1 (S3): attach into a `Complete` session must REFUSE — a terminal
    /// session is frozen; re-arming it with a fresh stream would unfreeze a
    /// verdict already reported.
    #[test]
    fn x1_attach_after_complete_refuses() {
        let mut s = ConformanceSession::from_model(&three_atom_model())
            .unwrap_or_else(|e| panic!("compile: {e}"));
        s.attach_stream(&[event(0, 1), event(1, 2), event(2, 3)])
            .unwrap_or_else(|e| panic!("attach: {e}"));
        assert!(matches!(s.step_budget(10), YieldStatus::Complete(_)));
        assert_eq!(*s.phase(), Phase::Complete);
        assert!(matches!(
            s.attach_stream(&[event(0, 1)]),
            Err(ConformanceError::TraceMalformed { len: 1 })
        ));
        // Still frozen at the terminal verdict.
        assert_eq!(*s.phase(), Phase::Complete);
        assert_eq!(s.steps_done(), 3);
    }

    /// X3 (S3): attach into a `Faulted` session must REFUSE — the latch
    /// carries the violation; a re-attach must not erase it.
    #[test]
    fn x3_attach_after_faulted_refuses() {
        let mut s = ConformanceSession::from_model(&three_atom_model())
            .unwrap_or_else(|e| panic!("compile: {e}"));
        s.attach_stream(&[event(0, 1), event(9, 2)])
            .unwrap_or_else(|e| panic!("attach: {e}"));
        assert!(matches!(
            s.step_budget(10),
            YieldStatus::Violation(ConformanceError::Undeclared { .. })
        ));
        assert!(matches!(
            s.attach_stream(&[event(0, 1), event(1, 2), event(2, 3)]),
            Err(ConformanceError::TraceMalformed { len: 3 })
        ));
        // The original violation latch survives the refused re-attach.
        assert!(matches!(s.phase(), Phase::Faulted(ConformanceError::Undeclared { .. })));
        assert!(matches!(s.resume(5), YieldStatus::Violation(_)));
    }

    /// X2 (S3): a never-attached session must NOT reach `Complete` on
    /// `step_budget` — a zero-event trajectory is malformed, not vacuously
    /// conforming. Same trace law as `attach_stream`, applied at step time.
    #[test]
    fn x2_step_budget_unattached_refuses_not_completes() {
        let mut s = ConformanceSession::from_model(&three_atom_model())
            .unwrap_or_else(|e| panic!("compile: {e}"));
        assert_eq!(*s.phase(), Phase::Idle);
        match s.step_budget(10) {
            YieldStatus::Violation(ConformanceError::TraceMalformed { len: 0 }) => {}
            other => panic!("expected TraceMalformed refusal, got {other:?}"),
        }
        assert!(matches!(s.phase(), Phase::Faulted(ConformanceError::TraceMalformed { len: 0 })));
        assert_eq!(s.steps_done(), 0);
        // Terminal latch: subsequent budget re-reports the violation.
        assert!(matches!(
            s.step_budget(10),
            YieldStatus::Violation(ConformanceError::TraceMalformed { len: 0 })
        ));
        // And its structured report is not conforming (no phantom Complete).
        assert!(!s.conformance_report().is_conforming());
    }

    /// X4 (S3): the report lane carries the REAL violation data —
    /// `Undeclared` maps to `Deviation::Undeclared` with the offending tid,
    /// never the phantom `NotEnabled { tid: 0, marking: 0 }`.
    #[test]
    fn x4_undeclared_deviation_carries_real_tid() {
        let mut s = ConformanceSession::from_model(&three_atom_model())
            .unwrap_or_else(|e| panic!("compile: {e}"));
        s.attach_stream(&[event(0, 1), event(9, 2)])
            .unwrap_or_else(|e| panic!("attach: {e}"));
        let _ = s.step_budget(10);
        let cr = s.conformance_report();
        assert!(
            cr.deviations()
                .iter()
                .any(|d| matches!(d, Deviation::Undeclared { step: 1, tid: 9 })),
            "expected real Undeclared deviation, got {cr:?}"
        );
        assert!(
            !cr.deviations()
                .iter()
                .any(|d| matches!(d, Deviation::NotEnabled { tid: 0, marking: 0, .. })),
            "phantom NotEnabled must not appear: {cr:?}"
        );
    }

    /// X4 (S3): `Skipped` maps to `Deviation::Skipped` with the real step,
    /// not the phantom fallback.
    #[test]
    fn x4_skipped_deviation_carries_real_step() {
        let mut s = ConformanceSession::from_model(&three_atom_model())
            .unwrap_or_else(|e| panic!("compile: {e}"));
        s.attach_stream(&[event(1, 1)]).unwrap_or_else(|e| panic!("attach: {e}"));
        let _ = s.step_budget(10);
        let cr = s.conformance_report();
        assert!(
            cr.deviations().iter().any(|d| matches!(d, Deviation::Skipped { step: 0 })),
            "expected real Skipped deviation, got {cr:?}"
        );
        assert!(
            !cr.deviations()
                .iter()
                .any(|d| matches!(d, Deviation::NotEnabled { tid: 0, marking: 0, .. })),
            "phantom NotEnabled must not appear: {cr:?}"
        );
    }

    /// X2 companion: an unattached session's summary is `Incomplete`
    /// (never `Complete`), and `finish()` reflects that.
    #[test]
    fn unattached_session_finish_is_incomplete_never_complete() {
        let s = ConformanceSession::from_model(&three_atom_model())
            .unwrap_or_else(|e| panic!("compile: {e}"));
        let summary = s.finish();
        assert_eq!(summary.outcome, ReportOutcome::Incomplete);
        assert_eq!(summary.steps_executed, 0);
        assert_eq!(summary.events_total, 0);
    }

    #[test]
    fn oversized_model_rejected_by_place_budget() {
        use super::super::loader::{PowlModel as M, PowlNode as N};
        // 16 atoms need 17 places > MAX_PETRI_PLACES. Activities are
        // declared so the activity-resolution check passes and the test
        // isolates the place-budget refusal (landed with the JSON-path
        // activity check).
        let atoms: Vec<N> = (0..16).map(|i| N::Activity(format!("a{i}"))).collect();
        let mut activities = BTreeMap::new();
        for i in 0..16 {
            activities.insert(
                format!("a{i}"),
                super::super::loader::ActivityDecl {
                    source: format!("src{i}"),
                    event: format!("ev{i}"),
                },
            );
        }
        let model = M { activities, declaration_order: Vec::new(), root: N::Sequence(atoms) };
        assert!(matches!(
            ConformanceSession::from_model(&model),
            Err(ConformanceError::TooManyPlaces { limit: 16 })
        ));
    }

    #[test]
    fn first_tick_is_free_prev_starts_none() {
        let mut s = ConformanceSession::from_model(&three_atom_model())
            .unwrap_or_else(|e| panic!("compile: {e}"));
        // Any first tick is admitted; the +1 law binds from step 2.
        s.attach_stream(&[event(0, 200), event(1, 201), event(2, 202)])
            .unwrap_or_else(|e| panic!("attach: {e}"));
        assert!(matches!(s.step_budget(10), YieldStatus::Complete(_)));
    }

    // Exercises from_powl_file through the real DSL parser (Chicago-style
    // real collaborator): load -> validate -> compile -> replay.
    #[test]
    fn from_powl_file_golden_replay() {
        let mut path = std::env::temp_dir();
        path.push("ctdd_conformance_session_golden.powl");
        let src = "activity handle = log.handle\n\
                   activity fork = robot.fork\n\
                   sequence {\n    handle\n    fork\n}\n";
        std::fs::write(&path, src).unwrap_or_else(|e| panic!("write temp: {e}"));
        let mut s = match ConformanceSession::from_powl_file(&path) {
            Ok(s) => s,
            Err(e) => panic!("from_powl_file failed: {e}"),
        };
        s.attach_stream(&[event(0, 1), event(1, 2)])
            .unwrap_or_else(|e| panic!("attach: {e}"));
        assert!(matches!(s.step_budget(10), YieldStatus::Complete(_)));
        let _ = std::fs::remove_file(&path);
    }
}
