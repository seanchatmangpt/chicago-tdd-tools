//! Safe-Rust trap enumerator and async/lock preemption map.
//!
//! Trap enumeration catalogs every reachable implicit abort and silent
//! arithmetic hazard: `unwrap`/`expect`/`*_unchecked`, explicit abort paths,
//! unchecked slice indexing, integer division/remainder paths (including `/=`
//! and `%=`), narrowing numeric casts, dynamic interior-mutability borrow
//! traps, and the panic-family macros. The preemption map identifies every
//! `.await` suspension point and shared lock acquisition across interrupt or
//! executor boundaries.
//!
//! All detection operates over multiline comment/literal-stripped token streams
//! (`super::strip_rust_comments_and_literals` or `super::lexical::strip_checked`),
//! so decoy hazards inside strings or comments can never surface here while
//! hazards split across lines are still captured with exact 1-based lines.

use super::{
    is_valid_rust_ident, strip_rust_comments_and_literals, tokenize_with_lines, SpannedToken,
};

/// Classification of a reachable panic/trap surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TrapKind {
    /// `unwrap` or `unwrap_unchecked` method call.
    Unwrap,
    /// Option/Result `expect(...)` call.
    Expect,
    /// Explicit abort path (`process::abort`, `intrinsics::abort`, or `unchecked_*` arithmetic).
    Abort,
    /// Unchecked slice index expression (`items[idx]`, `get_unchecked`).
    SliceIndex,
    /// Integer division operator `/` or `/=`.
    Division,
    /// Integer remainder operator `%` or `%=`.
    Remainder,
    /// Narrowing primitive cast (`as u8`, `as u16`, `as u32`, `as i8`, `as i16`, `as i32`, `as f32`, `as isize`, `as usize`).
    NarrowingCast,
    /// `RefCell`/`Mutex` dynamic `borrow_mut(...)` trap.
    RefCellBorrow,
    /// `panic!(...)` macro invocation.
    PanicMacro,
    /// `todo!(...)` macro invocation.
    TodoMacro,
    /// `unimplemented!(...)` macro invocation.
    UnimplementedMacro,
    /// `unreachable!(...)` macro invocation.
    UnreachableMacro,
}

/// One reachable trap surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrapSurface {
    /// Normalized relative file path.
    pub file: String,
    /// 1-based line number.
    pub line: usize,
    /// Classification of the trap.
    pub kind: TrapKind,
    /// Trimmed stripped-code snippet on that line.
    pub snippet: String,
}

/// Classification of a preemption/suspension site.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PreemptionKind {
    /// `.await` suspension point of an async state machine.
    AwaitSuspension,
    /// Shared lock acquisition (`.lock`, `.lock_shared`, `.try_lock`,
    /// `.try_read`, `.try_write`, and `.read`/`.write` on a lock-bearing receiver).
    LockAcquire,
}

/// One preemption or lock-acquisition site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreemptionSite {
    /// Normalized relative file path.
    pub file: String,
    /// 1-based line number.
    pub line: usize,
    /// Classification of the site.
    pub kind: PreemptionKind,
    /// Trimmed stripped-code snippet on that line.
    pub snippet: String,
}

/// Lock-acquisition method names always treated as lock acquisitions.
const LOCK_METHODS: [&str; 6] =
    ["lock", "lock_shared", "try_lock", "try_read", "try_write", "lock_blocking"];

/// Read/write methods treated as lock acquisitions only when the receiver or
/// surrounding line names a lock type, keeping file/socket `read`/`write` out.
const AMBIGUOUS_LOCK_METHODS: [&str; 2] = ["read", "write"];

/// Narrowing primitive cast target types (covering 32-bit `wasm32` `usize`/`isize`).
const NARROWING_CAST_TARGETS: [&str; 9] =
    ["u8", "u16", "u32", "i8", "i16", "i32", "f32", "isize", "usize"];

/// Keywords that cannot immediately precede a slice-index `[` token.
const NON_INDEX_KEYWORDS: [&str; 35] = [
    "as",
    "async",
    "await",
    "break",
    "const",
    "continue",
    "crate",
    "dyn",
    "else",
    "enum",
    "extern",
    "fn",
    "for",
    "if",
    "impl",
    "in",
    "let",
    "loop",
    "match",
    "mod",
    "move",
    "mut",
    "pub",
    "ref",
    "return",
    "Self",
    "static",
    "struct",
    "trait",
    "type",
    "unsafe",
    "use",
    "where",
    "while",
    "macro_rules",
];

