//! Typed lexical state machine for Rust source masking.
//!
//! Companion to the always-lossless [`super::strip_rust_comments_and_literals`]:
//! this module masks the same constructs (line comments, nested block
//! comments, escaped strings, raw strings, char literals) while preserving
//! 1-to-1 line numbers, but *refuses* — with a typed error naming the line
//! where the construct opened — when a block comment, string literal, raw
//! string, or escaped char literal is never closed before end of input.
//! Unterminated constructs on an assurance target are adversarial inputs and
//! must fail closed, never silently pass through.

use super::push_masked;

/// A typed refusal for a Rust construct the lexical state machine cannot
/// close before end of input.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(
    clippy::enum_variant_names,
    reason = "Preserves the public Unterminated* variant names tethered by integration tests."
)]
pub enum LexicalError {
    /// A `/*` block comment (possibly nested) never closed before EOF.
    UnterminatedBlockComment {
        /// 1-based line where the outermost block comment opened.
        line: usize,
    },
    /// A `"..."` string literal never closed before EOF.
    UnterminatedString {
        /// 1-based line where the string literal opened.
        line: usize,
    },
    /// An `r#"..."#`-style raw string literal never closed before EOF.
    UnterminatedRawString {
        /// 1-based line where the raw string literal opened.
        line: usize,
        /// Number of `#` following the opening quote.
        hash_count: usize,
    },
    /// An escaped char literal (`'\u{...}'`, `'\n'`, `'\\''`) never closed
    /// before EOF.
    UnterminatedCharLiteral {
        /// 1-based line where the char literal opened.
        line: usize,
    },
}

impl core::fmt::Display for LexicalError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::UnterminatedBlockComment { line } => {
                write!(f, "unterminated block comment opened at line {line}")
            }
            Self::UnterminatedString { line } => {
                write!(f, "unterminated string literal opened at line {line}")
            }
            Self::UnterminatedRawString { line, hash_count } => {
                write!(f, "unterminated raw string ({hash_count} hashes) opened at line {line}")
            }
            Self::UnterminatedCharLiteral { line } => {
                write!(f, "unterminated escaped char literal opened at line {line}")
            }
        }
    }
}

impl std::error::Error for LexicalError {}

/// Maximum number of characters scanned for the closing quote of an escaped
/// char literal after the escaped character before refusing.
const CHAR_LITERAL_MAX_SCAN: usize = 16;

/// Strips Rust comments and string/char literals while preserving line
/// numbers, refusing unterminated constructs with a typed error.
///
/// Masking behavior aligns with [`super::strip_rust_comments_and_literals`] on
/// any valid input: every masked character becomes `' '` and every `'\n'` is
/// preserved, so line numbers stay 1-to-1 with `src`.
///
/// # Errors
/// Returns [`LexicalError::UnterminatedBlockComment`],
/// [`LexicalError::UnterminatedString`],
/// [`LexicalError::UnterminatedRawString`], or
/// [`LexicalError::UnterminatedCharLiteral`] when the corresponding construct
/// opens and never closes before end of input.
pub fn strip_checked(src: &str) -> Result<String, LexicalError> {
    let chars: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
    let mut idx = 0usize;
    let mut line = 1usize;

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
            idx = consume_checked_block_comment(&chars, idx, line, &mut out, &mut line)?;
            continue;
        }
        if let Some(consumed) =
            try_consume_checked_raw_string(&chars, idx, line, &mut out, &mut line)?
        {
            idx = consumed;
            continue;
        }
        if is_prefixed_string_start(&chars, idx) {
            out.push(' ');
            idx = consume_checked_string(&chars, idx + 1, line, &mut out, &mut line)?;
            continue;
        }
        if ch == '"' {
            idx = consume_checked_string(&chars, idx, line, &mut out, &mut line)?;
            continue;
        }
        if is_byte_char_start(&chars, idx) {
            if let Some(consumed) =
                try_consume_checked_char_literal(&chars, idx + 1, line, &mut out, true)?
            {
                idx = consumed;
                continue;
            }
        }
        if let Some(consumed) =
            try_consume_checked_char_literal(&chars, idx, line, &mut out, false)?
        {
            idx = consumed;
            continue;
        }
        if ch == '\n' {
            line += 1;
        }
        out.push(ch);
        idx += 1;
    }

    Ok(out)
}

