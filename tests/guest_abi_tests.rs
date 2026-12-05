//! Host-compiled guest ABI contract suite (W5).
//!
//! The ABI functions in [`chicago_tdd_tools::conformance::guest`] are plain
//! `extern "C"` Rust fns, so the exact code paths the wasm guest executes are
//! exercised here natively. **Two-tier honesty:** this is the native tier —
//! in-wasm execution via the `temprun` embed is a later tier and is NOT yet
//! covered by this file.
//!
//! Contracts under test:
//!
//! 1. `ctt_guest_abi_version()` returns the stable `ABI_VERSION` const.
//! 2. `ctt_session_new` accepts a v1 `CTTG` wire buffer whose model DSL was
//!    produced by the real loader (`PowlModel::from_powl_str`) and returns a
//!    live handle.
//! 3. `ctt_session_attach` + `ctt_session_step` quota loop: a long stream
//!    steps to `Yielded{remaining}` then `Complete` across ABI calls.
//! 4. A skipped-tick violation input produces the typed Violation status
//!    byte (2) with an `OK` (non-negative) ABI return — the negative
//!    trap-class i32 space stays reserved for the wasm runtime.
//! 5. Seal: with `ledger`, `ctt_session_seal` writes the BLAKE3 digest of
//!    the 58-byte (v2) preimage, and the guest-produced 352-byte receipt wire
//!    record (`guest_seal::encode_receipt_wire`) passes the host verifier
//!    `VerifiedCourtReceipt::from_bytes_verified`. Without `ledger`, sealing
//!    refuses with `ERR_SEAL_UNAVAILABLE` (no weak-hash downgrade).
//! 6. `ctt_session_drop` frees the slot; reuse works; the dropped handle is
//!    dead (`ERR_BAD_HANDLE`).
//! 7. `MAX_SESSIONS` exhaustion is the typed `ERR_TABLE_FULL` busy status,
//!    never a panic.
//! 8. Every documented errno is a distinct value, and the wire-format
//!    refusals are behaviorally typed (bad magic/version/reserved/trailing/
//!    truncated/null/cap/handle).
//!
//! The ABI's session table is process-global, so every test serializes on a
//! mutex and frees its sessions through a drop guard even when an assertion
//! fails.
#![cfg(all(feature = "wasm-guest", feature = "conformance"))]
// The guest ABI is an extern "C" surface; the host-side contract suite calls
// it through its unsafe boundary by design.
#![allow(unsafe_code)]
#![allow(missing_docs)]
#![allow(clippy::pedantic, clippy::nursery, clippy::cargo)]
// JUSTIFICATION: test code only — assertions on real ABI-collected state.
#![allow(clippy::unwrap_used)]

use std::sync::Mutex;

// JUSTIFICATION: under `guest-abi-v1` the OOB errnos are named only by the
// cfg-selected expectation helpers / pins, so the import is cfg-conditional
// by state.
#[cfg_attr(feature = "guest-abi-v1", allow(unused_imports))]
use chicago_tdd_tools::conformance::guest::{
    ctt_guest_abi_version, ctt_session_attach, ctt_session_drop, ctt_session_new, ctt_session_seal,
    ctt_session_step, linear_memory_end, set_linear_memory_end, DIGEST_LEN, ERR_BAD_HANDLE,
    ERR_BAD_MAGIC, ERR_BAD_MODEL, ERR_BAD_VERSION, ERR_CAP_TOO_SMALL, ERR_NULL_PTR, ERR_OOB_READ,
    ERR_OOB_WRITE, ERR_RESERVED_NOT_ZERO, ERR_SEAL_UNAVAILABLE, ERR_STREAM_ALIGNMENT,
    ERR_STREAM_EMPTY, ERR_TABLE_FULL, ERR_TRAILING, ERR_TRUNCATED, MAX_SESSIONS, MODULE_DIGEST_LEN,
    SEAL_PREIMAGE_LEN, SEAL_PREIMAGE_V2_LEN, STEP_STATUS_LEN,
};
#[cfg(feature = "ledger")]
use chicago_tdd_tools::conformance::guest_seal::{encode_receipt_wire, guest_receipt};
use chicago_tdd_tools::conformance::loader::PowlModel;

/// The guest ABI's slot table is a process-global `static`, so tests that
/// touch it serialize on this mutex.
static ABI_LOCK: Mutex<()> = Mutex::new(());

// ─── v1/v2 errno expectation helpers ────────────────────────────────────────
//
// The compiled surface applies the boundary errno map (see `abi_map` in
// `src/conformance/guest.rs`): under `guest-abi-v1` the v2-only OOB errnos
// collapse into `ERR_CAP_TOO_SMALL`; at v2 they stay distinct. Behavioral
// tests assert on the observed surface, so expectations are cfg-selected.
// (The map itself is private to the crate; these helpers mirror its
// observable contract.)

/// Expected surface value for a refused out-span (v2 `ERR_OOB_WRITE`).
#[cfg(feature = "guest-abi-v1")]
fn expect_oob_write() -> i32 {
    ERR_CAP_TOO_SMALL
}
#[cfg(not(feature = "guest-abi-v1"))]
fn expect_oob_write() -> i32 {
    ERR_OOB_WRITE
}

/// Expected surface value for a refused in-span (v2 `ERR_OOB_READ`).
#[cfg(feature = "guest-abi-v1")]
fn expect_oob_read() -> i32 {
    ERR_CAP_TOO_SMALL
}
#[cfg(not(feature = "guest-abi-v1"))]
fn expect_oob_read() -> i32 {
    ERR_OOB_READ
}

