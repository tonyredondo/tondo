//! Declarations, blocks, statements, assignment, places, loans and `for`.

use super::*;

/// What the end of a block gives (13.1, 13.3).
#[derive(Copy, Clone, PartialEq, Eq)]
enum Ending {
    /// The expression it ends with, if any.
    Plain,
    /// Also a `for` it ends with, used as a value: the block's type is an
    /// array.
    LastFor,
    /// The value of a turn of a `for` used as a value: the expression or
    /// `for` its body ends with, and E1623 without one.
    Turn,
}

impl<'a> Checker<'a> {
    /// A local that no name refers to, such as the value of `for _ in ...`.
    pub(super) fn hidden_local(&mut self, cx: &mut FnCx, ty: Ty) -> LocalId {
        cx.locals.push(hir::Local { name: "_".into(), ty, mutable: false, lent: false, span: Span::default() });
        cx.mutable.push(false);
        cx.params.push(None);
        LocalId(cx.locals.len() as u32 - 1)
    }

    pub(super) fn declare(&mut self, cx: &mut FnCx, name: &ast::Ident, ty: Ty, mutable: bool) -> LocalId {
        self.declare_with(cx, name, ty, mutable, None)
    }

    /// Declares a binding, recorded for an editor under `key` when it is a
    /// parameter, which calls name too.
    pub(super) fn declare_with(
        &mut self,
        cx: &mut FnCx,
        name: &ast::Ident,
        ty: Ty,
        mutable: bool,
        key: Option<crate::index::Key>,
    ) -> LocalId {
        // `_` takes a value without binding it (5.4).
        let discard = name.name == "_";
        // Another module's bindings may reuse the root's names, which only
        // the root sees unprefixed; the linker checks each module's own. A
        // parameter of the compiler's function may take them (7.4).
        let held = cx.written && key.is_some();
        if !discard
            && (self.lookup(cx, &name.name).is_some()
                || self.visible_capture(cx, &name.name)
                || (self.module == 0 && !held && self.names.contains_key(&name.name)))
        {
            let message = format!(
                "`{0}` would shadow a visible binding with the same name: choose another name, or assign `{0} = ...` if it is a `var`",
                name.name
            );
            self.diags.error("E1003", name.span, message);
            if let Some(earlier) = self.binding_span(cx, &name.name) {
                self.diags.related(earlier, format!("`{}` is declared here", name.name));
            }
        } else if INTRINSICS.contains(&name.name.as_str()) {
            let message = format!("`{}` is a reserved intrinsic name", name.name);
            self.diags.error("E1005", name.span, message);
        }
        let id = LocalId(cx.locals.len() as u32);
        let kind = if key.is_some() { crate::index::DefKind::Parameter } else { crate::index::DefKind::Local };
        if let Some(def) = self.index_define(key, kind, name, name.span, Some(ty)) {
            cx.local_defs.insert(id.0, def);
        }
        cx.locals.push(hir::Local { name: name.name.clone(), ty, mutable, lent: false, span: name.span });
        cx.mutable.push(mutable);
        cx.params.push(None);
        if !discard {
            cx.scopes.bind(name.name.clone(), id);
            cx.named.push(id);
        }
        id
    }

    /// Whether `param` is there only for its type: it alone gives a `T` of
    /// the function, and the body names that `T`.
    pub(super) fn gives_type(&self, f: &ast::FnDecl, param: &ast::Param) -> bool {
        let (Some(ty), Some(body)) = (&param.ty, &f.body) else { return false };
        let file = self.sources.file_of(ty.span.start);
        let name = file.slice(ty.span);
        f.generics.iter().any(|generic| generic.name.name == name)
            && crate::lints::names(file, body.span, name)
            && !f.params.iter().any(|other| {
                !std::ptr::eq(other, param)
                    && other.ty.as_ref().is_some_and(|ty| crate::lints::names(file, ty.span, name))
            })
    }

    /// Warns of the bindings and parameters a body never reads (`W1002`,
    /// `W1003`); `self` and names that start with `_` are exempt. A body
    /// with an error has none: the error may be where a binding is used,
    /// in code the checker could not follow. A closure has no `function`, and
    /// no call names its parameters.
    pub(super) fn unused(&mut self, cx: &FnCx, params: &[LocalId], function: Option<FnId>) {
        if self.error_count() > cx.errors_before {
            return;
        }
        for &local in &cx.named {
            let hir::Local { name, span, .. } = &cx.locals[local.0 as usize];
            if cx.reads.contains(&local) || name == "self" {
                continue;
            }
            // `_job` says that nobody reads it, not that its failure is lost.
            let ty = cx.locals[local.0 as usize].ty;
            if !params.contains(&local) && self.holds_failing_task(ty) {
                let message = self.unread_task(name, ty);
                self.diags.warning("W1002", *span, message);
                continue;
            }
            if !name.starts_with(char::is_alphabetic) {
                continue;
            }
            if let Some(place) = params.iter().position(|&param| param == local) {
                let mut message = format!("the parameter `{name}` is never used: write `_` instead");
                if !self.renamed_taken(name, *span) {
                    message += &format!(", or `_{name}` to hold its value until the function ends");
                }
                self.diags.warning("W1003", *span, message);
                if let Some(function) = function {
                    self.unused_parameters.insert(*span, (function, place));
                }
                self.rename_unused(cx, local);
            } else if let TyKind::Handle(Handle::Join, _) = self.types.kind(ty) {
                // `_` would wait for the task at once.
                let message = format!(
                    "`{name}` is never used, so its task is waited for when the block ends: wait for it where it should end, as `{name}.wait()`, or write `_{name}` to wait at the block's end"
                );
                self.diags.warning("W1002", *span, message);
            } else if cx.assigned.contains(&local) {
                // Another name would leave what assigns it without one.
                let message =
                    format!("`{name}` is assigned and never read: read it, or take it out with what assigns it");
                self.diags.warning("W1002", *span, message);
            } else {
                // The name of a field stays, and what it binds goes after it.
                let field = if cx.shorthand.contains_key(&local) { format!("{name}: ") } else { String::new() };
                let mut message = format!("`{name}` is never used: write `{field}_` instead");
                if !self.renamed_taken(name, *span) {
                    message += &format!(", or `{field}_{name}` to hold its value until the block ends");
                }
                self.diags.warning("W1002", *span, message);
                self.rename_unused(cx, local);
            }
        }
    }

    /// Whether the file of `at` has a `_name` already.
    fn renamed_taken(&self, name: &str, at: Span) -> bool {
        self.links.taken(self.sources.file_of(at.start), &format!("_{name}"))
    }

    /// Offers `_name` for a binding that nothing reads nor assigns, unless
    /// something else has the name.
    fn rename_unused(&mut self, cx: &FnCx, local: LocalId) {
        let hir::Local { name, span, .. } = &cx.locals[local.0 as usize];
        if self.renamed_taken(name, *span) {
            return;
        }
        let renamed = format!("_{name}");
        let edit = match cx.shorthand.get(&local) {
            // `ref x` is `x: ref _x`.
            Some(&field) => {
                let mode = self.sources.slice(Span::new(field.start, span.start));
                (field, format!("{name}: {mode}{renamed}"))
            }
            None => (*span, renamed.clone()),
        };
        self.diags.fix(format!("rename it `{renamed}`"), false, vec![edit]);
    }

    /// Takes away the renames of the parameters that some call names, which
    /// is known once all are checked, and says why. It sees the calls of what
    /// is checked: not those of the tests when only the program is, nor those
    /// of another package, so the repair is not a safe one.
    pub(super) fn keep_named_arguments(&mut self) {
        for unused in self.diags.list.iter_mut().filter(|d| d.code == Some("W1003")) {
            let Some(span) = unused.span.filter(|span| {
                self.unused_parameters.get(span).is_some_and(|param| self.named_arguments.contains(param))
            }) else {
                continue;
            };
            let name = self.sources.slice(span);
            unused.message =
                format!("the parameter `{name}` is never used, and a call names it: use it, or take it out of both");
            unused.fixes.clear();
        }
    }

    /// Whether a binding holds a task that may fail: its `Join` or its
    /// `Group`, alone or in a collection, a tuple, an option, a result or a
    /// union.
    fn holds_failing_task(&mut self, ty: Ty) -> bool {
        let tasks = self.types.held(ty, |kind| match kind {
            TyKind::Result(value, error) => vec![*value, *error],
            TyKind::Union(members) => members.clone(),
            TyKind::Handle(..) => Vec::new(),
            kind => Self::dropped_with(kind),
        });
        tasks.into_iter().any(|ty| match *self.types.kind(self.types.repr(ty)) {
            TyKind::Handle(Handle::Join | Handle::Group, result) => self.loses_failure(result),
            _ => false,
        })
    }

    /// W1002 of a binding that holds a task that may fail, by what waits for
    /// it: `_` would wait at once, and `_name` hide the failure.
    fn unread_task(&mut self, name: &str, ty: Ty) -> String {
        let unknown = self.where_result(ty);
        let join = |ty: &Ty| matches!(self.types.kind(*ty), TyKind::Handle(Handle::Join, _));
        let together = match self.types.kind(ty) {
            TyKind::Array(element) => join(element),
            TyKind::Tuple(items) => items.iter().all(join),
            TyKind::Handle(Handle::Group, _) => true,
            _ => false,
        };
        let (tasks, failures) = match join(&ty) {
            true => ("its task is", "its failure"),
            false => ("its tasks are", "their failures"),
        };
        let ways = match (join(&ty), together, unknown.is_empty()) {
            (true, _, true) => format!(
                "wait for it where it should end, as `{name}.wait()?`, or drop the failure on purpose with `_ = {name}.wait()`"
            ),
            (true, _, false) => {
                format!("return `{name}.wait()`, or drop the failure on purpose with `_ = {name}.wait()`")
            }
            (_, true, true) => format!(
                "wait for them where they should end, as `{name}.waitOrCancel()?`, or drop the failures on purpose with `_ = {name}.wait()`"
            ),
            (_, true, false) => {
                format!("return `{name}.wait()`, or drop the failures on purpose with `_ = {name}.wait()`")
            }
            _ => format!(
                "wait for each where it should end, or drop the failures on purpose with `_ = {name}`, which waits there"
            ),
        };
        format!(
            "`{name}` is never used, so {tasks} waited for when the block ends, and nothing reads {failures}{unknown}: {ways}"
        )
    }

    // ---- statements ------------------------------------------------------

    pub(super) fn block(&mut self, cx: &mut FnCx, b: &ast::Block, expected: Option<Ty>) -> hir::Block {
        let wants = std::mem::take(&mut cx.wants);
        let closure = std::mem::take(&mut cx.closure_body);
        let head = std::mem::take(&mut cx.arrow_head);
        // An arrow's body is its block's only expression: a `for` there,
        // whose closure's result nothing states, gives its values (11.8).
        let arrow = std::mem::take(&mut cx.arrow_body);
        if arrow && expected.is_none() && b.tail.as_ref().is_some_and(|t| matches!(t.kind, ast::ExprKind::For(..))) {
            return self.block_with(cx, b, None, Ending::LastFor, false);
        }
        // A block that must give a value: a `for` that ends it is one (13.3).
        let gives = match expected {
            Some(ty) => ty != Ty::UNIT && ty != Ty::NEVER && !self.types.has_error(ty),
            None if closure => cx.array_body,
            None => wants == Wants::Value,
        };
        let ending = if gives { Ending::LastFor } else { Ending::Plain };
        let ends_closure = closure && expected.is_none() && !gives;
        // A `for` alone in it: an arrow gives its values.
        if ends_closure
            && b.tail.is_none()
            && matches!(b.stmts[..], [ast::Stmt { kind: ast::StmtKind::For { .. }, .. }])
        {
            cx.end_arrow = head;
        }
        self.block_with(cx, b, expected, ending, ends_closure)
    }

    /// What a block, `if`, `match`, `select` or `for` checked as `value`
    /// is told its place wants: nothing to any other expression, which
    /// would pass it on to what it holds.
    pub(super) fn passed(value: &ast::Expr, wants: Wants) -> Wants {
        match value.kind {
            ast::ExprKind::Block(_)
            | ast::ExprKind::If { .. }
            | ast::ExprKind::Match { .. }
            | ast::ExprKind::Select(_)
            | ast::ExprKind::For(..) => wants,
            _ => Wants::Nothing,
        }
    }

    /// A block, whose last statement, when it is a `for` and `ending` asks,
    /// gives its value as a `for` used as a value (13.3); `ends_closure`
    /// when it is the body of a closure whose result nothing states.
    fn block_with(
        &mut self,
        cx: &mut FnCx,
        b: &ast::Block,
        expected: Option<Ty>,
        ending: Ending,
        ends_closure: bool,
    ) -> hir::Block {
        let (block, reached) = self.block_parts(cx, b, expected, ending, ends_closure);
        hir::Block { tail: block.tail.filter(|_| reached), ..block }
    }

