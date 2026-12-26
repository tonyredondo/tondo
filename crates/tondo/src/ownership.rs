//! Ownership of affine values (8.10): moves and obligations.
//!
//! A value whose type is not `Copy` moves when it is used by value, and a
//! value whose type is not `Discard` must be passed on or returned before
//! its scope ends. In 0.1 such types are type parameters declared `~Copy`
//! and the composites holding them, so the analysis runs on each function
//! before monomorphization. It follows the structured HIR:
//! branches merge what may have moved, and a loop body is checked again
//! with what its previous iteration moved.

use crate::ast::Mode;
use crate::diag::Diagnostics;
use crate::hir::{
    ArrayOp, Block, Callee, Expr, ExprKind, FnId, Function, LocalId, MapOp, PatKind, Pattern, PlaceStep, ReflectOp,
    Segment, Stmt,
};
use crate::source::Span;
use crate::types::{Handle, Ty, TyKind, Types};
use std::collections::HashMap as Map;
use std::collections::{HashMap, HashSet};

/// What observes a place while some code runs.
#[derive(Copy, Clone)]
enum Observer {
    /// The `ref` bindings of a `for` (13.3), while its body does.
    Loop,
    /// A `match`, while its guards do (14.1).
    Guard,
    /// The `ref` bindings of a `match`'s arm, while its body does.
    Arm,
}

#[derive(Copy, Clone, PartialEq)]
enum Moved {
    /// On every path that reaches this point.
    Surely,
    /// On some paths only.
    Maybe,
}

/// What holds a value: a binding, or in a closure body one of its captures,
/// which are fields of the closure, its first parameter.
#[derive(Copy, Clone, PartialEq, Eq, Hash)]
struct Origin {
    local: LocalId,
    capture: Option<u32>,
}

impl From<LocalId> for Origin {
    fn from(local: LocalId) -> Origin {
        Origin { local, capture: None }
    }
}

/// The origins that do not hold their value; absent ones do.
#[derive(Clone, Default, PartialEq)]
struct Flow {
    moved: HashMap<Origin, Moved>,
}

/// Whether an expression reads a value where it is, rather than make one.
fn in_place(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Local(_) | ExprKind::RefValue(_) => true,
        ExprKind::Field(base, _) | ExprKind::Retype(base) | ExprKind::Index(base, _) | ExprKind::Slice(base, _) => {
            in_place(base)
        }
        _ => false,
    }
}

/// The state after two paths join; `None` is a path that does not continue.
fn merge(a: Option<Flow>, b: Option<Flow>) -> Option<Flow> {
    match (a, b) {
        (Some(mut a), Some(b)) => {
            for state in a.moved.iter_mut().filter(|(k, _)| !b.moved.contains_key(*k)).map(|(_, s)| s) {
                *state = Moved::Maybe;
            }
            for (key, state) in b.moved {
                let joined = match a.moved.get(&key) {
                    Some(Moved::Surely) if state == Moved::Surely => Moved::Surely,
                    _ => Moved::Maybe,
                };
                a.moved.insert(key, joined);
            }
            Some(a)
        }
        (a, None) => a,
        (None, b) => b,
    }
}

struct Loop {
    breaks: Option<Flow>,
    continues: Option<Flow>,
}

/// What the analysis needs to know besides the function.
pub struct Context<'a> {
    /// Per local: how a parameter is passed, or how a binding borrows.
    pub params: &'a [Option<Mode>],
    /// The parameter modes of a callee.
    pub modes: &'a dyn Fn(Callee) -> Vec<Mode>,
    /// The parameter modes of the type parameters with a call bound.
    pub bound_modes: &'a Map<Ty, Vec<Mode>>,
    /// The type parameters bound by `CallOnce`, which a call consumes.
    pub once: &'a HashSet<Ty>,
    /// The type parameters of a function.
    pub generics: &'a dyn Fn(FnId) -> Vec<Ty>,
}

/// Checks the moves and obligations of `function`, and returns where a
/// binding that is not `Copy` moves, its reads that give its value away,
/// and whether a closure body gives a capture away, which makes calling it
/// consume it (`CallOnce`, 11.8).
pub fn check(
    types: &mut Types,
    function: &Function,
    context: Context,
    diags: &mut Diagnostics,
) -> (HashSet<(LocalId, Span)>, bool) {
    let Context { params, modes, bound_modes, once, generics } = context;
    let mut checker = Checker {
        types,
        function,
        params,
        modes,
        bound_modes,
        diags,
        loops: Vec::new(),
        reported: HashSet::new(),
        argument_roots: HashMap::new(),
        saved_moves: Vec::new(),
        caught: Vec::new(),
        observed: Vec::new(),
        moves: HashSet::new(),
        quiet: false,
        gives: false,
        once,
        generics,
    };
    checker.block(&function.body, Flow::default());
    (checker.moves, checker.gives)
}