/// Strips ONLY line and block comments from `src` while preserving all string,
/// raw string, and char literals verbatim (1-to-1 char count and line numbers).
///
/// Used by ABI inspection so `// extern "C"` comments cannot trigger false
/// positives and `"/*"` inside strings cannot open a comment.
pub(super) fn strip_comments_preserving_strings(src: &str) -> String {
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
            idx = copy_masked_block_comment(&chars, idx, &mut out);
            continue;
        }
        if let Some(end) = find_raw_string_end(&chars, idx) {
            for &c in &chars[idx..end] {
                out.push(c);
            }
            idx = end;
            continue;
        }
        if is_prefixed_string_start(&chars, idx) {
            out.push(ch);
            idx = copy_normal_string(&chars, idx + 1, &mut out);
            continue;
        }
        if ch == '"' {
            idx = copy_normal_string(&chars, idx, &mut out);
            continue;
        }
        if let Some(end) = find_char_literal_end(&chars, idx) {
            for &c in &chars[idx..end] {
                out.push(c);
            }
            idx = end;
            continue;
        }
        out.push(ch);
        idx += 1;
    }

    out
}

fn is_prefixed_string_start(chars: &[char], idx: usize) -> bool {
    let prev_is_ident =
        idx > 0 && chars.get(idx - 1).copied().is_some_and(super::is_ident_continue);
    !prev_is_ident
        && matches!(chars.get(idx), Some(&'b' | &'c'))
        && chars.get(idx + 1) == Some(&'"')
}

fn is_byte_char_start(chars: &[char], idx: usize) -> bool {
    let prev_is_ident =
        idx > 0 && chars.get(idx - 1).copied().is_some_and(super::is_ident_continue);
    !prev_is_ident && chars.get(idx) == Some(&'b') && chars.get(idx + 1) == Some(&'\'')
}

fn consume_checked_block_comment(
    chars: &[char],
    start: usize,
    start_line: usize,
    out: &mut String,
    line: &mut usize,
) -> Result<usize, LexicalError> {
    out.push(' ');
    out.push(' ');
    let mut idx = start + 2;
    let mut depth = 1usize;

    while depth > 0 {
        let Some(&ch) = chars.get(idx) else {
            return Err(LexicalError::UnterminatedBlockComment { line: start_line });
        };
        if ch == '/' && chars.get(idx + 1) == Some(&'*') {
            out.push(' ');
            out.push(' ');
            depth += 1;
            idx += 2;
        } else if ch == '*' && chars.get(idx + 1) == Some(&'/') {
            out.push(' ');
            out.push(' ');
            depth -= 1;
            idx += 2;
        } else {
            if ch == '\n' {
                *line += 1;
            }
            push_masked(out, ch);
            idx += 1;
        }
    }
    Ok(idx)
}

fn try_consume_checked_raw_string(
    chars: &[char],
    start: usize,
    start_line: usize,
    out: &mut String,
    line: &mut usize,
) -> Result<Option<usize>, LexicalError> {
    if start > 0 && chars.get(start - 1).copied().is_some_and(super::is_ident_continue) {
        return Ok(None);
    }

    let prefix_len = if chars.get(start) == Some(&'r') {
        1
    } else if matches!(chars.get(start), Some(&'b' | &'c')) && chars.get(start + 1) == Some(&'r') {
        2
    } else {
        return Ok(None);
    };

    let mut hash_count = 0usize;
    let mut probe = start + prefix_len;
    while chars.get(probe) == Some(&'#') {
        hash_count += 1;
        probe += 1;
    }
    if chars.get(probe) != Some(&'"') {
        return Ok(None);
    }

    for _ in start..=probe {
        out.push(' ');
    }
    let mut idx = probe + 1;

    while let Some(&ch) = chars.get(idx) {
        if ch == '"' {
            let closes = (1..=hash_count).all(|offset| chars.get(idx + offset) == Some(&'#'));
            if closes {
                for _ in 0..=hash_count {
                    out.push(' ');
                }
                return Ok(Some(idx + 1 + hash_count));
            }
        }
        if ch == '\n' {
            *line += 1;
            out.push('\n');
        } else {
            out.push(' ');
        }
        idx += 1;
    }

    Err(LexicalError::UnterminatedRawString { line: start_line, hash_count })
}

