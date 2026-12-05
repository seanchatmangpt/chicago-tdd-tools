# API Reference

Complete API reference for Chicago TDD Tools, organized by module.

## Macros

### Test Macros

- **`test!(name, body)`**: Synchronous tests with AAA pattern enforcement
  - Signature: `test!($name:ident, $body:block)`
  - Expands to: `#[test] fn $name() -> Result<(), Box<dyn std::error::Error>> { /* trait conversion */ }`
  - Return types: Supports both `()` and `Result<(), E>` return types
  - Error handling: Use `?` operator for error propagation - errors are converted to panics
  - Timeout: Relies on the nextest default-profile slow-timeout (5s per test, .config/nextest.toml); the 1s figure is async_test!'s tokio-level timeout, not nextest's
  - Example: `test!(test_with_result, { fallible_function()?; Ok(()) })`

- **`async_test!(name, body)`**: Async tests with AAA pattern (1s timeout default)
  - Signature: `async_test!($name:ident, $body:block)`
  - Expands to: `#[tokio::test] async fn $name() { /* timeout wrapper */ }`
  - Timeout: 1s default (wrapped with `tokio::time::timeout`)

- **`async_test_with_timeout!(name, timeout_secs, body)`**: Async tests with custom timeout
  - Signature: `async_test_with_timeout!($name:ident, $timeout_secs:expr, $body:block)`
  - Expands to: `#[tokio::test] async fn $name() { /* timeout wrapper */ }`
  - Use for: Integration tests requiring longer timeouts (e.g., 30s)

- **`fixture_test!(name, fixture_var, body)`**: Async tests with automatic fixture setup/teardown (1s timeout default)
  - Signature: `fixture_test!($name:ident, $fixture_var:ident, $body:block)`
  - Expands to: `#[tokio::test] async fn $name() { let $fixture_var = TestFixture::new().unwrap_or_else(|e| panic!(...)); /* timeout wrapper */ }`
  - Timeout: 1s default
  - Note: Fixture creation panics on failure (appropriate for test macros)

- **`fixture_test_with_timeout!(name, fixture_var, timeout_secs, body)`**: Async tests with fixture and custom timeout
  - Signature: `fixture_test_with_timeout!($name:ident, $fixture_var:ident, $timeout_secs:expr, $body:block)`
  - Use for: Integration tests with fixtures requiring longer timeouts

- **`performance_test!(name, body)`**: Performance tests with tick budget validation
  - Signature: `performance_test!($name:ident, $body:block)`
  - Expands to: `#[test] fn $name() { $body }`

- **`param_test! { #[case(...)] fn test(...) { ... } }`**: Parameterized tests with rstest
  - Signature: `param_test! { $(#[$attr:meta])* fn $name:ident($($param:ident: $type:ty),*) $body:block }`
  - Requires: `parameterized-testing` feature
  - Expands to: `#[rstest::rstest] fn $name(...) { ... }`

- **`otel_test!(name, body)`**: OTEL span/metric validation tests
  - Signature: `otel_test!($name:ident, $body:block)`
  - Requires: `otel` feature
  - Expands to: `#[test] fn $name() { $body }`
  - Timeout: Relies on cargo-nextest profile timeout

- **`weaver_test!(name, body)`**: Weaver live validation tests (1s timeout default)
  - Signature: `weaver_test!($name:ident, $body:block)`
  - Requires: `weaver` feature (automatically enables `otel`)
  - Expands to: `#[tokio::test] async fn $name() { /* timeout wrapper */ }`
  - Timeout: 1s default

- **`weaver_test!(name, body)`**: Weaver live-check test (skip-gated; no timeout variant exists).

### Assertion Macros

- **`assert_ok!(result)`** / **`assert_ok!(result, message)`**: Assert Result is Ok with detailed error messages
  - Signature: `assert_ok!($result:expr)` / `assert_ok!($result:expr, $msg:expr)`
  - Panics with: `"Expected Ok, but got Err: {:?}"` or `"{message}: Expected Ok, but got Err: {:?}"`

- **`assert_err!(result)`** / **`assert_err!(result, message)`**: Assert Result is Err with detailed error messages
  - Signature: `assert_err!($result:expr)` / `assert_err!($result:expr, $msg:expr)`
  - Panics with: `"Expected Err, but got Ok: {:?}"` or `"{message}: Expected Err, but got Ok: {:?}"`

- **`assert_fail!(call)`** / **`assert_fail!(call, message)`**: Assert function call fails, returning error value
  - Signature: `assert_fail!($call:expr)` / `assert_fail!($call:expr, $msg:expr)`
  - Returns: Error value `E` for further assertions
  - Panics with: `"Expected function to fail, but got Ok: {:?}"` or `"{message}: Expected function to fail, but got Ok: {:?}"`
  - Use case: Concise error path testing with `test!` macro's Result return type support
  - Example: `let error = assert_fail!(fallible_function()); assert_eq!(error, "expected");`

- **`assert_within_tick_budget!(ticks)`** / **`assert_within_tick_budget!(ticks, message)`**: Validate performance constraints (≤8 ticks)
  - Signature: `assert_within_tick_budget!($ticks:expr)` / `assert_within_tick_budget!($ticks:expr, $msg:expr)`
  - Panics if: `ticks > 8` (Chatman Constant violation)