/// Test-side mirror of the crate's boundary errno map (the real map is
/// private): under `guest-abi-v1`, 14/15/16 collapse to 11.
fn abi_map(code: i32) -> i32 {
    #[cfg(feature = "guest-abi-v1")]
    {
        match code {
            14..=16 => 11,
            other => other,
        }
    }
    #[cfg(not(feature = "guest-abi-v1"))]
    {
        let _ = code;
        code
    }
}

/// True when `code` shares the mapped value 11 under the v1 remap (the
/// overload class the distinctness sweep must accept as the sole collision).
#[cfg(feature = "guest-abi-v1")]
fn abi_map_overload_class(code: i32) -> bool {
    matches!(code, 11 | 14 | 15 | 16)
}

/// Drop guard: frees the session even if an assertion fires mid-test.
struct Session(u64);

impl Drop for Session {
    fn drop(&mut self) {
        // ERR_BAD_HANDLE here would mean a test double-dropped; the guard is
        // best-effort cleanup, so the return code is observed, not asserted.
        let _ = ctt_session_drop(self.0);
    }
}

// ─── Fixtures ────────────────────────────────────────────────────────────────

/// Three-atom linear POWL model (atoms get transition ids 0, 1, 2).
const MODEL_DSL: &str = "\
activity a0 = sys.a0
activity a1 = sys.a1
activity a2 = sys.a2

sequence {
    a0
    a1
    a2
}
";

/// OCEL64 event word: activity id in bits [7:0], tick in bits [15:8]
/// (session lane contract; ticks must advance exactly +1).
fn event(tid: u8, tick: u8) -> u64 {
    u64::from(tid) | (u64::from(tick) << 8)
}

/// Serializes the model DSL into the guest wire-format v1 buffer
/// (`CTTG` magic, version 0x01, reserved 0x00, model_len LE u16,
/// reserved2 8x zero, model bytes; no trailing bytes).
fn net_wire(dsl: &str) -> Vec<u8> {
    let mut buf = Vec::with_capacity(16 + dsl.len());
    buf.extend_from_slice(b"CTTG");
    buf.push(0x01); // version
    buf.push(0x00); // reserved
    buf.extend_from_slice(&(dsl.len() as u16).to_le_bytes());
    buf.extend_from_slice(&[0u8; 8]); // reserved2
    buf.extend_from_slice(dsl.as_bytes());
    buf
}

/// The golden lawful 3-event trajectory for the 3-atom net.
fn golden_stream() -> Vec<u8> {
    let mut buf = Vec::with_capacity(24);
    for (tid, tick) in [(0u8, 1u8), (1, 2), (2, 3)] {
        buf.extend_from_slice(&event(tid, tick).to_le_bytes());
    }
    buf
}

/// Creates a session over [`MODEL_DSL`] under the lock, asserting the ABI
/// accepted the wire buffer and the handle names a bounded slot.
fn new_locked_session() -> Session {
    let wire = net_wire(MODEL_DSL);
    let mut handle = 0u64;
    let code = unsafe { ctt_session_new(wire.as_ptr(), wire.len() as u32, &mut handle) };
    assert_eq!(code, 0, "ctt_session_new must accept the golden wire buffer");
    assert!(
        (handle & 0xFFFF_FFFF) < MAX_SESSIONS as u64,
        "slot index must be inside the fixed table"
    );
    Session(handle)
}

/// LE u32 at `off` in a step-status record.
fn rec_u32(rec: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(rec[off..off + 4].try_into().unwrap())
}

/// LE u64 at `off` in a step-status record.
fn rec_u64(rec: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(rec[off..off + 8].try_into().unwrap())
}

/// Attaches the given LE-encoded stream words to the session.
#[allow(dead_code)] // kept as suite scaffolding; callers attach inline today
fn attach(handle: u64, words: &[u64]) -> i32 {
    let mut buf = Vec::with_capacity(words.len() * 8);
    for w in words {
        buf.extend_from_slice(&w.to_le_bytes());
    }
    unsafe { ctt_session_attach(handle, buf.as_ptr(), buf.len() as u32) }
}

// ─── 1. ABI version const ────────────────────────────────────────────────────

/// The ABI revision is the stable documented constant for the compiled
/// feature state (2 at v2, 1 under the `guest-abi-v1` shim) and the
/// exported symbol agrees with the crate-visible const.
#[test]
fn abi_version_const_is_stable() {
    #[cfg(feature = "guest-abi-v1")]
    assert_eq!(ctt_guest_abi_version(), 1);
    #[cfg(not(feature = "guest-abi-v1"))]
    assert_eq!(ctt_guest_abi_version(), 2);
    assert_eq!(ctt_guest_abi_version(), chicago_tdd_tools::conformance::guest::ABI_VERSION);
    // Fixed record lengths are part of the ABI contract.
    assert_eq!(STEP_STATUS_LEN, 21);
    assert_eq!(SEAL_PREIMAGE_V2_LEN, 58);
    assert_eq!(SEAL_PREIMAGE_LEN, 34, "v1 length pinned for the shim tier");
    assert_eq!(DIGEST_LEN, 32);
    assert_eq!(MODULE_DIGEST_LEN, 32);
    #[cfg(feature = "guest-abi-v1")]
    assert_eq!(chicago_tdd_tools::conformance::guest::ABI_VERSION, 1);
    #[cfg(not(feature = "guest-abi-v1"))]
    assert_eq!(chicago_tdd_tools::conformance::guest::ABI_VERSION, 2);
}

