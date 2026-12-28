//! MIR to native object code with Cranelift.
//!
//! Values have one of three classes. Zero-sized values have no storage.
//! Scalars (integers, `Bool`, string pointers, payload-free enums) live in SSA
//! variables. Aggregates (tuples, records, enums with payloads) live in memory
//! with a C-like layout: locals get stack slots, parameters arrive as pointers
//! to the caller's memory, and results are written through a pointer the
//! caller passes first.
//!
//! Where a recursive type contains itself, the component lives in a box: a
//! reference-counted heap cell (see `Types::is_boxed`). Boxes are shared on
//! copy and made unique before a write through them, which keeps value
//! semantics. Per-type "glue" functions retain, release and compare values
//! that contain boxes or enums; the runtime calls the release glue when the
//! last reference to a box goes away.

use crate::ast::{BinOp, UnaryOp};
use crate::driver::Cut;
use crate::hir::{
    ArrayOp, AtomicOp, Callee, EnvFn, FnId, FsFn, IoFn, LockMode, MapOp, Mutation, PathFn, PointerOp, ProcessFn,
    Program, ReflectOp, SharedOp, StdFn, StrOp, TaskOp, Touches, touches,
};
use crate::mir::{
    Body, Const, Local, Operand, Origin, Overlap, Piece, Place, Proj, Rvalue, SelectCase, Statement, Terminator,
    project,
};
use crate::numbers::NumOp;
use crate::source::{SourceMap, Span};
use crate::text_layout;
use crate::types::{AdtKind, ERR, FloatTy, Handle, IntTy, Mode, ModuleId, OK, Payload, SOME, Shown, Ty, TyKind, Types};
use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{
    self, AbiParam, ArgumentPurpose, InstBuilder, MemFlagsData, StackSlotData, StackSlotKind, TrapCode, UserFuncName,
    types,
};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_module::{DataDescription, DataId, FuncId, Linkage, Module};
use cranelift_object::{ObjectBuilder, ObjectModule};
use std::collections::HashMap;
use std::collections::HashSet;

mod cabi;
use cabi::{CTarget, Callback, define_adapter, define_inner};
mod calls;
mod collections;
mod control;
mod coverage;
mod entry;
mod frames;
mod glue;
mod live;
mod operators;
mod places;
mod runtime;
mod simd;
mod statements;
mod tables;
mod tasks;
mod values;
mod worker;
use glue::*;
use live::*;
pub(crate) use operators::by_range;
pub(crate) use places::in_data;
use runtime::*;

const POINTER: ir::Type = types::I64;
/// The count of a value nothing frees, a text's (`text_layout`) or a
/// function value's.
const IMMORTAL: u64 = text_layout::IMMORTAL as u64;
/// Size of a function value's header in the runtime (`FnObject`): the code
/// is at 16 and the captures follow the header.
const FN_HEADER: i64 = 40;
/// Size of a box header in the runtime (`BoxHeader`).
const BOX_HEADER: i64 = 16;
/// The size of the header of a `Ref[T]`'s object: its strong and weak
/// counts, the size of the value that follows, and whether it is garbage.
const REF_HEADER: i64 = 32;
/// Where the value starts in the box of a `reflect.Value` (`BoxObject`).
const REFLECT_VALUE: i64 = 40;
/// Size of an array header in the runtime (`ArrayHeader`): `len` is at 8 and
/// a deque's `head` at 24. An array's `head` is always 0.
const ARRAY_HEADER: i64 = 32;
/// Where a map's entries pointer and entry count (`hashes.len`) live in
/// `MapObject` of the runtime (`maps.rs`).
const MAP_ENTRIES: i32 = 24;
const MAP_LEN: i32 = 56;
/// The bytes a frame keeps for a text made there (`stack.rs`), after its
/// header: fewer than those of a text whose positions the runtime keeps by
/// its address, which a frame's room reuses.
const FRAMED_ROOM: u32 = text_layout::FRAMED_ROOM as u32;
/// Where a `std.sync` cell (`SyncObject`) keeps the address of its value,
/// after its count and its state.
const SYNC_VALUE: i32 = 16;
/// Where a text's header (`text_layout`) keeps its count, its length and
/// its room, and where its bytes start.
const STRING_COUNT: i32 = text_layout::COUNT as i32;
const STRING_LENGTH: i32 = text_layout::LENGTH as i32;
const STRING_ROOM: i32 = text_layout::ROOM as i32;
const STRING_BYTES: i64 = text_layout::BYTES as i64;

/// The word of a short text of these bytes, one to seven of them: its sign
/// marks it, its length is in its top byte and its bytes are the low ones
/// (`text_layout`).
fn short_text(bytes: &[u8]) -> Option<i64> {
    text_layout::short_word(bytes).map(|word| word as i64)
}
/// The count of a static array: so many references that releases never
/// bring it to one, so that a change copies it, as one of a shared array.
const SHARED_FOREVER: u64 = 1 << 62;
/// The bit of the count of a value in a region (`text_layout`).
const REGION: u64 = text_layout::REGION as u64;
/// The bytes of a region a frame keeps, and where its word `grows` is
/// (`Region` of the runtime).
const REGION_BYTES: u32 = 32;
const REGION_GROWS: i32 = 24;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Class {
    Zero,
    Scalar(ir::Type),
    Memory,
}

/// Placement of the components of a struct-like value.
#[derive(Clone, Default)]
struct Fields {
    offsets: Vec<u32>,
    boxed: Vec<bool>,
}

#[derive(Clone)]
enum Shape {
    Scalar,
    /// `T?` of an address that is never zero: the address, or zero for
    /// `none`, as C writes a null pointer.
    Niche,
    Struct(Fields),
    /// The tag is at offset 0; each variant's payload starts at `payload`.
    Enum {
        tag: ir::Type,
        payload: u32,
        variants: Vec<Fields>,
    },
}

#[derive(Clone)]
struct Layout {
    size: u32,
    align: u32,
    shape: Shape,
}

/// Where a component lives inside its container.
struct Slot {
    offset: u32,
    ty: Ty,
    boxed: bool,
}

/// A value during code generation.
#[derive(Copy, Clone)]
enum Val {
    Zero,
    Scalar(ir::Value),
    /// The address of an aggregate.
    Memory(ir::Value),
}

/// What the tools show for what is `@secret`.
const SECRET: &str = "<secret>";

fn int_type(int: IntTy) -> ir::Type {
    match int.bits() {
        8 => types::I8,
        16 => types::I16,
        32 => types::I32,
        64 => types::I64,
        _ => types::I128,
    }
}

/// `value` in LEB128: seven bits a byte, the lowest first.
fn leb128(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

/// Whether `tondo size` asks each function's symbol to be named.
static NAMING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The functions of the program's builds by their symbols, with their
/// names, files and whether each is the program's own, the standard
/// library's or a dependency's, while `tondo size` asks.
static NAMED: std::sync::Mutex<Vec<(String, String, String, &'static str)>> = std::sync::Mutex::new(Vec::new());

/// Asks the next builds to name their functions' symbols, or no longer;
/// what they named.
pub fn name_functions(on: bool) -> Vec<(String, String, String, &'static str)> {
    NAMING.store(on, std::sync::atomic::Ordering::Relaxed);
    std::mem::take(&mut *NAMED.lock().unwrap_or_else(|e| e.into_inner()))
}

fn symbol_name(index: usize, name: &str) -> String {
    let clean: String = name.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    format!("tondo_f{index}_{clean}")
}

/// Memory the program reaches, which never traps. It claims no alignment:
/// a vector of `std.simd` may lie at an address of 8 bytes, which x64's
/// instructions of 16 bytes would fault on if it claimed its own.
/// The generator's vector of 128 bits with lanes of `lane`: a mask's is its
/// vector's, as a comparison gives all ones or zero in each lane.
/// Whether code for `isa` does vectors of 256 bits with instructions of that
/// width: an x64 with AVX2 (step 22b of `std.simd`). There a vector of 256
/// bits is one register, as one of 128 is everywhere.
pub(crate) fn wide_vectors(isa: &dyn cranelift_codegen::isa::TargetIsa) -> bool {
    let has = |name: &str| isa.isa_flags().iter().any(|flag| flag.name == name && flag.as_bool() == Some(true));
    isa.name() == "x64" && has("has_avx") && has("has_avx2")
}

/// The bit that marks, among the sets of features of the processor a
/// function needs, those of a version's generator (rule 19 of `std.simd`).
const VERSION: u32 = 1 << 31;

/// A function's body for the build's level, its version for a higher one,
/// and where they pass a vector differently, what calls the version as the
/// build's level calls: code of the version's level, which converts.
#[derive(Clone, Copy)]
struct Versions {
    base: FuncId,
    version: FuncId,
    bridge: Option<FuncId>,
    /// Whether the function's name is a dispatcher: not where a `Vector[T]`
    /// in its signature has another width in the version (18.11), which
    /// only code of its level calls, as the build's level calls the body.
    dispatch: bool,
}

/// Which functions get a version for a level whose vectors are wider (rule
/// 19 of `std.simd`): those whose code uses vectors of more than 128 bits.
/// A version passes such a vector as its level does, so a function stays
/// without one where it passes one through a `fn(...)` value, a task's body
/// too, or to a function without a version, as those take it as the
/// build's level does;
/// and where it calls C, as its calls of C are built in their turn. A
/// function whose `Vector[T]` is the widest of its code has a clone of 256
/// bits (18.11), the body of its version, which `version_body` gives; a
/// clone is no function of its own, and calls clones, whose functions then
/// need a version.
fn versioned(types: &Types, bodies: &[Body], version_body: &[usize], base_of: &[Option<usize>]) -> Vec<bool> {
    use crate::simd::{SimdOp, wide};
    fn rvalues(body: &Body) -> impl Iterator<Item = &Rvalue> {
        body.blocks.iter().flat_map(|block| &block.stmts).filter_map(|stmt| match stmt {
            Statement::Assign(_, rvalue, _) => Some(&**rvalue),
            _ => None,
        })
    }
    let passes_wide = |body: &Body| {
        wide(types, body.result) || body.params.iter().any(|param| wide(types, body.locals[param.0 as usize]))
    };
    let fn_wide = |ty: Ty| match types.kind(types.repr(ty)) {
        TyKind::Fn(params, result, ..) => params.iter().any(|&param| wide(types, param)) || wide(types, *result),
        _ => false,
    };
    let mut versioned: Vec<bool> = (0..bodies.len())
        .map(|index| {
            if base_of[index].is_some() {
                return false;
            }
            let body = &bodies[version_body[index]];
            // A clone differs from the body as `Vector[T]` does, as its
            // `lanes()` does too.
            let mut uses = version_body[index] != index || body.locals.iter().any(|&ty| wide(types, ty));
            for rvalue in rvalues(body) {
                match rvalue {
                    Rvalue::Call(Callee::Std(StdFn::Simd(SimdOp::Accelerated(width))), _) if width.bits() > 128 => {
                        uses = true
                    }
                    Rvalue::Call(Callee::Extern(_), _) | Rvalue::Callback(..) | Rvalue::ExternFn(_) => return false,
                    Rvalue::CallIndirect(Operand::Copy(callee), _) if fn_wide(body.place_ty(types, callee)) => {
                        return false;
                    }
                    // The runtime calls a task's body as the build's level
                    // does, and takes its result as the spawn says.
                    Rvalue::Spawn(Operand::Copy(task), ..) if fn_wide(body.place_ty(types, task)) => return false,
                    _ => {}
                }
            }
            uses
        })
        .collect();
    loop {
        let mut changed = false;
        for index in 0..bodies.len() {
            let body = &bodies[version_body[index]];
            let calls_unversioned = rvalues(body).any(|rvalue| match rvalue {
                Rvalue::Call(Callee::Fn(id), _) => match base_of[id.0 as usize] {
                    Some(base) => !versioned[base],
                    None => !versioned[id.0 as usize] && passes_wide(&bodies[id.0 as usize]),
                },
                _ => false,
            });
            if versioned[index] && calls_unversioned {
                versioned[index] = false;
                changed = true;
            }
        }
        if !changed {
            return versioned;
        }
    }
}

pub(crate) fn vector_type(types: &Types, lane: Ty) -> ir::Type {
    let lane = match types.kind(types.repr(lane)) {
        TyKind::Int(int) => int_type(*int),
        TyKind::Float(FloatTy::F32) => types::F32,
        TyKind::Float(FloatTy::F64) => types::F64,
        _ => types::I8,
    };
    lane.by(128 / lane.bits()).expect("a vector of 128 bits")
}

fn flags() -> MemFlagsData {
    MemFlagsData::new().with_notrap()
}

/// How an object is built: `meta` counts a step at each call and each turn
/// of a loop, for a provider or generator (27.7); a debug build for a
/// debugger; for another machine; live; or counting what runs, with what
/// each counter counts.
pub struct Options<'o> {
    pub meta: bool,
    pub debug: bool,
    pub target: Option<&'o str>,
    /// The level of processor the code is for (toolchain 7.8).
    pub cpu: &'o crate::target::Cpu,
    pub live: Option<&'o mut crate::live::Build>,
    pub coverage: Option<&'o mut Vec<Counted>>,
    /// The build `tondo test --fuzz` searches with (testing 10.6): it counts
    /// the dependencies' code too, and tells the runtime what the counted
    /// code compares.
    pub fuzz: bool,
    /// Where the program comes from (`roots.rs`), or nothing.
    pub roots: &'o str,
    /// Whether a build without probes leaves a place at each line for a
    /// logpoint (toolchain 7.5): not with `--no-logpoints` or the
    /// project's `[build] logpoints = false`.
    pub logpoints: bool,
}

/// Compiles the program to an object file.
pub fn compile(program: &Program, bodies: &[Body], sources: &SourceMap, options: Options) -> Result<Vec<u8>, String> {
    let built = generate(program, bodies, sources, options);
    match program.types.too_large.get() {
        Some(&ty) => Err(format!(
            "a value of `{}` takes more than 2 GiB, as a type stores its fields in itself: keep one of them in an `Array`, which holds its elements apart",
            program.types.display(ty)
        )),
        None => built,
    }
}

/// The most that a function's values may take in its frame, which the code
/// generator holds to 1 GiB with what it saves there beside them.
const FRAME_LIMIT: u64 = (1 << 30) - (1 << 20);

/// What a function's values take in its frame.
fn frame(function: &ir::Function) -> u64 {
    function.sized_stack_slots.values().map(|slot| u64::from(slot.size).next_multiple_of(8)).sum()
}

fn generate(program: &Program, bodies: &[Body], sources: &SourceMap, options: Options) -> Result<Vec<u8>, String> {
    let building = crate::times::part("IR");
    let Options { meta, debug, target, cpu, mut live, coverage, fuzz, roots, logpoints } = options;
    let mut flags = settings::builder();
    // A debug build keeps the code as written, statement after statement.
    flags.set("opt_level", if debug { "none" } else { "speed" }).map_err(|e| e.to_string())?;
    if !debug {
        // Each function on 32 bytes, so that the loops the code generator
        // starts on 32 bytes within it are on the processor's own (`vcode.rs`).
        flags.set("log2_min_function_alignment", "5").map_err(|e| e.to_string())?;
    }
    flags.set("is_pic", "true").map_err(|e| e.to_string())?;
    // A frame touches each page of the stack that it takes, from the top, so
    // that one larger than what is left of the stack faults in the guard and
    // does not pass it. A page, and not a task's guard: a callback runs on the
    // stack of the thread of C that made it, whose guard may be a page. Only a
    // function whose frame passes one has a probe.
    for (flag, value) in
        [("enable_probestack", "true"), ("probestack_strategy", "inline"), ("probestack_size_log2", "12")]
    {
        flags.set(flag, value).map_err(|e| e.to_string())?;
    }
    // Integers of 128 bits pass as C passes them, in two registers.
    flags.set("enable_llvm_abi_extensions", "true").map_err(|e| e.to_string())?;
    // Cranelift checks the IR of every function it compiles, more than
    // once: the debug build of tondo, which the tests run, keeps checking,
    // and the one that ships compiles without it (docs/speed.md, B1).
    flags.set("enable_verifier", if cfg!(debug_assertions) { "true" } else { "false" }).map_err(|e| e.to_string())?;
    // Code for this machine's system or for a target's, with the features
    // of the processor its level has (toolchain 7.8): what the system's
    // conventions ask of the code, as macOS signing return addresses, stays
    // as cranelift-native sets it.
    // A function that needs features beyond the level is compiled with
    // them: a generator for each set of them the program's functions need.
    // What `tondo asm` reads of a function's blocks, as what a turn of a
    // loop runs.
    if keeping_code() {
        flags.set("machine_code_cfg_info", "true").map_err(|e| e.to_string())?;
    }
    let flags = settings::Flags::new(flags);
    let isa_at = |cpu: &crate::target::Cpu, needs: u32| -> Result<cranelift_codegen::isa::OwnedTargetIsa, String> {
        let mut builder = match target {
            Some(triple) => cranelift_codegen::isa::lookup_by_name(triple).map_err(|e| format!("{triple}: {e}"))?,
            None => cranelift_native::builder().map_err(|e| format!("unsupported host: {e}"))?,
        };
        for (flag, on) in cpu.settings_with(needs) {
            builder.set(flag, if on { "true" } else { "false" }).map_err(|e| format!("{flag}: {e}"))?;
        }
        builder.finish(flags.clone()).map_err(|e| e.to_string())
    };
    let isa = isa_at(cpu, 0)?;
    let mut isas = HashMap::new();
    for body in bodies.iter().filter(|body| body.needs != 0) {
        if let std::collections::hash_map::Entry::Vacant(entry) = isas.entry(body.needs) {
            entry.insert(isa_at(cpu, body.needs)?);
        }
    }
    // The versions of rule 19 of `std.simd`: a release build for an x64
    // level without AVX2 compiles the functions that use wider vectors once
    // more, for `x86-64-v3`, which the processor picks as the program runs.
    let x64 = isa.name() == "x64";
    let mut version_body: Vec<usize> = (0..bodies.len()).collect();
    let mut base_of = vec![None; bodies.len()];
    // The copies of a function and of its clone that take their caller's
    // region are such a pair too (`regions`).
    let copies: HashMap<u32, usize> =
        bodies.iter().enumerate().filter_map(|(index, body)| Some((body.copy_of?, index))).collect();
    for (&base, &clone) in &program.clones {
        let copied = copies.get(&base.0).zip(copies.get(&clone.0)).map(|(&base, &clone)| (base, clone));
        for (base, clone) in [(base.0 as usize, clone.0 as usize)].into_iter().chain(copied) {
            version_body[base] = clone;
            base_of[clone] = Some(base);
        }
    }
    let versioned = match x64 && !wide_vectors(&*isa) && !debug && live.is_none() && coverage.is_none() && !fuzz {
        true => versioned(&program.types, bodies, &version_body, &base_of),
        false => vec![false; bodies.len()],
    };
    // Without versions a clone is a function of its own, which nothing
    // calls, as tables of every function in order, a debugger's, want.
    if !versioned.contains(&true) {
        version_body = (0..bodies.len()).collect();
        base_of = vec![None; bodies.len()];
    }
    let level = match versioned.contains(&true) {
        true => Some(crate::target::Cpu::parse("x86-64-v3", cpu.arch, None)?),
        false => None,
    };
    if let Some(level) = &level {
        for (body, _) in bodies.iter().zip(&versioned).filter(|(_, versioned)| **versioned) {
            if let std::collections::hash_map::Entry::Vacant(entry) = isas.entry(body.needs | VERSION) {
                entry.insert(isa_at(level, body.needs)?);
            }
        }
    }
    let shapes = Shapes::new(&program.types, &*isa);
    let builder =
        ObjectBuilder::new(isa, "tondo", cranelift_module::default_libcall_names()).map_err(|e| e.to_string())?;
    let mut cg = Codegen {
        isas,
        versions: Vec::new(),
        version_body: version_body.clone(),
        versions_level: level.as_ref().map(crate::target::Cpu::needed),
        roots,
        cpu: cpu.needed(),
        module: ObjectModule::new(builder),
        types: &program.types,
        sources,
        meta,
        functions: Vec::new(),
        runtime: HashMap::new(),
        strings: HashMap::new(),
        text_count: 0,
        arrays: 0,
        empty_array: None,
        byte_arrays: HashMap::new(),
        shapes,
        glue: HashMap::new(),
        pending_glue: Vec::new(),
        map_glue: HashMap::new(),
        identities: HashMap::new(),
        loans: bodies.iter().map(|body| body.loans.clone()).collect(),
        display: &program.display,
        shown_parts: &program.shown_parts,
        views: &program.views,
        fn_values: HashMap::new(),
        pending_thunks: Vec::new(),
        externs: &program.externs,
        c_functions: HashMap::new(),
        callbacks: HashMap::new(),
        pending_callbacks: Vec::new(),
        library: None,
        traced: Vec::new(),
        debug: None,
        debug_functions: Vec::new(),
        debug_slots: HashMap::new(),
        debug_code: HashMap::new(),
        debug_sites: Vec::new(),
        dump: None,
        logpoints,
        dump_bindings: HashMap::new(),
        dump_words: HashMap::new(),
        building_version: false,
        live: None,
        current: 0,
        takes_osr: bodies.iter().map(|body| body.osr.is_some()).collect(),
        leaves: crate::lower::leaves(program, bodies),
        forwarders: HashMap::new(),
        pending_forwarders: Vec::new(),
        coverage: None,
        fuzz,
        testing: !program.tests.is_empty(),
        ordered: !program.tests.is_empty() && !crate::driver::measured() && !keeping_code(),
        contexts: program
            .contexts
            .iter()
            .map(|fns| (fns.clone(), program.types.handle_result(bodies[fns.maker.0 as usize].result)))
            .collect(),
    };
    if coverage.is_some() {
        let counters =
            cg.module.declare_data("tondo_coverage", Linkage::Local, true, false).map_err(|e| e.to_string())?;
        cg.coverage = Some((counters, Vec::new()));
    }

    if debug {
        let table = cg.module.declare_data("tondo_debug", Linkage::Local, false, false).map_err(|e| e.to_string())?;
        cg.debug = Some(table);
    }
    // Any other program says what its dumps show.
    if !debug && cg.live.is_none() && coverage.is_none() && !Gen::fuzzing(&cg) {
        let table = cg.module.declare_data("tondo_dump", Linkage::Local, false, false).map_err(|e| e.to_string())?;
        cg.dump = Some(table);
    }
    for (index, body) in bodies.iter().enumerate() {
        // A clone is compiled as its function's version, which the clones
        // that call it call.
        if let Some(base) = base_of[index] {
            let id = cg.versions[base].map_or(cg.functions[base], |versions| versions.version);
            cg.functions.push(id);
            cg.versions.push(None);
            continue;
        }
        let signature = cg.signature(body);
        let name = symbol_name(index, &body.name);
        if NAMING.load(std::sync::atomic::Ordering::Relaxed) {
            let file = sources.file_of(body.span.start);
            let part = match () {
                _ if file.logical.starts_with("<std>/") => "std",
                _ if file.dependency => "dependency",
                _ => "program",
            };
            let named = (name.clone(), body.name.clone(), file.logical.clone(), part);
            NAMED.lock().unwrap_or_else(|e| e.into_inner()).push(named);
        }
        let id = cg.module.declare_function(&name, Linkage::Local, &signature).map_err(|e| e.to_string())?;
        cg.functions.push(id);
        // A function with a version: `id` calls the body of the build's
        // level, or the version, by the processor.
        let version = match versioned[index] {
            false => None,
            true => {
                let isa = &cg.isas[&(body.needs | VERSION)];
                let compiled = &bodies[version_body[index]];
                let wide = Shapes::new(cg.types, &**isa).signature(compiled);
                let declare = |cg: &mut Codegen, suffix: &str, signature: &ir::Signature| {
                    let named = format!("{name}{suffix}");
                    cg.module.declare_function(&named, Linkage::Local, signature).map_err(|e| e.to_string())
                };
                // A `Vector[T]` in the signature has 256 bits in the version.
                let typed = |body: &Body| {
                    (body.params.iter().map(|p| body.locals[p.0 as usize]).collect::<Vec<_>>(), body.result)
                };
                let dispatch = typed(body) == typed(compiled);
                let base = match dispatch {
                    true => declare(&mut cg, "_base", &signature)?,
                    false => id,
                };
                let version = declare(&mut cg, "_avx2", &wide)?;
                let bridge = match dispatch && wide != signature {
                    false => None,
                    true => Some(declare(&mut cg, "_bridge", &signature)?),
                };
                Some(Versions { base, version, bridge, dispatch })
            }
        };
        cg.versions.push(version);
    }
    if let Some(build) = live.as_deref_mut() {
        cg.live = Some(LiveCodegen::new(&mut cg.module, build, bodies, &program.types, &cg.contexts)?);
    }
    for (index, export) in program.exports.iter().enumerate() {
        cg.export(index, export)?;
    }
    let mut context = cg.module.make_context();
    let mut builder_context = FunctionBuilderContext::new();
    // The IR of every function is built on every core, and what each asks
    // to declare is declared in the functions' order (see `worker`);
    // `compile_all` compiles them on every core.
    let mut jobs = Vec::new();
    let mut job = |id: FuncId,
                   context: &mut cranelift_codegen::Context,
                   traced: Option<&str>,
                   (sites, latent): (Vec<Site>, Latent),
                   source: Option<&Body>,
                   body,
                   needs| {
        let func = std::mem::replace(&mut context.func, ir::Function::new());
        let traced = traced.map(str::to_string);
        let declaration = source.map(|body| body.span).filter(|&span| span != Span::default());
        let inlined = source.map(|body| body.inlined.clone()).unwrap_or_default();
        jobs.push(Job { id, func, traced, shown: None, sites, latent, inlined, declaration, body, needs, file: None });
    };
    // Each function, then the versions of those that have one.
    let built = {
        let shared = worker::Shared::new(&cg);
        let mut work: Vec<(usize, bool)> =
            (0..bodies.len()).filter(|&index| base_of[index].is_none()).map(|index| (index, false)).collect();
        work.extend((0..bodies.len()).filter(|&index| cg.versions[index].is_some()).map(|index| (index, true)));
        crate::parallel::map(&work, 1, |&(index, version)| {
            (index, version, worker::build(&shared, bodies, index, version))
        })
    };
    for (index, version, mut built) in built {
        let body = &bodies[if version { cg.version_body[index] } else { index }];
        cg.current = index;
        cg.building_version = version;
        cg.made_for(Some(Callable::Function(FnId(index as u32))));
        // The runner that calls the tests is not the program's; a test's
        // suites are, and a debugger shows their frames.
        let runner = !program.tests.is_empty() && program.main.is_some_and(|main| index == main.0 as usize);
        let traced = (!runner).then_some(body.name.as_str());
        let (id, needs) = match cg.versions[index] {
            Some(versions) if version => (versions.version, body.needs | VERSION),
            Some(versions) => (versions.base, body.needs),
            None => (cg.functions[index], body.needs),
        };
        if built.serial {
            // A function that calls C has no version.
            context.func.signature = cg.signature(body);
            context.func.name = UserFuncName::user(0, index as u32);
            let built = FnCodegen::new(&mut cg, body, bodies, &mut context.func, &mut builder_context).run();
            job(id, &mut context, traced, built, Some(body), index, needs);
        } else {
            worker::replay(&mut cg, bodies, &mut built);
            context.func = built.func;
            job(id, &mut context, traced, (built.sites, built.latent), Some(body), index, needs);
        }
        cg.module.clear_context(&mut context);
    }
    cg.building_version = false;
    cg.made_for(None);
    // What calls a function with a version: the version, where the
    // processor has its level.
    for (index, body) in bodies.iter().enumerate() {
        let Some(versions) = cg.versions[index].filter(|versions| versions.dispatch) else { continue };
        let id = cg.functions[index];
        context.func.signature = cg.module.declarations().get_function_decl(id).signature.clone();
        context.func.name = UserFuncName::user(0, index as u32);
        define_dispatcher(&mut cg, versions, &mut context.func, &mut builder_context);
        job(id, &mut context, Some(""), (Vec::new(), Latent::default()), None, 0, 0);
        cg.module.clear_context(&mut context);
        if let Some(bridge) = versions.bridge {
            context.func.signature = cg.module.declarations().get_function_decl(bridge).signature.clone();
            context.func.name = UserFuncName::user(0, index as u32);
            define_bridge(&mut cg, body, versions.version, &mut context.func, &mut builder_context);
            job(bridge, &mut context, Some(""), (Vec::new(), Latent::default()), None, 0, body.needs | VERSION);
            cg.module.clear_context(&mut context);
        }
    }
    let trace = cg.module.declare_data("tondo_trace", Linkage::Local, false, false).map_err(|e| e.to_string())?;
    let patch = cg.live.as_ref().is_some_and(|live| live.patch.is_some());
    // A library for C, whose package may have a `main` of its own, which
    // it does not run.
    let main = program.main.filter(|_| program.c_api.name.is_none());
    match main {
        // A patch starts nothing: the running program calls into it. With no
        // context left, it registers none in the place of those of before.
        _ if patch && live.as_ref().is_some_and(|build| build.contexts.is_empty()) => {}
        _ if patch => {
            let register = cg.patch_contexts(&mut context, &mut builder_context)?;
            job(register, &mut context, None, (Vec::new(), Latent::default()), None, 0, 0);
        }
        Some(main) => {
            let main = main.0 as usize;
            let entry =
                cg.entry_point(main, bodies[main].result, &program.tests, &mut context, &mut builder_context)?;
            job(entry, &mut context, None, (Vec::new(), Latent::default()), None, 0, 0);
            cg.module.clear_context(&mut context);
            let start =
                cg.process_main(entry, !program.exports.is_empty(), bodies, trace, &mut context, &mut builder_context)?;
            job(start, &mut context, None, (Vec::new(), Latent::default()), None, 0, 0);
        }
        None => {
            let init = cg.library_start(trace, &mut context, &mut builder_context)?;
            job(init, &mut context, None, (Vec::new(), Latent::default()), None, 0, 0);
            cg.library = Some(init);
            // `<name>_stop`, and the same under a name every library of
            // Tondo has, by which `ffi.Library` knows one (toolchain 7.7).
            if let Some(name) = &program.c_api.name {
                for symbol in [format!("{name}_stop"), crate::header::STOP.to_string()] {
                    cg.module.clear_context(&mut context);
                    let stop = cg.library_stop(&symbol, &mut context, &mut builder_context)?;
                    job(stop, &mut context, None, (Vec::new(), Latent::default()), None, 0, 0);
                }
            }
        }
    }
    cg.module.clear_context(&mut context);
    while let Some((target, thunk)) = cg.pending_thunks.pop() {
        context.func.signature = cg.module.declarations().get_function_decl(thunk).signature.clone();
        context.func.name = UserFuncName::user(3, thunk.as_u32());
        define_thunk(&mut cg, &bodies[target.0 as usize], target, &mut context.func, &mut builder_context);
        // In the table of the trace, without lines, for its handler.
        job(thunk, &mut context, Some(""), (Vec::new(), Latent::default()), None, 0, 0);
        cg.module.clear_context(&mut context);
    }
    while let Some((target, forward)) = cg.pending_forwarders.pop() {
        context.func.signature = cg.module.declarations().get_function_decl(forward).signature.clone();
        context.func.name = UserFuncName::user(6, forward.as_u32());
        define_forwarder(&mut cg, target, &mut context.func, &mut builder_context);
        job(forward, &mut context, Some(""), (Vec::new(), Latent::default()), None, 0, 0);
        cg.module.clear_context(&mut context);
    }
    while let Some(callback) = cg.pending_callbacks.pop() {
        context.func.signature = cg.module.declarations().get_function_decl(callback.adapter).signature.clone();
        context.func.name = UserFuncName::user(4, callback.adapter.as_u32());
        define_adapter(&mut cg, &callback, &mut context.func, &mut builder_context);
        job(callback.adapter, &mut context, None, (Vec::new(), Latent::default()), None, 0, 0);
        cg.module.clear_context(&mut context);
        context.func.signature = cg.module.declarations().get_function_decl(callback.inner).signature.clone();
        context.func.name = UserFuncName::user(5, callback.inner.as_u32());
        define_inner(&mut cg, &bodies[callback.target.0 as usize], &callback, &mut context.func, &mut builder_context);
        job(
            callback.inner,
            &mut context,
            Some(&bodies[callback.target.0 as usize].name),
            (Vec::new(), Latent::default()),
            None,
            0,
            0,
        );
        cg.module.clear_context(&mut context);
    }
    // A patch's conversions of the running program's values, which the
    // runtime calls as frames move, with the glue that releases what they
    // convert from and to.
    for function in live.as_ref().map(|build| build.migrations.clone()).unwrap_or_default() {
        let body = &bodies[function.0 as usize];
        let mut signature = cg.module.make_signature();
        signature.params.extend([AbiParam::new(POINTER), AbiParam::new(POINTER)]);
        signature.returns.push(AbiParam::new(types::I8));
        let name = format!("tondo_convert{}", function.0);
        let id = cg.module.declare_function(&name, Linkage::Local, &signature).map_err(|e| e.to_string())?;
        context.func.signature = signature;
        context.func.name = UserFuncName::user(7, id.as_u32());
        define_conversion(&mut cg, body, function, &mut context.func, &mut builder_context);
        job(id, &mut context, None, (Vec::new(), Latent::default()), None, 0, 0);
        cg.module.clear_context(&mut context);
        let TyKind::Option(new) = *cg.types.kind(body.result) else { unreachable!("a conversion gives `T?`") };
        let old = body.locals[body.params[0].0 as usize];
        let mut release = |ty: Ty| cg.types.needs_drop(ty).then(|| cg.glue(Glue::Release, ty));
        let entry = (id, release(old), release(new));
        let index = cg.live.as_ref().expect("a live build").conversions.len();
        cg.live.as_mut().expect("a live build").conversions.push(entry);
        if live.as_ref().is_some_and(|build| build.objects.contains(&index)) {
            let (from, to) = (cg.identity(old), cg.identity(new));
            let layout = cg.layout(new);
            let visit = cg.types.can_cycle(new).then(|| cg.glue(Glue::Visit, new));
            let object = (index, from, to, layout.size, layout.align, entry.2, visit);
            cg.live.as_mut().expect("a live build").objects.push(object);
        }
    }
    let asking = keeping_code();
    let mut glues: HashMap<FuncId, (Glue, Ty)> = HashMap::new();
    while let Some((kind, ty, id)) = cg.pending_glue.pop() {
        context.func.signature = cg.glue_signature(kind);
        context.func.name = UserFuncName::user(2, id.as_u32());
        cg.made_for(Some(Callable::Glue(id)));
        define_glue(&mut cg, kind, ty, &mut context.func, &mut builder_context);
        job(id, &mut context, None, (Vec::new(), Latent::default()), None, 0, 0);
        glues.insert(id, (kind, ty));
        cg.module.clear_context(&mut context);
    }
    drop(building);
    if let Some(job) = jobs.iter().find(|job| frame(&job.func) > FRAME_LIMIT) {
        let (what, holds) = match glues.get(&job.id) {
            Some(&(kind, ty)) => (format!("the {}", glue::shown(&cg, kind, ty)), Some(ty)),
            None => match (&bodies[job.body], job.declaration) {
                (body, Some(at)) => {
                    let largest = body.locals.iter().copied().max_by_key(|&ty| cg.layout(ty).size);
                    (format!("`{}` ({})", body.name, sources.location(at)), largest)
                }
                _ => ("a function that calls another".to_string(), None),
            },
        };
        let values = holds.map_or(String::new(), |ty| {
            format!(
                ", with values of `{}`, of {} MiB each",
                program.types.display(ty),
                cg.layout(ty).size.div_ceil(1 << 20)
            )
        });
        return Err(format!(
            "{what} needs {} MiB of stack, which none has{values}: a type stores its fields in itself, so keep what they hold in an `Array`, which holds its elements apart",
            frame(&job.func).div_ceil(1 << 20)
        ));
    }
    if asking {
        for job in jobs.iter_mut().filter(|job| job.traced.is_none()) {
            job.shown = glues.get(&job.id).map(|&(kind, ty)| glue::shown(&cg, kind, ty));
        }
    }
    let compiling = crate::times::part("Cranelift");
    if crate::times::keeping() {
        for job in jobs.iter_mut().filter(|job| job.traced.is_some()) {
            job.file = bodies.get(job.body).map(|body| sources.file_of(body.span.start).logical.clone());
        }
    }
    cg.compile_all(jobs)?;
    drop(compiling);
    let _writing = crate::times::part("object");

    if let (Some(out), Some((counters, counted))) = (coverage, cg.coverage.take()) {
        let mut data = cranelift_module::DataDescription::new();
        data.define_zeroinit(counted.len().max(1) * 8);
        cg.module.define_data(counters, &data).map_err(|e| e.to_string())?;
        *out = counted;
    }
    cg.trace_table(trace);
    if let Some(debug) = cg.debug {
        cg.debug_table(debug);
    }
    if let Some(dump) = cg.dump {
        cg.dump_table(dump);
    }
    if let Some(build) = live {
        cg.live_points(build, bodies);
        cg.live_tables(build, trace)?;
    }
    // The DWARF of a debug build, for gdb and lldb.
    let debugged: Vec<_> = match debug {
        true => cg.traced.iter().map(|function| (function.id, cg.dwarf_rows(function))).collect(),
        false => Vec::new(),
    };
    let mut product = cg.module.finish();
    if debug {
        let functions: Vec<crate::debuginfo::Function> = debugged
            .into_iter()
            .zip(&cg.traced)
            .map(|((id, rows), function)| crate::debuginfo::Function {
                symbol: product.function_symbol(id),
                name: function.name.clone(),
                size: function.size,
                rows,
            })
            .collect();
        crate::debuginfo::write(&mut product.object, "program", &functions)?;
    }
    product.emit().map_err(|e| e.to_string())
}

struct Codegen<'a> {
    /// The generator of each set of features of the processor some
    /// function needs beyond the level (toolchain 7.8); the module's is the
    /// level's. With `VERSION` set, of the level of the versions.
    isas: HashMap<u32, cranelift_codegen::isa::OwnedTargetIsa>,
    /// The functions with a version for a higher level (rule 19 of
    /// `std.simd`): where `functions` holds what calls the one the
    /// processor runs.
    versions: Vec<Option<Versions>>,
    /// The body each function's version is compiled from: its own, or its
    /// clone where `Vector[T]` has 256 bits (18.11).
    version_body: Vec<usize>,
    /// That level and what it needs, a line each, for the runtime.
    versions_level: Option<String>,
    /// Where the program comes from, which the runtime gives to tools.
    roots: &'a str,
    /// The level of processor the program is for and what it needs, a
    /// line each, which the runtime checks before the program's code.
    cpu: String,
    module: ObjectModule,
    types: &'a Types,
    /// Each context's functions and the type of its record (11.16).
    contexts: Vec<(crate::hir::ContextFns, Ty)>,
    sources: &'a SourceMap,
    /// Counts steps, for the `meta` profile.
    meta: bool,
    functions: Vec<FuncId>,
    runtime: HashMap<Rt, FuncId>,
    strings: HashMap<String, DataId>,
    /// The texts made, which number their data.
    text_count: usize,
    /// How many static arrays there are, which names the next.
    arrays: usize,
    /// The one empty array, of any element type, that `[]` and `Array[T]()` are.
    empty_array: Option<DataId>,
    /// The static arrays of embedded files, by their bytes.
    byte_arrays: HashMap<std::sync::Arc<[u8]>, DataId>,
    shapes: Shapes<'a>,
    glue: HashMap<(Glue, Ty), FuncId>,
    pending_glue: Vec<(Glue, Ty, FuncId)>,
    map_glue: HashMap<Ty, DataId>,
    /// The identity of each type a `reflect.Value` holds: a static with its
    /// name.
    identities: HashMap<Ty, DataId>,
    /// Which parameters of each function are loans (`Body::loans`).
    loans: Vec<Vec<bool>>,
    /// The user `Display.display` of types displayed inside collections.
    display: &'a HashMap<Ty, FnId>,
    shown_parts: &'a HashSet<Ty>,
    views: &'a HashMap<Ty, (FnId, Ty)>,
    /// The static `fn(...)` object of each named function used as a value,
    /// and its thunk with the uniform calling convention.
    fn_values: HashMap<FnId, (DataId, FuncId)>,
    pending_thunks: Vec<(FnId, FuncId)>,
    /// The `extern fn` declarations, and the C functions imported so far by
    /// symbol, with the signature of their import.
    externs: &'a [crate::hir::Extern],
    c_functions: HashMap<String, (FuncId, ir::Signature)>,
    /// The C function that runs a function or closure body for C, by the
    /// `extern fn(...)` type it has, and those still to define with the
    /// function that makes the call from a frame.
    callbacks: HashMap<(FnId, Ty), FuncId>,
    pending_callbacks: Vec<Callback>,
    /// In a library, what starts it: the first call from C runs it.
    library: Option<FuncId>,
    /// The functions of the stack trace table, with their calls.
    traced: Vec<Traced>,
    /// A debug build's probes (toolchain 7.6): each function's name and
    /// the bindings it shows, and each probe's source and function.
    debug: Option<DataId>,
    /// Each function's name, whether it takes a loan of its caller's (a
    /// `mut` or `var` parameter, or a closure's environment), and its
    /// bindings.
    debug_functions: Vec<(String, bool, Vec<DebugBinding>)>,
    /// Where each debug function's slots are, by its number.
    debug_slots: HashMap<u32, (i64, i64)>,
    /// Each debug function's number among the traced functions, by its
    /// own: a debugger finds a frame's function by its code, as the
    /// closures of a function share its name.
    debug_code: HashMap<u32, usize>,
    /// A debug build's probes: where each is, its function, and whether its
    /// line goes on there from the code before.
    debug_sites: Vec<(u32, u32, bool)>,
    /// A build without probes: the table of what its dumps show, and the
    /// bindings of each function, by its number.
    dump: Option<DataId>,
    /// Whether it leaves a place for a logpoint at each line.
    logpoints: bool,
    /// By the function's number, and whether of its version.
    dump_bindings: HashMap<(usize, bool), Vec<DumpBinding>>,
    /// The number of each static object a dump shows as a constant.
    dump_words: HashMap<DataId, usize>,
    /// Whether what is built now is a function's version.
    building_version: bool,
    live: Option<LiveCodegen>,
    /// The body whose IR is being built.
    current: usize,
    /// Which bodies take a live build's hidden parameter.
    takes_osr: Vec<bool>,
    /// Whether the program's code that writes a value may give nothing
    /// (`lower::leaves`).
    leaves: bool,
    /// In a live build, what closures call their bodies through.
    forwarders: HashMap<FnId, FuncId>,
    pending_forwarders: Vec<(FnId, FuncId)>,
    /// A test build that counts what runs (testing 10.3): its counters,
    /// and what each counts.
    coverage: Option<(DataId, Vec<Counted>)>,
    /// A build for the search of `--fuzz`.
    fuzz: bool,
    testing: bool,
    /// Whether it tells the runtime what tasks share, for the orders of its
    /// tests (testing 8.10): a build of tests that measures none, and that
    /// `tondo asm` does not read, which shows what a benchmark runs.
    ordered: bool,
}

