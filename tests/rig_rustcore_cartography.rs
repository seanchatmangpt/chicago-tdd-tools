//! Rust Core cartography, lexical masking, and `SUT` immutability integration tests.

#![cfg(feature = "rig-compiler")]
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

use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::path::Path;

use chicago_tdd_tools::rig_compiler::cartographer::coi::{
    slice_cone_of_influence, slice_workspace_cone, CoiConstructKind,
};
use chicago_tdd_tools::rig_compiler::cartographer::lexical::{strip_checked, LexicalError};
use chicago_tdd_tools::rig_compiler::cartographer::lock_inventory::{
    compute_lock_inventory, compute_lock_inventory_checked, DependencyEdge, LifecycleScope,
};
use chicago_tdd_tools::rig_compiler::cartographer::traps::{
    enumerate_traps, map_preemption_sites, PreemptionKind, TrapKind,
};
use chicago_tdd_tools::rig_compiler::cartographer::{
    cartograph_snapshot, cartograph_snapshot_checked, parse_cargo_lock_packages,
    strip_rust_comments_and_literals, LockedPackage, PanicKind, SutCartography, SutSnapshot,
    TrojanKind, UnsafeKind,
};
use chicago_tdd_tools::rig_compiler::manifest::{aerospace_flight_control_toml, TargetProfile};
use chicago_tdd_tools::rig_compiler::{
    compile_sut_dir_readonly, verify_sovereign_bundle, FlightControlKernel, GallStanding, RigError,
    RigManifest, RigPipelineBuilder, RigVerdict, WasmGuestSutKernel,
};

/// Builds a [`SutSnapshot`] containing a single `src/lib.rs` file.
fn single_rust_snapshot(src: &str) -> SutSnapshot {
    let mut entries = BTreeMap::new();
    entries.insert(String::from("src/lib.rs"), src.as_bytes().to_vec());
    SutSnapshot::from_entries(entries)
}

/// Checks whether `cart` contains a specific [`UnsafeKind`] at `file` and `line`.
fn has_unsafe(cart: &SutCartography, file: &str, line: usize, kind: UnsafeKind) -> bool {
    cart.unsafe_sites
        .iter()
        .any(|site| site.file == file && site.line == line && site.kind == kind)
}

/// Checks whether `cart` contains a specific [`PanicKind`] at `file` and `line`.
fn has_panic(cart: &SutCartography, file: &str, line: usize, kind: PanicKind) -> bool {
    cart.panic_surfaces
        .iter()
        .any(|surf| surf.file == file && surf.line == line && surf.kind == kind)
}

/// Checks whether `cart` contains a specific [`TrojanKind`] at `file` and `line`.
fn has_trojan(cart: &SutCartography, file: &str, line: usize, kind: TrojanKind) -> bool {
    cart.trojan_findings
        .iter()
        .any(|finding| finding.file == file && finding.line == line && finding.kind == kind)
}

/// Writes a clean, deterministic cold Rust workspace into `root`.
fn write_cold_workspace(root: &Path) -> Result<(), Box<dyn Error>> {
    let src_dir = root.join("src");
    fs::create_dir_all(&src_dir)?;

    let cargo_toml = concat!(
        "[package]\n",
        "name = \"cold-flight-sut\"\n",
        "version = \"0.1.0\"\n",
        "edition = \"2021\"\n",
        "\n",
        "[lib]\n",
        "path = \"src/lib.rs\"\n",
    );
    let lib_rs = concat!(
        "#![no_std]\n",
        "#![forbid(unsafe_code)]\n",
        "\n",
        "pub mod voter;\n",
        "\n",
        "pub fn clamp_aoa(alpha_deg: f64) -> f64 {\n",
        "    if !alpha_deg.is_finite() {\n",
        "        return 0.0;\n",
        "    }\n",
        "    alpha_deg.clamp(-5.0, 15.0)\n",
        "}\n",
    );
    let voter_rs = concat!(
        "#![forbid(unsafe_code)]\n",
        "\n",
        "pub fn median_three(a: f64, b: f64, c: f64) -> Option<f64> {\n",
        "    if !a.is_finite() || !b.is_finite() || !c.is_finite() {\n",
        "        return None;\n",
        "    }\n",
        "    let low = a.min(b);\n",
        "    let high = a.max(b);\n",
        "    Some(c.clamp(low, high))\n",
        "}\n",
    );

    fs::write(root.join("Cargo.toml"), cargo_toml)?;
    fs::write(src_dir.join("lib.rs"), lib_rs)?;
    fs::write(src_dir.join("voter.rs"), voter_rs)?;
    Ok(())
}

/// Comments (line and nested block) and string/raw-string/byte-raw-string/char
/// literals must produce zero false positives across every hazard vector while
/// preserving lifetimes, raw identifiers, and exact newline counts.
#[test]
fn comments_and_strings_produce_zero_false_positives() {
    let src = concat!(
        "// unsafe { transmute } std::process::Command .unwrap() std::env::var(\"X\")\n",
        "/* nested /* .unwrap() .expect(\"e\") unsafe { static mut X: u8 = 0; } */ */\n",
        "/* multi-line outer comment\n",
        "   /* inner MaybeUninit::uninit() extern \"C\" { } .await */\n",
        "   std::fs::read(\"secret\") std::net::TcpStream::connect(\"127.0.0.1:1\")\n",
        "*/\n",
        "pub struct CleanEnvelope<'a> {\n",
        "    pub label: &'a str,\n",
        "}\n",
        "pub fn inspect<'a>(r#async: &'a str) -> CleanEnvelope<'a> {\n",
        "    let s1 = \"std::process::Command\";\n",
        "    let s2 = \"unsafe { std::mem::transmute(1_u32) } .unwrap() \\\"quoted\\\"\";\n",
        "    let s3 = r#\"static mut X\"#;\n",
        "    let s4 = r##\"MaybeUninit .expect(\"x\") #\"nested\"# SystemTime::now()\"##;\n",
        "    let s5 = br#\"std::fs::write(\"a\", b\"b\") .await\"#;\n",
        "    let s6 = cr#\"extern \"C\" { fn trap(); }\"#;\n",
        "    let ch_quote = '\"';\n",
        "    let ch_escaped = '\\'';\n",
        "    let _ = (s1, s2, s3, s4, s5, s6, ch_quote, ch_escaped);\n",
        "    CleanEnvelope { label: r#async }\n",
        "}\n",
    );

    let stripped = strip_rust_comments_and_literals(src);
    assert_eq!(stripped.matches('\n').count(), src.matches('\n').count());
    assert!(stripped.contains("CleanEnvelope<'a>"));
    assert!(stripped.contains("r#async"));

    let cart = cartograph_snapshot(&single_rust_snapshot(src));
    assert_eq!(cart.rust_files_scanned, 1);
    assert_eq!(cart.public_symbols, vec![String::from("CleanEnvelope"), String::from("inspect")]);
    assert!(cart.unsafe_sites.is_empty());
    assert!(cart.panic_surfaces.is_empty());
    assert!(cart.async_await_points.is_empty());
    assert!(cart.trojan_findings.is_empty());
    assert!(cart.ambient_authority_sites.is_empty());
}