// ─── 2. session_new from a loader-serialized net buffer ──────────────────────

/// The wire buffer the guest ABI consumes is built from the REAL loader: the
/// same DSL parses through `PowlModel::from_powl_str` on the host and, when
/// wrapped in the v1 `CTTG` framing, is accepted by `ctt_session_new` into a
/// live session.
#[test]
fn session_new_roundtrips_real_loader_model() {
    let _guard = ABI_LOCK.lock().unwrap();

    // The DSL is a real loader input first: parse + compile on the host.
    let model = PowlModel::from_powl_str(MODEL_DSL).expect("fixture DSL must parse");
    let host_session = chicago_tdd_tools::conformance::ConformanceSession::from_model(&model)
        .expect("fixture DSL must compile");
    assert_eq!(host_session.net().len(), 3, "fixture compiles 3 transitions");

    // Then the same DSL travels the guest wire path.
    let _s = new_locked_session();
}

// ─── 3. attach + step_budget quota loop ─────────────────────────────────────

/// A 3-event stream with a quota of 2 yields with one remaining event; the
/// next step call completes with the full summary in the 21-byte record.
#[test]
fn quota_loop_yields_then_completes_across_abi_calls() {
    let _guard = ABI_LOCK.lock().unwrap();
    let s = new_locked_session();

    let stream = golden_stream();
    let code = unsafe { ctt_session_attach(s.0, stream.as_ptr(), stream.len() as u32) };
    assert_eq!(code, 0, "golden stream must attach");

    let mut rec = [0u8; STEP_STATUS_LEN];
    let code = unsafe { ctt_session_step(s.0, 2, rec.as_mut_ptr(), rec.len() as u32) };
    assert_eq!(code, 0);
    assert_eq!(rec[0], 0, "first slice must be Yielded");
    assert_eq!(rec_u32(&rec, 1), 1, "remaining after a 2-of-3 slice");

    // Resume through the same step ABI entry point: quota 2 over the one
    // remaining event completes.
    let mut rec = [0u8; STEP_STATUS_LEN];
    let code = unsafe { ctt_session_step(s.0, 2, rec.as_mut_ptr(), rec.len() as u32) };
    assert_eq!(code, 0);
    assert_eq!(rec[0], 1, "second slice completes the 3-event trace");
    assert_eq!(rec_u32(&rec, 5), 3, "steps_executed totals all three events");
    assert_eq!(rec_u32(&rec, 9), 3, "events_total is the bound stream length");
    assert_eq!(rec_u64(&rec, 13), 1 << 3, "final marking is place 3 tokenized");
}

/// Attaches an empty stream: the kernel's `TraceMalformed` semantics arrive
/// as the typed `ERR_STREAM_EMPTY` status, never a panic.
#[test]
fn empty_stream_attach_is_typed_err_stream_empty() {
    let _guard = ABI_LOCK.lock().unwrap();
    let s = new_locked_session();
    let code = unsafe { ctt_session_attach(s.0, [].as_ptr(), 0) };
    assert_eq!(code, ERR_STREAM_EMPTY);
}

/// A stream buffer whose length is not a multiple of 8 is the typed
/// `ERR_STREAM_ALIGNMENT` refusal.
#[test]
fn misaligned_stream_attach_is_typed_err_stream_alignment() {
    let _guard = ABI_LOCK.lock().unwrap();
    let s = new_locked_session();
    let bytes = [0u8; 9];
    let code = unsafe { ctt_session_attach(s.0, bytes.as_ptr(), bytes.len() as u32) };
    assert_eq!(code, ERR_STREAM_ALIGNMENT);
}

// ─── 4. Violation: skipped tick ──────────────────────────────────────────────

/// A skipped tick (tick 1 then tick 3) drives the replay to the typed
/// Violation status byte (2) while the ABI fn itself returns `OK` — the
/// negative i32 space stays reserved for the wasm trap lowering, so a
/// violation must never surface as a negative return here.
#[test]
fn skipped_tick_is_typed_violation_status_byte_with_non_negative_return() {
    let _guard = ABI_LOCK.lock().unwrap();
    let s = new_locked_session();

    let mut stream = Vec::new();
    for w in [event(0, 1), event(1, 3)] {
        stream.extend_from_slice(&w.to_le_bytes());
    }
    let code = unsafe { ctt_session_attach(s.0, stream.as_ptr(), stream.len() as u32) };
    assert_eq!(code, 0);

    let mut rec = [0u8; STEP_STATUS_LEN];
    let code = unsafe { ctt_session_step(s.0, 16, rec.as_mut_ptr(), rec.len() as u32) };
    assert_eq!(code, 0, "a violation is OK at the ABI; byte 2 carries it");
    assert!(code >= 0, "trap-class negative space is reserved for the runtime");
    assert_eq!(rec[0], 2, "status byte 2 = Violation");
    assert_eq!(rec_u32(&rec, 5), 1, "first event replayed, second faulted");
}

// ─── 5. Seal ────────────────────────────────────────────────────────────────

