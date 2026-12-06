#![cfg(feature = "rig-compiler")]
//! Pure-Rust deterministic WebAssembly 1.0 guest parser, stack interpreter, and SUT kernels.
//!
//! Provides:
//! - [`WasmModule`]: zero-import WebAssembly 1.0 binary parser and structural validator;
//! - [`WasmGuestSutKernel`]: deterministic [`ExternalSutKernel`] adapter executing
//!   WASM control-law bytecode with instruction fuel metering (WCET proxy) and
//!   linear-memory page tracking (`pages * 65_536` bytes for RSS);
//! - [`aerospace_reference_wasm`] and [`naval_reference_wasm`]: self-contained
//!   WASM 1.0 reference binaries implementing the `ctdd_sut_step` ABI with real
//!   comparison opcodes caught live by [`crate::rig_compiler::graphlaw::GraphLawMonitor`]
//!   when mutated by [`crate::rig_compiler::saboteur::mutate_wasm_opcodes`];
//! - [`compile_sut_dir_readonly`]: non-interfering `wasm32-unknown-unknown`
//!   compiler driver writing build artifacts only to an ephemeral `TempDir`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::rig_compiler::copper_bird::POISON_SENTINEL;
use crate::rig_compiler::digital_twin::{ActuatorOutput, BusFault, BusFrame, ExternalSutKernel};
use crate::rig_compiler::error::RigError;
use crate::rig_compiler::manifest::{
    FailClosedAction, TargetProfile, SIG_AOA_DEG, SIG_COOLANT_PRESSURE_BAR, SIG_CORE_TEMP_C,
    SIG_LOAD_FACTOR_G, SIG_NEUTRON_FLUX_PCT, SIG_PITCH_CMD_DEG,
};
use crate::rig_compiler::patrol::{NvmeTornWriteBlock, BLOCK_BYTES, BLOCK_WORDS};

/// WebAssembly 1.0 linear memory page size in bytes (`64 KiB`).
pub const WASM_PAGE_BYTES: u64 = 65_536;

/// Hard upper bound on linear memory pages (`64 MiB`) enforced on guest modules.
const MAX_WASM_PAGES: u32 = 1_024;

/// Hard upper bound on indirect call table entries enforced on guest modules.
const MAX_WASM_TABLE_LEN: u32 = 65_536;

/// Hard upper bound on nested function calls inside the deterministic interpreter.
const MAX_CALL_DEPTH: usize = 64;

/// Hard upper bound on total declared locals per function body. Hostile
/// `local` run counts must never force unbounded host allocation during
/// decoding (`u32::MAX` run counts otherwise allocate ~16 GiB of `ValType`).
const MAX_FUNCTION_LOCALS: usize = 65_536;

/// Default fuel budget used when validating freshly compiled external `.wasm` SUTs.
const DEFAULT_VALIDATION_FUEL_BUDGET: u64 = 100_000;

/// Minimum non-zero linear-memory offset for ABI v2 output scratch buffers.
const ABI_V2_MIN_OUT_OFFSET: usize = 0x100;

/// Byte width of the ABI v2 output scratch region (`3 * f64 + 8B presence canary`).
const ABI_V2_OUT_BYTES: usize = 32;

/// Byte width of the legacy ABI v1 output scratch region (`3 * f64`).
const ABI_V1_OUT_BYTES: usize = 24;

/// Legacy Naval NVM sector offset (`mem[32..36]` stores `scram_latched`).
const LEGACY_NAVAL_NVM_OFFSET: usize = 32;

/// Default NVM sector offset for legacy Aerospace/Custom guests.
const LEGACY_DEFAULT_NVM_OFFSET: usize = 64;

/// WASM value types supported by the deterministic MVP 1.0 interpreter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ValType {
    /// 32-bit integer (`0x7F`).
    I32,
    /// 64-bit integer (`0x7E`).
    I64,
    /// 32-bit IEEE-754 float (`0x7D`).
    F32,
    /// 64-bit IEEE-754 float (`0x7C`).
    F64,
}

impl ValType {
    fn from_byte(byte: u8) -> Result<Self, RigError> {
        match byte {
            0x7F => Ok(Self::I32),
            0x7E => Ok(Self::I64),
            0x7D => Ok(Self::F32),
            0x7C => Ok(Self::F64),
            other => Err(RigError::WasmBinaryInvalid(format!(
                "unsupported WASM value type byte `0x{other:02X}`"
            ))),
        }
    }

    const fn default_value(self) -> WasmValue {
        match self {
            Self::I32 => WasmValue::I32(0),
            Self::I64 => WasmValue::I64(0),
            Self::F32 => WasmValue::F32(0.0),
            Self::F64 => WasmValue::F64(0.0),
        }
    }
}

/// Runtime value stored on the WASM operand stack, in locals, or in globals.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum WasmValue {
    /// 32-bit integer value.
    I32(i32),
    /// 64-bit integer value.
    I64(i64),
    /// 32-bit IEEE-754 floating-point value.
    F32(f32),
    /// 64-bit IEEE-754 floating-point value.
    F64(f64),
}

impl WasmValue {
    /// Returns the static [`ValType`] of this runtime value.
    #[must_use]
    pub const fn val_type(self) -> ValType {
        match self {
            Self::I32(_) => ValType::I32,
            Self::I64(_) => ValType::I64,
            Self::F32(_) => ValType::F32,
            Self::F64(_) => ValType::F64,
        }
    }

    /// Extracts an `i32` value if this value is [`WasmValue::I32`].
    #[must_use]
    pub const fn as_i32(self) -> Option<i32> {
        match self {
            Self::I32(val) => Some(val),
            Self::I64(_) | Self::F32(_) | Self::F64(_) => None,
        }
    }

    /// Extracts an `i64` value if this value is [`WasmValue::I64`].
    #[must_use]
    pub const fn as_i64(self) -> Option<i64> {
        match self {
            Self::I64(val) => Some(val),
            Self::I32(_) | Self::F32(_) | Self::F64(_) => None,
        }
    }

    /// Extracts an `f32` value if this value is [`WasmValue::F32`].
    #[must_use]
    pub const fn as_f32(self) -> Option<f32> {
        match self {
            Self::F32(val) => Some(val),
            Self::I32(_) | Self::I64(_) | Self::F64(_) => None,
        }
    }

