//! Global channel state: sinks, diagnostic queue, domain prefix, and run-id.
//!
//! # Governance semantics
//!
//! - **Bounded queue**: `set_channel_capacity(Some(n))` bounds the diagnostic queue. When
//!   full, the OLDEST non-Andon diagnostic is dropped to make room. Andon diagnostics are
//!   never dropped (if the queue is full of Andons, it grows past `n` up to
//!   `ANDON_CAP_FACTOR * n`; beyond that `emit_diagnostic` returns
//!   `Err(ChannelError::AndonOverflow)` and counts it in `RunSummary::andon_overflow`).
//!   A non-Andon arrival to an all-Andon full queue is dropped. Drops are counted in
//!   `RunSummary::dropped` and readable live via `dropped_count()`.
//! - **Close-once**: `close_channel` is idempotent; a second close returns the first
//!   summary without re-closing sinks. After close, `emit_diagnostic` returns
//!   `Err(ChannelError::Closed)` until `reopen_channel()` or `register_sink` starts a run.
//! - **Sinks persist** across `close_channel`: sinks are shared (`Arc`) and receive every
//!   subsequent run. A sink therefore sees `close` once per run.
//! - **Sink errors** (emit or close) are counted in `RunSummary::sink_errors`; delivery to
//!   remaining sinks continues. A panicking sink is caught per call, counted, and its
//!   registration index recorded in `RunSummary::failed_sinks`.
//! - **Reentrant close** (from a sink, same thread) returns a snapshot of the in-progress
//!   run. `register_sink`/`reopen_channel` from another thread during a close are deferred
//!   until the close finishes, so close-once holds.
//! - **Run ids**: `set_run_id` ignores invalid ids; use `try_set_run_id` to observe refusal.
// Mutex poison recovery via `unwrap_or_else(|e| e.into_inner())` is intentional: we
// always recover from a poisoned lock rather than propagating the panic.
#![allow(clippy::unwrap_used)]
#![allow(
    clippy::redundant_closure,
    clippy::redundant_closure_for_method_calls,
    clippy::must_use_candidate,
    clippy::missing_errors_doc,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::unnecessary_wraps,
    clippy::significant_drop_tightening,
    clippy::items_after_statements,
    clippy::missing_docs_in_private_items,
    clippy::missing_const_for_fn,
    clippy::use_self,
    clippy::unnecessary_literal_bound
)]
use super::{
    Diagnostic, DiagnosticCategory, DiagnosticSink, GovernanceError, MergeStrategy, RunId,
    SectorStack, Severity,
};
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunSummary {
    pub run_id: RunId,
    pub evaluated: usize,
    pub admitted: usize,
    pub p_admitted: f64,
    pub andon_count: usize,
    pub warning_count: usize,
    pub dominant_category: Option<DiagnosticCategory>,
    pub total_diagnostics: usize,
    pub category_counts: HashMap<DiagnosticCategory, usize>,
    /// Non-Andon diagnostics dropped by capacity enforcement during this run.
    #[serde(default)]
    pub dropped: usize,
    /// Sink `emit`/`close` failures during this run's delivery.
    #[serde(default)]
    pub sink_errors: usize,
    /// Andon diagnostics refused because the Andon cap was reached during this run.
    #[serde(default)]
    pub andon_overflow: usize,
    /// Registration-order indices of sinks whose `emit` or `close` returned an error or
    /// panicked during this run (sorted, deduplicated in the returned summary).
    #[serde(default)]
    pub failed_sinks: Vec<usize>,
}

/// Typed refusal from the global diagnostic channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ChannelError {
    /// The channel is closed; call `reopen_channel` (or `register_sink`) to start a new run.
    #[error("diagnostic channel is closed")]
    Closed,
    /// The Andon cap (`ANDON_CAP_FACTOR` x capacity) was reached; the Andon was refused
    /// and counted in `RunSummary::andon_overflow`.
    #[error("andon cap reached; diagnostic refused")]
    AndonOverflow,
}

/// Andon cap as a multiple of the configured capacity.
pub const ANDON_CAP_FACTOR: usize = 4;

impl Default for RunSummary {
    fn default() -> Self {
        Self {
            run_id: String::new(),
            evaluated: 0,
            admitted: 0,
            p_admitted: 0.0,
            andon_count: 0,
            warning_count: 0,
            dominant_category: None,
            total_diagnostics: 0,
            category_counts: HashMap::new(),
            dropped: 0,
            sink_errors: 0,
            andon_overflow: 0,
            failed_sinks: Vec::new(),
        }
    }
}

