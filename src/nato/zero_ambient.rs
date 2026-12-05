#![cfg(feature = "nato")]
//! N04 — zero-ambient-authority court (NATO lane N2).
//!
//! Static symbol-tier audit over the NATO court-framework state surface,
//! `include_str!`-based (no filesystem reads at run time, no process
//! spawns, zero unwraps):
//!
//! 1. **banned-symbol audit** over the audited `src/nato` module set:
//!    zero references to ambient-authority symbols (`std::env`, `std::fs`,
//!    `std::net`, `std::process`, `SystemTime`, including multiline paths and
//!    `use`-aliased imports) on any production path (`#[cfg(test)]` modules
//!    are excised before scanning with comment/string-aware brace tracking and
//!    original line numbering preserved; comments and literals are masked so
//!    doc-comments never trigger false positives).
//! 2. **allowlist assertion**: every fully-qualified `std::` path
//!    surviving excision and comment/literal masking must prefix-match the
//!    declared allowlist — the documented measurement surfaces (`std::time`
//!    monotonic timing, `std::hint` black-box hygiene, `std::thread`
//!    idle-cooldown, `std::sync::atomic`/`OnceLock`/`Mutex`/`Arc`/`mpsc`,
//!    `std::str` core reexport, `std::panic`, `std::cell`, `std::fmt`,
//!    `std::error::Error` trait impls) and nothing else.
//!
//! # Scoping (disclosed, see the court's ScopingRecord)
//!
//! Ported from strata n04_zero_ambient_audit.rs with the audit surface
//! retargeted to `src/nato/**.rs`. Two upstream legs are DROPPED and
//! disclosed: the wasm import-section census (evaluated in the dedicated
//! `rig_compiler` / `guest_audit` lanes) and the monotonic-clock identity
//! test (evaluated in N05/N13). The audited module set is enumerated at
//! lane-write time and EXCLUDES: this file (a scanner cannot contain its own
//! banned-symbol tables without self-reporting) and `disasm.rs`/`stackbound.rs`
//! (ambient measurement infrastructure audited by N06/N16).

// Lint-scope note: NATO court-harness modules preserve style-lint parity
// with `src/nato/mod.rs` while keeping zero `unwrap`/`expect`/`panic` waivers.
#![allow(
    clippy::doc_markdown,
    clippy::must_use_candidate,
    clippy::use_self,
    clippy::missing_const_for_fn,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_lossless,
    clippy::cast_precision_loss,
    clippy::too_long_first_doc_paragraph,
    clippy::doc_overindented_list_items,
    clippy::doc_lazy_continuation,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::explicit_iter_loop,
    clippy::unusual_byte_groupings,
    clippy::unreadable_literal,
    clippy::similar_names,
    clippy::many_single_char_names,
    clippy::too_many_lines,
    clippy::unused_self,
    clippy::needless_pass_by_value,
    clippy::uninlined_format_args,
    clippy::needless_range_loop,
    clippy::needless_continue,
    clippy::unnecessary_wraps,
    clippy::double_must_use,
    clippy::op_ref,
    clippy::match_same_arms,
    clippy::type_complexity,
    clippy::or_fun_call,
    clippy::nonminimal_bool,
    clippy::unnecessary_map_or,
    clippy::manual_is_multiple_of,
    clippy::manual_midpoint,
    clippy::identity_op,
    clippy::format_collect,
    clippy::trivially_copy_pass_by_ref
)]

use crate::nato::court::{
    CandidateRef, ControlProbe, Court, CourtId, CourtOutcome, MetricValue, Pillar, Verdict,
};
use crate::nato::disclosure::ScopingRecord;