    /// As `block_with`, with whether its last expression is reached: one that
    /// is not names what the statements before it bind, which are left out,
    /// so it is left out too once its type is read.
    fn block_parts(
        &mut self,
        cx: &mut FnCx,
        b: &ast::Block,
        expected: Option<Ty>,
        ending: Ending,
        ends_closure: bool,
    ) -> (hir::Block, bool) {
        let body = std::mem::take(&mut cx.body);
        cx.scopes.open();
        let withs = cx.withs.len();
        let outer = std::mem::replace(&mut cx.diverged, false);
        let last_for = match (&b.tail, b.stmts.split_last()) {
            (None, Some((ast::Stmt { kind: ast::StmtKind::For { header, body: looped }, span, .. }, before)))
                if ending != Ending::Plain =>
            {
                Some((header, looped, *span, before))
            }
            _ => None,
        };
        // A `for` that ends a closure's body whose result nothing states is a
        // statement, whose body's value at its end is dropped.
        if ends_closure
            && b.tail.is_none()
            && let Some(ast::Stmt { kind: ast::StmtKind::For { body: looped, .. }, .. }) = b.stmts.last()
        {
            cx.end_for = Some(looped.span);
        }
        let stmts = self.statements(cx, last_for.map_or(&b.stmts[..], |(.., before)| before));
        let reached = !cx.diverged;
        // The end of a closure whose result nothing states gives what its
        // `return`s do: those before its last expression, and those in it.
        let stated = |cx: &FnCx| {
            let closure = body && cx.infer_result && cx.parent.is_some();
            (closure && cx.result != Ty::ERROR).then_some(cx.result)
        };
        let expected = expected.or(stated(cx));
        let turn = ending == Ending::Turn;
        // What the place of its last expression asks of it when its type is
        // not known: a value if this block must give one.
        let tail_wants = match (expected, ending) {
            (None, Ending::Plain) => Wants::Maybe,
            (None, _) => Wants::Value,
            _ => Wants::Nothing,
        };
        let tail = match last_for {
            Some((header, looped, span, _)) => {
                if cx.diverged {
                    self.diags.warning("W1006", span, "unreachable expression");
                }
                Some(self.for_value(cx, header, looped, expected, span, true))
            }
            None => b.tail.as_ref().map(|t| {
                if cx.diverged {
                    self.diags.warning("W1006", t.span, "unreachable expression");
                }
                // A turn that gives a value only when a condition holds.
                if turn && let ast::ExprKind::If { condition, then, otherwise: None } = &t.kind {
                    self.turn_given_sometimes(cx, condition, then, t.span);
                    return Self::error_expr(t.span);
                }
                let entries = cx.entry_values.len();
                cx.wants = Self::passed(t, tail_wants);
                let value = self.expr(cx, t, expected);
                self.changed_capture(cx, t.span);
                self.unchanged_entries(cx, entries);
                if expected == Some(Ty::UNIT) {
                    let hint = match (cx.turn_body, &cx.end_arrow) {
                        (Some((span, true)), Some(head)) if span == b.span => {
                            self.arrow_head = head.clone();
                            TurnHint::Arrow
                        }
                        (Some((span, true)), None) if span == b.span => TurnHint::Return,
                        (Some((span, false)), _) if span == b.span => TurnHint::Bind,
                        _ => TurnHint::None,
                    };
                    if self.dropped_value(t, &value, hint) && matches!(hint, TurnHint::Return | TurnHint::Arrow) {
                        cx.end_dropped = true;
                    }
                }
                if turn && value.ty == Ty::UNIT {
                    self.turn_without_value(t.span);
                    return Self::error_expr(t.span);
                }
                value
            }),
        };
        let tail = tail.map(|value| {
            Box::new(match expected.or(stated(cx)) {
                Some(expected) if body => self.returned(cx, value, expected),
                Some(expected) => self.coerce(value, expected),
                None => value,
            })
        });
        // A closure whose body ends with a `for` whose value nothing uses
        // gives nothing more to speak of.
        let dropped = ends_closure && std::mem::take(&mut cx.end_dropped);
        if ends_closure {
            cx.end_for = None;
            cx.end_arrow = None;
        }
        let ty = match &tail {
            None if turn => {
                self.turn_without_value(Span::new(b.span.end - 1, b.span.end));
                Ty::ERROR
            }
            None if dropped => Ty::ERROR,
            _ if cx.diverged => Ty::NEVER,
            Some(tail) => tail.ty,
            None => match expected.filter(|&t| t != Ty::UNIT && t != Ty::ERROR) {
                Some(expected) => {
                    let mut message = match body {
                        true => format!(
                            "this function returns {}, but its body ends without a value: end it with one, or `return` one",
                            self.display(expected)
                        ),
                        false => format!("expected {}, found `Unit`", self.display(expected)),
                    };
                    // `{}` written for an empty collection.
                    let empty = match self.types.kind(expected) {
                        _ if !stmts.is_empty() => None,
                        TyKind::Map(..) => Some("an empty map is `[:]`"),
                        TyKind::Set(_) => Some("an empty set is `Set[]`"),
                        TyKind::Array(_) => Some("an empty array is `[]`"),
                        _ => None,
                    };
                    if let Some(empty) = empty {
                        message.push_str(&format!(": `{{}}` is an empty block; {empty}"));
                    }
                    let end = Span::new(b.span.end - 1, b.span.end);
                    self.diags.error("E1102", end, message);
                    // Reported once, here.
                    Ty::ERROR
                }
                None => Ty::UNIT,
            },
        };
        cx.diverged = outer;
        cx.scopes.close();
        cx.withs.truncate(withs);
        (hir::Block { stmts, tail, ty }, reached)
    }

    /// E1623: the body of a `for` used as a value ends without the value of
    /// its turn.
    fn turn_without_value(&mut self, span: Span) {
        let message = "this `for` is used as a value, the array of what its body ends with on each turn, but its body \
            ends without a value: end it with the turn's value, `continue` on a turn that gives none, or, for a loop \
            run for its effects, write the `for` as a statement of its own";
        self.diags.error("E1623", span, message);
    }

    /// E1623 for a turn that ends with `if condition { value }`: a turn
    /// gives nothing with `continue`, which the message writes.
    fn turn_given_sometimes(&mut self, cx: &mut FnCx, condition: &ast::Expr, then: &ast::Block, span: Span) {
        let checked = self.expr(cx, condition, Some(Ty::BOOL));
        let _ = self.coerce(checked, Ty::BOOL);
        let _ = self.block(cx, then, None);
        let text = |this: &Self, span: Span| this.sources.slice(span).to_string();
        let skip = match &condition.kind {
            ast::ExprKind::Binary(op, left, right) => {
                let flipped = match op {
                    BinOp::Eq => Some("!="),
                    BinOp::Ne => Some("=="),
                    BinOp::Lt => Some(">="),
                    BinOp::Le => Some(">"),
                    BinOp::Gt => Some("<="),
                    BinOp::Ge => Some("<"),
                    _ => None,
                };
                flipped.map(|op| format!("{} {op} {}", text(self, left.span), text(self, right.span)))
            }
            ast::ExprKind::Unary(ast::UnaryOp::Not, inner) => {
                let inner = text(self, inner.span);
                let bare = inner.strip_prefix('(').and_then(|rest| rest.strip_suffix(')'));
                Some(bare.filter(|bare| !bare.contains(['(', ')'])).unwrap_or(&inner).to_string())
            }
            _ => None,
        }
        .unwrap_or_else(|| format!("not ({})", text(self, condition.span)));
        let value = match (&then.tail, then.stmts.is_empty()) {
            (Some(tail), true) => format!(", `{}`", text(self, tail.span)),
            _ => String::new(),
        };
        let message = format!(
            "this turn gives a value only when its condition holds, and a turn gives none with `continue`: write \
             `if {skip} {{ continue }}` before the value{value}"
        );
        self.diags.error("E1623", span, message);
    }

    /// A `for` where a value is wanted (13.3): the array of what its body
    /// ends with on each turn, which `continue` skips and `break` ends.
    /// Where `Unit` is wanted, as an arm of a `match` statement, it is the
    /// statement it is elsewhere; and so is a `for` alone that ends a block,
    /// `ending`, when no `break` ends it, which is `Never` (13.4).
    pub(super) fn for_value(
        &mut self,
        cx: &mut FnCx,
        header: &ast::ForHeader,
        body: &ast::Block,
        expected: Option<Ty>,
        span: Span,
        ending: bool,
    ) -> hir::Expr {
        let wants = std::mem::take(&mut cx.wants);
        let outer = std::mem::replace(&mut cx.diverged, false);
        if expected == Some(Ty::UNIT) || (expected.is_none() && wants == Wants::Maybe) {
            let looped = self.for_loop(cx, header, body, span);
            let ty = if std::mem::replace(&mut cx.diverged, outer) { Ty::NEVER } else { Ty::UNIT };
            let block = hir::Block { stmts: looped.into_iter().collect(), tail: None, ty };
            return Self::mk(hir::ExprKind::Block(block), ty, span);
        }
        let element = expected.and_then(|ty| match *self.types.kind(ty) {
            TyKind::Array(element) => Some(element),
            _ => None,
        });
        let lenient = ending && matches!(header, ast::ForHeader::Infinite);
        cx.collecting.push(Collect { body: body.span, element, array: None, lenient, statement: false });
        let looped = self.for_loop(cx, header, body, span);
        let collected = cx.collecting.pop();
        let diverged = std::mem::replace(&mut cx.diverged, outer);
        if collected.as_ref().is_some_and(|collect| collect.statement) {
            let block = hir::Block { stmts: looped.into_iter().collect(), tail: None, ty: Ty::NEVER };
            return Self::mk(hir::ExprKind::Block(block), Ty::NEVER, span);
        }
        let collected = collected.and_then(|collect| collect.array);
        let (Some(looped), Some((local, array))) = (looped, collected) else { return Self::error_expr(span) };
        let empty = Self::mk(hir::ExprKind::Array(Vec::new()), array, span);
        let gives = Self::mk(hir::ExprKind::Local(local), array, span);
        let ty = if diverged { Ty::NEVER } else { array };
        let block = hir::Block { stmts: vec![hir::Stmt::Let(local, empty), looped], tail: Some(Box::new(gives)), ty };
        Self::mk(hir::ExprKind::Block(block), ty, span)
    }

    /// The body of a `for`. A statement's drops the value it ends with, if
    /// any; a `for` used as a value pushes it to the array the loop gives.
    pub(super) fn turn_body(&mut self, cx: &mut FnCx, body: &ast::Block) -> hir::Block {
        let collecting = cx.collecting.last().filter(|c| c.body == body.span && c.array.is_none());
        let Some((element, lenient)) = collecting.map(|c| (c.element, c.lenient)) else {
            let outer = cx.turn_body.replace((body.span, cx.end_for == Some(body.span)));
            let block = self.block(cx, body, Some(Ty::UNIT));
            cx.turn_body = outer;
            return block;
        };
        let (mut block, reached) = match lenient {
            // Whether it is a value is known once its body is, by a `break`:
            // until then, its body is a statement's.
            true => self.block_parts(cx, body, None, Ending::Plain, false),
            false => self.block_parts(cx, body, element, Ending::Turn, false),
        };
        if lenient && !cx.loops.last().copied().unwrap_or(true) {
            block.stmts.extend(block.tail.take().filter(|_| reached).map(|tail| hir::Stmt::Expr(*tail)));
            if let Some(collect) = cx.collecting.last_mut() {
                collect.statement = true;
            }
            return block;
        }
        if lenient && block.tail.as_ref().is_none_or(|tail| tail.ty == Ty::UNIT) {
            let span = block.tail.as_ref().map_or(Span::new(body.span.end - 1, body.span.end), |tail| tail.span);
            self.turn_without_value(span);
            return block;
        }
        if lenient
            && let Some(element) = element
            && let Some(tail) = block.tail.take()
        {
            block.tail = Some(Box::new(self.coerce(*tail, element)));
        }
        let Some(tail) = block.tail.take() else { return block };
        let element = match element {
            _ if self.types.has_error(tail.ty) => return block,
            Some(element) => element,
            None if tail.ty == Ty::NEVER => {
                self.turn_without_value(tail.span);
                return block;
            }
            None => tail.ty,
        };
        let array = self.types.intern(TyKind::Array(element));
        let local = self.hidden_local(cx, array);
        cx.mutable[local.0 as usize] = true;
        let span = tail.span;
        let place = hir::Place { local, path: Vec::new() };
        let push = match tail.ty {
            Ty::NEVER => *tail,
            _ => Self::mk(hir::ExprKind::Mutate(hir::Mutation::Push, place, vec![*tail]), Ty::UNIT, span),
        };
        if reached {
            block.stmts.push(hir::Stmt::Expr(push));
        }
        if block.ty != Ty::NEVER {
            block.ty = Ty::UNIT;
        }
        if let Some(collect) = cx.collecting.last_mut() {
            collect.array = Some((local, array));
        }
        block
    }

    pub(super) fn statements(&mut self, cx: &mut FnCx, stmts: &[ast::Stmt]) -> Vec<hir::Stmt> {
        let mut out = Vec::new();
        let mut warned = false;
        for stmt in stmts {
            let reachable = !cx.diverged;
            if !reachable && !warned {
                self.diags.warning("W1006", stmt.span, "unreachable statement");
                warned = true;
            }
            let entries = cx.entry_values.len();
            let checked = self.statement(cx, stmt);
            self.changed_capture(cx, stmt.span);
            self.unchanged_entries(cx, entries);
            if let Some(stmt) = checked
                && reachable
            {
                out.push(stmt);
            }
        }
        out
    }

    /// In a `defer` block, the statement that changed a capture, the
    /// block's own copy taken when the `defer` ran (13.7), whose change no
    /// one would see.
    pub(super) fn changed_capture(&mut self, cx: &mut FnCx, span: Span) {
        let Some((name, ty)) = cx.changed_capture.take() else { return };
        let written = self.sources.slice(span);
        let (what, fix) = match written.contains('\n') {
            true => ("this statement".to_string(), "write it".to_string()),
            false => (format!("`{written}`"), format!("write `{written}`")),
        };
        // A handle is shared already: what the block may change is the
        // object it refers to, through its operations.
        let shared = match self.types.kind(ty) {
            TyKind::Handle(..) => format!("change the object `{name}` refers to through its own operations"),
            _ => format!("keep `{name}` in a `sync.Mutex[{}]`", self.types.display(ty)),
        };
        let message = format!(
            "a `defer` block cannot change what it captures: {what} changes `{name}`, the value the block took when the `defer` ran, so the change ends with the block; {fix} where the scope of the `defer` ends instead, or {shared}, which the block shares"
        );
        self.diags.error("E1410", span, message);
    }

