//! Performance benchmarks for mutation testing.
//!
//! Benchmarks the real `MutationTester` operations: `apply_mutation` for each operator
//! family, batches of N mutations, and `test_mutation_detection`. Inputs and results
//! pass through `black_box` so the optimizer cannot elide the work.
// JUSTIFICATION: bench targets are not public API; per-item docs add no value.
#![allow(missing_docs)]
// JUSTIFICATION: dependency-graph duplicates are outside this bench's control.
#![allow(clippy::multiple_crate_versions)]

use chicago_tdd_tools::testing::mutation::{CaseMode, MutationOperator, MutationTester};
use criterion::{criterion_group, criterion_main, Criterion};
use std::collections::HashMap;
use std::hint::black_box;

fn sample_map(n: usize) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for i in 0..n {
        map.insert(format!("key_{i}"), format!("value_{i}"));
    }
    map.insert("flag".to_string(), "true".to_string());
    map.insert("count".to_string(), "41".to_string());
    map
}

fn benchmark_mutation_operator_creation(c: &mut Criterion) {
    c.bench_function("create_mutation_operator", |b| {
        b.iter(|| {
            black_box(MutationOperator::AddKey(
                black_box("key".to_string()),
                black_box("value".to_string()),
            ))
        });
    });
}

fn benchmark_mutation_tester_creation(c: &mut Criterion) {
    c.bench_function("create_mutation_tester", |b| {
        b.iter(|| black_box(MutationTester::new(black_box(sample_map(1)))));
    });
}

fn benchmark_apply_mutations(c: &mut Criterion) {
    c.bench_function("apply_10_mutations", |b| {
        b.iter(|| {
            let mut tester = MutationTester::new(black_box(sample_map(1)));
            for i in 0..10 {
                let op = MutationOperator::AddKey(format!("key_new_{i}"), "val".to_string());
                black_box(tester.apply_mutation(black_box(op)));
            }
        });
    });
}

fn benchmark_apply_mutation_operators(c: &mut Criterion) {
    let mut tester = MutationTester::new(sample_map(50));
    c.bench_function("apply_each_operator_50_keys", |b| {
        b.iter(|| {
            let ops = [
                MutationOperator::RemoveKey("key_1".to_string()),
                MutationOperator::ChangeValue("key_2".to_string(), "changed".to_string()),
                MutationOperator::SwapValues("key_3".to_string(), "key_4".to_string()),
                MutationOperator::ToggleBoolean("flag".to_string()),
                MutationOperator::NumericDelta("count".to_string(), 1),
                MutationOperator::StringCase("key_5".to_string(), CaseMode::Upper),
            ];
            for op in ops {
                black_box(tester.apply_mutation(black_box(op)));
            }
        });
    });
}

fn benchmark_mutation_detection(c: &mut Criterion) {
    c.bench_function("test_mutation_detection_10_mutations", |b| {
        b.iter(|| {
            let mut tester = MutationTester::new(sample_map(10));
            for i in 0..10 {
                black_box(tester.apply_mutation(MutationOperator::RemoveKey(format!("key_{i}"))));
            }
            // Test fn asserts the original shape; every mutation removes a key, so all are caught.
            black_box(tester.test_mutation_detection(|m| m.len() == 12));
        });
    });
}

criterion_group!(
    benches,
    benchmark_mutation_operator_creation,
    benchmark_mutation_tester_creation,
    benchmark_apply_mutations,
    benchmark_apply_mutation_operators,
    benchmark_mutation_detection
);
criterion_main!(benches);