- **`assert_in_range!(value, min, max)`** / **`assert_in_range!(value, min, max, message)`**: Assert value is within range
  - Signature: `assert_in_range!($value:expr, $min:expr, $max:expr)` / `assert_in_range!($value:expr, $min:expr, $max:expr, $msg:expr)`
  - Panics if: Value not in `[min, max]` range

- **`assert_eq_msg!(actual, expected, message)`**: Assert equality with custom message
  - Signature: `assert_eq_msg!($actual:expr, $expected:expr, $msg:expr)`
  - Panics with: `"{message}: expected {:?}, got {:?}"`

  - Panics with: `"assertion failed: `(left == right)`\n  left: `{:?}`\n right: `{:?}`"`

- **`assert_guard_constraint!(condition, constraint_name)`**: Validate guard constraints
  - Signature: `assert_guard_constraint!($condition:expr, $constraint_name:expr)`
  - Panics with: `"Guard constraint violation: {constraint_name}"`

### Alert Macros

- **`alert_critical!(message)`** / **`alert_critical!(message, fix)`**: Emit critical alert (🚨)
  - Signature: `alert_critical!($message:expr)` / `alert_critical!($message:expr, $fix:expr)`
  - Output: `🚨 {message}\n   ⚠️  STOP: Cannot proceed\n   💡 FIX: {fix}`

- **`alert_warning!(message)`** / **`alert_warning!(message, fix)`**: Emit warning alert (⚠️)
  - Signature: `alert_warning!($message:expr)` / `alert_warning!($message:expr, $fix:expr)`
  - Output: `⚠️  {message}\n   ⚠️  WARNING: Investigate before proceeding\n   💡 FIX: {fix}`

- **`alert_info!(message)`**: Emit info alert (ℹ️)
  - Signature: `alert_info!($message:expr)`
  - Output: `ℹ️  {message}`

- **`alert_success!(message)`**: Emit success alert (✅)
  - Signature: `alert_success!($message:expr)`
  - Output: `✅ {message}`

- **`alert_debug!(message)`**: Emit debug alert (🔍)
  - Signature: `alert_debug!($message:expr)` / `alert_debug!($($arg:tt)*)`
  - Output: `🔍 {message}`

- **`alert!(severity, message)`** / **`alert!(severity, message, stop, fix)`**: Emit custom alert
  - Signature: `alert!($severity:expr, $message:expr)` / `alert!($severity:expr, $message:expr, $stop:expr, $fix:expr)`
  - Output: Custom format with severity emoji

### Procedural Macros

- **`#[tdd_test]`**: Procedural macro for zero-boilerplate tests with AAA validation
  - Import: `use chicago_tdd_tools::tdd_test;`
  - Works with: Both sync and async functions
  - Expands to: `#[test]` or `#[tokio::test]` based on function signature

- **`#[fixture]`**: Procedural macro for automatic fixture setup/teardown
  - Import: `use chicago_tdd_tools::fixture;`
  - Automatically creates: `fixture` variable in test body
  - Expands to: `#[test]` or `#[tokio::test]` with fixture setup

- **`#[derive(TestBuilder)]`**: Derive macro for fluent builder generation
  - Generates: `{StructName}Builder` struct with `with_*` methods and `build()` method
  - Requires: Struct with named fields
  - Pattern: `StructBuilder::new().with_field(value).build() -> Result<Struct, String>`

## core::fixture

Test fixtures with automatic cleanup. RAII patterns. Generic with type parameter.

**Types**: 
- `TestFixture<T>` (generic fixture, default `T = ()`)
- `FixtureProvider` (GATs trait)
- `FixtureError` (CreationFailed, OperationFailed)
- `FixtureResult<T>` (alias for `Result<T, FixtureError>`)

**Methods**: 
- `new() -> FixtureResult<TestFixture<()>>` - Create basic fixture
- `with_data(T) -> TestFixture<T>` - Create fixture with custom data
- `inner() -> &T` - Get reference to inner data
- `inner_mut() -> &mut T` - Get mutable reference to inner data
- `test_counter() -> u64` - Get unique test counter
- `set_metadata(key, value)` - Set metadata
- `get_metadata(key) -> Option<&String>` - Get metadata
- `cleanup() -> FixtureResult<()>` - Explicit cleanup (automatic via Drop)

**Pattern**: `TestFixture::new()?` for basic fixture, `TestFixture::with_data(data)` for custom data.

## core::async_fixture

Async fixture providers. Async traits (Rust 1.75+). Type-safe lifecycle management with GATs.

**Types**: 
- `AsyncFixtureProvider` (async trait with GATs)
- `AsyncFixtureManager<P>` (manager)
- `DefaultAsyncFixtureProvider` (default implementation)

**Trait Methods**: 
- `create_fixture(&self) -> impl Future<Output = Result<Self::Fixture<'_>, Self::Error>> + Send` (async fixture creation)

**Manager Methods**: 
- `new(provider: P) -> Self` - Create manager
- `setup(&self) -> impl Future<Output = Result<P::Fixture<'_>, P::Error>>` - Async setup
- `teardown(&self) -> impl Future<Output = FixtureResult<()>>` - Async teardown

**Associated Types**: 
- `Fixture<'a>` (GAT fixture type)
- `Error` (error type)