    pub(super) fn statement(&mut self, cx: &mut FnCx, stmt: &ast::Stmt) -> Option<hir::Stmt> {
        match &stmt.kind {
            ast::StmtKind::With { path, fields } => {
                let name = Self::path_text(path);
                let Some((ty, context)) = self.context_named(path) else {
                    let message = format!(
                        "`with {name} {{ ... }}` changes a context, but `{name}` is not one: a context is declared `context {name} = {{ field: Type = value }}`, and a record is updated with `value with {{ field: value }}`"
                    );
                    self.diags.error("E1617", stmt.span, message);
                    return None;
                };
                let reference = self.types.handle(Handle::Ref, ty);
                let base = Self::mk(hir::ExprKind::ContextRead(context, reference), ty, stmt.span);
                let value = self.update(cx, base, fields, true, stmt.span);
                let value = Self::mk(hir::ExprKind::TaskOp(hir::TaskOp::RefNew, vec![value]), reference, stmt.span);
                let names = self.record_fields(ty, stmt.span).unwrap_or_default();
                let changed = fields.iter().filter_map(|f| names.iter().position(|(name, _)| *name == f.name.name));
                let fields: Vec<u32> = changed.map(|index| index as u32).collect();
                cx.withs.push((context, fields.clone(), stmt.span));
                Some(hir::Stmt::ContextSet { context, value, fields, span: stmt.span })
            }
            // `with captured` gives back the contexts of a `Contexts`.
            ast::StmtKind::Activate(captured) => {
                let contexts = match self.type_names.get("Contexts") {
                    Some(&TypeName::Nominal(ty)) => ty,
                    _ => return None,
                };
                let value = self.expr(cx, captured, Some(contexts));
                if value.ty != contexts {
                    if !self.types.has_error(value.ty) {
                        let message = format!(
                            "`with` takes a context's fields, as `with Trace {{ span }}`, or contexts that `Contexts.current()` captured, as `with captured`; this is {}",
                            self.display(value.ty)
                        );
                        self.diags.error("E1617", captured.span, message);
                    }
                    return None;
                }
                let Some(&ModuleName::Fn(activate)) = self.names.get("prelude.activateContexts") else { return None };
                let activate =
                    Self::mk(hir::ExprKind::Call(Callee::Fn(activate), Vec::new(), vec![value]), Ty::INT, stmt.span);
                Some(hir::Stmt::ContextsActivate { activate, span: stmt.span })
            }
            ast::StmtKind::Let { mutable, pattern, ty, value } => {
                let declared = ty.as_ref().map(|t| self.resolve_type(t));
                let Some(value) = value else {
                    self.diags.error("E1109", stmt.span, "a binding must be initialized where it is declared");
                    return None;
                };
                if let ast::PatternKind::Wildcard = pattern.kind {
                    self.waited_at_once(value, "let _ =");
                }
                let value = self.expr(cx, value, declared);
                let value = match declared {
                    Some(declared) => self.coerce(value, declared),
                    None => value,
                };
                cx.diverged |= value.ty == Ty::NEVER;
                let ty = declared.unwrap_or(value.ty);
                match &pattern.kind {
                    ast::PatternKind::Wildcard => Some(hir::Stmt::Expr(value)),
                    ast::PatternKind::Binding(name) => {
                        if let Some(read) =
                            self.cell_uses.last_mut().filter(|used| used.read && used.span == value.span)
                        {
                            read.within = name.span;
                            read.statement = stmt.span;
                        }
                        let local = self.declare(cx, name, ty, *mutable);
                        Some(hir::Stmt::Let(local, value))
                    }
                    _ => {
                        let pattern = self.pattern(
                            cx,
                            pattern,
                            ty,
                            PatternContext { in_match: false, mutable: *mutable, loans: Loans::None },
                        );
                        if let Some(missing) = crate::exhaust::refutation(&self.types, ty, &pattern) {
                            let message = format!("this pattern can fail, for example on `{missing}`; use `match`");
                            self.diags.error("E1201", pattern.span, message);
                        }
                        Some(hir::Stmt::Destructure(pattern, value))
                    }
                }
            }
            ast::StmtKind::Assign { target, op, value } => self.assign(cx, target, *op, value, stmt.span),
            // `_ = spawn detached f()` drops a failure on purpose.
            ast::StmtKind::Discard(ast::Expr { kind: ast::ExprKind::Spawn(call, true), span }) => {
                Some(hir::Stmt::Expr(self.spawn_detached(cx, call, *span, true)))
            }
            ast::StmtKind::Discard(value) => {
                self.waited_at_once(value, "_ =");
                let value = self.expr(cx, value, None);
                cx.diverged |= value.ty == Ty::NEVER;
                Some(hir::Stmt::Expr(value))
            }
            ast::StmtKind::Expr(call @ ast::Expr { kind: ast::ExprKind::Spawn(_, false), .. }) => {
                Some(self.spawn_statement(cx, call))
            }
            ast::StmtKind::Expr(value) => {
                // A line that starts with `-` is a value of its own (5.2):
                // a subtraction split before its `-` becomes one.
                if let ast::ExprKind::Unary(ast::UnaryOp::Neg, _) = value.kind {
                    let message = "this line starts with `-`, so it is a negative value of its own that nothing uses, not a subtraction from the line before: to subtract, end that line with `-`";
                    self.diags.warning("W1014", value.span, message);
                }
                // The value of a block, `if` or `match` statement is dropped.
                let expected = matches!(
                    value.kind,
                    ast::ExprKind::Block(_) | ast::ExprKind::If { .. } | ast::ExprKind::Match { .. }
                )
                .then_some(Ty::UNIT);
                let written = value;
                let value = self.expr(cx, written, expected);
                self.dropped_value(written, &value, TurnHint::None);
                // Only a result must be used: it may be a failure the
                // program has to see (11.9).
                if self.loses_failure(value.ty) && !self.said_to_do_nothing(&value) {
                    self.dropped_results(&value);
                    let start = Span::new(value.span.start, value.span.start);
                    let end = Span::new(value.span.end, value.span.end);
                    // A `?` does not follow the `}` that ends a statement.
                    let block = self.sources.slice(value.span).ends_with('}');
                    if matches!(self.types.kind(value.ty), TyKind::Result(..)) && cx.error.is_some() && !block {
                        self.diags.fix("pass the failure on with `?`", false, vec![(end, "?".into())]);
                    }
                    if let Some(name) = self.wait_name(&value).filter(|_| cx.error.is_some()) {
                        let edits = vec![(name, "waitOrCancel".into()), (end, "?".into())];
                        self.diags.fix("pass the first failure on with `waitOrCancel()?`", false, edits);
                    }
                    self.diags.fix("discard it with `_ = ...`", false, vec![(start, "_ = ".into())]);
                }
                cx.diverged |= value.ty == Ty::NEVER;
                Some(hir::Stmt::Expr(value))
            }
            ast::StmtKind::Return(_) | ast::StmtKind::Fail(_) if cx.deferred => {
                let message = "a defer block cannot leave its scope; handle the case inside the block";
                self.diags.error("E1410", stmt.span, message);
                None
            }
            ast::StmtKind::Defer(_) if cx.deferred => {
                self.diags.error("E1410", stmt.span, "a defer block cannot register another `defer`");
                None
            }
            ast::StmtKind::Defer(deferred) => self.defer(cx, deferred, stmt.span),
            ast::StmtKind::Return(_) if cx.setup => {
                let message = "the setup of a suite cannot `return`, or its tests would never run; use `fail` or `testing.skip(reason)`";
                self.diags.error("E1205", stmt.span, message);
                None
            }
            ast::StmtKind::Return(value) => {
                self.note_exit(cx, Span::new(stmt.span.start, stmt.span.start + 6));
                let result = cx.result;
                let value = match value {
                    // A closure without a declared result takes it from its first
                    // `return` that gives a value or nothing: `return panic("...")`
                    // does neither.
                    Some(value) if cx.infer_result && result == Ty::ERROR => {
                        let value = self.expr(cx, value, None);
                        if value.ty != Ty::NEVER {
                            cx.result = value.ty;
                        }
                        Some(value)
                    }
                    // `return err(e)` in a function that fails: its error
                    // leaves by `fail`, as `return` gives its success.
                    Some(ast::Expr { kind: ast::ExprKind::Construct(constructor, error), .. })
                        if *constructor == "err"
                            && cx.error.is_some()
                            && !matches!(self.types.kind(result), TyKind::Result(..)) =>
                    {
                        let written = format!("fail {}", self.sources.slice(error.span));
                        let message = format!(
                            "`return` gives a function's success, also when it can fail; its error leaves with `fail`: \
                             write `{written}`"
                        );
                        self.diags.error("E1304", stmt.span, message);
                        self.diags.fix(format!("write `{written}`"), true, vec![(stmt.span, written)]);
                        self.expr(cx, error, None);
                        None
                    }
                    Some(value) => {
                        let value = self.expr(cx, value, Some(result));
                        if result == Ty::UNIT && ![Ty::UNIT, Ty::NEVER, Ty::ERROR].contains(&value.ty) {
                            let message = format!(
                                "this function has no result, so its `return` takes no value: declare one, as `: {}` after the parameters, or write `return` alone",
                                self.display(value.ty).trim_matches('`')
                            );
                            self.diags.error("E1102", value.span, message);
                        }
                        Some(self.returned(cx, value, result))
                    }
                    None => {
                        if cx.infer_result && result == Ty::ERROR {
                            cx.result = Ty::UNIT;
                        }
                        if result != Ty::UNIT && result != Ty::ERROR {
                            let message =
                                format!("`return` without a value in a function returning {}", self.display(result));
                            self.diags.error("E1102", stmt.span, message);
                        }
                        None
                    }
                };
                cx.diverged = true;
                Some(hir::Stmt::Return(value))
            }
            ast::StmtKind::Fail(value) => {
                let declared = cx.error;
                let bare = match declared {
                    Some(declared) if !cx.infer_error => self.bare_failure(cx, value, declared),
                    _ => None,
                };
                let value = match bare {
                    Some(value) => value,
                    None => self.expr(cx, value, declared),
                };
                // It ends the function, even where it cannot.
                cx.diverged = true;
                let error = self.error_channel(cx, value.ty, stmt.span, "E1302")?;
                self.note_propagation(cx, value.ty, Span::new(stmt.span.start, stmt.span.start + 4), "fail");
                self.note_exit(cx, Span::new(stmt.span.start, stmt.span.start + 4));
                let value = self.coerce(value, error);
                Some(hir::Stmt::Fail(value))
            }
            ast::StmtKind::Break | ast::StmtKind::Continue => {
                let is_break = matches!(stmt.kind, ast::StmtKind::Break);
                let Some(saw_break) = cx.loops.last_mut() else {
                    let keyword = if is_break { "break" } else { "continue" };
                    let message = format!("`{keyword}` outside of a loop");
                    self.diags.error("E1205", stmt.span, message);
                    return None;
                };
                *saw_break |= is_break;
                cx.diverged = true;
                Some(if is_break { hir::Stmt::Break } else { hir::Stmt::Continue })
            }
            ast::StmtKind::For { header, body } => self.for_loop(cx, header, body, stmt.span),
        }
    }

    pub(super) fn assign(
        &mut self,
        cx: &mut FnCx,
        target: &ast::Expr,
        op: Option<BinOp>,
        value: &ast::Expr,
        span: Span,
    ) -> Option<hir::Stmt> {
        if let Some(at) = self.ref_value_target(cx, target) {
            self.diags.error("E1411", at, REF_UNCHANGED);
            return None;
        }
        if let ast::ExprKind::Tuple(targets) = &target.kind {
            return self.multiple_assign(cx, targets, op, value, span);
        }
        if let ast::ExprKind::Slice { base, start, end, step } = &target.kind {
            return self.assign_slice(cx, base, [start, end, step], op, value, span);
        }
        if let ast::ExprKind::Index { base, index } = &target.kind {
            let (local, path, ty) = self.place(cx, base)?;
            if let TyKind::Map(key, entry) = *self.types.kind(ty) {
                if path.is_empty() && cx.params[local.0 as usize] == Some(ast::Mode::Mut) {
                    let name = &cx.locals[local.0 as usize].name;
                    let message = format!(
                        "`{name}[key] = value` can add a key to `{name}`, a `mut` loan that keeps its keys; take it as `var`"
                    );
                    self.diags.error("E1411", span, message);
                }
                // `map[key] = value` inserts or replaces (10.11); a compound
                // form says what a missing key starts from.
                if let Some(op) = op {
                    let (written, key) = (self.sources.slice(base.span), self.sources.slice(index.span));
                    let start = match self.types.kind(entry) {
                        TyKind::Int(_) | TyKind::Byte if matches!(op, BinOp::Mul | BinOp::Div) => Some("1"),
                        TyKind::Float(_) if matches!(op, BinOp::Mul | BinOp::Div) => Some("1.0"),
                        TyKind::Int(_) | TyKind::Byte => Some("0"),
                        TyKind::Float(_) => Some("0.0"),
                        _ => None,
                    };
                    let message = format!(
                        "`{written}[{key}] {}=` needs what a missing key starts from: write `{written}[{key}, default: {}] {}= ...`",
                        op.as_str(),
                        start.unwrap_or("value"),
                        op.as_str()
                    );
                    self.diags.error("E1411", span, message);
                    if let Some(start) = start {
                        let end = Span::new(index.span.end, index.span.end);
                        self.diags.fix(
                            format!("start a missing key at {start}"),
                            false,
                            vec![(end, format!(", default: {start}"))],
                        );
                    }
                    return None;
                }
                let key_value = self.expr(cx, index, Some(key));
                let key_value = self.coerce(key_value, key);
                let new = self.expr(cx, value, Some(entry));
                let new = self.coerce(new, entry);
                let result = self.types.intern(TyKind::Option(entry));
                self.check_lent_write(cx, local, &path, span);
                let place = hir::Place { local, path };
                // The map is resolved before the key and the value (13.8).
                if !self.changes_itself(&place, span) {
                    let _ = self.check_assign_origin(cx, (&place, Reach::Inserted), &key_value, "key")
                        || self.check_assign_origin(cx, (&place, Reach::Inserted), &new, "value");
                }
                let insert = hir::ExprKind::Mutate(hir::Mutation::Put, place, vec![key_value, new]);
                return Some(hir::Stmt::Expr(Self::mk(insert, result, span)));
            }
            let (local, path, ty) = self.index_place(cx, (local, path, ty), index, base.span)?;
            return self.assign_to(cx, (local, path, ty), op, value, span);
        }
        if let ast::ExprKind::Entry { base, key, .. } = &target.kind
            && op.is_none()
        {
            let written = format!("{}[{}]", self.sources.slice(base.span), self.sources.slice(key.span));
            let message = format!(
                "`= value` replaces the entry whatever it held, so it needs no `default:`; write `{written} = ...`"
            );
            self.diags.error("E1411", target.span, message);
            self.diags.fix(format!("write `{written}`"), true, vec![(target.span, written)]);
            return None;
        }
        let place = self.place(cx, target)?;
        self.assign_to(cx, place, op, value, span)
    }

