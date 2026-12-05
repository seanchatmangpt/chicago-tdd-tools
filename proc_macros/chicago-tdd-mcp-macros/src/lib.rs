//! Proc-macro attributes for chicago-tdd-mcp MCP testing.
//!
//! # `#[mcp_server_test]`
//!
//! Wraps an async test function with MCP server harness setup and teardown.
//! The test function receives a `McpSession<Ready>` as its only argument.
//!
//! ```ignore
//! use chicago_tdd_mcp_macros::mcp_server_test;
//!
//! #[mcp_server_test(bin = "oclnr-mcp")]
//! async fn lists_tools(mut session: chicago_tdd_mcp::McpSession<chicago_tdd_mcp::Ready>) {
//!     let tools = session.tools_list().await.unwrap();
//!     assert!(!tools.is_empty());
//! }
//! ```
//!
//! Binary resolution order:
//! 1. `OCLNR_MCP_BIN` env var (or the env var named by `env = "..."` argument)
//! 2. `which` lookup by binary name
//! 3. Test FAILS if neither resolves, unless `CHICAGO_MCP_ALLOW_MISSING_BIN=1` is set,
//!    in which case it is skipped with a stderr note
//!
//! The generated test returns `Result<(), Box<dyn Error>>`; spawn and handshake
//! errors are returned (no `expect`). The declared parameter pattern (e.g.
//! `mut session`) is bound to the initialized session by value.

use proc_macro::TokenStream;
use quote::quote;
use syn::{
    parse::{Parse, ParseStream},
    parse_macro_input, ItemFn, LitStr, Token,
};

struct TestArgs {
    bin: String,
    env_var: Option<String>,
}

impl Parse for TestArgs {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let mut bin = String::new();
        let mut env_var = None;

        while !input.is_empty() {
            let key: syn::Ident = input.parse()?;
            input.parse::<Token![=]>()?;
            let val: LitStr = input.parse()?;
            match key.to_string().as_str() {
                "bin" => bin = val.value(),
                "env" => env_var = Some(val.value()),
                other => {
                    return Err(syn::Error::new(
                        key.span(),
                        format!("unknown argument `{other}`; expected `bin` or `env`"),
                    ))
                }
            }
            if input.peek(Token![,]) {
                input.parse::<Token![,]>()?;
            }
        }

        if bin.is_empty() {
            return Err(input.error("missing required argument `bin = \"...\"`"));
        }

        Ok(Self { bin, env_var })
    }
}

/// Attribute macro that wires MCP server harness setup/teardown around a test.
///
/// The decorated async function may accept one argument of type
/// `chicago_tdd_mcp::McpSession<chicago_tdd_mcp::Ready>`, bound under its declared name.
#[proc_macro_attribute]
pub fn mcp_server_test(attr: TokenStream, item: TokenStream) -> TokenStream {
    let args = parse_macro_input!(attr as TestArgs);
    let func = parse_macro_input!(item as ItemFn);

    let fn_name = &func.sig.ident;
    let fn_body = &func.block;
    let fn_attrs = &func.attrs;
    let bin_name = &args.bin;

    // Bind the declared parameter (pattern, e.g. `mut session`) to the session;
    // zero params is allowed, more than one is refused.
    let param_binding = match func.sig.inputs.len() {
        0 => quote! {},
        1 => match func.sig.inputs.first() {
            Some(syn::FnArg::Typed(pt)) => {
                let pat = &pt.pat;
                quote! { let #pat = _mcp_session; }
            }
            _ => {
                return syn::Error::new_spanned(
                    &func.sig.inputs,
                    "mcp_server_test fn must not take `self`",
                )
                .into_compile_error()
                .into();
            }
        },
        _ => {
            return syn::Error::new_spanned(
                &func.sig.inputs,
                "mcp_server_test fn must accept at most one argument (the session)",
            )
            .into_compile_error()
            .into();
        }
    };

    // Env var name: explicit `env = "..."` or uppercase bin name + _BIN
    let env_var = args
        .env_var
        .unwrap_or_else(|| format!("{}_BIN", bin_name.to_uppercase().replace('-', "_")));

    let expanded = quote! {
        #(#fn_attrs)*
        #[tokio::test]
        async fn #fn_name() -> ::std::result::Result<(), ::std::boxed::Box<dyn ::std::error::Error>> {
            // Resolve binary: env var first, then PATH lookup
            let bin_path: Option<String> = std::env::var(#env_var).ok().or_else(|| {
                which::which(#bin_name).ok().map(|p| p.display().to_string())
            });

            let bin_path = match bin_path {
                Some(p) => p,
                None => {
                    // A missing binary is a failure unless explicitly opted out.
                    if std::env::var("CHICAGO_MCP_ALLOW_MISSING_BIN").as_deref() == Ok("1") {
                        eprintln!(
                            "Skipping {}: binary `{}` not found (CHICAGO_MCP_ALLOW_MISSING_BIN=1)",
                            stringify!(#fn_name), #bin_name
                        );
                        return Ok(());
                    }
                    return Err(format!(
                        "{}: binary `{}` not found (set {} or put it in PATH; \
                         set CHICAGO_MCP_ALLOW_MISSING_BIN=1 to skip)",
                        stringify!(#fn_name), #bin_name, #env_var
                    ).into());
                }
            };

            let cmd = tokio::process::Command::new(&bin_path);
            let harness = chicago_tdd_mcp::McpServerHarnessBuilder::new(cmd)
                .spawn()
                .await
                .map_err(|e| format!("failed to spawn MCP server: {e}"))?;

            let _mcp_session = chicago_tdd_mcp::McpSession::new(harness)
                .initialize()
                .await
                .map_err(|e| format!("MCP initialize handshake failed: {e}"))?;

            #param_binding
            let run = async move #fn_body;
            run.await;
            Ok(())
        }
    };

    expanded.into()
}
