//! Typed, name-resolved program produced by the checker.

use crate::ast::{BinOp, UnaryOp};
use crate::source::Span;
use crate::types::{CursorKind, TemplateId, Ty, Types};
use std::collections::{HashMap, HashSet};

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct FnId(pub u32);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct LocalId(pub u32);

pub struct Program {
    pub types: Types,
    pub functions: Vec<Function>,
    /// None in a library, which runs what C calls.
    pub main: Option<FnId>,
    pub traits: Vec<TraitInfo>,
    pub impls: Vec<ImplInfo>,
    /// After monomorphization: the user `Display.display` of each type whose
    /// values are displayed inside collections.
    pub display: HashMap<Ty, FnId>,
    /// After monomorphization: the records and enums without one that show
    /// their parts, each of which has it.
    pub shown_parts: HashSet<Ty>,
    /// Before monomorphization: the traits each type parameter must have, and
    /// how it is called.
    pub bounds: HashMap<Ty, Vec<(TraitId, Vec<Ty>)>>,
    pub call_bounds: HashMap<Ty, (Protocol, Ty)>,
    /// After monomorphization: the `debug.View.view` of each type a
    /// function holds that has one, which the debugger shows its values as
    /// (toolchain 7.6).
    pub views: HashMap<Ty, (FnId, Ty)>,
    /// Whether it implements `debug.View` and `views` was left empty, for a
    /// build that the debugger cannot stop.
    pub viewless: bool,
    /// The `extern fn` declarations, by `Callee::Extern` index.
    pub externs: Vec<Extern>,
    /// The `extern fn`s with a body, which C calls by their symbols.
    pub exports: Vec<Export>,
    /// What a library publishes, for its header.
    pub c_api: CApi,
    /// In a test build, the tree of suites and tests, the root first;
    /// `main` then runs the root's members.
    pub tests: Vec<TestNodeInfo>,
    /// The functions of each context (11.16), by the context's index.
    pub contexts: Vec<ContextFns>,
    /// The constant defaults of records' fields (9.2), which a live build
    /// gives a new field of a value alive.
    pub field_defaults: FieldDefaults,
    /// Before monomorphization: the functions of the standard library that
    /// nothing reaches, whose bodies were not checked (docs/speed.md, E).
    pub unchecked: HashSet<FnId>,
    /// After monomorphization: of each function whose `Vector[T]` is the
    /// widest of its code (18.11), the copy where it has 256 bits, which is
    /// the body of its version for `x86-64-v3` (rule 19 of `std.simd`).
    pub clones: HashMap<FnId, FnId>,
    /// Where the program's own code writes or reads a value by a method of
    /// `serialization`'s traits, which leaves to it what a cancel does there
    /// (`check::Checker::by_events`).
    pub by_events: HashSet<Span>,
    /// Where the files of the standard library are.
    pub library: Vec<Span>,
}

/// The default of each field of a record, by its type, or by its template
/// for a generic one, whose instances replace its parameters.
#[derive(Clone, Default)]
pub struct FieldDefaults {
    pub records: HashMap<Ty, Vec<Option<Expr>>>,
    pub templates: HashMap<TemplateId, Vec<Option<Expr>>>,
}

impl FieldDefaults {
    /// The default of the field at `index` of the record type `ty`, as it is
    /// declared.
    pub fn given(&self, types: &Types, ty: Ty, index: usize) -> Option<&Expr> {
        let defaults = match self.records.get(&ty) {
            Some(defaults) => Some(defaults),
            None => types.instance_of(ty).and_then(|(template, _)| self.templates.get(&template)),
        };
        defaults?.get(index)?.as_ref()
    }

    /// The defaults of the fields of the record type `ty`.
    pub fn of(&self, types: &mut Types, ty: Ty) -> Option<Vec<Option<Expr>>> {
        if let Some(defaults) = self.records.get(&ty) {
            return Some(defaults.clone());
        }
        let (template, args) = types.instance_of(ty)?;
        let args = args.to_vec();
        let mut defaults = self.templates.get(&template)?.clone();
        let params = types.template(template).params.clone();
        let map: HashMap<Ty, Ty> = params.into_iter().zip(args).collect();
        for default in defaults.iter_mut().flatten() {
            instantiate_constant(types, default, &map);
        }
        Some(defaults)
    }
}

/// The components of a constant; `None` for a value that is not one.
pub fn constant_parts(value: &mut Expr) -> Option<Vec<&mut Expr>> {
    use ExprKind as K;
    Some(match &mut value.kind {
        K::Int(_) | K::Float(_) | K::Char(_) | K::Bool(_) | K::Str(_) | K::Bytes(_) | K::Unit | K::FnValue(..) => {
            Vec::new()
        }
        K::Unary(_, inner)
        | K::Retype(inner)
        | K::Widen(inner)
        | K::Convert(inner)
        | K::Fixed(inner)
        | K::Erase(inner, _) => {
            vec![inner]
        }
        K::Binary(_, left, right) => vec![left, right],
        K::Aggregate(items) | K::Array(items) | K::Set(items) => items.iter_mut().collect(),
        K::Record(fields) | K::Variant(_, fields) => fields.iter_mut().map(|(_, v)| v).collect(),
        K::Map(entries) => entries.iter_mut().flat_map(|(k, v)| [k, v]).collect(),
        _ => return None,
    })
}

/// Whether a constant holds a function. Each is another instance in the
/// program compiled, which only what the program calls names.
pub fn holds_function(value: &mut Expr) -> bool {
    matches!(value.kind, ExprKind::FnValue(..) | ExprKind::Erase(..))
        || constant_parts(value).is_some_and(|parts| parts.into_iter().any(holds_function))
}

/// A constant copied into a body belongs at its use, including the
/// operations that construct its fields. Its declaration may be in
/// another file entirely.
pub fn locate_constant(value: &mut Expr, span: Span) {
    value.span = span;
    for part in constant_parts(value).unwrap_or_default() {
        locate_constant(part, span);
    }
}

/// A constant of generic types with the arguments `map` gives them.
pub fn instantiate_constant(types: &mut Types, value: &mut Expr, map: &HashMap<Ty, Ty>) {
    value.ty = types.subst(value.ty, map);
    if let ExprKind::FnValue(_, args) = &mut value.kind {
        args.iter_mut().for_each(|arg| *arg = types.subst(*arg, map));
    }
    for part in constant_parts(value).unwrap_or_default() {
        instantiate_constant(types, part, map);
    }
}

/// What the runtime calls of a context (11.16): the maker of its initial
/// value in a `Ref`, and those that show its fields marked `@log` and
/// `@label` that do not have their initial values, as names and texts
/// after each a zero character. A field whose initial value is computed
/// has zeros there, and a function of its own that computes it, once, in
/// a `Ref` of a record that holds only it.
#[derive(Clone)]
pub struct ContextFns {
    pub maker: FnId,
    pub log: Option<FnId>,
    pub label: Option<FnId>,
    /// Each computed field: its index, the function and its name,
    /// `Context.field`.
    pub computed: Vec<(u32, FnId, String)>,
}

/// The code of the panic that `testing.skip` ends a test or suite with,
/// which the runner reports as a skip.
pub const SKIP: u32 = 2000;
/// `testing.skip` in a `defer`: `P2001`.
pub const SKIP_IN_CLEANUP: u32 = 2001;
/// `testing.failNow`, a failed assertion (`P0007`) that no `recover` stops.
pub const FAIL_NOW: u32 = 2012;

/// A node of the test tree (testing 3.2).
#[derive(Clone)]
pub struct TestNodeInfo {
    /// The visible identity (`package::unit::module::suite::test`); empty
    /// for the root.
    pub id: String,
    pub parent: u32,
    pub suite: bool,
    /// A test whose body calls `testing.bench` (testing 10.4).
    pub bench: bool,
    /// A test whose body calls `testing.fuzz` (testing 10.6).
    pub fuzz: bool,
    /// A test whose body checks a model of `std.model` (testing 8.12).
    pub model: bool,
    /// A test that starts tasks, itself or through what it calls: one run
    /// of it is one order of them (testing 8.10).
    pub tasks: bool,
    pub span: Span,
    /// All of it, with its body.
    pub whole: Span,
}

/// What a library's header declares (toolchain 7): the functions it
/// publishes, and the C structs they reach, each after those it holds.
#[derive(Clone, Default)]
pub struct CApi {
    pub functions: Vec<CFunction>,
    pub structs: Vec<CStruct>,
    /// The library's name, in a build of one, whose `<name>_stop` ends
    /// its runtime (toolchain 7.7).
    pub name: Option<String>,
}

#[derive(Clone)]
pub struct CFunction {
    pub symbol: String,
    pub params: Vec<(String, CType)>,
    pub result: CType,
    /// Its `///` documentation.
    pub docs: Option<String>,
}

/// An `extern type`, as C declares it.
#[derive(Clone)]
pub struct CStruct {
    pub name: String,
    pub fields: Vec<(String, CType)>,
    pub layout: crate::types::CLayout,
    pub docs: Option<String>,
}

/// A type that crosses to C, as a header spells it: `std.ffi`'s aliases by
/// their C names, Tondo's numbers by `stdint.h`'s.
#[derive(Clone, Debug, PartialEq)]
pub enum CType {
    Named(&'static str),
    /// An `ffi.CString`: `char *`, and `const char *` where a function or
    /// a callback takes it, as it only reads it.
    Text,
    /// An `extern type`, by name.
    Struct(String),
    Pointer(Box<CType>),
    /// The address of a function: its parameters and result.
    Function(Vec<CType>, Box<CType>),
    /// A `@count(n)` field.
    Array(Box<CType>, u32),
}

/// An `extern fn` with a body: a function C calls by its symbol (16.16).
#[derive(Clone)]
pub struct Export {
    pub function: FnId,
    pub symbol: String,
    /// The function as C calls it: an `extern fn(...)` type.
    pub ty: Ty,
    /// `pub`, in the package a library builds: the library publishes it.
    pub published: bool,
}

/// An `extern fn`: a C function the program calls by its symbol.
#[derive(Clone)]
pub struct Extern {
    pub name: String,
    pub symbol: String,
    pub params: Vec<Ty>,
    pub result: Ty,
    /// Whether it ends with C's `...`; a call passes more arguments.
    pub variadic: bool,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct TraitId(pub u32);

/// The protocols a call bound names (11.8), each implying the next.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum Protocol {
    Call,
    CallMut,
    CallOnce,
}

/// What monomorphization needs to know about a trait (12.3).
pub struct TraitInfo {
    pub name: String,
    /// The default body of each method, generic over `Self`, the trait's
    /// parameters and the method's own.
    pub defaults: Vec<Option<FnId>>,
    pub param_count: usize,
    /// Each method's name.
    pub methods: Vec<String>,
    /// `Additive`, `Number` or `Integer`, which the language's numbers and a
    /// duration implement as the compiler computes them (18.10).
    pub arithmetic: bool,
}

/// An implementation of a trait for a target (12.4). Its methods are
/// generic over the binders, then their own parameters.
pub struct ImplInfo {
    /// Implemented by the compiler: an intrinsic cursor's `Iterator`.
    pub intrinsic: bool,
    /// Written by the compiler.
    pub derived: bool,
    pub trait_id: TraitId,
    pub trait_args: Vec<Ty>,
    pub target: Ty,
    pub generics: Vec<Ty>,
    pub methods: Vec<Option<FnId>>,
}

#[derive(Clone)]
pub struct Function {
    pub name: String,
    /// Type parameters; monomorphization replaces a generic function by
    /// one copy per combination of arguments it is called with.
    pub generics: Vec<Ty>,
    pub params: Vec<LocalId>,
    /// After specialization, the mode and the concrete type together
    /// say whether a parameter owns an affine value (8.10).
    pub modes: Vec<crate::ast::Mode>,
    pub locals: Vec<Local>,
    pub result: Ty,
    /// Whether the result is `T ! E` with the body, `return` and `?`
    /// working on `T`, as in a function declared fallible (9.8). Otherwise
    /// the body's value is the result, even when that is a `T ! E`.
    pub fallible: bool,
    pub body: Block,
    /// The reads of a binding that move its value away, by binding and
    /// position; lowering releases a binding's references there instead of
    /// at the end of its scope.
    pub moves: HashSet<(LocalId, Span)>,
    /// Whether it runs a test or a suite's setup, which tells the runner
    /// where an error leaves it (testing 7.6).
    pub test: bool,
    /// The features of `cpu.Feature` it needs beyond the build's level, a
    /// bit each by variant (toolchain 7.8): what its instructions of
    /// `std.cpu.x64` or `std.cpu.arm64` need, and what the functions it
    /// calls outside a guard need.
    pub needs: u32,
    /// Where it is declared: a function's name, a closure, a script's
    /// first statement; none for what the compiler makes.
    pub span: Span,
}

#[derive(Clone)]
pub struct Local {
    pub name: String,
    pub ty: Ty,
    /// A `var`.
    pub mutable: bool,
    /// A `ref`, `mut` or `var` binding of a pattern, as opposed to a
    /// parameter: it is lent what it names.
    pub lent: bool,
    /// Where it is declared, for diagnostics.
    pub span: Span,
}

#[derive(Clone)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub tail: Option<Box<Expr>>,
    pub ty: Ty,
}

#[derive(Clone)]
pub enum Stmt {
    Let(LocalId, Expr),
    /// Read a shared argument now without moving the place it observes.
    Observe(LocalId, Expr),
    /// `let pattern = value` with an irrefutable pattern.
    Destructure(Pattern, Expr),
    /// Assignment to a binding or to a path inside it.
    Assign {
        local: LocalId,
        path: Vec<PlaceStep>,
        op: Option<BinOp>,
        value: Expr,
        span: Span,
    },
    /// `values[start:end:step] = value`, or a compound form such as `+=`.
    AssignSlice {
        local: LocalId,
        path: Vec<PlaceStep>,
        bounds: [Option<Expr>; 3],
        op: Option<BinOp>,
        value: Expr,
        span: Span,
    },
    /// `defer`: `closure` holds what the cleanup uses and is stored in
    /// `local` now; `call` invokes it when the scope is left (13.7).
    Defer {
        local: LocalId,
        closure: Expr,
        call: Expr,
    },
    /// Binds `local` to the place itself, not to a copy: a binding of a
    /// `for` over a collection that borrows its elements (13.3). Reads
    /// and writes of the binding go through it.
    Lend {
        local: LocalId,
        place: Place,
        /// A reordered argument records the path now, and takes the
        /// address only at the call, after all arguments have run.
        argument: Option<Span>,
        lends: Lends,
    },
    /// Checks the bounds of a reordered argument's place, which its `Lend`
    /// recorded: a region's own bounds run in between (5.12).
    CheckLent(LocalId),
    /// `with Context { ... }`: the context `context` has `value`, a `Ref`
    /// of its record, for the rest of the block (11.16).
    ContextSet {
        context: u32,
        value: Expr,
        /// The fields it changes, which the tools show it set.
        fields: Vec<u32>,
        span: Span,
    },
    /// `with captured`: `activate` gives the task the contexts a
    /// `Contexts` captured and returns its table, which the end of the
    /// block restores (11.16).
    ContextsActivate {
        activate: Expr,
        span: Span,
    },
    /// Takes the lock of a `std.sync` value for the rest of the block:
    /// `guard` holds it and is released when the block ends, and `inner`
    /// is a loan of the state it protects (14.4.4).
    LockSync {
        guard: LocalId,
        inner: LocalId,
        handle: Expr,
        mode: LockMode,
        span: Span,
    },
    /// In `updateWhen`: gives the lock `guard` holds up until the state
    /// changes, then takes it again.
    AwaitChange(LocalId, Span),
    /// An evaluated expression whose value is dropped (`_ =` or a `Unit` statement).
    Expr(Expr),
    Return(Option<Expr>),
    /// `fail error` in a fallible function.
    Fail(Expr),
    Break,
    Continue,
    /// `for {}` when `condition` is `None`, otherwise `for condition {}`;
    /// `span` is where the `for` is written, which a loop without a
    /// condition has nothing else to tell.
    Loop {
        condition: Option<Expr>,
        body: Block,
        span: Span,
    },
    /// `for pattern in source` over an array, map or set: iterates a
    /// snapshot by value, in order (10.12).
    ForEach {
        pattern: Pattern,
        source: Expr,
        body: Block,
    },
    /// `for local in start..end` over an integer range.
    ForRange {
        local: LocalId,
        start: Expr,
        end: Expr,
        inclusive: bool,
        body: Block,
    },
}

#[derive(Clone)]
pub struct Expr {
    pub kind: ExprKind,
    pub ty: Ty,
    pub span: Span,
}