**Pattern**: `AsyncFixtureManager::new(provider).setup().await?` for async setup, `manager.teardown().await?` for cleanup. Implement `AsyncFixtureProvider` with sealed trait pattern.

**Requirements**: `async` feature, Rust 1.75+.

## core::builders

Fluent builders for test data. JSON/HashMap output. Domain-specific helpers.

**Types**: 
- `TestDataBuilder` (fluent builder)
- `GenericTestDataBuilder<K, V>` (generic builder, requires `K: Into<String>, V: Into<String>`)
- `ValidatedTestDataBuilder<T>` (type-level validated builder)

**Methods**: 
- `new() -> Self` - Create new builder
- `with_var(key, value) -> Self` - Add variable
- `with_order_data(order_id, amount) -> Self` - Add order data
- `with_customer_data(customer_id) -> Self` - Add customer data
- `with_approval_data(request_id, amount) -> Self` - Add approval data
- `with_fake_email() -> Self` - Add fake email (requires `fake-data` feature)
- `with_fake_name() -> Self` - Add fake name (requires `fake-data` feature)
- `with_fake_uuid() -> Self` - Add fake UUID (requires `fake-data` feature)
- `build_json() -> Result<Value, Error>` - Build as JSON
- `build() -> HashMap<String, String>` - Build as HashMap

**Pattern**: `TestDataBuilder::new().with_var("key", "value").build_json()`.

## core::assertions

Assertion helpers. Result assertions, predicates with HRTB, range assertions.

**Functions**: 
- `assert_success<T, E>(&Result<T, E>)` - Assert Result is Ok
- `assert_error<T, E>(&Result<T, E>)` - Assert Result is Err
- `assert_eq_with_msg<T>(actual, expected, msg)` - Assert equality with message
- `assert_in_range<T>(value, min, max, msg)` - Assert value in range
- `assert_that<T, F>(value, predicate)` (HRTB) - Assert predicate
- `assert_that_with_msg<T, F>(value, predicate, msg)` - Assert predicate with message

**Types**:
- `AssertionBuilder<T>` - Builder for assertions
- `ValidatedAssertion<T>` - Validated assertion result

**Pattern**: `assert_success(&result)` for Result, `assert_that(&value, |v| *v > 0)` for predicates.

## core::alert

Alert helpers. Visual problem indicators. Standard log crate integration.

**Types**:
- `AlertLogger` - Logger for standard log crate integration

**Functions**:
- `AlertLogger::init_default() -> Result<(), Error>` - Initialize with default level (Info)
- `AlertLogger::init(level: LevelFilter) -> Result<(), Error>` - Initialize with custom level
- `write_alert(writer, severity, message, stop, fix) -> Result<(), Error>` - Write alert to writer

**Pattern**: `AlertLogger::init_default().unwrap()` to enable log crate integration.

**Requirements**: `logging` feature (enabled by default).

## core::state

Type-level programming. AAA pattern enforcement. Compile-time phase tracking.

**Types**: `TestState<Phase>` (Arrange, Act, Assert phases).

**Methods (Arrange)**: 
- `new() -> TestState<Arrange>` - Create arrange state
- `with_arrange_data(data) -> Self` - Add arrange data
- `act() -> TestState<Act>` - Transition to act phase

**Methods (Act)**: 
- `execute<F>(f) -> Self` - Execute action
- `assert() -> TestState<Assert>` - Transition to assert phase

**Methods (Assert)**: 
- `act_result() -> Option<&Vec<u8>>` - Get act result
- `arrange_data() -> Option<&Vec<u8>>` - Get arrange data
- `assert_that<F>(predicate) -> bool` - Assert predicate

**Pattern**: `TestState::<Arrange>::new().with_arrange_data(data).act().execute(f).assert()`.

## core::const_assert

Compile-time assertions.

**Functions**: 
- `const_assert(condition)` - Compile-time assertion
- `const_assert_msg(condition, msg)` - Compile-time assertion with message

**Pattern**: `const_assert!(SIZE > 0)` for compile-time validation.

## core::type_level

Type-level arithmetic and compile-time validation.

**Types**: 
- `SizeValidatedArray<const SIZE: usize, const MAX_SIZE: usize>` - Size-validated array
- `ValidatedSize` - Marker type for validated size
- `ValidatedRange` - Marker type for validated range

**Pattern**: Use const generics for compile-time validation.

## testing::property

Property-based testing. Const generics. Reproducible with seeds.

**Types**: `PropertyTestGenerator<const MAX_ITEMS: usize = 10, const MAX_DEPTH: usize = 3>` (const generics).

**Methods**: 
- `new() -> Self` - Create generator
- `with_seed(seed: u64) -> Self` - Set seed for reproducibility
- `generate_test_data() -> HashMap<String, String>` - Generate test data
- `max_items() -> usize` - Get max items
- `max_depth() -> usize` - Get max depth

**Functions**: `property_all_data_valid<const MAX_ITEMS, const MAX_DEPTH>(generator, num_tests) -> bool`.

**Pattern**: `PropertyTestGenerator::<10, 3>::new().with_seed(42).generate_test_data()`.

**Requirements**: `property-testing` feature.

## testing::mutation

Mutation testing. Quality validation. Operators and scores.

**Types**: 
- `MutationTester` (tester)
- `MutationOperator` (RemoveKey, AddKey, ChangeValue)
- `MutationScore` (total, caught, score)

