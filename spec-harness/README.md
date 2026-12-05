# Chatman Spec Harness

A spec harness implementing **Phase 1 of the Swarm Plan** for the Chatman Equation formalization.

## 🎯 Purpose

The spec harness maps registered theorems to executable tests for the Chatman Equation as documented in the LaTeX specification (`docs/latex/`). The registry holds 17 entries; the LaTeX has 6 theorem environments (audit finding, UNVERIFIED by re-count), so registry coverage is not LaTeX coverage.

## 📊 Current Status

Standing: UNVERIFIED (counts below are from source reading, not a test run)

```
Registry entries:      17 (ch2: 6, ch3: 6, ch7: 5)
LaTeX theorem envs:    6 (audit finding)
YAWL patterns tested:  1-5 of the framework's 43
Snapshot tests:        none
```

## 📁 Structure

```
spec-harness/
├── Cargo.toml                 # Crate configuration
├── README.md                  # This file
├── THEOREM_MAPPING.md         # Detailed theorem-to-test mapping
└── src/
    ├── lib.rs                 # Main library with theorem registry
    ├── receipt.rs             # Spec conformance receipt generation
    ├── chapter02.rs           # Core Testing Primitives (6 theorems, 6 tests)
    ├── chapter03.rs           # Type-Level Safety (7 tests)
    └── chapter07.rs           # Chatman Equation Realization (5 theorems)
```

## 🧪 Test Breakdown

### Chapter 2: Core Testing Primitives
- ✅ Thm-2.1: Determinism of Test Execution
- ✅ Thm-2.2: Idempotence of Test State
- ✅ Thm-2.3: Type Preservation Through Lifecycle
- ✅ Thm-2.4: Boundedness of Test Execution
- ✅ Thm-2.5: Fixture Invariant Preservation
- ✅ Thm-2.6: Builder Pattern Type Safety

### Chapter 3: Type-Level Safety (7 tests)
- ✅ `test_knowledge_hook_atomicity`
- ✅ `test_yawl_pattern_1_sequence`
- ✅ `test_yawl_pattern_2_parallel_split`
- ✅ `test_yawl_pattern_3_synchronization`
- ✅ `test_yawl_pattern_4_exclusive_choice`
- ✅ `test_yawl_pattern_5_simple_merge`
- ✅ `test_registry_properties_proptest`

### Chapter 7: Realizing the Chatman Equation
- ✅ Thm-7.1: Property of Determinism
- ✅ Thm-7.2: Property of Idempotence
- ✅ Thm-7.3: Property of Type Preservation
- ✅ Thm-7.4: Property of Boundedness
- ✅ Thm-7.5: Chatman Equation Integration

## 🚀 Quick Start

### Run all spec tests

`spec-harness` is excluded from the workspace (workspace `Cargo.toml` `exclude`), so build it
via its own manifest:

```bash
cargo test --manifest-path spec-harness/Cargo.toml --lib
# or via just:
just spec
```

### Run tests for a specific chapter

```bash
# Chapter 2
cargo test --manifest-path spec-harness/Cargo.toml --lib chapter02::

# Chapter 3
cargo test --manifest-path spec-harness/Cargo.toml --lib chapter03::

# Chapter 7
cargo test --manifest-path spec-harness/Cargo.toml --lib chapter07::
```

### View theorem mapping

See `THEOREM_MAPPING.md` for the complete mapping between LaTeX theorems and Rust tests.

## 📋 Core Components

### SpecConformanceReceipt

Receipt built from real `cargo test` output (SHA-256 merkle root, not signed):

```bash
cargo test --manifest-path spec-harness/Cargo.toml --lib 2>&1 \
  | cargo run --manifest-path spec-harness/Cargo.toml --bin generate_receipt
```

`generate_receipt` refuses on empty stdin or when a registered theorem has no
`ok`/`FAILED` line, and exits nonzero if any theorem failed. Fields:
`spec_version`, `spec_git_hash`, `timestamp`, `test_suite_version`,
`total_theorems`, `theorems_tested`, `pass_count`, `fail_count`, `coverage`,
`merkle_root`.

### TheoremRegistry

Complete registry of all theorems:

```rust
let registry = TheoremRegistry::new();
println!("Total theorems: {}", registry.total_theorems());  // 17
```

## 🔧 Key Features