/// What a counter of a test build with coverage counts (testing 10.3):
/// the runs of a line of the project's code, the calls of a function, or
/// the times a branch went one way, with where its branch is and what the
/// way is called.
#[derive(Clone, Debug)]
pub enum Counted {
    Line { file: String, line: usize },
    Function { file: String, line: usize, name: String },
    Way { file: String, line: usize, column: usize, branch: (usize, usize), label: String },
}

/// Calls one of the program's functions: directly, or in a live build
/// through its slot, which a patch may point at new code.
fn call_body<'t, G: Gen<'t> + ?Sized>(cg: &mut G, fb: &mut FunctionBuilder, id: FnId, args: &[ir::Value]) -> ir::Inst {
    call_body_with(cg, fb, id, args, None)
}

/// A call with the state a frame brings to the new code, or none.
fn call_body_with<'t, G: Gen<'t> + ?Sized>(
    cg: &mut G,
    fb: &mut FunctionBuilder,
    id: FnId,
    args: &[ir::Value],
    state: Option<ir::Value>,
) -> ir::Inst {
    let mut args = args.to_vec();
    if cg.takes_osr(id) {
        args.push(state.unwrap_or_else(|| fb.ins().iconst(types::I64, 0)));
    }
    let args = &args[..];
    cg.calls(id);
    let func = cg.direct(id);
    let Some((table, slot)) = cg.slot_of(id) else {
        let callee = cg.declare_func_in_func(func, fb.func);
        return fb.ins().call(callee, args);
    };
    // A frame that moves enters the code its state is for, which a patch
    // that comes meanwhile does not change.
    let code = match state {
        Some(state) => fb.ins().load(POINTER, flags(), state, 8),
        None => {
            let table = cg.declare_data_in_func(table, fb.func);
            let base = fb.ins().symbol_value(POINTER, table);
            fb.ins().load(POINTER, flags(), base, (slot * 8) as i32)
        }
    };
    let signature = cg.function_signature(func);
    let signature = fb.import_signature(signature);
    fb.ins().call_indirect(signature, code, args)
}

/// The place of the call that a frame of old code moves with, which only waits
/// from then on to pass on what the new code returns: none of the source's, and
/// not none either, as whoever lets go of old code asks which frames run it.
const MOVED: u32 = 0x7fff_fffe;

/// The line of the last logpoint site in a function and in each inlined
/// call its code is in, by the call's scope.
type LatentLines = Vec<(Option<u32>, usize)>;

/// A binding a debug build's probe shows: its name, its type and the glue
/// that shows it.
/// A binding the debugger shows: its name, type, how it shows, and for a
/// type with a view, how it shows as it is.
type DebugBinding = (String, Ty, FuncId, Option<FuncId>);

/// A binding of a build without probes, as a dump shows it: its name, its
/// type, the glue that shows it, where it is, its place among those an
/// explicit panic keeps, and the inlined call it is of.
type DumpBinding = (String, Ty, Option<FuncId>, DumpPlace, Option<u32>, Option<u32>, Option<Span>);

/// Where a dump finds a binding: in what a value label says, in a stack
/// slot, or behind a pointer a value label says.
#[derive(Clone, Copy)]
enum DumpPlace {
    Value(u32),
    Slot(u32),
    Pointer(u32),
    /// A record kept as a local for each field, which the dump shows from
    /// the bindings named after its fields (`mir::Split`).
    Fields,
    /// A constant the code keeps nowhere: its bits, or the address of the
    /// static object it is.
    Word(u64),
    Data(DataId),
}

/// A compiled function for stack traces: its name, size and, for each
/// call, the offset it returns to and where its source starts; and where
/// the code of each statement starts, for profiles.
struct Traced {
    id: FuncId,
    name: String,
    size: u32,
    calls: Vec<(u32, u32)>,
    handlers: Vec<(u32, u32)>,
    lines: Vec<(u32, u32)>,
    sites: Vec<Site>,
    inlined: Vec<crate::mir::Inlined>,
    declaration: Option<Span>,
    /// What a dump finds in it, by the function's number, and where.
    body: usize,
    labelled: Vec<(u32, u32, u32, Located)>,
    slots: Vec<(u32, i64)>,
    saved: Vec<(u16, i64, u32)>,
    /// Its latent sites: where each starts, how long it is, and its site.
    latent: Vec<(u32, u32, u32)>,
    /// The next latent site of each in its block (`Follow`).
    follows: Vec<Follow>,
    /// Whether it is a function's version (rule 19 of `std.simd`), whose
    /// bindings are its own, as its code keeps them elsewhere.
    version: bool,
}

/// Where a statement's code is in the source, the type of the local it
/// assigns, and the inlined call it comes from (`Body::inlined`).
type Site = (u32, Option<Ty>, Option<u32>);

/// A binding that a line of a block gave a value, by its label, the label
/// of that value alone, and the latent sites of the block after it, until
/// the binding's next value or the block's end, as a run of their places
/// in `Latent::sites`: the binding is shown at those only where that value
/// is (`fresh`). One run for each value, not one for each site and binding,
/// which in a long block would be as many as the square of its lines.
type Stale = (u32, u32, u32, u32);

/// Where the labels of single values start, past those of bindings.
const GENERATIONS: u32 = 1 << 31;

/// A latent site, the next of its block, both by their source locations,
/// and the bindings the code between them gives values, by their labels:
/// a logpoint takes there what its own site did not know yet.
type Follow = (u32, u32, Vec<u32>);

/// What a function's latent sites tell of its bindings: the sites, by their
/// source locations, in the order they were made.
#[derive(Default)]
struct Latent {
    sites: Vec<u32>,
    stale: Vec<Stale>,
    follows: Vec<Follow>,
}

/// A function whose IR is built, to compile; `traced` names it in stack
/// traces.
struct Job {
    id: FuncId,
    func: ir::Function,
    traced: Option<String>,
    /// The name of glue while `tondo asm` asks for code, by what it does
    /// and the type it is of, which names the calls of it too.
    shown: Option<String>,
    /// Where each statement's code is in the source, and the type of the
    /// local it assigns, so that a sample of the memory it allocates names
    /// its type: the source location of an instruction indexes this, from 1.
    sites: Vec<Site>,
    latent: Latent,
    inlined: Vec<crate::mir::Inlined>,
    declaration: Option<Span>,
    /// The body it is of.
    body: usize,
    /// The features of the processor it needs beyond the level, which pick
    /// the generator it is compiled with (toolchain 7.8).
    needs: u32,
    /// Its file, when `--timings` keeps the time it takes.
    file: Option<String>,
}

/// A function's machine code, its relocations, and its size and calls for
/// stack traces.
struct Compiled {
    /// The IR as it was and as Cranelift left it, when `tondo asm` asks.
    ir: Option<(String, String)>,
    /// Where its instructions end and the constants they read start.
    code_end: u32,
    alignment: u64,
    bytes: Vec<u8>,
    relocs: Vec<cranelift_module::ModuleReloc>,
    size: u32,
    calls: Vec<(u32, u32)>,
    /// Each `try_call`'s return address and handler.
    handlers: Vec<(u32, u32)>,
    /// Where each run of code of one statement starts, and the statement's
    /// site, `0` for code of none.
    lines: Vec<(u32, u32)>,
    /// In a debug build, where its bindings' addresses and which of them
    /// hold values are in its frame, from the frame pointer, by the
    /// function's number in the debugger's table.
    debug_slots: Option<(u32, i64, i64)>,
    /// For a dump, where each value label is over the code, and where each
    /// stack slot is from the frame pointer.
    labelled: Vec<(u32, u32, u32, Located)>,
    slots: Vec<(u32, i64)>,
    saved: Vec<(u16, i64, u32)>,
    /// The calls left as nothing until a logpoint needs them: where each
    /// starts, how long it is, and its statement's site.
    latent: Vec<(u32, u32, u32)>,
    /// For `tondo asm`: where each block of its machine code starts, where
    /// each goes, and where the cold blocks start.
    blocks: (Vec<u32>, Vec<(u32, u32)>, Option<u32>),
}

/// Where a value label is: in a register, by its number and whether it is
/// an integer's, or at an offset from the canonical frame address.
#[derive(Clone, Copy)]
enum Located {
    Register(u8, bool),
    Frame(i64),
}

/// Where a compiled function keeps the registers it saves, from the
/// canonical frame address, and from where in its code on they are there: a
/// dump reads the caller's values there.
fn saved_registers(
    isa: &dyn cranelift_codegen::isa::TargetIsa,
    code: &cranelift_codegen::CompiledCode,
) -> Vec<(u16, i64, u32)> {
    use gimli::UnwindSection;
    use gimli::write::{Address, EhFrame, EndianVec, FrameTable};
    let (Ok(Some(cranelift_codegen::isa::unwind::UnwindInfo::SystemV(info))), Some(cie)) =
        (code.create_unwind_info(isa), isa.create_systemv_cie())
    else {
        return Vec::new();
    };
    let mut table = FrameTable::default();
    let cie = table.add_cie(cie);
    table.add_fde(cie, info.to_fde(Address::Constant(0)));
    let mut written = EhFrame(EndianVec::new(gimli::LittleEndian));
    if table.write_eh_frame(&mut written).is_err() {
        return Vec::new();
    }
    let bytes = written.0.into_vec();
    let frame = gimli::read::EhFrame::new(&bytes, gimli::LittleEndian);
    let bases = gimli::read::BaseAddresses::default();
    let mut entries = frame.entries(&bases);
    let mut saved: Vec<(u16, i64, u32)> = Vec::new();
    while let Ok(Some(entry)) = entries.next() {
        let gimli::read::CieOrFde::Fde(partial) = entry else { continue };
        let Ok(fde) = partial.parse(gimli::read::EhFrame::cie_from_offset) else { continue };
        let mut context = gimli::read::UnwindContext::new();
        let Ok(mut rows) = fde.rows(&frame, &bases, &mut context) else { continue };
        while let Ok(Some(row)) = rows.next_row() {
            for (register, rule) in row.registers() {
                if let gimli::read::RegisterRule::Offset(offset) = rule
                    && !saved.iter().any(|&(known, ..)| known == register.0)
                {
                    saved.push((register.0, *offset, row.start_address() as u32));
                }
            }
        }
    }
    saved
}

/// Where each value label of a compiled function is.
/// A binding that a line gave a new value shows at a later site of its
/// block only where that value is: the optimizer may make the value after
/// the site, where the binding's place still holds the one before, which
/// would show as if it were the binding's now. There it is not known.
/// A site cuts a binding's ranges only where its call lies in one, and the
/// calls of two sites never overlap: so each binding is cut at the sites of
/// its runs that lie in its ranges, in the order of the sites, as it would
/// be by checking every site of every run, and a long block costs as much
/// as its ranges hold sites, not as the square of its lines. Each label's
/// ranges are kept apart, in the order they would have in one list.
fn fresh(labelled: &mut Vec<(u32, u32, u32, Located)>, latent: &[(u32, u32, u32)], stale: &Latent) {
    let mut code: HashMap<u32, (u32, u32)> = HashMap::new();
    for &(at, length, site) in latent {
        code.entry(site).or_insert((at, length));
    }
    // Each site's call by the site's place, and the places by where their
    // calls are.
    let calls: Vec<Option<(u32, u32)>> = stale.sites.iter().map(|site| code.get(site).copied()).collect();
    let mut placed: Vec<(u32, u32)> =
        calls.iter().enumerate().filter_map(|(place, call)| call.map(|(at, _)| (at, place as u32))).collect();
    placed.sort_unstable();
    let mut ranges: HashMap<u32, Vec<(u32, u32, Located)>> = HashMap::new();
    for (of, start, end, located) in labelled.drain(..) {
        ranges.entry(of).or_default().push((start, end, located));
    }
    let mut runs: HashMap<u32, Vec<(u32, u32, u32)>> = HashMap::new();
    for &(label, generation, from, to) in &stale.stale {
        runs.entry(label).or_default().push((from, to, generation));
    }
    for (label, mut its) in runs {
        its.sort_unstable();
        let Some(of) = ranges.get(&label) else { continue };
        let mut cuts: Vec<(u32, u32)> = Vec::new();
        for &(start, end, _) in of {
            let first = placed.partition_point(|&(at, _)| at < start);
            for &(_, place) in placed[first..].iter().take_while(|&&(at, _)| at < end) {
                let run = its.partition_point(|&(_, to, _)| to <= place);
                if let Some(&(from, _, generation)) = its.get(run)
                    && from <= place
                {
                    cuts.push((place, generation));
                }
            }
        }
        cuts.sort_unstable();
        cuts.dedup();
        for (place, generation) in cuts {
            let Some((at, length)) = calls[place as usize] else { continue };
            let covers = |&(start, end, _): &(u32, u32, Located)| start <= at && at < end;
            if ranges.get(&generation).is_some_and(|of| of.iter().any(covers)) {
                continue;
            }
            let Some(of) = ranges.get_mut(&label) else { continue };
            let mut kept = Vec::new();
            for &(start, end, located) in of.iter().filter(|range| covers(range)) {
                kept.extend((start < at).then_some((start, at, located)));
                kept.extend((at + length < end).then_some((at + length, end, located)));
            }
            of.retain(|range| !covers(range));
            of.extend(kept);
        }
    }
    let mut labels: Vec<u32> = ranges.keys().copied().filter(|&of| of < GENERATIONS).collect();
    labels.sort_unstable();
    for of in labels {
        let mut its = ranges.remove(&of).unwrap_or_default();
        its.sort_by_key(|&(start, ..)| start);
        labelled.extend(its.into_iter().map(|(start, end, located)| (of, start, end, located)));
    }
}

fn labelled(ranges: &cranelift_codegen::ValueLabelsRanges) -> Vec<(u32, u32, u32, Located)> {
    let mut out = Vec::new();
    for (label, ranges) in ranges {
        for range in ranges {
            let located = match range.loc {
                cranelift_codegen::LabelValueLoc::CFAOffset(offset) => Some(Located::Frame(offset)),
                cranelift_codegen::LabelValueLoc::Reg(reg) => {
                    reg.to_real_reg().map(|reg| Located::Register(reg.hw_enc(), format!("{:?}", reg.class()) == "Int"))
                }
            };
            out.extend(located.map(|located| (label.as_u32(), range.start, range.end, located)));
        }
    }
    out.sort_by_key(|&(label, start, ..)| (label, start));
    out
}

/// The functions whose code `tondo asm` asks codegen to keep, by what
/// their names hold, and whether with their IR (toolchain 7.19).
static ASKED: std::sync::Mutex<Option<Asked>> = std::sync::Mutex::new(None);

/// What `tondo asm` asks codegen to keep: the functions, by name, the
/// glue whose name holds `glue`, all of it for an empty one, whether with
/// their IR, and whether with the ISLE rules applied to them.
#[derive(Clone)]
pub struct Asked {
    pub names: std::collections::HashSet<String>,
    pub glue: Option<String>,
    pub ir: bool,
    pub rules: bool,
}
static KEPT: std::sync::Mutex<Vec<Kept>> = std::sync::Mutex::new(Vec::new());

/// The code of a function `tondo asm` asked for: its machine code, what
/// each relocation in it names, where each run of a statement's code
/// starts with where the statement starts in the source, and its IR before
/// and after Cranelift optimizes it.
pub struct Kept {
    pub name: String,
    /// Glue, named by what it does and the type it is of.
    pub glue: bool,
    pub bytes: Vec<u8>,
    /// Where the instructions end, and the constants they read start.
    pub code_end: usize,
    pub targets: Vec<(u32, String)>,
    pub lines: Vec<(u32, Option<u32>)>,
    pub ir: Option<(String, String)>,
    /// The ISLE rules applied to it, with `rules` (`crate::rules`).
    pub rules: Vec<(String, String, u64, bool)>,
    /// Where each block of its code starts, where each goes, and where the
    /// cold blocks, after every other, start.
    pub blocks: (Vec<u32>, Vec<(u32, u32)>, Option<u32>),
}

