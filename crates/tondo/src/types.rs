//! Interned semantic types.

pub use crate::ast::Mode;
use crate::hash::{FastMap, FastSet};
use std::collections::{HashMap, HashSet};
use std::sync::RwLock;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct Ty(u32);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum IntTy {
    I8,
    I16,
    I32,
    I64,
    U8,
    U16,
    U32,
    U64,
    I128,
    U128,
}

impl IntTy {
    pub const ALL: [IntTy; 10] = [
        IntTy::I8,
        IntTy::I16,
        IntTy::I32,
        IntTy::I64,
        IntTy::U8,
        IntTy::U16,
        IntTy::U32,
        IntTy::U64,
        IntTy::I128,
        IntTy::U128,
    ];

    pub fn bits(self) -> u32 {
        match self {
            IntTy::I8 | IntTy::U8 => 8,
            IntTy::I16 | IntTy::U16 => 16,
            IntTy::I32 | IntTy::U32 => 32,
            IntTy::I64 | IntTy::U64 => 64,
            IntTy::I128 | IntTy::U128 => 128,
        }
    }

    pub fn signed(self) -> bool {
        matches!(self, IntTy::I8 | IntTy::I16 | IntTy::I32 | IntTy::I64 | IntTy::I128)
    }

    pub fn min(self) -> i128 {
        if self.signed() { i128::MIN >> (128 - self.bits()) } else { 0 }
    }

    pub fn max(self) -> u128 {
        if self.signed() { (i128::MAX >> (128 - self.bits())) as u128 } else { u128::MAX >> (128 - self.bits()) }
    }

    /// Whether `value`, a constant of this type as the compiler keeps it,
    /// is one of its values: a `UInt128` keeps its bits, which `as u128`
    /// gives back, and every other type its value.
    pub fn holds(self, value: i128) -> bool {
        self == IntTy::U128 || (value >= self.min() && (value < 0 || value as u128 <= self.max()))
    }

    /// Whether a constant of type `from` is one of this type's values.
    pub fn holds_from(self, from: IntTy, value: i128) -> bool {
        if from == IntTy::U128 && value < 0 { self == IntTy::U128 } else { self.holds(value) }
    }

    /// The constant of this type with the low bits of `bits`, in two's
    /// complement, as the compiler keeps it.
    pub fn wrap(self, bits: i128) -> i128 {
        let unused = 128 - self.bits();
        if self.signed() { bits << unused >> unused } else { ((bits as u128) << unused >> unused) as i128 }
    }

    /// A constant of this type, written in decimal.
    pub fn show(self, value: i128) -> String {
        if self == IntTy::U128 { (value as u128).to_string() } else { value.to_string() }
    }

    /// Whether every value of `self` is one of `other`.
    pub fn within(self, other: IntTy) -> bool {
        other.min() <= self.min() && self.max() <= other.max()
    }