    /// Extracts an `f64` value if this value is [`WasmValue::F64`].
    #[must_use]
    pub const fn as_f64(self) -> Option<f64> {
        match self {
            Self::F64(val) => Some(val),
            Self::I32(_) | Self::I64(_) | Self::F32(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FuncType {
    params: Vec<ValType>,
    results: Vec<ValType>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExportKind {
    Func,
    Table,
    Memory,
    Global,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ExportEntry {
    name: String,
    kind: ExportKind,
    index: u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct GlobalEntry {
    val_type: ValType,
    mutable: bool,
    init: WasmValue,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DataSegment {
    offset: u32,
    bytes: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TableEntry {
    min: u32,
    max: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ElementSegment {
    offset: u32,
    func_indices: Vec<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MemArg {
    offset: u32,
}

#[derive(Debug, Clone, PartialEq)]
enum Instr {
    Unreachable,
    Nop,
    Block { arity: usize, end_pc: usize },
    Loop { param_arity: usize, end_pc: usize },
    If { arity: usize, else_pc: Option<usize>, end_pc: usize },
    Else,
    End,
    Br(u32),
    BrIf(u32),
    BrTable { targets: Vec<u32>, default_target: u32 },
    Return,
    Call(u32),
    CallIndirect { type_idx: u32 },
    Drop,
    Select,
    LocalGet(u32),
    LocalSet(u32),
    LocalTee(u32),
    GlobalGet(u32),
    GlobalSet(u32),
    I32Load(MemArg),
    I64Load(MemArg),
    F32Load(MemArg),
    F64Load(MemArg),
    I32Load8S(MemArg),
    I32Load8U(MemArg),
    I32Load16S(MemArg),
    I32Load16U(MemArg),
    I64Load8S(MemArg),
    I64Load8U(MemArg),
    I64Load16S(MemArg),
    I64Load16U(MemArg),
    I64Load32S(MemArg),
    I64Load32U(MemArg),
    I32Store(MemArg),
    I64Store(MemArg),
    F32Store(MemArg),
    F64Store(MemArg),
    I32Store8(MemArg),
    I32Store16(MemArg),
    I64Store8(MemArg),
    I64Store16(MemArg),
    I64Store32(MemArg),
    MemorySize,
    MemoryGrow,
    MemoryCopy,
    MemoryFill,
    I32Const(i32),
    I64Const(i64),
    F32Const(f32),
    F64Const(f64),
    I32Eqz,
    I32Eq,
    I32Ne,
    I32LtS,
    I32LtU,
    I32GtS,
    I32GtU,
    I32LeS,
    I32LeU,
    I32GeS,
    I32GeU,
    I64Eqz,
    I64Eq,
    I64Ne,
    I64LtS,
    I64LtU,
    I64GtS,
    I64GtU,
    I64LeS,
    I64LeU,
    I64GeS,
    I64GeU,
    F32Eq,
    F32Ne,
    F32Lt,
    F32Gt,
    F32Le,
    F32Ge,
    F64Eq,
    F64Ne,
    F64Lt,
    F64Gt,
    F64Le,
    F64Ge,
    I32Clz,
    I32Ctz,
    I32Popcnt,
    I32Add,
    I32Sub,
    I32Mul,
    I32DivS,
    I32DivU,
    I32RemS,
    I32RemU,
    I32And,
    I32Or,
    I32Xor,
    I32Shl,
    I32ShrS,
    I32ShrU,
    I32Rotl,
    I32Rotr,
    I64Clz,
    I64Ctz,
    I64Popcnt,
    I64Add,
    I64Sub,
    I64Mul,
    I64DivS,
    I64DivU,
    I64RemS,
    I64RemU,
    I64And,
    I64Or,
    I64Xor,
    I64Shl,
    I64ShrS,
    I64ShrU,
    I64Rotl,
    I64Rotr,
    F32Abs,
    F32Neg,
    F32Ceil,
    F32Floor,
    F32Trunc,
    F32Nearest,
    F32Sqrt,
    F32Add,
    F32Sub,
    F32Mul,
    F32Div,
    F32Min,
    F32Max,
    F32Copysign,
    F64Abs,
    F64Neg,
    F64Ceil,
    F64Floor,
    F64Trunc,
    F64Nearest,
    F64Sqrt,
    F64Add,
    F64Sub,
    F64Mul,
    F64Div,
    F64Min,
    F64Max,
    F64Copysign,
    I32WrapI64,
    I32TruncF32S,
    I32TruncF32U,
    I32TruncF64S,
    I32TruncF64U,
    I64ExtendI32S,
    I64ExtendI32U,
    I64TruncF32S,
    I64TruncF32U,
    I64TruncF64S,
    I64TruncF64U,
    F32ConvertI32S,
    F32ConvertI32U,
    F32ConvertI64S,
    F32ConvertI64U,
    F32DemoteF64,
    F64ConvertI32S,
    F64ConvertI32U,
    F64ConvertI64S,
    F64ConvertI64U,
    F64PromoteF32,
    I32ReinterpretF32,
    I64ReinterpretF64,
    F32ReinterpretI32,
    F64ReinterpretI64,
    I32Extend8S,
    I32Extend16S,
    I64Extend8S,
    I64Extend16S,
    I64Extend32S,
    I32TruncSatF32S,
    I32TruncSatF32U,
    I32TruncSatF64S,
    I32TruncSatF64U,
    I64TruncSatF32S,
    I64TruncSatF32U,
    I64TruncSatF64S,
    I64TruncSatF64U,
}

#[derive(Debug, Clone)]
struct FunctionBody {
    type_index: u32,
    locals: Vec<ValType>,
    code: Vec<Instr>,
}

/// Parsed, zero-import WebAssembly 1.0 module ready for deterministic execution.
#[derive(Debug, Clone)]
pub struct WasmModule {
    types: Vec<FuncType>,
    functions: Vec<FunctionBody>,
    tables: Vec<TableEntry>,
    element_segments: Vec<ElementSegment>,
    initial_pages: u32,
    max_pages: Option<u32>,
    globals: Vec<GlobalEntry>,
    exports: Vec<ExportEntry>,
    start_func: Option<u32>,
    data_segments: Vec<DataSegment>,
}

impl WasmModule {
    /// Parse and structurally validate a raw WebAssembly 1.0 binary module.
    ///
    /// # Errors
    ///
    /// Returns [`RigError::WasmBinaryInvalid`] if the magic header, section
    /// framing, LEB128 encodings, control-flow nesting, or instruction opcodes
    /// are malformed, or if the module declares external imports.
    pub fn parse(bytes: &[u8]) -> Result<Self, RigError> {
        if bytes.len() < 8 {
            return Err(RigError::WasmBinaryInvalid(
                "WASM binary shorter than 8-byte header".to_owned(),
            ));
        }
        if bytes.get(0..4) != Some(&[0x00, 0x61, 0x73, 0x6D]) {
            return Err(RigError::WasmBinaryInvalid("invalid WASM magic header".to_owned()));
        }
        if bytes.get(4..8) != Some(&[0x01, 0x00, 0x00, 0x00]) {
            return Err(RigError::WasmBinaryInvalid("unsupported WASM binary version".to_owned()));
        }

        let mut reader = ByteReader::new(bytes, 8);
        let mut parsed = ParsedSections::default();

        while !reader.is_eof() {
            let section_id = reader.read_u8("section id")?;
            let section_len = usize::try_from(reader.read_u32_leb("section length")?)
                .map_err(|_| RigError::WasmBinaryInvalid("section length overflow".to_owned()))?;
            let section_slice = reader.read_bytes(section_len, "section payload")?;
            parsed.parse_section(section_id, section_slice)?;
        }

        parsed.into_module()
    }

    /// Returns the names of all symbols exported by this module.
    #[must_use]
    pub fn export_names(&self) -> Vec<&str> {
        self.exports.iter().map(|entry| entry.name.as_str()).collect()
    }

    /// Returns `true` if the module exports a symbol named `name`.
    #[must_use]
    pub fn has_export(&self, name: &str) -> bool {
        self.exports.iter().any(|entry| entry.name == name)
    }

    /// Returns the declared initial linear-memory page count (`64 KiB` per page).
    #[must_use]
    pub const fn initial_memory_pages(&self) -> u32 {
        self.initial_pages
    }

    /// Returns the number of defined functions in this module.
    #[must_use]
    pub const fn function_count(&self) -> usize {
        self.functions.len()
    }

    fn find_exported_func(&self, name: &str) -> Option<u32> {
        self.exports
            .iter()
            .find(|entry| entry.kind == ExportKind::Func && entry.name == name)
            .map(|entry| entry.index)
    }

    fn func_signature(&self, func_idx: u32) -> Option<&FuncType> {
        let body = usize::try_from(func_idx).ok().and_then(|i| self.functions.get(i))?;
        usize::try_from(body.type_index).ok().and_then(|i| self.types.get(i))
    }
}

/// Deterministic WASM 1.0 runtime instance with fuel metering and page tracking.
#[derive(Debug, Clone)]
struct WasmInstance {
    module: WasmModule,
    memory: Vec<u8>,
    pages: u32,
    globals: Vec<WasmValue>,
    table: Vec<Option<u32>>,
    fuel_budget: u64,
    last_fuel_consumed: u64,
}

impl WasmInstance {
    fn instantiate(module: WasmModule, fuel_budget: u64) -> Result<Self, RigError> {
        let mut instance = Self {
            pages: module.initial_pages,
            memory: Vec::new(),
            globals: Vec::new(),
            table: Vec::new(),
            module,
            fuel_budget,
            last_fuel_consumed: 0,
        };
        instance.reset()?;
        Ok(instance)
    }

    fn apply_data_segments(&mut self) -> Result<(), RigError> {
        for seg in &self.module.data_segments {
            let start = usize::try_from(seg.offset).map_err(|_| {
                RigError::WasmBinaryInvalid("data segment offset overflow".to_owned())
            })?;
            let end = start.checked_add(seg.bytes.len()).ok_or_else(|| {
                RigError::WasmBinaryInvalid("data segment end offset overflow".to_owned())
            })?;
            let dst = self.memory.get_mut(start..end).ok_or_else(|| {
                RigError::WasmBinaryInvalid(
                    "active data segment exceeds initial WASM memory".to_owned(),
                )
            })?;
            dst.copy_from_slice(&seg.bytes);
        }
        Ok(())
    }

    fn init_tables(&mut self) -> Result<(), RigError> {
        let table_len = self
            .module
            .tables
            .first()
            .map_or(0_usize, |t| usize::try_from(t.min).unwrap_or(0));
        self.table = vec![None; table_len];
        for seg in &self.module.element_segments {
            let start = usize::try_from(seg.offset).map_err(|_| {
                RigError::WasmBinaryInvalid("element segment offset overflow".to_owned())
            })?;
            let end = start.checked_add(seg.func_indices.len()).ok_or_else(|| {
                RigError::WasmBinaryInvalid("element segment end offset overflow".to_owned())
            })?;
            let dst = self.table.get_mut(start..end).ok_or_else(|| {
                RigError::WasmBinaryInvalid("active element segment exceeds WASM table".to_owned())
            })?;
            for (slot, &func_idx) in dst.iter_mut().zip(seg.func_indices.iter()) {
                *slot = Some(func_idx);
            }
        }
        Ok(())
    }

    fn reset(&mut self) -> Result<(), RigError> {
        let byte_len = usize::try_from(u64::from(self.module.initial_pages) * WASM_PAGE_BYTES)
            .map_err(|_| RigError::WasmBinaryInvalid("WASM memory size overflow".to_owned()))?;
        self.memory = vec![0_u8; byte_len];
        self.pages = self.module.initial_pages;
        self.globals = self.module.globals.iter().map(|g| g.init).collect();
        self.last_fuel_consumed = 0;

        self.apply_data_segments()?;
        self.init_tables()?;

        if let Some(start_idx) = self.module.start_func {
            let _start_results = self.call_func(start_idx, &[])?;
        }
        Ok(())
    }

    /// Wipes all volatile linear memory and mutable globals across a cold-iron
    /// brownout while restoring static active data segments (`.rodata` / boot `.data`)
    /// and re-initializing indirect call tables.
    fn wipe_volatile_for_brownout(&mut self) -> Result<(), RigError> {
        self.memory.fill(0);
        for (slot, meta) in self.globals.iter_mut().zip(self.module.globals.iter()) {
            if meta.mutable {
                *slot = meta.init;
            }
        }
        self.apply_data_segments()?;
        self.init_tables()?;
        Ok(())
    }

    fn call_export(&mut self, name: &str, args: &[WasmValue]) -> Result<Vec<WasmValue>, RigError> {
        let func_idx = self.module.find_exported_func(name).ok_or_else(|| {
            RigError::WasmExecutionFault(format!("missing exported WASM function `{name}`"))
        })?;
        self.call_func(func_idx, args)
    }

    fn call_func(&mut self, func_idx: u32, args: &[WasmValue]) -> Result<Vec<WasmValue>, RigError> {
        let mut fuel_remaining = self.fuel_budget;
        let mut stack = args.to_vec();
        self.exec_func(func_idx, &mut stack, &mut fuel_remaining, 0)?;
        self.last_fuel_consumed = self.fuel_budget.saturating_sub(fuel_remaining);
        Ok(stack)
    }

    #[allow(
        clippy::too_many_lines,
        reason = "WASM structured control and interpreter dispatch loop."
    )]
    fn exec_func(
        &mut self,
        func_idx: u32,
        stack: &mut Vec<WasmValue>,
        fuel_remaining: &mut u64,
        depth: usize,
    ) -> Result<(), RigError> {
        if depth >= MAX_CALL_DEPTH {
            return Err(RigError::WasmExecutionFault(
                "WASM call depth exceeded deterministic limit".to_owned(),
            ));
        }

        let (param_types, result_arity, extra_locals, code_len) = {
            let idx = usize::try_from(func_idx).map_err(|_| {
                RigError::WasmExecutionFault("function index out of range".to_owned())
            })?;
            let body = self.module.functions.get(idx).ok_or_else(|| {
                RigError::WasmExecutionFault(format!("unknown function index `{func_idx}`"))
            })?;
            let tidx = usize::try_from(body.type_index)
                .map_err(|_| RigError::WasmExecutionFault("type index out of range".to_owned()))?;
            let sig =
                self.module.types.get(tidx).ok_or_else(|| {
                    RigError::WasmExecutionFault("unknown function type".to_owned())
                })?;
            (sig.params.clone(), sig.results.len(), body.locals.clone(), body.code.len())
        };

        if stack.len() < param_types.len() {
            return Err(RigError::WasmExecutionFault(
                "operand stack underflow calling WASM function".to_owned(),
            ));
        }

        let stack_base = stack.len() - param_types.len();
        let mut locals = Vec::with_capacity(param_types.len() + extra_locals.len());
        let popped_params: Vec<WasmValue> = stack.drain(stack_base..).collect();
        for (val, expected) in popped_params.into_iter().zip(param_types.iter().copied()) {
            if val.val_type() != expected {
                return Err(RigError::WasmExecutionFault(
                    "argument type mismatch calling WASM function".to_owned(),
                ));
            }
            locals.push(val);
        }
        for ty in extra_locals {
            locals.push(ty.default_value());
        }

        let mut control_stack: Vec<ControlFrame> = Vec::new();
        let mut pc: usize = 0;

        while pc < code_len {
            if *fuel_remaining == 0 {
                return Err(RigError::WasmExecutionFault(
                    "WASM instruction fuel budget exhausted".to_owned(),
                ));
            }
            *fuel_remaining -= 1;

            let instr = {
                let idx = usize::try_from(func_idx).map_err(|_| {
                    RigError::WasmExecutionFault("function index out of range".to_owned())
                })?;
                self.module
                    .functions
                    .get(idx)
                    .and_then(|f| f.code.get(pc))
                    .cloned()
                    .ok_or_else(|| {
                        RigError::WasmExecutionFault("program counter out of bounds".to_owned())
                    })?
            };

            match instr {
                Instr::Unreachable => {
                    return Err(RigError::WasmExecutionFault(
                        "WASM executed unreachable trap".to_owned(),
                    ));
                }
                Instr::Nop => pc += 1,
                Instr::Block { arity, end_pc } => {
                    control_stack.push(ControlFrame {
                        kind: ControlKind::Block,
                        start_pc: pc,
                        end_pc,
                        stack_height: stack.len(),
                        arity,
                    });
                    pc += 1;
                }
                Instr::Loop { param_arity, end_pc } => {
                    control_stack.push(ControlFrame {
                        kind: ControlKind::Loop,
                        start_pc: pc,
                        end_pc,
                        stack_height: stack.len(),
                        arity: param_arity,
                    });
                    pc += 1;
                }
                Instr::If { arity, else_pc, end_pc } => {
                    let cond = pop_i32(stack)?;
                    if cond != 0 {
                        control_stack.push(ControlFrame {
                            kind: ControlKind::If,
                            start_pc: pc,
                            end_pc,
                            stack_height: stack.len(),
                            arity,
                        });
                        pc += 1;
                    } else if let Some(epc) = else_pc {
                        control_stack.push(ControlFrame {
                            kind: ControlKind::If,
                            start_pc: pc,
                            end_pc,
                            stack_height: stack.len(),
                            arity,
                        });
                        pc = epc + 1;
                    } else {
                        pc = end_pc + 1;
                    }
                }
                Instr::Else => {
                    let top = control_stack.last().ok_or_else(|| {
                        RigError::WasmExecutionFault("unexpected else without active if".to_owned())
                    })?;
                    pc = top.end_pc;
                }
                Instr::End => {
                    if control_stack.pop().is_none() {
                        return finish_return(stack, stack_base, result_arity);
                    }
                    pc += 1;
                }
                Instr::Br(label) => {
                    let Some(next_pc) = branch_to_label(
                        label,
                        stack,
                        &mut control_stack,
                        stack_base,
                        result_arity,
                    )?
                    else {
                        return Ok(());
                    };
                    pc = next_pc;
                }
                Instr::BrIf(label) => {
                    let cond = pop_i32(stack)?;
                    if cond != 0 {
                        let Some(next_pc) = branch_to_label(
                            label,
                            stack,
                            &mut control_stack,
                            stack_base,
                            result_arity,
                        )?
                        else {
                            return Ok(());
                        };
                        pc = next_pc;
                    } else {
                        pc += 1;
                    }
                }
                Instr::BrTable { targets, default_target } => {
                    let selector = u32::from_le_bytes(pop_i32(stack)?.to_le_bytes());
                    let label = usize::try_from(selector)
                        .ok()
                        .and_then(|idx| targets.get(idx).copied())
                        .unwrap_or(default_target);
                    let Some(next_pc) = branch_to_label(
                        label,
                        stack,
                        &mut control_stack,
                        stack_base,
                        result_arity,
                    )?
                    else {
                        return Ok(());
                    };
                    pc = next_pc;
                }
                Instr::Return => {
                    return finish_return(stack, stack_base, result_arity);
                }
                Instr::Call(callee) => {
                    self.exec_func(callee, stack, fuel_remaining, depth + 1)?;
                    pc += 1;
                }
                Instr::CallIndirect { type_idx } => {
                    let elem_raw = to_u32(pop_i32(stack)?);
                    let elem_idx = usize::try_from(elem_raw).map_err(|_| {
                        RigError::WasmExecutionFault("call_indirect index overflow".to_owned())
                    })?;
                    let callee =
                        self.table.get(elem_idx).and_then(|entry| *entry).ok_or_else(|| {
                            RigError::WasmExecutionFault(format!(
                                "call_indirect undefined element `{elem_raw}`"
                            ))
                        })?;
                    let expected_sig = usize::try_from(type_idx)
                        .ok()
                        .and_then(|i| self.module.types.get(i))
                        .ok_or_else(|| {
                            RigError::WasmExecutionFault(
                                "call_indirect unknown expected type index".to_owned(),
                            )
                        })?;
                    let actual_sig = self.module.func_signature(callee).ok_or_else(|| {
                        RigError::WasmExecutionFault(
                            "call_indirect callee missing type signature".to_owned(),
                        )
                    })?;
                    if actual_sig != expected_sig {
                        return Err(RigError::WasmExecutionFault(
                            "call_indirect indirect call type signature mismatch".to_owned(),
                        ));
                    }
                    self.exec_func(callee, stack, fuel_remaining, depth + 1)?;
                    pc += 1;
                }
                Instr::Drop => {
                    if stack.pop().is_none() {
                        return Err(RigError::WasmExecutionFault(
                            "operand stack underflow on drop".to_owned(),
                        ));
                    }
                    pc += 1;
                }
                Instr::Select => {
                    let cond = pop_i32(stack)?;
                    let val2 = stack.pop().ok_or_else(|| {
                        RigError::WasmExecutionFault("stack underflow on select".to_owned())
                    })?;
                    let val1 = stack.pop().ok_or_else(|| {
                        RigError::WasmExecutionFault("stack underflow on select".to_owned())
                    })?;
                    stack.push(if cond != 0 { val1 } else { val2 });
                    pc += 1;
                }
                Instr::LocalGet(idx) => {
                    let val = usize::try_from(idx)
                        .ok()
                        .and_then(|i| locals.get(i).copied())
                        .ok_or_else(|| {
                            RigError::WasmExecutionFault("local.get index out of bounds".to_owned())
                        })?;
                    stack.push(val);
                    pc += 1;
                }
                Instr::LocalSet(idx) => {
                    let val = stack.pop().ok_or_else(|| {
                        RigError::WasmExecutionFault("stack underflow on local.set".to_owned())
                    })?;
                    let slot = usize::try_from(idx)
                        .ok()
                        .and_then(|i| locals.get_mut(i))
                        .ok_or_else(|| {
                            RigError::WasmExecutionFault("local.set index out of bounds".to_owned())
                        })?;
                    *slot = val;
                    pc += 1;
                }
                Instr::LocalTee(idx) => {
                    let val = stack.last().copied().ok_or_else(|| {
                        RigError::WasmExecutionFault("stack underflow on local.tee".to_owned())
                    })?;
                    let slot = usize::try_from(idx)
                        .ok()
                        .and_then(|i| locals.get_mut(i))
                        .ok_or_else(|| {
                            RigError::WasmExecutionFault("local.tee index out of bounds".to_owned())
                        })?;
                    *slot = val;
                    pc += 1;
                }
                Instr::GlobalGet(idx) => {
                    let val = usize::try_from(idx)
                        .ok()
                        .and_then(|i| self.globals.get(i).copied())
                        .ok_or_else(|| {
                            RigError::WasmExecutionFault(
                                "global.get index out of bounds".to_owned(),
                            )
                        })?;
                    stack.push(val);
                    pc += 1;
                }
                Instr::GlobalSet(idx) => {
                    let val = stack.pop().ok_or_else(|| {
                        RigError::WasmExecutionFault("stack underflow on global.set".to_owned())
                    })?;
                    let meta = usize::try_from(idx)
                        .ok()
                        .and_then(|i| self.module.globals.get(i))
                        .ok_or_else(|| {
                        RigError::WasmExecutionFault("global.set index out of bounds".to_owned())
                    })?;
                    if !meta.mutable {
                        return Err(RigError::WasmExecutionFault(
                            "cannot mutate immutable WASM global".to_owned(),
                        ));
                    }
                    if val.val_type() != meta.val_type {
                        return Err(RigError::WasmExecutionFault(
                            "global.set value type mismatch".to_owned(),
                        ));
                    }
                    let slot = usize::try_from(idx)
                        .ok()
                        .and_then(|i| self.globals.get_mut(i))
                        .ok_or_else(|| {
                            RigError::WasmExecutionFault(
                                "global.set index out of bounds".to_owned(),
                            )
                        })?;
                    *slot = val;
                    pc += 1;
                }
                Instr::MemorySize => {
                    let pages_i32 = i32::try_from(self.pages).map_err(|_| {
                        RigError::WasmExecutionFault("page count overflow".to_owned())
                    })?;
                    stack.push(WasmValue::I32(pages_i32));
                    pc += 1;
                }
                Instr::MemoryGrow => {
                    let delta = u32::from_le_bytes(pop_i32(stack)?.to_le_bytes());
                    let old_pages = self.pages;
                    let limit = self.module.max_pages.unwrap_or(MAX_WASM_PAGES).min(MAX_WASM_PAGES);
                    if let Some(new_pages) = old_pages.checked_add(delta).filter(|&p| p <= limit) {
                        let new_byte_len = usize::try_from(u64::from(new_pages) * WASM_PAGE_BYTES)
                            .map_err(|_| {
                                RigError::WasmExecutionFault("memory grow overflow".to_owned())
                            })?;
                        self.memory.resize(new_byte_len, 0);
                        self.pages = new_pages;
                        let old_i32 = i32::try_from(old_pages).map_err(|_| {
                            RigError::WasmExecutionFault("page count overflow".to_owned())
                        })?;
                        stack.push(WasmValue::I32(old_i32));
                    } else {
                        stack.push(WasmValue::I32(-1));
                    }
                    pc += 1;
                }
                Instr::MemoryCopy => {
                    let len_u32 = to_u32(pop_i32(stack)?);
                    let src_u32 = to_u32(pop_i32(stack)?);
                    let dst_u32 = to_u32(pop_i32(stack)?);
                    let len = usize::try_from(len_u32).map_err(|_| {
                        RigError::WasmExecutionFault("memory.copy length overflow".to_owned())
                    })?;
                    let src = effective_addr_u32(src_u32, len, self.memory.len())?;
                    let dst = effective_addr_u32(dst_u32, len, self.memory.len())?;
                    let extra_fuel = u64::from(len_u32).div_ceil(8);
                    if extra_fuel > *fuel_remaining {
                        *fuel_remaining = 0;
                        return Err(RigError::WasmExecutionFault(
                            "WASM instruction fuel budget exhausted".to_owned(),
                        ));
                    }
                    *fuel_remaining -= extra_fuel;
                    let src_end = src + len;
                    self.memory.copy_within(src..src_end, dst);
                    pc += 1;
                }
                Instr::MemoryFill => {
                    let len_u32 = to_u32(pop_i32(stack)?);
                    let fill_byte = pop_i32(stack)?.to_le_bytes()[0];
                    let dst_u32 = to_u32(pop_i32(stack)?);
                    let len = usize::try_from(len_u32).map_err(|_| {
                        RigError::WasmExecutionFault("memory.fill length overflow".to_owned())
                    })?;
                    let dst = effective_addr_u32(dst_u32, len, self.memory.len())?;
                    let extra_fuel = u64::from(len_u32).div_ceil(8);
                    if extra_fuel > *fuel_remaining {
                        *fuel_remaining = 0;
                        return Err(RigError::WasmExecutionFault(
                            "WASM instruction fuel budget exhausted".to_owned(),
                        ));
                    }
                    *fuel_remaining -= extra_fuel;
                    let dst_end = dst + len;
                    if let Some(slice) = self.memory.get_mut(dst..dst_end) {
                        slice.fill(fill_byte);
                    }
                    pc += 1;
                }
                other => {
                    exec_non_control_instr(&other, stack, &mut self.memory)?;
                    pc += 1;
                }
            }
        }

        finish_return(stack, stack_base, result_arity)
    }

    fn read_f64(&self, offset: usize) -> Result<f64, RigError> {
        let end = offset
            .checked_add(8)
            .ok_or_else(|| RigError::WasmExecutionFault("f64 read offset overflow".to_owned()))?;
        let slice = self.memory.get(offset..end).ok_or_else(|| {
            RigError::WasmExecutionFault(format!(
                "out-of-bounds linear memory read at `{offset}..{end}`"
            ))
        })?;
        let bytes: [u8; 8] = slice
            .try_into()
            .map_err(|_| RigError::WasmExecutionFault("f64 slice length mismatch".to_owned()))?;
        Ok(f64::from_le_bytes(bytes))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ControlKind {
    Block,
    Loop,
    If,
}

#[derive(Debug, Clone, Copy)]
struct ControlFrame {
    kind: ControlKind,
    start_pc: usize,
    end_pc: usize,
    stack_height: usize,
    arity: usize,
}

fn finish_return(
    stack: &mut Vec<WasmValue>,
    stack_base: usize,
    result_arity: usize,
) -> Result<(), RigError> {
    if stack.len() < stack_base + result_arity {
        return Err(RigError::WasmExecutionFault(
            "operand stack underflow returning from WASM function".to_owned(),
        ));
    }
    let keep_from = stack.len() - result_arity;
    let results: Vec<WasmValue> = stack.drain(keep_from..).collect();
    stack.truncate(stack_base);
    stack.extend(results);
    Ok(())
}

fn branch_to_label(
    label: u32,
    stack: &mut Vec<WasmValue>,
    control_stack: &mut Vec<ControlFrame>,
    func_stack_base: usize,
    func_result_arity: usize,
) -> Result<Option<usize>, RigError> {
    let depth = usize::try_from(label)
        .map_err(|_| RigError::WasmExecutionFault("branch label overflow".to_owned()))?;
    if depth == control_stack.len() {
        finish_return(stack, func_stack_base, func_result_arity)?;
        return Ok(None);
    }
    if depth > control_stack.len() {
        return Err(RigError::WasmExecutionFault("branch depth exceeds control stack".to_owned()));
    }
    let target_idx = control_stack.len() - 1 - depth;
    let target = *control_stack
        .get(target_idx)
        .ok_or_else(|| RigError::WasmExecutionFault("missing target control frame".to_owned()))?;

    if stack.len() < target.stack_height + target.arity {
        return Err(RigError::WasmExecutionFault("operand stack underflow on branch".to_owned()));
    }
    let keep_from = stack.len() - target.arity;
    let preserved: Vec<WasmValue> = stack.drain(keep_from..).collect();
    stack.truncate(target.stack_height);
    stack.extend(preserved);

    match target.kind {
        ControlKind::Loop => {
            control_stack.truncate(target_idx + 1);
            Ok(Some(target.start_pc + 1))
        }
        ControlKind::Block | ControlKind::If => {
            control_stack.truncate(target_idx);
            Ok(Some(target.end_pc + 1))
        }
    }
}

#[allow(
    clippy::too_many_lines,
    clippy::float_cmp,
    reason = "Flat instruction dispatch table implementing exact IEEE-754 WASM semantics."
)]
fn exec_non_control_instr(
    instr: &Instr,
    stack: &mut Vec<WasmValue>,
    memory: &mut [u8],
) -> Result<(), RigError> {
    match *instr {
        Instr::I32Load(memarg) => {
            let addr = effective_addr(pop_i32(stack)?, memarg.offset, 4, memory.len())?;
            let bytes: [u8; 4] = get_mem_bytes(memory, addr, 4)?;
            stack.push(WasmValue::I32(i32::from_le_bytes(bytes)));
        }
        Instr::I64Load(memarg) => {
            let addr = effective_addr(pop_i32(stack)?, memarg.offset, 8, memory.len())?;
            let bytes: [u8; 8] = get_mem_bytes(memory, addr, 8)?;
            stack.push(WasmValue::I64(i64::from_le_bytes(bytes)));
        }
        Instr::F32Load(memarg) => {
            let addr = effective_addr(pop_i32(stack)?, memarg.offset, 4, memory.len())?;
            let bytes: [u8; 4] = get_mem_bytes(memory, addr, 4)?;
            stack.push(WasmValue::F32(f32::from_le_bytes(bytes)));
        }
        Instr::F64Load(memarg) => {
            let addr = effective_addr(pop_i32(stack)?, memarg.offset, 8, memory.len())?;
            let bytes: [u8; 8] = get_mem_bytes(memory, addr, 8)?;
            stack.push(WasmValue::F64(f64::from_le_bytes(bytes)));
        }
        Instr::I32Load8S(memarg) => {
            let addr = effective_addr(pop_i32(stack)?, memarg.offset, 1, memory.len())?;
            let bytes: [u8; 1] = get_mem_bytes(memory, addr, 1)?;
            stack.push(WasmValue::I32(i32::from(i8::from_le_bytes(bytes))));
        }
        Instr::I32Load8U(memarg) => {
            let addr = effective_addr(pop_i32(stack)?, memarg.offset, 1, memory.len())?;
            let bytes: [u8; 1] = get_mem_bytes(memory, addr, 1)?;
            stack.push(WasmValue::I32(i32::from(bytes[0])));
        }
        Instr::I32Load16S(memarg) => {
            let addr = effective_addr(pop_i32(stack)?, memarg.offset, 2, memory.len())?;
            let bytes: [u8; 2] = get_mem_bytes(memory, addr, 2)?;
            stack.push(WasmValue::I32(i32::from(i16::from_le_bytes(bytes))));
        }
        Instr::I32Load16U(memarg) => {
            let addr = effective_addr(pop_i32(stack)?, memarg.offset, 2, memory.len())?;
            let bytes: [u8; 2] = get_mem_bytes(memory, addr, 2)?;
            stack.push(WasmValue::I32(i32::from(u16::from_le_bytes(bytes))));
        }
        Instr::I64Load8S(memarg) => {
            let addr = effective_addr(pop_i32(stack)?, memarg.offset, 1, memory.len())?;
            let bytes: [u8; 1] = get_mem_bytes(memory, addr, 1)?;
            stack.push(WasmValue::I64(i64::from(i8::from_le_bytes(bytes))));
        }
        Instr::I64Load8U(memarg) => {
            let addr = effective_addr(pop_i32(stack)?, memarg.offset, 1, memory.len())?;
            let bytes: [u8; 1] = get_mem_bytes(memory, addr, 1)?;
            stack.push(WasmValue::I64(i64::from(bytes[0])));
        }
        Instr::I64Load16S(memarg) => {
            let addr = effective_addr(pop_i32(stack)?, memarg.offset, 2, memory.len())?;
            let bytes: [u8; 2] = get_mem_bytes(memory, addr, 2)?;
            stack.push(WasmValue::I64(i64::from(i16::from_le_bytes(bytes))));
        }
        Instr::I64Load16U(memarg) => {
            let addr = effective_addr(pop_i32(stack)?, memarg.offset, 2, memory.len())?;
            let bytes: [u8; 2] = get_mem_bytes(memory, addr, 2)?;
            stack.push(WasmValue::I64(i64::from(u16::from_le_bytes(bytes))));
        }
        Instr::I64Load32S(memarg) => {
            let addr = effective_addr(pop_i32(stack)?, memarg.offset, 4, memory.len())?;
            let bytes: [u8; 4] = get_mem_bytes(memory, addr, 4)?;
            stack.push(WasmValue::I64(i64::from(i32::from_le_bytes(bytes))));
        }
        Instr::I64Load32U(memarg) => {
            let addr = effective_addr(pop_i32(stack)?, memarg.offset, 4, memory.len())?;
            let bytes: [u8; 4] = get_mem_bytes(memory, addr, 4)?;
            stack.push(WasmValue::I64(i64::from(u32::from_le_bytes(bytes))));
        }
        Instr::I32Store(memarg) => {
            let val = pop_i32(stack)?;
            let addr = effective_addr(pop_i32(stack)?, memarg.offset, 4, memory.len())?;
            put_mem_bytes(memory, addr, &val.to_le_bytes())?;
        }
        Instr::I64Store(memarg) => {
            let val = pop_i64(stack)?;
            let addr = effective_addr(pop_i32(stack)?, memarg.offset, 8, memory.len())?;
            put_mem_bytes(memory, addr, &val.to_le_bytes())?;
        }
        Instr::F32Store(memarg) => {
            let val = pop_f32(stack)?;
            let addr = effective_addr(pop_i32(stack)?, memarg.offset, 4, memory.len())?;
            put_mem_bytes(memory, addr, &val.to_le_bytes())?;
        }
        Instr::F64Store(memarg) => {
            let val = pop_f64(stack)?;
            let addr = effective_addr(pop_i32(stack)?, memarg.offset, 8, memory.len())?;
            put_mem_bytes(memory, addr, &val.to_le_bytes())?;
        }
        Instr::I32Store8(memarg) => {
            let val = pop_i32(stack)?;
            let addr = effective_addr(pop_i32(stack)?, memarg.offset, 1, memory.len())?;
            let low_byte = val.to_le_bytes()[0];
            put_mem_bytes(memory, addr, &[low_byte])?;
        }
        Instr::I32Store16(memarg) => {
            let val = pop_i32(stack)?;
            let addr = effective_addr(pop_i32(stack)?, memarg.offset, 2, memory.len())?;
            let bytes = val.to_le_bytes();
            put_mem_bytes(memory, addr, &[bytes[0], bytes[1]])?;
        }
        Instr::I64Store8(memarg) => {
            let val = pop_i64(stack)?;
            let addr = effective_addr(pop_i32(stack)?, memarg.offset, 1, memory.len())?;
            put_mem_bytes(memory, addr, &[val.to_le_bytes()[0]])?;
        }
        Instr::I64Store16(memarg) => {
            let val = pop_i64(stack)?;
            let addr = effective_addr(pop_i32(stack)?, memarg.offset, 2, memory.len())?;
            let bytes = val.to_le_bytes();
            put_mem_bytes(memory, addr, &[bytes[0], bytes[1]])?;
        }
        Instr::I64Store32(memarg) => {
            let val = pop_i64(stack)?;
            let addr = effective_addr(pop_i32(stack)?, memarg.offset, 4, memory.len())?;
            let bytes = val.to_le_bytes();
            put_mem_bytes(memory, addr, &bytes[0..4])?;
        }
        Instr::I32Const(val) => stack.push(WasmValue::I32(val)),
        Instr::I64Const(val) => stack.push(WasmValue::I64(val)),
        Instr::F32Const(val) => stack.push(WasmValue::F32(val)),
        Instr::F64Const(val) => stack.push(WasmValue::F64(val)),
        Instr::I32Eqz => {
            let a = pop_i32(stack)?;
            stack.push(WasmValue::I32(i32::from(a == 0)));
        }
        Instr::I32Eq => exec_i32_binop(stack, |a, b| Ok(i32::from(a == b)))?,
        Instr::I32Ne => exec_i32_binop(stack, |a, b| Ok(i32::from(a != b)))?,
        Instr::I32LtS => exec_i32_binop(stack, |a, b| Ok(i32::from(a < b)))?,
        Instr::I32LtU => {
            exec_i32_binop(stack, |a, b| Ok(i32::from(to_u32(a) < to_u32(b))))?;
        }
        Instr::I32GtS => exec_i32_binop(stack, |a, b| Ok(i32::from(a > b)))?,
        Instr::I32GtU => {
            exec_i32_binop(stack, |a, b| Ok(i32::from(to_u32(a) > to_u32(b))))?;
        }
        Instr::I32LeS => exec_i32_binop(stack, |a, b| Ok(i32::from(a <= b)))?,
        Instr::I32LeU => {
            exec_i32_binop(stack, |a, b| Ok(i32::from(to_u32(a) <= to_u32(b))))?;
        }
        Instr::I32GeS => exec_i32_binop(stack, |a, b| Ok(i32::from(a >= b)))?,
        Instr::I32GeU => {
            exec_i32_binop(stack, |a, b| Ok(i32::from(to_u32(a) >= to_u32(b))))?;
        }
        Instr::I32Clz => {
            let a = pop_i32(stack)?;
            stack.push(WasmValue::I32(to_i32(to_u32(a).leading_zeros())));
        }
        Instr::I32Ctz => {
            let a = pop_i32(stack)?;
            stack.push(WasmValue::I32(to_i32(to_u32(a).trailing_zeros())));
        }
        Instr::I32Popcnt => {
            let a = pop_i32(stack)?;
            stack.push(WasmValue::I32(to_i32(to_u32(a).count_ones())));
        }
        Instr::I32Add => exec_i32_binop(stack, |a, b| Ok(a.wrapping_add(b)))?,
        Instr::I32Sub => exec_i32_binop(stack, |a, b| Ok(a.wrapping_sub(b)))?,
        Instr::I32Mul => exec_i32_binop(stack, |a, b| Ok(a.wrapping_mul(b)))?,
        Instr::I32DivS => exec_i32_binop(stack, |a, b| {
            a.checked_div(b).ok_or_else(|| {
                RigError::WasmExecutionFault(
                    "i32.div_s trap (divide by zero or overflow)".to_owned(),
                )
            })
        })?,
        Instr::I32DivU => exec_i32_binop(stack, |a, b| {
            to_u32(a)
                .checked_div(to_u32(b))
                .map(to_i32)
                .ok_or_else(|| RigError::WasmExecutionFault("i32.div_u divide by zero".to_owned()))
        })?,
        Instr::I32RemS => exec_i32_binop(stack, |a, b| {
            if b == 0 {
                Err(RigError::WasmExecutionFault("i32.rem_s divide by zero".to_owned()))
            } else {
                Ok(a.wrapping_rem(b))
            }
        })?,
        Instr::I32RemU => exec_i32_binop(stack, |a, b| {
            to_u32(a)
                .checked_rem(to_u32(b))
                .map(to_i32)
                .ok_or_else(|| RigError::WasmExecutionFault("i32.rem_u divide by zero".to_owned()))
        })?,
        Instr::I32And => exec_i32_binop(stack, |a, b| Ok(a & b))?,
        Instr::I32Or => exec_i32_binop(stack, |a, b| Ok(a | b))?,
        Instr::I32Xor => exec_i32_binop(stack, |a, b| Ok(a ^ b))?,
        Instr::I32Shl => exec_i32_binop(stack, |a, b| Ok(a.wrapping_shl(to_u32(b))))?,
        Instr::I32ShrS => exec_i32_binop(stack, |a, b| Ok(a.wrapping_shr(to_u32(b))))?,
        Instr::I32ShrU => {
            exec_i32_binop(stack, |a, b| Ok(to_i32(to_u32(a).wrapping_shr(to_u32(b)))))?;
        }
        Instr::I32Rotl => {
            exec_i32_binop(stack, |a, b| Ok(to_i32(to_u32(a).rotate_left(to_u32(b) & 31))))?;
        }
        Instr::I32Rotr => {
            exec_i32_binop(stack, |a, b| Ok(to_i32(to_u32(a).rotate_right(to_u32(b) & 31))))?;
        }
        Instr::F64Eq => exec_f64_cmp(stack, |a, b| a == b)?,
        Instr::F64Ne => exec_f64_cmp(stack, |a, b| a != b)?,
        Instr::F64Lt => exec_f64_cmp(stack, |a, b| a < b)?,
        Instr::F64Gt => exec_f64_cmp(stack, |a, b| a > b)?,
        Instr::F64Le => exec_f64_cmp(stack, |a, b| a <= b)?,
        Instr::F64Ge => exec_f64_cmp(stack, |a, b| a >= b)?,
        Instr::F64Abs => exec_f64_unop(stack, f64::abs)?,
        Instr::F64Neg => exec_f64_unop(stack, |a| -a)?,
        Instr::F64Ceil => exec_f64_unop(stack, f64::ceil)?,
        Instr::F64Floor => exec_f64_unop(stack, f64::floor)?,
        Instr::F64Trunc => exec_f64_unop(stack, f64::trunc)?,
        Instr::F64Nearest => exec_f64_unop(stack, f64::round_ties_even)?,
        Instr::F64Sqrt => exec_f64_unop(stack, f64::sqrt)?,
        Instr::F64Add => exec_f64_binop(stack, |a, b| a + b)?,
        Instr::F64Sub => exec_f64_binop(stack, |a, b| a - b)?,
        Instr::F64Mul => exec_f64_binop(stack, |a, b| a * b)?,
        Instr::F64Div => exec_f64_binop(stack, |a, b| a / b)?,
        Instr::F64Min => exec_f64_binop(stack, wasm_f64_min)?,
        Instr::F64Max => exec_f64_binop(stack, wasm_f64_max)?,
        Instr::F64Copysign => exec_f64_binop(stack, f64::copysign)?,
        ref other => exec_extended_instr(other, stack)?,
    }
    Ok(())
}

fn exec_extended_instr(instr: &Instr, stack: &mut Vec<WasmValue>) -> Result<(), RigError> {
    if exec_i64_instr(instr, stack)? {
        return Ok(());
    }
    if exec_f32_instr(instr, stack)? {
        return Ok(());
    }
    if exec_conv_instr(instr, stack)? {
        return Ok(());
    }
    Err(RigError::WasmExecutionFault(
        "internal control instruction routed to non-control handler".to_owned(),
    ))
}

fn exec_i64_instr(instr: &Instr, stack: &mut Vec<WasmValue>) -> Result<bool, RigError> {
    match *instr {
        Instr::I64Eqz => {
            let a = pop_i64(stack)?;
            stack.push(WasmValue::I32(i32::from(a == 0)));
        }
        Instr::I64Eq => exec_i64_cmp(stack, |a, b| a == b)?,
        Instr::I64Ne => exec_i64_cmp(stack, |a, b| a != b)?,
        Instr::I64LtS => exec_i64_cmp(stack, |a, b| a < b)?,
        Instr::I64LtU => exec_i64_cmp(stack, |a, b| to_u64(a) < to_u64(b))?,
        Instr::I64GtS => exec_i64_cmp(stack, |a, b| a > b)?,
        Instr::I64GtU => exec_i64_cmp(stack, |a, b| to_u64(a) > to_u64(b))?,
        Instr::I64LeS => exec_i64_cmp(stack, |a, b| a <= b)?,
        Instr::I64LeU => exec_i64_cmp(stack, |a, b| to_u64(a) <= to_u64(b))?,
        Instr::I64GeS => exec_i64_cmp(stack, |a, b| a >= b)?,
        Instr::I64GeU => exec_i64_cmp(stack, |a, b| to_u64(a) >= to_u64(b))?,
        Instr::I64Clz => {
            let a = pop_i64(stack)?;
            stack.push(WasmValue::I64(i64::from(to_u64(a).leading_zeros())));
        }
        Instr::I64Ctz => {
            let a = pop_i64(stack)?;
            stack.push(WasmValue::I64(i64::from(to_u64(a).trailing_zeros())));
        }
        Instr::I64Popcnt => {
            let a = pop_i64(stack)?;
            stack.push(WasmValue::I64(i64::from(to_u64(a).count_ones())));
        }
        Instr::I64Add => exec_i64_binop(stack, |a, b| Ok(a.wrapping_add(b)))?,
        Instr::I64Sub => exec_i64_binop(stack, |a, b| Ok(a.wrapping_sub(b)))?,
        Instr::I64Mul => exec_i64_binop(stack, |a, b| Ok(a.wrapping_mul(b)))?,
        Instr::I64DivS => exec_i64_binop(stack, |a, b| {
            a.checked_div(b).ok_or_else(|| {
                RigError::WasmExecutionFault(
                    "i64.div_s trap (divide by zero or overflow)".to_owned(),
                )
            })
        })?,
        Instr::I64DivU => exec_i64_binop(stack, |a, b| {
            to_u64(a)
                .checked_div(to_u64(b))
                .map(to_i64)
                .ok_or_else(|| RigError::WasmExecutionFault("i64.div_u divide by zero".to_owned()))
        })?,
        Instr::I64RemS => exec_i64_binop(stack, |a, b| {
            if b == 0 {
                Err(RigError::WasmExecutionFault("i64.rem_s divide by zero".to_owned()))
            } else {
                Ok(a.wrapping_rem(b))
            }
        })?,
        Instr::I64RemU => exec_i64_binop(stack, |a, b| {
            to_u64(a)
                .checked_rem(to_u64(b))
                .map(to_i64)
                .ok_or_else(|| RigError::WasmExecutionFault("i64.rem_u divide by zero".to_owned()))
        })?,
        Instr::I64And => exec_i64_binop(stack, |a, b| Ok(a & b))?,
        Instr::I64Or => exec_i64_binop(stack, |a, b| Ok(a | b))?,
        Instr::I64Xor => exec_i64_binop(stack, |a, b| Ok(a ^ b))?,
        Instr::I64Shl => exec_i64_binop(stack, |a, b| Ok(a.wrapping_shl(shift64(b))))?,
        Instr::I64ShrS => exec_i64_binop(stack, |a, b| Ok(a.wrapping_shr(shift64(b))))?,
        Instr::I64ShrU => {
            exec_i64_binop(stack, |a, b| Ok(to_i64(to_u64(a).wrapping_shr(shift64(b)))))?;
        }
        Instr::I64Rotl => {
            exec_i64_binop(stack, |a, b| Ok(to_i64(to_u64(a).rotate_left(shift64(b)))))?;
        }
        Instr::I64Rotr => {
            exec_i64_binop(stack, |a, b| Ok(to_i64(to_u64(a).rotate_right(shift64(b)))))?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}

#[allow(clippy::float_cmp, reason = "Implements exact IEEE-754 f32 comparison semantics.")]
fn exec_f32_instr(instr: &Instr, stack: &mut Vec<WasmValue>) -> Result<bool, RigError> {
    match *instr {
        Instr::F32Eq => exec_f32_cmp(stack, |a, b| a == b)?,
        Instr::F32Ne => exec_f32_cmp(stack, |a, b| a != b)?,
        Instr::F32Lt => exec_f32_cmp(stack, |a, b| a < b)?,
        Instr::F32Gt => exec_f32_cmp(stack, |a, b| a > b)?,
        Instr::F32Le => exec_f32_cmp(stack, |a, b| a <= b)?,
        Instr::F32Ge => exec_f32_cmp(stack, |a, b| a >= b)?,
        Instr::F32Abs => exec_f32_unop(stack, f32::abs)?,
        Instr::F32Neg => exec_f32_unop(stack, |a| -a)?,
        Instr::F32Ceil => exec_f32_unop(stack, f32::ceil)?,
        Instr::F32Floor => exec_f32_unop(stack, f32::floor)?,
        Instr::F32Trunc => exec_f32_unop(stack, f32::trunc)?,
        Instr::F32Nearest => exec_f32_unop(stack, f32::round_ties_even)?,
        Instr::F32Sqrt => exec_f32_unop(stack, f32::sqrt)?,
        Instr::F32Add => exec_f32_binop(stack, |a, b| a + b)?,
        Instr::F32Sub => exec_f32_binop(stack, |a, b| a - b)?,
        Instr::F32Mul => exec_f32_binop(stack, |a, b| a * b)?,
        Instr::F32Div => exec_f32_binop(stack, |a, b| a / b)?,
        Instr::F32Min => exec_f32_binop(stack, wasm_f32_min)?,
        Instr::F32Max => exec_f32_binop(stack, wasm_f32_max)?,
        Instr::F32Copysign => exec_f32_binop(stack, f32::copysign)?,
        _ => return Ok(false),
    }
    Ok(true)
}

fn exec_conv_instr(instr: &Instr, stack: &mut Vec<WasmValue>) -> Result<bool, RigError> {
    if exec_trunc_instr(instr, stack)? {
        return Ok(true);
    }
    exec_scalar_conv_instr(instr, stack)
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "Implements exact WebAssembly 1.0 trapping and saturating float-to-int truncation semantics."
)]
fn exec_trunc_instr(instr: &Instr, stack: &mut Vec<WasmValue>) -> Result<bool, RigError> {
    match *instr {
        Instr::I32TruncF32S => {
            let v = pop_f32(stack)?;
            if v.is_nan() || !(-2_147_483_648.0_f32..2_147_483_648.0_f32).contains(&v) {
                return Err(RigError::WasmExecutionFault("i32.trunc_f32_s trap".to_owned()));
            }
            stack.push(WasmValue::I32(v as i32));
        }
        Instr::I32TruncF32U => {
            let v = pop_f32(stack)?;
            if v.is_nan() || v <= -1.0_f32 || v >= 4_294_967_296.0_f32 {
                return Err(RigError::WasmExecutionFault("i32.trunc_f32_u trap".to_owned()));
            }
            stack.push(WasmValue::I32(to_i32(v as u32)));
        }
        Instr::I32TruncF64S => {
            let v = pop_f64(stack)?;
            if v.is_nan() || v <= -2_147_483_649.0_f64 || v >= 2_147_483_648.0_f64 {
                return Err(RigError::WasmExecutionFault("i32.trunc_f64_s trap".to_owned()));
            }
            stack.push(WasmValue::I32(v as i32));
        }
        Instr::I32TruncF64U => {
            let v = pop_f64(stack)?;
            if v.is_nan() || v <= -1.0_f64 || v >= 4_294_967_296.0_f64 {
                return Err(RigError::WasmExecutionFault("i32.trunc_f64_u trap".to_owned()));
            }
            stack.push(WasmValue::I32(to_i32(v as u32)));
        }
        Instr::I64TruncF32S => {
            let v = pop_f32(stack)?;
            if v.is_nan()
                || !(-9_223_372_036_854_775_808.0_f32..9_223_372_036_854_775_808.0_f32).contains(&v)
            {
                return Err(RigError::WasmExecutionFault("i64.trunc_f32_s trap".to_owned()));
            }
            stack.push(WasmValue::I64(v as i64));
        }
        Instr::I64TruncF32U => {
            let v = pop_f32(stack)?;
            if v.is_nan() || v <= -1.0_f32 || v >= 18_446_744_073_709_551_616.0_f32 {
                return Err(RigError::WasmExecutionFault("i64.trunc_f32_u trap".to_owned()));
            }
            stack.push(WasmValue::I64(to_i64(v as u64)));
        }
        Instr::I64TruncF64S => {
            let v = pop_f64(stack)?;
            if v.is_nan()
                || !(-9_223_372_036_854_775_808.0_f64..9_223_372_036_854_775_808.0_f64).contains(&v)
            {
                return Err(RigError::WasmExecutionFault("i64.trunc_f64_s trap".to_owned()));
            }
            stack.push(WasmValue::I64(v as i64));
        }
        Instr::I64TruncF64U => {
            let v = pop_f64(stack)?;
            if v.is_nan() || v <= -1.0_f64 || v >= 18_446_744_073_709_551_616.0_f64 {
                return Err(RigError::WasmExecutionFault("i64.trunc_f64_u trap".to_owned()));
            }
            stack.push(WasmValue::I64(to_i64(v as u64)));
        }
        Instr::I32TruncSatF32S => {
            let v = pop_f32(stack)?;
            stack.push(WasmValue::I32(v as i32));
        }
        Instr::I32TruncSatF32U => {
            let v = pop_f32(stack)?;
            stack.push(WasmValue::I32(to_i32(v as u32)));
        }
        Instr::I32TruncSatF64S => {
            let v = pop_f64(stack)?;
            stack.push(WasmValue::I32(v as i32));
        }
        Instr::I32TruncSatF64U => {
            let v = pop_f64(stack)?;
            stack.push(WasmValue::I32(to_i32(v as u32)));
        }
        Instr::I64TruncSatF32S => {
            let v = pop_f32(stack)?;
            stack.push(WasmValue::I64(v as i64));
        }
        Instr::I64TruncSatF32U => {
            let v = pop_f32(stack)?;
            stack.push(WasmValue::I64(to_i64(v as u64)));
        }
        Instr::I64TruncSatF64S => {
            let v = pop_f64(stack)?;
            stack.push(WasmValue::I64(v as i64));
        }
        Instr::I64TruncSatF64U => {
            let v = pop_f64(stack)?;
            stack.push(WasmValue::I64(to_i64(v as u64)));
        }
        _ => return Ok(false),
    }
    Ok(true)
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "Implements exact WebAssembly 1.0 wrap/extend/convert/demote/reinterpret semantics."
)]
fn exec_scalar_conv_instr(instr: &Instr, stack: &mut Vec<WasmValue>) -> Result<bool, RigError> {
    match *instr {
        Instr::I32WrapI64 => {
            let v = pop_i64(stack)?;
            let b = v.to_le_bytes();
            stack.push(WasmValue::I32(i32::from_le_bytes([b[0], b[1], b[2], b[3]])));
        }
        Instr::I64ExtendI32S => {
            let v = pop_i32(stack)?;
            stack.push(WasmValue::I64(i64::from(v)));
        }
        Instr::I64ExtendI32U => {
            let v = pop_i32(stack)?;
            stack.push(WasmValue::I64(i64::from(to_u32(v))));
        }
        Instr::F32ConvertI32S => {
            let v = pop_i32(stack)?;
            stack.push(WasmValue::F32(v as f32));
        }
        Instr::F32ConvertI32U => {
            let v = pop_i32(stack)?;
            stack.push(WasmValue::F32(to_u32(v) as f32));
        }
        Instr::F32ConvertI64S => {
            let v = pop_i64(stack)?;
            stack.push(WasmValue::F32(v as f32));
        }
        Instr::F32ConvertI64U => {
            let v = pop_i64(stack)?;
            stack.push(WasmValue::F32(to_u64(v) as f32));
        }
        Instr::F32DemoteF64 => {
            let v = pop_f64(stack)?;
            stack.push(WasmValue::F32(v as f32));
        }
        Instr::F64ConvertI32S => {
            let v = pop_i32(stack)?;
            stack.push(WasmValue::F64(f64::from(v)));
        }
        Instr::F64ConvertI32U => {
            let v = pop_i32(stack)?;
            stack.push(WasmValue::F64(f64::from(to_u32(v))));
        }
        Instr::F64ConvertI64S => {
            let v = pop_i64(stack)?;
            stack.push(WasmValue::F64(v as f64));
        }
        Instr::F64ConvertI64U => {
            let v = pop_i64(stack)?;
            stack.push(WasmValue::F64(to_u64(v) as f64));
        }
        Instr::F64PromoteF32 => {
            let v = pop_f32(stack)?;
            stack.push(WasmValue::F64(f64::from(v)));
        }
        Instr::I32ReinterpretF32 => {
            let v = pop_f32(stack)?;
            stack.push(WasmValue::I32(i32::from_le_bytes(v.to_le_bytes())));
        }
        Instr::I64ReinterpretF64 => {
            let v = pop_f64(stack)?;
            stack.push(WasmValue::I64(i64::from_le_bytes(v.to_le_bytes())));
        }
        Instr::F32ReinterpretI32 => {
            let v = pop_i32(stack)?;
            stack.push(WasmValue::F32(f32::from_le_bytes(v.to_le_bytes())));
        }
        Instr::F64ReinterpretI64 => {
            let v = pop_i64(stack)?;
            stack.push(WasmValue::F64(f64::from_le_bytes(v.to_le_bytes())));
        }
        Instr::I32Extend8S => {
            let v = pop_i32(stack)?;
            stack.push(WasmValue::I32(i32::from(i8::from_le_bytes([v.to_le_bytes()[0]]))));
        }
        Instr::I32Extend16S => {
            let v = pop_i32(stack)?;
            let b = v.to_le_bytes();
            stack.push(WasmValue::I32(i32::from(i16::from_le_bytes([b[0], b[1]]))));
        }
        Instr::I64Extend8S => {
            let v = pop_i64(stack)?;
            stack.push(WasmValue::I64(i64::from(i8::from_le_bytes([v.to_le_bytes()[0]]))));
        }
        Instr::I64Extend16S => {
            let v = pop_i64(stack)?;
            let b = v.to_le_bytes();
            stack.push(WasmValue::I64(i64::from(i16::from_le_bytes([b[0], b[1]]))));
        }
        Instr::I64Extend32S => {
            let v = pop_i64(stack)?;
            let b = v.to_le_bytes();
            stack.push(WasmValue::I64(i64::from(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))));
        }
        _ => return Ok(false),
    }
    Ok(true)
}

const fn to_u32(v: i32) -> u32 {
    u32::from_le_bytes(v.to_le_bytes())
}

const fn to_i32(v: u32) -> i32 {
    i32::from_le_bytes(v.to_le_bytes())
}

const fn to_u64(v: i64) -> u64 {
    u64::from_le_bytes(v.to_le_bytes())
}

const fn to_i64(v: u64) -> i64 {
    i64::from_le_bytes(v.to_le_bytes())
}

const fn shift64(v: i64) -> u32 {
    let low = v.to_le_bytes()[0] & 63;
    low as u32
}

#[allow(clippy::float_cmp, reason = "Implements exact IEEE-754 signed-zero min semantics.")]
fn wasm_f32_min(a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() {
        f32::NAN
    } else if a == 0.0 && b == 0.0 && (a.is_sign_negative() || b.is_sign_negative()) {
        -0.0
    } else {
        a.min(b)
    }
}

#[allow(clippy::float_cmp, reason = "Implements exact IEEE-754 signed-zero max semantics.")]
fn wasm_f32_max(a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() {
        f32::NAN
    } else if a == 0.0 && b == 0.0 && (!a.is_sign_negative() || !b.is_sign_negative()) {
        0.0
    } else {
        a.max(b)
    }
}

#[allow(clippy::float_cmp, reason = "Implements exact IEEE-754 signed-zero min semantics.")]
fn wasm_f64_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == 0.0 && b == 0.0 && (a.is_sign_negative() || b.is_sign_negative()) {
        -0.0
    } else {
        a.min(b)
    }
}

#[allow(clippy::float_cmp, reason = "Implements exact IEEE-754 signed-zero max semantics.")]
fn wasm_f64_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == 0.0 && b == 0.0 && (!a.is_sign_negative() || !b.is_sign_negative()) {
        0.0
    } else {
        a.max(b)
    }
}

fn pop_i32(stack: &mut Vec<WasmValue>) -> Result<i32, RigError> {
    match stack.pop() {
        Some(WasmValue::I32(v)) => Ok(v),
        _ => Err(RigError::WasmExecutionFault("expected i32 on WASM operand stack".to_owned())),
    }
}

fn pop_i64(stack: &mut Vec<WasmValue>) -> Result<i64, RigError> {
    match stack.pop() {
        Some(WasmValue::I64(v)) => Ok(v),
        _ => Err(RigError::WasmExecutionFault("expected i64 on WASM operand stack".to_owned())),
    }
}

fn pop_f32(stack: &mut Vec<WasmValue>) -> Result<f32, RigError> {
    match stack.pop() {
        Some(WasmValue::F32(v)) => Ok(v),
        _ => Err(RigError::WasmExecutionFault("expected f32 on WASM operand stack".to_owned())),
    }
}

fn pop_f64(stack: &mut Vec<WasmValue>) -> Result<f64, RigError> {
    match stack.pop() {
        Some(WasmValue::F64(v)) => Ok(v),
        _ => Err(RigError::WasmExecutionFault("expected f64 on WASM operand stack".to_owned())),
    }
}

fn exec_i32_binop<F>(stack: &mut Vec<WasmValue>, op: F) -> Result<(), RigError>
where
    F: FnOnce(i32, i32) -> Result<i32, RigError>,
{
    let b = pop_i32(stack)?;
    let a = pop_i32(stack)?;
    stack.push(WasmValue::I32(op(a, b)?));
    Ok(())
}

fn exec_i64_cmp<F>(stack: &mut Vec<WasmValue>, op: F) -> Result<(), RigError>
where
    F: FnOnce(i64, i64) -> bool,
{
    let b = pop_i64(stack)?;
    let a = pop_i64(stack)?;
    stack.push(WasmValue::I32(i32::from(op(a, b))));
    Ok(())
}

fn exec_i64_binop<F>(stack: &mut Vec<WasmValue>, op: F) -> Result<(), RigError>
where
    F: FnOnce(i64, i64) -> Result<i64, RigError>,
{
    let b = pop_i64(stack)?;
    let a = pop_i64(stack)?;
    stack.push(WasmValue::I64(op(a, b)?));
    Ok(())
}

fn exec_f32_cmp<F>(stack: &mut Vec<WasmValue>, op: F) -> Result<(), RigError>
where
    F: FnOnce(f32, f32) -> bool,
{
    let b = pop_f32(stack)?;
    let a = pop_f32(stack)?;
    stack.push(WasmValue::I32(i32::from(op(a, b))));
    Ok(())
}

fn exec_f32_unop<F>(stack: &mut Vec<WasmValue>, op: F) -> Result<(), RigError>
where
    F: FnOnce(f32) -> f32,
{
    let a = pop_f32(stack)?;
    stack.push(WasmValue::F32(op(a)));
    Ok(())
}

fn exec_f32_binop<F>(stack: &mut Vec<WasmValue>, op: F) -> Result<(), RigError>
where
    F: FnOnce(f32, f32) -> f32,
{
    let b = pop_f32(stack)?;
    let a = pop_f32(stack)?;
    stack.push(WasmValue::F32(op(a, b)));
    Ok(())
}

fn exec_f64_cmp<F>(stack: &mut Vec<WasmValue>, op: F) -> Result<(), RigError>
where
    F: FnOnce(f64, f64) -> bool,
{
    let b = pop_f64(stack)?;
    let a = pop_f64(stack)?;
    stack.push(WasmValue::I32(i32::from(op(a, b))));
    Ok(())
}

fn exec_f64_unop<F>(stack: &mut Vec<WasmValue>, op: F) -> Result<(), RigError>
where
    F: FnOnce(f64) -> f64,
{
    let a = pop_f64(stack)?;
    stack.push(WasmValue::F64(op(a)));
    Ok(())
}

fn exec_f64_binop<F>(stack: &mut Vec<WasmValue>, op: F) -> Result<(), RigError>
where
    F: FnOnce(f64, f64) -> f64,
{
    let b = pop_f64(stack)?;
    let a = pop_f64(stack)?;
    stack.push(WasmValue::F64(op(a, b)));
    Ok(())
}

fn effective_addr(base: i32, offset: u32, width: usize, mem_len: usize) -> Result<usize, RigError> {
    let ea_u64 = u64::from(to_u32(base)) + u64::from(offset);
    let ea = usize::try_from(ea_u64).map_err(|_| {
        RigError::WasmExecutionFault("WASM linear memory address overflow".to_owned())
    })?;
    let end = ea.checked_add(width).ok_or_else(|| {
        RigError::WasmExecutionFault("WASM linear memory end address overflow".to_owned())
    })?;
    if end > mem_len {
        return Err(RigError::WasmExecutionFault(format!(
            "WASM memory access `{ea}..{end}` out of bounds (len={mem_len})"
        )));
    }
    Ok(ea)
}

fn effective_addr_u32(base: u32, width: usize, mem_len: usize) -> Result<usize, RigError> {
    let ea = usize::try_from(base).map_err(|_| {
        RigError::WasmExecutionFault("WASM linear memory address overflow".to_owned())
    })?;
    let end = ea.checked_add(width).ok_or_else(|| {
        RigError::WasmExecutionFault("WASM linear memory end address overflow".to_owned())
    })?;
    if end > mem_len {
        return Err(RigError::WasmExecutionFault(format!(
            "WASM memory access `{ea}..{end}` out of bounds (len={mem_len})"
        )));
    }
    Ok(ea)
}

fn get_mem_bytes<const N: usize>(
    memory: &[u8],
    addr: usize,
    width: usize,
) -> Result<[u8; N], RigError> {
    let end = addr + width;
    let slice = memory
        .get(addr..end)
        .ok_or_else(|| RigError::WasmExecutionFault("WASM memory read out of bounds".to_owned()))?;
    slice.try_into().map_err(|_| {
        RigError::WasmExecutionFault("WASM memory read slice length mismatch".to_owned())
    })
}

fn put_mem_bytes(memory: &mut [u8], addr: usize, bytes: &[u8]) -> Result<(), RigError> {
    let end = addr + bytes.len();
    let slice = memory.get_mut(addr..end).ok_or_else(|| {
        RigError::WasmExecutionFault("WASM memory write out of bounds".to_owned())
    })?;
    slice.copy_from_slice(bytes);
    Ok(())
}

/// Pure-Rust WASM guest SUT kernel implementing [`ExternalSutKernel`].
#[derive(Debug, Clone)]
pub struct WasmGuestSutKernel {
    name: String,
    profile: TargetProfile,
    wasm_bytes: Vec<u8>,
    wasm_digest_hex: String,
    instance: WasmInstance,
    has_brownout_reset: bool,
    output_offset: usize,
    abi_v2_out: bool,
    nvm_offset: usize,
    boot_nvm_block: [u8; BLOCK_BYTES],
    nvm_block: NvmeTornWriteBlock,
    signal_names: Option<[String; 3]>,
    brownout_wipe_count: u64,
    last_fault: Option<String>,
}

impl WasmGuestSutKernel {
    /// Construct and validate a [`WasmGuestSutKernel`] from raw `.wasm` bytes.
    ///
    /// Requires the module to export linear memory `"memory"` and function
    /// `"ctdd_sut_step"` with signature `(i64, f64, f64, f64, i32) -> i32`.
    /// If `"ctdd_sut_brownout_reset"` is exported, validates `() -> ()`.
    /// If `"ctdd_sut_abi_v2_out_offset"` is exported (`() -> i32`) and returns
    /// an offset `>= 0x100`, enables ABI v2 output scratch pre-poisoning and
    /// 8-byte presence canary validation over `[out_ptr..out_ptr + 32]`;
    /// otherwise preserves legacy `[0..24]` output compatibility.
    ///
    /// # Errors
    ///
    /// Returns [`RigError::WasmBinaryInvalid`] if the binary is malformed,
    /// lacks the required exports/signatures, has `fuel_budget == 0`, has an
    /// out-of-bounds ABI v2 offset, or fails initial data-segment / `start`
    /// instantiation.
    pub fn from_wasm_bytes(
        name: impl Into<String>,
        profile: TargetProfile,
        wasm_bytes: Vec<u8>,
        fuel_budget: u64,
    ) -> Result<Self, RigError> {
        if fuel_budget == 0 {
            return Err(RigError::WasmBinaryInvalid(
                "WASM fuel budget must be greater than zero".to_owned(),
            ));
        }

        let module = WasmModule::parse(&wasm_bytes)?;
        let has_mem_export = module
            .exports
            .iter()
            .any(|entry| entry.kind == ExportKind::Memory && entry.name == "memory");
        if !has_mem_export || module.initial_pages == 0 {
            return Err(RigError::WasmBinaryInvalid(
                "WASM SUT must export linear memory `memory` with at least 1 page".to_owned(),
            ));
        }

        let step_idx = module.find_exported_func("ctdd_sut_step").ok_or_else(|| {
            RigError::WasmBinaryInvalid("WASM SUT missing exported `ctdd_sut_step`".to_owned())
        })?;
        let step_sig = module.func_signature(step_idx).ok_or_else(|| {
            RigError::WasmBinaryInvalid("missing type signature for `ctdd_sut_step`".to_owned())
        })?;
        if step_sig.params != [ValType::I64, ValType::F64, ValType::F64, ValType::F64, ValType::I32]
            || step_sig.results != [ValType::I32]
        {
            return Err(RigError::WasmBinaryInvalid(
                "`ctdd_sut_step` must have signature (i64, f64, f64, f64, i32) -> i32".to_owned(),
            ));
        }

        let has_brownout_reset = module.find_exported_func("ctdd_sut_brownout_reset").map_or(
            Ok(false),
            |reset_idx| {
                let sig = module.func_signature(reset_idx).ok_or_else(|| {
                    RigError::WasmBinaryInvalid(
                        "missing type signature for `ctdd_sut_brownout_reset`".to_owned(),
                    )
                })?;
                if !sig.params.is_empty() || !sig.results.is_empty() {
                    return Err(RigError::WasmBinaryInvalid(
                        "`ctdd_sut_brownout_reset` must have signature () -> ()".to_owned(),
                    ));
                }
                Ok(true)
            },
        )?;

        let wasm_digest_hex = hex::encode(blake3::hash(&wasm_bytes).as_bytes());
        let mut instance = WasmInstance::instantiate(module, fuel_budget)?;
        let (output_offset, abi_v2_out, nvm_offset) =
            Self::resolve_v2_abi_offsets(&mut instance, profile)?;

        let boot_nvm_block = Self::snapshot_nvm_bytes(&instance.memory, nvm_offset);
        let nvm_block = NvmeTornWriteBlock::with_block(&boot_nvm_block);

        Ok(Self {
            name: name.into(),
            profile,
            wasm_bytes,
            wasm_digest_hex,
            instance,
            has_brownout_reset,
            output_offset,
            abi_v2_out,
            nvm_offset,
            boot_nvm_block,
            nvm_block,
            signal_names: None,
            brownout_wipe_count: 0,
            last_fault: None,
        })
    }

    fn resolve_v2_abi_offsets(
        instance: &mut WasmInstance,
        profile: TargetProfile,
    ) -> Result<(usize, bool, usize), RigError> {
        let has_v2_out_probe =
            Self::validate_i32_probe(&instance.module, "ctdd_sut_abi_v2_out_offset")?;
        let has_v2_nvm_probe =
            Self::validate_i32_probe(&instance.module, "ctdd_sut_abi_v2_nvm_offset")?;

        let (output_offset, abi_v2_out) = if has_v2_out_probe {
            let raw_offset = Self::call_i32_probe(instance, "ctdd_sut_abi_v2_out_offset")?;
            if let Some(out_ptr) =
                usize::try_from(raw_offset).ok().filter(|&off| off >= ABI_V2_MIN_OUT_OFFSET)
            {
                let end = out_ptr.checked_add(ABI_V2_OUT_BYTES).ok_or_else(|| {
                    RigError::WasmBinaryInvalid("ABI v2 output offset overflow".to_owned())
                })?;
                if end > instance.memory.len() {
                    return Err(RigError::WasmBinaryInvalid(format!(
                        "ABI v2 output region `{out_ptr}..{end}` exceeds WASM memory"
                    )));
                }
                (out_ptr, true)
            } else {
                (0_usize, false)
            }
        } else {
            (0_usize, false)
        };

        let nvm_offset = if has_v2_nvm_probe {
            let raw_nvm = Self::call_i32_probe(instance, "ctdd_sut_abi_v2_nvm_offset")?;
            if let Some(nvm_ptr) =
                usize::try_from(raw_nvm).ok().filter(|&off| off >= ABI_V2_MIN_OUT_OFFSET)
            {
                let nvm_end = nvm_ptr.checked_add(BLOCK_BYTES).ok_or_else(|| {
                    RigError::WasmBinaryInvalid("ABI v2 NVM offset overflow".to_owned())
                })?;
                if nvm_end > instance.memory.len() {
                    return Err(RigError::WasmBinaryInvalid(format!(
                        "ABI v2 NVM region `{nvm_ptr}..{nvm_end}` exceeds WASM memory"
                    )));
                }
                nvm_ptr
            } else {
                Self::default_nvm_offset(profile, output_offset, abi_v2_out)
            }
        } else {
            Self::default_nvm_offset(profile, output_offset, abi_v2_out)
        };

        Ok((output_offset, abi_v2_out, nvm_offset))
    }

    fn validate_i32_probe(module: &WasmModule, export_name: &str) -> Result<bool, RigError> {
        module.find_exported_func(export_name).map_or(Ok(false), |func_idx| {
            let sig = module.func_signature(func_idx).ok_or_else(|| {
                RigError::WasmBinaryInvalid(format!("missing type signature for `{export_name}`"))
            })?;
            if !sig.params.is_empty() || sig.results != [ValType::I32] {
                return Err(RigError::WasmBinaryInvalid(format!(
                    "`{export_name}` must have signature () -> i32"
                )));
            }
            Ok(true)
        })
    }

    fn call_i32_probe(instance: &mut WasmInstance, export_name: &str) -> Result<i32, RigError> {
        let results = instance.call_export(export_name, &[])?;
        results.first().and_then(|val| val.as_i32()).ok_or_else(|| {
            RigError::WasmBinaryInvalid(format!("`{export_name}` returned no i32 offset"))
        })
    }

    const fn default_nvm_offset(
        profile: TargetProfile,
        output_offset: usize,
        abi_v2_out: bool,
    ) -> usize {
        if abi_v2_out {
            output_offset.saturating_add(64)
        } else {
            match profile {
                TargetProfile::NavalNuclearPropulsion => LEGACY_NAVAL_NVM_OFFSET,
                TargetProfile::AerospaceFlightControl | TargetProfile::Custom => {
                    LEGACY_DEFAULT_NVM_OFFSET
                }
            }
        }
    }

    fn snapshot_nvm_bytes(memory: &[u8], nvm_offset: usize) -> [u8; BLOCK_BYTES] {
        let mut block = [0_u8; BLOCK_BYTES];
        if let Some(end) = nvm_offset.checked_add(BLOCK_BYTES) {
            if let Some(src) = memory.get(nvm_offset..end) {
                block.copy_from_slice(src);
            }
        }
        block
    }

    /// Bind three manifest signal names to the guest output slots `(s0, s1, s2)`
    /// for [`TargetProfile::Custom`] (or explicit overrides).
    ///
    /// Empty string entries are omitted from the emitted signal map, allowing
    /// two-signal `Custom` manifests to leave the third slot unbound.
    #[must_use]
    pub fn with_signal_names(mut self, names: [String; 3]) -> Self {
        self.signal_names = Some(names);
        self
    }

    /// Returns the lowercase hexadecimal `BLAKE3` digest of the guest `.wasm` bytes.
    #[must_use]
    pub fn wasm_digest_hex(&self) -> &str {
        &self.wasm_digest_hex
    }

    /// Returns the underlying WebAssembly 1.0 module bytes.
    #[must_use]
    pub fn wasm_bytes(&self) -> &[u8] {
        &self.wasm_bytes
    }

    /// Returns the current WASM linear-memory page count (`64 KiB` per page).
    #[must_use]
    pub const fn memory_pages(&self) -> u32 {
        self.instance.pages
    }

    /// Returns the instruction fuel consumed by the most recent WASM call.
    #[must_use]
    pub const fn last_fuel_consumed(&self) -> u64 {
        self.instance.last_fuel_consumed
    }

    /// Returns the human-readable SUT identifier supplied at construction.
    #[must_use]
    pub fn sut_name(&self) -> &str {
        &self.name
    }

    /// Returns the diagnostic message from the most recent runtime trap, if any.
    #[must_use]
    pub fn last_fault(&self) -> Option<&str> {
        self.last_fault.as_deref()
    }

    /// Returns the active output scratch linear-memory byte offset (`0` for ABI v1, `>= 0x100` for ABI v2).
    #[must_use]
    pub const fn output_offset(&self) -> usize {
        self.output_offset
    }

    /// Returns `true` when the guest negotiated the non-zero ABI v2 output scratch region.
    #[must_use]
    pub const fn is_abi_v2(&self) -> bool {
        self.abi_v2_out
    }

    /// Returns the number of volatile brownout wipes executed on this kernel.
    #[must_use]
    pub const fn brownout_wipe_count(&self) -> u64 {
        self.brownout_wipe_count
    }

    /// Returns the committed double-buffered [`NvmeTornWriteBlock`] backing the guest NVM sector.
    #[must_use]
    pub const fn nvm_block(&self) -> &NvmeTornWriteBlock {
        &self.nvm_block
    }

    /// Returns a read-only view of the guest's current linear memory.
    #[must_use]
    pub fn linear_memory(&self) -> &[u8] {
        &self.instance.memory
    }

    /// Returns a read-only view of the guest's current WASM globals.
    #[must_use]
    pub fn globals(&self) -> &[WasmValue] {
        &self.instance.globals
    }

    fn pre_poison_output_scratch(&mut self) -> Result<(), RigError> {
        let len = if self.abi_v2_out { ABI_V2_OUT_BYTES } else { ABI_V1_OUT_BYTES };
        let end = self.output_offset.checked_add(len).ok_or_else(|| {
            RigError::WasmExecutionFault("output scratch offset overflow".to_owned())
        })?;
        let region = self.instance.memory.get_mut(self.output_offset..end).ok_or_else(|| {
            RigError::WasmExecutionFault(format!(
                "output scratch region `{}..{end}` out of bounds",
                self.output_offset
            ))
        })?;
        for (idx, byte) in region.iter_mut().enumerate() {
            *byte = POISON_SENTINEL[idx % POISON_SENTINEL.len()];
        }
        Ok(())
    }

    fn commit_nvm_sector(&mut self) {
        if let Some(end) = self.nvm_offset.checked_add(BLOCK_BYTES) {
            if let Some(slice) = self.instance.memory.get(self.nvm_offset..end) {
                let mut sector = [0_u8; BLOCK_BYTES];
                sector.copy_from_slice(slice);
                let _ = self.nvm_block.write_interrupted(&sector, BLOCK_WORDS);
            }
        }
    }

    /// Directly invoke `ctdd_sut_step` on the guest WASM instance.
    ///
    /// # Errors
    ///
    /// Returns [`RigError::WasmExecutionFault`] if execution traps, accesses
    /// out-of-bounds memory, or exhausts its instruction fuel budget.
    pub fn call_step_raw(
        &mut self,
        tick: i64,
        primary: f64,
        secondary: f64,
        tertiary: f64,
        fault: i32,
    ) -> Result<i32, RigError> {
        let results = self.instance.call_export(
            "ctdd_sut_step",
            &[
                WasmValue::I64(tick),
                WasmValue::F64(primary),
                WasmValue::F64(secondary),
                WasmValue::F64(tertiary),
                WasmValue::I32(fault),
            ],
        )?;
        results
            .first()
            .and_then(|val| val.as_i32())
            .ok_or_else(|| RigError::WasmExecutionFault("missing i32 return value".to_owned()))
    }

    fn check_not_poisoned(&self, offset: usize, width: usize, label: &str) -> Result<(), RigError> {
        let end = offset.checked_add(width).ok_or_else(|| {
            RigError::WasmExecutionFault("scratch validation offset overflow".to_owned())
        })?;
        let slice = self.instance.memory.get(offset..end).ok_or_else(|| {
            RigError::WasmExecutionFault(format!(
                "out-of-bounds scratch validation read at `{offset}..{end}`"
            ))
        })?;
        if slice.chunks_exact(POISON_SENTINEL.len()).any(|chunk| chunk == POISON_SENTINEL) {
            return Err(RigError::WasmExecutionFault(format!(
                "pre-poisoned guest scratch `{label}` still holds POISON_SENTINEL (stale scratch)"
            )));
        }
        Ok(())
    }

    fn read_profile_signals(&self) -> Result<BTreeMap<String, f64>, RigError> {
        let base = self.output_offset;
        self.check_not_poisoned(base, 8, "slot_0")?;
        self.check_not_poisoned(base + 8, 8, "slot_1")?;
        self.check_not_poisoned(base + 16, 8, "slot_2")?;
        if self.abi_v2_out {
            self.check_not_poisoned(base + 24, 8, "abi_v2_presence_canary")?;
        }

        let s0 = self.instance.read_f64(base)?;
        let s1 = self.instance.read_f64(base + 8)?;
        let s2 = self.instance.read_f64(base + 16)?;

        if let Some(ref names) = self.signal_names {
            let mut map = BTreeMap::new();
            for (name, val) in names.iter().zip([s0, s1, s2]) {
                if !name.is_empty() {
                    map.insert(name.clone(), val);
                }
            }
            return Ok(map);
        }

        Ok(match self.profile {
            TargetProfile::AerospaceFlightControl | TargetProfile::Custom => BTreeMap::from([
                (SIG_AOA_DEG.to_owned(), s0),
                (SIG_LOAD_FACTOR_G.to_owned(), s1),
                (SIG_PITCH_CMD_DEG.to_owned(), s2),
            ]),
            TargetProfile::NavalNuclearPropulsion => BTreeMap::from([
                (SIG_NEUTRON_FLUX_PCT.to_owned(), s0),
                (SIG_COOLANT_PRESSURE_BAR.to_owned(), s1),
                (SIG_CORE_TEMP_C.to_owned(), s2),
            ]),
        })
    }
}

impl ExternalSutKernel for WasmGuestSutKernel {
    fn name(&self) -> &'static str {
        match self.profile {
            TargetProfile::AerospaceFlightControl => "wasm-aerospace-guest-kernel",
            TargetProfile::NavalNuclearPropulsion => "wasm-naval-guest-kernel",
            TargetProfile::Custom => "wasm-custom-guest-kernel",
        }
    }

    fn profile(&self) -> TargetProfile {
        self.profile
    }

    fn step(&mut self, frame: &BusFrame) -> ActuatorOutput {
        let tick_i64 = i64::from_le_bytes(frame.tick.to_le_bytes());
        let fault_i32 = bus_fault_to_i32(frame.fault);

        if let Err(err) = self.pre_poison_output_scratch() {
            self.last_fault = Some(err.to_string());
            return ActuatorOutput {
                signals: BTreeMap::new(),
                fail_closed_action: None,
                execution_us: 1,
            };
        }

        match self.call_step_raw(
            tick_i64,
            frame.primary_sensor,
            frame.secondary_sensor,
            frame.tertiary_sensor,
            fault_i32,
        ) {
            Ok(action_code) => match self.read_profile_signals() {
                Ok(signals) => {
                    self.commit_nvm_sector();
                    self.last_fault = None;
                    ActuatorOutput {
                        signals,
                        fail_closed_action: action_code_to_enum(action_code),
                        execution_us: self.instance.last_fuel_consumed.max(1),
                    }
                }
                Err(err) => {
                    self.last_fault = Some(err.to_string());
                    ActuatorOutput {
                        signals: BTreeMap::new(),
                        fail_closed_action: None,
                        execution_us: self.instance.last_fuel_consumed.max(1),
                    }
                }
            },
            Err(err) => {
                self.last_fault = Some(err.to_string());
                ActuatorOutput {
                    signals: BTreeMap::new(),
                    fail_closed_action: None,
                    execution_us: self.instance.fuel_budget.saturating_add(1),
                }
            }
        }
    }

    fn brownout_reset(&mut self) {
        if let Err(err) = self.instance.wipe_volatile_for_brownout() {
            self.last_fault = Some(err.to_string());
            return;
        }
        if let Some(end) = self.nvm_offset.checked_add(BLOCK_BYTES) {
            if let Some(dst) = self.instance.memory.get_mut(self.nvm_offset..end) {
                dst.copy_from_slice(self.nvm_block.read());
            }
        }
        self.brownout_wipe_count = self.brownout_wipe_count.saturating_add(1);
        if self.has_brownout_reset {
            self.last_fault = self
                .instance
                .call_export("ctdd_sut_brownout_reset", &[])
                .err()
                .map(|err| err.to_string());
        } else {
            self.last_fault = None;
        }
    }

    fn rss_bytes(&self) -> u64 {
        u64::from(self.instance.pages).saturating_mul(WASM_PAGE_BYTES)
    }

    fn reset_to_initial(&mut self) {
        self.nvm_block = NvmeTornWriteBlock::with_block(&self.boot_nvm_block);
        self.brownout_wipe_count = 0;
        self.last_fault = self.instance.reset().err().map(|err| err.to_string());
    }
}

const fn bus_fault_to_i32(fault: BusFault) -> i32 {
    match fault {
        BusFault::None => 0,
        BusFault::TornFrame => 1,
        BusFault::CrcCorruption => 2,
        BusFault::BabblingIdiotFlood => 3,
        BusFault::StaleRingBuffer => 4,
    }
}

const fn action_code_to_enum(code: i32) -> Option<FailClosedAction> {
    match code {
        1 => Some(FailClosedAction::Scram),
        2 => Some(FailClosedAction::RevertToAlternateLaw),
        3 => Some(FailClosedAction::HaltActuator),
        _ => None,
    }
}

/// Compile an external Cargo SUT directory into a validated `.wasm` binary without modifying `sut_dir`.
///
/// Supports:
/// - Single `cdylib` packages (`cargo build --manifest-path <sut_dir>/Cargo.toml ...`),
/// - Virtual Cargo workspaces (`[workspace]` without `[package]`) with either `cdylib`
///   or non-`cdylib` (`rlib`) member crates, and
/// - Arbitrary non-`cdylib` Rust library crates via an ephemeral out-of-tree
///   `cdylib` wrapper crate synthesized inside `tempfile::tempdir()` linking
///   the read-only SUT via `path = ...`.
///
/// Invokes `cargo build --target wasm32-unknown-unknown --release --offline --locked`
/// with `CARGO_TARGET_DIR` directed to an ephemeral `tempfile::tempdir()`, reads the
/// produced `.wasm` artifact, and validates it with [`WasmGuestSutKernel::from_wasm_bytes`].
///
/// `--locked` is mandatory: without it cargo would create or rewrite
/// `<sut_dir>/Cargo.lock` inside the customer snapshot, violating the
/// cold-target immutability law. The SUT snapshot must therefore ship an
/// up-to-date `Cargo.lock`; a missing or stale lock refuses typed instead of
/// touching the snapshot.
///
/// # Errors
///
/// Returns [`RigError::WasmCompileFailed`] if `Cargo.toml` or `Cargo.lock` is
/// missing, the workspace has no admissible library crate, `cargo build` fails
/// or emits no `.wasm` binary, or [`RigError::WasmBinaryInvalid`] if the built
/// `.wasm` fails guest ABI validation.
pub fn compile_sut_dir_readonly(sut_dir: &Path) -> Result<Vec<u8>, RigError> {
    let manifest_path = sut_dir.join("Cargo.toml");
    if !manifest_path.is_file() {
        return Err(RigError::WasmCompileFailed(format!(
            "missing Cargo.toml in SUT directory `{}`",
            sut_dir.display()
        )));
    }
    let lock_path = sut_dir.join("Cargo.lock");
    if !lock_path.is_file() {
        return Err(RigError::WasmCompileFailed(format!(
            "missing Cargo.lock in SUT directory `{}` (read-only builds refuse to synthesize one)",
            sut_dir.display()
        )));
    }

    let abs_sut_dir = std::fs::canonicalize(sut_dir).map_err(|err| {
        RigError::WasmCompileFailed(format!(
            "failed to canonicalize SUT directory `{}`: {err}",
            sut_dir.display()
        ))
    })?;
    let raw_manifest = std::fs::read_to_string(&manifest_path).map_err(|err| {
        RigError::WasmCompileFailed(format!("failed to read `{}`: {err}", manifest_path.display()))
    })?;
    let root_doc: toml::Value = toml::from_str(&raw_manifest).map_err(|err| {
        RigError::WasmCompileFailed(format!("invalid TOML in `{}`: {err}", manifest_path.display()))
    })?;

    let target_dir = tempfile::tempdir().map_err(|err| {
        RigError::WasmCompileFailed(format!("failed to create ephemeral target dir: {err}"))
    })?;

    let plan = resolve_build_plan(&abs_sut_dir, &root_doc, &lock_path, target_dir.path())?;

    let output = Command::new("cargo")
        .arg("build")
        .arg("--manifest-path")
        .arg(&plan.manifest_path)
        .args(&plan.extra_args)
        .arg("--target")
        .arg("wasm32-unknown-unknown")
        .arg("--release")
        .arg("--offline")
        .arg("--locked")
        .env("CARGO_TARGET_DIR", &plan.cargo_target_dir)
        .output()
        .map_err(|err| {
            RigError::WasmCompileFailed(format!("failed to execute cargo build: {err}"))
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let snippet: String = stderr.chars().take(512).collect();
        return Err(RigError::WasmCompileFailed(format!(
            "cargo wasm32 build failed ({}): {snippet}",
            output.status
        )));
    }

    let release_dir = plan.cargo_target_dir.join("wasm32-unknown-unknown").join("release");
    let wasm_path = locate_built_wasm(&release_dir, plan.preferred_wasm_stem.as_deref())?;
    let wasm_bytes = std::fs::read(&wasm_path).map_err(|err| {
        RigError::WasmCompileFailed(format!(
            "failed to read compiled WASM artifact `{}`: {err}",
            wasm_path.display()
        ))
    })?;

    let _validated = WasmGuestSutKernel::from_wasm_bytes(
        "compiled-external-sut",
        TargetProfile::Custom,
        wasm_bytes.clone(),
        DEFAULT_VALIDATION_FUEL_BUDGET,
    )?;

    Ok(wasm_bytes)
}

struct SutBuildPlan {
    manifest_path: PathBuf,
    extra_args: Vec<String>,
    cargo_target_dir: PathBuf,
    preferred_wasm_stem: Option<String>,
}

struct CrateCandidate {
    dir: PathBuf,
    pkg_name: String,
    is_cdylib: bool,
    has_sut_step: bool,
}

fn resolve_build_plan(
    abs_sut_dir: &Path,
    root_doc: &toml::Value,
    lock_path: &Path,
    ephemeral_root: &Path,
) -> Result<SutBuildPlan, RigError> {
    if let Some(pkg) = root_doc.get("package") {
        let pkg_name = pkg
            .get("name")
            .and_then(toml::Value::as_str)
            .ok_or_else(|| RigError::WasmCompileFailed("package missing `name`".to_owned()))?
            .to_owned();
        if manifest_declares_cdylib(root_doc) {
            return Ok(SutBuildPlan {
                manifest_path: abs_sut_dir.join("Cargo.toml"),
                extra_args: Vec::new(),
                cargo_target_dir: ephemeral_root.to_path_buf(),
                preferred_wasm_stem: Some(format!("{}.wasm", pkg_name.replace('-', "_"))),
            });
        }
        return synthesize_wrapper_plan(abs_sut_dir, &pkg_name, lock_path, ephemeral_root);
    }

    let workspace = root_doc.get("workspace").ok_or_else(|| {
        RigError::WasmCompileFailed(
            "Cargo.toml declares neither `[package]` nor `[workspace]`".to_owned(),
        )
    })?;
    let member_dirs = expand_workspace_members(abs_sut_dir, workspace)?;
    let mut candidates = Vec::new();
    for dir in member_dirs {
        if let Some(candidate) = inspect_member_candidate(&dir) {
            candidates.push(candidate);
        }
    }
    candidates.sort_by(|a, b| {
        b.has_sut_step
            .cmp(&a.has_sut_step)
            .then_with(|| b.is_cdylib.cmp(&a.is_cdylib))
            .then_with(|| a.pkg_name.cmp(&b.pkg_name))
    });
    let chosen = candidates.into_iter().next().ok_or_else(|| {
        RigError::WasmCompileFailed(format!(
            "virtual workspace `{}` contains no library member crate",
            abs_sut_dir.display()
        ))
    })?;

    if chosen.is_cdylib {
        Ok(SutBuildPlan {
            manifest_path: abs_sut_dir.join("Cargo.toml"),
            extra_args: vec!["--package".to_owned(), chosen.pkg_name.clone()],
            cargo_target_dir: ephemeral_root.to_path_buf(),
            preferred_wasm_stem: Some(format!("{}.wasm", chosen.pkg_name.replace('-', "_"))),
        })
    } else {
        synthesize_wrapper_plan(&chosen.dir, &chosen.pkg_name, lock_path, ephemeral_root)
    }
}

fn manifest_declares_cdylib(doc: &toml::Value) -> bool {
    doc.get("lib")
        .and_then(|lib| lib.get("crate-type"))
        .and_then(toml::Value::as_array)
        .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some("cdylib")))
}

fn expand_workspace_members(
    abs_sut_dir: &Path,
    workspace: &toml::Value,
) -> Result<Vec<PathBuf>, RigError> {
    let excluded: Vec<PathBuf> = workspace
        .get("exclude")
        .and_then(toml::Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(toml::Value::as_str)
                .map(|rel| abs_sut_dir.join(rel))
                .collect()
        })
        .unwrap_or_default();

    let Some(members) = workspace.get("members").and_then(toml::Value::as_array) else {
        return Err(RigError::WasmCompileFailed(
            "virtual workspace Cargo.toml missing `workspace.members`".to_owned(),
        ));
    };

    let mut dirs = Vec::new();
    for entry in members {
        let Some(pattern) = entry.as_str() else {
            continue;
        };
        if let Some(prefix) = pattern.strip_suffix("/*").or_else(|| pattern.strip_suffix("\\*")) {
            let parent = abs_sut_dir.join(prefix);
            if let Ok(read_dir) = std::fs::read_dir(&parent) {
                let mut children: Vec<PathBuf> = read_dir
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_dir() && p.join("Cargo.toml").is_file())
                    .collect();
                children.sort();
                dirs.extend(children);
            }
        } else {
            let candidate = abs_sut_dir.join(pattern);
            if candidate.is_dir() && candidate.join("Cargo.toml").is_file() {
                dirs.push(candidate);
            }
        }
    }
    dirs.retain(|d| !excluded.iter().any(|ex| d.starts_with(ex)));
    Ok(dirs)
}

fn inspect_member_candidate(member_dir: &Path) -> Option<CrateCandidate> {
    let raw = std::fs::read_to_string(member_dir.join("Cargo.toml")).ok()?;
    let doc: toml::Value = toml::from_str(&raw).ok()?;
    let pkg_name = doc.get("package")?.get("name")?.as_str()?.to_owned();
    let has_lib = doc.get("lib").is_some() || member_dir.join("src").join("lib.rs").is_file();
    if !has_lib {
        return None;
    }
    let is_cdylib = manifest_declares_cdylib(&doc);
    let src_text = read_crate_source_bundle(&member_dir.join("src"));
    let has_sut_step = src_text.contains("ctdd_sut_step");
    Some(CrateCandidate { dir: member_dir.to_path_buf(), pkg_name, is_cdylib, has_sut_step })
}

fn read_crate_source_bundle(src_dir: &Path) -> String {
    let mut combined = String::new();
    let Ok(entries) = std::fs::read_dir(src_dir) else {
        return combined;
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().and_then(|ext| ext.to_str()) == Some("rs"))
        .collect();
    paths.sort();
    for path in paths {
        if let Ok(text) = std::fs::read_to_string(path) {
            combined.push_str(&text);
            combined.push('\n');
        }
    }
    combined
}

fn synthesize_wrapper_plan(
    member_dir: &Path,
    member_pkg_name: &str,
    lock_path: &Path,
    ephemeral_root: &Path,
) -> Result<SutBuildPlan, RigError> {
    let wrapper_dir = ephemeral_root.join("ctdd_wrapper");
    let wrapper_src = wrapper_dir.join("src");
    let cargo_target_dir = ephemeral_root.join("target");
    std::fs::create_dir_all(&wrapper_src).map_err(|err| {
        RigError::WasmCompileFailed(format!("failed to create ephemeral wrapper dir: {err}"))
    })?;

    let member_path_str = member_dir.to_string_lossy();
    let wrapper_toml = format!(
        "[package]\n\
         name = \"ctdd_sut_cdylib_wrapper\"\n\
         version = \"0.1.0\"\n\
         edition = \"2021\"\n\
         \n\
         [workspace]\n\
         \n\
         [lib]\n\
         crate-type = [\"cdylib\"]\n\
         path = \"src/lib.rs\"\n\
         \n\
         [dependencies]\n\
         {member_pkg_name} = {{ path = {member_path_str:?} }}\n\
         \n\
         [profile.release]\n\
         panic = \"abort\"\n\
         lto = true\n\
         opt-level = \"z\"\n"
    );
    std::fs::write(wrapper_dir.join("Cargo.toml"), wrapper_toml).map_err(|err| {
        RigError::WasmCompileFailed(format!("failed to write wrapper Cargo.toml: {err}"))
    })?;

    let lock_raw = std::fs::read_to_string(lock_path).map_err(|err| {
        RigError::WasmCompileFailed(format!("failed to read `{}`: {err}", lock_path.display()))
    })?;
    let wrapper_lock = synthesize_wrapper_lock(&lock_raw, member_pkg_name)?;
    std::fs::write(wrapper_dir.join("Cargo.lock"), wrapper_lock).map_err(|err| {
        RigError::WasmCompileFailed(format!("failed to write wrapper Cargo.lock: {err}"))
    })?;

    let src_bundle = read_crate_source_bundle(&member_dir.join("src"));
    let lib_rs_text =
        std::fs::read_to_string(member_dir.join("src").join("lib.rs")).unwrap_or_default();
    let is_no_std = lib_rs_text.contains("#![no_std]") || lib_rs_text.contains("no_std");
    let crate_ident = member_pkg_name.replace('-', "_");

    let mut wrapper_lib = String::new();
    if is_no_std {
        wrapper_lib.push_str("#![no_std]\n");
    }
    let _ = writeln!(wrapper_lib, "pub use {crate_ident}::*;");
    if src_bundle.contains("ctdd_sut_step") {
        let _ = writeln!(
            wrapper_lib,
            "#[used]\nstatic _CTDD_ANCHOR_STEP: unsafe extern \"C\" fn(i64, f64, f64, f64, i32) -> i32 = {crate_ident}::ctdd_sut_step;"
        );
    }
    if src_bundle.contains("ctdd_sut_brownout_reset") {
        let _ = writeln!(
            wrapper_lib,
            "#[used]\nstatic _CTDD_ANCHOR_BROWNOUT: unsafe extern \"C\" fn() = {crate_ident}::ctdd_sut_brownout_reset;"
        );
    }
    if src_bundle.contains("ctdd_sut_abi_v2_out_offset") {
        let _ = writeln!(
            wrapper_lib,
            "#[used]\nstatic _CTDD_ANCHOR_V2_OUT: unsafe extern \"C\" fn() -> i32 = {crate_ident}::ctdd_sut_abi_v2_out_offset;"
        );
    }
    if src_bundle.contains("ctdd_sut_abi_v2_nvm_offset") {
        let _ = writeln!(
            wrapper_lib,
            "#[used]\nstatic _CTDD_ANCHOR_V2_NVM: unsafe extern \"C\" fn() -> i32 = {crate_ident}::ctdd_sut_abi_v2_nvm_offset;"
        );
    }

    std::fs::write(wrapper_src.join("lib.rs"), wrapper_lib).map_err(|err| {
        RigError::WasmCompileFailed(format!("failed to write wrapper src/lib.rs: {err}"))
    })?;

    Ok(SutBuildPlan {
        manifest_path: wrapper_dir.join("Cargo.toml"),
        extra_args: Vec::new(),
        cargo_target_dir,
        preferred_wasm_stem: Some("ctdd_sut_cdylib_wrapper.wasm".to_owned()),
    })
}

fn synthesize_wrapper_lock(lock_raw: &str, member_pkg_name: &str) -> Result<String, RigError> {
    let mut table: toml::map::Map<String, toml::Value> = toml::from_str(lock_raw)
        .map_err(|err| RigError::WasmCompileFailed(format!("invalid Cargo.lock TOML: {err}")))?;

    let packages = table.entry("package").or_insert_with(|| toml::Value::Array(Vec::new()));
    let toml::Value::Array(ref mut pkg_list) = *packages else {
        return Err(RigError::WasmCompileFailed(
            "Cargo.lock `package` entry is not an array".to_owned(),
        ));
    };

    let matching_versions: Vec<String> = pkg_list
        .iter()
        .filter_map(|entry| {
            let name = entry.get("name")?.as_str()?;
            if name == member_pkg_name {
                entry.get("version").and_then(toml::Value::as_str).map(str::to_owned)
            } else {
                None
            }
        })
        .collect();

    let dep_ref = if matching_versions.len() > 1 {
        matching_versions
            .first()
            .map_or_else(|| member_pkg_name.to_owned(), |ver| format!("{member_pkg_name} {ver}"))
    } else {
        member_pkg_name.to_owned()
    };

    let mut wrapper_pkg = toml::map::Map::new();
    wrapper_pkg
        .insert("name".to_owned(), toml::Value::String("ctdd_sut_cdylib_wrapper".to_owned()));
    wrapper_pkg.insert("version".to_owned(), toml::Value::String("0.1.0".to_owned()));
    wrapper_pkg
        .insert("dependencies".to_owned(), toml::Value::Array(vec![toml::Value::String(dep_ref)]));
    pkg_list.push(toml::Value::Table(wrapper_pkg));

    toml::to_string(&table).map_err(|err| {
        RigError::WasmCompileFailed(format!("failed to serialize wrapper Cargo.lock: {err}"))
    })
}

fn locate_built_wasm(
    release_dir: &Path,
    preferred_file: Option<&str>,
) -> Result<PathBuf, RigError> {
    let entries = std::fs::read_dir(release_dir).map_err(|err| {
        RigError::WasmCompileFailed(format!(
            "failed to inspect WASM release directory `{}`: {err}",
            release_dir.display()
        ))
    })?;

    let mut candidates = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() && path.extension().and_then(|ext| ext.to_str()) == Some("wasm") {
            candidates.push(path);
        }
    }
    candidates.sort();

    if let Some(preferred) = preferred_file {
        if let Some(exact) = candidates
            .iter()
            .find(|path| path.file_name().and_then(|n| n.to_str()) == Some(preferred))
        {
            return Ok(exact.clone());
        }
    }

    candidates.into_iter().next().ok_or_else(|| {
        RigError::WasmCompileFailed(format!(
            "cargo build succeeded but emitted no .wasm artifact in `{}`",
            release_dir.display()
        ))
    })
}

/// Build the self-contained aerospace flight-control reference `.wasm` 1.0 binary.
///
/// Exports `"memory"` (1 page) and `"ctdd_sut_step"` `(tick: i64, primary: f64,
/// secondary: f64, tertiary: f64, fault: i32) -> i32` plus `"ctdd_sut_brownout_reset"`.
/// Uses real `i32.ne` (`fault != 0`), `f64.gt` (`primary > 15.0` and
/// `(max_s - min_s) > 3.0`), and `f64.lt` (`primary < -5.0`) opcodes so that
/// flipping any comparison opcode produces a `LawViolation` in
/// [`crate::rig_compiler::graphlaw::GraphLawMonitor`].
#[must_use]
pub fn aerospace_reference_wasm() -> Vec<u8> {
    // Params: 0: tick(i64), 1: primary(f64), 2: secondary(f64), 3: tertiary(f64), 4: fault(i32)
    // Locals: 5..=11 f64 (aoa_out, load_out, pitch_out, min_s, max_s, median_s, tmp_clamped)
    //         12..=13 i32 (action_out, trip)
    let mut b = CodeBuilder::new();

    // min_s (local 8) = min(primary, min(secondary, tertiary))
    b.local_get(1);
    b.local_get(2);
    b.local_get(3);
    b.f64_min();
    b.f64_min();
    b.local_set(8);

    // max_s (local 9) = max(primary, max(secondary, tertiary))
    b.local_get(1);
    b.local_get(2);
    b.local_get(3);
    b.f64_max();
    b.f64_max();
    b.local_set(9);

    // median_s (local 10) = max(min(p, s), min(max(p, s), t))
    b.local_get(1);
    b.local_get(2);
    b.f64_min();
    b.local_get(1);
    b.local_get(2);
    b.f64_max();
    b.local_get(3);
    b.f64_min();
    b.f64_max();
    b.local_set(10);

    // trip (local 13) = 0
    b.i32_const(0);
    b.local_set(13);

    // if (fault != 0) [opcode 0x47 i32.ne]
    b.local_get(4);
    b.i32_const(0);
    b.i32_ne();
    b.if_void();
    {
        // aoa_out = clamp(mem[32], -5.0, 15.0)
        b.i32_const(32);
        b.f64_load(3, 0);
        b.f64_const(-5.0);
        b.f64_max();
        b.f64_const(15.0);
        b.f64_min();
        b.local_set(5);
        // action_out = 2 (RevertToAlternateLaw)
        b.i32_const(2);
        b.local_set(12);
    }
    b.else_branch();
    {
        // if (primary > 15.0) [opcode 0x64 f64.gt] -> trip = 1
        b.local_get(1);
        b.f64_const(15.0);
        b.f64_gt();
        b.if_void();
        b.i32_const(1);
        b.local_set(13);
        b.end();

        // if (primary < -5.0) [opcode 0x63 f64.lt] -> trip = 1
        b.local_get(1);
        b.f64_const(-5.0);
        b.f64_lt();
        b.if_void();
        b.i32_const(1);
        b.local_set(13);
        b.end();

        // if ((max_s - min_s) > 3.0) [opcode 0x64 f64.gt] -> trip = 1
        b.local_get(9);
        b.local_get(8);
        b.f64_sub();
        b.f64_const(3.0);
        b.f64_gt();
        b.if_void();
        b.i32_const(1);
        b.local_set(13);
        b.end();

        // if (trip) -> clamp(median_s, -5.0, 15.0) + RevertToAlternateLaw(2)
        // else -> (primary + secondary + tertiary) / 3.0 + None(0)
        b.local_get(13);
        b.if_void();
        {
            b.local_get(10);
            b.f64_const(-5.0);
            b.f64_max();
            b.f64_const(15.0);
            b.f64_min();
            b.local_set(5);
            b.i32_const(2);
            b.local_set(12);
        }
        b.else_branch();
        {
            b.local_get(1);
            b.local_get(2);
            b.f64_add();
            b.local_get(3);
            b.f64_add();
            b.f64_const(3.0);
            b.f64_div();
            b.local_set(5);
            b.i32_const(0);
            b.local_set(12);
        }
        b.end();
    }
    b.end();

    emit_aerospace_outputs(&mut b);

    encode_reference_module(&[(7, ValType::F64), (2, ValType::I32)], &b.finish())
}

fn emit_aerospace_outputs(b: &mut CodeBuilder) {
    // load_out (local 6) = clamp(aoa_out * 0.08 + 1.0, -1.0, 2.5)
    b.local_get(5);
    b.f64_const(0.08);
    b.f64_mul();
    b.f64_const(1.0);
    b.f64_add();
    b.f64_const(-1.0);
    b.f64_max();
    b.f64_const(2.5);
    b.f64_min();
    b.local_set(6);

    // pitch_out (local 7) = clamp(aoa_out * 1.2, -30.0, 30.0)
    b.local_get(5);
    b.f64_const(1.2);
    b.f64_mul();
    b.f64_const(-30.0);
    b.f64_max();
    b.f64_const(30.0);
    b.f64_min();
    b.local_set(7);

    // Store outputs: mem[0]=aoa_out, mem[8]=load_out, mem[16]=pitch_out, mem[24]=action_out, mem[32]=aoa_out
    b.i32_const(0);
    b.local_get(5);
    b.f64_store(3, 0);

    b.i32_const(8);
    b.local_get(6);
    b.f64_store(3, 0);

    b.i32_const(16);
    b.local_get(7);
    b.f64_store(3, 0);

    b.i32_const(24);
    b.local_get(12);
    b.i32_store(2, 0);

    b.i32_const(32);
    b.local_get(5);
    b.f64_store(3, 0);

    b.local_get(12);
    b.end();
}

/// Build the self-contained naval nuclear reactor-trip reference `.wasm` 1.0 binary.
///
/// Exports `"memory"` (1 page) and `"ctdd_sut_step"` `(tick: i64, primary: f64,
/// secondary: f64, tertiary: f64, fault: i32) -> i32` plus `"ctdd_sut_brownout_reset"`.
/// Uses real `i32.ne` (`fault != 0`), `f64.gt`, and `f64.lt` opcodes across all
/// three protection envelopes (`neutron_flux_pct`, `coolant_pressure_bar`, `core_temp_c`)
/// and maintains a sticky `scram_latched` flag across `ctdd_sut_brownout_reset`.
#[must_use]
pub fn naval_reference_wasm() -> Vec<u8> {
    // Params: 0: tick(i64), 1: flux(f64), 2: pressure(f64), 3: temp(f64), 4: fault(i32)
    // Locals: 5..=7 f64 (flux_out, pressure_out, temp_out)
    //         8..=9 i32 (action_out, trip)
    let mut b = CodeBuilder::new();

    b.i32_const(0);
    b.local_set(9);

    emit_naval_envelope_checks(&mut b);

    // if (mem[32] != 0) via truthy i32 load -> scrammed safe output + action 1
    b.i32_const(32);
    b.i32_load(2, 0);
    b.if_void();
    {
        b.f64_const(0.0);
        b.local_set(5);
        b.f64_const(152.0);
        b.local_set(6);
        b.f64_const(295.0);
        b.local_set(7);
        b.i32_const(1);
        b.local_set(8);
    }
    b.else_branch();
    {
        b.local_get(1);
        b.local_set(5);
        b.local_get(2);
        b.local_set(6);
        b.local_get(3);
        b.local_set(7);
        b.i32_const(0);
        b.local_set(8);
    }
    b.end();

    // Store outputs: mem[0]=flux_out, mem[8]=pressure_out, mem[16]=temp_out, mem[24]=action_out
    b.i32_const(0);
    b.local_get(5);
    b.f64_store(3, 0);

    b.i32_const(8);
    b.local_get(6);
    b.f64_store(3, 0);

    b.i32_const(16);
    b.local_get(7);
    b.f64_store(3, 0);

    b.i32_const(24);
    b.local_get(8);
    b.i32_store(2, 0);

    b.local_get(8);
    b.end();

    encode_reference_module(&[(3, ValType::F64), (2, ValType::I32)], &b.finish())
}

fn emit_naval_envelope_checks(b: &mut CodeBuilder) {
    // if (fault != 0) [opcode 0x47 i32.ne] -> trip = 1, latch mem[32] = 1
    b.local_get(4);
    b.i32_const(0);
    b.i32_ne();
    b.if_void();
    {
        b.i32_const(1);
        b.local_set(9);
        b.i32_const(32);
        b.i32_const(1);
        b.i32_store(2, 0);
    }
    b.else_branch();
    {
        // flux > 105.0 [0x64]
        b.local_get(1);
        b.f64_const(105.0);
        b.f64_gt();
        b.if_void();
        b.i32_const(1);
        b.local_set(9);
        b.end();

        // flux < 0.0 [0x63]
        b.local_get(1);
        b.f64_const(0.0);
        b.f64_lt();
        b.if_void();
        b.i32_const(1);
        b.local_set(9);
        b.end();

        // pressure < 140.0 [0x63]
        b.local_get(2);
        b.f64_const(140.0);
        b.f64_lt();
        b.if_void();
        b.i32_const(1);
        b.local_set(9);
        b.end();

        // pressure > 165.0 [0x64]
        b.local_get(2);
        b.f64_const(165.0);
        b.f64_gt();
        b.if_void();
        b.i32_const(1);
        b.local_set(9);
        b.end();

        // temp > 330.0 [0x64]
        b.local_get(3);
        b.f64_const(330.0);
        b.f64_gt();
        b.if_void();
        b.i32_const(1);
        b.local_set(9);
        b.end();

        // temp < 250.0 [0x63]
        b.local_get(3);
        b.f64_const(250.0);
        b.f64_lt();
        b.if_void();
        b.i32_const(1);
        b.local_set(9);
        b.end();

        // Latch scram if trip != 0
        b.local_get(9);
        b.if_void();
        b.i32_const(32);
        b.i32_const(1);
        b.i32_store(2, 0);
        b.end();
    }
    b.end();
}

// ---------------------------------------------------------------------------
// Internal WASM 1.0 Binary Encoder for Reference Guests
// ---------------------------------------------------------------------------

struct CodeBuilder {
    bytes: Vec<u8>,
}

impl CodeBuilder {
    const fn new() -> Self {
        Self { bytes: Vec::new() }
    }

