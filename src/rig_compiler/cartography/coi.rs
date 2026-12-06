//! Unsafe cone-of-influence (CoI) slicer (single-file and workspace-wide).
//!
//! Enumerates `unsafe` blocks, `unsafe` functions, `unsafe` trait
//! implementations, raw-pointer dereferences, reinterpreting casts,
//! `MaybeUninit` usage, `static mut` items, inline assembly blocks (`asm!`,
//! `naked_asm!`, `global_asm!`), and foreign-function declarations, then traces
//! inter-procedural call edges, `pub use` re-exports, turbofish calls, and
//! `impl` methods across all `.rs` files in a workspace snapshot.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use super::lexical::strip_comments_preserving_strings;
use super::traps::skip_optional_turbofish;
use super::{
    has_macro_invocation, hash_str, is_valid_rust_ident, strip_rust_comments_and_literals,
    tokenize_with_lines, usize_to_u64, SpannedToken,
};

/// Domain-separation prefix for the single-file `CoI` call-graph digest.
const COI_DOMAIN: &[u8] = b"ctdd-coi-callgraph-v1";

/// Domain-separation prefix for the workspace-wide `CoI` call-graph digest.
const COI_WORKSPACE_DOMAIN: &[u8] = b"ctdd-coi-workspace-v1";

/// Classification of an `unsafe`-relevant construct in the cone of influence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CoiConstructKind {
    /// `unsafe { ... }` block.
    UnsafeBlock,
    /// `unsafe fn` declaration.
    UnsafeFn,
    /// `unsafe impl ...` block.
    UnsafeTraitImpl,
    /// Prefix `*` raw-pointer dereference expression.
    RawPointerDeref,
    /// `transmute`, `as *const`/`as *mut`, or raw-parts reinterpretation.
    ReinterpretCast,
    /// `MaybeUninit` uninitialized-memory wrapper.
    MaybeUninit,
    /// `static mut` mutable global.
    StaticMut,
    /// `asm!` / `naked_asm!` / `global_asm!` inline assembly block.
    InlineAsm,
    /// `extern "C"` linkage or block (foreign-function declaration).
    FfiDeclaration,
}

impl CoiConstructKind {
    /// Stable single-byte tag used in the call-graph digest preimage.
    #[must_use]
    pub const fn tag(self) -> u8 {
        match self {
            Self::UnsafeBlock => 1,
            Self::UnsafeFn => 2,
            Self::UnsafeTraitImpl => 3,
            Self::RawPointerDeref => 4,
            Self::ReinterpretCast => 5,
            Self::MaybeUninit => 6,
            Self::StaticMut => 7,
            Self::InlineAsm => 8,
            Self::FfiDeclaration => 9,
        }
    }
}

/// One `unsafe`-relevant construct site inside the cone of influence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoiConstruct {
    /// Normalized relative file path passed by the caller.
    pub file: String,
    /// 1-based line of the construct.
    pub line: usize,
    /// Classification of the construct.
    pub kind: CoiConstructKind,
    /// Trimmed stripped-code snippet on that line.
    pub snippet: String,
}

/// An exported safe `pub` symbol whose call cone reaches `unsafe` constructs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExposedSafeSymbol {
    /// Function or re-exported symbol name.
    pub name: String,
    /// Normalized relative file path.
    pub file: String,
    /// 1-based line of the declaration.
    pub line: usize,
    /// Constructs reachable from this symbol, sorted by file and line.
    pub reached_constructs: Vec<CoiConstruct>,
}

/// Complete cone-of-influence report for one Rust source file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConeOfInfluence {
    /// All detected constructs, sorted by line.
    pub constructs: Vec<CoiConstruct>,
    /// Exported safe `pub` symbols reaching any construct, sorted by line.
    pub exposed_safe_symbols: Vec<ExposedSafeSymbol>,
    /// Lowercase hex BLAKE3 digest (domain `ctdd-coi-callgraph-v1`) over the
    /// call graph and construct inventory.
    pub call_graph_digest_hex: String,
}

/// Complete workspace-wide inter-procedural cone-of-influence report across
/// all `.rs` files in a SUT snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceConeOfInfluence {
    /// All detected constructs across all files, sorted by file and line.
    pub constructs: Vec<CoiConstruct>,
    /// Exported safe `pub` symbols reaching any construct.
    pub exposed_safe_symbols: Vec<ExposedSafeSymbol>,
    /// Sorted unique directed call and `pub use` re-export edges `(caller, callee)`.
    pub call_edges: Vec<(String, String)>,
    /// Sorted unique symbols reachable from any exported `pub` item.
    pub reachable_symbols: Vec<String>,
    /// Lowercase hex BLAKE3 digest (domain `ctdd-coi-workspace-v1`) over the
    /// workspace call graph and construct inventory.
    pub call_graph_digest_hex: String,
}

/// A parsed `use` or `pub use` binding within a module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct UseBinding {
    pub(super) alias: String,
    pub(super) target: String,
    pub(super) module_path: String,
    pub(super) is_pub: bool,
    pub(super) is_glob: bool,
    pub(super) line: usize,
}

/// Modifiers allowed before `fn`.
const FN_MODIFIERS: [&str; 5] = ["pub", "async", "unsafe", "const", "extern"];

/// Keywords that never name a called function when directly followed by `(`.
const NON_CALL_KEYWORDS: [&str; 27] = [
    "as", "break", "const", "continue", "crate", "dyn", "else", "enum", "fn", "for", "if", "impl",
    "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return", "static", "struct",
    "trait", "unsafe", "while",
];

