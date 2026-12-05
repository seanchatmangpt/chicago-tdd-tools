//! Court-runner CLI: canonical-TOML-out entrypoint over the real NATO court
//! registry (`src/nato/court.rs` `run_court`), for the xaas sa2a loop and
//! sa2a-chicago-court-pack templates to target.
//!
//! Courts execute live verification campaigns against the named candidate;
//! pre-baked receipts are abolished: any receipt-injection flag is refused,
//! and every emitted receipt is re-verified for digest/receipt-id integrity
//! against its own claimed content before output.
//!
//! Usage:
//!
//! ```text
//! run_court <N01..N20 | all> [--candidate <id>] [--subject <sha>]
//!           [--toml-out <path>]
//! ```
//!
//! Output is canonical TOML only (raw binary `CTRT` chains are produced by
//! `ctdd_rig_compile`); no JSON flag, path, or dependency exists here.
//!
//! Exit codes: 0 = all receipts `Pass`; 1 = any receipt `Fail`/`Refused`;
//! 2 = typed refusal (`bad-args`, `unknown-court`, `prebaked-receipts`,
//! `receipt-integrity`, `serialize`, `io`).

#![deny(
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

use std::io::Write;
use std::process::ExitCode;

use chicago_tdd_tools::nato::court::{run_court, CandidateRef, CourtId, Verdict};
use chicago_tdd_tools::nato::receipt::{canonical_digest, CourtReceipt};
use chicago_tdd_tools::nato::registry::COURT_REGISTRY;
use serde::Serialize;

/// Exit code: court(s) adjudicated, at least one non-`Pass` verdict.
const EXIT_VERDICT_FAIL: u8 = 1;
/// Exit code: typed error (bad args, unknown court, pre-baked receipts,
/// receipt-integrity mismatch, serialization, IO failure).
const EXIT_REFUSED: u8 = 2;

/// Canonical TOML document shape for emitted receipts (root must be a table).
#[derive(Serialize)]
struct ReceiptsToml<'a> {
    /// One live receipt per selected court, in `N01`..`N20` selector order.
    receipts: &'a [CourtReceipt],
}

/// Typed CLI error; each variant maps to a stable refusal code on stderr.
enum CliError {
    /// Malformed argv (unknown flag, missing value, missing selector).
    Usage(String),
    /// Court selector did not name a registered court.
    UnknownCourt(String),
    /// A receipt-injection flag was supplied; pre-baked receipts are abolished.
    PrebakedReceipts(String),
    /// A minted receipt failed digest/receipt-id self-consistency.
    ReceiptIntegrity { court: String, reason: String },
    /// Canonical TOML serialization failed.
    Serialize(String),
    /// Filesystem read/write failed.
    Io { path: String, detail: String },
}

impl CliError {
    /// Stable refusal code for stderr reporting.
    const fn code(&self) -> &'static str {
        match self {
            Self::Usage(_) => "bad-args",
            Self::UnknownCourt(_) => "unknown-court",
            Self::PrebakedReceipts(_) => "prebaked-receipts",
            Self::ReceiptIntegrity { .. } => "receipt-integrity",
            Self::Serialize(_) => "serialize",
            Self::Io { .. } => "io",
        }
    }

    /// Human-readable diagnostic message.
    fn display_message(&self) -> String {
        match self {
            Self::Usage(msg)
            | Self::UnknownCourt(msg)
            | Self::PrebakedReceipts(msg)
            | Self::Serialize(msg) => msg.clone(),
            Self::ReceiptIntegrity { court, reason } => {
                format!("receipt for {court} failed integrity: {reason}")
            }
            Self::Io { path, detail } => format!("cannot access {path}: {detail}"),
        }
    }
}