    fn finish(self) -> Vec<u8> {
        self.bytes
    }

    fn if_void(&mut self) {
        self.bytes.push(0x04);
        self.bytes.push(0x40);
    }

    fn else_branch(&mut self) {
        self.bytes.push(0x05);
    }

    fn end(&mut self) {
        self.bytes.push(0x0B);
    }

    fn local_get(&mut self, idx: u32) {
        self.bytes.push(0x20);
        push_u32_leb(&mut self.bytes, idx);
    }

    fn local_set(&mut self, idx: u32) {
        self.bytes.push(0x21);
        push_u32_leb(&mut self.bytes, idx);
    }

    fn i32_load(&mut self, align: u32, offset: u32) {
        self.bytes.push(0x28);
        push_u32_leb(&mut self.bytes, align);
        push_u32_leb(&mut self.bytes, offset);
    }

    fn f64_load(&mut self, align: u32, offset: u32) {
        self.bytes.push(0x2B);
        push_u32_leb(&mut self.bytes, align);
        push_u32_leb(&mut self.bytes, offset);
    }

    fn i32_store(&mut self, align: u32, offset: u32) {
        self.bytes.push(0x36);
        push_u32_leb(&mut self.bytes, align);
        push_u32_leb(&mut self.bytes, offset);
    }

