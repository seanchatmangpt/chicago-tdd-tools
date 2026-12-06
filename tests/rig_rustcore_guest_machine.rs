//! Rust-core guest machine (Plane 3.1) zero-import C-ABI turnstile tests:
//! deterministic instruction-fuel metering, exact linear-memory page
//! watermark, typed traps and total decoding of malformed modules, and
//! read-only deterministic external SUT compilation.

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
#![allow(
    clippy::multiple_crate_versions,
    reason = "Transitive dev-dependencies trigger cargo::multiple_crate_versions on test targets"
)]

use std::collections::{hash_map::DefaultHasher, BTreeMap};
use std::error::Error;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::Path;

use chicago_tdd_tools::rig_compiler::digital_twin::{BusFault, BusFrame, ExternalSutKernel};
use chicago_tdd_tools::rig_compiler::error::RigError;
use chicago_tdd_tools::rig_compiler::manifest::{BusProtocol, TargetProfile};
use chicago_tdd_tools::rig_compiler::wasm_sut::{WasmModule, WASM_PAGE_BYTES};
use chicago_tdd_tools::rig_compiler::{
    aerospace_reference_wasm, compile_sut_dir_readonly, naval_reference_wasm, WasmGuestSutKernel,
};

fn frame(tick: u64, primary: f64, secondary: f64, tertiary: f64, fault: BusFault) -> BusFrame {
    BusFrame {
        tick,
        protocol: BusProtocol::Arinc653,
        primary_sensor: primary,
        secondary_sensor: secondary,
        tertiary_sensor: tertiary,
        fault,
        brownout_recovery: false,
    }
}

/// Deterministic observable outcome of one guest tick, collapsed to
/// comparable primitives so replays can be checked bit-for-bit.
fn tick_outcome(kernel: &mut WasmGuestSutKernel, bus: &BusFrame) -> (String, u64, u64) {
    let out = kernel.step(bus);
    (
        format!("{:?}|{:?}", out.fail_closed_action, out.signals),
        out.execution_us,
        kernel.rss_bytes(),
    )
}

#[test]
fn reference_guests_import_nothing_and_export_the_stable_c_abi() -> Result<(), Box<dyn Error>> {
    for (name, wasm) in
        [("aerospace", aerospace_reference_wasm()), ("naval", naval_reference_wasm())]
    {
        let module = WasmModule::parse(&wasm)?;
        let exports = module.export_names();
        for required in ["memory", "ctdd_sut_step", "ctdd_sut_brownout_reset"] {
            assert!(
                exports.contains(&required),
                "{name} reference guest must export `{required}`: {exports:?}"
            );
        }
        assert_eq!(module.initial_memory_pages(), 1);
        assert_eq!(module.function_count(), 2, "{name} step + brownout only");
    }
    Ok(())
}

#[test]
fn turnstile_refuses_modules_with_import_sections_typed() -> Result<(), Box<dyn Error>> {
    let mut m = Vec::new();
    m.extend_from_slice(&[0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00]);
    // One ()->() type; import section declaring one "env"."f" function import.
    m.extend_from_slice(&[0x01, 0x04, 0x01, 0x60, 0x00, 0x00]);
    m.extend_from_slice(&[0x02, 0x09, 0x01, 0x03, b'e', b'n', b'v', 0x01, b'f', 0x00, 0x00]);

    let Err(err) = WasmModule::parse(&m) else {
        return Err("module with an import section must be refused".into());
    };
    assert_eq!(err.code(), "CTDD-RIG-020");
    assert!(err.to_string().contains("imports are forbidden"));
    Ok(())
}

#[test]
fn guest_ticks_are_bit_deterministic_across_brownout_and_full_resets() -> Result<(), Box<dyn Error>>
{
    let wasm = aerospace_reference_wasm();
    let replay = |fuel: u64| -> Result<Vec<(String, u64, u64)>, Box<dyn Error>> {
        let mut kernel = WasmGuestSutKernel::from_wasm_bytes(
            "replay-guest",
            TargetProfile::AerospaceFlightControl,
            wasm.clone(),
            fuel,
        )
        .map_err(|err| format!("replay guest must construct: {err}"))?;
        let nominal = frame(0, 2.5, 2.5, 2.5, BusFault::None);
        let storm = frame(1, 20.0, 2.0, 100.0, BusFault::TornFrame);
        let high = frame(2, 20.0, 20.0, 20.0, BusFault::None);
        Ok(vec![
            tick_outcome(&mut kernel, &nominal),
            tick_outcome(&mut kernel, &storm),
            tick_outcome(&mut kernel, &high),
            (kernel.wasm_digest_hex().to_owned(), u64::from(kernel.memory_pages()), 0),
        ])
    };

    let first = replay(50_000)?;
    let second = replay(50_000)?;
    assert_eq!(first, second, "guest ticks must replay bit-identically");
    assert_eq!(first[0].1, second[0].1, "fuel metering must be deterministic");
    assert!(first[0].1 > 0, "nominal tick must bill instruction fuel");
    assert_eq!(first[0].2, u64::from(WASM_PAGE_BYTES), "no growth on nominal");

    // Full reset restores the exact initial machine: same outcomes again.
    let mut kernel = WasmGuestSutKernel::from_wasm_bytes(
        "reset-guest",
        TargetProfile::AerospaceFlightControl,
        wasm.clone(),
        50_000,
    )
    .map_err(|err| format!("reset guest must construct: {err}"))?;
    let nominal = frame(3, 2.5, 2.5, 2.5, BusFault::None);
    let before = tick_outcome(&mut kernel, &nominal);
    kernel.reset_to_initial();
    let after = tick_outcome(&mut kernel, &nominal);
    assert_eq!(before, after, "reset_to_initial must restore tick behavior");
    Ok(())
}