/// Real `unsafe`, panic, `.await`, `std::process::Command`, `build.rs`,
/// `proc-macro = true`, and Unicode Bidi `\u{202E}` hazards must all be
/// detected with exact 1-based line numbers even after multi-line comments.
#[test]
fn real_hazards_detected_with_exact_one_based_line_numbers() {
    let lib_rs = concat!(
        "/* leading block comment\n",
        "   /* nested .unwrap() inside comment */\n",
        "*/\n",
        "pub fn real_unsafe_block() -> u32 {\n",
        "    let x = unsafe { 42_u32 };\n",
        "    x\n",
        "}\n",
        "pub fn real_transmute(v: f32) -> u32 {\n",
        "    unsafe {\n",
        "        std::mem::transmute::<f32, u32>(v)\n",
        "    }\n",
        "}\n",
        "pub fn real_maybe_uninit() -> core::mem::MaybeUninit<u8> {\n",
        "    core::mem::MaybeUninit::uninit()\n",
        "}\n",
        "static mut GLOBAL_COUNTER: u32 = 0;\n",
        "extern \"C\" {\n",
        "    fn external_c_hook();\n",
        "}\n",
        "pub fn real_unwrap(opt: Option<u32>) -> u32 {\n",
        "    opt.unwrap()\n",
        "}\n",
        "pub fn real_expect(opt: Option<u32>) -> u32 {\n",
        "    opt.expect(\"missing value\")\n",
        "}\n",
        "pub async fn real_await(fut: impl core::future::Future<Output = u32>) -> u32 {\n",
        "    fut.await\n",
        "}\n",
        "pub fn real_process_command() {\n",
        "    let _ = std::process::Command::new(\"echo\");\n",
        "}\n",
        "// hidden bidi override \u{202E} on line 32\n",
        "pub fn after_bidi() -> u32 { 1 }\n",
    );

    let cargo_toml = concat!(
        "[package]\n",
        "name = \"hazard-sut\"\n",
        "version = \"0.1.0\"\n",
        "edition = \"2021\"\n",
        "\n",
        "[lib]\n",
        "proc-macro = true\n",
    );

    let mut entries = BTreeMap::new();
    entries.insert(String::from("Cargo.toml"), cargo_toml.as_bytes().to_vec());
    entries.insert(String::from("build.rs"), b"fn main() {}\n".to_vec());
    entries.insert(String::from("src/lib.rs"), lib_rs.as_bytes().to_vec());

    let cart = cartograph_snapshot(&SutSnapshot::from_entries(entries));

    assert_eq!(cart.rust_files_scanned, 2);
    assert!(has_unsafe(&cart, "src/lib.rs", 5, UnsafeKind::Block));
    assert!(has_unsafe(&cart, "src/lib.rs", 9, UnsafeKind::Block));
    assert!(has_unsafe(&cart, "src/lib.rs", 10, UnsafeKind::Transmute));
    assert!(has_unsafe(&cart, "src/lib.rs", 13, UnsafeKind::MaybeUninit));
    assert!(has_unsafe(&cart, "src/lib.rs", 14, UnsafeKind::MaybeUninit));
    assert!(has_unsafe(&cart, "src/lib.rs", 16, UnsafeKind::StaticMut));
    assert!(has_unsafe(&cart, "src/lib.rs", 17, UnsafeKind::ExternC));

    assert!(has_panic(&cart, "src/lib.rs", 21, PanicKind::Unwrap));
    assert!(has_panic(&cart, "src/lib.rs", 24, PanicKind::Expect));

    assert_eq!(cart.async_await_points.len(), 1);
    assert_eq!(cart.async_await_points[0].file, "src/lib.rs");
    assert_eq!(cart.async_await_points[0].line, 27);

    assert!(has_trojan(&cart, "src/lib.rs", 30, TrojanKind::ProcessCommand));
    assert!(has_trojan(&cart, "src/lib.rs", 32, TrojanKind::UnicodeBidi));
    assert!(has_trojan(&cart, "build.rs", 1, TrojanKind::BuildScript));
    assert!(has_trojan(&cart, "Cargo.toml", 7, TrojanKind::ProcMacro));
    assert!(cart.public_symbols.contains(&String::from("after_bidi")));
}

/// Additional lexical edge cases: char literal `'"'` must not mask subsequent
/// hazards, `.await_field` must not false-positive as `.await`, and ambient
/// authority APIs (`std::env::`, `std::fs::`, `std::net::`, `SystemTime::now`)
/// must report exact 1-based line numbers.
#[test]
fn char_quotes_await_word_boundary_and_ambient_authority_lines() {
    let src = concat!(
        "pub fn after_char_quote(x: Option<u32>) -> u32 {\n",
        "    let _quote = '\"';\n",
        "    let _ = x.await_next;\n",
        "    let _ = std::env::var(\"MODE\");\n",
        "    let _ = std::fs::read(\"cfg.toml\");\n",
        "    let _ = std::net::TcpListener::bind(\"127.0.0.1:0\");\n",
        "    let _ = std::time::SystemTime::now();\n",
        "    x.unwrap()\n",
        "}\n",
    );

    let cart = cartograph_snapshot(&single_rust_snapshot(src));

    assert!(cart.async_await_points.is_empty());
    assert!(has_panic(&cart, "src/lib.rs", 8, PanicKind::Unwrap));
    assert_eq!(cart.ambient_authority_sites.len(), 4);
    assert_eq!(cart.ambient_authority_sites[0].line, 4);
    assert_eq!(cart.ambient_authority_sites[0].api, "std::env::");
    assert_eq!(cart.ambient_authority_sites[1].line, 5);
    assert_eq!(cart.ambient_authority_sites[1].api, "std::fs::");
    assert_eq!(cart.ambient_authority_sites[2].line, 6);
    assert_eq!(cart.ambient_authority_sites[2].api, "std::net::");
    assert_eq!(cart.ambient_authority_sites[3].line, 7);
    assert_eq!(cart.ambient_authority_sites[3].api, "SystemTime::now");
}