/// Enumerates every reachable trap surface in one Rust source file.
///
/// `file` is the normalized relative path recorded on every finding;
/// `raw_text` is the raw Rust source.
#[must_use]
pub fn enumerate_traps(file: &str, raw_text: &str) -> Vec<TrapSurface> {
    let stripped = strip_rust_comments_and_literals(raw_text);
    enumerate_traps_from_stripped(file, &stripped)
}

/// Enumerates every reachable trap surface from an already stripped Rust source.
#[must_use]
pub(super) fn enumerate_traps_from_stripped(file: &str, stripped: &str) -> Vec<TrapSurface> {
    let clean_lines: Vec<&str> = stripped.split('\n').collect();
    let snippet_at = |line_no: usize| -> String {
        clean_lines
            .get(line_no.saturating_sub(1))
            .map_or_else(String::new, |s| s.trim().to_owned())
    };
    let tokens = tokenize_with_lines(stripped);
    let mut out: Vec<TrapSurface> = Vec::new();
    let mut push = |line_no: usize, kind: TrapKind| {
        if !out.iter().any(|s| s.line == line_no && s.kind == kind) {
            out.push(TrapSurface {
                file: file.to_owned(),
                line: line_no,
                kind,
                snippet: snippet_at(line_no),
            });
        }
    };

    for idx in 0..tokens.len() {
        let tok = &tokens[idx];
        match tok.text.as_str() {
            "." => {
                if let Some((method, method_line)) = method_call_at(&tokens, idx) {
                    if let Some(kind) = classify_trap_method(method) {
                        push(method_line, kind);
                    }
                }
            }
            "panic" | "todo" | "unimplemented" | "unreachable" if is_macro_at(&tokens, idx) => {
                let kind = match tok.text.as_str() {
                    "panic" => TrapKind::PanicMacro,
                    "todo" => TrapKind::TodoMacro,
                    "unimplemented" => TrapKind::UnimplementedMacro,
                    _ => TrapKind::UnreachableMacro,
                };
                push(tok.line, kind);
            }
            "[" if is_slice_index_at(&tokens, idx) => {
                push(tok.line, TrapKind::SliceIndex);
            }
            "/" => {
                let next = tokens.get(idx + 1).map_or("", |t| t.text.as_str());
                if next != "/" && next != "*" {
                    push(tok.line, TrapKind::Division);
                }
            }
            "%" => {
                push(tok.line, TrapKind::Remainder);
            }
            "as" if tokens
                .get(idx + 1)
                .is_some_and(|next| NARROWING_CAST_TARGETS.contains(&next.text.as_str())) =>
            {
                push(tok.line, TrapKind::NarrowingCast);
            }
            other
                if (other.eq_ignore_ascii_case("process")
                    || other.eq_ignore_ascii_case("intrinsics"))
                    && is_abort_path_at(&tokens, idx) =>
            {
                let abort_line = tokens.get(idx + 3).map_or(tok.line, |t| t.line);
                push(abort_line, TrapKind::Abort);
            }
            _ => {}
        }
    }

    out
}

/// Maps every `.await` suspension point and shared lock acquisition in one
/// Rust source file.
///
/// `file` is the normalized relative path recorded on every finding;
/// `raw_text` is the raw Rust source.
#[must_use]
pub fn map_preemption_sites(file: &str, raw_text: &str) -> Vec<PreemptionSite> {
    let stripped = strip_rust_comments_and_literals(raw_text);
    map_preemption_sites_from_stripped(file, &stripped)
}

/// Maps every `.await` suspension point and shared lock acquisition from an
/// already stripped Rust source.
#[must_use]
pub(super) fn map_preemption_sites_from_stripped(
    file: &str,
    stripped: &str,
) -> Vec<PreemptionSite> {
    let clean_lines: Vec<&str> = stripped.split('\n').collect();
    let snippet_at = |line_no: usize| -> String {
        clean_lines
            .get(line_no.saturating_sub(1))
            .map_or_else(String::new, |s| s.trim().to_owned())
    };
    let tokens = tokenize_with_lines(stripped);
    let mut out: Vec<PreemptionSite> = Vec::new();
    let mut push = |line_no: usize, kind: PreemptionKind| {
        if !out.iter().any(|s| s.line == line_no && s.kind == kind) {
            out.push(PreemptionSite {
                file: file.to_owned(),
                line: line_no,
                kind,
                snippet: snippet_at(line_no),
            });
        }
    };

    for idx in 0..tokens.len() {
        if tokens[idx].text != "." {
            continue;
        }
        let Some(next) = tokens.get(idx + 1) else {
            continue;
        };
        if next.text == "await" {
            push(next.line, PreemptionKind::AwaitSuspension);
            continue;
        }
        let Some((method, method_line)) = method_call_at(&tokens, idx) else {
            continue;
        };
        let always_lock = LOCK_METHODS.contains(&method);
        let ambiguous_lock = AMBIGUOUS_LOCK_METHODS.contains(&method)
            && receiver_or_line_is_lock(&tokens, idx, &snippet_at(method_line));
        if always_lock || ambiguous_lock {
            push(method_line, PreemptionKind::LockAcquire);
        }
    }

    out
}

