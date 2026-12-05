//! CLI: load a claim TOML, scan real source, activate all named mutants, reconcile,
//! and print the report.
//!
//! Usage: `chicago-claims-verify <path-to-claim.toml>`
//!
//! Exit table (see `Standing::exit_code`):
//!
//! | Exit | Meaning |
//! |------|---------|
//! | 0 | `Alive` |
//! | 1 | `Blocked`, or usage / claim-load / scan error |
//! | 2 | `Unknown` (e.g. no mutant evidence) |
//! | 3 | `PartialAlive` (surviving/unclean mutants or missing required evidence) |

use std::path::Path;
use std::process::ExitCode;

use chicago_claims::{
    execute_mutant, reconcile_with_evidence, render_report, scan_required_structure, Claim,
    MutantClassification,
};

fn main() -> ExitCode {
    let mut args = std::env::args();
    let _program = args.next();
    let Some(claim_path) = args.next() else {
        eprintln!("usage: chicago-claims-verify <path-to-claim.toml>");
        return ExitCode::FAILURE;
    };

    let claim = match Claim::load_from_toml(Path::new(&claim_path)) {
        Ok(claim) => claim,
        Err(err) => {
            eprintln!("failed to load claim from {claim_path}: {err}");
            return ExitCode::FAILURE;
        }
    };

    let scan_result = match scan_required_structure(Path::new(&claim.scope.file), &claim.required) {
        Ok(result) => result,
        Err(err) => {
            eprintln!("failed to scan {}: {err}", claim.scope.file);
            return ExitCode::FAILURE;
        }
    };

    // Resolution/activation/oracle dispatch is entirely config-driven — see
    // chicago_claims::resolve_provider, the ONE place a MutantSpec's populated
    // fields are inspected to pick a provider. No claim ID or fixture name is
    // matched against here or anywhere else in this binary.
    let mutant_results: Vec<_> = claim
        .mutants
        .iter()
        .map(|m| match execute_mutant(m) {
            Ok(report) => {
                let oracle_line = report
                    .oracle
                    .as_ref()
                    .map(|o| {
                        let digest = o
                            .output_digest
                            .as_deref()
                            .map(|d| format!(" [digest {d}]"))
                            .unwrap_or_default();
                        format!("; oracle: {}{digest}", o.detail)
                    })
                    .unwrap_or_default();
                eprintln!(
                    "  mutant `{}`: {:?} (activation: {}{oracle_line})",
                    m.id, report.classification, report.activation.detail
                );
                (m.id.clone(), report.classification)
            }
            Err(err) => {
                eprintln!("  mutant `{}`: provider resolution refused: {err}", m.id);
                (m.id.clone(), MutantClassification::InfrastructureBlocked)
            }
        })
        .collect();

    // Extra evidence artifacts: any `evidence_required` name that exists as a file next
    // to the claim TOML or in its parent directory counts as produced.
    let claim_dir = Path::new(&claim_path).parent().unwrap_or_else(|| Path::new("."));
    let search_dirs = [Some(claim_dir), claim_dir.parent()];
    let extra_evidence: Vec<String> = claim
        .evidence_required
        .iter()
        .filter(|name| search_dirs.iter().flatten().any(|d| d.join(name.as_str()).is_file()))
        .cloned()
        .collect();

    let reconciliation =
        reconcile_with_evidence(&claim, scan_result, mutant_results, &extra_evidence);
    let report = render_report(&claim, &reconciliation);
    println!("{report}");

    ExitCode::from(reconciliation.standing.exit_code())
}