#[derive(Clone)]
pub enum ExprKind {
    Int(i128),
    Float(f64),
    Char(char),
    Bool(bool),
    Str(String),
    /// The bytes of an embedded file (standard library 14.27), an
    /// `Array[Byte]` the program's data holds.
    Bytes(std::sync::Arc<[u8]>),
    Unit,
    Local(LocalId),
    /// Tuple elements or record fields in declaration order.
    Aggregate(Vec<Expr>),
    /// A record literal: `(field index, value)` in source order, which is
    /// also the evaluation order (5.12).
    Record(Vec<(u32, Expr)>),
    /// A tuple element or record field.
    Field(Box<Expr>, u32),
    /// `base with { ... }`: updates in source order.
    With(Box<Expr>, Vec<(u32, Expr)>),
    /// Newtype construction or `.value`: same representation, new type.
    Retype(Box<Expr>),
    /// `reference.value` of a `Ref[T]` (16.10): the value it identifies,
    /// which can be read but neither moved out nor changed.
    RefValue(Box<Expr>),
    /// An enum value: the variant and its payload as `(component, value)`
    /// in source order.
    Variant(u32, Vec<(u32, Expr)>),
    /// A value as one of a union that has its type as a member (9.5). Which
    /// one is found by its type where the types are known: in a generic
    /// function the arguments change the union's order and its length.
    Widen(Box<Expr>),
    Match(Box<Expr>, Vec<Arm>),
    /// `[a, b, c]`
    Array(Vec<Expr>),
    /// `array[index]`
    Index(Box<Expr>, Box<Expr>),
    /// `array[start:end:step]`
    Slice(Box<Expr>, [Option<Box<Expr>>; 3]),
    /// An intrinsic array or deque operation; the receiver comes first.
    ArrayOp(ArrayOp, Vec<Expr>),
    /// A `mut` or `var` loan of a place, passed to a loan parameter.
    Loan(Place),
    /// The value at a place whose path adds a map's entry when it is
    /// missing, `map[key, default: value]` (10.11): as a method's `mut`
    /// receiver, or read by a compound assignment.
    PlaceValue(Place),
    /// `mut values[start:end:step]` passed to a `mut Array[T]` parameter:
    /// the callee changes the selected elements of the array in place
    /// (16.4).
    Region(Place, [Option<Box<Expr>>; 3]),
    /// A shared slice alongside an exclusive loan of the same array.
    /// It participates in disjointness checks but has no writeback.
    SharedRegion(Place, [Option<Box<Expr>>; 3]),
    /// The number of elements of any collection, or of scalars of a string.
    Length(Box<Expr>),
    /// An intrinsic string operation; the string comes first.
    StrOp(StrOp, Vec<Expr>),
    /// `read`, `write` or `offset` of a `Pointer[T]`, the pointer first
    /// (16.12); casts and addresses are `Retype`s.
    Pointer(PointerOp, Vec<Expr>),
    /// A method that changes a collection on a `var` place; the arguments
    /// follow in order.
    Mutate(Mutation, Place, Vec<Expr>),
    /// `[key: value, ...]`
    Map(Vec<(Expr, Expr)>),
    /// `Set[a, b]`
    Set(Vec<Expr>),
    /// A map or set query; the collection comes first.
    MapOp(MapOp, Vec<Expr>),
    /// `value?` on an option or result; the type is the payload's.
    Try(Box<Expr>),
    /// A numeric conversion (18.6). Its type is the target, or
    /// `Target ! NumericConversionError` when it can fail.
    Convert(Box<Expr>),
    /// A call with the type arguments of a generic callee (empty otherwise).
    Call(Callee, Vec<Ty>, Vec<Expr>),
    /// A named function used as a `fn(...)` value, with its type arguments.
    FnValue(FnId, Vec<Ty>),
    /// An `extern fn` used as a value: its address, an `extern fn(...)`.
    ExternFn(u32),
    /// The size in bytes, or with the flag the alignment, of values of a
    /// type in memory (`std.ffi`).
    Layout(Ty, bool),
    /// `lanes()` of a `Vector[T]` or a `Mask[T]`, a constant once
    /// monomorphization gives it the width of the code it is in (18.11).
    Lanes(Ty),
    /// Boxes a value of the type for a `reflect.Value`, takes one out of a
    /// box, or tells whether a box holds one (`std.internal.reflect`).
    Reflect(ReflectOp, Ty, Vec<Expr>),
    /// An `Array[T]` as a C array `T[n]` of its type, which panics unless
    /// the lengths agree, or a C array as an `Array[T]`.
    Fixed(Box<Expr>),
    /// A call through a value: a `fn(...)`, a closure, or a type parameter
    /// bound by `Call`, `CallMut` or `CallOnce`. Monomorphization turns a
    /// call of a closure into a direct call of its body.
    CallValue(Box<Expr>, Vec<Expr>),
    /// A closure made into a `fn(...)` value; the `FnId` is its body.
    Erase(Box<Expr>, FnId),
    /// A named function, or a closure without captures, as an
    /// `extern fn(...)` that C calls; the `FnId` is what it runs.
    Callback(Box<Expr>, FnId),
    /// `spawn call(...)`: starts a task running a `fn()` value that makes
    /// the call; its type is `Join[T]` (11.11).
    Spawn(Box<Expr>),
    /// An operation of a `Join` or a `Group`; the receiver comes first,
    /// as the loan of its place for `add` and `next`.
    TaskOp(TaskOp, Vec<Expr>),
    /// The value of the context of this index where the code runs (11.16),
    /// which the task holds in a `Ref` of the type given.
    ContextRead(u32, Ty),
    /// `select` (11.14): the arms' operations, all evaluated in order
    /// before waiting, and the `else` arm.
    Select(Vec<SelectArm>, Option<Box<Expr>>),
    /// `Iterator.next` of the intrinsic cursor at the place: the next entry,
    /// key or value of its map or set, or `none`.
    CursorNext(Place, CursorKind),
    Unary(UnaryOp, Box<Expr>),
    /// Arithmetic, bitwise and comparison operators; `and`/`or` short-circuit.
    Binary(BinOp, Box<Expr>, Box<Expr>),
    If(Box<Expr>, Block, Option<Box<Expr>>),
    Block(Block),
    /// A call's argument preparation. Only this prefix may be split
    /// from its invocation by defer and spawn.
    Arguments(Block),
    /// Code expanded from a template. The span names the template
    /// itself and the expression's span says where it was expanded.
    Template(Block, Span),
    Interpolate(Vec<Segment>),
    /// `panic(message)`, or a panic with another code: `testing.failNow`
    /// fails as an assertion (`P0007`) and `testing.skip` with `SKIP`.
    Panic(Box<Expr>, u32),
    /// `recover { ... }` (15.9): the block's value as `ok`, or the panic
    /// that stopped it as `err`, which the expression reads.
    Recover(Block, Box<Expr>),
    /// `within limit { ... }` (11.17): the limit, a binding's value; the
    /// block, whose value the result holds; and the result's error when the
    /// deadline passes first. With no error, the limit is a limit of tasks,
    /// the runtime's object, and the result the block's own value.
    Within(Box<Expr>, Block, Option<Box<Expr>>),
    /// The members of the suite (or of the root of the test tree) whose
    /// setup is done: each node with the closure, erased to a `fn()`, that
    /// runs it (testing 7.3).
    TestMembers(Vec<(u32, Expr)>),
    /// `assert(condition, parts...)`; `source` is the condition's text,
    /// and `detail` what a failure adds to the message, evaluated then.
    Assert {
        condition: Box<Expr>,
        parts: Vec<Expr>,
        source: String,
        detail: Option<Box<Expr>>,
    },
    Error,
}

/// A binding and a path of fields and indices inside it.
#[derive(Clone)]
pub struct Place {
    pub local: LocalId,
    pub path: Vec<PlaceStep>,
}

impl Place {
    /// The place a value expression reads, if it reads one.
    pub fn of(value: Expr) -> Option<Place> {
        let mut steps = Vec::new();
        let mut current = value;
        let local = loop {
            match current.kind {
                ExprKind::Local(local) => break local,
                ExprKind::Field(base, index) => {
                    steps.push(PlaceStep::Field(index));
                    current = *base;
                }
                ExprKind::Retype(base) => current = *base,
                ExprKind::Index(base, index) => {
                    steps.push(PlaceStep::Index(*index));
                    current = *base;
                }
                ExprKind::PlaceValue(place) => {
                    steps.extend(place.path.into_iter().rev());
                    break place.local;
                }
                _ => return None,
            }
        };
        steps.reverse();
        Some(Place { local, path: steps })
    }

    /// Whether the two places are of different origins: a binding, and the
    /// fields before the first index or key, as those that hold what a
    /// closure captures. Two elements of one collection are of one origin,
    /// whichever fields of theirs the places go on to.
    pub fn apart(&self, other: &Place) -> bool {
        self.local != other.local
            || self
                .path
                .iter()
                .zip(&other.path)
                .map_while(|steps| match steps {
                    (PlaceStep::Field(a), PlaceStep::Field(b)) => Some(a != b),
                    _ => None,
                })
                .any(|apart| apart)
    }
}

/// What a `Lend` gives of its place.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Lends {
    /// The place itself.
    Place,
    /// A `mut` region of the array there.
    Region,
    /// Nothing that the call may change: a `ref` region of it.
    Shared,
}

#[derive(Clone)]
pub enum PlaceStep {
    Field(u32),
    Index(Expr),
    /// The value of a map's entry, put there with `default` first when the
    /// map has no `key` (10.11).
    Entry {
        key: Box<Expr>,
        default: Box<Expr>,
    },
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ArrayOp {
    /// `Array[T]()` or `Deque[T]()`
    New,
    /// `Array.withCapacity[T](capacity)`
    WithCapacity,
    Get,
    /// The checked `slice(start, end)` method.
    SliceChecked,
    Concat,
    Repeat,
    /// `value in array`; the value comes first.
    Contains,
    /// The elements as text with a separator between them: `joined` of
    /// `std.internal.text`, which `Array.join` is.
    Join,
    /// Whether the runtime puts the elements in order: those whose equal
    /// values cannot be told apart, as integers and strings, which it sorts
    /// without keeping equal ones as they were. `nativeOrder` of
    /// `std.internal.text`.
    NativeOrder,
    /// The elements in order, which the runtime sorts: `sortedNatively`.
    SortedNatively,
}

impl ArrayOp {
    /// Whether it makes a new array, whose elements are those of the arrays
    /// it is given, in the region the analysis chose for it, which codegen
    /// passes after its arguments, or on the heap when it passes null.
    pub fn makes_in_region(self) -> bool {
        matches!(
            self,
            ArrayOp::WithCapacity | ArrayOp::SliceChecked | ArrayOp::Concat | ArrayOp::Repeat | ArrayOp::SortedNatively
        )
    }
}

/// How `LockSync` takes a lock.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum LockMode {
    Shared,
    Exclusive,
    /// Exclusive if it is free; otherwise the guard holds nothing.
    Try,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TaskOp {
    /// `job.wait()`
    Wait,
    /// `Group[T]()`
    GroupNew,
    /// `group.add(job)`
    GroupAdd,
    /// `group.next()`: `T?`
    GroupNext,
    /// `group.length()`
    GroupLength,
    /// `group.wait()`, `Array[T]`, or `group.waitOrCancel()`,
    /// `Array[R] ! E` when `T` is `R ! E`: which one, its type says.
    GroupWait,
    /// Used by `GroupWait`: waits for every task, or, when its second
    /// operand is true, for the first that fails, and gives its index or -1.
    GroupSettle,
    /// Used by `GroupWait`: the result at an index, or the first one not
    /// taken when it is -1, as `T?`.
    GroupTake,
    /// `channel[T]()` or `channel[T](capacity)`: `(Sender[T], Receiver[T])`.
    Channel,
    /// `sender.send(value)`
    Send,
    /// `receiver.receive()`: `T?`
    Receive,
    /// `sender.close()`
    Close,
    /// `sender.copy()`
    CopySender,
    /// `isClosed()` of a sender or a receiver.
    IsClosed,
    /// `sender.isAbandoned()`: whether no receiver of its channel is left.
    Abandoned,
    /// `receiver.receive(timeout: delay)`: `T?`
    ReceiveTimeout,
    /// `job.wait(timeout: delay)`: `T?`, cancelling the task when it is late.
    WaitTimeout,
    /// `job.cancel()`
    Cancel,
    /// `job.detach()`
    Detach,
    /// `group.cancel()`
    GroupCancel,
    /// A new `std.sync` value holding its state; the state comes first.
    SyncNew,
    /// `Ref(value)` (16.10): a new identity holding the value.
    RefNew,
    /// `WeakRef(reference)`
    WeakNew,
    /// `weak.get()`: `Ref[T]?`
    WeakGet,
    /// `std.internal.channel`'s `offer(sender, value)`, which waits for
    /// room, and `tryOffer`, which does not: 0 when sent, 1 when full, 2
    /// once closed; a value not sent is dropped. For `std.executor`.
    Offer,
    TryOffer,
    /// Used by `LockSync`: takes the lock and gives the guard.
    Lock(LockMode),
    /// Used by `AwaitChange`: gives the guard back once the state changed.
    SyncAwait,
    /// Whether a guard holds its lock, after `LockMode::Try`.
    GuardHeld,
    /// `sync.Semaphore(permits)`
    SemaphoreNew,
    /// `semaphore.acquire()`
    Acquire,
    /// `semaphore.tryAcquire()`: `Permit?`
    TryAcquire,
    /// `permit.release()`, which only consumes the permit.
    PermitRelease,
    /// `std.internal.tasks`'s `keep(permit)`: where the running task unwinds
    /// from a panic, the permit goes back once it has ended, and not as it lets
    /// go of it. For `std.executor`.
    PermitKeep,
    /// `sync.Barrier(parties)`
    BarrierNew,
    /// `barrier.wait()`
    BarrierWait,
    /// An operation of a shared collection; the collection comes first.
    Shared(SharedOp),
    /// An operation of a `sync.Atomic` of an integer, `Bool`, `Char` or
    /// `Byte`, done with atomic instructions.
    Atomic(AtomicOp),
    /// A value of zeros, which releases nothing: the place an exchange
    /// writes what it saw.
    Zeroed,
    /// Whether a value of a type with a null address in its zeros
    /// (`Types::null_in_zeros`) is those zeros, as a reload's conversions
    /// ask.
    IsZeroed,
    /// Whether the record of a context that a reload converts has only zeros
    /// for a field, by its number in the program's tables, which is computed
    /// or not.
    ContextUnread(u32, bool),
}

/// The operations of the shared collections (standard library 14.4.4.2).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SharedOp {
    /// By key or index: `V?` or `T?`.
    Get,
    Contains,
    /// Map: `V?`, the replaced value. Set: whether the key was present.
    Insert,
    /// Map: `V?`. Set: whether the key was present.
    Remove,
    /// `compareExchange`: the collection, the key or index, the expected
    /// and desired values, and the loan of the place for the value seen;
    /// gives a code (see the runtime).
    Exchange,
    Push,
    /// `pop` of a stack, `popFront` of a queue.
    Pop,
    /// `set(index, value)` of a shared array: the replaced value, or `none`
    /// outside it.
    Set,
    Length,
    Snapshot,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AtomicOp {
    Load,
    Store,
    Swap,
    /// `compareExchange(expected, desired)`: the value seen.
    Exchange,
    Add,
}

impl TaskOp {
    /// Whether the operation takes its operand at `index` rather than
    /// reading it: a consumed handle or a value moved into it.
    pub fn takes(self, index: usize) -> bool {
        match self {
            TaskOp::Wait
            | TaskOp::WaitTimeout
            | TaskOp::Cancel
            | TaskOp::Detach
            | TaskOp::GroupCancel
            | TaskOp::SyncNew
            | TaskOp::RefNew
            | TaskOp::PermitRelease => index == 0,
            TaskOp::GroupWait | TaskOp::Channel => true,
            op => op.moves_in(index),
        }
    }

    /// Whether the operation takes over its operand at `index`, which the
    /// caller retains for it when it is not a temporary.
    pub fn moves_in(self, index: usize) -> bool {
        match self {
            TaskOp::GroupAdd | TaskOp::Send | TaskOp::Offer | TaskOp::TryOffer | TaskOp::Shared(SharedOp::Push) => {
                index == 1
            }
            TaskOp::SyncNew | TaskOp::RefNew => index == 0,
            TaskOp::Shared(SharedOp::Insert) => index >= 1,
            TaskOp::Shared(SharedOp::Set) => index == 2,
            TaskOp::Shared(SharedOp::Exchange) => index == 3,
            _ => false,
        }
    }