/// Two-lane queue: evictable (non-Andon) and Andon entries, each FIFO with a global
/// sequence number so close can restore arrival order. Eviction is O(1).
#[derive(Default)]
struct DiagQueue {
    evictable: VecDeque<(u64, Diagnostic)>,
    andons: VecDeque<(u64, Diagnostic)>,
    next_seq: u64,
}

impl DiagQueue {
    fn len(&self) -> usize {
        self.evictable.len() + self.andons.len()
    }

    fn put(&mut self, diag: Diagnostic) {
        let seq = self.next_seq;
        self.next_seq += 1;
        if matches!(diag.severity, Severity::Andon) {
            self.andons.push_back((seq, diag));
        } else {
            self.evictable.push_back((seq, diag));
        }
    }

    /// Pushes with bounded semantics. Ok(n) = diagnostics dropped (0 or 1).
    /// Err(AndonOverflow) = an Andon was refused at the cap.
    fn push(&mut self, capacity: Option<usize>, diag: Diagnostic) -> Result<usize, ChannelError> {
        let Some(cap) = capacity else {
            self.put(diag);
            return Ok(0);
        };
        if self.len() < cap {
            self.put(diag);
            return Ok(0);
        }
        if self.evictable.pop_front().is_some() {
            self.put(diag);
            return Ok(1);
        }
        // Queue is all Andon.
        if matches!(diag.severity, Severity::Andon) {
            if self.andons.len() >= cap.max(1).saturating_mul(ANDON_CAP_FACTOR) {
                return Err(ChannelError::AndonOverflow);
            }
            self.put(diag);
            Ok(0)
        } else {
            Ok(1)
        }
    }

    /// Drains both lanes, merged back into arrival order.
    fn drain_ordered(&mut self) -> Vec<Diagnostic> {
        let mut out = Vec::with_capacity(self.len());
        loop {
            let take_andon = match (self.evictable.front(), self.andons.front()) {
                (Some((e, _)), Some((a, _))) => a < e,
                (None, Some(_)) => true,
                (Some(_), None) => false,
                (None, None) => break,
            };
            let lane = if take_andon { &mut self.andons } else { &mut self.evictable };
            if let Some((_, d)) = lane.pop_front() {
                out.push(d);
            }
        }
        out
    }
}

struct GlobalChannelState {
    sinks: Vec<Arc<dyn DiagnosticSink>>,
    queue: DiagQueue,
    dropped: usize,
    andon_overflow: usize,
    closed: bool,
    /// True from the moment a close claims the run until its finalizer runs.
    closing: bool,
    /// A reopen requested by another thread during close; applied by the finalizer.
    reopen_pending: bool,
    last_summary: Option<RunSummary>,
    domain: String,
    current_run_id: RunId,
    start_time: Instant,
    sector_stacks: Vec<Box<dyn SectorStack>>,
    merge_strategy: MergeStrategy,
    capacity: Option<usize>,
}

static STATE: OnceLock<Mutex<GlobalChannelState>> = OnceLock::new();

fn get_state() -> &'static Mutex<GlobalChannelState> {
    STATE.get_or_init(|| {
        Mutex::new(GlobalChannelState {
            sinks: Vec::new(),
            queue: DiagQueue::default(),
            dropped: 0,
            andon_overflow: 0,
            closed: false,
            closing: false,
            reopen_pending: false,
            last_summary: None,
            domain: "CORE".to_string(),
            current_run_id: "default-run".to_string(),
            start_time: Instant::now(),
            sector_stacks: Vec::new(),
            merge_strategy: MergeStrategy::Strict,
            capacity: None,
        })
    })
}

thread_local! {
    /// True while this thread is inside `close_channel` delivering to sinks.
    static IN_CLOSE: Cell<bool> = const { Cell::new(false) };
    /// A sink on this thread asked to reopen during close; applied after close completes.
    static REOPEN_REQUESTED: Cell<bool> = const { Cell::new(false) };
    /// Snapshot of the in-progress run's summary, served to reentrant closes.
    static IN_PROGRESS: RefCell<Option<RunSummary>> = const { RefCell::new(None) };
}

fn in_close() -> bool {
    IN_CLOSE.with(Cell::get)
}