fn consume_checked_string(
    chars: &[char],
    start: usize,
    start_line: usize,
    out: &mut String,
    line: &mut usize,
) -> Result<usize, LexicalError> {
    out.push(' ');
    let mut idx = start + 1;

    while let Some(&ch) = chars.get(idx) {
        if ch == '\\' {
            out.push(' ');
            idx += 1;
            if let Some(&escaped) = chars.get(idx) {
                if escaped == '\n' {
                    *line += 1;
                }
                push_masked(out, escaped);
                idx += 1;
            }
        } else if ch == '"' {
            out.push(' ');
            return Ok(idx + 1);
        } else {
            if ch == '\n' {
                *line += 1;
            }
            push_masked(out, ch);
            idx += 1;
        }
    }

    Err(LexicalError::UnterminatedString { line: start_line })
}

fn try_consume_checked_char_literal(
    chars: &[char],
    start: usize,
    start_line: usize,
    out: &mut String,
    has_byte_prefix: bool,
) -> Result<Option<usize>, LexicalError> {
    if chars.get(start) != Some(&'\'') {
        return Ok(None);
    }
    let Some(&first) = chars.get(start + 1) else {
        return Ok(None);
    };
    if first == '\n' || first == '\'' {
        return Ok(None);
    }

    if first != '\\' {
        if chars.get(start + 2) == Some(&'\'') {
            if has_byte_prefix {
                out.push(' ');
            }
            out.push(' ');
            out.push(' ');
            out.push(' ');
            return Ok(Some(start + 3));
        }
        return Ok(None);
    }

    let Some(&escaped) = chars.get(start + 2) else {
        return Err(LexicalError::UnterminatedCharLiteral { line: start_line });
    };
    if escaped == '\n' {
        return Err(LexicalError::UnterminatedCharLiteral { line: start_line });
    }

    let mut idx = start + 3;
    let max_scan = idx + CHAR_LITERAL_MAX_SCAN;
    while idx < max_scan {
        let Some(&ch) = chars.get(idx) else {
            return Err(LexicalError::UnterminatedCharLiteral { line: start_line });
        };
        if ch == '\n' {
            return Err(LexicalError::UnterminatedCharLiteral { line: start_line });
        }
        if ch == '\'' {
            if has_byte_prefix {
                out.push(' ');
            }
            for _ in start..=idx {
                out.push(' ');
            }
            return Ok(Some(idx + 1));
        }
        idx += 1;
    }

    Err(LexicalError::UnterminatedCharLiteral { line: start_line })
}

fn copy_masked_block_comment(chars: &[char], start: usize, out: &mut String) -> usize {
    out.push(' ');
    out.push(' ');
    let mut idx = start + 2;
    let mut depth = 1usize;

    while depth > 0 {
        let Some(&ch) = chars.get(idx) else {
            break;
        };
        if ch == '/' && chars.get(idx + 1) == Some(&'*') {
            out.push(' ');
            out.push(' ');
            depth += 1;
            idx += 2;
        } else if ch == '*' && chars.get(idx + 1) == Some(&'/') {
            out.push(' ');
            out.push(' ');
            depth -= 1;
            idx += 2;
        } else {
            push_masked(out, ch);
            idx += 1;
        }
    }
    idx
}