fn classify_trap_method(method: &str) -> Option<TrapKind> {
    match method {
        "unwrap" | "unwrap_unchecked" => Some(TrapKind::Unwrap),
        "expect" => Some(TrapKind::Expect),
        "borrow_mut" => Some(TrapKind::RefCellBorrow),
        "get_unchecked" | "get_unchecked_mut" => Some(TrapKind::SliceIndex),
        "unchecked_div" => Some(TrapKind::Division),
        "unchecked_rem" => Some(TrapKind::Remainder),
        "unchecked_add" | "unchecked_sub" | "unchecked_mul" | "unchecked_shl" | "unchecked_shr"
        | "unchecked_neg" => Some(TrapKind::Abort),
        _ => None,
    }
}

fn method_call_at(tokens: &[SpannedToken], dot_idx: usize) -> Option<(&str, usize)> {
    let method = tokens.get(dot_idx + 1)?;
    if !is_valid_rust_ident(&method.text) {
        return None;
    }
    let after_turbofish = skip_optional_turbofish(tokens, dot_idx + 2);
    if tokens.get(after_turbofish).is_some_and(|t| t.text == "(") {
        Some((method.text.as_str(), method.line))
    } else {
        None
    }
}

pub(super) fn skip_optional_turbofish(tokens: &[SpannedToken], start: usize) -> usize {
    if tokens.get(start).is_some_and(|t| t.text == ":")
        && tokens.get(start + 1).is_some_and(|t| t.text == ":")
        && tokens.get(start + 2).is_some_and(|t| t.text == "<")
    {
        let mut depth = 1usize;
        let mut cursor = start + 3;
        while let Some(tok) = tokens.get(cursor) {
            match tok.text.as_str() {
                "<" => depth += 1,
                ">" => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return cursor + 1;
                    }
                }
                ";" | "{" | "}" => return start,
                _ => {}
            }
            cursor += 1;
        }
    }
    start
}

fn is_macro_at(tokens: &[SpannedToken], ident_idx: usize) -> bool {
    tokens.get(ident_idx + 1).is_some_and(|t| t.text == "!")
        && tokens
            .get(ident_idx + 2)
            .is_some_and(|t| matches!(t.text.as_str(), "(" | "[" | "{"))
}

fn is_abort_path_at(tokens: &[SpannedToken], idx: usize) -> bool {
    tokens.get(idx + 1).is_some_and(|t| t.text == ":")
        && tokens.get(idx + 2).is_some_and(|t| t.text == ":")
        && tokens.get(idx + 3).is_some_and(|t| t.text.eq_ignore_ascii_case("abort"))
}

fn is_slice_index_at(tokens: &[SpannedToken], open_idx: usize) -> bool {
    if open_idx == 0 {
        return false;
    }
    let prev = tokens[open_idx - 1].text.as_str();
    let prev_can_index = (is_valid_rust_ident(prev) && !NON_INDEX_KEYWORDS.contains(&prev))
        || prev == "]"
        || prev == ")";
    if !prev_can_index {
        return false;
    }

    let mut depth = 1usize;
    let mut cursor = open_idx + 1;
    let mut saw_inner_token = false;
    while let Some(tok) = tokens.get(cursor) {
        match tok.text.as_str() {
            "[" => {
                depth += 1;
                saw_inner_token = true;
            }
            "]" => {
                depth -= 1;
                if depth == 0 {
                    return saw_inner_token;
                }
                saw_inner_token = true;
            }
            ";" | "," if depth == 1 => return false,
            _ => {
                saw_inner_token = true;
            }
        }
        cursor += 1;
    }
    false
}

fn receiver_or_line_is_lock(tokens: &[SpannedToken], dot_idx: usize, line_snippet: &str) -> bool {
    let line_lower = line_snippet.to_lowercase();
    if line_lower.contains("rwlock") || line_lower.contains("lock") {
        return true;
    }
    let mut cursor = dot_idx;
    while cursor > 0 {
        cursor -= 1;
        let text = tokens[cursor].text.as_str();
        if matches!(text, ";" | "{" | "}" | "=" | "(" | ",") {
            break;
        }
        let lower = text.to_lowercase();
        if lower.contains("rwlock") || lower.contains("lock") {
            return true;
        }
    }
    false
}