/// Audited `src/nato` modules, relative to this file. Exclusions are
/// disclosed in the module doc and the court's scoping record.
pub const AUDITED_MODULES: &[(&str, &str)] = &[
    ("mod.rs", include_str!("mod.rs")),
    ("control.rs", include_str!("control.rs")),
    ("court.rs", include_str!("court.rs")),
    ("disclosure.rs", include_str!("disclosure.rs")),
    ("receipt.rs", include_str!("receipt.rs")),
    ("registry.rs", include_str!("registry.rs")),
    ("rng.rs", include_str!("rng.rs")),
    ("kat.rs", include_str!("kat.rs")),
    ("timing.rs", include_str!("timing.rs")),
    ("wcet.rs", include_str!("wcet.rs")),
    ("mils.rs", include_str!("mils.rs")),
    ("orthogonality.rs", include_str!("orthogonality.rs")),
    ("bell_lapadula.rs", include_str!("bell_lapadula.rs")),
    ("transition_tables.rs", include_str!("transition_tables.rs")),
    ("entropy.rs", include_str!("entropy.rs")),
    ("liveness.rs", include_str!("liveness.rs")),
    ("hamming.rs", include_str!("hamming.rs")),
    ("seu.rs", include_str!("seu.rs")),
    ("tick.rs", include_str!("tick.rs")),
    ("thrash.rs", include_str!("thrash.rs")),
];
const _: () = assert!(AUDITED_MODULES.len() == 20, "AUDITED_MODULES drifted from 20");

/// Ambient-authority symbols banned on every state path.
pub const BANNED: &[&str] = &["std::env", "std::fs", "std::net", "std::process", "SystemTime"];

/// Declared non-test `std` allowlist for the audited modules. Every
/// `std::...` path surviving the `#[cfg(test)]` excision must equal an
/// entry or live under its prefix.
pub const STD_ALLOWLIST: &[&str] = &[
    "std::error::Error", // typed error trait impls (boilerplate, no I/O)
    "std::sync::atomic", // lock-free counters in the timing kernel
    "std::sync::OnceLock",
    "std::sync::Mutex",
    "std::time",       // monotonic Instant/Duration timing surfaces (N05/N13)
    "std::hint",       // black_box measurement hygiene
    "std::thread",     // idle-cooldown between timing attempts (documented)
    "std::str",        // core reexport (utf8 decode in the KAT loader)
    "std::panic",      // seu.rs: catch_unwind classifies panic-under-fault as SDC
    "std::cell",       // tick.rs: Cell tick-source injection state
    "std::fmt",        // tick.rs: Debug/Display impls (boilerplate, no I/O)
    "std::sync::mpsc", // thrash.rs: watchdog/adversary message channels
    "std::sync::Arc",  // thrash.rs: shared adversary state across threads
];

/// A single ambient/allowlist finding, `module:line` addressed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// Module path the finding is addressed to.
    pub module: String,
    /// Source line of the hit.
    pub line: usize,
    /// The matched line text.
    pub text: String,
}

/// Mask comments and string/char literals to spaces while preserving 1-to-1
/// line count and newline positions so brace tracking and symbol scans never
/// inspect comments or string contents.
fn mask_comments_and_literals(src: &str) -> String {
    let chars: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
    let mut idx = 0usize;

    while let Some(&ch) = chars.get(idx) {
        if ch == '/' && chars.get(idx + 1) == Some(&'/') {
            while let Some(&c) = chars.get(idx) {
                if c == '\n' {
                    break;
                }
                out.push(' ');
                idx += 1;
            }
            continue;
        }
        if ch == '/' && chars.get(idx + 1) == Some(&'*') {
            out.push(' ');
            out.push(' ');
            idx += 2;
            let mut depth = 1usize;
            while depth > 0 {
                let Some(&c) = chars.get(idx) else {
                    break;
                };
                if c == '/' && chars.get(idx + 1) == Some(&'*') {
                    out.push(' ');
                    out.push(' ');
                    depth += 1;
                    idx += 2;
                } else if c == '*' && chars.get(idx + 1) == Some(&'/') {
                    out.push(' ');
                    out.push(' ');
                    depth -= 1;
                    idx += 2;
                } else {
                    out.push(if c == '\n' { '\n' } else { ' ' });
                    idx += 1;
                }
            }
            continue;
        }
        if let Some(next_idx) = try_mask_raw_string(&chars, idx, &mut out) {
            idx = next_idx;
            continue;
        }
        if ch == '"' {
            out.push(' ');
            idx += 1;
            while let Some(&c) = chars.get(idx) {
                if c == '\\' {
                    out.push(' ');
                    idx += 1;
                    if let Some(&esc) = chars.get(idx) {
                        out.push(if esc == '\n' { '\n' } else { ' ' });
                        idx += 1;
                    }
                } else if c == '"' {
                    out.push(' ');
                    idx += 1;
                    break;
                } else {
                    out.push(if c == '\n' { '\n' } else { ' ' });
                    idx += 1;
                }
            }
            continue;
        }
        if let Some(next_idx) = try_mask_char_literal(&chars, idx, &mut out) {
            idx = next_idx;
            continue;
        }
        out.push(ch);
        idx += 1;
    }

    out
}