/// Print CLI usage and exit-code contract to stdout.
fn print_help() {
    println!(
        "\
run_court — live NATO court runner (v26.11.30)

USAGE:
    run_court <N01..N20 | all> [OPTIONS]

ARGS:
    <court>                       Registered court id N01..N20 (case-insensitive),
                                  or `all` for every court in registry order

OPTIONS:
    --candidate <id>              Candidate id under adjudication (default: cli-default-candidate)
    --subject <sha>               Subject SHA-256 recorded on receipts (default: cli-default-subject)
    --toml-out <path>             Write canonical TOML receipts to <path> instead of stdout
    -h, --help                    Print this help message and exit

OUTPUT:
    Canonical TOML only (`receipts = [...]`); no JSON. Receipts are minted live
    from real court executions and digest-verified before emission; pre-baked
    receipts are abolished and receipt-injection flags are refused.

EXIT CODES:
    0   every receipt verdict is Pass
    1   at least one receipt verdict is Fail or Refused
    2   typed refusal: bad-args, unknown-court, prebaked-receipts,
        receipt-integrity, serialize, io"
    );
}

/// Consume the next required non-empty value for a CLI flag.
fn next_value<'a>(args: &'a [String], i: &mut usize, flag: &str) -> Result<&'a str, CliError> {
    let Some(val) = args.get(*i + 1) else {
        return Err(CliError::Usage(format!("{flag} requires a value")));
    };
    if val.is_empty() {
        return Err(CliError::Usage(format!("{flag} requires a non-empty value")));
    }
    *i += 1;
    Ok(val.as_str())
}

/// Parse `<court> [--candidate <id>] [--subject <sha>] [--toml-out <path>]`.
///
/// Returns `(court_selector, candidate, subject_sha, toml_out_path)` or help.
#[allow(clippy::type_complexity)]
fn parse_args(
    args: &[String],
) -> Result<Result<(String, String, String, Option<String>), ()>, CliError> {
    let mut selector: Option<String> = None;
    let mut candidate = String::from("cli-default-candidate");
    let mut subject = String::from("cli-default-subject");
    let mut toml_out: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => return Ok(Err(())),
            "--candidate" => {
                candidate = next_value(args, &mut i, "--candidate")?.to_string();
            }
            "--subject" => {
                subject = next_value(args, &mut i, "--subject")?.to_string();
            }
            "--toml-out" => {
                if toml_out.is_some() {
                    return Err(CliError::Usage(String::from("duplicate --toml-out flag")));
                }
                toml_out = Some(next_value(args, &mut i, "--toml-out")?.to_string());
            }
            other => {
                if other.starts_with('-') {
                    let lower = other.to_ascii_lowercase();
                    if lower.contains("receipt") || lower.contains("prebaked") {
                        return Err(CliError::PrebakedReceipts(format!(
                            "{other}: pre-baked receipts are abolished; courts execute live and \
                             receipts are minted only by this run"
                        )));
                    }
                    return Err(CliError::Usage(format!("unknown flag: {other}")));
                }
                if selector.is_some() {
                    return Err(CliError::Usage(format!(
                        "multiple court selectors given: {other}"
                    )));
                }
                selector = Some(other.to_ascii_uppercase());
            }
        }
        i += 1;
    }

    let selector = selector.ok_or_else(|| {
        CliError::Usage(String::from("usage: run_court <N01..N20 | all> [flags]"))
    })?;
    Ok(Ok((selector, candidate, subject, toml_out)))
}

/// Resolve a court selector to the registry indices it names.
///
/// Case-insensitive on the canonical names (`n01` == `N01`); `"all"` selects
/// every registered court in `N01`..`N20` order.
fn resolve_selector(selector: &str) -> Result<Vec<usize>, CliError> {
    if selector.eq_ignore_ascii_case("all") {
        return Ok((0..COURT_REGISTRY.len()).collect());
    }
    let matches: Vec<usize> = COURT_REGISTRY
        .iter()
        .enumerate()
        .filter(|(_, e)| e.id.canonical().eq_ignore_ascii_case(selector))
        .map(|(i, _)| i)
        .collect();
    match matches.as_slice() {
        [only] => Ok(vec![*only]),
        [] => Err(CliError::UnknownCourt(format!(
            "{selector} is not a registered court (expected N01..N20 or all)"
        ))),
        // `canonical()` names are unique across the registry; more than one
        // match is a registry invariant violation, refused — never `unreachable!`.
        _ => Err(CliError::UnknownCourt(format!(
            "{selector} matched multiple registered courts; canonical names must be unique"
        ))),
    }
}