**Methods**: 
- `new(original) -> Self` - Create tester
- `apply_mutation(mutation) -> HashMap<String, String>` - Apply mutation
- `test_mutation_detection<F>(test_fn) -> bool` - Test if mutation detected
- `calculate(caught, total) -> Self` - Calculate score
- `score() -> f64` - Get score
- `is_acceptable() -> bool` (≥80%) - Check if score acceptable

**Pattern**: `MutationTester::new(data).apply_mutation(MutationOperator::RemoveKey("key"))`.

**Requirements**: `mutation-testing` feature.

## testing::snapshot

Snapshot testing. Output capture and comparison. Review workflow.

**Types**: `SnapshotAssert` (snapshot assertion helper).

**Methods**: 
- `assert_matches(&value, "snapshot_name")` - Assert Display matches snapshot
- `assert_debug_matches(&value, "snapshot_name")` - Assert Debug matches snapshot
- `assert_json_matches(&json_value, "snapshot_name")` - Assert JSON matches snapshot
- `with_settings(|settings| { ... }, || { ... })` - Custom settings

**Pattern**: `SnapshotAssert::assert_matches(&value, "snapshot_name")`.

**Requirements**: `snapshot-testing` feature.

## testing::concurrency

Concurrency testing. Thread model checking. Deterministic concurrency testing.

**Types**: `ConcurrencyTest` (loom model-checking harness; loom itself is
feature-gated).

**Methods**:
- `ConcurrencyTest::run(test_fn)` - Model the closure under loom's
  interleaving exploration (unit struct, no `new`)
- `ConcurrencyTest::run_with_config(max_threads, max_branches, test_fn)` -
  accepted args are not forwarded (loom default model; disclosed)

**Pattern**: `ConcurrencyTest::run(|| { /* concurrent code */ })`.

**Requirements**: `concurrency-testing` feature (loom).

## conformance (feature-gated)

POWL/PN64 conformance replay: `ConformanceSession` (from_powl_file /
attach_stream / step_budget / resume / finish), `YieldStatus`,
`Phase`, `ConformanceError` taxonomy, `StateSpace` reachability,
`pn64` kernel. Full surface: docs/features/CONFORMANCE.md.

## ledger (feature-gated)

CTRT 352-byte court-receipt wire + BLAKE3 chains + ML-DSA-65 sealing:
`CourtReceiptV1`/`ChainedCourtReceipt`, `VerifiedCourtReceipt`,
`DossierBuilder`, `Signer`, `KeyStore`, `LedgerExitCode` (10-19).
Full surface: docs/features/LEDGER.md.

**Submodule `ledger::dossier_wire`** (src/ledger/dossier_wire.rs):
sealed-dossier JSON wire format (`CTT-DOSSIER-v1`).
- `DossierJson` (format, court_receipts, merkle_root, key_id, signature, sealed_at)
- `ChainRecord` (prev / content / trailer / stored digests; `ChainRecord::of(&VerifiedCourtReceipt)`), `TRAILER_LEN`
- `DossierWireError` (typed errors: `TrailerTampered`, `Chain`, `ReceiptDecode`,
  `ClockBeforeEpoch`, `ReceiptSerialize`, `RootHex`/`RootLength`,
  `KeyIdHex`/`KeyIdLength`, `SignatureHex`/`SignatureLength`, `Write`)
- `validate_dossier_chain(records) -> Result<(), DossierWireError>`,
  `decode_receipts(values) -> Result<Vec<CourtReceipt>, DossierWireError>`,
  `dossier_json(receipts, merkle_root, key_id, signature) -> Result<serde_json::Value, DossierWireError>`
- Constants: `DOSSIER_FORMAT`, `DEFAULT_DOSSIER_OUT`, `SIGNATURE_LEN`

## nato (feature-gated; implies ledger+conformance)

20-court NATO assurance matrix: `Court` trait, `COURT_REGISTRY`
(N01-N20), `run_court` positive-control gate, `CourtReceipt`,
pillar taxonomy, dossier sealing. Full surface:
docs/features/NATO_COURTS.md.

**Submodule `nato::guest_audit`** (src/nato/guest_audit.rs):
zero-import WASM guest audit (import/section census of a guest artifact).
- `guest_import_census(artifact_path) -> Result<GuestImportReceipt, GuestAuditError>`
- `section_census(artifact_path) -> Result<(SectionCensus, u32), GuestAuditError>`
- `GuestImportReceipt` (artifact, imports, sections_checked, status, tool),
  `SectionCensus` (types/imports/functions/memory/exports counts),
  `GuestAuditStatus`, `SkipKind`, `GuestAuditError`, `DEFAULT_GUEST_ARTIFACT`

## testing::cli

CLI testing. Command-line tool testing. Golden files.

**Types**: `CliTest` (CLI test helper).

**Methods**: 
- `new() -> Self` - Create CLI test
- `run_command(cmd, args) -> Self` - Run command
- `assert_output(expected)` - Assert output matches

**Pattern**: `CliTest::new().run_command("cmd", &["arg"]).assert_output("expected")`.

**Requirements**: `cli-testing` feature.

## testing::generator

Test code generation. Compile-time arrays. Const validation.

**Types**: `TestGenerator` (code generator).