fn is_ident_cont(ch: char) -> bool {
    ch == '_' || ch.is_alphanumeric()
}

fn try_mask_raw_string(chars: &[char], start: usize, out: &mut String) -> Option<usize> {
    if start > 0 && chars.get(start - 1).copied().is_some_and(is_ident_cont) {
        return None;
    }
    let prefix_len = if chars.get(start) == Some(&'r') {
        1
    } else if matches!(chars.get(start), Some(&'b' | &'c')) && chars.get(start + 1) == Some(&'r') {
        2
    } else {
        return None;
    };
    let mut hashes = 0usize;
    let mut probe = start + prefix_len;
    while chars.get(probe) == Some(&'#') {
        hashes += 1;
        probe += 1;
    }
    if chars.get(probe) != Some(&'"') {
        return None;
    }
    for _ in start..=probe {
        out.push(' ');
    }
    let mut idx = probe + 1;
    while let Some(&c) = chars.get(idx) {
        if c == '"' && (1..=hashes).all(|o| chars.get(idx + o) == Some(&'#')) {
            for _ in 0..=hashes {
                out.push(' ');
            }
            return Some(idx + 1 + hashes);
        }
        out.push(if c == '\n' { '\n' } else { ' ' });
        idx += 1;
    }
    Some(idx)
}

fn try_mask_char_literal(chars: &[char], start: usize, out: &mut String) -> Option<usize> {
    if chars.get(start) != Some(&'\'') {
        return None;
    }
    let &first = chars.get(start + 1)?;
    if first == '\n' || first == '\'' {
        return None;
    }
    if first != '\\' {
        if chars.get(start + 2) == Some(&'\'') {
            out.push(' ');
            out.push(' ');
            out.push(' ');
            return Some(start + 3);
        }
        return None;
    }
    let &escaped = chars.get(start + 2)?;
    if escaped == '\n' {
        return None;
    }
    let mut idx = start + 3;
    let max_scan = idx + 16;
    while idx < max_scan {
        let &ch = chars.get(idx)?;
        if ch == '\n' {
            return None;
        }
        if ch == '\'' {
            for _ in start..=idx {
                out.push(' ');
            }
            return Some(idx + 1);
        }
        idx += 1;
    }
    None
}

/// Excise `#[cfg(test)]` modules (comment/string-aware brace-tracked) so
/// audit coverage is production state paths only. Returns (line_no, line)
/// pairs with original numbering preserved.
pub fn production_lines(src: &str) -> Vec<(usize, &str)> {
    let masked = mask_comments_and_literals(src);
    let raw_lines: Vec<&str> = src.lines().collect();
    let masked_lines: Vec<&str> = masked.lines().collect();
    let mut out = Vec::new();
    let mut in_test_mod = false;
    let mut brace_depth = 0i64;
    let mut test_hdr_wait = false;

    for (i, &masked_line) in masked_lines.iter().enumerate() {
        let line_no = i + 1;
        let raw_line = raw_lines.get(i).copied().unwrap_or("");
        if in_test_mod {
            for ch in masked_line.chars() {
                match ch {
                    '{' => brace_depth += 1,
                    '}' => {
                        brace_depth -= 1;
                        if brace_depth == 0 {
                            in_test_mod = false;
                        }
                    }
                    _ => {}
                }
            }
            continue;
        }
        if test_hdr_wait {
            if let Some(open) = masked_line.find('{') {
                brace_depth = 1;
                let body = &masked_line[open + 1..];
                let mut closed = 0i64;
                for ch in body.chars() {
                    if ch == '{' {
                        brace_depth += 1;
                    }
                    if ch == '}' {
                        brace_depth -= 1;
                        closed = 1;
                    }
                }
                if brace_depth == 0 && closed == 1 {
                    test_hdr_wait = false;
                } else {
                    in_test_mod = excise_body(body);
                    test_hdr_wait = false;
                    if in_test_mod {
                        continue;
                    }
                }
            } else {
                continue;
            }
            if !in_test_mod {
                continue;
            }
        }
        let trimmed = masked_line.trim_start();
        if trimmed.starts_with("#[cfg(test)]") {
            test_hdr_wait = true;
            continue;
        }
        out.push((line_no, raw_line));
    }
    out
}