/// Asks the next builds to keep the code of the functions named; or no
/// longer.
pub fn keep_code(asked: Option<Asked>) {
    #[cfg(feature = "rules")]
    crate::rules::counting(asked.as_ref().is_some_and(|asked| asked.rules));
    *ASKED.lock().unwrap_or_else(|e| e.into_inner()) = asked;
}

/// Whether the builds keep code, for `tondo asm`.
fn keeping_code() -> bool {
    ASKED.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

/// The code kept since it was asked for.
pub fn kept_code() -> Vec<Kept> {
    std::mem::take(&mut *KEPT.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Compiles a function's IR to machine code, keeping its IR as it was and
/// as Cranelift left it when `ir` asks.
fn compile_one(
    isa: &dyn cranelift_codegen::isa::TargetIsa,
    context: &mut cranelift_codegen::Context,
    id: FuncId,
    function: ir::Function,
    ir: bool,
) -> Result<Compiled, String> {
    context.clear();
    let dumps = function.dfg.values_labels.is_some();
    let before = ir.then(|| function.display().to_string());
    context.func = function;
    // What a latent site or `tondo_rt_keep_registers` calls is the runtime, in
    // the same image: keeping `keep_registers` colocated emits a direct `bl` on
    // aarch64 rather than a GOT load through a scratch register that could
    // overwrite a value kept for a dump.
    let dfg = &mut context.func.dfg;
    for (_, callee) in dfg.ext_funcs.iter_mut() {
        callee.colocated |= callee.patchable
            || dfg.signatures[callee.signature].call_conv == cranelift_codegen::isa::CallConv::PreserveAll;
    }
    context.compile(isa, &mut Default::default()).map_err(|e| format!("{:?}", e.inner))?;
    let ir = before.map(|before| (before, context.func.display().to_string()));
    let code = context.compiled_code().expect("compiled code");
    let sources = code.buffer.get_srclocs_sorted();
    let site_of = |at: u32| {
        let source = sources.get(sources.partition_point(|s| s.end <= at)).filter(|s| s.start <= at);
        source.map_or(0, |source| source.loc.as_abs().bits())
    };
    let latent: Vec<(u32, u32, u32)> = code
        .buffer
        .patchable_call_sites()
        .map(|call| (call.ret_addr - call.len, call.len, site_of(call.ret_addr - 1)))
        .collect();
    let calls = code
        .buffer
        .call_sites()
        .filter_map(|call| {
            let at = call.ret_addr - 1;
            let source = sources.get(sources.partition_point(|s| s.end <= at)).filter(|s| s.start <= at)?;
            let loc = source.loc.as_abs();
            (!loc.is_default()).then(|| (call.ret_addr, loc.bits()))
        })
        .collect();
    let handlers = code
        .buffer
        .call_sites()
        .filter_map(|call| match call.exception_handlers {
            [cranelift_codegen::MachExceptionHandler::Default(at)] if at.is_offset() => {
                Some((call.ret_addr, at.as_offset()))
            }
            _ => None,
        })
        .collect();
    // A function of many lines has as many sites as relocations: each is
    // looked for among the sites in order, which never overlap.
    let mut spans: Vec<(u32, u32)> = latent.iter().map(|&(start, length, _)| (start, start + length)).collect();
    spans.sort_unstable();
    let in_latent = |at: u32| {
        let after = spans.partition_point(|&(start, _)| start <= at);
        after > 0 && at < spans[after - 1].1
    };
    let relocs = code
        .buffer
        .relocs()
        .iter()
        .filter(|reloc| !in_latent(reloc.offset))
        .map(|reloc| cranelift_module::ModuleReloc::from_mach_reloc(reloc, &context.func, id))
        .collect();
    // A latent site is nothing until a logpoint writes its call.
    let mut bytes = code.buffer.data().to_vec();
    for &(start, length, _) in &latent {
        let mut at = start as usize;
        while at < (start + length) as usize {
            let left = (start + length) as usize - at;
            let nop = code.buffer.nop_units.iter().rev().find(|nop| nop.len() <= left).expect("a nop that fits");
            bytes[at..at + nop.len()].copy_from_slice(nop);
            at += nop.len();
        }
    }
    Ok(Compiled {
        ir,
        code_end: sources.iter().map(|s| s.end).max().unwrap_or(code.buffer.data().len() as u32),
        latent,
        alignment: code.buffer.min_alignment as u64,
        bytes,
        relocs,
        size: code.code_info().total_size,
        calls,
        handlers,
        lines: sources
            .iter()
            .map(|s| (s.start, Some(s.loc.as_abs().bits()).filter(|&at| at < MOVED).unwrap_or(0)))
            .collect(),
        debug_slots: debug_slots(code.buffer.frame_layout()),
        blocks: (code.bb_starts.clone(), code.bb_edges.clone(), code.cold_start),
        labelled: labelled(&code.value_labels_ranges),
        saved: if dumps { saved_registers(isa, code) } else { Vec::new() },
        slots: code.buffer.frame_layout().map_or(Vec::new(), |layout| {
            let at = |offset: u32| i64::from(offset) - i64::from(layout.frame_to_fp_offset);
            layout.stackslots.iter().map(|(slot, data)| (slot.as_u32(), at(data.offset))).collect()
        }),
    })
}

/// Where the keyed slots of a debug build's function are from its frame
/// pointer: its number, then the slot of which bindings hold values, then
/// that of their addresses.
fn debug_slots(layout: Option<&cranelift_codegen::MachBufferFrameLayout>) -> Option<(u32, i64, i64)> {
    let layout = layout?;
    let (mut function, mut alive, mut addresses) = (None, None, None);
    for (_, slot) in layout.stackslots.iter() {
        let Some(key) = slot.key else { continue };
        let at = i64::from(slot.offset) - i64::from(layout.frame_to_fp_offset);
        function = Some((key.bits() >> 1) as u32);
        match key.bits() & 1 {
            0 => alive = Some(at),
            _ => addresses = Some(at),
        }
    }
    Some((function?, alive?, addresses?))
}

/// What the code generator knows of the program's types without declaring
/// anything: their classes and layouts, and the signatures that pass them,
/// which any core can work out.
struct Shapes<'t> {
    types: &'t Types,
    layouts: HashMap<Ty, Layout>,
    call_conv: cranelift_codegen::isa::CallConv,
    abi: cabi::Abi,
    /// Whether a vector of 256 bits is one register (`wide_vectors`).
    wide: bool,
}

impl<'t> Shapes<'t> {
    fn new(types: &'t Types, isa: &dyn cranelift_codegen::isa::TargetIsa) -> Shapes<'t> {
        let abi = match (isa.name(), isa.default_call_conv()) {
            ("aarch64", call_conv) => {
                cabi::Abi::Arm64 { apple: call_conv == cranelift_codegen::isa::CallConv::AppleAarch64 }
            }
            _ => cabi::Abi::X64,
        };
        let wide = wide_vectors(isa);
        Shapes { types, layouts: HashMap::new(), call_conv: isa.default_call_conv(), abi, wide }
    }

    fn make_signature(&self) -> ir::Signature {
        ir::Signature::new(self.call_conv)
    }

    fn class(&mut self, ty: Ty) -> Class {
        let repr = self.types.repr(ty);
        match self.types.kind(repr) {
            TyKind::Unit | TyKind::Never | TyKind::Error => Class::Zero,
            TyKind::Param(_) | TyKind::Opaque(..) => {
                unreachable!("monomorphization leaves only concrete types")
            }
            TyKind::Bool => Class::Scalar(types::I8),
            TyKind::Int(int) => Class::Scalar(int_type(*int)),
            TyKind::Float(FloatTy::F32) => Class::Scalar(types::F32),
            TyKind::Float(FloatTy::F64) => Class::Scalar(types::F64),
            TyKind::Char => Class::Scalar(types::I32),
            TyKind::Byte => Class::Scalar(types::I8),
            TyKind::String
            | TyKind::Array(_)
            | TyKind::Deque(_)
            | TyKind::Map(..)
            | TyKind::Set(_)
            | TyKind::Fn(..)
            | TyKind::CFn(..)
            | TyKind::Handle(..)
            | TyKind::Pointer(_) => Class::Scalar(POINTER),
            TyKind::CArray(..) => Class::Memory,
            // A vector of 128 bits is one register, and one of 256 where the
            // processor has instructions of that width; a wider one, its
            // parts in memory.
            TyKind::Vector(width, lane) => match width.bits() {
                128 => Class::Scalar(vector_type(self.types, *lane)),
                256 if self.wide => Class::Scalar(vector_type(self.types, *lane).by(2).expect("256 bits")),
                _ => Class::Memory,
            },
            // A mask's lanes are integers as wide as its vector's.
            TyKind::Mask(width, lane) => match width.bits() {
                128 => Class::Scalar(vector_type(self.types, *lane).as_int()),
                256 if self.wide => Class::Scalar(vector_type(self.types, *lane).as_int().by(2).expect("256 bits")),
                _ => Class::Memory,
            },
            TyKind::Tuple(_) | TyKind::Adt(_) | TyKind::Option(_) | TyKind::Result(..) | TyKind::Union(_) => {
                let layout = self.layout(repr);
                match layout.shape {
                    Shape::Niche => Class::Scalar(POINTER),
                    Shape::Enum { tag, .. } if layout.size == tag.bytes() => Class::Scalar(tag),
                    _ if layout.size == 0 => Class::Zero,
                    _ => Class::Memory,
                }
            }
        }
    }

    /// The size of a `ty`: past what an offset reaches, the build ends with an
    /// error that names the type, whatever is made of this one.
    fn bounded(&self, ty: Ty, size: u64) -> u32 {
        match i32::try_from(size + 15) {
            // With room to round it up to where the next one may begin.
            Ok(_) => size as u32,
            Err(_) => {
                self.types.too_large.get_or_init(|| ty);
                8
            }
        }
    }

    fn fields(&mut self, container: Ty, components: &[Ty]) -> (Fields, u32, u32) {
        let (mut size, mut align, mut fields) = (0u32, 1u32, Fields::default());
        for &component in components {
            let boxed = self.types.is_boxed(container, component);
            let (component_size, component_align) = if boxed {
                (8, 8)
            } else {
                let layout = self.layout(component);
                (layout.size, layout.align)
            };
            let offset = size.next_multiple_of(component_align);
            fields.offsets.push(offset);
            fields.boxed.push(boxed);
            size = self.bounded(container, offset as u64 + component_size as u64);
            align = align.max(component_align);
        }
        (fields, size, align)
    }

    fn layout(&mut self, ty: Ty) -> Layout {
        let ty = self.types.repr(ty);
        if let Some(layout) = self.layouts.get(&ty) {
            return layout.clone();
        }
        let layout = if let TyKind::Option(inner) = *self.types.kind(ty)
            && self.types.is_address(inner)
        {
            Layout { size: 8, align: 8, shape: Shape::Niche }
        } else if let TyKind::Vector(width, _) | TyKind::Mask(width, _) = *self.types.kind(ty) {
            Layout { size: width.bits() / 8, align: 8, shape: Shape::Scalar }
        } else if let TyKind::CArray(element, count) = *self.types.kind(ty) {
            let element = self.layout(element);
            let size = self.bounded(ty, element.size as u64 * count as u64);
            Layout { size, align: element.align, shape: Shape::Scalar }
        } else if let Some(c) = self.types.c_layout(ty) {
            // An `extern type`: C's layout, without padding when packed.
            let (mut size, mut align, mut fields) = (0u32, 1u32, Fields::default());
            for component in self.types.components(ty).expect("a record") {
                let layout = self.layout(component);
                // C aligns an `__int128` to 16 bytes.
                let natural = if self.class(component) == Class::Scalar(types::I128) { 16 } else { layout.align };
                let component_align = if c.packed { 1 } else { natural };
                // A union's fields share its memory.
                let offset = if c.union { 0 } else { size.next_multiple_of(component_align) };
                fields.offsets.push(offset);
                fields.boxed.push(false);
                size = size.max(self.bounded(ty, offset as u64 + layout.size as u64));
                align = align.max(component_align);
            }
            let align = align.max(c.align);
            Layout { size: size.next_multiple_of(align), align, shape: Shape::Struct(fields) }
        } else if let Some(components) = self.types.components(ty) {
            let (fields, size, align) = self.fields(ty, &components);
            Layout { size: size.next_multiple_of(align), align, shape: Shape::Struct(fields) }
        } else if let Some(variants) = self.types.variants(ty) {
            let tag = self.scalar_type(self.types.tag_ty(ty));
            let (mut payload_size, mut payload_align, mut placed) = (0, 1, Vec::new());
            for components in &variants {
                let (fields, size, align) = self.fields(ty, components);
                payload_size = payload_size.max(size);
                payload_align = payload_align.max(align);
                placed.push(fields);
            }
            let payload = tag.bytes().next_multiple_of(payload_align);
            let align = payload_align.max(tag.bytes());
            let size = match payload_size {
                0 => tag.bytes(),
                _ => self.bounded(ty, (payload as u64 + payload_size as u64).next_multiple_of(align as u64)),
            };
            Layout { size, align, shape: Shape::Enum { tag, payload, variants: placed } }
        } else {
            let size = match self.class(ty) {
                Class::Scalar(t) => t.bytes(),
                _ => 0,
            };
            // An integer of 128 bits is two words, aligned as one.
            Layout { size, align: size.clamp(1, 8), shape: Shape::Scalar }
        };
        self.layouts.insert(ty, layout.clone());
        layout
    }

    fn scalar_type(&mut self, ty: Ty) -> ir::Type {
        match self.class(ty) {
            Class::Scalar(t) => t,
            other => unreachable!("not a scalar: {other:?}"),
        }
    }

    /// The component that `proj` selects inside a value of type `ty`.
    fn slot(&mut self, ty: Ty, proj: Proj) -> Slot {
        let component = project(self.types, ty, proj);
        match (self.layout(ty).shape, proj) {
            (Shape::Struct(fields), Proj::Field(index)) => {
                Slot { offset: fields.offsets[index as usize], ty: component, boxed: fields.boxed[index as usize] }
            }
            (Shape::Niche, Proj::Variant(SOME, 0)) => Slot { offset: 0, ty: component, boxed: false },
            (Shape::Enum { payload, variants, .. }, Proj::Variant(variant, index)) => {
                let fields = &variants[variant as usize];
                Slot {
                    offset: payload + fields.offsets[index as usize],
                    ty: component,
                    boxed: fields.boxed[index as usize],
                }
            }
            _ => unreachable!("projection does not match the layout"),
        }
    }

    fn signature(&mut self, body: &Body) -> ir::Signature {
        let mut signature = self.make_signature();
        if self.class(body.result) == Class::Memory {
            signature.params.push(AbiParam::new(POINTER));
        }
        for (index, &param) in body.params.iter().enumerate() {
            match self.class(body.locals[param.0 as usize]) {
                // A loan is the address of the caller's place.
                _ if body.loans[index] => signature.params.push(AbiParam::new(POINTER)),
                Class::Zero => {}
                Class::Scalar(ty) => signature.params.push(AbiParam::new(ty)),
                Class::Memory => signature.params.push(AbiParam::new(POINTER)),
            }
        }
        // The region a copy that takes its caller's makes its result in.
        if body.copy_of.is_some() {
            signature.params.push(AbiParam::new(POINTER));
        }
        // A live build's hidden parameter: the state a frame brings from
        // the old code.
        if body.osr.is_some() {
            signature.params.push(AbiParam::new(types::I64));
        }
        if let Class::Scalar(ty) = self.class(body.result) {
            signature.returns.push(AbiParam::new(ty));
        }
        signature
    }

    /// The calling convention of a `fn(...)` value: the result slot when
    /// the result lives in memory, the captures' address, then the
    /// parameters. Closure bodies and thunks follow it.
    fn uniform_signature(&mut self, params: &[Ty], loans: &[bool], result: Ty) -> ir::Signature {
        let mut signature = self.make_signature();
        if self.class(result) == Class::Memory {
            signature.params.push(AbiParam::new(POINTER));
        }
        signature.params.push(AbiParam::new(POINTER));
        for (&param, &loan) in params.iter().zip(loans) {
            match self.class(param) {
                _ if loan => signature.params.push(AbiParam::new(POINTER)),
                Class::Zero => {}
                Class::Scalar(ty) => signature.params.push(AbiParam::new(ty)),
                Class::Memory => signature.params.push(AbiParam::new(POINTER)),
            }
        }
        if let Class::Scalar(ty) = self.class(result) {
            signature.returns.push(AbiParam::new(ty));
        }
        signature
    }

    fn glue_signature(&mut self, kind: Glue) -> ir::Signature {
        let mut signature = self.make_signature();
        signature.params.push(AbiParam::new(POINTER));
        if matches!(kind, Glue::RetainCold | Glue::ReleaseCold) {
            signature.call_conv = cranelift_codegen::isa::CallConv::PreserveAll;
        }
        if matches!(
            kind,
            Glue::Display | Glue::DisplayFrom(_) | Glue::Visit | Glue::Show | Glue::ShowRaw | Glue::Secret
        ) {
            signature.params.push(AbiParam::new(POINTER));
        }
        if kind == Glue::Equal {
            signature.params.push(AbiParam::new(POINTER));
            signature.returns.push(AbiParam::new(types::I8));
        }
        if kind == Glue::Hash {
            signature.returns.push(AbiParam::new(types::I64));
        }
        signature
    }

    /// The element type of an array or deque, and whether it is a deque.
    fn sequence_parts(&self, ty: Ty) -> (Ty, bool) {
        match *self.types.kind(self.types.repr(ty)) {
            TyKind::Array(element) => (element, false),
            TyKind::Deque(element) => (element, true),
            _ => unreachable!("not an array or deque"),
        }
    }

    /// The key and value of a map or set: `(K, V)`, with `Unit` for sets.
    fn map_parts(&self, ty: Ty) -> (Ty, Ty) {
        match *self.types.kind(self.types.repr(ty)) {
            TyKind::Map(key, value) => (key, value),
            TyKind::Set(element) => (element, Ty::UNIT),
            _ => unreachable!("not a map or set"),
        }
    }

    /// Entry size and value offset, laid out like the tuple `(K, V)`.
    fn entry_layout(&mut self, ty: Ty) -> (u32, u32) {
        let (key, value) = self.map_parts(ty);
        let (key, value) = (self.layout(key), self.layout(value));
        let offset = key.size.next_multiple_of(value.align);
        let size = (offset as u64 + value.size as u64).next_multiple_of(key.align.max(value.align) as u64);
        (self.bounded(ty, size), offset)
    }
}

/// What building a function's IR asks of the code generator: what the
/// program is, the shapes of its types, the functions and data the code
/// refers to, and what debug and live builds record of it. `Codegen`
/// declares those as asked; a `Worker`, which builds a function on another
/// core, names them so that `replay` declares them in the same order.
trait Gen<'t> {
    fn shapes(&mut self) -> &mut Shapes<'t>;
    fn types(&self) -> &'t Types;
    fn sources(&self) -> &'t SourceMap;
    fn display(&self) -> &'t HashMap<Ty, FnId>;
    /// The records and enums that show their parts, which can.
    fn shown_parts(&self) -> &'t HashSet<Ty>;
    /// The `debug.View.view` of each type that has one, and the type of
    /// the view.
    fn views(&self) -> &'t HashMap<Ty, (FnId, Ty)>;
    fn externs(&self) -> &'t [crate::hir::Extern];
    fn meta(&self) -> bool;
    fn isa(&self) -> &dyn cranelift_codegen::isa::TargetIsa;
    /// Which parameters of a function are loans.
    fn loans(&self, id: FnId) -> Vec<bool>;
    /// A function of the program, and whether it takes a live build's
    /// hidden parameter.
    fn function(&self, id: FnId) -> FuncId;
    /// What a direct call of the function calls: in a version, the
    /// callee's version when it has one (rule 19 of `std.simd`).
    fn direct(&self, id: FnId) -> FuncId {
        self.function(id)
    }
    fn takes_osr(&self, id: FnId) -> bool;
    fn function_signature(&self, id: FuncId) -> ir::Signature;
    /// In a live build, the table of slots and a function's slot.
    fn live(&self) -> bool;
    /// Whether a `Display` or a view of the program may come back with nothing.
    fn leaves(&self) -> bool;
    fn slot_of(&self, id: FnId) -> Option<(DataId, u32)>;
    /// The number a patch's debugger sites start from.
    fn site_base(&self) -> u32;
    /// In a live build, the number of each context in the program's tables,
    /// and of each of its fields, which a patch keeps.
    fn contexts(&self) -> Option<&[(u32, Vec<u32>)]>;
    fn debug(&self) -> bool;
    /// In a test build with coverage, its counters.
    fn coverage(&self) -> Option<DataId>;
    /// A build for the search of `--fuzz`.
    fn fuzzing(&self) -> bool;
    /// A build of tests.
    fn testing(&self) -> bool;
    fn ordered(&self) -> bool;
    /// A counter of what `counted` says: its number.
    fn counter(&mut self, counted: Counted) -> usize;
    /// Where the counter `index` is among the counters, as an
    /// instruction's constant.
    fn counter_offset(&mut self, fb: &mut FunctionBuilder, index: usize) -> ir::Value;

    fn string(&mut self, text: &str) -> DataId;
    /// A static array of constants, each `size` bytes.
    fn static_array(&mut self, size: usize, elements: Vec<Const>) -> DataId;
    fn bytes(&mut self, bytes: &std::sync::Arc<[u8]>) -> DataId;
    fn identity(&mut self, ty: Ty) -> DataId;
    fn glue(&mut self, kind: Glue, ty: Ty) -> FuncId;
    fn runtime(&mut self, rt: Rt) -> FuncId;
    fn fn_value(&mut self, id: FnId, body: &Body) -> DataId;
    fn map_glue(&mut self, ty: Ty) -> DataId;
    fn closure_code(&mut self, body: FnId) -> FuncId;
    /// In a live build, that the code made from here on is of the statement
    /// at this block and place, or of none; and that it calls a function of
    /// the program: what the build keeps of what its code calls.
    fn makes(&mut self, statement: Option<(u32, u32)>);
    fn calls(&mut self, id: FnId);
    fn c_function(&mut self, symbol: &str, signature: &ir::Signature) -> (FuncId, bool);
    fn callback(&mut self, target: FnId, ty: Ty, closure: bool) -> FuncId;
    fn declare_func_in_func(&mut self, id: FuncId, func: &mut ir::Function) -> ir::FuncRef;
    fn declare_data_in_func(&mut self, id: DataId, func: &mut ir::Function) -> ir::GlobalValue;
    /// The runtime's count of reasons to check for cancellation.
    fn attention(&mut self) -> DataId;
    /// The runtime's word for checkpoints, which a checkpoint reads (11.15):
    /// a deadline ever entered, a worker held while tasks wait.
    fn checkpoint_asks(&mut self) -> DataId;
    /// The runtime's empty map, which every new map is.
    fn empty_map(&mut self) -> DataId;

    /// A debug build's function, whether it takes a loan, and the bindings
    /// it shows: its number.
    fn debug_function(&mut self, name: String, lends: bool, described: Vec<DebugBinding>) -> u32;
    /// A build without probes: whether its dumps show bindings.
    fn dumps(&self) -> bool;
    /// A build without probes: whether it leaves a place for a logpoint at
    /// each line.
    fn logpoints(&self) -> bool;
    /// What a dump finds in the function that is being built.
    fn dump_bindings(&mut self, described: Vec<DumpBinding>);
    /// In a live build, the word that holds the number of the function's
    /// first site, and that number.
    fn function_sites(&mut self) -> Option<(DataId, usize)>;
    /// A probe of the function `function` at `start`: its site's number.
    fn debug_site(&mut self, start: u32, function: u32, goes_on: bool) -> usize;
    /// The site `index` goes on in the line of the code before it.
    fn site_goes_on(&mut self, index: usize);
    /// The number of the site `index`, as an instruction's constant.
    fn site_constant(&mut self, fb: &mut FunctionBuilder, index: usize) -> ir::Value;
    /// In a live build, the site of the probe of a point of the function.
    fn point_site(&mut self, point: u32, number: u32);
    /// In a live build, how a point's state is laid out, once worked out.
    fn point_layout(&self, point: u32) -> Option<StateLayout>;
    fn keep_point_layout(&mut self, point: u32, layout: StateLayout);

    fn class(&mut self, ty: Ty) -> Class {
        self.shapes().class(ty)
    }
    fn layout(&mut self, ty: Ty) -> Layout {
        self.shapes().layout(ty)
    }
    fn scalar_type(&mut self, ty: Ty) -> ir::Type {
        self.shapes().scalar_type(ty)
    }
    fn slot(&mut self, ty: Ty, proj: Proj) -> Slot {
        self.shapes().slot(ty, proj)
    }
    fn signature(&mut self, body: &Body) -> ir::Signature {
        self.shapes().signature(body)
    }
    fn uniform_signature(&mut self, params: &[Ty], loans: &[bool], result: Ty) -> ir::Signature {
        self.shapes().uniform_signature(params, loans, result)
    }
    fn glue_signature(&mut self, kind: Glue) -> ir::Signature {
        self.shapes().glue_signature(kind)
    }
    fn sequence_parts(&mut self, ty: Ty) -> (Ty, bool) {
        self.shapes().sequence_parts(ty)
    }
    fn map_parts(&mut self, ty: Ty) -> (Ty, Ty) {
        self.shapes().map_parts(ty)
    }
    fn entry_layout(&mut self, ty: Ty) -> (u32, u32) {
        self.shapes().entry_layout(ty)
    }
    fn abi(&mut self) -> cabi::Abi {
        self.shapes().abi
    }
    fn c_plan(&mut self, args: &[Ty], fixed: usize, result: Ty) -> cabi::Plan {
        self.shapes().c_plan(args, fixed, result)
    }
    fn c_signature(&mut self, params: &[Ty], result: Ty) -> ir::Signature {
        self.shapes().c_signature(params, result)
    }
    fn callback_frame(&mut self, ty: Ty) -> (Vec<u32>, u32) {
        self.shapes().callback_frame(ty)
    }
}

impl<'t> Gen<'t> for Codegen<'t> {
    fn shapes(&mut self) -> &mut Shapes<'t> {
        &mut self.shapes
    }
    fn types(&self) -> &'t Types {
        self.types
    }
    fn sources(&self) -> &'t SourceMap {
        self.sources
    }
    fn display(&self) -> &'t HashMap<Ty, FnId> {
        self.display
    }
    fn shown_parts(&self) -> &'t HashSet<Ty> {
        self.shown_parts
    }
    fn views(&self) -> &'t HashMap<Ty, (FnId, Ty)> {
        self.views
    }
    fn externs(&self) -> &'t [crate::hir::Extern] {
        self.externs
    }
    fn meta(&self) -> bool {
        self.meta
    }
    fn isa(&self) -> &dyn cranelift_codegen::isa::TargetIsa {
        self.module.isa()
    }
    fn loans(&self, id: FnId) -> Vec<bool> {
        self.loans[id.0 as usize].clone()
    }
    fn function(&self, id: FnId) -> FuncId {
        self.functions[id.0 as usize]
    }
    fn takes_osr(&self, id: FnId) -> bool {
        self.takes_osr[id.0 as usize]
    }
    fn function_signature(&self, id: FuncId) -> ir::Signature {
        self.module.declarations().get_function_decl(id).signature.clone()
    }
    fn live(&self) -> bool {
        self.live.is_some()
    }
    fn leaves(&self) -> bool {
        self.leaves || self.live.is_some()
    }
    fn contexts(&self) -> Option<&[(u32, Vec<u32>)]> {
        self.live.as_ref().map(|live| &live.contexts[..])
    }
    fn slot_of(&self, id: FnId) -> Option<(DataId, u32)> {
        self.live.as_ref().map(|live| (live.slots, live.slot_of[id.0 as usize]))
    }
    fn site_base(&self) -> u32 {
        self.live.as_ref().and_then(|live| live.patch.as_ref()).map_or(0, |(_, sites)| *sites)
    }
    fn debug(&self) -> bool {
        self.debug.is_some()
    }
    fn coverage(&self) -> Option<DataId> {
        self.coverage.as_ref().map(|(counters, _)| *counters)
    }
    fn fuzzing(&self) -> bool {
        self.fuzz
    }
    fn testing(&self) -> bool {
        self.testing
    }
    fn ordered(&self) -> bool {
        self.ordered
    }
    fn counter(&mut self, counted: Counted) -> usize {
        let (_, all) = self.coverage.as_mut().expect("a build with coverage");
        all.push(counted);
        all.len() - 1
    }
    fn counter_offset(&mut self, fb: &mut FunctionBuilder, index: usize) -> ir::Value {
        fb.ins().iconst(types::I64, index as i64 * 8)
    }
    fn string(&mut self, text: &str) -> DataId {
        Codegen::string(self, text)
    }
    fn static_array(&mut self, size: usize, elements: Vec<Const>) -> DataId {
        Codegen::static_array(self, size, &elements)
    }
    fn bytes(&mut self, bytes: &std::sync::Arc<[u8]>) -> DataId {
        Codegen::bytes(self, bytes)
    }
    fn identity(&mut self, ty: Ty) -> DataId {
        Codegen::identity(self, ty)
    }
    fn glue(&mut self, kind: Glue, ty: Ty) -> FuncId {
        Codegen::glue(self, kind, ty)
    }
    fn runtime(&mut self, rt: Rt) -> FuncId {
        Codegen::runtime(self, rt)
    }
    fn fn_value(&mut self, id: FnId, body: &Body) -> DataId {
        Codegen::fn_value(self, id, body)
    }
    fn map_glue(&mut self, ty: Ty) -> DataId {
        Codegen::map_glue(self, ty)
    }
    fn closure_code(&mut self, body: FnId) -> FuncId {
        Codegen::closure_code(self, body)
    }
    fn makes(&mut self, statement: Option<(u32, u32)>) {
        if let Some(live) = &mut self.live {
            live.called.at = statement;
        }
    }
    fn calls(&mut self, id: FnId) {
        if let Some(live) = &mut self.live {
            live.called.add(Callable::Function(id));
        }
    }
    fn c_function(&mut self, symbol: &str, signature: &ir::Signature) -> (FuncId, bool) {
        Codegen::c_function(self, symbol, signature)
    }
    fn callback(&mut self, target: FnId, ty: Ty, closure: bool) -> FuncId {
        Codegen::callback(self, target, ty, closure)
    }
    fn declare_func_in_func(&mut self, id: FuncId, func: &mut ir::Function) -> ir::FuncRef {
        self.module.declare_func_in_func(id, func)
    }
    fn declare_data_in_func(&mut self, id: DataId, func: &mut ir::Function) -> ir::GlobalValue {
        self.module.declare_data_in_func(id, func)
    }
    fn attention(&mut self) -> DataId {
        self.module.declare_data("tondo_rt_attention", Linkage::Import, true, false).expect("the runtime's attention")
    }
    fn checkpoint_asks(&mut self) -> DataId {
        self.module
            .declare_data("tondo_rt_checkpoint_asks", Linkage::Import, true, false)
            .expect("the runtime's word for checkpoints")
    }
    fn empty_map(&mut self) -> DataId {
        self.module.declare_data("tondo_rt_map_empty", Linkage::Import, true, false).expect("the runtime's empty map")
    }
    fn debug_function(&mut self, name: String, lends: bool, described: Vec<DebugBinding>) -> u32 {
        self.debug_functions.push((name, lends, described));
        self.debug_functions.len() as u32 - 1
    }
    fn dumps(&self) -> bool {
        self.dump.is_some()
    }
    fn logpoints(&self) -> bool {
        self.dump.is_some() && self.logpoints
    }
    fn dump_bindings(&mut self, described: Vec<DumpBinding>) {
        self.dump_bindings.insert((self.current, self.building_version), described);
    }
    fn function_sites(&mut self) -> Option<(DataId, usize)> {
        self.live.as_ref()?;
        let name = format!("tondo_sites{}", self.debug_functions.len() - 1);
        let id = self.module.declare_data(&name, Linkage::Local, false, false).expect("a function's sites");
        let first = self.debug_sites.len();
        self.live.as_mut().expect("a live build").sites.push((id, self.current, first));
        Some((id, first))
    }
    fn debug_site(&mut self, start: u32, function: u32, goes_on: bool) -> usize {
        self.debug_sites.push((start, function, goes_on));
        self.debug_sites.len() - 1
    }
    fn site_goes_on(&mut self, index: usize) {
        self.debug_sites[index].2 = true;
    }
    fn site_constant(&mut self, fb: &mut FunctionBuilder, index: usize) -> ir::Value {
        fb.ins().iconst(types::I64, index as i64)
    }
    fn point_site(&mut self, point: u32, number: u32) {
        let function = self.current;
        if let Some(live) = self.live.as_mut() {
            live.point_sites.insert((function, point), number);
        }
    }
    fn point_layout(&self, point: u32) -> Option<StateLayout> {
        self.live.as_ref().and_then(|live| live.layouts.get(&(self.current, point)).cloned())
    }
    fn keep_point_layout(&mut self, point: u32, layout: StateLayout) {
        let function = self.current;
        if let Some(live) = self.live.as_mut() {
            live.layouts.insert((function, point), layout);
        }
    }
}

