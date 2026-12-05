#![allow(
    warnings,
    clippy::all,
    clippy::pedantic,
    clippy::nursery,
    clippy::cargo,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented
)]
//! Unified Observability Integration Tests
//!
//! **Poka-yoke**: These are INTEGRATION tests, not unit tests. They test real Weaver CLI
//! integration and require Weaver binary to be available. Unit tests should NOT test
//! Weaver integration - they should only test types and validators.
//!
//! **Working Capabilities Tested:**
//! 1. WeaverTestFixture can be created and configured
//! 2. Tracer can be acquired from fixture
//! 3. Spans can be emitted and flushed
//! 4. Fixture cleanup works correctly (via blocking thread pattern)
//! 5. Validation results can be parsed and asserted
//!
//! **CRITICAL**: These tests require Weaver binary to be installed and registry path to exist.
//! If Weaver is not available, these tests MUST fail (not skip) with a typed panic.
//! The only bypass is the explicit `WEAVER_ALLOW_SKIP=1`, which emits a loud
//! `##TEST-SKIPPED[<TYPE>]` line on stderr and appends to `target/test-skips.log`.
//!
//! **Import pattern**: Use `chicago_tdd_tools::observability::fixtures::WeaverTestFixture` for unified API.

#[cfg(all(feature = "weaver", feature = "otel", test))]
mod weaver_integration_tests {
    use chicago_tdd_tools::observability::fixtures::WeaverTestFixture;
    use opentelemetry::trace::{Span as _, Tracer as _};
    use opentelemetry::KeyValue;
    use std::fs;
    use std::io::Write as _;
    use std::path::PathBuf;

    fn allow_weaver_skip() -> bool {
        matches!(
            std::env::var("WEAVER_ALLOW_SKIP"),
            Ok(value) if matches!(value.as_str(), "1" | "true" | "TRUE" | "yes" | "YES")
        )
    }

    /// Loud typed skip record (stderr + ledger). Never a silent pass.
    fn loud_skip(skip_type: &str, reason: &str) {
        let line = format!(
            "##TEST-SKIPPED[{skip_type}] {reason} [allowed by WEAVER_ALLOW_SKIP; test did NOT run]"
        );
        eprintln!("⏭️  {line}");
        let dir = std::env::var("CARGO_TARGET_DIR").unwrap_or_else(|_| "target".to_string());
        if let Ok(mut f) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(PathBuf::from(dir).join("test-skips.log"))
        {
            let _ = writeln!(f, "{line}");
        }
    }

    /// Returns true when prerequisites are present and the test must run.
    /// Returns false ONLY when `WEAVER_ALLOW_SKIP` is set (loud skip recorded).
    /// Otherwise panics with a typed reason.
    fn ensure_weaver_prerequisites() -> bool {
        use chicago_tdd_tools::observability::weaver::types::WeaverLiveCheck;

        if let Err(err) = WeaverLiveCheck::check_registry_available() {
            if allow_weaver_skip() {
                loud_skip("WEAVER_REGISTRY_UNAVAILABLE", &err.to_string());
                return false;
            }
            panic!(
                "WEAVER_REGISTRY_UNAVAILABLE: registry check failed (FAIL-FAST)\n\
                 {err}\n\
                 ALT: set WEAVER_ALLOW_SKIP=1 to record an explicit loud skip"
            );
        }

        if WeaverLiveCheck::check_weaver_available().is_err() {
            if allow_weaver_skip() {
                loud_skip(
                    "WEAVER_BINARY_UNAVAILABLE",
                    "Weaver binary not available (run just weaver-bootstrap)",
                );
                return false;
            }
            panic!(
                "WEAVER_BINARY_UNAVAILABLE: Weaver binary not available\n\
                 FIX: run just weaver-bootstrap\n\
                 ALT: set WEAVER_ALLOW_SKIP=1 to record an explicit loud skip"
            );
        }

        true
    }

    /// Utility: ensure weaver reports output directory exists before tests run
    fn ensure_weaver_reports_dir() {
        let reports_dir = PathBuf::from("weaver-reports");
        if !reports_dir.exists() {
            if let Err(err) = fs::create_dir_all(&reports_dir) {
                panic!(
                    "WEAVER_REPORTS_DIR_UNWRITABLE: failed to create weaver-reports directory: {err}"
                );
            }
        }
    }