/// Real `TempDir` cold Rust workspace: `SutSnapshot::from_directory` skips
/// `.git` and `target`, `verify_directory_unchanged` passes before and after
/// `RigPipelineBuilder::execute`, and even a 1-byte modification on disk fails
/// with `RigError::SutModifiedDuringRun`.
#[test]
fn tempdir_cold_workspace_immutable_across_pipeline_and_refuses_one_byte_mutation(
) -> Result<(), Box<dyn Error>> {
    let temp_dir = tempfile::tempdir()?;
    write_cold_workspace(temp_dir.path())?;

    // `.git` and `target` must be excluded from the SUT census.
    let git_dir = temp_dir.path().join(".git");
    let target_dir = temp_dir.path().join("target").join("debug");
    fs::create_dir_all(&git_dir)?;
    fs::create_dir_all(&target_dir)?;
    fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n")?;
    fs::write(target_dir.join("build.stamp"), b"ignored\n")?;

    let initial_snapshot = SutSnapshot::from_directory(temp_dir.path())?;
    let initial_census = initial_snapshot.census();
    assert_eq!(initial_census.file_count, 3);

    SutSnapshot::verify_directory_unchanged(temp_dir.path(), &initial_census)?;

    let admitted = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
    let mut kernel = FlightControlKernel::new();
    let bundle = RigPipelineBuilder::new(admitted)
        .with_snapshot(initial_snapshot)
        .verify_sut_dir_unchanged(temp_dir.path().to_path_buf())
        .execute(&mut kernel)?;

    verify_sovereign_bundle(&bundle)?;
    assert_eq!(bundle.verdict, RigVerdict::Pass);
    assert!(bundle.external_sut_dir_scanned);
    assert_eq!(bundle.standing, GallStanding::PartialAlive);
    assert_eq!(bundle.cartography.census, initial_census);
    assert!(bundle.cartography.unsafe_sites.is_empty());
    assert!(bundle.cartography.panic_surfaces.is_empty());
    assert!(bundle.cartography.trojan_findings.is_empty());

    SutSnapshot::verify_directory_unchanged(temp_dir.path(), &initial_census)?;

    // Mutate exactly 1 byte in `src/voter.rs` (preserving total file byte length).
    let voter_path = temp_dir.path().join("src").join("voter.rs");
    let mut voter_bytes = fs::read(&voter_path)?;
    let last_idx = voter_bytes.len().checked_sub(1).ok_or("voter.rs unexpectedly empty")?;
    voter_bytes[last_idx] ^= 0x01;
    fs::write(&voter_path, &voter_bytes)?;

    let err = match SutSnapshot::verify_directory_unchanged(temp_dir.path(), &initial_census) {
        Ok(()) => return Err("expected SutModifiedDuringRun after 1-byte mutation".into()),
        Err(err) => err,
    };

    assert!(matches!(
        &err,
        RigError::SutModifiedDuringRun { before, after }
            if before == &initial_census.merkle_root_hex && after != before
    ));
    assert_eq!(err.code(), "CTDD-RIG-013");
    assert_eq!(err.broken_term(), "mu_unlawful");

    Ok(())
}

/// `RigPipelineBuilder::execute` itself must refuse with
/// `RigError::SutModifiedDuringRun` when the registered SUT directory differs
/// by 1 byte from the attached snapshot.
#[test]
fn pipeline_execute_refuses_modified_sut_directory() -> Result<(), Box<dyn Error>> {
    let temp_dir = tempfile::tempdir()?;
    write_cold_workspace(temp_dir.path())?;

    let snapshot = SutSnapshot::from_directory(temp_dir.path())?;

    // Modify 1 byte on disk before running the pipeline against the stale snapshot.
    let lib_path = temp_dir.path().join("src").join("lib.rs");
    let mut lib_bytes = fs::read(&lib_path)?;
    let last_idx = lib_bytes.len().checked_sub(1).ok_or("lib.rs unexpectedly empty")?;
    lib_bytes[last_idx] ^= 0x01;
    fs::write(&lib_path, &lib_bytes)?;

    let admitted = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
    let mut kernel = FlightControlKernel::new();
    let result = RigPipelineBuilder::new(admitted)
        .with_snapshot(snapshot)
        .verify_sut_dir_unchanged(temp_dir.path().to_path_buf())
        .execute(&mut kernel);

    assert!(matches!(result, Err(RigError::SutModifiedDuringRun { .. })));
    Ok(())
}

/// Writes a standalone `#![no_std]` `cdylib` WASM `SUT` crate into `root`
/// including a pre-pinned `Cargo.lock` so offline read-only builds never mutate `root`.
fn write_nostd_cdylib_workspace(root: &Path) -> Result<(), Box<dyn Error>> {
    let src_dir = root.join("src");
    fs::create_dir_all(&src_dir)?;

    let cargo_toml = concat!(
        "[package]\n",
        "name = \"cold-nostd-wasm-sut\"\n",
        "version = \"0.1.0\"\n",
        "edition = \"2021\"\n",
        "\n",
        "[workspace]\n",
        "\n",
        "[lib]\n",
        "crate-type = [\"cdylib\"]\n",
        "path = \"src/lib.rs\"\n",
        "\n",
        "[profile.release]\n",
        "panic = \"abort\"\n",
        "lto = true\n",
        "opt-level = \"z\"\n",
    );
    let cargo_lock = concat!(
        "# This file is automatically @generated by Cargo.\n",
        "# It is not intended for manual editing.\n",
        "version = 4\n",
        "\n",
        "[[package]]\n",
        "name = \"cold-nostd-wasm-sut\"\n",
        "version = \"0.1.0\"\n",
    );
    let lib_rs = concat!(
        "#![no_std]\n",
        "#![forbid(unsafe_code)]\n",
        "\n",
        "use core::panic::PanicInfo;\n",
        "\n",
        "#[panic_handler]\n",
        "fn panic(_info: &PanicInfo<'_>) -> ! {\n",
        "    loop {}\n",
        "}\n",
        "\n",
        "#[no_mangle]\n",
        "pub extern \"C\" fn ctdd_sut_step(\n",
        "    _tick: i64,\n",
        "    primary: f64,\n",
        "    secondary: f64,\n",
        "    tertiary: f64,\n",
        "    fault: i32,\n",
        ") -> i32 {\n",
        "    if fault != 0 || !primary.is_finite() || !secondary.is_finite() || !tertiary.is_finite()\n",
        "    {\n",
        "        return 2;\n",
        "    }\n",
        "    if primary > 15.0 || primary < -5.0 {\n",
        "        return 2;\n",
        "    }\n",
        "    0\n",
        "}\n",
        "\n",
        "#[no_mangle]\n",
        "pub const extern \"C\" fn ctdd_sut_brownout_reset() {}\n",
    );

    fs::write(root.join("Cargo.toml"), cargo_toml)?;
    fs::write(root.join("Cargo.lock"), cargo_lock)?;
    fs::write(src_dir.join("lib.rs"), lib_rs)?;
    Ok(())
}