/// Whether we remain inside a test mod after a header line whose opening
/// brace and partial body have been consumed.
fn excise_body(first_body: &str) -> bool {
    let mut depth = 1i64;
    for ch in first_body.chars() {
        if ch == '{' {
            depth += 1;
        }
        if ch == '}' {
            depth -= 1;
        }
    }
    depth > 0
}

/// One module's scan result.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanResult {
    /// Banned-token findings.
    pub banned: Vec<Finding>,
    /// Allowlist-violation findings.
    pub allowlist_violations: Vec<Finding>,
    /// Fully-qualified `std::` path census (path -> hit count).
    pub std_census: Vec<(String, usize)>,
}

struct Tok {
    text: String,
    line: usize,
}

fn tokenize_production(lines: &[(usize, String)]) -> Vec<Tok> {
    let mut tokens = Vec::new();
    for (line_no, line) in lines {
        let mut current = String::new();
        for ch in line.chars() {
            if is_ident_cont(ch) {
                current.push(ch);
            } else {
                if !current.is_empty() {
                    tokens.push(Tok { text: core::mem::take(&mut current), line: *line_no });
                }
                if !ch.is_whitespace() {
                    tokens.push(Tok { text: ch.to_string(), line: *line_no });
                }
            }
        }
        if !current.is_empty() {
            tokens.push(Tok { text: current, line: *line_no });
        }
    }
    tokens
}

fn collect_use_aliases(tokens: &[Tok]) -> Vec<(String, String)> {
    let mut aliases = Vec::new();
    let mut idx = 0usize;
    while idx < tokens.len() {
        if tokens[idx].text == "use" {
            let mut end = idx + 1;
            while end < tokens.len() && tokens[end].text != ";" {
                end += 1;
            }
            let slice = &tokens[idx + 1..end];
            if !slice.iter().any(|t| t.text == "{") {
                let as_pos = slice.iter().position(|t| t.text == "as");
                let path_slice = as_pos.map_or(slice, |p| &slice[..p]);
                let segs: Vec<&str> = path_slice
                    .iter()
                    .filter(|t| t.text != ":" && t.text.chars().all(is_ident_cont))
                    .map(|t| t.text.as_str())
                    .collect();
                if !segs.is_empty() {
                    let target = segs.join("::");
                    let alias = as_pos
                        .and_then(|p| slice.get(p + 1))
                        .map(|t| t.text.clone())
                        .or_else(|| segs.last().map(|s| (*s).to_owned()))
                        .unwrap_or_default();
                    if !alias.is_empty() {
                        aliases.push((alias, target));
                    }
                }
            }
            idx = end + 1;
            continue;
        }
        idx += 1;
    }
    aliases
}

