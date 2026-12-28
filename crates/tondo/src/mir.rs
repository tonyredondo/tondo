//! Mid-level IR: a control-flow graph per function.
//!
//! Reference counting is explicit: `Retain` and `Release` statements are
//! inserted during lowering, so code generation is a direct translation.

use crate::ast::{BinOp, UnaryOp};
use crate::hir::{self, ArrayOp, Callee, MapOp, Mutation, StrOp, TaskOp};
use crate::source::Span;
use crate::types::{Ty, TyKind, Types};

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct Local(pub u32);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct BlockId(pub u32);

/// One step of a place: a tuple element or record field, or a payload
/// component of an enum value known to hold that variant.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Proj {
    Field(u32),
    Variant(u32, u32),
    /// An array element at the index held by the local; out-of-bounds
    /// accesses panic at the span.
    Index(Local, Span),
    /// An element at an index known to be within bounds: `xs[i]` in
    /// `for i in 0..xs.length()`, or the entry a map's key found.
    InBounds(Local),
    /// The value a `Ref[T]` identifies, which is only read.
    Deref,
    /// The captures of a closure in a `fn` value, of the type given, which
    /// its body borrows (`inline`).
    Captures(Ty),
}

/// What a pass of a release build did, or could not do, at a place in the
/// source, in words for whoever wrote it (`tondo optimizations`).
#[derive(Clone, Debug)]
pub struct Remark {
    pub span: Span,
    /// One of `driver::OPTIMIZATION_KINDS`.
    pub kind: &'static str,
    pub text: String,
    /// The code the remark is of, when another place than its own: the
    /// call that keeps a value, which the text names after it.
    pub by: Option<By>,
    /// Of the library's code copied into the program: whether what it
    /// makes reaches the program's own code, which the view tells by
    /// default; the rest it tells when asked for its kind.
    pub given: bool,
    /// The inlined scope of the remark's own place, when its pass knows it,
    /// so that the library's code copied in two places is told at the
    /// program's call of the copy it is of.
    pub scope: Option<u32>,
    /// Of a call that stays a call: the function it calls, whose places
    /// the view sums after the regions decide them.
    pub callee: Option<u32>,
    /// That sum: how many places in the function called and what it calls
    /// make values on the heap, in regions of their own, and in the region
    /// the caller gives (`regions::summed`).
    pub places: Option<[usize; 3]>,
}

/// The code a remark names, and the inlined scope it is in, so that the
/// library's code copied in two places names the call of the copy it is in.
pub type By = (Span, Option<u32>);

/// A local or a path inside it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Place {
    pub local: Local,
    pub path: Vec<Proj>,
}

impl Place {
    pub fn local(local: Local) -> Place {
        Place { local, path: Vec::new() }
    }

    fn with(&self, proj: Proj) -> Place {
        let mut path = self.path.clone();
        path.push(proj);
        Place { local: self.local, path }
    }

    pub fn field(&self, index: u32) -> Place {
        self.with(Proj::Field(index))
    }

    pub fn variant_field(&self, variant: u32, index: u32) -> Place {
        self.with(Proj::Variant(variant, index))
    }

    pub fn index(&self, index: Local, span: Span) -> Place {
        self.with(Proj::Index(index, span))
    }

    /// An element at an index known to be within bounds.
    pub fn in_bounds(&self, index: Local) -> Place {
        self.with(Proj::InBounds(index))
    }

    pub fn deref(&self) -> Place {
        self.with(Proj::Deref)
    }
}

/// Whether `op` computes whole arrays, element by element (10.6): a call of
/// the runtime, whose operands an array's one pointer does not tell apart
/// from numbers.
pub fn element_wise(types: &Types, op: BinOp, left: Ty, right: Ty) -> bool {
    let array = |ty| matches!(types.kind(types.repr(ty)), TyKind::Array(_));
    !matches!(op, BinOp::Eq | BinOp::Ne) && (array(left) || array(right))
}

/// The type of the component a projection selects inside `ty`.
pub fn project(types: &Types, ty: Ty, proj: Proj) -> Ty {
    match proj {
        Proj::Field(index) => types.components(ty).expect("field of an aggregate")[index as usize],
        Proj::Variant(variant, index) => {
            types.variants(ty).expect("payload of an enum")[variant as usize][index as usize]
        }
        // Iteration also indexes maps (entries as `(K, V)`) and sets.
        Proj::Index(..) | Proj::InBounds(_) => match types.kind(types.repr(ty)) {
            TyKind::Array(element) | TyKind::Deque(element) | TyKind::Set(element) | TyKind::CArray(element, _) => {
                *element
            }
            TyKind::Map(key, value) => {
                types.lookup(&TyKind::Tuple(vec![*key, *value])).expect("map entry type is interned")
            }
            _ => unreachable!("index of a non-collection"),
        },
        Proj::Deref => types.handle_result(ty),
        Proj::Captures(captures) => captures,
    }
}

/// A record a binding held, which `split` keeps as a local for each field:
/// its name, its type, the inlined call it is of and the local it was;
/// each field is the binding named after it, `order.id`, or a record of
/// its own, and an `@secret` one has none.
#[derive(Clone, Debug)]
pub struct Split {
    pub name: String,
    pub ty: Ty,
    pub scope: Option<u32>,
    pub local: Local,
}