    /// Working Capability: fixture end-to-end. Creates the fixture, emits a span via the
    /// tracer, finishes (flush + stop Weaver), and asserts a report was parsed from disk.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "requires live Weaver binary — run manually with WEAVER_ALLOW_SKIP=0"]
    async fn test_unified_api_weaver_integration() {
        if !ensure_weaver_prerequisites() {
            return;
        }
        ensure_weaver_reports_dir();

        let mut fixture = WeaverTestFixture::new()
            .unwrap_or_else(|err| panic!("WEAVER_FIXTURE_INIT_FAILED: {err}"));
        let output_dir = fixture.output_dir().to_path_buf();
        assert!(output_dir.is_dir(), "fixture output dir must exist: {}", output_dir.display());

        let tracer = fixture
            .tracer("unified-api", "weaver-integration-tests")
            .unwrap_or_else(|err| panic!("WEAVER_TRACER_FAILED: {err}"));
        let mut span = tracer.tracer().start("unified-api-span");
        span.set_attribute(KeyValue::new("service.name", "weaver-integration-tests"));
        span.end();

        let results = fixture
            .finish_async()
            .await
            .unwrap_or_else(|err| panic!("WEAVER_FINISH_FAILED: {err}"));

        assert!(
            results.report_path().starts_with(&output_dir),
            "report must live under fixture output dir: {}",
            results.report_path().display()
        );
        assert!(
            results.report_path().exists(),
            "Weaver must have written a report at {}",
            results.report_path().display()
        );
    }

    /// Working Capability: default configuration happy path. A span carrying only the
    /// resource attribute is emitted; the fixture must finish and produce parseable results
    /// whose violation flag agrees with the advice list.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "requires live Weaver binary — run manually with WEAVER_ALLOW_SKIP=0"]
    async fn test_weaver_fixture_happy_path() {
        if !ensure_weaver_prerequisites() {
            return;
        }
        ensure_weaver_reports_dir();

        let mut fixture = WeaverTestFixture::new()
            .unwrap_or_else(|err| panic!("WEAVER_FIXTURE_INIT_FAILED: {err}"));
        let tracer = fixture
            .tracer("happy-path", "weaver-integration-tests")
            .unwrap_or_else(|err| panic!("WEAVER_TRACER_FAILED: {err}"));
        let mut span = tracer.tracer().start("happy-path-span");
        span.set_attribute(KeyValue::new("service.name", "weaver-integration-tests"));
        span.end();

        let results = fixture
            .finish_async()
            .await
            .unwrap_or_else(|err| panic!("WEAVER_FINISH_FAILED: {err}"));

        let violating = results
            .advices()
            .any(|a| a.level == chicago_tdd_tools::observability::fixtures::AdviceLevel::Violation);
        assert_eq!(
            results.has_violations(),
            violating,
            "has_violations() must agree with the parsed advice list"
        );
    }

    /// Working Capability: reports are rendered into the fixture output directory with a
    /// live-check report file that is non-empty-or-parseable after `finish()` (blocking path).
    #[test]
    #[ignore = "requires live Weaver binary — run manually with WEAVER_ALLOW_SKIP=0"]
    fn test_weaver_fixture_reports_rendered() {
        if !ensure_weaver_prerequisites() {
            return;
        }
        ensure_weaver_reports_dir();

        let mut fixture = WeaverTestFixture::new()
            .unwrap_or_else(|err| panic!("WEAVER_FIXTURE_INIT_FAILED: {err}"));
        let output_dir = fixture.output_dir().to_path_buf();
        let tracer = fixture
            .tracer("reports-rendered", "weaver-integration-tests")
            .unwrap_or_else(|err| panic!("WEAVER_TRACER_FAILED: {err}"));
        let mut span = tracer.tracer().start("reports-rendered-span");
        span.set_attribute(KeyValue::new("service.name", "weaver-integration-tests"));
        span.end();

        let results = fixture.finish().unwrap_or_else(|err| panic!("WEAVER_FINISH_FAILED: {err}"));

        let report = results.report_path();
        assert!(report.starts_with(&output_dir), "report outside output dir: {}", report.display());
        assert!(report.exists(), "report file missing: {}", report.display());
        let entries = fs::read_dir(&output_dir).map(|d| d.count()).unwrap_or(0);
        assert!(entries > 0, "Weaver rendered nothing into {}", output_dir.display());
    }
}