/// Run the selected courts for real (positive control + adversarial run) and
/// collect their receipts.
///
/// Suppresses default panic-hook stderr output while courts execute so expected
/// `catch_unwind` positive-control probes (e.g. `ReproducibleCourt`) do not
/// emit spurious panic backtraces on stderr.
fn run_selected(indices: &[usize], candidate: &str, subject_sha: &str) -> Vec<CourtReceipt> {
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let receipts = indices
        .iter()
        .map(|&i| {
            let e = &COURT_REGISTRY[i];
            run_court((e.ctor)().as_ref(), &CandidateRef(candidate.to_string()), subject_sha)
        })
        .collect();
    std::panic::set_hook(prev_hook);
    receipts
}

/// Verifies a minted receipt binds its claimed content: the SHA-256 canonical
/// digest recomputed from `(court_id, subject_sha, verdict, metrics)` must
/// equal the recorded digest, and the receipt id must be derived from it.
/// Any mismatch is a pre-baked/tampered receipt and refuses the run.
fn verify_receipt_integrity(receipt: &CourtReceipt) -> Result<(), CliError> {
    let court = CourtId::canonical(receipt.court_id);
    let expected_digest =
        canonical_digest(court, &receipt.subject_sha, receipt.verdict, &receipt.metrics);
    if expected_digest != receipt.digest {
        return Err(CliError::ReceiptIntegrity {
            court: court.to_string(),
            reason: format!(
                "digest mismatch: recorded {}, recomputed {} from canonical content",
                receipt.digest, expected_digest
            ),
        });
    }
    let expected_id = format!("cr-{court}-{}", &receipt.digest[..16]);
    if expected_id != receipt.receipt_id {
        return Err(CliError::ReceiptIntegrity {
            court: court.to_string(),
            reason: format!(
                "receipt id mismatch: recorded {}, derived {} from digest",
                receipt.receipt_id, expected_id
            ),
        });
    }
    Ok(())
}

/// True when every receipt is a `Pass` verdict.
fn all_pass(receipts: &[CourtReceipt]) -> bool {
    receipts.iter().all(|r| matches!(r.verdict, Verdict::Pass))
}

/// Execute the full CLI flow and map verdicts/errors to process exit codes.
fn execute_cli(args: &[String]) -> Result<ExitCode, CliError> {
    let (selector, candidate, subject, toml_out) = match parse_args(args)? {
        Err(()) => {
            print_help();
            return Ok(ExitCode::SUCCESS);
        }
        Ok(parsed) => parsed,
    };

    let indices = resolve_selector(&selector)?;
    let receipts = run_selected(&indices, &candidate, &subject);

    for receipt in &receipts {
        verify_receipt_integrity(receipt)?;
    }

    let toml_text = toml::to_string_pretty(&ReceiptsToml { receipts: &receipts })
        .map_err(|err| CliError::Serialize(err.to_string()))?;

    if let Some(path) = &toml_out {
        std::fs::write(path, format!("{toml_text}\n"))
            .map_err(|err| CliError::Io { path: path.clone(), detail: err.to_string() })?;
    } else {
        let mut out = std::io::stdout().lock();
        out.write_all(toml_text.as_bytes())
            .and_then(|()| out.write_all(b"\n"))
            .map_err(|err| CliError::Io {
                path: String::from("<stdout>"),
                detail: err.to_string(),
            })?;
    }

    if all_pass(&receipts) {
        Ok(ExitCode::SUCCESS)
    } else {
        Ok(ExitCode::from(EXIT_VERDICT_FAIL))
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match execute_cli(&args) {
        Ok(code) => code,
        Err(err) => {
            let code = err.code();
            let msg = err.display_message();
            eprintln!("run_court: REFUSED:{code}: {msg}");
            ExitCode::from(EXIT_REFUSED)
        }
    }
}