/// Slices the unsafe cone of influence for one source file.
///
/// `file` is the normalized relative path recorded on every finding;
/// `raw_text` is the raw Rust source.
#[must_use]
pub fn slice_cone_of_influence(file: &str, raw_text: &str) -> ConeOfInfluence {
    let stripped = strip_rust_comments_and_literals(raw_text);
    let comment_stripped = strip_comments_preserving_strings(raw_text);
    let tokens = tokenize_with_lines(&stripped);
    let clean_lines: Vec<&str> = stripped.split('\n').collect();
    let snippet_at = |line_no: usize| -> String {
        clean_lines
            .get(line_no.saturating_sub(1))
            .map_or_else(String::new, |s| s.trim().to_owned())
    };

    let constructs = detect_constructs(file, &tokens, &comment_stripped, &snippet_at);
    let parsed = parse_file_items(file, &tokens);
    let functions_for_digest: Vec<(String, bool, bool, Vec<String>)> = parsed
        .functions
        .iter()
        .map(|f| {
            let calls: Vec<String> = f.calls.iter().map(CallRef::label).collect();
            (f.short_name.clone(), f.is_pub_syntax, f.is_unsafe, calls)
        })
        .collect();
    let call_graph_digest_hex = compute_call_graph_digest(file, &functions_for_digest, &constructs);

    let ws = slice_workspace_cone_stripped(&[(file, raw_text, &stripped)]);
    let mut exposed_safe_symbols = ws.exposed_safe_symbols;
    exposed_safe_symbols.sort_by_key(|sym| sym.line);

    ConeOfInfluence { constructs, exposed_safe_symbols, call_graph_digest_hex }
}

/// Slices the workspace-wide inter-procedural cone of influence across all
/// `(relative_path, raw_text)` Rust source files in a snapshot.
#[must_use]
pub fn slice_workspace_cone(files: &[(&str, &str)]) -> WorkspaceConeOfInfluence {
    let owned: Vec<(&str, &str, String)> = files
        .iter()
        .map(|&(path, raw)| (path, raw, strip_rust_comments_and_literals(raw)))
        .collect();
    let borrowed: Vec<(&str, &str, &str)> = owned
        .iter()
        .map(|(path, raw, stripped)| (*path, *raw, stripped.as_str()))
        .collect();
    slice_workspace_cone_stripped(&borrowed)
}

/// Workspace-wide `CoI` slicer accepting pre-stripped source texts `(rel_path, raw_text, stripped)`.
#[must_use]
pub(super) fn slice_workspace_cone_stripped(
    files: &[(&str, &str, &str)],
) -> WorkspaceConeOfInfluence {
    let mut all_constructs: Vec<CoiConstruct> = Vec::new();
    let mut all_functions: Vec<WorkspaceFn> = Vec::new();
    let mut all_uses: Vec<(String, UseBinding)> = Vec::new();
    let mut mod_visibility: BTreeMap<String, bool> = BTreeMap::new();
    let mut known_modules: BTreeSet<String> = BTreeSet::new();

    for &(file, raw_text, stripped) in files {
        let comment_stripped = strip_comments_preserving_strings(raw_text);
        let tokens = tokenize_with_lines(stripped);
        let clean_lines: Vec<&str> = stripped.split('\n').collect();
        let snippet_at = |line_no: usize| -> String {
            clean_lines
                .get(line_no.saturating_sub(1))
                .map_or_else(String::new, |s| s.trim().to_owned())
        };

        all_constructs.extend(detect_constructs(file, &tokens, &comment_stripped, &snippet_at));
        let parsed = parse_file_items(file, &tokens);
        known_modules.insert(parsed.root_module.clone());
        for (mod_fqn, is_pub) in parsed.mod_decls {
            known_modules.insert(mod_fqn.clone());
            mod_visibility
                .entry(mod_fqn)
                .and_modify(|prev| *prev |= is_pub)
                .or_insert(is_pub);
        }
        for binding in parsed.uses {
            all_uses.push((file.to_owned(), binding));
        }
        all_functions.extend(parsed.functions);
    }

    all_constructs.sort_by(|a, b| {
        a.file
            .cmp(&b.file)
            .then_with(|| (a.line, a.kind.tag()).cmp(&(b.line, b.kind.tag())))
    });

    propagate_workspace_coi(
        all_constructs,
        &all_functions,
        &all_uses,
        &mod_visibility,
        &known_modules,
    )
}