/// Registers a sink. The sink is appended immediately.
///
/// **Global-state semantic (explicit):** registering a sink REOPENS a closed channel,
/// beginning a new run. This is process-global: parallel tests that register sinks
/// reopen the channel for every other thread, so tests touching the channel must
/// serialise. When called from inside a sink's `close` (same thread), the reopen is
/// deferred until the close completes.
pub fn register_sink(sink: Box<dyn DiagnosticSink>) {
    let mut state = get_state().lock().unwrap_or_else(|e| e.into_inner());
    state.sinks.push(Arc::from(sink));
    if in_close() {
        REOPEN_REQUESTED.with(|r| r.set(true));
    } else if state.closing {
        // Another thread is mid-close: clearing `closed` now would let a second close
        // re-close sinks. Defer the reopen to the close finalizer.
        state.reopen_pending = true;
    } else {
        // Registering a sink begins a new run after a close.
        state.closed = false;
    }
}

/// Reopens a closed channel for a new run (no-op when open). Process-global; from
/// inside a sink's `close` the reopen is deferred until the close completes.
pub fn reopen_channel() {
    if in_close() {
        REOPEN_REQUESTED.with(|r| r.set(true));
        return;
    }
    let mut state = get_state().lock().unwrap_or_else(|e| e.into_inner());
    if state.closing {
        state.reopen_pending = true;
    } else {
        state.closed = false;
    }
}

/// Finalises a close even if a sink panics: publishes the summary built so far, clears
/// the reentrancy flag, and applies any deferred reopen.
struct CloseFinalizer {
    summary: RunSummary,
}

impl CloseFinalizer {
    /// Mirrors the summary built so far into the thread-local snapshot that reentrant
    /// `close_channel` calls from sinks observe.
    fn publish_progress(&self) {
        IN_PROGRESS.with(|p| *p.borrow_mut() = Some(self.summary.clone()));
    }
}

impl Drop for CloseFinalizer {
    fn drop(&mut self) {
        let reopen = REOPEN_REQUESTED.with(|r| r.replace(false));
        IN_CLOSE.with(|c| c.set(false));
        IN_PROGRESS.with(|p| *p.borrow_mut() = None);
        let mut state = get_state().lock().unwrap_or_else(|e| e.into_inner());
        state.last_summary = Some(std::mem::take(&mut self.summary));
        state.closing = false;
        // A register_sink/reopen from another thread during close was deferred.
        let deferred = std::mem::take(&mut state.reopen_pending);
        if reopen || deferred {
            state.closed = false;
        }
    }
}

/// Serialises `close_channel` so sinks are closed exactly once per run.
static CLOSE_GUARD: Mutex<()> = Mutex::new(());

pub fn register_domain(prefix: &str) {
    let mut state = get_state().lock().unwrap_or_else(|e| e.into_inner());
    state.domain = prefix.to_string();
}

/// Maximum accepted run-id length (audit W5: the one unvalidated input
/// in the governance channel; a 10 MB id would flow into every
/// diagnostic).
const MAX_RUN_ID_BYTES: usize = 4096;

/// Sets the process-global run id. Refuses empty or oversized ids
/// silently-but-visibly: an invalid id is ignored in favor of the
/// current one (the channel is diagnostic-only and has no error lane).
pub fn set_run_id(run_id: RunId) {
    if let Err(_refusal) = try_set_run_id(run_id) {
        // Lawful refusal per contract: the channel is diagnostic-only and has no error lane.
    }
}

/// Like `set_run_id` but reports refusal of an empty or oversized id.
pub fn try_set_run_id(run_id: RunId) -> Result<(), &'static str> {
    if run_id.is_empty() {
        return Err("run id is empty");
    }
    if run_id.len() > MAX_RUN_ID_BYTES {
        return Err("run id exceeds MAX_RUN_ID_BYTES");
    }
    let mut state = get_state().lock().unwrap_or_else(|e| e.into_inner());
    state.current_run_id = run_id;
    Ok(())
}

/// Live count of diagnostics dropped by capacity enforcement since the last close.
pub fn dropped_count() -> usize {
    get_state().lock().unwrap_or_else(|e| e.into_inner()).dropped
}

pub fn get_domain() -> String {
    let state = get_state().lock().unwrap_or_else(|e| e.into_inner());
    state.domain.clone()
}

pub fn get_run_id() -> String {
    let state = get_state().lock().unwrap_or_else(|e| e.into_inner());
    state.current_run_id.clone()
}

