//! Zero-import census court over the ctt-wasm-guest cdylib artifact.
//!
//! Mirrors `crates/merger-guests/tests/zero_import.rs`. A missing artifact is
//! a loud skip (stderr marker), and a hard failure when `CTT_REQUIRE_WASM=1`.

#![allow(clippy::unwrap_used, clippy::expect_used)] // JUSTIFICATION: test code only

use chicago_tdd_tools::nato::guest_audit::{
    guest_import_census, GuestAuditError, GuestAuditStatus, SkipKind,
};

fn artifact_path() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/wasm32-unknown-unknown/release/ctt_wasm_guest.wasm")
        .components()
        .collect()
}

fn wasm_required() -> bool {
    std::env::var("CTT_REQUIRE_WASM").is_ok_and(|v| v == "1")
}

#[test]
fn missing_artifact_is_an_honest_skip() {
    let missing = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/wasm32-unknown-unknown/release/ctt_wasm_guest_missing_control.wasm");
    let receipt = guest_import_census(&missing).expect("missing artifact is Ok(Skipped)");
    assert_eq!(
        receipt.status,
        GuestAuditStatus::Skipped {
            reason: SkipKind::ArtifactMissing { path: missing.display().to_string() }
        }
    );
    assert!(receipt.imports.is_empty());
    assert_eq!(receipt.sections_checked, 0);
}

#[test]
fn artifact_census_passes_with_empty_imports() {
    let path = artifact_path();
    let receipt = guest_import_census(&path).expect("census of the ctt-wasm-guest artifact");
    match receipt.status {
        GuestAuditStatus::Pass => {
            assert!(
                receipt.imports.is_empty(),
                "ctt-wasm-guest must have an empty import section; got {:?}",
                receipt.imports
            );
            assert!(receipt.sections_checked >= 1, "Pass with zero sections walked");
        }
        GuestAuditStatus::Skipped { reason: SkipKind::ArtifactMissing { path: missing } } => {
            assert_eq!(missing, path.display().to_string(), "skip must name the probed path");
            assert!(
                !wasm_required(),
                "CTT_REQUIRE_WASM=1 but artifact missing at {missing}; build with: \
                 cargo build --target wasm32-unknown-unknown --release -p ctt-wasm-guest"
            );
            eprintln!(
                "[SKIP] ctt_wasm_guest.wasm missing at {missing}; zero-import census not run"
            );
        }
    }
}

#[test]
fn census_refuses_non_wasm_bytes() {
    let dir = std::env::temp_dir().join("ctt_wasm_guest_zero_import_control");
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("not_wasm.bin");
    std::fs::write(&path, b"not a wasm module").expect("write control file");
    let err = guest_import_census(&path).expect_err("non-wasm bytes must be refused");
    assert!(matches!(err, GuestAuditError::NotWasm));
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_dir(&dir);
}