/// Scan production lines for banned ambient symbols (including multiline paths
/// and `use`-aliased ambient imports) and non-allowlisted `std::` paths,
/// ignoring comments and string/char literals.
pub fn scan(module: &str, src: &str) -> ScanResult {
    let mut result = ScanResult::default();
    let masked = mask_comments_and_literals(src);
    let masked_lines: Vec<&str> = masked.lines().collect();
    let prod = production_lines(src);

    let prod_masked: Vec<(usize, String)> = prod
        .iter()
        .map(|(line_no, _)| {
            let line = masked_lines.get(line_no.saturating_sub(1)).copied().unwrap_or("");
            (*line_no, line.to_owned())
        })
        .collect();

    let raw_lookup = |line_no: usize| -> String {
        prod.iter()
            .find(|(ln, _)| *ln == line_no)
            .map_or_else(String::new, |(_, raw)| raw.trim().to_owned())
    };

    let tokens = tokenize_production(&prod_masked);
    let aliases = collect_use_aliases(&tokens);
    let mut recorded_banned: Vec<(usize, String)> = Vec::new();
    let mut recorded_allowlist: Vec<(usize, String)> = Vec::new();

    let mut idx = 0usize;
    while idx < tokens.len() {
        let tok = &tokens[idx];
        let preceded_by_colon = idx > 0 && tokens[idx - 1].text == ":";
        let starts_ident = tok.text.chars().next().is_some_and(|c| c == '_' || c.is_alphabetic());

        if !preceded_by_colon && starts_ident {
            let mut segs = vec![tok.text.as_str()];
            let mut cursor = idx + 1;
            while tokens.get(cursor).is_some_and(|t| t.text == ":")
                && tokens.get(cursor + 1).is_some_and(|t| t.text == ":")
            {
                let Some(next_seg) = tokens.get(cursor + 2) else {
                    break;
                };
                if !next_seg.text.chars().all(is_ident_cont) {
                    break;
                }
                segs.push(next_seg.text.as_str());
                cursor += 3;
            }

            let joined = segs.join("::");
            let expanded = if segs[0] == "std" {
                joined.clone()
            } else if let Some((_, target)) = aliases.iter().rev().find(|(a, _)| a == segs[0]) {
                if segs.len() == 1 {
                    target.clone()
                } else {
                    format!("{target}::{}", segs[1..].join("::"))
                }
            } else {
                joined.clone()
            };

            let hit_banned = BANNED.iter().any(|sym| {
                expanded == *sym
                    || expanded.starts_with(&format!("{sym}::"))
                    || expanded.ends_with(&format!("::{sym}"))
                    || joined == *sym
                    || joined.starts_with(&format!("{sym}::"))
            });
            if hit_banned && !recorded_banned.iter().any(|(ln, _)| *ln == tok.line) {
                let text = raw_lookup(tok.line);
                recorded_banned.push((tok.line, text.clone()));
                result.banned.push(Finding { module: module.to_string(), line: tok.line, text });
            }

            if segs[0] == "std" && segs.len() >= 2 {
                let norm = joined;
                match result.std_census.iter_mut().find(|(k, _)| *k == norm) {
                    Some(entry) => entry.1 += 1,
                    None => result.std_census.push((norm.clone(), 1)),
                }
                let allowed =
                    STD_ALLOWLIST.iter().any(|a| norm == *a || norm.starts_with(&format!("{a}::")));
                if !allowed && !recorded_allowlist.iter().any(|(ln, _)| *ln == tok.line) {
                    let text = raw_lookup(tok.line);
                    recorded_allowlist.push((tok.line, text.clone()));
                    result.allowlist_violations.push(Finding {
                        module: module.to_string(),
                        line: tok.line,
                        text,
                    });
                }
            }

            idx = cursor;
            continue;
        }
        idx += 1;
    }

    result
}

/// Audit the full enumerated module set. Returns the merged scan.
pub fn audit_all() -> ScanResult {
    let mut merged = ScanResult::default();
    for (name, src) in AUDITED_MODULES {
        let r = scan(name, src);
        merged.banned.extend(r.banned);
        merged.allowlist_violations.extend(r.allowlist_violations);
        for (k, n) in r.std_census {
            match merged.std_census.iter_mut().find(|(ek, _)| ek == &k) {
                Some((_, en)) => *en += n,
                None => merged.std_census.push((k, n)),
            }
        }
    }
    merged
}