/// `parse_cargo_lock_packages` must extract exact package names, versions,
/// and optional checksums from both the real workspace `Cargo.lock` and
/// synthetic lockfiles, and cartography must fold them into `cartography_digest`.
#[test]
fn parse_cargo_lock_packages_handles_real_and_synthetic_locks() {
    let real_lock = include_str!("../Cargo.lock");
    let real_packages = parse_cargo_lock_packages(real_lock);
    assert!(!real_packages.is_empty());
    assert!(real_packages.iter().any(|pkg| pkg.name == "chicago-tdd-tools"));
    assert!(real_packages.iter().any(|pkg| {
        pkg.name == "ahash"
            && pkg.version == "0.8.12"
            && pkg.checksum.as_deref()
                == Some("5a15f179cd60c4584b8a8c596927aadc462e27f2ca70c04e0071964a73ba7a75")
    }));

    let synthetic_lock = concat!(
        "version = 4\n",
        "\n",
        "[[package]]\n",
        "name = \"cold-flight-sut\"\n",
        "version = \"0.1.0\"\n",
        "\n",
        "[[package]]\n",
        "name = \"libm\"\n",
        "version = \"0.2.11\"\n",
        "checksum = \"8355be11b20d696c8f18f4cc018c42b98216194605a6a0c842c27f99fbfa6e2e\"\n",
    );
    let parsed = parse_cargo_lock_packages(synthetic_lock);
    assert_eq!(
        parsed,
        vec![
            LockedPackage {
                name: String::from("cold-flight-sut"),
                version: String::from("0.1.0"),
                checksum: None,
            },
            LockedPackage {
                name: String::from("libm"),
                version: String::from("0.2.11"),
                checksum: Some(String::from(
                    "8355be11b20d696c8f18f4cc018c42b98216194605a6a0c842c27f99fbfa6e2e",
                )),
            },
        ]
    );

    let mut entries_a = BTreeMap::new();
    entries_a.insert(String::from("Cargo.lock"), synthetic_lock.as_bytes().to_vec());
    entries_a.insert(String::from("src/lib.rs"), b"pub fn step() {}\n".to_vec());
    let cart_a = cartograph_snapshot(&SutSnapshot::from_entries(entries_a));
    assert_eq!(cart_a.locked_packages, parsed);

    let mut entries_b = BTreeMap::new();
    entries_b.insert(
        String::from("Cargo.lock"),
        synthetic_lock.replace("0.2.11", "0.2.12").into_bytes(),
    );
    entries_b.insert(String::from("src/lib.rs"), b"pub fn step() {}\n".to_vec());
    let cart_b = cartograph_snapshot(&SutSnapshot::from_entries(entries_b));
    assert_ne!(cart_a.cartography_digest, cart_b.cartography_digest);
}

/// `compile_sut_dir_readonly` on a temporary `#![no_std]` `cdylib` crate must
/// either emit a validated `.wasm` binary or refuse honestly with a typed error,
/// while preserving zero-byte disk immutability in `--sut-dir`.
#[test]
fn compile_sut_dir_readonly_nostd_cdylib_leaves_sut_dir_byte_identical(
) -> Result<(), Box<dyn Error>> {
    let temp_dir = tempfile::tempdir()?;
    write_nostd_cdylib_workspace(temp_dir.path())?;

    let initial_snapshot = SutSnapshot::from_directory(temp_dir.path())?;
    let initial_census = initial_snapshot.census();
    assert_eq!(initial_census.file_count, 3);

    match compile_sut_dir_readonly(temp_dir.path()) {
        Ok(wasm_bytes) => {
            assert!(wasm_bytes.starts_with(&[0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00]));
            let kernel = WasmGuestSutKernel::from_wasm_bytes(
                "cold-nostd-wasm-sut",
                TargetProfile::AerospaceFlightControl,
                wasm_bytes,
                100_000,
            )?;
            assert!(kernel.memory_pages() >= 1);
        }
        Err(err) => {
            assert!(matches!(err, RigError::WasmCompileFailed(_) | RigError::WasmBinaryInvalid(_)));
            assert!(matches!(err.code(), "CTDD-RIG-022" | "CTDD-RIG-020"));
            assert_eq!(err.broken_term(), "mu_on_O");
        }
    }

    SutSnapshot::verify_directory_unchanged(temp_dir.path(), &initial_census)?;
    assert!(!temp_dir.path().join("target").exists());

    let missing_manifest_dir = tempfile::tempdir()?;
    let empty_census = SutSnapshot::from_directory(missing_manifest_dir.path())?.census();
    let Err(missing_err) = compile_sut_dir_readonly(missing_manifest_dir.path()) else {
        return Err("expected WasmCompileFailed for directory without Cargo.toml".into());
    };
    assert!(matches!(missing_err, RigError::WasmCompileFailed(_)));
    assert_eq!(missing_err.code(), "CTDD-RIG-022");
    assert_eq!(missing_err.broken_term(), "mu_on_O");
    SutSnapshot::verify_directory_unchanged(missing_manifest_dir.path(), &empty_census)?;

    Ok(())
}