    /// `(a, b) = value` (13.8): the places are resolved left to right, with
    /// their indices evaluated then; the value is evaluated whole into
    /// temporaries; and each place is written, left to right. `_` drops its
    /// component. Swapping values that are not `Copy` works, as writing a
    /// moved binding fills it again.
    pub(super) fn multiple_assign(
        &mut self,
        cx: &mut FnCx,
        targets: &[ast::Expr],
        op: Option<BinOp>,
        value: &ast::Expr,
        span: Span,
    ) -> Option<hir::Stmt> {
        if let Some(op) = op {
            let message = format!("a tuple of places has no `{}=`; assign each place on its own", op.as_str());
            self.diags.error("E1411", span, message);
            return None;
        }
        let mut stmts = Vec::new();
        // Each place, and how it is reached, to find places assigned twice.
        let mut places: Vec<Option<(Target, Vec<PlaceKey>, Span)>> = Vec::new();
        // Each place as written, whose indices tell it apart from what the
        // value changes, as they are held before it.
        let mut written = Vec::new();
        for target in targets {
            if matches!(&target.kind, ast::ExprKind::Path(segments) if segments.len() == 1 && segments[0].name == "_") {
                places.push(None);
                continue;
            }
            if let Some(at) = self.ref_value_target(cx, target) {
                self.diags.error("E1411", at, REF_UNCHANGED);
                return None;
            }
            let (local, path, ty) = match &target.kind {
                ast::ExprKind::Index { base, index } => {
                    let base_place = self.place(cx, base)?;
                    if let TyKind::Map(..) = self.types.kind(base_place.2) {
                        let message =
                            "a map entry cannot be one of several places assigned at once; assign it on its own";
                        self.diags.error("E1411", target.span, message);
                        return None;
                    }
                    self.index_place(cx, base_place, index, base.span)?
                }
                ast::ExprKind::Slice { .. } => {
                    let message = "a slice cannot be one of several places assigned at once; assign it on its own";
                    self.diags.error("E1411", target.span, message);
                    return None;
                }
                _ => self.place(cx, target)?,
            };
            // An entry, the place or one it goes through, would be found or
            // put there only as the place is written, after the value.
            if path.iter().any(|step| matches!(step, hir::PlaceStep::Entry { .. })) {
                let message = match path.last() {
                    Some(hir::PlaceStep::Entry { .. }) => {
                        "a map entry cannot be one of several places assigned at once; assign it on its own"
                    }
                    _ => {
                        "a place inside a map entry cannot be one of several places assigned at once: bind the values with `let (first, second) = ...`, and assign each place on its own"
                    }
                };
                self.diags.error("E1411", target.span, message);
                return None;
            }
            let place = hir::Place { local, path: path.clone() };
            if self.changes_itself(&place, target.span) {
                return None;
            }
            // Nor may an index change what holds a place before it, which is
            // written after every index (13.8).
            for step in &place.path {
                if let hir::PlaceStep::Index(index) = step
                    && written.iter().any(|before| self.check_assign_origin(cx, (before, Reach::Place), index, "index"))
                {
                    return None;
                }
            }
            let keys = path
                .iter()
                .map(|step| match step {
                    hir::PlaceStep::Field(index) => PlaceKey::Field(*index),
                    hir::PlaceStep::Index(index) => match &index.kind {
                        hir::ExprKind::Int(value) => PlaceKey::Constant(*value),
                        hir::ExprKind::Local(local) => PlaceKey::Binding(*local),
                        _ => PlaceKey::Unknown,
                    },
                    hir::PlaceStep::Entry { .. } => PlaceKey::Unknown,
                })
                .collect();
            written.push(place);
            // Indices are evaluated now, before the value.
            let path = path
                .into_iter()
                .map(|step| match step {
                    hir::PlaceStep::Index(index) => {
                        let held = self.hidden_local(cx, Ty::INT);
                        let read = Self::mk(hir::ExprKind::Local(held), Ty::INT, index.span);
                        stmts.push(hir::Stmt::Let(held, index));
                        hir::PlaceStep::Index(read)
                    }
                    step => step,
                })
                .collect();
            places.push(Some(((local, path, ty), keys, target.span)));
        }
        for (index, first) in places.iter().enumerate() {
            let Some(((local, path, _), keys, _)) = first else { continue };
            for second in places[index + 1..].iter().flatten() {
                let ((other, _, _), other_keys, at) = second;
                let same = keys.iter().zip(other_keys).all(|(a, b)| a == b && *a != PlaceKey::Unknown);
                if local == other && same {
                    let place = hir::Place { local: *local, path: path.clone() };
                    let (name, ..) = Self::place_root(cx, &place);
                    let message = format!(
                        "this place overlaps another one assigned in the same statement, inside `{name}`; give each component its own place"
                    );
                    self.diags.error("E1405", *at, message);
                    return None;
                }
            }
        }
        let wanted: Option<Vec<Ty>> = places.iter().map(|p| p.as_ref().map(|((_, _, ty), _, _)| *ty)).collect();
        let expected = wanted.map(|items| self.types.intern(TyKind::Tuple(items)));
        let value = self.expr(cx, value, expected);
        let value = match expected {
            Some(expected) if matches!(self.types.kind(value.ty), TyKind::Tuple(items) if items.len() == targets.len()) => {
                self.coerce(value, expected)
            }
            _ => value,
        };
        let items = match self.types.kind(value.ty).clone() {
            TyKind::Tuple(items) if items.len() == targets.len() => items,
            TyKind::Error => return None,
            _ => {
                let message = format!(
                    "{} places are assigned a value of type {}; the value must be a tuple of {} components",
                    targets.len(),
                    self.display(value.ty),
                    targets.len()
                );
                self.diags.error("E1102", value.span, message);
                return None;
            }
        };
        // Each place is resolved before the value (13.8).
        for place in &written {
            if !place.path.is_empty() && self.check_assign_origin(cx, (place, Reach::Place), &value, "value") {
                break;
            }
        }
        // `let (t0, t1, ...) = value`, then each place from its temporary.
        let mut parts = Vec::new();
        let mut writes = Vec::new();
        for (place, &ty) in places.into_iter().zip(&items) {
            let pattern_span = place.as_ref().map_or(value.span, |(_, _, at)| *at);
            let kind = match place {
                Some(((local, path, place_ty), _, at)) => {
                    let held = self.hidden_local(cx, ty);
                    let read = Self::mk(hir::ExprKind::Local(held), ty, at);
                    let read = self.coerce(read, place_ty);
                    self.check_lent_write(cx, local, &path, at);
                    writes.push(hir::Stmt::Assign { local, path, op: None, value: read, span: at });
                    hir::PatKind::Binding(held)
                }
                None => hir::PatKind::Wildcard,
            };
            parts.push(hir::Pattern { kind, ty, span: pattern_span });
        }
        let pattern = hir::Pattern { kind: hir::PatKind::Fields(parts), ty: value.ty, span: value.span };
        stmts.push(hir::Stmt::Destructure(pattern, value));
        stmts.extend(writes);
        let block = hir::Block { stmts, tail: None, ty: Ty::UNIT };
        Some(hir::Stmt::Expr(Self::mk(hir::ExprKind::Block(block), Ty::UNIT, span)))
    }

    /// `place op= value` once the target is resolved.
    pub(super) fn assign_to(
        &mut self,
        cx: &mut FnCx,
        place: (LocalId, Vec<hir::PlaceStep>, Ty),
        op: Option<BinOp>,
        value: &ast::Expr,
        span: Span,
    ) -> Option<hir::Stmt> {
        let (local, path, ty) = place;
        self.check_lent_write(cx, local, &path, span);
        let target = hir::Place { local, path: path.clone() };
        let changes_itself = self.changes_itself(&target, span);
        // Replacing the root of a `mut` loan must keep its extent (16.3).
        if op.is_none()
            && path.is_empty()
            && cx.params[local.0 as usize] == Some(ast::Mode::Mut)
            && !self.fixed_extent(ty)
        {
            let name = &cx.locals[local.0 as usize].name;
            let message = format!(
                "assigning `{name}` may change its extent, but it is a `mut` loan; take it as `var`, or assign elements or a slice such as `{name}[:] = replacement`"
            );
            self.diags.error("E1411", span, message);
        }
        let value = match op {
            Some(BinOp::Shl | BinOp::Shr) => {
                if self.types.as_int(ty).is_none() && ty != Ty::ERROR && !self.bound_by(ty, self.integer) {
                    let message =
                        format!("`{}=` requires an integer target, found {}", op.unwrap().as_str(), self.display(ty));
                    self.diags.error("E1102", span, message);
                }
                let value = self.expr(cx, value, None);
                self.require_int(&value);
                value
            }
            // `place = Trait.method(place, value)` on a type that takes the
            // operator by a trait (18.10).
            Some(op @ (BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div))
                if let Some((trait_id, index)) = self.operator_trait(op, ty) =>
            {
                let value = self.expr(cx, value, Some(ty));
                let value = self.coerce(value, ty);
                if !changes_itself {
                    self.check_compound_target(cx, (&target, None), op, &value);
                }
                // The indices and keys of the place, read and then written,
                // each once (17.10).
                let (mut stmts, path) = self.held_steps(cx, path);
                let read = self.place_read(cx, &hir::Place { local, path: path.clone() }, span);
                let call = hir::ExprKind::Call(Callee::Trait(trait_id, index), vec![ty], vec![read, value]);
                let value = Self::mk(call, ty, span);
                cx.diverged |= value.ty == Ty::NEVER;
                let assign = hir::Stmt::Assign { local, path, op: None, value, span };
                if stmts.is_empty() {
                    return Some(assign);
                }
                stmts.push(assign);
                let block = hir::Block { stmts, tail: None, ty: Ty::UNIT };
                return Some(hir::Stmt::Expr(Self::mk(hir::ExprKind::Block(block), Ty::UNIT, span)));
            }
            Some(op @ (BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem)) => {
                self.compound_value(cx, op, ty, value, span)
            }
            Some(op) => {
                let bitwise = matches!(self.types.kind(ty), TyKind::Int(_) | TyKind::Byte | TyKind::Error)
                    || self.bound_by(ty, self.integer);
                if !bitwise {
                    let message = format!("`{}=` cannot be applied to {}", op.as_str(), self.display(ty));
                    self.diags.error("E1102", span, message);
                }
                let value = self.expr(cx, value, Some(ty));
                self.coerce(value, ty)
            }
            None => {
                let value = self.expr(cx, value, Some(ty));
                self.coerce(value, ty)
            }
        };
        match op {
            Some(op) if !changes_itself => self.check_compound_target(cx, (&target, None), op, &value),
            None if !changes_itself && !target.path.is_empty() => {
                self.check_assign_origin(cx, (&target, Reach::Place), &value, "value");
            }
            _ => {}
        }
        cx.diverged |= value.ty == Ty::NEVER;
        Some(hir::Stmt::Assign { local, path, op, value, span })
    }

    /// Where an assignment target reaches into the value of a `Ref`, which
    /// never changes (16.10).
    pub(super) fn ref_value_target(&self, cx: &FnCx, target: &ast::Expr) -> Option<Span> {
        match &target.kind {
            ast::ExprKind::Path(segments) => {
                let mut ty = match self.lookup(cx, &segments[0].name) {
                    Some(local) => cx.locals[local.0 as usize].ty,
                    None => self.captured_type(cx, &segments[0].name)?,
                };
                for segment in &segments[1..] {
                    if let TyKind::Handle(Handle::Ref, _) = self.types.kind(ty) {
                        return (segment.name == "value").then_some(segment.span);
                    }
                    ty = self.field_type(ty, &segment.name)?;
                }
                None
            }
            ast::ExprKind::Field(base, name) => {
                if name.name == "value"
                    && let Some(ty) = self.target_type(cx, base)
                    && let TyKind::Handle(Handle::Ref, _) = self.types.kind(ty)
                {
                    return Some(name.span);
                }
                self.ref_value_target(cx, base)
            }
            ast::ExprKind::Index { base, .. }
            | ast::ExprKind::Slice { base, .. }
            | ast::ExprKind::TupleSlot(base, _) => self.ref_value_target(cx, base),
            _ => None,
        }
    }

    /// The type of the binding a closure captures by that name, without
    /// capturing it.
    fn captured_type(&self, cx: &FnCx, name: &str) -> Option<Ty> {
        if let Some(capture) = cx.captures.iter().find(|c| c.name == name) {
            return Some(capture.ty);
        }
        let parent = cx.parent.as_deref()?;
        match self.lookup(parent, name) {
            Some(local) => Some(parent.locals[local.0 as usize].ty),
            None => self.captured_type(parent, name),
        }
    }

    /// The type of an assignment target, without reporting anything.
    pub(super) fn target_type(&self, cx: &FnCx, target: &ast::Expr) -> Option<Ty> {
        let ty = match &target.kind {
            ast::ExprKind::Path(segments) => {
                let mut ty = match self.lookup(cx, &segments[0].name) {
                    Some(local) => cx.locals[local.0 as usize].ty,
                    None => self.captured_type(cx, &segments[0].name)?,
                };
                for segment in &segments[1..] {
                    ty = self.field_type(ty, &segment.name)?;
                }
                return Some(ty);
            }
            ast::ExprKind::Field(base, name) => return self.field_type(self.target_type(cx, base)?, &name.name),
            ast::ExprKind::TupleSlot(base, slot) => match self.types.kind(self.target_type(cx, base)?) {
                TyKind::Tuple(items) => return items.get(*slot as usize).copied(),
                _ => return None,
            },
            ast::ExprKind::Index { base, .. } => self.target_type(cx, base)?,
            _ => return None,
        };
        match self.types.kind(self.types.repr(ty)) {
            TyKind::Array(element) | TyKind::Deque(element) => Some(*element),
            TyKind::Map(_, value) => Some(*value),
            _ => None,
        }
    }

    /// The type of a field, of `value` of a newtype or a `Ref`.
    pub(super) fn field_type(&self, ty: Ty, name: &str) -> Option<Ty> {
        match self.types.kind(ty) {
            TyKind::Handle(Handle::Ref, value) if name == "value" => Some(*value),
            TyKind::Adt(id) => match &self.types.adt(*id).kind {
                AdtKind::Record(fields) => fields.iter().find(|f| f.name == name).map(|f| f.ty),
                AdtKind::Newtype(inner) if name == "value" => Some(*inner),
                _ => None,
            },
            _ => None,
        }
    }