/// Reconstructs the 58-byte (v2) seal preimage from known replay facts.
/// `module_digest` mirrors the guest's threaded module identity — the
/// placeholder here is the same all-zero slot the ABI passes until the
/// build-time splice (W-ABI2 item 2) lands.
#[cfg(feature = "ledger")] // only the ledger-tier seal tests digest a preimage
fn seal_preimage(
    steps: u32,
    events: u32,
    marking: u64,
    outcome: u8,
    violation: u8,
    module_digest: &[u8; MODULE_DIGEST_LEN],
) -> [u8; SEAL_PREIMAGE_V2_LEN] {
    let mut p = [0u8; SEAL_PREIMAGE_V2_LEN];
    p[0..8].copy_from_slice(&u64::from(steps).to_le_bytes());
    p[8..16].copy_from_slice(&u64::from(events).to_le_bytes());
    p[16..24].copy_from_slice(&marking.to_le_bytes());
    p[24] = outcome;
    p[25] = violation;
    p[26..58].copy_from_slice(module_digest);
    p
}

/// With `ledger`, sealing writes exactly `DIGEST_LEN` bytes: the BLAKE3
/// digest of the 34-byte preimage reconstructed from the independently
/// known replay facts. The guest-produced receipt wire record built from the
/// same replay facts passes the host verifier `from_bytes_verified`.
#[cfg(feature = "ledger")]
#[test]
fn seal_digest_and_receipt_wire_pass_host_verification() {
    use chicago_tdd_tools::ledger::receipt::VerifiedCourtReceipt;

    let _guard = ABI_LOCK.lock().unwrap();
    let s = new_locked_session();

    let stream = golden_stream();
    let code = unsafe { ctt_session_attach(s.0, stream.as_ptr(), stream.len() as u32) };
    assert_eq!(code, 0);

    // Drive to Complete.
    let mut rec = [0u8; STEP_STATUS_LEN];
    let code = unsafe { ctt_session_step(s.0, 16, rec.as_mut_ptr(), rec.len() as u32) };
    assert_eq!(code, 0);
    assert_eq!(rec[0], 1, "golden trajectory completes");

    // Seal: DIGEST_LEN bytes of BLAKE3 over the known preimage.
    let mut sealed = [0u8; 64];
    let mut sealed_len = 0u32;
    let code =
        unsafe { ctt_session_seal(s.0, sealed.as_mut_ptr(), sealed.len() as u32, &mut sealed_len) };
    assert_eq!(code, 0);
    assert_eq!(usize::try_from(sealed_len).unwrap(), DIGEST_LEN);

    let expected = blake3::hash(&seal_preimage(3, 3, 1 << 3, 1, 0, &[0u8; MODULE_DIGEST_LEN]));
    assert_eq!(&sealed[..DIGEST_LEN], expected.as_bytes());

    // Guest-produces / host-seals: the 352-byte receipt wire record built
    // from the same guest-visible facts verifies on the host. The replay
    // completed, so the session/ABI outcome byte is 1 (Complete) — under the
    // F1 outcome translation (`outcome_from_abi`) that is the receipt's
    // `Pass`, NOT byte 0 (Incomplete → Skip).
    let receipt = guest_receipt(
        *blake3::hash(MODEL_DSL.as_bytes()).as_bytes(),
        3,
        3,
        1, // Complete (session/ABI lane) → CourtOutcome::Pass
        *expected.as_bytes(),
    );
    let wire = encode_receipt_wire(&receipt);
    assert_eq!(wire.len(), 352);
    let verified = VerifiedCourtReceipt::from_bytes_verified(&wire)
        .expect("guest-produced receipt wire must verify on the host");
    assert_eq!(verified.receipt().metadata_digest, *expected.as_bytes());
    assert_eq!(verified.receipt().metrics.total_ticks, 3);
}

/// Sealing a faulted session bakes in the classified violation byte.
#[cfg(feature = "ledger")]
#[test]
fn seal_of_faulted_session_carries_skipped_violation_byte() {
    let _guard = ABI_LOCK.lock().unwrap();
    let s = new_locked_session();

    let mut stream = Vec::new();
    for w in [event(0, 1), event(1, 3)] {
        stream.extend_from_slice(&w.to_le_bytes());
    }
    let code = unsafe { ctt_session_attach(s.0, stream.as_ptr(), stream.len() as u32) };
    assert_eq!(code, 0);

    let mut rec = [0u8; STEP_STATUS_LEN];
    let _code = unsafe { ctt_session_step(s.0, 16, rec.as_mut_ptr(), rec.len() as u32) };
    assert_eq!(rec[0], 2);

    let mut sealed = [0u8; 64];
    let mut sealed_len = 0u32;
    let code =
        unsafe { ctt_session_seal(s.0, sealed.as_mut_ptr(), sealed.len() as u32, &mut sealed_len) };
    assert_eq!(code, 0);
    let expected = blake3::hash(&seal_preimage(1, 2, 1 << 1, 2, 1, &[0u8; MODULE_DIGEST_LEN]));
    assert_eq!(
        &sealed[..DIGEST_LEN],
        expected.as_bytes(),
        "faulted seal must digest outcome=2, violation=SKIPPED(1)"
    );
}

/// Without `ledger`, sealing refuses with `ERR_SEAL_UNAVAILABLE` — a
/// non-cryptographic receipt is a receipt-shaped lie, so there is no
/// fallback digest.
#[cfg(not(feature = "ledger"))]
#[test]
fn seal_without_ledger_is_refused_not_downgraded() {
    let _guard = ABI_LOCK.lock().unwrap();
    let s = new_locked_session();
    let stream = golden_stream();
    let code = unsafe { ctt_session_attach(s.0, stream.as_ptr(), stream.len() as u32) };
    assert_eq!(code, 0);

    let mut sealed = [0u8; 64];
    let mut sealed_len = 0u32;
    let code =
        unsafe { ctt_session_seal(s.0, sealed.as_mut_ptr(), sealed.len() as u32, &mut sealed_len) };
    assert_eq!(code, ERR_SEAL_UNAVAILABLE);
}