fn detect_constructs(
    file: &str,
    tokens: &[SpannedToken],
    comment_stripped: &str,
    snippet_at: &dyn Fn(usize) -> String,
) -> Vec<CoiConstruct> {
    let comment_stripped_chars: Vec<char> = comment_stripped.chars().collect();
    let mut out: Vec<CoiConstruct> = Vec::new();
    let mut push = |line: usize, kind: CoiConstructKind| {
        if !out.iter().any(|c| c.line == line && c.kind == kind) {
            out.push(CoiConstruct { file: file.to_owned(), line, kind, snippet: snippet_at(line) });
        }
    };

    for idx in 0..tokens.len() {
        let text = tokens[idx].text.as_str();
        let next = tokens.get(idx + 1).map_or("", |t| t.text.as_str());
        let prev = if idx == 0 { "" } else { tokens[idx - 1].text.as_str() };

        match text {
            "unsafe" => match next {
                "{" => push(tokens[idx].line, CoiConstructKind::UnsafeBlock),
                "fn" => push(tokens[idx].line, CoiConstructKind::UnsafeFn),
                "impl" => push(tokens[idx].line, CoiConstructKind::UnsafeTraitImpl),
                _ => {}
            },
            "transmute" => push(tokens[idx].line, CoiConstructKind::ReinterpretCast),
            "MaybeUninit" => push(tokens[idx].line, CoiConstructKind::MaybeUninit),
            "*" => {
                let is_raw_ptr_type = matches!(next, "const" | "mut");
                let next_is_ident = is_valid_rust_ident(next);
                let prev_starts_expr = matches!(
                    prev,
                    "" | "="
                        | "("
                        | ","
                        | ";"
                        | "{"
                        | "}"
                        | "["
                        | "!"
                        | "?"
                        | ":"
                        | ">"
                        | "&"
                        | "|"
                        | "return"
                );
                if !is_raw_ptr_type && next_is_ident && prev_starts_expr {
                    push(tokens[idx].line, CoiConstructKind::RawPointerDeref);
                }
            }
            "as" if next == "*"
                && matches!(
                    tokens.get(idx + 2).map_or("", |t| t.text.as_str()),
                    "const" | "mut"
                ) =>
            {
                push(tokens[idx].line, CoiConstructKind::ReinterpretCast);
            }
            "static" if next == "mut" => {
                push(tokens[idx].line, CoiConstructKind::StaticMut);
            }
            "asm" | "naked_asm" | "global_asm" if next == "!" => {
                let window: Vec<String> =
                    tokens.iter().skip(idx).take(3).map(|t| t.text.clone()).collect();
                if has_macro_invocation(&window, text) {
                    push(tokens[idx].line, CoiConstructKind::InlineAsm);
                }
            }
            "extern"
                if next != "crate"
                    && next != "fn"
                    && extern_has_c_abi(tokens, idx, &comment_stripped_chars) =>
            {
                push(tokens[idx].line, CoiConstructKind::FfiDeclaration);
            }
            _ => {}
        }
    }

    out.sort_by_key(|c| (c.line, c.kind.tag()));
    out
}

pub(super) fn extern_has_c_abi(
    tokens: &[SpannedToken],
    extern_idx: usize,
    comment_stripped_chars: &[char],
) -> bool {
    let tok = &tokens[extern_idx];
    let Some(next) = tokens.get(extern_idx + 1) else {
        return false;
    };
    if next.text == "crate" {
        return false;
    }
    let start = tok.char_end.min(comment_stripped_chars.len());
    let end = next.char_start.min(comment_stripped_chars.len());
    if start > end {
        return false;
    }
    let between: String = comment_stripped_chars[start..end].iter().collect();
    let trimmed = between.trim();
    trimmed.is_empty()
        || trimmed == "\"C\""
        || trimmed == "\"C-unwind\""
        || trimmed == "\"system\""
        || trimmed == "\"stdcall\""
        || trimmed == "\"cdecl\""
        || trimmed == "\"win64\""
        || trimmed == "\"sysv64\""
}

#[derive(Debug, Clone)]
enum CallRef {
    Exact(String),
    Path(Vec<String>),
    Method(String),
}

impl CallRef {
    fn label(&self) -> String {
        match self {
            Self::Exact(fqn) => fqn.clone(),
            Self::Path(segs) => segs.last().cloned().unwrap_or_default(),
            Self::Method(name) => name.clone(),
        }
    }
}

struct WorkspaceFn {
    file: String,
    module_path: String,
    impl_type: Option<String>,
    fqn: String,
    short_name: String,
    line: usize,
    end_line: usize,
    is_pub_syntax: bool,
    is_unsafe: bool,
    inline_mod_is_pub: bool,
    calls: Vec<CallRef>,
    uses: Vec<UseBinding>,
}

struct ParsedFile {
    root_module: String,
    functions: Vec<WorkspaceFn>,
    uses: Vec<UseBinding>,
    mod_decls: Vec<(String, bool)>,
}

#[derive(Debug, Clone)]
enum ScopeKind {
    Module { segment: String, is_pub: bool },
    Impl { self_type: String },
    Other,
}

#[derive(Debug, Clone)]
enum PendingScope {
    Module { segment: String, is_pub: bool },
    Impl { self_type: String },
}

pub(super) fn file_to_module_path(rel_path: &str) -> String {
    let norm = rel_path.replace('\\', "/");
    let stripped = norm.strip_prefix("src/").unwrap_or(&norm);
    if stripped == "lib.rs" || stripped == "main.rs" {
        return String::from("crate");
    }
    if stripped == "build.rs" {
        return String::from("build");
    }
    let without_mod = stripped
        .strip_suffix("/mod.rs")
        .or_else(|| stripped.strip_suffix(".rs"))
        .unwrap_or(stripped);
    if without_mod.is_empty() {
        String::from("crate")
    } else {
        format!("crate::{}", without_mod.replace('/', "::"))
    }
}

pub(super) fn parse_use_statements(tokens: &[SpannedToken], root_module: &str) -> Vec<UseBinding> {
    parse_file_items("", tokens)
        .uses
        .into_iter()
        .map(|mut b| {
            if b.module_path == "crate" && root_module != "crate" {
                root_module.clone_into(&mut b.module_path);
            }
            b
        })
        .collect()
}