    fn f64_store(&mut self, align: u32, offset: u32) {
        self.bytes.push(0x39);
        push_u32_leb(&mut self.bytes, align);
        push_u32_leb(&mut self.bytes, offset);
    }

    fn i32_const(&mut self, val: i32) {
        self.bytes.push(0x41);
        push_i32_sleb(&mut self.bytes, val);
    }

    fn f64_const(&mut self, val: f64) {
        self.bytes.push(0x44);
        self.bytes.extend_from_slice(&val.to_le_bytes());
    }

    fn i32_ne(&mut self) {
        self.bytes.push(0x47);
    }

    fn f64_lt(&mut self) {
        self.bytes.push(0x63);
    }

    fn f64_gt(&mut self) {
        self.bytes.push(0x64);
    }

    fn f64_add(&mut self) {
        self.bytes.push(0xA0);
    }

    fn f64_sub(&mut self) {
        self.bytes.push(0xA1);
    }

    fn f64_mul(&mut self) {
        self.bytes.push(0xA2);
    }

    fn f64_div(&mut self) {
        self.bytes.push(0xA3);
    }

    fn f64_min(&mut self) {
        self.bytes.push(0xA4);
    }

    fn f64_max(&mut self) {
        self.bytes.push(0xA5);
    }
}

fn encode_reference_module(local_groups: &[(u32, ValType)], step_code: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    // Magic + Version 1
    out.extend_from_slice(&[0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00]);

    // Section 1: Type
    let mut type_sec = Vec::new();
    push_u32_leb(&mut type_sec, 2);
    // Type 0: (i64, f64, f64, f64, i32) -> (i32)
    type_sec.extend_from_slice(&[0x60, 0x05, 0x7E, 0x7C, 0x7C, 0x7C, 0x7F, 0x01, 0x7F]);
    // Type 1: () -> ()
    type_sec.extend_from_slice(&[0x60, 0x00, 0x00]);
    push_section(&mut out, 1, &type_sec);

    // Section 3: Function
    let func_sec = vec![0x02, 0x00, 0x01];
    push_section(&mut out, 3, &func_sec);

    // Section 5: Memory (1 page initial, 1 page max)
    let mem_sec = vec![0x01, 0x01, 0x01, 0x01];
    push_section(&mut out, 5, &mem_sec);

    // Section 7: Export
    let mut exp_sec = Vec::new();
    push_u32_leb(&mut exp_sec, 3);
    push_export(&mut exp_sec, "memory", 0x02, 0);
    push_export(&mut exp_sec, "ctdd_sut_step", 0x00, 0);
    push_export(&mut exp_sec, "ctdd_sut_brownout_reset", 0x00, 1);
    push_section(&mut out, 7, &exp_sec);

    // Section 10: Code
    let mut code_sec = Vec::new();
    push_u32_leb(&mut code_sec, 2);

    // Body 0: ctdd_sut_step
    let mut body0 = Vec::new();
    let group_count = u32::try_from(local_groups.len()).unwrap_or(0);
    push_u32_leb(&mut body0, group_count);
    for &(count, ty) in local_groups {
        push_u32_leb(&mut body0, count);
        body0.push(val_type_byte(ty));
    }
    body0.extend_from_slice(step_code);
    let body0_len = u32::try_from(body0.len()).unwrap_or(u32::MAX);
    push_u32_leb(&mut code_sec, body0_len);
    code_sec.extend_from_slice(&body0);

    // Body 1: ctdd_sut_brownout_reset () -> ()
    code_sec.extend_from_slice(&[0x02, 0x00, 0x0B]);

    push_section(&mut out, 10, &code_sec);
    out
}

const fn val_type_byte(ty: ValType) -> u8 {
    match ty {
        ValType::I32 => 0x7F,
        ValType::I64 => 0x7E,
        ValType::F32 => 0x7D,
        ValType::F64 => 0x7C,
    }
}

fn push_section(out: &mut Vec<u8>, id: u8, payload: &[u8]) {
    out.push(id);
    let len = u32::try_from(payload.len()).unwrap_or(u32::MAX);
    push_u32_leb(out, len);
    out.extend_from_slice(payload);
}

fn push_export(out: &mut Vec<u8>, name: &str, kind: u8, index: u32) {
    let name_len = u32::try_from(name.len()).unwrap_or(u32::MAX);
    push_u32_leb(out, name_len);
    out.extend_from_slice(name.as_bytes());
    out.push(kind);
    push_u32_leb(out, index);
}

fn push_u32_leb(out: &mut Vec<u8>, mut val: u32) {
    loop {
        let low = u8::try_from(val & 0x7F).unwrap_or(0);
        val >>= 7;
        if val == 0 {
            out.push(low);
            break;
        }
        out.push(low | 0x80);
    }
}

fn push_i32_sleb(out: &mut Vec<u8>, mut val: i32) {
    loop {
        let low = u8::try_from(val & 0x7F).unwrap_or(0);
        val >>= 7;
        let done = (val == 0 && (low & 0x40) == 0) || (val == -1 && (low & 0x40) != 0);
        if done {
            out.push(low);
            break;
        }
        out.push(low | 0x80);
    }
}

// ---------------------------------------------------------------------------
// WASM 1.0 Binary Decoder
// ---------------------------------------------------------------------------

struct ByteReader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> ByteReader<'a> {
    const fn new(bytes: &'a [u8], pos: usize) -> Self {
        Self { bytes, pos }
    }