/// Queues a diagnostic. Errors: `Closed` after `close_channel` (until reopened),
/// `AndonOverflow` when the Andon cap is reached (counted, never silent).
pub fn emit_diagnostic(diagnostic: &Diagnostic) -> Result<(), ChannelError> {
    let mut state = get_state().lock().unwrap_or_else(|e| e.into_inner());
    if state.closed {
        return Err(ChannelError::Closed);
    }
    let capacity = state.capacity;
    match state.queue.push(capacity, diagnostic.clone()) {
        Ok(dropped) => {
            state.dropped += dropped;
            Ok(())
        }
        Err(e) => {
            state.andon_overflow += 1;
            Err(e)
        }
    }
}

pub fn register_sector_stack(stack: Box<dyn SectorStack>, strategy: MergeStrategy) {
    let mut state = get_state().lock().unwrap_or_else(|e| e.into_inner());
    state.sector_stacks.push(stack);
    state.merge_strategy = strategy;
}

/// Tally one closed run's diagnostics: Andon and Warning counts, the total
/// per-category histogram, and the Andon-only category histogram.
fn count_severities(
    diagnostics: &[Diagnostic],
) -> (usize, usize, HashMap<DiagnosticCategory, usize>, HashMap<DiagnosticCategory, usize>) {
    let mut andon_count = 0;
    let mut warning_count = 0;
    let mut andon_category_counts = HashMap::new();
    let mut category_counts = HashMap::new();

    for diag in diagnostics {
        *category_counts.entry(diag.code.category).or_insert(0) += 1;
        match diag.severity {
            Severity::Andon => {
                andon_count += 1;
                *andon_category_counts.entry(diag.code.category).or_insert(0) += 1;
            }
            Severity::Warning => warning_count += 1,
            Severity::Info => {}
        }
    }

    (andon_count, warning_count, andon_category_counts, category_counts)
}

pub fn close_channel() -> Result<RunSummary, GovernanceError> {
    // Close-once: concurrent closers serialise here; the loser sees `closed` and
    // returns the first summary without touching sinks.
    if in_close() {
        // Reentrant close from a sink on this thread: CLOSE_GUARD is non-reentrant.
        // Return a snapshot of the IN-PROGRESS run (its run_id and counts so far),
        // never the previous run's summary.
        if let Some(snapshot) = IN_PROGRESS.with(|p| p.borrow().clone()) {
            return Ok(snapshot);
        }
        let state = get_state().lock().unwrap_or_else(|e| e.into_inner());
        return Ok(RunSummary { run_id: state.current_run_id.clone(), ..RunSummary::default() });
    }
    let _once = CLOSE_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    let (diagnostics, sinks, run_id, dropped, andon_overflow, mut fin) = {
        let mut state = get_state().lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            if let Some(first) = state.last_summary.clone() {
                return Ok(first);
            }
        }
        state.closed = true;
        let queue = state.queue.drain_ordered();
        let sinks = state.sinks.clone();
        let run_id = state.current_run_id.clone();
        let dropped = std::mem::take(&mut state.dropped);
        let andon_overflow = std::mem::take(&mut state.andon_overflow);
        // `closing` is set only now, with the finalizer built in the same step and
        // no allocation between: any panic above leaves `closing` false, and any
        // later exit path runs the finalizer's Drop (the state guard drops first).
        state.closing = true;
        let fin = CloseFinalizer { summary: RunSummary::default() };
        (queue, sinks, run_id, dropped, andon_overflow, fin)
    };

    let (andon_count, warning_count, andon_category_counts, category_counts) =
        count_severities(&diagnostics);

    let evaluated = diagnostics.len();
    let admitted = evaluated.saturating_sub(andon_count);
    let p_admitted = if evaluated > 0 { admitted as f64 / evaluated as f64 } else { 1.0 };

    let mut summary = RunSummary {
        run_id,
        evaluated,
        admitted,
        p_admitted,
        andon_count,
        warning_count,
        dominant_category: andon_category_counts
            .into_iter()
            .max_by_key(|&(_, count)| count)
            .map(|(cat, _)| cat),
        total_diagnostics: evaluated,
        category_counts,
        dropped,
        sink_errors: 0,
        andon_overflow,
        failed_sinks: Vec::new(),
    };

    // Best-effort multi-sink fan-out: one sink's failure must not stop delivery to
    // others. Failures are counted; emit failures are known before close, so the
    // summary handed to sinks carries the emit-phase count, and the returned summary
    // additionally includes close failures.
    IN_PROGRESS.with(|p| *p.borrow_mut() = Some(summary.clone()));
    IN_CLOSE.with(|c| c.set(true));
    // Dropped on every exit path: publishes last_summary, clears reentrancy state.
    fin.summary = summary.clone();
    let mut sink_errors = 0usize;
    let mut failed: Vec<usize> = Vec::new();
    // A panicking sink is caught per call: it counts as a sink error, is recorded in
    // `failed_sinks`, and delivery continues to the remaining sinks.
    for (idx, sink) in sinks.iter().enumerate() {
        for diag in &diagnostics {
            let d = diag.clone();
            let ok = matches!(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| sink.emit(d))),
                Ok(Ok(()))
            );
            if !ok {
                sink_errors += 1;
                if !failed.contains(&idx) {
                    failed.push(idx);
                }
            }
        }
    }
    summary.sink_errors = sink_errors;
    fin.summary.sink_errors = sink_errors;
    fin.summary.failed_sinks.clone_from(&failed);
    fin.publish_progress();
    for (idx, sink) in sinks.iter().enumerate() {
        let s = summary.clone();
        let ok = matches!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| sink.close(s))),
            Ok(Ok(()))
        );
        if !ok {
            sink_errors += 1;
            if !failed.contains(&idx) {
                failed.push(idx);
            }
            fin.summary.sink_errors = sink_errors;
            fin.summary.failed_sinks.clone_from(&failed);
            fin.publish_progress();
        }
    }
    summary.sink_errors = sink_errors;
    failed.sort_unstable();
    summary.failed_sinks = failed;
    fin.summary = summary.clone();
    drop(fin);
    Ok(summary)
}