struct Checker<'a> {
    types: &'a mut Types,
    function: &'a Function,
    params: &'a [Option<Mode>],
    modes: &'a dyn Fn(Callee) -> Vec<Mode>,
    bound_modes: &'a Map<Ty, Vec<Mode>>,
    diags: &'a mut Diagnostics,
    loops: Vec<Loop>,
    /// What was reported, as `(code, position)`: loops are checked twice.
    reported: HashSet<(&'static str, u32)>,
    /// An earlier operand may lend a place that a later one moves.
    argument_roots: HashMap<LocalId, Origin>,
    /// The origins the saved operands of a call written in another order
    /// than its parameters moved, with where, for the call that follows.
    saved_moves: Vec<(Origin, Span)>,
    /// What each open block that a panic or a deadline may stop, and go on
    /// after, has given away so far.
    caught: Vec<HashSet<Origin>>,
    /// What is observed where it is by the code that is read, and by what.
    observed: Vec<(Origin, Observer)>,
    moves: HashSet<(LocalId, Span)>,
    /// Inside the operations of a `select`, which take their values only in
    /// the arm that wins: such moves are not recorded for lowering.
    quiet: bool,
    /// Whether the closure body gave a capture away.
    gives: bool,
    once: &'a HashSet<Ty>,
    generics: &'a dyn Fn(FnId) -> Vec<Ty>,
}