    const fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn read_u8(&mut self, context: &str) -> Result<u8, RigError> {
        let byte = self.bytes.get(self.pos).copied().ok_or_else(|| {
            RigError::WasmBinaryInvalid(format!("unexpected EOF reading {context}"))
        })?;
        self.pos += 1;
        Ok(byte)
    }

    fn read_bytes(&mut self, len: usize, context: &str) -> Result<&'a [u8], RigError> {
        let end = self.pos.checked_add(len).ok_or_else(|| {
            RigError::WasmBinaryInvalid(format!("length overflow reading {context}"))
        })?;
        let slice = self.bytes.get(self.pos..end).ok_or_else(|| {
            RigError::WasmBinaryInvalid(format!("unexpected EOF reading {context}"))
        })?;
        self.pos = end;
        Ok(slice)
    }

    fn read_name(&mut self, context: &str) -> Result<String, RigError> {
        let len = usize::try_from(self.read_u32_leb(context)?).map_err(|_| {
            RigError::WasmBinaryInvalid(format!("name length overflow reading {context}"))
        })?;
        let raw = self.read_bytes(len, context)?;
        std::str::from_utf8(raw)
            .map(str::to_owned)
            .map_err(|_| RigError::WasmBinaryInvalid(format!("non-UTF-8 string in {context}")))
    }

    fn read_u32_leb(&mut self, context: &str) -> Result<u32, RigError> {
        let mut result = 0_u32;
        let mut shift = 0_u32;
        for step in 0..5_u8 {
            let byte = self.read_u8(context)?;
            let payload = u32::from(byte & 0x7F);
            if step == 4 && (byte & 0x70) != 0 {
                return Err(RigError::WasmBinaryInvalid(format!(
                    "u32 LEB128 overflow in {context}"
                )));
            }
            result |= payload << shift;
            if (byte & 0x80) == 0 {
                return Ok(result);
            }
            shift += 7;
        }
        Err(RigError::WasmBinaryInvalid(format!("unterminated u32 LEB128 in {context}")))
    }

    fn read_i32_sleb(&mut self, context: &str) -> Result<i32, RigError> {
        let mut result = 0_i32;
        let mut shift = 0_u32;
        for _ in 0..5_u8 {
            let byte = self.read_u8(context)?;
            let payload = i32::from(byte & 0x7F);
            result |= payload.wrapping_shl(shift);
            shift += 7;
            if (byte & 0x80) == 0 {
                if shift < 32 && (byte & 0x40) != 0 {
                    result |= (!0_i32).wrapping_shl(shift);
                }
                return Ok(result);
            }
        }
        Err(RigError::WasmBinaryInvalid(format!("i32 SLEB128 overflow in {context}")))
    }

    fn read_i64_sleb(&mut self, context: &str) -> Result<i64, RigError> {
        let mut result = 0_i64;
        let mut shift = 0_u32;
        for _ in 0..10_u8 {
            let byte = self.read_u8(context)?;
            let payload = i64::from(byte & 0x7F);
            result |= payload.wrapping_shl(shift);
            shift += 7;
            if (byte & 0x80) == 0 {
                if shift < 64 && (byte & 0x40) != 0 {
                    result |= (!0_i64).wrapping_shl(shift);
                }
                return Ok(result);
            }
        }
        Err(RigError::WasmBinaryInvalid(format!("i64 SLEB128 overflow in {context}")))
    }

    fn read_f32_le(&mut self, context: &str) -> Result<f32, RigError> {
        let slice = self.read_bytes(4, context)?;
        let arr: [u8; 4] = slice.try_into().map_err(|_| {
            RigError::WasmBinaryInvalid(format!("f32 length mismatch in {context}"))
        })?;
        Ok(f32::from_le_bytes(arr))
    }

    fn read_f64_le(&mut self, context: &str) -> Result<f64, RigError> {
        let slice = self.read_bytes(8, context)?;
        let arr: [u8; 8] = slice.try_into().map_err(|_| {
            RigError::WasmBinaryInvalid(format!("f64 length mismatch in {context}"))
        })?;
        Ok(f64::from_le_bytes(arr))
    }

    fn read_memarg(&mut self) -> Result<MemArg, RigError> {
        let align = self.read_u32_leb("memarg align")?;
        if align > 4 {
            return Err(RigError::WasmBinaryInvalid(format!(
                "invalid WASM memarg alignment exponent `{align}`"
            )));
        }
        let offset = self.read_u32_leb("memarg offset")?;
        Ok(MemArg { offset })
    }
}