#[test]
fn fuel_exhaustion_is_typed_fail_closed_and_deterministic() -> Result<(), Box<dyn Error>> {
    let wasm = naval_reference_wasm();
    let exhausted = |fuel: u64| -> Result<(String, bool, u64, Option<String>), Box<dyn Error>> {
        let mut kernel = WasmGuestSutKernel::from_wasm_bytes(
            "starved-guest",
            TargetProfile::NavalNuclearPropulsion,
            wasm.clone(),
            fuel,
        )
        .map_err(|err| format!("starved guest must construct: {err}"))?;
        let out = kernel.step(&frame(0, 85.0, 152.0, 295.0, BusFault::None));
        Ok((
            format!("{:?}", out.fail_closed_action),
            out.signals.is_empty(),
            out.execution_us,
            kernel.last_fault().map(str::to_owned),
        ))
    };

    let (action, empty, cost, fault) = exhausted(2)?;
    assert_eq!(action, "None", "exhaustion must fail closed with no action");
    assert!(empty, "exhaustion must emit no telemetry signals");
    assert_eq!(cost, 3, "fault path bills fuel_budget + 1 as WCET overrun");
    let Some(fault_text) = fault else {
        return Err("exhaustion must record a typed fault text".into());
    };
    assert!(fault_text.contains("fuel"), "fault must name fuel: {fault_text}");
    let replay = exhausted(2)?;
    assert_eq!(
        replay,
        (action, empty, cost, Some(fault_text)),
        "exhaustion must be deterministic across fresh guests"
    );
    Ok(())
}

/// `None` for a clean parse, `Some(Err(code))` for a typed refusal.
fn classify(bytes: &[u8]) -> Option<Result<(), String>> {
    match WasmModule::parse(bytes) {
        Ok(_) => None,
        Err(err) => Some(Err(err.code().to_owned())),
    }
}

#[test]
fn public_parse_is_total_over_truncation_and_mutation_corpus() {
    let guest = aerospace_reference_wasm();

    // Truncation sweep: every prefix parses total and deterministically.
    for cut in 0..guest.len() {
        let prefix = &guest[..cut];
        let first = classify(prefix);
        assert_eq!(first, classify(prefix), "nondeterministic parse at {cut}");
        if cut < 8 {
            assert!(first.is_some(), "sub-header prefix must be refused");
        }
    }

    // Structured malformed cases, all refused with the typed binary error.
    let mut import_module = Vec::new();
    import_module.extend_from_slice(&[0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00]);
    import_module.extend_from_slice(&[0x01, 0x04, 0x01, 0x60, 0x00, 0x00]);
    import_module
        .extend_from_slice(&[0x02, 0x09, 0x01, 0x03, b'e', b'n', b'v', 0x01, b'f', 0x00, 0x00]);

    let mut hostile_locals = Vec::new();
    hostile_locals.extend_from_slice(&[0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00]);
    hostile_locals.extend_from_slice(&[0x01, 0x04, 0x01, 0x60, 0x00, 0x00]);
    hostile_locals.extend_from_slice(&[0x03, 0x02, 0x01, 0x00]);
    // Code section: one body with one locals-decl group whose run count is
    // `u32::MAX` (unbounded host-allocation DoS regression).
    hostile_locals.extend_from_slice(&[
        0x0A, 0x0A, 0x01, 0x08, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0x0F, 0x7F, 0x0B,
    ]);

    let mut trailing = b"\x00asm\x01\x00\x00\x00".to_vec();
    trailing.extend_from_slice(&[0x01, 0x05, 0x01, 0x60, 0x00, 0x00, 0x00]);

    let cases: [Vec<u8>; 7] = [
        Vec::new(),
        b"\x00asm\x01\x00".to_vec(),
        [0x00, 0x61, 0x73, 0x6F, 0x01, 0x00, 0x00, 0x00].to_vec(),
        [0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0x7F].to_vec(), // u32 LEB128 overflow
        [0x0D, 0x00].to_vec(),                         // unknown section id
        trailing,
        import_module,
    ];
    for case in cases.iter().chain(std::iter::once(&hostile_locals)) {
        let outcome = classify(case);
        assert!(
            matches!(outcome, Some(Err(_))),
            "malformed case must be refused: {}",
            case.iter().map(|b| format!("{b:02X}")).collect::<String>()
        );
        let Some(Err(code)) = outcome else { continue };
        assert_eq!(code, "CTDD-RIG-020");
    }

    // Deterministic single-byte mutation sweep over the public surface.
    for idx in 0..guest.len() {
        for replacement in [0x00_u8, 0x7F, 0xFF] {
            if replacement == guest[idx] {
                continue;
            }
            let mut mutated = guest.clone();
            mutated[idx] = replacement;
            assert_eq!(classify(&mutated), classify(&mutated));
        }
    }
}