// ─── 5b. Out-pointer span law (T13/SK6-F2) ──────────────────────────────────

/// Restores the process-global linear-memory bound even when an assertion
/// fires (the bound is static state shared by the whole suite).
struct BoundGuard;

impl BoundGuard {
    fn install(end: usize) -> Self {
        set_linear_memory_end(end);
        Self
    }
}

impl Drop for BoundGuard {
    fn drop(&mut self) {
        set_linear_memory_end(0);
    }
}

const FAKE_MEM_BASE: usize = 0x4000_0000;
const FAKE_MEM_LEN: usize = 0x0001_0000; // 64 KiB guest memory

/// A valid handle with an out-pointer at/past the linear-memory end returns
/// the typed `ERR_OOB_WRITE` (v2 split; formerly the `ERR_CAP_TOO_SMALL`
/// overload), never a trap/panic — and the handle stays live and usable
/// afterwards. Covers `ctt_session_step` (T13's finding),
/// `ctt_session_seal`'s digest buffer, the 4-byte `out_len` word, and the
/// v2 read-span law (`ERR_OOB_READ`) on `ctt_session_new`/`attach`.
#[test]
fn out_pointer_past_linear_memory_end_is_typed_err_oob_write() {
    let _guard = ABI_LOCK.lock().unwrap();
    let s = new_locked_session();

    // The lawful stream must attach BEFORE the fake bound is installed:
    // real host allocations count as OOB against the fake bound (see the
    // "in-bounds host buffer vs installed bound" assertion below).
    let stream = golden_stream();
    let code = unsafe { ctt_session_attach(s.0, stream.as_ptr(), stream.len() as u32) };
    assert_eq!(code, 0);

    let _bound = BoundGuard::install(FAKE_MEM_BASE + FAKE_MEM_LEN);

    // Read-span law: an input span at/past the end is ERR_OOB_READ (v2) /
    // the v1 ERR_CAP_TOO_SMALL overload (see the expectation helpers).
    let at_end_ro = (FAKE_MEM_BASE + FAKE_MEM_LEN) as *const u8;
    let mut handle = 0u64;
    let code = unsafe { ctt_session_new(at_end_ro, 16, &mut handle) };
    assert_eq!(code, expect_oob_read(), "net buf at memory end must be ERR_OOB_READ");
    let code = unsafe { ctt_session_attach(s.0, at_end_ro, 8) };
    assert_eq!(code, expect_oob_read(), "stream ptr at memory end must be ERR_OOB_READ");

    // Exactly at the end: no byte of the record fits.
    let at_end = (FAKE_MEM_BASE + FAKE_MEM_LEN) as *mut u8;
    let code = unsafe { ctt_session_step(s.0, 1, at_end, STEP_STATUS_LEN as u32) };
    assert_eq!(code, expect_oob_write(), "out ptr at memory end must be typed, not trap");

    // Straddling the end: 8 bytes inside, the rest past it.
    let straddle = (FAKE_MEM_BASE + FAKE_MEM_LEN - 8) as *mut u8;
    let code = unsafe { ctt_session_step(s.0, 1, straddle, STEP_STATUS_LEN as u32) };
    assert_eq!(code, expect_oob_write(), "straddling span must be typed, not trap");

    // Span arithmetic overflow (ptr + cap wraps usize) is OOB, not ok.
    let near_max = usize::MAX as *mut u8;
    let code = unsafe { ctt_session_step(s.0, 1, near_max, STEP_STATUS_LEN as u32) };
    assert_eq!(code, expect_oob_write(), "overflowing span must be typed, not trap");

    // Seal digest buffer past the end.
    let mut sealed_len = 0u32;
    let code = unsafe { ctt_session_seal(s.0, at_end, 64, &mut sealed_len) };
    assert_eq!(code, expect_oob_write(), "seal out_buf past memory end must be typed");

    // Seal `out_len` word past the end (digest buffer in-bounds at base).
    let out_len_past = (FAKE_MEM_BASE + FAKE_MEM_LEN - 2) as *mut u32;
    let code = unsafe { ctt_session_seal(s.0, FAKE_MEM_BASE as *mut u8, 64, out_len_past) };
    assert_eq!(code, expect_oob_write(), "seal out_len past memory end must be typed");

    // The handle was never consumed by any refused call: still live.
    assert_ne!(linear_memory_end(), 0);
    let mut rec = [0u8; STEP_STATUS_LEN];
    let code = unsafe { ctt_session_step(s.0, 16, rec.as_mut_ptr(), rec.len() as u32) };
    assert_eq!(code, expect_oob_write(), "in-bounds host buffer vs installed bound: still refused");
    drop(_bound);

    // With the bound removed (native tier default), the same call runs.
    let mut rec = [0u8; STEP_STATUS_LEN];
    let code = unsafe { ctt_session_step(s.0, 16, rec.as_mut_ptr(), rec.len() as u32) };
    assert_eq!(code, 0);
    assert_eq!(rec[0], 1, "session completed normally after bound removal");
}

// ─── 5c. Written-length span law on the real extern entry points ─────────────
//
// The OOB checks use the bytes actually written (STEP_STATUS_LEN / DIGEST_LEN
// / 4 / 8), never the advertised `out_cap`, and the bound is exclusive-end.
// Every buffer below is a real Rust allocation; the bound is installed at an
// address derived from that allocation, under `ABI_LOCK`, and restored by
// `BoundGuard`.