**Methods**: 
- `new() -> Self` - Create generator
- `generate_test(name, spec) -> String` - Generate test code
- `get_tests() -> &[String]` - Get generated tests

**Functions**: 
- `generate_test_array<const N: usize>() -> [u8; N]` - Generate test array
- `generate_test_array_pattern<const N: usize>(pattern) -> [u8; N]` - Generate array with pattern

**Pattern**: `const TEST_DATA: [u8; 10] = generate_test_array::<10>()`.

## validation::coverage

Test coverage analysis. Markdown reports. Percentage calculation.

**Types**: 
- `CoverageReport` (total, covered, percentage, details)
- `CoveragePercentage` - Coverage percentage type
- `CoveredCount` - Covered count type
- `TotalCount` - Total count type

**Methods**: 
- `new() -> Self` - Create report
- `add_item(name, covered)` - Add coverage item
- `generate_markdown() -> String` - Generate markdown report

**Pattern**: `CoverageReport::new().add_item("function1", true).generate_markdown()`.

## validation::performance

Performance validation. RDTSC benchmarking. Tick budget (≤8 ticks = 2ns).

**Types**: 
- `TickCounter` (RDTSC counter)
- `PerformanceValidationError` (TickBudgetExceeded, InvalidMeasurement, MeasurementFailed)
- `ValidatedTickBudget` - Validated tick budget type

**Methods**: 
- `start() -> Self` - Start counter
- `elapsed_ticks() -> u64` - Get elapsed ticks

**Functions**: `measure_ticks<F, R>(f) -> (R, u64)` - Measure ticks for operation.

**Constants**: `HOT_PATH_TICK_BUDGET: u64 = 8`.

**Pattern**: `let (result, ticks) = measure_ticks(|| operation())`.

## validation::guards

Guard constraint enforcement. Chatman Constant (≤8). Batch size limits.

**Types**: 
- `GuardValidator` (validator)
- `GuardConstraintError` (MaxRunLengthExceeded, MaxBatchSizeExceeded, InvalidConstraintValue)

**Methods**: 
- `new() -> Self` - Create validator
- `validate_run_length(length) -> GuardConstraintResult<()>` - Validate run length
- `validate_batch_size(size) -> GuardConstraintResult<()>` - Validate batch size

**Constants**: `MAX_RUN_LEN: usize = 8`, `MAX_BATCH_SIZE: usize = 1000`.

**Pattern**: `GuardValidator::new().validate_run_length(5)?`.

## validation::jtbd

JTBD validation. Scenario validation. Real-world testing.

**Types**: 
- `JtbdValidator` (validator)
- `JtbdScenario` (name, setup_context, validate_result, expected_behavior)
- `JtbdValidationResult` (scenario_name, jtbd_success, technical_success, error_message)
- `ScenarioIndex` - Scenario index type

**Methods**: 
- `new() -> Self` - Create validator
- `register_scenario(scenario)` - Register scenario
- `validate_all() -> Vec<JtbdValidationResult>` - Validate all scenarios

**Pattern**: `JtbdValidator::new().register_scenario(scenario).validate_all()`.

## integration::testcontainers

Docker container support. Port mapping. Command execution. Auto-cleanup.

**Types**: 
- `ContainerClient` (Docker client)
- `GenericContainer` (container wrapper)
- `ExecResult` (stdout, stderr, exit_code)
- `WaitCondition` (Http, Tcp, Log)
- `TestcontainersError` (CreationFailed, OperationFailed, InvalidConfig, CommandExecutionFailed, StdoutReadFailed, StderrReadFailed, ExitCodeFailed)

**Methods**: 
- `new() -> Self` - Create client
- `client() -> &Cli` - Get Docker client
- `new(client, image, tag) -> TestcontainersResult<Self>` - Create container
- `get_host_port(container_port) -> TestcontainersResult<u16>` - Get host port
- `exec(cmd, args) -> TestcontainersResult<ExecResult>` - Execute command
- `set_env(key, value)` - Set environment variable
- `wait_for_ready(condition) -> TestcontainersResult<()>` - Wait for ready condition

**Pattern**: `GenericContainer::new(client.client(), "alpine", "latest")?`.

**Requirements**: `testcontainers` feature, Docker running.

## observability::otel

OTEL validation. Span/metric validation. Schema conformance.

**Types**: 
- `SpanValidator` (span validator)
- `MetricValidator` (metric validator)
- `OtelValidationError` (SpanValidationFailed, MetricValidationFailed, MissingAttribute, InvalidAttributeType, InvalidSpanStatus, InvalidTraceId, InvalidSpanId)
- `Span`, `Metric`, `SpanContext`, `TraceId`, `SpanId`, `SpanStatus` (OTEL types)

**Methods**: 
- `new() -> Self` - Create validator
- `with_required_attributes(attributes) -> Self` - Set required attributes
- `with_non_zero_id_validation(enabled) -> Self` - Enable/disable non-zero ID validation
- `validate(span) -> OtelValidationResult<()>` - Validate span
- `validate(metric) -> OtelValidationResult<()>` - Validate metric

**Functions**:
- `create_test_span(name) -> Span` - Create test span
- `OtelTestHelper::new() -> Self` - Create test helper
- `assert_spans_valid(spans)` - Assert spans are valid

**Pattern**: `SpanValidator::new().with_required_attributes(vec!["service.name"]).validate(&span)?`.