pub fn on_test_started(test_name: &str) {
    let diag = Diagnostic {
        code: crate::core::governance::DiagnosticCode::new(
            get_domain(),
            DiagnosticCategory::Conformance,
            900,
        ),
        category: DiagnosticCategory::Conformance,
        run_id: get_run_id(),
        agent_id: None,
        location: None,
        message: format!("Test started: {test_name}"),
        severity: Severity::Info,
        source_module: "governance::lifecycle",
        context: HashMap::new(),
        elapsed_ns: 0,
    };
    // Lifecycle Info records are best-effort: a closed channel is a lawful refusal.
    if let Err(_closed) = emit_diagnostic(&diag) {
        // Lawful refusal per contract: closed-channel drops are documented policy.
    }
}

pub fn on_test_completed(test_name: &str, passed: bool) {
    let mut context = HashMap::new();
    context.insert("passed", serde_json::json!(passed));
    let diag = Diagnostic {
        code: crate::core::governance::DiagnosticCode::new(
            get_domain(),
            DiagnosticCategory::Conformance,
            901,
        ),
        category: DiagnosticCategory::Conformance,
        run_id: get_run_id(),
        agent_id: None,
        location: None,
        message: format!("Test completed: {test_name} (passed: {passed})"),
        severity: Severity::Info,
        source_module: "governance::lifecycle",
        context,
        elapsed_ns: 0,
    };
    if let Err(_closed) = emit_diagnostic(&diag) {
        // Lawful refusal per contract: closed-channel drops are documented policy.
    }
}

/// Bounds the diagnostic queue (`None` = unbounded). Enforced in `emit_diagnostic`:
/// when full, the oldest non-Andon diagnostic is dropped; Andons are never dropped.
pub fn set_channel_capacity(capacity: Option<usize>) {
    let mut state = get_state().lock().unwrap_or_else(|e| e.into_inner());
    #[cfg(feature = "logging")]
    log::info!(
        "governance::channel: setting capacity to {:?} (previous: {:?})",
        capacity,
        state.capacity
    );
    state.capacity = capacity;
}

// Audit W5: set_run_id refuses empty and oversized ids. (Landed outside
// any fn body — a #[test] nested inside set_channel_capacity was dead
// code: never discovered by the harness. Found by the wave-22 audit.)
#[cfg(test)]
mod tests {
    use super::*;