    /// Resolves an assignment target to a `var` binding and a field path.
    pub(super) fn place(&mut self, cx: &mut FnCx, target: &ast::Expr) -> Option<(LocalId, Vec<hir::PlaceStep>, Ty)> {
        let (base, field) = match &target.kind {
            ast::ExprKind::Path(segments) => {
                let root = &segments[0];
                // For an editor, the binding written is a reference too.
                self.index_local(cx, root);
                if self.lookup(cx, &root.name).is_none()
                    && let Some(captured) = self.capture(cx, &root.name, root.span)
                {
                    // Assigning a capture changes the closure's own copy (11.8),
                    // which a `defer` block cannot (13.7).
                    let index = match captured.kind {
                        hir::ExprKind::Field(_, index) => index,
                        // A `defer` block reads a `ref` parameter of its
                        // function as the loan it is (13.7).
                        hir::ExprKind::Local(_) => {
                            let message = format!(
                                "cannot assign to `{0}`: it is a `ref` loan, which a `defer` block reads as it is; take it as `{0}: mut {1}` and change it where the scope of the `defer` ends",
                                root.name,
                                self.types.display(captured.ty)
                            );
                            self.diags.error("E1411", root.span, message);
                            return None;
                        }
                        // A capture already refused, as a loan in a closure
                        // (16.5), which said why.
                        _ => return None,
                    };
                    if !cx.cleanup && !cx.captures[index as usize].mutable {
                        let message = format!(
                            "cannot assign to `{0}`: it is not declared with `var`; declare it as `var {0}`",
                            root.name
                        );
                        self.diags.error("E1411", root.span, message);
                    }
                    cx.mutates = true;
                    let mut ty = captured.ty;
                    let mut path = vec![hir::PlaceStep::Field(index)];
                    for segment in &segments[1..] {
                        let (index, field_ty) = self.field_of(ty, FieldRef::Name(&segment.name), segment.span)?;
                        path.extend(index.map(hir::PlaceStep::Field));
                        ty = field_ty;
                    }
                    if cx.cleanup {
                        cx.changed_capture.get_or_insert_with(|| (root.name.clone(), captured.ty));
                    }
                    return Some((cx.env.unwrap(), path, ty));
                }
                let Some(local) = self.lookup(cx, &root.name) else {
                    let known = self.names.contains_key(&root.name);
                    let (code, message) = if known {
                        ("E1411", format!("`{}` is not a mutable binding", root.name))
                    } else if segments.len() == 1 {
                        // `x = 5` declaring it, as Python does.
                        let name = &root.name;
                        let message = format!(
                            "unknown name `{name}`: a new binding is `let {name} = value`, or `var {name} = value` for one that changes"
                        );
                        ("E1001", message)
                    } else {
                        ("E1001", format!("unknown name `{}`", root.name))
                    };
                    self.diags.error(code, root.span, message);
                    return None;
                };
                cx.assigned.insert(local);
                // Writing a loan is what it is for.
                if matches!(cx.params[local.0 as usize], Some(ast::Mode::Mut | ast::Mode::Var)) {
                    cx.reads.insert(local);
                }
                if !cx.mutable[local.0 as usize] {
                    let ty = self.types.display(cx.locals[local.0 as usize].ty);
                    let message = match cx.params[local.0 as usize] {
                        Some(ast::Mode::Ref) if cx.locals[local.0 as usize].lent => format!(
                            "cannot assign to `{0}`: it is a `ref` binding that only observes its part; borrow it with `mut {0}` in a `for` header",
                            root.name
                        ),
                        Some(ast::Mode::Ref) if root.name == "self" => {
                            "cannot assign to `self`: it is a shared loan; take it as `mut self` to change the caller's value".to_string()
                        }
                        Some(ast::Mode::Ref) => format!(
                            "cannot assign to `{0}`: it is a `ref` loan; take it as `{0}: mut {ty}` to change the caller's value",
                            root.name
                        ),
                        Some(_) => format!(
                            "cannot assign to `{0}`: parameters are immutable; take it as `{0}: mut {ty}` to change the caller's value, or copy it into a `var`",
                            root.name
                        ),
                        None => format!(
                            "cannot assign to `{0}`: it is not declared with `var`; declare it as `var {0}`",
                            root.name
                        ),
                    };
                    self.diags.error("E1411", root.span, message);
                }
                let mut ty = cx.locals[local.0 as usize].ty;
                let mut path = Vec::new();
                for segment in &segments[1..] {
                    let (index, field_ty) = self.field_of(ty, FieldRef::Name(&segment.name), segment.span)?;
                    path.extend(index.map(hir::PlaceStep::Field));
                    ty = field_ty;
                }
                return Some((local, path, ty));
            }
            ast::ExprKind::Index { base, index } => {
                let (local, path, ty) = self.place(cx, base)?;
                return self.index_place(cx, (local, path, ty), index, base.span);
            }
            // The entry of `key`, put there with `default` first when the
            // map has none (10.11): it inserts, as `map[key] = value` does.
            ast::ExprKind::Entry { base, key, default } => {
                let (local, mut path, ty) = self.place(cx, base)?;
                let TyKind::Map(key_ty, value_ty) = *self.types.kind(ty) else {
                    let message =
                        format!("`[key, default: value]` is the entry of a map, and {} is not one", self.display(ty));
                    self.diags.error("E1102", base.span, message);
                    return None;
                };
                if path.is_empty() && cx.params[local.0 as usize] == Some(ast::Mode::Mut) {
                    let name = &cx.locals[local.0 as usize].name;
                    let message = format!(
                        "`{name}[key, default: value]` can add a key to `{name}`, a `mut` loan that keeps its keys; take it as `var`"
                    );
                    self.diags.error("E1411", target.span, message);
                }
                let key = self.expr(cx, key, Some(key_ty));
                let key = self.coerce(key, key_ty);
                let default = self.expr(cx, default, Some(value_ty));
                let default = self.coerce(default, value_ty);
                // What lowering reaches it through: the entry, and the value
                // an insertion replaces.
                self.types.intern(TyKind::Tuple(vec![key_ty, value_ty]));
                self.types.intern(TyKind::Option(value_ty));
                path.push(hir::PlaceStep::Entry { key: Box::new(key), default: Box::new(default) });
                return Some((local, path, value_ty));
            }
            ast::ExprKind::Field(base, name) => (base, (FieldRef::Name(&name.name), name.span)),
            ast::ExprKind::TupleSlot(base, slot) => (base, (FieldRef::Slot(*slot), target.span)),
            _ => {
                self.diags.error("E1411", target.span, "this expression cannot be assigned to");
                return None;
            }
        };
        let (local, mut path, ty) = self.place(cx, base)?;
        let (index, field_ty) = self.field_of(ty, field.0, field.1)?;
        path.extend(index.map(hir::PlaceStep::Field));
        Some((local, path, field_ty))
    }

    /// An exclusive loan of a call must not overlap its other loans (16.3,
    /// 16.4): a provable overlap is `E1403`; indices and regions known only
    /// at run time are checked then (`P0004`) between exclusive loans.
    /// `args` tells how the call takes each argument.
    pub(super) fn check_loan_overlap<'e>(
        &mut self,
        cx: &FnCx,
        args: impl Iterator<Item = (&'e hir::Expr, Passed)>,
        span: Span,
    ) {
        // A projected loan fixes the place now (16.3). A nested call in
        // a later argument could invalidate even a checked map position.
        // Leave the outer loans themselves to the pairwise checks below.
        // A shared region is a view of its array while it lives (16.4), so
        // it is reserved as they are, whether or not the call lends the
        // array exclusively too. A region keeps its bounds: a later write
        // to an element it leaves out changes nothing it lends.
        let mut reserved: Vec<(hir::Place, Option<&Bounds>)> = Vec::new();
        let args: Vec<_> = args.collect();
        for &(arg, passed) in &args {
            if let hir::ExprKind::Loan(place) | hir::ExprKind::Region(place, _) = &arg.kind
                && self.changes_itself(place, arg.span)
            {
                return;
            }
            if !reserved.is_empty() {
                let mut conflict = false;
                let mut write = |root, path: &[hir::PlaceStep]| conflict |= overlaps_reserved(&reserved, root, path);
                match &arg.kind {
                    hir::ExprKind::Loan(place) => hir::written_path(&place.path, &mut write),
                    hir::ExprKind::Region(place, bounds) => {
                        hir::written_path(&place.path, &mut write);
                        for bound in bounds.iter().flatten() {
                            hir::written(bound, &mut write);
                        }
                    }
                    _ => hir::written(arg, &mut write),
                }
                if conflict {
                    let what = match arg.kind {
                        hir::ExprKind::Loan(_) | hir::ExprKind::Region(..) => "resolving another loan",
                        _ => "a later argument",
                    };
                    let message = format!("{what} changes a reserved place; evaluate it before lending the place");
                    self.diags.error("E1403", arg.span, message);
                    return;
                }
            }
            // A region's bounds run after its steps: one that changes the
            // array they reached, or what holds it, is refused. One that
            // changes an element of it moves nothing.
            let region = match &arg.kind {
                hir::ExprKind::Region(place, bounds) => Some((place.clone(), bounds)),
                hir::ExprKind::Slice(base, bounds) if passed == Passed::Lent => {
                    hir::Place::of((**base).clone()).map(|p| (p, bounds))
                }
                _ => None,
            };
            if let Some((place, bounds)) = region {
                let mut changed = None;
                for bound in bounds.iter().flatten() {
                    hir::written(bound, &mut |root, path| {
                        if changed.is_none()
                            && path.len() <= place.path.len()
                            && overlaps_reserved(&[(place.clone(), None)], root, path)
                        {
                            changed = Some(hir::Place { local: root, path: path.to_vec() });
                        }
                    });
                }
                if let Some(changed) = changed {
                    let name = self.place_name(cx, &changed);
                    let reached = reached(&changed, &place, "its array");
                    let message = format!(
                        "a bound of this region changes `{name}`, {reached}; evaluate the bound into a binding first"
                    );
                    self.diags.error("E1403", arg.span, message);
                    return;
                }
            }
            match &arg.kind {
                hir::ExprKind::Loan(place) => reserved.push((place.clone(), None)),
                hir::ExprKind::Region(place, bounds) => reserved.push((place.clone(), Some(bounds))),
                hir::ExprKind::Slice(base, bounds) if passed == Passed::Lent => {
                    if let Some(place) = hir::Place::of((**base).clone()) {
                        reserved.push((place, Some(bounds)));
                    }
                }
                _ => {}
            }
        }
        // Each loan, whether it lends a region of its place, and whether it
        // is exclusive.
        let loans: Vec<(hir::Place, bool, bool, Option<&Bounds>)> = args
            .into_iter()
            .filter_map(|(a, passed)| match &a.kind {
                hir::ExprKind::Loan(place) => Some((place.clone(), false, true, None)),
                hir::ExprKind::Region(place, bounds) => Some((place.clone(), true, true, Some(bounds))),
                _ if passed == Passed::Given => None,
                hir::ExprKind::Slice(base, bounds) => {
                    Some((hir::Place::of((**base).clone())?, true, false, Some(bounds)))
                }
                _ => Some((hir::Place::of(a.clone())?, false, false, None)),
            })
            .collect();
        for (index, (first, first_region, first_exclusive, first_bounds)) in loans.iter().enumerate() {
            for (second, second_region, second_exclusive, second_bounds) in &loans[index + 1..] {
                let (first_region, second_region) = (*first_region, *second_region);
                if first.local != second.local || !first_exclusive && !second_exclusive {
                    continue;
                }
                // The first step where the places part, if any, tells them
                // apart: different fields, or indices that are checked when
                // the call runs unless they are the same constant.
                let parted = first.path.iter().zip(&second.path).find_map(|steps| match steps {
                    (hir::PlaceStep::Field(x), hir::PlaceStep::Field(y)) => (x != y).then_some(false),
                    (hir::PlaceStep::Index(x), hir::PlaceStep::Index(y)) => match (&x.kind, &y.kind) {
                        (hir::ExprKind::Int(i), hir::ExprKind::Int(j)) if i == j => None,
                        _ => Some(false),
                    },
                    _ => None,
                });
                // Otherwise one place holds the other, which only a region
                // may leave disjoint, decided when the call runs.
                let overlap = parted.unwrap_or(match first.path.len().cmp(&second.path.len()) {
                    std::cmp::Ordering::Equal if first_region && second_region => {
                        first_bounds.zip(*second_bounds).is_some_and(|(a, b)| regions_overlap(a, b))
                    }
                    std::cmp::Ordering::Equal => true,
                    std::cmp::Ordering::Less => !first_region,
                    std::cmp::Ordering::Greater => !second_region,
                });
                if overlap {
                    let message = if *first_exclusive && *second_exclusive {
                        "two exclusive loans of one call overlap; lend disjoint parts, or one at a time"
                    } else {
                        "a `ref` loan overlaps an exclusive loan of the same call; copy the value it observes into a binding first"
                    };
                    self.diags.error("E1403", span, message);
                    return;
                }
            }
        }
    }

    /// `E1403` when an index or key of a place changes the collection it is
    /// of, as in `items[grow(var items)] = 1`, or what an earlier step of it
    /// resolved, as `m[1, default: [:]][replace(var m), default: 0]` does to
    /// the entry of `1` (5.12, 16.3): the place is resolved left to right.
    fn changes_itself(&mut self, place: &hir::Place, span: Span) -> bool {
        let conflict = (0..place.path.len()).find_map(|at| {
            let resolved = [(hir::Place { local: place.local, path: place.path[..at].to_vec() }, None)];
            // The change that says most: of what they reached before one of a
            // part of it, and one that is sure before one that may be.
            let mut conflict = None;
            hir::written_path(&place.path[at..=at], &mut |root, path| {
                if overlaps_reserved(&resolved, root, path) {
                    let changed = hir::Place { local: root, path: path.to_vec() };
                    let said = (path.len() > at, !same_steps(&changed, &resolved[0].0));
                    conflict = Some(conflict.map_or(said, |before| said.min(before)));
                }
            });
            conflict
        });
        if let Some((inside, unsure)) = conflict {
            let changes = if unsure { "may change" } else { "changes" };
            let what = if inside { "a part of what" } else { "what" };
            let message = format!(
                "an index or key of this place {changes} {what} the steps before it reached; evaluate it into a binding first"
            );
            self.diags.error("E1403", span, message);
        }
        conflict.is_some()
    }

    /// `E1403` when an operand of `place = value` changes an origin of the
    /// place it writes (13.8): the place is resolved before the operand and
    /// written after it, and its location depends on each aggregate its
    /// steps go through, which `p.x = reset(var p)` and
    /// `m[1, default: q].x = wipe(var m)` change. The place itself may
    /// change, as it is overwritten without being read; the map that an
    /// insertion goes into is an origin of the entry, which it reaches
    /// after the operand, and an array is an origin of its slice.
    fn check_assign_origin(
        &mut self,
        cx: &FnCx,
        (place, reach): (&hir::Place, Reach),
        operand: &hir::Expr,
        what: &str,
    ) -> bool {
        let limit = place.path.len() + usize::from(!matches!(reach, Reach::Place));
        let mut origin = None;
        hir::written(operand, &mut |root, path| {
            if origin.is_none() && path.len() < limit && overlaps_reserved(&[(place.clone(), None)], root, path) {
                origin = Some(hir::Place { local: root, path: path.to_vec() });
            }
        });
        let Some(origin) = origin else { return false };
        let name = self.place_name(cx, &origin);
        let what_for = match reach {
            Reach::Place => "the place this `=` writes".to_string(),
            Reach::Inserted => "the map this `=` inserts into".to_string(),
            Reach::Slice(op) => format!("the array this `{}=` writes a slice of", op.map_or("", BinOp::as_str)),
        };
        let reached = reached(&origin, place, &what_for);
        let message = format!(
            "the {what} changes `{name}`, {reached}, reached before the {what}; write `let {what} = {}` before it, and use `{what}`",
            self.sources.slice(operand.span)
        );
        self.diags.error("E1403", operand.span, message);
        true
    }