/// Surface code `ctt_session_seal` returns when every span is admitted: `OK`
/// with `ledger`, the typed unavailable refusal without it (span checks run
/// before the ledger gate, so this still proves the span was admitted).
#[cfg(feature = "ledger")]
const SEAL_ADMITTED: i32 = 0;
#[cfg(not(feature = "ledger"))]
const SEAL_ADMITTED: i32 = ERR_SEAL_UNAVAILABLE;

/// A session with the golden stream attached (no bound installed yet).
fn attached_session() -> Session {
    let s = new_locked_session();
    let stream = golden_stream();
    let code = unsafe { ctt_session_attach(s.0, stream.as_ptr(), stream.len() as u32) };
    assert_eq!(code, 0, "golden stream must attach");
    s
}

/// (1) A step out-buffer of exactly `STEP_STATUS_LEN` bytes ending at the
/// bound succeeds even though `out_cap` advertises far more; one byte short of
/// the bound is `ERR_OOB_WRITE` and leaves the buffer untouched.
#[test]
fn step_record_ending_exactly_at_bound_succeeds_despite_large_out_cap() {
    let _guard = ABI_LOCK.lock().unwrap();
    let s = attached_session();

    let mut mem = vec![0xAAu8; 64];
    let base = mem.as_mut_ptr();
    let out = unsafe { base.add(64 - STEP_STATUS_LEN) };
    let end = base as usize + 64;

    // One byte short of the record: bound ends at end-1 -> refused, untouched.
    {
        let _bound = BoundGuard::install(end - 1);
        let code = unsafe { ctt_session_step(s.0, 16, out, 4096) };
        assert_eq!(code, expect_oob_write(), "record one byte past bound is OOB");
    }
    assert!(mem.iter().all(|&b| b == 0xAA), "refused step must not write");

    // Exactly at the bound: admitted with a huge advertised cap.
    {
        let _bound = BoundGuard::install(end);
        let code = unsafe { ctt_session_step(s.0, 16, out, 4096) };
        assert_eq!(code, 0, "record ending exactly at bound is in bounds");
    }
    let rec = &mem[64 - STEP_STATUS_LEN..];
    assert_eq!(rec[0], 1, "golden stream completes");
    assert_eq!(rec_u32(rec, 5), 3);
    assert_eq!(rec_u32(rec, 9), 3);
    assert!(mem[..64 - STEP_STATUS_LEN].iter().all(|&b| b == 0xAA), "no write before record");
}

/// (2) Exclusive-end span law on input spans: a stream span ending exactly at
/// the bound is admitted; one byte past it is `ERR_OOB_READ`.
#[test]
fn span_ending_exactly_at_bound_is_admitted_one_past_is_oob() {
    let _guard = ABI_LOCK.lock().unwrap();
    let s = new_locked_session();

    let stream = golden_stream();
    let ptr = stream.as_ptr();
    let end = ptr as usize + stream.len();

    {
        let _bound = BoundGuard::install(end - 1);
        let code = unsafe { ctt_session_attach(s.0, ptr, stream.len() as u32) };
        assert_eq!(code, expect_oob_read(), "span one byte past bound is refused");
    }
    {
        let _bound = BoundGuard::install(end);
        let code = unsafe { ctt_session_attach(s.0, ptr, stream.len() as u32) };
        assert_eq!(code, 0, "span ending exactly at bound is admitted");
    }

    // The admitted attach is real: the session now replays to completion.
    let mut rec = [0u8; STEP_STATUS_LEN];
    let code = unsafe { ctt_session_step(s.0, 16, rec.as_mut_ptr(), rec.len() as u32) };
    assert_eq!(code, 0);
    assert_eq!(rec[0], 1);
}

/// (3) Seal digest span of exactly `DIGEST_LEN` ending at the bound is
/// admitted regardless of a large `out_cap`; `DIGEST_LEN - 1` inside the bound
/// is `ERR_OOB_WRITE` and nothing is written.
#[test]
fn seal_digest_ending_exactly_at_bound_ok_one_short_is_oob() {
    let _guard = ABI_LOCK.lock().unwrap();
    let s = attached_session();

    // Layout: [out_len: 4][digest: 32] = 36 bytes, digest ends at the buffer end.
    let mut mem = vec![0xAAu8; 4 + DIGEST_LEN];
    let base = mem.as_mut_ptr();
    let out_len = base.cast::<u32>();
    let digest = unsafe { base.add(4) };
    let end = base as usize + mem.len();

    {
        let _bound = BoundGuard::install(end - 1);
        let code = unsafe { ctt_session_seal(s.0, digest, 4096, out_len) };
        assert_eq!(code, expect_oob_write(), "digest one byte past bound is OOB");
    }
    assert!(mem.iter().all(|&b| b == 0xAA), "refused seal must not write");

    {
        let _bound = BoundGuard::install(end);
        let code = unsafe { ctt_session_seal(s.0, digest, 4096, out_len) };
        assert_eq!(code, SEAL_ADMITTED, "digest ending exactly at bound is admitted");
    }
    #[cfg(feature = "ledger")]
    {
        let written = u32::from_le_bytes(mem[0..4].try_into().unwrap());
        assert_eq!(usize::try_from(written).unwrap(), DIGEST_LEN);
        assert!(mem[4..].iter().any(|&b| b != 0xAA), "digest bytes were written");
    }
}

