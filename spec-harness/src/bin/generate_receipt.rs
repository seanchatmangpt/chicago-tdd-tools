//! Generate `spec-harness/CERTIFICATION.json` from real `cargo test` output.
//!
//! Usage:
//!   cargo test --manifest-path spec-harness/Cargo.toml --lib 2>&1 \
//!     | cargo run --manifest-path spec-harness/Cargo.toml --bin generate_receipt
//!
//! Each registered theorem's `passed` is derived from its libtest result line.
//! The tool REFUSES (exit nonzero, no receipt written) when stdin is empty or a
//! registered theorem has no `ok`/`FAILED` line. It exits nonzero after writing
//! the receipt if any theorem failed.

#![allow(clippy::unwrap_used)]

use chatman_spec_harness::{
    get_git_commit,
    receipt::{find_outcome, SpecConformanceReceipt, TestOutcome, TheoremResult},
    TheoremRegistry, HARNESS_VERSION, SPEC_VERSION,
};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{Read, Write};

fn compute_hash(data: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data.as_bytes());
    hex::encode(hasher.finalize())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut test_output = String::new();
    std::io::stdin().read_to_string(&mut test_output)?;
    if test_output.trim().is_empty() {
        return Err("REFUSED: no cargo test output on stdin; pipe `cargo test ... 2>&1` in".into());
    }

    let git_commit = get_git_commit().unwrap_or_else(|_| "unknown_commit".to_string());
    let registry = TheoremRegistry::new();

    let mut results: Vec<TheoremResult> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    for t in registry.all_theorems() {
        match find_outcome(&test_output, &t.test_path) {
            Some((line, outcome)) => results.push(TheoremResult {
                id: t.id.clone(),
                name: t.name.clone(),
                passed: outcome == TestOutcome::Ok,
                input_hash: compute_hash(&t.test_path),
                output_hash: compute_hash(line),
            }),
            None => missing.push(format!("{} ({})", t.id, t.test_path)),
        }
    }
    if !missing.is_empty() {
        return Err(format!(
            "REFUSED: no ok/FAILED result for registered theorems: {}",
            missing.join(", ")
        )
        .into());
    }

    let total_theorems = registry.total_theorems() as u32;
    let receipt = SpecConformanceReceipt::new(
        SPEC_VERSION.to_string(),
        git_commit,
        HARNESS_VERSION.to_string(),
        total_theorems,
        results,
    );

    let json_content = receipt.to_json()?;
    println!("{json_content}");

    let output_path = "spec-harness/CERTIFICATION.json";
    let mut file = File::create(output_path)?;
    file.write_all(json_content.as_bytes())?;

    if receipt.fail_count > 0 {
        return Err(format!(
            "receipt written to {output_path} but {} theorem(s) FAILED",
            receipt.fail_count
        )
        .into());
    }
    println!("\nReceipt written to: {output_path}");
    Ok(())
}