    /// Whether the operation waits and ends at once when the task is
    /// cancelled, after which compiled code unwinds (11.15).
    pub fn waits(self) -> bool {
        matches!(
            self,
            TaskOp::Wait
                | TaskOp::WaitTimeout
                | TaskOp::GroupNext
                | TaskOp::GroupSettle
                | TaskOp::Send
                | TaskOp::Offer
                | TaskOp::Receive
                | TaskOp::ReceiveTimeout
                | TaskOp::Lock(LockMode::Shared | LockMode::Exclusive)
                | TaskOp::SyncAwait
                | TaskOp::Acquire
                | TaskOp::BarrierWait
        )
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum StrOp {
    /// `text[index]`: a `Char`, panicking outside the string.
    At,
    /// `text.get(index)`: `Char?`
    Get,
    ByteLength,
    /// `text.byteAt(offset)`: the `Byte` at a byte offset, panicking with
    /// `P0001` outside the text.
    ByteAt,
    /// The same at an offset `prove` showed is within the text: read
    /// without the check.
    ByteWithin,
    Contains,
    StartsWith,
    EndsWith,
    /// `find(needle)`: `Int?`
    Find,
    Replace,
    LowerAscii,
    UpperAscii,
    /// The checked `slice(start, end)`: `String ! text.TextError`
    SliceChecked,
    /// `String.fromChars(chars)`, wrapped in `ok` by the checker.
    FromChars,
    /// The text a function returns, copied, letting go of the one copied:
    /// what returns a part of a value the function made, so that the value
    /// stays in its region (`regions::copied_out`).
    CopyOut,
    /// The scalar at a byte offset; used by iteration.
    Decode,
    /// The byte offset after the scalar at a byte offset; used by iteration.
    Next,
    /// The same text, with its bytes where a read in place finds them: a
    /// short one in a header the frame keeps (`hoist`), so that a loop that
    /// reads it does not ask each turn which it is.
    InPlace,
    /// `text.bytes()`: its UTF-8 bytes.
    Bytes,
    /// `String.fromBytes(bytes)` as `String?`: `none` when not UTF-8.
    FromBytes,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MapOp {
    /// `Map[K, V]()` or `Set[K]()`
    New,
    /// `map[key]` and `map.get(key)`: `V?`
    Get,
    /// `key in map`, `value in set` and `contains`; the collection comes first.
    Contains,
    /// The position of the entry of a key, in the order of insertion, or
    /// `-1`: what `map[key, default: value]` finds.
    Position,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Mutation {
    /// `push(value)` on an array or deque.
    Push,
    /// `pushFront(value)` on a deque.
    PushFront,
    /// `pop()` on an array or deque: the last element, `T?`.
    Pop,
    /// `popFront()` on a deque: the first element, `T?`.
    PopFront,
    /// `insert(at, value)` on an array.
    InsertAt,
    /// `removeAt(at)` on an array: `T?`.
    RemoveAt,
    /// `clear()` on any collection.
    Clear,
    /// Map: `V?` with the replaced value. Set: `true` when newly added.
    Insert,
    /// `map[key] = value`: an `Insert`, which the MIR has for it, whose map
    /// is checked after the key and the value, as the place of any assignment.
    Put,
    /// Map: `V?` with the removed value. Set: `true` when it was present.
    Remove,
    /// Room for as many more elements of an array, before a loop that
    /// pushes them (`reserve.rs`): a hint, which no source writes.
    Reserve,
    /// `x = []` on an array that a push may fill again (`reserve.rs`): the
    /// array emptied where it is, keeping its room up to a bound, when
    /// nothing else holds it, and otherwise `[]`. No source writes it.
    Empty,
}

impl Mutation {
    /// Which arguments move into the collection.
    pub fn moves(self, count: usize) -> Vec<bool> {
        match self {
            Mutation::Push | Mutation::PushFront | Mutation::Insert | Mutation::Put => vec![true; count],
            Mutation::InsertAt => vec![false, true],
            _ => vec![false; count],
        }
    }
}

/// An arm of `select`: the body runs, with the pattern bound to the
/// operation's result, when the operation is the one that completes.
#[derive(Clone)]
pub struct SelectArm {
    pub operation: Expr,
    pub pattern: Option<Pattern>,
    pub body: Expr,
}

#[derive(Clone)]
pub struct Arm {
    pub pattern: Pattern,
    pub guard: Option<Expr>,
    pub body: Expr,
}

#[derive(Clone)]
pub struct Pattern {
    pub kind: PatKind,
    pub ty: Ty,
    pub span: Span,
}

impl Pattern {
    /// Whether some binding of the pattern is as `asked`.
    pub fn binds(&self, asked: &dyn Fn(LocalId) -> bool) -> bool {
        match &self.kind {
            PatKind::Binding(local) => asked(*local),
            PatKind::Fields(items) | PatKind::Variant(_, items) => items.iter().any(|item| item.binds(asked)),
            PatKind::Array { items, rest } => {
                items.iter().any(|item| item.binds(asked)) || matches!(rest, Some(Some(local)) if asked(*local))
            }
            PatKind::Newtype(inner) | PatKind::Member(inner) => inner.binds(asked),
            PatKind::Wildcard | PatKind::Literal(_) | PatKind::Or(_) => false,
        }
    }
}

#[derive(Clone)]
pub enum PatKind {
    Wildcard,
    /// The alternatives of a `match` arm, which bind nothing.
    Or(Vec<Pattern>),
    Binding(LocalId),
    Literal(Literal),
    /// Tuple elements or record fields, one pattern per component.
    Fields(Vec<Pattern>),
    /// An enum variant with one pattern per payload component.
    Variant(u32, Vec<Pattern>),
    /// `Newtype(pattern)`: the same value seen as the newtype's value.
    Newtype(Box<Pattern>),
    /// `Member(pattern)`: the member of a union that has the inner pattern's
    /// type (9.6), or the members, when a type argument is a union.
    Member(Box<Pattern>),
    /// `[a, b]` matches arrays of exactly that length; with `rest` it
    /// matches longer ones too, binding the remainder when named.
    Array {
        items: Vec<Pattern>,
        rest: Option<Option<LocalId>>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Literal {
    Int(i128),
    /// The bits of an `f64` (an `f32` literal is stored exactly as `f64`).
    Float(u64),
    Char(char),
    Bool(bool),
    Str(String),
    Unit,
}

#[derive(Clone)]
pub enum Segment {
    Text(String),
    Value(Expr),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Callee {
    Fn(FnId),
    Std(StdFn),
    /// A trait method, by trait and index; its type arguments are `Self`,
    /// the trait's parameters and the method's own. Monomorphization
    /// replaces it with the implementation for the concrete `Self`.
    Trait(TraitId, u32),
    /// An `extern fn`, by its index in `Program::externs`. Arguments after
    /// its parameters go to C's `...`.
    Extern(u32),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum StdFn {
    ConsolePrint,
    ConsolePrintln,
    ConsoleFlush,
    ConsoleEprint,
    ConsoleEprintln,
    ConsoleReadLine,
    /// `console.stdout()`, `stderr()` or `stdin()`: 0, 1 or 2.
    ConsoleStream(u8),
    /// `console.setOutput`, `setError` or `setInput`: 0, 1 or 2.
    ConsoleSet(u8),
    /// An operation of `std.io` (standard library 10.3).
    Io(IoFn),
    /// An operation of `std.env` (14.3.6).
    Env(EnvFn),
    /// An operation of `std.process` (19.2).
    Process(ProcessFn),
    /// A function of an internal standard module, by its index in `NATIVES`.
    Native(u16),
    /// `cpu.has(feature)` (toolchain 7.8): what the runtime found at the
    /// start, when the build's level does not say.
    CpuHas,
    /// A function of `std.cpu.x64` or `std.cpu.arm64`: one instruction
    /// (standard library 14.47).
    Cpu(crate::instructions::Instruction),
    /// A named operation of a number (18.9).
    Number(crate::numbers::NumOp),
    /// An operation of `std.simd` (standard library 14.46).
    Simd(crate::simd::SimdOp),
    /// `time.sleep(delay)`: waits without blocking the thread (14.3.3).
    TimeSleep,
    /// `tasks.checkpoint()`: a point where the task stops if it was
    /// cancelled or a deadline of its passed, as at a wait (11.15).
    Checkpoint,
    /// Where a function of the library is about to end: a cancelled task stops
    /// as it comes back from that function if a cancel ended a wait of its. It
    /// does nothing and has no check, but for the one after the function's call.
    CutCheckpoint,
    /// `time.now()`, `unixTime()`, `utcNow()` and `utc(sinceEpoch)` (14.3).
    TimeNow,
    TimeUnix,
    TimeUtcNow,
    TimeUtc,
    /// An operation of `std.fs` (standard library 10.5).
    Fs(FsFn),
    /// An operation of `std.path` (10.4).
    Path(PathFn),
    /// `testing.log(message)` and `testing.tags(values)` (testing 11.2).
    TestLog,
    TestTags,
    /// Tells the runner where an error leaves a test or a setup.
    TestWhere,
    /// A panic with the code, whose message is the argument, where the
    /// code unwinds when the call returns (15.9).
    PanicUnwind(u32),
    /// The task the next `spawn` starts is detached (11.11).
    SpawnDetached,
    /// A `within` block starts with its limit, ends, and asks whether what
    /// unwinds to it is its deadline (11.17).
    WithinEnter,
    WithinLeave,
    WithinCatch,
    /// A `within tasks.limit(n)` block starts with its limit and ends
    /// (11.17).
    LimitEnter,
    LimitLeave,
    /// The `Ref` of a context's value where the code runs; a new value of
    /// it, which gives what to restore; and that restored (11.16).
    /// Which fields a `with` changes is a bit each for the first 64, and the
    /// numbers of the others, which it takes after the value.
    ContextGet(u32),
    ContextSet(u32, u64),
    ContextRestore,
    /// The `Ref` of a context's value that holds a field whose initial
    /// value is computed: the task's, if a `with` set the field, or the
    /// one the first read computes (11.16).
    ContextField(u32, u32),
    /// A `recover` block starts, ends as code does (true when a task of it
    /// ended with a panic), ends another way, and stops the panic that
    /// unwinds to it; and then, whether a cancel goes on from there, as nobody
    /// reads the panic (15.9).
    RecoverEnter,
    RecoverEnd,
    RecoverLeave,
    RecoverCatch,
    RecoverUnread,
    /// The cleanups of a frame a panic unwinds start and end (15.9).
    UnwindHold,
    UnwindResume,
    /// In a live build, whether a panic waits for the code to change and its
    /// statement starts again (toolchain 7.10).
    PanicHeld,
    /// A `defer` ran; a function a cancellation unwinds returns (11.15).
    DeferEnd,
    CancelReturn,
    /// In a live build, the `defer`s of what starts again ran.
    DefersRan,
    /// `testing.attach(name, mediaType, data)` and
    /// `testing.snapshot(name, actual)` (testing 9.7).
    TestAttach,
    TestSnapshot,
    /// The virtual clock of `testing.withVirtualTime` (testing 7.9): its
    /// start and end, and `VirtualTime.settle` and `advance`.
    ClockBegin,
    ClockEnd,
    ClockSettle,
    ClockAdvance,
    /// The loop of `testing.bench(name, body)` (testing 10.4): its start,
    /// how many runs come next, and its end; and `testing.keep(value)`.
    BenchStart,
    BenchNext,
    BenchEnd,
    Keep,
    /// `testing.allocations(body)`: counting the task's allocations starts,
    /// and how many it made since.
    AllocationsStart,
    AllocationsSince,
}

/// What `std.internal.reflect` does with a value of a type it is given:
/// boxes it, or takes it out of a box, or tells whether a box holds one.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ReflectOp {
    Box,
    Unbox,
    Is,
    /// The type's name, as reflection shows it.
    Name,
    /// The type's identity, as an `Int`.
    Identity,
    /// The capabilities the compiler demonstrates of the type, as bits:
    /// 1 `Copy`, 2 `Equatable`, 4 `Key`, 8 `Send`, 16 `Share`.
    Capabilities,
    /// A value of any type as text, as the report of an error that ends
    /// `main` shows it: its `Display`, a string, `Type.Variant`, or the
    /// type's name.
    Describe,
    /// The last value; or, when the types given cannot call one of the
    /// functions named by the others, nothing, with the arm it guards or the
    /// element of an array it is. Only before monomorphization, as the next
    /// two.
    Callable,
    /// The last value, or nothing, as `Callable`, the other way round: what
    /// tells of a part or a method that is left out.
    Uncallable,
    /// The first value as its `Display` shows it, or the second when the
    /// types given do not have what the `impl` asks.
    Displayed,
    /// The first value, a call of a trait's method, or the second when the
    /// type given does not implement the trait. Only before monomorphization.
    Implemented,
    /// Whether two values are equal by the language's `==`, or `none` when
    /// their type is not `Equatable`. Only before monomorphization, as the
    /// next three.
    Same,
    /// The `reflect.Unseen` of a value: what it holds that its reflection
    /// does not give.
    Unseen,
    /// A value as a `reflect.Value`: with its type's `Reflect` if it has one,
    /// and as it is if not.
    Part,
    /// The rules that a value a `reflect.Value` carries as it is breaks, by
    /// what is derived for a generic type given one that has no `Reflect`.
    Broken,
}

/// The raw operations of a `Pointer[T]` that touch memory or move it.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PointerOp {
    Read,
    Write,
    Offset,
    /// A read that takes the value, leaving the memory without it
    /// (`std.internal.memory`).
    Take,
}

/// The operations of `std.process`; those of a plan or a process take it
/// first.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum ProcessFn {
    Command,
    Shell,
    Exit,
    /// `left | right`
    Pipe,
    /// A setting of a plan, numbered as the runtime's
    /// `tondo_rt_process_configure` takes it.
    Configure(u8),
    Run,
    Status,
    Output,
    Check,
    /// `text()` and `lines()` of a `Command` or a `Pipeline`: what `check()`
    /// captured, as text.
    ReadText,
    ReadLines,
    Start,
    Text,
    /// `stdin()`, `stdout()` or `stderr()` of a process: 0, 1 or 2.
    Stream(u8),
    Id,
    Wait,
    Cancel,
    /// `Process.output()` and `check()`.
    Collect(bool),
    Detach,
    /// `process.signals(...)` and `Process.signal(signal)` (19.2).
    Signals,
    Signal,
    /// `Command.exec()`: the program becomes the command's.
    Exec,
}

/// The operations of `std.env`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum EnvFn {
    Args,
    Get,
    Vars,
    Set,
    SetAll,
    Remove,
    CurrentDirectory,
    SetCurrentDirectory,
    SyncNative,
    Hostname,
    /// `env.invokedAs()`: the program's `argv[0]`, as given.
    InvokedAs,
    ProcessId,
    Executable,
}

/// The operations of `std.io`; those of a stream or buffer take it first.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum IoFn {
    Write,
    WriteLine,
    WriteBytes,
    Flush,
    Close,
    ReadLine,
    Read,
    ReadText,
    ReadBytes,
    /// `io.reader(text)`
    Reader,
    /// `io.discard()`
    Discard,
    /// `io.Buffer()`
    BufferNew,
    BufferWriter,
    BufferReader,
    BufferText,
    BufferBytes,
    BufferLength,
    BufferClear,
}

impl IoFn {
    /// Whether it returns `T ! IoError` from a status (see the runtime's
    /// `io`), rather than its value.
    pub fn fails(self) -> bool {
        matches!(
            self,
            IoFn::Write
                | IoFn::WriteLine
                | IoFn::WriteBytes
                | IoFn::Flush
                | IoFn::Close
                | IoFn::ReadLine
                | IoFn::Read
                | IoFn::ReadText
                | IoFn::ReadBytes
                | IoFn::BufferText
        )
    }
}

/// The operations of `std.fs`; those of `File` take it first.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum FsFn {
    ReadText,
    ReadBytes,
    WriteText,
    WriteBytes,
    AppendText,
    Exists,
    List,
    CreateDirectory,
    Rename,
    Copy,
    Remove,
    Open,
    ReadLine,
    Read,
    ReadRest,
    Write,
    WriteBytesTo,
    Flush,
    Close,
    /// `lock(shared)` and `tryLock(shared)`: the file's lock, released
    /// when it closes.
    Lock,
    TryLock,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PathFn {
    Join,
    Parent,
    FileName,
    Extension,
    IsAbsolute,
}

/// Where a cancelled task stops at a call (11.15).
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stops {
    /// The call waits for nothing that a cancel ends.
    Never,
    /// The call only gives something out, as a print or a write: the task
    /// stops only where the call had to wait and the cancel ended that wait.
    WhenCut,
    /// The call brings something or takes a turn, as a read, a receive or a
    /// lock: a task cancelled before does not make it, though it had nothing to
    /// wait for, as the runtime asks first. What one that ended gave stays with
    /// the task, which goes on to its next wait or call of these.
    AtEachCall,
}

impl StdFn {
    /// Where a cancelled task stops at a call of it (11.15). A
    /// print waits only in a stream of the program's own, which it put in the
    /// console's place: `lower::Waits` asks of it in no other program.
    pub fn stops(self) -> Stops {
        match self {
            StdFn::Native(index) => NATIVES[index as usize].stops(),
            StdFn::TimeSleep
            | StdFn::Checkpoint
            | StdFn::ContextField(..)
            | StdFn::ClockSettle
            | StdFn::ClockAdvance
            | StdFn::ConsoleReadLine
            | StdFn::Io(IoFn::ReadLine | IoFn::Read | IoFn::ReadText | IoFn::ReadBytes)
            | StdFn::Process(
                ProcessFn::Status
                | ProcessFn::Run
                | ProcessFn::Output
                | ProcessFn::Check
                | ProcessFn::ReadText
                | ProcessFn::ReadLines
                | ProcessFn::Wait
                | ProcessFn::Cancel
                | ProcessFn::Collect(_)
                | ProcessFn::Exec,
            ) => Stops::AtEachCall,
            StdFn::Io(IoFn::Write | IoFn::WriteLine | IoFn::WriteBytes | IoFn::Flush | IoFn::Close) => Stops::WhenCut,
            StdFn::CutCheckpoint => Stops::WhenCut,
            _ if self.prints() => Stops::WhenCut,
            _ => Stops::Never,
        }
    }

    /// Whether a cancel or a deadline may end a wait of it.
    pub fn may_wait(self) -> bool {
        match self {
            StdFn::Native(index) => NATIVES[index as usize].may_wait(),
            _ => self.stops() != Stops::Never,
        }
    }

    /// Whether it writes to the console's output or its error.
    pub fn prints(self) -> bool {
        matches!(
            self,
            StdFn::ConsolePrint
                | StdFn::ConsolePrintln
                | StdFn::ConsoleEprint
                | StdFn::ConsoleEprintln
                | StdFn::ConsoleFlush
        )
    }

    /// Whether it makes the text or the array it gives, and the texts of
    /// an array of texts, in the region the analysis chose for it, which codegen passes after its
    /// arguments, or on the heap when it passes null, as the natives of
    /// `MAKING_IN_REGION` do: what it gives holds none of what it is given.
    pub fn makes_in_region(self) -> bool {
        matches!(
            self,
            StdFn::Env(
                EnvFn::Get
                    | EnvFn::Args
                    | EnvFn::CurrentDirectory
                    | EnvFn::Hostname
                    | EnvFn::InvokedAs
                    | EnvFn::Executable
            ) | StdFn::Fs(
                FsFn::ReadText
                    | FsFn::List
                    | FsFn::ReadLine
                    | FsFn::ReadRest
                    | FsFn::ReadBytes
                    | FsFn::Read
                    | FsFn::Open
            ) | StdFn::Io(
                IoFn::ReadLine
                    | IoFn::ReadText
                    | IoFn::BufferText
                    | IoFn::Read
                    | IoFn::ReadBytes
                    | IoFn::BufferBytes
                    | IoFn::Reader
                    | IoFn::Discard
                    | IoFn::BufferNew
                    | IoFn::BufferReader
            ) | StdFn::Process(ProcessFn::Text | ProcessFn::ReadText | ProcessFn::ReadLines)
                | StdFn::Path(PathFn::Parent | PathFn::FileName | PathFn::Extension | PathFn::Join)
                | StdFn::ConsoleReadLine
        )
    }

    /// How each argument is passed: the methods of a `File` change it
    /// through a `var` loan, except `close`, which takes it.
    pub fn modes(self) -> Vec<crate::ast::Mode> {
        use crate::ast::Mode;
        match self {
            StdFn::Fs(
                FsFn::ReadLine | FsFn::Read | FsFn::ReadRest | FsFn::Write | FsFn::WriteBytesTo | FsFn::Flush,
            ) => vec![Mode::Var, Mode::Value],
            // They observe the process; the others take it.
            StdFn::Process(ProcessFn::Stream(_) | ProcessFn::Id) => vec![Mode::Ref],
            StdFn::Process(ProcessFn::Signal) => vec![Mode::Ref, Mode::Value],
            // A value of one owner is lent to the runtime, which keeps none.
            StdFn::Native(index) => NATIVES[index as usize]
                .params
                .iter()
                .map(|param| if *param == NativeTy::Owned { Mode::Ref } else { Mode::Value })
                .collect(),
            _ => Vec::new(),
        }
    }
}

/// A type a native function of an internal standard module takes or gives:
/// a scalar, a string or a handle.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum NativeTy {
    Int,
    Float,
    Bool,
    String,
    Unit,
    JsonReader,
    JsonWriter,
    /// A stream of `std.io`.
    IoReader,
    IoWriter,
    /// `Pointer[Byte]`
    BytePointer,
    /// `Array[Byte]`
    Bytes,
    /// `Array[Int]`
    Ints,
    /// `Array[Float]` and `Array[Float32]`.
    Floats,
    Floats32,
    /// The runtime's compiled regular expression (`std.internal.regex`).
    Regex,
    /// The box of a `reflect.Value` (`std.internal.reflect`).
    ReflectBox,
    /// `Array[String]`
    Strings,
    Char,
    /// A value of the runtime (`std.internal.http`).
    Object,
    /// A value of the runtime with one owner (`std.os.unix`'s descriptors).
    Owned,
    /// A channel the runtime sends to, given as a result: its values are of
    /// the type the call is expected to give, which the runtime writes.
    Receiver,
    /// A plan of `std.process`.
    Command,
    Pipeline,
}

/// What a call does with what other tasks may share, for the orders of a test
/// (testing 8.10): the numbers of `tondo_rt_shares`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Touches {
    Changes = 0,
    Reads = 1,
    Stream = 2,
    /// The console, by the number of its stream.
    Console = 3,
    ConsoleSet = 4,
}

/// What the function `symbol` of the runtime does with what other tasks may
/// share, that its own code does not tell the orders of a test (testing 8.10)
/// as it does of a lock, a channel or a collection of `std.sync`: a build of
/// tests tells it before the call. With it, the number of the argument, or of
/// the console's stream. The test `each_function_says_what_tasks_share_in_it`
/// holds every function of the runtime to an answer.
pub fn touches(symbol: &str) -> Option<(Touches, usize)> {
    /// Formats written or read a piece at a time, and what makes one of them.
    const PIECES: [&str; 5] = ["cbor_", "msgpack_", "pb_", "toml_", "yaml_"];
    const MAKING: [&str; 4] = ["_parse", "_reader", "_stream_writer", "_writer"];
    let name = symbol.strip_prefix("tondo_rt_")?;
    let first = match name {
        // It takes a reference, so whether another's is the last to go is a
        // matter of which came first.
        "weak_get" => Touches::Changes,
        // Two that add come to the same.
        "metric_add" => Touches::Reads,
        "io_buffer_bytes" | "io_buffer_length" | "io_buffer_reader" | "io_buffer_text" => Touches::Reads,
        "counter_next" | "hasher_finish" | "hasher_update" | "io_buffer_clear" | "metric_set" | "metric_value" => {
            Touches::Changes
        }
        "io_close" | "io_flush" | "io_given" | "io_keep" | "io_read" | "io_read_bytes" | "io_read_line"
        | "io_read_text" | "io_write" | "io_write_bytes" | "io_write_line" => Touches::Stream,
        "console_flush" | "console_print" | "console_println" | "console_stream" | "console_terminal" => {
            return Some((Touches::Console, 0));
        }
        "console_eprint" | "console_eprintln" => return Some((Touches::Console, 1)),
        "console_set" => return Some((Touches::ConsoleSet, 0)),
        "json_finish" | "json_writer_error" | "json_writer_error_kind" => Touches::Changes,
        _ if name.starts_with("json_write_") => Touches::Changes,
        // An outline is read, once made.
        _ if name.starts_with("yaml_outline") || MAKING.iter().any(|end| name.ends_with(end)) => return None,
        _ if PIECES.iter().any(|format| name.starts_with(format)) => Touches::Changes,
        _ => return None,
    };
    Some((first, 0))
}

/// A function of an internal module: `std.internal.json`, the runtime's
/// JSON tokenizer and emitter that `std.json` is written on, or
/// `std.internal.memory`, raw memory for tests of `unsafe` code.
pub struct Native {
    /// The internal module: `json` or `memory`.
    pub module: &'static str,
    pub name: &'static str,
    /// The handle whose method it is, or `None` for a module function.
    pub receiver: Option<NativeTy>,
    pub params: &'static [NativeTy],
    pub result: NativeTy,
    pub symbol: &'static str,
}

impl Native {
    /// Whether it makes what it gives in a region, given after its
    /// parameters (`MAKING_IN_REGION`).
    pub fn makes_in_region(&self) -> bool {
        MAKING_IN_REGION.contains(&self.symbol)
    }

