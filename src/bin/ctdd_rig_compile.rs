//! Sovereign Assurance Rig Compiler CLI (`ctdd_rig_compile`).
//!
//! Manufactures an admitted `chicago_tdd_tools::rig_compiler::pipeline::SovereignDossierBundle`
//! from a rig manifest, optional cold external SUT directory or external `.wasm`
//! guest, and WASM/digital-twin execution, emitting canonical TOML to
//! `--toml-out` or stdout and optional raw 352-byte `CTRT` records to `--ctrt-out`.
//!
//! Exit codes:
//! - `0`: `RigVerdict::Pass` (and `--verify-replay` succeeded if requested)
//! - `1`: `RigVerdict::Fail` or `RigVerdict::Refused` (still emits full TOML bundle)
//! - `2`: typed refusal, usage, IO, admission, or verification error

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

use std::process::ExitCode;

#[cfg(feature = "rig-compiler")]
mod app {
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::process::ExitCode;

    use chicago_tdd_tools::rig_compiler::cartographer::SutSnapshot;
    use chicago_tdd_tools::rig_compiler::error::{RigError, RigVerdict};
    use chicago_tdd_tools::rig_compiler::manifest::{
        aerospace_flight_control_toml, naval_reactor_trip_toml, AdmittedManifest, RigManifest,
        TargetProfile, REQUIRED_CNSA2_SEAL_ALG, REQUIRED_CTRT_BYTES,
    };
    use chicago_tdd_tools::rig_compiler::pipeline::{verify_sovereign_bundle, RigPipelineBuilder};
    use chicago_tdd_tools::rig_compiler::saboteur::mutate_wasm_opcodes;
    use chicago_tdd_tools::rig_compiler::wasm_sut::{
        aerospace_reference_wasm, compile_sut_dir_readonly, naval_reference_wasm,
        WasmGuestSutKernel,
    };

    /// Exit code when `RigVerdict` is `Fail` or `Refused`.
    const EXIT_VERDICT_FAIL: u8 = 1;
    /// Exit code for usage, IO, admission, replay-verification, or pipeline refusals.
    const EXIT_REFUSED: u8 = 2;
    /// Default bounded instruction fuel budget per WASM guest step invocation.
    const DEFAULT_WASM_FUEL_BUDGET: u64 = 100_000;