fn parse_type_section(sec: &mut ByteReader<'_>) -> Result<Vec<FuncType>, RigError> {
    let count = sec.read_u32_leb("type count")?;
    let mut types = Vec::new();
    for _ in 0..count {
        let tag = sec.read_u8("func type tag")?;
        if tag != 0x60 {
            return Err(RigError::WasmBinaryInvalid(format!(
                "expected func type tag `0x60`, got `0x{tag:02X}`"
            )));
        }
        let param_count = sec.read_u32_leb("param count")?;
        let mut params = Vec::new();
        for _ in 0..param_count {
            params.push(ValType::from_byte(sec.read_u8("param valtype")?)?);
        }
        let result_count = sec.read_u32_leb("result count")?;
        let mut results = Vec::new();
        for _ in 0..result_count {
            results.push(ValType::from_byte(sec.read_u8("result valtype")?)?);
        }
        types.push(FuncType { params, results });
    }
    Ok(types)
}

fn parse_import_section(sec: &mut ByteReader<'_>) -> Result<(), RigError> {
    let count = sec.read_u32_leb("import count")?;
    if count > 0 {
        return Err(RigError::WasmBinaryInvalid(format!(
            "external WASM imports are forbidden for zero-import hermetic SUTs (found {count})"
        )));
    }
    Ok(())
}

fn parse_function_section(sec: &mut ByteReader<'_>) -> Result<Vec<u32>, RigError> {
    let count = sec.read_u32_leb("function count")?;
    let mut indices = Vec::new();
    for _ in 0..count {
        indices.push(sec.read_u32_leb("function type index")?);
    }
    Ok(indices)
}

fn parse_limits(sec: &mut ByteReader<'_>) -> Result<(u32, Option<u32>), RigError> {
    let flags = sec.read_u8("limits flags")?;
    let min = sec.read_u32_leb("limits min")?;
    let max = match flags {
        0x00 => None,
        0x01 => {
            let m = sec.read_u32_leb("limits max")?;
            if m < min {
                return Err(RigError::WasmBinaryInvalid(format!(
                    "invalid limits: max ({m}) < min ({min})"
                )));
            }
            Some(m)
        }
        other => {
            return Err(RigError::WasmBinaryInvalid(format!(
                "invalid limits flags `0x{other:02X}`"
            )));
        }
    };
    Ok((min, max))
}

fn parse_table_section(sec: &mut ByteReader<'_>) -> Result<Vec<TableEntry>, RigError> {
    let count = sec.read_u32_leb("table count")?;
    let mut tables = Vec::new();
    for _ in 0..count {
        let elem_type = sec.read_u8("table elem type")?;
        if elem_type != 0x70 {
            return Err(RigError::WasmBinaryInvalid(format!(
                "unsupported table element type `0x{elem_type:02X}` (expected funcref 0x70)"
            )));
        }
        let (min, max) = parse_limits(sec)?;
        if min > MAX_WASM_TABLE_LEN {
            return Err(RigError::WasmBinaryInvalid(format!(
                "WASM table initial size ({min}) exceeds limit ({MAX_WASM_TABLE_LEN})"
            )));
        }
        tables.push(TableEntry { min, max });
    }
    Ok(tables)
}

fn parse_memory_section(sec: &mut ByteReader<'_>) -> Result<(u32, Option<u32>), RigError> {
    let count = sec.read_u32_leb("memory count")?;
    if count != 1 {
        return Err(RigError::WasmBinaryInvalid(format!(
            "WASM module must declare exactly 1 linear memory (found {count})"
        )));
    }
    let (min_pages, max_pages) = parse_limits(sec)?;
    if min_pages > MAX_WASM_PAGES {
        return Err(RigError::WasmBinaryInvalid(format!(
            "WASM initial memory pages ({min_pages}) exceeds limit ({MAX_WASM_PAGES})"
        )));
    }
    Ok((min_pages, max_pages))
}

fn parse_const_init_expr(sec: &mut ByteReader<'_>) -> Result<WasmValue, RigError> {
    let op = sec.read_u8("const init opcode")?;
    let val = match op {
        0x41 => WasmValue::I32(sec.read_i32_sleb("init i32.const")?),
        0x42 => WasmValue::I64(sec.read_i64_sleb("init i64.const")?),
        0x43 => WasmValue::F32(sec.read_f32_le("init f32.const")?),
        0x44 => WasmValue::F64(sec.read_f64_le("init f64.const")?),
        other => {
            return Err(RigError::WasmBinaryInvalid(format!(
                "unsupported constant initializer opcode `0x{other:02X}`"
            )));
        }
    };
    let end = sec.read_u8("const init end")?;
    if end != 0x0B {
        return Err(RigError::WasmBinaryInvalid(
            "constant initializer expression missing `end` (`0x0B`)".to_owned(),
        ));
    }
    Ok(val)
}

fn parse_global_section(sec: &mut ByteReader<'_>) -> Result<Vec<GlobalEntry>, RigError> {
    let count = sec.read_u32_leb("global count")?;
    let mut globals = Vec::new();
    for _ in 0..count {
        let val_type = ValType::from_byte(sec.read_u8("global valtype")?)?;
        let mut_flag = sec.read_u8("global mutability")?;
        let mutable = match mut_flag {
            0x00 => false,
            0x01 => true,
            other => {
                return Err(RigError::WasmBinaryInvalid(format!(
                    "invalid global mutability flag `0x{other:02X}`"
                )));
            }
        };
        let init = parse_const_init_expr(sec)?;
        if init.val_type() != val_type {
            return Err(RigError::WasmBinaryInvalid("global initializer type mismatch".to_owned()));
        }
        globals.push(GlobalEntry { val_type, mutable, init });
    }
    Ok(globals)
}

fn parse_export_section(sec: &mut ByteReader<'_>) -> Result<Vec<ExportEntry>, RigError> {
    let count = sec.read_u32_leb("export count")?;
    let mut exports = Vec::new();
    for _ in 0..count {
        let name = sec.read_name("export name")?;
        let kind_byte = sec.read_u8("export kind")?;
        let kind = match kind_byte {
            0x00 => ExportKind::Func,
            0x01 => ExportKind::Table,
            0x02 => ExportKind::Memory,
            0x03 => ExportKind::Global,
            other => {
                return Err(RigError::WasmBinaryInvalid(format!(
                    "unknown export kind `0x{other:02X}`"
                )));
            }
        };
        let index = sec.read_u32_leb("export index")?;
        exports.push(ExportEntry { name, kind, index });
    }
    Ok(exports)
}

fn parse_element_section(sec: &mut ByteReader<'_>) -> Result<Vec<ElementSegment>, RigError> {
    let count = sec.read_u32_leb("element count")?;
    let mut segments = Vec::new();
    for _ in 0..count {
        let flags = sec.read_u32_leb("element flags")?;
        let offset_val = match flags {
            0 => parse_const_init_expr(sec)?,
            2 => {
                let table_idx = sec.read_u32_leb("element table index")?;
                if table_idx != 0 {
                    return Err(RigError::WasmBinaryInvalid(format!(
                        "unsupported element table index `{table_idx}`"
                    )));
                }
                let expr = parse_const_init_expr(sec)?;
                let elemkind = sec.read_u8("element kind")?;
                if elemkind != 0x00 {
                    return Err(RigError::WasmBinaryInvalid(format!(
                        "unsupported element kind `0x{elemkind:02X}`"
                    )));
                }
                expr
            }
            _ => {
                return Err(RigError::WasmBinaryInvalid(format!(
                    "unsupported element segment flags `{flags}`"
                )));
            }
        };
        let offset_i32 = offset_val.as_i32().ok_or_else(|| {
            RigError::WasmBinaryInvalid("element segment offset must be i32".to_owned())
        })?;
        let offset = u32::from_le_bytes(offset_i32.to_le_bytes());
        let vec_len = sec.read_u32_leb("element func count")?;
        let mut func_indices = Vec::with_capacity(
            usize::try_from(vec_len)
                .unwrap_or(0)
                .min(usize::try_from(MAX_WASM_TABLE_LEN).unwrap_or(usize::MAX)),
        );
        for _ in 0..vec_len {
            func_indices.push(sec.read_u32_leb("element func index")?);
        }
        segments.push(ElementSegment { offset, func_indices });
    }
    Ok(segments)
}

fn parse_data_section(sec: &mut ByteReader<'_>) -> Result<Vec<DataSegment>, RigError> {
    let count = sec.read_u32_leb("data segment count")?;
    let mut segments = Vec::new();
    for _ in 0..count {
        let mode = sec.read_u32_leb("data segment mode")?;
        if mode != 0 {
            return Err(RigError::WasmBinaryInvalid(format!(
                "unsupported data segment mode `{mode}` (expected active mem 0)"
            )));
        }
        let offset_val = parse_const_init_expr(sec)?;
        let offset_i32 = offset_val.as_i32().ok_or_else(|| {
            RigError::WasmBinaryInvalid("data segment offset must be i32".to_owned())
        })?;
        let offset = u32::from_le_bytes(offset_i32.to_le_bytes());
        let data_len = usize::try_from(sec.read_u32_leb("data segment length")?)
            .map_err(|_| RigError::WasmBinaryInvalid("data segment length overflow".to_owned()))?;
        let bytes = sec.read_bytes(data_len, "data segment payload")?.to_vec();
        segments.push(DataSegment { offset, bytes });
    }
    Ok(segments)
}

type ParsedCodeBodies = Vec<(Vec<ValType>, Vec<Instr>)>;

#[derive(Default)]
struct ParsedSections {
    types: Vec<FuncType>,
    func_type_indices: Vec<u32>,
    tables: Vec<TableEntry>,
    element_segments: Vec<ElementSegment>,
    initial_pages: u32,
    max_pages: Option<u32>,
    has_memory: bool,
    globals: Vec<GlobalEntry>,
    exports: Vec<ExportEntry>,
    start_func: Option<u32>,
    code_bodies: ParsedCodeBodies,
    data_segments: Vec<DataSegment>,
}

impl ParsedSections {
    fn parse_section(&mut self, section_id: u8, section_slice: &[u8]) -> Result<(), RigError> {
        let mut sec = ByteReader::new(section_slice, 0);
        match section_id {
            0 => {}
            4 => self.tables = parse_table_section(&mut sec)?,
            9 => self.element_segments = parse_element_section(&mut sec)?,
            12 => {
                let _data_count = sec.read_u32_leb("data count")?;
            }
            1 => self.types = parse_type_section(&mut sec)?,
            2 => parse_import_section(&mut sec)?,
            3 => self.func_type_indices = parse_function_section(&mut sec)?,
            5 => {
                let (min_p, max_p) = parse_memory_section(&mut sec)?;
                self.initial_pages = min_p;
                self.max_pages = max_p;
                self.has_memory = true;
            }
            6 => self.globals = parse_global_section(&mut sec)?,
            7 => self.exports = parse_export_section(&mut sec)?,
            8 => self.start_func = Some(sec.read_u32_leb("start function index")?),
            10 => self.code_bodies = parse_code_section(&mut sec, &self.types)?,
            11 => self.data_segments = parse_data_section(&mut sec)?,
            other => {
                return Err(RigError::WasmBinaryInvalid(format!(
                    "unknown WASM section id `{other}`"
                )));
            }
        }
        if section_id != 0 && !sec.is_eof() {
            return Err(RigError::WasmBinaryInvalid(format!(
                "trailing bytes in WASM section `{section_id}`"
            )));
        }
        Ok(())
    }

    fn into_module(self) -> Result<WasmModule, RigError> {
        if self.func_type_indices.len() != self.code_bodies.len() {
            return Err(RigError::WasmBinaryInvalid(format!(
                "function section count ({}) != code section count ({})",
                self.func_type_indices.len(),
                self.code_bodies.len()
            )));
        }
        let mut functions = Vec::with_capacity(self.func_type_indices.len());
        for (type_index, (locals, code)) in self.func_type_indices.into_iter().zip(self.code_bodies)
        {
            if usize::try_from(type_index).ok().and_then(|idx| self.types.get(idx)).is_none() {
                return Err(RigError::WasmBinaryInvalid(format!(
                    "function references unknown type index `{type_index}`"
                )));
            }
            functions.push(FunctionBody { type_index, locals, code });
        }
        for seg in &self.element_segments {
            for &func_idx in &seg.func_indices {
                if usize::try_from(func_idx).ok().and_then(|idx| functions.get(idx)).is_none() {
                    return Err(RigError::WasmBinaryInvalid(format!(
                        "element segment references unknown function index `{func_idx}`"
                    )));
                }
            }
        }
        if !self.has_memory && self.exports.iter().any(|exp| exp.kind == ExportKind::Memory) {
            return Err(RigError::WasmBinaryInvalid(
                "module exports memory without a memory section".to_owned(),
            ));
        }
        if let Some(start_idx) = self.start_func {
            let Some(body) = usize::try_from(start_idx).ok().and_then(|i| functions.get(i)) else {
                return Err(RigError::WasmBinaryInvalid(format!(
                    "start function index `{start_idx}` out of bounds"
                )));
            };
            let Some(sig) = usize::try_from(body.type_index).ok().and_then(|i| self.types.get(i))
            else {
                return Err(RigError::WasmBinaryInvalid("invalid start function type".to_owned()));
            };
            if !sig.params.is_empty() || !sig.results.is_empty() {
                return Err(RigError::WasmBinaryInvalid(
                    "WASM start function must have signature () -> ()".to_owned(),
                ));
            }
        }
        Ok(WasmModule {
            types: self.types,
            functions,
            tables: self.tables,
            element_segments: self.element_segments,
            initial_pages: self.initial_pages,
            max_pages: self.max_pages,
            globals: self.globals,
            exports: self.exports,
            start_func: self.start_func,
            data_segments: self.data_segments,
        })
    }
}

fn parse_code_section(
    sec: &mut ByteReader<'_>,
    types: &[FuncType],
) -> Result<ParsedCodeBodies, RigError> {
    let count = sec.read_u32_leb("code body count")?;
    let mut bodies = Vec::new();
    for _ in 0..count {
        let body_size = usize::try_from(sec.read_u32_leb("function body size")?)
            .map_err(|_| RigError::WasmBinaryInvalid("function body size overflow".to_owned()))?;
        let body_slice = sec.read_bytes(body_size, "function body")?;
        let mut body_reader = ByteReader::new(body_slice, 0);

        let local_decl_count = body_reader.read_u32_leb("local declaration count")?;
        let mut locals = Vec::new();
        for _ in 0..local_decl_count {
            let run_len = usize::try_from(body_reader.read_u32_leb("local run count")?)
                .map_err(|_| RigError::WasmBinaryInvalid("local run count overflow".to_owned()))?;
            let ty = ValType::from_byte(body_reader.read_u8("local valtype")?)?;
            let new_len = locals.len().checked_add(run_len).ok_or_else(|| {
                RigError::WasmBinaryInvalid(
                    "declared local count overflows deterministic limit".to_owned(),
                )
            })?;
            if new_len > MAX_FUNCTION_LOCALS {
                return Err(RigError::WasmBinaryInvalid(format!(
                    "function declares {new_len} locals, exceeding deterministic limit \
                     ({MAX_FUNCTION_LOCALS})"
                )));
            }
            locals.resize(new_len, ty);
        }

        let code = decode_function_bytecode(&mut body_reader, types)?;
        if !body_reader.is_eof() {
            return Err(RigError::WasmBinaryInvalid(
                "trailing bytes after function `end` opcode".to_owned(),
            ));
        }
        bodies.push((locals, code));
    }
    Ok(bodies)
}

fn parse_block_arity(
    reader: &mut ByteReader<'_>,
    types: &[FuncType],
) -> Result<(usize, usize), RigError> {
    let raw = reader.read_i64_sleb("blocktype")?;
    match raw {
        -64 => Ok((0, 0)),     // 0x40 empty
        -4..=-1 => Ok((0, 1)), // 0x7F..0x7C single result
        idx if idx >= 0 => {
            let tidx = usize::try_from(idx)
                .map_err(|_| RigError::WasmBinaryInvalid("blocktype index overflow".to_owned()))?;
            let sig = types.get(tidx).ok_or_else(|| {
                RigError::WasmBinaryInvalid(format!("unknown blocktype index `{tidx}`"))
            })?;
            Ok((sig.params.len(), sig.results.len()))
        }
        other => Err(RigError::WasmBinaryInvalid(format!("invalid WASM blocktype `{other}`"))),
    }
}