impl Codegen<'_> {
    /// The static `fn(...)` object of a named function, created on first use.
    fn fn_value(&mut self, id: FnId, body: &Body) -> DataId {
        if let Some(&(data, _)) = self.fn_values.get(&id) {
            return data;
        }
        let params: Vec<Ty> = body.params.iter().map(|p| body.locals[p.0 as usize]).collect();
        let signature = self.uniform_signature(&params, &body.loans, body.result);
        let name = format!("tondo_thunk{}", id.0);
        let thunk = self.module.declare_function(&name, Linkage::Local, &signature).expect("thunk declaration");
        let data =
            self.module.declare_data(&format!("tondo_fn{}", id.0), Linkage::Local, false, false).expect("fn value");
        let mut description = DataDescription::new();
        let mut bytes = vec![0u8; FN_HEADER as usize];
        bytes[..8].copy_from_slice(&IMMORTAL.to_le_bytes());
        description.define(bytes.into_boxed_slice());
        description.set_align(8);
        let reference = self.module.declare_func_in_data(thunk, &mut description);
        description.write_function_addr(16, reference);
        self.module.define_data(data, &description).expect("fn value definition");
        self.fn_values.insert(id, (data, thunk));
        self.pending_thunks.push((id, thunk));
        data
    }

    /// The code a closure or a `defer` keeps: its body, or in a live build
    /// a function that calls the body through its slot, so that a closure
    /// made before a patch runs the patch's body.
    fn closure_code(&mut self, body: FnId) -> FuncId {
        let Some(live) = &mut self.live else {
            return self.functions[body.0 as usize];
        };
        live.called.add(Callable::Function(body));
        if let Some(&forward) = self.forwarders.get(&body) {
            return forward;
        }
        // The convention of `fn(...)` values: no hidden parameter.
        let mut signature =
            self.module.declarations().get_function_decl(self.functions[body.0 as usize]).signature.clone();
        if self.takes_osr[body.0 as usize] {
            signature.params.pop();
        }
        let name = format!("tondo_forward{}", body.0);
        let forward = self.module.declare_function(&name, Linkage::Local, &signature).expect("a closure's forwarder");
        self.forwarders.insert(body, forward);
        self.pending_forwarders.push((body, forward));
        forward
    }

    fn runtime(&mut self, rt: Rt) -> FuncId {
        if let Some(&id) = self.runtime.get(&rt) {
            return id;
        }
        let (name, signature) = runtime_signature(rt, self.module.make_signature());
        let id = self.module.declare_function(name, Linkage::Import, &signature).expect("runtime declaration");
        self.runtime.insert(rt, id);
        id
    }

    /// The tree of a test build for the runner: for each node, its parent,
    /// whether it is a suite, and its identity.
    /// Records, for stack traces, where each call of the function just
    /// compiled returns to and the source of the statement that makes it.
    /// Compiles the functions on every core, and defines them in order, so
    /// the object is the same each time.
    fn compile_all(&mut self, mut jobs: Vec<Job>) -> Result<(), String> {
        let isa = self.module.isa();
        let asked = ASKED.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let wanted = |job: &Job| match (&asked, &job.traced, &job.shown) {
            (Some(asked), Some(traced), _) if asked.names.contains(traced) => Some(asked.ir),
            (Some(asked), None, Some(shown))
                if asked.glue.as_ref().is_some_and(|glue| shown.contains(glue.as_str())) =>
            {
                Some(asked.ir)
            }
            _ => None,
        };
        // Each function goes to the thread that compiles it, which says
        // which it compiles when the rules it gets are counted.
        // With `--timings`, its name and file, to keep the time it takes.
        type Compiling =
            (FuncId, std::sync::Mutex<Option<ir::Function>>, bool, Option<String>, u32, Option<(String, String)>);
        let functions: Vec<Compiling> = jobs
            .iter_mut()
            .map(|job| {
                let ir = wanted(job) == Some(true);
                let counted =
                    asked.as_ref().filter(|asked| asked.rules && wanted(job).is_some()).and(job.traced.clone());
                let function = std::sync::Mutex::new(Some(std::mem::replace(&mut job.func, ir::Function::new())));
                let timed = job.traced.clone().zip(job.file.take());
                (job.id, function, ir, counted, job.needs, timed)
            })
            .collect();
        let isas = &self.isas;
        let compiled = crate::parallel::map(&functions, 1, |(id, function, ir, _counted, needs, timed)| {
            thread_local! {
                static CONTEXT: std::cell::RefCell<cranelift_codegen::Context> =
                    std::cell::RefCell::new(cranelift_codegen::Context::new());
            }
            let function = function.lock().unwrap_or_else(|e| e.into_inner()).take().expect("a function");
            #[cfg(feature = "rules")]
            crate::rules::compiling(_counted.as_deref());
            let isa = isas.get(needs).map_or(isa, |isa| &**isa);
            let started = timed.as_ref().map(|_| std::time::Instant::now());
            let compiled = CONTEXT.with(|context| compile_one(isa, &mut context.borrow_mut(), *id, function, *ir));
            if let (Some((name, file)), Some(started)) = (timed, started) {
                crate::times::function(name.clone(), file.clone(), started.elapsed());
            }
            #[cfg(feature = "rules")]
            crate::rules::compiling(None);
            compiled
        });
        // What a call in kept code calls, by the program's names.
        let names: HashMap<u32, String> = match asked.is_some() {
            true => jobs
                .iter()
                .filter_map(|job| Some((job.id.as_u32(), job.traced.clone().or_else(|| job.shown.clone())?)))
                .collect(),
            false => HashMap::new(),
        };
        let labels = self.live.is_some().then(|| self.labels());
        let mut laid: Vec<_> = jobs.into_iter().zip(compiled).collect();
        if let Some(seed) = crate::driver::layout_seed() {
            // Another order of the functions, the same for the same seed;
            // their tables follow it, as the runtime looks them up by address.
            let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
            for at in (1..laid.len()).rev() {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                laid.swap(at, (state % (at as u64 + 1)) as usize);
            }
        } else if self.debug.is_none() && laid.len() > 2 {
            // Each function after the first that calls it, depth first from
            // `main`, then from the program's other functions and the glue,
            // so that a caller and what it calls lie close.
            let index_of: HashMap<u32, usize> =
                laid.iter().enumerate().map(|(i, (job, _))| (job.id.as_u32(), i)).collect();
            let mut callees: Vec<Vec<usize>> = Vec::with_capacity(laid.len());
            for (i, (_, code)) in laid.iter().enumerate() {
                let mut edges = Vec::new();
                if let Ok(code) = code {
                    for reloc in &code.relocs {
                        if let cranelift_module::ModuleRelocTarget::User { namespace: 0, index } = reloc.name
                            && let Some(&target) = index_of.get(&index)
                            && target != i
                            && !edges.contains(&target)
                        {
                            edges.push(target);
                        }
                    }
                }
                callees.push(edges);
            }
            let mut roots: Vec<usize> = Vec::with_capacity(laid.len());
            for (i, (job, _)) in laid.iter().enumerate() {
                if job.traced.as_deref() == Some("main") {
                    roots.push(i);
                }
            }
            for (i, (job, _)) in laid.iter().enumerate() {
                if job.traced.is_some() && job.traced.as_deref() != Some("main") {
                    roots.push(i);
                }
            }
            for (i, (job, _)) in laid.iter().enumerate() {
                if job.traced.is_none() {
                    roots.push(i);
                }
            }
            let mut visited = vec![false; laid.len()];
            let mut order: Vec<usize> = Vec::with_capacity(laid.len());
            let mut stack: Vec<usize> = Vec::new();
            for root in roots {
                if visited[root] {
                    continue;
                }
                stack.push(root);
                while let Some(node) = stack.pop() {
                    if visited[node] {
                        continue;
                    }
                    visited[node] = true;
                    order.push(node);
                    for &callee in callees[node].iter().rev() {
                        if !visited[callee] {
                            stack.push(callee);
                        }
                    }
                }
            }
            let mut slots: Vec<_> = laid.into_iter().map(Some).collect();
            laid = order.into_iter().map(|i| slots[i].take().expect("each function once")).collect();
        }
        for (job, code) in laid {
            let mut code = code?;
            if wanted(&job).is_some() {
                let target = |reloc: &cranelift_module::ModuleReloc| match reloc.name {
                    cranelift_module::ModuleRelocTarget::User { namespace: 0, index } => names
                        .get(&index)
                        .cloned()
                        .or_else(|| self.module.declarations().get_function_decl(FuncId::from_u32(index)).name.clone()),
                    cranelift_module::ModuleRelocTarget::User { namespace: 1, index } => {
                        self.module.declarations().get_data_decl(DataId::from_u32(index)).name.clone()
                    }
                    _ => None,
                };
                let site = |site: u32| job.sites.get((site as usize).checked_sub(1)?).map(|site| site.0);
                // A function's version is shown with its level.
                let name = job.traced.clone().or_else(|| job.shown.clone()).unwrap_or_default();
                let name = if job.needs & VERSION != 0 { format!("{name} (x86-64-v3)") } else { name };
                KEPT.lock().unwrap_or_else(|e| e.into_inner()).push(Kept {
                    name,
                    glue: job.traced.is_none(),
                    bytes: code.bytes.clone(),
                    code_end: code.code_end as usize,
                    targets: code.relocs.iter().filter_map(|reloc| Some((reloc.offset, target(reloc)?))).collect(),
                    lines: code.lines.iter().map(|&(at, site_index)| (at, site(site_index))).collect(),
                    ir: code.ir.take(),
                    blocks: std::mem::take(&mut code.blocks),
                    #[cfg(feature = "rules")]
                    rules: job.traced.as_deref().map_or(Vec::new(), crate::rules::applied),
                    #[cfg(not(feature = "rules"))]
                    rules: Vec::new(),
                });
            }
            if let Some(labels) = &labels {
                let hash = code_hash(&code, labels);
                self.live.as_mut().expect("a live build").code.insert(job.id, hash);
            }
            self.module
                .define_function_bytes(job.id, code.alignment, &code.bytes, &code.relocs)
                .map_err(|e| format!("{e:?}"))?;
            if let Some((function, alive, addresses)) = code.debug_slots {
                self.debug_slots.insert(function, (alive, addresses));
                if job.traced.is_some() {
                    self.debug_code.insert(function, self.traced.len());
                }
            }
            if let Some(name) = job.traced {
                let (size, calls, lines, sites, inlined) = (code.size, code.calls, code.lines, job.sites, job.inlined);
                let (handlers, mut labelled, slots, body) = (code.handlers, code.labelled, code.slots, job.body);
                let (saved, latent) = (code.saved, code.latent);
                fresh(&mut labelled, &latent, &job.latent);
                let follows = job.latent.follows;
                self.traced.push(Traced {
                    declaration: job.declaration,
                    version: job.needs & VERSION != 0,
                    latent,
                    follows,
                    id: job.id,
                    name,
                    size,
                    calls,
                    handlers,
                    lines,
                    sites,
                    inlined,
                    body,
                    labelled,
                    slots,
                    saved,
                });
            }
        }
        Ok(())
    }

    /// What each function and data a function's code refers to is, the
    /// same from one build to the next: a function by its identity, glue by
    /// its type, a string by its text; the runtime's by their names.
    fn labels(&self) -> Labels {
        let live = self.live.as_ref().expect("a live build");
        let mut functions: HashMap<FuncId, String> = HashMap::new();
        let mut data: HashMap<DataId, String> = HashMap::new();
        for (index, &id) in self.functions.iter().enumerate() {
            functions.insert(id, live.identities[index].clone());
        }
        for (&body, &(value, thunk)) in &self.fn_values {
            functions.insert(thunk, format!("thunk {}", live.identities[body.0 as usize]));
            data.insert(value, format!("fn {}", live.identities[body.0 as usize]));
        }
        for (&(kind, ty), &id) in &self.glue {
            functions.insert(id, format!("glue {kind:?} {}", self.types.display(ty)));
        }
        for (&body, &id) in &self.forwarders {
            functions.insert(id, format!("forward {}", live.identities[body.0 as usize]));
        }
        for (&ty, &id) in &self.map_glue {
            data.insert(id, format!("map glue {}", self.types.display(ty)));
        }
        for (text, &id) in &self.strings {
            data.insert(id, format!("string {text}"));
        }
        for (&ty, &id) in &self.identities {
            data.insert(id, format!("identity {}", self.types.display(ty)));
        }
        for &(id, body, _) in &live.sites {
            data.insert(id, format!("sites {}", live.identities[body]));
        }
        let declarations = self.module.declarations();
        for (id, decl) in declarations.get_functions() {
            functions.entry(id).or_insert_with(|| decl.name.clone().unwrap_or_default());
        }
        for (id, decl) in declarations.get_data_objects() {
            data.entry(id).or_insert_with(|| decl.name.clone().unwrap_or_default());
        }
        Labels { functions, data }
    }

    /// Where each run of a function's code starts, with the file, line and
    /// column of its statement, for the DWARF: code of no statement is the
    /// statement's before it, and code before the first statement the
    /// first's.
    fn dwarf_rows(&self, function: &Traced) -> Vec<crate::debuginfo::Row> {
        let mut rows: Vec<crate::debuginfo::Row> = Vec::new();
        for (index, &(start, site)) in function.lines.iter().enumerate().filter(|&(_, &(_, site))| site != 0) {
            let end = function.lines.get(index + 1).map_or(u32::MAX, |&(next, _)| next);
            let (path, line, column) = self.sources.position(function.sites[site as usize - 1].0);
            let (line, column) = (line as u32, column as u32);
            let new = rows.last().is_none_or(|row| (&row.file, row.line) != (&path, line));
            // A line starts with its probe, which tells the runtime the line:
            // the line's code for a debugger starts after it. The probe's
            // call may end its run, as the statement's code follows it.
            let probe =
                new.then(|| function.calls.iter().find(|&&(at, of)| of == site && at > start && at <= end)).flatten();
            let row = crate::debuginfo::Row { offset: start, file: path, line, column, statement: probe.is_none() };
            match probe {
                Some(&(after, _)) => {
                    rows.push(row.clone());
                    rows.push(crate::debuginfo::Row { offset: after, statement: true, ..row });
                }
                None => rows.push(row),
            }
        }
        if let Some(first) = rows.first().filter(|first| first.offset > 0).cloned() {
            rows.insert(0, crate::debuginfo::Row { offset: 0, statement: false, ..first });
        }
        rows
    }
}

/// What a `try_call` calls: a function, or code at an address.
#[derive(Clone, Copy)]
enum Called {
    Direct(ir::FuncRef),
    Indirect(ir::SigRef, ir::Value),
}

impl Emit<'_, Codegen<'_>> {
    /// Hands the runtime the level of processor the program was built for
    /// and what that needs, which it checks before any of the program's
    /// code runs (toolchain 7.8).
    fn check_cpu(&mut self) {
        let needed = self.cg.cpu.clone();
        let text = self.string_ptr(&needed);
        self.call_rt(Rt::Cpu, &[text]);
        // And whether the versions of functions run (rule 19 of `std.simd`).
        if let Some(level) = self.cg.versions_level.clone() {
            let text = self.string_ptr(&level);
            self.call_rt(Rt::CpuVersions, &[text]);
        }
    }

    /// Hands the runtime each context's functions, the maker of its
    /// initial value and those that show its fields, and the release of its
    /// record (11.16). In a live build they are called through their slots.
    fn register_contexts(&mut self) {
        for (at, (fns, record)) in (0u32..).zip(self.cg.contexts.clone()) {
            let index = self.context_number(at);
            let address = |e: &mut Self, id: Option<FnId>| match id {
                Some(id) => {
                    let function = e.cg.closure_code(id);
                    let callee = e.cg.declare_func_in_func(function, e.fb.func);
                    e.fb.ins().func_addr(POINTER, callee)
                }
                None => e.fb.ins().iconst(POINTER, 0),
            };
            let maker = address(self, Some(fns.maker));
            let (log, label) = (address(self, fns.log), address(self, fns.label));
            let release = self.glue_or_null(Glue::Release, record);
            let show = self.glue_address(Glue::Show, record);
            let name = self.cg.types().display(record);
            let name = self.string_ptr(&name);
            let index = self.fb.ins().iconst(types::I64, i64::from(index));
            self.call_rt(Rt::ContextRegister, &[index, maker, release, log, label, name, show]);
            for (field, computes, named) in &fns.computed {
                let computes = address(self, Some(*computes));
                let field = i64::from(self.context_field(at, *field));
                let field = self.fb.ins().iconst(types::I64, field);
                let named = self.string_ptr(named);
                self.call_rt(Rt::ContextComputed, &[index, field, computes, named]);
            }
            // The tools show its fields one by one, the computed ones from
            // where they are, since the record holds zeros for them.
            let fields = match self.cg.types().kind(record) {
                TyKind::Adt(id) => match &self.cg.types().adt(*id).kind {
                    AdtKind::Record(fields) => fields.iter().map(|f| (f.name.clone(), f.secret)).collect(),
                    _ => Vec::new(),
                },
                _ => Vec::new(),
            };
            let slots: Vec<Slot> = (0..fields.len()).map(|i| self.cg.slot(record, Proj::Field(i as u32))).collect();
            // So does a live build, where the numbers of the fields may not
            // go in their order.
            if fns.computed.is_empty() && !self.cg.live() || slots.iter().any(|slot| slot.boxed) {
                continue;
            }
            for (field, ((name, secret), slot)) in (0u32..).zip(fields.iter().zip(&slots)) {
                let field = i64::from(self.context_field(at, field));
                let field = self.fb.ins().iconst(types::I64, field);
                let offset = self.fb.ins().iconst(types::I64, i64::from(slot.offset));
                let show = match self.cg.class(slot.ty) {
                    _ if *secret => self.glue_address(Glue::Secret, Ty::UNIT),
                    Class::Zero => self.fb.ins().iconst(POINTER, 0),
                    _ => self.glue_address(Glue::Show, slot.ty),
                };
                let name = self.string_ptr(name);
                self.call_rt(Rt::ContextShows, &[index, field, offset, show, name]);
            }
        }
        if !self.cg.contexts.is_empty() {
            self.call_rt(Rt::ContextsRegistered, &[]);
        }
    }
}

/// Code emission shared by function bodies and glue functions.
struct Emit<'a, G: ?Sized> {
    cg: &'a mut G,
    fb: FunctionBuilder<'a>,
    /// The data the function has declared, each once, so that Cranelift
    /// takes the uses of one for the same address.
    data: HashMap<DataId, ir::GlobalValue>,
    /// The module of the code whose text is being made, which sees the
    /// `priv` fields of its types (language 9.4): a glue's, or that of the
    /// file of the statement being made, asked only of a value that has
    /// such fields.
    site: Option<ModuleId>,
    statement: Option<Span>,
    /// Whether it builds a glue function, which lets go of what a record
    /// holds, as each node of a tree does: one whose array may be `[]`.
    glue: bool,
    /// While a statement that makes a value in the function's region is
    /// built: the region's address (`Body.region`).
    region: Option<ir::Value>,
    /// Whether that statement's text is one an append may grow, which its
    /// region says too while it is made (`Body.growable`).
    growing: bool,
}

impl<'a, G: ?Sized> Emit<'a, G> {
    fn new(cg: &'a mut G, fb: FunctionBuilder<'a>) -> Self {
        Emit { cg, fb, data: HashMap::new(), site: None, statement: None, glue: false, region: None, growing: false }
    }
}

