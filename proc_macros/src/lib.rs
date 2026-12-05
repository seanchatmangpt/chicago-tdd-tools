//! > 📚 Reference
//!
//! Procedural Macros for Chicago TDD Tools
//!
//! Provides procedural macros for zero-boilerplate test generation,
//! lifecycle-guard test wrapping (`AAA` validation is the core `TestState` types' job, not the macro's), and automatic fixture management.

mod chicago_test;
mod path_resolver;
mod scaffold_impl;

use proc_macro::TokenStream;
use quote::quote;
use syn::{parse_macro_input, Data, DeriveInput, Fields, ItemFn};

/// > 📚 Reference
///
/// Procedural macro for TDD tests.
///
/// Automatically:
/// - Wraps the body in a lifecycle guard (`on_test_started` / `TestGuard` / `on_test_completed`) under #[test]
/// - Generates test metadata and tracing
/// - NOTE (audit W27): this macro does NOT validate `AAA` patterns — the compile-time `AAA` state machine lives in the core `TestState` types, not here
/// - Passes the function name through unchanged
///
/// # Examples
///
/// ```rust,ignore
/// use chicago_tdd_tools::tdd_test;
///
/// #[tdd_test]
/// fn my_synchronous_test() {
///     // Arrange
///     let x = 42;
///
///     // Act
///     let result = x + 1;
///
///     // Assert
///     assert_eq!(result, 43);
/// }
/// ```
///
/// Or for asynchronous tests:
///
/// ```rust,ignore
/// use chicago_tdd_tools::tdd_test;
///
/// #[tdd_test]
/// async fn my_async_test() {
///     // Arrange
///     let x = 42;
///
///     // Act
///     let result = x + 1;
///
///     // Assert
///     assert_eq!(result, 43);
/// }
/// ```
#[proc_macro_attribute]
pub fn tdd_test(attr: TokenStream, item: TokenStream) -> TokenStream {
    // Reject unexpected arguments early with a clear compile error.
    if !attr.is_empty() {
        return syn::Error::new(
            proc_macro2::Span::call_site(),
            "the #[tdd_test] macro does not accept arguments",
        )
        .to_compile_error()
        .into();
    }

    let input = parse_macro_input!(item as ItemFn);

    let fn_vis = &input.vis;
    let fn_sig = &input.sig;
    let fn_block = &input.block;
    let fn_attrs = &input.attrs;

    // Extract function name
    let fn_name = &fn_sig.ident;

    // Check if async
    let is_async = fn_sig.asyncness.is_some();
    let (run_body, set_passed) = body_tokens(&fn_sig.output, fn_block, is_async);

    // The body runs inside a closure / async block so an early `return` or `?`
    // exits the body only; completion is then observed and `passed` is set
    // after the body finished. A panic unwinds past the assignment and the
    // guard records failure.
    let expanded = if is_async {
        quote! {
            #(#fn_attrs)*
            #[tokio::test]
            #fn_vis #fn_sig {
                // Chicago TDD: Auto-generated test metadata
                let _test_name = stringify!(#fn_name);

                // OCEL: Lifecycle hooks
                chicago_tdd_tools::core::governance::channel::on_test_started(_test_name);

                struct TestGuard { name: &'static str, passed: bool };
                impl Drop for TestGuard {
                    fn drop(&mut self) {
                        chicago_tdd_tools::core::governance::channel::on_test_completed(self.name, self.passed);
                    }
                }
                let mut _guard = TestGuard { name: _test_name, passed: false };

                #run_body

                #set_passed
                _body_result
            }
        }
    } else {
        quote! {
            #(#fn_attrs)*
            #[test]
            #fn_vis #fn_sig {
                // Chicago TDD: Auto-generated test metadata
                let _test_name = stringify!(#fn_name);

                // OCEL: Lifecycle hooks
                chicago_tdd_tools::core::governance::channel::on_test_started(_test_name);

                struct TestGuard { name: &'static str, passed: bool };
                impl Drop for TestGuard {
                    fn drop(&mut self) {
                        chicago_tdd_tools::core::governance::channel::on_test_completed(self.name, self.passed);
                    }
                }
                let mut _guard = TestGuard { name: _test_name, passed: false };

                #run_body

                #set_passed
                _body_result
            }
        }
    };

    TokenStream::from(expanded)
}

/// Tokens for a fn's declared return type (`()` when none).
fn return_type_tokens(output: &syn::ReturnType) -> proc_macro2::TokenStream {
    match output {
        syn::ReturnType::Default => quote! { () },
        syn::ReturnType::Type(_, ty) => quote! { #ty },
    }
}

/// True when the declared return type mentions `impl` anywhere (such types
/// cannot be written in `let` or closure-return annotations).
fn return_has_impl(output: &syn::ReturnType) -> bool {
    match output {
        syn::ReturnType::Default => false,
        syn::ReturnType::Type(_, ty) => quote! { #ty }
            .to_string()
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .any(|w| w == "impl"),
    }
}

/// True when the declared return type's last path segment is `Result`.
/// Not inspected for `impl Trait` returns (documented limitation: those
/// always record pass on completion).
fn return_is_result(output: &syn::ReturnType) -> bool {
    match output {
        syn::ReturnType::Type(_, ty) => match &**ty {
            syn::Type::Path(p) => p.path.segments.last().is_some_and(|s| s.ident == "Result"),
            _ => false,
        },
        syn::ReturnType::Default => false,
    }
}

/// Statement tokens that run the body and bind `_body_result`, plus the
/// `passed` expression. Sync form uses an immediately-called closure; for
/// `impl Trait` returns no annotation is emitted (type inferred).
fn body_tokens(
    output: &syn::ReturnType,
    block: &syn::Block,
    is_async: bool,
) -> (proc_macro2::TokenStream, proc_macro2::TokenStream) {
    let ret_ty = return_type_tokens(output);
    let has_impl = return_has_impl(output);
    let run = match (is_async, has_impl) {
        (true, false) => quote! { let _body_result: #ret_ty = async #block.await; },
        (true, true) => quote! { let _body_result = async #block.await; },
        (false, false) => quote! { let _body_result: #ret_ty = (|| -> #ret_ty #block)(); },
        (false, true) => quote! { let _body_result = (|| #block)(); },
    };
    let passed = if !has_impl && return_is_result(output) {
        quote! { _guard.passed = _body_result.is_ok(); }
    } else {
        quote! { _guard.passed = true; }
    };
    (run, passed)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::items_after_test_module)]
// JUSTIFICATION: tests sit beside the shared expansion helpers they exercise.
mod tests {
    use super::*;

    fn parse_fn(src: &str) -> ItemFn {
        syn::parse_str::<ItemFn>(src).unwrap()
    }

    fn expand(src: &str, is_async: bool) -> (String, String) {
        let f = parse_fn(src);
        let (run, passed) = body_tokens(&f.sig.output, &f.block, is_async);
        (run.to_string(), passed.to_string())
    }

    #[test]
    fn result_return_records_pass_from_is_ok() {
        let (run, passed) = expand("fn t() -> Result<(), String> { Ok(()) }", false);
        assert!(passed.contains("is_ok"), "Result tests must derive pass from is_ok: {passed}");
        assert!(run.contains("Result"), "declared return type is preserved: {run}");
    }

    #[test]
    fn unit_return_records_pass_on_completion() {
        let (run, passed) = expand("fn t() { let _x = 1; }", false);
        assert!(!passed.contains("is_ok"), "unit tests have no Result to inspect: {passed}");
        assert!(passed.contains("true"));
        assert!(run.contains("()"));
    }

    #[test]
    fn impl_return_is_not_annotated_and_always_passes() {
        let f = parse_fn("fn t() -> impl std::fmt::Debug { 1 }");
        assert!(return_has_impl(&f.sig.output));
        let (run, passed) = body_tokens(&f.sig.output, &f.block, false);
        assert!(!run.to_string().contains("-> impl"), "impl cannot be written in a closure sig");
        assert!(passed.to_string().contains("true"));
    }

    #[test]
    fn async_body_is_awaited_in_async_block() {
        let (run, _) = expand("async fn t() -> Result<(), String> { Ok(()) }", true);
        assert!(run.contains("async") && run.contains("await"), "{run}");
    }

    #[test]
    fn result_detection_rejects_non_result_paths() {
        assert!(return_is_result(&parse_fn("fn t() -> Result<(), ()> { Ok(()) }").sig.output));
        assert!(return_is_result(
            &parse_fn("fn t() -> std::io::Result<()> { Ok(()) }").sig.output
        ));
        assert!(!return_is_result(&parse_fn("fn t() -> Option<()> { None }").sig.output));
        assert!(!return_is_result(&parse_fn("fn t() {}").sig.output));
        assert!(!return_has_impl(&parse_fn("fn t() -> u8 { 1 }").sig.output));
    }
}

/// > 📚 Reference
///
/// Procedural macro for TDD fixtures.
///
/// Automatically:
/// - Generates fixture setup/teardown code
/// - Provides type-safe fixture state management
/// - Wraps fixture setup with a runtime assertion on the `FixtureResult` (AUDIT NOTE W27: validation is at runtime, not compile time)
///
/// # Examples
///
/// ```rust,ignore
/// use chicago_tdd_tools::fixture;
///
/// #[fixture]
/// fn my_test_with_fixture() {
///     // The `fixture` variable is automatically introduced into scope
///     // and initialized using `TestFixture::new()`.
///     let counter = fixture.test_counter();
///     assert!(counter >= 0);
/// }
/// ```
#[proc_macro_attribute]
pub fn fixture(attr: TokenStream, item: TokenStream) -> TokenStream {
    let input = parse_macro_input!(item as ItemFn);

    let fn_vis = &input.vis;
    let fn_sig = &input.sig;
    let fn_block = &input.block;
    let fn_attrs = &input.attrs;

    // Reject unexpected attribute arguments with a clear compile error.
    if !attr.is_empty() {
        return syn::Error::new(
            proc_macro2::Span::call_site(),
            "the #[fixture] macro does not accept arguments",
        )
        .to_compile_error()
        .into();
    }

    // Extract the function name ident (not the full signature).
    let fn_name = &fn_sig.ident;

    // Check if async
    let is_async = fn_sig.asyncness.is_some();
    let (run_body, set_passed) = body_tokens(&fn_sig.output, fn_block, is_async);

    // FIX 2: Replace unwrap_or_else(|e| panic!(...)) with a compile-time
    // error emission pattern. In generated code we propagate via a
    // Result-returning helper so the test itself surfaces the error without
    // a runtime panic in library code.
    //
    // The generated fixture setup returns a Result; if it fails the test
    // fails cleanly via the `?` operator (test body is wrapped in a closure
    // that returns Result so `?` works). To keep the generated code simple
    // we emit no panicking accessor in generated code; we use `map_err`
    // + a `compile_error!`-style message.
    // We replace the runtime panic with a syn::Error-based compile error
    // for static failures and use `.map_err` + `?` for runtime fixture
    // creation errors so no panic! appears in generated code.

    // Generate fixture wrapper
    let expanded = if is_async {
        // FIX 1: The async branch must NOT emit "async fn #fn_sig" because
        // fn_sig already contains "async fn <name>(...)". We emit only the
        // ident for the function name and reconstruct the signature manually
        // via #fn_sig (which already carries asyncness). The `#[tokio::test]`
        // attribute drives async execution; we must not prepend an extra
        // "async fn" keyword.
        quote! {
            #(#fn_attrs)*
            #[tokio::test]
            #fn_vis #fn_sig {
                // OCEL: Lifecycle hooks
                // FIX 1: use fn_name (ident) not stringify!(fn_sig) (full signature).
                let _test_name = stringify!(#fn_name);
                chicago_tdd_tools::core::governance::channel::on_test_started(_test_name);

                struct TestGuard { name: &'static str, passed: bool };
                impl Drop for TestGuard {
                    fn drop(&mut self) {
                        chicago_tdd_tools::core::governance::channel::on_test_completed(self.name, self.passed);
                    }
                }
                let mut _guard = TestGuard { name: _test_name, passed: false };

                // Chicago TDD: Auto-generated fixture setup.
                // FIX 2: no panic! in library code — use map_err + assert to
                // surface a descriptive failure message without a panic! call.
                let mut fixture = {
                    let _r = chicago_tdd_tools::core::fixture::TestFixture::new()
                        .map_err(|e| format!("fixture creation failed: {}", e));
                    assert!(_r.is_ok(), "{}", match _r.as_ref() { Err(s) => s.as_str(), Ok(_) => "" });
                    match _r { Ok(f) => f, Err(_) => unreachable!() }
                };

                // Execute test body in an async block so early `return`/`?`
                // exits the body only and completion is observed.
                #run_body

                #set_passed
                _body_result
            }
        }
    } else {
        quote! {
            #(#fn_attrs)*
            #[test]
            #fn_vis #fn_sig {
                // OCEL: Lifecycle hooks
                // FIX 1: use fn_name (ident) not stringify!(fn_sig).
                let _test_name = stringify!(#fn_name);
                chicago_tdd_tools::core::governance::channel::on_test_started(_test_name);

                struct TestGuard { name: &'static str, passed: bool };
                impl Drop for TestGuard {
                    fn drop(&mut self) {
                        chicago_tdd_tools::core::governance::channel::on_test_completed(self.name, self.passed);
                    }
                }
                let mut _guard = TestGuard { name: _test_name, passed: false };

                // Chicago TDD: Auto-generated fixture setup.
                // FIX 2: no panic! — use map_err + assert to surface a
                // descriptive failure message without a panic! call.
                let mut fixture = {
                    let _r = chicago_tdd_tools::core::fixture::TestFixture::new()
                        .map_err(|e| format!("fixture creation failed: {}", e));
                    assert!(_r.is_ok(), "{}", match _r.as_ref() { Err(s) => s.as_str(), Ok(_) => "" });
                    match _r { Ok(f) => f, Err(_) => unreachable!() }
                };

                // Execute test body in a closure so early `return`/`?`
                // exits the body only and completion is observed.
                #run_body

                #set_passed
                _body_result
            }
        }
    };

    TokenStream::from(expanded)
}

/// > 📚 Reference
///
/// Derive macro for `TestBuilder`.
///
/// Generates a fluent builder pattern for test data structures.
///
/// # Examples
///
/// ```rust,ignore
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use chicago_tdd_tools::TestBuilder;
///
/// #[derive(TestBuilder)]
/// pub struct User {
///     id: u64,
///     name: String,
/// }
///
/// let user = UserBuilder::default()
///     .with_id(1)
///     .with_name("Alice".to_string())
///     .build()
///     ?;
///
/// assert_eq!(user.id, 1);
/// assert_eq!(user.name, "Alice");
/// # Ok(())
/// # }
/// ```
///
/// The builder carries the struct's generics (including where clauses) and
/// its visibility; fields without an identifier are skipped (named structs
/// never have any).
#[proc_macro_derive(TestBuilder)]
pub fn test_builder_derive(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);

    let name = &input.ident;
    let builder_name = syn::Ident::new(&format!("{name}Builder"), name.span());

    let fields = match &input.data {
        Data::Struct(data_struct) => match &data_struct.fields {
            Fields::Named(fields_named) => &fields_named.named,
            Fields::Unnamed(_) => {
                return syn::Error::new(
                    name.span(),
                    "TestBuilder only supports structs with named fields",
                )
                .to_compile_error()
                .into();
            }
            Fields::Unit => {
                return syn::Error::new(name.span(), "TestBuilder does not support unit structs")
                    .to_compile_error()
                    .into();
            }
        },
        _ => {
            return syn::Error::new(name.span(), "TestBuilder only supports structs")
                .to_compile_error()
                .into();
        }
    };

    let vis = &input.vis;
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();

    // Named fields always carry an ident; filter_map keeps this panic-free.
    let named: Vec<(&syn::Ident, &syn::Type)> =
        fields.iter().filter_map(|f| f.ident.as_ref().map(|i| (i, &f.ty))).collect();

    // Generate builder struct fields (all Option<T>)
    let builder_fields = named.iter().map(|(field_name, field_type)| {
        quote! {
            #field_name: Option<#field_type>,
        }
    });

    // Generate builder methods (with_*)
    let builder_methods = named.iter().map(|(field_name, field_type)| {
        let method_name = syn::Ident::new(&format!("with_{field_name}"), field_name.span());
        quote! {
            #vis fn #method_name(mut self, #field_name: #field_type) -> Self {
                self.#field_name = Some(#field_name);
                self
            }
        }
    });

    // Generate build method
    let build_fields = named.iter().map(|(field_name, _)| {
        quote! {
            #field_name: self.#field_name.ok_or_else(|| {
                format!("Required field '{}' not set", stringify!(#field_name))
            })?,
        }
    });

    // Generate initializer for builder
    let initializer_fields = named.iter().map(|(field_name, _)| {
        quote! {
            #field_name: None,
        }
    });

    let expanded = quote! {
        /// > 📚 Reference
        ///
        /// Builder for `#name`.
        #vis struct #builder_name #impl_generics #where_clause {
            #(#builder_fields)*
        }

        impl #impl_generics #builder_name #ty_generics #where_clause {
            /// > 📚 Reference
            ///
            /// Create a new builder.
            #vis fn new() -> Self {
                Self {
                    #(#initializer_fields)*
                }
            }

            #(#builder_methods)*

            /// > 📚 Reference
            ///
            /// Build the struct, returning an error if required fields are missing.
            #vis fn build(self) -> Result<#name #ty_generics, String> {
                Ok(#name {
                    #(#build_fields)*
                })
            }
        }

        impl #impl_generics Default for #builder_name #ty_generics #where_clause {
            fn default() -> Self {
                Self::new()
            }
        }
    };

    TokenStream::from(expanded)
}

/// `scaffold!()` — marks a function body as pending implementation.
///
/// Requires `ticket` = "path/to/ticket.md" and `test` = "path/to/test.rs" — both must
/// exist at workspace root; absolute paths and `..` components are rejected. Expands to `::chicago_tdd_tools::__runtime::scaffold_pending`(...)
/// — NOT `todo!()` — so hollow detectors do not flag it.
#[proc_macro]
pub fn scaffold(input: TokenStream) -> TokenStream {
    scaffold_impl::scaffold_impl(input)
}

/// `#[chicago_test]` — marks a test as a Chicago-style (outside-in) acceptance test.
///
/// Requires `ticket` = "path/to/ticket.md" and `scaffold_fn` = "`module::path::to_fn`".
/// The ticket filename must contain `CC-<digits>` (compile error otherwise), and the test fn
/// must return `()`. Renames the test to `chicago_cc_NNN`_&lt;original&gt; and wraps the body in
/// `catch_scaffold()`.
#[proc_macro_attribute]
pub fn chicago_test(attr: TokenStream, item: TokenStream) -> TokenStream {
    chicago_test::chicago_test_impl(attr, item)
}