    /// CLI-selectable target assurance profile.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum CliProfile {
        /// Aerospace flight control (`DO-178C` / `ARINC-653`).
        Aerospace,
        /// Naval nuclear propulsion (`SUBSAFE` / `ReactorTripBus`).
        Naval,
    }

    impl CliProfile {
        /// Parse `--profile` argument value (`aerospace` or `naval`).
        fn parse(value: &str) -> Result<Self, CliError> {
            if value.eq_ignore_ascii_case("aerospace") {
                Ok(Self::Aerospace)
            } else if value.eq_ignore_ascii_case("naval") {
                Ok(Self::Naval)
            } else {
                Err(CliError::Usage(format!(
                    "invalid --profile '{value}': expected 'aerospace' or 'naval'"
                )))
            }
        }

        /// Convert to the domain `TargetProfile`.
        const fn to_target_profile(self) -> TargetProfile {
            match self {
                Self::Aerospace => TargetProfile::AerospaceFlightControl,
                Self::Naval => TargetProfile::NavalNuclearPropulsion,
            }
        }
    }

    /// Parsed CLI options.
    #[derive(Debug)]
    struct CliOptions {
        explicit_profile: Option<CliProfile>,
        manifest_path: Option<PathBuf>,
        wasm_path: Option<PathBuf>,
        sut_dir: Option<PathBuf>,
        sabotage: bool,
        cnsa2: bool,
        verify_replay: bool,
        toml_out: Option<PathBuf>,
        ctrt_out: Option<PathBuf>,
    }

    /// Result of parsing CLI arguments.
    enum ParseOutcome {
        Help,
        Run(CliOptions),
    }

    /// Typed CLI error mapping to exit code `2`.
    enum CliError {
        Usage(String),
        Rig(RigError),
    }

    impl CliError {
        /// Stable refusal code for stderr reporting.
        const fn code(&self) -> &'static str {
            match self {
                Self::Usage(_) => "usage",
                Self::Rig(err) => err.code(),
            }
        }

        /// Human-readable diagnostic message.
        fn display_message(&self) -> String {
            match self {
                Self::Usage(msg) => msg.clone(),
                Self::Rig(err) => err.to_string(),
            }
        }
    }

    impl From<RigError> for CliError {
        fn from(err: RigError) -> Self {
            Self::Rig(err)
        }
    }

    /// Print CLI usage and exit-code contract to stdout.
    fn print_help() {
        println!(
            "\
ctdd_rig_compile — Sovereign Assurance Rig Compiler (v26.11.30)

USAGE:
    ctdd_rig_compile [OPTIONS]

OPTIONS:
    --profile <aerospace|naval>   Target assurance profile (default: aerospace)
    --manifest <path>             Optional TOML manifest override
    --wasm <path>                 Load external .wasm binary into WasmGuestSutKernel
    --sut-dir <path>              Optional cold external Rust SUT directory
    --sabotage                    Mutate .wasm opcodes via saboteur so GraphLawMonitor catches it
    --cnsa2                       Force ML-DSA-87 (CNSA 2.0) sealing
    --verify-replay               Run verify_sovereign_bundle(&bundle) after execution
    --toml-out <path>             Write canonical TOML bundle to <path> instead of stdout
    --ctrt-out <path>             Write raw concatenated 352-byte binary CTRT records to <path>
    -h, --help                    Print this help message and exit

EXIT CODES:
    0   RigVerdict::Pass (and --verify-replay succeeded if requested)
    1   RigVerdict::Fail or RigVerdict::Refused (full TOML bundle still emitted)
    2   Typed refusal, usage, IO, admission, or verification error"
        );
    }

    /// Consume the next required non-empty value for a CLI flag.
    fn next_value<'a>(
        iter: &mut std::slice::Iter<'a, String>,
        flag: &str,
    ) -> Result<&'a str, CliError> {
        let Some(val) = iter.next() else {
            return Err(CliError::Usage(format!("{flag} requires a value")));
        };
        if val.is_empty() {
            return Err(CliError::Usage(format!("{flag} requires a non-empty value")));
        }
        Ok(val.as_str())
    }

    /// Parse a single path flag, refusing duplicates.
    fn set_path_flag(
        slot: &mut Option<PathBuf>,
        iter: &mut std::slice::Iter<'_, String>,
        flag: &str,
    ) -> Result<(), CliError> {
        if slot.is_some() {
            return Err(CliError::Usage(format!("duplicate {flag} flag")));
        }
        let val = next_value(iter, flag)?;
        *slot = Some(PathBuf::from(val));
        Ok(())
    }

    /// Parse command-line arguments fail-closed without external dependencies.
    fn parse_args(args: &[String]) -> Result<ParseOutcome, CliError> {
        let mut explicit_profile: Option<CliProfile> = None;
        let mut manifest_path: Option<PathBuf> = None;
        let mut wasm_path: Option<PathBuf> = None;
        let mut sut_dir: Option<PathBuf> = None;
        let mut sabotage = false;
        let mut cnsa2 = false;
        let mut verify_replay = false;
        let mut toml_out: Option<PathBuf> = None;
        let mut ctrt_out: Option<PathBuf> = None;

        let mut iter = args.iter();
        while let Some(arg) = iter.next() {
            match arg.as_str() {
                "-h" | "--help" => return Ok(ParseOutcome::Help),
                "--profile" => {
                    if explicit_profile.is_some() {
                        return Err(CliError::Usage(String::from("duplicate --profile flag")));
                    }
                    let val = next_value(&mut iter, "--profile")?;
                    explicit_profile = Some(CliProfile::parse(val)?);
                }
                "--manifest" => set_path_flag(&mut manifest_path, &mut iter, "--manifest")?,
                "--wasm" => set_path_flag(&mut wasm_path, &mut iter, "--wasm")?,
                "--sut-dir" => set_path_flag(&mut sut_dir, &mut iter, "--sut-dir")?,
                "--toml-out" => set_path_flag(&mut toml_out, &mut iter, "--toml-out")?,
                "--ctrt-out" => set_path_flag(&mut ctrt_out, &mut iter, "--ctrt-out")?,
                "--sabotage" => sabotage = true,
                "--cnsa2" => cnsa2 = true,
                "--verify-replay" => verify_replay = true,
                other => {
                    if other.starts_with('-') {
                        return Err(CliError::Usage(format!("unknown flag: {other}")));
                    }
                    return Err(CliError::Usage(format!(
                        "unexpected positional argument: {other}"
                    )));
                }
            }
        }

        Ok(ParseOutcome::Run(CliOptions {
            explicit_profile,
            manifest_path,
            wasm_path,
            sut_dir,
            sabotage,
            cnsa2,
            verify_replay,
            toml_out,
            ctrt_out,
        }))
    }

    /// Load and admit the rig manifest from `--manifest` or the embedded profile TOML.
    fn load_manifest(opts: &CliOptions) -> Result<AdmittedManifest, CliError> {
        let toml_source = opts.manifest_path.as_ref().map_or_else(
            || match opts.explicit_profile.unwrap_or(CliProfile::Aerospace) {
                CliProfile::Aerospace => Ok(aerospace_flight_control_toml().to_owned()),
                CliProfile::Naval => Ok(naval_reactor_trip_toml().to_owned()),
            },
            |path| {
                std::fs::read_to_string(path).map_err(|err| RigError::IoFailure {
                    path: path.display().to_string(),
                    detail: err.to_string(),
                })
            },
        )?;
        if opts.cnsa2 {
            let mut manifest: RigManifest = toml::from_str(&toml_source)
                .map_err(|err| RigError::ManifestParse(err.to_string()))?;
            REQUIRED_CNSA2_SEAL_ALG.clone_into(&mut manifest.sealing.algorithm);
            manifest.admit().map_err(CliError::from)
        } else {
            RigManifest::from_toml_str(&toml_source).map_err(CliError::from)
        }
    }

    /// Choose the kernel profile: explicit `--profile` overrides manifest profile.
    const fn resolve_kernel_profile(
        explicit: Option<CliProfile>,
        manifest_profile: TargetProfile,
    ) -> TargetProfile {
        if let Some(profile) = explicit {
            return profile.to_target_profile();
        }
        match manifest_profile {
            TargetProfile::NavalNuclearPropulsion => TargetProfile::NavalNuclearPropulsion,
            TargetProfile::AerospaceFlightControl | TargetProfile::Custom => {
                TargetProfile::AerospaceFlightControl
            }
        }
    }

    /// Return the embedded reference WASM 1.0 guest binary for `profile`.
    fn reference_wasm(profile: TargetProfile) -> Vec<u8> {
        match profile {
            TargetProfile::NavalNuclearPropulsion => naval_reference_wasm(),
            TargetProfile::AerospaceFlightControl | TargetProfile::Custom => {
                aerospace_reference_wasm()
            }
        }
    }

    /// Check whether the cartographed `Cargo.toml` indicates a `cdylib` or `wasm` target.
    fn cargo_toml_indicates_wasm(snapshot: &SutSnapshot) -> bool {
        snapshot.entries().get("Cargo.toml").is_some_and(|bytes| {
            let text = String::from_utf8_lossy(bytes);
            let lower = text.to_ascii_lowercase();
            lower.contains("cdylib") || lower.contains("wasm")
        })
    }

    /// Build the WASM guest kernel, optionally applying `--sabotage` opcode mutation.
    fn build_wasm_kernel(
        kernel_name: String,
        kernel_profile: TargetProfile,
        base_wasm: Vec<u8>,
        fuel_budget: u64,
        sabotage: bool,
    ) -> Result<WasmGuestSutKernel, CliError> {
        if sabotage {
            let mutants = mutate_wasm_opcodes(&base_wasm, 16)?;
            let mut iter = mutants.into_iter();
            let first = iter.next().ok_or_else(|| {
                RigError::WasmBinaryInvalid(String::from(
                    "no mutable comparison opcodes found for --sabotage",
                ))
            })?;
            let mutant = if matches!(first.original_op, 0x63..=0x66) {
                first
            } else {
                iter.find(|candidate| matches!(candidate.original_op, 0x63..=0x66))
                    .unwrap_or(first)
            };
            WasmGuestSutKernel::from_wasm_bytes(
                format!("sabotaged-{}", mutant.mutant_id),
                kernel_profile,
                mutant.mutated_wasm_bytes,
                fuel_budget,
            )
            .map_err(CliError::from)
        } else {
            WasmGuestSutKernel::from_wasm_bytes(kernel_name, kernel_profile, base_wasm, fuel_budget)
                .map_err(CliError::from)
        }
    }

    /// Write canonical TOML output either to `--toml-out` or stdout.
    fn write_toml_output(toml_text: &str, toml_out: Option<&Path>) -> Result<(), CliError> {
        let needs_newline = !toml_text.ends_with('\n');
        if let Some(path) = toml_out {
            let content =
                if needs_newline { format!("{toml_text}\n") } else { toml_text.to_owned() };
            std::fs::write(path, content).map_err(|err| RigError::IoFailure {
                path: path.display().to_string(),
                detail: err.to_string(),
            })?;
            return Ok(());
        }
        let mut out = std::io::stdout().lock();
        out.write_all(toml_text.as_bytes())
            .and_then(|()| if needs_newline { out.write_all(b"\n") } else { Ok(()) })
            .map_err(|err| RigError::IoFailure {
                path: String::from("<stdout>"),
                detail: err.to_string(),
            })?;
        Ok(())
    }

    /// Decode and write raw concatenated 352-byte binary `CTRT` records to `path`.
    fn write_ctrt_output(ctrt_records_hex: &[String], path: &Path) -> Result<(), CliError> {
        let mut raw =
            Vec::with_capacity(ctrt_records_hex.len().saturating_mul(REQUIRED_CTRT_BYTES));
        for (idx, hex_rec) in ctrt_records_hex.iter().enumerate() {
            let decoded = hex::decode(hex_rec).map_err(|err| {
                RigError::LedgerFailure(format!("CTRT record {idx} invalid hex: {err}"))
            })?;
            if decoded.len() != REQUIRED_CTRT_BYTES {
                return Err(CliError::Rig(RigError::LedgerFailure(format!(
                    "CTRT record {idx} length mismatch: expected {REQUIRED_CTRT_BYTES} bytes, got {}",
                    decoded.len()
                ))));
            }
            raw.extend_from_slice(&decoded);
        }
        std::fs::write(path, &raw).map_err(|err| RigError::IoFailure {
            path: path.display().to_string(),
            detail: err.to_string(),
        })?;
        Ok(())
    }

    /// Execute the full CLI pipeline and map verdict/errors to process exit codes.
    fn execute_cli(args: &[String]) -> Result<ExitCode, CliError> {
        let opts = match parse_args(args)? {
            ParseOutcome::Help => {
                print_help();
                return Ok(ExitCode::SUCCESS);
            }
            ParseOutcome::Run(opts) => opts,
        };

        let admitted = load_manifest(&opts)?;
        let kernel_profile =
            resolve_kernel_profile(opts.explicit_profile, admitted.inner().rig.profile);
        let fuel_budget = admitted.inner().contracts.wcet_budget_us.max(DEFAULT_WASM_FUEL_BUDGET);

        let mut builder = RigPipelineBuilder::new(admitted);
        let mut external_wasm = opts
            .wasm_path
            .as_ref()
            .map(|wasm_path| {
                std::fs::read(wasm_path).map_err(|err| RigError::IoFailure {
                    path: wasm_path.display().to_string(),
                    detail: err.to_string(),
                })
            })
            .transpose()?;

        if let Some(sut_dir) = opts.sut_dir {
            let snapshot = SutSnapshot::from_directory(&sut_dir)?;
            let should_compile = external_wasm.is_none() && cargo_toml_indicates_wasm(&snapshot);
            if should_compile {
                external_wasm = Some(compile_sut_dir_readonly(&sut_dir)?);
            }
            builder = builder.with_snapshot(snapshot).verify_sut_dir_unchanged(sut_dir);
        }

        let (kernel_name, base_wasm, is_external_wasm) = external_wasm.map_or_else(
            || {
                let name = match kernel_profile {
                    TargetProfile::NavalNuclearPropulsion => "naval-reference-wasm",
                    TargetProfile::AerospaceFlightControl | TargetProfile::Custom => {
                        "aerospace-reference-wasm"
                    }
                };
                (String::from(name), reference_wasm(kernel_profile), false)
            },
            |bytes| (String::from("external-wasm-sut"), bytes, true),
        );

        if is_external_wasm {
            builder = builder.with_wasm_bytes(base_wasm.clone());
        }

        let mut kernel =
            build_wasm_kernel(kernel_name, kernel_profile, base_wasm, fuel_budget, opts.sabotage)?;

        let bundle = builder.execute(&mut kernel)?;
        if opts.verify_replay {
            verify_sovereign_bundle(&bundle)?;
        }

        let toml_bundle = bundle.to_toml_string()?;
        write_toml_output(&toml_bundle, opts.toml_out.as_deref())?;
        if let Some(ctrt_path) = opts.ctrt_out.as_deref() {
            write_ctrt_output(&bundle.ctrt_records_hex, ctrt_path)?;
        }

        match bundle.verdict {
            RigVerdict::Pass => Ok(ExitCode::SUCCESS),
            RigVerdict::Fail | RigVerdict::Refused => Ok(ExitCode::from(EXIT_VERDICT_FAIL)),
        }
    }

    /// Entrypoint invoked by `main` when `rig-compiler` feature is enabled.
    #[must_use]
    pub fn run() -> ExitCode {
        let args: Vec<String> = std::env::args().skip(1).collect();
        match execute_cli(&args) {
            Ok(code) => code,
            Err(err) => {
                let code = err.code();
                let msg = err.display_message();
                eprintln!("ctdd_rig_compile: REFUSED:{code}: {msg}");
                ExitCode::from(EXIT_REFUSED)
            }
        }
    }
}

fn main() -> ExitCode {
    #[cfg(feature = "rig-compiler")]
    {
        app::run()
    }
    #[cfg(not(feature = "rig-compiler"))]
    {
        eprintln!(
            "ctdd_rig_compile: REFUSED:missing-feature: rebuild with --features rig-compiler"
        );
        ExitCode::from(2)
    }
}