fn file_hash(path: &Path) -> u64 {
    let bytes = fs::read(path).unwrap_or_default();
    let mut hasher = DefaultHasher::new();
    bytes.len().hash(&mut hasher);
    bytes.hash(&mut hasher);
    hasher.finish()
}

/// Recursive (relative path -> content hash) census of a directory tree.
fn census(root: &Path) -> BTreeMap<String, u64> {
    let mut out = BTreeMap::new();
    census_into(root, root, &mut out);
    out
}

fn census_into(root: &Path, dir: &Path, out: &mut BTreeMap<String, u64>) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let rel = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().into_owned();
        if path.is_dir() {
            out.insert(format!("{rel}/"), 0);
            census_into(root, &path, out);
        } else {
            out.insert(rel, file_hash(&path));
        }
    }
}

fn write_fixture(dir: &Path, lib_rs: &str) -> Result<(), Box<dyn Error>> {
    fs::create_dir_all(dir.join("src"))?;
    fs::write(
        dir.join("Cargo.toml"),
        concat!(
            "[package]\n",
            "name = \"guest_machine_sut\"\n",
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
        ),
    )?;
    fs::write(
        dir.join("Cargo.lock"),
        concat!(
            "# This file is automatically @generated by Cargo.\n",
            "# It is not intended for manual editing.\n",
            "version = 4\n",
            "\n",
            "[[package]]\n",
            "name = \"guest_machine_sut\"\n",
            "version = \"0.1.0\"\n",
        ),
    )?;
    fs::write(dir.join("src").join("lib.rs"), lib_rs)?;
    Ok(())
}

const FIXTURE_LIB_RS: &str = concat!(
    "#[no_mangle]\n",
    "pub extern \"C\" fn ctdd_sut_step(_tick: i64, primary: f64, secondary: f64,\n",
    "    tertiary: f64, fault: i32) -> i32 {\n",
    "    if fault != 0 { return 2; }\n",
    "    let max_s = primary.max(secondary).max(tertiary);\n",
    "    let min_s = primary.min(secondary).min(tertiary);\n",
    "    if max_s - min_s > 3.0 { 1 } else { 0 }\n",
    "}\n",
    "\n",
    "#[no_mangle]\n",
    "pub extern \"C\" fn ctdd_sut_brownout_reset() {}\n",
);

#[test]
fn compile_sut_dir_readonly_leaves_sut_dir_identical_and_is_deterministic(
) -> Result<(), Box<dyn Error>> {
    let sut_dir = tempfile::tempdir()?;
    write_fixture(sut_dir.path(), FIXTURE_LIB_RS)?;

    let before = census(sut_dir.path());
    let file_count = before.keys().filter(|entry| !entry.ends_with('/')).count();
    assert_eq!(file_count, 3, "fixture = Cargo.toml + Cargo.lock + src/lib.rs");

    let first = compile_sut_dir_readonly(sut_dir.path())
        .map_err(|err| format!("fixture compile must succeed: {err}"))?;
    assert_eq!(&first[..8], &[0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00]);

    let second = compile_sut_dir_readonly(sut_dir.path())
        .map_err(|err| format!("second compile must succeed: {err}"))?;
    assert_eq!(first, second, "compilation must be byte-deterministic");

    let after = census(sut_dir.path());
    assert_eq!(before, after, "SUT directory must be byte-identical after builds");
    assert!(!sut_dir.path().join("target").exists(), "no target dir in SUT snapshot");

    let kernel = WasmGuestSutKernel::from_wasm_bytes(
        "compiled-external-sut",
        TargetProfile::Custom,
        first,
        100_000,
    )
    .map_err(|err| format!("compiled SUT must pass guest validation: {err}"))?;
    assert!(kernel.memory_pages() >= 1);
    assert_eq!(kernel.wasm_digest_hex().len(), 64);
    Ok(())
}

#[test]
fn compile_sut_dir_readonly_refuses_broken_source_without_touching_snapshot(
) -> Result<(), Box<dyn Error>> {
    let sut_dir = tempfile::tempdir()?;
    write_fixture(sut_dir.path(), "this is not valid rust\n")?;
    let before = census(sut_dir.path());

    let Err(err) = compile_sut_dir_readonly(sut_dir.path()) else {
        return Err("broken fixture must fail compilation".into());
    };
    assert!(matches!(err, RigError::WasmCompileFailed(_)));
    assert_eq!(err.code(), "CTDD-RIG-022");
    assert_eq!(census(sut_dir.path()), before, "failed build must not touch snapshot");
    Ok(())
}