    /// Where a cancelled task stops at a call of it (11.15). A
    /// deadline ends the waits of both lists, and what the native gives then
    /// is let go of on the way of the unwinding.
    pub fn stops(&self) -> Stops {
        if STOP_AT_EACH_CALL.contains(&self.symbol) {
            Stops::AtEachCall
        } else if STOP_WHEN_CUT.contains(&self.symbol) || self.symbol == ENDS_ITS_TASK {
            Stops::WhenCut
        } else {
            Stops::Never
        }
    }

    /// Whether a cancel or a deadline may end a wait of it, after which what
    /// it gives is let go of.
    pub fn may_wait(&self) -> bool {
        self.stops() != Stops::Never || STOP_IN_STD.contains(&self.symbol)
    }

    /// Whether it reaches outside the program, where the orders of a test
    /// cannot tell what tasks share (testing 8.10): what it finds there is not
    /// the program's to know. Its profiles and counters are of the process.
    pub fn outside(&self) -> bool {
        matches!(self.module, "env" | "fs" | "grpc" | "http" | "library" | "net" | "process" | "sql")
            || ["tondo_rt_profile_", "tondo_rt_metrics"].iter().any(|name| self.symbol.starts_with(name))
    }

    /// Whether what it gives is kept for good, as the texts of the HTTP
    /// versions are, which no region needs to take (`GIVING_KEPT`).
    pub fn gives_kept(&self) -> bool {
        GIVING_KEPT.contains(&self.symbol)
    }
}

/// The natives that bring something or take a turn, and may wait for it: a
/// cancelled task does not make the call, ready or not (`Stops::AtEachCall`),
/// which each asks first (`tasks::refused` in the runtime). The machine code of the runtime says which natives
/// reach a wait that a cancel ends, or code of the program, which may hold
/// one, and holds this list, `STOP_WHEN_CUT` and `STOP_IN_STD` both ways
/// (`thread_locals::tests::the_functions_a_cancel_ends_are_those_named`). A
/// native that only waits for a thread of the host is in neither: no cancel
/// ends that wait.
pub const STOP_AT_EACH_CALL: &[&str] = &[
    "tondo_rt_files_watch_next",
    "tondo_rt_grpc_ended",
    "tondo_rt_grpc_next",
    "tondo_rt_grpc_read_frame",
    "tondo_rt_grpc_signal_wait",
    "tondo_rt_grpc_take",
    "tondo_rt_http_accept",
    "tondo_rt_http_accept_websocket",
    "tondo_rt_http_body_passed",
    "tondo_rt_http_connection_next",
    "tondo_rt_http_form_file",
    "tondo_rt_http_form_next",
    "tondo_rt_http_listen",
    "tondo_rt_http_read_all",
    "tondo_rt_http_request_read",
    "tondo_rt_http_save_body",
    "tondo_rt_http_save_body_below",
    "tondo_rt_http_save_given",
    "tondo_rt_http_save_given_below",
    "tondo_rt_http_send",
    "tondo_rt_http_upload_read",
    "tondo_rt_http_upload_save",
    "tondo_rt_http_upload_save_below",
    "tondo_rt_http_ws_connect",
    "tondo_rt_http_ws_receive",
    "tondo_rt_net_accept",
    "tondo_rt_net_bind",
    "tondo_rt_net_connect",
    "tondo_rt_net_connect_unix",
    "tondo_rt_net_listen",
    "tondo_rt_net_read",
    "tondo_rt_net_read_all",
    "tondo_rt_net_read_line",
    "tondo_rt_net_receive",
    "tondo_rt_net_resolve",
    "tondo_rt_net_start_tls",
    "tondo_rt_sqlite_more",
    "tondo_rt_sqlite_rows",
    "tondo_rt_sqlite_run",
    "tondo_rt_terminal_key",
    "tondo_rt_terminal_redraws",
];

/// The natives that only give something out, or take a path, which seldom waits: a
/// cancelled task goes on after them, but for one that had to wait and whose wait the
/// cancel ended (`Stops::WhenCut`).
pub const STOP_WHEN_CUT: &[&str] = &[
    "tondo_rt_context_logged",
    "tondo_rt_grpc_send",
    "tondo_rt_http_listen_unix",
    "tondo_rt_http_respond_below",
    "tondo_rt_http_respond_file",
    "tondo_rt_http_ws_close",
    "tondo_rt_http_ws_send",
    "tondo_rt_net_bind_unix",
    "tondo_rt_net_close",
    "tondo_rt_net_listen_unix",
    "tondo_rt_net_send_to",
    "tondo_rt_net_send_to_path",
    "tondo_rt_net_write",
    "tondo_rt_net_write_bytes",
    "tondo_rt_panic_report",
    "tondo_rt_terminal_release",
    "tondo_rt_terminal_take",
];

/// The native that ends its task itself, as one whose wait a cancel cut, though it
/// waits for nothing: what the task needs next was left out of the end of the
/// program.
const ENDS_ITS_TASK: &str = "tondo_rt_tasks_needs_detached";

/// The natives that open a reader or a writer of a format over a stream. In a
/// program that calls none, what reads or writes by events waits for nothing
/// (`lower::Waits`).
pub const FORMATS_OVER_STREAMS: &[&str] =
    &["tondo_rt_json_stream_reader", "tondo_rt_json_stream_writer", "tondo_rt_msgpack_stream_writer"];

/// The natives of JSON and MessagePack, which are the same over a text or an
/// array, which wait for nothing, and over a stream: compiled code looks for no
/// cancel after each, which made what writes a value to memory twice as long.
/// One whose wait was cut fails its reader or its writer, which reads and
/// writes nothing more, and the library asks where a call of the program's ends
/// (`json.encodeTo`, `finish`, `flush` and the writers' own methods, by
/// `StdFn::CutCheckpoint`), and not in those of `Sink`, by which values are
/// written: after those the program's own code asks (`Program::by_events`). An
/// event that the program itself asks for is a read when its reader
/// is over a stream, and the runtime, which knows, stops a cancelled task there
/// (`json::Reader::stops`). Those that make a reader or a writer may let go of a
/// stream, whose close waits.
pub const STOP_IN_STD: &[&str] = &[
    "tondo_rt_json_fail",
    "tondo_rt_json_field",
    "tondo_rt_json_finish",
    "tondo_rt_json_integer",
    "tondo_rt_json_next",
    "tondo_rt_json_next_event",
    "tondo_rt_json_raw",
    "tondo_rt_json_reader",
    "tondo_rt_json_several",
    "tondo_rt_json_skip",
    "tondo_rt_json_stream_reader",
    "tondo_rt_json_text",
    "tondo_rt_json_where",
    "tondo_rt_json_write_bracket",
    "tondo_rt_json_write_float",
    "tondo_rt_json_write_int",
    "tondo_rt_json_write_key",
    "tondo_rt_json_write_number",
    "tondo_rt_json_write_raw",
    "tondo_rt_json_write_string",
    "tondo_rt_json_write_word",
    "tondo_rt_json_writer_error",
    "tondo_rt_json_writer_error_kind",
    "tondo_rt_msgpack_flush",
    "tondo_rt_msgpack_stream_writer",
    "tondo_rt_msgpack_write_bool",
    "tondo_rt_msgpack_write_bytes",
    "tondo_rt_msgpack_write_datetime",
    "tondo_rt_msgpack_write_float",
    "tondo_rt_msgpack_write_header",
    "tondo_rt_msgpack_write_int",
    "tondo_rt_msgpack_write_null",
    "tondo_rt_msgpack_write_number",
    "tondo_rt_msgpack_write_text",
];

/// The natives that give a text the runtime keeps for good, the same each
/// time, and allocate nothing: what they give holds none of what they are
/// given, and goes nowhere when a region does.
pub const GIVING_KEPT: &[&str] = &["tondo_rt_http_request_version", "tondo_rt_http_version"];

/// The natives that make what they give, a new text, an array of new
/// texts or an object of the runtime, in the region the analysis chose for
/// it, which codegen passes after their parameters, or on the heap when it
/// passes null: what they give holds none of what they are given, but an
/// object, which may hold the objects it was given (`regions.rs`).
pub const MAKING_IN_REGION: &[&str] = &[
    "tondo_rt_base64_decode",
    "tondo_rt_base64_encode",
    "tondo_rt_caught_code",
    "tondo_rt_caught_key",
    "tondo_rt_caught_location",
    "tondo_rt_caught_message",
    "tondo_rt_caught_stack",
    "tondo_rt_caught_text",
    "tondo_rt_cbor_bytes",
    "tondo_rt_cbor_failure",
    "tondo_rt_cbor_finish",
    "tondo_rt_cbor_parse",
    "tondo_rt_cbor_text",
    "tondo_rt_cbor_where",
    "tondo_rt_cbor_writer",
    "tondo_rt_context_logged",
    "tondo_rt_crypto_generate",
    "tondo_rt_crypto_hash_password",
    "tondo_rt_crypto_hkdf",
    "tondo_rt_crypto_open",
    "tondo_rt_crypto_pbkdf2",
    "tondo_rt_crypto_public",
    "tondo_rt_crypto_seal",
    "tondo_rt_crypto_sign",
    "tondo_rt_csv_fields",
    "tondo_rt_deflate",
    "tondo_rt_diagnostics_stack",
    "tondo_rt_entropy",
    "tondo_rt_env_cpu",
    "tondo_rt_env_system",
    "tondo_rt_env_target",
    "tondo_rt_env_user",
    "tondo_rt_files_bytes",
    "tondo_rt_files_numbers",
    "tondo_rt_files_texts",
    "tondo_rt_files_watch_next",
    "tondo_rt_fuzz_input",
    "tondo_rt_grpc_channel_error",
    "tondo_rt_grpc_detail",
    "tondo_rt_grpc_ended",
    "tondo_rt_grpc_frame",
    "tondo_rt_grpc_frame_error",
    "tondo_rt_grpc_headers",
    "tondo_rt_grpc_message",
    "tondo_rt_grpc_trailers",
    "tondo_rt_gzip",
    "tondo_rt_hash_digest",
    "tondo_rt_hasher",
    "tondo_rt_hasher_finish",
    "tondo_rt_hex_decode",
    "tondo_rt_hex_encode",
    "tondo_rt_html_escape",
    "tondo_rt_html_unescape",
    "tondo_rt_http_failure",
    "tondo_rt_http_final_url",
    "tondo_rt_http_form_file",
    "tondo_rt_http_header",
    "tondo_rt_http_headers",
    "tondo_rt_http_media_type",
    "tondo_rt_http_read_all",
    "tondo_rt_http_reason",
    "tondo_rt_http_request_authority",
    "tondo_rt_http_request_certificate",
    "tondo_rt_http_request_header",
    "tondo_rt_http_request_headers",
    "tondo_rt_http_request_method",
    "tondo_rt_http_request_path",
    "tondo_rt_http_request_query",
    "tondo_rt_http_request_read",
    "tondo_rt_http_request_remote",
    "tondo_rt_http_respond_below",
    "tondo_rt_http_respond_file",
    "tondo_rt_http_server_address",
    "tondo_rt_http_trailers_list",
    "tondo_rt_http_upload_head",
    "tondo_rt_http_upload_read",
    "tondo_rt_http_windows_1252",
    "tondo_rt_http_ws_close",
    "tondo_rt_http_ws_data",
    "tondo_rt_http_ws_send",
    "tondo_rt_http_ws_text",
    "tondo_rt_image_adjust",
    "tondo_rt_image_blank",
    "tondo_rt_image_blur",
    "tondo_rt_image_change",
    "tondo_rt_image_colors",
    "tondo_rt_image_encode",
    "tondo_rt_image_exif",
    "tondo_rt_image_failure",
    "tondo_rt_image_from_pixels",
    "tondo_rt_image_info",
    "tondo_rt_image_overlay",
    "tondo_rt_image_pixels",
    "tondo_rt_image_read",
    "tondo_rt_image_size",
    "tondo_rt_image_tone",
    "tondo_rt_inflate",
    "tondo_rt_json_finish",
    "tondo_rt_json_raw",
    "tondo_rt_json_text",
    "tondo_rt_json_where",
    "tondo_rt_json_writer_error",
    "tondo_rt_library_close",
    "tondo_rt_library_failure",
    "tondo_rt_library_file_name",
    "tondo_rt_library_path",
    "tondo_rt_limit_ceiling",
    "tondo_rt_limit_counted",
    "tondo_rt_limit_deeper",
    "tondo_rt_limit_passed",
    "tondo_rt_math_cycled_f32",
    "tondo_rt_math_cycled_f64",
    "tondo_rt_memory_bytes",
    "tondo_rt_memory_from_c_chars",
    "tondo_rt_memory_from_c_string",
    "tondo_rt_meta_bytes",
    "tondo_rt_meta_request",
    "tondo_rt_metrics",
    "tondo_rt_msgpack_bytes",
    "tondo_rt_msgpack_failure",
    "tondo_rt_msgpack_finish",
    "tondo_rt_msgpack_flush",
    "tondo_rt_msgpack_parse",
    "tondo_rt_msgpack_text",
    "tondo_rt_msgpack_where",
    "tondo_rt_msgpack_writer",
    "tondo_rt_net_address_ip",
    "tondo_rt_net_address_path",
    "tondo_rt_net_canonical_ip",
    "tondo_rt_net_datagram",
    "tondo_rt_net_detail",
    "tondo_rt_net_ip",
    "tondo_rt_net_names",
    "tondo_rt_net_network",
    "tondo_rt_net_read",
    "tondo_rt_net_read_all",
    "tondo_rt_net_read_line",
    "tondo_rt_os_error_text",
    "tondo_rt_panic_name",
    "tondo_rt_path_key",
    "tondo_rt_path_steps",
    "tondo_rt_pb_error",
    "tondo_rt_pb_finish",
    "tondo_rt_pb_raw",
    "tondo_rt_pb_read_bytes",
    "tondo_rt_pb_read_text",
    "tondo_rt_pb_reader",
    "tondo_rt_pb_writer",
    "tondo_rt_process_which",
    "tondo_rt_profile_folded",
    "tondo_rt_profile_kind",
    "tondo_rt_profile_pprof",
    "tondo_rt_random_bytes",
    "tondo_rt_reflect_name",
    "tondo_rt_reflect_quote",
    "tondo_rt_regex_capture_name",
    "tondo_rt_regex_compile",
    "tondo_rt_regex_escape",
    "tondo_rt_regex_find",
    "tondo_rt_regex_pattern",
    "tondo_rt_regex_replace",
    "tondo_rt_regex_slice",
    "tondo_rt_sqlite_failure",
    "tondo_rt_sqlite_more",
    "tondo_rt_sqlite_rows",
    "tondo_rt_sqlite_run",
    "tondo_rt_template_parse",
    "tondo_rt_terminal_size",
    "tondo_rt_text_between",
    "tondo_rt_text_collator",
    "tondo_rt_text_currency_symbol",
    "tondo_rt_text_fixed",
    "tondo_rt_text_float",
    "tondo_rt_text_int",
    "tondo_rt_text_lines",
    "tondo_rt_text_lower",
    "tondo_rt_text_normalize",
    "tondo_rt_text_number_symbols",
    "tondo_rt_text_plural_rules",
    "tondo_rt_text_repeat",
    "tondo_rt_text_split",
    "tondo_rt_text_trim",
    "tondo_rt_text_upper",
    "tondo_rt_text_words",
    "tondo_rt_time_names",
    "tondo_rt_tls_certificates",
    "tondo_rt_tls_certificates_set",
    "tondo_rt_toml_failure",
    "tondo_rt_toml_finish",
    "tondo_rt_toml_parse",
    "tondo_rt_toml_text",
    "tondo_rt_toml_where",
    "tondo_rt_toml_writer",
    "tondo_rt_unpack",
    "tondo_rt_unpacked",
    "tondo_rt_url_decode",
    "tondo_rt_url_encode",
    "tondo_rt_yaml_finish",
    "tondo_rt_yaml_outline",
    "tondo_rt_yaml_outline_error",
    "tondo_rt_yaml_outline_numbers",
    "tondo_rt_yaml_outline_paths",
    "tondo_rt_yaml_outline_properties",
    "tondo_rt_yaml_parse",
    "tondo_rt_yaml_tag",
    "tondo_rt_yaml_text",
    "tondo_rt_yaml_where",
    "tondo_rt_yaml_writer",
    "tondo_rt_zone_abbreviation",
    "tondo_rt_zone_local",
    "tondo_rt_zstd",
];

/// The natives the processor does in one instruction, which codegen writes
/// in place of a call (`codegen/calls.rs`): a loop that calls only these
/// calls nothing.
pub const IN_ONE_INSTRUCTION: [&str; 8] = [
    "tondo_rt_char_code",
    "tondo_rt_char_ascii",
    "tondo_rt_math_sqrt",
    "tondo_rt_math_floor",
    "tondo_rt_math_ceil",
    "tondo_rt_math_trunc",
    "tondo_rt_math_round",
    "tondo_rt_model_recording",
];

/// The natives codegen reads in place but for a case that calls: a text's
/// character, read in place when it is ASCII (`codegen/calls.rs`). A loop
/// that calls only these and those of `IN_ONE_INSTRUCTION` calls nothing on
/// its way, and has no places for logpoints, which cost a loop over a
/// text's characters a fifth of its time.
pub const IN_PLACE: [&str; 2] = ["tondo_rt_text_scalar_at", "tondo_rt_text_byte_at"];

pub const NATIVES: &[Native] = {
    use NativeTy::*;
    const fn f(name: &'static str, params: &'static [NativeTy], result: NativeTy, symbol: &'static str) -> Native {
        Native { module: "json", name, receiver: None, params, result, symbol }
    }
    const fn memory(name: &'static str, params: &'static [NativeTy], result: NativeTy, symbol: &'static str) -> Native {
        Native { module: "memory", name, receiver: None, params, result, symbol }
    }
    const fn model(name: &'static str, params: &'static [NativeTy], result: NativeTy, symbol: &'static str) -> Native {
        Native { module: "model", name, receiver: None, params, result, symbol }
    }
    const fn regex(name: &'static str, params: &'static [NativeTy], result: NativeTy, symbol: &'static str) -> Native {
        Native { module: "regex", name, receiver: None, params, result, symbol }
    }
    const fn reflect(
        name: &'static str,
        params: &'static [NativeTy],
        result: NativeTy,
        symbol: &'static str,
    ) -> Native {
        Native { module: "reflect", name, receiver: None, params, result, symbol }
    }
    const fn text(name: &'static str, params: &'static [NativeTy], result: NativeTy, symbol: &'static str) -> Native {
        Native { module: "text", name, receiver: None, params, result, symbol }
    }
    const fn math(name: &'static str, params: &'static [NativeTy], result: NativeTy, symbol: &'static str) -> Native {
        Native { module: "math", name, receiver: None, params, result, symbol }
    }
    const fn meta(name: &'static str, params: &'static [NativeTy], result: NativeTy, symbol: &'static str) -> Native {
        Native { module: "meta", name, receiver: None, params, result, symbol }
    }
    const fn http(name: &'static str, params: &'static [NativeTy], result: NativeTy, symbol: &'static str) -> Native {
        Native { module: "http", name, receiver: None, params, result, symbol }
    }
    const fn codec(name: &'static str, params: &'static [NativeTy], result: NativeTy, symbol: &'static str) -> Native {
        Native { module: "codec", name, receiver: None, params, result, symbol }
    }
    const fn toml(name: &'static str, params: &'static [NativeTy], result: NativeTy, symbol: &'static str) -> Native {
        Native { module: "toml", name, receiver: None, params, result, symbol }
    }
    const fn yaml(name: &'static str, params: &'static [NativeTy], result: NativeTy, symbol: &'static str) -> Native {
        Native { module: "yaml", name, receiver: None, params, result, symbol }
    }
    const fn msgpack(
        name: &'static str,
        params: &'static [NativeTy],
        result: NativeTy,
        symbol: &'static str,
    ) -> Native {
        Native { module: "msgpack", name, receiver: None, params, result, symbol }
    }
    const fn protobuf(
        name: &'static str,
        params: &'static [NativeTy],
        result: NativeTy,
        symbol: &'static str,
    ) -> Native {
        Native { module: "protobuf", name, receiver: None, params, result, symbol }
    }
    const fn grpc(name: &'static str, params: &'static [NativeTy], result: NativeTy, symbol: &'static str) -> Native {
        Native { module: "grpc", name, receiver: None, params, result, symbol }
    }
    const fn cbor(name: &'static str, params: &'static [NativeTy], result: NativeTy, symbol: &'static str) -> Native {
        Native { module: "cbor", name, receiver: None, params, result, symbol }
    }
    const fn time(name: &'static str, params: &'static [NativeTy], result: NativeTy, symbol: &'static str) -> Native {
        Native { module: "time", name, receiver: None, params, result, symbol }
    }
    const fn fs(name: &'static str, params: &'static [NativeTy], result: NativeTy, symbol: &'static str) -> Native {
        Native { module: "fs", name, receiver: None, params, result, symbol }
    }
    const fn net(name: &'static str, params: &'static [NativeTy], result: NativeTy, symbol: &'static str) -> Native {
        Native { module: "net", name, receiver: None, params, result, symbol }
    }
    const fn sql(name: &'static str, params: &'static [NativeTy], result: NativeTy, symbol: &'static str) -> Native {
        Native { module: "sql", name, receiver: None, params, result, symbol }
    }
    const fn image(name: &'static str, params: &'static [NativeTy], result: NativeTy, symbol: &'static str) -> Native {
        Native { module: "image", name, receiver: None, params, result, symbol }
    }
    const fn library(
        name: &'static str,
        params: &'static [NativeTy],
        result: NativeTy,
        symbol: &'static str,
    ) -> Native {
        Native { module: "library", name, receiver: None, params, result, symbol }
    }
    const fn env(name: &'static str, params: &'static [NativeTy], result: NativeTy, symbol: &'static str) -> Native {
        Native { module: "env", name, receiver: None, params, result, symbol }
    }
    const fn tasks(name: &'static str, params: &'static [NativeTy], result: NativeTy, symbol: &'static str) -> Native {
        Native { module: "tasks", name, receiver: None, params, result, symbol }
    }
    const fn process(
        name: &'static str,
        params: &'static [NativeTy],
        result: NativeTy,
        symbol: &'static str,
    ) -> Native {
        Native { module: "process", name, receiver: None, params, result, symbol }
    }
    const fn fuzz(name: &'static str, params: &'static [NativeTy], result: NativeTy, symbol: &'static str) -> Native {
        Native { module: "fuzz", name, receiver: None, params, result, symbol }
    }
    const fn panics(name: &'static str, params: &'static [NativeTy], result: NativeTy, symbol: &'static str) -> Native {
        Native { module: "panic", name, receiver: None, params, result, symbol }
    }
    const fn r(name: &'static str, params: &'static [NativeTy], result: NativeTy, symbol: &'static str) -> Native {
        Native { module: "regex", name, receiver: Some(Regex), params, result, symbol }
    }
    const fn m(
        receiver: NativeTy,
        name: &'static str,
        params: &'static [NativeTy],
        result: NativeTy,
        symbol: &'static str,
    ) -> Native {
        Native { module: "json", name, receiver: Some(receiver), params, result, symbol }
    }
    &[
        f("reader", &[String, Bool, Int], JsonReader, "tondo_rt_json_reader"),
        f("writer", &[Bool, Bool, Bool], JsonWriter, "tondo_rt_json_writer"),
        f("streamReader", &[IoReader, Bool, Int], JsonReader, "tondo_rt_json_stream_reader"),
        f("streamWriter", &[IoWriter, Bool, Bool, Bool], JsonWriter, "tondo_rt_json_stream_writer"),
        f("isInt", &[String], Bool, "tondo_rt_json_is_int"),
        f("parseInt", &[String], Int, "tondo_rt_json_parse_int"),
        f("parseFloat", &[String], Float, "tondo_rt_json_parse_float"),
        m(JsonReader, "next", &[], Int, "tondo_rt_json_next"),
        m(JsonReader, "nextEvent", &[], Int, "tondo_rt_json_next_event"),
        m(JsonReader, "integer", &[], Int, "tondo_rt_json_integer"),
        m(JsonReader, "text", &[], String, "tondo_rt_json_text"),
        m(JsonReader, "skip", &[Int], Int, "tondo_rt_json_skip"),
        m(JsonReader, "field", &[Strings, Bool], Int, "tondo_rt_json_field"),
        m(JsonReader, "fail", &[String], Unit, "tondo_rt_json_fail"),
        m(JsonReader, "where", &[Int], String, "tondo_rt_json_where"),
        m(JsonReader, "raw", &[Int], String, "tondo_rt_json_raw"),
        m(JsonReader, "several", &[], Unit, "tondo_rt_json_several"),
        m(JsonWriter, "word", &[Int], Unit, "tondo_rt_json_write_word"),
        m(JsonWriter, "int", &[Int], Unit, "tondo_rt_json_write_int"),
        m(JsonWriter, "float", &[Float], Unit, "tondo_rt_json_write_float"),
        m(JsonWriter, "number", &[String], Unit, "tondo_rt_json_write_number"),
        m(JsonWriter, "string", &[String], Unit, "tondo_rt_json_write_string"),
        m(JsonWriter, "key", &[String], Unit, "tondo_rt_json_write_key"),
        m(JsonWriter, "bracket", &[Bool, Bool], Unit, "tondo_rt_json_write_bracket"),
        m(JsonWriter, "raw", &[String], Unit, "tondo_rt_json_write_raw"),
        m(JsonWriter, "finish", &[Bool], String, "tondo_rt_json_finish"),
        m(JsonWriter, "error", &[], String, "tondo_rt_json_writer_error"),
        m(JsonWriter, "errorKind", &[], Int, "tondo_rt_json_writer_error_kind"),
        memory("allocate", &[Int], BytePointer, "tondo_rt_memory_allocate"),
        memory("release", &[BytePointer, Int], Unit, "tondo_rt_memory_release"),
        memory("cString", &[String], BytePointer, "tondo_rt_memory_c_string"),
        memory("fromCString", &[BytePointer], String, "tondo_rt_memory_from_c_string"),
        memory("bytes", &[BytePointer, Int], Bytes, "tondo_rt_memory_bytes"),
        memory("store", &[Bytes, BytePointer], Unit, "tondo_rt_memory_store"),
        memory("fromCChars", &[Bytes], String, "tondo_rt_memory_from_c_chars"),
        model("recording", &[], Bool, "tondo_rt_model_recording"),
        model("report", &[String], Unit, "tondo_rt_model_report"),
        regex("compile", &[String, Int, Int, Int, Int, Int, Int, Int, Int, Int], Regex, "tondo_rt_regex_compile"),
        regex("errorKind", &[], Int, "tondo_rt_regex_error_kind"),
        regex("errorOffset", &[], Int, "tondo_rt_regex_error_offset"),
        regex("errorLimit", &[], Int, "tondo_rt_regex_error_limit"),
        regex("slice", &[String, Int, Int], String, "tondo_rt_regex_slice"),
        regex("escape", &[String], String, "tondo_rt_regex_escape"),
        regex("wholeMatch", &[String, String], Int, "tondo_rt_regex_whole_match"),
        r("pattern", &[], String, "tondo_rt_regex_pattern"),
        r("captureCount", &[], Int, "tondo_rt_regex_capture_count"),
        r("captureName", &[Int], String, "tondo_rt_regex_capture_name"),
        r("captureIndex", &[String], Int, "tondo_rt_regex_capture_index"),
        r("isMatch", &[String, Bool], Bool, "tondo_rt_regex_is_match"),
        r("checkInput", &[String], Unit, "tondo_rt_regex_check_input"),
        r("find", &[String, Int, Int], Ints, "tondo_rt_regex_find"),
        r("replace", &[String, String, Bool], String, "tondo_rt_regex_replace"),
        reflect("boxName", &[ReflectBox], String, "tondo_rt_reflect_name"),
        reflect("index", &[String], Int, "tondo_rt_reflect_index"),
        reflect("quote", &[String], String, "tondo_rt_reflect_quote"),
        meta("request", &[], String, "tondo_rt_meta_request"),
        meta("respond", &[String], Unit, "tondo_rt_meta_respond"),
        meta("bytes", &[String], Bytes, "tondo_rt_meta_bytes"),
        text("split", &[String, String, Int], Strings, "tondo_rt_text_split"),
        text("lines", &[String], Strings, "tondo_rt_text_lines"),
        text("words", &[String], Strings, "tondo_rt_text_words"),
        text("repeat", &[String, Int], String, "tondo_rt_text_repeat"),
        text("limitPassed", &[String, String, Int, String, String, String, String], String, "tondo_rt_limit_passed"),
        text("limitDeeper", &[String, Int, String, String, Int], String, "tondo_rt_limit_deeper"),
        text("limitCounted", &[String, String, Int, String, String, String, String], String, "tondo_rt_limit_counted"),
        text("limitCeiling", &[String, Int, Int], String, "tondo_rt_limit_ceiling"),
        text("trim", &[String, String, Int], String, "tondo_rt_text_trim"),
        text("findLast", &[String, String], Int, "tondo_rt_text_find_last"),
        text("count", &[String, String], Int, "tondo_rt_text_count"),
        text("lower", &[String], String, "tondo_rt_text_lower"),
        text("upper", &[String], String, "tondo_rt_text_upper"),
        text("isFloat", &[String], Bool, "tondo_rt_text_is_float"),
        text("parseFloat", &[String], Float, "tondo_rt_text_parse_float"),
        text("int", &[Int, Int], String, "tondo_rt_text_int"),
        text("fixed", &[Float, Int], String, "tondo_rt_text_fixed"),
        text("float", &[Float, Int, Bool, Bool], String, "tondo_rt_text_float"),
        text("normalize", &[String, Int], String, "tondo_rt_text_normalize"),
        text("isNormalized", &[String, Int], Bool, "tondo_rt_text_is_normalized"),
        text("charIs", &[Char, Int], Bool, "tondo_rt_char_is"),
        text("category", &[Char], Int, "tondo_rt_char_category"),
        text("script", &[Char], Int, "tondo_rt_char_script"),
        text("collator", &[String, Int, Bool], Object, "tondo_rt_text_collator"),
        text("collate", &[Object, String, String], Int, "tondo_rt_text_collate"),
        text("charCase", &[Char, Bool], Char, "tondo_rt_char_case"),
        text("charValid", &[Int], Bool, "tondo_rt_char_valid"),
        text("charCode", &[Char], Int, "tondo_rt_char_code"),
        text("charFrom", &[Int], Char, "tondo_rt_char_from"),
        text("scalarAt", &[String, Int], Char, "tondo_rt_text_scalar_at"),
        // The same, at an offset `prove` showed is within the text: read
        // without the check of the offset.
        text("scalarWithin", &[String, Int], Char, "tondo_rt_text_scalar_at"),
        text("byteAt", &[String, Int], Int, "tondo_rt_text_byte_at"),
        text("byteWithin", &[String, Int], Int, "tondo_rt_text_byte_at"),
        text("asciiChar", &[Int], Char, "tondo_rt_char_ascii"),
        text("between", &[String, Int, Int], String, "tondo_rt_text_between"),
        // The same, at offsets known to start characters of the text, so
        // that the length in bytes of what it gives is `end - start`.
        text("betweenWithin", &[String, Int, Int], String, "tondo_rt_text_between"),
        text("findIn", &[String, String, Int, Int], Int, "tondo_rt_text_find_in"),
        text("template", &[String, Bool], String, "tondo_rt_template_parse"),
        text("terminal", &[Int], Bool, "tondo_rt_console_terminal"),
        text("numberSymbols", &[String], Strings, "tondo_rt_text_number_symbols"),
        text("currencySymbol", &[String, String], String, "tondo_rt_text_currency_symbol"),
        text("currencyDigits", &[String], Int, "tondo_rt_text_currency_digits"),
        text("pluralRules", &[String], Strings, "tondo_rt_text_plural_rules"),
        // `std.internal.env`: what `std.env` writes in Tondo asks of the host.
        env("processors", &[], Int, "tondo_rt_env_processors"),
        env("workers", &[], Int, "tondo_rt_env_workers"),
        // `std.internal.tasks`: the runtime's limits, for `std.tasks`.
        tasks("limit", &[Int], Object, "tondo_rt_tasks_limit"),
        tasks("cancelled", &[], Bool, "tondo_rt_tasks_cancelled"),
        tasks("needsDetached", &[], Unit, "tondo_rt_tasks_needs_detached"),
        env("cores", &[], Int, "tondo_rt_env_cores"),
        env("user", &[], Strings, "tondo_rt_env_user"),
        env("system", &[], Strings, "tondo_rt_env_system"),
        // `std.internal.process`: what `std.process` writes in Tondo asks
        // of the host.
        process("kill", &[Int, Int], Int, "tondo_rt_process_kill"),
        process("which", &[String], String, "tondo_rt_process_which"),
        process("alone", &[Command], Pipeline, "tondo_rt_process_alone"),
        // `std.internal.sql`: transaction cleanup and SQLite, for `std.sql`.
        sql("open", &[String], Object, "tondo_rt_sqlite_open"),
        sql("failure", &[Object], String, "tondo_rt_sqlite_failure"),
        sql("run", &[Object, String, Bytes, Bool, Bool, Int, Bool], Bytes, "tondo_rt_sqlite_run"),
        sql("rows", &[Object, String, Bytes, Int], Bytes, "tondo_rt_sqlite_rows"),
        sql("more", &[Object, Int, Int], Bytes, "tondo_rt_sqlite_more"),
        sql("rest", &[Object, Int], Unit, "tondo_rt_sqlite_rest"),
        sql("answer", &[Object, Int], Int, "tondo_rt_sqlite_answer"),
        sql("left", &[Object], Int, "tondo_rt_sqlite_left"),
        sql("close", &[Object], Unit, "tondo_rt_sqlite_close"),
        // `std.internal.image`: images, for `std.image`.
        image("read", &[Bytes, Int], Object, "tondo_rt_image_read"),
        image("tooLarge", &[Object], Bool, "tondo_rt_image_too_large"),
        image("failure", &[Object], String, "tondo_rt_image_failure"),
        image("info", &[Bytes], Ints, "tondo_rt_image_info"),
        image("exif", &[Bytes], Strings, "tondo_rt_image_exif"),
        image("size", &[Object], Ints, "tondo_rt_image_size"),
        image("blank", &[Int, Int, Int], Object, "tondo_rt_image_blank"),
        image("pixels", &[Object], Bytes, "tondo_rt_image_pixels"),
        image("fromPixels", &[Int, Int, Bytes], Object, "tondo_rt_image_from_pixels"),
        image("adjust", &[Object, Float, Float, Float, Float, Float], Object, "tondo_rt_image_adjust"),
        image("tone", &[Object, Int, Float, Float], Object, "tondo_rt_image_tone"),
        image("colors", &[Object, Int], Ints, "tondo_rt_image_colors"),
        image("change", &[Object, Int, Int, Int, Int, Int], Object, "tondo_rt_image_change"),
        image("blur", &[Object, Float], Object, "tondo_rt_image_blur"),
        image("overlay", &[Object, Object, Int, Int], Object, "tondo_rt_image_overlay"),
        image("pixel", &[Object, Int, Int], Int, "tondo_rt_image_pixel"),
        image("encode", &[Object, Int, Int], Bytes, "tondo_rt_image_encode"),
        env("target", &[], String, "tondo_rt_env_target"),
        // `std.internal.library`: shared libraries, for `std.ffi`.
        library("open", &[String, Bool, Bool], Object, "tondo_rt_library_open"),
        library("program", &[], Object, "tondo_rt_library_program"),
        library("failure", &[Object], String, "tondo_rt_library_failure"),
        library("closed", &[Object], Bool, "tondo_rt_library_closed"),
        library("symbol", &[Object, String], Int, "tondo_rt_library_symbol"),
        library("path", &[Object], String, "tondo_rt_library_path"),
        library("close", &[Object], String, "tondo_rt_library_close"),
        library("fileName", &[String, String], String, "tondo_rt_library_file_name"),
        library("keep", &[Int], Unit, "tondo_rt_plugin_keep"),
        library("kept", &[], Int, "tondo_rt_plugin_kept"),
        env("cpu", &[], String, "tondo_rt_env_cpu"),
        codec("base64Encode", &[Bytes, Bool], String, "tondo_rt_base64_encode"),
        codec("base64Check", &[String, Bool], Int, "tondo_rt_base64_check"),
        codec("base64Decode", &[String, Bool], Bytes, "tondo_rt_base64_decode"),
        codec("hexEncode", &[Bytes], String, "tondo_rt_hex_encode"),
        codec("hexCheck", &[String], Int, "tondo_rt_hex_check"),
        codec("hexDecode", &[String], Bytes, "tondo_rt_hex_decode"),
        codec("urlEncode", &[String], String, "tondo_rt_url_encode"),
        codec("urlCheck", &[String], Int, "tondo_rt_url_check"),
        codec("urlDecode", &[String], String, "tondo_rt_url_decode"),
        codec("htmlEscape", &[String], String, "tondo_rt_html_escape"),
        codec("htmlUnescape", &[String], String, "tondo_rt_html_unescape"),
        codec("pipe", &[Int], Object, "tondo_rt_pipe"),
        codec("pipeWriter", &[Object], IoWriter, "tondo_rt_pipe_writer"),
        codec("pipeReader", &[Object], IoReader, "tondo_rt_pipe_reader"),
        codec("tee", &[IoWriter, IoWriter], IoWriter, "tondo_rt_tee"),
        codec("keep", &[IoReader], Unit, "tondo_rt_io_keep"),
        codec("given", &[IoReader], Unit, "tondo_rt_io_given"),
        codec("gzip", &[Bytes, Int], Bytes, "tondo_rt_gzip"),
        codec("zstd", &[Bytes], Bytes, "tondo_rt_zstd"),
        codec("unpack", &[Bytes, Bool, Int], Object, "tondo_rt_unpack"),
        codec("deflate", &[Bytes, Int], Bytes, "tondo_rt_deflate"),
        codec("inflate", &[Bytes, Int], Object, "tondo_rt_inflate"),
        codec("crc32", &[Bytes], Int, "tondo_rt_crc32"),
        codec("unpacked", &[Object], Bytes, "tondo_rt_unpacked"),
        codec("unpackFailed", &[Object], Bool, "tondo_rt_unpack_failed"),
        codec("unpackTooLarge", &[Object], Bool, "tondo_rt_unpack_too_large"),
        codec("packWriter", &[IoWriter, Bool, Int], IoWriter, "tondo_rt_pack_writer"),
        codec("unpackReader", &[IoReader, Bool], IoReader, "tondo_rt_unpack_reader"),
        fs("failure", &[Object], Int, "tondo_rt_files_failure"),
        fs("texts", &[Object], Strings, "tondo_rt_files_texts"),
        fs("numbers", &[Object], Ints, "tondo_rt_files_numbers"),
        fs("stat", &[String], Object, "tondo_rt_files_stat"),
        fs("bytes", &[Object], Bytes, "tondo_rt_files_bytes"),
        // A tree of the disk's operations, on a path below its directory.
        fs("treeRead", &[Strings, String], Object, "tondo_rt_files_tree_read"),
        fs("treeWrite", &[Strings, String, Bytes], Object, "tondo_rt_files_tree_write"),
        fs("treeStat", &[Strings, String], Object, "tondo_rt_files_tree_stat"),
        fs("treeList", &[Strings, String], Object, "tondo_rt_files_tree_list"),
        fs("treeExists", &[Strings, String], Bool, "tondo_rt_files_tree_exists"),
        fs("treeCreateDirectory", &[Strings, String], Object, "tondo_rt_files_tree_create_directory"),
        fs("treeRemove", &[Strings, String, Bool], Object, "tondo_rt_files_tree_remove"),
        // An archive's extraction, below its directory (`std.archive`).
        fs("extractStart", &[String, Strings, Ints, Strings, Ints, Ints], Object, "tondo_rt_files_extract_start"),
        fs("extractFile", &[Object, Int, Bytes], Object, "tondo_rt_files_extract_file"),
        fs("extractFinish", &[Object], Object, "tondo_rt_files_extract_finish"),
        fs("walk", &[String, Int, Bool], Object, "tondo_rt_files_walk"),
        fs("hostError", &[Object], Int, "tondo_rt_files_host_error"),
        fs("osErrorText", &[Int], String, "tondo_rt_os_error_text"),
        // The descriptors and mappings of `std.os.unix`.
        fs("descriptor", &[Int, Bool], Owned, "tondo_rt_os_descriptor"),
        fs("descriptorNumber", &[Owned], Int, "tondo_rt_os_descriptor_number"),
        fs("descriptorClose", &[Owned], Int, "tondo_rt_os_descriptor_close"),
        fs("mapping", &[Int, Int], Owned, "tondo_rt_os_mapping"),
        fs("mappingAddress", &[Owned], Int, "tondo_rt_os_mapping_address"),
        fs("mappingLength", &[Owned], Int, "tondo_rt_os_mapping_length"),
        fs("mappingClose", &[Owned], Int, "tondo_rt_os_mapping_close"),
        fs("temporary", &[Bool, String, String], Object, "tondo_rt_files_temporary"),
        fs("setPermissions", &[String, Int], Object, "tondo_rt_files_set_permissions"),
        fs("symlink", &[String, String], Object, "tondo_rt_files_symlink"),
        fs("link", &[String, String], Object, "tondo_rt_files_link"),
        fs("setModified", &[String, Int], Object, "tondo_rt_files_set_modified"),
        fs("space", &[String], Object, "tondo_rt_files_space"),
        fs("readSymlink", &[String], Object, "tondo_rt_files_read_symlink"),
        fs("realPath", &[String], Object, "tondo_rt_files_real_path"),
        fs("watch", &[Strings, Int], Object, "tondo_rt_files_watch"),
        fs("watchNext", &[Object], Strings, "tondo_rt_files_watch_next"),
        fs("watchStop", &[Object], Unit, "tondo_rt_files_watch_stop"),
        // `std.cli`'s terminal.
        fs("terminalSize", &[], Ints, "tondo_rt_terminal_size"),
        fs("terminalRedraws", &[], Receiver, "tondo_rt_terminal_redraws"),
        fs("terminalTake", &[Bool, Bool, Bool, Int, Bool], Owned, "tondo_rt_terminal_take"),
        fs("terminalStatus", &[Owned], Int, "tondo_rt_terminal_status"),
        fs("terminalRelease", &[Owned], Unit, "tondo_rt_terminal_release"),
        fs("terminalKeys", &[Owned], Object, "tondo_rt_terminal_keys"),
        fs("terminalKey", &[Object], Int, "tondo_rt_terminal_key"),
        fs("terminalKeyHeard", &[Object, Int, Bool], Unit, "tondo_rt_terminal_key_heard"),
        fs("terminalEnded", &[Owned], Unit, "tondo_rt_terminal_ended"),
        fs("regionNew", &[], Object, "tondo_rt_region_new"),
        fs("regionShow", &[Object, String], Unit, "tondo_rt_region_show"),
        fs("regionEnd", &[Object], Unit, "tondo_rt_region_end"),
        codec("digest", &[Int, Bytes, Bytes, Bool], Bytes, "tondo_rt_hash_digest"),
        codec("seal", &[Int, Bytes, Bytes, Bytes, Bytes], Bytes, "tondo_rt_crypto_seal"),
        codec("open", &[Int, Bytes, Bytes, Bytes, Bytes], Bytes, "tondo_rt_crypto_open"),
        codec("hkdf", &[Bytes, Bytes, Bytes, Int], Bytes, "tondo_rt_crypto_hkdf"),
        codec("pbkdf2", &[Bytes, Bytes, Int, Int], Bytes, "tondo_rt_crypto_pbkdf2"),
        codec("generateKey", &[Int], Bytes, "tondo_rt_crypto_generate"),
        codec("publicKey", &[Int, Bytes], Bytes, "tondo_rt_crypto_public"),
        codec("sign", &[Int, Bytes, Bytes], Bytes, "tondo_rt_crypto_sign"),
        codec("verify", &[Int, Bytes, Bytes, Bytes], Bool, "tondo_rt_crypto_verify"),
        codec("hashPassword", &[String], String, "tondo_rt_crypto_hash_password"),
        codec("verifyPassword", &[String, String], Bool, "tondo_rt_crypto_verify_password"),
        codec("hasher", &[Int, Bytes, Bool], Object, "tondo_rt_hasher"),
        codec("hasherUpdate", &[Object, Bytes], Unit, "tondo_rt_hasher_update"),
        codec("hasherFinish", &[Object], Bytes, "tondo_rt_hasher_finish"),
        codec("entropy", &[Int], Bytes, "tondo_rt_entropy"),
        codec("unixMillis", &[], Int, "tondo_rt_unix_millis"),
        codec("counter", &[], Object, "tondo_rt_counter"),
        codec("counterNext", &[Object], Int, "tondo_rt_counter_next"),
        codec("csvCheck", &[String, Char], Int, "tondo_rt_csv_check"),
        codec("csvFields", &[String, Char], Strings, "tondo_rt_csv_fields"),
        codec("pathSteps", &[String], Strings, "tondo_rt_path_steps"),
        codec("pathKey", &[String, String], String, "tondo_rt_path_key"),
        codec("mix", &[Int, Int], Int, "tondo_rt_random_mix"),
        codec("randomBytes", &[Int, Int, Int], Bytes, "tondo_rt_random_bytes"),
        codec("metric", &[String, Int], Int, "tondo_rt_metric"),
        codec("metricAdd", &[Int, Int], Unit, "tondo_rt_metric_add"),
        codec("metricSet", &[Int, Int], Unit, "tondo_rt_metric_set"),
        codec("metricValue", &[Int], Int, "tondo_rt_metric_value"),
        codec("profileCpuStart", &[Int], Bool, "tondo_rt_profile_cpu_start"),
        codec("profileCpuStop", &[], Object, "tondo_rt_profile_cpu_stop"),
        codec("profileCpuPeriod", &[], Object, "tondo_rt_profile_cpu_period"),
        codec("profileMemoryStart", &[Int], Unit, "tondo_rt_profile_memory_start"),
        codec("profileMemorySampled", &[], Bool, "tondo_rt_profile_memory_sampled"),
        codec("profileMemory", &[], Object, "tondo_rt_profile_memory"),
        codec("profileTasks", &[], Object, "tondo_rt_profile_tasks"),
        codec("profilePprof", &[Object], Bytes, "tondo_rt_profile_pprof"),
        codec("profileFolded", &[Object], String, "tondo_rt_profile_folded"),
        codec("profileSince", &[Object, Object], Object, "tondo_rt_profile_since"),
        codec("profileKind", &[Object], String, "tondo_rt_profile_kind"),
        codec("labelsPush", &[Strings, Strings], Int, "tondo_rt_labels_push"),
        codec("metrics", &[], Strings, "tondo_rt_metrics"),
        codec("stack", &[], Strings, "tondo_rt_diagnostics_stack"),
        codec("waitsStart", &[Int, Int], Unit, "tondo_rt_profile_waits_start"),
        codec("waitsSampled", &[Int], Bool, "tondo_rt_profile_waits_sampled"),
        codec("waits", &[Int], Object, "tondo_rt_profile_waits"),
        codec("labelsRestore", &[Int], Unit, "tondo_rt_labels_restore"),
        http("client", &[Int, Int, String, String, Bool, String, String, Int], Object, "tondo_rt_http_client"),
        http("listenUnix", &[String, Int, Int, Int, Int, Int], Object, "tondo_rt_http_listen_unix"),
        http("serviceTask", &[], Unit, "tondo_rt_task_service"),
        http("headerFits", &[String, String], Bool, "tondo_rt_http_header_fits"),
        http("mediaType", &[String], String, "tondo_rt_http_media_type"),
        http("bodyEmpty", &[], Object, "tondo_rt_http_body_empty"),
        http("bodyBytes", &[Bytes, String], Object, "tondo_rt_http_body_bytes"),
        http("bodyStream", &[IoReader, Int, String], Object, "tondo_rt_http_body_stream"),
        http("form", &[], Object, "tondo_rt_http_form"),
        http("formText", &[Object, String, String], Unit, "tondo_rt_http_form_text"),
        http("formBytes", &[Object, String, Bytes, String, String], Unit, "tondo_rt_http_form_bytes"),
        http("formFile", &[Object, String, String, String], String, "tondo_rt_http_form_file"),
        http("formStream", &[Object, String, IoReader, String, String, Int], Unit, "tondo_rt_http_form_stream"),
        http("bodyForm", &[Object], Object, "tondo_rt_http_body_form"),
        http("send", &[Object, String, String, Strings, Object, Int], Object, "tondo_rt_http_send"),
        http("failure", &[Object], String, "tondo_rt_http_failure"),
        http("status", &[Object], Int, "tondo_rt_http_status"),
        http("reason", &[Object], String, "tondo_rt_http_reason"),
        http("finalUrl", &[Object], String, "tondo_rt_http_final_url"),
        http("version", &[Object], String, "tondo_rt_http_version"),
        http("header", &[Object, String], Strings, "tondo_rt_http_header"),
        http("headers", &[Object], Strings, "tondo_rt_http_headers"),
        http("readAll", &[Object, Int], Bytes, "tondo_rt_http_read_all"),
        http("body", &[Object, Bool, Int], IoReader, "tondo_rt_http_body"),
        http("bodyPassed", &[IoReader], Bool, "tondo_rt_http_body_passed"),
        http("windows1252", &[Bytes], String, "tondo_rt_http_windows_1252"),
        http("wsConnect", &[String, Strings, Int], Object, "tondo_rt_http_ws_connect"),
        http("wsSend", &[Object, Bool, String, Bytes], String, "tondo_rt_http_ws_send"),
        http("wsReceive", &[Object], Object, "tondo_rt_http_ws_receive"),
        http("wsKind", &[Object], Int, "tondo_rt_http_ws_kind"),
        http("wsText", &[Object], String, "tondo_rt_http_ws_text"),
        http("wsData", &[Object], Bytes, "tondo_rt_http_ws_data"),
        http("wsClose", &[Object], String, "tondo_rt_http_ws_close"),
        http(
            "listen",
            &[String, Int, String, String, String, Int, Int, Int, Int, Int, Int],
            Object,
            "tondo_rt_http_listen",
        ),
        http("requestAnswering", &[Object], Unit, "tondo_rt_http_request_answering"),
        http("requestLimit", &[Object, Int], Unit, "tondo_rt_http_request_limit"),
        http("requestLimitOf", &[Object], Int, "tondo_rt_http_request_limit_of"),
        http("requestExceeded", &[Object], Bool, "tondo_rt_http_request_exceeded"),
        http("requestStalled", &[Object], Bool, "tondo_rt_http_request_stalled"),
        http("requestStatus", &[Object], Int, "tondo_rt_http_request_status"),
        http("serverAddress", &[Object], String, "tondo_rt_http_server_address"),
        http("accept", &[Object], Object, "tondo_rt_http_accept"),
        http("connectionOpen", &[Object], Bool, "tondo_rt_http_connection_open"),
        http("connectionNext", &[Object], Object, "tondo_rt_http_connection_next"),
        http("requestInTurn", &[Object], Bool, "tondo_rt_http_request_in_turn"),
        http("serverStop", &[Object, Int], Unit, "tondo_rt_http_server_stop"),
        http("serverClosePort", &[Object], Unit, "tondo_rt_http_server_close_port"),
        http("signalsAsked", &[Int], Receiver, "tondo_rt_signals_asked"),
        http("signalsGone", &[Receiver], Unit, "tondo_rt_signals_gone"),
        http("signalsEnd", &[Receiver], Bool, "tondo_rt_signals_end"),
        http("requestOpen", &[Object], Bool, "tondo_rt_http_request_open"),
        http("requestMethod", &[Object], String, "tondo_rt_http_request_method"),
        http("requestPath", &[Object], String, "tondo_rt_http_request_path"),
        http("requestQuery", &[Object], String, "tondo_rt_http_request_query"),
        http("requestVersion", &[Object], String, "tondo_rt_http_request_version"),
        http("requestRemote", &[Object], String, "tondo_rt_http_request_remote"),
        http("requestAuthority", &[Object], String, "tondo_rt_http_request_authority"),
        http("requestSecure", &[Object], Bool, "tondo_rt_http_request_secure"),
        http("requestHeader", &[Object, String], Strings, "tondo_rt_http_request_header"),
        http("requestHeaders", &[Object], Strings, "tondo_rt_http_request_headers"),
        http("requestCertificate", &[Object], Bytes, "tondo_rt_http_request_certificate"),
        http("requestBody", &[Object], IoReader, "tondo_rt_http_request_body"),
        http("requestRead", &[Object], Bytes, "tondo_rt_http_request_read"),
        http("respond", &[Object, Int, Strings, Bytes], Unit, "tondo_rt_http_respond"),
        http("respondText", &[Object, Int, Strings, String], Unit, "tondo_rt_http_respond_text"),
        http("respondStream", &[Object, Int, Strings, IoReader], Unit, "tondo_rt_http_respond_stream"),
        http("respondTrailed", &[Object, Int, Strings, IoReader, Object], Unit, "tondo_rt_http_respond_trailed"),
        http("trailers", &[], Object, "tondo_rt_http_trailers"),
        http("trailersSet", &[Object, String, String], Unit, "tondo_rt_http_trailers_set"),
        http("trailersList", &[Object], Strings, "tondo_rt_http_trailers_list"),
        http("respondFile", &[Object, Strings, String, String], String, "tondo_rt_http_respond_file"),
        http("respondBelow", &[Object, Strings, Strings, String], String, "tondo_rt_http_respond_below"),
        http("respondBytes", &[Object, Strings, String, Bytes, String], Unit, "tondo_rt_http_respond_bytes"),
        http("saveBody", &[Object, String], Int, "tondo_rt_http_save_body"),
        http("saveBodyBelow", &[Object, String, String, Int], Int, "tondo_rt_http_save_body_below"),
        http("saveGiven", &[Object, String, Bytes], Int, "tondo_rt_http_save_given"),
        http("saveGivenBelow", &[Object, String, String, Int, Bytes], Int, "tondo_rt_http_save_given_below"),
        http("requestForm", &[Object, String], Object, "tondo_rt_http_request_form"),
        http("requestFormOf", &[Object, String, Bytes], Object, "tondo_rt_http_request_form_of"),
        http("requestTaken", &[Object], Bool, "tondo_rt_http_request_taken"),
        http("formNext", &[Object], Object, "tondo_rt_http_form_next"),
        http("uploadHead", &[Object], String, "tondo_rt_http_upload_head"),
        http("uploadRead", &[Object], Bytes, "tondo_rt_http_upload_read"),
        http("uploadSave", &[Object, String], Int, "tondo_rt_http_upload_save"),
        http("uploadSaveBelow", &[Object, String, String], Int, "tondo_rt_http_upload_save_below"),
        http("acceptWebSocket", &[Object], Object, "tondo_rt_http_accept_websocket"),
        http("webSocketServing", &[Object], Unit, "tondo_rt_http_websocket_serving"),
        http("webSocketServed", &[Object], Unit, "tondo_rt_http_websocket_served"),
        toml("parse", &[String, Int], Object, "tondo_rt_toml_parse"),
        toml("next", &[Object], Int, "tondo_rt_toml_next"),
        toml("text", &[Object], String, "tondo_rt_toml_text"),
        toml("int", &[Object], Int, "tondo_rt_toml_int"),
        toml("float", &[Object], Float, "tondo_rt_toml_float"),
        toml("skip", &[Object, Int], Int, "tondo_rt_toml_skip"),
        toml("field", &[Object, Strings, Bool], Int, "tondo_rt_toml_field"),
        toml("fail", &[Object, String], Unit, "tondo_rt_toml_fail"),
        toml("where", &[Object, Int], String, "tondo_rt_toml_where"),
        toml("writer", &[], Object, "tondo_rt_toml_writer"),
        toml("writeNull", &[Object], Unit, "tondo_rt_toml_write_null"),
        toml("writeBool", &[Object, Bool], Unit, "tondo_rt_toml_write_bool"),
        toml("writeInt", &[Object, Int], Unit, "tondo_rt_toml_write_int"),
        toml("writeNumber", &[Object, String], Unit, "tondo_rt_toml_write_number"),
        toml("writeFloat", &[Object, Float], Unit, "tondo_rt_toml_write_float"),
        toml("writeText", &[Object, String], Unit, "tondo_rt_toml_write_text"),
        toml("writeDateTime", &[Object, String], Unit, "tondo_rt_toml_write_datetime"),
        toml("writeKey", &[Object, String], Unit, "tondo_rt_toml_write_key"),
        toml("writeOpen", &[Object, Bool], Unit, "tondo_rt_toml_write_open"),
        toml("writeClose", &[Object], Unit, "tondo_rt_toml_write_close"),
        toml("finish", &[Object], String, "tondo_rt_toml_finish"),
        toml("failure", &[Object, Int], String, "tondo_rt_toml_failure"),
        yaml("parse", &[String, Int], Object, "tondo_rt_yaml_parse"),
        yaml("documents", &[Object], Int, "tondo_rt_yaml_documents"),
        yaml("nextDocument", &[Object], Bool, "tondo_rt_yaml_next_document"),
        yaml("next", &[Object], Int, "tondo_rt_yaml_next"),
        yaml("text", &[Object], String, "tondo_rt_yaml_text"),
        yaml("int", &[Object], Int, "tondo_rt_yaml_int"),
        yaml("float", &[Object], Float, "tondo_rt_yaml_float"),
        yaml("tag", &[Object], String, "tondo_rt_yaml_tag"),
        yaml("skip", &[Object, Int], Int, "tondo_rt_yaml_skip"),
        yaml("field", &[Object, Strings, Bool], Int, "tondo_rt_yaml_field"),
        yaml("fail", &[Object, String], Unit, "tondo_rt_yaml_fail"),
        yaml("where", &[Object, Int], String, "tondo_rt_yaml_where"),
        yaml("writer", &[], Object, "tondo_rt_yaml_writer"),
        yaml("writeNull", &[Object], Unit, "tondo_rt_yaml_write_null"),
        yaml("writeBool", &[Object, Bool], Unit, "tondo_rt_yaml_write_bool"),
        yaml("writeInt", &[Object, Int], Unit, "tondo_rt_yaml_write_int"),
        yaml("writeNumber", &[Object, String], Unit, "tondo_rt_yaml_write_number"),
        yaml("writeFloat", &[Object, Float], Unit, "tondo_rt_yaml_write_float"),
        yaml("writeText", &[Object, String], Unit, "tondo_rt_yaml_write_text"),
        yaml("writeKey", &[Object, String], Unit, "tondo_rt_yaml_write_key"),
        yaml("writeTag", &[Object, String], Unit, "tondo_rt_yaml_write_tag"),
        yaml("writeOpen", &[Object, Bool], Unit, "tondo_rt_yaml_write_open"),
        yaml("writeClose", &[Object], Unit, "tondo_rt_yaml_write_close"),
        yaml("finish", &[Object], String, "tondo_rt_yaml_finish"),
        yaml("outline", &[String], Object, "tondo_rt_yaml_outline"),
        yaml("outlinePaths", &[Object], Strings, "tondo_rt_yaml_outline_paths"),
        yaml("outlineNumbers", &[Object], Ints, "tondo_rt_yaml_outline_numbers"),
        yaml("outlineProperties", &[Object], Strings, "tondo_rt_yaml_outline_properties"),
        yaml("outlineError", &[Object], String, "tondo_rt_yaml_outline_error"),
        grpc("channel", &[String, String, String, String, Int, Int], Object, "tondo_rt_grpc_channel"),
        grpc("channelError", &[Object], String, "tondo_rt_grpc_channel_error"),
        grpc("start", &[Object, String, Strings, Bytes, Bool], Object, "tondo_rt_grpc_start"),
        grpc("slot", &[], Object, "tondo_rt_grpc_slot"),
        grpc("giver", &[Object], Object, "tondo_rt_grpc_giver"),
        grpc("open", &[Object, Object, String, Strings, Bytes, Bool], Object, "tondo_rt_grpc_open"),
        grpc("ended", &[Object], Strings, "tondo_rt_grpc_ended"),
        grpc("take", &[Object], Object, "tondo_rt_grpc_take"),
        grpc("close", &[Object, Int, String], Unit, "tondo_rt_grpc_close"),
        grpc("send", &[Object, Bytes], Bool, "tondo_rt_grpc_send"),
        grpc("closeSend", &[Object], Unit, "tondo_rt_grpc_close_send"),
        grpc("next", &[Object], Int, "tondo_rt_grpc_next"),
        grpc("message", &[Object], Bytes, "tondo_rt_grpc_message"),
        grpc("code", &[Object], Int, "tondo_rt_grpc_code"),
        grpc("detail", &[Object], String, "tondo_rt_grpc_detail"),
        grpc("headers", &[Object], Strings, "tondo_rt_grpc_headers"),
        grpc("trailers", &[Object], Strings, "tondo_rt_grpc_trailers"),
        grpc("frames", &[IoReader, String, Bool, Int], Object, "tondo_rt_grpc_frames"),
        grpc("framesOf", &[Bytes, String, Int], Object, "tondo_rt_grpc_frames_of"),
        grpc("served", &[Object, Int], Unit, "tondo_rt_grpc_served"),
        grpc("readFrame", &[Object], Int, "tondo_rt_grpc_read_frame"),
        grpc("frame", &[Object], Bytes, "tondo_rt_grpc_frame"),
        grpc("frameError", &[Object], String, "tondo_rt_grpc_frame_error"),
        grpc("follow", &[IoWriter], Unit, "tondo_rt_grpc_follow"),
        grpc("signal", &[], Object, "tondo_rt_grpc_signal"),
        grpc("signalSet", &[Object], Unit, "tondo_rt_grpc_signal_set"),
        grpc("signalWait", &[Object], Bool, "tondo_rt_grpc_signal_wait"),
        protobuf("writer", &[Bool], Object, "tondo_rt_pb_writer"),
        protobuf("deterministic", &[Object], Bool, "tondo_rt_pb_deterministic"),
        protobuf("writeVarint", &[Object, Int, Int], Unit, "tondo_rt_pb_write_varint"),
        protobuf("writeZigzag", &[Object, Int, Int], Unit, "tondo_rt_pb_write_zigzag"),
        protobuf("writeFixed32", &[Object, Int, Int], Unit, "tondo_rt_pb_write_fixed32"),
        protobuf("writeFixed64", &[Object, Int, Int], Unit, "tondo_rt_pb_write_fixed64"),
        protobuf("writeBytes", &[Object, Int, Bytes], Unit, "tondo_rt_pb_write_bytes"),
        protobuf("writeText", &[Object, Int, String], Unit, "tondo_rt_pb_write_text"),
        protobuf("begin", &[Object, Int], Unit, "tondo_rt_pb_begin"),
        protobuf("end", &[Object], Unit, "tondo_rt_pb_end"),
        protobuf("writeGroup", &[Object, Int, Bool], Unit, "tondo_rt_pb_write_group"),
        protobuf("writeRaw", &[Object, Bytes], Unit, "tondo_rt_pb_write_raw"),
        protobuf("finish", &[Object], Bytes, "tondo_rt_pb_finish"),
        protobuf("reader", &[Bytes, Int], Object, "tondo_rt_pb_reader"),
        protobuf("next", &[Object], Int, "tondo_rt_pb_next"),
        protobuf("readVarint", &[Object], Int, "tondo_rt_pb_read_varint"),
        protobuf("readZigzag", &[Object], Int, "tondo_rt_pb_read_zigzag"),
        protobuf("readFixed32", &[Object], Int, "tondo_rt_pb_read_fixed32"),
        protobuf("readFixed64", &[Object], Int, "tondo_rt_pb_read_fixed64"),
        protobuf("readBytes", &[Object], Bytes, "tondo_rt_pb_read_bytes"),
        protobuf("readText", &[Object], String, "tondo_rt_pb_read_text"),
        protobuf("enter", &[Object, Bool], Unit, "tondo_rt_pb_enter"),
        protobuf("isPacked", &[Object], Bool, "tondo_rt_pb_is_packed"),
        protobuf("more", &[Object], Bool, "tondo_rt_pb_more"),
        protobuf("skip", &[Object], Unit, "tondo_rt_pb_skip"),
        protobuf("raw", &[Object], Bytes, "tondo_rt_pb_raw"),
        protobuf("failed", &[Object], Bool, "tondo_rt_pb_failed"),
        protobuf("fail", &[Object, String], Unit, "tondo_rt_pb_fail"),
        protobuf("error", &[Object], String, "tondo_rt_pb_error"),
        protobuf("offset", &[Object], Int, "tondo_rt_pb_offset"),
        msgpack("parse", &[Bytes, Int], Object, "tondo_rt_msgpack_parse"),
        msgpack("next", &[Object], Int, "tondo_rt_msgpack_next"),
        msgpack("text", &[Object], String, "tondo_rt_msgpack_text"),
        msgpack("int", &[Object], Int, "tondo_rt_msgpack_int"),
        msgpack("float", &[Object], Float, "tondo_rt_msgpack_float"),
        msgpack("bytes", &[Object], Bytes, "tondo_rt_msgpack_bytes"),
        msgpack("skip", &[Object, Int], Int, "tondo_rt_msgpack_skip"),
        msgpack("field", &[Object, Strings, Bool], Int, "tondo_rt_msgpack_field"),
        msgpack("fail", &[Object, String], Unit, "tondo_rt_msgpack_fail"),
        msgpack("where", &[Object, Int], String, "tondo_rt_msgpack_where"),
        msgpack("writer", &[], Object, "tondo_rt_msgpack_writer"),
        msgpack("writeNull", &[Object], Unit, "tondo_rt_msgpack_write_null"),
        msgpack("writeBool", &[Object, Bool], Unit, "tondo_rt_msgpack_write_bool"),
        msgpack("writeInt", &[Object, Int], Unit, "tondo_rt_msgpack_write_int"),
        msgpack("writeNumber", &[Object, String], Unit, "tondo_rt_msgpack_write_number"),
        msgpack("writeFloat", &[Object, Float], Unit, "tondo_rt_msgpack_write_float"),
        msgpack("writeText", &[Object, String], Unit, "tondo_rt_msgpack_write_text"),
        msgpack("writeBytes", &[Object, Bytes], Unit, "tondo_rt_msgpack_write_bytes"),
        msgpack("writeDateTime", &[Object, String], Unit, "tondo_rt_msgpack_write_datetime"),
        msgpack("writeKey", &[Object, String], Unit, "tondo_rt_msgpack_write_key"),
        msgpack("writeOpen", &[Object, Bool, Int], Unit, "tondo_rt_msgpack_write_open"),
        msgpack("writeClose", &[Object], Unit, "tondo_rt_msgpack_write_close"),
        msgpack("finish", &[Object], Bytes, "tondo_rt_msgpack_finish"),
        msgpack("failure", &[Object], String, "tondo_rt_msgpack_failure"),
        msgpack("streamWriter", &[IoWriter], Object, "tondo_rt_msgpack_stream_writer"),
        msgpack("writeHeader", &[Object, Bool, Int], Unit, "tondo_rt_msgpack_write_header"),
        msgpack("flush", &[Object], String, "tondo_rt_msgpack_flush"),
        cbor("parse", &[Bytes, Int], Object, "tondo_rt_cbor_parse"),
        cbor("next", &[Object], Int, "tondo_rt_cbor_next"),
        cbor("text", &[Object], String, "tondo_rt_cbor_text"),
        cbor("int", &[Object], Int, "tondo_rt_cbor_int"),
        cbor("float", &[Object], Float, "tondo_rt_cbor_float"),
        cbor("bytes", &[Object], Bytes, "tondo_rt_cbor_bytes"),
        cbor("skip", &[Object, Int], Int, "tondo_rt_cbor_skip"),
        cbor("field", &[Object, Strings, Bool], Int, "tondo_rt_cbor_field"),
        cbor("fail", &[Object, String], Unit, "tondo_rt_cbor_fail"),
        cbor("where", &[Object, Int], String, "tondo_rt_cbor_where"),
        cbor("writer", &[Bool], Object, "tondo_rt_cbor_writer"),
        cbor("writeNull", &[Object], Unit, "tondo_rt_cbor_write_null"),
        cbor("writeBool", &[Object, Bool], Unit, "tondo_rt_cbor_write_bool"),
        cbor("writeInt", &[Object, Int], Unit, "tondo_rt_cbor_write_int"),
        cbor("writeNumber", &[Object, String], Unit, "tondo_rt_cbor_write_number"),
        cbor("writeFloat", &[Object, Float], Unit, "tondo_rt_cbor_write_float"),
        cbor("writeText", &[Object, String], Unit, "tondo_rt_cbor_write_text"),
        cbor("writeBytes", &[Object, Bytes], Unit, "tondo_rt_cbor_write_bytes"),
        cbor("writeDateTime", &[Object, String], Unit, "tondo_rt_cbor_write_datetime"),
        cbor("writeKey", &[Object, String], Unit, "tondo_rt_cbor_write_key"),
        cbor("writeOpen", &[Object, Bool, Int], Unit, "tondo_rt_cbor_write_open"),
        cbor("writeClose", &[Object], Unit, "tondo_rt_cbor_write_close"),
        cbor("finish", &[Object], Bytes, "tondo_rt_cbor_finish"),
        cbor("failure", &[Object], String, "tondo_rt_cbor_failure"),
        net("connect", &[String, Int, Int, Bool, String, String, String, Int], Object, "tondo_rt_net_connect"),
        net("startTls", &[Object, String, String, String, String, Int, Int], Object, "tondo_rt_net_start_tls"),
        net("read", &[Object, Int, Int], Bytes, "tondo_rt_net_read"),
        net("readLine", &[Object, Int, Int], String, "tondo_rt_net_read_line"),
        net("readAll", &[Object, Int], Bytes, "tondo_rt_net_read_all"),
        net("write", &[Object, String, Int], Int, "tondo_rt_net_write"),
        net("writeBytes", &[Object, Bytes, Int], Int, "tondo_rt_net_write_bytes"),
        net("close", &[Object, Bool, Int], Int, "tondo_rt_net_close"),
        net("reader", &[Object], IoReader, "tondo_rt_net_reader"),
        net("writer", &[Object], IoWriter, "tondo_rt_net_writer"),
        net("listen", &[String, Int, String, String, String, Int], Object, "tondo_rt_net_listen"),
        net("certificates", &[Strings], String, "tondo_rt_tls_certificates"),
        net("certificatesSet", &[String, String, String, String, String], String, "tondo_rt_tls_certificates_set"),
        net("certificatesServing", &[String], Bool, "tondo_rt_tls_certificates_serving"),
        net("accept", &[Object, Int, Bool], Object, "tondo_rt_net_accept"),
        net("stop", &[Object], Unit, "tondo_rt_net_stop"),
        net("bind", &[String, Int], Object, "tondo_rt_net_bind"),
        net("sendTo", &[Object, Bytes, String, Int], Int, "tondo_rt_net_send_to"),
        net("receive", &[Object, Int], Object, "tondo_rt_net_receive"),
        net("datagram", &[Object], Bytes, "tondo_rt_net_datagram"),
        net("resolve", &[String, Int], Object, "tondo_rt_net_resolve"),
        net("names", &[Object], Strings, "tondo_rt_net_names"),
        net("ip", &[String], String, "tondo_rt_net_ip"),
        net("canonicalIp", &[String], String, "tondo_rt_net_canonical_ip"),
        net("ipKind", &[String], Int, "tondo_rt_net_ip_kind"),
        net("network", &[String], String, "tondo_rt_net_network"),
        net("contains", &[String, String], Bool, "tondo_rt_net_contains"),
        net("addressIp", &[Object, Int], String, "tondo_rt_net_address_ip"),
        net("addressPort", &[Object, Int], Int, "tondo_rt_net_address_port"),
        net("addressPath", &[Object, Int], String, "tondo_rt_net_address_path"),
        net("connectUnix", &[String, Int], Object, "tondo_rt_net_connect_unix"),
        net("listenUnix", &[String], Object, "tondo_rt_net_listen_unix"),
        net("bindUnix", &[String, Bool], Object, "tondo_rt_net_bind_unix"),
        net("sendToPath", &[Object, Bytes, String], Int, "tondo_rt_net_send_to_path"),
        net("failure", &[Object, Int], Int, "tondo_rt_net_failure"),
        net("detail", &[Object, Int], String, "tondo_rt_net_detail"),
        net("clock", &[], Int, "tondo_rt_net_clock"),
        math("sin", &[Float], Float, "tondo_rt_math_sin"),
        // The sums of floats in the order 18.5 fixes; a `Float32` comes
        // back as its bits.
        math("sumFloat", &[Floats], Float, "tondo_rt_math_sum_f64"),
        math("sumFloat32", &[Floats32], Int, "tondo_rt_math_sum_f32"),
        math("dotFloat", &[Floats, Floats], Float, "tondo_rt_math_dot_f64"),
        math("dotFloat32", &[Floats32, Floats32], Int, "tondo_rt_math_dot_f32"),
        math("dotAtFloat", &[Floats, Int, Floats, Int, Int, Int], Float, "tondo_rt_math_dot_at_f64"),
        math("dotAtFloat32", &[Floats32, Int, Floats32, Int, Int, Int], Int, "tondo_rt_math_dot_at_f32"),
        math("cycledFloat", &[Floats, Floats, Int, Bool], Floats, "tondo_rt_math_cycled_f64"),
        math("cycledFloat32", &[Floats32, Floats32, Int, Bool], Floats32, "tondo_rt_math_cycled_f32"),
        math("cos", &[Float], Float, "tondo_rt_math_cos"),
        math("tan", &[Float], Float, "tondo_rt_math_tan"),
        math("asin", &[Float], Float, "tondo_rt_math_asin"),
        math("acos", &[Float], Float, "tondo_rt_math_acos"),
        math("atan", &[Float], Float, "tondo_rt_math_atan"),
        math("exp", &[Float], Float, "tondo_rt_math_exp"),
        math("ln", &[Float], Float, "tondo_rt_math_ln"),
        math("log10", &[Float], Float, "tondo_rt_math_log10"),
        math("log2", &[Float], Float, "tondo_rt_math_log2"),
        math("sqrt", &[Float], Float, "tondo_rt_math_sqrt"),
        math("floor", &[Float], Float, "tondo_rt_math_floor"),
        math("ceil", &[Float], Float, "tondo_rt_math_ceil"),
        math("round", &[Float], Float, "tondo_rt_math_round"),
        math("trunc", &[Float], Float, "tondo_rt_math_trunc"),
        math("roundAway", &[Float], Float, "tondo_rt_math_round_away"),
        math("atan2", &[Float, Float], Float, "tondo_rt_math_atan2"),
        math("hypot", &[Float, Float], Float, "tondo_rt_math_hypot"),
        math("pow", &[Float, Float], Float, "tondo_rt_math_pow"),
        math("fma", &[Float, Float, Float], Float, "tondo_rt_math_fma"),
        math("classify", &[Float], Int, "tondo_rt_math_class"),
        // `std.internal.fuzz`: the inputs of `testing.fuzz` (testing 10.6).
        fuzz("begin", &[String, String], Unit, "tondo_rt_fuzz_begin"),
        fuzz("seed", &[String], Unit, "tondo_rt_fuzz_seed"),
        fuzz("next", &[], Bool, "tondo_rt_fuzz_next"),
        fuzz("input", &[], String, "tondo_rt_fuzz_input"),
        fuzz("invalid", &[String], Unit, "tondo_rt_fuzz_invalid"),
        fuzz("failed", &[], Unit, "tondo_rt_fuzz_failed"),
        fuzz("end", &[], Unit, "tondo_rt_fuzz_end"),
        fuzz("replaying", &[], Bool, "tondo_rt_fuzz_replaying"),
        fuzz("encoded", &[String], Unit, "tondo_rt_fuzz_encoded"),
        // `std.internal.panic`: what a panic carries beyond its message (15.7).
        panics("code", &[String], Unit, "tondo_rt_panic_code"),
        panics("int", &[String, Int], Unit, "tondo_rt_panic_int"),
        panics("float", &[String, Float], Unit, "tondo_rt_panic_float"),
        panics("bool", &[String, Bool], Unit, "tondo_rt_panic_bool"),
        panics("text", &[String, String], Unit, "tondo_rt_panic_text"),
        panics("caughtCode", &[], String, "tondo_rt_caught_code"),
        panics("caughtMessage", &[], String, "tondo_rt_caught_message"),
        panics("caughtLocation", &[], String, "tondo_rt_caught_location"),
        panics("caughtStack", &[], String, "tondo_rt_caught_stack"),
        panics("caughtCount", &[], Int, "tondo_rt_caught_count"),
        panics("caughtKey", &[Int], String, "tondo_rt_caught_key"),
        panics("caughtKind", &[Int], Int, "tondo_rt_caught_kind"),
        panics("caughtInt", &[Int], Int, "tondo_rt_caught_int"),
        panics("caughtFloat", &[Int], Float, "tondo_rt_caught_float"),
        panics("caughtBool", &[Int], Bool, "tondo_rt_caught_bool"),
        panics("caughtText", &[Int], String, "tondo_rt_caught_text"),
        panics("name", &[String], String, "tondo_rt_panic_name"),
        panics("restage", &[String, String, String], Unit, "tondo_rt_panic_restage"),
        panics("report", &[String, String, String, String], Unit, "tondo_rt_panic_report"),
        time("zoneKnown", &[String], Bool, "tondo_rt_zone_known"),
        time("zoneLocal", &[], String, "tondo_rt_zone_local"),
        time("zoneOffset", &[String, Int], Int, "tondo_rt_zone_offset"),
        time("zoneResolve", &[String, Ints], Int, "tondo_rt_zone_resolve"),
        time("zoneAbbreviation", &[String, Int], String, "tondo_rt_zone_abbreviation"),
        time("names", &[String], Strings, "tondo_rt_time_names"),
        // `std.internal.time`: how long the task has until its deadline
        // (11.17), in nanoseconds, or -1 without one.
        Native {
            module: "time",
            name: "remaining",
            receiver: None,
            params: &[],
            result: Int,
            symbol: "tondo_rt_deadline_remaining",
        },
        // `std.internal.context`: the fields of the task's contexts marked
        // `@log` (11.16), each name and text followed by a zero character.
        Native {
            module: "context",
            name: "logged",
            receiver: None,
            params: &[],
            result: String,
            symbol: "tondo_rt_context_logged",
        },
        // The running task's contexts, captured, and given back by `with`
        // until the block ends, which restores the table returned.
        Native {
            module: "context",
            name: "capture",
            receiver: None,
            params: &[],
            result: Object,
            symbol: "tondo_rt_contexts_capture",
        },
        Native {
            module: "context",
            name: "activate",
            receiver: None,
            params: &[Object],
            result: Int,
            symbol: "tondo_rt_contexts_activate",
        },
    ]
};

/// Writes made while resolving a place include a map's lazy default.
pub fn written_path(path: &[PlaceStep], out: &mut dyn FnMut(LocalId, &[PlaceStep])) {
    for step in path {
        match step {
            PlaceStep::Field(_) => {}
            PlaceStep::Index(index) => written(index, out),
            PlaceStep::Entry { key, default } => {
                written(key, out);
                written(default, out);
            }
        }
    }
}

/// The places an expression may change: those it lends to a call or a
/// method, changes in place or assigns, in any block it holds. A closure
/// changes only its own copies of what it captures (11.8), so calling one
/// changes none.
pub fn written(e: &Expr, out: &mut dyn FnMut(LocalId, &[PlaceStep])) {
    let many =
        |items: &[Expr], out: &mut dyn FnMut(LocalId, &[PlaceStep])| items.iter().for_each(|item| written(item, out));
    match &e.kind {
        ExprKind::Loan(place) | ExprKind::CursorNext(place, _) | ExprKind::PlaceValue(place) => {
            out(place.local, &place.path);
            written_path(&place.path, out);
        }
        ExprKind::Region(place, bounds) | ExprKind::SharedRegion(place, bounds) => {
            if matches!(e.kind, ExprKind::Region(..)) {
                written_region(place.local, &place.path, out);
            }
            written_path(&place.path, out);
            bounds.iter().flatten().for_each(|bound| written(bound, out));
        }
        ExprKind::Mutate(_, place, arguments) => {
            out(place.local, &place.path);
            written_path(&place.path, out);
            many(arguments, out);
        }
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Char(_)
        | ExprKind::Bool(_)
        | ExprKind::Str(_)
        | ExprKind::Bytes(_)
        | ExprKind::Unit
        | ExprKind::Local(_)
        | ExprKind::FnValue(..)
        | ExprKind::ExternFn(_)
        | ExprKind::Layout(..)
        | ExprKind::Lanes(_)
        | ExprKind::ContextRead(..)
        | ExprKind::Error => {}
        ExprKind::Aggregate(items)
        | ExprKind::Array(items)
        | ExprKind::Set(items)
        | ExprKind::ArrayOp(_, items)
        | ExprKind::StrOp(_, items)
        | ExprKind::Pointer(_, items)
        | ExprKind::MapOp(_, items)
        | ExprKind::Call(_, _, items)
        | ExprKind::Reflect(_, _, items)
        | ExprKind::TaskOp(_, items) => many(items, out),
        ExprKind::Record(values) | ExprKind::Variant(_, values) | ExprKind::TestMembers(values) => {
            values.iter().for_each(|(_, value)| written(value, out))
        }
        ExprKind::Field(inner, _)
        | ExprKind::Retype(inner)
        | ExprKind::Widen(inner)
        | ExprKind::RefValue(inner)
        | ExprKind::Length(inner)
        | ExprKind::Try(inner)
        | ExprKind::Convert(inner)
        | ExprKind::Fixed(inner)
        | ExprKind::Erase(inner, _)
        | ExprKind::Callback(inner, _)
        | ExprKind::Spawn(inner)
        | ExprKind::Unary(_, inner)
        | ExprKind::Panic(inner, _) => written(inner, out),
        ExprKind::With(base, values) => {
            written(base, out);
            values.iter().for_each(|(_, value)| written(value, out));
        }
        ExprKind::Match(scrutinee, arms) => {
            written(scrutinee, out);
            for arm in arms {
                arm.guard.iter().for_each(|guard| written(guard, out));
                written(&arm.body, out);
            }
        }
        ExprKind::Index(left, right) | ExprKind::Binary(_, left, right) => {
            written(left, out);
            written(right, out);
        }
        ExprKind::Slice(base, bounds) => {
            written(base, out);
            bounds.iter().flatten().for_each(|bound| written(bound, out));
        }
        ExprKind::Map(entries) => entries.iter().for_each(|(key, value)| {
            written(key, out);
            written(value, out);
        }),
        ExprKind::CallValue(function, arguments) => {
            written(function, out);
            many(arguments, out);
        }
        ExprKind::Select(arms, otherwise) => {
            for arm in arms {
                written(&arm.operation, out);
                written(&arm.body, out);
            }
            otherwise.iter().for_each(|otherwise| written(otherwise, out));
        }
        ExprKind::If(condition, then, otherwise) => {
            written(condition, out);
            written_block(then, out);
            otherwise.iter().for_each(|otherwise| written(otherwise, out));
        }
        ExprKind::Block(block) | ExprKind::Arguments(block) | ExprKind::Template(block, _) => written_block(block, out),
        ExprKind::Recover(block, caught) => {
            written_block(block, out);
            written(caught, out);
        }
        ExprKind::Within(limit, block, failure) => {
            written(limit, out);
            written_block(block, out);
            if let Some(failure) = failure {
                written(failure, out);
            }
        }
        ExprKind::Interpolate(segments) => segments.iter().for_each(|segment| {
            if let Segment::Value(value) = segment {
                written(value, out);
            }
        }),
        ExprKind::Assert { condition, parts, detail, .. } => {
            written(condition, out);
            many(parts, out);
            detail.iter().for_each(|detail| written(detail, out));
        }
    }
}

/// A region changes elements of its array, which keeps its length, so
/// nothing that holds an element moves (16.3): it is written as an element
/// at an index that nobody knows.
fn written_region(local: LocalId, path: &[PlaceStep], out: &mut dyn FnMut(LocalId, &[PlaceStep])) {
    let mut path = path.to_vec();
    path.push(PlaceStep::Index(Expr { kind: ExprKind::Unit, ty: Ty::INT, span: Span::default() }));
    out(local, &path);
}

fn written_block(block: &Block, out: &mut dyn FnMut(LocalId, &[PlaceStep])) {
    for statement in &block.stmts {
        match statement {
            Stmt::Let(_, value)
            | Stmt::Observe(_, value)
            | Stmt::Destructure(_, value)
            | Stmt::Expr(value)
            | Stmt::Fail(value) => written(value, out),
            Stmt::Assign { local, path, value, .. } => {
                out(*local, path);
                written_path(path, out);
                written(value, out);
            }
            Stmt::AssignSlice { local, path, bounds, value, .. } => {
                written_region(*local, path, out);
                written_path(path, out);
                bounds.iter().flatten().for_each(|bound| written(bound, out));
                written(value, out);
            }
            Stmt::Defer { closure, .. } => written(closure, out),
            Stmt::Lend { place, lends, .. } => {
                match lends {
                    Lends::Place => out(place.local, &place.path),
                    Lends::Region => written_region(place.local, &place.path, out),
                    Lends::Shared => {}
                }
                written_path(&place.path, out);
            }
            Stmt::LockSync { handle, .. } => written(handle, out),
            Stmt::ContextSet { value, .. } => written(value, out),
            Stmt::ContextsActivate { activate, .. } => written(activate, out),
            Stmt::Return(value) => value.iter().for_each(|value| written(value, out)),
            Stmt::CheckLent(_) | Stmt::AwaitChange(..) | Stmt::Break | Stmt::Continue => {}
            Stmt::Loop { condition, body, .. } => {
                condition.iter().for_each(|condition| written(condition, out));
                written_block(body, out);
            }
            Stmt::ForEach { source, body, .. } => {
                written(source, out);
                written_block(body, out);
            }
            Stmt::ForRange { start, end, body, .. } => {
                written(start, out);
                written(end, out);
                written_block(body, out);
            }
        }
    }
    block.tail.iter().for_each(|tail| written(tail, out));
}