**Requirements**: `otel` feature.

## observability::weaver

Weaver live validation. Registry integration. OTLP/Admin ports.

**Types**: 
- `WeaverValidator` (live validator)
- `WeaverValidationError` (BinaryNotFound, ValidationFailed, RegistryNotFound, ProcessStartFailed, ProcessStopFailed, ProcessNotRunning)
- `WeaverValidationResult<T>` (alias for `Result<T, WeaverValidationError>`)
- `WeaverLiveCheck` - Live check type

**Methods**: 
- `new(registry_path) -> Self` - Create validator
- `with_config(registry_path, otlp_grpc_port, admin_port) -> Self` - Configure ports
- `check_weaver_available() -> WeaverValidationResult<()>` - Check if Weaver available
- `start() -> WeaverValidationResult<()>` - Start Weaver
- `stop() -> WeaverValidationResult<()>` - Stop Weaver
- `is_running() -> bool` - Check if running

**Pattern**: `WeaverValidator::new(path).start()?` / `stop()?`.

**Requirements**: `weaver` feature (automatically enables `otel`).

## observability::ocel

OCEL 2.0 process mining. Turns test execution into Object-Centric Event Logs and proves the runtime process conformed to the declared one. Built on the published `wasm4pm-compat` crate's one-way `Raw → Admitted → Receipted` evidence lifecycle — there is no bypass to admitted/receipted state.

**Types**:
- `TestOcelEvent`, `OcelLog`, `TestObject` (OCEL 2.0 carriers)
- `TestActivity`, `TestObjectType` (event/object taxonomies)
- `OcelCollector` (a `DiagnosticSink` that captures test diagnostics as OCEL events)
- `TestSuiteWitness`, `TestEventRefusal` (admission witness + refusal reasons)
- `ProcessModelStore` (discovery model cache, `ocel-generation-discovery`)

**Methods/Functions**:
- `OcelCollector::new(output_path: Option<PathBuf>) -> Self` - Create collector
- `seal_run(collector, run_id) -> Result<(Evidence<OcelLog, Receipted, _>, String), String>` - Seal a run into a receipted log + hex digest
- `project_admission_events(log) -> Evidence<OcelLog, Projected, _>` - Project an admitted log
- `graduate_for_discovery(...)` - Surface a `GraduationCandidate` when the mined process diverges (`ocel-generation-discovery`)

**Pattern**: events are admitted via `Admission::new(event).into_evidence()` (validates case IDs, timestamp monotonicity, object references), then `seal_run(...)` yields a digest to pin in CI.

**Submodule `observability::ocel::powl_fixture_bridge`** (src/observability/ocel/powl_fixture_bridge.rs):
converts merger-matrix fixture JSON into POWL conformance session inputs.
- `merger_fixture_to_session_words(...) -> Result<..., FixtureBridgeError>` - Fixture JSON → session words
- `session_words_for_atoms(names, atoms) -> Result<Vec<u64>, FixtureBridgeError> (the _relaxed variant returns bare Vec<u64>)` / `session_words_for_atoms_relaxed(names, atoms) -> Vec<u64>` - Atom-list → session words (strict / relaxed)
- `fixture_activity_names(fixture_json) -> Result<Vec<String>, FixtureBridgeError>` - Extract activity names
- `FixtureBridgeError` (error taxonomy)

**Requirements**: `ocel-generation` feature (`ocel-generation-discovery` adds process discovery).

## core::governance

Agent governance loop — diagnostic/severity primitives and routing for compile-time and runtime law enforcement.

**Types**:
- `Severity`, `DiagnosticCategory`, `DiagnosticCode`, `Diagnostic`, `SourceLocation`
- `DiagnosticSink` (trait), `TaskReceipt`
- `RunSummary`, `RunId`, `AgentId`
- `AdmissionMetadata`, `SubstrateDelta`, `ContributionKind` (laws)
- `SectorStack` (trait), `MergeStrategy`, `ProcessIntelligenceSector` (sectors)

**Methods/Functions**:
- `DiagnosticCode::new(domain, category, ordinal)` / `::parse(s) -> Result<Self, GovernanceError>`
- `Diagnostic::validate() -> Result<(), GovernanceError>`
- `TaskReceipt::validate()` / `::sign(secret)`
- Channel: `register_sink`, `register_domain`, `set_run_id`, `emit_diagnostic`, `on_test_started`/`on_test_completed`, `close_channel() -> Result<RunSummary, GovernanceError>`

**Error channels** (typed; crate-root re-exports where noted): `GovernanceError`, `WeaverError`, `OtelError`, `StateMachineError` (module paths), plus crate-root `BuilderError`, `ReceiptJsonError`, `SwarmError`, and `DossierWireError` (ledger-gated) — see `src/lib.rs` "Typed error channels".

**Pattern**: register a `DiagnosticSink`, set the run id, emit `Diagnostic`s through the global channel, then `close_channel()` for a `RunSummary`.

## swarm::wave

Wave orchestration — N-phase sequential waves with M parallel tasks, with wave-state observability and failure classification.

**Types**:
- `Wave`, `WavePhase`, `WaveStatus` (`Queued`/`Executing`/`Completed`/`Failed`)
- `WaveReceipt`, `PhaseReceipt`, `ResidualClass`