fn parse_file_items(file: &str, tokens: &[SpannedToken]) -> ParsedFile {
    let root_module =
        if file.is_empty() { String::from("crate") } else { file_to_module_path(file) };
    let mut functions = Vec::new();
    let mut file_uses = Vec::new();
    let mut mod_decls = Vec::new();
    let mut scope_stack: Vec<ScopeKind> = Vec::new();
    let mut pending_scope: Option<PendingScope> = None;

    let mut idx = 0usize;
    while idx < tokens.len() {
        let text = tokens[idx].text.as_str();
        match text {
            "{" => {
                let frame = match pending_scope.take() {
                    Some(PendingScope::Module { segment, is_pub }) => {
                        ScopeKind::Module { segment, is_pub }
                    }
                    Some(PendingScope::Impl { self_type }) => ScopeKind::Impl { self_type },
                    None => ScopeKind::Other,
                };
                scope_stack.push(frame);
                idx += 1;
            }
            "}" => {
                pending_scope = None;
                let _ = scope_stack.pop();
                idx += 1;
            }
            "mod" => {
                if let Some(name_tok) = tokens.get(idx + 1) {
                    if is_valid_rust_ident(&name_tok.text) {
                        let (is_pub, _) = check_visibility_backward(tokens, idx);
                        let cur_mod = current_module_path(&root_module, &scope_stack);
                        if tokens.get(idx + 2).is_some_and(|t| t.text == ";") {
                            mod_decls.push((format!("{cur_mod}::{}", name_tok.text), is_pub));
                            idx += 3;
                            continue;
                        }
                        if tokens.get(idx + 2).is_some_and(|t| t.text == "{") {
                            pending_scope = Some(PendingScope::Module {
                                segment: name_tok.text.clone(),
                                is_pub,
                            });
                            idx += 2;
                            continue;
                        }
                    }
                }
                idx += 1;
            }
            "impl" => {
                let self_type = extract_impl_self_type(tokens, idx + 1);
                if let Some(ty) = self_type {
                    pending_scope = Some(PendingScope::Impl { self_type: ty });
                }
                idx += 1;
            }
            "use" => {
                let (is_pub, _) = check_visibility_backward(tokens, idx);
                let cur_mod = current_module_path(&root_module, &scope_stack);
                if let Some((parsed_uses, next_idx)) =
                    parse_use_tree_stmt(tokens, idx + 1, &cur_mod, is_pub, tokens[idx].line)
                {
                    file_uses.extend(parsed_uses);
                    idx = next_idx;
                    continue;
                }
                idx += 1;
            }
            "fn" => {
                if let Some((func, after_body)) =
                    try_parse_fn(file, tokens, idx, &root_module, &scope_stack, &file_uses)
                {
                    functions.push(func);
                    idx = after_body;
                    continue;
                }
                idx += 1;
            }
            _ => {
                idx += 1;
            }
        }
    }

    ParsedFile { root_module, functions, uses: file_uses, mod_decls }
}

fn current_module_path(root_module: &str, scope_stack: &[ScopeKind]) -> String {
    let mut path = root_module.to_owned();
    for frame in scope_stack {
        if let ScopeKind::Module { segment, .. } = frame {
            path.push_str("::");
            path.push_str(segment);
        }
    }
    path
}

fn current_inline_mods_pub(scope_stack: &[ScopeKind]) -> bool {
    scope_stack.iter().all(|frame| match frame {
        ScopeKind::Module { is_pub, .. } => *is_pub,
        ScopeKind::Impl { .. } | ScopeKind::Other => true,
    })
}

fn current_impl_type(scope_stack: &[ScopeKind]) -> Option<String> {
    scope_stack.iter().rev().find_map(|frame| match frame {
        ScopeKind::Impl { self_type } => Some(self_type.clone()),
        _ => None,
    })
}

fn check_visibility_backward(tokens: &[SpannedToken], item_idx: usize) -> (bool, bool) {
    let mut is_pub = false;
    let mut is_unsafe = false;
    let mut back = item_idx;

    while back > 0 {
        let prev = tokens[back - 1].text.as_str();
        if prev == ")" {
            // Skip `pub(crate)` / `pub(super)` / `pub(in ...)` visibility restriction.
            let mut paren = back - 1;
            let mut depth = 1usize;
            while paren > 0 && depth > 0 {
                paren -= 1;
                match tokens[paren].text.as_str() {
                    ")" => depth += 1,
                    "(" => depth -= 1,
                    _ => {}
                }
            }
            if paren > 0 && tokens[paren - 1].text == "pub" {
                let restricted = (paren + 1..back - 1)
                    .any(|i| matches!(tokens[i].text.as_str(), "crate" | "super" | "self"));
                if !restricted {
                    is_pub = true;
                }
                back = paren - 1;
                continue;
            }
            break;
        }
        if FN_MODIFIERS.contains(&prev) {
            is_pub |= prev == "pub";
            is_unsafe |= prev == "unsafe";
            back -= 1;
        } else {
            break;
        }
    }

    (is_pub, is_unsafe)
}

fn extract_impl_self_type(tokens: &[SpannedToken], start: usize) -> Option<String> {
    let mut cursor = start;
    let mut angle_depth = 0usize;
    let mut paren_depth = 0usize;
    let mut last_ident: Option<String> = None;

    while let Some(tok) = tokens.get(cursor) {
        let text = tok.text.as_str();
        match text {
            "{" | "where" if angle_depth == 0 && paren_depth == 0 => break,
            "<" => angle_depth += 1,
            ">" => angle_depth = angle_depth.saturating_sub(1),
            "(" => paren_depth += 1,
            ")" => paren_depth = paren_depth.saturating_sub(1),
            "for" if angle_depth == 0 && paren_depth == 0 => {
                last_ident = None;
            }
            _ if angle_depth == 0 && paren_depth == 0 && is_valid_rust_ident(text) => {
                last_ident = Some(text.to_owned());
            }
            _ => {}
        }
        cursor += 1;
    }

    last_ident
}

fn parse_use_tree_stmt(
    tokens: &[SpannedToken],
    start: usize,
    cur_mod: &str,
    is_pub: bool,
    line: usize,
) -> Option<(Vec<UseBinding>, usize)> {
    let mut end = start;
    while end < tokens.len() && tokens[end].text != ";" {
        if tokens[end].text == "}" && !tokens[start..end].iter().any(|t| t.text == "{") {
            return None;
        }
        end += 1;
    }
    if end >= tokens.len() || tokens[end].text != ";" {
        return None;
    }

    let mut out = Vec::new();
    let slice = &tokens[start..end];
    collect_use_tree_items(slice, &[], cur_mod, is_pub, line, &mut out);
    Some((out, end + 1))
}