- **Registry coverage** - every registry entry has a test (not every LaTeX theorem)
- **Test-derived receipts** - pass/fail comes from libtest output, never hardcoded
- **Merkle root** - a failing theorem changes the root (unit-tested)

## 📚 Documentation

- **THEOREM_MAPPING.md** - Complete theorem-to-test mapping with line references
- **LaTeX Spec** - See `docs/latex/` for the formal specification
- **Framework Guide** - See `docs/latex/README.md` for framework overview

## 🎓 What Each Test Validates

### Determinism Tests (Thm-2.1, Thm-7.1)
Prove that identical inputs always produce identical outputs:
```
Input(a, b) → Run 1 → Output X
Input(a, b) → Run 2 → Output X  ✓ (Identical)
Input(a, b) → Run 3 → Output X  ✓ (Identical)
```

### Idempotence Tests (Thm-2.2, Thm-7.2)
Prove that running twice = running once:
```
State S → test() → Result R
State S → test() → test() → Result R  ✓ (Idempotent)
```

### Type Preservation Tests (Thm-2.3, Thm-7.3)
Prove types are maintained through the lifecycle:
```
Input: T → Fixture: T → Output: T'
Type system ensures T' is deterministically derived from T
```

### Boundedness Tests (Thm-2.4, Thm-7.4)
Prove execution time is measurable and bounded:
```
Time(test(fixture, data)) ≤ T_max
No unbounded loops, no external I/O, no undefined waits
```

## 🔗 Related Files

- **docs/latex/** - Complete LaTeX formalization of the Chatman Equation
- **src/** - chicago-tdd-tools framework implementation

## 📈 Metrics

| Metric | Value | Target |
|--------|-------|--------|
| Registry entries with a test | 17/17 (source reading) | - |
| LaTeX theorem environments | 6 (audit finding) | - |
| Test run result | UNVERIFIED | - |

## 🔄 Testing Loop

1. **Spec Definition** - Theorem defined in LaTeX
2. **Test Implementation** - Corresponding test in Rust
3. **Test Execution** - Run with `cargo test`
4. **Receipt Generation** - Cryptographic proof of compliance
5. **CI Gate** - Refuse when a registered theorem lacks a passing result

## 🚧 Next Steps

**Phase 2** (Weeks 3-4): Build RDF Ontology and ggen templates
- Create `chatman-equation.ttl` with operator definitions
- Implement ggen templates for code generation
- Auto-generate operator registry

**Phase 3** (Week 5): Paper as Self-Hosting Instance
- Represent paper as RDF instance
- Auto-regenerate LaTeX from ontology
- CI pipeline for paper rebuilds

**Phase 4** (Weeks 6-8): Sector Stacks
- Academic publishing workflow validation
- Enterprise claims processing validation
- Multi-sector proof of correctness

**Phase 5** (Week 9): Swarm Protocol
- Task receipt system
- Knowledge hooks for swarm coordination
- Public task ledger

**Phase 6** (Week 10): Validation & Release
- End-to-end validation
- Signed certification
- External audit procedures

## 📚 Learning Resources

1. Start with **Chapter 1** (`docs/latex/chapters/01-framework-overview.tex`)
   - Understand the framework's design philosophy

2. Read **Chapter 3** (`docs/latex/chapters/03-type-level-safety.tex`)
   - Learn how type system enforces correctness

3. Study **Chapter 7** (`docs/latex/chapters/07-chatman-equation-realization.tex`)
   - See how properties are proven

4. Review **THEOREM_MAPPING.md** (this directory)
   - Map theorems to tests

## 🤝 Contributing

To add tests for new theorems:

1. Add theorem metadata to appropriate `chapter*.rs` module
2. Implement test function
3. Run `cargo test --lib` to verify
4. Update `THEOREM_MAPPING.md`
5. Submit PR with theorem validation

## 📞 Support

Questions about the spec harness?
- See `THEOREM_MAPPING.md` for theorem-to-test mapping
- Check `docs/latex/` for formal specification
- Review individual test comments for implementation details

## 📝 License

MIT - Same as chicago-tdd-tools

---

**Phase 1 Completion**: November 16, 2025
**Harness Version**: 1.0.0
**Spec Version**: ChatmanEquation-1.0
**Status**: UNVERIFIED (17 registry entries; run the tests to establish pass counts)