**Methods**:
- `Wave::new(id) -> Self`, `add_phase(name, tasks)`
- `is_success() -> bool`, `success_count() -> usize`, `total_tasks() -> usize`

**Pattern**: `Wave::new(id)` → `add_phase(...)` per phase → inspect `WaveReceipt`/`ResidualClass`.

## operator_registry

The 43 YAWL workflow control patterns, each characterized by its control-flow law and guard requirements.

**Types**:
- `OperatorRegistry`, `OperatorDescriptor`, `OperatorProperties`
- `GuardType` (Legality, Budget, Chronology, Causality, Recursion)

**Methods/Functions**:
- `OperatorRegistry::new()`, `get_operator(hook_id)`, `all_operators()`
- `count_by_category()`, `count_deterministic()`/`count_idempotent()`/`count_type_preserving()`/`count_bounded()`
- `operators_with_guard(guard)`, `operators_fully_deterministic()`
- `global_registry() -> &'static OperatorRegistry`

**Pattern**: `global_registry().get_operator(hook_id)` to look up a pattern's properties and guards.

## cli_proof (feature-gated: `cli-proof`)

CLI proof harness + sabotage fixtures for receipt-emitting CLI binaries
(src/cli_proof/).

**Re-exports**: `CliHarness`, `CliOutput`, `ReceiptAssertions`,
`SabotageFixture`, `TempWorkspace`.

**Types**:
- `CliHarness` (src/cli_proof/harness.rs) - Builder for running a CLI binary:
  `cargo_bin(name)`, `from_path(path)`, `args(...)`, `env(key, value)`,
  `workspace(&TempWorkspace)`, `current_dir(path)`, `run() -> Result<CliOutput, CliHarnessError>`
- `CliOutput` - `assert_success`, `assert_failure`, `assert_exit_code(n)`,
  `assert_stdout_contains` / `assert_stdout_not_contains`,
  `assert_stderr_empty` / `assert_stderr_contains`, `assert_stdout_json_field(key, value)`
- `CliHarnessError` - harness error taxonomy (`From<std::io::Error>`)
- `TempWorkspace` (src/cli_proof/workspace.rs) - temp dir RAII:
  `new()`, `with_fixture(name)`, `path()`, `resolve(rel)`, `write_file`,
  `append_file`, `corrupt_file(rel, f)`, `read_file`, `read_json`,
  `assert_file_exists` / `assert_file_absent` / `assert_file_contains` / `assert_dir_count`
- `SabotageFixture` (src/cli_proof/sabotage.rs) - corruption operators:
  `write_garbage`, `bit_flip`, `truncate`, `remove`, `corrupt_json(path, f)`
- `ReceiptAssertions` (src/cli_proof/receipt.rs) - assertions over a receipt
  directory: `from_dir(dir)`, `assert_count(n)`, `assert_latest_is_valid`,
  `assert_latest_signature_nonempty`, `assert_latest_has_input(pred)`,
  `assert_chain_linked`, `assert_receipt_hash_changed`

**Submodules**: `harness`, `receipt`, `sabotage`, `workspace`.

## sector_stacks

Production-grade multi-sector reference stacks (src/sector_stacks/):
shared receipt model plus insurance-claims and academic peer-review sectors.

**Re-exports** (crate root): `OperationReceipt`, `OperationStatus`,
`SectorOperation`, `academic`, `claims`.

**Types**:
- `OperationReceipt` (src/sector_stacks/mod.rs) - id, sector, operation,
  status, result, merkle_root, timestamp
- `OperationStatus` - `Success` / `PartialSuccess` / `Failed` / `PendingReview`
- `SectorOperation` (trait) - `sector_name()`, `description()`,
  `is_deterministic()`, `generate_receipt(status)`
- `ClaimsOperation` (src/sector_stacks/claims.rs) - insurance claim pipeline:
  `new(ClaimSubmission)`, `should_approve()`,
  `generate_settlement_receipt() -> OperationReceipt`; supporting types
  `ClaimSubmission`, `FraudScore`, `Settlement::calculate(...)`,
  `EntitlementsResult`, `ValidationResult`, `SyntheticClaimsGenerator::generate(count)`
- `AcademicOperation` (src/sector_stacks/academic.rs) - peer-review pipeline:
  `new(PaperSubmission, Vec<Review>)`, `assign_reviewers()`,
  `generate_decision_receipt() -> OperationReceipt`; supporting types
  `PaperSubmission`, `ReviewerAssignment`, `Review`, `ReviewRecommendation`,
  `Decision::from_reviews(...)`
- `sector_stacks::rdf` (src/sector_stacks/rdf/) - `SectorOntology`,
  `WorkflowStage`, `GuardConstraint`, `KnowledgeHook`,
  `RdfOperationValidator` (+ `RdfValidationError`/`RdfValidationResult`)

## prelude

Source: `src/lib.rs:300-416`. Re-exports commonly used items; feature-gated exports noted.