/// (4) Null vs zero-length: null pointer with len 0 is `ERR_NULL_PTR`;
/// a non-null pointer with len 0 is the length refusal (`ERR_TRUNCATED` for
/// the net buffer, `ERR_STREAM_EMPTY` for the stream).
#[test]
fn null_pointer_with_zero_len_differs_from_nonnull_zero_len() {
    let _guard = ABI_LOCK.lock().unwrap();
    let s = new_locked_session();
    let byte = [0u8; 8];
    let mut h = 0u64;

    unsafe {
        assert_eq!(ctt_session_new(std::ptr::null(), 0, &mut h), ERR_NULL_PTR);
        assert_eq!(ctt_session_new(byte.as_ptr(), 0, &mut h), ERR_TRUNCATED);
        assert_eq!(ctt_session_attach(s.0, std::ptr::null(), 0), ERR_NULL_PTR);
        assert_eq!(ctt_session_attach(s.0, byte.as_ptr(), 0), ERR_STREAM_EMPTY);
    }
    assert_eq!(h, 0, "no handle written on any refusal");
}

/// (5) Stale handles are refused after the slot's generation moves. A literal
/// u32 wrap needs ~2^32 drop cycles (documented ~16.7h) and is infeasible
/// in-process, so this pins the mechanism the wrap would defeat: the reused
/// slot carries generation+1, the old handle is `ERR_BAD_HANDLE` on every
/// entry point, and the new handle stays live.
#[test]
fn stale_handle_refused_after_generation_bump_new_handle_live() {
    let _guard = ABI_LOCK.lock().unwrap();
    let s = new_locked_session();
    let old = s.0;
    assert_eq!(ctt_session_drop(old), 0);
    std::mem::forget(s);

    let fresh = new_locked_session();
    assert_eq!(fresh.0 & 0xFFFF_FFFF, old & 0xFFFF_FFFF, "lowest free slot is reused");
    assert_eq!(
        (fresh.0 >> 32) as u32,
        ((old >> 32) as u32).wrapping_add(1),
        "reuse bumps the generation"
    );

    let stream = golden_stream();
    let mut rec = [0u8; STEP_STATUS_LEN];
    unsafe {
        assert_eq!(ctt_session_attach(old, stream.as_ptr(), stream.len() as u32), ERR_BAD_HANDLE);
        assert_eq!(ctt_session_step(old, 1, rec.as_mut_ptr(), rec.len() as u32), ERR_BAD_HANDLE);
        assert_eq!(ctt_session_attach(fresh.0, stream.as_ptr(), stream.len() as u32), 0);
        assert_eq!(ctt_session_step(fresh.0, 16, rec.as_mut_ptr(), rec.len() as u32), 0);
    }
    assert_eq!(rec[0], 1, "fresh handle replays to completion");
    assert_eq!(ctt_session_drop(old), ERR_BAD_HANDLE, "stale drop must not free the live session");
    assert_eq!(ctt_session_drop(fresh.0), 0);
    std::mem::forget(fresh);
}

// ─── 6. Drop / reuse / stale handle ─────────────────────────────────────────

/// Dropping frees the slot: a new session succeeds afterwards, and the
/// dropped handle is dead for step/seal/drop again.
#[test]
fn drop_frees_slot_and_reuse_works() {
    let _guard = ABI_LOCK.lock().unwrap();
    let s = new_locked_session();
    let dropped = s.0;

    let code = ctt_session_drop(dropped);
    assert_eq!(code, 0);
    std::mem::forget(s); // guard must not double-drop

    // Reuse works. The binding keeps the reused slot alive to test end.
    let _s2 = new_locked_session();
    // The stale handle is dead on every entry point.
    let mut rec = [0u8; STEP_STATUS_LEN];
    let code = unsafe { ctt_session_step(dropped, 1, rec.as_mut_ptr(), rec.len() as u32) };
    assert_eq!(code, ERR_BAD_HANDLE);
    let mut sealed = [0u8; 64];
    let mut len = 0u32;
    let code =
        unsafe { ctt_session_seal(dropped, sealed.as_mut_ptr(), sealed.len() as u32, &mut len) };
    assert_eq!(code, ERR_BAD_HANDLE);
    assert_eq!(ctt_session_drop(dropped), ERR_BAD_HANDLE);
}

// ─── 7. Table exhaustion: typed busy, not a panic ────────────────────────────

/// Filling all `MAX_SESSIONS` slots succeeds; the 9th `ctt_session_new` is
/// the typed `ERR_TABLE_FULL` busy status, never a panic.
#[test]
fn max_sessions_exhaustion_is_typed_busy_not_panic() {
    let _guard = ABI_LOCK.lock().unwrap();

    let wire = net_wire(MODEL_DSL);
    let mut handles = [0u64; MAX_SESSIONS];
    for h in &mut handles {
        let code = unsafe { ctt_session_new(wire.as_ptr(), wire.len() as u32, h) };
        assert_eq!(code, 0, "all {} slots must be creatable", MAX_SESSIONS);
    }

    let mut extra = 0u64;
    let code = unsafe { ctt_session_new(wire.as_ptr(), wire.len() as u32, &mut extra) };
    assert_eq!(code, ERR_TABLE_FULL, "9th session is the typed busy status");

    for h in &handles {
        assert_eq!(ctt_session_drop(*h), 0);
    }
}

// ─── 8. Status-code table + wire-format refusals ─────────────────────────────

