# OCEL 2.0 Generation in Chicago TDD Tools

`chicago-tdd-tools` can transform test execution into an OCEL-shaped internal log once a collector is registered. The raw serde `Serialize` output of `OcelLog` is NOT spec-conformant OCEL 2.0 JSON (`src/observability/ocel/types.rs:78` audit note: `ocel:version` nests inside the renamed `ocel:global-log` map and event fields carry no `ocel:` renames). Use the export writer (`src/observability/ocel/export.rs`, see Log Sealing) for spec-shaped JSON.

## The Core Insight

A test run **is** an OCEL 2.0 event log:
- **Test activities** (Started, Completed, Setup) are OCEL events.
- **Fixtures, artifacts, schemas, and receipts** are OCEL objects.
- **Governance signals** (Diagnostics) are provenance-bearing events.

## Collector Registration Required

Enabling the `ocel-generation` feature alone wires nothing. Collection requires one explicit registration call (`register_sink(Box::new(OcelCollector::new(...)))`); after that, test code itself needs no further changes.

## Features

### 1. Automatic Event Emission
Every macro execution (the governance `Diagnostic` emission path (`emit_diagnostic`), etc.) produces OCEL events as a side effect. These events relate multiple objects (e.g., an Artifact and its governing Schema) simultaneously.

### 2. Evidence Lifecycle
Events are admitted through the `wasm4pm-compat` Evidence lifecycle, ensuring that the generated log is valid and has proper provenance.

### 3. Log Sealing
At the end of a run, the log is sealed with a BLAKE3 digest and is held in memory as `Evidence<OcelLog, Receipted, TestSuiteWitness>`.

#### JSON Export

`src/observability/ocel/export.rs` (feature `ocel-ingest-json`) serializes an `OcelLog`:

- `to_ocel2_json(&OcelLog) -> Result<serde_json::Value, OcelExportError>` builds the document.
- `write_ocel2_json_file(&Path, &OcelLog) -> Result<(), OcelExportError>` writes it pretty-printed
  via a same-directory temp file, fsync, then rename; on failure the temp file is removed and any
  existing target is untouched.
- The document carries both projections: the OCEL 2.0 spec arrays (`objectTypes`, `eventTypes`,
  `objects`, `events` with `id`/`type`/`time`/`attributes`/`relationships`) and the `ocel:*` keys
  (`ocel:version`, `ocel:objects`, `ocel:events`) that `import_json.rs` reads, so
  `import_ocel_json(export)` reconstructs the log.
- Output is deterministic: events ordered by `(time, id)`, attributes and types by name.
- Errors: `OcelExportError::Serialize` and `OcelExportError::Io`.

### 4. Self-Teaching Loop
When `ocel-generation-discovery` is enabled, runs can be graduated for discovery (`graduate_for_discovery` mints a `GraduationCandidate`; a write-only `ProcessModelStore` holds candidate models; currently exercised from tests, no production call site). Model inference and the replay path are NOT yet wired — conformance today is enforced explicitly via `ConformanceSession` replay against an authored model.

## Configuration

Enable the feature in your `Cargo.toml`:

```toml
[dev-dependencies]
chicago-tdd-tools = { version = "26.6.12", features = ["ocel-generation"] } # 26.6.12 is the minimum; the workspace itself uses 26.11.30
```

---
*chicago-tdd-tools Observability Documentation*