/// Multiline formatting (`foo\n    .unwrap()`, `unsafe\n{\n}`, `fut\n    .await`)
/// must still be detected with exact 1-based line numbers.
#[test]
fn multiline_unwrap_unsafe_and_await_detected_with_exact_lines() {
    let src = concat!(
        "pub fn multiline_hazards(opt: Option<u32>) -> u32 {\n", // line 1
        "    let v = opt\n",                                     // line 2
        "        .unwrap();\n",                                  // line 3
        "    unsafe\n",                                          // line 4
        "    {\n",                                               // line 5
        "        let _ = v;\n",                                  // line 6
        "    }\n",                                               // line 7
        "    v\n",                                               // line 8
        "}\n",                                                   // line 9
        "pub async fn multiline_await(fut: impl core::future::Future<Output = u32>) -> u32 {\n", // line 10
        "    fut\n",        // line 11
        "        .await\n", // line 12
        "}\n",              // line 13
    );

    let cart = cartograph_snapshot(&single_rust_snapshot(src));
    assert!(has_panic(&cart, "src/lib.rs", 3, PanicKind::Unwrap));
    assert!(has_unsafe(&cart, "src/lib.rs", 4, UnsafeKind::Block));
    assert_eq!(cart.async_await_points.len(), 1);
    assert_eq!(cart.async_await_points[0].line, 12);
}

/// MP-01 / DoD 3: the domain-separated Merkle census root must be stable
/// across entry insertion order and directory iteration order, and a single
/// mutated byte in any file must fail closed with `SutModifiedDuringRun`.
#[test]
fn merkle_root_is_order_stable_and_refuses_any_single_mutated_byte() -> Result<(), Box<dyn Error>> {
    let mut entries_a = BTreeMap::new();
    entries_a.insert(String::from("src/zeta.rs"), b"pub fn z() {}\n".to_vec());
    entries_a.insert(String::from("src/alpha.rs"), b"pub fn a() {}\n".to_vec());
    entries_a.insert(String::from("Cargo.toml"), b"[package]\n".to_vec());
    let mut entries_b = BTreeMap::new();
    entries_b.insert(String::from("Cargo.toml"), b"[package]\n".to_vec());
    entries_b.insert(String::from("src/alpha.rs"), b"pub fn a() {}\n".to_vec());
    entries_b.insert(String::from("src/zeta.rs"), b"pub fn z() {}\n".to_vec());
    assert_eq!(
        SutSnapshot::from_entries(entries_a).census(),
        SutSnapshot::from_entries(entries_b).census()
    );

    let temp_dir = tempfile::tempdir()?;
    write_cold_workspace(temp_dir.path())?;
    let census_one = SutSnapshot::from_directory(temp_dir.path())?.census();
    let census_two = SutSnapshot::from_directory(temp_dir.path())?.census();
    assert_eq!(census_one, census_two);

    // Mutate exactly one byte in src/lib.rs and require typed refusal.
    let lib_path = temp_dir.path().join("src").join("lib.rs");
    let mut lib_bytes = fs::read(&lib_path)?;
    let first = lib_bytes.first_mut().ok_or("lib.rs unexpectedly empty")?;
    *first ^= 0x01;
    fs::write(&lib_path, &lib_bytes)?;
    assert!(matches!(
        SutSnapshot::verify_directory_unchanged(temp_dir.path(), &census_one),
        Err(RigError::SutModifiedDuringRun { .. })
    ));
    Ok(())
}

/// Spec 149–157: unterminated block comments, strings, raw strings, and
/// escaped char literals are typed refusals; closed-but-adversarial sources
/// pass with exact line preservation.
#[test]
fn unterminated_constructs_are_typed_refusals_and_adversarial_source_passes(
) -> Result<(), Box<dyn Error>> {
    assert_eq!(
        strip_checked("/* /* nested */ still open"),
        Err(LexicalError::UnterminatedBlockComment { line: 1 })
    );
    assert_eq!(
        strip_checked("let a = \"escaped \\\" but open"),
        Err(LexicalError::UnterminatedString { line: 1 })
    );
    assert_eq!(
        strip_checked("let s = r##\"no close"),
        Err(LexicalError::UnterminatedRawString { line: 1, hash_count: 2 })
    );
    assert_eq!(
        strip_checked("let c = '\\u{1F600}"),
        Err(LexicalError::UnterminatedCharLiteral { line: 1 })
    );

    // Lifetimes and raw identifiers are never char literals and must not refuse.
    strip_checked("pub fn f<'a>(x: &'a str, r#async: u32) -> &'a str { x }\n")?;

    let src = "/* a\nb */ let s = \"x\\ny\";\nlet c = '\\'';\n";
    let out = match strip_checked(src) {
        Ok(stripped) => stripped,
        Err(err) => return Err(Box::new(err)),
    };
    assert_eq!(out.matches('\n').count(), src.matches('\n').count());
    assert!(out.contains("let s ="));
    assert!(out.contains("let c ="));
    Ok(())
}

/// Spec 149–157 CoI slicer: unsafe constructs are traced backward along call
/// edges to exported safe pub symbols; `unsafe fn` exports and clean exports
/// are excluded; the call-graph digest is deterministic and input-sensitive.
#[test]
fn cone_of_influence_traces_unsafe_back_to_exported_safe_pub_symbols() {
    let src = concat!(
        "fn unsafe_helper() -> u32 {\n",
        "    unsafe { 42_u32 }\n",
        "}\n",
        "pub unsafe fn raw_entry(p: *const u8) -> u8 {\n",
        "    let v = *p;\n",
        "    v\n",
        "}\n",
        "fn mid() -> u32 { unsafe_helper() }\n",
        "pub fn exported_entry() -> u32 {\n",
        "    mid()\n",
        "}\n",
        "pub fn clean_export() -> u32 { 7 }\n",
    );
    let coi = slice_cone_of_influence("src/lib.rs", src);
    assert!(coi
        .constructs
        .iter()
        .any(|c| c.kind == CoiConstructKind::UnsafeBlock && c.line == 2));
    assert!(coi
        .constructs
        .iter()
        .any(|c| c.kind == CoiConstructKind::RawPointerDeref && c.line == 5));
    // `p: *const u8` in parameter-type position is not a dereference.
    assert!(!coi
        .constructs
        .iter()
        .any(|c| c.kind == CoiConstructKind::RawPointerDeref && c.line == 4));
    assert_eq!(coi.exposed_safe_symbols.len(), 1);
    assert_eq!(coi.exposed_safe_symbols[0].name, "exported_entry");
    assert_eq!(coi.exposed_safe_symbols[0].reached_constructs.len(), 1);
    assert_eq!(coi.exposed_safe_symbols[0].reached_constructs[0].line, 2);

    let coi_again = slice_cone_of_influence("src/lib.rs", src);
    assert_eq!(coi.call_graph_digest_hex, coi_again.call_graph_digest_hex);
    let mutated = src.replace("42_u32", "43_u32");
    assert_ne!(
        coi.call_graph_digest_hex,
        slice_cone_of_influence("src/lib.rs", &mutated).call_graph_digest_hex
    );

    let kinds_src = concat!(
        "static mut FLAG: u8 = 0;\n",
        "extern \"C\" { fn hook(); }\n",
        "unsafe impl Send for Marker {}\n",
        "pub fn kernel_entry() {\n",
        "    let _ = core::mem::transmute::<u8, u8>(0_u8);\n",
        "    let _ = core::mem::MaybeUninit::<u8>::uninit();\n",
        "    unsafe { core::arch::asm!(\"nop\"); }\n",
        "}\n",
    );
    let kinds = slice_cone_of_influence("src/lib.rs", kinds_src);
    for (kind, line) in [
        (CoiConstructKind::StaticMut, 1),
        (CoiConstructKind::FfiDeclaration, 2),
        (CoiConstructKind::UnsafeTraitImpl, 3),
        (CoiConstructKind::ReinterpretCast, 5),
        (CoiConstructKind::MaybeUninit, 6),
        (CoiConstructKind::InlineAsm, 7),
        (CoiConstructKind::UnsafeBlock, 7),
    ] {
        assert!(
            kinds.constructs.iter().any(|c| c.kind == kind && c.line == line),
            "missing {kind:?} at line {line}"
        );
    }
    assert_eq!(kinds.exposed_safe_symbols.len(), 1);
    assert_eq!(kinds.exposed_safe_symbols[0].name, "kernel_entry");
    assert_eq!(kinds.exposed_safe_symbols[0].reached_constructs.len(), 4);
}

