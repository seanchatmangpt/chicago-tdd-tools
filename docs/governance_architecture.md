# Agent Governance Architecture

This document describes the design and flow of the agent governance sub-system in Chicago TDD Tools, and how diagnostics are routed through the global channel to sinks.

**Implementation status (verified against `src/core/governance/channel.rs` and `src/core/governance/`):**
- IMPLEMENTED: `register_sink`, `emit_diagnostic` (pushes to the queue while the channel is open), `close_channel` (drains the queue, builds `RunSummary`, calls each sink's `emit`/`close`), `register_domain`, `set_run_id`.
- NOT IMPLEMENTED: compile-time enforcement. The only `macro_rules!` in `src/core/governance/` is `source_location` (`mod.rs:729`); no governance macro calls `compile_error!` or `panic!`.
- NOT IMPLEMENTED: sector-stack validation and merge strategies in the channel. `register_sector_stack` stores the stack and strategy in channel state (`channel.rs:131-135`), but nothing reads `sector_stacks` or `merge_strategy`; `validate_artifact` is never called from `channel.rs`.
- NOT IMPLEMENTED: queue capacity. `set_channel_capacity` writes `state.capacity`, which nothing reads.

## 1. Governance Loop Architecture

The governance loop is the intended design for verifying that artifacts conform to laws. Two phases are drawn below; see the implementation status above for which exist:
1. **Compile-Time Static Verification** (NOT IMPLEMENTED): intended to scan token streams for forbidden constructs via governance macros.
2. **Runtime Execution Verification** (PARTIAL): sector stacks and merge strategies are registered but not consulted by the channel (NOT IMPLEMENTED); only diagnostic queueing and sink delivery run.

```mermaid
graph TD
    %% Nodes
    DeveloperCode["Developer / Agent Code"]
    
    %% Compile-Time Path
    subgraph Compile-Time ["Compile-Time Enforcement"]
        Macros["NOT IMPLEMENTED: governance macros<br>(no compile-time enforcement exists)"]
        CompileError["NOT IMPLEMENTED: compile_error! / panic!"]
    end

    %% Runtime Path
    subgraph Runtime ["Runtime Verification Loop"]
        ArtifactAdmission["Artifact Verification / Admission"]
        ValidateArtifact["validate_artifact()<br>(trait method; not called by the channel)"]
        SectorStacks["Sector Stacks<br>(registered, never consulted by channel)"]
        MergeStrategy["Merge Strategy<br>(stored, never applied by channel)"]
        VerdictResult["NOT IMPLEMENTED in channel:<br>aggregate verdict & conflict detection"]
    end

    %% Global State & Output
    Channel["Global Channel State<br>(sinks, queue, domain, run_id)"]

    %% Connections
    DeveloperCode -->|1. Macros Guard Code| Macros
    Macros -->|Bypass/Empty Violation| CompileError

    DeveloperCode -->|2. Artifact Lifecycle| ArtifactAdmission
    ArtifactAdmission -->|Validate| ValidateArtifact
    ValidateArtifact -->|Query| SectorStacks
    SectorStacks -->|Verdicts| MergeStrategy
    MergeStrategy -->|Aggregate Result| VerdictResult
    VerdictResult -->|Emit Diagnostic| Channel
```

## 2. Diagnostic Data Flow

Diagnostics are generated from macro assertion failures or schema validation conflicts. They are emitted to the global diagnostics channel which queues them under a mutex; sinks receive diagnostics only at `close_channel()` (`emit_diagnostic` does not call sinks). The capacity knob is write-only — no enforcement exists.

```mermaid
graph LR
    %% Data Sources
    subgraph Violations ["Violation Triggers"]
        MacroFail["Macro Assertion Failure<br>(Drift, Substrate, Bypass, etc.)"]
        RuntimeValidation["validate_artifact Failure / Conflict"]
    end

    %% Channel
    subgraph ChannelSync ["Global Diagnostics Channel"]
        EmitDiag["emit_diagnostic(Diagnostic)"]
        Queue["Global Queue<br>(unbounded; capacity knob is write-only)"]
        CloseChan["close_channel()"]
        RunSummary["Compile RunSummary<br>(andon_count, p_admitted, etc.)"]
    end

    %% Sinks
    subgraph Sinks ["Diagnostic Sinks"]
        CustomSinks["Registered DiagnosticSinks<br>(Loggers, Metrics, etc.)"]
    end

    %% Flow
    MacroFail -->|Emit Diagnostic| EmitDiag
    RuntimeValidation -->|Emit Diagnostic| EmitDiag

    EmitDiag -->|queue push while channel open, no capacity check| Queue

    Queue -->|On Close| CloseChan
    CloseChan -->|Summarize| RunSummary
    CloseChan -->|Drain to Sinks| CustomSinks
```