impl<'t, G: Gen<'t> + ?Sized> Emit<'_, G> {
    /// The number of a context in the program's tables.
    fn context_number(&self, index: u32) -> u32 {
        self.cg.contexts().map_or(index, |contexts| contexts[index as usize].0)
    }

    /// The number of a field of a context in the program's tables.
    fn context_field(&self, index: u32, field: u32) -> u32 {
        self.cg.contexts().map_or(field, |contexts| contexts[index as usize].1[field as usize])
    }

    /// The data `id` declared in the function, once.
    fn global(&mut self, id: DataId) -> ir::GlobalValue {
        if let Some(&global) = self.data.get(&id) {
            return global;
        }
        let global = self.cg.declare_data_in_func(id, self.fb.func);
        self.data.insert(id, global);
        global
    }

    fn call_rt(&mut self, rt: Rt, args: &[ir::Value]) -> Option<ir::Value> {
        if self.cg.ordered() && rt.outside() {
            let id = self.cg.runtime(Rt::Outside);
            let callee = self.cg.declare_func_in_func(id, self.fb.func);
            self.fb.ins().call(callee, &[]);
        } else if self.cg.ordered()
            && let Some((shared, which)) = touches(rt.symbol())
        {
            let object = match shared {
                Touches::Console | Touches::ConsoleSet => self.fb.ins().iconst(POINTER, which as i64),
                _ => args[which],
            };
            self.tell_orders(Rt::Shares, object, shared as i64);
        }
        let id = self.cg.runtime(rt);
        let callee = self.cg.declare_func_in_func(id, self.fb.func);
        // What it makes, in the region the analysis chose for the
        // statement's value, or on the heap.
        let given;
        let args = match rt.makes_in_region() {
            true => {
                let region = self.region.unwrap_or_else(|| self.fb.ins().iconst(POINTER, 0));
                given = [args, &[region]].concat();
                &given[..]
            }
            false => args,
        };
        let call = self.fb.ins().call(callee, args);
        self.fb.inst_results(call).first().copied()
    }

    /// Before a build of tests uses or lets go of `object`, tells the runtime
    /// if it tries orders, which asks for its attention then: `what` is one of
    /// the numbers of `rt`. A live build's patches link only the runtime's
    /// functions, and it asks nothing first.
    fn tell_orders(&mut self, rt: Rt, object: ir::Value, what: i64) {
        if self.cg.live() {
            let what = self.fb.ins().iconst(types::I8, what);
            self.call_rt(rt, &[object, what]);
            return;
        }
        let id = self.cg.attention();
        let attention = self.global(id);
        let address = self.fb.ins().symbol_value(POINTER, attention);
        let reasons = self.fb.ins().load(types::I32, flags(), address, 0);
        let (tell, done) = (self.fb.create_block(), self.fb.create_block());
        self.fb.ins().brif(reasons, tell, &[], done, &[]);
        self.fb.set_cold_block(tell);
        self.fb.switch_to_block(tell);
        let what = self.fb.ins().iconst(types::I8, what);
        self.call_rt(rt, &[object, what]);
        self.fb.ins().jump(done, &[]);
        self.fb.switch_to_block(done);
    }

    /// Before a reference to the value at `pointer`, of the type `ty`, goes in a
    /// build of tests, whose end another task may see (testing 8.10): what it
    /// closes, gives back or waits for, or a `WeakRef` it empties.
    fn goes(&mut self, ty: Ty, pointer: ir::Value) {
        if !self.cg.ordered() {
            return;
        }
        let types = self.cg.types();
        let going = match *types.kind(types.repr(ty)) {
            TyKind::Handle(Handle::Receiver, _) => runtime::Going::Receiver,
            TyKind::Handle(Handle::Reader | Handle::Writer | Handle::File, _) => runtime::Going::Stream,
            // It is held once, and taken and let go of as a lock.
            TyKind::Handle(Handle::Guard, _) => return,
            _ if !types.end_is_seen(ty) => return,
            TyKind::Handle(Handle::Ref, _) => runtime::Going::Ref,
            TyKind::Fn(..) => runtime::Going::Function,
            _ => runtime::Going::Value,
        };
        self.tell_orders(Rt::Goes, pointer, going as i64);
    }

    fn call_glue(&mut self, kind: Glue, ty: Ty, args: &[ir::Value]) -> Option<ir::Value> {
        let id = self.cg.glue(kind, ty);
        let callee = self.cg.declare_func_in_func(id, self.fb.func);
        let call = self.fb.ins().call(callee, args);
        self.fb.inst_results(call).first().copied()
    }

    fn glue_address(&mut self, kind: Glue, ty: Ty) -> ir::Value {
        // A string's, which an array's release knows: the pieces of one
        // block among its elements go a run at a time.
        let string = matches!(self.cg.types().kind(self.cg.types().repr(ty)), TyKind::String);
        let id =
            if kind == Glue::Release && string { self.cg.runtime(Rt::StrReleaseAt) } else { self.cg.glue(kind, ty) };
        let callee = self.cg.declare_func_in_func(id, self.fb.func);
        self.fb.ins().func_addr(POINTER, callee)
    }

    /// A glue function's address, or null when a retain or release of `ty`
    /// has nothing to do.
    fn glue_or_null(&mut self, kind: Glue, ty: Ty) -> ir::Value {
        if matches!(kind, Glue::Retain | Glue::Release) && !self.cg.types().needs_drop(ty)
            || kind == Glue::Visit && !self.cg.types().can_cycle(ty)
        {
            return self.fb.ins().iconst(POINTER, 0);
        }
        self.glue_address(kind, ty)
    }

    fn map_glue_address(&mut self, ty: Ty) -> ir::Value {
        let id = self.cg.map_glue(ty);
        let global = self.global(id);
        self.fb.ins().symbol_value(POINTER, global)
    }

    /// An integer constant of type `ty`, from its bits.
    fn int_const(&mut self, ty: ir::Type, value: i128) -> ir::Value {
        // A vector of `std.simd`, which only the zero of a value is made as:
        // zero in every lane.
        if ty.is_vector() {
            debug_assert_eq!(value, 0, "a vector constant is all zeros");
            let zero = match ty.lane_type() {
                types::F32 => self.fb.ins().f32const(0.0),
                types::F64 => self.fb.ins().f64const(0.0),
                lane => self.fb.ins().iconst(lane, 0),
            };
            return self.fb.ins().splat(ty, zero);
        }
        // Narrow immediates are zero-extended bit patterns; one of 128 bits
        // is made of its two halves.
        match ty.bits() {
            128 => {
                let low = self.fb.ins().iconst(types::I64, value as i64);
                let high = self.fb.ins().iconst(types::I64, (value >> 64) as i64);
                self.fb.ins().iconcat(low, high)
            }
            64 => self.fb.ins().iconst(ty, value as i64),
            bits => self.fb.ins().iconst(ty, (value as i64) & ((1i64 << bits) - 1)),
        }
    }

    /// Mixes `value` into a running hash.
    fn mix(&mut self, hash: ir::Value, value: ir::Value) -> ir::Value {
        let combined = self.fb.ins().bxor(hash, value);
        self.fb.ins().imul_imm_s(combined, 0x100_0000_01b3)
    }

    /// A 64-bit hash of a `Key` value (8.12).
    fn hash(&mut self, ty: Ty, value: Val) -> ir::Value {
        let seed = self.fb.ins().iconst(types::I64, 0xcbf2_9ce4_8422_2325u64 as i64);
        match value {
            Val::Zero => seed,
            Val::Scalar(value) => {
                let word = match *self.cg.types().kind(self.cg.types().repr(ty)) {
                    TyKind::String => self.call_rt(Rt::StrHash, &[value]).unwrap(),
                    TyKind::Int(int) if int.bits() == 128 => {
                        let (low, high) = self.fb.ins().isplit(value);
                        let hash = self.mix(seed, low);
                        return self.mix(hash, high);
                    }
                    TyKind::Int(int) if int.signed() && int.bits() < 64 => self.fb.ins().sextend(types::I64, value),
                    _ => match self.cg.scalar_type(ty).bits() {
                        64 => value,
                        _ => self.fb.ins().uextend(types::I64, value),
                    },
                };
                self.mix(seed, word)
            }
            Val::Memory(address) => match self.cg.layout(ty).shape {
                Shape::Struct(_) => {
                    let count = self.cg.types().components(ty).unwrap().len() as u32;
                    let mut hash = seed;
                    for index in 0..count {
                        let slot = self.cg.slot(ty, Proj::Field(index));
                        let part = self.component_address(address, &slot);
                        let part = if slot.boxed {
                            self.call_glue(Glue::Hash, slot.ty, &[part]).unwrap()
                        } else {
                            let value = self.value_at(part, slot.ty);
                            self.hash(slot.ty, value)
                        };
                        hash = self.mix(hash, part);
                    }
                    hash
                }
                _ => self.call_glue(Glue::Hash, ty, &[address]).unwrap(),
            },
        }
    }

    fn element_size(&mut self, element: Ty) -> ir::Value {
        let size = self.cg.layout(element).size;
        self.fb.ins().iconst(POINTER, size as i64)
    }

    /// Appends the `Display` text of `value` to `builder`.
    /// Whether a value of `ty` shows its parts: a record or an enum with
    /// data, declared in a module, without an `impl Display` (language 9.4)
    /// and not `@secret`.
    fn shows_parts(&self, ty: Ty) -> bool {
        let types = self.cg.types();
        if self.cg.display().contains_key(&ty) || types.shown.contains_key(&ty) || types.secret(ty) {
            return false;
        }
        let TyKind::Adt(id) = *types.kind(types.repr(ty)) else { return false };
        let adt = types.adt(id);
        adt.module.is_some()
            && match &adt.kind {
                AdtKind::Record(_) => true,
                AdtKind::Enum(variants) => variants.iter().any(|v| !matches!(v.payload, Payload::Unit)),
                AdtKind::Newtype(_) => false,
            }
    }

    /// The glue that shows a value of `ty` from the code of `self.site`:
    /// one that shows the `priv` fields of that module's types, when the
    /// value holds one (language 9.4).
    fn display_glue(&self, ty: Ty) -> Glue {
        let site = self.site.or_else(|| {
            let span = self.statement.filter(|&span| span != Span::default())?;
            self.cg.types().declaring(&self.cg.sources().file_of(span.start).module)
        });
        match site {
            Some(module) if self.holds_private(ty, module, &mut HashSet::new()) => Glue::DisplayFrom(module),
            _ => Glue::Display,
        }
    }

    /// Whether a value of `ty` shows a `priv` field of a type `module`
    /// declares.
    fn holds_private(&self, ty: Ty, module: ModuleId, seen: &mut HashSet<Ty>) -> bool {
        let types = self.cg.types();
        if !seen.insert(ty) || self.cg.display().contains_key(&ty) || types.secret(ty) {
            return false;
        }
        let parts = match types.kind(types.repr(ty)) {
            TyKind::Adt(id) => {
                let adt = types.adt(*id);
                let fields: Vec<&crate::types::Field> = match &adt.kind {
                    AdtKind::Record(fields) => fields.iter().collect(),
                    AdtKind::Enum(variants) => variants
                        .iter()
                        .flat_map(|v| match &v.payload {
                            Payload::Record(fields) => fields.iter().collect(),
                            _ => Vec::new(),
                        })
                        .collect(),
                    AdtKind::Newtype(_) => return false,
                };
                if adt.module == Some(module) && fields.iter().any(|f| f.private && !f.secret) {
                    return true;
                }
                match &adt.kind {
                    AdtKind::Record(fields) => fields.iter().filter(|f| !f.secret).map(|f| f.ty).collect(),
                    AdtKind::Enum(variants) => variants.iter().flat_map(|v| v.payload.types()).collect(),
                    AdtKind::Newtype(_) => Vec::new(),
                }
            }
            TyKind::Array(part) | TyKind::Deque(part) | TyKind::Set(part) | TyKind::Option(part) => vec![*part],
            TyKind::Map(key, value) | TyKind::Result(key, value) => vec![*key, *value],
            TyKind::Tuple(items) | TyKind::Union(items) => items.clone(),
            _ => Vec::new(),
        };
        parts.into_iter().any(|part| self.holds_private(part, module, seen))
    }

    /// Appends a record or an enum with data as its parts show, each with
    /// its own `Display`: `User { name: Ada, age: 36 }`, `Card(4242)`,
    /// `Cash`; a `priv` field as `…` where another module shows it, and
    /// a `@secret` one as `<secret>` (language 9.4).
    fn append_parts(&mut self, builder: ir::Value, ty: Ty, address: ir::Value) {
        let types = self.cg.types();
        let TyKind::Adt(id) = *types.kind(types.repr(ty)) else { unreachable!("parts of a record or an enum") };
        let adt = types.adt(id);
        let text = |e: &mut Self, text: &str| {
            let text = e.string_ptr(text);
            e.call_rt(Rt::SbStr, &[builder, text]);
        };
        // Its name, without its module or its type arguments.
        let name = match &adt.instance {
            Some((template, _)) => &types.template(*template).name,
            None => &adt.name,
        };
        let name = name.rsplit('.').next().unwrap_or(name);
        let inside = self.site.is_some() && self.site == adt.module;
        let part = |e: &mut Self, field: Option<&crate::types::Field>, projection: Proj| {
            match field {
                Some(field) if field.secret => return text(e, SECRET),
                Some(field) if field.private && !inside => return text(e, "…"),
                _ => {}
            }
            let slot = e.cg.slot(ty, projection);
            let at = e.component_address(address, &slot);
            let glue = e.display_glue(slot.ty);
            e.call_glue(glue, slot.ty, &[builder, at]);
        };
        // `{ a: x, b: y }`, or `{}` without fields.
        let record = |e: &mut Self, fields: &[crate::types::Field], projection: &dyn Fn(u32) -> Proj| {
            if fields.is_empty() {
                return text(e, " {}");
            }
            for (index, field) in fields.iter().enumerate() {
                text(e, &format!("{}{}: ", if index == 0 { " { " } else { ", " }, field.name));
                part(e, Some(field), projection(index as u32));
            }
            text(e, " }");
        };
        match &adt.kind {
            AdtKind::Record(fields) => {
                text(self, name);
                record(self, fields, &Proj::Field);
            }
            AdtKind::Enum(variants) => {
                let tag = self.tag(ty, Val::Memory(address));
                let done = self.fb.create_block();
                for (index, variant) in variants.iter().enumerate() {
                    let (this, next) = (self.fb.create_block(), self.fb.create_block());
                    let is_this = self.fb.ins().icmp_imm_s(IntCC::Equal, tag, index as i64);
                    self.fb.ins().brif(is_this, this, &[], next, &[]);
                    self.fb.switch_to_block(this);
                    text(self, &variant.name);
                    let projection = |at: u32| Proj::Variant(index as u32, at);
                    match &variant.payload {
                        Payload::Unit => {}
                        Payload::Tuple(items) => {
                            for at in 0..items.len() as u32 {
                                text(self, if at == 0 { "(" } else { ", " });
                                part(self, None, projection(at));
                            }
                            text(self, ")");
                        }
                        Payload::Record(fields) => record(self, fields, &projection),
                    }
                    self.fb.ins().jump(done, &[]);
                    self.fb.switch_to_block(next);
                }
                self.fb.ins().jump(done, &[]);
                self.fb.switch_to_block(done);
            }
            AdtKind::Newtype(_) => unreachable!("a newtype does not show its parts"),
        }
    }

    /// The reasons the runtime has to be asked, as the flag of attention
    /// holds them now.
    fn attention(&mut self) -> ir::Value {
        let id = self.cg.attention();
        let attention = self.global(id);
        let address = self.fb.ins().symbol_value(POINTER, attention);
        self.fb.ins().load(types::I32, flags(), address, 0)
    }

    /// Goes on where the program's code called before gave something, which
    /// `left` of the runtime answers, and gives the block for where it did not.
    /// What calls that code by itself, as the text of an array does for each
    /// element, looks here before each call: after a panic, or the wait that a
    /// cancel ended, it runs no more of it (language 11.15 and 15.9).
    fn unless(&mut self, left: Rt) -> ir::Block {
        let (go, next) = (self.fb.create_block(), self.fb.create_block());
        if !self.cg.live() {
            let reasons = self.attention();
            let ask = self.fb.create_block();
            self.fb.ins().brif(reasons, ask, &[], go, &[]);
            self.fb.set_cold_block(ask);
            self.fb.switch_to_block(ask);
        }
        let left = self.call_rt(left, &[]).unwrap();
        self.fb.ins().brif(left, next, &[], go, &[]);
        self.fb.switch_to_block(go);
        next
    }

    /// Whether the text of a value of `ty` may be written by the program's code.
    fn runs_display(&self, ty: Ty) -> bool {
        self.cg.display().contains_key(&ty) || !crate::lower::plain(self.cg.types(), ty)
    }

    /// The text that `builder` holds; none when a part of it that the program's
    /// code writes, as `runs` says it may have, gave none.
    fn finish_shown(&mut self, builder: ir::Value, runs: bool) -> ir::Value {
        let rt = if runs && self.cg.leaves() { Rt::SbFinishShown } else { Rt::SbFinish };
        self.call_rt(rt, &[builder]).unwrap()
    }

    fn append_display(&mut self, builder: ir::Value, ty: Ty, value: Val) {
        if self.shows_parts(ty) {
            // Through its glue, which a part that holds the type again
            // calls in turn.
            let address = match value {
                Val::Memory(address) => address,
                Val::Scalar(scalar) => {
                    let size = self.cg.layout(ty).size.max(1);
                    let data = StackSlotData::new(StackSlotKind::ExplicitSlot, size, 3);
                    let slot = self.fb.create_sized_stack_slot(data);
                    let address = self.fb.ins().stack_addr(POINTER, slot, 0);
                    self.fb.ins().store(flags(), scalar, address, 0);
                    address
                }
                // Nothing is read from it, but it is an address.
                Val::Zero => {
                    let data = StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3);
                    let slot = self.fb.create_sized_stack_slot(data);
                    self.fb.ins().stack_addr(POINTER, slot, 0)
                }
            };
            let glue = self.display_glue(ty);
            self.call_glue(glue, ty, &[builder, address]);
            return;
        }
        if let Some(&id) = self.cg.display().get(&ty) {
            // A user type: its `Display.display` returns an owned string.
            let args: Vec<ir::Value> = match value {
                Val::Scalar(v) | Val::Memory(v) => vec![v],
                Val::Zero => Vec::new(),
            };
            let next = self.cg.leaves().then(|| self.unless(Rt::SbLeft));
            let call = call_body(self.cg, &mut self.fb, id, &args);
            let text = self.fb.inst_results(call)[0];
            match next {
                Some(next) => {
                    self.call_rt(Rt::SbShown, &[builder, text]);
                    self.fb.ins().jump(next, &[]);
                    self.fb.switch_to_block(next);
                }
                None => {
                    self.call_rt(Rt::SbStr, &[builder, text]);
                    self.call_rt(Rt::StrRelease, &[text]);
                }
            }
            return;
        }
        let types = self.cg.types();
        if types.secret(ty) {
            let secret = self.string_ptr(SECRET);
            self.call_rt(Rt::SbStr, &[builder, secret]);
            return;
        }
        if let TyKind::Result(success, failure) = *types.kind(types.repr(ty)) {
            let tag = self.tag(ty, value);
            let (good, bad, done) = (self.fb.create_block(), self.fb.create_block(), self.fb.create_block());
            let is_ok = self.fb.ins().icmp_imm_s(IntCC::Equal, tag, OK as i64);
            self.fb.ins().brif(is_ok, good, &[], bad, &[]);
            for (block, variant, inner, name) in [(good, OK, success, "ok("), (bad, ERR, failure, "err(")] {
                self.fb.switch_to_block(block);
                let open = self.string_ptr(name);
                self.call_rt(Rt::SbStr, &[builder, open]);
                let payload = match value {
                    Val::Memory(address) => {
                        let slot = self.cg.slot(ty, Proj::Variant(variant, 0));
                        let address = self.component_address(address, &slot);
                        self.value_at(address, inner)
                    }
                    _ => Val::Zero,
                };
                self.append_display(builder, inner, payload);
                let close = self.string_ptr(")");
                self.call_rt(Rt::SbStr, &[builder, close]);
                self.fb.ins().jump(done, &[]);
            }
            self.fb.switch_to_block(done);
            return;
        }
        // A union: the member it holds, with its own `Display`.
        if let Some(members) = types.members(types.repr(ty)).map(<[Ty]>::to_vec) {
            let tag = self.tag(ty, value);
            let done = self.fb.create_block();
            for (variant, &member) in members.iter().enumerate() {
                let (this, next) = (self.fb.create_block(), self.fb.create_block());
                let is_this = self.fb.ins().icmp_imm_s(IntCC::Equal, tag, variant as i64);
                self.fb.ins().brif(is_this, this, &[], next, &[]);
                self.fb.switch_to_block(this);
                let payload = match value {
                    Val::Memory(address) => {
                        let slot = self.cg.slot(ty, Proj::Variant(variant as u32, 0));
                        let address = self.component_address(address, &slot);
                        self.value_at(address, member)
                    }
                    _ => Val::Zero,
                };
                self.append_display(builder, member, payload);
                self.fb.ins().jump(done, &[]);
                self.fb.switch_to_block(next);
            }
            self.fb.ins().jump(done, &[]);
            self.fb.switch_to_block(done);
            return;
        }
        // A vector of `std.simd`, `<1.0, 2.0>`, and a mask, `<true, false>`.
        if let TyKind::Vector(width, lane) | TyKind::Mask(width, lane) = *types.kind(types.repr(ty)) {
            let mask = matches!(types.kind(types.repr(ty)), TyKind::Mask(..));
            let lanes = crate::simd::Lanes::of(types, lane).expect("a vector's lanes");
            let count = crate::simd::count(width, lanes);
            let clif = vector_type(types, lane).lane_type();
            let clif = if mask { clif.as_int() } else { clif };
            let address = match value {
                Val::Memory(address) => address,
                Val::Scalar(vector) => {
                    let bytes = self.fb.func.dfg.value_type(vector).bytes();
                    let data = StackSlotData::new(StackSlotKind::ExplicitSlot, bytes, 4);
                    let slot = self.fb.create_sized_stack_slot(data);
                    let address = self.fb.ins().stack_addr(POINTER, slot, 0);
                    self.fb.ins().store(flags(), vector, address, 0);
                    address
                }
                Val::Zero => unreachable!("a vector has bits"),
            };
            let open = self.string_ptr("<");
            self.call_rt(Rt::SbStr, &[builder, open]);
            for index in 0..count {
                if index > 0 {
                    let comma = self.string_ptr(", ");
                    self.call_rt(Rt::SbStr, &[builder, comma]);
                }
                let read = self.fb.ins().load(clif, flags(), address, (index * lanes.bits() / 8) as i32);
                match mask {
                    true => {
                        let set = self.fb.ins().icmp_imm_s(IntCC::NotEqual, read, 0);
                        self.append_display(builder, Ty::BOOL, Val::Scalar(set));
                    }
                    false => self.append_display(builder, lane, Val::Scalar(read)),
                }
            }
            let close = self.string_ptr(">");
            self.call_rt(Rt::SbStr, &[builder, close]);
            return;
        }
        // A tuple: `(a, b)`, each part with its own `Display`.
        if let TyKind::Tuple(items) = types.kind(types.repr(ty)).clone() {
            let open = self.string_ptr("(");
            self.call_rt(Rt::SbStr, &[builder, open]);
            for (index, &item) in items.iter().enumerate() {
                if index > 0 {
                    let comma = self.string_ptr(", ");
                    self.call_rt(Rt::SbStr, &[builder, comma]);
                }
                let part = match value {
                    Val::Memory(address) => {
                        let slot = self.cg.slot(ty, Proj::Field(index as u32));
                        let address = self.component_address(address, &slot);
                        self.value_at(address, item)
                    }
                    _ => Val::Zero,
                };
                self.append_display(builder, item, part);
            }
            let close = self.string_ptr(")");
            self.call_rt(Rt::SbStr, &[builder, close]);
            return;
        }
        if let TyKind::Option(inner) = *types.kind(types.repr(ty)) {
            let tag = self.tag(ty, value);
            let (some, none, done) = (self.fb.create_block(), self.fb.create_block(), self.fb.create_block());
            let is_some = self.fb.ins().icmp_imm_s(IntCC::Equal, tag, SOME as i64);
            self.fb.ins().brif(is_some, some, &[], none, &[]);
            self.fb.switch_to_block(some);
            let open = self.string_ptr("some(");
            self.call_rt(Rt::SbStr, &[builder, open]);
            let payload = match value {
                Val::Memory(address) => {
                    let slot = self.cg.slot(ty, Proj::Variant(SOME, 0));
                    let address = self.component_address(address, &slot);
                    self.value_at(address, inner)
                }
                _ => Val::Zero,
            };
            self.append_display(builder, inner, payload);
            let close = self.string_ptr(")");
            self.call_rt(Rt::SbStr, &[builder, close]);
            self.fb.ins().jump(done, &[]);
            self.fb.switch_to_block(none);
            let text = self.string_ptr("none");
            self.call_rt(Rt::SbStr, &[builder, text]);
            self.fb.ins().jump(done, &[]);
            self.fb.switch_to_block(done);
            return;
        }
        match types.shown.get(&ty) {
            Some(Shown::Duration) => {
                let Val::Scalar(nanos) = value else { unreachable!("a duration is a scalar") };
                self.call_rt(Rt::SbDuration, &[builder, nanos]);
                return;
            }
            Some(Shown::ProcessError) => {
                // The code of `Failed`, the variant with a payload; other
                // variants ignore it.
                let tag = self.tag(ty, value);
                let tag = self.fb.ins().uextend(types::I64, tag);
                let Val::Memory(address) = value else { unreachable!("an error with payloads is in memory") };
                let payload = self.cg.slot(ty, Proj::Variant(3, 0));
                let status = self.component_address(address, &payload);
                let code_slot = self.cg.slot(payload.ty, Proj::Field(0));
                let code = self.fb.ins().load(types::I64, flags(), status, code_slot.offset as i32);
                // `InvalidCommand`'s text, read only for it.
                let text_slot = self.cg.slot(ty, Proj::Variant(5, 0));
                let text = self.fb.ins().load(types::I64, flags(), address, text_slot.offset as i32);
                let invalid = self.fb.ins().icmp_imm_s(IntCC::Equal, tag, 5);
                let code = self.fb.ins().select(invalid, text, code);
                self.call_rt(Rt::SbProcessError, &[builder, tag, code]);
                return;
            }
            Some(Shown::DateTime) => {
                let Val::Memory(address) = value else { unreachable!("a date is in memory") };
                let data = StackSlotData::new(StackSlotKind::ExplicitSlot, 56, 3);
                let slot = self.fb.create_sized_stack_slot(data);
                let fields = self.fb.ins().stack_addr(POINTER, slot, 0);
                for index in 0..7 {
                    let slot = self.cg.slot(ty, Proj::Field(index));
                    let word = self.fb.ins().load(types::I64, flags(), address, slot.offset as i32);
                    self.fb.ins().store(flags(), word, fields, index as i32 * 8);
                }
                self.call_rt(Rt::SbDateTime, &[builder, fields]);
                return;
            }
            _ => {}
        }
        if let TyKind::Adt(id) = *types.kind(types.repr(ty))
            && let AdtKind::Enum(variants) = &types.adt(id).kind
        {
            // A standard library error: its variant name in words, or what a
            // variant that holds a number says of it, the system's text of
            // `Host`'s and the sentence of the bound `TooLarge` holds;
            // another enum of plain variants, its variant's name.
            let in_words = types.shown.get(&ty) == Some(&Shown::Words);
            let label = |name: &str| if in_words { words(name) } else { name.to_string() };
            let tag = self.tag(ty, value);
            let numbered: Vec<(usize, Rt)> = variants
                .iter()
                .enumerate()
                .filter(
                    |(_, v)| matches!(&v.payload, crate::types::Payload::Tuple(items) if items.as_slice() == [Ty::INT]),
                )
                .map(|(index, v)| (index, if v.name == "TooLarge" { Rt::SbLineTooLarge } else { Rt::SbOsError }))
                .collect();
            if let (false, Val::Memory(address)) = (numbered.is_empty(), value) {
                let done = self.fb.create_block();
                for (index, shows) in numbered {
                    let (holds, other) = (self.fb.create_block(), self.fb.create_block());
                    let matched = self.fb.ins().icmp_imm_s(IntCC::Equal, tag, index as i64);
                    self.fb.ins().brif(matched, holds, &[], other, &[]);
                    self.fb.switch_to_block(holds);
                    let slot = self.cg.slot(ty, Proj::Variant(index as u32, 0));
                    let number = self.fb.ins().load(types::I64, flags(), address, slot.offset as i32);
                    self.call_rt(shows, &[builder, number]);
                    self.fb.ins().jump(done, &[]);
                    self.fb.switch_to_block(other);
                }
                let mut text = self.string_ptr(&label(&variants[0].name));
                for (index, variant) in variants.iter().enumerate().skip(1) {
                    let this = self.string_ptr(&label(&variant.name));
                    let is_this = self.fb.ins().icmp_imm_s(IntCC::Equal, tag, index as i64);
                    text = self.fb.ins().select(is_this, this, text);
                }
                self.call_rt(Rt::SbStr, &[builder, text]);
                self.fb.ins().jump(done, &[]);
                self.fb.switch_to_block(done);
                return;
            }
            let mut text = self.string_ptr(&label(&variants[0].name));
            for (index, variant) in variants.iter().enumerate().skip(1) {
                let this = self.string_ptr(&label(&variant.name));
                let is_this = self.fb.ins().icmp_imm_s(IntCC::Equal, tag, index as i64);
                text = self.fb.ins().select(is_this, this, text);
            }
            self.call_rt(Rt::SbStr, &[builder, text]);
            return;
        }
        // What a type argument leaves without a value is never shown.
        if ty == Ty::NEVER {
            return;
        }
        let Val::Scalar(value) = value else { unreachable!("no Display for aggregates") };
        match *types.kind(types.repr(ty)) {
            TyKind::String => {
                self.call_rt(Rt::SbStr, &[builder, value]);
            }
            TyKind::Bool => {
                self.call_rt(Rt::SbBool, &[builder, value]);
            }
            TyKind::Float(FloatTy::F64) => {
                self.call_rt(Rt::SbF64, &[builder, value]);
            }
            TyKind::Float(FloatTy::F32) => {
                self.call_rt(Rt::SbF32, &[builder, value]);
            }
            TyKind::Char => self.push_char(builder, value),
            TyKind::Byte => {
                let wide = self.fb.ins().uextend(types::I64, value);
                self.call_rt(Rt::SbU64, &[builder, wide]);
            }
            TyKind::Int(int) if int.bits() == 128 => {
                let (low, high) = self.fb.ins().isplit(value);
                let signed = self.fb.ins().iconst(types::I8, int.signed() as i64);
                self.call_rt(Rt::SbInt128, &[builder, low, high, signed]);
            }
            TyKind::Int(int) => {
                let wide = match (int.bits(), int.signed()) {
                    (64, _) => value,
                    (_, true) => self.fb.ins().sextend(types::I64, value),
                    (_, false) => self.fb.ins().uextend(types::I64, value),
                };
                let rt = if int.signed() { Rt::SbI64 } else { Rt::SbU64 };
                self.call_rt(rt, &[builder, wide]);
            }
            TyKind::Array(element) | TyKind::Deque(element) => {
                let size = self.element_size(element);
                let display = self.glue_address(self.display_glue(element), element);
                self.call_rt(Rt::SbArray, &[builder, value, size, display]);
            }
            TyKind::Map(key, entry) => {
                let key = self.glue_address(self.display_glue(key), key);
                let entry = self.glue_address(self.display_glue(entry), entry);
                self.call_rt(Rt::SbMap, &[builder, value, key, entry]);
            }
            TyKind::Set(element) => {
                let element = self.glue_address(self.display_glue(element), element);
                let none = self.fb.ins().iconst(POINTER, 0);
                self.call_rt(Rt::SbMap, &[builder, value, element, none]);
            }
            ref other => unreachable!("no Display for {other:?}"),
        }
    }

    /// Appends a value as a debugger shows it: its structure, whatever
    /// `Display` it has, with texts in quotes. `address` is where it is.
    /// Components that are not scalars go through their own glue, so a
    /// recursive type does not expand forever.
    fn append_show(&mut self, builder: ir::Value, ty: Ty, value: Val, address: ir::Value) {
        let types = self.cg.types();
        let repr = types.repr(ty);
        let text = |e: &mut Self, text: &str| {
            let text = e.string_ptr(text);
            e.call_rt(Rt::SbStr, &[builder, text]);
        };
        // A component: scalars here, the rest by its glue.
        let part = |e: &mut Self, ty: Ty, slot: &Slot| {
            let at = e.component_address(address, slot);
            match e.cg.class(slot.ty) {
                Class::Zero => text(e, "()"),
                // In a block of its own, as each link of a list is in the one before.
                _ if slot.boxed => {
                    let (kind, show) = (e.fb.ins().iconst(types::I8, 2), e.glue_address(Glue::Show, slot.ty));
                    e.call_rt(Rt::DebugState, &[builder, at, kind, show]);
                }
                _ => {
                    e.call_glue(Glue::Show, slot.ty, &[builder, at]);
                }
            }
            let _ = ty;
        };
        match types.kind(repr).clone() {
            TyKind::String => {
                let Val::Scalar(value) = value else { unreachable!("a string is a pointer") };
                self.call_rt(Rt::SbQuoted, &[builder, value]);
            }
            TyKind::Char => {
                text(self, "'");
                self.append_display(builder, ty, value);
                text(self, "'");
            }
            TyKind::Bool | TyKind::Int(_) | TyKind::Float(_) | TyKind::Byte | TyKind::Vector(..) | TyKind::Mask(..) => {
                self.append_display(builder, ty, value)
            }
            TyKind::Unit => text(self, "()"),
            TyKind::Tuple(items) => {
                text(self, "(");
                for index in 0..items.len() {
                    if index > 0 {
                        text(self, ", ");
                    }
                    let slot = self.cg.slot(ty, Proj::Field(index as u32));
                    part(self, ty, &slot);
                }
                text(self, ")");
            }
            TyKind::Array(element) | TyKind::Deque(element) => {
                let Val::Scalar(value) = value else { unreachable!("a sequence is a pointer") };
                let size = self.element_size(element);
                let show = self.glue_address(Glue::Show, element);
                self.call_rt(Rt::DebugArray, &[builder, value, size, show]);
            }
            TyKind::Map(key, entry) => {
                let Val::Scalar(value) = value else { unreachable!("a map is a pointer") };
                let (key, entry) = (self.glue_address(Glue::Show, key), self.glue_address(Glue::Show, entry));
                self.call_rt(Rt::DebugMap, &[builder, value, key, entry]);
            }
            TyKind::Set(element) => {
                let Val::Scalar(value) = value else { unreachable!("a set is a pointer") };
                let element = self.glue_address(Glue::Show, element);
                let none = self.fb.ins().iconst(POINTER, 0);
                self.call_rt(Rt::DebugMap, &[builder, value, element, none]);
            }
            TyKind::Option(_) | TyKind::Result(..) | TyKind::Union(_) | TyKind::Adt(_)
                if !matches!(value, Val::Zero) || types.variants(ty).is_some() =>
            {
                // Each variant by its name, then its payload.
                let names: Vec<String> = match types.kind(repr) {
                    TyKind::Option(_) => vec!["none".into(), "some".into()],
                    TyKind::Result(..) => vec!["ok".into(), "err".into()],
                    TyKind::Union(members) => members.iter().map(|&m| format!("{}: ", types.display(m))).collect(),
                    TyKind::Adt(id) => match &types.adt(*id).kind {
                        AdtKind::Enum(variants) => {
                            variants.iter().map(|v| format!("{}.{}", types.shown_name(*id), v.name)).collect()
                        }
                        AdtKind::Record(fields) => {
                            text(self, &format!("{} {{ ", types.shown_name(*id)));
                            for (index, field) in fields.iter().enumerate() {
                                text(self, &format!("{}{}: ", if index > 0 { ", " } else { "" }, field.name));
                                if field.secret {
                                    text(self, SECRET);
                                    continue;
                                }
                                let slot = self.cg.slot(ty, Proj::Field(index as u32));
                                part(self, ty, &slot);
                            }
                            text(self, " }");
                            return;
                        }
                        AdtKind::Newtype(_) => Vec::new(),
                    },
                    _ => Vec::new(),
                };
                let Some(variants) = types.variants(ty) else {
                    text(self, &types.display(ty));
                    return;
                };
                // The fields of each variant the tools do not show.
                let hidden = |variant: usize, index: usize| match types.kind(repr) {
                    TyKind::Adt(id) => match &types.adt(*id).kind {
                        AdtKind::Enum(variants) => match &variants[variant].payload {
                            crate::types::Payload::Record(fields) => fields[index].secret,
                            _ => false,
                        },
                        _ => false,
                    },
                    _ => false,
                };
                let tag = self.tag(ty, value);
                let done = self.fb.create_block();
                let union = matches!(types.kind(repr), TyKind::Union(_));
                for (variant, components) in variants.iter().enumerate() {
                    let (this, next) = (self.fb.create_block(), self.fb.create_block());
                    let is_this = self.fb.ins().icmp_imm_s(IntCC::Equal, tag, variant as i64);
                    self.fb.ins().brif(is_this, this, &[], next, &[]);
                    self.fb.switch_to_block(this);
                    text(self, &names[variant]);
                    if !components.is_empty() {
                        if !union {
                            text(self, "(");
                        }
                        for index in 0..components.len() {
                            if index > 0 {
                                text(self, ", ");
                            }
                            if hidden(variant, index) {
                                text(self, SECRET);
                                continue;
                            }
                            let slot = self.cg.slot(ty, Proj::Variant(variant as u32, index as u32));
                            part(self, ty, &slot);
                        }
                        if !union {
                            text(self, ")");
                        }
                    }
                    self.fb.ins().jump(done, &[]);
                    self.fb.switch_to_block(next);
                }
                self.fb.ins().jump(done, &[]);
                self.fb.switch_to_block(done);
            }
            // What a value with an identity holds, read in place, as a
            // record whose field is what `.value` reads in the program.
            TyKind::Handle(handle @ (Handle::Ref | Handle::Mutex | Handle::RwLock | Handle::Atomic), state) => {
                let Val::Scalar(value) = value else { unreachable!("a handle is a pointer") };
                text(self, &format!("{} {{ value: ", handle.name()));
                let kind = self.fb.ins().iconst(types::I8, i64::from(handle == Handle::Ref));
                let show = match self.cg.class(state) {
                    Class::Zero => self.fb.ins().iconst(POINTER, 0),
                    _ => self.glue_address(Glue::Show, state),
                };
                self.call_rt(Rt::DebugState, &[builder, value, kind, show]);
                text(self, " }");
            }
            _ => text(self, &types.display(ty)),
        }
    }

    /// A literal text: its word when it is short, else the address of its
    /// header and bytes in the data.
    fn string_ptr(&mut self, text: &str) -> ir::Value {
        if let Some(word) = short_text(text.as_bytes()) {
            return self.fb.ins().iconst(POINTER, word);
        }
        let id = self.cg.string(text);
        let global = self.global(id);
        self.fb.ins().symbol_value(POINTER, global)
    }

    fn offset(&mut self, base: ir::Value, offset: u32) -> ir::Value {
        if offset == 0 { base } else { self.fb.ins().iadd_imm_s(base, offset as i64) }
    }

    /// The value of type `ty` stored at `address`.
    fn value_at(&mut self, address: ir::Value, ty: Ty) -> Val {
        match self.cg.class(ty) {
            Class::Zero => Val::Zero,
            Class::Scalar(t) => Val::Scalar(self.fb.ins().load(t, flags(), address, 0)),
            Class::Memory => Val::Memory(address),
        }
    }

    /// Where the component lives: inside the container, or inside its box.
    fn component_address(&mut self, base: ir::Value, slot: &Slot) -> ir::Value {
        if slot.boxed {
            let cell = self.fb.ins().load(POINTER, flags(), base, slot.offset as i32);
            self.fb.ins().iadd_imm_s(cell, BOX_HEADER)
        } else {
            self.offset(base, slot.offset)
        }
    }

    fn store_val(&mut self, address: ir::Value, ty: Ty, value: Val) {
        match value {
            Val::Zero => {}
            Val::Scalar(value) => {
                self.fb.ins().store(flags(), value, address, 0);
            }
            Val::Memory(source) => {
                let size = self.cg.layout(ty).size;
                self.copy_memory(address, source, size);
            }
        }
    }

    /// Writes a component into a container under construction, allocating a
    /// box for boxed components.
    fn init_component(&mut self, base: ir::Value, slot: &Slot, value: Val) {
        if slot.boxed {
            let size = self.fb.ins().iconst(POINTER, self.cg.layout(slot.ty).size as i64);
            let cell = match self.region {
                Some(region) => self.call_rt(Rt::BoxNewIn, &[region, size]).unwrap(),
                None => self.call_rt(Rt::BoxNew, &[size]).unwrap(),
            };
            let inner = self.fb.ins().iadd_imm_s(cell, BOX_HEADER);
            self.store_val(inner, slot.ty, value);
            self.fb.ins().store(flags(), cell, base, slot.offset as i32);
        } else {
            let address = self.offset(base, slot.offset);
            self.store_val(address, slot.ty, value);
        }
    }

    /// Where a reference's value is: after its header, or in a live build,
    /// which keeps it apart, where the header says.
    fn ref_value(&mut self, reference: ir::Value) -> ir::Value {
        match self.cg.live() {
            true => self.fb.ins().load(POINTER, flags(), reference, REF_HEADER as i32),
            false => self.fb.ins().iadd_imm_s(reference, REF_HEADER),
        }
    }

    fn copy_memory(&mut self, destination: ir::Value, source: ir::Value, size: u32) {
        if size > 64 {
            let config = self.cg.isa().frontend_config();
            let size = self.fb.ins().iconst(POINTER, size as i64);
            self.fb.call_memcpy(config, destination, source, size);
            return;
        }
        let mut offset = 0;
        for (bytes, ty) in [(8, types::I64), (4, types::I32), (2, types::I16), (1, types::I8)] {
            while size - offset >= bytes {
                let value = self.fb.ins().load(ty, flags(), source, offset as i32);
                self.fb.ins().store(flags(), value, destination, offset as i32);
                offset += bytes;
            }
        }
    }

    fn tag(&mut self, ty: Ty, value: Val) -> ir::Value {
        if let Shape::Niche = self.cg.layout(ty).shape {
            let address = match value {
                Val::Scalar(address) => address,
                Val::Memory(at) => self.fb.ins().load(POINTER, flags(), at, 0),
                Val::Zero => unreachable!("an address is not zero-sized"),
            };
            return self.fb.ins().icmp_imm_u(IntCC::NotEqual, address, 0);
        }
        match value {
            Val::Scalar(tag) => tag,
            Val::Memory(address) => {
                let tag = self.cg.scalar_type(self.cg.types().tag_ty(ty));
                self.fb.ins().load(tag, flags(), address, 0)
            }
            Val::Zero => self.fb.ins().iconst(types::I8, 0),
        }
    }

    /// The name of the type of a value: of the member a union holds.
    fn type_name(&mut self, ty: Ty, value: Val) -> ir::Value {
        let types = self.cg.types();
        let Some(members) = types.members(types.repr(ty)).map(<[Ty]>::to_vec) else {
            let name = types.display(ty);
            return self.string_ptr(&name);
        };
        let tag = self.tag(ty, value);
        let done = self.fb.create_block();
        self.fb.append_block_param(done, POINTER);
        for (variant, &member) in members.iter().enumerate() {
            let (this, next) = (self.fb.create_block(), self.fb.create_block());
            let is_this = self.fb.ins().icmp_imm_s(IntCC::Equal, tag, variant as i64);
            self.fb.ins().brif(is_this, this, &[], next, &[]);
            self.fb.switch_to_block(this);
            let name = self.cg.types().display(member);
            let name = self.string_ptr(&name);
            self.fb.ins().jump(done, &[name.into()]);
            self.fb.switch_to_block(next);
        }
        let name = self.cg.types().display(ty);
        let fallback = self.string_ptr(&name);
        self.fb.ins().jump(done, &[fallback.into()]);
        self.fb.switch_to_block(done);
        self.fb.block_params(done)[0]
    }

    /// A string describing an error that reached the end of `main`: its text
    /// for a `String`, `Type.Variant` for an enum, otherwise the type name.
    /// With `display`, a type's own `Display` comes first, and the string
    /// is owned. Of a `@secret` type it says only that.
    fn describe(&mut self, ty: Ty, value: Val, display: bool) -> ir::Value {
        if display && let Some(&id) = self.cg.display().get(&ty) {
            let args: Vec<ir::Value> = match value {
                Val::Scalar(v) | Val::Memory(v) => vec![v],
                Val::Zero => Vec::new(),
            };
            let call = call_body(self.cg, &mut self.fb, id, &args);
            return self.fb.inst_results(call)[0];
        }
        if self.cg.types().secret(ty) {
            return self.string_ptr(SECRET);
        }
        // A standard error, a duration or a date, or a record or an enum
        // that shows its parts: the text interpolation gives it.
        if display
            && (self.cg.types().shown.contains_key(&ty)
                || (self.shows_parts(ty) && self.cg.shown_parts().contains(&ty)))
        {
            let data = StackSlotData::new(StackSlotKind::ExplicitSlot, 16, 3);
            let slot = self.fb.create_sized_stack_slot(data);
            let builder = self.fb.ins().stack_addr(POINTER, slot, 0);
            let room = self.fb.ins().iconst(types::I64, 32);
            self.call_rt(Rt::SbStart, &[builder, room]);
            self.append_display(builder, ty, value);
            return self.finish_shown(builder, true);
        }
        let types = self.cg.types();
        let repr = types.repr(ty);
        if repr == Ty::STRING
            && let Val::Scalar(text) = value
        {
            if display {
                self.call_rt(Rt::StrRetain, &[text]);
            }
            return text;
        }
        if let Some(members) = types.members(repr) {
            // Describe the member the union holds.
            let tag = self.tag(ty, value);
            let done = self.fb.create_block();
            self.fb.append_block_param(done, POINTER);
            for (variant, &member) in members.iter().enumerate() {
                let (this, next) = (self.fb.create_block(), self.fb.create_block());
                let is_this = self.fb.ins().icmp_imm_s(IntCC::Equal, tag, variant as i64);
                self.fb.ins().brif(is_this, this, &[], next, &[]);
                self.fb.switch_to_block(this);
                let payload = match value {
                    Val::Memory(address) => {
                        let slot = self.cg.slot(ty, Proj::Variant(variant as u32, 0));
                        let address = self.component_address(address, &slot);
                        self.value_at(address, member)
                    }
                    _ => Val::Zero,
                };
                let description = self.describe(member, payload, display);
                self.fb.ins().jump(done, &[description.into()]);
                self.fb.switch_to_block(next);
            }
            let fallback = self.string_ptr(&types.display(ty));
            self.fb.ins().jump(done, &[fallback.into()]);
            self.fb.switch_to_block(done);
            return self.fb.block_params(done)[0];
        }
        let names: Vec<String> = match types.kind(repr) {
            TyKind::Adt(id) => match &types.adt(*id).kind {
                AdtKind::Enum(variants) => {
                    variants.iter().map(|v| format!("{}.{}", types.shown_name(*id), v.name)).collect()
                }
                _ => Vec::new(),
            },
            _ => Vec::new(),
        };
        if names.is_empty() || matches!(value, Val::Zero) {
            return self.string_ptr(&types.display(ty));
        }
        let tag = self.tag(ty, value);
        let mut description = self.string_ptr(&names[0]);
        for (index, name) in names.iter().enumerate().skip(1) {
            let text = self.string_ptr(name);
            let is_this = self.fb.ins().icmp_imm_s(IntCC::Equal, tag, index as i64);
            description = self.fb.ins().select(is_this, text, description);
        }
        description
    }

    /// Counts a reference to an array, or lets one go, with `count`; in a
    /// glue, not one that is null or of the program's data, as `[]` is,
    /// whose count no one keeps: a leaf of a tree holds `[]`, and its release
    /// calls nothing. Elsewhere the runtime looks, as most arrays are counted.
    fn unless_shared_forever(&mut self, pointer: ir::Value, count: impl FnOnce(&mut Self)) {
        if !self.glue {
            return count(self);
        }
        let (looked, counted, done) = (self.fb.create_block(), self.fb.create_block(), self.fb.create_block());
        self.fb.ins().brif(pointer, looked, &[], done, &[]);
        self.fb.switch_to_block(looked);
        let rc = self.fb.ins().load(types::I64, flags(), pointer, 0);
        let shared = self.fb.ins().band_imm_u(rc, SHARED_FOREVER as i64);
        self.fb.ins().brif(shared, done, &[], counted, &[]);
        self.fb.switch_to_block(counted);
        count(self);
        self.fb.ins().jump(done, &[]);
        self.fb.switch_to_block(done);
    }

    /// Appends a character to the builder at `builder` (the runtime's
    /// `Builder`: its text and its length) where the code is when it is
    /// ASCII and has room, as `Builder::extend` does with one byte: in its
    /// block, after its length, or in its word, a short text's, after the
    /// bytes its top byte counts; any other calls the runtime.
    fn push_char(&mut self, builder: ir::Value, value: ir::Value) {
        let [looked, block, stored, word, put, call, done] = [(); 7].map(|_| self.fb.create_block());
        let ascii = self.fb.ins().icmp_imm_u(IntCC::UnsignedLessThan, value, 0x80);
        self.fb.ins().brif(ascii, looked, &[], call, &[]);
        self.fb.switch_to_block(looked);
        let text = self.fb.ins().load(POINTER, flags(), builder, 0);
        let in_block = self.fb.ins().icmp_imm_s(IntCC::SignedGreaterThan, text, 0);
        self.fb.ins().brif(in_block, block, &[], word, &[]);
        self.fb.switch_to_block(block);
        let length = self.fb.ins().load(POINTER, flags(), builder, 8);
        let room = self.fb.ins().load(POINTER, flags(), text, STRING_ROOM);
        let fits = self.fb.ins().icmp(IntCC::UnsignedLessThan, length, room);
        self.fb.ins().brif(fits, stored, &[], call, &[]);
        self.fb.switch_to_block(stored);
        let at = self.fb.ins().iadd(text, length);
        let byte = self.fb.ins().ireduce(types::I8, value);
        self.fb.ins().store(flags(), byte, at, STRING_BYTES as i32);
        let longer = self.fb.ins().iadd_imm_s(length, 1);
        self.fb.ins().store(flags(), longer, builder, 8);
        self.fb.ins().jump(done, &[]);
        // A short text: `SHORT`, its length in its top byte and its bytes.
        self.fb.switch_to_block(word);
        let shifted = self.fb.ins().ushr_imm_u(text, text_layout::SHORT_LENGTH_AT as i64);
        let held = self.fb.ins().band_imm_u(shifted, text_layout::SHORT_LENGTH as i64);
        let short = self.fb.ins().icmp_imm_s(IntCC::SignedLessThan, text, 0);
        let room = self.fb.ins().icmp_imm_u(IntCC::UnsignedLessThan, held, text_layout::SHORT_MAX as i64);
        let fits = self.fb.ins().band(short, room);
        self.fb.ins().brif(fits, put, &[], call, &[]);
        self.fb.switch_to_block(put);
        let wide = self.fb.ins().uextend(types::I64, value);
        let bits = self.fb.ins().imul_imm_s(held, 8);
        let placed = self.fb.ins().ishl(wide, bits);
        let counted = self.fb.ins().iadd_imm_s(text, 1i64 << text_layout::SHORT_LENGTH_AT);
        let grown = self.fb.ins().bor(counted, placed);
        self.fb.ins().store(flags(), grown, builder, 0);
        self.fb.ins().jump(done, &[]);
        self.fb.set_cold_block(call);
        self.fb.switch_to_block(call);
        self.call_rt(Rt::SbChar, &[builder, value]);
        self.fb.ins().jump(done, &[]);
        self.fb.switch_to_block(done);
    }

    /// Retains a text where the code is: one with a count of its own takes
    /// the add here, and an immortal one nothing; none and a short text,
    /// not positive, count nothing; a piece of a block, whose block holds
    /// its count, calls the runtime.
    fn retain_text(&mut self, text: ir::Value) {
        let (looked, add, other, call, done) = (
            self.fb.create_block(),
            self.fb.create_block(),
            self.fb.create_block(),
            self.fb.create_block(),
            self.fb.create_block(),
        );
        let counted = self.fb.ins().icmp_imm_s(IntCC::SignedGreaterThan, text, 0);
        self.fb.ins().brif(counted, looked, &[], done, &[]);
        self.fb.switch_to_block(looked);
        let rc = self.fb.ins().load(types::I64, flags(), text, STRING_COUNT);
        let own = self.fb.ins().icmp_imm_s(IntCC::SignedGreaterThanOrEqual, rc, 0);
        self.fb.ins().brif(own, add, &[], other, &[]);
        self.fb.switch_to_block(add);
        let one = self.fb.ins().iconst(types::I64, 1);
        self.fb.ins().atomic_rmw(types::I64, flags(), ir::AtomicRmwOp::Add, text, one);
        self.fb.ins().jump(done, &[]);
        self.fb.switch_to_block(other);
        let immortal = self.fb.ins().icmp_imm_s(IntCC::Equal, rc, IMMORTAL as i64);
        self.fb.ins().brif(immortal, done, &[], call, &[]);
        self.fb.set_cold_block(call);
        self.fb.switch_to_block(call);
        self.call_rt(Rt::StrRetain, &[text]);
        self.fb.ins().jump(done, &[]);
        self.fb.switch_to_block(done);
    }

    /// Releases a text where the code is when others hold it too, a count
    /// from two up to the marks of the high bits, by taking one off; and if
    /// another thread let go of it meanwhile, so that this was the last,
    /// frees it. The last reference is freed at once, as the runtime would;
    /// the last of a text in a region, which its region lets go of, and an
    /// immortal text count nothing. Others in a region and a piece of a
    /// block call the runtime, which knows them.
    fn release_text(&mut self, text: ir::Value) {
        let [looked, shared, other, alone, last, call, freed, done] = [(); 8].map(|_| self.fb.create_block());
        let counted = self.fb.ins().icmp_imm_s(IntCC::SignedGreaterThan, text, 0);
        self.fb.ins().brif(counted, looked, &[], done, &[]);
        self.fb.switch_to_block(looked);
        let rc = self.fb.ins().load(types::I64, flags(), text, STRING_COUNT);
        let others = self.fb.ins().iadd_imm_s(rc, -2);
        let held = self.fb.ins().icmp_imm_u(IntCC::UnsignedLessThan, others, text_layout::MARKS as i64 - 2);
        self.fb.ins().brif(held, shared, &[], other, &[]);
        self.fb.switch_to_block(shared);
        let minus = self.fb.ins().iconst(types::I64, -1);
        let before = self.fb.ins().atomic_rmw(types::I64, flags(), ir::AtomicRmwOp::Add, text, minus);
        let lost = self.fb.ins().icmp_imm_s(IntCC::Equal, before, 1);
        self.fb.ins().brif(lost, freed, &[], done, &[]);
        self.fb.switch_to_block(freed);
        self.call_rt(Rt::StrFree, &[text]);
        self.fb.ins().jump(done, &[]);
        // One reference: on the heap, which this frees, or in a region.
        self.fb.switch_to_block(other);
        let unmarked = self.fb.ins().band_imm_u(rc, !REGION as i64);
        let only = self.fb.ins().icmp_imm_s(IntCC::Equal, unmarked, 1);
        self.fb.ins().brif(only, alone, &[], last, &[]);
        self.fb.switch_to_block(alone);
        let heap = self.fb.ins().icmp_imm_s(IntCC::Equal, rc, 1);
        self.fb.ins().brif(heap, freed, &[], done, &[]);
        self.fb.switch_to_block(last);
        let immortal = self.fb.ins().icmp_imm_s(IntCC::Equal, rc, IMMORTAL as i64);
        self.fb.ins().brif(immortal, done, &[], call, &[]);
        self.fb.switch_to_block(call);
        self.call_rt(Rt::StrRelease, &[text]);
        self.fb.ins().jump(done, &[]);
        self.fb.switch_to_block(done);
    }

    /// Retains or releases every counted value inside `value`.
    fn refcount(&mut self, ty: Ty, value: Val, release: bool) {
        if !self.cg.types().needs_drop(ty) {
            return;
        }
        if let Val::Scalar(pointer) = value
            && release
        {
            self.goes(ty, pointer);
        }
        match (value, self.cg.layout(ty).shape) {
            (Val::Scalar(pointer), _) => match *self.cg.types().kind(self.cg.types().repr(ty)) {
                TyKind::Array(element) | TyKind::Deque(element) if release => {
                    let size = self.element_size(element);
                    let glue = self.glue_or_null(Glue::Release, element);
                    self.unless_shared_forever(pointer, |e| {
                        e.call_rt(Rt::ArrayRelease, &[pointer, size, glue]);
                    });
                }
                TyKind::Array(_) | TyKind::Deque(_) => {
                    self.unless_shared_forever(pointer, |e| {
                        e.call_rt(Rt::ArrayRetain, &[pointer]);
                    });
                }
                TyKind::Map(..) | TyKind::Set(_) if release => {
                    let glue = self.map_glue_address(ty);
                    self.call_rt(Rt::MapRelease, &[pointer, glue]);
                }
                TyKind::Map(..) | TyKind::Set(_) => {
                    self.call_rt(Rt::MapRetain, &[pointer]);
                }
                TyKind::Fn(..) => {
                    self.call_rt(if release { Rt::FnRelease } else { Rt::FnRetain }, &[pointer]);
                }
                TyKind::Handle(Handle::Ref, value) if release => {
                    let glue = self.glue_or_null(Glue::Release, value);
                    self.call_rt(Rt::RefRelease, &[pointer, glue]);
                }
                TyKind::Handle(Handle::Weak, _) => {
                    self.call_rt(if release { Rt::WeakRelease } else { Rt::WeakRetain }, &[pointer]);
                }
                TyKind::Handle(handle, _) if release => {
                    let rt = match handle {
                        Handle::Join => Rt::JoinRelease,
                        Handle::Group => Rt::GroupRelease,
                        Handle::Sender => Rt::SenderRelease,
                        Handle::Receiver => Rt::ReceiverRelease,
                        Handle::Semaphore => Rt::SemaphoreRelease,
                        Handle::Permit => Rt::PermitRelease,
                        Handle::Barrier => Rt::BarrierRelease,
                        Handle::Guard => Rt::SyncUnlock,
                        Handle::SyncMap | Handle::SyncSet => Rt::SharedMapRelease,
                        Handle::SyncQueue => Rt::SharedQueueRelease,
                        Handle::SyncStack => Rt::SharedStackRelease,
                        Handle::SyncArray => Rt::SharedArrayRelease,
                        Handle::File | Handle::Writer | Handle::Reader => Rt::StreamRelease,
                        Handle::Buffer => Rt::BufferRelease,
                        Handle::Command | Handle::Pipeline => Rt::PlanRelease,
                        Handle::Process => Rt::ProcessRelease,
                        Handle::JsonReader => Rt::JsonReaderRelease,
                        Handle::JsonWriter => Rt::JsonWriterRelease,
                        Handle::Clock => Rt::ClockRelease,
                        Handle::Regex => Rt::RegexRelease,
                        Handle::Native | Handle::Owned => Rt::NativeRelease,
                        Handle::ReflectBox => Rt::ReflectRelease,
                        _ => Rt::SyncRelease,
                    };
                    self.call_rt(rt, &[pointer]);
                }
                // A guard is held once and never copied.
                TyKind::Handle(Handle::Guard, _) => {}
                TyKind::Handle(..) => {
                    self.call_rt(Rt::HandleRetain, &[pointer]);
                }
                // Inline in glue alone, which counts every text of the
                // values it is given: at every site the code would weigh a
                // half more.
                _ if !self.glue => {
                    self.call_rt(if release { Rt::StrRelease } else { Rt::StrRetain }, &[pointer]);
                }
                _ if release => self.release_text(pointer),
                _ => self.retain_text(pointer),
            },
            (Val::Memory(base), Shape::Struct(_)) => {
                let count = self.cg.types().components(ty).unwrap().len() as u32;
                for index in 0..count {
                    let slot = self.cg.slot(ty, Proj::Field(index));
                    self.refcount_slot(base, &slot, release);
                }
            }
            (Val::Memory(address), Shape::Enum { .. }) => {
                let kind = if release { Glue::Release } else { Glue::Retain };
                // A variant that holds nothing counted calls nothing, as an
                // `ok` of a number does: its tag is read here, and only the
                // others go through the glue.
                let variants = self.cg.types().variants(ty).unwrap();
                let counted: Vec<i64> = (0..variants.len())
                    .filter(|&variant| {
                        (0..variants[variant].len()).any(|index| {
                            let slot = self.cg.slot(ty, Proj::Variant(variant as u32, index as u32));
                            slot.boxed || self.cg.types().needs_drop(slot.ty)
                        })
                    })
                    .map(|variant| variant as i64)
                    .collect();
                if counted.len() == variants.len() {
                    self.call_glue(kind, ty, &[address]);
                    return;
                }
                let tag = self.tag(ty, Val::Memory(address));
                let mut holds = self.fb.ins().icmp_imm_s(IntCC::Equal, tag, counted[0]);
                for &variant in &counted[1..] {
                    let this = self.fb.ins().icmp_imm_s(IntCC::Equal, tag, variant);
                    holds = self.fb.ins().bor(holds, this);
                }
                let (call, done) = (self.fb.create_block(), self.fb.create_block());
                self.fb.set_cold_block(call);
                self.fb.ins().brif(holds, call, &[], done, &[]);
                self.fb.switch_to_block(call);
                let cold = if release { Glue::ReleaseCold } else { Glue::RetainCold };
                self.call_glue(cold, ty, &[address]);
                self.fb.ins().jump(done, &[]);
                self.fb.switch_to_block(done);
            }
            _ => {}
        }
    }

    fn refcount_slot(&mut self, base: ir::Value, slot: &Slot, release: bool) {
        if slot.boxed {
            let cell = self.fb.ins().load(POINTER, flags(), base, slot.offset as i32);
            if release {
                self.goes(slot.ty, cell);
                let glue = self.glue_address(Glue::Release, slot.ty);
                self.call_rt(Rt::BoxRelease, &[cell, glue]);
            } else {
                self.call_rt(Rt::BoxRetain, &[cell]);
            }
        } else if self.cg.types().needs_drop(slot.ty) {
            let address = self.offset(base, slot.offset);
            let value = self.value_at(address, slot.ty);
            self.refcount(slot.ty, value, release);
        }
    }

    /// The parts of `ty` stored in it, for each of its variants, one for a
    /// record or a tuple; none for what is not in memory.
    fn stored(&mut self, ty: Ty) -> Vec<Vec<Slot>> {
        if self.cg.class(ty) != Class::Memory {
            return Vec::new();
        }
        let types = self.cg.types();
        match self.cg.layout(ty).shape {
            Shape::Struct(_) => {
                let count = types.components(ty).map_or(0, |parts| parts.len() as u32);
                vec![(0..count).map(|index| self.cg.slot(ty, Proj::Field(index))).collect()]
            }
            Shape::Enum { .. } => (0..)
                .zip(types.variants(ty).unwrap_or_default())
                .map(|(variant, parts)| {
                    (0..parts.len() as u32).map(|index| self.cg.slot(ty, Proj::Variant(variant, index))).collect()
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Which variant of `ty`, 0 for a record, has a part that a release of
    /// `root` may leave for the end, and which part it is: a box of a `root`,
    /// or what has one at its own end. What comes after it is let go of
    /// before, so it only frees memory.
    fn tail(&mut self, ty: Ty, root: Ty) -> Option<Vec<Option<usize>>> {
        let tails: Vec<Option<usize>> = self.stored(ty).iter().map(|parts| self.tail_of(parts, root)).collect();
        tails.iter().any(Option::is_some).then_some(tails)
    }

    fn tail_of(&mut self, parts: &[Slot], root: Ty) -> Option<usize> {
        for (index, part) in parts.iter().enumerate().rev() {
            let same = part.boxed && self.cg.types().repr(part.ty) == root;
            // `reaches` remembers its answers: without it each level of
            // nested enums would be walked once for each variant around it.
            let inner = !part.boxed && self.cg.types().reaches(part.ty, root);
            if same || inner && self.tail(part.ty, root).is_some() {
                return Some(index);
            }
            if self.cg.types().holds_outside(part.ty) {
                return None;
            }
        }
        None
    }

    /// The release of a type that holds itself, as a list does: a value it
    /// holds last is let go of in another turn and not in a call, which a
    /// long list has no stack for.
    fn release_in_a_loop(&mut self, ty: Ty, address: ir::Value) {
        let [turn, more, again, last, free, done] = std::array::from_fn(|_| self.fb.create_block());
        let at = self.fb.append_block_param(turn, POINTER);
        let held = self.fb.append_block_param(turn, POINTER);
        let rest = self.fb.append_block_param(more, POINTER);
        let none = self.fb.ins().iconst(POINTER, 0);
        self.fb.ins().jump(turn, &[address.into(), none.into()]);
        self.fb.switch_to_block(turn);
        self.release_but_tail(ty, ty, at, more, last);
        self.fb.switch_to_block(more);
        self.goes(ty, rest);
        let next = self.call_rt(Rt::BoxNext, &[held, rest]).unwrap();
        self.fb.ins().brif(next, again, &[], done, &[]);
        self.fb.switch_to_block(again);
        let value = self.fb.ins().iadd_imm_s(next, BOX_HEADER);
        self.fb.ins().jump(turn, &[value.into(), next.into()]);
        self.fb.switch_to_block(last);
        self.fb.ins().brif(held, free, &[], done, &[]);
        self.fb.switch_to_block(free);
        self.call_rt(Rt::BoxFree, &[held]);
        self.fb.ins().jump(done, &[]);
        self.fb.switch_to_block(done);
        self.fb.ins().return_(&[]);
    }

    /// Releases what the `ty` at `base` holds but for its tail, a box of a
    /// `root`, with which it goes to `more`; to `last` where it has none.
    fn release_but_tail(&mut self, ty: Ty, root: Ty, base: ir::Value, more: ir::Block, last: ir::Block) {
        let tails = self.tail(ty, root).expect("a type with a tail");
        let variants = self.stored(ty);
        let tag = (!matches!(self.cg.layout(ty).shape, Shape::Struct(_))).then(|| self.tag(ty, Val::Memory(base)));
        for (variant, (parts, tail)) in variants.iter().zip(tails).enumerate() {
            let next = tag.map(|tag| {
                let (this, next) = (self.fb.create_block(), self.fb.create_block());
                let is_this = self.fb.ins().icmp_imm_s(IntCC::Equal, tag, variant as i64);
                self.fb.ins().brif(is_this, this, &[], next, &[]);
                self.fb.switch_to_block(this);
                next
            });
            for (_, part) in parts.iter().enumerate().filter(|&(index, _)| Some(index) != tail) {
                self.refcount_slot(base, part, true);
            }
            match tail.map(|index| &parts[index]) {
                Some(part) if part.boxed => {
                    let rest = self.fb.ins().load(POINTER, flags(), base, part.offset as i32);
                    self.fb.ins().brif(rest, more, &[rest.into()], last, &[]);
                }
                Some(part) => {
                    let inner = self.offset(base, part.offset);
                    self.release_but_tail(part.ty, root, inner, more, last);
                }
                None => {
                    self.fb.ins().jump(last, &[]);
                }
            }
            if let Some(next) = next {
                self.fb.switch_to_block(next);
            }
        }
        if tag.is_some() {
            self.fb.ins().jump(last, &[]);
        }
    }

    /// Reports to the cycle collector's `visitor` the references inside
    /// `value` that may lead to a cycle (see `Types::can_cycle`).
    fn visit(&mut self, ty: Ty, value: Val, visitor: ir::Value) {
        if !self.cg.types().can_cycle(ty) {
            return;
        }
        match (value, self.cg.layout(ty).shape) {
            (Val::Scalar(pointer), _) => {
                let zero = self.fb.ins().iconst(POINTER, 0);
                // The kinds of `cycles::Kind` in the runtime.
                let (kind, a, b) = match *self.cg.types().kind(self.cg.types().repr(ty)) {
                    TyKind::Array(element) | TyKind::Deque(element) => {
                        (2, self.element_size(element), self.glue_or_null(Glue::Visit, element))
                    }
                    TyKind::Map(..) | TyKind::Set(_) => {
                        let (key, value) = self.cg.map_parts(ty);
                        (3, self.glue_or_null(Glue::Visit, key), self.glue_or_null(Glue::Visit, value))
                    }
                    TyKind::Fn(..) => (4, zero, zero),
                    TyKind::Handle(Handle::Ref, inner) => (1, self.glue_or_null(Glue::Visit, inner), zero),
                    TyKind::Handle(handle, _) => {
                        let kind = match handle {
                            Handle::Mutex | Handle::RwLock | Handle::Atomic | Handle::Once => 5,
                            Handle::Receiver => 6,
                            Handle::Sender => 7,
                            Handle::Join => 8,
                            Handle::Group => 9,
                            Handle::SyncMap | Handle::SyncSet => 10,
                            Handle::SyncQueue => 11,
                            Handle::SyncStack => 12,
                            Handle::SyncArray => 13,
                            Handle::ReflectBox => 14,
                            _ => return,
                        };
                        (kind, zero, zero)
                    }
                    _ => return,
                };
                let kind = self.fb.ins().iconst(types::I8, kind);
                self.call_rt(Rt::GcEdge, &[visitor, pointer, kind, a, b]);
            }
            (Val::Memory(base), Shape::Struct(_)) => {
                let count = self.cg.types().components(ty).unwrap().len() as u32;
                for index in 0..count {
                    let slot = self.cg.slot(ty, Proj::Field(index));
                    self.visit_slot(base, &slot, visitor);
                }
            }
            (Val::Memory(address), Shape::Enum { .. }) => {
                self.call_glue(Glue::Visit, ty, &[address, visitor]);
            }
            _ => {}
        }
    }

    fn visit_slot(&mut self, base: ir::Value, slot: &Slot, visitor: ir::Value) {
        if !self.cg.types().can_cycle(slot.ty) {
            return;
        }
        if slot.boxed {
            let cell = self.fb.ins().load(POINTER, flags(), base, slot.offset as i32);
            let glue = self.glue_address(Glue::Visit, slot.ty);
            let kind = self.fb.ins().iconst(types::I8, 0);
            let zero = self.fb.ins().iconst(POINTER, 0);
            self.call_rt(Rt::GcEdge, &[visitor, cell, kind, glue, zero]);
        } else {
            let address = self.offset(base, slot.offset);
            let value = self.value_at(address, slot.ty);
            self.visit(slot.ty, value, visitor);
        }
    }

    /// Structural equality (8.11): 1 when equal, 0 otherwise.
    fn equal(&mut self, ty: Ty, a: Val, b: Val) -> ir::Value {
        // A vector of `std.simd`: every lane equal by its type's `==`.
        let types = self.cg.types();
        if let TyKind::Vector(width, lane) | TyKind::Mask(width, lane) = *types.kind(types.repr(ty)) {
            let mask = matches!(types.kind(types.repr(ty)), TyKind::Mask(..));
            // In one register, or in parts of 128 bits in memory.
            let part = match self.cg.class(ty) {
                Class::Scalar(whole) => whole,
                _ => vector_type(types, lane),
            };
            let part = if mask { part.as_int() } else { part };
            let mut result = self.fb.ins().iconst(types::I8, 1);
            for index in 0..(width.bits() / part.bits()) as i32 {
                let bytes = part.bytes() as i32;
                let mut read = |value: Val| match value {
                    Val::Scalar(v) => v,
                    Val::Memory(address) => self.fb.ins().load(part, flags(), address, index * bytes),
                    Val::Zero => unreachable!("a vector has bits"),
                };
                let (x, y) = (read(a), read(b));
                let same = match part.lane_type().is_float() {
                    true => self.fb.ins().fcmp(FloatCC::Equal, x, y),
                    false => self.fb.ins().icmp(IntCC::Equal, x, y),
                };
                let every = self.fb.ins().vall_true(same);
                result = self.fb.ins().band(result, every);
            }
            return result;
        }
        // A C array: each element equal by its type's `==`, in place.
        if let (&TyKind::CArray(element, count), Val::Memory(a), Val::Memory(b)) = (types.kind(types.repr(ty)), a, b) {
            let size = self.cg.layout(element).size as i64;
            let mut result = self.fb.ins().iconst(types::I8, 1);
            for index in 0..count as i64 {
                let (x, y) = (self.fb.ins().iadd_imm_s(a, index * size), self.fb.ins().iadd_imm_s(b, index * size));
                let (x, y) = (self.value_at(x, element), self.value_at(y, element));
                let same = self.equal(element, x, y);
                result = self.fb.ins().band(result, same);
            }
            return result;
        }
        match (a, b) {
            (Val::Scalar(a), Val::Scalar(b)) => match *self.cg.types().kind(self.cg.types().repr(ty)) {
                TyKind::String => self.call_rt(Rt::StrEq, &[a, b]).unwrap(),
                TyKind::Array(Ty::BYTE) => self.call_rt(Rt::BytesEq, &[a, b]).unwrap(),
                TyKind::Array(element) | TyKind::Deque(element) => {
                    let size = self.element_size(element);
                    let eq = self.glue_address(Glue::Equal, element);
                    self.call_rt(Rt::ArrayEq, &[a, b, size, eq]).unwrap()
                }
                TyKind::Map(_, value) => {
                    let glue = self.map_glue_address(ty);
                    let value_eq = self.glue_address(Glue::Equal, value);
                    self.call_rt(Rt::MapEq, &[a, b, glue, value_eq]).unwrap()
                }
                TyKind::Set(_) => {
                    let glue = self.map_glue_address(ty);
                    let none = self.fb.ins().iconst(POINTER, 0);
                    self.call_rt(Rt::MapEq, &[a, b, glue, none]).unwrap()
                }
                // IEEE equality: NaN equals nothing (8.11).
                TyKind::Float(_) => self.fb.ins().fcmp(FloatCC::Equal, a, b),
                _ => self.fb.ins().icmp(IntCC::Equal, a, b),
            },
            (Val::Memory(a), Val::Memory(b)) => match self.cg.layout(ty).shape {
                Shape::Struct(_) => {
                    let count = self.cg.types().components(ty).unwrap().len() as u32;
                    let mut result = self.fb.ins().iconst(types::I8, 1);
                    for index in 0..count {
                        let slot = self.cg.slot(ty, Proj::Field(index));
                        let same = self.equal_slot(a, b, &slot);
                        result = self.fb.ins().band(result, same);
                    }
                    result
                }
                _ => self.call_glue(Glue::Equal, ty, &[a, b]).unwrap(),
            },
            _ => self.fb.ins().iconst(types::I8, 1),
        }
    }

    fn equal_slot(&mut self, a: ir::Value, b: ir::Value, slot: &Slot) -> ir::Value {
        let left = self.component_address(a, slot);
        let right = self.component_address(b, slot);
        if slot.boxed {
            return self.call_glue(Glue::Equal, slot.ty, &[left, right]).unwrap();
        }
        let left = self.value_at(left, slot.ty);
        let right = self.value_at(right, slot.ty);
        self.equal(slot.ty, left, right)
    }
}

/// A point's state: each local live there, how it is kept, its offset and
/// size; and the state's size.
type StateLayout = (Vec<(Local, StateKept, u32, u32)>, u32);

/// What a patch converts in place in values with identity that hold a
/// type of another shape: its conversion, by its place among the patch's,
/// the identities of the old type and of the new, the new one's size and
/// alignment, and its release and visit glue.
type LiveObject = (usize, DataId, DataId, u32, u32, Option<FuncId>, Option<FuncId>);

/// How a live build keeps a local of a point's state.
#[derive(Clone, Copy)]
enum StateKept {
    Var(Variable, ir::Type),
    Pointer(Variable),
    Slot(ir::StackSlot),
}

/// Where a MIR local lives.
#[derive(Copy, Clone)]
enum Storage {
    Zero,
    Var(Variable),
    Slot(ir::StackSlot),
    /// An aggregate owned by someone else: a parameter or the result slot.
    Pointer(Variable),
}

struct FnCodegen<'a, 'b> {
    e: Emit<'a, dyn Gen<'b> + 'a>,
    body: &'a Body,
    /// Every function, for named functions used as values.
    bodies: &'a [Body],
    blocks: Vec<ir::Block>,
    storage: Vec<Storage>,
    /// Where the statement being compiled is, for panics of the runtime.
    span: Span,
    sites: Vec<Site>,
    /// The inlined call the block being compiled comes from.
    scope: Option<u32>,
    /// In a debug build, what its probes show.
    debug: Option<DebugFrame>,
    /// In a debug build, the slot and type of each named binding held in a
    /// variable, by the variable: the binding lives there, stored where it
    /// is defined and loaded where it is read, so that a probe copies
    /// nothing and what the debugger changes there is what the code reads.
    copies: HashMap<u32, (ir::StackSlot, ir::Type)>,
    /// In a debug build, where in the table of addresses each binding that
    /// points to its value has its address, by the variable: stored where
    /// it is defined.
    pointed: HashMap<u32, (ir::StackSlot, i32)>,
    /// In a build without probes, the value label of each named variable.
    labels: HashMap<u32, u32>,
    /// What a dump finds in the function, once it is built: a variable
    /// that only ever holds a constant is found in the table instead.
    dumped: Option<Vec<DumpBinding>>,
    /// The local the statement being built assigns whole, and the named
    /// variables something else gave a value, which `fixed` cannot trust.
    assigning: Option<Local>,
    unfixed: HashSet<u32>,
    /// The static array each local was given, by its whole assignment.
    statics: HashMap<Local, DataId>,
    /// Remainder results by a non-power-of-two constant (`rem -> (dividend, |divisor|, signed)`),
    /// so `x % d == 0` / `!= 0` can lower to a multiplicative-inverse range test.
    rem_consts: HashMap<ir::Value, (ir::Value, u64, bool)>,
    /// Where an explicit panic keeps the numbers a dump shows, and which.
    keeping: Option<(ir::StackSlot, Vec<(Local, Variable)>)>,
    /// Which of those numbers each block's end finds assigned: the same
    /// for every panic of the function, so computed at the first.
    assigned: Option<Vec<u64>>,
    /// The block being built.
    block: usize,
    /// What the probe just placed answered: whether to restart the frame;
    /// the local that holds it, and the line each block a restart point
    /// leads to is on.
    probed: Option<ir::Value>,
    /// The blocks a latent site stays out of; the line of the last in the
    /// function and in each inlined call the code is in, by its scope; and
    /// what they call.
    tight_loops: Vec<bool>,
    latent_lines: LatentLines,
    latent_callee: Option<ir::FuncRef>,
    /// Whether the block has had a latent site; the bindings given a value
    /// since, by the label of the value and the place of the first site
    /// after it, where its run starts (`Stale`); and how many such labels
    /// there are.
    latent_here: bool,
    defined_here: HashMap<u32, (u32, u32)>,
    generations: u32,
    /// The block's last latent site, by its source location, and the
    /// bindings given values since; what the function's sites tell.
    latent_previous: Option<(u32, HashSet<u32>)>,
    latent: Latent,
    carrying: bool,
    carried: HashMap<usize, (String, usize)>,
    /// The site of the probe just placed, as a value and its number; that
    /// of each point with a probe; and the state of the call being made.
    site_now: Option<(ir::Value, u32)>,
    point_sites: HashMap<u32, ir::Value>,
    osr_arg: Option<ir::Value>,
    state_slot: Option<ir::StackSlot>,
    /// Where the transfer leaves the frame's parameters, a word each, which
    /// the runtime converts for a function of another identity; and where
    /// the call to the new code takes them from.
    params_slot: Option<ir::StackSlot>,
    osr_params: Option<ir::Value>,
    /// With coverage: the counters, the line counted last in the block,
    /// and the ways of branches by the block and statement they start at.
    counters: Option<ir::GlobalValue>,
    counted: Option<(u32, usize)>,
    starts: HashMap<(usize, usize), Vec<Span>>,
    ways: HashMap<(usize, usize), Vec<usize>>,
    /// Locals that only ever hold a string literal, which counts no
    /// references: retaining and releasing them does nothing; and the
    /// literal, when it is always the same.
    literal: HashMap<Local, Option<String>>,
    /// The room in the frame of each text made there (`Body.framed`).
    framed: HashMap<Local, ir::StackSlot>,
    /// The locals that hold a text in place (`StrOp::InPlace`), which a read
    /// in place does not test for a short one.
    in_place: Vec<bool>,
    /// While a statement that a check for a panic follows is built: where
    /// its panics unwind to (15.9). And whether that check follows one
    /// whose panics all jumped there, so that it asks nothing.
    unwind_to: Option<ir::Block>,
    quiet_check: bool,
    /// Whether the statement being built called compiled code with a
    /// `try_call`, and whether the block it is in returns: where a panic
    /// that unwinds the function goes to its caller's way.
    tried: bool,
    returns: bool,
    /// The function's regions, its own and its loops', by `Body.region`'s
    /// numbers, each when a statement makes a value in it or a call gives
    /// it; the region its caller gave, in a copy that takes it; and the
    /// region the call being built gives.
    regions: Vec<Option<ir::StackSlot>>,
    given: Option<ir::Value>,
    pass_region: Option<ir::Value>,
}

/// What a function of a debug build keeps for its probes (toolchain 7.6):
/// its index among the debug table's functions; each binding it shows, and
/// for one in a variable the slot it lives in (`FnCodegen::copies`); a bit
/// for each that holds a value now; their addresses, which a probe hands
/// the runtime; and the line the last probe was for, in the block.
struct DebugFrame {
    function: u32,
    /// In a live build, the word that holds the number of the function's
    /// first site, and that number: its probes count from it, so that the
    /// code of a function that did not change stays the same.
    first: Option<(DataId, usize)>,
    shown: Vec<(Local, Option<ir::StackSlot>)>,
    /// A closure's captures, after `shown`: where each is in the closure's
    /// environment, its first parameter, and whether it is boxed there.
    captured: Vec<(u32, bool)>,
    alive: ir::StackSlot,
    addresses: ir::StackSlot,
    line: Option<(String, usize)>,
    /// The first site of each block that starts a line, with the line.
    opened: Vec<(usize, usize, (String, usize))>,
    /// Whether a call of code with probes of its own ran since the last
    /// probe: the line's code after it goes on in a probe of its own.
    called: bool,
    /// The site of the last probe.
    site: usize,
}

impl<'a, 'b> FnCodegen<'a, 'b> {
    fn new(
        cg: &'a mut (dyn Gen<'b> + 'a),
        body: &'a Body,
        bodies: &'a [Body],
        func: &'a mut ir::Function,
        fbc: &'a mut FunctionBuilderContext,
    ) -> Self {
        let mut fb = FunctionBuilder::new(func, fbc);
        // Cranelift keeps a location as its distance from the first it is given,
        // and reads -1 as none: that one is the lowest, `site`'s first, and not
        // the one of a `latent_site`, which comes before its statement's.
        fb.func.params.ensure_base_srcloc(ir::SourceLoc::new(1));
        let blocks: Vec<ir::Block> = body.blocks.iter().map(|_| fb.create_block()).collect();
        // The way out of a cancel or a panic's unwinding runs once a call at
        // most: its first block goes to the function's end, out of the loops
        // it leaves, as the checks' own calls already do.
        let leaves = |statement: &Statement| {
            matches!(statement, Statement::Assign(_, rvalue, _)
                if matches!(**rvalue, Rvalue::Call(Callee::Std(StdFn::CancelReturn | StdFn::UnwindHold), _)))
        };
        for (&block, data) in blocks.iter().zip(&body.blocks) {
            if data.stmts.iter().any(leaves) {
                fb.set_cold_block(block);
            }
        }
        let mut storage = Vec::with_capacity(body.locals.len());
        // Locals that hold the address of an element they borrow.
        let lent: HashSet<Local> = body
            .blocks
            .iter()
            .flat_map(|b| &b.stmts)
            .filter_map(|s| match s {
                Statement::Lend(local, _) | Statement::LendAt(local, _) => Some(*local),
                _ => None,
            })
            .collect();
        for (index, &ty) in body.locals.iter().enumerate() {
            let local = Local(index as u32);
            let borrowed = body.params.contains(&local) || body.ret == Some(local);
            let loan =
                body.params.iter().position(|&p| p == local).is_some_and(|i| body.loans[i]) || lent.contains(&local);
            storage.push(match cg.class(ty) {
                Class::Zero => Storage::Zero,
                _ if loan => Storage::Pointer(fb.declare_var(POINTER)),
                Class::Scalar(t) => Storage::Var(fb.declare_var(t)),
                Class::Memory if borrowed => Storage::Pointer(fb.declare_var(POINTER)),
                Class::Memory => {
                    let layout = cg.layout(ty);
                    let align = layout.align.trailing_zeros() as u8;
                    let data = StackSlotData::new(StackSlotKind::ExplicitSlot, layout.size, align);
                    Storage::Slot(fb.create_sized_stack_slot(data))
                }
            });
        }
        // A build without probes says where the compiler left its named
        // values, for a dump: no code changes for it.
        let mut labels = HashMap::new();
        let mut kept = Vec::new();
        let mut dumped = None;
        let panics = body.blocks.iter().any(|block| matches!(block.terminator, Terminator::Panic { .. }));
        if cg.dumps() {
            fb.func.collect_debug_info();
            let mut described = Vec::new();
            // A slot nothing writes holds nothing, as a parameter the
            // inliner found unused: its zeros would read as a value.
            let written = crate::mir::written(body);
            let own = body.names.iter().enumerate().filter_map(|(index, name)| Some((index, name.as_ref()?, None)));
            let inlined = body.scoped.iter().map(|(local, name, scope)| (local.0 as usize, name, Some(*scope)));
            for (index, name, scope) in own.chain(inlined) {
                let place = match storage[index] {
                    Storage::Zero => continue,
                    // A register of more than 128 bits is more than a dump
                    // reads of one.
                    Storage::Var(_) if matches!(cg.class(body.locals[index]), Class::Scalar(t) if t.bytes() > 16) => {
                        continue;
                    }
                    Storage::Var(var) => {
                        labels.insert(var.as_u32(), index as u32);
                        DumpPlace::Value(index as u32)
                    }
                    Storage::Pointer(var) => {
                        labels.insert(var.as_u32(), index as u32);
                        DumpPlace::Pointer(index as u32)
                    }
                    Storage::Slot(_) if written[index].is_none() => continue,
                    Storage::Slot(slot) => DumpPlace::Slot(slot.as_u32()),
                };
                let ty = body.locals[index];
                // A number the code no longer needs is gone by the time
                // it panics: a panic the program wrote keeps it, in code
                // that only that panic runs. What the heap holds may be
                // moved by then, and only what is live is shown.
                let number = matches!(
                    cg.types().kind(ty),
                    TyKind::Int(_) | TyKind::Float(_) | TyKind::Bool | TyKind::Char | TyKind::Byte
                ) && cg.layout(ty).size <= 8;
                let keep = match (number, storage[index]) {
                    (true, Storage::Var(var)) if panics => {
                        let local = Local(index as u32);
                        let at = kept.iter().position(|&(known, _)| known == local).unwrap_or_else(|| {
                            kept.push((local, var));
                            kept.len() - 1
                        });
                        Some(at as u32)
                    }
                    _ => None,
                };
                // What a slot holds before its first line is not the
                // binding's yet.
                let from = written[index].flatten().filter(|_| matches!(storage[index], Storage::Slot(_)));
                described.push((index, (name.clone(), ty, Some(cg.glue(Glue::Show, ty)), place, keep, scope, from)));
            }
            // A record kept as its fields, where its binding was: the
            // bindings show in the order the function has them.
            for split in &body.split {
                let record = (split.name.clone(), split.ty, None, DumpPlace::Fields, None, split.scope, None);
                described.push((split.local.0 as usize, record));
            }
            described.sort_by_key(|&(index, _)| index);
            dumped = Some(described.into_iter().map(|(_, described)| described).collect());
        }
        let keeping = (!kept.is_empty()).then(|| {
            let size = (kept.len() as u32 + 1) * 8;
            (fb.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, size, 3)), kept)
        });
        let debug = cg.debug().then(|| {
            let mut shown = Vec::new();
            let mut described = Vec::new();
            for (index, name) in body.names.iter().enumerate() {
                let (Some(name), local) = (name, Local(index as u32)) else { continue };
                let copy = match storage[index] {
                    Storage::Zero => continue,
                    // A copy of a register's value: a word, or two.
                    Storage::Var(_) => {
                        let size = cg.layout(body.locals[index]).size.max(8);
                        Some(fb.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, size, 3)))
                    }
                    Storage::Slot(_) | Storage::Pointer(_) => None,
                };
                shown.push((local, copy));
                let ty = body.locals[index];
                let raw = cg.views().contains_key(&ty).then(|| cg.glue(Glue::ShowRaw, ty));
                described.push((name.clone(), ty, cg.glue(Glue::Show, ty), raw));
            }
            // What a closure captured is a binding of its body too, read
            // from its environment; but not in one that gives its captures
            // away, which may have.
            let mut captured = Vec::new();
            let env = body.params.first().map(|local| body.locals[local.0 as usize]);
            if let Some(env) = env.filter(|&env| cg.types().closure_calls(env).is_some_and(|(_, once)| !once))
                && let TyKind::Adt(id) = *cg.types().kind(env)
                && let AdtKind::Record(fields) = cg.types().adt(id).kind.clone()
            {
                for (index, field) in fields.iter().enumerate() {
                    let slot = cg.slot(env, Proj::Field(index as u32));
                    if matches!(cg.class(slot.ty), Class::Zero) {
                        continue;
                    }
                    captured.push((slot.offset, slot.boxed));
                    let raw = cg.views().contains_key(&slot.ty).then(|| cg.glue(Glue::ShowRaw, slot.ty));
                    described.push((field.name.clone(), slot.ty, cg.glue(Glue::Show, slot.ty), raw));
                }
            }
            let count = shown.len() + captured.len();
            let words = count.div_ceil(64).max(1) as u32;
            let function = cg.debug_function(body.name.clone(), body.loans.contains(&true), described);
            // Keyed by the function and which they are, so that where they
            // are in its frame goes in the debugger's table.
            let slot = |size: u32, which: u64| {
                let key = ir::StackSlotKey::new(u64::from(function) << 1 | which);
                StackSlotData::new_with_key(StackSlotKind::ExplicitSlot, size, 3, key)
            };
            let alive = fb.create_sized_stack_slot(slot(words * 8, 0));
            let addresses = fb.create_sized_stack_slot(slot((count.max(1) * 8) as u32, 1));
            let first = cg.function_sites();
            DebugFrame {
                function,
                first,
                shown,
                captured,
                alive,
                addresses,
                line: None,
                opened: Vec::new(),
                called: false,
                site: 0,
            }
        });
        let (mut copies, mut pointed) = (HashMap::new(), HashMap::new());
        if let Some(debug) = &debug {
            for (index, &(local, copy)) in debug.shown.iter().enumerate() {
                match (storage[local.0 as usize], copy, cg.class(body.locals[local.0 as usize])) {
                    (Storage::Var(var), Some(slot), Class::Scalar(ty)) => {
                        copies.insert(var.as_u32(), (slot, ty));
                    }
                    (Storage::Pointer(var), ..) => {
                        pointed.insert(var.as_u32(), (debug.addresses, index as i32 * 8));
                    }
                    _ => {}
                }
            }
        }
        FnCodegen {
            e: Emit::new(cg, fb),
            body,
            bodies,
            blocks,
            storage,
            span: Span::default(),
            sites: Vec::new(),
            scope: None,
            debug,
            copies,
            pointed,
            labels,
            dumped,
            assigning: None,
            unfixed: HashSet::new(),
            statics: HashMap::new(),
            rem_consts: HashMap::new(),
            keeping,
            assigned: None,
            block: 0,
            probed: None,
            tight_loops: crate::mir::tight_loops(&body.blocks),
            latent_lines: Vec::new(),
            latent_callee: None,
            latent_here: false,
            defined_here: HashMap::new(),
            generations: 0,
            latent_previous: None,
            latent: Latent::default(),
            carrying: false,
            carried: HashMap::new(),
            site_now: None,
            point_sites: HashMap::new(),
            osr_arg: None,
            state_slot: None,
            params_slot: None,
            osr_params: None,
            counters: None,
            counted: None,
            starts: HashMap::new(),
            ways: HashMap::new(),
            literal: literals(body),
            framed: HashMap::new(),
            in_place: in_place(body),
            unwind_to: None,
            quiet_check: false,
            tried: false,
            returns: false,
            regions: Vec::new(),
            given: None,
            pass_region: None,
        }
    }

    /// A variable has `value` from here on, which says so for a dump.
    fn define(&mut self, var: Variable, value: ir::Value) {
        self.e.fb.def_var(var, value);
        if let Some(&(slot, _)) = self.copies.get(&var.as_u32()) {
            self.e.fb.ins().stack_store(POINTER, value, slot, 0);
        }
        if let Some(&(addresses, offset)) = self.pointed.get(&var.as_u32()) {
            self.e.fb.ins().stack_store(POINTER, value, addresses, offset);
        }
        if let Some(&label) = self.labels.get(&var.as_u32()) {
            self.e.fb.set_val_label(value, ir::ValueLabel::from_u32(label));
            // This value alone, for the latent sites after it (`fresh`).
            if self.latent_here {
                let generation = GENERATIONS + self.generations;
                self.generations += 1;
                self.e.fb.set_val_label(value, ir::ValueLabel::from_u32(generation));
                let next = self.latent.sites.len() as u32;
                if let Some((before, from)) = self.defined_here.insert(label, (generation, next))
                    && from < next
                {
                    self.latent.stale.push((label, before, from, next));
                }
            }
            if let Some((_, assigned)) = &mut self.latent_previous {
                assigned.insert(label);
            }
            if self.assigning != Some(Local(label)) {
                self.unfixed.insert(label);
            }
        }
    }

    /// The value a variable holds here: in a debug build, a named binding's
    /// is in its copy, where the debugger may have changed it.
    fn var_value(&mut self, var: Variable) -> ir::Value {
        match self.copies.get(&var.as_u32()) {
            Some(&(slot, ty)) => self.e.fb.ins().stack_load(POINTER, ty, slot, 0),
            None => self.e.fb.use_var(var),
        }
    }

    /// Gives the cranelift module what a dump finds in the function, with
    /// the variables that only ever hold a constant found in the table:
    /// the code makes such a value where it is used, if at all, and keeps
    /// it nowhere.
    fn describe_dump(&mut self) {
        let Some(mut described) = self.dumped.take() else { return };
        let fixed = fixed(self.body, &self.statics);
        let written = crate::mir::written(self.body);
        for (_, ty, _, place, _, scope, from) in &mut described {
            let DumpPlace::Value(label) = *place else { continue };
            let Some(constant) = &fixed[label as usize] else { continue };
            if self.unfixed.contains(&label) {
                continue;
            }
            let size = self.e.cg.layout(*ty).size;
            if size > 8 {
                continue;
            }
            *place = match constant {
                Fixed::Array(id) => DumpPlace::Data(*id),
                Fixed::Const(Const::Str(text)) => match short_text(text.as_bytes()) {
                    Some(word) => DumpPlace::Word(word as u64),
                    None => DumpPlace::Data(self.e.cg.string(text)),
                },
                Fixed::Const(Const::Bytes(contents, _)) => DumpPlace::Data(self.e.cg.bytes(contents)),
                Fixed::Const(Const::Int(value, _)) => DumpPlace::Word(*value as u64),
                Fixed::Const(Const::Float(bits, _)) if size == 4 => {
                    DumpPlace::Word(u64::from((f64::from_bits(*bits) as f32).to_bits()))
                }
                Fixed::Const(Const::Float(bits, _)) => DumpPlace::Word(*bits),
                Fixed::Const(Const::Bool(value)) => DumpPlace::Word(u64::from(*value)),
                Fixed::Const(Const::Char(c)) => DumpPlace::Word(u64::from(*c)),
                Fixed::Const(Const::Unit) => continue,
            };
            // It holds the constant from its first line on; an inlined
            // call's from where the call starts.
            *from = written[label as usize].flatten().filter(|_| scope.is_none());
        }
        self.e.cg.dump_bindings(described);
    }

    /// Builds the function's IR; gives where its statements are, which the
    /// source locations of its instructions index.
    fn run(mut self) -> (Vec<Site>, Latent) {
        let entry = self.blocks[0];
        self.e.fb.append_block_params_for_function_params(entry);
        self.e.fb.switch_to_block(entry);
        let mut incoming = self.e.fb.block_params(entry).to_vec().into_iter();
        if let Some(ret) = self.body.ret
            && let Storage::Pointer(var) = self.storage[ret.0 as usize]
        {
            self.define(var, incoming.next().unwrap());
        }
        for (index, &param) in self.body.params.iter().enumerate() {
            match self.storage[param.0 as usize] {
                Storage::Var(var) | Storage::Pointer(var) => self.define(var, incoming.next().unwrap()),
                // A loan of a zero-sized place still has its address parameter.
                Storage::Zero if self.body.loans[index] => {
                    incoming.next();
                }
                Storage::Zero | Storage::Slot(_) => {}
            }
        }
        if self.body.copy_of.is_some() {
            self.given = Some(incoming.next().expect("the region a caller gives"));
        }
        if let Some(osr) = self.body.osr {
            let state = incoming.next().expect("the hidden parameter");
            self.write(&Place::local(osr), Val::Scalar(state));
        }
        // The regions, each empty until its first value.
        let used: Vec<u32> = self
            .body
            .region
            .iter()
            .map(|&(_, region)| region)
            .chain(self.body.region_calls.iter().filter_map(|&(_, region)| region))
            .collect();
        self.regions = vec![None; self.body.loops.len() + 1];
        for region in used {
            if self.regions[region as usize].is_none() {
                let data = StackSlotData::new(StackSlotKind::ExplicitSlot, REGION_BYTES, 3);
                let slot = self.e.fb.create_sized_stack_slot(data);
                let zero = self.e.fb.ins().iconst(types::I64, 0);
                for offset in [0, 8, 16, REGION_GROWS] {
                    self.e.fb.ins().stack_store(POINTER, zero, slot, offset);
                }
                self.regions[region as usize] = Some(slot);
            }
        }
        // In a build that counts them, the regions this call sets up.
        let set_up = self.regions.iter().flatten().count();
        if set_up > 0 && crate::driver::counting_regions() {
            let count = self.e.fb.ins().iconst(types::I64, set_up as i64);
            self.e.call_rt(Rt::RegionsSetUp, &[count]);
        }
        if let Some(debug) = &self.debug {
            let zero = self.e.fb.ins().iconst(types::I64, 0);
            let (shown, captured, alive) = (debug.shown.clone(), debug.captured.clone(), debug.alive);
            let addresses = debug.addresses;
            for word in 0..(shown.len() + captured.len()).div_ceil(64) {
                self.e.fb.ins().stack_store(POINTER, zero, alive, word as i32 * 8);
            }
            for &param in &self.body.params {
                self.mark(param, true);
            }
            // A closure's captures hold their values from its start.
            for index in shown.len()..shown.len() + captured.len() {
                let (offset, bit) = ((index / 64) as i32 * 8, 1i64 << (index % 64));
                let word = self.e.fb.ins().stack_load(POINTER, types::I64, alive, offset);
                let word = self.e.fb.ins().bor_imm_s(word, bit);
                self.e.fb.ins().stack_store(POINTER, word, alive, offset);
            }
            // Where each binding is stays where it is for the whole call,
            // but for one that points to its value, whose definitions say.
            for (index, &(local, copy)) in shown.iter().enumerate() {
                let address = match (self.storage[local.0 as usize], copy) {
                    (Storage::Var(_), Some(slot)) | (Storage::Slot(slot), _) => {
                        self.e.fb.ins().stack_addr(POINTER, slot, 0)
                    }
                    // Defined already, as the parameters and the result
                    // are above, or nothing until it is.
                    (Storage::Pointer(_), _) if self.body.params.contains(&local) || self.body.ret == Some(local) => {
                        continue;
                    }
                    _ => self.e.fb.ins().iconst(POINTER, 0),
                };
                self.e.fb.ins().stack_store(POINTER, address, addresses, index as i32 * 8);
            }
            if !captured.is_empty() {
                let env = match self.storage[self.body.params[0].0 as usize] {
                    Storage::Pointer(var) => Some(self.var_value(var)),
                    Storage::Slot(slot) => Some(self.e.fb.ins().stack_addr(POINTER, slot, 0)),
                    _ => None,
                };
                for (at, &(offset, boxed)) in captured.iter().enumerate() {
                    let address = match env {
                        Some(env) => {
                            let field = self.e.fb.ins().iadd_imm_s(env, i64::from(offset));
                            if boxed { self.e.fb.ins().load(POINTER, flags(), field, 0) } else { field }
                        }
                        None => self.e.fb.ins().iconst(POINTER, 0),
                    };
                    let index = (shown.len() + at) as i32;
                    self.e.fb.ins().stack_store(POINTER, address, addresses, index * 8);
                }
            }
        }
        // Where statements start: coverage counts them, and a debug build
        // has a probe at each, also one that computes nothing, as
        // `let ready = true`.
        if self.e.cg.coverage().is_some() || self.debug.is_some() {
            for &(block, at, span) in &self.body.starts {
                self.starts.entry((block.0 as usize, at)).or_default().push(span);
            }
        }
        if self.e.cg.coverage().is_some() {
            for (n, way) in self.body.ways.iter().enumerate() {
                self.ways.entry((way.block.0 as usize, way.at)).or_default().push(n);
            }
        }
        // A value that comes into a block is a value of its own, which says
        // whose it is: only those it reads, so no code changes for it.
        let live = (!self.labels.is_empty()).then(|| crate::mir::live_in(&self.body.blocks, self.body.locals.len()));
        // With probes or logpoint sites, the blocks that lead to each, and
        // the line each ended in, or the lines of the last sites.
        let latent = self.debug.is_none() && self.e.cg.logpoints();
        let lines = latent || self.debug.is_some();
        let mut leading = vec![Vec::new(); if lines { self.body.blocks.len() } else { 0 }];
        let reached = crate::inline::reachable(self.body);
        for (index, block) in self.body.blocks.iter().enumerate().filter(|&(index, _)| lines && reached[index]) {
            for next in crate::mir::successors(&block.terminator) {
                leading[next].push(index);
            }
        }
        let mut ended: Vec<Option<(String, usize)>> = vec![None; self.body.blocks.len()];
        let mut latent_ended: Vec<Option<LatentLines>> = vec![None; if latent { leading.len() } else { 0 }];
        for (index, block) in self.body.blocks.iter().enumerate() {
            self.scope = self.body.scope(index);
            // A generated statement at the head of this block cannot
            // inherit a line from the block emitted just before it.
            self.e.fb.set_srcloc(ir::SourceLoc::default());
            if index > 0 {
                self.e.fb.switch_to_block(self.blocks[index]);
            } else if self.e.cg.meta() {
                self.e.call_rt(Rt::MetaStep, &[]);
            }
            self.counted = None;
            self.block = index;
            self.latent_here = false;
            self.end_runs();
            self.latent_previous = None;
            // Code that only follows that of one line goes on in it, as after
            // a call that may panic: a logpoint's site there would count the
            // line twice. Code that may follow another line, or that one
            // later, as a loop's head, starts its line again.
            if latent {
                let before = |other: &usize| latent_ended[*other].as_ref();
                let first = leading[index].first().and_then(before);
                let agreed = first.filter(|&first| leading[index].iter().all(|other| before(other) == Some(first)));
                self.latent_lines = agreed.cloned().unwrap_or_default();
            }
            if index == 0 {
                self.count_call();
            } else if let Some(live) = &live {
                for local in &live[index] {
                    if let Storage::Var(var) | Storage::Pointer(var) = self.storage[local.0 as usize]
                        && let Some(&label) = self.labels.get(&var.as_u32())
                    {
                        let value = self.e.fb.use_var(var);
                        self.e.fb.set_val_label(value, ir::ValueLabel::from_u32(label));
                    }
                }
            }
            if let Some(debug) = &mut self.debug {
                debug.line = self.carried.remove(&index);
                debug.called = false;
                // The blocks of a restart point carry its line on; the one
                // the statement goes on in only takes it.
                self.carrying =
                    debug.line.is_some() && !self.body.points.iter().any(|p| p.continues.0 as usize == index);
            }
            // Nothing reaches the block, as after a call that never returns,
            // whose value its code may take: there is none. Its lines are
            // still ones a report of coverage counts.
            if !reached[index] {
                (0..=block.stmts.len()).for_each(|at| self.count_ways(index, at));
                self.terminator(&Terminator::Unreachable);
                continue;
            }
            let returns = matches!(block.terminator, Terminator::Return(_));
            let last_resume = block.stmts.iter().rposition(resumes);
            let mut quiet = false;
            // A check of the runtime that ends the block and the branch on
            // it are one, emitted after the rest (`fused_branch`).
            let fused = self.fused_check(block);
            let first = fused.as_ref().map(|fused| block.stmts.len() - fused.statements);
            let mut check_quiet = false;
            for (at, stmt) in block.stmts.iter().enumerate() {
                self.count_ways(index, at);
                if first == Some(at) {
                    check_quiet = quiet;
                    break;
                }
                // The panic goes to the caller from the last `UnwindResume`
                // of a block that returns.
                self.returns = returns && last_resume.is_none_or(|last| last <= at);
                // A statement a check for a panic follows: its panics
                // unwind to where the check goes (15.9). The check asks
                // nothing after one whose panics all went there.
                self.unwind_to = unwind_target(block, at).map(|target| self.blocks[target.0 as usize]);
                self.quiet_check = quiet;
                self.tried = false;
                quiet = self.inline_only(stmt);
                let position = (index as u32, at as u32);
                let own = |this: &mut Self, region: u32| {
                    let slot = this.regions[region as usize].expect("a region of the function");
                    this.e.fb.ins().stack_addr(POINTER, slot, 0)
                };
                let made_in = self.body.region.iter().find(|&&(at, _)| at == position).map(|&(_, region)| region);
                self.e.region = match made_in {
                    Some(region) => Some(own(&mut self, region)),
                    None if self.body.given.contains(&position) => self.given,
                    None => None,
                };
                // A text an append may grow takes the room the heap's block
                // would hold: the region says so while the statement makes
                // it (`Region.grows` of the runtime).
                let growing = self.e.region.filter(|_| self.body.growable.contains(&position));
                if let Some(region) = growing {
                    let one = self.e.fb.ins().iconst(types::I64, 1);
                    self.e.fb.ins().store(flags(), one, region, REGION_GROWS);
                    self.e.growing = true;
                }
                self.e.cg.makes(Some(position));
                self.pass_region = match self.body.region_calls.iter().find(|&&(at, _)| at == position) {
                    Some(&(_, Some(region))) => Some(own(&mut self, region)),
                    Some(&(_, None)) => self.given,
                    None => None,
                };
                if let Some(place) = crate::mir::release_place(&block.stmts, at) {
                    self.at(place);
                }
                self.statement(stmt);
                if let Some(region) = growing {
                    let zero = self.e.fb.ins().iconst(types::I64, 0);
                    self.e.fb.ins().store(flags(), zero, region, REGION_GROWS);
                }
                self.e.region = None;
                self.e.growing = false;
                self.pass_region = None;
                self.e.cg.makes(None);
                quiet |= self.tried;
            }
            self.unwind_to = None;
            for at in first.map_or(block.stmts.len(), |first| first + 1)..block.stmts.len() {
                self.count_ways(index, at);
            }
            // A turn of a loop ends here: its region is emptied for the next.
            let loops = self.body.loops.clone();
            for (k, (_, back)) in loops.iter().enumerate() {
                if let Some(slot) = self.regions[k + 1]
                    && back.contains(&(index as u32))
                {
                    self.region_call(slot, Rt::RegionReset);
                }
            }
            self.count_ways(index, block.stmts.len());
            // A jump back to an earlier block closes a loop: a step.
            let back = match &block.terminator {
                Terminator::Goto(target) => target.0 as usize <= index,
                Terminator::Branch(_, then, otherwise) => then.0 as usize <= index || otherwise.0 as usize <= index,
                _ => false,
            };
            if back && self.e.cg.meta() {
                self.e.call_rt(Rt::MetaStep, &[]);
            }
            if let Some(fused) = fused {
                self.fused_branch(fused, check_quiet);
                ended[index] = self.debug.as_ref().and_then(|debug| debug.line.clone());
                if latent {
                    latent_ended[index] = Some(self.latent_lines.clone());
                }
                continue;
            }
            match self.loop_test(index, &block.terminator) {
                // The loop's test again at its end, so that a turn takes one
                // jump instead of two.
                Some(head) => {
                    for stmt in &head.stmts {
                        self.statement(stmt);
                    }
                    self.terminator(&head.terminator);
                }
                None => self.terminator(&block.terminator),
            }
            ended[index] = self.debug.as_ref().and_then(|debug| debug.line.clone());
            if latent {
                latent_ended[index] = Some(self.latent_lines.clone());
            }
        }
        // Code that only follows code that ended in its line goes on in
        // it, as after a call that may panic, where the ways of a `??` meet
        // or a loop's step goes back to its test: its probe sees the line
        // go on, for what it changed, and stops nobody there. Which blocks
        // lead to one is known once all are built.
        for (block, site, line) in
            self.debug.as_mut().map(|debug| std::mem::take(&mut debug.opened)).unwrap_or_default()
        {
            let before = &leading[block];
            if !before.is_empty() && before.iter().all(|&other| ended[other].as_ref() == Some(&line)) {
                self.e.cg.site_goes_on(site);
            }
        }
        self.end_runs();
        self.e.fb.seal_all_blocks();
        self.describe_dump();
        let config = self.e.cg.isa().frontend_config();
        self.e.fb.finalize(config);
        (self.sites, self.latent)
    }

    /// The block ends: the last value each binding was given in it holds
    /// to its last latent site.
    fn end_runs(&mut self) {
        let to = self.latent.sites.len() as u32;
        for (label, (generation, from)) in self.defined_here.drain() {
            if from < to {
                self.latent.stale.push((label, generation, from, to));
            }
        }
    }

    // ---- places and values ---------------------------------------------------
}