#[derive(Clone)]
pub struct Body {
    pub name: String,
    /// What the passes decided of it and why, while `TONDO_DUMP_MIR` asks
    /// for it (`mir_text`).
    pub notes: Vec<String>,
    /// What the passes decided of its source, while `tondo optimizations`
    /// asks for it.
    pub remarks: Vec<Remark>,
    pub locals: Vec<Ty>,
    /// Texts made in room the frame keeps, as only this function's borrows
    /// read them (`stack.rs`).
    pub framed: Vec<Local>,
    /// The names of the program's own bindings, for a debugger; the
    /// compiler's temporaries have none.
    pub names: Vec<Option<String>>,
    /// The bindings of the code inlined here, for a dump: the local, the
    /// binding's name, and the inlined call it is of (`inlined`).
    pub scoped: Vec<(Local, String, u32)>,
    /// The parameters of the code inlined here, which the call writes,
    /// before the first line of the function they belong to.
    pub arguments: Vec<Local>,
    /// The bindings `split` keeps as a local for each field, which a dump
    /// shows whole from the bindings named after their fields.
    pub split: Vec<Split>,
    /// The counted parts of each value `split` keeps as locals, which the
    /// value's release lets go of one after another before its check: the
    /// verifier reads it (`verify::rethrown_unchecked`), and no code does.
    pub parts: Vec<Vec<Local>>,
    pub params: Vec<Local>,
    /// Parameters passed as the address of the caller's place (a `mut self`
    /// or `var self` loan); reads and writes go through it.
    pub loans: Vec<bool>,
    /// Parameters owned by the function. Lowering sets this for affine
    /// values and `takes` can add a count for an optimization. Empty when
    /// it takes none.
    pub takes: Vec<bool>,
    /// Owned parameters of calls inlined here, each with its call's
    /// scope. The verifier checks the same exits as before inlining.
    pub inlined_takes: Vec<(Local, u32)>,
    /// The local that holds the result, unless it is `Unit` or `Never`.
    pub ret: Option<Local>,
    pub result: Ty,
    pub blocks: Vec<BlockData>,
    /// In a live build (toolchain 7.10): the hidden parameter that brings
    /// a frame's state from the old code, null in an ordinary call; the
    /// points where a frame can restart or move to new code; and where
    /// each local comes from, which names it across versions.
    pub osr: Option<Local>,
    pub points: Vec<Point>,
    pub origins: Vec<Origin>,
    /// In a live build, each wait, by where it is, and whether the
    /// statement it waits in can start again when a reload ends the wait.
    pub pauses: Vec<(Span, bool)>,
    /// Where the function starts, where each statement the program wrote
    /// starts to run (the statement of a block, and where the statement
    /// is), and each way its branches can go, which coverage counts
    /// (testing 10.3).
    pub span: Span,
    pub starts: Vec<(BlockId, usize, Span)>,
    /// Where each loop without a condition, `for { … }`, is written, from
    /// its `for` to its end: what names such a loop, whose code tells
    /// nothing of its `for`, by the one that holds all of its statements.
    pub loop_spans: Vec<Span>,
    pub ways: Vec<Way>,
    /// The calls inlined into the function, and the one each block's code
    /// comes from, when it comes from one (`inline`).
    pub inlined: Vec<Inlined>,
    pub scopes: Vec<Option<u32>>,
    /// The features of `cpu.Feature` it needs beyond the build's level, a
    /// bit each (toolchain 7.8): it is compiled with them, and never
    /// inlined into a function that needs fewer.
    pub needs: u32,
    /// Whether its `Vector[T]` takes the width of its code (18.11): a
    /// function with a clone of 256 bits for its version, or the clone,
    /// which only such functions inline, as the others have one width.
    pub widest: bool,
    /// Why the function's region may last as long as the program or a
    /// task: it is `main`, an export or the body of a task. The regions
    /// pass leaves on the heap there an array that a loop empties to fill
    /// again, whose room a region would keep to its end (`regions`).
    pub lasting: Option<String>,
    /// The statements that make a value in one of the function's regions,
    /// by block and position (`regions`), and the region: 0, its own,
    /// which it leaves at each of its returns; n, that of its loop n - 1
    /// (`loops`), which each turn empties.
    pub region: Vec<((u32, u32), u32)>,
    /// The loops a region may be of: each one's head, and the blocks that
    /// go back to it.
    pub loops: Vec<(u32, Vec<u32>)>,
    /// The function it is a copy of, when it is one that makes what it
    /// returns in a region its caller gives, as a parameter after its own;
    /// and the statements that make a value there.
    pub copy_of: Option<u32>,
    pub given: Vec<(u32, u32)>,
    /// The calls of copies that take a region, by block and position, and
    /// the region each gives: one of the function's, or none for the one
    /// it was given.
    pub region_calls: Vec<((u32, u32), Option<u32>)>,
    /// The statements of `region` and `given` whose text an append may
    /// later grow in place, which take the room the heap's block would
    /// hold, so that they grow by the heap's steps (`regions::growable`).
    pub growable: Vec<(u32, u32)>,
}

/// A call inlined: the function it called and where that function is,
/// where the call was, and the inlined call that holds it, when one does.
#[derive(Clone, Debug)]
pub struct Inlined {
    pub name: String,
    pub span: Span,
    pub call: Span,
    pub parent: Option<u32>,
}

/// A way a branch of the program can go: the statement of the block it
/// starts at, the branch it belongs to (an `if`, a `match`, `&&` or `||`),
/// where the way is, and what it is called: `then`, `else`, `evaluated`,
/// `short-circuited`, or `arm`, which is called by its pattern.
#[derive(Clone, Debug)]
pub struct Way {
    pub block: BlockId,
    pub at: usize,
    pub branch: Span,
    pub span: Span,
    pub label: &'static str,
}

/// Where a statement starts in a live build: a frame stopped at its probe
/// can restart there, or move to the same point of the new code with the
/// locals live there.
#[derive(Clone, Debug)]
pub struct Point {
    /// The statement: its place among the statements and blocks of the
    /// function, and where it is.
    pub path: Vec<u32>,
    pub span: Span,
    /// The block its check starts at, and the one its code does, after it.
    pub begins: BlockId,
    pub continues: BlockId,
    pub state: Vec<Local>,
    /// Of those that may move and hold something to let go of, the ones a
    /// frame may have given away by then, and the ones that the code from
    /// there on only lets go of.
    pub gone: Vec<Local>,
    pub unread: Vec<Local>,
    /// Of the same, the ones that some elements may have left by then.
    pub holed: Vec<Local>,
    /// Those of a `Copy` type that a pattern may have moved a part out of by
    /// then, as the temporary that a `match` looks at.
    pub spent: Vec<Local>,
    /// What the function owns of what it was called with, which the state
    /// leaves out, that a frame may have given away by then, as no call can
    /// pass it again; and what the code from there on reads of it.
    pub given: Vec<Argument>,
    pub needs: Vec<Argument>,
    /// What the statement is, for matching it with one of the new code,
    /// and how many `defer`s are registered there.
    pub kind: &'static str,
    pub defers: u32,
    /// The bindings the statement declares, whether they are `var`s, what
    /// bindings it reads, and how many loops the statement is in.
    pub binds: Vec<String>,
    pub changes: bool,
    pub reads: Vec<String>,
    pub loops: u32,
    /// Whether its code may wait, as a call of a function that may, or a
    /// task started that may wait for a place of a limit: an entry asks
    /// nothing after the code it runs again, so a wait there cut short, as
    /// by a cancellation, would leave the frame a value made up, or a spawn
    /// no task (11.17).
    pub waits: bool,
    /// An entry a patch adds to the point it names, which runs the
    /// statements of the points in `runs`, that a frame from the old code
    /// passed, and goes on there.
    pub entry_of: Option<u32>,
    pub runs: Vec<u32>,
}

/// What a function owns of what it was called with: a parameter, by its
/// place, or one of what the closure that is its first one captured, by the
/// capture's place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Argument {
    pub param: u32,
    pub capture: Option<u32>,
}

impl Argument {
    /// What a function owns of what it is called with: the parameters it
    /// takes, and what a closure captured, which its first parameter, that
    /// has no name, holds. A closure that gives no capture away has them
    /// too: a frame of one that did may come to its code.
    pub fn owned(
        types: &Types,
        params: &[Local],
        takes: &[bool],
        locals: &[Ty],
        names: &[Option<String>],
    ) -> Vec<Argument> {
        let taken = (0u32..).zip(takes).filter(|(_, own)| **own).map(|(param, _)| Argument { param, capture: None });
        let closure = params.first().filter(|env| names[env.0 as usize].is_none()).map(|env| locals[env.0 as usize]);
        let captures = (0u32..).zip(closure.map_or(&[][..], |ty| types.captures(ty)));
        let given = captures.filter(|(_, field)| types.needs_drop(field.ty) && !types.is_copy(field.ty));
        taken.chain(given.map(|(capture, _)| Argument { param: 0, capture: Some(capture) })).collect()
    }
}

/// Where a local comes from: a binding's name, a parameter, or the
/// statement whose lowering made it and its place among those it made.
#[derive(Clone, Debug, PartialEq)]
pub enum Origin {
    Named(String),
    Param(u32),
    Made(Vec<u32>, u32),
}

impl Body {
    /// The inlined call or compiled template that owns the statements
    /// of this block. None for the function's own statements.
    pub fn scope(&self, block: usize) -> Option<u32> {
        self.scopes.get(block).copied().flatten()
    }

    /// A read or reservation moved outside its inlined call is
    /// synthetic there. Using the call site would log an extra hit
    /// before the first iteration, even if the loop never runs.
    pub fn moved_span(&self, from: usize, to: usize, span: Span) -> Span {
        if self.scope(from) == self.scope(to) { span } else { Span::default() }
    }