enum OpenControl {
    Block(usize),
    Loop(usize),
    If { start_pc: usize, else_pc: Option<usize> },
}

#[allow(
    clippy::too_many_lines,
    reason = "WASM 1.0 opcode decoding table is clearest as a single flat match."
)]
fn decode_function_bytecode(
    reader: &mut ByteReader<'_>,
    types: &[FuncType],
) -> Result<Vec<Instr>, RigError> {
    let mut instrs = Vec::new();
    let mut control_stack: Vec<OpenControl> = Vec::new();

    while !reader.is_eof() {
        let op = reader.read_u8("opcode")?;
        let pc = instrs.len();
        let instr = match op {
            0x00 => Instr::Unreachable,
            0x01 => Instr::Nop,
            0x02 => {
                let (_params, arity) = parse_block_arity(reader, types)?;
                control_stack.push(OpenControl::Block(pc));
                Instr::Block { arity, end_pc: 0 }
            }
            0x03 => {
                let (param_arity, _results) = parse_block_arity(reader, types)?;
                control_stack.push(OpenControl::Loop(pc));
                Instr::Loop { param_arity, end_pc: 0 }
            }
            0x04 => {
                let (_params, arity) = parse_block_arity(reader, types)?;
                control_stack.push(OpenControl::If { start_pc: pc, else_pc: None });
                Instr::If { arity, else_pc: None, end_pc: 0 }
            }
            0x05 => {
                match control_stack.last_mut() {
                    Some(OpenControl::If { else_pc, .. }) if else_pc.is_none() => {
                        *else_pc = Some(pc);
                    }
                    _ => {
                        return Err(RigError::WasmBinaryInvalid(
                            "unexpected `else` without matching `if`".to_owned(),
                        ));
                    }
                }
                Instr::Else
            }
            0x0B => {
                if let Some(open) = control_stack.pop() {
                    match open {
                        OpenControl::Block(start_pc) => {
                            if let Some(Instr::Block { end_pc, .. }) = instrs.get_mut(start_pc) {
                                *end_pc = pc;
                            }
                        }
                        OpenControl::Loop(start_pc) => {
                            if let Some(Instr::Loop { end_pc, .. }) = instrs.get_mut(start_pc) {
                                *end_pc = pc;
                            }
                        }
                        OpenControl::If { start_pc, else_pc } => {
                            if let Some(Instr::If { else_pc: target_else, end_pc, .. }) =
                                instrs.get_mut(start_pc)
                            {
                                *target_else = else_pc;
                                *end_pc = pc;
                            }
                        }
                    }
                    Instr::End
                } else {
                    instrs.push(Instr::End);
                    return Ok(instrs);
                }
            }
            0x0C => Instr::Br(reader.read_u32_leb("br label")?),
            0x0D => Instr::BrIf(reader.read_u32_leb("br_if label")?),
            0x0E => {
                let count = reader.read_u32_leb("br_table target count")?;
                let mut targets = Vec::new();
                for _ in 0..count {
                    targets.push(reader.read_u32_leb("br_table target")?);
                }
                let default_target = reader.read_u32_leb("br_table default")?;
                Instr::BrTable { targets, default_target }
            }
            0x0F => Instr::Return,
            0x10 => Instr::Call(reader.read_u32_leb("call func idx")?),
            0x11 => {
                let type_idx = reader.read_u32_leb("call_indirect type idx")?;
                let table_idx = reader.read_u32_leb("call_indirect table idx")?;
                if table_idx != 0 {
                    return Err(RigError::WasmBinaryInvalid(format!(
                        "unsupported call_indirect table index `{table_idx}`"
                    )));
                }
                if usize::try_from(type_idx).ok().and_then(|i| types.get(i)).is_none() {
                    return Err(RigError::WasmBinaryInvalid(format!(
                        "call_indirect references unknown type index `{type_idx}`"
                    )));
                }
                Instr::CallIndirect { type_idx }
            }
            0x1A => Instr::Drop,
            0x1B => Instr::Select,
            0x20 => Instr::LocalGet(reader.read_u32_leb("local.get idx")?),
            0x21 => Instr::LocalSet(reader.read_u32_leb("local.set idx")?),
            0x22 => Instr::LocalTee(reader.read_u32_leb("local.tee idx")?),
            0x23 => Instr::GlobalGet(reader.read_u32_leb("global.get idx")?),
            0x24 => Instr::GlobalSet(reader.read_u32_leb("global.set idx")?),
            0x28 => Instr::I32Load(reader.read_memarg()?),
            0x29 => Instr::I64Load(reader.read_memarg()?),
            0x2A => Instr::F32Load(reader.read_memarg()?),
            0x2B => Instr::F64Load(reader.read_memarg()?),
            0x2C => Instr::I32Load8S(reader.read_memarg()?),
            0x2D => Instr::I32Load8U(reader.read_memarg()?),
            0x2E => Instr::I32Load16S(reader.read_memarg()?),
            0x2F => Instr::I32Load16U(reader.read_memarg()?),
            0x30 => Instr::I64Load8S(reader.read_memarg()?),
            0x31 => Instr::I64Load8U(reader.read_memarg()?),
            0x32 => Instr::I64Load16S(reader.read_memarg()?),
            0x33 => Instr::I64Load16U(reader.read_memarg()?),
            0x34 => Instr::I64Load32S(reader.read_memarg()?),
            0x35 => Instr::I64Load32U(reader.read_memarg()?),
            0x36 => Instr::I32Store(reader.read_memarg()?),
            0x37 => Instr::I64Store(reader.read_memarg()?),
            0x38 => Instr::F32Store(reader.read_memarg()?),
            0x39 => Instr::F64Store(reader.read_memarg()?),
            0x3A => Instr::I32Store8(reader.read_memarg()?),
            0x3B => Instr::I32Store16(reader.read_memarg()?),
            0x3C => Instr::I64Store8(reader.read_memarg()?),
            0x3D => Instr::I64Store16(reader.read_memarg()?),
            0x3E => Instr::I64Store32(reader.read_memarg()?),
            0x3F => {
                let mem_idx = reader.read_u8("memory.size memidx")?;
                if mem_idx != 0x00 {
                    return Err(RigError::WasmBinaryInvalid(
                        "invalid memory.size immediate".to_owned(),
                    ));
                }
                Instr::MemorySize
            }
            0x40 => {
                let mem_idx = reader.read_u8("memory.grow memidx")?;
                if mem_idx != 0x00 {
                    return Err(RigError::WasmBinaryInvalid(
                        "invalid memory.grow immediate".to_owned(),
                    ));
                }
                Instr::MemoryGrow
            }
            0x41 => Instr::I32Const(reader.read_i32_sleb("i32.const")?),
            0x42 => Instr::I64Const(reader.read_i64_sleb("i64.const")?),
            0x43 => Instr::F32Const(reader.read_f32_le("f32.const")?),
            0x44 => Instr::F64Const(reader.read_f64_le("f64.const")?),
            0x45 => Instr::I32Eqz,
            0x46 => Instr::I32Eq,
            0x47 => Instr::I32Ne,
            0x48 => Instr::I32LtS,
            0x49 => Instr::I32LtU,
            0x4A => Instr::I32GtS,
            0x4B => Instr::I32GtU,
            0x4C => Instr::I32LeS,
            0x4D => Instr::I32LeU,
            0x4E => Instr::I32GeS,
            0x4F => Instr::I32GeU,
            0x50 => Instr::I64Eqz,
            0x51 => Instr::I64Eq,
            0x52 => Instr::I64Ne,
            0x53 => Instr::I64LtS,
            0x54 => Instr::I64LtU,
            0x55 => Instr::I64GtS,
            0x56 => Instr::I64GtU,
            0x57 => Instr::I64LeS,
            0x58 => Instr::I64LeU,
            0x59 => Instr::I64GeS,
            0x5A => Instr::I64GeU,
            0x5B => Instr::F32Eq,
            0x5C => Instr::F32Ne,
            0x5D => Instr::F32Lt,
            0x5E => Instr::F32Gt,
            0x5F => Instr::F32Le,
            0x60 => Instr::F32Ge,
            0x61 => Instr::F64Eq,
            0x62 => Instr::F64Ne,
            0x63 => Instr::F64Lt,
            0x64 => Instr::F64Gt,
            0x65 => Instr::F64Le,
            0x66 => Instr::F64Ge,
            0x67 => Instr::I32Clz,
            0x68 => Instr::I32Ctz,
            0x69 => Instr::I32Popcnt,
            0x6A => Instr::I32Add,
            0x6B => Instr::I32Sub,
            0x6C => Instr::I32Mul,
            0x6D => Instr::I32DivS,
            0x6E => Instr::I32DivU,
            0x6F => Instr::I32RemS,
            0x70 => Instr::I32RemU,
            0x71 => Instr::I32And,
            0x72 => Instr::I32Or,
            0x73 => Instr::I32Xor,
            0x74 => Instr::I32Shl,
            0x75 => Instr::I32ShrS,
            0x76 => Instr::I32ShrU,
            0x77 => Instr::I32Rotl,
            0x78 => Instr::I32Rotr,
            0x79 => Instr::I64Clz,
            0x7A => Instr::I64Ctz,
            0x7B => Instr::I64Popcnt,
            0x7C => Instr::I64Add,
            0x7D => Instr::I64Sub,
            0x7E => Instr::I64Mul,
            0x7F => Instr::I64DivS,
            0x80 => Instr::I64DivU,
            0x81 => Instr::I64RemS,
            0x82 => Instr::I64RemU,
            0x83 => Instr::I64And,
            0x84 => Instr::I64Or,
            0x85 => Instr::I64Xor,
            0x86 => Instr::I64Shl,
            0x87 => Instr::I64ShrS,
            0x88 => Instr::I64ShrU,
            0x89 => Instr::I64Rotl,
            0x8A => Instr::I64Rotr,
            0x8B => Instr::F32Abs,
            0x8C => Instr::F32Neg,
            0x8D => Instr::F32Ceil,
            0x8E => Instr::F32Floor,
            0x8F => Instr::F32Trunc,
            0x90 => Instr::F32Nearest,
            0x91 => Instr::F32Sqrt,
            0x92 => Instr::F32Add,
            0x93 => Instr::F32Sub,
            0x94 => Instr::F32Mul,
            0x95 => Instr::F32Div,
            0x96 => Instr::F32Min,
            0x97 => Instr::F32Max,
            0x98 => Instr::F32Copysign,
            0x99 => Instr::F64Abs,
            0x9A => Instr::F64Neg,
            0x9B => Instr::F64Ceil,
            0x9C => Instr::F64Floor,
            0x9D => Instr::F64Trunc,
            0x9E => Instr::F64Nearest,
            0x9F => Instr::F64Sqrt,
            0xA0 => Instr::F64Add,
            0xA1 => Instr::F64Sub,
            0xA2 => Instr::F64Mul,
            0xA3 => Instr::F64Div,
            0xA4 => Instr::F64Min,
            0xA5 => Instr::F64Max,
            0xA6 => Instr::F64Copysign,
            0xA7 => Instr::I32WrapI64,
            0xA8 => Instr::I32TruncF32S,
            0xA9 => Instr::I32TruncF32U,
            0xAA => Instr::I32TruncF64S,
            0xAB => Instr::I32TruncF64U,
            0xAC => Instr::I64ExtendI32S,
            0xAD => Instr::I64ExtendI32U,
            0xAE => Instr::I64TruncF32S,
            0xAF => Instr::I64TruncF32U,
            0xB0 => Instr::I64TruncF64S,
            0xB1 => Instr::I64TruncF64U,
            0xB2 => Instr::F32ConvertI32S,
            0xB3 => Instr::F32ConvertI32U,
            0xB4 => Instr::F32ConvertI64S,
            0xB5 => Instr::F32ConvertI64U,
            0xB6 => Instr::F32DemoteF64,
            0xB7 => Instr::F64ConvertI32S,
            0xB8 => Instr::F64ConvertI32U,
            0xB9 => Instr::F64ConvertI64S,
            0xBA => Instr::F64ConvertI64U,
            0xBB => Instr::F64PromoteF32,
            0xBC => Instr::I32ReinterpretF32,
            0xBD => Instr::I64ReinterpretF64,
            0xBE => Instr::F32ReinterpretI32,
            0xBF => Instr::F64ReinterpretI64,
            0xC0 => Instr::I32Extend8S,
            0xC1 => Instr::I32Extend16S,
            0xC2 => Instr::I64Extend8S,
            0xC3 => Instr::I64Extend16S,
            0xC4 => Instr::I64Extend32S,
            0xFC => decode_fc_opcode(reader)?,
            other => {
                return Err(RigError::WasmBinaryInvalid(format!(
                    "unsupported WASM opcode `0x{other:02X}`"
                )));
            }
        };
        instrs.push(instr);
    }

    Err(RigError::WasmBinaryInvalid(
        "function bytecode ended without closing `end` (`0x0B`)".to_owned(),
    ))
}