fn find_raw_string_end(chars: &[char], start: usize) -> Option<usize> {
    if start > 0 && chars.get(start - 1).copied().is_some_and(super::is_ident_continue) {
        return None;
    }
    let prefix_len = if chars.get(start) == Some(&'r') {
        1
    } else if matches!(chars.get(start), Some(&'b' | &'c')) && chars.get(start + 1) == Some(&'r') {
        2
    } else {
        return None;
    };

    let mut hash_count = 0usize;
    let mut probe = start + prefix_len;
    while chars.get(probe) == Some(&'#') {
        hash_count += 1;
        probe += 1;
    }
    if chars.get(probe) != Some(&'"') {
        return None;
    }

    let mut idx = probe + 1;
    while let Some(&ch) = chars.get(idx) {
        if ch == '"' && (1..=hash_count).all(|offset| chars.get(idx + offset) == Some(&'#')) {
            return Some(idx + 1 + hash_count);
        }
        idx += 1;
    }
    Some(idx)
}

fn copy_normal_string(chars: &[char], start: usize, out: &mut String) -> usize {
    out.push('"');
    let mut idx = start + 1;
    while let Some(&ch) = chars.get(idx) {
        out.push(ch);
        if ch == '\\' {
            idx += 1;
            if let Some(&escaped) = chars.get(idx) {
                out.push(escaped);
                idx += 1;
            }
        } else if ch == '"' {
            return idx + 1;
        } else {
            idx += 1;
        }
    }
    idx
}

fn find_char_literal_end(chars: &[char], start: usize) -> Option<usize> {
    if chars.get(start) != Some(&'\'') {
        return None;
    }
    let first = *chars.get(start + 1)?;
    if first == '\n' || first == '\'' {
        return None;
    }
    if first != '\\' {
        return (chars.get(start + 2) == Some(&'\'')).then_some(start + 3);
    }
    let &escaped = chars.get(start + 2)?;
    if escaped == '\n' {
        return None;
    }
    let mut idx = start + 3;
    let max_scan = idx + CHAR_LITERAL_MAX_SCAN;
    while idx < max_scan {
        let &ch = chars.get(idx)?;
        if ch == '\n' {
            return None;
        }
        if ch == '\'' {
            return Some(idx + 1);
        }
        idx += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::strip_checked;
    use super::LexicalError;

    #[test]
    fn clean_source_matches_lossless_stripper_line_counts() {
        let src = "pub fn f<'a>(x: &'a str) -> &'a str {\n    // note\n    let s = r#\"raw\"#;\n    x\n}\n";
        let stripped = strip_checked(src).unwrap_or_default();
        assert_eq!(stripped.matches('\n').count(), src.matches('\n').count());
        assert!(stripped.contains("pub fn f<'a>(x: &'a str) -> &'a str"));
    }

    #[test]
    fn unescaped_and_escaped_char_literals_and_bc_prefixes_mask_cleanly() -> Result<(), LexicalError>
    {
        let src = "let q = '\"'; let c = '\\''; let b = b'\"'; let bs = b\"hi\"; let cs = c\"hi\"; unsafe { 1 };";
        let stripped = strip_checked(src)?;
        assert_eq!(stripped.matches('\n').count(), src.matches('\n').count());
        assert!(stripped.contains("unsafe { 1 };"));
        assert!(!stripped.contains("hi"));
        Ok(())
    }

    #[test]
    fn unterminated_constructs_fail_with_typed_errors() {
        assert_eq!(
            strip_checked("/* open"),
            Err(LexicalError::UnterminatedBlockComment { line: 1 })
        );
        assert_eq!(
            strip_checked("let a = 1;\n/* multi\nline"),
            Err(LexicalError::UnterminatedBlockComment { line: 2 })
        );
        assert_eq!(
            strip_checked("let s = \"oops"),
            Err(LexicalError::UnterminatedString { line: 1 })
        );
        assert_eq!(
            strip_checked("let s = r#\"oops"),
            Err(LexicalError::UnterminatedRawString { line: 1, hash_count: 1 })
        );
        assert_eq!(
            strip_checked("let c = '\\u{1F600}"),
            Err(LexicalError::UnterminatedCharLiteral { line: 1 })
        );
        assert_eq!(
            strip_checked("let c = '\\'';\nlet d = b'\\"),
            Err(LexicalError::UnterminatedCharLiteral { line: 2 })
        );
    }
}
