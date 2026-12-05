//! Core diagnostic logic — shared between the minimal and lsp-max-runtime servers.
//!
//! The scanner is a small, line-oriented TOML subset reader: it understands comments,
//! quoted keys, dotted keys, table headers, and multi-line values closely enough to
//! locate every form in which `chicago-tdd-tools` can be declared as a non-dev dependency.

use std::collections::HashMap;

/// A violation found in a `Cargo.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    /// 0-indexed line number.
    pub line: u32,
    /// 0-indexed start column, in UTF-16 code units (the LSP default encoding).
    pub char_start: u32,
    /// 0-indexed end column, in UTF-16 code units.
    pub char_end: u32,
    /// The diagnostic code string.
    pub code: &'static str,
    /// Human-readable message.
    pub message: &'static str,
    /// The law text shown on hover — the canonical reason this is forbidden.
    pub law_text: &'static str,
    /// Canonical fix guidance for code actions / hover detail.
    pub fix_guidance: &'static str,
    /// Half-open `[start, end)` line ranges whose removal deletes the dependency declaration.
    pub remove_lines: Vec<(u32, u32)>,
}

const CODE: &str = "CTDD-DEV-001";
const MESSAGE: &str = "`chicago-tdd-tools` must only appear in [dev-dependencies], \
    not in [dependencies]. It is a test-only library and must \
    never be distributed as part of a published crate.";
const LAW: &str = "Chicago TDD Law §DEV-001: Test-only libraries must not appear \
    in [dependencies]. A crate that pulls chicago-tdd-tools into its published \
    dependency graph contaminates downstream consumers with test infrastructure.";
const FIX: &str = "Move `chicago-tdd-tools` from [dependencies] to [dev-dependencies].";

// ── Lexing helpers ────────────────────────────────────────────────────────────

/// Characters of `s` that lie outside quoted strings, with their byte offsets.
fn unquoted(s: &str) -> Vec<(usize, char)> {
    let mut out = Vec::new();
    let mut it = s.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        match c {
            '"' => {
                while let Some((_, d)) = it.next() {
                    if d == '\\' {
                        it.next();
                    } else if d == '"' {
                        break;
                    }
                }
            }
            '\'' => {
                for (_, d) in it.by_ref() {
                    if d == '\'' {
                        break;
                    }
                }
            }
            _ => out.push((i, c)),
        }
    }
    out
}

/// Net count of opened-minus-closed `[`/`{` outside strings.
fn bracket_delta(s: &str) -> i32 {
    unquoted(s).iter().fold(0, |d, &(_, c)| match c {
        '[' | '{' => d + 1,
        ']' | '}' => d - 1,
        _ => d,
    })
}

/// Split `key = value` at the first `=` outside strings.
fn split_eq(s: &str) -> Option<(&str, &str)> {
    let (i, _) = unquoted(s).into_iter().find(|&(_, c)| c == '=')?;
    Some((&s[..i], &s[i + 1..]))
}

/// Parse a (possibly dotted, possibly quoted) TOML key into its segments.
fn parse_key_path(k: &str) -> Vec<String> {
    let mut segs = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for c in k.chars() {
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                } else {
                    cur.push(c);
                }
            }
            None => match c {
                '"' | '\'' => quote = Some(c),
                '.' => segs.push(std::mem::take(&mut cur).trim().to_string()),
                _ => cur.push(c),
            },
        }
    }
    segs.push(cur.trim().to_string());
    segs
}

fn is_ctt(name: &str) -> bool {
    name == "chicago-tdd-tools" || name == "chicago_tdd_tools"
}

/// True if `v` is a string literal naming the crate.
fn value_is_ctt(v: &str) -> bool {
    is_ctt(v.trim().trim_matches(|c| c == '"' || c == '\''))
}