/// What a local always holds, when it is a constant.
enum Fixed<'b> {
    Const(&'b Const),
    /// The static array codegen made for it.
    Array(DataId),
}

/// The constant each local holds, when every assignment gives it the same
/// one, itself or by a copy of a local that holds it: a number, a literal
/// or a static array, as an inlined call's argument can be. Not a
/// parameter's, nor what a call or a loan could change, which
/// `FnCodegen::unfixed` tells.
fn fixed<'b>(body: &'b Body, statics: &HashMap<Local, DataId>) -> Vec<Option<Fixed<'b>>> {
    let mut assigned: Vec<Vec<&Rvalue>> = vec![Vec::new(); body.locals.len()];
    let mut whole = vec![true; body.locals.len()];
    for statement in body.blocks.iter().flat_map(|block| &block.stmts) {
        match statement {
            Statement::Assign(place, rvalue, _) if place.path.is_empty() => {
                assigned[place.local.0 as usize].push(rvalue)
            }
            Statement::Assign(place, ..) => whole[place.local.0 as usize] = false,
            _ => {}
        }
    }
    for local in body.params.iter().chain(body.ret.as_ref()) {
        whole[local.0 as usize] = false;
    }
    // A copy's constant is its source's: resolved once each, a cycle of
    // copies holding none.
    let mut known: Vec<Option<Option<Fixed>>> = (0..body.locals.len()).map(|_| None).collect();
    fn resolve<'b>(
        local: usize,
        assigned: &[Vec<&'b Rvalue>],
        whole: &[bool],
        statics: &HashMap<Local, DataId>,
        known: &mut Vec<Option<Option<Fixed<'b>>>>,
    ) -> Option<Fixed<'b>> {
        if let Some(found) = &known[local] {
            return found.as_ref().map(Fixed::copied);
        }
        known[local] = Some(None);
        if !whole[local] || assigned[local].is_empty() {
            return None;
        }
        let mut found: Option<Fixed> = None;
        for rvalue in &assigned[local] {
            let this = match rvalue {
                Rvalue::Use(Operand::Const(constant)) => Fixed::Const(constant),
                Rvalue::Array(..) => Fixed::Array(*statics.get(&Local(local as u32))?),
                Rvalue::Use(Operand::Copy(from)) if from.path.is_empty() => {
                    resolve(from.local.0 as usize, assigned, whole, statics, known)?
                }
                _ => return None,
            };
            match &found {
                Some(other) if !other.same(&this) => return None,
                _ => found = Some(this),
            }
        }
        known[local] = Some(found.as_ref().map(Fixed::copied));
        found
    }
    (0..body.locals.len()).map(|local| resolve(local, &assigned, &whole, statics, &mut known)).collect()
}

