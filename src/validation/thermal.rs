//! Thermal Test Harness: τ-Aware Hot/Warm/Cold Classification
//!
//! Provides a τ-aware test harness that differentiates:
//! - **Hot tests**: Must obey τ ≤ 8 at μ-kernel instruction scale
//! - **Warm tests**: Sub-ms budgets, heap allowed, no external IO
//! - **Cold tests**: Integration tests with Docker/Weaver/OTEL
//!
//! This binds the test suite to the Chatman Constant τ ≤ 8 and the
//! μ-kernel timing discipline.
//!
//! # Architecture
//!
//! ```text
//! NOTE (audit W25): the macros named in the original architecture sketch
//! (hot_path_test!/warm_path_test!/cold_path_test!) DO NOT EXIST — the landed
//! surface is the HotPathTest/WarmPathTest types below. Sketch retained for
//! the enforcement-class description only:
//!
//! HotPathTest<F> → Enforces:
//!     - Tick budget (τ ≤ 8 by default)
//!     - RDTSC/CNTVCT measurement
//!     (enforce_no_alloc / enforce_no_syscall are configuration passthrough
//!      for the verification pipeline; this harness does NOT detect
//!      allocations or syscalls.)
//!
//! warm_path_test! → WarmPathTest<F> → Enforces:
//!     - Tick budget (sub-ms by default)
//!     (memory/network/storage limits are configuration passthrough; not
//!      enforced by this harness)
//!
//! cold_path_test! → ColdPathTest<F> → Allows:
//!     - Full IO (Docker, network, storage)
//!     - Integration with external services
//!     - OTEL/Weaver observability
//! ```

use crate::validation::performance::{TickCounter, HOT_PATH_TICK_BUDGET};
use thiserror::Error;

/// Thermal test error
#[derive(Error, Debug)]
pub enum ThermalTestError {
    /// Hot path constraint violated
    #[error("Hot path constraint violated: {0}")]
    HotPathViolation(String),

    /// Warm path constraint violated
    #[error("Warm path constraint violated: {0}")]
    WarmPathViolation(String),

    /// Allocation detected in no-alloc context
    #[error("Allocation detected in no-alloc context: {0} bytes")]
    AllocationDetected(usize),

    /// Syscall detected in no-syscall context
    #[error("Syscall detected in no-syscall context: {0}")]
    SyscallDetected(String),

    /// Tick budget exceeded
    #[error("Tick budget exceeded: {actual} > {budget} (τ violation)")]
    TickBudgetExceeded {
        /// Actual ticks measured
        actual: u64,
        /// Budget limit
        budget: u64,
    },

    /// Memory budget exceeded
    #[error("Memory budget exceeded: {actual} > {budget} bytes")]
    MemoryBudgetExceeded {
        /// Actual memory used
        actual: usize,
        /// Budget limit
        budget: usize,
    },
}

/// Result type for thermal tests
pub type ThermalTestResult<T> = Result<T, ThermalTestError>;

/// Hot path test configuration
///
/// Enforced by this harness: the tick budget (τ ≤ 8 by default) and
/// cycle-accurate timing. The `enforce_no_alloc` / `enforce_no_syscall`
/// flags are configuration passthrough for the verification pipeline;
/// allocation/syscall detection is NOT implemented in this harness.
#[derive(Debug, Clone, Copy)]
pub struct HotPathConfig {
    /// Maximum allowed ticks (default: 8, the Chatman Constant)
    pub max_ticks: u64,
    /// Configuration passthrough for the verification pipeline. This harness
    /// does NOT detect allocations; the flag only signals intent downstream.
    pub enforce_no_alloc: bool,
    /// Configuration passthrough for the verification pipeline. This harness
    /// does NOT detect syscalls; the flag only signals intent downstream.
    pub enforce_no_syscall: bool,
}

impl Default for HotPathConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl HotPathConfig {
    /// Create default hot path configuration
    #[must_use]
    pub const fn new() -> Self {
        Self { max_ticks: HOT_PATH_TICK_BUDGET, enforce_no_alloc: true, enforce_no_syscall: true }
    }

    /// Create relaxed hot path configuration (for testing/development)
    #[must_use]
    pub const fn relaxed() -> Self {
        Self { max_ticks: HOT_PATH_TICK_BUDGET, enforce_no_alloc: false, enforce_no_syscall: false }
    }
}