/// True if inline table text contains `package = "chicago-tdd-tools"`.
fn inline_package_is_ctt(v: &str) -> bool {
    let mut from = 0;
    while let Some(rel) = v[from..].find("package") {
        let at = from + rel;
        let after = at + "package".len();
        from = after;
        let prev_ok = v[..at]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_alphanumeric() || c == '-' || c == '_'));
        if !prev_ok {
            continue;
        }
        if let Some(rest) = v[after..].trim_start().strip_prefix('=') {
            let rest = rest.trim_start();
            if let Some(q) = rest.chars().next().filter(|c| *c == '"' || *c == '\'') {
                if let Some(end) = rest[1..].find(q) {
                    if is_ctt(&rest[1..1 + end]) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// Number of leading path segments that form a non-dev dependency table, if any.
fn dep_base_len(path: &[String]) -> Option<usize> {
    match path {
        [a, ..] if a == "dependencies" => Some(1),
        [a, b, ..] if a == "workspace" && b == "dependencies" => Some(2),
        [a, _, c, ..] if a == "target" && c == "dependencies" => Some(3),
        _ => None,
    }
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn to_u32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// Locate `needle` in `line` (searching after `after` when given); returns UTF-16 columns.
fn locate(line: &str, needle: &str, after: Option<&str>) -> (u32, u32) {
    let base = after.and_then(|a| line.find(a).map(|i| i + a.len())).unwrap_or(0);
    match line[base..].find(needle) {
        Some(rel) => {
            let start = utf16_len(&line[..base + rel]);
            (to_u32(start), to_u32(start + utf16_len(needle)))
        }
        None => {
            let indent = line.len() - line.trim_start().len();
            (to_u32(utf16_len(&line[..indent])), to_u32(utf16_len(line.trim_end())))
        }
    }
}

// ── Scanner ───────────────────────────────────────────────────────────────────

enum Item {
    Header { line: usize, path: Vec<String>, array: bool },
    Entry { line: usize, end: usize, key: Vec<String>, value: String },
}

/// Reduce one physical line to its structural text: comments dropped, multi-line
/// string spans (`"""` / `'''`) collapsed to `""`. `ml` carries the open delimiter
/// across lines.
fn sanitize(line: &str, ml: &mut Option<&'static str>) -> String {
    let mut out = String::new();
    let mut rest = line;
    loop {
        if let Some(delim) = *ml {
            match rest.find(delim) {
                Some(i) => {
                    *ml = None;
                    out.push_str("\"\"");
                    rest = &rest[i + 3..];
                }
                None => return out,
            }
            continue;
        }
        let Some(c) = rest.chars().next() else { return out };
        match c {
            '#' => return out,
            '"' | '\'' => {
                let triple = if c == '"' { "\"\"\"" } else { "'''" };
                if rest.starts_with(triple) {
                    *ml = Some(if c == '"' { "\"\"\"" } else { "'''" });
                    rest = &rest[3..];
                    continue;
                }
                let mut end = rest.len();
                let mut it = rest.char_indices().skip(1);
                while let Some((i, d)) = it.next() {
                    if c == '"' && d == '\\' {
                        it.next();
                    } else if d == c {
                        end = i + 1;
                        break;
                    }
                }
                out.push_str(&rest[..end]);
                rest = &rest[end..];
            }
            _ => {
                out.push(c);
                rest = &rest[c.len_utf8()..];
            }
        }
    }
}

fn tokenize(text: &str) -> (Vec<Item>, usize) {
    let mut items = Vec::new();
    let mut depth = 0i32;
    let mut n_lines = 0;
    let mut ml: Option<&'static str> = None;
    for (idx, raw) in text.lines().enumerate() {
        n_lines = idx + 1;
        let was_ml = ml.is_some();
        let sanitized = sanitize(raw, &mut ml);
        let s = sanitized.as_str();
        if depth > 0 || was_ml {
            depth += bracket_delta(s);
            if let Some(Item::Entry { end, value, .. }) = items.last_mut() {
                *end = idx + 1;
                value.push(' ');
                value.push_str(s.trim());
            }
            continue;
        }
        let t = s.trim();
        if t.is_empty() {
            continue;
        }
        if t.starts_with('[') {
            let array = t.starts_with("[[");
            let (open, close) = if array { (2, 2) } else { (1, 1) };
            let inner = if t.len() >= open + close && t.ends_with(']') {
                &t[open..t.len() - close]
            } else {
                &t[open.min(t.len())..]
            };
            items.push(Item::Header { line: idx, path: parse_key_path(inner), array });
        } else if let Some((k, v)) = split_eq(s) {
            depth = bracket_delta(v).max(0);
            items.push(Item::Entry {
                line: idx,
                end: idx + 1,
                key: parse_key_path(k),
                value: v.trim().to_string(),
            });
        }
    }
    (items, n_lines)
}

/// Scan `Cargo.toml` text and return all violations.
pub fn find_violations(text: &str) -> Vec<Violation> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let lines: Vec<&str> = text.lines().collect();
    let (items, n_lines) = tokenize(text);
    let mut violations: Vec<Violation> = Vec::new();
    let mut index: HashMap<Vec<String>, usize> = HashMap::new();

    // Section ends: a header's section runs to the next header (or EOF).
    let header_lines: Vec<usize> = items
        .iter()
        .filter_map(|i| match i {
            Item::Header { line, .. } => Some(*line),
            Item::Entry { .. } => None,
        })
        .collect();
    let next_header =
        |line: usize| header_lines.iter().copied().find(|&h| h > line).unwrap_or(n_lines);
    // A header table's removable extent: through its last entry (including continuation
    // lines), never the trailing blank/comment lines that precede the next section.
    let section_end = |line: usize| {
        let limit = next_header(line);
        items
            .iter()
            .filter_map(|i| match i {
                Item::Entry { line: l, end, .. } if *l > line && *l < limit => Some(*end),
                _ => None,
            })
            .max()
            .unwrap_or(line + 1)
    };

    let mut record = |key: Vec<String>, line: usize, cols: (u32, u32), range: (usize, usize)| {
        let range = (to_u32(range.0), to_u32(range.1));
        if let Some(&i) = index.get(&key) {
            if !violations[i].remove_lines.contains(&range) {
                violations[i].remove_lines.push(range);
            }
        } else {
            index.insert(key, violations.len());
            violations.push(Violation {
                line: to_u32(line),
                char_start: cols.0,
                char_end: cols.1,
                code: CODE,
                message: MESSAGE,
                law_text: LAW,
                fix_guidance: FIX,
                remove_lines: vec![range],
            });
        }
    };

    let mut flagged: Vec<Vec<String>> = Vec::new();
    let mut cur: Vec<String> = Vec::new();
    let mut cur_line = 0usize;
    for item in &items {
        match item {
            Item::Header { line, path, array } => {
                cur = path.clone();
                cur_line = *line;
                if *array {
                    cur.clear();
                    cur.push(String::from("[[array]]"));
                    continue;
                }
                if let Some(n) = dep_base_len(path) {
                    if path.len() > n && is_ctt(&path[n]) {
                        let cols = locate(lines[*line], &path[n], None);
                        record(path[..=n].to_vec(), *line, cols, (*line, section_end(*line)));
                    }
                }
            }
            Item::Entry { line, end, key, value } => {
                let mut full = cur.clone();
                full.extend(key.iter().cloned());
                let Some(n) = dep_base_len(&full) else { continue };
                if full.len() <= n {
                    continue;
                }
                let name = &full[n];
                let in_table = cur.len() > n;
                if in_table && is_ctt(&cur[n]) {
                    continue; // covered by the table header
                }
                let raw = lines[*line];
                let (cols, range) = if !in_table && is_ctt(name) {
                    (locate(raw, name, None), (*line, *end))
                } else if full.len() == n + 2 && full[n + 1] == "package" && value_is_ctt(value) {
                    let lit = value.trim().trim_matches(|c| c == '"' || c == '\'');
                    let range =
                        if in_table { (cur_line, section_end(cur_line)) } else { (*line, *end) };
                    (locate(raw, lit, Some("package")), range)
                } else if full.len() == n + 1 && inline_package_is_ctt(value) {
                    let needle = if raw.contains("chicago_tdd_tools") {
                        "chicago_tdd_tools"
                    } else {
                        "chicago-tdd-tools"
                    };
                    (locate(raw, needle, Some("package")), (*line, *end))
                } else {
                    continue;
                };
                flagged.push(full[..=n].to_vec());
                record(full[..=n].to_vec(), *line, cols, range);
            }
        }
    }

    // Sibling dotted keys (`ctt.version = ...`) of a flagged dependency must go with it,
    // contiguous or not, or the quickfix leaves a dependency on the rename key behind.
    let mut cur: Vec<String> = Vec::new();
    for item in &items {
        match item {
            Item::Header { path, array, .. } => {
                if *array {
                    cur = vec![String::from("[[array]]")];
                } else {
                    cur.clone_from(path);
                }
            }
            Item::Entry { line, end, key, .. } => {
                let mut full = cur.clone();
                full.extend(key.iter().cloned());
                let Some(n) = dep_base_len(&full) else { continue };
                if cur.len() > n || full.len() <= n + 1 {
                    continue; // inside a header table, or not a dotted key
                }
                let prefix = full[..=n].to_vec();
                if flagged.contains(&prefix) {
                    let cols = locate(lines[*line], &full[n], None);
                    record(prefix, *line, cols, (*line, *end));
                }
            }
        }
    }
    violations
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::find_violations;

    #[test]
    fn no_violation_when_dev_dependency() {
        let toml = "[dev-dependencies]\nchicago-tdd-tools = { path = \"..\" }\n";
        assert!(find_violations(toml).is_empty());
    }

    #[test]
    fn violation_when_in_dependencies() {
        let toml = "[dependencies]\nchicago-tdd-tools = { path = \"..\" }\n";
        let v = find_violations(toml);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].code, "CTDD-DEV-001");
        assert_eq!(v[0].line, 1);
        assert_eq!(v[0].remove_lines, vec![(1, 2)]);
    }

    #[test]
    fn no_violation_for_unrelated_deps() {
        let toml = "[dependencies]\nserde = \"1\"\ntokio = \"1\"\n";
        assert!(find_violations(toml).is_empty());
    }

    #[test]
    fn only_dependencies_section_flagged_not_dev() {
        let toml = "[dependencies]\nchicago-tdd-tools = \"26.6.12\"\n\
                    [dev-dependencies]\nchicago-tdd-tools = \"26.6.12\"\n";
        let v = find_violations(toml);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].line, 1);
    }

    #[test]
    fn underscore_variant_also_caught() {
        let toml = "[dependencies]\nchicago_tdd_tools = { path = \"..\" }\n";
        assert_eq!(find_violations(toml).len(), 1);
    }

    #[test]
    fn violation_carries_law_text_and_fix() {
        let toml = "[dependencies]\nchicago-tdd-tools = \"26.6.12\"\n";
        let v = find_violations(toml);
        assert!(!v[0].law_text.is_empty());
        assert!(v[0].fix_guidance.contains("dev-dependencies"));
    }

    #[test]
    fn target_cfg_dependencies_flagged() {
        let toml = "[target.'cfg(unix)'.dependencies]\nchicago-tdd-tools = \"1\"\n";
        let v = find_violations(toml);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].line, 1);
        let toml = "[target.'cfg(unix)'.dev-dependencies]\nchicago-tdd-tools = \"1\"\n";
        assert!(find_violations(toml).is_empty());
    }

    #[test]
    fn workspace_dependencies_flagged() {
        let toml = "[workspace.dependencies]\nchicago-tdd-tools = \"1\"\n";
        assert_eq!(find_violations(toml).len(), 1);
    }

    #[test]
    fn dotted_table_flagged_and_removal_spans_table() {
        let toml = "[dependencies.chicago-tdd-tools]\nversion = \"1\"\nfeatures = [\"a\"]\n\
                    [dev-dependencies]\nx = \"1\"\n";
        let v = find_violations(toml);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].line, 0);
        assert_eq!(v[0].char_start, 14);
        assert_eq!(v[0].remove_lines, vec![(0, 3)]);
    }

    #[test]
    fn dotted_dev_table_not_flagged() {
        let toml = "[dev-dependencies.chicago-tdd-tools]\nversion = \"1\"\n";
        assert!(find_violations(toml).is_empty());
    }

    #[test]
    fn inline_dotted_workspace_key_flagged() {
        let toml = "[dependencies]\nchicago-tdd-tools.workspace = true\n";
        let v = find_violations(toml);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].line, 1);
        assert_eq!(v[0].char_start, 0);
        assert_eq!(v[0].char_end, 17);
    }

    #[test]
    fn multiple_dotted_lines_merge_into_one_violation() {
        let toml = "[dependencies]\nchicago-tdd-tools.workspace = true\nchicago-tdd-tools.optional = true\n";
        let v = find_violations(toml);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].remove_lines, vec![(1, 2), (2, 3)]);
    }

    #[test]
    fn package_rename_inline_flagged() {
        let toml = "[dependencies]\nctt = { package = \"chicago-tdd-tools\", version = \"1\" }\n";
        let v = find_violations(toml);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].line, 1);
    }

    #[test]
    fn package_rename_in_table_flagged() {
        let toml = "[dependencies.ctt]\npackage = \"chicago-tdd-tools\"\nversion = \"1\"\n";
        let v = find_violations(toml);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].remove_lines, vec![(0, 3)]);
    }

    #[test]
    fn package_rename_dotted_key_flagged() {
        let toml = "[dependencies]\nctt.package = \"chicago-tdd-tools\"\n";
        assert_eq!(find_violations(toml).len(), 1);
    }

    #[test]
    fn package_rename_in_dev_not_flagged() {
        let toml = "[dev-dependencies]\nctt = { package = \"chicago-tdd-tools\" }\n";
        assert!(find_violations(toml).is_empty());
    }

    #[test]
    fn header_with_trailing_comment_recognised() {
        let toml = "[dependencies] # runtime\nchicago-tdd-tools = \"1\"\n\
                    [dev-dependencies] # tests\nchicago-tdd-tools = \"1\"\n";
        let v = find_violations(toml);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].line, 1);
    }

    #[test]
    fn dev_header_with_comment_not_misread_as_bad() {
        let toml = "[dev-dependencies] # tests\nchicago-tdd-tools = \"1\"\n";
        assert!(find_violations(toml).is_empty());
    }

    #[test]
    fn name_in_comment_or_string_not_flagged() {
        let toml = "[dependencies]\n# chicago-tdd-tools = \"1\"\nfoo = \"chicago-tdd-tools\"\n";
        assert!(find_violations(toml).is_empty());
    }

    #[test]
    fn multiline_value_continuation_not_read_as_header() {
        let toml = "[dependencies]\nfoo = { features = [\n  \"a\",\n] }\n[dev-dependencies]\n\
                    chicago-tdd-tools = \"1\"\n";
        assert!(find_violations(toml).is_empty());
        let toml = "[dependencies]\nchicago-tdd-tools = { features = [\n  \"a\",\n] }\n";
        let v = find_violations(toml);
        assert_eq!(v[0].remove_lines, vec![(1, 4)]);
    }

    #[test]
    fn dotted_rename_removes_sibling_keys() {
        let toml = "[dependencies]\nctt.package = \"chicago-tdd-tools\"\nctt.version = \"1\"\n";
        let v = find_violations(toml);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].remove_lines, vec![(1, 2), (2, 3)]);
    }

    #[test]
    fn dotted_rename_removes_non_contiguous_siblings_only() {
        let toml = "[dependencies]\nctt.package = \"chicago-tdd-tools\"\nserde = \"1\"\n\
                    ctt.version = \"1\"\nother.version = \"2\"\n";
        let v = find_violations(toml);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].remove_lines, vec![(1, 2), (3, 4)]);
    }

    #[test]
    fn header_table_removal_excludes_trailing_comments_and_blanks() {
        let toml = "[dependencies.chicago-tdd-tools]\nversion = \"1\"\n\n# about dev\n\
                    [dev-dependencies]\nx = \"1\"\n";
        let v = find_violations(toml);
        assert_eq!(v[0].remove_lines, vec![(0, 2)]);
    }

    #[test]
    fn header_table_at_eof_excludes_trailing_blank() {
        let toml = "[dependencies.chicago-tdd-tools]\nversion = \"1\"\n\n";
        assert_eq!(find_violations(toml)[0].remove_lines, vec![(0, 2)]);
    }

    #[test]
    fn multiline_basic_string_does_not_fake_header() {
        let toml =
            "[package]\ndescription = \"\"\"\n[dependencies]\nchicago-tdd-tools = \"1\"\n\"\"\"\n";
        assert!(find_violations(toml).is_empty());
    }

    #[test]
    fn multiline_literal_string_does_not_fake_header() {
        let toml = "[package]\nd = '''\n[dependencies.chicago-tdd-tools]\n'''\n[dependencies]\n\
                    chicago-tdd-tools = \"1\"\n";
        let v = find_violations(toml);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].line, 5);
    }

    #[test]
    fn entry_after_multiline_string_still_scanned() {
        let toml = "[dependencies]\nx = \"\"\"\na\n\"\"\"\nchicago-tdd-tools = \"1\"\n";
        let v = find_violations(toml);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].line, 4);
    }

    #[test]
    fn bom_before_first_header_is_ignored() {
        let toml = "\u{feff}[dependencies]\nchicago-tdd-tools = \"1\"\n";
        let v = find_violations(toml);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].line, 1);
    }

    #[test]
    fn columns_are_utf16_code_units() {
        // Astral char: 2 UTF-16 units, 4 bytes. Prefix is 20 units but 22 bytes.
        let toml = "[dependencies]\n\"😀\" = { package = \"chicago-tdd-tools\" }\n";
        let v = find_violations(toml);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].char_start, 20);
        assert_eq!(v[0].char_end, 37);
    }

    #[test]
    fn bmp_non_ascii_prefix_columns() {
        let toml = "[dependencies]\n\"日本\" = { package = \"chicago-tdd-tools\" }\n";
        let v = find_violations(toml);
        // 2 UTF-16 units but 6 bytes: byte offset would be 24.
        assert_eq!(v[0].char_start, 20);
        assert_eq!(v[0].char_end, 37);
    }
}