fn collect_use_tree_items(
    slice: &[SpannedToken],
    prefix: &[String],
    cur_mod: &str,
    is_pub: bool,
    line: usize,
    out: &mut Vec<UseBinding>,
) {
    // Split at top-level `,` first.
    let mut brace_depth = 0usize;
    let mut seg_start = 0usize;
    for idx in 0..=slice.len() {
        let at_comma = idx < slice.len() && slice[idx].text == "," && brace_depth == 0;
        let at_end = idx == slice.len();
        if idx < slice.len() {
            match slice[idx].text.as_str() {
                "{" => brace_depth += 1,
                "}" => brace_depth = brace_depth.saturating_sub(1),
                _ => {}
            }
        }
        if !at_comma && !at_end {
            continue;
        }
        let item = &slice[seg_start..idx];
        seg_start = idx + 1;
        if item.is_empty() {
            continue;
        }

        if let Some(open_brace) = item.iter().position(|t| t.text == "{") {
            let close_brace = item.iter().rposition(|t| t.text == "}").unwrap_or(item.len());
            let mut next_prefix = prefix.to_vec();
            for tok in &item[..open_brace] {
                if is_valid_rust_ident(&tok.text)
                    || matches!(tok.text.as_str(), "crate" | "self" | "super")
                {
                    next_prefix.push(tok.text.clone());
                }
            }
            if close_brace > open_brace + 1 {
                collect_use_tree_items(
                    &item[open_brace + 1..close_brace],
                    &next_prefix,
                    cur_mod,
                    is_pub,
                    line,
                    out,
                );
            }
            continue;
        }

        let as_pos = item.iter().position(|t| t.text == "as");
        let path_part = as_pos.map_or(item, |pos| &item[..pos]);
        let mut full_segs = prefix.to_vec();
        let mut is_glob = false;
        for tok in path_part {
            if tok.text == "*" {
                is_glob = true;
            } else if is_valid_rust_ident(&tok.text)
                || matches!(tok.text.as_str(), "crate" | "self" | "super")
            {
                full_segs.push(tok.text.clone());
            }
        }
        if full_segs.is_empty() {
            continue;
        }

        // Handle `use foo::{self, bar};` where `self` refers to `prefix`.
        if full_segs.last().is_some_and(|s| s == "self") && full_segs.len() > 1 {
            let _ = full_segs.pop();
        }

        let normalized = normalize_use_path(&full_segs, cur_mod);
        if is_glob {
            out.push(UseBinding {
                alias: String::from("*"),
                target: normalized,
                module_path: cur_mod.to_owned(),
                is_pub,
                is_glob: true,
                line,
            });
            continue;
        }

        let alias = as_pos
            .and_then(|pos| item.get(pos + 1))
            .map(|t| t.text.clone())
            .or_else(|| full_segs.last().cloned())
            .unwrap_or_default();
        if !alias.is_empty() {
            out.push(UseBinding {
                alias,
                target: normalized,
                module_path: cur_mod.to_owned(),
                is_pub,
                is_glob: false,
                line,
            });
        }
    }
}

fn normalize_use_path(segs: &[String], cur_mod: &str) -> String {
    if segs.is_empty() {
        return String::new();
    }
    match segs[0].as_str() {
        "self" => {
            if segs.len() == 1 {
                cur_mod.to_owned()
            } else {
                format!("{cur_mod}::{}", segs[1..].join("::"))
            }
        }
        "super" => {
            let mut base: Vec<&str> = cur_mod.split("::").collect();
            let mut idx = 0usize;
            while segs.get(idx).is_some_and(|s| s == "super") {
                if base.len() > 1 {
                    let _ = base.pop();
                }
                idx += 1;
            }
            let prefix = base.join("::");
            if idx >= segs.len() {
                prefix
            } else {
                format!("{prefix}::{}", segs[idx..].join("::"))
            }
        }
        _ => segs.join("::"),
    }
}

fn try_parse_fn(
    file: &str,
    tokens: &[SpannedToken],
    fn_idx: usize,
    root_module: &str,
    scope_stack: &[ScopeKind],
    file_uses: &[UseBinding],
) -> Option<(WorkspaceFn, usize)> {
    let name_tok = tokens.get(fn_idx + 1)?;
    if !is_valid_rust_ident(&name_tok.text) {
        return None;
    }

    let (is_pub_syntax, is_unsafe) = check_visibility_backward(tokens, fn_idx);

    let mut cursor = fn_idx + 2;
    while cursor < tokens.len() && tokens[cursor].text != "{" {
        if tokens[cursor].text == ";" {
            return None;
        }
        cursor += 1;
    }
    if cursor >= tokens.len() || tokens[cursor].text != "{" {
        return None;
    }

    let body_start = cursor;
    let mut depth = 1usize;
    let mut body_end = tokens.len().saturating_sub(1);
    let mut scan = body_start + 1;
    while scan < tokens.len() {
        match tokens[scan].text.as_str() {
            "{" => depth += 1,
            "}" => {
                depth -= 1;
                if depth == 0 {
                    body_end = scan;
                    break;
                }
            }
            _ => {}
        }
        scan += 1;
    }

    let module_path = current_module_path(root_module, scope_stack);
    let impl_type = current_impl_type(scope_stack);
    let inline_mod_is_pub = current_inline_mods_pub(scope_stack);
    let fqn = impl_type.as_ref().map_or_else(
        || format!("{module_path}::{}", name_tok.text),
        |ty| format!("{module_path}::{ty}::{}", name_tok.text),
    );

    let mut local_uses = file_uses.to_vec();
    let calls = extract_calls_in_body(
        &tokens[body_start + 1..body_end],
        &module_path,
        impl_type.as_deref(),
        &mut local_uses,
    );

    Some((
        WorkspaceFn {
            file: file.to_owned(),
            module_path,
            impl_type,
            fqn,
            short_name: name_tok.text.clone(),
            line: name_tok.line,
            end_line: tokens[body_end].line,
            is_pub_syntax,
            is_unsafe,
            inline_mod_is_pub,
            calls,
            uses: local_uses,
        },
        body_end + 1,
    ))
}