    /// Serialises every in-file test that touches process-global channel state.
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn lock_tests() -> std::sync::MutexGuard<'static, ()> {
        TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Resets global state WITHOUT invoking any registered sink (a leaked panicking sink
    /// must not fire during reset): clears sinks, queue, counters, closed flag,
    /// last_summary, capacity, and this thread's reentrancy thread-locals.
    fn reset_global() {
        IN_CLOSE.with(|c| c.set(false));
        REOPEN_REQUESTED.with(|r| r.set(false));
        let mut state = get_state().lock().unwrap_or_else(|e| e.into_inner());
        state.sinks.clear();
        state.queue = DiagQueue::default();
        state.dropped = 0;
        state.andon_overflow = 0;
        state.closed = false;
        state.closing = false;
        state.reopen_pending = false;
        IN_PROGRESS.with(|p| *p.borrow_mut() = None);
        state.last_summary = None;
        state.capacity = None;
        state.current_run_id = "default-run".to_string();
    }

    /// Resets at construction and again on drop (including unwinding), so no sink
    /// outlives its test even when an assertion fails.
    struct ResetGuard;

    impl ResetGuard {
        fn new() -> Self {
            reset_global();
            Self
        }
    }

    impl Drop for ResetGuard {
        fn drop(&mut self) {
            reset_global();
        }
    }

    #[test]
    fn set_run_id_validates_input() {
        // Declared after the lock guard so it drops (resets) before the lock releases.
        let _g = lock_tests();
        let _reset = ResetGuard::new();
        set_run_id("baseline".to_string());
        assert_eq!(get_run_id(), "baseline");
        set_run_id(String::new());
        assert_eq!(get_run_id(), "baseline", "empty id must be refused");
        set_run_id("ok-run".to_string());
        assert_eq!(get_run_id(), "ok-run");
        set_run_id("x".repeat(MAX_RUN_ID_BYTES + 1));
        assert_eq!(get_run_id(), "ok-run", "oversized id must be refused");
        // Restore the process-global default so later governance tests see
        // the stock run id (the channel is process-global).
        set_run_id("default-run".to_string());
    }

    fn diag(sev: Severity, n: u16) -> Diagnostic {
        Diagnostic {
            code: crate::core::governance::DiagnosticCode::new(
                "CORE".to_string(),
                DiagnosticCategory::Conformance,
                n,
            ),
            category: DiagnosticCategory::Conformance,
            run_id: "t".to_string(),
            agent_id: None,
            location: None,
            message: format!("d{n}"),
            severity: sev,
            source_module: "governance::channel::tests",
            context: HashMap::new(),
            elapsed_ns: 0,
        }
    }

    #[test]
    fn capacity_bounds_queue_and_counts_drops() {
        let mut q = DiagQueue::default();
        let mut dropped = 0;
        for n in 0..10 {
            dropped += q.push(Some(3), diag(Severity::Info, n)).unwrap();
        }
        assert_eq!(q.len(), 3);
        assert_eq!(dropped, 7);
        assert_eq!(q.drain_ordered()[0].message, "d7", "oldest dropped first");
    }

    #[test]
    fn andon_is_never_dropped() {
        let mut q = DiagQueue::default();
        let mut dropped = 0;
        dropped += q.push(Some(2), diag(Severity::Andon, 0)).unwrap();
        dropped += q.push(Some(2), diag(Severity::Info, 1)).unwrap();
        dropped += q.push(Some(2), diag(Severity::Andon, 2)).unwrap();
        assert_eq!(dropped, 1, "the Info was evicted");
        // All-Andon queue: Andon grows past capacity, non-Andon is dropped.
        dropped += q.push(Some(2), diag(Severity::Andon, 3)).unwrap();
        dropped += q.push(Some(2), diag(Severity::Warning, 4)).unwrap();
        assert_eq!(q.len(), 3);
        assert_eq!(dropped, 2);
        let drained = q.drain_ordered();
        assert!(drained.iter().all(|d| matches!(d.severity, Severity::Andon)));
        assert_eq!(drained[0].message, "d0", "arrival order preserved");
    }

    #[test]
    fn andon_flood_hits_cap() {
        let mut q = DiagQueue::default();
        let cap = 2;
        for n in 0..(cap * ANDON_CAP_FACTOR) {
            assert_eq!(q.push(Some(cap), diag(Severity::Andon, n as u16)), Ok(0));
        }
        assert_eq!(q.push(Some(cap), diag(Severity::Andon, 99)), Err(ChannelError::AndonOverflow));
        assert_eq!(q.len(), cap * ANDON_CAP_FACTOR);
    }

    #[test]
    fn unbounded_queue_drops_nothing() {
        let mut q = DiagQueue::default();
        for n in 0..50 {
            assert_eq!(q.push(None, diag(Severity::Info, n)), Ok(0));
        }
        assert_eq!(q.len(), 50);
    }

    struct CountingSink {
        closes: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl DiagnosticSink for CountingSink {
        fn emit(&self, _d: Diagnostic) -> Result<(), GovernanceError> {
            Ok(())
        }
        fn close(&self, _s: RunSummary) -> Result<(), GovernanceError> {
            self.closes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
    }

    /// Global channel scenarios share process state; one serialized test owns them.
    #[test]
    fn global_close_once_closed_emit_and_andon_overflow() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let _g = lock_tests();
        let _reset = ResetGuard::new();
        let closes = Arc::new(AtomicUsize::new(0));
        register_sink(Box::new(CountingSink { closes: Arc::clone(&closes) }));
        let base = closes.load(Ordering::SeqCst);

        set_channel_capacity(Some(1));
        let mut overflowed = 0;
        for n in 0..(ANDON_CAP_FACTOR + 3) {
            if emit_diagnostic(&diag(Severity::Andon, n as u16)) == Err(ChannelError::AndonOverflow)
            {
                overflowed += 1;
            }
        }
        assert_eq!(overflowed, 3);

        let first = close_channel().unwrap();
        assert_eq!(first.andon_overflow, 3);
        assert_eq!(first.andon_count, ANDON_CAP_FACTOR);
        assert_eq!(closes.load(Ordering::SeqCst), base + 1);

        let second = close_channel().unwrap();
        assert_eq!(second.run_id, first.run_id);
        assert_eq!(second.andon_overflow, first.andon_overflow);
        assert_eq!(closes.load(Ordering::SeqCst), base + 1, "double close must not re-close");

        assert_eq!(emit_diagnostic(&diag(Severity::Info, 1)), Err(ChannelError::Closed));

        set_channel_capacity(None);
        reopen_channel();
        assert_eq!(emit_diagnostic(&diag(Severity::Info, 2)), Ok(()));
        let _ = close_channel();
        reopen_channel();
    }

    /// Sink whose `close` re-enters the channel API.
    struct ReentrantSink {
        seen: Arc<Mutex<Option<RunSummary>>>,
    }

    impl DiagnosticSink for ReentrantSink {
        fn emit(&self, _d: Diagnostic) -> Result<(), GovernanceError> {
            Ok(())
        }
        fn close(&self, _s: RunSummary) -> Result<(), GovernanceError> {
            reopen_channel();
            if let Ok(s) = close_channel() {
                *self.seen.lock().unwrap_or_else(|e| e.into_inner()) = Some(s);
            }
            Ok(())
        }
    }

    #[test]
    fn reentrant_close_from_sink_does_not_deadlock() {
        let _g = lock_tests();
        let _reset = ResetGuard::new();
        let seen = Arc::new(Mutex::new(None));
        register_sink(Box::new(ReentrantSink { seen: Arc::clone(&seen) }));
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let r = close_channel().is_ok();
            let _ = tx.send(r);
        });
        let finished = rx.recv_timeout(std::time::Duration::from_secs(10));
        assert_eq!(finished, Ok(true), "close_channel deadlocked or failed on reentrant sink");
        let _ = worker.join();
        assert!(seen.lock().unwrap_or_else(|e| e.into_inner()).is_some());
        // Deferred reopen applied after close completed.
        assert_eq!(emit_diagnostic(&diag(Severity::Info, 1)), Ok(()));
        reset_global();
    }