/// Findings rendered as `module:line: text`, for assert messages.
pub fn render_findings(findings: &[Finding]) -> String {
    findings
        .iter()
        .map(|f| format!("{}:{}: {}", f.module, f.line, f.text))
        .collect::<Vec<_>>()
        .join(" | ")
}

/// Positive control (scanner canary): the scanner must reject a planted
/// ambient symbol, must reject a non-allowlisted `std` path, must catch
/// multiline and `use`-aliased ambient authority, must ignore comments, and
/// must excise a planted `#[cfg(test)]` module while preserving original line
/// numbering. Returns false if the scanner is vacuous.
pub fn zero_ambient_positive_control() -> bool {
    let planted = "fn fake() { let v = std::env::var(\"X\"); }\n";
    let r1 = scan("planted.rs", planted);
    let c1 = r1.banned.len() == 1
        && r1.banned[0].line == 1
        && r1.banned[0].text.contains("std::env::var");

    let planted2 = "fn fake2() { let s = std::process::id(); }\n";
    let r2 = scan("planted2.rs", planted2);
    let c2 = r2.banned.len() == 1 && r2.allowlist_violations.len() == 1;

    let with_test = "fn ok() {}\n#[cfg(test)]\nmod t {\n    use std::env;\n    let brace = \"}\";\n}\nfn after() { let _ = std::net::Ipv4Addr::new(1,2,3,4); }\n";
    let r3 = scan("planted3.rs", with_test);
    let c3 =
        r3.banned.len() == 1 && r3.banned[0].text.contains("std::net") && r3.banned[0].line == 7;

    let multiline = "fn ml() { let _ = std::\nfs::read(\"x\"); }\n";
    let r4 = scan("planted4.rs", multiline);
    let c4 = r4.banned.len() == 1 && r4.allowlist_violations.len() == 1;

    let aliased = "use std::fs as host_fs;\nfn a() { let _ = host_fs::read(\"x\"); }\n";
    let r5 = scan("planted5.rs", aliased);
    let c5 = r5.banned.iter().any(|f| f.line == 2);

    let comment_only = "// std::env::var(\"COMMENT_ONLY\")\nfn clean() -> u32 { 1 }\n";
    let r6 = scan("clean_comment.rs", comment_only);
    let c6 = r6.banned.is_empty() && r6.allowlist_violations.is_empty();

    c1 && c2 && c3 && c4 && c5 && c6
}

/// N04 zero-ambient-authority court.
pub struct ZeroAmbientCourt;

/// Court identity constants (the `Court` trait exposes them
/// dyn-safely via `id()`/`pillar()`).
impl ZeroAmbientCourt {
    /// Court identifier.
    pub const ID: CourtId = CourtId::N04;
    /// Capability pillar.
    pub const PILLAR: Pillar = Pillar::Dossier;
}

impl Court for ZeroAmbientCourt {
    fn id(&self) -> CourtId {
        Self::ID
    }

    fn pillar(&self) -> Pillar {
        Self::PILLAR
    }