    pub fn place_ty(&self, types: &Types, place: &Place) -> Ty {
        place.path.iter().fold(self.locals[place.local.0 as usize], |ty, &proj| project(types, ty, proj))
    }

    /// The type of an operand.
    pub fn operand_ty(&self, types: &Types, operand: &Operand) -> Ty {
        match operand {
            Operand::Copy(place) => self.place_ty(types, place),
            Operand::Const(Const::Int(_, ty) | Const::Float(_, ty) | Const::Bytes(_, ty)) => *ty,
            Operand::Const(Const::Char(_)) => Ty::CHAR,
            Operand::Const(Const::Bool(_)) => Ty::BOOL,
            Operand::Const(Const::Str(_)) => Ty::STRING,
            Operand::Const(Const::Unit) => Ty::UNIT,
        }
    }
}

#[derive(Clone)]
pub struct BlockData {
    pub stmts: Vec<Statement>,
    pub terminator: Terminator,
}

#[derive(Clone)]
pub enum Statement {
    Assign(Place, Box<Rvalue>, Span),
    /// Takes one more reference to every counted value inside the place.
    Retain(Place),
    /// Releases every counted value inside the place.
    Release(Place),
    /// Registers a `defer` cleanup with the runtime: the body to call and
    /// the closure it receives, run if a panic unwinds the scope (15.7).
    DeferPush(hir::FnId, Place),
    /// Unregisters the most recent cleanup before running it normally.
    DeferPop,
    /// Makes the local the address of the place, made unique first: a
    /// binding that borrows an element of a collection (13.3).
    Lend(Local, Place),
    /// Zeroes a binding whose value moved away, so that releasing it at
    /// the end of its scope releases nothing.
    Clear(Local),
    /// In a debug build, the scope of a binding that was lent what it names
    /// ended: the debugger shows it no more. It is read for what its block
    /// gives, and lent again at a loop's next turn, as if this were not here.
    Ended(Local),
    /// Zeroes a component of a temporary whose value moved away, out of a
    /// `match` or a `?`, so that releasing the temporary leaves it.
    Moved(Place),
    /// Makes the local the address of the state a `std.sync` guard locks.
    LendAt(Local, Operand),
    /// Loads the state of a point from the hidden parameter (toolchain 7.10).
    OsrLoad(u32),
    /// In a debug build, an error leaves the function, from a `fail` or a
    /// `?` at the span; for a `?` on a call of a function, that function's
    /// span. A debugger that catches errors stops where one starts
    /// (toolchain 7.6).
    Failing(Operand, Span, Option<Span>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Operand {
    Copy(Place),
    Const(Const),
}

impl Operand {
    pub fn local(local: Local) -> Operand {
        Operand::Copy(Place::local(local))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Const {
    Int(i128, Ty),
    /// The bits of an `f64`; `Float32` constants are exactly representable.
    Float(u64, Ty),
    Char(char),
    Bool(bool),
    Str(String),
    /// An embedded file's bytes, of its `Array[Byte]` type.
    Bytes(std::sync::Arc<[u8]>, Ty),
    Unit,
}

/// What else a call lends of an array a region of it is lent from.
#[derive(Clone, Debug)]
pub enum Overlap {
    Region([Option<Operand>; 3]),
    Index(Operand),
}

/// What the check after a statement hears besides the unwinding that the
/// statement itself started (15.9).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hears {
    /// The panic of a task of the `recover`, or a passed deadline.
    All,
    /// Neither: the statement gave a counted value that the unwinding's way
    /// does not release. They wait for the next check, by when the value is
    /// the frame's.
    Own,
    /// Neither, as the statement did what a `defer` that the code registers
    /// next undoes; but after some of these checks since that panic came, one
    /// hears it, so that a loop with no other ends (`Task::hears_late`).
    Later,
}

#[derive(Clone)]
pub enum Rvalue {
    Use(Operand),
    Unary(UnaryOp, Operand),
    /// Checked arithmetic, shifts, bitwise operators and comparisons
    /// (including structural equality). `and`/`or` are lowered to control flow.
    Binary(BinOp, Operand, Operand),
    /// Unchecked `+ 1`, used by range iteration after its bound check.
    Increment(Operand),
    /// A sum, difference or product of `Int`s that cannot overflow, as
    /// `prove` shows or a length less one is, without the check; or a
    /// quotient or remainder of one `prove` showed is not negative by a
    /// power of two, without signs; or `>=` or `<` without signs, as
    /// `prove` makes of `x < 0` and `x >= bound` with a bound not negative.
    Exact(BinOp, Operand, Operand),
    Call(Callee, Vec<Operand>),
    /// A named function as a `fn(...)` value: a static object.
    FnValue(hir::FnId),
    /// The address of an `extern fn`.
    ExternFn(u32),
    /// The address of a C function that runs the function, the body of a
    /// closure without captures when the flag is set (FFI).
    Callback(hir::FnId, bool),
    /// The size, or with the flag the alignment, of a type in memory.
    Layout(Ty, bool),
    /// A value of the type boxed for a `reflect.Value`, which retains one
    /// that was copied when the flag is set; or the value out of a box; or
    /// whether a box holds one.
    Reflect(hir::ReflectOp, Ty, Vec<Operand>, bool),
    /// An array as a C array of the destination's type, or the reverse.
    Fixed(Operand, Span),
    /// A call through a `fn(...)` value.
    CallIndirect(Operand, Vec<Operand>),
    /// A closure boxed into a `fn(...)` value whose code is the body; the
    /// flag retains captures copied rather than moved.
    Erase(Operand, hir::FnId, bool),
    /// Starts a task that calls a `fn()` value, which the task takes; the
    /// first flag retains one that was copied rather than moved, and the
    /// second marks a detached task, which takes no place of a limit and so
    /// never waits (11.17).
    Spawn(Operand, bool, bool),
    /// Whether a `Spawn` that may wait for a place gave a join: none when
    /// its wait ended early, and it started no task (11.17).
    Started(Operand),
    /// Gives the runner the members of a suite: each node of the test tree
    /// with the `fn()` value that runs it, taken as `Spawn` takes its body.
    TestMembers(Vec<(u32, Operand, bool)>),
    /// An operation of a `Join` or a `Group`, receiver first; flags mark
    /// copied operands to retain as they move in, as a join into a group.
    TaskOp(TaskOp, Vec<Operand>, Vec<bool>, Span),
    /// `select` (11.14): completes one of the operations and gives its
    /// index, -1 for `else` when the flag (blocking) is false, or -2 when
    /// the task is cancelled.
    Select(Vec<SelectCase>, bool, Span),
    /// Whether the current task is cancelled, and stops here (11.15): at each
    /// call, or only when the cancel ended a wait of its.
    Cancelled(hir::Stops),
    /// Whether the statement before panicked, and the code unwinds to the
    /// nearest `recover` (15.9); or whether it is to unwind for what the
    /// check hears besides.
    Unwinding(Hears),
    /// In a live build, what the probe of the line that starts at the
    /// point said: go on (0), restart the frame (1), or move it to the new
    /// code (2) (toolchain 7.10).
    Restart(u32),
    /// The state of the point, handed to the runtime, which gives it back
    /// as the new code's point expects it; null when it does not move.
    Transfer(u32),
    /// A call of the function's new code with the state the runtime gave.
    CallOsr(hir::FnId, Vec<Operand>, Operand),
    /// The point the state of the hidden parameter is for.
    OsrPoint,
    Concat(Vec<Piece>),
    /// A tuple or record from its components in declaration order. The
    /// destination is always a fresh local, so components never alias it.
    Aggregate(Vec<Operand>),
    /// An enum value of the given variant, from its payload components.
    Variant(u32, Vec<Operand>),
    /// The variant index of an enum value, as the enum's tag type.
    Discriminant(Place),
    /// A numeric conversion (18.6) to the destination's type, or to
    /// `T ! NumericConversionError` when it can fail.
    Convert(Operand),
    /// `[a, b, c]`; a flag marks an element that was copied, not moved, and
    /// must be retained once stored.
    Array(Vec<Operand>, Vec<bool>),
    /// An intrinsic array or deque operation, receiver first.
    ArrayOp(ArrayOp, Vec<Operand>, Span),
    /// `array[start:end:step]`.
    Slice(Operand, [Option<Operand>; 3], Span),
    /// Replaces the elements a slice of the array at the place selects with
    /// those of an array of the same length.
    AssignSlice(Place, [Option<Operand>; 3], Operand, Span),
    /// Panics with `P0004` when a region of the array, lent by a call,
    /// shares an element with another region or with the element at an
    /// index lent by the same call (16.4).
    CheckRegion(Operand, [Option<Operand>; 3], Overlap, Span),
    /// The number of elements of any collection, or of scalars of a string.
    Length(Operand),
    /// An intrinsic string operation, string first.
    StrOp(StrOp, Vec<Operand>, Span),
    /// A raw operation of a `Pointer[T]`, the pointer first; the flag
    /// retains a written value that was copied rather than moved.
    Pointer(hir::PointerOp, Vec<Operand>, bool),
    /// A map or set query, collection first.
    MapOp(MapOp, Vec<Operand>, Span),
    /// A method that changes the collection at the place (made unique
    /// first); flags mark copied operands to retain as they move in.
    Mutate(Mutation, Place, Vec<Operand>, Vec<bool>, Span),
}

/// One operation of a `select`.
#[derive(Clone)]
pub struct SelectCase {
    /// Whether a value it sends stays its binding's when another operation
    /// wins, as one that is not `Copy` does: the binding holds its only
    /// reference, and the `select` empties it when this one wins, before
    /// anything asks whether the task unwinds.
    pub stays: bool,
    /// `receive`, `send`, `wait` or `next`; `None` for `time.sleep`.
    pub op: Option<TaskOp>,
    pub operands: Vec<Operand>,
    /// Receives the result of `receive`, `next` or `wait` when it completes.
    pub out: Local,
    /// A value to send that was copied, not moved: retained before waiting.
    pub retain: bool,
}

#[derive(Clone)]
pub enum Piece {
    Text(String),
    Value(Operand, Ty),
    /// First, the string at the place, which the rest is appended to in its
    /// own block when nothing else holds it, or which is released once the
    /// text is built: `x = "{x}..."`, assigned to the place.
    Taken(Place),
}

#[derive(Clone)]
pub enum Terminator {
    Goto(BlockId),
    Branch(Operand, BlockId, BlockId),
    Return(Operand),
    Panic { code: u32, message: Option<Operand>, span: Span },
    Unreachable,
}

/// The blocks of the loops of a body that hold no other loop and call
/// nothing, but what the processor does in one instruction: where each
/// instruction counts.
pub fn tight_loops(blocks: &[BlockData]) -> Vec<bool> {
    inner_loops(blocks, false)
}

/// Where the release at `at` is, when it may wait for a task or a process: the
/// check for a cancellation or a panic after it says so, as a release has no
/// place of its own and a value's may be several, one for each part.
pub fn release_place(stmts: &[Statement], at: usize) -> Option<Span> {
    let mut rest = stmts[at..].iter().skip_while(|s| matches!(s, Statement::Release(_)));
    match rest.next()? {
        Statement::Assign(_, rvalue, span) if matches!(stmts[at], Statement::Release(_)) => {
            let check = matches!(**rvalue, Rvalue::Cancelled(_) | Rvalue::Unwinding(_));
            (check && *span != Span::default()).then_some(*span)
        }
        _ => None,
    }
}

/// The place of a check itself: none where it says that of the release before
/// it, which is empty (`release_place`), so that the check starts no line, also
/// in another block than its release, as a pass may leave it.
pub fn check_place(span: Span) -> Span {
    if span.start == span.end { Span::default() } else { span }
}

/// The blocks a terminator goes to.
pub fn successors(terminator: &Terminator) -> Vec<usize> {
    match terminator {
        Terminator::Goto(to) => vec![to.0 as usize],
        Terminator::Branch(_, then, otherwise) => vec![then.0 as usize, otherwise.0 as usize],
        _ => Vec::new(),
    }
}

/// The places of code that a remark can be of, each with the inlined scope
/// it is in, and the same without scopes.
type Places = (crate::hash::FastSet<(Span, Option<u32>)>, crate::hash::FastSet<Span>);

/// Empties the blocks that no way from the entry reaches, as an arm a
/// pass decided against leaves them, so that the passes after it neither
/// work on that code nor speak of it; and forgets what the passes before
/// said of it alone: each remark at a place of the code that goes, and of
/// none that stays (toolchain 7.18). A place is a statement's, an index's
/// or a panic's span, or an inlined call's, in its inlined scope.
pub fn cut_off(body: &mut Body) {
    let reached = crate::inline::reachable(body);
    let gone: Vec<usize> = (0..body.blocks.len())
        .filter(|&block| {
            let data = &body.blocks[block];
            !reached[block] && (!data.stmts.is_empty() || !matches!(data.terminator, Terminator::Unreachable))
        })
        .collect();
    if gone.is_empty() {
        return;
    }
    if !body.remarks.is_empty() {
        let left = places(body, (0..body.blocks.len()).filter(|&block| reached[block]));
        let cut = places(body, gone.iter().copied());
        let of = |(places, spans): &Places, remark: &Remark| match remark.scope {
            Some(scope) => places.contains(&(remark.span, Some(scope))),
            None => spans.contains(&remark.span),
        };
        body.remarks.retain(|remark| !of(&cut, remark) || of(&left, remark));
    }
    for block in gone {
        body.blocks[block].stmts.clear();
        body.blocks[block].terminator = Terminator::Unreachable;
    }
}

/// The places of the code of the blocks.
fn places(body: &mut Body, blocks: impl Iterator<Item = usize>) -> Places {
    let mut places = crate::hash::FastSet::default();
    for block in blocks {
        let scope = body.scopes.get(block).copied().flatten();
        let data = &mut body.blocks[block];
        for statement in &mut data.stmts {
            if let Statement::Assign(_, _, span) | Statement::Failing(_, span, _) = statement {
                places.insert((*span, scope));
            }
            crate::inline::visit_statement(statement, &mut |place| {
                for projection in &place.path {
                    if let Proj::Index(_, span) = projection {
                        places.insert((*span, scope));
                    }
                }
            });
        }
        if let Terminator::Panic { span, .. } = &data.terminator {
            places.insert((*span, scope));
        }
        let mut inlined = scope;
        while let Some(call) = inlined.and_then(|scope| body.inlined.get(scope as usize)) {
            places.insert((call.call, call.parent));
            inlined = call.parent;
        }
    }
    let spans = places.iter().map(|&(span, _)| span).collect();
    (places, spans)
}

/// A counted loop, as the lowering makes `for i in a..b` and `for item in
/// items`: its head tests `counter < last` and goes to `entry` or out, its
/// step adds one to the counter and goes back to the head, `before` is the
/// one block outside it that goes to the head, and `inside` marks its
/// blocks but the head. One of `for i in a..=b` tests `counter <= last`,
/// and its `latch`, the one way to the step, leaves after the turn of
/// `last`, so that the counter never steps past it.
pub struct Counted {
    pub head: usize,
    pub step: usize,
    pub entry: usize,
    pub before: usize,
    pub counter: Local,
    pub last: Local,
    pub inside: Vec<bool>,
    pub latch: Option<usize>,
}

impl Counted {
    /// Whether it runs the turn of `last` too, as `a..=b` does.
    pub fn inclusive(&self) -> bool {
        self.latch.is_some()
    }
}

/// The latch of a loop over `a..=b` that goes to `step`: its one way
/// there, which tests `counter == last` and leaves when it holds.
pub fn latch(
    blocks: &[BlockData],
    predecessors: &[Vec<usize>],
    step: usize,
    counter: Local,
    last: Local,
) -> Option<usize> {
    let local = |operand: &Operand| match operand {
        Operand::Copy(Place { local, path }) if path.is_empty() => Some(*local),
        _ => None,
    };
    let &[latch] = &predecessors[step][..] else { return None };
    let (Terminator::Branch(done, _, on), [Statement::Assign(tested, comparison, _)]) =
        (&blocks[latch].terminator, &blocks[latch].stmts[..])
    else {
        return None;
    };
    let Rvalue::Binary(crate::ast::BinOp::Eq, left, right) = &**comparison else { return None };
    let compared = (local(left) == Some(counter) && local(right) == Some(last))
        || (local(left) == Some(last) && local(right) == Some(counter));
    (compared && on.0 as usize == step && tested.path.is_empty() && local(done) == Some(tested.local)).then_some(latch)
}

/// The counted loops of a body.
pub fn counted_loops(blocks: &[BlockData]) -> Vec<Counted> {
    let local = |operand: &Operand| match operand {
        Operand::Copy(Place { local, path }) if path.is_empty() => Some(*local),
        _ => None,
    };
    let mut predecessors = vec![Vec::new(); blocks.len()];
    for (block, data) in blocks.iter().enumerate() {
        for to in successors(&data.terminator) {
            predecessors[to].push(block);
        }
    }
    let mut found = Vec::new();
    for (step, data) in blocks.iter().enumerate() {
        // The step: `counter = counter + 1`, back to the head.
        let (Terminator::Goto(head), [Statement::Assign(place, increment, _)]) = (&data.terminator, &data.stmts[..])
        else {
            continue;
        };
        let Rvalue::Increment(counted) = &**increment else { continue };
        let (head, counter) = (head.0 as usize, place.local);
        if !place.path.is_empty() || local(counted) != Some(counter) {
            continue;
        }
        // The head: `test = counter < last`, then the loop or out.
        let (Terminator::Branch(test, entry, _), [Statement::Assign(tested, comparison, _)]) =
            (&blocks[head].terminator, &blocks[head].stmts[..])
        else {
            continue;
        };
        let Rvalue::Binary(op @ (crate::ast::BinOp::Lt | crate::ast::BinOp::Le), left, right) = &**comparison else {
            continue;
        };
        let (Some(last), true) = (local(right), local(left) == Some(counter)) else { continue };
        let entry = entry.0 as usize;
        if local(test) != Some(tested.local) {
            continue;
        }
        let latch = match op {
            crate::ast::BinOp::Le => match latch(blocks, &predecessors, step, counter, last) {
                Some(latch) => Some(latch),
                None => continue,
            },
            _ => None,
        };
        // Its blocks: those that reach the step without the head.
        let mut inside = vec![false; blocks.len()];
        let mut pending = vec![step];
        while let Some(block) = pending.pop() {
            if block == head || std::mem::replace(&mut inside[block], true) {
                continue;
            }
            pending.extend(&predecessors[block]);
        }
        let outside: Vec<usize> = predecessors[head].iter().copied().filter(|&p| !inside[p]).collect();
        if let (&[before], true) = (&outside[..], inside[entry]) {
            found.push(Counted { head, step, entry, before, counter, last, inside, latch });
        }
    }
    found
}

/// Whether an rvalue calls a function: a native the processor does in one
/// instruction, as a square root, calls nothing, nor an operation of a
/// number the code generator writes as instructions, as `leadingZeros`.
pub fn calls(rvalue: &Rvalue) -> bool {
    match rvalue {
        Rvalue::Call(Callee::Std(hir::StdFn::Native(index)), _) => {
            let symbol = hir::NATIVES[*index as usize].symbol;
            !hir::IN_ONE_INSTRUCTION.contains(&symbol) && !hir::IN_PLACE.contains(&symbol)
        }
        Rvalue::Call(Callee::Std(hir::StdFn::Number(op)), _) => op.calls(),
        Rvalue::Call(..) | Rvalue::CallIndirect(..) => true,
        _ => false,
    }
}

/// The blocks of the loops of a body that hold no other loop, and, unless
/// `calling`, call nothing.
pub fn inner_loops(blocks: &[BlockData], calling: bool) -> Vec<bool> {
    let successors = |block: usize| match &blocks[block].terminator {
        Terminator::Goto(to) => vec![to.0 as usize],
        Terminator::Branch(_, then, otherwise) => vec![then.0 as usize, otherwise.0 as usize],
        _ => Vec::new(),
    };
    // A jump to a block whose walk has not ended closes a loop.
    let (mut walked, mut stack, mut closing) = (vec![0u8; blocks.len()], vec![(0, 0)], Vec::new());
    if blocks.is_empty() {
        return Vec::new();
    }
    walked[0] = 1;
    while let Some((block, next)) = stack.pop() {
        match successors(block).get(next).copied() {
            Some(to) => {
                stack.push((block, next + 1));
                match walked[to] {
                    0 => {
                        walked[to] = 1;
                        stack.push((to, 0));
                    }
                    1 => closing.push((block, to)),
                    _ => {}
                }
            }
            None => walked[block] = 2,
        }
    }
    let mut before = vec![Vec::new(); blocks.len()];
    for block in 0..blocks.len() {
        for to in successors(block) {
            before[to].push(block);
        }
    }
    let loops: Vec<(usize, Vec<bool>)> = closing
        .iter()
        .map(|&(last, head)| {
            let mut inside = vec![false; blocks.len()];
            inside[head] = true;
            let mut left = vec![last];
            while let Some(block) = left.pop() {
                if !inside[block] {
                    inside[block] = true;
                    left.extend(&before[block]);
                }
            }
            (head, inside)
        })
        .collect();
    let calls = |block: &BlockData| {
        block.stmts.iter().any(|stmt| matches!(stmt, Statement::Assign(_, rvalue, _) if calls(rvalue)))
    };
    let mut tight = vec![false; blocks.len()];
    for (head, inside) in &loops {
        let called = !calling && blocks.iter().zip(inside).any(|(block, inside)| *inside && calls(block));
        if !called && !loops.iter().any(|(other, _)| other != head && inside[*other]) {
            tight.iter_mut().zip(inside).for_each(|(block, inside)| *block |= inside);
        }
    }
    tight
}

/// The locals each block reads before writing them, on some path from its
/// start (toolchain 7.10): what a frame must bring to start there.
pub fn live_in(blocks: &[BlockData], locals: usize) -> Vec<Vec<Local>> {
    live_in_bits(blocks, locals)
        .iter()
        .map(|bits| {
            (0..locals as u32).map(Local).filter(|l| bits[l.0 as usize / 64] & (1 << (l.0 % 64)) != 0).collect()
        })
        .collect()
}

/// As `live_in`, each block's as bits, 64 locals a word.
pub fn live_in_bits(blocks: &[BlockData], locals: usize) -> Vec<Vec<u64>> {
    needed_in(blocks, locals, None)
}

/// As `live_in_bits`; with `named`, whether each local is a binding, letting
/// go of a local does not count as reading it, nor does copying it to one
/// the compiler made and only lets go of, as an assignment does with the
/// value it replaces.
pub fn needed_in(blocks: &[BlockData], locals: usize, named: Option<Vec<bool>>) -> Vec<Vec<u64>> {
    let words = locals.div_ceil(64).max(1);
    let set = |bits: &mut [u64], local: Local| bits[local.0 as usize / 64] |= 1 << (local.0 % 64);
    let unset = |bits: &mut [u64], local: Local| bits[local.0 as usize / 64] &= !(1 << (local.0 % 64));
    let releases = named.is_none();
    let mut kept = named.unwrap_or_default();
    if !releases {
        let mut used = Vec::new();
        for block in blocks {
            let read = block.stmts.iter().filter(|statement| !matches!(statement, Statement::Release(_)));
            read.for_each(|statement| statement_locals(statement, &mut used, &mut Vec::new()));
            terminator_uses(&block.terminator, &mut used);
        }
        used.into_iter().for_each(|local| kept[local.0 as usize] = true);
    }
    let lets_go = |statement: &Statement| match statement {
        _ if releases => false,
        Statement::Release(_) => true,
        Statement::Assign(to, value, _) => {
            to.path.is_empty()
                && !kept[to.local.0 as usize]
                && matches!(&**value, Rvalue::Use(Operand::Copy(from)) if from.path.is_empty())
        }
        _ => false,
    };
    // What each block reads first and what it writes, as one pass back
    // through it gives them.
    let mut reads = vec![vec![0u64; words]; blocks.len()];
    let mut writes = vec![vec![0u64; words]; blocks.len()];
    for (index, block) in blocks.iter().enumerate() {
        let (read, written) = (&mut reads[index], &mut writes[index]);
        let mut step = |used: &[Local], defined: &[Local]| {
            for &local in defined {
                unset(read, local);
                set(written, local);
            }
            for &local in used {
                set(read, local);
            }
        };
        let (mut used, defined) = (Vec::new(), Vec::new());
        terminator_uses(&block.terminator, &mut used);
        step(&used, &defined);
        for statement in block.stmts.iter().rev() {
            let (mut used, mut defined) = (Vec::new(), Vec::new());
            statement_locals(statement, &mut used, &mut defined);
            if lets_go(statement) {
                used.clear();
            }
            step(&used, &defined);
        }
    }
    let successors = |terminator: &Terminator| -> Vec<usize> {
        match terminator {
            Terminator::Goto(target) => vec![target.0 as usize],
            Terminator::Branch(_, then, otherwise) => vec![then.0 as usize, otherwise.0 as usize],
            _ => Vec::new(),
        }
    };
    let mut live = vec![vec![0u64; words]; blocks.len()];
    let mut changed = true;
    while changed {
        changed = false;
        for index in (0..blocks.len()).rev() {
            let mut out = vec![0u64; words];
            for successor in successors(&blocks[index].terminator) {
                for (word, bits) in out.iter_mut().zip(&live[successor]) {
                    *word |= bits;
                }
            }
            let inward: Vec<u64> = (0..words).map(|w| reads[index][w] | (out[w] & !writes[index][w])).collect();
            if inward != live[index] {
                live[index] = inward;
                changed = true;
            }
        }
    }
    live
}

/// The locals that some path to each block's start leaves given away, as
/// bits: cleared or moved out of, and not assigned since. No value is given
/// away from where a local only points: the checker refuses to move one out
/// of a loan, as inside a `lock`, and out of a `Ref` (`E1406`). A closure
/// takes a binding it captures into itself, which clears it, and its body
/// moves a capture it gives away out of the closure. An element moved out
/// of an array leaves the array: a loop took it, and its cursor, which goes
/// along, is past it. With `elements`, one that left makes the array count
/// too: its place there is zeros, which a conversion of the whole would read.
pub fn gone_in(blocks: &[BlockData], locals: usize, elements: bool) -> Vec<Vec<u64>> {
    let mut gone = vec![vec![0u64; locals.div_ceil(64).max(1)]; blocks.len()];
    let mut next: Vec<usize> = (0..blocks.len()).collect();
    while let Some(index) = next.pop() {
        let mut out = gone[index].clone();
        let mut set = |local: Local, given: bool| {
            let (word, bit) = (local.0 as usize / 64, 1 << (local.0 % 64));
            out[word] = if given { out[word] | bit } else { out[word] & !bit };
        };
        for statement in &blocks[index].stmts {
            match statement {
                Statement::Clear(local) => set(*local, true),
                Statement::Moved(place)
                    if !elements && place.path.iter().any(|p| matches!(p, Proj::Index(..) | Proj::InBounds(_))) => {}
                Statement::Moved(place) => set(place.local, true),
                _ => {
                    let (mut used, mut defined) = (Vec::new(), Vec::new());
                    statement_locals(statement, &mut used, &mut defined);
                    defined.into_iter().for_each(|local| set(local, false));
                }
            }
        }
        for successor in successors(&blocks[index].terminator) {
            let before = gone[successor].clone();
            gone[successor].iter_mut().zip(&out).for_each(|(word, bits)| *word |= bits);
            if gone[successor] != before {
                next.push(successor);
            }
        }
    }
    gone
}

/// What gives each local a value, if anything does: a parameter has one
/// from the start, `Some(None)`, and otherwise the first place in the
/// source that assigns it says from where it has.
pub fn written(body: &Body) -> Vec<Option<Option<Span>>> {
    let mut written = vec![None; body.locals.len()];
    body.params.iter().for_each(|local| written[local.0 as usize] = Some(None));
    for statement in body.blocks.iter().flat_map(|block| &block.stmts) {
        let (mut used, mut defined) = (Vec::new(), Vec::new());
        statement_locals(statement, &mut used, &mut defined);
        // A record is often written a field at a time.
        let mut at = None;
        if let Statement::Assign(place, _, span) = statement {
            defined.push(place.local);
            at = Some(*span);
        }
        for local in defined {
            let known = &mut written[local.0 as usize];
            *known = match (*known, at) {
                (None, at) => Some(at),
                (Some(Some(first)), Some(at)) if at.start < first.start => Some(Some(at)),
                (Some(Some(_)), None) => Some(None),
                (known, _) => known,
            };
        }
    }
    for local in &body.arguments {
        if written[local.0 as usize].is_some() {
            written[local.0 as usize] = Some(None);
        }
    }
    written
}

/// Which of `kept` each block's end finds assigned on every path to it,
/// from `given`, as a program's parameters: a bit for each, in `kept`'s
/// order, the first 64. Only those are followed, so that a function costs
/// its blocks and statements, and not those times all its locals.
pub fn assigned_at_end(blocks: &[BlockData], given: &[Local], kept: &[Local], locals: usize) -> Vec<u64> {
    let mut bit = vec![0u64; locals];
    for (index, local) in kept.iter().enumerate().take(64) {
        bit[local.0 as usize] = 1 << index;
    }
    let bits = |locals: &[Local]| locals.iter().fold(0, |mask, local| mask | bit[local.0 as usize]);
    let writes: Vec<u64> = blocks
        .iter()
        .map(|block| {
            let (mut used, mut defined) = (Vec::new(), Vec::new());
            for statement in &block.stmts {
                statement_locals(statement, &mut used, &mut defined);
            }
            bits(&defined)
        })
        .collect();
    let mut before: Vec<Vec<usize>> = vec![Vec::new(); blocks.len()];
    for (index, block) in blocks.iter().enumerate() {
        match block.terminator {
            Terminator::Goto(target) => before[target.0 as usize].push(index),
            Terminator::Branch(_, then, otherwise) => {
                before[then.0 as usize].push(index);
                before[otherwise.0 as usize].push(index);
            }
            _ => {}
        }
    }
    let entry = bits(given);
    let mut assigned = vec![u64::MAX; blocks.len()];
    let mut changed = true;
    while changed {
        changed = false;
        for index in 0..blocks.len() {
            let reached = match index {
                0 => entry,
                _ if before[index].is_empty() => 0,
                _ => before[index].iter().fold(u64::MAX, |mask, &b| mask & assigned[b]),
            };
            let now = reached | writes[index];
            if now != assigned[index] {
                assigned[index] = now;
                changed = true;
            }
        }
    }
    assigned
}

fn place_uses(place: &Place, used: &mut Vec<Local>) {
    used.push(place.local);
    for projection in &place.path {
        if let Proj::Index(index, _) | Proj::InBounds(index) = projection {
            used.push(*index);
        }
    }
}

pub(crate) fn operand_uses(operand: &Operand, used: &mut Vec<Local>) {
    if let Operand::Copy(place) = operand {
        place_uses(place, used);
    }
}

pub(crate) fn rvalue_uses(rvalue: &Rvalue, used: &mut Vec<Local>) {
    rvalue_places(rvalue, &mut |place| place_uses(place, used));
}

/// Each place an rvalue reads, or writes through, as `rvalue_uses` takes
/// the locals of.
pub(crate) fn rvalue_places(rvalue: &Rvalue, visit: &mut impl FnMut(&Place)) {
    fn operand(operand: &Operand, visit: &mut impl FnMut(&Place)) {
        if let Operand::Copy(place) = operand {
            visit(place);
        }
    }
    fn operands(list: &[Operand], visit: &mut impl FnMut(&Place)) {
        list.iter().for_each(|o| operand(o, visit));
    }
    fn bounds(range: &[Option<Operand>; 3], visit: &mut impl FnMut(&Place)) {
        range.iter().flatten().for_each(|o| operand(o, visit));
    }
    match rvalue {
        Rvalue::Use(o)
        | Rvalue::Unary(_, o)
        | Rvalue::Increment(o)
        | Rvalue::Convert(o)
        | Rvalue::Length(o)
        | Rvalue::Fixed(o, _)
        | Rvalue::Erase(o, ..)
        | Rvalue::Spawn(o, ..)
        | Rvalue::Started(o) => operand(o, visit),
        Rvalue::Binary(_, a, b) | Rvalue::Exact(_, a, b) => {
            operand(a, visit);
            operand(b, visit);
        }
        Rvalue::Call(_, list)
        | Rvalue::Array(list, _)
        | Rvalue::Aggregate(list)
        | Rvalue::Variant(_, list)
        | Rvalue::Reflect(_, _, list, _)
        | Rvalue::TaskOp(_, list, ..)
        | Rvalue::ArrayOp(_, list, _)
        | Rvalue::StrOp(_, list, _)
        | Rvalue::Pointer(_, list, _)
        | Rvalue::MapOp(_, list, _) => operands(list, visit),
        Rvalue::CallIndirect(callee, list) => {
            operand(callee, visit);
            operands(list, visit);
        }
        Rvalue::CallOsr(_, list, state) => {
            operands(list, visit);
            operand(state, visit);
        }
        Rvalue::TestMembers(members) => members.iter().for_each(|(_, o, _)| operand(o, visit)),
        Rvalue::Select(cases, ..) => cases.iter().for_each(|case| operands(&case.operands, visit)),
        Rvalue::Concat(pieces) => pieces.iter().for_each(|piece| match piece {
            Piece::Value(o, _) => operand(o, visit),
            Piece::Taken(place) => visit(place),
            Piece::Text(_) => {}
        }),
        Rvalue::Discriminant(place) => visit(place),
        Rvalue::Slice(o, range, _) => {
            operand(o, visit);
            bounds(range, visit);
        }
        Rvalue::AssignSlice(place, range, o, _) => {
            visit(place);
            bounds(range, visit);
            operand(o, visit);
        }
        Rvalue::CheckRegion(o, range, overlap, _) => {
            operand(o, visit);
            bounds(range, visit);
            match overlap {
                Overlap::Region(range) => bounds(range, visit),
                Overlap::Index(o) => operand(o, visit),
            }
        }
        Rvalue::Mutate(_, place, list, ..) => {
            visit(place);
            operands(list, visit);
        }
        Rvalue::FnValue(_)
        | Rvalue::ExternFn(_)
        | Rvalue::Callback(..)
        | Rvalue::Layout(..)
        | Rvalue::Cancelled(_)
        | Rvalue::Unwinding(_)
        | Rvalue::Restart(_)
        | Rvalue::Transfer(_)
        | Rvalue::OsrPoint => {}
    }
}

/// The places a statement lends to the function it calls, which may write
/// them, each with its place among the arguments: those of its `mut` and
/// `var` parameters, by `loans`, what each function takes lent
/// (`Body::loans`), or by the type of the value it is called through. No
/// assignment tells of such a write: what asks whether a local keeps what
/// it was assigned asks this too.
pub(crate) fn lent_to_call<'a>(
    statement: &'a Statement,
    body: &Body,
    types: &'a Types,
    loans: &'a [Vec<bool>],
) -> impl Iterator<Item = (usize, &'a Place)> {
    // What is not known to be lent or not counts as lent.
    let mut lent: Box<dyn Fn(usize) -> bool> = Box::new(|_| true);
    let mut operands: &[Operand] = &[];
    if let Statement::Assign(_, rvalue, _) = statement {
        match &**rvalue {
            Rvalue::Call(Callee::Fn(id), arguments) => {
                operands = arguments;
                if let Some(loans) = loans.get(id.0 as usize) {
                    lent = Box::new(|index| loans.get(index).copied().unwrap_or(true));
                }
            }
            Rvalue::CallIndirect(callee, arguments) => {
                operands = arguments;
                if let Operand::Copy(callee) = callee
                    && let TyKind::Fn(_, _, _, modes, _) = types.kind(types.repr(body.place_ty(types, callee)))
                {
                    lent = Box::new(|index| modes.get(index).is_none_or(|mode| *mode != crate::ast::Mode::Value));
                }
            }
            Rvalue::CallOsr(_, arguments, _) => operands = arguments,
            _ => {}
        }
    }
    operands.iter().enumerate().filter_map(move |(index, operand)| match operand {
        Operand::Copy(place) if lent(index) => Some((index, place)),
        _ => None,
    })
}

/// The locals a statement reads, and those it writes whole.
pub(crate) fn statement_locals(statement: &Statement, used: &mut Vec<Local>, defined: &mut Vec<Local>) {
    match statement {
        Statement::Assign(place, rvalue, _) => {
            rvalue_uses(rvalue, used);
            if place.path.is_empty() {
                defined.push(place.local);
            } else {
                place_uses(place, used);
            }
            // A `select` writes what it receives only when it completes.
            if let Rvalue::Select(cases, ..) = &**rvalue {
                cases.iter().for_each(|case| used.push(case.out));
            }
        }
        Statement::Retain(place) | Statement::Release(place) | Statement::DeferPush(_, place) => {
            place_uses(place, used)
        }
        Statement::Lend(local, place) => {
            place_uses(place, used);
            defined.push(*local);
        }
        Statement::Clear(local) => defined.push(*local),
        Statement::Moved(place) => place_uses(place, used),
        Statement::LendAt(local, operand) => {
            operand_uses(operand, used);
            defined.push(*local);
        }
        Statement::Failing(operand, ..) => operand_uses(operand, used),
        Statement::DeferPop | Statement::OsrLoad(_) | Statement::Ended(_) => {}
    }
}

pub(crate) fn terminator_uses(terminator: &Terminator, used: &mut Vec<Local>) {
    match terminator {
        Terminator::Branch(o, ..) | Terminator::Return(o) => operand_uses(o, used),
        Terminator::Panic { message: Some(o), .. } => operand_uses(o, used),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A loop is tight when it calls nothing but what the processor does
    /// in one instruction, as a square root, or what codegen reads in place
    /// but for a rare case, as a text's character, and not when it calls
    /// anything else.
    #[test]
    fn a_loop_of_one_instruction_natives_is_tight() {
        let native = |symbol: &str| hir::NATIVES.iter().position(|n| n.symbol == symbol).unwrap() as u16;
        let looping = |callee: Callee| {
            let call =
                Statement::Assign(Place::local(Local(0)), Box::new(Rvalue::Call(callee, Vec::new())), Span::default());
            let goto = |to: u32| BlockData { stmts: Vec::new(), terminator: Terminator::Goto(BlockId(to)) };
            let body = BlockData { stmts: vec![call], terminator: Terminator::Goto(BlockId(1)) };
            tight_loops(&[goto(1), body])
        };
        assert_eq!(looping(Callee::Std(hir::StdFn::Native(native("tondo_rt_math_sqrt")))), [false, true]);
        assert_eq!(looping(Callee::Std(hir::StdFn::Native(native("tondo_rt_text_scalar_at")))), [false, true]);
        assert_eq!(looping(Callee::Std(hir::StdFn::ConsolePrintln)), [false, false]);
        // Each of them is one codegen writes in place.
        let calls = include_str!("codegen/calls.rs");
        assert!(hir::IN_ONE_INSTRUCTION.iter().all(|symbol| calls.contains(&format!("\"{symbol}\" =>"))));
        assert!(hir::IN_PLACE.iter().all(|symbol| calls.contains(&format!("symbol == \"{symbol}\""))));
    }

    /// The analysis as it was, over every local, which took each block
    /// times each local at every panic of a function: the masks of
    /// `assigned_at_end` must give its answer for the locals they follow.
    fn assigned_by_every_local(blocks: &[BlockData], given: &[Local], locals: usize) -> Vec<Vec<bool>> {
        let writes: Vec<Vec<Local>> = blocks
            .iter()
            .map(|block| {
                let (mut used, mut defined) = (Vec::new(), Vec::new());
                for statement in &block.stmts {
                    statement_locals(statement, &mut used, &mut defined);
                }
                defined
            })
            .collect();
        let mut before: Vec<Vec<usize>> = vec![Vec::new(); blocks.len()];
        for (index, block) in blocks.iter().enumerate() {
            for next in successors(&block.terminator) {
                before[next].push(index);
            }
        }
        let mut assigned = vec![vec![true; locals]; blocks.len()];
        let mut changed = true;
        while changed {
            changed = false;
            for index in 0..blocks.len() {
                let mut now = vec![false; locals];
                if index == 0 {
                    given.iter().for_each(|local| now[local.0 as usize] = true);
                } else if !before[index].is_empty() {
                    now = (0..locals).map(|local| before[index].iter().all(|&b| assigned[b][local])).collect();
                }
                writes[index].iter().for_each(|local| now[local.0 as usize] = true);
                if now != assigned[index] {
                    assigned[index] = now;
                    changed = true;
                }
            }
        }
        assigned
    }

    /// What each block's end finds assigned, by the masks and by every
    /// local, agree: at a join where one way assigns, in a loop whose way
    /// back reaches the block before the assignment, for a parameter given
    /// at the entry, in blocks nothing reaches, and for the first 64 of
    /// more kept locals, beyond which no bit is set.
    #[test]
    fn the_kept_locals_assigned_at_a_block_end_are_those_of_every_local() {
        let assign = |local: u32| {
            let one = Rvalue::Use(Operand::Const(Const::Int(1, Ty::INT)));
            Statement::Assign(Place::local(Local(local)), Box::new(one), Span::default())
        };
        let block = |locals: &[u32], terminator: Terminator| BlockData {
            stmts: locals.iter().map(|&local| assign(local)).collect(),
            terminator,
        };
        let goto = |to: u32| Terminator::Goto(BlockId(to));
        let branch = |then: u32, otherwise: u32| {
            Terminator::Branch(Operand::Const(Const::Bool(true)), BlockId(then), BlockId(otherwise))
        };
        let end = || Terminator::Return(Operand::Const(Const::Unit));
        let agree = |blocks: &[BlockData], given: &[u32], kept: &[u32], locals: usize| -> Vec<u64> {
            let given: Vec<Local> = given.iter().map(|&local| Local(local)).collect();
            let kept: Vec<Local> = kept.iter().map(|&local| Local(local)).collect();
            let every = assigned_by_every_local(blocks, &given, locals);
            let masks = assigned_at_end(blocks, &given, &kept, locals);
            for (index, mask) in masks.iter().enumerate() {
                for (bit, local) in kept.iter().enumerate().take(64) {
                    assert_eq!(mask & 1 << bit != 0, every[index][local.0 as usize], "block {index}, l{}", local.0);
                }
            }
            masks
        };
        // A join: one way assigns l1, the other does not; l2 is assigned
        // before the branch.
        let join = [block(&[2], branch(1, 2)), block(&[1], goto(3)), block(&[], goto(3)), block(&[], end())];
        assert_eq!(agree(&join, &[], &[1, 2], 3), [0b10, 0b11, 0b10, 0b10]);
        // A loop whose head is reached back from the block that assigns.
        let looping = [block(&[], goto(1)), block(&[], branch(2, 3)), block(&[1], goto(1)), block(&[], end())];
        assert_eq!(agree(&looping, &[], &[1], 2), [0, 0, 1, 0]);
        // A parameter, given at the entry, and a local never assigned.
        let given = [block(&[], goto(1)), block(&[], end())];
        assert_eq!(agree(&given, &[0], &[0, 1], 2), [0b01, 0b01]);
        // Blocks nothing reaches: one with no way in, a cycle of two.
        let unreached =
            [block(&[], end()), block(&[1], goto(2)), block(&[], end()), block(&[], goto(4)), block(&[], goto(3))];
        agree(&unreached, &[], &[1], 2);
        // More than 64 kept: all assigned at the entry, then a join.
        let all: Vec<u32> = (0..70).collect();
        let many = [block(&all, branch(1, 2)), block(&[], goto(3)), block(&[69], goto(3)), block(&[], end())];
        let masks = agree(&many, &[], &all, 70);
        assert!(masks.iter().all(|&mask| mask == u64::MAX), "{masks:x?}");
    }
}