/// Spec 149–157 trap enumerator and preemption map: abort, slice indexing,
/// division/remainder, narrowing casts, RefCell traps, panic-family macros,
/// `.await` suspension points, and lock acquisitions are all reported with
/// exact lines; lock-free `.read()` is never misreported.
#[test]
fn trap_enumerator_and_preemption_map_report_every_hazard_class() {
    let src = concat!(
        "pub fn traps(opt: Option<u32>, items: &[u8], a: u32, b: u32) -> u32 {\n",
        "    let _ = opt.unwrap();\n",
        "    let _ = opt.expect(\"e\");\n",
        "    let _ = items[0];\n",
        "    let q = a / b;\n",
        "    let r = a % b;\n",
        "    let n = a as u8;\n",
        "    let _ = std::process::abort();\n",
        "    let cell = core::cell::RefCell::new(0_u32);\n",
        "    let _ = cell.borrow_mut();\n",
        "    panic!(\"no\");\n",
        "    todo!(\"t\")\n",
        "}\n",
    );
    let traps = enumerate_traps("src/lib.rs", src);
    for (kind, line) in [
        (TrapKind::Unwrap, 2),
        (TrapKind::Expect, 3),
        (TrapKind::SliceIndex, 4),
        (TrapKind::Division, 5),
        (TrapKind::Remainder, 6),
        (TrapKind::NarrowingCast, 7),
        (TrapKind::Abort, 8),
        (TrapKind::RefCellBorrow, 10),
        (TrapKind::PanicMacro, 11),
        (TrapKind::TodoMacro, 12),
    ] {
        assert!(
            traps.iter().any(|t| t.kind == kind && t.line == line),
            "missing {kind:?} at line {line}"
        );
    }
    assert!(enumerate_traps(
        "src/lib.rs",
        "pub fn f(a: u32, b: u32) -> u32 { a.checked_div(b).unwrap_or(0) }\n"
    )
    .is_empty());

    let async_src = concat!(
        "pub async fn scheduler(m: std::sync::Mutex<u32>, fut: impl core::future::Future<Output = u32>) -> u32 {\n",
        "    let rw_lock = std::sync::RwLock::new(0_u32);\n",
        "    let guard = rw_lock.write();\n",
        "    let v = fut.await;\n",
        "    let _ = file_handle.read();\n",
        "    let g = m.lock();\n",
        "    v\n",
        "}\n",
    );
    let preempt = map_preemption_sites("src/lib.rs", async_src);
    assert!(preempt.iter().any(|p| p.kind == PreemptionKind::AwaitSuspension && p.line == 4));
    assert_eq!(preempt.iter().filter(|p| p.kind == PreemptionKind::LockAcquire).count(), 2);
    assert!(preempt.iter().all(|p| p.line != 5));
}

/// Spec 149–157 lock inventory + addendum alignment: typed
/// (package, version, checksum, dependency edges) records with SPDX
/// build/test/runtime lifecycle scopes, all folded into a deterministic
/// domain-separated digest.
#[test]
fn lock_inventory_edges_lifecycle_scopes_and_digest_are_typed_and_sensitive() {
    let lock_toml = concat!(
        "version = 4\n\n",
        "[[package]]\nname = \"sut\"\nversion = \"0.1.0\"\ndependencies = [\n \"libm\",\n]\n\n",
        "[[package]]\nname = \"libm\"\nversion = \"0.2.11\"\nchecksum = \"8355be11b20d696c8f18f4cc018c42b98216194605a6a0c842c27f99fbfa6e2e\"\n",
    );
    let manifest = concat!(
        "[dependencies]\nlibm = \"0.2\"\n\n",
        "[dev-dependencies]\ntracing = \"0.1\"\n\n",
        "[build-dependencies]\ncc = \"1.0\"\n",
    );
    let inventory = compute_lock_inventory(lock_toml, &[manifest]);
    assert_eq!(inventory.packages.len(), 2);
    assert_eq!(
        inventory.edges,
        vec![DependencyEdge { from: String::from("sut"), to: String::from("libm") }]
    );
    assert!(inventory
        .scoped_packages
        .iter()
        .any(|s| s.package == "libm" && s.scope == LifecycleScope::Runtime));
    assert!(inventory
        .scoped_packages
        .iter()
        .any(|s| s.package == "tracing" && s.scope == LifecycleScope::Test));
    assert!(inventory
        .scoped_packages
        .iter()
        .any(|s| s.package == "cc" && s.scope == LifecycleScope::Build));

    let inventory_again = compute_lock_inventory(lock_toml, &[manifest]);
    assert_eq!(inventory.inventory_digest, inventory_again.inventory_digest);
    let inventory_duplicated_manifests = compute_lock_inventory(lock_toml, &[manifest, manifest]);
    assert_eq!(inventory.inventory_digest, inventory_duplicated_manifests.inventory_digest);
    let inventory_version_bump =
        compute_lock_inventory(&lock_toml.replace("0.2.11", "0.2.12"), &[manifest]);
    assert_ne!(inventory.inventory_digest, inventory_version_bump.inventory_digest);
    let inventory_scope_shift =
        compute_lock_inventory(lock_toml, &["[dev-dependencies]\nlibm = \"0.2\"\n"]);
    assert_ne!(inventory.inventory_digest, inventory_scope_shift.inventory_digest);
}