    /// `E1403` when the value of `place op= value` changes the place, which
    /// the operator reaches before the value and writes after it (13.8), as
    /// `m[1, default: 0] += wipe(var m)` does to the entry it resolved. A
    /// whole binding's location does not depend on its value: the operator
    /// reads it before the value (5.12), so `n += bump(var n)` adds to the
    /// `n` it read, and so is a binding a closure captures, a field of the
    /// closure's environment. A slice, with its bounds, is part of its
    /// array.
    fn check_compound_target(
        &mut self,
        cx: &FnCx,
        (place, bounds): (&hir::Place, Option<&Bounds>),
        op: BinOp,
        value: &hir::Expr,
    ) {
        let whole = place.path.is_empty() || Some(place.local) == cx.env && place.path.len() == 1;
        if whole && bounds.is_none() {
            return;
        }
        let mut changed = None;
        hir::written(value, &mut |root, path| {
            if changed.is_none() && overlaps_reserved(&[(place.clone(), bounds)], root, path) {
                changed = Some(hir::Place { local: root, path: path.to_vec() });
            }
        });
        let Some(changed) = changed else { return };
        let whole =
            hir::Place { local: changed.local, path: changed.path.iter().take(place.path.len()).cloned().collect() };
        let changes = match (changed.path.len() > place.path.len(), bounds) {
            (true, Some(_)) => {
                let is = if same_steps(&changed, place) { "is" } else { "may be" };
                format!("a part of `{}`, whose slice {is} the place", self.place_name(cx, &whole))
            }
            (true, None) if same_steps(&changed, place) => "a part of the place".to_string(),
            (true, None) => format!("a part of `{}`, which may be the place", self.place_name(cx, &whole)),
            (false, _) => format!("`{}`, {}", self.place_name(cx, &changed), reached(&changed, place, "the place")),
        };
        let message = format!(
            "the value changes {changes} this `{}=` reaches before the value and writes after it; write `let value = {}` before it, and use `value`",
            op.as_str(),
            self.sources.slice(value.span)
        );
        self.diags.error("E1403", value.span, message);
    }

    /// The element `base[index]` of the array or deque place `base`.
    pub(super) fn index_place(
        &mut self,
        cx: &mut FnCx,
        base: (LocalId, Vec<hir::PlaceStep>, Ty),
        index: &ast::Expr,
        base_span: Span,
    ) -> Option<(LocalId, Vec<hir::PlaceStep>, Ty)> {
        let (local, mut path, ty) = base;
        let (TyKind::Array(element) | TyKind::Deque(element) | TyKind::CArray(element, _)) = *self.types.kind(ty)
        else {
            let message = if ty == Ty::STRING {
                "a `String` is immutable: build a new one, for example with interpolation".to_string()
            } else {
                format!("{} cannot be indexed", self.display(ty))
            };
            self.diags.error("E1102", base_span, message);
            return None;
        };
        let index = self.expr(cx, index, Some(Ty::INT));
        path.push(hir::PlaceStep::Index(self.coerce(index, Ty::INT)));
        Some((local, path, element))
    }

    /// Whether every value of `ty` has the same structural extent, so a
    /// `mut` loan may replace it whole (16.3).
    pub(super) fn fixed_extent(&self, ty: Ty) -> bool {
        !matches!(
            self.types.kind(self.types.repr(ty)),
            TyKind::Array(_)
                | TyKind::Deque(_)
                | TyKind::Map(..)
                | TyKind::Set(_)
                | TyKind::Param(_)
                | TyKind::Opaque(..)
        )
    }

    /// The value of `target op= value` for an arithmetic operator; the result
    /// of `target op value` must keep the target's type.
    pub(super) fn compound_value(
        &mut self,
        cx: &mut FnCx,
        op: BinOp,
        target: Ty,
        value: &ast::Expr,
        span: Span,
    ) -> hir::Expr {
        let expected = self.arithmetic_expected(value, target).or(Some(target));
        let value = self.expr(cx, value, expected);
        if self.tensor_of(target).is_some() {
            let message = format!(
                "`{0}=` does not change a tensor in place: write `target = target {0} value`, which makes another",
                op.as_str()
            );
            self.diags.error("E1102", span, message);
            return value;
        }
        let value = if self.number_leaf(target).1 == 0 && self.number_leaf(value.ty).1 == 0 {
            self.coerce(value, target)
        } else {
            value
        };
        let result = self.arithmetic(op, target, value.ty, span);
        if result != target && result != Ty::ERROR && target != Ty::ERROR {
            let message = format!(
                "`{0}=` would change the target from {1} to {2}; bind the result instead: `let result = target {0} value`",
                op.as_str(),
                self.display(target),
                self.display(result),
            );
            self.diags.error("E1102", span, message);
        }
        value
    }

    /// `values[start:end:step] = value` and its compound forms (10.5).
    pub(super) fn assign_slice(
        &mut self,
        cx: &mut FnCx,
        base: &ast::Expr,
        bounds: [&Option<Box<ast::Expr>>; 3],
        op: Option<BinOp>,
        value: &ast::Expr,
        span: Span,
    ) -> Option<hir::Stmt> {
        let (local, path, ty) = self.place(cx, base)?;
        self.check_lent_write(cx, local, &path, span);
        if !matches!(self.types.kind(ty), TyKind::Array(_)) {
            let message = if ty == Ty::STRING {
                "a `String` is immutable: build a new one, for example with interpolation".to_string()
            } else {
                format!("{} cannot be sliced", self.display(ty))
            };
            self.diags.error("E1102", base.span, message);
            return None;
        }
        let bounds = bounds.map(|bound| {
            bound.as_ref().map(|b| {
                let value = self.expr(cx, b, Some(Ty::INT));
                self.coerce(value, Ty::INT)
            })
        });
        let value = match op {
            None => {
                let value = self.expr(cx, value, Some(ty));
                self.coerce(value, ty)
            }
            Some(op @ (BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem)) => {
                self.compound_value(cx, op, ty, value, span)
            }
            Some(op) => {
                let message = format!("`{}=` cannot be applied to a slice", op.as_str());
                self.diags.error("E1102", span, message);
                return None;
            }
        };
        // A slice is part of its array, which the place's steps reach before
        // the bounds and the value run, and which the statement writes after
        // them (13.8).
        let place = hir::Place { local, path: path.clone() };
        if !self.changes_itself(&place, span) {
            let operands = bounds.iter().flatten().map(|bound| (bound, "bound")).chain([(&value, "value")]);
            let changed = operands
                .into_iter()
                .any(|(operand, what)| self.check_assign_origin(cx, (&place, Reach::Slice(op)), operand, what));
            if let Some(op) = op
                && !changed
            {
                let reserved: Bounds = bounds.clone().map(|bound| bound.map(Box::new));
                self.check_compound_target(cx, (&place, Some(&reserved)), op, &value);
            }
        }
        Some(hir::Stmt::AssignSlice { local, path, bounds, op, value, span })
    }

    /// The position and type of a field. The position is `None` for a
    /// newtype's `.value`, which shares the newtype's representation.
    pub(super) fn field_of(&mut self, ty: Ty, field: FieldRef, span: Span) -> Option<(Option<u32>, Ty)> {
        if let (FieldRef::Name(name), Some(hidden)) = (field, self.hidden_fields(ty))
            && let Some(index) = self.types.components(ty).and(self.field_index(ty, name))
            && hidden[index]
        {
            let message = format!("field `{name}` of {} is private to its module", self.display(ty));
            self.diags.error("E1501", span, message);
        }
        if let FieldRef::Name(name) = field {
            self.index_field(ty, name, span);
        }
        let found = match (self.types.kind(ty), field) {
            (TyKind::Error, _) => return None,
            (TyKind::Tuple(items), FieldRef::Slot(slot)) => items.get(slot as usize).map(|&t| (Some(slot), t)),
            (TyKind::Adt(id), FieldRef::Name(name)) => match &self.types.adt(*id).kind {
                AdtKind::Record(fields) => {
                    fields.iter().position(|f| f.name == name).map(|i| (Some(i as u32), fields[i].ty))
                }
                AdtKind::Newtype(inner) => (name == "value").then_some((None, *inner)),
                AdtKind::Enum(_) => None,
            },
            _ => None,
        };
        if found.is_none() {
            let what = match field {
                FieldRef::Name(name) => format!("field `{name}`"),
                FieldRef::Slot(slot) => format!("element {slot}"),
            };
            let mut message = format!("{} has no {what}", self.display(ty));
            if let FieldRef::Name(name) = field {
                let fields: Vec<String> = match self.types.kind(ty) {
                    TyKind::Adt(id) => match &self.types.adt(*id).kind {
                        AdtKind::Record(fields) => fields.iter().map(|f| f.name.clone()).collect(),
                        _ => Vec::new(),
                    },
                    _ => Vec::new(),
                };
                // `values.length`: a method read as a field, or as other
                // languages name it.
                let intrinsic = ["length", "isEmpty", "byteLength", "keys", "values", "entries", "chars", "bytes"];
                let mut letters = name.chars();
                let lower: String = letters.next().into_iter().flat_map(char::to_lowercase).chain(letters).collect();
                let key = (self.owner_key(ty), name.to_string());
                let lowered = (self.owner_key(ty), lower.clone());
                if matches!(name, "Count" | "count" | "Length" | "Size" | "size" | "len") {
                    message.push_str("; use `length()`");
                } else if intrinsic.contains(&name) || self.methods.contains_key(&key) {
                    message.push_str(&format!("; `{name}` is a method: call it, `value.{name}()`"));
                } else if intrinsic.contains(&lower.as_str()) || self.methods.contains_key(&lowered) {
                    message.push_str(&format!("; call the method `value.{lower}()`"));
                } else if let TyKind::Option(inner) = *self.types.kind(ty) {
                    let inner = self.display(inner);
                    message.push_str(&format!(
                        "; it may be `none`: reach the {inner} inside with `match`, `?`, or `.map((value) {{ value.{name} }})`"
                    ));
                } else if let Some(near) = closest(name, fields.iter().map(String::as_str)) {
                    message.push_str(&format!("; did you mean `{near}`?"));
                } else if !fields.is_empty() {
                    message.push_str(&format!("; its fields are {}", listed(&fields)));
                }
            }
            self.diags.error("E1102", span, message);
            self.offer_meant(span);
        }
        found
    }

    /// Who declares a nominal type, if the program does.
    pub(super) fn owner(&self, ty: Ty) -> Option<&Owner> {
        let name = match self.types.instance_of(ty) {
            Some((template, _)) => &self.types.template(template).name,
            None => match self.types.kind(ty) {
                TyKind::Adt(id) => &self.types.adt(*id).name,
                _ => return None,
            },
        };
        self.owners.get(name)
    }

    /// Which fields of a record are private, when it is declared in another
    /// module and has some (7.6).
    pub(super) fn hidden_fields(&self, ty: Ty) -> Option<&[bool]> {
        let owner = self.owner(ty)?;
        (owner.module != self.module && owner.private_fields.contains(&true)).then_some(&owner.private_fields)
    }

    pub(super) fn field_index(&self, ty: Ty, name: &str) -> Option<usize> {
        let TyKind::Adt(id) = self.types.kind(ty) else { return None };
        match &self.types.adt(*id).kind {
            AdtKind::Record(fields) => fields.iter().position(|f| f.name == name),
            _ => None,
        }
    }

    /// A type that `ty` mentions and that is private to its module.
    pub(super) fn private_in(&self, ty: Ty) -> Option<Ty> {
        self.mentions(ty, &|owner| !owner.public)
    }

    /// The first type that `ty` mentions, itself included, whose owner is so.
    pub(super) fn mentions(&self, ty: Ty, so: &dyn Fn(&Owner) -> bool) -> Option<Ty> {
        if self.owner(ty).is_some_and(so) {
            return Some(ty);
        }
        let parts: Vec<Ty> = match self.types.kind(ty) {
            TyKind::Option(t) | TyKind::Array(t) | TyKind::Deque(t) | TyKind::Set(t) | TyKind::Handle(_, t) => vec![*t],
            TyKind::Map(a, b) | TyKind::Result(a, b) => vec![*a, *b],
            TyKind::Tuple(items) | TyKind::Union(items) => items.clone(),
            TyKind::Fn(params, result, ..) => params.iter().copied().chain([*result]).collect(),
            _ => self.types.instance_of(ty).map_or(Vec::new(), |(_, args)| args.to_vec()),
        };
        parts.into_iter().find_map(|t| self.mentions(t, so))
    }

    /// A `pub` function or operation exposes only `pub` types (7.9).
    pub(super) fn check_public_api(&mut self, params: &[Ty], result: Ty, f: &ast::FnDecl) {
        let exposed = params.iter().chain([&result]).find_map(|&t| self.private_in(t));
        if let Some(private) = exposed {
            let (shown, name) = (self.display(private), &f.name.name);
            let message = if f.owner.is_some() && params.first() == Some(&private) {
                format!(
                    "`pub` operation `{name}` belongs to {shown}, which is private; declare the type `pub`, or the operation private"
                )
            } else {
                format!("`pub fn {name}` exposes {shown}, which is private; declare it `pub`, or the function private")
            };
            self.diags.error("E1503", f.name.span, message);
        }
    }

    /// Reports a call of an inherent operation that is private to another
    /// module (7.8). The standard library is one package, whose modules
    /// share the operations they do not offer.
    pub(super) fn check_method_visible(&mut self, id: FnId, span: Span) {
        if let Some(&MethodVisibility { module, public, standard }) = self.method_visibility.get(&id)
            && module != self.module
            && !public
            && !(standard && self.standard(span))
        {
            let name = self.signatures[id.0 as usize].name.clone();
            let message = format!("`{name}` is private to its module; declare it `pub` to use it here");
            self.diags.error("E1501", span, message);
        }
    }

    pub(super) fn for_loop(
        &mut self,
        cx: &mut FnCx,
        header: &ast::ForHeader,
        body: &ast::Block,
        span: Span,
    ) -> Option<hir::Stmt> {
        cx.turn_arrays.push(TurnArrays { start: cx.locals.len(), ..TurnArrays::default() });
        let looped = self.for_loop_of(cx, header, body, span);
        let turns = cx.turn_arrays.pop().unwrap_or_default();
        for (local, span, array) in turns.searched {
            if turns.grown.contains(&local) {
                self.searched_while_grown(span, array);
                // An enclosing loop has it too, said once.
                for outer in &mut cx.turn_arrays {
                    outer.searched.retain(|&(_, searched, _)| searched != span);
                }
            }
        }
        looped
    }