fn extract_calls_in_body(
    body_tokens: &[SpannedToken],
    module_path: &str,
    impl_type: Option<&str>,
    local_uses: &mut Vec<UseBinding>,
) -> Vec<CallRef> {
    let mut calls = Vec::new();
    let mut jdx = 0usize;

    while jdx < body_tokens.len() {
        let tok = &body_tokens[jdx];
        if tok.text == "use" {
            if let Some((parsed, next_idx)) =
                parse_use_tree_stmt(body_tokens, jdx + 1, module_path, false, tok.line)
            {
                local_uses.extend(parsed);
                jdx = next_idx;
                continue;
            }
        }
        if tok.text == "." {
            if let Some(method) = body_tokens.get(jdx + 1) {
                if is_valid_rust_ident(&method.text) && method.text != "await" {
                    let after_turbofish = skip_optional_turbofish(body_tokens, jdx + 2);
                    if body_tokens.get(after_turbofish).is_some_and(|t| t.text == "(") {
                        let receiver_is_self = jdx > 0 && body_tokens[jdx - 1].text == "self";
                        if receiver_is_self {
                            if let Some(ty) = impl_type {
                                calls.push(CallRef::Exact(format!(
                                    "{module_path}::{ty}::{}",
                                    method.text
                                )));
                            } else {
                                calls.push(CallRef::Method(method.text.clone()));
                            }
                        } else {
                            calls.push(CallRef::Method(method.text.clone()));
                        }
                        jdx = after_turbofish + 1;
                        continue;
                    }
                }
            }
            jdx += 1;
            continue;
        }

        let preceded_by_dot_or_colon =
            jdx > 0 && matches!(body_tokens[jdx - 1].text.as_str(), "." | ":");
        let can_start_path = !preceded_by_dot_or_colon
            && ((is_valid_rust_ident(&tok.text)
                && !NON_CALL_KEYWORDS.contains(&tok.text.as_str()))
                || matches!(tok.text.as_str(), "crate" | "self" | "super"));

        if can_start_path {
            let mut segs = vec![tok.text.clone()];
            let mut end = jdx + 1;
            loop {
                end = skip_optional_turbofish(body_tokens, end);
                if body_tokens.get(end).is_some_and(|t| t.text == ":")
                    && body_tokens.get(end + 1).is_some_and(|t| t.text == ":")
                {
                    let Some(next_seg) = body_tokens.get(end + 2) else {
                        break;
                    };
                    if !is_valid_rust_ident(&next_seg.text)
                        && !matches!(next_seg.text.as_str(), "self" | "super")
                    {
                        break;
                    }
                    segs.push(next_seg.text.clone());
                    end += 3;
                } else {
                    break;
                }
            }

            let after_turbofish = skip_optional_turbofish(body_tokens, end);
            if body_tokens.get(after_turbofish).is_some_and(|t| t.text == "(") {
                if !(segs.len() == 1 && NON_CALL_KEYWORDS.contains(&segs[0].as_str())) {
                    calls.push(CallRef::Path(segs));
                }
                jdx = end;
                continue;
            }
        }

        jdx += 1;
    }

    calls
}