/// GAP-001 & GAP-002: `strip_checked` masks unescaped/escaped char literals and
/// `b`/`c` prefixes while preserving trailing code; `cartograph_snapshot_checked`
/// refuses unterminated constructs and invalid UTF-8 bytes and populates
/// unified CoI/trap/lock digests plus TOML 1.1 round-trip.
#[test]
fn checked_cartography_refuses_lexical_and_utf8_faults_and_unifies_planes(
) -> Result<(), Box<dyn Error>> {
    let char_src = "let q = '\"'; let c = '\\''; let b = b'\"'; let bs = b\"hi\"; let cs = c\"hi\"; unsafe { 1 };";
    let masked = strip_checked(char_src)?;
    assert_eq!(masked.matches('\n').count(), char_src.matches('\n').count());
    assert!(masked.contains("unsafe { 1 };"));

    let unterminated =
        single_rust_snapshot("/* unterminated\nunsafe { std::mem::transmute::<u8, u8>(0) }\n");
    assert!(matches!(
        cartograph_snapshot_checked(&unterminated),
        Err(RigError::VerificationFailed(_))
    ));

    let mut invalid_utf8 = BTreeMap::new();
    invalid_utf8.insert(String::from("src/lib.rs"), b"pub fn bad() { let _ = \xFF; }\n".to_vec());
    assert!(matches!(
        cartograph_snapshot_checked(&SutSnapshot::from_entries(invalid_utf8)),
        Err(RigError::VerificationFailed(_))
    ));

    let asm_snap = single_rust_snapshot(
        "pub fn entry(items: &[u8], idx: usize) -> u8 {\n    unsafe { core::arch::asm!(\"nop\"); }\n    items[idx]\n}\n",
    );
    let cart = cartograph_snapshot_checked(&asm_snap)?;
    assert!(has_unsafe(&cart, "src/lib.rs", 2, UnsafeKind::InlineAsm));
    assert!(cart.trap_count >= 1);
    assert!(!cart.coi_callgraph_digest_hex.is_empty());
    assert!(!cart.lock_inventory_digest_hex.is_empty());

    let encoded = toml::to_string_pretty(&cart)?;
    let decoded: SutCartography = toml::from_str(&encoded)?;
    assert_eq!(decoded, cart);
    Ok(())
}

/// GAP-003: Multiline hazards, `/=`, `%=`, narrowing casts, `global_asm!`,
/// comment-free `extern "C"`, and `[u8; 4]` slice-index false-positive immunity.
#[test]
fn multiline_hazards_and_false_positive_immunity() -> Result<(), Box<dyn Error>> {
    let src = concat!(
        "// extern \"C\" { fn decoy(); }\n",
        "pub trait Foo {}\n",
        "impl Foo for [u8; 4] {}\n",
        "pub fn hazards(x: u64, mut a: u32, b: u32, items: &[u8], idx: usize) -> u8 {\n",
        "    a /= b;\n",
        "    a %= b;\n",
        "    let _ = a.unchecked_div(b);\n",
        "    let _ = std::process::\n",
        "        Command::new(\"sh\");\n",
        "    unsafe { core::arch::global_asm!(\"nop\"); }\n",
        "    let _ = items[idx];\n",
        "    let _ = x\n",
        "        as u8;\n",
        "    (x as usize) as u8\n",
        "}\n",
    );
    let cart = cartograph_snapshot_checked(&single_rust_snapshot(src))?;
    assert!(!cart.unsafe_sites.iter().any(|s| s.kind == UnsafeKind::ExternC));
    assert!(has_unsafe(&cart, "src/lib.rs", 10, UnsafeKind::InlineAsm));
    assert!(has_trojan(&cart, "src/lib.rs", 9, TrojanKind::ProcessCommand));
    assert!(has_panic(&cart, "src/lib.rs", 13, PanicKind::NarrowingCast));

    let traps = enumerate_traps("src/lib.rs", src);
    assert!(!traps.iter().any(|t| t.kind == TrapKind::SliceIndex && t.line == 3));
    assert!(traps.iter().any(|t| t.kind == TrapKind::SliceIndex && t.line == 11));
    assert!(traps.iter().any(|t| t.kind == TrapKind::Division && t.line == 5));
    assert!(traps.iter().any(|t| t.kind == TrapKind::Remainder && t.line == 6));
    assert!(traps.iter().any(|t| t.kind == TrapKind::Division && t.line == 7));
    assert!(traps.iter().any(|t| t.kind == TrapKind::NarrowingCast && t.line == 13));
    Ok(())
}

/// GAP-004: Workspace-wide inter-procedural CoI resolves module paths, `pub use`
/// re-exports, turbofish calls, and `impl` methods while excluding dead private code.
#[test]
fn workspace_coi_resolves_cross_file_turbofish_pub_use_and_impl_methods(
) -> Result<(), Box<dyn Error>> {
    let lib_rs = concat!(
        "mod mod_b;\n",
        "pub use mod_b::reexported_gate;\n",
        "pub fn entry() {\n",
        "    mod_b::private_helper::<u32>();\n",
        "}\n",
    );
    let mod_b_rs = concat!(
        "pub struct Controller;\n",
        "impl Controller {\n",
        "    pub fn step(&self) {\n",
        "        self.inner_unsafe();\n",
        "    }\n",
        "    fn inner_unsafe(&self) {\n",
        "        unsafe { core::arch::asm!(\"nop\"); }\n",
        "    }\n",
        "}\n",
        "pub fn reexported_gate() {\n",
        "    let ctrl = Controller;\n",
        "    ctrl.step();\n",
        "}\n",
        "pub(crate) fn private_helper<T>() {\n",
        "    vuln_sym();\n",
        "}\n",
        "fn dead_private() {\n",
        "    dead_vuln();\n",
        "}\n",
    );

    let ws = slice_workspace_cone(&[("src/lib.rs", lib_rs), ("src/mod_b.rs", mod_b_rs)]);
    assert!(ws
        .call_edges
        .iter()
        .any(|(c, t)| c == "crate::entry" && t == "crate::mod_b::private_helper"));
    assert!(ws.exposed_safe_symbols.iter().any(|s| s.name == "reexported_gate"));

    let mut entries = BTreeMap::new();
    entries.insert(String::from("src/lib.rs"), lib_rs.as_bytes().to_vec());
    entries.insert(String::from("src/mod_b.rs"), mod_b_rs.as_bytes().to_vec());
    let cart = cartograph_snapshot_checked(&SutSnapshot::from_entries(entries))?;

    assert!(cart.is_symbol_or_crate_reachable_from_exports("", "vuln_sym").is_some());
    assert!(cart.is_symbol_or_crate_reachable_from_exports("", "dead_vuln").is_none());
    assert!(cart
        .workspace_coi_exposed_symbols
        .iter()
        .any(|sym| sym.contains("reexported_gate")));
    Ok(())
}