    fn for_loop_of(
        &mut self,
        cx: &mut FnCx,
        header: &ast::ForHeader,
        body: &ast::Block,
        span: Span,
    ) -> Option<hir::Stmt> {
        match header {
            ast::ForHeader::Infinite => {
                cx.loops.push(false);
                let body = self.turn_body(cx, body);
                let saw_break = cx.loops.pop().unwrap();
                cx.diverged |= !saw_break;
                Some(hir::Stmt::Loop { condition: None, body, span })
            }
            ast::ForHeader::Condition(condition) => {
                let condition = self.expr(cx, condition, Some(Ty::BOOL));
                let condition = self.coerce(condition, Ty::BOOL);
                cx.loops.push(false);
                let body = self.turn_body(cx, body);
                cx.loops.pop();
                Some(hir::Stmt::Loop { condition: Some(condition), body, span })
            }
            ast::ForHeader::In { pattern, source } => {
                let ast::ExprKind::Binary(op @ (BinOp::Range | BinOp::RangeInclusive), start, end) = &source.kind
                else {
                    let source = self.expr(cx, source, None);
                    // A shared collection is iterated through a snapshot.
                    let source = match *self.types.kind(source.ty) {
                        TyKind::Handle(handle, _) if handle.collection() => {
                            if loan_kind(pattern).is_some() {
                                let message = "another task may change a shared collection, so a `for` over it binds values: remove `ref`, `mut` or `var`";
                                self.diags.error("E1206", pattern.span, message);
                                return None;
                            }
                            let (span, state) = (source.span, self.types.handle_result(source.ty));
                            let snapshot = hir::TaskOp::Shared(hir::SharedOp::Snapshot);
                            Self::mk(hir::ExprKind::TaskOp(snapshot, vec![source]), state, span)
                        }
                        _ => source,
                    };
                    let element = match *self.types.kind(source.ty) {
                        TyKind::Handle(Handle::Receiver, element) => {
                            return Some(self.for_receiver(cx, pattern, source, element, body));
                        }
                        TyKind::Handle(Handle::Group, element) => {
                            return self.for_group(cx, pattern, source, element, body);
                        }
                        TyKind::Array(element) | TyKind::Deque(element) | TyKind::Set(element) => element,
                        TyKind::String => Ty::CHAR,
                        // A map yields its entries as `(key, value)` (10.13).
                        TyKind::Map(key, value) => self.types.intern(TyKind::Tuple(vec![key, value])),
                        TyKind::Error => Ty::ERROR,
                        _ => match self.iterator_element(source.ty) {
                            Some(element) => return Some(self.for_cursor(cx, pattern, source, element, body)),
                            None => {
                                let message = format!(
                                    "{} cannot be iterated: implement `Iterator[T]` for it, or iterate a collection",
                                    self.display(source.ty)
                                );
                                self.diags.error("E1206", source.span, message);
                                return None;
                            }
                        },
                    };
                    if let Some(exclusive) = loan_kind(pattern) {
                        return self.borrowed_for(cx, pattern, source, element, body, exclusive);
                    }
                    cx.scopes.open();
                    let context = PatternContext { in_match: false, mutable: false, loans: Loans::None };
                    let pattern = self.pattern(cx, pattern, element, context);
                    if let Some(missing) = crate::exhaust::refutation(&self.types, element, &pattern) {
                        let message = format!("this pattern can fail, for example on `{missing}`");
                        self.diags.error("E1201", pattern.span, message);
                    }
                    cx.loops.push(false);
                    let body = self.turn_body(cx, body);
                    cx.loops.pop();
                    cx.scopes.close();
                    return Some(hir::Stmt::ForEach { pattern, source, body });
                };
                let (start, end) = self.operands(cx, start, end, None, false);
                // Characters count through the prelude's `Range`.
                if start.ty == Ty::CHAR {
                    let range = self.range_value(start, end, *op == BinOp::RangeInclusive, source.span);
                    return Some(self.for_cursor(cx, pattern, range, Ty::CHAR, body));
                }
                self.require_int(&start);
                cx.scopes.open();
                let local = match &pattern.kind {
                    ast::PatternKind::Binding(binding) => self.declare(cx, binding, start.ty, false),
                    ast::PatternKind::Wildcard => self.hidden_local(cx, start.ty),
                    ast::PatternKind::Loan(..) => {
                        let message = "a range yields integers, which are not borrowed; bind them by value";
                        self.diags.error("E1206", pattern.span, message);
                        self.hidden_local(cx, start.ty)
                    }
                    _ => {
                        self.diags.error("E1206", pattern.span, "a range yields integers; bind them to a name");
                        self.hidden_local(cx, start.ty)
                    }
                };
                cx.loops.push(false);
                let body = self.turn_body(cx, body);
                cx.loops.pop();
                cx.scopes.close();
                Some(hir::Stmt::ForRange { local, start, end, inclusive: *op == BinOp::RangeInclusive, body })
            }
        }
    }

    /// A `for` whose pattern borrows the elements of a collection (13.3):
    /// `ref` bindings observe them, and `mut` or `var` bindings change them
    /// in place. The collection must be a place, and stays lent for the
    /// whole loop: exclusively when anything is borrowed with `mut` or `var`.
    pub(super) fn borrowed_for(
        &mut self,
        cx: &mut FnCx,
        pattern: &ast::Pattern,
        source: hir::Expr,
        element: Ty,
        body: &ast::Block,
        exclusive: bool,
    ) -> Option<hir::Stmt> {
        let (ty, span) = (source.ty, source.span);
        let fits = match self.types.kind(ty) {
            TyKind::Array(_) | TyKind::Map(..) => true,
            TyKind::Set(_) => !exclusive,
            TyKind::Error => return None,
            _ => false,
        };
        if !fits {
            let message = match self.types.kind(ty) {
                TyKind::Set(_) => "the elements of a set are its keys and cannot change; borrow them with `ref`".into(),
                _ if exclusive => format!(
                    "`mut` and `var` bindings change the elements of an array or map in place, but {} has no such elements",
                    self.display(ty)
                ),
                _ => format!(
                    "`ref` bindings borrow the elements of an array, map or set, but {} produces values; bind them by value",
                    self.display(ty)
                ),
            };
            self.diags.error("E1206", span, message);
            return None;
        }
        if !exclusive {
            let Some(place) = hir::Place::of(source.clone()) else {
                let message = "a `for` with `ref` bindings borrows its collection, which must be a binding or part of one; bind it first";
                self.diags.error("E1206", span, message);
                return None;
            };
            let (pattern, body) = self.borrowed_turn(cx, pattern, (element, ty), body, (place, LentTo::Loop));
            return Some(hir::Stmt::ForEach { pattern, source, body });
        }
        // The collection is evaluated once: a place with fixed indices.
        let place = self.loan_place(cx, source, "lending its elements as `mut` or `var`", false, false)?;
        if self.changes_itself(&place, span) {
            return None;
        }
        let mut stmts = Vec::new();
        let mut path = Vec::new();
        for step in place.path {
            path.push(match step {
                hir::PlaceStep::Index(index)
                    if !matches!(index.kind, hir::ExprKind::Local(_) | hir::ExprKind::Int(_)) =>
                {
                    let local = self.hidden_local(cx, Ty::INT);
                    let read = Self::mk(hir::ExprKind::Local(local), Ty::INT, index.span);
                    stmts.push(hir::Stmt::Let(local, index));
                    hir::PlaceStep::Index(read)
                }
                hir::PlaceStep::Entry { key, default } => {
                    let (ty, span) = (key.ty, key.span);
                    let local = self.hidden_local(cx, ty);
                    stmts.push(hir::Stmt::Let(local, *key));
                    let key = Box::new(Self::mk(hir::ExprKind::Local(local), ty, span));
                    hir::PlaceStep::Entry { key, default }
                }
                step => step,
            });
        }
        let place = hir::Place { local: place.local, path };
        let read = self.place_read(cx, &place, span);
        let lent = (place.clone(), LentTo::LoopAlone);
        let (pattern, mut body) = self.borrowed_turn(cx, pattern, (element, ty), body, lent);
        // Each iteration binds the parts of the element at the next
        // position; the length cannot change while the loop runs.
        let (position, count) = (self.hidden_local(cx, Ty::INT), self.hidden_local(cx, Ty::INT));
        let at = Self::mk(hir::ExprKind::Local(position), Ty::INT, span);
        let mut element_place = place.clone();
        element_place.path.push(hir::PlaceStep::Index(at));
        let mut lends = Vec::new();
        self.lends(&pattern, element_place, &mut lends);
        lends.append(&mut body.stmts);
        body.stmts = lends;
        let length = Self::mk(hir::ExprKind::Length(Box::new(read)), Ty::INT, span);
        stmts.push(hir::Stmt::Let(count, length));
        stmts.push(hir::Stmt::ForRange {
            local: position,
            start: Self::mk(hir::ExprKind::Int(0), Ty::INT, span),
            end: Self::mk(hir::ExprKind::Local(count), Ty::INT, span),
            inclusive: false,
            body,
        });
        Some(hir::Stmt::Expr(Self::mk(
            hir::ExprKind::Block(hir::Block { stmts, tail: None, ty: Ty::UNIT }),
            Ty::UNIT,
            span,
        )))
    }

    /// The pattern and the body of a `for` that borrows the elements of a
    /// collection of type `ty`, whose place is lent while the body runs.
    fn borrowed_turn(
        &mut self,
        cx: &mut FnCx,
        pattern: &ast::Pattern,
        (element, ty): (Ty, Ty),
        body: &ast::Block,
        lent: (hir::Place, LentTo),
    ) -> (hir::Pattern, hir::Block) {
        cx.scopes.open();
        let context = PatternContext { in_match: false, mutable: false, loans: Loans::Any };
        let pattern = self.pattern(cx, pattern, element, context);
        if let Some(missing) = crate::exhaust::refutation(&self.types, element, &pattern) {
            let message = format!("this pattern can fail, for example on `{missing}`");
            self.diags.error("E1201", pattern.span, message);
        }
        let map = matches!(self.types.kind(ty), TyKind::Map(..));
        self.borrowed_bindings(cx, &pattern, map, false);
        cx.lent.push(lent);
        cx.loops.push(false);
        let body = self.turn_body(cx, body);
        cx.loops.pop();
        cx.lent.pop();
        cx.scopes.close();
        (pattern, body)
    }

    /// Checks the bindings of a borrowed `for` header: one by value copies
    /// its part, which must be `Copy`, and only the value of a map entry
    /// (`entry.1`) can be borrowed with `mut` or `var`.
    pub(super) fn borrowed_bindings(&mut self, cx: &FnCx, pattern: &hir::Pattern, map: bool, in_value: bool) {
        match &pattern.kind {
            hir::PatKind::Binding(local) => {
                let name = &cx.locals[local.0 as usize].name;
                match cx.params[local.0 as usize] {
                    None if !self.types.is_copy(pattern.ty) => {
                        let message = format!(
                            "`{name}` would copy its part of type {}, which is not `Copy`; borrow it with `ref {name}`",
                            self.display(pattern.ty)
                        );
                        self.diags.error("E1406", pattern.span, message);
                    }
                    Some(ast::Mode::Mut | ast::Mode::Var) if map && !in_value => {
                        let message = "only the value of a map entry can change: write `(key, mut value)`";
                        self.diags.error("E1206", pattern.span, message);
                    }
                    _ => {}
                }
            }
            hir::PatKind::Fields(items) => {
                for (index, item) in items.iter().enumerate() {
                    self.borrowed_bindings(cx, item, map, in_value || map && index == 1);
                }
            }
            hir::PatKind::Newtype(inner) | hir::PatKind::Member(inner) => {
                self.borrowed_bindings(cx, inner, map, in_value)
            }
            hir::PatKind::Variant(_, items) | hir::PatKind::Array { items, .. } => {
                items.iter().for_each(|item| self.borrowed_bindings(cx, item, map, in_value))
            }
            hir::PatKind::Wildcard | hir::PatKind::Literal(_) | hir::PatKind::Or(_) => {}
        }
    }

    /// The statements that bind each binding of a borrowed `for` header to
    /// its part of the element at `place`.
    pub(super) fn lends(&mut self, pattern: &hir::Pattern, place: hir::Place, out: &mut Vec<hir::Stmt>) {
        match &pattern.kind {
            hir::PatKind::Binding(local) => {
                out.push(hir::Stmt::Lend { local: *local, place, argument: None, lends: hir::Lends::Place })
            }
            hir::PatKind::Fields(items) => {
                for (index, item) in items.iter().enumerate() {
                    let mut part = place.clone();
                    part.path.push(hir::PlaceStep::Field(index as u32));
                    self.lends(item, part, out);
                }
            }
            hir::PatKind::Newtype(inner) => self.lends(inner, place, out),
            hir::PatKind::Wildcard | hir::PatKind::Literal(_) | hir::PatKind::Or(_) => {}
            hir::PatKind::Variant(..) | hir::PatKind::Member(_) | hir::PatKind::Array { .. } => {
                self.diags.unsupported(pattern.span, "borrowing parts of an enum or array element in a `for` header");
            }
        }
    }

    /// Reports a write to a place that overlaps one that is lent.
    pub(super) fn check_lent_write(&mut self, cx: &FnCx, local: LocalId, path: &[hir::PlaceStep], span: Span) {
        let place = hir::Place { local, path: path.to_vec() };
        if let Some((lent, to)) = lent_conflict(cx, &place) {
            let lent = self.place_name(cx, lent);
            self.lent_error(&lent, to, span);
        }
    }