    struct PanicSink {
        closes: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl DiagnosticSink for PanicSink {
        fn emit(&self, _d: Diagnostic) -> Result<(), GovernanceError> {
            Ok(())
        }
        #[allow(clippy::panic)]
        fn close(&self, _s: RunSummary) -> Result<(), GovernanceError> {
            self.closes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            panic!("sink close panic (test)");
        }
    }

    #[test]
    fn panicking_sink_is_contained_and_later_sinks_still_close() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let _g = lock_tests();
        let _reset = ResetGuard::new();
        let panic_closes = Arc::new(AtomicUsize::new(0));
        let after_closes = Arc::new(AtomicUsize::new(0));
        register_sink(Box::new(CountingSink { closes: Arc::new(AtomicUsize::new(0)) }));
        register_sink(Box::new(PanicSink { closes: Arc::clone(&panic_closes) }));
        register_sink(Box::new(CountingSink { closes: Arc::clone(&after_closes) }));
        assert_eq!(emit_diagnostic(&diag(Severity::Andon, 1)), Ok(()));
        let first = close_channel().unwrap();
        assert_eq!(panic_closes.load(Ordering::SeqCst), 1);
        assert_eq!(after_closes.load(Ordering::SeqCst), 1, "sink after the panicker must close");
        assert_eq!(first.failed_sinks, vec![1], "panicking sink recorded by index");
        assert_eq!(first.sink_errors, 1);
        assert_eq!(first.andon_count, 1);
        let second = close_channel().unwrap();
        assert_eq!(second.failed_sinks, vec![1]);
        assert_eq!(second.run_id, first.run_id);
        assert_eq!(panic_closes.load(Ordering::SeqCst), 1, "second close must not re-close");
        assert_eq!(after_closes.load(Ordering::SeqCst), 1, "close-once holds");
        reset_global();
    }

