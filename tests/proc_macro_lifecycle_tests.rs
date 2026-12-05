//! Lifecycle tests for `#[tdd_test]` and `#[fixture]`: the completion record
//! on the governance channel must reflect the body outcome (Ok -> passed,
//! Err/panic -> not passed). Real channel, real sink, no mocks.
//!
//! Macro-annotated helpers are `#[ignore = "invoked directly by single governance driver test"]`d so the harness does not run them
//! concurrently against the process-global channel; one driver test calls
//! them directly (they are ordinary fns) and drains the channel per scenario.
#![allow(unused_variables, unused_mut, unused_must_use, dead_code)]

use chicago_tdd_tools::core::governance::{
    close_channel, Diagnostic, DiagnosticSink, GovernanceError, RunSummary,
};
use chicago_tdd_tools::{fixture, tdd_test};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex};

/// Real sink collecting every diagnostic delivered at channel close.
struct CollectSink(Arc<Mutex<Vec<Diagnostic>>>);

impl DiagnosticSink for CollectSink {
    fn emit(&self, diagnostic: Diagnostic) -> Result<(), GovernanceError> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(diagnostic);
        Ok(())
    }
    fn close(&self, _summary: RunSummary) -> Result<(), GovernanceError> {
        Ok(())
    }
}

// ---- helpers under test -------------------------------------------------

#[tdd_test]
#[ignore = "invoked directly by single governance driver test"]
fn lc_ok_unit() {
    assert_eq!(1 + 1, 2);
}

#[tdd_test]
#[ignore = "invoked directly by single governance driver test"]
fn lc_ok_result() -> Result<(), String> {
    Ok(())
}

#[tdd_test]
#[ignore = "invoked directly by single governance driver test"]
fn lc_err_result() -> Result<(), String> {
    Err("boom".to_string())
}

#[tdd_test]
#[ignore = "invoked directly by single governance driver test"]
fn lc_question_mark() -> Result<(), std::num::ParseIntError> {
    let _n: u32 = "not-a-number".parse()?;
    Ok(())
}

#[tdd_test]
#[ignore = "invoked directly by single governance driver test"]
fn lc_early_return_ok() -> Result<(), String> {
    let n = 3;
    if n > 2 {
        return Ok(());
    }
    Err("unreachable".to_string())
}

#[tdd_test]
#[ignore = "invoked directly by single governance driver test"]
fn lc_early_return_err() -> Result<(), String> {
    let n = 3;
    if n > 2 {
        return Err("early".to_string());
    }
    Ok(())
}

#[tdd_test]
#[ignore = "invoked directly by single governance driver test"]
fn lc_early_return_unit() {
    let n = 3;
    if n > 2 {
        return;
    }
    assert_eq!(n, 99);
}

#[tdd_test]
#[ignore = "invoked directly by single governance driver test"]
fn lc_panics() {
    assert_eq!(1, 2, "deliberate");
}

#[tdd_test]
#[ignore = "invoked directly by single governance driver test"]
fn lc_impl_trait() -> impl std::process::Termination {}

#[fixture]
#[ignore = "invoked directly by single governance driver test"]
fn lc_fixture_ok() {
    let _ = &fixture;
}

#[fixture]
#[ignore = "invoked directly by single governance driver test"]
fn lc_fixture_err() -> Result<(), String> {
    let _ = &fixture;
    Err("fixture body failed".to_string())
}

#[fixture]
#[ignore = "invoked directly by single governance driver test"]
fn lc_fixture_panics() {
    let _ = &fixture;
    assert_eq!(1, 2, "deliberate");
}

#[tdd_test]
#[ignore = "invoked directly by single governance driver test"]
async fn lc_async_ok() {
    assert_eq!(2 + 2, 4);
}

#[tdd_test]
#[ignore = "invoked directly by single governance driver test"]
async fn lc_async_err() -> Result<(), String> {
    Err("async boom".to_string())
}

// ---- driver --------------------------------------------------------------

/// Run `f`, then drain the channel and return `(started, completed_passed)`
/// for the named test, where `completed_passed` is None if no completion
/// record exists.
fn observe<F: FnOnce()>(name: &str, f: F) -> (bool, Option<bool>) {
    // Drain anything stale so the sink sees only this scenario.
    close_channel().expect("drain channel");
    let seen = Arc::new(Mutex::new(Vec::new()));
    chicago_tdd_tools::core::governance::register_sink(Box::new(CollectSink(Arc::clone(&seen))));
    // The body may panic by design; the guard's Drop still records completion.
    let _ = catch_unwind(AssertUnwindSafe(f));
    close_channel().expect("close channel");

    let diags = seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let started_msg = format!("Test started: {name}");
    let completed_prefix = format!("Test completed: {name} ");
    let started = diags.iter().any(|d| d.message == started_msg);
    let completed = diags
        .iter()
        .find(|d| d.message.starts_with(&completed_prefix))
        .and_then(|d| d.context.get("passed").and_then(serde_json::Value::as_bool));
    drop(diags);
    (started, completed)
}

fn assert_recorded(name: &str, expect_passed: bool, f: impl FnOnce()) {
    let (started, completed) = observe(name, f);
    assert!(started, "{name}: no start record");
    assert_eq!(completed, Some(expect_passed), "{name}: wrong completion record");
}

#[test]
fn tdd_test_and_fixture_record_body_outcome_on_governance_channel() {
    assert_recorded("lc_ok_unit", true, lc_ok_unit);
    assert_recorded("lc_ok_result", true, || {
        let _ = lc_ok_result();
    });
    // Err-as-pass defect regression: Err must record NOT passed.
    assert_recorded("lc_err_result", false, || {
        let _ = lc_err_result();
    });
    assert_recorded("lc_question_mark", false, || {
        let _ = lc_question_mark();
    });
    assert_recorded("lc_early_return_ok", true, || {
        let _ = lc_early_return_ok();
    });
    assert_recorded("lc_early_return_err", false, || {
        let _ = lc_early_return_err();
    });
    assert_recorded("lc_early_return_unit", true, lc_early_return_unit);
    assert_recorded("lc_panics", false, lc_panics);
    assert_recorded("lc_impl_trait", true, || {
        let _ = lc_impl_trait();
    });

    assert_recorded("lc_fixture_ok", true, lc_fixture_ok);
    assert_recorded("lc_fixture_err", false, || {
        let _ = lc_fixture_err();
    });
    assert_recorded("lc_fixture_panics", false, lc_fixture_panics);

    assert_recorded("lc_async_ok", true, lc_async_ok);
    assert_recorded("lc_async_err", false, || {
        let _ = lc_async_err();
    });

    // The macro must not swallow the body's value (single driver: the channel
    // is process-global, so no second #[test] may touch it concurrently).
    let mut returned = None;
    assert_recorded("lc_err_result", false, || returned = Some(lc_err_result()));
    assert_eq!(returned, Some(Err("boom".to_string())));
}