/// GAP-005: Lossless `Cargo.lock` v1 (`[root]` + `[metadata]` checksums),
/// multi-version `syn` disambiguation, malformed TOML refusal, and `Cargo.toml`
/// `[dependencies.*]`, `target.*`, `[workspace.dependencies]`, and renamed packages.
#[test]
fn lock_inventory_v1_multiversion_malformed_and_cargo_toml_scopes() -> Result<(), Box<dyn Error>> {
    let lock_v1 = concat!(
        "[root]\n",
        "name = \"cold-app\"\n",
        "version = \"0.1.0\"\n",
        "dependencies = [\n",
        " \"syn 2.0.1 (registry+https://github.com/rust-lang/crates.io-index)\",\n",
        " \"legacy 1.0.0 (registry+https://github.com/rust-lang/crates.io-index)\",\n",
        "]\n\n",
        "[[package]]\n",
        "name = \"legacy\"\n",
        "version = \"1.0.0\"\n",
        "dependencies = [\n",
        " \"syn 3.0.0 (registry+https://github.com/rust-lang/crates.io-index)\",\n",
        "]\n\n",
        "[[package]]\n",
        "name = \"syn\"\n",
        "version = \"2.0.1\"\n\n",
        "[[package]]\n",
        "name = \"syn\"\n",
        "version = \"3.0.0\"\n\n",
        "[metadata]\n",
        "\"checksum syn 2.0.1 (registry+https://github.com/rust-lang/crates.io-index)\" = \"aaaa\"\n",
        "\"checksum syn 3.0.0 (registry+https://github.com/rust-lang/crates.io-index)\" = \"bbbb\"\n",
    );
    let manifest_toml = concat!(
        "[package]\n",
        "name = \"cold-app\"\n",
        "version = \"0.1.0\"\n\n",
        "[dependencies.serde]\n",
        "version = \"1.0\"\n\n",
        "[dependencies.my_rng]\n",
        "package = \"rand\"\n",
        "version = \"0.8\"\n\n",
        "[target.'cfg(unix)'.dependencies]\n",
        "libc = \"0.2\"\n\n",
        "[workspace.dependencies]\n",
        "syn = \"2.0\"\n\n",
        "[dev-dependencies]\n",
        "dev_only_crate = \"0.1\"\n",
    );

    let inv = compute_lock_inventory_checked(lock_v1, &[manifest_toml])?;
    assert_eq!(inv.packages.len(), 4);
    assert!(inv
        .packages
        .iter()
        .any(|p| p.name == "syn" && p.version == "2.0.1" && p.checksum.as_deref() == Some("aaaa")));
    assert!(inv.edges.contains(&DependencyEdge {
        from: String::from("cold-app"),
        to: String::from("syn@2.0.1")
    }));
    assert!(inv
        .edges
        .contains(&DependencyEdge { from: String::from("legacy"), to: String::from("syn@3.0.0") }));
    for expected_runtime in ["serde", "rand", "libc", "syn"] {
        assert!(inv
            .scoped_packages
            .iter()
            .any(|s| s.package == expected_runtime && s.scope == LifecycleScope::Runtime));
    }
    assert!(inv
        .scoped_packages
        .iter()
        .any(|s| s.package == "dev_only_crate" && s.scope == LifecycleScope::Test));

    assert!(matches!(
        compute_lock_inventory_checked("not = [valid", &[manifest_toml]),
        Err(RigError::VerificationFailed(_))
    ));
    assert!(matches!(
        compute_lock_inventory_checked(lock_v1, &["broken = [toml"]),
        Err(RigError::VerificationFailed(_))
    ));
    Ok(())
}

/// GAP-006: Expanded Unicode Trojan Source (`U+200F`, `U+200B`), `include_str!`,
/// `use`-aliased/multiline ambient authority, and symlink refusal.
#[test]
fn trojan_unicode_aliased_ambient_and_symlink_refusal() -> Result<(), Box<dyn Error>> {
    let src = concat!(
        "use std::fs;\n",
        "use std::env as host_env;\n",
        "// invisible \u{200F} and zero-width \u{200B}\n",
        "pub fn probe() {\n",
        "    let _ = include_str!(\"/etc/passwd\");\n",
        "    let _ = fs::read(\"x\");\n",
        "    let _ = host_env::var(\"KEY\");\n",
        "    let _ = std::\n",
        "        net::TcpListener::bind(\"127.0.0.1:0\");\n",
        "}\n",
    );
    let cart = cartograph_snapshot_checked(&single_rust_snapshot(src))?;
    assert!(has_trojan(&cart, "src/lib.rs", 3, TrojanKind::UnicodeBidi));
    assert!(has_trojan(&cart, "src/lib.rs", 5, TrojanKind::IncludeBytes));
    assert!(cart.ambient_authority_sites.iter().any(|s| s.line == 6 && s.api == "std::fs::"));
    assert!(cart
        .ambient_authority_sites
        .iter()
        .any(|s| s.line == 7 && s.api == "std::env::"));
    assert!(cart
        .ambient_authority_sites
        .iter()
        .any(|s| s.line == 8 && s.api == "std::net::"));

    #[cfg(unix)]
    {
        let dir = tempfile::tempdir()?;
        write_cold_workspace(dir.path())?;
        std::os::unix::fs::symlink(dir.path().join("Cargo.toml"), dir.path().join("link.toml"))?;
        assert!(matches!(SutSnapshot::from_directory(dir.path()), Err(RigError::IoFailure { .. })));
    }
    Ok(())
}
