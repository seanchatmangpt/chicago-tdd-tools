//! Performance benchmarks for validation guards.
//!
//! Benchmarks the real guard operations: `GuardValidator` run/batch validation over
//! slices, the length/size checks, and `ValidatedRun`/`ValidatedBatch` construction.
//! Inputs and results pass through `black_box` so the optimizer cannot elide the work.
// JUSTIFICATION: bench targets are not public API; per-item docs add no value.
#![allow(missing_docs)]
// JUSTIFICATION: dependency-graph duplicates are outside this bench's control.
#![allow(clippy::multiple_crate_versions)]

use chicago_tdd_tools::validation::guards::{GuardValidator, ValidatedBatch, ValidatedRun};
use criterion::{criterion_group, criterion_main, Criterion};
use std::hint::black_box;

fn benchmark_guard_validator_creation(c: &mut Criterion) {
    c.bench_function("guard_validator_creation", |b| {
        b.iter(|| black_box(GuardValidator::new()));
    });
}

fn benchmark_guard_validator_validate_run(c: &mut Criterion) {
    let validator = GuardValidator::new();
    let data = vec![1u8, 2, 3, 4, 5];
    c.bench_function("guard_validator_validate_run", |b| {
        b.iter(|| black_box(validator.validate_run(black_box(&data))));
    });
}

fn benchmark_guard_validator_validate_batch(c: &mut Criterion) {
    let validator = GuardValidator::new();
    let data = vec![0u8; 500];
    c.bench_function("guard_validator_validate_batch_500", |b| {
        b.iter(|| black_box(validator.validate_batch(black_box(&data))));
    });
}

fn benchmark_guard_validator_len_checks(c: &mut Criterion) {
    let validator = GuardValidator::new();
    c.bench_function("guard_validator_validate_len_batch_of_1000", |b| {
        b.iter(|| {
            for n in 0..1000usize {
                black_box(validator.validate_run_len(black_box(n % 9)).is_ok());
                black_box(validator.validate_batch_size(black_box(n % 1001)).is_ok());
            }
        });
    });
}

fn benchmark_guard_validator_rejects(c: &mut Criterion) {
    let validator = GuardValidator::new();
    let too_long = vec![0u8; 64];
    c.bench_function("guard_validator_validate_run_rejected", |b| {
        b.iter(|| black_box(validator.validate_run(black_box(&too_long))));
    });
}

fn benchmark_validated_batch_creation(c: &mut Criterion) {
    c.bench_function("validated_batch_creation", |b| {
        b.iter(|| {
            let data = black_box(vec![0u8; 500]);
            black_box(ValidatedBatch::<500>::new(data))
        });
    });
}

fn benchmark_validated_run_creation(c: &mut Criterion) {
    c.bench_function("validated_run_creation", |b| {
        b.iter(|| {
            let data = black_box(vec![0u8; 5]);
            black_box(ValidatedRun::<5>::new(data))
        });
    });
}

criterion_group!(
    benches,
    benchmark_guard_validator_creation,
    benchmark_guard_validator_validate_run,
    benchmark_guard_validator_validate_batch,
    benchmark_guard_validator_len_checks,
    benchmark_guard_validator_rejects,
    benchmark_validated_batch_creation,
    benchmark_validated_run_creation
);
criterion_main!(benches);