    /// The name and type of the binding a place is of, and the steps from
    /// it. In a closure, a capture is a field of its environment, whose
    /// record has no fields while the body is checked: the binding is the
    /// one it captures.
    fn place_root<'c>(cx: &'c FnCx, place: &'c hir::Place) -> (&'c str, Ty, &'c [hir::PlaceStep]) {
        if Some(place.local) == cx.env
            && let Some((hir::PlaceStep::Field(index), rest)) = place.path.split_first()
        {
            let capture = &cx.captures[*index as usize];
            return (&capture.name, capture.ty, rest);
        }
        let local = &cx.locals[place.local.0 as usize];
        (&local.name, local.ty, &place.path)
    }

    /// Reports a read of a place that overlaps a collection lent to the
    /// `mut` or `var` bindings of an enclosing `for`.
    pub(super) fn check_lent_read(&mut self, cx: &FnCx, value: &hir::Expr, span: Span) {
        if let Some(place) = hir::Place::of(value.clone())
            && let Some((lent, to @ LentTo::LoopAlone)) = lent_conflict(cx, &place)
        {
            let lent = self.place_name(cx, lent);
            self.lent_error(&lent, to, span);
        }
    }

    /// A place as written, such as `self.items`.
    pub(super) fn place_name(&self, cx: &FnCx, place: &hir::Place) -> String {
        let (name, mut ty, path) = Self::place_root(cx, place);
        let mut name = name.to_string();
        for step in path {
            match step {
                hir::PlaceStep::Field(index) => {
                    let field = match self.types.kind(self.types.repr(ty)) {
                        TyKind::Adt(id) => match &self.types.adt(*id).kind {
                            AdtKind::Record(fields) => fields[*index as usize].name.clone(),
                            _ => index.to_string(),
                        },
                        _ => index.to_string(),
                    };
                    name = format!("{name}.{field}");
                    ty = self.types.components(ty).map_or(Ty::ERROR, |c| c[*index as usize]);
                }
                hir::PlaceStep::Index(_) => {
                    name.push_str("[..]");
                    ty = match *self.types.kind(self.types.repr(ty)) {
                        TyKind::Array(element) | TyKind::Deque(element) => element,
                        _ => Ty::ERROR,
                    };
                }
                hir::PlaceStep::Entry { .. } => {
                    name.push_str("[..]");
                    ty = match *self.types.kind(self.types.repr(ty)) {
                        TyKind::Map(_, value) => value,
                        _ => Ty::ERROR,
                    };
                }
            }
        }
        name
    }

    /// Reports a use of a place that is lent: any use of a collection that
    /// the bindings of a `for` borrow exclusively (13.3), a change of one that
    /// they observe, and a change of what a `match` looks at, in a guard or,
    /// once the `match` is read, in an arm whose `ref` bindings observe it.
    pub(super) fn lent_error(&mut self, name: &str, to: LentTo, span: Span) {
        let message = match to {
            LentTo::LoopAlone => format!(
                "`{name}` is lent to the `mut` or `var` bindings of the loop until it ends; reach its elements through them"
            ),
            LentTo::Loop => {
                format!(
                    "`{name}` is lent to the `ref` bindings of the loop until it ends, so it cannot change inside it"
                )
            }
            LentTo::Arm(of) => return self.arm_changes.push((of, name.to_string(), span)),
            LentTo::Match => format!(
                "the `match` looks at `{name}` until it chooses an arm, so a guard cannot change it: change it in the arm's body, or have the guard work on a copy"
            ),
        };
        self.diags.error("E1403", span, message);
    }

    /// A path whose indices and keys are in hidden bindings, and the
    /// statements that bind them, from left to right: a place that is read
    /// and then written evaluates each once, before a value that may change
    /// what it reads.
    fn held_steps(&mut self, cx: &mut FnCx, path: Vec<hir::PlaceStep>) -> (Vec<hir::Stmt>, Vec<hir::PlaceStep>) {
        let mut stmts = Vec::new();
        let mut held = |step: hir::Expr| {
            if matches!(step.kind, hir::ExprKind::Int(_) | hir::ExprKind::Str(_)) {
                return step;
            }
            let (ty, span) = (step.ty, step.span);
            let local = self.hidden_local(cx, ty);
            stmts.push(hir::Stmt::Let(local, step));
            Self::mk(hir::ExprKind::Local(local), ty, span)
        };
        let path = path
            .into_iter()
            .map(|step| match step {
                hir::PlaceStep::Index(index) => hir::PlaceStep::Index(held(index)),
                hir::PlaceStep::Entry { key, default } => hir::PlaceStep::Entry { key: Box::new(held(*key)), default },
                step => step,
            })
            .collect();
        (stmts, path)
    }

    /// An expression reading a place.
    pub(super) fn place_read(&mut self, cx: &FnCx, place: &hir::Place, span: Span) -> hir::Expr {
        let (_, ty, path) = Self::place_root(cx, place);
        // A map's entry is found, or added, where the place is.
        if path.iter().any(|step| matches!(step, hir::PlaceStep::Entry { .. })) {
            let ty = path.iter().fold(ty, |ty, step| match (step, self.types.kind(self.types.repr(ty))) {
                (hir::PlaceStep::Field(index), _) => {
                    self.types.components(ty).map_or(Ty::ERROR, |c| c[*index as usize])
                }
                (hir::PlaceStep::Index(_), &TyKind::Array(element) | &TyKind::Deque(element)) => element,
                (hir::PlaceStep::Entry { .. }, &TyKind::Map(_, value)) => value,
                _ => Ty::ERROR,
            });
            return Self::mk(hir::ExprKind::PlaceValue(place.clone()), ty, span);
        }
        let mut value = Self::mk(hir::ExprKind::Local(place.local), cx.locals[place.local.0 as usize].ty, span);
        if let Some(hir::PlaceStep::Field(index)) = place.path.first()
            && path.len() < place.path.len()
        {
            value = Self::mk(hir::ExprKind::Field(Box::new(value), *index), ty, span);
        }
        for step in path {
            value = match step {
                hir::PlaceStep::Field(index) => {
                    let ty = self.types.components(value.ty).map_or(Ty::ERROR, |c| c[*index as usize]);
                    Self::mk(hir::ExprKind::Field(Box::new(value), *index), ty, span)
                }
                hir::PlaceStep::Index(index) => {
                    let ty = match *self.types.kind(value.ty) {
                        TyKind::Array(element) | TyKind::Deque(element) => element,
                        _ => Ty::ERROR,
                    };
                    Self::mk(hir::ExprKind::Index(Box::new(value), Box::new(index.clone())), ty, span)
                }
                hir::PlaceStep::Entry { .. } => unreachable!("an entry is read as a place"),
            };
        }
        value
    }

    // ---- expressions -----------------------------------------------------

    pub(super) fn mk(kind: hir::ExprKind, ty: Ty, span: Span) -> hir::Expr {
        hir::Expr { kind, ty, span }
    }

    /// Whether a value may be a failure the program must see (11.9): a
    /// result that can fail.
    pub(super) fn must_use(&self, ty: Ty) -> bool {
        self.types.held(ty, Self::dropped_with).into_iter().any(|ty| self.can_fail(ty))
    }

    /// Whether a type is a result that can fail.
    fn can_fail(&self, ty: Ty) -> bool {
        matches!(self.types.kind(self.types.repr(ty)), TyKind::Result(_, error) if *error != Ty::NEVER)
    }

    /// Whether a collection, a tuple or an option holds results that may be
    /// failures, which a statement cannot drop either (11.9).
    pub(super) fn holds_results(&self, ty: Ty) -> bool {
        !self.can_fail(ty) && self.must_use(ty)
    }

    /// The types of what a value of a kind holds, whose failures are dropped
    /// with it: a task's `Join` or `Group` too, as nothing else would read
    /// its failure.
    fn dropped_with(kind: &TyKind) -> Vec<Ty> {
        match kind {
            TyKind::Array(part)
            | TyKind::Deque(part)
            | TyKind::Set(part)
            | TyKind::Option(part)
            | TyKind::Handle(Handle::Join | Handle::Group, part) => vec![*part],
            TyKind::Map(key, value) => vec![*key, *value],
            TyKind::Tuple(items) => items.clone(),
            _ => Vec::new(),
        }
    }

    /// Whether dropping a value may lose a failure (11.9): of a result that
    /// can fail, or of a type parameter, which a result may be where the
    /// body is used.
    pub(super) fn loses_failure(&mut self, ty: Ty) -> bool {
        self.must_use(ty) || self.unknown_result(ty).is_some()
    }

    /// Whether `E1306` was just told of a value of a type parameter, written
    /// with no call, which one error is enough for.
    pub(super) fn said_to_do_nothing(&self, value: &hir::Expr) -> bool {
        !self.must_use(value.ty)
            && self.diags.list.last().is_some_and(|d| d.code == Some("E1306") && d.span == Some(value.span))
    }

    /// The type parameter that a value is, or that a `Join`, a `Group`, an
    /// array or a tuple of it holds, when a result can be its argument.
    fn unknown_result(&mut self, ty: Ty) -> Option<Ty> {
        let held = self.types.held(ty, |kind| match kind {
            TyKind::Array(_) | TyKind::Tuple(_) | TyKind::Handle(..) => Self::dropped_with(kind),
            _ => Vec::new(),
        });
        for ty in held {
            let ty = self.types.repr(ty);
            if self.types.param(ty).is_some() && self.result_can_be(ty) {
                return Some(ty);
            }
        }
        None
    }

    /// When a value that may be a failure is one: ` where `T` is a result`
    /// for one of a type parameter, and nothing for a result.
    pub(super) fn where_result(&mut self, ty: Ty) -> String {
        match self.unknown_result(ty).filter(|_| !self.must_use(ty)) {
            Some(param) => format!(" where {} is a result", self.display(param)),
            None => String::new(),
        }
    }

    /// W1026: `_ = spawn f()`, or `let _ =`, waits for the task there (11.9).
    fn waited_at_once(&mut self, value: &ast::Expr, drops: &str) {
        if let ast::ExprKind::Spawn(_, false) = value.kind {
            let message = format!(
                "the task is waited for here, at once, as `{drops}` drops its `Join`: keep its `Join` to run it beside the rest, as `let job = spawn ...`, and wait for it where it should have ended"
            );
            self.diags.warning("W1026", value.span, message);
        }
    }

    /// E1303: a value that is or holds results, dropped. A `wait()` of
    /// tasks that can fail is told how to pass the first failure on.
    pub(super) fn dropped_results(&mut self, value: &hir::Expr) {
        let ty = self.display(value.ty);
        let unknown = self.where_result(value.ty);
        let message = if !unknown.is_empty() {
            let may = match self.types.param(value.ty) {
                Some(_) => "may be a failure",
                None => "may hold failures",
            };
            format!("a value of type {ty} is not used, and it {may}{unknown}: return it, or discard it with `_ = ...`")
        } else if !self.holds_results(value.ty) {
            format!(
                "a value of type {ty} is not used; pass a failure on with `?`, handle it with `match`, or discard it with `_ = ...`"
            )
        } else if self.waited_results(value) {
            format!(
                "a value of type {ty} is not used, and it holds results that may be failures; read them, discard them with `_ = ...`, or pass the first failure on with `waitOrCancel()?`"
            )
        } else {
            format!(
                "a value of type {ty} is not used, and it holds results that may be failures; read them, or discard them with `_ = ...`"
            )
        };
        self.diags.error("E1303", value.span, message);
    }

    pub(super) fn error_expr(span: Span) -> hir::Expr {
        Self::mk(hir::ExprKind::Error, Ty::ERROR, span)
    }
}

/// The bounds of a region: start, end and step.
type Bounds = [Option<Box<hir::Expr>>; 3];

/// Whether writing `path` of `root` changes a reserved place: one of the
/// same root that no different field, constant index or region's bounds
/// set apart from it.
fn overlaps_reserved(reserved: &[(hir::Place, Option<&Bounds>)], root: LocalId, path: &[hir::PlaceStep]) -> bool {
    reserved.iter().any(|(place, bounds)| {
        place.local == root
            && !place.path.iter().zip(path).any(|steps| match steps {
                (hir::PlaceStep::Field(a), hir::PlaceStep::Field(b)) => a != b,
                (hir::PlaceStep::Index(a), hir::PlaceStep::Index(b)) => {
                    // Different signs may count to the same position.
                    matches!((&a.kind, &b.kind), (hir::ExprKind::Int(i), hir::ExprKind::Int(j))
                    if i != j && (*i < 0) == (*j < 0))
                }
                _ => false,
            })
            && !bounds
                .zip(path.get(place.path.len()))
                .is_some_and(|(bounds, step)| matches!(step, hir::PlaceStep::Index(index) if outside(bounds, index)))
    })
}

/// How a change of `changed` reaches `what`, at `place`, which it holds or
/// is. Two indices or keys that are not the same constant may name
/// different parts, so it says no more than that it may.
fn reached(changed: &hir::Place, place: &hir::Place, what: &str) -> String {
    match (changed.path.len() < place.path.len(), same_steps(changed, place)) {
        (true, true) => format!("which holds {what}"),
        (true, false) => format!("which may hold {what}"),
        (false, true) => what.to_string(),
        (false, false) => format!("which may be {what}"),
    }
}

/// Whether the steps two overlapping places share name the same part
/// whatever their indices and keys turn out to be.
fn same_steps(a: &hir::Place, b: &hir::Place) -> bool {
    a.path.iter().zip(&b.path).all(|steps| match steps {
        (hir::PlaceStep::Field(_), hir::PlaceStep::Field(_)) => true,
        (hir::PlaceStep::Index(a), hir::PlaceStep::Index(b)) => {
            matches!((&a.kind, &b.kind), (hir::ExprKind::Int(i), hir::ExprKind::Int(j)) if i == j)
        }
        _ => false,
    })
}

/// How a call takes an argument, for the overlaps of its loans.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Passed {
    /// By value, or as the exclusive loan its expression is.
    Given,
    /// A `ref` loan, reserved until the call when it is a slice.
    Lent,
    /// A plain `self` receiver, read at its turn (16.3): nothing reserves
    /// it, and only an overlap known now is an error.
    Read,
}

/// A region's `(start, end)`, `None` for the length, when its bounds are
/// constants counted from the start and its step is one.
fn constant_range(bounds: &Bounds) -> Option<(i128, Option<i128>)> {
    let constant = |bound: &Option<Box<hir::Expr>>| -> Option<Option<i128>> {
        match bound.as_deref().map(|e| &e.kind) {
            None => Some(None),
            Some(hir::ExprKind::Int(value)) if *value >= 0 => Some(Some(*value)),
            _ => None,
        }
    };
    let step = constant(&bounds[2])?;
    if step.is_some_and(|step| step != 1) {
        return None;
    }
    Some((constant(&bounds[0])?.unwrap_or(0), constant(&bounds[1])?))
}

/// What an assignment writes, whose origins its operands may not change
/// (13.8).
#[derive(Clone, Copy)]
enum Reach {
    /// A field, an element or an entry, reached before the operands.
    Place,
    /// An entry the `=` inserts, which it reaches after them: the map is an
    /// origin too.
    Inserted,
    /// A slice that `=` or `op=` writes: the array is an origin too.
    Slice(Option<BinOp>),
}

/// Whether a constant index is outside a region, both counted from the
/// start.
fn outside(bounds: &Bounds, index: &hir::Expr) -> bool {
    let hir::ExprKind::Int(at) = index.kind else { return false };
    let Some((start, end)) = constant_range(bounds) else { return false };
    at >= 0 && (at < start || end.is_some_and(|end| at >= end))
}

/// Whether two regions of one array, `[start:end:step]`, provably share an
/// element: of constant bounds not below zero and no step but one, where an
/// end left out is the array's length. A region that ends at a constant is
/// valid only if the array reaches it, which the call needs.
fn regions_overlap(a: &Bounds, b: &Bounds) -> bool {
    let (Some((a_start, a_end)), Some((b_start, b_end))) = (constant_range(a), constant_range(b)) else {
        return false;
    };
    let from = a_start.max(b_start);
    match (a_end, b_end) {
        (Some(x), Some(y)) => from < x.min(y),
        (Some(end), None) | (None, Some(end)) => from < end,
        (None, None) => false,
    }
}