**Always**: modules `alert, assertions, async_fixture, builders, const_assert, contract, fail_fast, fixture, governance, invariants, receipt, state, test_utils, type_level, verification_pipeline` (from `core`); globs of `core::{assertions, builders, fixture, governance, state}` and `validation::*`; `ReceiptJsonError`, `SwarmError`, `PipelineError`; `testing::effects::*`, `testing::state_machine::*`, `swarm::test_orchestrator::*`; declarative macros `alert_critical/debug/info/success/warning`, `assert_approx_eq, assert_contains, assert_eq_msg, assert_err, assert_fail, assert_guard_constraint, assert_in_range, assert_json_eq, assert_matches, assert_not_contains, assert_ok, assert_subset, assert_superset, assert_within_tick_budget, async_test, async_test_with_timeout, fixture_test, fixture_test_with_timeout, performance_test, source_location, test`. Proc macros (`tdd_test`, `fixture`, `chicago_test`, `TestBuilder`, `scaffold!`) are NOT in the prelude.

**Feature-gated**:
- `property-testing`: `testing::property::*`; `mutation-testing`: `testing::mutation::*`; `snapshot-testing`: `testing::snapshot::*`; `concurrency-testing`: `testing::concurrency::*`; `cli-testing`: `testing::cli::*`
- `otel`: `MetricValidator, OtelError, OtelValidationError, OtelValidationResult, SpanValidator`
- `weaver`: `WeaverError, WeaverValidationError, WeaverValidationResult`
- `otel` or `weaver`: `ObservabilityError, ObservabilityResult, ObservabilityTest`
- `testcontainers`: `ContainerClient, ExecResult, GenericContainer, TestcontainersError, TestcontainersResult`
- `cli-proof`: `CliHarness, CliOutput, ReceiptAssertions, SabotageFixture, TempWorkspace`
- `conformance`: `ConformanceError, ConformanceReport, ConformanceSession, Deviation, Phase, ReplaySummary, ReportOutcome, YieldStatus`
- `ledger`: `DossierBuilder, DossierRoot, LedgerError, LedgerExitCode, SealError, ChainedCourtReceipt, CourtReceiptV1`
- `nato`: `DossierWireError, key_id, KeyStore, SealVerdict, SealedDossier, Signer, run_court, ControlResult, Court, CourtId, CourtReceipt, Pillar, ScopingRecord, Verdict, COURT_NAMES`

**Usage**: `use chicago_tdd_tools::prelude::*;`.

## Crate-root re-exports

Source: `src/lib.rs:164-275`.

**Proc macros**: `chicago_test`, `fixture`, `scaffold`, `tdd_test`, `TestBuilder`; `rstest` (`parameterized-testing`).

**Types**: `AssertionBuilder`, `ValidatedAssertion`, `GenericTestDataBuilder`, `ValidatedTestDataBuilder`; `global_registry`, `GuardType`, `OperatorDescriptor`, `OperatorProperties`, `OperatorRegistry`; `academic`, `claims`, `OperationReceipt`, `OperationStatus`, `SectorOperation`; `ComposedOperation`, `OperationChain`, `SwarmCoordinator`, `SwarmMember`, `TaskReceipt`, `TaskRequest`, `TaskStatus`; `CoveragePercentage`, `CoveredCount`, `TotalCount`, `ScenarioIndex`, `ValidatedTickBudget`.

**Typed error channels**: always `BuilderError`, `GovernanceError`, `ReceiptJsonError`, `PipelineError`, `SwarmError`, `StateMachineError`; `DossierWireError` (`nato`); `SealError` (`ledger` or `nato`); `OtelError` (`otel`); `WeaverError` (`weaver`); `RigError` (`rig-compiler`).

**Module aliases** (backward compat): `alert, assertions, builders, const_assert, fail_fast, fixture, governance, invariants, state`, `generator, mutation, property`, `coverage, guards, jtbd, performance`; gated: `async_fixture` (`async`), `testcontainers`, `otel`, `cli` (`cli-testing`), `concurrency` (`concurrency-testing`), `snapshot` (`snapshot-testing`); `weaver::types::WeaverLiveCheck`, `WeaverValidationError`, `WeaverValidationResult` (`weaver`); `ObservabilityError/Result/Test` (`otel` or `weaver`). Note: the crate-root name `fixture` is the attribute macro; the fixture types live at `core::fixture`.

**Feature-gated top-level modules**: `cli_proof`, `conformance`, `ledger`, `nato`, `rig_compiler` (RigError, ExternalSutKernel, RigPipelineBuilder, SovereignDossierBundle, verify_sovereign_bundle; see src/rig_compiler/mod.rs).

## Summary

**Key Associations**: Fixtures = RAII = Auto-cleanup. Builders = Fluent = JSON/HashMap. Macros = AAA = Zero-boilerplate. Property = Const generics = Reproducible. Mutation = Quality = Operators. Performance = RDTSC = Tick budget. Guards = Constraints = Chatman Constant. State = Type-level = Compile-time. Testcontainers = Docker = Auto-cleanup. OTEL/Weaver = Validation = Schema. Alerts = Visual Indicators = Log Integration.

**Pattern**: All modules follow consistent patterns: `new() -> Self`, `Result<T, E>` for fallible operations, feature-gated optional modules, zero-cost abstractions where possible.

## Next Steps

- **[Quick Guide](../getting-started/QUICK_GUIDE.md)** - Essential patterns (80% of use cases)
- **[User Guide](../getting-started/USER_GUIDE.md)** - Complete usage guide
- **[Getting Started](../getting-started/GETTING_STARTED.md)** - Quick start guide
- **[Architecture](ARCHITECTURE.md)** - Design principles and patterns
- **[Examples](../../examples/)** - Working code examples