impl Fixed<'_> {
    fn copied(&self) -> Self {
        match self {
            Fixed::Const(constant) => Fixed::Const(constant),
            Fixed::Array(id) => Fixed::Array(*id),
        }
    }

    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Fixed::Const(one), Fixed::Const(two)) => one == two,
            (Fixed::Array(one), Fixed::Array(two)) => one == two,
            _ => false,
        }
    }
}

/// The locals that hold a text in place: assigned only by `StrOp::InPlace`,
/// or copied from one that is, as a loop around the loop that reads it
/// moves the operation before it (`hoist`).
fn in_place(body: &Body) -> Vec<bool> {
    let mut held = vec![false; body.locals.len()];
    let assignments = || {
        body.blocks.iter().flat_map(|block| &block.stmts).filter_map(|statement| match statement {
            Statement::Assign(place, rvalue, _) => Some((place, &**rvalue)),
            _ => None,
        })
    };
    for (place, rvalue) in assignments() {
        if place.path.is_empty() && matches!(rvalue, Rvalue::StrOp(StrOp::InPlace, ..)) {
            held[place.local.0 as usize] = true;
        }
    }
    if !held.contains(&true) {
        return held;
    }
    // Copies of those, as long as every one of their assignments is.
    let mut copied = vec![false; body.locals.len()];
    for (place, rvalue) in assignments() {
        if let Rvalue::Use(Operand::Copy(from)) = rvalue
            && place.path.is_empty()
            && from.path.is_empty()
            && held[from.local.0 as usize]
        {
            copied[place.local.0 as usize] = true;
        }
    }
    let mut changed = true;
    while changed {
        changed = false;
        for (place, rvalue) in assignments() {
            let at = place.local.0 as usize;
            let keeps = place.path.is_empty()
                && match rvalue {
                    Rvalue::StrOp(StrOp::InPlace, ..) => true,
                    Rvalue::Use(Operand::Copy(from)) => {
                        from.path.is_empty() && (held[from.local.0 as usize] || copied[from.local.0 as usize])
                    }
                    _ => false,
                };
            if (held[at] || copied[at]) && !keeps {
                (held[at], copied[at], changed) = (false, false, true);
            }
        }
    }
    (0..held.len()).map(|at| held[at] || copied[at]).collect()
}