    pub fn name(self) -> &'static str {
        match self {
            IntTy::I8 => "Int8",
            IntTy::I16 => "Int16",
            IntTy::I32 => "Int32",
            IntTy::I64 => "Int",
            IntTy::U8 => "UInt8",
            IntTy::U16 => "UInt16",
            IntTy::U32 => "UInt32",
            IntTy::U64 => "UInt",
            IntTy::I128 => "Int128",
            IntTy::U128 => "UInt128",
        }
    }

    /// The type a name of the language gives, `Int` and `Int64` alike.
    pub fn from_name(name: &str) -> Option<IntTy> {
        Some(match name {
            "Int" | "Int64" => IntTy::I64,
            "Int8" => IntTy::I8,
            "Int16" => IntTy::I16,
            "Int32" => IntTy::I32,
            "Int128" => IntTy::I128,
            "UInt" | "UInt64" => IntTy::U64,
            "UInt8" => IntTy::U8,
            "UInt16" => IntTy::U16,
            "UInt32" => IntTy::U32,
            "UInt128" => IntTy::U128,
            _ => return None,
        })
    }

    pub fn from_suffix(suffix: &str) -> IntTy {
        match suffix {
            "i8" => IntTy::I8,
            "i16" => IntTy::I16,
            "i32" => IntTy::I32,
            "i64" => IntTy::I64,
            "i128" => IntTy::I128,
            "u8" => IntTy::U8,
            "u16" => IntTy::U16,
            "u32" => IntTy::U32,
            "u128" => IntTy::U128,
            _ => IntTy::U64,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TyKind {
    /// Recovery type after an error; compatible with everything.
    Error,
    Unit,
    Never,
    Bool,
    String,
    Int(IntTy),
    Float(FloatTy),
    /// A Unicode scalar value.
    Char,
    /// A binary unit, distinct from `UInt8` (19.7).
    Byte,
    /// Two or more elements; the empty tuple is `Unit`.
    Tuple(Vec<Ty>),
    /// A nominal record, newtype or enum, declared in the program or by a
    /// standard module.
    Adt(AdtId),
    /// `T?`: variants `none` (0) and `some(T)` (1).
    Option(Ty),
    /// `T ! E`: variants `ok(T)` (0) and `err(E)` (1).
    Result(Ty, Ty),
    /// A reference-counted, copy-on-write sequence (10.2).
    Array(Ty),
    /// A copy-on-write sequence with cheap insertion at both ends (10.2.3).
    Deque(Ty),
    /// An insertion-ordered hash map (10.9).
    Map(Ty, Ty),
    /// An insertion-ordered set (10.15).
    Set(Ty),
    /// `A | B`: a closed anonymous union (9.5), represented as an enum with
    /// one variant per member. Built by `Types::union`, which normalizes it.
    Union(Vec<Ty>),
    /// A type parameter of a generic declaration (12.1). Generic code is
    /// checked once with parameters and monomorphized before lowering.
    Param(u32),
    /// `fn(A, mut B): R`: a uniform function value (11.7), with whether its
    /// last parameter is variadic and how each parameter is passed (16.3).
    /// Values are reference-counted callables.
    /// `Pointer[T]`: a raw address, used only inside `unsafe` (16.12).
    Pointer(Ty),
    /// Parameters, result, whether the last parameter is variadic, how each
    /// is passed, and whether calling it is `unsafe` (16.12).
    Fn(Vec<Ty>, Ty, bool, Vec<Mode>, bool),
    /// `extern fn(A, B): R`: the address of a C function, with whether it
    /// ends with C's `...`. Calls need `unsafe`.
    CFn(Vec<Ty>, Ty, bool),
    /// A C array of a fixed count inside an `extern type`, stored in place:
    /// the field `@count(16) name: CChar` is a `CChar[16]`.
    CArray(Ty, u32),
    /// A handle to a task or a channel (11.11 to 11.13): the task's result
    /// or the values the channel carries.
    Handle(Handle, Ty),
    /// The result `impl Bound` of a function (12.8) applied to the
    /// function's type arguments. Callers only know its bounds;
    /// monomorphization replaces it with the witness its body returns.
    Opaque(u32, Vec<Ty>),
    /// A vector of `std.simd` of a width, with lanes of a number type.
    Vector(Width, Ty),
    /// The mask of a vector of `std.simd`: a `Bool` for each lane.
    Mask(Width, Ty),
}

/// The width of a vector of `std.simd`: `Widest` is the widest of the
/// others that is accelerated where the code runs.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Width {
    W128,
    W256,
    W512,
    Widest,
}

impl Width {
    /// Its bits, as the code is made: `Widest` is 128 until the generator
    /// makes wider vectors.
    pub fn bits(self) -> u32 {
        match self {
            Width::W128 | Width::Widest => 128,
            Width::W256 => 256,
            Width::W512 => 512,
        }
    }

    /// The name of its vector type, and of its mask's.
    pub fn names(self) -> (&'static str, &'static str) {
        match self {
            Width::W128 => ("Vector128", "Mask128"),
            Width::W256 => ("Vector256", "Mask256"),
            Width::W512 => ("Vector512", "Mask512"),
            Width::Widest => ("Vector", "Mask"),
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Handle {
    Join,
    Group,
    Sender,
    Receiver,
    /// The `std.sync` values that hold shared state (14.4.4); the type is
    /// that of the state: `T`, `T?` for `Once`, or the value collection.
    Mutex,
    RwLock,
    Atomic,
    Once,
    SyncArray,
    SyncMap,
    SyncSet,
    SyncStack,
    SyncQueue,
    /// `std.sync` values without state; their type is `Unit`.
    Semaphore,
    Permit,
    Barrier,
    /// A lock taken on shared state, released when dropped; only lowering
    /// sees it.
    Guard,
    /// An open `fs.File`; its type is `Unit`.
    File,
    /// The shared streams of `std.io` and its memory buffer; their type is
    /// `Unit`.
    Writer,
    Reader,
    Buffer,
    /// The process plans of the language (20.5) and a started process.
    Command,
    Pipeline,
    Process,
    /// The runtime's JSON tokenizer and emitter (`std.internal.json`).
    JsonReader,
    JsonWriter,
    /// `testing.VirtualTime`, which moves a test's virtual clock (testing
    /// 7.9); its type is `Unit`.
    Clock,
    /// The runtime's compiled regular expression (`std.internal.regex`).
    Regex,
    /// The box a `reflect.Value` keeps its value in (`std.internal.reflect`).
    ReflectBox,
    /// A value of the runtime, such as an HTTP client or response
    /// (`std.internal.http`).
    Native,
    /// A value of the runtime with one owner, which is not `Copy` (8.10):
    /// a descriptor or a mapping of `std.os.unix`.
    Owned,
    /// `Ref[T]` (16.10): a value with an identity, shared by its copies,
    /// which compare and hash by that identity.
    Ref,
    /// `WeakRef[T]`: a reference to a `Ref[T]`'s object that does not keep
    /// it alive.
    Weak,
}

impl Handle {
    /// The values with identity a live build's reload converts in place,
    /// by their names (toolchain 7.10).
    pub const CONVERTED: [Handle; 8] = [
        Handle::Ref,
        Handle::Weak,
        Handle::Mutex,
        Handle::RwLock,
        Handle::Atomic,
        Handle::Once,
        Handle::Sender,
        Handle::Receiver,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Handle::Join => "Join",
            Handle::Group => "Group",
            Handle::Sender => "Sender",
            Handle::Receiver => "Receiver",
            Handle::Mutex => "sync.Mutex",
            Handle::RwLock => "sync.RwLock",
            Handle::Atomic => "sync.Atomic",
            Handle::Once => "sync.Once",
            Handle::SyncArray => "sync.Array",
            Handle::SyncMap => "sync.Map",
            Handle::SyncSet => "sync.Set",
            Handle::SyncStack => "sync.Stack",
            Handle::SyncQueue => "sync.Queue",
            Handle::Semaphore => "sync.Semaphore",
            Handle::Permit => "sync.Permit",
            Handle::Barrier => "sync.Barrier",
            Handle::Guard => "lock",
            Handle::File => "fs.File",
            Handle::Writer => "io.Writer",
            Handle::Reader => "io.Reader",
            Handle::Buffer => "io.Buffer",
            Handle::Command => "Command",
            Handle::Pipeline => "Pipeline",
            Handle::Process => "process.Process",
            Handle::JsonReader => "json.NativeReader",
            Handle::JsonWriter => "json.NativeWriter",
            Handle::Clock => "testing.VirtualTime",
            Handle::Regex => "regex.NativeRegex",
            Handle::ReflectBox => "reflect.Box",
            Handle::Native => "internal.Native",
            Handle::Owned => "internal.Owned",
            Handle::Ref => "Ref",
            Handle::Weak => "WeakRef",
        }
    }

    /// A handle to state shared by all its copies: a `std.sync` value
    /// other than `Permit`, a `Receiver`, or a stream or buffer of `std.io`.
    pub fn shared(self) -> bool {
        !matches!(
            self,
            Handle::Join
                | Handle::Group
                | Handle::Sender
                | Handle::Permit
                | Handle::Guard
                | Handle::File
                | Handle::Process
                | Handle::Owned
        )
    }

    /// Whether it refers to values of its type: an identity, shared state,
    /// a channel's end, a task's result.
    pub fn holds(self) -> bool {
        matches!(
            self,
            Handle::Ref
                | Handle::Mutex
                | Handle::RwLock
                | Handle::Atomic
                | Handle::Once
                | Handle::SyncArray
                | Handle::SyncMap
                | Handle::SyncSet
                | Handle::SyncStack
                | Handle::SyncQueue
                | Handle::Sender
                | Handle::Receiver
                | Handle::Join
                | Handle::Group
        )
    }

    /// Whether letting go of it does more than free memory, which another
    /// part of the program or the system sees: a channel's end closes, a
    /// task's or a process's end is waited for, a permit or a lock is given
    /// back, a file or a descriptor is closed; a reflected value may hold any
    /// of them, and a process's plan and a reader or writer of JSON, a stream.
    pub fn outside(self) -> bool {
        matches!(
            self,
            Handle::Sender
                | Handle::Receiver
                | Handle::Join
                | Handle::Group
                | Handle::Permit
                | Handle::Guard
                | Handle::File
                | Handle::Writer
                | Handle::Reader
                | Handle::Command
                | Handle::Pipeline
                | Handle::Process
                | Handle::JsonReader
                | Handle::JsonWriter
                | Handle::Native
                | Handle::Owned
                | Handle::ReflectBox
        )
    }

    /// One of the five shared collections of `std.sync`.
    pub fn collection(self) -> bool {
        matches!(self, Handle::SyncArray | Handle::SyncMap | Handle::SyncSet | Handle::SyncStack | Handle::SyncQueue)
    }

    /// Whether its state lives in a lockable `std.sync` cell.
    pub fn locked(self) -> bool {
        matches!(
            self,
            Handle::Mutex
                | Handle::RwLock
                | Handle::Atomic
                | Handle::Once
                | Handle::SyncArray
                | Handle::SyncMap
                | Handle::SyncSet
                | Handle::SyncStack
                | Handle::SyncQueue
        )
    }
}

/// An opaque result: its bounds are those of `carrier`, a type parameter
/// declared for it, and `witness` is the concrete type, written in terms of
/// the function's type parameters, once its body is checked.
pub struct OpaqueDef {
    pub name: String,
    pub generics: Vec<Ty>,
    pub carrier: Ty,
    pub witness: Option<Ty>,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum FloatTy {
    F32,
    F64,
}

/// Variant indices of the intrinsic enums.
pub const NONE: u32 = 0;
pub const SOME: u32 = 1;
pub const OK: u32 = 0;
pub const ERR: u32 = 1;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct AdtId(pub u32);

pub struct AdtDef {
    pub name: String,
    pub kind: AdtKind,
    /// For an instance of a generic type: its template and arguments.
    pub instance: Option<(TemplateId, Vec<Ty>)>,
    /// `@secret`: the tools show `<secret>` for its values.
    pub secret: bool,
    /// The module that declares it, which sees its `priv` fields; none for
    /// what the compiler makes.
    pub module: Option<ModuleId>,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct TemplateId(pub u32);

/// A module that declares types, as `Types::module` numbers it.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct ModuleId(pub u32);

/// A generic record, enum or newtype. Each instantiation, such as
/// `Pair[Int, String]`, is an ordinary nominal type whose definition is the
/// template's with the arguments substituted.
pub struct Template {
    pub name: String,
    pub params: Vec<Ty>,
    /// Filled in once the declaration is resolved.
    pub kind: Option<AdtKind>,
    /// `@secret`, for all its instances.
    pub secret: bool,
    /// The module that declares it, for all its instances.
    pub module: Option<ModuleId>,
}

/// The body and signature of a closure expression (11.8). Its type is an
/// anonymous record of captures, generic over the enclosing function's type
/// parameters; `params` and `result` may mention them.
#[derive(Clone)]
pub struct ClosureInfo {
    /// The `FnId` of the body, whose first parameter is the closure itself.
    pub body: u32,
    pub params: Vec<Ty>,
    pub result: Ty,
    pub variadic: bool,
    /// How each parameter is passed (16.3).
    pub modes: Vec<Mode>,
    /// Whether the body changes a capture, so calls need a `var` closure
    /// (`CallMut`) and it cannot become a `fn(...)` value.
    pub mutates: bool,
    /// Whether the body gives a capture away, so a call consumes it
    /// (`CallOnce`) and it cannot become a `fn(...)` value.
    pub once: bool,
    /// `unsafe (...) { ... }`: calls need an `unsafe` region (16.12).
    pub is_unsafe: bool,
    /// Whether it is what a function's name stands for where a function is
    /// expected, as `String.toUpper` (11.7), which a constant can hold.
    pub named: bool,
}

/// What an intrinsic cursor of a map or set yields (10.17): such cursors
/// implement `Iterator` without source.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum CursorKind {
    Entries,
    Keys,
    Values,
}

/// A type parameter and the closed capabilities its bounds grant.
#[derive(Clone)]
pub struct ParamDef {
    pub name: String,
    pub equatable: bool,
    pub key: bool,
    /// `Copy` (8.10).
    pub copy: bool,
    /// Declared `Send` or `Share` (16.13), which an argument must then be.
    pub send: bool,
    pub share: bool,
}

#[derive(Clone)]
pub enum AdtKind {
    Record(Vec<Field>),
    /// `type Name = T`: a nominal wrapper with the same representation as `T`.
    Newtype(Ty),
    Enum(Vec<Variant>),
}

impl AdtKind {
    /// The types of what a value holds.
    pub fn parts(&self) -> Vec<Ty> {
        match self {
            AdtKind::Record(fields) => fields.iter().map(|f| f.ty).collect(),
            AdtKind::Newtype(inner) => vec![*inner],
            AdtKind::Enum(variants) => variants.iter().flat_map(|v| v.payload.types()).collect(),
        }
    }
}

#[derive(Clone)]
pub struct Variant {
    pub name: String,
    pub payload: Payload,
}

#[derive(Clone)]
pub enum Payload {
    Unit,
    Tuple(Vec<Ty>),
    Record(Vec<Field>),
}

impl Payload {
    pub fn types(&self) -> Vec<Ty> {
        match self {
            Payload::Unit => Vec::new(),
            Payload::Tuple(items) => items.clone(),
            Payload::Record(fields) => fields.iter().map(|f| f.ty).collect(),
        }
    }

    /// Each part with the step a path takes to it, which only a field has.
    pub fn steps(&self) -> Vec<(String, Ty)> {
        match self {
            Payload::Record(fields) => fields.iter().map(|f| (f.name.clone(), f.ty)).collect(),
            payload => payload.types().into_iter().map(|ty| (String::new(), ty)).collect(),
        }
    }
}

#[derive(Clone)]
pub struct Field {
    pub name: String,
    pub ty: Ty,
    /// Declared `priv`: other modules and reflection do not see it.
    pub private: bool,
    /// `@secret`: the tools show `<secret>` for it.
    pub secret: bool,
}

fn read<T>(lock: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(|e| e.into_inner())
}

fn write<T>(lock: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(|e| e.into_inner())
}

pub struct Types {
    kinds: Vec<TyKind>,
    /// How deep each type is and how many parts it has, written out.
    measures: Vec<Measure>,
    map: HashMap<TyKind, Ty>,
    adts: Vec<AdtDef>,
    params: Vec<ParamDef>,
    templates: Vec<Template>,
    instances: HashMap<(TemplateId, Vec<Ty>), Ty>,
    /// Instances created before their template was defined, and the type
    /// whose definition needed each, the outermost.
    pending: Vec<(AdtId, Option<Ty>)>,
    closures: HashMap<TemplateId, ClosureInfo>,
    cursors: HashMap<TemplateId, CursorKind>,
    opaques: Vec<OpaqueDef>,
    /// The type arguments that passed the bound.
    pub past_bound: Vec<PastBound>,
    /// The instances whose definitions are being made, one inside another,
    /// and whether one of them passed the bound, which ends them all: a type
    /// that contains itself twice has twice as many at each level.
    making: Vec<Ty>,
    stopped: bool,
    /// How many times the bound the arguments of a type may be: 1 but where
    /// generic code is copied, whose own arguments are held to it.
    pub slack: u32,
    /// What these ask of a type, kept; the code generator asks them on
    /// every core.
    reaches: RwLock<HashMap<(Ty, Ty), bool>>,
    /// A type whose values are larger than code can reach into, which the
    /// build found as it laid them out.
    pub too_large: std::sync::OnceLock<Ty>,
    needs_drop: RwLock<HashMap<Ty, bool>>,
    can_cycle: RwLock<HashMap<Ty, bool>>,
    holds_outside: RwLock<HashMap<Ty, bool>>,
    /// Whether a type is `Copy`; and whether it is `Share`, or `Send`: a
    /// program asks it of each part of a type for every type that holds it.
    /// Forgotten when a type asked about may be defined, or a parameter
    /// changes what it asks.
    copies: RwLock<FastMap<Ty, bool>>,
    capable: RwLock<FastMap<(Ty, bool), bool>>,
    /// Whether the program has a `Vector[T]` or a `Mask[T]`, without which
    /// nothing gives one a width or checks where it is kept (18.11).
    pub widest: bool,
    /// Standard library types with an intrinsic `Display`.
    pub shown: HashMap<Ty, Shown>,
    /// The `extern type`s, laid out as C lays out their structs.
    pub foreign: HashMap<AdtId, CLayout>,
    /// The paths of the modules that declare types, as `std.json`.
    modules: Vec<String>,
}

/// How an `extern type` is laid out: C's rules, without padding when
/// `packed`, aligned to at least `align`, every field at offset 0 when a
/// `union`; `opaque` when it has no body and only a pointer can refer to it.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct CLayout {
    pub packed: bool,
    pub align: u32,
    pub union: bool,
    pub opaque: bool,
}

/// How a standard library type displays.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Shown {
    /// An error enum: its variant in words, such as `not found`.
    Words,
    /// `std.time.Duration`, as Go writes it.
    Duration,
    /// `std.time.DateTime`, in RFC 3339.
    DateTime,
    /// `std.process.ProcessError`: words, or the exit code that failed.
    ProcessError,
}

/// The depth and the parts beyond which a type argument is one that grows
/// without end. Both, as `(T, T)` doubles the parts at each level, and
/// `Array[T]` adds one.
pub const MAX_DEPTH: u32 = 40;
pub const MAX_PARTS: u32 = 10_000;

/// How deep a type is and how many parts it has, as it is written: a part
/// that it holds twice counts twice.
#[derive(Copy, Clone, Debug)]
pub struct Measure {
    pub depth: u32,
    pub parts: u32,
}

/// A generic type given an argument past the bound.
#[derive(Copy, Clone)]
pub struct PastBound {
    /// The type that grows, or the one given the argument if none does.
    pub template: TemplateId,
    /// Whether it contains itself with ever larger arguments.
    pub grows: bool,
    /// Whether the argument is too deep, or has too many parts.
    pub deep: bool,
    /// The type whose definition needed it, the outermost.
    pub within: Option<Ty>,
}

impl Ty {
    pub const ERROR: Ty = Ty(0);
    pub const UNIT: Ty = Ty(1);
    pub const NEVER: Ty = Ty(2);
    pub const BOOL: Ty = Ty(3);
    pub const STRING: Ty = Ty(4);
    pub const INT: Ty = Ty(5 + 3);
    pub const CHAR: Ty = Ty(13);
    pub const BYTE: Ty = Ty(14);
    pub const F32: Ty = Ty(15);
    pub const F64: Ty = Ty(16);

    /// Interned first: the integers of 8 to 64 bits after `String`, and
    /// those of 128 after `Float`.
    pub fn int(int: IntTy) -> Ty {
        match int {
            IntTy::I128 => Ty(17),
            IntTy::U128 => Ty(18),
            _ => Ty(5 + IntTy::ALL.iter().position(|&i| i == int).unwrap() as u32),
        }
    }
}

impl Default for Types {
    fn default() -> Types {
        let mut types = Types {
            kinds: Vec::new(),
            measures: Vec::new(),
            map: HashMap::new(),
            adts: Vec::new(),
            params: Vec::new(),
            templates: Vec::new(),
            instances: HashMap::new(),
            pending: Vec::new(),
            closures: HashMap::new(),
            cursors: HashMap::new(),
            opaques: Vec::new(),
            past_bound: Vec::new(),
            making: Vec::new(),
            stopped: false,
            slack: 1,
            reaches: RwLock::default(),
            too_large: std::sync::OnceLock::new(),
            needs_drop: RwLock::default(),
            can_cycle: RwLock::default(),
            holds_outside: RwLock::default(),
            copies: RwLock::default(),
            capable: RwLock::default(),
            widest: false,
            shown: HashMap::new(),
            foreign: HashMap::new(),
            modules: Vec::new(),
        };
        for kind in [TyKind::Error, TyKind::Unit, TyKind::Never, TyKind::Bool, TyKind::String] {
            types.intern(kind);
        }
        for int in &IntTy::ALL[..8] {
            types.intern(TyKind::Int(*int));
        }
        for kind in [TyKind::Char, TyKind::Byte, TyKind::Float(FloatTy::F32), TyKind::Float(FloatTy::F64)] {
            types.intern(kind);
        }
        for int in [IntTy::I128, IntTy::U128] {
            types.intern(TyKind::Int(int));
        }
        types
    }
}

/// A type of the library that the compiler has, `time.Duration`, with where it
/// is declared.
fn library(name: &str) -> String {
    match name.split_once('.') {
        Some((module, _)) => crate::modules::placed(&format!("std.{module}"), name),
        None => name.to_string(),
    }
}

impl Types {
    pub fn intern(&mut self, kind: TyKind) -> Ty {
        if let Some(&ty) = self.map.get(&kind) {
            return ty;
        }
        let ty = Ty(self.kinds.len() as u32);
        self.widest |= matches!(kind, TyKind::Vector(Width::Widest, _) | TyKind::Mask(Width::Widest, _));
        let measure = match &kind {
            TyKind::Tuple(items) | TyKind::Union(items) | TyKind::Opaque(_, items) => self.around(items),
            TyKind::Option(t)
            | TyKind::Array(t)
            | TyKind::Deque(t)
            | TyKind::Set(t)
            | TyKind::Handle(_, t)
            | TyKind::CArray(t, _)
            | TyKind::Pointer(t) => self.around(&[*t]),
            TyKind::Result(a, b) | TyKind::Map(a, b) => self.around(&[*a, *b]),
            TyKind::Fn(params, result, ..) | TyKind::CFn(params, result, _) => {
                self.around(&[params.as_slice(), &[*result]].concat())
            }
            // An instance takes its own once its arguments are known.
            _ => self.around(&[]),
        };
        self.measures.push(measure);
        self.kinds.push(kind.clone());
        self.map.insert(kind, ty);
        ty
    }

    /// The measure of a type made of `parts`.
    fn around(&self, parts: &[Ty]) -> Measure {
        parts.iter().map(|&part| self.measure(part)).fold(Measure { depth: 1, parts: 1 }, |all, part| Measure {
            depth: all.depth.max(part.depth.saturating_add(1)),
            parts: all.parts.saturating_add(part.parts),
        })
    }

    pub fn measure(&self, ty: Ty) -> Measure {
        self.measures[ty.0 as usize]
    }

    /// Whether `ty`, as a type argument, passes the bound.
    pub fn passes_bound(&self, ty: Ty, slack: u32) -> bool {
        let Measure { depth, parts } = self.measure(ty);
        depth > MAX_DEPTH * slack || parts > MAX_PARTS * slack
    }

    /// The union of `members` (9.5): nested unions are flattened, `Never`
    /// and duplicates are removed, and the order is canonical, so `A | B`
    /// and `B | A` are the same type. A single member is the member itself.
    pub fn union(&mut self, members: &[Ty]) -> Ty {
        let mut flat = Vec::new();
        for &member in members {
            match self.kind(member) {
                TyKind::Union(inner) => flat.extend(inner.iter().copied()),
                TyKind::Never => {}
                _ => flat.push(member),
            }
        }
        flat.sort_by_cached_key(|&t| (self.display(t), t.0));
        flat.dedup();
        match flat.as_slice() {
            [] => Ty::NEVER,
            [single] => *single,
            _ => self.intern(TyKind::Union(flat)),
        }
    }

    /// The members of a union, or `None` for other types.
    pub fn members(&self, ty: Ty) -> Option<&[Ty]> {
        match self.kind(ty) {
            TyKind::Union(members) => Some(members),
            _ => None,
        }
    }

    /// An already interned type.
    pub fn lookup(&self, kind: &TyKind) -> Option<Ty> {
        self.map.get(kind).copied()
    }

    pub fn kind(&self, ty: Ty) -> &TyKind {
        &self.kinds[ty.0 as usize]
    }

    /// Whether a number converts to another numeric type (8.6 of the
    /// language): `Some(true)` when the conversion can fail, `None` when
    /// there is none.
    pub fn numeric_conversion(&self, from: Ty, to: Ty) -> Option<bool> {
        let range = |ty: Ty| match self.kind(ty) {
            TyKind::Int(int) => Some((int.min(), int.max())),
            TyKind::Byte => Some((0, 255)),
            _ => None,
        };
        let float = |ty: Ty| matches!(self.kind(ty), TyKind::Float(_));
        match (range(from), range(to)) {
            (Some((from_min, from_max)), Some((to_min, to_max))) => Some(from_min < to_min || from_max > to_max),
            // The highest `UInt128`s are beyond `Float32` (18.6).
            (Some((_, from_max)), None) if float(to) => Some(to == Ty::F32 && from_max > f32::MAX as u128),
            (None, Some(_)) if float(from) => Some(true),
            (None, None) if float(from) && float(to) => Some(from == Ty::F64 && to == Ty::F32),
            _ => None,
        }
    }

    /// Every type there is.
    pub fn all(&self) -> impl Iterator<Item = Ty> + use<> {
        (0..self.kinds.len() as u32).map(Ty)
    }

    /// Declares a nominal type; its definition is filled in by `define_adt`.
    pub fn declare_adt(&mut self, name: String) -> (AdtId, Ty) {
        let id = AdtId(self.adts.len() as u32);
        self.adts.push(AdtDef { name, kind: AdtKind::Record(Vec::new()), instance: None, secret: false, module: None });
        (id, self.intern(TyKind::Adt(id)))
    }

    /// Marks a type `@secret`.
    pub fn hide_adt(&mut self, id: AdtId) {
        self.adts[id.0 as usize].secret = true;
    }

    /// Marks a generic type `@secret`.
    pub fn hide_template(&mut self, id: TemplateId) {
        self.templates[id.0 as usize].secret = true;
    }

    /// The number of the module at `path`, as `std.json`.
    pub fn module(&mut self, path: &str) -> ModuleId {
        let index = self.modules.iter().position(|m| m == path).unwrap_or_else(|| {
            self.modules.push(path.to_string());
            self.modules.len() - 1
        });
        ModuleId(index as u32)
    }

    /// The path of the module numbered `id`, as `std.json`.
    pub fn module_path(&self, id: ModuleId) -> &str {
        &self.modules[id.0 as usize]
    }

    /// The number of the module at `path`, when it declares types.
    pub fn declaring(&self, path: &str) -> Option<ModuleId> {
        self.modules.iter().position(|m| m == path).map(|index| ModuleId(index as u32))
    }

    /// Says which module declares a type, and a generic type's instances.
    pub fn place_adt(&mut self, id: AdtId, module: ModuleId) {
        self.adts[id.0 as usize].module = Some(module);
    }

    pub fn place_template(&mut self, id: TemplateId, module: ModuleId) {
        self.templates[id.0 as usize].module = Some(module);
    }

    /// Whether the tools hide the values of a type: it is `@secret`, or a
    /// newtype of one.
    pub fn secret(&self, ty: Ty) -> bool {
        let TyKind::Adt(id) = *self.kind(ty) else { return false };
        let adt = self.adt(id);
        adt.secret || matches!(adt.kind, AdtKind::Newtype(inner) if self.secret(inner))
    }

    /// Whether the program marks anything `@secret`.
    pub fn any_secret(&self) -> bool {
        let hidden = |fields: &[Field]| fields.iter().any(|f| f.secret);
        self.adts.iter().any(|adt| {
            adt.secret
                || match &adt.kind {
                    AdtKind::Record(fields) => hidden(fields),
                    AdtKind::Enum(variants) => {
                        variants.iter().any(|v| matches!(&v.payload, Payload::Record(fields) if hidden(fields)))
                    }
                    AdtKind::Newtype(_) => false,
                }
        })
    }

    pub fn define_adt(&mut self, id: AdtId, kind: AdtKind) {
        self.adts[id.0 as usize].kind = kind;
        self.reaches.get_mut().unwrap_or_else(|e| e.into_inner()).clear();
        self.needs_drop.get_mut().unwrap_or_else(|e| e.into_inner()).clear();
        self.capable_changes();
    }

    fn capable_changes(&mut self) {
        self.copies.get_mut().unwrap_or_else(|e| e.into_inner()).clear();
        self.capable.get_mut().unwrap_or_else(|e| e.into_inner()).clear();
    }

    pub fn adt(&self, id: AdtId) -> &AdtDef {
        &self.adts[id.0 as usize]
    }

    /// The name a pattern uses for a nominal type: a generic type's own
    /// name for its instances.
    pub fn pattern_name(&self, id: AdtId) -> &str {
        match &self.adts[id.0 as usize].instance {
            Some((template, _)) => &self.templates[template.0 as usize].name,
            None => &self.adts[id.0 as usize].name,
        }
    }

    pub fn declare_param(&mut self, name: String) -> Ty {
        self.params.push(ParamDef { name, equatable: false, key: false, copy: false, send: false, share: false });
        self.intern(TyKind::Param(self.params.len() as u32 - 1))
    }

    pub fn param(&self, ty: Ty) -> Option<&ParamDef> {
        match self.kind(ty) {
            TyKind::Param(index) => Some(&self.params[*index as usize]),
            _ => None,
        }
    }

    pub fn param_mut(&mut self, ty: Ty) -> &mut ParamDef {
        let TyKind::Param(index) = *self.kind(ty) else { panic!("not a type parameter") };
        self.capable_changes();
        &mut self.params[index as usize]
    }

    pub fn declare_template(&mut self, name: String, params: Vec<Ty>) -> TemplateId {
        self.templates.push(Template { name, params, kind: None, secret: false, module: None });
        TemplateId(self.templates.len() as u32 - 1)
    }

    pub fn template(&self, id: TemplateId) -> &Template {
        &self.templates[id.0 as usize]
    }

    /// Defines a template and every instance already created from it.
    pub fn define_template(&mut self, id: TemplateId, kind: AdtKind) {
        self.templates[id.0 as usize].kind = Some(kind);
        for (adt, within) in std::mem::take(&mut self.pending) {
            match self.adts[adt.0 as usize].instance {
                Some((template, _)) if template == id => {
                    self.capable_changes();
                    self.making.extend(within);
                    self.define_instance(adt);
                    self.making.clear();
                    self.stopped = false;
                }
                _ => self.pending.push((adt, within)),
            }
        }
    }

    pub fn declare_opaque(&mut self, name: String, generics: Vec<Ty>, carrier: Ty) -> Ty {
        self.opaques.push(OpaqueDef { name, generics: generics.clone(), carrier, witness: None });
        self.intern(TyKind::Opaque(self.opaques.len() as u32 - 1, generics))
    }

    pub fn opaque(&self, ty: Ty) -> Option<(&OpaqueDef, &[Ty])> {
        match self.kind(ty) {
            TyKind::Opaque(id, args) => Some((&self.opaques[*id as usize], args)),
            _ => None,
        }
    }

    pub fn set_witness(&mut self, ty: Ty, witness: Ty) {
        let TyKind::Opaque(id, _) = *self.kind(ty) else { panic!("not an opaque type") };
        self.opaques[id as usize].witness = Some(witness);
    }

    /// `ty` with every opaque result replaced by its witness, for
    /// monomorphized code.
    pub fn reveal(&mut self, ty: Ty) -> Ty {
        let mut found = Vec::new();
        self.opaques_in(ty, &mut found);
        if found.is_empty() {
            return ty;
        }
        let mut map = HashMap::new();
        for opaque in found {
            let TyKind::Opaque(id, args) = self.kind(opaque).clone() else { unreachable!() };
            let def = &self.opaques[id as usize];
            let (generics, witness) = (def.generics.clone(), def.witness.expect("checked bodies have witnesses"));
            let inner: HashMap<Ty, Ty> = generics.into_iter().zip(args).collect();
            let witness = self.subst(witness, &inner);
            let witness = self.reveal(witness);
            map.insert(opaque, witness);
        }
        self.replace(ty, &map)
    }

    /// The definitions of the records, enums and newtypes whose parts hold
    /// an opaque result, with its witness instead, as monomorphized code
    /// needs: the closure that captures a value of an `impl Trait` holds one.
    pub fn reveal_definitions(&mut self) {
        for index in 0..self.adts.len() {
            let kind = self.adts[index].kind.clone();
            let mut found = Vec::new();
            kind.parts().iter().for_each(|&part| self.opaques_in(part, &mut found));
            // An opaque of a body that was not checked has no witness, and
            // nothing compiled holds it.
            let known = |types: &Self, opaque: Ty| matches!(types.kind(opaque), TyKind::Opaque(id, _) if types.opaques[*id as usize].witness.is_some());
            if found.is_empty() || !found.iter().all(|&opaque| known(self, opaque)) {
                continue;
            }
            let field = |types: &mut Self, f: &Field| Field { ty: types.reveal(f.ty), ..f.clone() };
            let revealed = match kind {
                AdtKind::Record(fields) => AdtKind::Record(fields.iter().map(|f| field(self, f)).collect()),
                AdtKind::Newtype(inner) => AdtKind::Newtype(self.reveal(inner)),
                AdtKind::Enum(variants) => AdtKind::Enum(
                    variants
                        .into_iter()
                        .map(|v| {
                            let payload = match v.payload {
                                Payload::Unit => Payload::Unit,
                                Payload::Tuple(types) => {
                                    Payload::Tuple(types.into_iter().map(|t| self.reveal(t)).collect())
                                }
                                Payload::Record(fields) => {
                                    Payload::Record(fields.iter().map(|f| field(self, f)).collect())
                                }
                            };
                            Variant { payload, ..v }
                        })
                        .collect(),
                ),
            };
            self.define_adt(AdtId(index as u32), revealed);
        }
    }

    /// The opaque results `ty` mentions, but for those in their arguments.
    fn opaques_in(&self, ty: Ty, out: &mut Vec<Ty>) {
        self.each_part(ty, &mut |part| {
            let opaque = self.opaque(part).is_some();
            if opaque {
                out.push(part);
            }
            !opaque
        });
    }

    /// The type parameters left in the witness of the opaque result `id`
    /// once those it mentions are replaced by theirs. A result met again on
    /// the way there holds itself, and `reveal` would never end: `endless`
    /// takes the results from it back to it.
    pub fn witness_params(
        &self,
        id: u32,
        path: &mut Vec<u32>,
        known: &mut HashMap<u32, HashSet<Ty>>,
        endless: &mut Vec<Vec<u32>>,
    ) -> HashSet<Ty> {
        if let Some(at) = path.iter().position(|&outer| outer == id) {
            endless.push(path[at..].to_vec());
            return HashSet::new();
        }
        if let Some(params) = known.get(&id) {
            return params.clone();
        }
        path.push(id);
        let mut params = HashSet::new();
        let mut parts: Vec<Ty> = self.opaques[id as usize].witness.into_iter().collect();
        while let Some(part) = parts.pop() {
            self.each_part(part, &mut |part| match self.kind(part) {
                TyKind::Param(_) => {
                    params.insert(part);
                    true
                }
                // An argument that the witness leaves out is not held.
                TyKind::Opaque(inner, args) => {
                    let kept = self.witness_params(*inner, path, known, endless);
                    let generics = &self.opaques[*inner as usize].generics;
                    parts.extend(generics.iter().zip(args).filter(|(g, _)| kept.contains(g)).map(|(_, &arg)| arg));
                    false
                }
                _ => true,
            });
        }
        path.pop();
        known.insert(id, params.clone());
        params
    }

    /// `ty` with whole types replaced according to `map`.
    fn replace(&mut self, ty: Ty, map: &HashMap<Ty, Ty>) -> Ty {
        if let Some(&to) = map.get(&ty) {
            return to;
        }
        let each =
            |types: &mut Self, items: &[Ty]| -> Vec<Ty> { items.iter().map(|&t| types.replace(t, map)).collect() };
        match self.kind(ty).clone() {
            TyKind::Tuple(items) => {
                let items = each(self, &items);
                self.intern(TyKind::Tuple(items))
            }
            TyKind::Union(items) => {
                let items = each(self, &items);
                self.union(&items)
            }
            TyKind::Fn(params, result, variadic, modes, is_unsafe) => {
                let params = each(self, &params);
                let result = self.replace(result, map);
                self.intern(TyKind::Fn(params, result, variadic, modes, is_unsafe))
            }
            TyKind::CFn(params, result, variadic) => {
                let params = each(self, &params);
                let result = self.replace(result, map);
                self.intern(TyKind::CFn(params, result, variadic))
            }
            TyKind::Option(t) => {
                let t = self.replace(t, map);
                self.intern(TyKind::Option(t))
            }
            TyKind::Array(t) => {
                let t = self.replace(t, map);
                self.intern(TyKind::Array(t))
            }
            TyKind::Pointer(t) => {
                let t = self.replace(t, map);
                self.intern(TyKind::Pointer(t))
            }
            TyKind::CArray(t, count) => {
                let t = self.replace(t, map);
                self.intern(TyKind::CArray(t, count))
            }
            TyKind::Deque(t) => {
                let t = self.replace(t, map);
                self.intern(TyKind::Deque(t))
            }
            TyKind::Set(t) => {
                let t = self.replace(t, map);
                self.intern(TyKind::Set(t))
            }
            TyKind::Handle(handle, t) => {
                let t = self.replace(t, map);
                self.handle(handle, t)
            }
            TyKind::Result(a, b) => {
                let (a, b) = (self.replace(a, map), self.replace(b, map));
                self.intern(TyKind::Result(a, b))
            }
            TyKind::Map(a, b) => {
                let (a, b) = (self.replace(a, map), self.replace(b, map));
                self.intern(TyKind::Tuple(vec![a, b]));
                self.intern(TyKind::Option(b));
                self.intern(TyKind::Map(a, b))
            }
            TyKind::Adt(id) => match self.adts[id.0 as usize].instance.clone() {
                Some((template, args)) => {
                    let args = each(self, &args);
                    self.instantiate(template, args)
                }
                None => ty,
            },
            _ => ty,
        }
    }

    pub fn declare_cursor(&mut self, template: TemplateId, kind: CursorKind) {
        self.cursors.insert(template, kind);
    }

    /// What the intrinsic cursor of type `ty` yields, if it is one.
    pub fn cursor(&self, ty: Ty) -> Option<CursorKind> {
        self.cursors.get(&self.instance_of(ty)?.0).copied()
    }

    pub fn declare_closure(&mut self, template: TemplateId, info: ClosureInfo) {
        self.closures.insert(template, info);
    }

    pub fn closure_info_mut(&mut self, template: TemplateId) -> &mut ClosureInfo {
        self.closures.get_mut(&template).expect("a closure template")
    }

    /// How many templates are declared, for `forget_closures`.
    pub fn template_count(&self) -> usize {
        self.templates.len()
    }

    /// Forgets the closures of the templates declared from `since` on: a
    /// check whose result is dropped made them, and the indices of their
    /// bodies go to the closures that the next check makes.
    pub fn forget_closures(&mut self, since: usize) {
        self.closures.retain(|template, _| (template.0 as usize) < since);
    }

    /// The body of each closure, by its template, in the order declared.
    pub fn closure_bodies(&self) -> Vec<(TemplateId, u32)> {
        (0..self.templates.len() as u32)
            .filter_map(|t| self.closures.get(&TemplateId(t)).map(|info| (TemplateId(t), info.body)))
            .collect()
    }

    /// The body of the closure of type `ty`.
    pub fn closure_body(&self, ty: Ty) -> Option<u32> {
        let (template, _) = self.instance_of(ty)?;
        self.closures.get(&template).map(|info| info.body)
    }

    /// For the type of a closure: its body and its signature with the
    /// enclosing type parameters replaced by the instance's arguments.
    /// Whether `ty` is the type of a closure.
    /// Whether a call of the closure whose type this is changes its
    /// captures, and whether it gives them away.
    pub fn closure_calls(&self, ty: Ty) -> Option<(bool, bool)> {
        let (template, _) = self.instance_of(ty)?;
        self.closures.get(&template).map(|info| (info.mutates, info.once))
    }

    /// What a closure captures, by its type.
    pub fn captures(&self, ty: Ty) -> &[Field] {
        match self.kind(ty) {
            TyKind::Adt(id) if self.is_closure(ty) => match &self.adt(*id).kind {
                AdtKind::Record(fields) => fields,
                _ => &[],
            },
            _ => &[],
        }
    }

    /// Whether a type is that of the closure a function's name stands for.
    pub fn names_function(&self, ty: Ty) -> bool {
        self.instance_of(ty).and_then(|(template, _)| self.closures.get(&template)).is_some_and(|info| info.named)
    }

    pub fn is_closure(&self, ty: Ty) -> bool {
        match self.kind(ty) {
            TyKind::Adt(id) => {
                matches!(self.adt(*id).instance, Some((template, _)) if self.closures.contains_key(&template))
            }
            _ => false,
        }
    }

    pub fn closure(&mut self, ty: Ty) -> Option<(u32, Vec<Ty>, ClosureInfo)> {
        let (template, args) = self.instance_of(ty)?;
        let mut info = self.closures.get(&template)?.clone();
        let args = args.to_vec();
        let map: HashMap<Ty, Ty> =
            self.templates[template.0 as usize].params.iter().copied().zip(args.iter().copied()).collect();
        info.params = info.params.iter().map(|&p| self.subst(p, &map)).collect();
        info.result = self.subst(info.result, &map);
        Some((info.body, args, info))
    }

    /// `Join[T]`, `Group[T]`, `Sender[T]` or `Receiver[T]`. Lowering a
    /// group's `wait` needs `T?` too.
    pub fn handle(&mut self, handle: Handle, ty: Ty) -> Ty {
        if handle == Handle::Group {
            self.intern(TyKind::Option(ty));
        }
        self.intern(TyKind::Handle(handle, ty))
    }

    /// The result of a task handle's type, `T` in `Join[T]`.
    pub fn handle_result(&self, ty: Ty) -> Ty {
        match self.kind(ty) {
            TyKind::Handle(_, result) => *result,
            _ => Ty::ERROR,
        }
    }

    /// The template and arguments of an instance of a generic type.
    pub fn instance_of(&self, ty: Ty) -> Option<(TemplateId, &[Ty])> {
        match self.kind(ty) {
            TyKind::Adt(id) => self.adts[id.0 as usize].instance.as_ref().map(|(t, args)| (*t, args.as_slice())),
            _ => None,
        }
    }

    /// `Template[args]`, created on first use.
    pub fn instantiate(&mut self, template: TemplateId, args: Vec<Ty>) -> Ty {
        if let Some(&ty) = self.instances.get(&(template, args.clone())) {
            return ty;
        }
        if self.stopped {
            return Ty::ERROR;
        }
        if args.iter().any(|&a| self.passes_bound(a, self.slack)) {
            let past = self.past_bound(template, &args);
            if !(past.grows && self.past_bound.iter().any(|told| told.grows && told.template == past.template)) {
                self.past_bound.push(past);
            }
            self.stopped = !self.making.is_empty();
            return Ty::ERROR;
        }
        let shown: Vec<String> = args.iter().map(|&a| self.display(a)).collect();
        let name = format!("{}[{}]", self.templates[template.0 as usize].name, shown.join(", "));
        let (id, ty) = self.declare_adt(name);
        self.measures[ty.0 as usize] = self.around(&args);
        self.adts[id.0 as usize].instance = Some((template, args.clone()));
        self.adts[id.0 as usize].secret = self.templates[template.0 as usize].secret;
        self.adts[id.0 as usize].module = self.templates[template.0 as usize].module;
        self.instances.insert((template, args), ty);
        if self.templates[template.0 as usize].kind.is_some() {
            self.define_instance(id);
        } else {
            self.pending.push((id, self.making.first().copied()));
        }
        ty
    }

    /// What passed the bound as `template` was given `args`: the innermost
    /// type being made that is there twice, with more parts the second time,
    /// grows. The one given them may be another that it holds.
    fn past_bound(&self, template: TemplateId, args: &[Ty]) -> PastBound {
        let mut made: Vec<(TemplateId, u32)> =
            self.making.iter().filter_map(|&ty| Some((self.instance_of(ty)?.0, self.measure(ty).parts))).collect();
        made.push((template, self.around(args).parts));
        let twice = |&at: &usize| made[..at].iter().any(|&(before, parts)| before == made[at].0 && parts < made[at].1);
        let grown = (0..made.len()).rev().find(twice);
        PastBound {
            template: grown.map_or(template, |at| made[at].0),
            grows: grown.is_some(),
            deep: self.too_deep(args),
            within: self.making.first().copied(),
        }
    }

    /// Whether what passes the bound in `args` is a depth.
    pub fn too_deep(&self, args: &[Ty]) -> bool {
        args.iter().any(|&arg| self.measure(arg).depth > MAX_DEPTH)
    }

    fn define_instance(&mut self, id: AdtId) {
        let (template, args) = self.adts[id.0 as usize].instance.clone().unwrap();
        let template = &self.templates[template.0 as usize];
        let map: HashMap<Ty, Ty> = template.params.iter().copied().zip(args).collect();
        let kind = template.kind.clone().unwrap();
        let ty = self.intern(TyKind::Adt(id));
        self.making.push(ty);
        let kind = match kind {
            AdtKind::Newtype(inner) => AdtKind::Newtype(self.subst(inner, &map)),
            AdtKind::Record(fields) => AdtKind::Record(self.subst_fields(fields, &map)),
            AdtKind::Enum(variants) => AdtKind::Enum(
                variants
                    .into_iter()
                    .map(|v| Variant {
                        name: v.name,
                        payload: match v.payload {
                            Payload::Unit => Payload::Unit,
                            Payload::Tuple(items) => {
                                Payload::Tuple(items.iter().map(|&t| self.subst(t, &map)).collect())
                            }
                            Payload::Record(fields) => Payload::Record(self.subst_fields(fields, &map)),
                        },
                    })
                    .collect(),
            ),
        };
        self.making.pop();
        self.stopped &= !self.making.is_empty();
        self.define_adt(id, kind);
    }

    fn subst_fields(&mut self, fields: Vec<Field>, map: &HashMap<Ty, Ty>) -> Vec<Field> {
        fields.into_iter().map(|f| Field { ty: self.subst(f.ty, map), ..f }).collect()
    }

    /// `ty` with type parameters replaced according to `map`.
    pub fn subst(&mut self, ty: Ty, map: &HashMap<Ty, Ty>) -> Ty {
        if map.is_empty() {
            return ty;
        }
        let each = |types: &mut Self, items: &[Ty]| -> Vec<Ty> { items.iter().map(|&t| types.subst(t, map)).collect() };
        match self.kind(ty).clone() {
            // And `Vector[T]` given its width (18.11).
            TyKind::Param(_) | TyKind::Vector(..) | TyKind::Mask(..) => map.get(&ty).copied().unwrap_or(ty),
            TyKind::Tuple(items) => {
                let items = each(self, &items);
                self.intern(TyKind::Tuple(items))
            }
            TyKind::Option(inner) => {
                let inner = self.subst(inner, map);
                self.intern(TyKind::Option(inner))
            }
            TyKind::Result(ok, err) => {
                let (ok, err) = (self.subst(ok, map), self.subst(err, map));
                self.intern(TyKind::Result(ok, err))
            }
            TyKind::Array(element) => {
                let element = self.subst(element, map);
                self.intern(TyKind::Array(element))
            }
            TyKind::Pointer(element) => {
                let element = self.subst(element, map);
                self.intern(TyKind::Pointer(element))
            }
            TyKind::CArray(element, count) => {
                let element = self.subst(element, map);
                self.intern(TyKind::CArray(element, count))
            }
            TyKind::Deque(element) => {
                let element = self.subst(element, map);
                self.intern(TyKind::Deque(element))
            }
            TyKind::Set(element) => {
                let element = self.subst(element, map);
                self.intern(TyKind::Set(element))
            }
            TyKind::Handle(handle, element) => {
                let element = self.subst(element, map);
                self.handle(handle, element)
            }
            TyKind::Map(key, value) => {
                let (key, value) = (self.subst(key, map), self.subst(value, map));
                // Lowering needs the entry tuple and the `V?` of lookups.
                self.intern(TyKind::Tuple(vec![key, value]));
                self.intern(TyKind::Option(value));
                self.intern(TyKind::Map(key, value))
            }
            TyKind::Union(members) => {
                let members = each(self, &members);
                self.union(&members)
            }
            TyKind::Fn(params, result, variadic, modes, is_unsafe) => {
                let params = each(self, &params);
                let result = self.subst(result, map);
                self.intern(TyKind::Fn(params, result, variadic, modes, is_unsafe))
            }
            TyKind::CFn(params, result, variadic) => {
                let params = each(self, &params);
                let result = self.subst(result, map);
                self.intern(TyKind::CFn(params, result, variadic))
            }
            TyKind::Opaque(id, args) => {
                let args = each(self, &args);
                self.intern(TyKind::Opaque(id, args))
            }
            TyKind::Adt(id) => match self.adts[id.0 as usize].instance.clone() {
                Some((template, args)) => {
                    let args = each(self, &args);
                    self.instantiate(template, args)
                }
                None => ty,
            },
            _ => ty,
        }
    }

    /// Whether `pattern` matches `actual` when the parameters in `vars` are
    /// bound consistently in `map`; selects implementations (12.6).
    pub fn matches(&self, pattern: Ty, actual: Ty, vars: &[Ty], map: &mut HashMap<Ty, Ty>) -> bool {
        self.compare([(pattern, actual)], vars, map, false)
    }

    /// Whether `a` and `b` become equal for some binding of the parameters
    /// in `vars` on either side (9.5, 12.6).
    pub fn unify_both(&self, a: Ty, b: Ty, vars: &[Ty], map: &mut HashMap<Ty, Ty>) -> bool {
        self.compare([(a, b)], vars, map, true)
    }

    /// The target may constrain a parameter in a trait argument (12.6).
    /// Resolve their unions together, after comparing the ordered parts.
    pub fn unify_pairs(&self, pairs: impl IntoIterator<Item = (Ty, Ty)>, vars: &[Ty]) -> bool {
        self.compare(pairs, vars, &mut HashMap::new(), true)
    }

    fn compare(
        &self,
        pairs: impl IntoIterator<Item = (Ty, Ty)>,
        vars: &[Ty],
        map: &mut HashMap<Ty, Ty>,
        both: bool,
    ) -> bool {
        let mut unions = Vec::new();
        for (a, b) in pairs {
            if !self.pair(a, b, vars, map, both, &mut unions) {
                return false;
            }
        }
        if unions.is_empty() {
            return true;
        }

        // Try the member with the fewest possible partners first. An
        // unmatched member rules out the whole branch, without trying all
        // permutations of the others. A trial owns its bindings and any
        // nested unions it still has to compare.
        let mut choices = vec![(unions, map.clone())];
        while let Some((mut pending, bindings)) = choices.pop() {
            let Some((mut left, right)) = pending.pop() else {
                *map = bindings;
                return true;
            };
            let mut at = 0;
            let mut best = Vec::new();
            let mut possible = vec![false; right.len()];
            for (i, &a) in left.iter().enumerate() {
                let mut fits = Vec::new();
                for (j, &b) in right.iter().enumerate() {
                    let mut trial = bindings.clone();
                    let mut nested = Vec::new();
                    if self.pair(a, b, vars, &mut trial, both, &mut nested) {
                        possible[j] = true;
                        fits.push((j, trial, nested));
                    }
                }
                if i == 0 || fits.len() < best.len() {
                    at = i;
                    best = fits;
                }
                if best.len() <= 1 {
                    break;
                }
            }
            // Before branching we have seen every pair. A member on the
            // right with no partner rules out the branch just as well.
            if best.len() > 1 && possible.contains(&false) {
                continue;
            }
            left.swap_remove(at);
            for (j, trial, nested) in best {
                let mut rest = pending.clone();
                if !left.is_empty() {
                    let mut remaining = right.clone();
                    remaining.swap_remove(j);
                    rest.push((left.clone(), remaining));
                }
                rest.extend(nested);
                choices.push((rest, trial));
            }
        }
        false
    }

    /// Match a pattern against a fixed type, or unify variables on both
    /// sides. A union's display order can change under substitution.
    fn pair(
        &self,
        a: Ty,
        b: Ty,
        vars: &[Ty],
        map: &mut HashMap<Ty, Ty>,
        both: bool,
        unions: &mut Vec<(Vec<Ty>, Vec<Ty>)>,
    ) -> bool {
        if !both && vars.contains(&a) {
            return *map.entry(a).or_insert(b) == b;
        }
        let resolve = |mut ty: Ty| {
            if both {
                while let Some(&next) = map.get(&ty) {
                    ty = next;
                }
            }
            ty
        };
        let (a, b) = (resolve(a), resolve(b));
        if a == b {
            return true;
        }
        if both {
            for (var, ty) in [(a, b), (b, a)] {
                if vars.contains(&var) {
                    if self.holds(ty, var, map) {
                        return false;
                    }
                    map.insert(var, ty);
                    return true;
                }
            }
        }
        if let (TyKind::Union(x), TyKind::Union(y)) = (self.kind(a), self.kind(b)) {
            if x.len() != y.len() || !(self.has_params(a) || both && self.has_params(b)) {
                return false;
            }
            // An identical member must match itself: two members of a
            // well-formed union cannot coincide for any substitution.
            let left: Vec<_> = x.iter().copied().filter(|t| !y.contains(t)).collect();
            let right: Vec<_> = y.iter().copied().filter(|t| !x.contains(t)).collect();
            if left.len() == 1 {
                return self.pair(left[0], right[0], vars, map, both, unions);
            }
            if !left.is_empty() {
                unions.push((left, right));
            }
            return true;
        }
        self.same_shape(a, b, &mut |types, x, y| types.pair(x, y, vars, map, both, unions))
    }

    /// Whether `ty` mentions `param`, itself or by what `map` binds.
    fn holds(&self, ty: Ty, param: Ty, map: &HashMap<Ty, Ty>) -> bool {
        let (mut open, mut seen) = (vec![ty], Vec::new());
        while let Some(ty) = open.pop() {
            let mut mentioned = Vec::new();
            self.params_in(ty, &mut mentioned);
            for one in mentioned {
                if one == param {
                    return true;
                }
                if !seen.contains(&one) {
                    seen.push(one);
                    open.extend(map.get(&one));
                }
            }
        }
        false
    }

    /// Whether `a` and `b` have the same outer constructor and `each` holds
    /// for every pair of corresponding components.
    fn same_shape(&self, a: Ty, b: Ty, each: &mut dyn FnMut(&Self, Ty, Ty) -> bool) -> bool {
        match (self.kind(a), self.kind(b)) {
            (TyKind::Tuple(x), TyKind::Tuple(y)) if x.len() == y.len() => {
                x.iter().zip(y).all(|(&p, &q)| each(self, p, q))
            }
            (TyKind::Opaque(i, x), TyKind::Opaque(j, y)) if i == j => x.iter().zip(y).all(|(&p, &q)| each(self, p, q)),
            (TyKind::Fn(x, r, v, m, u), TyKind::Fn(y, s, w, n, z))
                if x.len() == y.len() && v == w && m == n && u == z =>
            {
                let (r, s) = (*r, *s);
                x.iter().zip(y).all(|(&p, &q)| each(self, p, q)) && each(self, r, s)
            }
            (TyKind::CFn(x, r, v), TyKind::CFn(y, s, w)) if x.len() == y.len() && v == w => {
                let (r, s) = (*r, *s);
                x.iter().zip(y).all(|(&p, &q)| each(self, p, q)) && each(self, r, s)
            }
            (TyKind::Option(x), TyKind::Option(y))
            | (TyKind::Array(x), TyKind::Array(y))
            | (TyKind::Pointer(x), TyKind::Pointer(y))
            | (TyKind::Deque(x), TyKind::Deque(y))
            | (TyKind::Set(x), TyKind::Set(y)) => each(self, *x, *y),
            (TyKind::Handle(h, x), TyKind::Handle(k, y)) if h == k => each(self, *x, *y),
            (TyKind::Result(p, q), TyKind::Result(r, t)) | (TyKind::Map(p, q), TyKind::Map(r, t)) => {
                let (p, q, r, t) = (*p, *q, *r, *t);
                each(self, p, r) && each(self, q, t)
            }
            (TyKind::Adt(_), TyKind::Adt(_)) => match (self.instance_of(a), self.instance_of(b)) {
                (Some((x, xs)), Some((y, ys))) if x == y => {
                    let pairs: Vec<(Ty, Ty)> = xs.iter().copied().zip(ys.iter().copied()).collect();
                    pairs.into_iter().all(|(p, q)| each(self, p, q))
                }
                _ => false,
            },
            _ => false,
        }
    }

    /// The type parameters `ty` mentions.
    pub fn params_in(&self, ty: Ty, out: &mut Vec<Ty>) {
        self.each_part(ty, &mut |part| {
            if let TyKind::Param(_) = self.kind(part) {
                out.push(part);
            }
            true
        });
    }

    /// Calls `f` on `ty` and on every type written in it, the arguments of
    /// generic types included, but for what a part holds when `f` says no.
    pub fn each_part(&self, ty: Ty, f: &mut impl FnMut(Ty) -> bool) {
        if !f(ty) {
            return;
        }
        match self.kind(ty) {
            TyKind::Tuple(items) | TyKind::Union(items) | TyKind::Opaque(_, items) => {
                items.iter().for_each(|&t| self.each_part(t, f))
            }
            TyKind::Fn(params, result, ..) | TyKind::CFn(params, result, _) => {
                params.iter().for_each(|&t| self.each_part(t, f));
                self.each_part(*result, f);
            }
            TyKind::Option(t)
            | TyKind::Array(t)
            | TyKind::Deque(t)
            | TyKind::Set(t)
            | TyKind::Handle(_, t)
            | TyKind::CArray(t, _)
            | TyKind::Pointer(t) => self.each_part(*t, f),
            TyKind::Result(a, b) | TyKind::Map(a, b) => {
                self.each_part(*a, f);
                self.each_part(*b, f);
            }
            TyKind::Adt(id) => {
                if let Some((_, args)) = &self.adts[id.0 as usize].instance {
                    args.iter().for_each(|&t| self.each_part(t, f));
                }
            }
            _ => {}
        }
    }

    /// Whether `ty` mentions a type parameter.
    pub fn has_params(&self, ty: Ty) -> bool {
        match self.kind(ty) {
            TyKind::Param(_) => true,
            TyKind::Tuple(items) | TyKind::Union(items) | TyKind::Opaque(_, items) => {
                items.iter().any(|&t| self.has_params(t))
            }
            TyKind::Fn(params, result, ..) | TyKind::CFn(params, result, _) => {
                params.iter().any(|&t| self.has_params(t)) || self.has_params(*result)
            }
            TyKind::Option(t)
            | TyKind::Array(t)
            | TyKind::Deque(t)
            | TyKind::Set(t)
            | TyKind::Handle(_, t)
            | TyKind::CArray(t, _)
            | TyKind::Pointer(t) => self.has_params(*t),
            TyKind::Result(a, b) | TyKind::Map(a, b) => self.has_params(*a) || self.has_params(*b),
            TyKind::Adt(id) => self.adts[id.0 as usize]
                .instance
                .as_ref()
                .is_some_and(|(_, args)| args.iter().any(|&t| self.has_params(t))),
            _ => false,
        }
    }

    pub fn adt_count(&self) -> usize {
        self.adts.len()
    }

    /// Strips newtypes: they share the representation of their value. One of
    /// itself, as `type N = N`, has none: `E1107` tells it once every type is
    /// declared, and it may be asked for before.
    pub fn repr(&self, mut ty: Ty) -> Ty {
        for _ in 0..=self.adts.len() {
            let TyKind::Adt(id) = self.kind(ty) else { return ty };
            match &self.adt(*id).kind {
                AdtKind::Newtype(inner) => ty = *inner,
                AdtKind::Record(_) | AdtKind::Enum(_) => return ty,
            }
        }
        Ty::ERROR
    }

    /// A type and the types it holds, each once, by what `parts` says a kind
    /// holds: a newtype may hold itself, as `type Tree = Array[Tree]`.
    pub fn held(&self, ty: Ty, parts: impl Fn(&TyKind) -> Vec<Ty>) -> Vec<Ty> {
        let mut held = vec![ty];
        let mut next = 0;
        while let Some(&ty) = held.get(next) {
            for part in parts(self.kind(self.repr(ty))) {
                if !held.contains(&part) {
                    held.push(part);
                }
            }
            next += 1;
        }
        held
    }

    /// Component types of a tuple or record, in declaration order.
    pub fn components(&self, ty: Ty) -> Option<Vec<Ty>> {
        match self.kind(self.repr(ty)) {
            TyKind::Tuple(items) => Some(items.clone()),
            TyKind::Adt(id) => match &self.adt(*id).kind {
                AdtKind::Record(fields) => Some(fields.iter().map(|f| f.ty).collect()),
                AdtKind::Newtype(_) => unreachable!("repr strips newtypes"),
                AdtKind::Enum(_) => None,
            },
            _ => None,
        }
    }

    /// Payload component types of each variant of an enum, including the
    /// intrinsic `Option` and `Result`.
    pub fn variants(&self, ty: Ty) -> Option<Vec<Vec<Ty>>> {
        match self.kind(self.repr(ty)) {
            TyKind::Option(inner) => Some(vec![Vec::new(), vec![*inner]]),
            TyKind::Result(ok, err) => Some(vec![vec![*ok], vec![*err]]),
            TyKind::Union(members) => Some(members.iter().map(|&m| vec![m]).collect()),
            TyKind::Adt(id) => match &self.adt(*id).kind {
                AdtKind::Enum(variants) => Some(variants.iter().map(|v| v.payload.types()).collect()),
                _ => None,
            },
            _ => None,
        }
    }

    /// The type of an enum's discriminant.
    pub fn tag_ty(&self, ty: Ty) -> Ty {
        let count = self.variants(ty).map_or(0, |v| v.len());
        Ty::int(if count <= 256 { IntTy::U8 } else { IntTy::U32 })
    }

    /// Every type stored inline in a value of `ty`.
    pub fn inline_components(&self, ty: Ty) -> Vec<Ty> {
        match self.kind(ty) {
            TyKind::Tuple(items) => items.clone(),
            TyKind::Option(inner) | TyKind::CArray(inner, _) => vec![*inner],
            TyKind::Result(ok, err) => vec![*ok, *err],
            TyKind::Union(members) => members.clone(),
            TyKind::Adt(id) => match &self.adt(*id).kind {
                AdtKind::Record(fields) => fields.iter().map(|f| f.ty).collect(),
                AdtKind::Newtype(inner) => vec![*inner],
                AdtKind::Enum(variants) => variants.iter().flat_map(|v| v.payload.types()).collect(),
            },
            _ => Vec::new(),
        }
    }

    /// Whether a value of `to` can be stored inline, transitively, in `from`.
    pub fn reaches(&self, from: Ty, to: Ty) -> bool {
        if let Some(&known) = read(&self.reaches).get(&(from, to)) {
            return known;
        }
        let mut seen = HashSet::new();
        let mut stack = self.inline_components(from);
        let mut found = false;
        while let Some(ty) = stack.pop() {
            if ty == to {
                found = true;
                break;
            }
            if seen.insert(ty) {
                stack.extend(self.inline_components(ty));
            }
        }
        write(&self.reaches).insert((from, to), found);
        found
    }

    /// Whether `component`, stored in `container`, lives in a box. Every
    /// cycle of inline storage passes through a nominal type, so boxing the
    /// edges into nominal types of the same cycle makes every layout finite
    /// (9.10).
    pub fn is_boxed(&self, container: Ty, component: Ty) -> bool {
        matches!(self.kind(component), TyKind::Adt(_)) && self.reaches(component, container)
    }

    /// About how many bytes of a frame a value takes: what is boxed is an
    /// address, and each scalar counts as a word. `known` keeps those asked.
    pub fn bytes(&self, ty: Ty, known: &mut HashMap<Ty, u64>) -> u64 {
        let ty = self.repr(ty);
        if let Some(&bytes) = known.get(&ty) {
            return bytes;
        }
        let mut all = |parts: Vec<Ty>| {
            parts.into_iter().fold(0u64, |sum, part| {
                sum.saturating_add(if self.is_boxed(ty, part) { 8 } else { self.bytes(part, known) })
            })
        };
        let bytes = if let Some(parts) = self.components(ty) {
            all(parts)
        } else if let Some(variants) = self.variants(ty) {
            variants.into_iter().map(all).max().unwrap_or(0).saturating_add(8)
        } else {
            match *self.kind(ty) {
                TyKind::CArray(element, count) => self.bytes(element, known).saturating_mul(count as u64),
                TyKind::Vector(width, _) | TyKind::Mask(width, _) => width.bits() as u64 / 8,
                _ => 8,
            }
        };
        known.insert(ty, bytes);
        bytes
    }

    /// Whether a value of zeros of `ty` has a null address where one that a
    /// program made never does: a collection, or a part of it in a box
    /// (`boxed_in_zeros`).
    pub fn null_in_zeros(&self, ty: Ty) -> bool {
        let collection =
            matches!(self.kind(self.repr(ty)), TyKind::Array(_) | TyKind::Deque(_) | TyKind::Set(_) | TyKind::Map(..));
        collection || self.boxed_in_zeros(ty).is_some()
    }

    /// The first part in a box of a value of zeros: of a record, or of the
    /// first variant of an enum.
    pub fn boxed_in_zeros(&self, ty: Ty) -> Option<usize> {
        let ty = self.repr(ty);
        let parts = self.components(ty).or_else(|| self.variants(ty)?.into_iter().next())?;
        parts.iter().position(|&part| self.is_boxed(ty, part))
    }

    /// Whether a value of `from` converts to `to` by shape (27.10 of the
    /// language): the optional fields of `to` the conversion leaves `none`
    /// go to `missing`; the error says why it cannot.
    pub fn converts(&self, from: Ty, to: Ty, missing: &mut Vec<String>) -> Result<(), String> {
        if from == to {
            return Ok(());
        }
        let cannot = || Err(format!("`{}` does not convert to `{}`", self.display(from), self.display(to)));
        match (self.kind(to), self.kind(from)) {
            (TyKind::Option(to), TyKind::Option(from)) => self.converts(*from, *to, missing),
            (TyKind::Option(to), _) => self.converts(from, *to, missing),
            (
                TyKind::Array(to) | TyKind::Deque(to) | TyKind::Set(to),
                TyKind::Array(from) | TyKind::Deque(from) | TyKind::Set(from),
            ) => self.converts(*from, *to, missing),
            (TyKind::Map(to_key, to_value), TyKind::Map(from_key, from_value)) => {
                self.converts(*from_key, *to_key, missing)?;
                self.converts(*from_value, *to_value, missing)
            }
            (TyKind::Result(to_ok, to_err), TyKind::Result(from_ok, from_err)) => {
                self.converts(*from_ok, *to_ok, missing)?;
                self.converts(*from_err, *to_err, missing)
            }
            (&TyKind::Adt(to_id), &TyKind::Adt(from_id)) => match (&self.adt(to_id).kind, &self.adt(from_id).kind) {
                (AdtKind::Record(to_fields), AdtKind::Record(from_fields)) => {
                    self.fields_convert(from, to, from_fields, to_fields, missing)
                }
                (AdtKind::Enum(to_variants), AdtKind::Enum(from_variants)) => {
                    for variant in from_variants {
                        let Some(target) = to_variants.iter().find(|v| v.name == variant.name) else {
                            return Err(format!(
                                "`{}` has no variant `{}`, which `{}` has",
                                self.display(to),
                                variant.name,
                                self.display(from)
                            ));
                        };
                        match (&variant.payload, &target.payload) {
                            (Payload::Unit, Payload::Unit) => {}
                            (Payload::Tuple(from_types), Payload::Tuple(to_types))
                                if from_types.len() == to_types.len() =>
                            {
                                for (&f, &t) in from_types.iter().zip(to_types) {
                                    self.converts(f, t, missing)?;
                                }
                            }
                            (Payload::Record(from_fields), Payload::Record(to_fields)) => {
                                self.fields_convert(from, to, from_fields, to_fields, missing)?
                            }
                            _ => {
                                return Err(format!(
                                    "the variant `{}` of `{}` and of `{}` carry different payloads",
                                    variant.name,
                                    self.display(from),
                                    self.display(to)
                                ));
                            }
                        }
                    }
                    Ok(())
                }
                _ => cannot(),
            },
            _ => cannot(),
        }
    }

    /// Whether a path of `std.reflect` can reach a value inside `ty` (14.8
    /// of the standard library), as far as the type tells: an enum's
    /// active variant and a map's keys are only known when the program runs.
    /// `own` tells a type with a `Reflect` written for it, which may answer
    /// for a part that is not `Send`; setting the last part, `sets`, takes no
    /// value of it.
    pub fn reflect_path(&self, ty: Ty, path: &str, sets: bool, own: &dyn Fn(Ty) -> bool) -> Result<(), String> {
        let mut ty = ty;
        let mut segments = path.split('.').peekable();
        while let Some(segment) = segments.next() {
            while let TyKind::Option(inner) = self.kind(ty) {
                ty = *inner;
            }
            let (shown, answers) = (self.display(ty), own(ty));
            ty = match self.kind(ty) {
                TyKind::Array(element) | TyKind::Deque(element) => {
                    if segment.is_empty() || !segment.bytes().all(|b| b.is_ascii_digit()) {
                        return Err(format!("`{shown}` is reached by index, and `{segment}` is not one"));
                    }
                    *element
                }
                TyKind::Map(key, value) if *key == Ty::STRING => *value,
                &TyKind::Adt(id) => match &self.adt(id).kind {
                    AdtKind::Record(fields) => {
                        let visible: Vec<&Field> = fields.iter().filter(|f| !f.private).collect();
                        match visible.iter().find(|f| f.name == segment) {
                            Some(field) => field.ty,
                            None => {
                                let names: Vec<String> = visible.iter().map(|f| format!("`{}`", f.name)).collect();
                                return Err(match names.as_slice() {
                                    [] => format!("`{shown}` has no fields, so it has no field `{segment}`"),
                                    [only] => format!("`{shown}` has no field `{segment}`; its field is {only}"),
                                    [rest @ .., last] => format!(
                                        "`{shown}` has no field `{segment}`; its fields are {} and {last}",
                                        rest.join(", ")
                                    ),
                                });
                            }
                        }
                    }
                    AdtKind::Enum(_) => return Ok(()),
                    AdtKind::Newtype(_) => {
                        return Err(format!("`{shown}` is a newtype, a single value without fields"));
                    }
                },
                TyKind::Map(..) | TyKind::Result(..) => return Ok(()),
                _ => return Err(format!("`{shown}` has no fields, so it has no field `{segment}`")),
            };
            if !answers && !(sets && segments.peek().is_none()) && !self.is_send(ty) {
                let part = self.display(ty);
                return Err(format!("`{segment}` is `{part}`, which is not `Send`, and reflection leaves it out"));
            }
        }
        Ok(())
    }

    fn fields_convert(
        &self,
        from: Ty,
        to: Ty,
        from_fields: &[Field],
        to_fields: &[Field],
        missing: &mut Vec<String>,
    ) -> Result<(), String> {
        let (from_name, to_name) = (self.display(from), self.display(to));
        if to_fields.iter().any(|f| f.private) {
            return Err(format!("`{to_name}` has private fields, so only a `{to_name}` converts to it"));
        }
        for field in to_fields {
            match from_fields.iter().find(|f| f.name == field.name && !f.private) {
                Some(source) => self.converts(source.ty, field.ty, missing)?,
                None if matches!(self.kind(field.ty), TyKind::Option(_)) => {
                    missing.push(format!("{to_name}.{}", field.name));
                }
                None => {
                    return Err(format!(
                        "`{from_name}` has no field `{0}`: add it to `{from_name}`, or declare `{to_name}.{0}` as `{1}?` so that it becomes `none`",
                        field.name,
                        self.display(field.ty)
                    ));
                }
            }
        }
        Ok(())
    }

    /// Whether values of this type own reference-counted storage.
    pub fn needs_drop(&self, ty: Ty) -> bool {
        if let Some(&known) = read(&self.needs_drop).get(&ty) {
            return known;
        }
        let repr = self.repr(ty);
        let heap = matches!(
            self.kind(repr),
            TyKind::String
                | TyKind::Array(_)
                | TyKind::Deque(_)
                | TyKind::Map(..)
                | TyKind::Set(_)
                | TyKind::Fn(..)
                | TyKind::Handle(..)
        );
        let result = heap || {
            let parts = match (self.components(repr), self.variants(repr)) {
                (Some(items), _) => items,
                (None, Some(variants)) => variants.concat(),
                (None, None) => Vec::new(),
            };
            // Boxed components are counted; checking them first also stops
            // the recursion at every cycle.
            parts.iter().any(|&part| self.is_boxed(repr, part) || self.needs_drop(part))
        };
        write(&self.needs_drop).insert(ty, result);
        result
    }

    /// Whether a value of this type may refer to an object on a cycle of
    /// references, which only reference counting would never free (16.7):
    /// it reaches a function value or a reflected value, which may hold
    /// anything, or shared state whose own state can reach it again. Only
    /// such values are visited by the cycle collector.
    pub fn can_cycle(&self, ty: Ty) -> bool {
        if let Some(&known) = read(&self.can_cycle).get(&ty) {
            return known;
        }
        let reached = self.reach(ty);
        let result = reached.iter().any(|&t| match self.kind(t) {
            TyKind::Fn(..) | TyKind::Handle(Handle::ReflectBox, _) => true,
            // A `Ref` never changes, so only shared state closes a cycle.
            TyKind::Handle(handle, state) if handle.holds() && *handle != Handle::Ref => {
                let cell = self.cell_key(t);
                self.reach(*state).iter().any(|&inner| self.cell_key(inner) == cell)
            }
            _ => false,
        });
        write(&self.can_cycle).insert(ty, result);
        result
    }

    /// Whether letting go of a value of this type can do more than free
    /// memory: it reaches a handle whose end another part of the program
    /// or the system sees, or a function value, which may hold one. A
    /// shared collection lets go of such a value as soon as no reader can
    /// still see it, and of the others in batches.
    pub fn holds_outside(&self, ty: Ty) -> bool {
        if let Some(&known) = read(&self.holds_outside).get(&ty) {
            return known;
        }
        let result = self.reach(ty).iter().any(|&t| match self.kind(self.repr(t)) {
            TyKind::Fn(..) => true,
            TyKind::Handle(handle, _) => handle.outside(),
            _ => false,
        });
        write(&self.holds_outside).insert(ty, result);
        result
    }

    /// Whether another task may see when the last reference to a value of this
    /// type goes: for what it holds outside of itself, or for a `Ref` that a
    /// `WeakRef` of the program may ask for.
    pub fn end_is_seen(&self, ty: Ty) -> bool {
        self.holds_outside(ty)
            || self.reach(ty).iter().any(|&t| match *self.kind(self.repr(t)) {
                TyKind::Handle(Handle::Ref, value) => self.lookup(&TyKind::Handle(Handle::Weak, value)).is_some(),
                _ => false,
            })
    }

    /// Whether a value of this type keeps a `Vector[T]` or a `Mask[T]`
    /// where it could pass between code built for two widths of it: in a
    /// field, an element, an option, a tuple, a channel, a capture or a
    /// function's type. Only a local, a parameter and a result hold one, as
    /// the value of a fallible result too (18.11).
    /// Gives the one it keeps.
    pub fn holds_widest(&self, ty: Ty) -> Option<Ty> {
        match self.kind(self.repr(ty)) {
            TyKind::Vector(..) | TyKind::Mask(..) => None,
            TyKind::Result(ok, err) => self.holds_widest(*ok).or_else(|| self.reaches_widest(*err)),
            _ => self.reaches_widest(ty),
        }
    }

    /// A `Vector[T]` or a `Mask[T]` that is this type or part of it.
    pub fn reaches_widest(&self, ty: Ty) -> Option<Ty> {
        if !self.widest {
            return None;
        }
        let (mut seen, mut pending) = (FastSet::from_iter([ty]), vec![ty]);
        while let Some(current) = pending.pop() {
            let repr = self.repr(current);
            let parts = match self.kind(repr) {
                TyKind::Vector(Width::Widest, _) | TyKind::Mask(Width::Widest, _) => return Some(repr),
                TyKind::Array(t) | TyKind::Deque(t) | TyKind::Set(t) | TyKind::Option(t) | TyKind::Pointer(t) => {
                    vec![*t]
                }
                TyKind::Handle(_, t) => vec![*t],
                TyKind::Map(k, v) | TyKind::Result(k, v) => vec![*k, *v],
                TyKind::Fn(params, result, ..) => params.iter().copied().chain([*result]).collect(),
                TyKind::Union(items) | TyKind::Tuple(items) | TyKind::Opaque(_, items) => items.clone(),
                _ => match (self.components(repr), self.variants(repr)) {
                    (Some(items), _) => items,
                    (None, Some(variants)) => variants.concat(),
                    (None, None) => Vec::new(),
                },
            };
            for part in parts {
                if seen.insert(part) {
                    pending.push(part);
                }
            }
        }
        None
    }

    /// What a value of `ty` lacks to be in a `reflect.Value`, if anything.
    pub(crate) fn unreflected(&self, ty: Ty) -> Option<&'static str> {
        match (self.is_copy(ty), self.is_send(ty)) {
            (false, _) => Some("Copy"),
            (_, false) => Some("Send"),
            _ => None,
        }
    }

    /// The parts of a value of `ty` that its text shows, each with its own
    /// `Display`, where `ty` has none: not a field that is `@secret`.
    pub(crate) fn shown_parts(&self, ty: Ty) -> Vec<Ty> {
        let shown = |fields: &[Field]| fields.iter().filter(|f| !f.secret).map(|f| f.ty).collect::<Vec<_>>();
        match self.kind(ty) {
            TyKind::Array(part) | TyKind::Deque(part) | TyKind::Set(part) | TyKind::Option(part) => vec![*part],
            TyKind::Map(key, value) | TyKind::Result(key, value) => vec![*key, *value],
            TyKind::Tuple(parts) | TyKind::Union(parts) => parts.clone(),
            TyKind::Adt(id) => match &self.adt(*id).kind {
                AdtKind::Record(fields) => shown(fields),
                AdtKind::Enum(variants) => variants
                    .iter()
                    .flat_map(|v| match &v.payload {
                        Payload::Record(fields) => shown(fields),
                        payload => payload.types(),
                    })
                    .collect(),
                AdtKind::Newtype(_) => Vec::new(),
            },
            _ => Vec::new(),
        }
    }

    /// The types a value of this type can refer to, itself included.
    pub(crate) fn reach(&self, ty: Ty) -> Vec<Ty> {
        let (mut known, mut seen, mut pending) = (FastSet::from_iter([ty]), vec![ty], vec![ty]);
        while let Some(current) = pending.pop() {
            let repr = self.repr(current);
            let parts = match self.kind(repr) {
                TyKind::Array(t) | TyKind::Deque(t) | TyKind::Set(t) => vec![*t],
                TyKind::Map(k, v) => vec![*k, *v],
                TyKind::Handle(handle, state) if handle.holds() => vec![*state],
                TyKind::Handle(..) | TyKind::Fn(..) | TyKind::CFn(..) | TyKind::Pointer(_) | TyKind::CArray(..) => {
                    Vec::new()
                }
                _ => match (self.components(repr), self.variants(repr)) {
                    (Some(items), _) => items,
                    (None, Some(variants)) => variants.concat(),
                    (None, None) => Vec::new(),
                },
            };
            for part in parts {
                if known.insert(part) {
                    seen.push(part);
                    pending.push(part);
                }
            }
        }
        seen
    }

    /// The same runtime object for the two ends of a channel.
    fn cell_key(&self, ty: Ty) -> (u8, Ty) {
        match self.kind(ty) {
            TyKind::Handle(Handle::Sender | Handle::Receiver, state) => (1, *state),
            TyKind::Handle(Handle::Join | Handle::Group, state) => (2, *state),
            _ => (0, ty),
        }
    }

    /// Whether `ty` has no part, so that a walk need not remember it: most
    /// types asked about are one.
    fn is_leaf(&self, ty: Ty) -> bool {
        matches!(
            self.kind(ty),
            TyKind::Int(_)
                | TyKind::Float(_)
                | TyKind::Char
                | TyKind::Byte
                | TyKind::Bool
                | TyKind::String
                | TyKind::Unit
        )
    }

    /// The closed `Key` capability (8.12): equality is total and hashing is
    /// stable, so floats and collections are excluded.
    pub fn is_key(&self, ty: Ty) -> bool {
        self.key_in(ty, &mut FastSet::default())
    }

    fn key_in(&self, ty: Ty, seen: &mut FastSet<Ty>) -> bool {
        // The first part that is not ends the walk: one seen already is.
        if !self.is_leaf(ty) && !seen.insert(ty) {
            return true;
        }
        let repr = self.repr(ty);
        match self.kind(repr) {
            TyKind::Int(_)
            | TyKind::Char
            | TyKind::Byte
            | TyKind::Bool
            | TyKind::String
            | TyKind::Unit
            | TyKind::Never
            | TyKind::Error => true,
            // An identity is a key whatever it holds (16.10).
            TyKind::Handle(Handle::Ref, _) => true,
            TyKind::Float(_)
            | TyKind::Array(_)
            | TyKind::Deque(_)
            | TyKind::Map(..)
            | TyKind::Set(_)
            | TyKind::Fn(..)
            | TyKind::CFn(..)
            | TyKind::Handle(..) => false,
            TyKind::Param(index) => self.params[*index as usize].key,
            TyKind::Opaque(id, _) => self.key_in(self.opaques[*id as usize].carrier, seen),
            _ => match (self.components(repr), self.variants(repr)) {
                (Some(items), _) => items.iter().all(|&t| self.key_in(t, seen)),
                (None, Some(variants)) => variants.concat().iter().all(|&t| self.key_in(t, seen)),
                (None, None) => false,
            },
        }
    }

    /// The closed `Copy` capability (8.10): values are duplicated implicitly
    /// and using them never moves them. In 0.1 only type parameters without
    /// it (`~Copy`, or a type's or trait's), and composites holding them,
    /// are affine.
    pub fn is_copy(&self, ty: Ty) -> bool {
        if self.is_leaf(ty) {
            return true;
        }
        if let Some(&known) = read(&self.copies).get(&ty) {
            return known;
        }
        let mut seen = FastSet::default();
        let copies = self.copy_in(ty, &mut seen);
        // What was seen on the way is `Copy` too, when the whole is.
        if copies {
            write(&self.copies).extend(seen.into_iter().map(|part| (part, true)));
        }
        copies
    }

    /// `Copy`, structural and computed coinductively: a type parameter has
    /// what it declares; a handle is `Copy` only when it is shared.
    fn copy_in(&self, ty: Ty, seen: &mut FastSet<Ty>) -> bool {
        // The first part that is not ends the walk: one seen already is.
        if self.is_leaf(ty) || read(&self.copies).get(&ty) == Some(&true) || !seen.insert(ty) {
            return true;
        }
        let copies = self.parts_copy(ty, seen);
        if !copies {
            write(&self.copies).insert(ty, false);
        }
        copies
    }

    fn parts_copy(&self, ty: Ty, seen: &mut FastSet<Ty>) -> bool {
        let repr = self.repr(ty);
        let parts: Vec<Ty> = match self.kind(repr) {
            TyKind::Param(index) => return self.params[*index as usize].copy,
            TyKind::Handle(handle, _) if handle.shared() => Vec::new(),
            TyKind::Handle(..) => return false,
            TyKind::Opaque(id, _) => vec![self.opaques[*id as usize].carrier],
            // A raw address copies whatever it points to (8.10).
            TyKind::Pointer(_) | TyKind::CFn(..) => Vec::new(),
            TyKind::Array(t) | TyKind::Deque(t) | TyKind::Set(t) | TyKind::Option(t) | TyKind::CArray(t, _) => vec![*t],
            TyKind::Map(a, b) | TyKind::Result(a, b) => vec![*a, *b],
            TyKind::Tuple(items) | TyKind::Union(items) => items.clone(),
            _ => match (self.components(repr), self.variants(repr)) {
                (Some(items), _) => items,
                (None, Some(variants)) => variants.concat(),
                (None, None) => Vec::new(),
            },
        };
        parts.iter().all(|&t| self.copy_in(t, seen))
    }

    /// The closed `Send` capability (16.13): a value may move or be copied
    /// to another task. A raw `Pointer` is not, nor what holds one.
    pub fn is_send(&self, ty: Ty) -> bool {
        self.is_capable(ty, false)
    }

    pub fn not_send(&self, ty: Ty) -> Option<Ty> {
        self.capability(ty, false, &mut Vec::new())
    }

    /// The closed `Share` capability (16.13): several tasks may observe a
    /// value at once. A `Join` or a `Group` is not.
    pub fn is_share(&self, ty: Ty) -> bool {
        self.is_capable(ty, true)
    }

    fn is_capable(&self, ty: Ty, share: bool) -> bool {
        let known = read(&self.capable).get(&(ty, share)).copied();
        known.unwrap_or_else(|| self.capability(ty, share, &mut Vec::new()).is_none())
    }

    /// The part of a type that is not `Share`, or `Send`, if any. What it
    /// depends on goes in `open`: the type parameters that do not declare
    /// what is asked of them, each with whether that is `Share`.
    ///
    /// The part comes from the walk that checks the capability: searching
    /// again for a failing field can follow a recursive type forever.
    pub fn capability(&self, ty: Ty, share: bool, open: &mut Vec<(Ty, bool)>) -> Option<Ty> {
        let (mut seen, from) = (FastSet::default(), open.len());
        let missing = self.missing_capability(ty, share, &mut seen, open);
        // What was seen on the way has it too, when nothing was left to ask.
        if missing.is_none() && open.len() == from {
            write(&self.capable).extend(seen.into_iter().map(|asked| (asked, true)));
        }
        missing
    }

    fn missing_capability(
        &self,
        ty: Ty,
        share: bool,
        seen: &mut FastSet<(Ty, bool)>,
        open: &mut Vec<(Ty, bool)>,
    ) -> Option<Ty> {
        // The first part that lacks it ends the walk, so what was seen, as
        // what is being proven, has it. Ref can ask for Share while proving
        // Send, and a channel the converse: each is a question of its own.
        if self.is_leaf(ty) || read(&self.capable).get(&(ty, share)) == Some(&true) || !seen.insert((ty, share)) {
            return None;
        }
        let missing = self.lacks_capability(ty, share, seen, open);
        if missing.is_some() {
            write(&self.capable).insert((ty, share), false);
        }
        missing
    }

    /// The part of `ty` itself, or of what it holds, that lacks it.
    fn lacks_capability(
        &self,
        ty: Ty,
        share: bool,
        seen: &mut FastSet<(Ty, bool)>,
        open: &mut Vec<(Ty, bool)>,
    ) -> Option<Ty> {
        let repr = self.repr(ty);
        match *self.kind(repr) {
            TyKind::Pointer(_) => Some(ty),
            TyKind::Handle(Handle::Join | Handle::Group, _) if share => Some(ty),
            // A `WeakRef` gives its `Ref` to who asks it.
            TyKind::Handle(Handle::Ref | Handle::Weak, value) => self
                .missing_capability(value, false, seen, open)
                .or_else(|| self.missing_capability(value, true, seen, open).map(|_| ty)),
            // Both capabilities of either endpoint require Send of the
            // payload. Tasks exchange it through the channel.
            TyKind::Handle(Handle::Sender | Handle::Receiver | Handle::Join | Handle::Group, value) => {
                self.missing_capability(value, false, seen, open)
            }
            // What `std.sync` shares passes from one task to another, and
            // `RwLock.read` lends it to several at once.
            TyKind::Handle(
                Handle::Mutex
                | Handle::Atomic
                | Handle::Once
                | Handle::SyncArray
                | Handle::SyncMap
                | Handle::SyncSet
                | Handle::SyncStack
                | Handle::SyncQueue,
                value,
            ) => self.missing_capability(value, false, seen, open),
            TyKind::Handle(Handle::RwLock, value) => self
                .missing_capability(value, false, seen, open)
                .or_else(|| self.missing_capability(value, true, seen, open).map(|_| ty)),
            TyKind::Handle(..) | TyKind::Fn(..) | TyKind::CFn(..) => None,
            TyKind::Param(index) => {
                let def = &self.params[index as usize];
                if !(if share { def.share } else { def.send }) {
                    open.push((repr, share));
                }
                None
            }
            // Only what it publishes is known of it (12.8).
            TyKind::Opaque(id, _) => {
                let mut unpublished = Vec::new();
                self.missing_capability(
                    self.opaques[id as usize].carrier,
                    share,
                    &mut FastSet::default(),
                    &mut unpublished,
                );
                (!unpublished.is_empty()).then_some(ty)
            }
            TyKind::Array(t) | TyKind::Deque(t) | TyKind::Set(t) | TyKind::Option(t) | TyKind::CArray(t, _) => {
                self.missing_capability(t, share, seen, open)
            }
            TyKind::Map(a, b) | TyKind::Result(a, b) => {
                self.missing_capability(a, share, seen, open).or_else(|| self.missing_capability(b, share, seen, open))
            }
            TyKind::Tuple(ref items) | TyKind::Union(ref items) => {
                items.iter().find_map(|&t| self.missing_capability(t, share, seen, open))
            }
            _ => {
                let parts = self.components(repr).or_else(|| self.variants(repr).map(|cases| cases.concat()));
                parts.into_iter().flatten().find_map(|t| self.missing_capability(t, share, seen, open))
            }
        }
    }

    /// The closed `Equatable` capability (8.11), computed coinductively for
    /// recursive types.
    pub fn is_equatable(&self, ty: Ty) -> bool {
        self.equatable_in(ty, &mut FastSet::default())
    }

    fn equatable_in(&self, ty: Ty, seen: &mut FastSet<Ty>) -> bool {
        // The first part that is not ends the walk: one seen already is.
        if !self.is_leaf(ty) && !seen.insert(ty) {
            return true;
        }
        let repr = self.repr(ty);
        match self.kind(repr) {
            TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::Char
            | TyKind::Byte
            | TyKind::Bool
            | TyKind::String
            | TyKind::Unit
            | TyKind::Never
            | TyKind::Error
            | TyKind::Vector(..)
            | TyKind::Mask(..) => true,
            TyKind::Array(element) | TyKind::Deque(element) | TyKind::Set(element) => self.equatable_in(*element, seen),
            TyKind::Map(key, value) => self.equatable_in(*key, seen) && self.equatable_in(*value, seen),
            TyKind::Param(index) => self.params[*index as usize].equatable || self.params[*index as usize].key,
            // References compare by identity (16.10).
            TyKind::Handle(Handle::Ref, _) => true,
            // A C array of a few elements compares each, in place, as
            // `ffi.Guid`'s eight bytes; a union's fields overlap.
            TyKind::CArray(element, count) => *count <= 64 && self.equatable_in(*element, seen),
            TyKind::Fn(..) | TyKind::CFn(..) | TyKind::Handle(..) => false,
            TyKind::Adt(id) if self.foreign.get(id).is_some_and(|l| l.union) => false,
            TyKind::Opaque(id, _) => self.equatable_in(self.opaques[*id as usize].carrier, seen),
            _ => match (self.components(repr), self.variants(repr)) {
                (Some(items), _) => items.iter().all(|&t| self.equatable_in(t, seen)),
                (None, Some(variants)) => variants.concat().iter().all(|&t| self.equatable_in(t, seen)),
                (None, None) => false,
            },
        }
    }

    /// Whether a type mentions the recovery type of an earlier error.
    pub fn has_error(&self, ty: Ty) -> bool {
        match self.kind(ty) {
            TyKind::Error => true,
            TyKind::Tuple(items) => items.iter().any(|&t| self.has_error(t)),
            TyKind::Option(inner) => self.has_error(*inner),
            TyKind::Result(ok, err) => self.has_error(*ok) || self.has_error(*err),
            TyKind::Array(element)
            | TyKind::Deque(element)
            | TyKind::Set(element)
            | TyKind::Handle(_, element)
            | TyKind::CArray(element, _)
            | TyKind::Pointer(element) => self.has_error(*element),
            TyKind::Map(key, value) => self.has_error(*key) || self.has_error(*value),
            TyKind::Union(members) => members.iter().any(|&t| self.has_error(t)),
            TyKind::Fn(params, result, ..) | TyKind::CFn(params, result, _) => {
                params.iter().any(|&t| self.has_error(t)) || self.has_error(*result)
            }
            _ => false,
        }
    }

    /// The C layout of an `extern type`.
    pub fn c_layout(&self, ty: Ty) -> Option<CLayout> {
        match self.kind(ty) {
            TyKind::Adt(id) => self.foreign.get(id).copied(),
            _ => None,
        }
    }

    /// Whether a value of `ty` is a raw address that is never zero: a
    /// pointer, a C function or a newtype of one. `T?` of such a type is
    /// one address, zero for `none`, as C writes a null pointer.
    pub fn is_address(&self, ty: Ty) -> bool {
        matches!(self.kind(self.repr(ty)), TyKind::Pointer(_) | TyKind::CFn(..))
    }

    pub fn as_int(&self, ty: Ty) -> Option<IntTy> {
        match self.kind(ty) {
            TyKind::Int(int) => Some(*int),
            _ => None,
        }
    }

    pub fn display(&self, ty: Ty) -> String {
        self.render(ty, false)
    }

    /// The same with where each name is declared, which a file needs to write
    /// it (`Links::written`); `modules::shown` takes that out.
    pub fn whole(&self, ty: Ty) -> String {
        self.render(ty, true)
    }

    /// The name of a nominal type as a person reads it, without the prefixes
    /// nobody wrote: that of a type of the root module with a prelude's name,
    /// which is its own, and that of a module the library keeps for itself.
    pub fn shown_name(&self, id: AdtId) -> &str {
        let name = &self.adt(id).name;
        crate::modules::library_name(name.strip_prefix(crate::modules::OWN_PREFIX).unwrap_or(name))
    }

    /// The name of a type that a program declares, or an instance's template's,
    /// with where it is declared.
    pub fn whole_name(&self, id: AdtId) -> String {
        let name = self.pattern_name(id);
        let shown = name.strip_prefix(crate::modules::OWN_PREFIX).unwrap_or(name);
        match self.adt(id).module {
            Some(module) => crate::modules::placed(self.module_path(module), crate::modules::library_name(shown)),
            None => library(shown),
        }
    }

    fn render(&self, ty: Ty, whole: bool) -> String {
        let library = |name: &str| if whole { library(name) } else { name.to_string() };
        // What no file can write.
        let unwritable = |shown: String| if whole { crate::modules::placed("", &shown) } else { shown };
        match self.kind(ty) {
            TyKind::Error => unwritable("{error}".into()),
            TyKind::Unit => "Unit".into(),
            TyKind::Never => "Never".into(),
            TyKind::Bool => "Bool".into(),
            TyKind::String => "String".into(),
            TyKind::Int(int) => int.name().into(),
            TyKind::Float(FloatTy::F32) => "Float32".into(),
            TyKind::Float(FloatTy::F64) => "Float".into(),
            TyKind::Char => "Char".into(),
            TyKind::Byte => "Byte".into(),
            TyKind::Tuple(items) => {
                let items: Vec<String> = items.iter().map(|&t| self.render(t, whole)).collect();
                format!("({})", items.join(", "))
            }
            TyKind::Adt(id) => match &self.adt(*id).instance {
                // A closure is shown by its signature.
                Some((template, _)) if self.closures.contains_key(template) => {
                    let info = &self.closures[template];
                    let signature =
                        self.render_fn(&info.params, info.result, info.variadic, &info.modes, info.is_unsafe, whole);
                    unwritable(format!("closure {signature}"))
                }
                Some((_, args)) if whole => {
                    let args: Vec<String> = args.iter().map(|&arg| self.render(arg, whole)).collect();
                    format!("{}[{}]", self.whole_name(*id), args.join(", "))
                }
                None if whole => self.whole_name(*id),
                _ => self.shown_name(*id).to_string(),
            },
            TyKind::Option(inner) => match self.kind(*inner) {
                TyKind::Option(_) | TyKind::Union(_) => format!("({})?", self.render(*inner, whole)),
                _ => format!("{}?", self.beside(*inner, whole)),
            },
            TyKind::Array(element) => format!("Array[{}]", self.render(*element, whole)),
            TyKind::Pointer(element) => format!("Pointer[{}]", self.render(*element, whole)),
            TyKind::CArray(element, count) => format!("{}[{count}]", self.beside(*element, whole)),
            TyKind::Vector(width, lane) => {
                format!("{}[{}]", library(&format!("simd.{}", width.names().0)), self.render(*lane, whole))
            }
            TyKind::Mask(width, lane) => {
                format!("{}[{}]", library(&format!("simd.{}", width.names().1)), self.render(*lane, whole))
            }
            TyKind::Deque(element) => format!("Deque[{}]", self.render(*element, whole)),
            TyKind::Map(key, value) => format!("Map[{}, {}]", self.render(*key, whole), self.render(*value, whole)),
            TyKind::Set(element) => format!("Set[{}]", self.render(*element, whole)),
            TyKind::Handle(handle, state) => {
                let shown = match (handle, self.kind(*state)) {
                    (
                        Handle::Semaphore
                        | Handle::Permit
                        | Handle::Barrier
                        | Handle::Guard
                        | Handle::File
                        | Handle::Writer
                        | Handle::Reader
                        | Handle::Buffer
                        | Handle::Command
                        | Handle::Pipeline
                        | Handle::Process
                        | Handle::JsonReader
                        | Handle::JsonWriter
                        | Handle::Clock
                        | Handle::Regex
                        | Handle::ReflectBox
                        | Handle::Native
                        | Handle::Owned,
                        _,
                    ) => {
                        return library(handle.name());
                    }
                    (Handle::SyncMap, TyKind::Map(key, value)) => {
                        format!("{}, {}", self.render(*key, whole), self.render(*value, whole))
                    }
                    (
                        Handle::Once | Handle::SyncArray | Handle::SyncSet | Handle::SyncStack | Handle::SyncQueue,
                        TyKind::Option(t) | TyKind::Array(t) | TyKind::Set(t) | TyKind::Deque(t),
                    ) => self.render(*t, whole),
                    _ => self.render(*state, whole),
                };
                format!("{}[{shown}]", library(handle.name()))
            }
            TyKind::Result(ok, err) => {
                // A union in either position is grouped (15.1).
                let grouped = |t: Ty| match self.kind(t) {
                    TyKind::Union(_) => format!("({})", self.render(t, whole)),
                    _ => self.beside(t, whole),
                };
                if *ok == Ty::UNIT {
                    format!("!{}", grouped(*err))
                } else {
                    format!("{} ! {}", grouped(*ok), grouped(*err))
                }
            }
            TyKind::Union(members) => members.iter().map(|&t| self.render(t, whole)).collect::<Vec<_>>().join(" | "),
            TyKind::Param(index) => self.params[*index as usize].name.clone(),
            TyKind::Opaque(id, _) => self.opaques[*id as usize].name.clone(),
            TyKind::CFn(params, result, variadic) => {
                let mut shown: Vec<String> = params.iter().map(|&t| self.render(t, whole)).collect();
                if *variadic {
                    shown.push("...".into());
                }
                match *result {
                    Ty::UNIT => format!("extern fn({})", shown.join(", ")),
                    _ => format!("extern fn({}): {}", shown.join(", "), self.render(*result, whole)),
                }
            }
            TyKind::Fn(params, result, variadic, modes, is_unsafe) => {
                self.render_fn(params, *result, *variadic, modes, *is_unsafe, whole)
            }
        }
    }

    /// A type that something follows, as the `?` of an option: that of a
    /// function or a result is in parentheses, or it would be of what the
    /// function gives, or of the error.
    fn beside(&self, ty: Ty, whole: bool) -> String {
        let grouped = match self.kind(ty) {
            TyKind::Fn(..) | TyKind::CFn(..) | TyKind::Result(..) => true,
            TyKind::Adt(id) => self.adt(*id).instance.as_ref().is_some_and(|(t, _)| self.closures.contains_key(t)),
            _ => false,
        };
        let shown = self.render(ty, whole);
        if grouped { format!("({shown})") } else { shown }
    }

    /// A function type's signature: `fn(Int, var Array[Int]): Bool`.
    fn render_fn(
        &self,
        params: &[Ty],
        result: Ty,
        variadic: bool,
        modes: &[Mode],
        is_unsafe: bool,
        whole: bool,
    ) -> String {
        let mut shown: Vec<String> = params
            .iter()
            .zip(modes)
            .map(|(&t, mode)| match mode {
                Mode::Value => self.render(t, whole),
                mode => format!("{} {}", mode.keyword(), self.render(t, whole)),
            })
            .collect();
        if variadic && let Some(last) = shown.last_mut() {
            let element = match self.kind(*params.last().unwrap()) {
                TyKind::Array(element) => self.render(*element, whole),
                _ => last.clone(),
            };
            *last = format!("...{element}");
        }
        let keyword = if is_unsafe { "unsafe fn" } else { "fn" };
        let given = self.render(result, whole);
        match self.kind(result) {
            TyKind::Unit => format!("{keyword}({})", shown.join(", ")),
            // `fn(): Int | String` is a union, one of whose types is a function.
            TyKind::Union(_) => format!("{keyword}({}): ({given})", shown.join(", ")),
            _ => format!("{keyword}({}): {given}", shown.join(", ")),
        }
    }
}