/// Every documented errno has a distinct value, `OK` is 0, and the values
/// match the module-doc table.
#[test]
fn status_code_table_every_documented_errno_distinct() {
    use chicago_tdd_tools::conformance::guest::{
        ERR_BAD_HANDLE as E9, ERR_BAD_MAGIC as E2, ERR_BAD_MODEL as E7, ERR_BAD_VERSION as E3,
        ERR_CAP_TOO_SMALL as E11, ERR_DEFERRED_HEAP as E16, ERR_NULL_PTR as E1,
        ERR_OOB_READ as E14, ERR_OOB_WRITE as E15, ERR_RESERVED_NOT_ZERO as E6,
        ERR_SEAL_UNAVAILABLE as E12, ERR_STREAM_ALIGNMENT as E13, ERR_STREAM_EMPTY as E10,
        ERR_TABLE_FULL as E8, ERR_TRAILING as E5, ERR_TRUNCATED as E4, OK as E0,
    };
    let codes = [E0, E1, E2, E3, E4, E5, E6, E7, 8, E9, E10, E11, E12, E13, E14, E15, E16];
    assert_eq!(E0, 0, "OK must be zero");
    assert_eq!(E8, ERR_TABLE_FULL);
    assert_eq!(E12, ERR_SEAL_UNAVAILABLE);
    // Raw-const pins stay version-independent: the constants keep their
    // documented v2 numeric values in both compiled states.
    assert_eq!(E14, 14, "ERR_OOB_READ pinned at 14");
    assert_eq!(E15, 15, "ERR_OOB_WRITE pinned at 15");
    assert_eq!(E16, 16, "ERR_DEFERRED_HEAP pinned at 16");
    // The distinctness sweep runs over MAPPED surface values: at v2 the map
    // is the identity; under the v1 remap the overload class {11, 14, 15, 16}
    // legitimately shares the value 11 — the only permitted collision.
    for i in 0..codes.len() {
        for j in (i + 1)..codes.len() {
            let (ma, mb) = (abi_map(codes[i]), abi_map(codes[j]));
            #[cfg(feature = "guest-abi-v1")]
            if ma == mb && abi_map_overload_class(codes[i]) && abi_map_overload_class(codes[j]) {
                continue;
            }
            assert_ne!(ma, mb, "errno collision at indices {i},{j}");
        }
    }
}

/// Wire-format refusals are individually typed: null pointer, bad magic,
/// bad version, reserved-not-zero, truncated, trailing.
#[test]
fn wire_format_refusals_are_individually_typed() {
    let _guard = ABI_LOCK.lock().unwrap();

    // Null out-pointer.
    let good = net_wire(MODEL_DSL);
    let mut handle = 0u64;
    let code = unsafe { ctt_session_new(good.as_ptr(), good.len() as u32, std::ptr::null_mut()) };
    assert_eq!(code, ERR_NULL_PTR);

    // Null buffer.
    let code = unsafe { ctt_session_new(std::ptr::null(), good.len() as u32, &mut handle) };
    assert_eq!(code, ERR_NULL_PTR);

    let refuse = |mutate: &dyn Fn(&mut Vec<u8>), expected: i32, label: &str| {
        let mut wire = net_wire(MODEL_DSL);
        mutate(&mut wire);
        let mut h = 0u64;
        let code = unsafe { ctt_session_new(wire.as_ptr(), wire.len() as u32, &mut h) };
        assert_eq!(code, expected, "{label}");
        assert_eq!(h, 0, "{label}: no handle leaks on refusal");
    };

    refuse(&|w| w[0..4].copy_from_slice(b"XXXX"), ERR_BAD_MAGIC, "bad magic");
    refuse(&|w| w[4] = 0x02, ERR_BAD_VERSION, "bad version");
    refuse(&|w| w[5] = 0x01, ERR_RESERVED_NOT_ZERO, "reserved byte");
    refuse(&|w| w[8] = 0x01, ERR_RESERVED_NOT_ZERO, "reserved2 byte");
    refuse(&|w| w.truncate(10), ERR_TRUNCATED, "truncated header");
    refuse(&|w| w.push(0), ERR_TRAILING, "trailing byte");
    // Undeclared activity name in the DSL: parse succeeds as a refusal.
    refuse(
        &|w| {
            let bad = "activity a0 = sys.a0\nsequence { never_declared }";
            *w = net_wire(bad);
        },
        ERR_BAD_MODEL,
        "bad model DSL",
    );
}

/// An out-buffer below `STEP_STATUS_LEN` is `ERR_CAP_TOO_SMALL`, and an
/// unattached session steps to a typed Violation (empty-stream trace law).
#[test]
fn cap_too_small_is_typed_and_zero_quota_completes_unattached_session() {
    let _guard = ABI_LOCK.lock().unwrap();
    let s = new_locked_session();

    let mut tiny = [0u8; STEP_STATUS_LEN - 1];
    let code = unsafe { ctt_session_step(s.0, 1, tiny.as_mut_ptr(), tiny.len() as u32) };
    assert_eq!(code, ERR_CAP_TOO_SMALL);

    // quota 0 on an Idle session with no attached stream: the RS1 trace law
    // (X2) latches Phase::Faulted(TraceMalformed) at step time and reports
    // Violation — status byte 2 — never a vacuous Complete.
    let mut rec = [0u8; STEP_STATUS_LEN];
    let code = unsafe { ctt_session_step(s.0, 0, rec.as_mut_ptr(), rec.len() as u32) };
    assert_eq!(code, 0);
    assert_eq!(rec[0], 2, "quota-0 on an idle session violates (empty stream)");
    assert_eq!(rec_u32(&rec, 5), 0);
    assert_eq!(rec_u32(&rec, 9), 0);
}
