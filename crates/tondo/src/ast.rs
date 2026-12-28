//! Syntax tree produced by the parser.

use crate::source::Span;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct Ident {
    pub name: String,
    pub span: Span,
}

/// The root module as the program's other modules know it, after linking.
#[derive(Debug, Default)]
pub struct Root {
    /// How their references to its declarations are spelled, before the `.`
    /// and the name. No declaration has such a name: the checker's tables of
    /// names find the one meant.
    pub spelling: String,
    /// Its declarations that are not `pub`, each with where that would go.
    pub private: HashMap<String, Span>,
}

/// Whether a module can import another.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reach {
    Import,
    /// The other uses the module: it would be a cycle.
    Cycle,
    /// The other is a script, which has no module to import.
    Script,
}

#[derive(Debug, Default)]
pub struct Module {
    pub imports: Vec<Import>,
    pub items: Vec<Item>,
    /// Top-level statements of a root script (spec 20.3).
    pub statements: Vec<Stmt>,
    /// Whether the file is production code, a unit test companion or an
    /// integration test root (testing 5.1).
    pub class: SourceClass,
    /// After linking: the path of each module, by its number.
    pub module_paths: Vec<Vec<String>>,
    /// After linking: the root module, as the others know it.
    pub root: Root,
    /// After linking: which module may import which.
    pub links: Arc<crate::modules::Links>,
    /// In a test build, the name of the package under test.
    pub test_package: Option<String>,
    /// Written by `tondo bind`, which keeps the names of C (toolchain 7.1).
    pub bound: bool,
    /// The `#!` line the file starts with.
    pub shebang: Option<Span>,
    /// Whether the file did not parse whole: code it lost may use what it
    /// imports.
    pub malformed: bool,
    /// Checked as a library, without `main`: an example of documentation
    /// that declares none (21.6), or a library for C.
    pub library: bool,
    /// Built as a library for C (toolchain 7), which publishes functions.
    pub c_library: bool,
    /// The code of each template compiled with the program, by where its
    /// text starts, which the linker puts in its place (standard library
    /// 14.31).
    pub templates: Vec<(u32, Expr)>,
    /// The program's name, version and directory and its dependencies'
    /// names and versions, which `env.build()` reports (standard library
    /// 14.3.6).
    pub built: Option<Built>,
    /// What the files of the other systems declare (language 6.8), for an
    /// error about a name that is only there.
    pub elsewhere: Vec<Elsewhere>,
}

/// A declaration in a file of another system than the build's: its module
/// and name, the file, the systems it is for, and its head, as a person
/// writes it.
#[derive(Clone, Debug)]
pub struct Elsewhere {
    pub module: String,
    pub name: String,
    pub file: String,
    pub systems: String,
    pub head: String,
}

/// What a program is built from: its package's name, version and
/// directory, and the name and version of each package it uses.
#[derive(Clone, Debug, Default)]
pub struct Built {
    pub name: String,
    pub version: String,
    pub dir: std::path::PathBuf,
    pub dependencies: Vec<(String, String)>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum SourceClass {
    #[default]
    Production,
    Unit,
    Integration,
}

#[derive(Clone, Debug)]
pub struct Import {
    pub path: Vec<Ident>,
    pub alias: Option<Ident>,
    pub span: Span,
    /// Its whole line, which removing it deletes; its `span` when the
    /// import is not written.
    pub line: Span,
}

#[derive(Clone, Debug)]
pub enum Item {
    Const(ConstDecl),
    Fn(FnDecl),
    Type(TypeDecl),
    Alias(AliasDecl),
    Enum(EnumDecl),
    Trait(TraitDecl),
    Impl(ImplDecl),
    Test(TestNode),
    Derive(DeriveDecl),
}

/// `derive[T] module.Trait + other.Trait for Type[T]`: asks each trait's
/// provider for an `impl` for a type of this module (27.2).
#[derive(Clone, Debug)]
pub struct DeriveDecl {
    pub generics: Vec<GenericParam>,
    pub traits: Vec<TypeExpr>,
    pub target: TypeExpr,
    pub span: Span,
}

/// A `test` or a `suite` (testing 3).
#[derive(Clone, Debug)]
pub enum TestNode {
    Test(TestDecl),
    Suite(SuiteDecl),
}

impl TestNode {
    pub fn name(&self) -> &Ident {
        match self {
            TestNode::Test(t) => &t.name,
            TestNode::Suite(s) => &s.name,
        }
    }