/// The locals a function assigns a string literal and nothing else, nor
/// lends to what could change them: a call, a `select`, a task or a
/// mutation; and the literal, when it is always the same.
fn literals(body: &Body) -> HashMap<Local, Option<String>> {
    let mut assigned: HashMap<Local, bool> = HashMap::new();
    let mut texts: HashMap<Local, Option<String>> = HashMap::new();
    for statement in body.blocks.iter().flat_map(|block| &block.stmts) {
        let (mut used, mut defined) = (Vec::new(), Vec::new());
        crate::mir::statement_locals(statement, &mut used, &mut defined);
        let literal = match statement {
            Statement::Assign(place, rvalue, _) if place.path.is_empty() => match &**rvalue {
                Rvalue::Use(Operand::Const(Const::Str(text))) => Some(text),
                _ => None,
            },
            _ => None,
        };
        if let (Some(text), Statement::Assign(place, ..)) = (literal, statement) {
            let same = texts.entry(place.local).or_insert_with(|| Some(text.clone()));
            if same.as_ref() != Some(text) {
                *same = None;
            }
        }
        let literal = literal.is_some();
        let lends = matches!(statement, Statement::Assign(_, rvalue, _) if matches!(**rvalue,
            Rvalue::Call(..) | Rvalue::CallIndirect(..) | Rvalue::CallOsr(..) | Rvalue::Select(..) | Rvalue::TaskOp(..)
            | Rvalue::Spawn(..) | Rvalue::Mutate(..) | Rvalue::Pointer(..)));
        for local in defined {
            *assigned.entry(local).or_insert(literal) &= literal;
        }
        if lends {
            for local in used {
                assigned.insert(local, false);
            }
        }
    }
    let params: HashSet<Local> = body.params.iter().copied().chain(body.ret).collect();
    assigned
        .into_iter()
        .filter(|&(local, literal)| literal && !params.contains(&local))
        .map(|(local, _)| (local, texts.remove(&local).flatten()))
        .collect()
}

fn int_condition(op: BinOp, signed: bool) -> IntCC {
    match (op, signed) {
        (BinOp::Eq, _) => IntCC::Equal,
        (BinOp::Ne, _) => IntCC::NotEqual,
        (BinOp::Lt, true) => IntCC::SignedLessThan,
        (BinOp::Le, true) => IntCC::SignedLessThanOrEqual,
        (BinOp::Gt, true) => IntCC::SignedGreaterThan,
        (BinOp::Ge, true) => IntCC::SignedGreaterThanOrEqual,
        (BinOp::Lt, false) => IntCC::UnsignedLessThan,
        (BinOp::Le, false) => IntCC::UnsignedLessThanOrEqual,
        (BinOp::Gt, false) => IntCC::UnsignedGreaterThan,
        (BinOp::Ge, false) => IntCC::UnsignedGreaterThanOrEqual,
        _ => unreachable!(),
    }
}

/// `NotFound` as `not found`.
fn words(name: &str) -> String {
    let mut text = String::new();
    for c in name.chars() {
        if c.is_uppercase() && !text.is_empty() {
            text.push(' ');
        }
        text.extend(c.to_lowercase());
    }
    text
}

/// Whether a statement lets a panic go on after a frame's cleanups.
fn resumes(statement: &Statement) -> bool {
    matches!(statement, Statement::Assign(_, rvalue, _)
        if matches!(**rvalue, Rvalue::Call(Callee::Std(StdFn::UnwindResume), _)))
}

/// Where the panics of the statement at `at` unwind to: the target of the
/// check that follows it, `asked = Unwinding` and a branch on it (15.9).
fn unwind_target(block: &crate::mir::BlockData, at: usize) -> Option<crate::mir::BlockId> {
    let Some(Statement::Assign(asked, rvalue, _)) = block.stmts.get(at + 1) else { return None };
    if !matches!(**rvalue, Rvalue::Unwinding(_)) || !asked.path.is_empty() || at + 2 != block.stmts.len() {
        return None;
    }
    match &block.terminator {
        Terminator::Branch(Operand::Copy(condition), then, _)
            if condition.path.is_empty() && condition.local == asked.local =>
        {
            Some(*then)
        }
        _ => None,
    }
}

/// `TONDO_COVERAGE_STD`, internal: coverage counts the lines of the
/// standard library too, to measure what of it the toolchain's tests run
/// (docs/refactor.md, 0.1).
pub(crate) fn std_counted() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("TONDO_COVERAGE_STD").is_some())
}

#[cfg(test)]
mod tests {
    /// A dump at a check that fails reads the locals its code still held from
    /// the registers `tondo_rt_keep_registers` saves, so it is called first in
    /// the check's cold block, before the panic's values are widened and
    /// staged, and directly: through the GOT it would load its address into a
    /// scratch register first. Either would overwrite a local kept in a
    /// register that the allocator gives them; whether it gives them one is
    /// its choice, and no program on main showed a wrong value at the time
    /// (picks.to's `sum` and `pick` dumped right on arm64 under Linux and
    /// macOS), so this holds the two things that make it impossible: every
    /// call is a direct `CALL26`, and the locals live at the failed check are
    /// where the bindings say at each call. A change of allocation in another
    /// session's work showed it, in a dump of a failed check on aarch64.
    #[test]
    fn aarch64_keep_registers_preserves_failed_check_locals() {
        use cranelift_object::object::{Object, ObjectSection, ObjectSymbol, RelocationTarget};
        use std::io::Read;

        let dir = std::env::temp_dir().join(format!("tondo-aarch64-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("picks.to");
        std::fs::write(
            &path,
            "fn total(values: Array[Int], picks: Array[Int]): Int {\n    var sum = 0\n    var scale = 3\n    \
             for pick in picks {\n        sum += values[pick] * scale\n        scale += 1\n    }\n    sum\n}\n\n\
             fn main() {\n    let values = [4, 8, 15, 16, 23, 42]\n    let picks = [0, 2, 5, 9, 1]\n    \
             _ = total(values, picks)\n}\n",
        )
        .unwrap();
        let target = crate::target::Target::Aarch64;
        let obj = crate::driver::for_target(target.project(), || {
            let analysis = crate::driver::analyze(&path).unwrap();
            crate::driver::compile(&analysis, false, Some(target), None)
        })
        .unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        // Parse bindings for F 0 (main with inlined total).
        let mark = crate::cores::DEFLATED.as_bytes();
        let pos = obj.windows(mark.len()).position(|w| w == mark).expect("bindings table");
        let len = u64::from_le_bytes(obj[pos - 16..pos - 8].try_into().unwrap()) as usize;
        let mut text = String::new();
        flate2::read::DeflateDecoder::new(&obj[pos + mark.len()..pos + len]).read_to_string(&mut text).unwrap();
        let mut func = usize::MAX;
        let mut current = String::new();
        let mut ranges: std::collections::HashMap<String, Vec<(u32, u32)>> = Default::default();
        for line in text.lines() {
            let fields: Vec<&str> = line.split('\t').collect();
            match fields[..] {
                ["F", index] => func = index.parse().unwrap(),
                ["B", name, ..] if func == 0 => current = name.to_string(),
                ["R", start, end, ..] if func == 0 => {
                    ranges.entry(current.clone()).or_default().push((start.parse().unwrap(), end.parse().unwrap()));
                }
                _ => {}
            }
        }
        let covers =
            |name: &str, at: u32| ranges.get(name).is_some_and(|rs| rs.iter().any(|&(s, e)| s <= at && at < e));

        // Every `tondo_rt_keep_registers` call in `tondo_f0_main` must be a
        // direct CALL26 (no GOT scratch register), and every bounds-check
        // panic site (followed by `sum` and `pick` still live) must cover them.
        let file = cranelift_object::object::File::parse(&*obj).unwrap();
        let main_sym = file.symbols().find(|s| s.name() == Ok("tondo_f0_main")).expect("tondo_f0_main");
        let text_sec = file.section_by_index(main_sym.section_index().unwrap()).unwrap();
        let main_start = main_sym.address();
        let main_end = main_start + main_sym.size();
        let mut keep_sites = Vec::new();
        for (offset, reloc) in text_sec.relocations() {
            if offset < main_start || offset >= main_end {
                continue;
            }
            if let RelocationTarget::Symbol(sym_idx) = reloc.target()
                && file.symbol_by_index(sym_idx).ok().and_then(|s| s.name().ok()) == Some("tondo_rt_keep_registers")
            {
                assert_eq!(
                    reloc.flags(),
                    cranelift_object::object::RelocationFlags::Elf {
                        r_type: cranelift_object::object::elf::RelocationType(283),
                    },
                    "keep_registers must use direct CALL26 on aarch64"
                );
                keep_sites.push((offset - main_start) as u32);
            }
        }
        assert!(keep_sites.len() >= 9, "expected bounds/overflow keep_registers sites, got {}", keep_sites.len());
        let both_covered = keep_sites.iter().filter(|&&at| covers("sum", at) && covers("pick", at)).count();
        assert!(
            both_covered >= 9,
            "expected all 9 bounds-check panic sites in main to cover both sum and pick, got {both_covered}/{}",
            keep_sites.len()
        );
    }
}