    fn name(&self) -> &'static str {
        "N04 zero_ambient_authority"
    }

    fn positive_control(&self) -> ControlProbe {
        zero_ambient_positive_control
    }

    fn run(&self, candidate: &CandidateRef) -> CourtOutcome {
        if candidate.0.trim().is_empty() {
            return CourtOutcome {
                verdict: Verdict::Refused,
                metrics: vec![("candidate_scope_empty", MetricValue::Bool(true))],
                scoping: ScopingRecord::refused_scope(),
            };
        }

        let audit = audit_all();
        let violations = audit.banned.len() + audit.allowlist_violations.len();
        let census: Vec<String> =
            audit.std_census.iter().map(|(k, n)| format!("{k}={n}")).collect();
        CourtOutcome {
            verdict: if violations == 0 { Verdict::Pass } else { Verdict::Fail },
            metrics: vec![
                ("candidate_scope", MetricValue::Str(candidate.0.clone())),
                ("modules_scanned", MetricValue::U64(AUDITED_MODULES.len() as u64)),
                ("banned_symbols_checked", MetricValue::U64(BANNED.len() as u64)),
                ("banned_hits", MetricValue::U64(audit.banned.len() as u64)),
                ("allowlist_violations", MetricValue::U64(audit.allowlist_violations.len() as u64)),
                ("std_census_entries", MetricValue::U64(audit.std_census.len() as u64)),
                ("std_census", MetricValue::Str(census.join(","))),
            ],
            scoping: ScopingRecord {
                spec_mandate: "zero ambient authority on the NATO state surface, corroborated at the \
                     binary tier (wasm import census) and by a declared clock identity"
                    .into(),
                delivered_evidence: format!(
                    "comment/literal-masked, cfg(test)-excised banned-symbol + allowlist static \
                     audit over the 20-module enumerated src/nato state set bound to candidate `{}`",
                    candidate.0
                ),
                is_full_spec_scale: false,
                bound: "binary-tier legs evaluated in rig_compiler/guest_audit lanes and disclosed; \
                     audited set excludes this scanner file (self-reference) and \
                     disasm.rs/stackbound.rs (ambient measurement harnesses audited by N06/N16)"
                    .into(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn n04_zero_ambient_symbols() {
        let audit = audit_all();
        assert!(
            audit.banned.is_empty(),
            "N04 FAIL — ambient-authority symbols on state paths: {}",
            render_findings(&audit.banned)
        );
        assert!(
            audit.allowlist_violations.is_empty(),
            "N04 FAIL — std surface outside the declared allowlist: {}",
            render_findings(&audit.allowlist_violations)
        );
        assert_eq!(
            audit.std_census.iter().filter(|(_, n)| *n == 0).count(),
            0,
            "std census carries zero-count entries (bookkeeping bug)"
        );
    }

    #[test]
    fn n04_audit_surface_is_not_vacuously_small() {
        assert_eq!(AUDITED_MODULES.len(), 20, "audited module set drifted from the extended set");
        for (name, src) in AUDITED_MODULES {
            assert!(!src.is_empty(), "audited module {name} embedded empty");
        }
        assert!(
            AUDITED_MODULES.iter().any(|(n, _)| n == &"court.rs"),
            "framework core must be in the audited set"
        );
    }

    #[test]
    fn n04_scanner_anti_vacuity() {
        assert!(
            zero_ambient_positive_control(),
            "scanner canary failed — the ambient audit is vacuous"
        );
        let planted = "let s = std::fs::read_to_string(p);\n";
        let r = scan("canary.rs", planted);
        assert_eq!(r.banned.len(), 1, "scanner missed planted ambient symbol");
        assert_eq!(r.banned[0].line, 1, "line numbering drifted");
        assert_eq!(
            r.allowlist_violations.len(),
            1,
            "banned std path must also read as a non-allowlisted path"
        );
        let clock = "let t = SystemTime::now();\n";
        let rc = scan("canary_clock.rs", clock);
        assert_eq!(rc.banned.len(), 1, "scanner missed planted wall-clock symbol");
        assert!(
            rc.allowlist_violations.is_empty(),
            "non-path banned symbols must not fabricate allowlist violations"
        );
    }

    #[test]
    fn n04_court_run_reports_pass_with_receipt_metrics() {
        let court = ZeroAmbientCourt;
        assert!(court.positive_control()(), "positive control must hold");
        let empty = court.run(&CandidateRef("   ".to_string()));
        assert_eq!(empty.verdict, Verdict::Refused, "empty candidate must be refused");

        let outcome = court.run(&CandidateRef("lane-n2-test".to_string()));
        assert_eq!(outcome.verdict, Verdict::Pass, "N04 court verdict must pass");
        let banned = outcome.metrics.iter().find(|(k, _)| *k == "banned_hits");
        assert!(
            banned.is_some_and(|(_, v)| *v == MetricValue::U64(0)),
            "banned_hits metric must be zero"
        );
        assert!(
            !outcome.scoping.is_full_spec_scale,
            "N04 dropped binary-tier legs — disclosure must say so"
        );
        assert!(outcome.scoping.validate().is_ok(), "scoping record must validate");
    }
}