    pub fn span(&self) -> Span {
        match self {
            TestNode::Test(t) => t.span,
            TestNode::Suite(s) => s.span,
        }
    }
}

/// `test name { body }`: a leaf the runner runs.
#[derive(Clone, Debug)]
pub struct TestDecl {
    pub name: Ident,
    pub body: Block,
    pub span: Span,
    /// The module and the class of the file that declares it, set when
    /// modules are linked.
    pub module: u32,
    pub class: SourceClass,
}

/// `suite name { setup members }`: its setup runs before its members and
/// its `defer`s after them.
#[derive(Clone, Debug)]
pub struct SuiteDecl {
    pub name: Ident,
    pub setup: Vec<Stmt>,
    pub members: Vec<TestNode>,
    pub span: Span,
    pub module: u32,
    pub class: SourceClass,
}

/// `trait Name[Params] { fn ... }`: required methods have no body (12.3).
#[derive(Clone, Debug)]
pub struct TraitDecl {
    pub public: bool,
    pub name: Ident,
    pub generics: Vec<GenericParam>,
    /// The traits it requires, after `:` (12.3).
    pub requires: Vec<TypeExpr>,
    pub methods: Vec<FnDecl>,
    /// The program's annotations before it, as `@plugin.Contract` (27.13).
    pub uses: Vec<AnnotationUse>,
    pub span: Span,
    /// The module that declares it, numbered when modules are linked; the
    /// root module is 0.
    pub module: u32,
}

/// `impl[Binders] Trait[Args] for Target { fn ... }` (12.4).
#[derive(Clone, Debug)]
pub struct ImplDecl {
    pub generics: Vec<GenericParam>,
    pub trait_ref: TypeExpr,
    pub target: TypeExpr,
    pub methods: Vec<FnDecl>,
    pub span: Span,
    /// The module that declares it, numbered when modules are linked; the
    /// root module is 0.
    pub module: u32,
}

/// `T` or `T: Bound + Bound` in a generic declaration (12.1).
#[derive(Debug, Clone)]
pub struct GenericParam {
    pub name: Ident,
    pub bounds: Vec<TypeExpr>,
}

#[derive(Clone, Debug)]
pub struct EnumDecl {
    pub public: bool,
    /// The program's annotations before it (27.13).
    pub uses: Vec<AnnotationUse>,
    pub name: Ident,
    pub generics: Vec<GenericParam>,
    pub variants: Vec<VariantDecl>,
    pub span: Span,
    /// The module that declares it, numbered when modules are linked; the
    /// root module is 0.
    pub module: u32,
    /// Its `pub` methods with a receiver that reflection cannot call, as
    /// the derivation of `Reflect` found them.
    pub unreflected: Vec<Unreflected>,
}

#[derive(Clone, Debug)]
pub struct VariantDecl {
    /// `@name("text")`, its name outside the program.
    pub annotations: Vec<Annotation>,
    /// The program's annotations before it (27.13).
    pub uses: Vec<AnnotationUse>,
    pub name: Ident,
    pub payload: VariantPayload,
}

#[derive(Clone, Debug)]
pub enum VariantPayload {
    Unit,
    Tuple(Vec<TypeExpr>),
    Record(Vec<FieldDecl>),
}

#[derive(Clone, Debug)]
pub struct Pattern {
    pub kind: PatternKind,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum PatternKind {
    Wildcard,
    /// `A | B`, at the top of a `match` arm: alternatives that bind nothing
    /// (14.3).
    Or(Vec<Pattern>),
    Binding(Ident),
    /// `ref name`, `mut name` or `var name`: a loan of the matched part
    /// instead of a copy (14.3).
    Loan(Mode, Ident),
    /// An integer, boolean, string or `()` literal, possibly negated.
    Literal(Expr),
    /// `none`
    None,
    Tuple(Vec<Pattern>),
    /// `Enum.Variant(...)`, `some(...)`, `ok(...)`, `err(...)` or `Newtype(...)`.
    Constructor {
        path: Vec<Ident>,
        args: Vec<Pattern>,
    },
    /// `Type { field, field: pattern, .. }`
    Record {
        path: Vec<Ident>,
        fields: Vec<FieldPattern>,
        rest: bool,
    },
    /// A qualified payload-free variant: `Enum.Variant`.
    Path(Vec<Ident>),
    /// `[a, b]`, or `[a, b, ..]` and `[a, b, ..rest]` for arrays at least
    /// that long; `rest` is `Some(None)` for a bare `..`, and its mode is
    /// `Ref` for `..ref rest`.
    Array {
        items: Vec<Pattern>,
        rest: Option<Option<(Mode, Ident)>>,
    },
    /// `Array[Int](pattern)`: a union member given by a generic type (9.6).
    Member {
        ty: TypeExpr,
        inner: Box<Pattern>,
    },
}

#[derive(Clone, Debug)]
pub struct FieldPattern {
    pub name: Ident,
    /// `None` for the shorthand `name`, which binds `name`.
    pub pattern: Option<Pattern>,
}

#[derive(Clone, Debug)]
pub struct MatchArm {
    pub pattern: Pattern,
    pub guard: Option<Expr>,
    pub body: ArmBody,
    pub span: Span,
}

/// An arm of `select` (11.14): `let pattern = operation => body`,
/// `operation => body` or `else => body`.
#[derive(Clone, Debug)]
pub struct SelectArm {
    pub pattern: Option<Pattern>,
    /// The operation it waits for; `None` for `else`.
    pub operation: Option<Expr>,
    pub body: ArmBody,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum ArmBody {
    Expr(Expr),
    /// A statement written directly after `=>`: `return`, `fail`, `break`,
    /// `continue`, an assignment or `_ = value`.
    Statement(Box<Stmt>),
}

/// A method that reflection cannot call: its name, where it is, and why; or
/// with no reason, one that only the checker knows whether it can.
pub type Unreflected = (String, Span, Option<String>);

/// `type Name = { fields }` (record) or `type Name = T` (newtype); with
/// `extern`, a C struct or, without a body, an opaque C type.
#[derive(Clone, Debug)]
pub struct TypeDecl {
    pub public: bool,
    /// `extern type`: laid out as C lays out the struct.
    pub foreign: bool,
    /// `context Name = { ... }`: the record of a context (11.16), whose
    /// fields have their initial values.
    pub context: bool,
    /// `annotation Name = { ... }`: an annotation of the program (27.13),
    /// whose fields may have values a use leaves out.
    pub annotation: bool,
    /// `@packed` and `@align(n)` before the declaration.
    pub annotations: Vec<Annotation>,
    /// The program's annotations before it (27.13).
    pub uses: Vec<AnnotationUse>,
    pub name: Ident,
    pub generics: Vec<GenericParam>,
    pub body: TypeBody,
    pub span: Span,
    /// The module that declares it, numbered when modules are linked; the
    /// root module is 0.
    pub module: u32,
    /// Its `pub` methods with a receiver that reflection cannot call, as
    /// the derivation of `Reflect` found them.
    pub unreflected: Vec<Unreflected>,
}

#[derive(Clone, Debug)]
pub enum TypeBody {
    Record(Vec<FieldDecl>),
    Newtype(TypeExpr),
    /// `extern type Name`: a C type known only by pointer.
    Opaque,
}

#[derive(Clone, Debug)]
pub struct FieldDecl {
    pub private: bool,
    pub name: Ident,
    pub ty: TypeExpr,
    /// `@name("wire")` and `@ignore`, which serialization reads (8.6),
    /// or `@count(n)` in an `extern type`.
    pub annotations: Vec<Annotation>,
    /// The program's annotations before it (27.13).
    pub uses: Vec<AnnotationUse>,
    /// The initial value of a context's field (11.16), or the value of an
    /// annotation's field that a use leaves out (27.13).
    pub default: Option<Expr>,
}

/// `@name`, `@name("text")` or `@name(16)` before a declaration or a
/// record field.
#[derive(Debug, Clone)]
pub struct Annotation {
    pub name: Ident,
    pub argument: Option<AnnotationArg>,
    pub span: Span,
}

/// An annotation the program declares, before what it annotates:
/// `@binding.Check(min: 3)` (27.13), its fields as a call's arguments.
#[derive(Debug, Clone)]
pub struct AnnotationUse {
    pub path: Vec<Ident>,
    pub args: Vec<Arg>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AnnotationArg {
    Text(String),
    Int(u64),
}

/// `const Name: T = value`: a value evaluated in compilation (6.5).
#[derive(Clone, Debug)]
pub struct ConstDecl {
    pub public: bool,
    /// The type of `const Type.Name`, a constant of that type (6.5).
    pub owner: Option<Ident>,
    pub name: Ident,
    pub ty: Option<TypeExpr>,
    pub value: Expr,
    pub span: Span,
    /// The module that declares it, numbered when modules are linked; the
    /// root module is 0.
    pub module: u32,
}

/// `alias Name = T`: a transparent name for `T`.
#[derive(Clone, Debug)]
pub struct AliasDecl {
    pub public: bool,
    pub name: Ident,
    pub target: TypeExpr,
    pub span: Span,
    /// After linking: the number of its module.
    pub module: u32,
}

#[derive(Clone, Debug)]
pub struct FnDecl {
    pub public: bool,
    /// `unsafe fn`: the caller guarantees preconditions the compiler cannot
    /// check (16.12).
    pub is_unsafe: bool,
    /// `extern fn`: a C function, which has no body.
    pub foreign: Option<Foreign>,
    /// `@symbol("name")` before the declaration.
    pub annotations: Vec<Annotation>,
    /// The program's annotations before it (27.13).
    pub uses: Vec<AnnotationUse>,
    pub owner: Option<Ident>,
    /// The binders of a generic owner: `fn Pair[A, B].swapped(self)`.
    pub owner_generics: Vec<GenericParam>,
    pub name: Ident,
    pub generics: Vec<GenericParam>,
    pub params: Vec<Param>,
    pub result: Option<TypeExpr>,
    /// `None` for a required method of a trait.
    pub body: Option<Block>,
    pub span: Span,
    /// The module that declares it, numbered when modules are linked; the
    /// root module is 0.
    pub module: u32,
    /// Whether the compiler wrote it, as derived code: its parameters may
    /// take the names of the module's declarations (7.4).
    pub written: bool,
}

/// What an `extern fn` calls: the C symbol, its declared name unless
/// `@symbol` gives another, and whether it ends with C's `...`.
#[derive(Debug, Clone)]
pub struct Foreign {
    pub symbol: String,
    pub variadic: bool,
}

#[derive(Clone, Debug)]
pub struct Param {
    /// The program's annotations before its name (27.13).
    pub uses: Vec<AnnotationUse>,
    pub name: Ident,
    /// `None` for a receiver: `self`, `mut self` or `var self`.
    pub ty: Option<TypeExpr>,
    pub mode: Mode,
    /// `name: ...T`
    pub variadic: bool,
    /// `name: T = value`: the value a call that omits the argument passes.
    pub default: Option<Expr>,
    pub span: Span,
}

/// How a parameter or argument is passed: by value, or as a `ref`, `mut` or
/// `var` loan (11.3, 16.3). A plain `self` receiver is a `ref` loan.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Mode {
    Value,
    Ref,
    Mut,
    Var,
}

impl Mode {
    pub const ALL: [Mode; 4] = [Mode::Value, Mode::Ref, Mode::Mut, Mode::Var];