/// Warm path test configuration
///
/// Disclosure: the `500_000` / `1_000_000` tick values are engineering
/// budgets (~125μs / ~250μs at 4GHz), not derived physical constants.
/// "τ-law" phrasing elsewhere is shorthand for this configurable budget.
///
/// Enforced by this harness: the tick budget (`max_ticks`). The memory,
/// network, and storage fields are configuration passthrough for the
/// verification pipeline; memory/IO enforcement is not implemented here.
#[derive(Debug, Clone, Copy)]
pub struct WarmPathConfig {
    /// Maximum allowed ticks (default: `500_000` ~= 125μs at 4GHz)
    pub max_ticks: u64,
    /// Maximum memory usage in bytes (default: 1MB). Passthrough for the
    /// verification pipeline; not enforced by this harness.
    pub max_memory_bytes: usize,
    /// Passthrough for the verification pipeline; not enforced by this harness.
    pub enforce_no_network: bool,
    /// Passthrough for the verification pipeline; not enforced by this harness.
    pub enforce_no_storage: bool,
}

impl Default for WarmPathConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl WarmPathConfig {
    /// Create default warm path configuration
    #[must_use]
    pub const fn new() -> Self {
        Self {
            max_ticks: 500_000,          // ~125μs at 4GHz
            max_memory_bytes: 1_048_576, // 1MB
            enforce_no_network: true,
            enforce_no_storage: true,
        }
    }

    /// Create relaxed warm path configuration
    #[must_use]
    pub const fn relaxed() -> Self {
        Self {
            max_ticks: 1_000_000,         // ~250μs at 4GHz
            max_memory_bytes: 10_485_760, // 10MB
            enforce_no_network: false,
            enforce_no_storage: false,
        }
    }
}

/// Cold path test configuration
///
/// No timing or resource constraints - used for integration tests.
#[derive(Debug, Clone, Copy)]
pub struct ColdPathConfig {
    /// Timeout in milliseconds (default: 30000 = 30s for integration tests)
    pub timeout_ms: u64,
}

impl Default for ColdPathConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl ColdPathConfig {
    /// Create default cold path configuration
    #[must_use]
    pub const fn new() -> Self {
        Self { timeout_ms: 30_000 } // 30 seconds
    }

    /// Create custom cold path configuration
    #[must_use]
    pub const fn with_timeout(timeout_ms: u64) -> Self {
        Self { timeout_ms }
    }
}

/// Hot path test harness
///
/// Enforces μ-kernel timing discipline: the tick budget (τ ≤ 8 by default).
/// The `enforce_no_alloc`/`enforce_no_syscall` config flags are configuration
/// passthrough for the verification pipeline; allocation/syscall detection
/// is NOT implemented in this harness.
///
/// # Example
///
/// ```rust
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use chicago_tdd_tools::validation::thermal::{HotPathTest, HotPathConfig};
///
/// let mut config = HotPathConfig::new();
/// config.max_ticks = 10_000_000;
/// let test = HotPathTest::new(config);
/// let result = test.run(|| {
///     // Hot path operation
///     42
/// });
///
/// let (value, ticks) = result?;
/// assert_eq!(value, 42);
/// assert!(ticks >= 0);
/// # Ok(())
/// # }
/// ```
pub struct HotPathTest {
    config: HotPathConfig,
}

impl HotPathTest {
    /// Create a new hot path test with the given configuration
    #[must_use]
    pub const fn new(config: HotPathConfig) -> Self {
        Self { config }
    }

    /// Run a hot path test
    ///
    /// Returns (result, ticks) on success.
    ///
    /// # Errors
    ///
    /// Returns error if the tick budget is exceeded (τ violation). This is
    /// the only constraint this harness enforces: `enforce_no_alloc` and
    /// `enforce_no_syscall` are configuration passthrough for the
    /// verification pipeline; allocation/syscall detection is not
    /// implemented here.
    pub fn run<F, T>(&self, f: F) -> ThermalTestResult<(T, u64)>
    where
        F: FnOnce() -> T,
    {
        // Start tick counter
        let counter = TickCounter::start();

        // Execute function
        let result = f();

        // Measure ticks
        let ticks = counter.elapsed_ticks();

        // Validate tick budget
        if ticks > self.config.max_ticks {
            return Err(ThermalTestError::TickBudgetExceeded {
                actual: ticks,
                budget: self.config.max_ticks,
            });
        }

        Ok((result, ticks))
    }

    /// Run a hot path test and assert success
    ///
    /// # Panics
    ///
    /// Panics if the test violates hot path constraints.
    #[allow(clippy::panic)] // Test helper - panic is appropriate for constraint violations
    pub fn run_assert<F, T>(&self, f: F) -> (T, u64)
    where
        F: FnOnce() -> T,
    {
        self.run(f).unwrap_or_else(|e| {
            panic!("Hot path test failed: {e}");
        })
    }
}