#[allow(
    clippy::too_many_lines,
    reason = "cohesive fixpoint propagation over workspace functions, pub use re-exports, and constructs"
)]
fn propagate_workspace_coi(
    all_constructs: Vec<CoiConstruct>,
    functions: &[WorkspaceFn],
    all_uses: &[(String, UseBinding)],
    mod_visibility: &BTreeMap<String, bool>,
    known_modules: &BTreeSet<String>,
) -> WorkspaceConeOfInfluence {
    struct ExportNode {
        name: String,
        fqn: String,
        file: String,
        line: usize,
        is_safe: bool,
    }

    let mut fqn_set: BTreeSet<String> = BTreeSet::new();
    let mut by_short: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut by_method: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut by_pub_module: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();

    for func in functions {
        fqn_set.insert(func.fqn.clone());
        by_short.entry(func.short_name.clone()).or_default().push(func.fqn.clone());
        if func.impl_type.is_some() {
            by_method.entry(func.short_name.clone()).or_default().push(func.fqn.clone());
        }
        if func.is_pub_syntax {
            by_pub_module
                .entry(func.module_path.clone())
                .or_default()
                .push((func.short_name.clone(), func.fqn.clone()));
        }
    }

    let is_module_exported = |module_path: &str, inline_pub: bool| -> bool {
        if !inline_pub {
            return false;
        }
        if module_path == "crate" || module_path == "build" {
            return true;
        }
        let parts: Vec<&str> = module_path.split("::").collect();
        for len in 2..=parts.len() {
            let prefix = parts[..len].join("::");
            if mod_visibility.get(&prefix) == Some(&false) {
                return false;
            }
        }
        true
    };

    // Build directed call edges and attach constructs to their innermost enclosing function.
    let mut edges_set: BTreeSet<(String, String)> = BTreeSet::new();
    let mut fn_constructs: BTreeMap<String, Vec<CoiConstruct>> = BTreeMap::new();

    for construct in &all_constructs {
        let mut holder: Option<&WorkspaceFn> = None;
        for func in functions {
            if func.file == construct.file && (func.line..=func.end_line).contains(&construct.line)
            {
                match holder {
                    Some(cur) if cur.line >= func.line => {}
                    _ => holder = Some(func),
                }
            }
        }
        if let Some(func) = holder {
            fn_constructs.entry(func.fqn.clone()).or_default().push(construct.clone());
        }
    }

    for func in functions {
        for call in &func.calls {
            let targets = resolve_call_targets(
                call,
                &func.module_path,
                &func.uses,
                &fqn_set,
                &by_short,
                &by_method,
                known_modules,
            );
            for target in targets {
                if target != func.fqn {
                    edges_set.insert((func.fqn.clone(), target));
                }
            }
        }
    }

    // Track `pub use` export nodes and add their re-export edges.
    let mut export_nodes: Vec<ExportNode> = Vec::new();
    for func in functions {
        if func.is_pub_syntax && is_module_exported(&func.module_path, func.inline_mod_is_pub) {
            export_nodes.push(ExportNode {
                name: func.short_name.clone(),
                fqn: func.fqn.clone(),
                file: func.file.clone(),
                line: func.line,
                is_safe: !func.is_unsafe,
            });
        }
    }

    for (file, binding) in all_uses {
        if !binding.is_pub || !is_module_exported(&binding.module_path, true) {
            continue;
        }
        if binding.is_glob {
            let target_mod =
                resolve_module_ref(&binding.target, &binding.module_path, known_modules);
            if let Some(items) = by_pub_module.get(&target_mod) {
                for (short, target_fqn) in items {
                    let wrapper_fqn = format!("{}::{short}", binding.module_path);
                    if wrapper_fqn != *target_fqn {
                        edges_set.insert((wrapper_fqn.clone(), target_fqn.clone()));
                    }
                    let target_unsafe = functions
                        .iter()
                        .find(|f| f.fqn == *target_fqn)
                        .is_some_and(|f| f.is_unsafe);
                    export_nodes.push(ExportNode {
                        name: short.clone(),
                        fqn: wrapper_fqn,
                        file: file.clone(),
                        line: binding.line,
                        is_safe: !target_unsafe,
                    });
                }
            }
        } else {
            let target_fqn = resolve_path_segments(
                &binding.target.split("::").map(ToOwned::to_owned).collect::<Vec<_>>(),
                &binding.module_path,
                &[],
                &fqn_set,
                &by_short,
                known_modules,
            );
            let wrapper_fqn = format!("{}::{}", binding.module_path, binding.alias);
            if wrapper_fqn != target_fqn {
                edges_set.insert((wrapper_fqn.clone(), target_fqn.clone()));
            }
            let target_unsafe =
                functions.iter().find(|f| f.fqn == target_fqn).is_some_and(|f| f.is_unsafe);
            export_nodes.push(ExportNode {
                name: binding.alias.clone(),
                fqn: wrapper_fqn,
                file: file.clone(),
                line: binding.line,
                is_safe: !target_unsafe,
            });
        }
    }

    // Build adjacency list and propagate constructs backward via fixpoint.
    let mut adj: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (caller, callee) in &edges_set {
        adj.entry(caller.clone()).or_default().push(callee.clone());
    }

    let mut changed = true;
    while changed {
        changed = false;
        for (caller, callees) in &adj {
            for callee in callees {
                if caller == callee {
                    continue;
                }
                let Some(callee_items) = fn_constructs.get(callee).cloned() else {
                    continue;
                };
                let entry = fn_constructs.entry(caller.clone()).or_default();
                for item in callee_items {
                    if !entry.contains(&item) {
                        entry.push(item);
                        changed = true;
                    }
                }
            }
        }
    }

    let mut exposed_safe_symbols: Vec<ExposedSafeSymbol> = Vec::new();
    let mut seen_exposed: BTreeSet<(String, String, usize)> = BTreeSet::new();
    for node in &export_nodes {
        if !node.is_safe {
            continue;
        }
        let Some(reached) = fn_constructs.get(&node.fqn) else {
            continue;
        };
        if reached.is_empty() {
            continue;
        }
        if !seen_exposed.insert((node.file.clone(), node.name.clone(), node.line)) {
            continue;
        }
        let mut sorted_reached = reached.clone();
        sorted_reached.sort_by(|a, b| {
            a.file
                .cmp(&b.file)
                .then_with(|| (a.line, a.kind.tag()).cmp(&(b.line, b.kind.tag())))
        });
        exposed_safe_symbols.push(ExposedSafeSymbol {
            name: node.name.clone(),
            file: node.file.clone(),
            line: node.line,
            reached_constructs: sorted_reached,
        });
    }
    exposed_safe_symbols.sort_by(|a, b| a.file.cmp(&b.file).then_with(|| a.line.cmp(&b.line)));

    // Compute BFS forward reachability from all export nodes.
    let mut reachable_set: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    for node in &export_nodes {
        if reachable_set.insert(node.fqn.clone()) {
            queue.push_back(node.fqn.clone());
        }
    }
    while let Some(cur) = queue.pop_front() {
        if let Some(nexts) = adj.get(&cur) {
            for next in nexts {
                if reachable_set.insert(next.clone()) {
                    queue.push_back(next.clone());
                }
            }
        }
    }

    let call_edges: Vec<(String, String)> = edges_set.into_iter().collect();
    let reachable_symbols: Vec<String> = reachable_set.into_iter().collect();
    let call_graph_digest_hex =
        compute_workspace_digest(functions, &call_edges, &all_constructs, &exposed_safe_symbols);

    WorkspaceConeOfInfluence {
        constructs: all_constructs,
        exposed_safe_symbols,
        call_edges,
        reachable_symbols,
        call_graph_digest_hex,
    }
}