    pub fn keyword(self) -> &'static str {
        match self {
            Mode::Value => "",
            Mode::Ref => "ref",
            Mode::Mut => "mut",
            Mode::Var => "var",
        }
    }
}

#[derive(Debug, Clone)]
pub struct TypeExpr {
    pub kind: TypeKind,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum TypeKind {
    Path {
        segments: Vec<Ident>,
        args: Vec<TypeExpr>,
    },
    Optional(Box<TypeExpr>),
    /// `T ! E`; `ok` is `None` for the `!E` shorthand.
    Result {
        ok: Option<Box<TypeExpr>>,
        err: Box<TypeExpr>,
    },
    Union(Vec<TypeExpr>),
    Tuple(Vec<TypeExpr>),
    /// `impl A + B`: an opaque function result (12.8).
    Opaque(Vec<TypeExpr>),
    /// `~Copy` in a list of bounds: drops the implicit `Copy` (12.1).
    NotCopy,
    /// `fn(A, mut B): R`, the uniform function type (11.7), with how each
    /// parameter is passed.
    Fn {
        params: Vec<TypeExpr>,
        modes: Vec<Mode>,
        variadic: bool,
        result: Option<Box<TypeExpr>>,
        /// `unsafe fn(...)`
        is_unsafe: bool,
        /// `extern fn(...)`: the address of a C function.
        is_extern: bool,
    },
}

#[derive(Clone, Debug)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub tail: Option<Box<Expr>>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct Stmt {
    pub kind: StmtKind,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum StmtKind {
    Let {
        mutable: bool,
        pattern: Pattern,
        ty: Option<TypeExpr>,
        value: Option<Expr>,
    },
    /// `target op= value`; `op` is `None` for plain `=`.
    Assign {
        target: Expr,
        op: Option<BinOp>,
        value: Expr,
    },
    /// `_ = value`
    Discard(Expr),
    Return(Option<Expr>),
    Fail(Expr),
    Break,
    Continue,
    For {
        header: ForHeader,
        body: Block,
    },
    /// `defer call(args)` or `defer { block }` (13.7).
    Defer(Defer),
    /// `with Context { field: value }`: a context changed until the end of
    /// the block (11.16).
    With {
        path: Vec<Ident>,
        fields: Vec<FieldInit>,
    },
    /// `with captured`: the contexts a `Contexts` captured, until the end
    /// of the block (11.16).
    Activate(Expr),
    Expr(Expr),
}

#[derive(Clone, Debug)]
pub enum Defer {
    Call(Expr),
    Block(Block),
}

#[derive(Clone, Debug)]
pub enum ForHeader {
    Infinite,
    Condition(Expr),
    In { pattern: Pattern, source: Expr },
}

#[derive(Clone, Debug)]
pub struct Expr {
    pub kind: ExprKind,
    /// With the parentheses around it, if it is written in them: a literal is
    /// read from its kind, not from the text of its span.
    pub span: Span,
}

impl Expr {
    /// The text of a string literal without interpolation.
    pub fn literal_text(&self) -> Option<String> {
        match &self.kind {
            ExprKind::Str(segments) => match segments.as_slice() {
                [] => Some(String::new()),
                [StrSegment::Text(text)] => Some(text.clone()),
                _ => None,
            },
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub enum ExprKind {
    /// `unsafe { ... }`: a region where raw operations are allowed (16.12).
    Unsafe(Block),
    /// `recover { ... }` (15.9).
    Recover(Block),
    /// `within limit { ... }` (11.17): a deadline, a limit of tasks, or
    /// both, `within time.seconds(5), tasks.limit(8) { ... }`.
    Within(Vec<Expr>, Block),
    /// A `for` where a value is wanted (13.3): an array of what its body
    /// ends with on each turn.
    For(Box<ForHeader>, Block),
    /// The code of a template compiled with the program (standard library
    /// 14.31), which `template.html` and `template.text` take as their
    /// source: the statements that write it, with its data as `self`.
    Template(Box<Block>),
    /// A value a compiled template writes, with its format, escaped for its
    /// place of HTML, or not at all in a text template.
    TemplateWrite {
        value: Box<Expr>,
        format: Option<Format>,
        place: Option<u8>,
    },
    /// Another template that a compiled one writes, with its data, with
    /// values by name, or with the same `self` without either.
    TemplateInclude {
        data: Option<Box<Expr>>,
        named: Vec<(Ident, Expr)>,
        body: Box<Block>,
    },
    Int {
        value: u128,
        suffix: Option<&'static str>,
    },
    Float {
        text: String,
        suffix: Option<&'static str>,
    },
    /// A decimal integer wider than `u128`: its digits.
    BigInt(String),
    Bool(bool),
    Char(char),
    Str(Vec<StrSegment>),
    /// `$(sort | uniq -c > {path})` (20.5): its stages, of which the checker
    /// makes a `Command`, or a `Pipeline` when there are several.
    Command(Vec<CommandStage>),
    Unit,
    /// `a.b.c` before resolution decides between module members and fields.
    Path(Vec<Ident>),
    Field(Box<Expr>, Ident),
    TupleSlot(Box<Expr>, u32),
    /// `Path { field: value, shorthand }` or `Path[Args] { ... }`
    Record {
        path: Vec<Ident>,
        type_args: Vec<TypeExpr>,
        fields: Vec<FieldInit>,
    },
    /// `base with { field: value }`
    With {
        base: Box<Expr>,
        updates: Vec<FieldInit>,
    },
    /// `value ?? fallback` (17.11): the value an option or a result holds,
    /// or else the fallback, which may be a block holding only `return`,
    /// `fail`, `break` or `continue`, as `?? return` is written.
    Coalesce(Box<Expr>, Box<Expr>),
    /// `value?.rest` (17.2): on an option, `rest` is evaluated on the value
    /// when there is one, and the whole is `none` when there is not; on a
    /// result, `?` propagates its error. `rest` starts at a `Hole`, which
    /// stands for the value.
    Navigate(Box<Expr>, Box<Expr>),
    /// The value a `Navigate` goes on with.
    Hole,
    Call {
        callee: Box<Expr>,
        args: Vec<Arg>,
    },
    Unary(UnaryOp, Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    If {
        condition: Box<Expr>,
        then: Block,
        otherwise: Option<Box<Expr>>,
    },
    Block(Block),
    Match {
        scrutinee: Box<Expr>,
        arms: Vec<MatchArm>,
    },
    /// `select { ... }` (11.14).
    Select(Vec<SelectArm>),
    /// `sync.Map["one": 1]` and the other literals of shared collections
    /// (5.11): the qualified type path and the literal of its contents.
    SyncLiteral(Vec<Ident>, Box<Expr>),
    Tuple(Vec<Expr>),
    /// `[a, b, c]`
    Array(Vec<Expr>),
    /// `[key: value, ...]` or `[:]`
    Map(Vec<(Expr, Expr)>),
    /// `Set[a, b]`
    Set(Vec<Expr>),
    Index {
        base: Box<Expr>,
        index: Box<Expr>,
    },
    /// `map[key, default: value]`: the entry of `key`, put there with
    /// `value` first when the map has none, as a place to change (10.11).
    Entry {
        base: Box<Expr>,
        key: Box<Expr>,
        default: Box<Expr>,
    },
    /// `base[start:end:step]`, each part optional.
    Slice {
        base: Box<Expr>,
        start: Option<Box<Expr>>,
        end: Option<Box<Expr>>,
        step: Option<Box<Expr>>,
    },
    /// Explicit type arguments of a call: `Array[Int]`.
    Generic {
        base: Box<Expr>,
        args: Vec<TypeExpr>,
    },
    Try(Box<Expr>),
    /// `(params): Result { body }` (11.8).
    Closure(Box<Closure>),
    /// `none`
    None,
    /// `some(value)`, `ok(value)` or `err(value)`: the constructor's name.
    Construct(&'static str, Box<Expr>),
    /// `spawn call(arguments)`, or `spawn detached call(arguments)` when
    /// true (11.11).
    Spawn(Box<Expr>, bool),
    /// Placeholder after a reported syntax error.
    Error,
}

#[derive(Clone, Debug)]
pub struct Closure {
    /// `unsafe (...) { ... }`
    pub is_unsafe: bool,
    pub params: Vec<ClosureParam>,
    pub result: Option<TypeExpr>,
    pub body: Block,
    /// Written `x => body` (11.8): its body, the block's only expression, is
    /// a place where a value is wanted, unless the closure gives `Unit`.
    pub arrow: bool,
}

#[derive(Clone, Debug)]
pub struct ClosureParam {
    pub name: Ident,
    /// May be omitted, with its mode, when an expected function type gives
    /// them.
    pub ty: Option<TypeExpr>,
    pub mode: Mode,
    pub variadic: bool,
}

#[derive(Clone, Debug)]
pub struct FieldInit {
    pub name: Ident,
    /// `None` for the shorthand `name`, which reads the binding `name`. One
    /// that reads a declaration has it after linking, where the name is.
    pub value: Option<Expr>,
}

impl FieldInit {
    /// Whether only its name is written.
    pub fn shorthand(&self) -> bool {
        self.value.as_ref().is_none_or(|value| value.span == self.name.span)
    }
}

/// A stage of a command literal (20.5): the variables of its environment,
/// its program and arguments, and its redirections, each to the file a
/// word names or, for `2>&1`, to its output.
#[derive(Clone, Debug)]
pub struct CommandStage {
    pub env: Vec<(Ident, Expr)>,
    pub words: Vec<CommandWord>,
    pub redirects: Vec<(crate::lexer::Redirect, Option<Expr>, Span)>,
    pub span: Span,
}

/// A word of a command literal: one argument, a string's parts joined; or
/// `{...values}`, an argument for each element.
#[derive(Clone, Debug)]
pub enum CommandWord {
    One(Expr),
    Each(Expr),
}

#[derive(Clone, Debug)]
pub enum StrSegment {
    Text(String),
    /// An interpolation, and its format after `:` (language 19.6).
    Expr(Expr, Option<Format>),
}

/// The format of an interpolation (language 19.6), and where it is
/// written.
#[derive(Clone, Debug, PartialEq)]
pub struct Format {
    pub spec: crate::template_syntax::Spec,
    pub span: Span,
}

/// The format a text after `:` writes, or why it is none.
pub fn parse_format(text: &str, span: Span) -> Result<Format, String> {
    crate::template_syntax::spec(text).map(|spec| Format { spec, span })
}

#[derive(Clone, Debug)]
pub struct Arg {
    pub name: Option<Ident>,
    pub value: Expr,
    /// `ref value`, `mut value` or `var value`
    pub mode: Mode,
    /// `...values`
    pub spread: bool,
    pub span: Span,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum UnaryOp {
    Neg,
    Not,
    BitNot,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Shl,
    Shr,
    BitAnd,
    BitOr,
    BitXor,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    Range,
    RangeInclusive,
    In,
}

impl BinOp {
    pub fn as_str(self) -> &'static str {
        match self {
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::Rem => "%",
            BinOp::Shl => "<<",
            BinOp::Shr => ">>",
            BinOp::BitAnd => "&",
            BinOp::BitOr => "|",
            BinOp::BitXor => "^",
            BinOp::Eq => "==",
            BinOp::Ne => "!=",
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Ge => ">=",
            BinOp::And => "and",
            BinOp::Or => "or",
            BinOp::Range => "..",
            BinOp::RangeInclusive => "..=",
            BinOp::In => "in",
        }
    }
}