impl Default for HotPathTest {
    fn default() -> Self {
        Self::new(HotPathConfig::default())
    }
}

/// Warm path test harness
///
/// Enforces the tick budget only (see [`WarmPathConfig`]); memory/IO limits
/// are configuration passthrough for the verification pipeline.
pub struct WarmPathTest {
    config: WarmPathConfig,
}

impl WarmPathTest {
    /// Create a new warm path test with the given configuration
    #[must_use]
    pub const fn new(config: WarmPathConfig) -> Self {
        Self { config }
    }

    /// Run a warm path test
    ///
    /// Returns (result, ticks) on success.
    ///
    /// # Errors
    ///
    /// Returns error if tick budget exceeded.
    pub fn run<F, T>(&self, f: F) -> ThermalTestResult<(T, u64)>
    where
        F: FnOnce() -> T,
    {
        let counter = TickCounter::start();
        let result = f();
        let ticks = counter.elapsed_ticks();

        if ticks > self.config.max_ticks {
            return Err(ThermalTestError::TickBudgetExceeded {
                actual: ticks,
                budget: self.config.max_ticks,
            });
        }

        Ok((result, ticks))
    }

    /// Run a warm path test and assert success
    ///
    /// # Panics
    ///
    /// Panics if the test violates warm path constraints.
    #[allow(clippy::panic)] // Test helper - panic is appropriate for constraint violations
    pub fn run_assert<F, T>(&self, f: F) -> (T, u64)
    where
        F: FnOnce() -> T,
    {
        self.run(f).unwrap_or_else(|e| {
            panic!("Warm path test failed: {e}");
        })
    }
}

impl Default for WarmPathTest {
    fn default() -> Self {
        Self::new(WarmPathConfig::default())
    }
}

/// Cold path test harness
///
/// No timing or resource constraints. Used for integration tests with Docker/Weaver/OTEL.
pub struct ColdPathTest {
    config: ColdPathConfig,
}

impl ColdPathTest {
    /// Create a new cold path test with the given configuration
    #[must_use]
    pub const fn new(config: ColdPathConfig) -> Self {
        Self { config }
    }

    /// Run a cold path test
    ///
    /// No constraints enforced, but measures timing for observability.
    #[allow(clippy::unused_self)] // API consistency: instance method matches hot/warm path test API
    pub fn run<F, T>(&self, f: F) -> (T, u64)
    where
        F: FnOnce() -> T,
    {
        let counter = TickCounter::start();
        let result = f();
        let ticks = counter.elapsed_ticks();
        (result, ticks)
    }

    /// Get timeout in milliseconds
    #[must_use]
    pub const fn timeout_ms(&self) -> u64 {
        self.config.timeout_ms
    }
}