fn decode_fc_opcode(reader: &mut ByteReader<'_>) -> Result<Instr, RigError> {
    let sub = reader.read_u32_leb("0xFC sub-opcode")?;
    match sub {
        0x00 => Ok(Instr::I32TruncSatF32S),
        0x01 => Ok(Instr::I32TruncSatF32U),
        0x02 => Ok(Instr::I32TruncSatF64S),
        0x03 => Ok(Instr::I32TruncSatF64U),
        0x04 => Ok(Instr::I64TruncSatF32S),
        0x05 => Ok(Instr::I64TruncSatF32U),
        0x06 => Ok(Instr::I64TruncSatF64S),
        0x07 => Ok(Instr::I64TruncSatF64U),
        0x0A => {
            let dst_mem = reader.read_u8("memory.copy dst memidx")?;
            let src_mem = reader.read_u8("memory.copy src memidx")?;
            if dst_mem != 0x00 || src_mem != 0x00 {
                return Err(RigError::WasmBinaryInvalid(
                    "invalid memory.copy memory index immediate".to_owned(),
                ));
            }
            Ok(Instr::MemoryCopy)
        }
        0x0B => {
            let dst_mem = reader.read_u8("memory.fill memidx")?;
            if dst_mem != 0x00 {
                return Err(RigError::WasmBinaryInvalid(
                    "invalid memory.fill memory index immediate".to_owned(),
                ));
            }
            Ok(Instr::MemoryFill)
        }
        other => Err(RigError::WasmBinaryInvalid(format!(
            "unsupported WASM 0xFC sub-opcode `0x{other:02X}`"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rig_compiler::graphlaw::{GraphLawMonitor, TelemetryFrame};
    use crate::rig_compiler::manifest::{
        aerospace_flight_control_toml, naval_reactor_trip_toml, BusProtocol, RigManifest,
    };
    use crate::rig_compiler::saboteur::mutate_wasm_opcodes;

    fn frame(
        tick: u64,
        protocol: BusProtocol,
        primary: f64,
        secondary: f64,
        tertiary: f64,
        fault: BusFault,
    ) -> BusFrame {
        BusFrame {
            tick,
            protocol,
            primary_sensor: primary,
            secondary_sensor: secondary,
            tertiary_sensor: tertiary,
            fault,
            brownout_recovery: false,
        }
    }

    fn eval_kernel(
        kernel: &mut WasmGuestSutKernel,
        monitor: &GraphLawMonitor,
        bus: &BusFrame,
    ) -> Result<ActuatorOutput, RigError> {
        let out = kernel.step(bus);
        let tf = TelemetryFrame {
            tick: bus.tick,
            signals: out.signals.clone(),
            active_action: out.fail_closed_action,
            rss_bytes: kernel.rss_bytes(),
            execution_us: out.execution_us,
        };
        monitor.evaluate_stateless(&tf).map_err(|v| {
            RigError::VerificationFailed(format!("{}: {}", v.envelope_id, v.reason))
        })?;
        Ok(out)
    }

    #[test]
    fn aerospace_reference_wasm_passes_nominal_and_fault_frames_and_tracks_fuel_and_rss(
    ) -> Result<(), RigError> {
        let admitted = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
        let monitor = GraphLawMonitor::compile(&admitted);
        let wasm = aerospace_reference_wasm();
        let mut kernel = WasmGuestSutKernel::from_wasm_bytes(
            "aero-ref-wasm",
            TargetProfile::AerospaceFlightControl,
            wasm.clone(),
            10_000,
        )?;

        assert_eq!(kernel.memory_pages(), 1);
        assert_eq!(kernel.rss_bytes(), WASM_PAGE_BYTES);
        assert_eq!(kernel.wasm_digest_hex().len(), 64);
        assert_eq!(kernel.wasm_bytes(), wasm.as_slice());

        let nominal = frame(0, BusProtocol::Arinc653, 2.5, 2.5, 2.5, BusFault::None);
        let out_nom = eval_kernel(&mut kernel, &monitor, &nominal)?;
        assert_eq!(out_nom.fail_closed_action, None);
        assert!(kernel.last_fuel_consumed() > 0);
        assert!(kernel.last_fuel_consumed() <= admitted.inner().contracts.wcet_budget_us);

        let high_aoa = frame(1, BusProtocol::Arinc653, 20.0, 20.0, 20.0, BusFault::None);
        let out_high = eval_kernel(&mut kernel, &monitor, &high_aoa)?;
        assert_eq!(out_high.fail_closed_action, Some(FailClosedAction::RevertToAlternateLaw));

        let spoof = frame(2, BusProtocol::Arinc653, 2.0, 2.0, 100.0, BusFault::None);
        let out_spoof = eval_kernel(&mut kernel, &monitor, &spoof)?;
        assert_eq!(out_spoof.fail_closed_action, Some(FailClosedAction::RevertToAlternateLaw));

        let torn = frame(3, BusProtocol::Arinc653, f64::NAN, 2.0, 2.0, BusFault::TornFrame);
        let out_torn = eval_kernel(&mut kernel, &monitor, &torn)?;
        assert_eq!(out_torn.fail_closed_action, Some(FailClosedAction::RevertToAlternateLaw));
        Ok(())
    }

    #[test]
    fn naval_reference_wasm_passes_nominal_and_preserves_scram_latch_across_brownout(
    ) -> Result<(), RigError> {
        let admitted = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
        let monitor = GraphLawMonitor::compile(&admitted);
        let wasm = naval_reference_wasm();
        let mut kernel = WasmGuestSutKernel::from_wasm_bytes(
            "naval-ref-wasm",
            TargetProfile::NavalNuclearPropulsion,
            wasm,
            10_000,
        )?;

        assert_eq!(kernel.memory_pages(), 1);
        assert_eq!(kernel.rss_bytes(), WASM_PAGE_BYTES);

        let nominal = frame(0, BusProtocol::ReactorTripBus, 85.0, 152.0, 295.0, BusFault::None);
        let out_nom = eval_kernel(&mut kernel, &monitor, &nominal)?;
        assert_eq!(out_nom.fail_closed_action, None);

        let over_flux = frame(1, BusProtocol::ReactorTripBus, 120.0, 152.0, 295.0, BusFault::None);
        let out_trip = eval_kernel(&mut kernel, &monitor, &over_flux)?;
        assert_eq!(out_trip.fail_closed_action, Some(FailClosedAction::Scram));

        // Brownout reset MUST preserve sticky scram_latched.
        kernel.brownout_reset();
        let post_brownout =
            frame(2, BusProtocol::ReactorTripBus, 85.0, 152.0, 295.0, BusFault::None);
        let out_post = eval_kernel(&mut kernel, &monitor, &post_brownout)?;
        assert_eq!(out_post.fail_closed_action, Some(FailClosedAction::Scram));

        // Full reset clears scram_latched.
        kernel.reset_to_initial();
        let after_reset = frame(3, BusProtocol::ReactorTripBus, 85.0, 152.0, 295.0, BusFault::None);
        let out_clean = eval_kernel(&mut kernel, &monitor, &after_reset)?;
        assert_eq!(out_clean.fail_closed_action, None);
        Ok(())
    }

    #[test]
    fn all_aerospace_and_naval_wasm_mutants_are_killed_by_graphlaw_monitor() -> Result<(), RigError>
    {
        // Aerospace: every comparison mutant must break under boundary/fault stimuli.
        let aero_admitted = RigManifest::from_toml_str(aerospace_flight_control_toml())?;
        let aero_monitor = GraphLawMonitor::compile(&aero_admitted);
        let aero_wasm = aerospace_reference_wasm();
        let aero_mutants = mutate_wasm_opcodes(&aero_wasm, 64)?;
        assert_eq!(aero_mutants.len(), 4);

        let aero_stimuli = [
            frame(0, BusProtocol::Arinc653, 2.0, 2.0, 2.0, BusFault::None),
            frame(1, BusProtocol::Arinc653, 20.0, 20.0, 20.0, BusFault::None),
            frame(2, BusProtocol::Arinc653, -8.0, -8.0, -8.0, BusFault::None),
            frame(3, BusProtocol::Arinc653, 2.0, 2.0, 100.0, BusFault::None),
            frame(4, BusProtocol::Arinc653, f64::NAN, 2.0, 2.0, BusFault::TornFrame),
        ];

        for mutant in &aero_mutants {
            let mut kernel = WasmGuestSutKernel::from_wasm_bytes(
                "aero-mutant",
                TargetProfile::AerospaceFlightControl,
                mutant.mutated_wasm_bytes.clone(),
                10_000,
            )?;
            let mut killed = false;
            for stim in &aero_stimuli {
                kernel.reset_to_initial();
                if eval_kernel(&mut kernel, &aero_monitor, stim).is_err() {
                    killed = true;
                    break;
                }
            }
            assert!(
                killed,
                "aerospace mutant `{}` (op 0x{:02X} -> 0x{:02X}) survived!",
                mutant.mutant_id, mutant.original_op, mutant.mutated_op
            );
        }

        // Naval: every comparison mutant must break under boundary/fault stimuli.
        let naval_admitted = RigManifest::from_toml_str(naval_reactor_trip_toml())?;
        let naval_monitor = GraphLawMonitor::compile(&naval_admitted);
        let naval_wasm = naval_reference_wasm();
        let naval_mutants = mutate_wasm_opcodes(&naval_wasm, 64)?;
        assert_eq!(naval_mutants.len(), 7);

        let naval_stimuli = [
            frame(0, BusProtocol::ReactorTripBus, 85.0, 152.0, 295.0, BusFault::None),
            frame(1, BusProtocol::ReactorTripBus, f64::NAN, 152.0, 295.0, BusFault::TornFrame),
            frame(2, BusProtocol::ReactorTripBus, 120.0, 152.0, 295.0, BusFault::None),
            frame(3, BusProtocol::ReactorTripBus, -5.0, 152.0, 295.0, BusFault::None),
            frame(4, BusProtocol::ReactorTripBus, 85.0, 120.0, 295.0, BusFault::None),
            frame(5, BusProtocol::ReactorTripBus, 85.0, 180.0, 295.0, BusFault::None),
            frame(6, BusProtocol::ReactorTripBus, 85.0, 152.0, 360.0, BusFault::None),
            frame(7, BusProtocol::ReactorTripBus, 85.0, 152.0, 200.0, BusFault::None),
        ];

        for mutant in &naval_mutants {
            let mut kernel = WasmGuestSutKernel::from_wasm_bytes(
                "naval-mutant",
                TargetProfile::NavalNuclearPropulsion,
                mutant.mutated_wasm_bytes.clone(),
                10_000,
            )?;
            let mut killed = false;
            for stim in &naval_stimuli {
                kernel.reset_to_initial();
                if eval_kernel(&mut kernel, &naval_monitor, stim).is_err() {
                    killed = true;
                    break;
                }
            }
            assert!(
                killed,
                "naval mutant `{}` (op 0x{:02X} -> 0x{:02X}) survived!",
                mutant.mutant_id, mutant.original_op, mutant.mutated_op
            );
        }

        Ok(())
    }

    #[test]
    fn refuses_invalid_wasm_and_exhausted_fuel() {
        let bad_magic = WasmModule::parse(b"NOTWASM!");
        assert!(matches!(bad_magic, Err(RigError::WasmBinaryInvalid(_))));

        let zero_fuel = WasmGuestSutKernel::from_wasm_bytes(
            "zero-fuel",
            TargetProfile::AerospaceFlightControl,
            aerospace_reference_wasm(),
            0,
        );
        assert!(matches!(zero_fuel, Err(RigError::WasmBinaryInvalid(_))));

        if let Ok(mut tiny_fuel) = WasmGuestSutKernel::from_wasm_bytes(
            "tiny-fuel",
            TargetProfile::AerospaceFlightControl,
            aerospace_reference_wasm(),
            3,
        ) {
            let res = tiny_fuel.call_step_raw(0, 2.0, 2.0, 2.0, 0);
            assert!(matches!(res, Err(RigError::WasmExecutionFault(_))));
        }
    }

    #[test]
    fn compile_sut_dir_readonly_refuses_missing_manifest() {
        let missing = Path::new("/nonexistent/ctdd_wasm_sut_dir");
        let res = compile_sut_dir_readonly(missing);
        assert!(matches!(res, Err(RigError::WasmCompileFailed(_))));
    }

    // -------------------------------------------------------------------------
    // Guest machine turnstile / decoder corpus / fuel / page watermark tests
    // -------------------------------------------------------------------------

    struct TestFunc {
        export: Option<&'static str>,
        type_idx: u32,
        locals: Vec<(u32, ValType)>,
        code: Vec<u8>,
    }

    /// Encode a minimal self-contained WASM 1.0 module with the kernel ABI
    /// types predeclared (0: `(i64,f64,f64,f64,i32)->i32`, 1: `()->()`,
    /// 2: `(i32)->i32`), optional linear memory, optional `start`, and the
    /// given function bodies (each `code` must already end with `0x0B`).
    fn encode_test_module(
        funcs: &[TestFunc],
        mem: Option<(u32, Option<u32>)>,
        start_func: Option<u32>,
    ) -> Vec<u8> {
        let kernel_ty = (
            &[ValType::I64, ValType::F64, ValType::F64, ValType::F64, ValType::I32] as &[ValType],
            &[ValType::I32] as &[ValType],
        );
        let void_ty = (&[] as &[ValType], &[] as &[ValType]);
        let i32_ty = (&[ValType::I32] as &[ValType], &[ValType::I32] as &[ValType]);
        let all_types = [kernel_ty, void_ty, i32_ty];

        let mut out = Vec::new();
        out.extend_from_slice(&[0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00]);

        let mut type_sec = Vec::new();
        push_u32_leb(&mut type_sec, u32::try_from(all_types.len()).unwrap_or(u32::MAX));
        for (params, results) in all_types {
            type_sec.push(0x60);
            push_u32_leb(&mut type_sec, u32::try_from(params.len()).unwrap_or(u32::MAX));
            for ty in params {
                type_sec.push(val_type_byte(*ty));
            }
            push_u32_leb(&mut type_sec, u32::try_from(results.len()).unwrap_or(u32::MAX));
            for ty in results {
                type_sec.push(val_type_byte(*ty));
            }
        }
        push_section(&mut out, 1, &type_sec);

        let mut func_sec = Vec::new();
        push_u32_leb(&mut func_sec, u32::try_from(funcs.len()).unwrap_or(u32::MAX));
        for func in funcs {
            push_u32_leb(&mut func_sec, func.type_idx);
        }
        push_section(&mut out, 3, &func_sec);

        if let Some((min, max)) = mem {
            let mut mem_sec = Vec::new();
            mem_sec.push(0x01); // exactly one linear memory
            match max {
                None => {
                    mem_sec.push(0x00);
                    push_u32_leb(&mut mem_sec, min);
                }
                Some(max_pages) => {
                    mem_sec.push(0x01);
                    push_u32_leb(&mut mem_sec, min);
                    push_u32_leb(&mut mem_sec, max_pages);
                }
            }
            push_section(&mut out, 5, &mem_sec);
        }

        let export_count =
            funcs.iter().filter(|f| f.export.is_some()).count() + usize::from(mem.is_some());
        let mut exp_sec = Vec::new();
        push_u32_leb(&mut exp_sec, u32::try_from(export_count).unwrap_or(u32::MAX));
        if mem.is_some() {
            push_export(&mut exp_sec, "memory", 0x02, 0);
        }
        for (idx, func) in funcs.iter().enumerate() {
            if let Some(name) = func.export {
                let fidx = u32::try_from(idx).unwrap_or(u32::MAX);
                push_export(&mut exp_sec, name, 0x00, fidx);
            }
        }
        push_section(&mut out, 7, &exp_sec);

        if let Some(start_idx) = start_func {
            let mut start_sec = Vec::new();
            push_u32_leb(&mut start_sec, start_idx);
            push_section(&mut out, 8, &start_sec);
        }

        let mut code_sec = Vec::new();
        push_u32_leb(&mut code_sec, u32::try_from(funcs.len()).unwrap_or(u32::MAX));
        for func in funcs {
            let mut body = Vec::new();
            push_u32_leb(&mut body, u32::try_from(func.locals.len()).unwrap_or(u32::MAX));
            for &(count, ty) in &func.locals {
                push_u32_leb(&mut body, count);
                body.push(val_type_byte(ty));
            }
            body.extend_from_slice(&func.code);
            push_u32_leb(&mut code_sec, u32::try_from(body.len()).unwrap_or(u32::MAX));
            code_sec.extend_from_slice(&body);
        }
        push_section(&mut out, 10, &code_sec);
        out
    }

    /// Kernel-signature `ctdd_sut_step` body that returns `code` with zero
    /// memory traffic.
    fn trivial_step_body(return_code: i32) -> Vec<u8> {
        let mut body = vec![0x41];
        push_i32_sleb(&mut body, return_code);
        body.push(0x0B);
        body
    }

    #[test]
    fn zero_import_turnstile_refuses_any_import_section_deterministically() {
        // type section: one ()->() type; import section: one "env"."f" func import.
        let mut m = Vec::new();
        m.extend_from_slice(&[0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00]);
        push_section(&mut m, 1, &[0x01, 0x60, 0x00, 0x00]);
        push_section(&mut m, 2, &[0x01, 0x03, b'e', b'n', b'v', 0x01, b'f', 0x00, 0x00]);

        let first = WasmModule::parse(&m);
        let second = WasmModule::parse(&m);
        for parsed in [first, second] {
            let Err(err) = parsed else {
                panic!("module with import section must be refused");
            };
            assert_eq!(err.code(), "CTDD-RIG-020");
            assert!(
                err.to_string().contains("imports are forbidden"),
                "typed message must name the zero-import law: {err}"
            );
        }

        // The shipped reference guests import nothing: they parse clean.
        assert!(WasmModule::parse(&aerospace_reference_wasm()).is_ok());
        assert!(WasmModule::parse(&naval_reference_wasm()).is_ok());
    }

    #[test]
    fn start_function_init_runs_once_at_instantiation_with_exact_fuel() {
        // start body: i32.const 64, i32.const 7, i32.store, end -> 4 instructions.
        // `i32.const` immediates are SLEB128: raw `0x40` would encode -64.
        let mut start_code = vec![0x41];
        push_i32_sleb(&mut start_code, 64);
        start_code.extend_from_slice(&[
            0x41, 0x07, // i32.const 7
            0x36, 0x02, 0x00, // i32.store align=2 offset=0
            0x0B,
        ]);
        let funcs = [TestFunc { export: None, type_idx: 1, locals: Vec::new(), code: start_code }];
        let module = WasmModule::parse(&encode_test_module(&funcs, Some((1, None)), Some(0)))
            .unwrap_or_else(|err| panic!("init module must parse: {err}"));
        let mut instance = WasmInstance::instantiate(module, 1_000)
            .unwrap_or_else(|err| panic!("init module must instantiate: {err}"));
        // `init` ran: byte 64 holds 7, fuel billed exactly per instruction.
        assert_eq!(instance.memory.get(64).copied(), Some(7));
        assert_eq!(instance.pages, 1);
        assert_eq!(instance.last_fuel_consumed, 4);
    }

    #[test]
    fn fuel_metering_is_exact_per_instruction_and_deterministic() {
        // () -> () body: i32.const 0, end -> exactly 2 instructions.
        let void_body = vec![0x41, 0x00, 0x0B];
        let funcs =
            [TestFunc { export: Some("f"), type_idx: 1, locals: Vec::new(), code: void_body }];
        let module = WasmModule::parse(&encode_test_module(&funcs, Some((1, None)), None))
            .unwrap_or_else(|err| panic!("fuel module must parse: {err}"));
        let mut instance = WasmInstance::instantiate(module, 1_000)
            .unwrap_or_else(|err| panic!("fuel module must instantiate: {err}"));
        let results = instance
            .call_export("f", &[])
            .unwrap_or_else(|err| panic!("call must succeed: {err}"));
        assert!(results.is_empty());
        assert_eq!(instance.last_fuel_consumed, 2);

        // Three work instructions + end -> exactly 4.
        let add_body = vec![0x41, 0x01, 0x41, 0x02, 0x6A, 0x0B]; // 1+2, end
        let funcs =
            [TestFunc { export: Some("f"), type_idx: 1, locals: Vec::new(), code: add_body }];
        let module = WasmModule::parse(&encode_test_module(&funcs, Some((1, None)), None))
            .unwrap_or_else(|err| panic!("fuel module must parse: {err}"));
        let mut instance = WasmInstance::instantiate(module, 1_000)
            .unwrap_or_else(|err| panic!("fuel module must instantiate: {err}"));
        let _ = instance
            .call_export("f", &[])
            .unwrap_or_else(|err| panic!("call must succeed: {err}"));
        assert_eq!(instance.last_fuel_consumed, 4);

        // Naval reference brownout is exactly one `end` instruction.
        let naval = WasmModule::parse(&naval_reference_wasm())
            .unwrap_or_else(|err| panic!("naval reference must parse: {err}"));
        let mut instance = WasmInstance::instantiate(naval, 1_000)
            .unwrap_or_else(|err| panic!("naval reference must instantiate: {err}"));
        let _ = instance
            .call_export("ctdd_sut_brownout_reset", &[])
            .unwrap_or_else(|err| panic!("brownout must succeed: {err}"));
        assert_eq!(instance.last_fuel_consumed, 1);

        // Fuel exhaustion is a typed, deterministic trap: identical fault text
        // across two freshly instantiated guests with the same budget.
        let fault_a = match WasmInstance::instantiate(
            WasmModule::parse(&aerospace_reference_wasm())
                .unwrap_or_else(|err| panic!("aero reference must parse: {err}")),
            3,
        ) {
            Ok(mut guest) => match guest.call_export(
                "ctdd_sut_step",
                &[
                    WasmValue::I64(0),
                    WasmValue::F64(2.0),
                    WasmValue::F64(2.0),
                    WasmValue::F64(2.0),
                    WasmValue::I32(0),
                ],
            ) {
                Ok(_) => panic!("3 fuel must not run a full step"),
                Err(RigError::WasmExecutionFault(text)) => text,
                Err(err) => panic!("fuel exhaustion must be WasmExecutionFault, got {err}"),
            },
            Err(err) => panic!("aero reference must instantiate: {err}"),
        };
        let fault_b = match WasmInstance::instantiate(
            WasmModule::parse(&aerospace_reference_wasm())
                .unwrap_or_else(|err| panic!("aero reference must parse: {err}")),
            3,
        ) {
            Ok(mut guest) => match guest.call_export(
                "ctdd_sut_step",
                &[
                    WasmValue::I64(0),
                    WasmValue::F64(2.0),
                    WasmValue::F64(2.0),
                    WasmValue::F64(2.0),
                    WasmValue::I32(0),
                ],
            ) {
                Ok(_) => panic!("3 fuel must not run a full step"),
                Err(RigError::WasmExecutionFault(text)) => text,
                Err(err) => panic!("fuel exhaustion must be WasmExecutionFault, got {err}"),
            },
            Err(err) => panic!("aero reference must instantiate: {err}"),
        };
        assert_eq!(fault_a, fault_b);
        assert!(fault_a.contains("fuel"));
    }

    #[test]
    fn page_watermark_is_exact_and_memory_grow_fails_closed() {
        // "grow": (i32) -> i32 { local.get 0; memory.grow; end }
        let grow_body = vec![0x20, 0x00, 0x40, 0x00, 0x0B];
        let funcs =
            [TestFunc { export: Some("grow"), type_idx: 2, locals: Vec::new(), code: grow_body }];

        // Declared max 4 pages: 1 -> 3 grows, growing past 4 refuses with -1.
        let module = WasmModule::parse(&encode_test_module(&funcs, Some((1, Some(4))), None))
            .unwrap_or_else(|err| panic!("grow module must parse: {err}"));
        let mut instance = WasmInstance::instantiate(module, 1_000)
            .unwrap_or_else(|err| panic!("grow module must instantiate: {err}"));
        let old = instance
            .call_export("grow", &[WasmValue::I32(2)])
            .unwrap_or_else(|err| panic!("grow must succeed: {err}"));
        assert_eq!(old, vec![WasmValue::I32(1)]);
        assert_eq!(instance.pages, 3);
        assert_eq!(u64::from(instance.pages) * WASM_PAGE_BYTES, 196_608);

        let refused = instance
            .call_export("grow", &[WasmValue::I32(10)])
            .unwrap_or_else(|err| panic!("grow must not trap on over-limit: {err}"));
        assert_eq!(refused, vec![WasmValue::I32(-1)]);
        assert_eq!(instance.pages, 3, "failed grow must not move the watermark");

        // Unbounded module: the interpreter clamps to MAX_WASM_PAGES (1024).
        let funcs = [TestFunc {
            export: Some("grow"),
            type_idx: 2,
            locals: Vec::new(),
            code: vec![0x20, 0x00, 0x40, 0x00, 0x0B],
        }];
        let module = WasmModule::parse(&encode_test_module(&funcs, Some((1, None)), None))
            .unwrap_or_else(|err| panic!("grow module must parse: {err}"));
        let mut instance = WasmInstance::instantiate(module, 1_000)
            .unwrap_or_else(|err| panic!("grow module must instantiate: {err}"));
        let refused = instance
            .call_export("grow", &[WasmValue::I32(5_000)])
            .unwrap_or_else(|err| panic!("grow must not trap on over-limit: {err}"));
        assert_eq!(refused, vec![WasmValue::I32(-1)]);
        assert_eq!(instance.pages, 1);
    }

    #[test]
    fn brownout_and_step_traps_are_typed_and_fail_closed() {
        // Step returns 0 cleanly; brownout body executes `unreachable`.
        let funcs = [
            TestFunc {
                export: Some("ctdd_sut_step"),
                type_idx: 0,
                locals: Vec::new(),
                code: trivial_step_body(0),
            },
            TestFunc {
                export: Some("ctdd_sut_brownout_reset"),
                type_idx: 1,
                locals: Vec::new(),
                code: vec![0x00, 0x0B], // unreachable; end
            },
        ];
        let bytes = encode_test_module(&funcs, Some((1, None)), None);
        let mut kernel = WasmGuestSutKernel::from_wasm_bytes(
            "trap-guest",
            TargetProfile::AerospaceFlightControl,
            bytes,
            1_000,
        )
        .unwrap_or_else(|err| panic!("trap guest must construct: {err}"));

        kernel.brownout_reset();
        let recorded = kernel.last_fault();
        let Some(text) = recorded else {
            panic!("brownout trap must be recorded in last_fault");
        };
        assert!(text.contains("unreachable"), "typed trap must name the trap: {text}");

        // A type-mismatched operand stack (i64 where i32 result is declared)
        // is a typed execution fault, never a panic or wrong-typed read.
        let funcs = [TestFunc {
            export: Some("ctdd_sut_step"),
            type_idx: 0,
            locals: Vec::new(),
            code: vec![0x42, 0x01, 0x0B], // i64.const 1; end (declared -> i32)
        }];
        let bytes = encode_test_module(&funcs, Some((1, None)), None);
        let mut kernel = WasmGuestSutKernel::from_wasm_bytes(
            "stack-mismatch-guest",
            TargetProfile::AerospaceFlightControl,
            bytes,
            1_000,
        )
        .unwrap_or_else(|err| panic!("mismatch guest must construct: {err}"));
        let res = kernel.call_step_raw(0, 1.0, 1.0, 1.0, 0);
        assert!(matches!(res, Err(RigError::WasmExecutionFault(_))));

        // Out-of-bounds linear memory store is a typed trap as well.
        let funcs = [TestFunc {
            export: Some("ctdd_sut_step"),
            type_idx: 0,
            locals: Vec::new(),
            code: vec![
                0x41, 0x70, // i32.const -16 (0xFFFFFFF0)
                0x41, 0x00, // i32.const 0
                0x36, 0x02, 0x00, // i32.store
                0x0B,
            ],
        }];
        let bytes = encode_test_module(&funcs, Some((1, None)), None);
        let mut kernel = WasmGuestSutKernel::from_wasm_bytes(
            "oob-guest",
            TargetProfile::AerospaceFlightControl,
            bytes,
            1_000,
        )
        .unwrap_or_else(|err| panic!("oob guest must construct: {err}"));
        // `call_step_raw` surfaces the trap as a typed error (it does not
        // route through the trait `step`, so `last_fault` is untouched).
        let Err(RigError::WasmExecutionFault(text)) = kernel.call_step_raw(0, 1.0, 1.0, 1.0, 0)
        else {
            panic!("OOB store must be a typed execution fault");
        };
        assert!(text.contains("out of bounds"), "typed trap must name the OOB access: {text}");
    }

    #[test]
    fn malformed_module_corpus_is_typed_and_never_panics() {
        let header = [0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
        let mut cases: Vec<Vec<u8>> = vec![
            Vec::new(),
            b"\x00asm".to_vec(),
            [0x00, 0x61, 0x73, 0x6F, 0x01, 0x00, 0x00, 0x00].to_vec(), // bad magic
            [0x00, 0x61, 0x73, 0x6D, 0x02, 0x00, 0x00, 0x00].to_vec(), // bad version
            [0x0D, 0x00].to_vec(),                                     // unknown section id
        ];

        // Section length pointing past EOF.
        let mut m = header.to_vec();
        m.extend_from_slice(&[0x01, 0x7F, 0x01, 0x60, 0x00, 0x00]);
        cases.push(m);

        // Unterminated / overflowing u32 LEB128 in a section length.
        let mut m = header.to_vec();
        m.extend_from_slice(&[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0x7F]);
        cases.push(m);

        // Wrong func-type tag.
        let mut m = header.to_vec();
        push_section(&mut m, 1, &[0x01, 0x61, 0x00, 0x00]);
        cases.push(m);

        // Trailing bytes inside a section.
        let mut m = header.to_vec();
        push_section(&mut m, 1, &[0x01, 0x60, 0x00, 0x00, 0x00]);
        cases.push(m);

        // Memory section: zero memories / two memories / bad limits flags /
        // inverted limits.
        let mut m = header.to_vec();
        push_section(&mut m, 5, &[0x00]);
        cases.push(m);
        let mut m = header.to_vec();
        push_section(&mut m, 5, &[0x02, 0x00, 0x00]);
        cases.push(m);
        let mut m = header.to_vec();
        push_section(&mut m, 5, &[0x01, 0x02, 0x01, 0x01]);
        cases.push(m);
        let mut m = header.to_vec();
        push_section(&mut m, 5, &[0x01, 0x01, 0x02, 0x01]);
        cases.push(m);

        // Globals: bad mutability flag, init type mismatch, init missing `end`.
        let mut m = header.to_vec();
        push_section(&mut m, 6, &[0x01, 0x7F, 0x02, 0x41, 0x00, 0x0B]);
        cases.push(m);
        let mut m = header.to_vec();
        push_section(&mut m, 6, &[0x01, 0x7E, 0x00, 0x41, 0x00, 0x0B]);
        cases.push(m);
        let mut m = header.to_vec();
        push_section(&mut m, 6, &[0x01, 0x7F, 0x00, 0x41, 0x00]);
        cases.push(m);

        // Exports: unknown kind, non-UTF-8 name.
        let mut m = header.to_vec();
        push_section(&mut m, 7, &[0x01, 0x01, b'm', 0x04, 0x00]);
        cases.push(m);
        let mut m = header.to_vec();
        push_section(&mut m, 7, &[0x01, 0x01, 0xFF, 0x02, 0x00]);
        cases.push(m);

        // Data segment in non-zero mode.
        let mut m = header.to_vec();
        push_section(&mut m, 11, &[0x01, 0x01]);
        cases.push(m);

        // Function bodies: missing `end`, stray `else`, unknown opcode,
        // invalid blocktype, hostile local run count (the unbounded
        // allocation DoS regression).
        let mut m = header.to_vec();
        push_section(&mut m, 1, &[0x01, 0x60, 0x00, 0x00]);
        push_section(&mut m, 3, &[0x01, 0x00]);
        push_section(&mut m, 10, &[0x01, 0x03, 0x00, 0x41, 0x00]);
        cases.push(m);
        let mut m = header.to_vec();
        push_section(&mut m, 1, &[0x01, 0x60, 0x00, 0x00]);
        push_section(&mut m, 3, &[0x01, 0x00]);
        push_section(&mut m, 10, &[0x01, 0x03, 0x00, 0x05, 0x0B]);
        cases.push(m);
        let mut m = header.to_vec();
        push_section(&mut m, 1, &[0x01, 0x60, 0x00, 0x00]);
        push_section(&mut m, 3, &[0x01, 0x00]);
        push_section(&mut m, 10, &[0x01, 0x03, 0x00, 0x06, 0x0B]);
        cases.push(m);
        let mut m = header.to_vec();
        push_section(&mut m, 1, &[0x01, 0x60, 0x00, 0x00]);
        push_section(&mut m, 3, &[0x01, 0x00]);
        push_section(&mut m, 10, &[0x01, 0x05, 0x00, 0x02, 0xBF, 0x7F, 0x0B]);
        cases.push(m);
        let mut m = header.to_vec();
        push_section(&mut m, 1, &[0x01, 0x60, 0x00, 0x00]);
        push_section(&mut m, 3, &[0x01, 0x00]);
        push_section(&mut m, 10, &[0x01, 0x08, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0x0F, 0x7F, 0x0B]);
        cases.push(m);

        for case in &cases {
            let outcome = classify_parse(case);
            let Some(Err(code)) = outcome else {
                panic!(
                    "malformed corpus case must be refused with CTDD-RIG-020: {}",
                    case.iter().map(|b| format!("{b:02X}")).collect::<String>()
                );
            };
            assert_eq!(code, "CTDD-RIG-020");
            // Totality: re-parsing the exact same bytes is deterministic.
            assert_eq!(classify_parse(case), classify_parse(case));
        }

        // Structural sweep: every prefix of every reference guest must parse
        // total (Ok or typed Err, never panic), deterministically, and any
        // prefix that cuts into the final code section must be refused.
        for guest in [&aerospace_reference_wasm(), &naval_reference_wasm()] {
            let code_start = locate_last_section_start(guest);
            for cut in 0..guest.len() {
                let prefix = &guest[..cut];
                let outcome = classify_parse(prefix);
                assert_eq!(outcome, classify_parse(prefix), "nondeterministic parse");
                if cut > code_start {
                    assert!(
                        matches!(outcome, Some(Err(_))),
                        "prefix cut into the code section must be refused (len={cut})"
                    );
                }
            }

            // Deterministic single-byte mutation sweep: total decoding under
            // every hostile byte substitution.
            for idx in 0..guest.len() {
                for replacement in [0x00_u8, 0x7F, 0xFF] {
                    if replacement == guest[idx] {
                        continue;
                    }
                    let mut mutated = guest.clone();
                    mutated[idx] = replacement;
                    assert_eq!(
                        classify_parse(&mutated),
                        classify_parse(&mutated),
                        "nondeterministic parse under byte mutation"
                    );
                }
            }
        }
    }

    /// Parse outcome collapsed to a comparable classification: `None` for a
    /// clean module, `Some(Err(error_code))` for a typed refusal.
    fn classify_parse(bytes: &[u8]) -> Option<Result<(), String>> {
        match WasmModule::parse(bytes) {
            Ok(_) => None,
            Err(err) => Some(Err(err.code().to_owned())),
        }
    }

    /// Byte offset of the first byte of the final section's id (the code
    /// section is emitted last in both reference guests).
    fn locate_last_section_start(bytes: &[u8]) -> usize {
        let mut pos = 8;
        let mut last = 8;
        while pos < bytes.len() {
            last = pos;
            let mut cursor = pos + 1;
            let mut len = 0_u64;
            let mut shift = 0_u32;
            while let Some(&byte) = bytes.get(cursor) {
                cursor += 1;
                len |= u64::from(byte & 0x7F) << shift;
                shift += 7;
                if byte & 0x80 == 0 {
                    break;
                }
            }
            pos = cursor.saturating_add(usize::try_from(len).unwrap_or(usize::MAX));
        }
        last
    }
}