impl Checker<'_> {
    fn error(&mut self, code: &'static str, span: Span, message: String) {
        if self.reported.insert((code, span.start)) {
            self.diags.error(code, span, message);
        }
    }

    fn local(&self, local: LocalId) -> &crate::hir::Local {
        &self.function.locals[local.0 as usize]
    }

    fn display(&self, ty: Ty) -> String {
        format!("`{}`", self.types.display(ty))
    }

    fn block(&mut self, block: &Block, flow: Flow) -> Option<Flow> {
        let mut flow = flow;
        for stmt in &block.stmts {
            flow = self.stmt(stmt, flow)?;
        }
        match &block.tail {
            Some(tail) => self.consume(tail, flow),
            None => Some(flow),
        }
    }

    /// The block of a `recover`, or of a `within` that catches its deadline:
    /// the code after it is reached from any place of it, even when it never
    /// ends. What it gave away may be gone there, and what was gone before
    /// it may still be.
    fn stopped(&mut self, block: &Block, flow: Flow) -> Option<Flow> {
        self.caught.push(HashSet::new());
        let end = self.block(block, flow.clone());
        let given = self.caught.pop().expect("pushed above");
        let mut after = merge(end, Some(flow))?;
        after.moved.extend(given.into_iter().map(|origin| (origin, Moved::Maybe)));
        Some(after)
    }

    /// Notes that the value of `origin` moves at `span`.
    fn give_away(&mut self, flow: &mut Flow, origin: Origin, span: Span) {
        // What is observed stays until that ends (13.3, 14.1).
        if let Some(&(_, observer)) = self.observed.iter().find(|(observed, _)| *observed == origin) {
            let name = self.name(origin);
            let lent = |to: &str, whole: &str| {
                format!(
                    "`{name}` is lent to the `ref` bindings of the {to} until it ends, so it cannot be given away inside it: give it away after the `{whole}`"
                )
            };
            let message = match observer {
                Observer::Loop => lent("loop", "for"),
                Observer::Arm => lent("arm", "match"),
                Observer::Guard => {
                    let copy = match self.types.kind(self.origin_ty(origin)) {
                        TyKind::Handle(Handle::Sender, _) => format!("pass `{name}.copy()` here"),
                        _ => "give the guard a copy of what it needs".into(),
                    };
                    format!(
                        "the `match` looks at `{name}` until it chooses an arm, so a guard cannot give it away: give it away in the arm's body, or {copy}"
                    )
                }
            };
            self.error("E1401", span, message);
            return;
        }
        flow.moved.insert(origin, Moved::Surely);
        for given in &mut self.caught {
            given.insert(origin);
        }
    }

    /// A binding takes a new value. Hidden bindings only pass values along.
    fn declare(&mut self, local: LocalId, flow: &mut Flow) {
        flow.moved.remove(&local.into());
    }

    fn stmt(&mut self, stmt: &Stmt, flow: Flow) -> Option<Flow> {
        match stmt {
            Stmt::Let(local, value) | Stmt::Observe(local, value) => {
                let mut flow = if matches!(stmt, Stmt::Observe(..)) {
                    // The saved read keeps its source lent until the call.
                    if let Some(root) = self.root(value) {
                        self.argument_roots.insert(*local, root);
                    }
                    self.observe(value, flow)?
                } else {
                    self.consume(value, flow)?
                };
                self.declare(*local, &mut flow);
                Some(flow)
            }
            Stmt::Destructure(pattern, value) => {
                let mut flow = self.consume(value, flow)?;
                self.bind(pattern, &mut flow);
                Some(flow)
            }
            // The place is evaluated before the value (13.8).
            Stmt::Assign { local, path, op, value, span } => {
                let flow = self.indices(path, flow)?;
                let mut flow = self.consume(value, flow)?;
                let origin = self.place_origin(*local, path);
                // A complete assignment gives a moved origin its value back.
                if op.is_none() && path.len() == usize::from(origin.capture.is_some()) {
                    flow.moved.remove(&origin);
                } else {
                    self.use_origin(origin, *span, &flow);
                }
                Some(flow)
            }
            Stmt::AssignSlice { local, path, bounds, value, span, .. } => {
                let mut flow = self.indices(path, flow)?;
                for bound in bounds.iter().flatten() {
                    flow = self.consume(bound, flow)?;
                }
                let flow = self.consume(value, flow)?;
                self.use_origin(self.place_origin(*local, path), *span, &flow);
                Some(flow)
            }
            // The cleanup takes what it uses now and consumes it at the end
            // of the scope.
            Stmt::Defer { closure, .. } => self.consume(closure, flow),
            Stmt::Lend { local, place, argument, .. } => {
                let origin = self.place_origin(place.local, &place.path);
                if argument.is_some() {
                    self.argument_roots.insert(*local, origin);
                }
                let flow = self.indices(&place.path, flow)?;
                self.use_origin(origin, argument.unwrap_or_default(), &flow);
                Some(flow)
            }
            // The state stays in the shared cell; `inner` is a loan of it.
            Stmt::LockSync { handle, .. } => self.consume(handle, flow),
            Stmt::ContextSet { value, .. } => self.consume(value, flow),
            Stmt::ContextsActivate { activate, .. } => self.consume(activate, flow),
            Stmt::CheckLent(_) | Stmt::AwaitChange(..) => Some(flow),
            Stmt::Expr(value) => self.consume(value, flow),
            Stmt::Return(value) => {
                if let Some(value) = value {
                    self.consume(value, flow)?;
                }
                None
            }
            Stmt::Fail(value) => {
                self.consume(value, flow)?;
                None
            }
            Stmt::Break | Stmt::Continue => {
                let current = self.loops.last_mut()?;
                let exits = if matches!(stmt, Stmt::Break) { &mut current.breaks } else { &mut current.continues };
                *exits = merge(exits.take(), Some(flow));
                None
            }
            Stmt::Loop { condition, body, .. } => self.repeat(flow, condition.is_some(), |this, flow| {
                let flow = match condition {
                    Some(condition) => this.consume(condition, flow)?,
                    None => flow,
                };
                this.block(body, flow)
            }),
            Stmt::ForEach { pattern, source, body } => {
                // `ref` bindings observe the collection; others take it.
                let borrows = self.borrows(pattern);
                let flow = if borrows { self.observe(source, flow)? } else { self.consume(source, flow)? };
                let outer = self.observed.len();
                if borrows {
                    self.observed.extend(self.root(source).map(|origin| (origin, Observer::Loop)));
                }
                let end = self.repeat(flow, true, |this, mut flow| {
                    this.bind(pattern, &mut flow);
                    this.block(body, flow)
                });
                self.observed.truncate(outer);
                end
            }
            Stmt::ForRange { start, end, body, .. } => {
                let flow = self.consume(start, flow)?;
                let flow = self.consume(end, flow)?;
                self.repeat(flow, true, |this, flow| this.block(body, flow))
            }
        }
    }

    /// A loop: its body runs again from the state at its head until that
    /// state is stable, so what one iteration moves the next one sees.
    fn repeat(
        &mut self,
        flow: Flow,
        exhausts: bool,
        mut body: impl FnMut(&mut Self, Flow) -> Option<Flow>,
    ) -> Option<Flow> {
        let mut head = flow;
        let mut breaks = None;
        loop {
            self.loops.push(Loop { breaks: None, continues: None });
            let end = body(self, head.clone());
            let current = self.loops.pop().expect("pushed above");
            breaks = merge(breaks, current.breaks);
            let next = merge(merge(Some(head.clone()), end), current.continues).expect("the head continues");
            if next == head {
                break;
            }
            head = next;
        }
        if exhausts { merge(Some(head), breaks) } else { breaks }
    }

    fn indices(&mut self, path: &[PlaceStep], flow: Flow) -> Option<Flow> {
        let mut flow = flow;
        for step in path {
            match step {
                PlaceStep::Index(index) => flow = self.consume(index, flow)?,
                // The value moves into the map when the key is missing.
                PlaceStep::Entry { key, default } => {
                    flow = self.consume(key, flow)?;
                    flow = self.consume(default, flow)?;
                }
                PlaceStep::Field(_) => {}
            }
        }
        Some(flow)
    }

    /// Declares the bindings a pattern introduces.
    fn bind(&mut self, pattern: &Pattern, flow: &mut Flow) {
        match &pattern.kind {
            PatKind::Binding(local) => self.declare(*local, flow),
            PatKind::Fields(items) | PatKind::Variant(_, items) => items.iter().for_each(|p| self.bind(p, flow)),
            PatKind::Array { items, rest } => {
                items.iter().for_each(|p| self.bind(p, flow));
                if let Some(Some(local)) = rest {
                    self.declare(*local, flow);
                }
            }
            PatKind::Newtype(inner) | PatKind::Member(inner) => self.bind(inner, flow),
            PatKind::Wildcard | PatKind::Literal(_) | PatKind::Or(_) => {}
        }
    }

    /// Whether a pattern binds a part that is not `Copy`, taking it.
    fn takes(&self, pattern: &Pattern) -> bool {
        pattern.binds(&|local| self.owns(local))
    }

    /// Whether a pattern has `ref` bindings.
    fn borrows(&self, pattern: &Pattern) -> bool {
        pattern.binds(&|local| self.params[local.0 as usize].is_some())
    }

    /// Whether one of the functions that `values` names, all but the last,
    /// asks `Copy` of a type that is not (`ReflectOp::Callable`).
    fn left_out(&self, values: &[Expr]) -> bool {
        let called = values.split_last().map_or(&[][..], |(_, called)| called);
        called.iter().any(|function| {
            let ExprKind::FnValue(id, types) = &function.kind else { return false };
            let asks = |&param: &Ty| self.types.param(param).is_some_and(|def| def.copy);
            (self.generics)(*id).iter().zip(types).any(|(param, &ty)| asks(param) && !self.types.is_copy(ty))
        })
    }

    /// Whether a pattern binding takes its part: it is not a loan and its
    /// type is not `Copy`.
    fn owns(&self, local: LocalId) -> bool {
        self.params[local.0 as usize].is_none() && !self.types.is_copy(self.local(local).ty)
    }

    /// How to make a value `Copy`, when a type parameter declared `~Copy`
    /// is what makes it affine rather than a task or a sender.
    fn copy_hint(&self, ty: Ty) -> &'static str {
        let mut params = Vec::new();
        self.types.params_in(ty, &mut params);
        if params.iter().any(|&p| !self.types.is_copy(p)) { ", or remove `~Copy` from its type parameter" } else { "" }
    }

    /// A read of an origin whose value moved is an error.
    fn use_origin(&mut self, origin: Origin, span: Span, flow: &Flow) {
        let origin = self.source(origin);
        let Some(state) = flow.moved.get(&origin) else { return };
        let when = if *state == Moved::Maybe { " on some paths" } else { "" };
        let name = self.name(origin);
        let message = if origin.capture.is_some() {
            format!("the closure gave its capture `{name}` away{when} before this use; use it before passing it on")
        } else {
            let ty = self.local(origin.local).ty;
            let hint = match self.types.kind(ty) {
                TyKind::Handle(Handle::Sender, _) => format!(", or pass `{name}.copy()` to keep sending here"),
                _ => self.copy_hint(ty).into(),
            };
            format!(
                "`{name}` was moved{when} before this use, since its type {} is not `Copy`; use it before passing it on{hint}",
                self.display(ty),
            )
        };
        self.error("E1401", span, message);
    }

    /// What a saved operand of a call lends; any other origin is its own.
    fn source(&self, origin: Origin) -> Origin {
        self.argument_roots.get(&origin.local).copied().unwrap_or(origin)
    }

    /// The captures of a closure body, whose first parameter is the closure
    /// itself, when `local` is that one.
    fn captures(&self, local: LocalId) -> Option<&[crate::types::Field]> {
        let ty = self.local(local).ty;
        if self.function.params.first() != Some(&local) || !self.types.is_closure(ty) {
            return None;
        }
        let TyKind::Adt(id) = self.types.kind(ty) else { return None };
        match &self.types.adt(*id).kind {
            crate::types::AdtKind::Record(fields) => Some(fields),
            _ => None,
        }
    }

    /// The capture that `base.field` reads in a closure body.
    fn capture(&self, base: &Expr, index: u32) -> Option<Origin> {
        let ExprKind::Local(local) = base.kind else { return None };
        self.captures(local).map(|_| Origin { local, capture: Some(index) })
    }

    fn name(&self, origin: Origin) -> String {
        match (origin.capture, self.captures(origin.local)) {
            (Some(index), Some(captures)) => captures[index as usize].name.clone(),
            _ => self.local(origin.local).name.clone(),
        }
    }

    fn origin_ty(&self, origin: Origin) -> Ty {
        match (origin.capture, self.captures(origin.local)) {
            (Some(index), Some(captures)) => captures[index as usize].ty,
            _ => self.local(origin.local).ty,
        }
    }

    /// Whether an origin is a parameter or a binding that borrows.
    fn is_loan(&self, origin: Origin) -> bool {
        origin.capture.is_none() && self.params[origin.local.0 as usize].is_some_and(|m| m != Mode::Value)
    }

    /// What holds the value a place expression reads.
    fn root(&self, expr: &Expr) -> Option<Origin> {
        match &expr.kind {
            ExprKind::Local(local) => Some((*local).into()),
            ExprKind::Field(base, index) => self.capture(base, *index).or_else(|| self.root(base)),
            ExprKind::Retype(base) | ExprKind::Index(base, _) => self.root(base),
            _ => None,
        }
    }

    /// What holds the value of a place.
    fn place_origin(&self, local: LocalId, path: &[PlaceStep]) -> Origin {
        match path.first() {
            Some(PlaceStep::Field(index)) if self.captures(local).is_some() => Origin { local, capture: Some(*index) },
            _ => local.into(),
        }
    }

    /// An element is read once its index ran, and where it is when the
    /// collection is not `Copy`: the index cannot give that away.
    fn still_there(&mut self, base: &Expr, flow: &Flow) {
        if !self.types.is_copy(base.ty)
            && let Some(root) = self.root(base)
        {
            self.use_origin(root, base.span, flow);
        }
    }

    /// Reads `expr` without taking its value: a place stays available.
    fn observe(&mut self, expr: &Expr, flow: Flow) -> Option<Flow> {
        match &expr.kind {
            ExprKind::Local(local) => {
                self.use_origin((*local).into(), expr.span, &flow);
                Some(flow)
            }
            ExprKind::Field(base, index) => match self.capture(base, *index) {
                Some(capture) => {
                    self.use_origin(capture, expr.span, &flow);
                    Some(flow)
                }
                None => self.observe(base, flow),
            },
            ExprKind::Retype(base) | ExprKind::RefValue(base) => self.observe(base, flow),
            ExprKind::Index(base, index) => {
                let flow = self.observe(base, flow)?;
                let flow = self.consume(index, flow)?;
                self.still_there(base, &flow);
                Some(flow)
            }
            // A `ref` region (16.4) is observed where it is.
            ExprKind::Slice(base, bounds) => {
                let mut flow = self.observe(base, flow)?;
                for bound in bounds.iter().flatten() {
                    flow = self.consume(bound, flow)?;
                }
                self.still_there(base, &flow);
                Some(flow)
            }
            _ => self.consume(expr, flow),
        }
    }

    /// Reads a collection place whose values the expression copies out:
    /// they must be `Copy`, since the place keeps them.
    fn copy_out(&mut self, expr: &Expr, collection: &Expr, flow: Flow) -> Option<Flow> {
        if let Some(root) = self.root(collection)
            && !self.types.is_copy(expr.ty)
        {
            let message = format!(
                "this copies a value of type {} out of `{}`, but it is not `Copy`; take values out with `pop()`, `removeAt()` or a `for` loop{}",
                self.display(expr.ty),
                self.name(root),
                self.copy_hint(expr.ty)
            );
            self.error("E1406", expr.span, message);
            let flow = self.observe(collection, flow)?;
            return Some(self.forget(root, flow));
        }
        self.observe(collection, flow)
    }

    /// After a rejected move of a part, the binding counts as moved so that
    /// it is not reported again; a closure still has its captures.
    fn forget(&self, root: Origin, mut flow: Flow) -> Flow {
        if root.capture.is_none() && !self.is_loan(root) {
            flow.moved.insert(root, Moved::Surely);
        }
        flow
    }

    /// Evaluates `expr` and takes its value: a place that is not `Copy`
    /// moves.
    fn consume(&mut self, expr: &Expr, flow: Flow) -> Option<Flow> {
        let copy = self.types.is_copy(expr.ty);
        let flow = match &expr.kind {
            ExprKind::Local(local) => {
                self.use_origin((*local).into(), expr.span, &flow);
                let mut flow = flow;
                if !copy {
                    if self.is_loan((*local).into()) {
                        let message = format!(
                            "`{}` is a loan, so its value of type {} cannot be moved out of it",
                            self.local(*local).name,
                            self.display(expr.ty)
                        );
                        self.error("E1406", expr.span, message);
                    } else {
                        self.give_away(&mut flow, (*local).into(), expr.span);
                        if !self.quiet {
                            self.moves.insert((*local, expr.span));
                        }
                    }
                }
                Some(flow)
            }
            // A call that gives a capture away consumes the closure.
            // Lowering moves that field out of the environment.
            ExprKind::Field(base, index) if !copy && let Some(capture) = self.capture(base, *index) => {
                self.use_origin(capture, expr.span, &flow);
                let mut flow = flow;
                self.give_away(&mut flow, capture, expr.span);
                if !self.quiet {
                    self.moves.insert((capture.local, expr.span));
                }
                self.gives = true;
                Some(flow)
            }
            ExprKind::Field(base, _) if !copy && let Some(root) = self.root(base) => {
                let message = if self.is_loan(root) {
                    format!(
                        "`{}` is a loan, so its part of type {} cannot be moved out of it",
                        self.name(root),
                        self.display(expr.ty)
                    )
                } else {
                    format!(
                        "moving a part of type {} out of `{}` would leave it incomplete; destructure the whole value with `let`{}",
                        self.display(expr.ty),
                        self.name(root),
                        self.copy_hint(expr.ty)
                    )
                };
                self.error("E1406", expr.span, message);
                let flow = self.observe(expr, flow)?;
                Some(self.forget(root, flow))
            }
            ExprKind::Field(base, _) | ExprKind::Retype(base) => {
                if copy {
                    self.observe(base, flow)
                } else {
                    self.consume(base, flow)
                }
            }
            ExprKind::RefValue(base) if !copy => {
                let message = format!(
                    "a `Ref` keeps its value, so this value of type {} cannot be moved out of it; use it where it is, as in `reference.value.method()` or `inspect(ref reference.value)`{}",
                    self.display(expr.ty),
                    self.copy_hint(expr.ty)
                );
                self.error("E1406", expr.span, message);
                self.observe(base, flow)
            }
            ExprKind::RefValue(base) => self.observe(base, flow),
            ExprKind::Index(base, index) => {
                let flow = self.copy_out(expr, base, flow)?;
                self.consume(index, flow)
            }
            ExprKind::Slice(base, bounds) => {
                let mut flow = self.copy_out(expr, base, flow)?;
                for bound in bounds.iter().flatten() {
                    flow = self.consume(bound, flow)?;
                }
                Some(flow)
            }
            ExprKind::ArrayOp(ArrayOp::Get | ArrayOp::SliceChecked, operands)
            | ExprKind::MapOp(MapOp::Get, operands) => {
                let flow = self.copy_out(expr, &operands[0], flow)?;
                self.all(&operands[1..], flow, false)
            }
            ExprKind::ArrayOp(ArrayOp::Repeat, operands) => {
                let flow = self.copy_out(expr, &operands[0], flow)?;
                self.all(&operands[1..], flow, true)
            }
            ExprKind::ArrayOp(ArrayOp::Contains, operands) | ExprKind::MapOp(MapOp::Contains, operands) => {
                self.all(operands, flow, false)
            }
            ExprKind::Pointer(op, operands) => {
                // A written value moves into the memory.
                let mut flow = self.observe(&operands[0], flow)?;
                if let Some(value) = operands.get(1) {
                    flow = if *op == crate::hir::PointerOp::Write {
                        self.consume(value, flow)?
                    } else {
                        self.observe(value, flow)?
                    };
                }
                Some(flow)
            }
            ExprKind::ArrayOp(_, operands) | ExprKind::MapOp(_, operands) | ExprKind::StrOp(_, operands) => {
                self.all(operands, flow, true)
            }
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Char(_)
            | ExprKind::Bool(_)
            | ExprKind::Str(_)
            | ExprKind::Bytes(_)
            | ExprKind::Unit
            | ExprKind::FnValue(..)
            | ExprKind::ExternFn(_)
            | ExprKind::ContextRead(..)
            | ExprKind::Layout(..)
            | ExprKind::Lanes(_)
            | ExprKind::Callback(..)
            | ExprKind::Error => Some(flow),
            ExprKind::Aggregate(items) | ExprKind::Array(items) | ExprKind::Set(items) => self.all(items, flow, true),
            ExprKind::Widen(value) => self.consume(value, flow),
            ExprKind::Record(fields) | ExprKind::Variant(_, fields) => {
                let mut flow = flow;
                for (_, value) in fields {
                    flow = self.consume(value, flow)?;
                }
                Some(flow)
            }
            ExprKind::With(base, updates) => {
                let mut flow = self.consume(base, flow)?;
                for (_, value) in updates {
                    flow = self.consume(value, flow)?;
                }
                Some(flow)
            }
            ExprKind::Map(entries) => {
                let mut flow = flow;
                for (key, value) in entries {
                    flow = self.consume(key, flow)?;
                    flow = self.consume(value, flow)?;
                }
                Some(flow)
            }
            ExprKind::Match(scrutinee, arms) => {
                // A place keeps its value unless an arm binds a part that
                // is not `Copy`; then, like a temporary, it is consumed.
                let place = self.root(scrutinee);
                let takes = place.is_none() || arms.iter().any(|a| self.takes(&a.pattern));
                let looked_at = place.filter(|_| !takes);
                let flow = if takes { self.consume(scrutinee, flow)? } else { self.observe(scrutinee, flow)? };
                let mut out = None;
                let mut flow = flow;
                let outer = self.observed.len();
                for arm in arms {
                    let mut arm_flow = flow.clone();
                    self.bind(&arm.pattern, &mut arm_flow);
                    let mut end = match &arm.guard {
                        Some(guard) => {
                            // Of the arms after it, some may be tried once
                            // the guard ran, with what it gave away gone.
                            self.observed.extend(looked_at.map(|origin| (origin, Observer::Guard)));
                            let ran = self.consume(guard, arm_flow);
                            self.observed.truncate(outer);
                            flow = merge(Some(flow), ran.clone()).unwrap_or_default();
                            ran
                        }
                        None => Some(arm_flow),
                    };
                    if self.borrows(&arm.pattern) {
                        self.observed.extend(looked_at.map(|origin| (origin, Observer::Arm)));
                    }
                    end = end.and_then(|f| self.consume(&arm.body, f));
                    self.observed.truncate(outer);
                    out = merge(out, end);
                }
                out
            }
            ExprKind::If(condition, then, otherwise) => {
                let flow = self.consume(condition, flow)?;
                let then = self.block(then, flow.clone());
                let otherwise = match otherwise {
                    Some(otherwise) => self.consume(otherwise, flow),
                    None => Some(flow),
                };
                merge(then, otherwise)
            }
            ExprKind::Arguments(block) => self.arguments(block, flow),
            ExprKind::Block(block) | ExprKind::Template(block, _) => self.block(block, flow),
            ExprKind::Recover(block, _) => self.stopped(block, flow),
            ExprKind::Within(limit, block, caught) => {
                let flow = self.consume(limit, flow)?;
                match caught {
                    Some(_) => self.stopped(block, flow),
                    None => self.block(block, flow),
                }
            }
            ExprKind::Call(..) => {
                let operands = self.call_takes(expr);
                self.call_operands(operands, flow)
            }
            ExprKind::CallValue(callee, _) => {
                let operands = self.call_takes(expr);
                let mut flow = self.call_operands(operands, flow)?;
                if self.once.contains(&callee.ty) || self.types.closure(callee.ty).is_some_and(|(_, _, info)| info.once)
                {
                    flow = self.call_once(callee, flow);
                }
                Some(flow)
            }
            ExprKind::Loan(place) | ExprKind::CursorNext(place, _) | ExprKind::PlaceValue(place) => {
                let flow = self.indices(&place.path, flow)?;
                self.use_origin(self.place_origin(place.local, &place.path), expr.span, &flow);
                Some(flow)
            }
            ExprKind::Region(place, bounds) | ExprKind::SharedRegion(place, bounds) => {
                let mut flow = self.indices(&place.path, flow)?;
                for bound in bounds.iter().flatten() {
                    flow = self.consume(bound, flow)?;
                }
                self.use_origin(self.place_origin(place.local, &place.path), expr.span, &flow);
                Some(flow)
            }
            ExprKind::Mutate(mutation, place, values) => {
                let mut flow = self.indices(&place.path, flow)?;
                self.use_origin(self.place_origin(place.local, &place.path), expr.span, &flow);
                for (value, moves) in values.iter().zip(mutation.moves(values.len())) {
                    flow = if moves { self.consume(value, flow)? } else { self.observe(value, flow)? };
                }
                Some(flow)
            }
            ExprKind::Interpolate(segments) => {
                let mut flow = flow;
                for segment in segments {
                    if let Segment::Value(value) = segment {
                        flow = self.observe(value, flow)?;
                    }
                }
                Some(flow)
            }
            ExprKind::Binary(_, left, right) => {
                let flow = self.observe(left, flow)?;
                self.observe(right, flow)
            }
            ExprKind::Length(value) | ExprKind::Unary(_, value) => self.observe(value, flow),
            ExprKind::Try(inner) => self.consume(inner, flow),
            ExprKind::Convert(inner)
            | ExprKind::Panic(inner, _)
            | ExprKind::Erase(inner, _)
            | ExprKind::Spawn(inner) => self.consume(inner, flow),
            ExprKind::TestMembers(members) => {
                let mut flow = flow;
                for (_, member) in members {
                    flow = self.consume(member, flow)?;
                }
                Some(flow)
            }
            ExprKind::Fixed(inner) => self.observe(inner, flow),
            // What a derived reflection leaves out of a type with a part that
            // is not `Copy` takes nothing.
            ExprKind::Reflect(ReflectOp::Callable | ReflectOp::Uncallable, _, values) if self.left_out(values) => {
                Some(flow)
            }
            // A boxed value moves into the box; a box is only read.
            ExprKind::Reflect(op, _, values) => self.all(values, flow, *op == ReflectOp::Box),
            ExprKind::Select(arms, otherwise) => {
                // The operands of every arm run first; each operation then
                // takes the bindings it is given, where the others are still
                // in place, and only what won moves.
                let mut flow = flow;
                for arm in arms {
                    for operand in Self::operands(&arm.operation) {
                        flow = self.observe(operand, flow)?;
                    }
                }
                let mut out = None;
                for arm in arms {
                    let mut arm_flow = flow.clone();
                    let takes = |i| matches!(&arm.operation.kind, ExprKind::TaskOp(op, _) if op.takes(i));
                    for (i, operand) in Self::operands(&arm.operation).iter().enumerate() {
                        if takes(i) && !self.types.is_copy(operand.ty) && in_place(operand) {
                            self.quiet = true;
                            let taken = self.consume(operand, arm_flow);
                            self.quiet = false;
                            arm_flow = taken?;
                        } else {
                            self.still_there(operand, &arm_flow);
                        }
                    }
                    if let Some(pattern) = &arm.pattern {
                        self.bind(pattern, &mut arm_flow);
                    }
                    let end = self.consume(&arm.body, arm_flow);
                    out = merge(out, end);
                }
                if let Some(otherwise) = otherwise {
                    out = merge(out, self.consume(otherwise, flow));
                }
                out
            }
            ExprKind::TaskOp(..) => {
                let operands = self.call_takes(expr);
                self.call_operands(operands, flow)
            }
            ExprKind::Assert { condition, parts, detail, .. } => {
                let flow = self.consume(condition, flow)?;
                let flow = self.all(parts, flow, false)?;
                match detail {
                    Some(detail) => self.observe(detail, flow),
                    None => Some(flow),
                }
            }
        };
        flow.filter(|_| expr.ty != Ty::NEVER)
    }

    /// The operands of a `select` operation.
    fn operands(operation: &Expr) -> &[Expr] {
        match &operation.kind {
            ExprKind::TaskOp(_, operands) | ExprKind::Call(_, _, operands) => operands,
            _ => &[],
        }
    }

    /// The parameter modes of a callable value of type `ty`.
    fn value_modes(&mut self, ty: Ty) -> Vec<Mode> {
        if let TyKind::Fn(_, _, _, modes, _) = self.types.kind(ty) {
            return modes.clone();
        }
        match self.types.closure(ty) {
            Some((_, _, info)) => info.modes,
            None => self.bound_modes.get(&ty).cloned().unwrap_or_default(),
        }
    }

    /// A call of a closure that gives a capture away consumes the closure
    /// (`CallOnce`), as one that takes it would.
    fn call_once(&mut self, callee: &Expr, mut flow: Flow) -> Flow {
        // A capture called this way is given away, so this closure runs once too.
        if let ExprKind::Field(base, index) = &callee.kind
            && let Some(capture) = self.capture(base, *index)
        {
            self.give_away(&mut flow, capture, callee.span);
            if !self.quiet {
                self.moves.insert((capture.local, callee.span));
            }
            self.gives = true;
            return flow;
        }
        let Some(root) = self.root(callee) else { return flow };
        if self.is_loan(root) {
            let message = format!("`{}` is a loan, and calling it would consume it: take it by value", self.name(root));
            self.error("E1407", callee.span, message);
        } else {
            self.gives |= root.capture.is_some();
            self.give_away(&mut flow, root, callee.span);
            if !self.quiet {
                self.moves.insert((root.local, callee.span));
            }
        }
        flow
    }

    /// The operands of a call saved in the order they are written, then the
    /// call. An operand that lends a binding an earlier one moved is the
    /// same fault as one that moves what an earlier one lends.
    fn arguments(&mut self, block: &Block, flow: Flow) -> Option<Flow> {
        let Some(tail) = &block.tail else { return self.block(block, flow) };
        // The saved values the call lends, as a `ref` of a `Copy` value.
        let operands = self.call_takes(tail);
        let lent: Vec<Origin> =
            operands.into_iter().filter(|&(_, take)| !take).filter_map(|(operand, _)| self.root(operand)).collect();
        let mut flow = flow;
        let mut taken = Vec::new();
        for stmt in &block.stmts {
            match stmt {
                Stmt::Let(local, value)
                    if lent.contains(&(*local).into())
                        && let Some(root) = self.root(value) =>
                {
                    flow = self.lent_after(&taken, root, flow, |this, flow| this.stmt(stmt, flow))?
                }
                Stmt::Let(_, value) => {
                    let moved = self.root(value).filter(|local| !flow.moved.contains_key(local));
                    flow = self.stmt(stmt, flow)?;
                    taken.extend(moved.filter(|local| flow.moved.contains_key(local)).map(|local| (local, value.span)));
                }
                Stmt::Lend { place, .. } => {
                    let origin = self.place_origin(place.local, &place.path);
                    flow = self.lent_after(&taken, origin, flow, |this, flow| this.stmt(stmt, flow))?
                }
                Stmt::Observe(_, value) if let Some(root) = self.root(value) => {
                    flow = self.lent_after(&taken, root, flow, |this, flow| this.stmt(stmt, flow))?
                }
                _ => flow = self.stmt(stmt, flow)?,
            }
        }
        if matches!(tail.kind, ExprKind::Call(..) | ExprKind::CallValue(..) | ExprKind::TaskOp(..)) {
            self.saved_moves = taken;
        }
        let flow = self.consume(tail, flow);
        self.saved_moves.clear();
        flow
    }

    /// The operands of a call, each with whether the call takes it; none for
    /// another expression.
    fn call_takes<'e>(&mut self, call: &'e Expr) -> Vec<(&'e Expr, bool)> {
        let takes = |modes: &[Mode], i: usize| matches!(modes.get(i), Some(Mode::Value) | None);
        match &call.kind {
            ExprKind::Call(callee, _, args) => {
                let modes = (self.modes)(*callee);
                args.iter().enumerate().map(|(i, arg)| (arg, takes(&modes, i))).collect()
            }
            ExprKind::CallValue(callee, args) => {
                let modes = self.value_modes(callee.ty);
                let args = args.iter().enumerate().map(|(i, arg)| (arg, takes(&modes, i)));
                std::iter::once((&**callee, false)).chain(args).collect()
            }
            ExprKind::TaskOp(op, operands) => operands.iter().enumerate().map(|(i, o)| (o, op.takes(i))).collect(),
            _ => Vec::new(),
        }
    }

    /// Lends `root` by `lend` after the operands `taken` of the same call:
    /// one of them that moved it is reported there, and the loan then reads
    /// it as if it had not moved.
    fn lent_after(
        &mut self,
        taken: &[(Origin, Span)],
        root: Origin,
        mut flow: Flow,
        lend: impl FnOnce(&mut Self, Flow) -> Option<Flow>,
    ) -> Option<Flow> {
        let root = self.source(root);
        let Some(&(_, span)) = taken.iter().find(|&&(origin, _)| origin == root) else { return lend(self, flow) };
        let Some(state) = flow.moved.remove(&root) else { return lend(self, flow) };
        self.moved_and_lent(root, span);
        let mut flow = lend(self, flow)?;
        flow.moved.insert(root, state);
        Some(flow)
    }

    /// `origin` moves into a call at `span` that also lends it: the call
    /// reads the loan when it runs, after the move, whichever is written
    /// first.
    fn moved_and_lent(&mut self, origin: Origin, span: Span) {
        let (name, ty) = (self.name(origin), self.origin_ty(origin));
        let hint = match self.types.kind(ty) {
            TyKind::Handle(Handle::Sender, _) => format!(": pass `{name}.copy()` instead"),
            _ => self.copy_hint(ty).into(),
        };
        let message =
            format!("`{name}` moves into this call, which also lends it and would use it after the move{hint}");
        self.error("E1406", span, message);
    }

    /// Evaluates the operands of a call in order, taking those `take` says.
    /// One that moves a binding another operand lends is an error, whichever
    /// comes first: the call reads the loan when it runs, after the move.
    fn call_operands<'e>(&mut self, operands: impl IntoIterator<Item = (&'e Expr, bool)>, flow: Flow) -> Option<Flow> {
        let mut flow = flow;
        let mut lent: Vec<Origin> = Vec::new();
        let mut taken = std::mem::take(&mut self.saved_moves);
        for (operand, take) in operands {
            if !take {
                match self.root(operand) {
                    Some(root) => {
                        lent.push(self.source(root));
                        flow = self.lent_after(&taken, root, flow, |this, flow| this.observe(operand, flow))?;
                    }
                    None => flow = self.observe(operand, flow)?,
                }
                continue;
            }
            let before: Vec<bool> = lent.iter().map(|local| flow.moved.contains_key(local)).collect();
            let moved = self.root(operand).filter(|local| !flow.moved.contains_key(local));
            flow = self.consume(operand, flow)?;
            taken.extend(moved.filter(|local| flow.moved.contains_key(local)).map(|local| (local, operand.span)));
            let moved = lent.iter().zip(before).find(|&(local, was)| !was && flow.moved.contains_key(local));
            if let Some((&local, _)) = moved {
                self.moved_and_lent(local, operand.span);
            }
        }
        Some(flow)
    }

    fn all(&mut self, values: &[Expr], flow: Flow, take: bool) -> Option<Flow> {
        let mut flow = flow;
        for value in values {
            flow = if take { self.consume(value, flow)? } else { self.observe(value, flow)? };
        }
        Some(flow)
    }
}