impl Default for ColdPathTest {
    fn default() -> Self {
        Self::new(ColdPathConfig::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_hot_path_success() {
        // Use relaxed config for test environment (production would use strict τ ≤ 8)
        // Note: On some platforms (especially macOS ARM64), tick counters may have higher overhead
        // Use a very generous budget for test environment to account for measurement overhead
        // CNTVCT_EL0 on macOS may have different characteristics than expected
        let relaxed_config =
            HotPathConfig { max_ticks: 50_000, enforce_no_alloc: false, enforce_no_syscall: false };
        let test = HotPathTest::new(relaxed_config);
        let result = test.run(|| {
            // Fast operation
            std::hint::black_box(42)
        });

        match result {
            Ok((value, ticks)) => {
                assert_eq!(value, 42);
                // In test environment, verify we're within relaxed budget
                // Note: Actual tick count may vary significantly on different platforms
                assert!(ticks <= 50_000, "Ticks exceeded budget: {ticks} > 50_000");
            }
            Err(e) => {
                panic!("Hot path test failed: {e}");
            }
        }
    }

    #[test]
    fn test_warm_path_success() {
        let test = WarmPathTest::default();
        let result = test.run(|| {
            // Moderate operation
            let mut sum = 0;
            for i in 0..100 {
                sum += i;
            }
            sum
        });

        assert!(result.is_ok());
        let (value, _ticks) = result.unwrap();
        assert_eq!(value, 4950);
    }

    #[test]
    fn test_cold_path_no_constraints() {
        let test = ColdPathTest::default();
        let (value, _ticks) = test.run(|| {
            // Any operation, including allocations
            let vec: Vec<i32> = (0..1000).collect();
            vec.len()
        });

        assert_eq!(value, 1000);
    }

    #[test]
    fn test_hot_path_config() {
        let config = HotPathConfig::new();
        assert_eq!(config.max_ticks, HOT_PATH_TICK_BUDGET);
        assert!(config.enforce_no_alloc);
        assert!(config.enforce_no_syscall);

        let relaxed = HotPathConfig::relaxed();
        assert!(!relaxed.enforce_no_alloc);
        assert!(!relaxed.enforce_no_syscall);
    }

    #[test]
    fn test_warm_path_config() {
        let config = WarmPathConfig::new();
        assert_eq!(config.max_ticks, 500_000);
        assert_eq!(config.max_memory_bytes, 1_048_576);

        let relaxed = WarmPathConfig::relaxed();
        assert!(relaxed.max_ticks > config.max_ticks);
        assert!(relaxed.max_memory_bytes > config.max_memory_bytes);
    }

    #[test]
    fn test_cold_path_config() {
        let config = ColdPathConfig::new();
        assert_eq!(config.timeout_ms, 30_000);

        let custom = ColdPathConfig::with_timeout(60_000);
        assert_eq!(custom.timeout_ms, 60_000);
    }

    fn heavy_work() -> u64 {
        let mut acc = 0u64;
        for i in 0..2_000_000u64 {
            acc = std::hint::black_box(acc.wrapping_add(i));
        }
        acc
    }

    #[test]
    fn test_hot_path_budget_exceeded_is_typed_error() {
        let test = HotPathTest::new(HotPathConfig { max_ticks: 0, ..HotPathConfig::relaxed() });
        match test.run(heavy_work) {
            Err(ThermalTestError::TickBudgetExceeded { actual, budget }) => {
                assert_eq!(budget, 0);
                assert!(actual > 0, "measured ticks must be positive");
            }
            Err(other) => panic!("wrong error variant: {other}"),
            Ok((_, ticks)) => panic!("zero budget must reject heavy work, got {ticks} ticks"),
        }
    }

    #[test]
    fn test_warm_path_budget_exceeded_is_typed_error() {
        let test = WarmPathTest::new(WarmPathConfig { max_ticks: 0, ..WarmPathConfig::relaxed() });
        let err = test.run(heavy_work).err();
        assert!(matches!(err, Some(ThermalTestError::TickBudgetExceeded { budget: 0, .. })));
    }

    #[test]
    fn test_warm_path_generous_budget_returns_value_and_ticks() {
        let test =
            WarmPathTest::new(WarmPathConfig { max_ticks: u64::MAX, ..WarmPathConfig::relaxed() });
        let (value, ticks) = test.run_assert(heavy_work);
        assert_eq!(value, (0..2_000_000u64).sum::<u64>());
        assert!(ticks > 0);
    }

    #[test]
    #[should_panic(expected = "Hot path test failed")]
    fn test_hot_path_run_assert_panics_on_violation() {
        let test = HotPathTest::new(HotPathConfig { max_ticks: 0, ..HotPathConfig::relaxed() });
        let _ = test.run_assert(heavy_work);
    }

    #[test]
    #[should_panic(expected = "Warm path test failed")]
    fn test_warm_path_run_assert_panics_on_violation() {
        let test = WarmPathTest::new(WarmPathConfig { max_ticks: 0, ..WarmPathConfig::relaxed() });
        let _ = test.run_assert(heavy_work);
    }

    #[test]
    fn test_cold_path_timeout_round_trips_and_never_rejects() {
        let test = ColdPathTest::new(ColdPathConfig::with_timeout(123));
        assert_eq!(test.timeout_ms(), 123);
        let (value, ticks) = test.run(heavy_work);
        assert_eq!(value, (0..2_000_000u64).sum::<u64>());
        assert!(ticks > 0);
    }

    #[test]
    fn test_thermal_test_error_display() {
        let errors = vec![
            ThermalTestError::HotPathViolation("test".to_string()),
            ThermalTestError::WarmPathViolation("test".to_string()),
            ThermalTestError::AllocationDetected(1024),
            ThermalTestError::SyscallDetected("read".to_string()),
            ThermalTestError::TickBudgetExceeded { actual: 10, budget: 8 },
            ThermalTestError::MemoryBudgetExceeded { actual: 2048, budget: 1024 },
        ];

        for error in errors {
            let display = format!("{error}");
            assert!(!display.is_empty(), "Error should have display message");
        }
    }
}