fn resolve_module_ref(target: &str, cur_mod: &str, known_modules: &BTreeSet<String>) -> String {
    if known_modules.contains(target) {
        return target.to_owned();
    }
    let rel = format!("{cur_mod}::{target}");
    if known_modules.contains(&rel) {
        return rel;
    }
    let rooted = format!("crate::{target}");
    if known_modules.contains(&rooted) {
        return rooted;
    }
    target.to_owned()
}

fn resolve_call_targets(
    call: &CallRef,
    cur_mod: &str,
    uses: &[UseBinding],
    fqn_set: &BTreeSet<String>,
    by_short: &BTreeMap<String, Vec<String>>,
    by_method: &BTreeMap<String, Vec<String>>,
    known_modules: &BTreeSet<String>,
) -> Vec<String> {
    match call {
        CallRef::Exact(fqn) => vec![fqn.clone()],
        CallRef::Method(name) => by_method.get(name).map_or_else(Vec::new, Clone::clone),
        CallRef::Path(segs) => {
            vec![resolve_path_segments(segs, cur_mod, uses, fqn_set, by_short, known_modules)]
        }
    }
}

fn resolve_path_segments(
    segs: &[String],
    cur_mod: &str,
    uses: &[UseBinding],
    fqn_set: &BTreeSet<String>,
    by_short: &BTreeMap<String, Vec<String>>,
    known_modules: &BTreeSet<String>,
) -> String {
    if segs.is_empty() {
        return String::new();
    }

    let expanded = if matches!(segs[0].as_str(), "crate" | "self" | "super") {
        normalize_use_path(segs, cur_mod)
    } else if let Some(binding) = uses.iter().rev().find(|u| !u.is_glob && u.alias == segs[0]) {
        if segs.len() == 1 {
            binding.target.clone()
        } else {
            format!("{}::{}", binding.target, segs[1..].join("::"))
        }
    } else {
        segs.join("::")
    };

    if fqn_set.contains(&expanded) {
        return expanded;
    }

    let in_cur_mod = format!("{cur_mod}::{expanded}");
    if fqn_set.contains(&in_cur_mod) {
        return in_cur_mod;
    }

    let in_crate = format!("crate::{expanded}");
    if fqn_set.contains(&in_crate) {
        return in_crate;
    }

    if segs.len() >= 2 {
        let mod_prefix = segs[..segs.len() - 1].join("::");
        let cur_mod_candidate = format!("{cur_mod}::{mod_prefix}");
        if known_modules.contains(&cur_mod_candidate) {
            return format!("{cur_mod_candidate}::{}", segs[segs.len() - 1]);
        }
        let crate_mod_candidate = format!("crate::{mod_prefix}");
        if known_modules.contains(&crate_mod_candidate) {
            return format!("{crate_mod_candidate}::{}", segs[segs.len() - 1]);
        }
    }

    if segs.len() == 1 {
        if let Some(matches) = by_short.get(&segs[0]) {
            if let Some(same_file_or_unique) =
                matches.iter().find(|fqn| fqn.starts_with(&format!("{cur_mod}::")))
            {
                return same_file_or_unique.clone();
            }
            if matches.len() == 1 {
                return matches[0].clone();
            }
        }
    }

    expanded
}

fn compute_call_graph_digest(
    file: &str,
    functions: &[(String, bool, bool, Vec<String>)],
    constructs: &[CoiConstruct],
) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(COI_DOMAIN);
    hash_str(&mut hasher, file);
    hasher.update(&usize_to_u64(functions.len()).to_le_bytes());
    for (name, is_pub, is_unsafe, callees) in functions {
        hash_str(&mut hasher, name);
        hasher.update(&[u8::from(*is_pub), u8::from(*is_unsafe)]);
        hasher.update(&usize_to_u64(callees.len()).to_le_bytes());
        for callee in callees {
            hash_str(&mut hasher, callee);
        }
    }
    hasher.update(&usize_to_u64(constructs.len()).to_le_bytes());
    for construct in constructs {
        hash_str(&mut hasher, &construct.file);
        hasher.update(&usize_to_u64(construct.line).to_le_bytes());
        hasher.update(&[construct.kind.tag()]);
        hash_str(&mut hasher, &construct.snippet);
    }
    blake3::Hash::from(*hasher.finalize().as_bytes()).to_hex().as_str().to_owned()
}

fn compute_workspace_digest(
    functions: &[WorkspaceFn],
    edges: &[(String, String)],
    constructs: &[CoiConstruct],
    exposed: &[ExposedSafeSymbol],
) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(COI_WORKSPACE_DOMAIN);
    hasher.update(&usize_to_u64(functions.len()).to_le_bytes());
    for func in functions {
        hash_str(&mut hasher, &func.fqn);
        hasher.update(&[u8::from(func.is_pub_syntax), u8::from(func.is_unsafe)]);
    }
    hasher.update(&usize_to_u64(edges.len()).to_le_bytes());
    for (caller, callee) in edges {
        hash_str(&mut hasher, caller);
        hash_str(&mut hasher, callee);
    }
    hasher.update(&usize_to_u64(constructs.len()).to_le_bytes());
    for construct in constructs {
        hash_str(&mut hasher, &construct.file);
        hasher.update(&usize_to_u64(construct.line).to_le_bytes());
        hasher.update(&[construct.kind.tag()]);
        hash_str(&mut hasher, &construct.snippet);
    }
    hasher.update(&usize_to_u64(exposed.len()).to_le_bytes());
    for sym in exposed {
        hash_str(&mut hasher, &sym.file);
        hash_str(&mut hasher, &sym.name);
        hasher.update(&usize_to_u64(sym.line).to_le_bytes());
    }
    blake3::Hash::from(*hasher.finalize().as_bytes()).to_hex().as_str().to_owned()
}