    /// Sink whose `close` records the summary a reentrant `close_channel` returns.
    #[test]
    fn reentrant_close_returns_in_progress_run_not_previous() {
        let _g = lock_tests();
        let _reset = ResetGuard::new();
        // Previous run leaves a last_summary with run-A.
        set_run_id("run-A".to_string());
        register_sink(Box::new(CountingSink {
            closes: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }));
        let a = close_channel().unwrap();
        assert_eq!(a.run_id, "run-A");
        // New run B with a reentrant sink.
        set_run_id("run-B".to_string());
        let seen = Arc::new(Mutex::new(None));
        register_sink(Box::new(ReentrantSink { seen: Arc::clone(&seen) }));
        assert_eq!(emit_diagnostic(&diag(Severity::Andon, 1)), Ok(()));
        let b = close_channel().unwrap();
        assert_eq!(b.run_id, "run-B");
        let snap = seen.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap();
        assert_eq!(snap.run_id, "run-B", "reentrant close must see the in-progress run");
        assert_eq!(snap.andon_count, 1);
        reset_global();
    }

    /// Sink whose `close` parks until released, signalling when it has entered close.
    struct GateSink {
        entered: Mutex<std::sync::mpsc::Sender<()>>,
        release: Mutex<std::sync::mpsc::Receiver<()>>,
        closes: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl DiagnosticSink for GateSink {
        fn emit(&self, _d: Diagnostic) -> Result<(), GovernanceError> {
            Ok(())
        }
        fn close(&self, _s: RunSummary) -> Result<(), GovernanceError> {
            self.closes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let _ = self.entered.lock().unwrap_or_else(|e| e.into_inner()).send(());
            let _ = self
                .release
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .recv_timeout(std::time::Duration::from_secs(10));
            Ok(())
        }
    }

    #[test]
    fn register_sink_from_other_thread_mid_close_defers_reopen() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let _g = lock_tests();
        let _reset = ResetGuard::new();
        let closes = Arc::new(AtomicUsize::new(0));
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        register_sink(Box::new(GateSink {
            entered: Mutex::new(entered_tx),
            release: Mutex::new(release_rx),
            closes: Arc::clone(&closes),
        }));
        let worker = std::thread::spawn(|| close_channel().is_ok());
        let entered = entered_rx.recv_timeout(std::time::Duration::from_secs(10));
        assert_eq!(entered, Ok(()), "sink never entered close");
        // Mid-close, another thread registers a sink: must NOT clear `closed`.
        register_sink(Box::new(CountingSink { closes: Arc::new(AtomicUsize::new(0)) }));
        assert_eq!(
            emit_diagnostic(&diag(Severity::Info, 1)),
            Err(ChannelError::Closed),
            "closed flag must survive mid-close register_sink"
        );
        let _ = release_tx.send(());
        assert_eq!(worker.join().ok(), Some(true));
        assert_eq!(closes.load(Ordering::SeqCst), 1, "gate sink closed exactly once");
        // Deferred reopen applied once the close finished.
        assert_eq!(emit_diagnostic(&diag(Severity::Info, 2)), Ok(()));
        reset_global();
    }

    #[test]
    fn try_set_run_id_reports_refusal() {
        let _g = lock_tests();
        assert!(try_set_run_id(String::new()).is_err());
        assert!(try_set_run_id("x".repeat(MAX_RUN_ID_BYTES + 1)).is_err());
    }
}
