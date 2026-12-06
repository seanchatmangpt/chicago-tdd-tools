//! Shared helper: detect `#[cfg(test)]` modules for the early lint passes.
//!
//! `cfg(not(test))` is production code and is NOT treated as test code.
//! `cfg(all(..))` is test code if any operand is test code; `cfg(any(..))` only if
//! every operand is.

use rustc_ast::{Item, ItemKind, MetaItemInner};
use rustc_span::Symbol;

/// True when a cfg predicate holds only under `--test`.
fn predicate_is_test(inner: &MetaItemInner) -> bool {
    if inner.has_name(Symbol::intern("test")) {
        return true;
    }
    let Some(children) = inner.meta_item_list() else {
        return false;
    };
    if inner.has_name(Symbol::intern("all")) {
        children.iter().any(predicate_is_test)
    } else if inner.has_name(Symbol::intern("any")) {
        !children.is_empty() && children.iter().all(predicate_is_test)
    } else {
        // `not(..)` and unknown combinators: never test code.
        false
    }
}

/// True when `item` is a module gated by a cfg that implies `test`.
pub fn is_cfg_test_mod(item: &Item) -> bool {
    if !matches!(item.kind, ItemKind::Mod(..)) {
        return false;
    }
    item.attrs.iter().any(|attr| {
        attr.has_name(Symbol::intern("cfg"))
            && attr.meta_item_list().is_some_and(|list| list.iter().any(predicate_is_test))
    })
}
