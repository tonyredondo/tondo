//! HIR to MIR lowering.
//!
//! Ownership of reference-counted values follows three rules:
//! - parameters are borrowed: the caller keeps them alive during the call,
//!   but for one by value whose type is not `Copy`, which the function owns
//!   from its entry and releases as its outermost scope ends (`takes`), or
//!   before its body when it is written `_`;
//! - results of calls, string construction and aggregates are owned
//!   temporaries, released when the enclosing statement ends unless moved
//!   into a binding or another aggregate;
//! - bindings own their value and release it when their scope ends, and on
//!   every early exit (`return`, `break`, `continue`) that leaves the scope.
//!
//! Each conditionally evaluated region (a branch, the right side of
//! `and`/`or`) gets its own temporary frame, so cleanup never touches a
//! temporary that was not initialized on the current path.

use crate::ast::BinOp;
use crate::hir::{self, LocalId, Stops};
use crate::mir::*;

/// A place a call lends, with the region of it when it lends one.
struct Lent {
    place: Place,
    region: Option<[Option<Operand>; 3]>,
    shared: bool,
}

/// A region a call borrows: the argument it is, the array place and bounds
/// it selects, and the copy the callee changes.
struct RegionCopy {
    index: usize,
    place: Place,
    bounds: [Option<Operand>; 3],
    ty: Ty,
    span: Span,
    copy: Option<Operand>,
    shared: bool,
}
use crate::source::Span;
use crate::types::{CursorKind, ERR, NONE, OK, SOME, Ty, TyKind, Types};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

pub fn lower(program: &hir::Program, live: bool, debug: bool, catch_ups: Option<&crate::live::CatchUps>) -> Vec<Body> {
    // The fields of each context whose initial values are computed, a bit
    // each (11.16).
    let computed: Vec<u64> = program
        .contexts
        .iter()
        .map(|c| c.computed.iter().fold(0, |set, &(field, ..)| set | 1 << field.min(63)))
        .collect();
    // The level of processor the code is for, which answers some tests of
    // it (toolchain 7.8).
    let level = crate::driver::level();
    // Each function on its own, on every core.
    let lower_all = |waits: Option<&Waits>, recovering: bool, held: crate::verify::Holders| -> Vec<Body> {
        let asked = |index: usize| waits.is_some_and(|waits| waits.functions[index] != Stops::Never);
        let restart = |index: usize, f: &hir::Function| (live && !f.test).then_some(hir::FnId(index as u32));
        let indices: Vec<usize> = (0..program.functions.len()).collect();
        crate::parallel::map(&indices, 1, |&i| {
            let f = &program.functions[i];
            let functions = &program.functions[..];
            let entries = catch_ups.and_then(|plan| plan.get(&(f.name.clone(), f.span.start)));
            lower_function(
                &program.types,
                f,
                functions,
                debug,
                waits,
                asked(i),
                live,
                restart(i, f),
                recovering,
                held,
                &computed,
                &program.by_events,
                program.library.iter().any(|file| (file.start..file.end).contains(&f.span.start)),
                entries,
                &level,
            )
        })
    };
    let plain = lower_all(None, false, crate::verify::Holders::default());
    // What may hold a task beyond what its type shows, whose release then
    // waits for it (11.11), and may give a panic it ended with (15.9).
    let held = crate::verify::holders(&plain, &program.types);
    let waits = waiting(&plain, &program.types, &program.display, held, live);
    // A program with a `recover` unwinds to it from any panic (15.9).
    let recovering = recovers(&plain) || live;
    // What the program writes or reads by events is marked in the plain bodies.
    let asks = waits.any() || !program.by_events.is_empty();
    let mut bodies = match !asks && !recovering {
        true => plain,
        false => lower_all(asks.then_some(&waits), recovering, held),
    };
    for (base, clone) in &program.clones {
        bodies[base.0 as usize].widest = true;
        bodies[clone.0 as usize].widest = true;
    }
    bodies
}

/// Whether a panic may unwind in a program: it has a `recover`, or a `within`,
/// whose deadline unwinds as one.
pub fn recovers(bodies: &[Body]) -> bool {
    bodies.iter().flat_map(|b| &b.blocks).flat_map(|b| &b.stmts).any(|s| {
        matches!(s, Statement::Assign(_, r, _)
            if matches!(**r, Rvalue::Call(hir::Callee::Std(hir::StdFn::RecoverEnter | hir::StdFn::WithinEnter), _)))
    })
}

/// Whether the `Display` or the view that writes a value, which no statement
/// calls, may give nothing: a panic may unwind through it, or it waits and a
/// cancel of its task ends it there (11.15).
pub fn leaves(program: &hir::Program, bodies: &[Body]) -> bool {
    let left = |id: &hir::FnId| {
        bodies[id.0 as usize].blocks.iter().flat_map(|b| &b.stmts).any(|s| {
            matches!(s, Statement::Assign(_, r, _)
                if matches!(**r, Rvalue::Call(hir::Callee::Std(hir::StdFn::CancelReturn), _)))
        })
    };
    recovers(bodies) || program.display.values().any(left) || program.views.values().any(|(view, _)| left(view))
}

/// Drops the checks for a panic after statements the optimizations made
/// unable to panic, as a subtraction proved exact (15.9); not after one
/// that may give a panic another task ended with, nor after the releases of
/// a value's parts, which `split` writes before the value's one check, when
/// any of them may.
pub fn drop_dead_checks(bodies: &mut [Body], types: &Types) {
    let held = crate::verify::holders(bodies, types);
    for body in bodies {
        let locals = body.locals.clone();
        let place_ty = |place: &Place| {
            place.path.iter().fold(locals[place.local.0 as usize], |ty, &step| crate::mir::project(types, ty, step))
        };
        for block in &mut body.blocks {
            let [.., statement, Statement::Assign(asked, rvalue, _)] = &block.stmts[..] else { continue };
            let Terminator::Branch(Operand::Copy(condition), _, next) = &block.terminator else { continue };
            // A `defer` run as code goes on may end with its own panic.
            let ends_defer = matches!(statement, Statement::Assign(_, rvalue, _)
                if matches!(**rvalue, Rvalue::Call(hir::Callee::Std(hir::StdFn::DeferEnd), _)));
            let rethrows = |s: &Statement| crate::verify::rethrower(types, held, s, &place_ty).is_some();
            let mut parts = block.stmts.iter().rev().skip(1).take_while(|s| matches!(s, Statement::Release(_)));
            if !matches!(**rvalue, Rvalue::Unwinding(_))
                || condition != asked
                || may_panic(types, &place_ty, statement)
                || ends_defer
                || rethrows(statement)
                || parts.any(rethrows)
            {
                continue;
            }
            block.terminator = Terminator::Goto(*next);
            block.stmts.pop();
        }
    }
}

/// Drops checks for task cancellation that inlining left with no waiting
/// operation reaching them: when an adapter's closure is opened in a later
/// round of inlining, the outer cancellation check stays behind with no
/// wait left before it. One that only what gives something out reaches asks
/// from here on whether a wait was cut, and no more. It says what it does only
/// where `inlined` is why, as it runs again for what later passes leave. The
/// wait of a `defer` counts for the check after the call of its function and
/// is not read where the `defer` runs: a function with one is never inlined
/// (`inline::never_inlined`).
pub fn drop_dead_cancellations(bodies: &mut [Body], types: &Types, display: &HashMap<Ty, hir::FnId>, inlined: bool) {
    // A release build's pass: a live build is a debug one.
    let held = crate::verify::holders(bodies, types);
    let waits = waiting(bodies, types, display, held, false);
    for body in bodies.iter_mut() {
        if body.osr.is_some() || body.blocks.is_empty() {
            continue;
        }
        let checks: Vec<Option<Check>> = body.blocks.iter().map(cancellation_check).collect();
        if checks.iter().all(Option::is_none) {
            continue;
        }
        let count = body.blocks.len();
        // What reaches each block since the last check, if a way does.
        let mut entry: Vec<Option<Stops>> = vec![None; count];
        entry[0] = Some(Stops::Never);
        // What a block's statements leave for the check that ends it.
        let left = |body: &Body, b: usize, before: Stops| {
            let end = body.blocks[b].stmts.len() - if checks[b].is_some() { 2 } else { 0 };
            body.blocks[b].stmts[..end].iter().fold(before, |so_far, s| {
                let stops = match waits.lets_go_of_tasks(types, held, s, &|place| body.place_ty(types, place)) {
                    true => Stops::WhenCut,
                    false => statement_stops(s, &waits, so_far, &|place| body.place_ty(types, place)),
                };
                so_far.max(stops)
            })
        };
        let mut changed = true;
        while changed {
            changed = false;
            for b in 0..count {
                let Some(before) = entry[b] else { continue };
                let reached = left(body, b, before);
                let mut mark = |to: BlockId, stops: Stops| {
                    let to = &mut entry[to.0 as usize];
                    if to.is_none_or(|known| known < stops) {
                        *to = Some(stops);
                        changed = true;
                    }
                };
                match &checks[b] {
                    Some(check) => {
                        let asks = check.stops.min(reached);
                        if asks != Stops::Never {
                            mark(check.unwind, asks);
                        }
                        // What it does not ask is left to the next.
                        mark(check.next, if asks < reached { reached } else { Stops::Never });
                    }
                    None => {
                        for to in crate::mir::successors(&body.blocks[b].terminator) {
                            mark(BlockId(to as u32), reached);
                        }
                    }
                }
            }
        }
        for b in 0..count {
            let (Some(before), Some(check)) = (entry[b], &checks[b]) else { continue };
            let asks = check.stops.min(left(body, b, before));
            if asks == check.stops {
                continue;
            }
            let end = body.blocks[b].stmts.len() - 2;
            let Statement::Assign(_, asked, span) = &mut body.blocks[b].stmts[end] else { unreachable!() };
            // Said at the call it followed, which does less than it might
            // have once what it calls is inlined.
            let told = if inlined { *span } else { Span::default() };
            if asks != Stops::Never {
                **asked = Rvalue::Cancelled(asks);
                crate::mir_text::remark(body, told, "unchecked", || {
                    "checks after it only for a cancel that cut its wait: once inlined it only gives something out"
                        .to_string()
                });
                continue;
            }
            body.blocks[b].stmts.truncate(end);
            body.blocks[b].terminator = Terminator::Goto(check.next);
            crate::mir_text::remark(body, told, "unchecked", || {
                "checks for no cancellation after it: nothing it does waits once inlined".to_string()
            });
        }
    }
}

/// The check for a cancellation that ends a block.
struct Check {
    stops: Stops,
    unwind: BlockId,
    next: BlockId,
}

/// The compiler-inserted `cancellation_point` that `block` ends with.
fn cancellation_check(block: &BlockData) -> Option<Check> {
    let [.., Statement::Assign(asked, rvalue, _), Statement::Assign(is, compare, _)] = &block.stmts[..] else {
        return None;
    };
    let Terminator::Branch(Operand::Copy(condition), unwind, next) = &block.terminator else {
        return None;
    };
    let Rvalue::Cancelled(stops) = **rvalue else { return None };
    let checks = matches!(
        &**compare,
        Rvalue::Binary(crate::ast::BinOp::Eq, Operand::Copy(read), Operand::Const(Const::Int(1, _)))
            if *read == *asked
    ) && *condition == *is;
    checks.then_some(Check { stops, unwind: *unwind, next: *next })
}

/// How a cancelled task stops after `statement`, which the next check for a
/// cancellation has to ask. A callee inlined that left by its own check
/// (`CancelReturn`) leaves to its caller what that check asked, `reached`.
fn statement_stops(statement: &Statement, waits: &Waits, reached: Stops, place_ty: &dyn Fn(&Place) -> Ty) -> Stops {
    let at_each = |waits: bool| if waits { Stops::AtEachCall } else { Stops::Never };
    match statement {
        Statement::Assign(_, rvalue, _) => match &**rvalue {
            Rvalue::Spawn(_, _, detached) => at_each(waits.limits && !detached),
            Rvalue::Call(hir::Callee::Std(hir::StdFn::CancelReturn), _) => at_each(reached == Stops::Never),
            Rvalue::Call(callee, _) => waits.stops(*callee),
            Rvalue::CallIndirect(..) | Rvalue::CallOsr(..) | Rvalue::Select(..) => Stops::AtEachCall,
            Rvalue::TaskOp(op, ..) => at_each(op.waits()),
            written => waits.writes(written, place_ty),
        },
        Statement::OsrLoad(_) => Stops::AtEachCall,
        _ => Stops::Never,
    }
}

/// Whether a statement may panic and return, when a `recover` stops it:
/// a call, an operation of the runtime, checked arithmetic or a read or
/// write by an index (15.9).
pub(crate) fn may_panic(types: &Types, place_ty: &dyn Fn(&Place) -> Ty, statement: &Statement) -> bool {
    let checked = |place: &Place| place.path.iter().any(|p| matches!(p, Proj::Index(..)));
    let read = |operand: &Operand| matches!(operand, Operand::Copy(place) if checked(place));
    match statement {
        Statement::Assign(place, rvalue, _) => {
            checked(place)
                || match &**rvalue {
                    Rvalue::Use(o) | Rvalue::Length(o) | Rvalue::Convert(o) => read(o),
                    Rvalue::Unary(op, o) => *op == crate::ast::UnaryOp::Neg || read(o),
                    // A quotient or a remainder of a number by a constant
                    // other than 0 and -1 cannot fail. One of an array is a
                    // call of the runtime, which the check follows.
                    Rvalue::Binary(
                        op @ (crate::ast::BinOp::Div | crate::ast::BinOp::Rem),
                        a,
                        Operand::Const(Const::Int(divisor, ty)),
                    ) if *divisor != 0
                        && *divisor != -1
                        && !matches!(a, Operand::Copy(place) if element_wise(types, *op, place_ty(place), *ty)) =>
                    {
                        read(a)
                    }
                    Rvalue::Binary(op, a, b) => {
                        use crate::ast::BinOp::*;
                        !matches!(op, Eq | Ne | Lt | Le | Gt | Ge | BitAnd | BitOr | BitXor) || read(a) || read(b)
                    }
                    Rvalue::Aggregate(operands) | Rvalue::Variant(_, operands) | Rvalue::Array(operands, _) => {
                        operands.iter().any(read)
                    }
                    Rvalue::Discriminant(place) => checked(place),
                    // A text's length in bytes is read where it is kept, and
                    // a byte at an offset shown within it as well.
                    Rvalue::StrOp(hir::StrOp::ByteLength | hir::StrOp::ByteWithin, operands, _) => {
                        operands.iter().any(read)
                    }
                    // What only adds or takes an element: an index or a key
                    // of the program's own type may panic.
                    Rvalue::Mutate(mutation, place, operands, ..) => {
                        use hir::Mutation::*;
                        checked(place)
                            || operands.iter().any(read)
                            || !matches!(mutation, Push | PushFront | Pop | PopFront | RemoveAt | Clear | Empty)
                    }
                    Rvalue::Exact(..)
                    | Rvalue::Increment(_)
                    | Rvalue::FnValue(_)
                    | Rvalue::ExternFn(_)
                    | Rvalue::Callback(..)
                    | Rvalue::Layout(..)
                    | Rvalue::Erase(..)
                    | Rvalue::Spawn(..)
                    | Rvalue::Started(_)
                    | Rvalue::Cancelled(_)
                    | Rvalue::Unwinding(_)
                    | Rvalue::Restart(_)
                    | Rvalue::Transfer(_)
                    | Rvalue::OsrPoint => false,
                    // The empty array, which `Array[T]()` is, and the empty
                    // map or set, `[:]` and `Set[T]()`.
                    Rvalue::ArrayOp(hir::ArrayOp::New, ..) | Rvalue::MapOp(hir::MapOp::New, ..) => false,
                    Rvalue::Call(hir::Callee::Std(hir::StdFn::Number(op)), _) => op.may_panic(),
                    Rvalue::Call(hir::Callee::Std(hir::StdFn::Simd(op)), _) => op.may_panic(),
                    Rvalue::TaskOp(
                        hir::TaskOp::Atomic(hir::AtomicOp::Store) | hir::TaskOp::Zeroed | hir::TaskOp::IsZeroed,
                        operands,
                        ..,
                    ) => operands.iter().any(read),
                    // What codegen writes in place, which never panics.
                    Rvalue::Call(hir::Callee::Std(hir::StdFn::Native(index)), _)
                        if hir::IN_ONE_INSTRUCTION.contains(&hir::NATIVES[*index as usize].symbol)
                            || hir::IN_PLACE.contains(&hir::NATIVES[*index as usize].symbol) =>
                    {
                        false
                    }
                    Rvalue::Call(hir::Callee::Std(function), _) => !matches!(
                        function,
                        hir::StdFn::RecoverEnter
                            | hir::StdFn::SpawnDetached
                            | hir::StdFn::WithinEnter
                            | hir::StdFn::WithinLeave
                            | hir::StdFn::WithinCatch
                            | hir::StdFn::LimitEnter
                            | hir::StdFn::LimitLeave
                            | hir::StdFn::ContextGet(_)
                            | hir::StdFn::ContextRestore
                            | hir::StdFn::RecoverEnd
                            | hir::StdFn::RecoverLeave
                            | hir::StdFn::RecoverCatch
                            | hir::StdFn::RecoverUnread
                            | hir::StdFn::UnwindHold
                            | hir::StdFn::PanicHeld
                            | hir::StdFn::UnwindResume
                            | hir::StdFn::DeferEnd
                            | hir::StdFn::CancelReturn
                            | hir::StdFn::CutCheckpoint
                            | hir::StdFn::DefersRan
                    ),
                    _ => true,
                }
        }
        Statement::Lend(_, place) | Statement::Retain(place) | Statement::Release(place) | Statement::Moved(place) => {
            checked(place)
        }
        _ => false,
    }
}

/// What `x = "{x}..."` appends to the string at `x`, a local or its
/// fields: text, and values whose `Display` runs no code of the program and
/// that do not read `x` again, which the string's own block may hold.
fn appended<'e>(
    value: &'e hir::Expr,
    local: LocalId,
    path: &[hir::PlaceStep],
    types: &Types,
) -> Option<&'e [hir::Segment]> {
    let hir::ExprKind::Interpolate(segments) = &value.kind else { return None };
    let (hir::Segment::Value(first), rest) = segments.split_first()? else { return None };
    let mut values = Vec::new();
    interpolated(rest, &mut values);
    let fits = values.iter().all(|value| plain(types, value.ty) && !rooted(value, local) && !changes(value, local));
    (first.ty == Ty::STRING && reads_place(first, local, path) && fits).then_some(rest)
}

/// Whether `expr` changes `local` or a part of it, as `change(var s)`: a
/// text that starts with `{s}` keeps what `s` held before (5.12), so it
/// cannot grow `s` in place.
fn changes(expr: &hir::Expr, local: LocalId) -> bool {
    let mut changes = false;
    hir::written(expr, &mut |root, _| changes |= root == local);
    changes
}

/// Whether `expr` reads the place at `local` and `path`, a path of fields.
fn reads_place(mut expr: &hir::Expr, local: LocalId, path: &[hir::PlaceStep]) -> bool {
    for step in path.iter().rev() {
        match (&expr.kind, step) {
            (hir::ExprKind::Field(base, index), hir::PlaceStep::Field(field)) if index == field => expr = base,
            _ => return false,
        }
    }
    matches!(expr.kind, hir::ExprKind::Local(id) if id == local)
}

/// Whether `expr` reads `local` or one of its fields.
fn rooted(mut expr: &hir::Expr, local: LocalId) -> bool {
    loop {
        match &expr.kind {
            hir::ExprKind::Field(base, _) => expr = base,
            hir::ExprKind::Local(id) => return *id == local,
            _ => return false,
        }
    }
}

/// Whether a value of `ty` is written into a text by no code of the program.
pub(crate) fn plain(types: &Types, ty: Ty) -> bool {
    matches!(
        types.kind(types.repr(ty)),
        TyKind::String | TyKind::Int(_) | TyKind::Byte | TyKind::Float(_) | TyKind::Bool | TyKind::Char
    )
}

/// The values an interpolation writes, those of the interpolations within
/// it included.
fn interpolated<'e>(segments: &'e [hir::Segment], values: &mut Vec<&'e hir::Expr>) {
    for segment in segments {
        match segment {
            hir::Segment::Text(_) => {}
            hir::Segment::Value(hir::Expr { kind: hir::ExprKind::Interpolate(inner), .. }) => {
                interpolated(inner, values)
            }
            hir::Segment::Value(value) => values.push(value),
        }
    }
}

/// Why `x = "..."`, a text that reads `x`, copies the whole of `x`'s text
/// rather than grow it in place (`appended`), and what to write that does;
/// none when it does not read `x`, or grows it.
fn copied_append(
    value: &hir::Expr,
    local: LocalId,
    path: &[hir::PlaceStep],
    types: &Types,
    name: &str,
) -> Option<String> {
    let hir::ExprKind::Interpolate(segments) = &value.kind else { return None };
    let mut values = Vec::new();
    interpolated(segments, &mut values);
    // An element of `local` too, which `rooted` leaves out.
    let reads = |mut expr: &hir::Expr| loop {
        match &expr.kind {
            hir::ExprKind::Field(base, _) | hir::ExprKind::Index(base, _) => expr = base,
            hir::ExprKind::Local(id) => return *id == local,
            _ => return false,
        }
    };
    if appended(value, local, path, types).is_some() || !values.iter().any(|value| reads(value)) {
        return None;
    }
    let copies = format!("copies the whole text of `{name}` at each turn");
    if path.iter().any(|step| !matches!(step, hir::PlaceStep::Field(_))) {
        return Some(format!(
            "{copies}: only a binding or its fields grow in place; build the text in a `var` and store it once"
        ));
    }
    let starts = matches!(segments.first(),
        Some(hir::Segment::Value(first)) if first.ty == Ty::STRING && reads_place(first, local, path));
    if !starts {
        return Some(format!(
            "{copies}: only a text that starts with `{{{name}}}` grows in place; to put pieces before it, collect them in an array and `join` it once"
        ));
    }
    if values[1..].iter().any(|value| rooted(value, local)) {
        return Some(format!("{copies}: the text reads `{name}` again after its start"));
    }
    if values[1..].iter().any(|value| changes(value, local)) {
        return Some(format!(
            "{copies}: a piece after its start changes `{name}`; compute that piece into a binding first"
        ));
    }
    let other = values[1..].iter().find(|value| !plain(types, value.ty))?;
    Some(format!(
        "{copies}: a `{}` is written by its `Display`, which could read `{name}` as it grows; make it a text first, `let text = \"{{value}}\"`, and append `{{text}}`",
        types.display(other.ty)
    ))
}

/// `x = if c { a } else { b }`, or a `match`, as `if c { x = a } else { x =
/// b }` when one of its arms appends to the text at `x` (`appended`): each
/// arm then grows it in place, where the value of the `if` would copy the
/// whole text in every arm, which in a loop costs the square of its length.
/// Only for a place of fields, the same before the condition and after it
/// (13.8), and only when every arm's value has the place's type or goes
/// elsewhere.
fn in_arms(value: &hir::Expr, local: LocalId, path: &[hir::PlaceStep], types: &Types) -> Option<hir::Expr> {
    if !matches!(value.kind, hir::ExprKind::If(..) | hir::ExprKind::Match(..))
        || !path.iter().all(|step| matches!(step, hir::PlaceStep::Field(_)))
    {
        return None;
    }
    let mut leaves = Vec::new();
    arm_values(value, &mut leaves);
    let fit = leaves.iter().all(|leaf| leaf.ty == value.ty);
    let appends = leaves.iter().any(|leaf| appended(leaf, local, path, types).is_some());
    (fit && appends).then(|| assigned_in(value, local, path))
}

/// The values that the arms of an `if` or a `match` give, through the
/// blocks, `if`s and `match`es within them, but for those that go elsewhere.
fn arm_values<'e>(value: &'e hir::Expr, leaves: &mut Vec<&'e hir::Expr>) {
    let block = |block: &'e hir::Block, leaves: &mut Vec<&'e hir::Expr>| {
        if let Some(tail) = block.tail.as_deref().filter(|_| block.ty != Ty::NEVER) {
            arm_values(tail, leaves);
        }
    };
    match &value.kind {
        _ if value.ty == Ty::NEVER => {}
        hir::ExprKind::If(_, then, otherwise) => {
            block(then, leaves);
            if let Some(otherwise) = otherwise {
                arm_values(otherwise, leaves);
            }
        }
        hir::ExprKind::Match(_, arms) => arms.iter().for_each(|arm| arm_values(&arm.body, leaves)),
        hir::ExprKind::Block(inner) => block(inner, leaves),
        _ => leaves.push(value),
    }
}

/// `value` with each of the values `arm_values` finds assigned to the place
/// where it is given, as a statement that `Builder::stmt` lowers.
fn assigned_in(value: &hir::Expr, local: LocalId, path: &[hir::PlaceStep]) -> hir::Expr {
    let block = |block: &hir::Block| match block.ty {
        Ty::NEVER => block.clone(),
        _ => hir::Block {
            stmts: block.stmts.clone(),
            tail: block.tail.as_deref().map(|tail| Box::new(assigned_in(tail, local, path))),
            ty: Ty::UNIT,
        },
    };
    let kind = match &value.kind {
        _ if value.ty == Ty::NEVER => return value.clone(),
        hir::ExprKind::If(condition, then, otherwise) => hir::ExprKind::If(
            condition.clone(),
            block(then),
            otherwise.as_deref().map(|otherwise| Box::new(assigned_in(otherwise, local, path))),
        ),
        hir::ExprKind::Match(scrutinee, arms) => hir::ExprKind::Match(
            scrutinee.clone(),
            arms.iter()
                .map(|arm| hir::Arm {
                    pattern: arm.pattern.clone(),
                    guard: arm.guard.clone(),
                    body: assigned_in(&arm.body, local, path),
                })
                .collect(),
        ),
        hir::ExprKind::Block(inner) => hir::ExprKind::Block(block(inner)),
        _ => {
            let assign =
                hir::Stmt::Assign { local, path: path.to_vec(), op: None, value: value.clone(), span: value.span };
            hir::ExprKind::Block(hir::Block { stmts: vec![assign], tail: None, ty: Ty::UNIT })
        }
    };
    hir::Expr { kind, ty: Ty::UNIT, span: value.span }
}

struct Waits {
    functions: Vec<Stops>,
    /// A caller may have entered a limit around any call, including
    /// through a function value. Admission can then wait (11.17).
    limits: bool,
    /// The program may put a stream of its own in the console's place, in
    /// which a print can wait.
    console: bool,
    /// The program starts tasks or processes, which what it lets go of may
    /// hold.
    tasks: bool,
    /// The program reads or writes a format over a stream, in which an event
    /// can wait. Without one, nothing cuts what JSON and MessagePack read and
    /// write.
    streams: bool,
    /// The program's `Display`s that write each type whose text a statement
    /// makes, which nothing else says that it calls.
    displays: HashMap<Ty, Vec<hir::FnId>>,
}

/// The types whose text a statement writes with their `Display`s.
fn written_types(rvalue: &Rvalue, place_ty: &dyn Fn(&Place) -> Ty) -> Vec<Ty> {
    match rvalue {
        Rvalue::Concat(pieces) => pieces
            .iter()
            .filter_map(|piece| match piece {
                Piece::Value(_, ty) => Some(*ty),
                _ => None,
            })
            .collect(),
        Rvalue::ArrayOp(hir::ArrayOp::Join, operands, _) => match &operands[0] {
            Operand::Copy(array) => vec![place_ty(array)],
            Operand::Const(_) => Vec::new(),
        },
        Rvalue::Reflect(hir::ReflectOp::Describe, ty, ..) => vec![*ty],
        _ => Vec::new(),
    }
}

/// The program's `Display`s that write a value of `ty`: its own, or those of
/// its parts.
fn displays_of(types: &Types, display: &HashMap<Ty, hir::FnId>, ty: Ty) -> Vec<hir::FnId> {
    let (mut found, mut seen, mut pending) = (Vec::new(), HashSet::from([ty]), vec![ty]);
    while let Some(ty) = pending.pop() {
        match display.get(&ty) {
            Some(&id) => found.push(id),
            None => pending.extend(types.shown_parts(ty).into_iter().filter(|&part| seen.insert(part))),
        }
    }
    found
}

impl Waits {
    /// Whether a cancelled task stops after a statement that writes a text, as
    /// after a call of the `Display`s that write it.
    fn writes(&self, rvalue: &Rvalue, place_ty: &dyn Fn(&Place) -> Ty) -> Stops {
        if self.displays.is_empty() {
            return Stops::Never;
        }
        let displays = written_types(rvalue, place_ty).into_iter().filter_map(|ty| self.displays.get(&ty)).flatten();
        displays.map(|id| self.functions[id.0 as usize]).max().unwrap_or(Stops::Never)
    }

    /// Whether any function may wait.
    fn any(&self) -> bool {
        self.functions.iter().any(|&stops| stops != Stops::Never)
    }

    /// Whether a statement may let go of a task or a process, and so wait for
    /// it (11.11; 19.2 of the library).
    fn lets_go_of_tasks(
        &self,
        types: &Types,
        held: crate::verify::Holders,
        statement: &Statement,
        place_ty: &dyn Fn(&Place) -> Ty,
    ) -> bool {
        self.tasks && crate::verify::waits_for_tasks(types, held, statement, place_ty)
    }

    /// Whether a cancelled task stops as it comes back from `callee`.
    fn stops(&self, callee: hir::Callee) -> Stops {
        match callee {
            hir::Callee::Fn(id) => self.functions[id.0 as usize],
            hir::Callee::Std(f) if f.prints() && !self.console => Stops::Never,
            hir::Callee::Std(hir::StdFn::CutCheckpoint) if !self.streams => Stops::Never,
            hir::Callee::Std(f) => f.stops(),
            _ => Stops::Never,
        }
    }
}

/// Which functions may wait and end early when their task is cancelled
/// (11.15): those that use such an operation, call a function value, or
/// call a function that may. One that only gives something out, or lets go of
/// a task or a process it waits for, stops its caller where that wait was cut,
/// and so does one with a `recover` that may have tasks, from which a cancel goes on
/// past their panic (15.9): it or one that it calls starts some, and so may what C
/// calls.
/// In a live build, a frame of older code may be within a limit that the new
/// code no longer enters, and calls the new code: its spawns may wait for a
/// place as if the new code entered one.
fn waiting(
    bodies: &[Body],
    types: &Types,
    display: &HashMap<Ty, hir::FnId>,
    held: crate::verify::Holders,
    live: bool,
) -> Waits {
    let calls_one = |is: fn(hir::StdFn) -> bool| {
        live || bodies.iter().flat_map(|b| &b.blocks).flat_map(|b| &b.stmts).any(
            |s| matches!(s, Statement::Assign(_, r, _) if matches!(**r, Rvalue::Call(hir::Callee::Std(f), _) if is(f))),
        )
    };
    let mut waits = Waits {
        functions: vec![Stops::Never; bodies.len()],
        limits: calls_one(|f| matches!(f, hir::StdFn::LimitEnter)),
        console: calls_one(|f| matches!(f, hir::StdFn::ConsoleSet(_))),
        tasks: live
            || bodies
                .iter()
                .flat_map(|b| &b.blocks)
                .flat_map(|b| &b.stmts)
                .any(|s| matches!(s, Statement::Assign(_, r, _) if matches!(**r, Rvalue::Spawn(..))))
            || calls_one(|f| matches!(f, hir::StdFn::Process(hir::ProcessFn::Start))),
        streams: calls_one(|f| {
            matches!(f, hir::StdFn::Native(index)
                if hir::FORMATS_OVER_STREAMS.contains(&hir::NATIVES[index as usize].symbol))
        }),
        displays: HashMap::new(),
    };
    let mut calls = vec![Vec::new(); bodies.len()];
    // Those with a `recover`, and those that may start a task of one around them.
    let (mut catches, mut starts) = (vec![false; bodies.len()], vec![live; bodies.len()]);
    for (index, body) in bodies.iter().enumerate() {
        let place_ty = |place: &Place| body.place_ty(types, place);
        let mut statements = body.blocks.iter().flat_map(|b| &b.stmts);
        if statements.any(|s| waits.lets_go_of_tasks(types, held, s, &place_ty)) {
            waits.functions[index] = Stops::WhenCut;
        }
        let rvalues = body.blocks.iter().flat_map(|b| &b.stmts).filter_map(|s| match s {
            Statement::Assign(_, rvalue, _) => Some(&**rvalue),
            _ => None,
        });
        for rvalue in rvalues {
            catches[index] |= matches!(rvalue, Rvalue::Call(hir::Callee::Std(hir::StdFn::RecoverCatch), _));
            starts[index] |= match rvalue {
                Rvalue::Spawn(_, _, detached) => !detached,
                Rvalue::Call(hir::Callee::Extern(_), _) => waits.tasks,
                _ => false,
            };
            let stops = match rvalue {
                Rvalue::Call(hir::Callee::Fn(id), _) => {
                    calls[index].push(id.0 as usize);
                    Stops::Never
                }
                Rvalue::Call(callee, _) => waits.stops(*callee),
                // A detached task takes no place: its spawn never waits.
                Rvalue::Spawn(_, _, false) if waits.limits => Stops::AtEachCall,
                Rvalue::CallIndirect(..) | Rvalue::Select(..) => Stops::AtEachCall,
                Rvalue::TaskOp(op, ..) if op.waits() => Stops::AtEachCall,
                _ => Stops::Never,
            };
            waits.functions[index] = waits.functions[index].max(stops);
            // The text of an array, a record or an error calls the `Display`s
            // of what it holds.
            if !display.is_empty() {
                for ty in written_types(rvalue, &place_ty) {
                    let displays = waits.displays.entry(ty).or_insert_with(|| displays_of(types, display, ty));
                    calls[index].extend(displays.iter().map(|id| id.0 as usize));
                }
            }
        }
    }
    loop {
        let mut changed = false;
        for (index, calls) in calls.iter().enumerate() {
            let mut of_calls = calls.iter().map(|&c| waits.functions[c]).max().unwrap_or(Stops::Never);
            if !starts[index] && calls.iter().any(|&c| starts[c]) {
                (starts[index], changed) = (true, true);
            }
            if starts[index] && catches[index] {
                of_calls = of_calls.max(Stops::WhenCut);
            }
            if of_calls > waits.functions[index] {
                waits.functions[index] = of_calls;
                changed = true;
            }
        }
        if !changed {
            return waits;
        }
    }
}

#[derive(Clone)]
struct LoopCx {
    break_to: BlockId,
    continue_to: BlockId,
    scope_depth: usize,
    frame_depth: usize,
}

/// Where a union has a type.
enum Member {
    /// The union is that type: its other members are type parameters that
    /// add none.
    Whole,
    One(u32),
    /// The type is a union, or `Never`, which has none.
    Many(Vec<u32>),
}

/// How what a union holds goes into another (`Builder::retag`).
#[derive(Clone, Copy, PartialEq)]
enum Payload {
    Moved,
    Copied,
    /// Counted while a `ref` binding observes it, `Copy` or not: where it is
    /// neither changes nor is given away meanwhile (14.1).
    Lent,
}

/// One action of leaving a scope.
/// What a `recover` or a `within` stops (15.9, 11.17), and how it reads
/// what stopped it.
#[derive(Clone, Copy)]
enum Catch<'h> {
    Recover(&'h hir::Expr),
    Within(&'h hir::Expr, &'h hir::Expr),
}

#[derive(Clone)]
enum Exit {
    Release(Local),
    /// The call of a registered `defer` (13.7), and the local of its closure.
    Defer(Rc<hir::Expr>, Local),
    /// The end of a `recover` block (15.9).
    Recover,
    /// The end of a `within` block (11.17).
    Within,
    /// The end of a `within tasks.limit(n)` block (11.17).
    Limit,
    /// The end of a `with`: the contexts its local saved come back (11.16).
    Restore(Local),
    /// In a debug build, the end of a binding that refers to an element, which may
    /// move or go from then on: the debugger shows it no more.
    Ended(Local),
}

/// Where a statement starts again: its first block, how many scopes and
/// frames were open there and how many temporaries the last had, and
/// whether it moved a binding away since, which it could not do again.
#[derive(Clone, Copy)]
struct Again {
    block: BlockId,
    /// The statement's span, which code made for it, as the call that
    /// holds its panic, is at: codegen starts each block at no line.
    span: Span,
    scopes: usize,
    /// How much the scope around it had to let go of, and how much was on its
    /// way out: what came since is the statement's.
    exits: usize,
    in_hand: usize,
    frames: usize,
    temps: usize,
    moved: bool,
}

/// A binding that an expression may change or give away, or in the body of a
/// closure one of its captures, which are fields of the closure.
type Changed = (LocalId, Option<u32>);

/// What was open around a point that an entry runs or goes on at
/// (`Builder::catch_up_entries`), as in the fields of the builder.
#[derive(Clone)]
struct Around {
    scopes: Vec<Vec<Exit>>,
    frames: Vec<Vec<(Local, usize)>>,
    loops: Vec<LoopCx>,
    recovers: Vec<(usize, usize, BlockId)>,
    in_hand: Vec<Local>,
}

struct Builder<'a> {
    /// The entries a patch asks for, and what the bindings they run give.
    entries: Option<&'a crate::live::Entries>,
    lets: HashMap<u32, hir::Stmt>,
    /// What was open around the points they run and those they go on at, and
    /// whether one is being lowered, whose statements are no points.
    around: HashMap<u32, Around>,
    entering: bool,
    types: &'a Types,
    function: &'a hir::Function,
    functions: &'a [hir::Function],
    debug: bool,
    /// The fields of each context whose initial values are computed.
    computed: &'a [u64],
    /// `hir::Program::by_events`.
    by_events: &'a HashSet<Span>,
    /// The level of processor the code is for.
    level: &'a crate::target::Cpu,
    locals: Vec<Ty>,
    names: Vec<Option<String>>,
    blocks: Vec<(Vec<Statement>, Option<Terminator>)>,
    current: BlockId,
    /// The block that comes after the last one that ended, which nothing
    /// leads to until code goes on there.
    ended: Option<BlockId>,
    /// A template or an override expanded into this function has a
    /// source scope of its own, just like an inlined call.
    templates: Vec<Inlined>,
    template: Option<u32>,
    sources: Vec<Option<u32>>,
    hir_locals: Vec<Option<Local>>,
    argument_places: HashMap<LocalId, Place>,
    /// What leaving each lexical scope does, in reverse order: release
    /// owned bindings and run `defer` cleanups.
    scopes: Vec<Vec<Exit>>,
    /// Owned temporaries per statement or conditional region, each with how
    /// many scopes are open around it: a way out of several lets go of it
    /// after those opened since, as one out of a `for` does with the
    /// elements left.
    frames: Vec<Vec<(Local, usize)>>,
    loops: Vec<LoopCx>,
    ret: Option<Local>,
    /// Which functions may wait, once known; `None` lowers without
    /// cancellation points.
    waits: Option<&'a Waits>,
    /// Whether its callers ask if a cancel ended it.
    asked: bool,
    /// The end of the statement being lowered, or of the last one of a block
    /// that ends: where a task waits for what a release lets go of.
    ending: Span,
    /// Inside the lowering of a cleanup, which has no cancellation points.
    cleaning: usize,
    /// How many waits it lowered, each followed by its check, which an
    /// entry of a live build cannot run again (`Point::waits`).
    waited: usize,
    /// Whether the build is a live one.
    live: bool,
    /// In a live build, the function itself, which a restarted frame calls
    /// again; and its parameters.
    restart: Option<hir::FnId>,
    params: Vec<Local>,
    /// Whether the outermost scope is the parameters the function owns.
    owns_parameters: bool,
    /// In a live build: the points, where each local comes from, the
    /// statement being lowered, and how many blocks each statement has
    /// lowered and locals each has made.
    points: Vec<Point>,
    origins: Vec<Origin>,
    /// In a live build, where a frame that restarts or moves gives what it
    /// was called with to the call that takes over: the block, and the
    /// statement there.
    hands_over: Vec<(BlockId, usize)>,
    /// In a live build, the statement being lowered: where it starts
    /// again after a wait the runtime ends for a reload (toolchain 7.10).
    again: Option<Again>,
    /// The same of the statements around that one, from the outermost, and
    /// none where no way goes back.
    outer: Vec<Option<Again>>,
    pauses: Vec<(Span, bool)>,
    /// Where each statement starts, and the ways each branch can go, for
    /// coverage.
    starts: Vec<(BlockId, usize, Span)>,
    loop_spans: Vec<Span>,
    ways: Vec<Way>,
    path: Vec<u32>,
    blocks_of: HashMap<Vec<u32>, u32>,
    made_by: HashMap<Vec<u32>, u32>,
    /// Inside what a `defer` runs on the way out of a scope.
    deferring: u32,
    /// The ways of a held panic, made once for each state of the statement.
    held_panics: HashMap<(BlockId, BlockId, usize, usize), BlockId>,
    /// The temporary a `match` arm's bindings take their values from,
    /// rather than copy them: the arm has no guard, so the match uses
    /// nothing of it after them.
    moving: Option<Local>,
    /// The bindings of the arm being lowered that took their values so, and
    /// where from: a guard that is false gives them back, tagged again as the
    /// union given when the binding has a part of it (`retag`).
    taken: Vec<(Local, Place, Option<Ty>)>,
    /// The arrays whose remainder a pattern took so, and where it starts:
    /// their own hold on its elements goes once the arm is chosen.
    rests: Vec<(Place, usize)>,
    /// Whether the program has a `recover`: then a statement that may panic
    /// is followed by a check that unwinds to the nearest one (15.9).
    recovering: bool,
    /// What of the program's function values and reflected values may hold
    /// a task, whose release may then give a panic the task ended with.
    held: crate::verify::Holders,
    /// The locals given a counted copy of what something else holds, and
    /// those given a value of their own, or that may be: each `var`
    /// (`lets_go_of_a_copy`).
    copies: HashSet<Local>,
    owners: HashSet<Local>,
    /// The values on their way out of a frame or a scope, given to a local
    /// that nothing owns yet while what the frame or the scope holds is let
    /// go of, as a `return`'s or a branch's value: a panic or a cancellation
    /// that comes meanwhile lets go of them too.
    in_hand: Vec<Local>,
    /// Whether the function is the standard library's.
    library: bool,
    /// Whether the scopes being left give a value.
    giving: bool,
    /// The `recover` blocks being lowered, innermost last: how many scopes
    /// and frames were open outside it, and where it stops a panic.
    recovers: Vec<(usize, usize, BlockId)>,
    /// The cleanups that unwind from each state of the scopes and frames,
    /// made once each.
    unwinds: HashMap<Vec<u64>, BlockId>,
    /// What `tondo optimizations` is told of the source, by where it is.
    remarks: Vec<(Span, String)>,
}

#[allow(clippy::too_many_arguments)]
fn lower_function(
    types: &Types,
    function: &hir::Function,
    functions: &[hir::Function],
    debug: bool,
    waits: Option<&Waits>,
    asked: bool,
    live: bool,
    restart: Option<hir::FnId>,
    recovering: bool,
    held: crate::verify::Holders,
    computed: &[u64],
    by_events: &HashSet<Span>,
    library: bool,
    entries: Option<&crate::live::Entries>,
    level: &crate::target::Cpu,
) -> Body {
    let mut b = Builder {
        types,
        function,
        entries,
        lets: HashMap::new(),
        around: HashMap::new(),
        entering: false,
        functions,
        debug,
        computed,
        by_events,
        level,
        locals: Vec::new(),
        names: Vec::new(),
        blocks: Vec::new(),
        current: BlockId(0),
        ended: None,
        templates: Vec::new(),
        template: None,
        sources: Vec::new(),
        hir_locals: vec![None; function.locals.len()],
        argument_places: HashMap::new(),
        scopes: Vec::new(),
        frames: vec![Vec::new()],
        loops: Vec::new(),
        ret: None,
        waits,
        asked,
        ending: Span::new(function.span.end, function.span.end),
        cleaning: 0,
        waited: 0,
        live,
        restart,
        params: Vec::new(),
        owns_parameters: false,
        points: Vec::new(),
        hands_over: Vec::new(),
        origins: Vec::new(),
        again: None,
        outer: Vec::new(),
        pauses: Vec::new(),
        starts: Vec::new(),
        loop_spans: Vec::new(),
        ways: Vec::new(),
        path: Vec::new(),
        blocks_of: HashMap::new(),
        made_by: HashMap::new(),
        deferring: 0,
        held_panics: HashMap::new(),
        moving: None,
        taken: Vec::new(),
        rests: Vec::new(),
        recovering,
        held,
        copies: HashSet::new(),
        owners: HashSet::new(),
        in_hand: Vec::new(),
        library,
        giving: false,
        recovers: Vec::new(),
        unwinds: HashMap::new(),
        remarks: Vec::new(),
    };
    // A live build's first block is where a frame from the old code comes
    // in, which `osr_entry` fills once the points are known.
    b.current = b.new_block();
    let params: Vec<Local> = function.params.iter().map(|&p| b.bind(p)).collect();
    for (index, &param) in params.iter().enumerate() {
        b.origins[param.0 as usize] = Origin::Param(index as u32);
    }
    b.params = params.clone();
    // The parameters the function owns (8.10) are its outermost scope's: a
    // way out lets go of them last, after what the body holds and defers.
    let mut takes: Vec<bool> = params
        .iter()
        .zip(&function.modes)
        .map(|(&param, &mode)| owns_argument(types, mode, b.locals[param.0 as usize]))
        .collect();
    b.owns_parameters = takes.contains(&true);
    if b.owns_parameters {
        let owned = params.iter().zip(&takes).filter(|&(_, &own)| own);
        b.scopes.push(owned.map(|(&param, _)| Exit::Release(param)).collect());
    } else {
        takes.clear();
    }
    let osr = restart.map(|_| b.new_local(Ty::INT));
    let start = b.new_block();
    b.terminate(Terminator::Goto(start));
    b.switch_to(start);
    if function.result != Ty::UNIT && function.result != Ty::NEVER {
        b.ret = Some(b.new_local(function.result));
    }
    // One written `_` goes before the body, as `_ = value` lets go at once.
    // It stays in the scope, empty by then, for a live frame that comes from
    // code that named it and still holds it.
    for ((&param, id), &own) in params.iter().zip(&function.params).zip(&takes) {
        let written = &function.locals[id.0 as usize];
        if own && written.name == "_" {
            b.ends_at(written.span);
            b.in_frame(|b| {
                let given = b.new_local(written.ty);
                b.assign(Place::local(given), Rvalue::Use(Operand::local(param)), written.span);
                b.own(given);
                b.push(Statement::Clear(param));
            });
        }
    }
    let value = b.block(&function.body);
    if function.body.ty != Ty::NEVER {
        let span = function.body.tail.as_ref().map_or(Span::default(), |tail| tail.span);
        b.emit_return(value, span);
    }
    if let Some(osr) = osr {
        b.osr_entry(osr, start);
    }
    let blocks: Vec<BlockData> = b
        .blocks
        .into_iter()
        .map(|(stmts, terminator)| BlockData { stmts, terminator: terminator.unwrap_or(Terminator::Unreachable) })
        .collect();
    let mut points = b.points;
    if osr.is_some() {
        // What each statement that declares bindings reads, from its code to
        // where the next statement starts.
        let starts: Vec<u32> = points.iter().map(|point| point.begins.0).collect();
        for (index, point) in points.iter_mut().enumerate().filter(|(_, point)| !point.binds.is_empty()) {
            // Entries come last, with the blocks of the points they enter.
            let next = starts.get(index + 1).copied().filter(|&next| next >= point.continues.0);
            let end = next.unwrap_or(blocks.len() as u32);
            let mut used = Vec::new();
            for block in &blocks[point.continues.0 as usize..(end as usize).min(blocks.len())] {
                let mut defined = Vec::new();
                let reading = block.stmts.iter().filter(|statement| !matches!(statement, Statement::Release(_)));
                reading.for_each(|statement| statement_locals(statement, &mut used, &mut defined));
            }
            let named = used.iter().filter_map(|local| match &b.origins[local.0 as usize] {
                Origin::Named(name) if !point.binds.contains(name) => Some(name.clone()),
                _ => None,
            });
            point.reads = named.collect();
            point.reads.sort();
            point.reads.dedup();
        }
        let live = crate::mir::live_in(&blocks, b.locals.len());
        for point in &mut points {
            point.state = live[point.continues.0 as usize]
                .iter()
                .copied()
                .filter(|local| !params.contains(local) && Some(*local) != osr)
                .collect();
        }
        // A `Copy` value is never given away, but for the parts that a pattern
        // takes out of a temporary, and few functions hold another.
        let moves = |ty: Ty| types.needs_drop(ty) && !types.is_copy(ty);
        let moves: Vec<bool> = b.locals.iter().map(|&ty| moves(ty)).collect();
        let mut leaves = moves.clone();
        for statement in blocks.iter().flat_map(|block| &block.stmts) {
            if let Statement::Moved(place) = statement {
                leaves[place.local.0 as usize] = true;
            }
        }
        if points.iter().flat_map(|point| &point.state).chain(&params).any(|local| leaves[local.0 as usize]) {
            let named = b.origins.iter().map(|origin| !matches!(origin, Origin::Made(..))).collect();
            let read = crate::mir::needed_in(&blocks, b.locals.len(), Some(named));
            let gone = crate::mir::gone_in(&blocks, b.locals.len(), false);
            let holed = crate::mir::gone_in(&blocks, b.locals.len(), true);
            let has = |bits: &[u64], local: Local| bits[local.0 as usize / 64] & (1 << (local.0 % 64)) != 0;
            for point in &mut points {
                let at = point.continues.0 as usize;
                for &local in point.state.iter().filter(|local| leaves[local.0 as usize]) {
                    if !moves[local.0 as usize] {
                        point.spent.extend(has(&holed[at], local).then_some(local));
                    } else if has(&gone[at], local) {
                        point.gone.push(local);
                    } else if has(&holed[at], local) {
                        point.holed.push(local);
                    }
                    if !has(&read[at], local) {
                        point.unread.push(local);
                    }
                }
            }
        }
    }
    if osr.is_some() {
        arguments_at(types, &mut points, &blocks, &params, &takes, &b.locals, &b.names, &b.origins, &b.hands_over);
    }
    let mut body = Body {
        name: function.name.clone(),
        notes: Vec::new(),
        remarks: Vec::new(),
        locals: b.locals,
        framed: Vec::new(),
        names: b.names,
        scoped: Vec::new(),
        split: Vec::new(),
        parts: Vec::new(),
        arguments: Vec::new(),
        params,
        loans: function
            .modes
            .iter()
            .map(|mode| matches!(mode, crate::ast::Mode::Mut | crate::ast::Mode::Var))
            .collect(),
        ret: b.ret,
        result: function.result,
        blocks,
        osr,
        points,
        origins: b.origins,
        pauses: b.pauses,
        span: function.span,
        starts: b.starts,
        loop_spans: b.loop_spans,
        ways: b.ways,
        inlined: b.templates,
        scopes: b.sources,
        needs: function.needs,
        widest: false,
        lasting: None,
        takes,
        inlined_takes: Vec::new(),
        region: Vec::new(),
        loops: Vec::new(),
        copy_of: None,
        given: Vec::new(),
        region_calls: Vec::new(),
        growable: Vec::new(),
    };
    for (span, text) in b.remarks {
        crate::mir_text::remark(&mut body, span, "heap", || text);
    }
    body
}

/// What a frame may have given away of what the function owns, at each of its
/// points, and what the code from there on reads of it: its parameters, and
/// what a closure captured. `hands_over` is where a frame that restarts or
/// moves passes them all on, which reads none.
#[allow(clippy::too_many_arguments)]
fn arguments_at(
    types: &Types,
    points: &mut [Point],
    blocks: &[BlockData],
    params: &[Local],
    takes: &[bool],
    locals: &[Ty],
    names: &[Option<String>],
    origins: &[Origin],
    hands_over: &[(BlockId, usize)],
) {
    let owned = Argument::owned(types, params, takes, locals, names);
    if owned.is_empty() {
        return;
    }
    // Each capture stands as a local of its own, after the function's.
    let part = |capture: u32| Local(locals.len() as u32 + capture);
    let captured = owned.iter().filter_map(|argument| argument.capture).max().map_or(0, |last| last as usize + 1);
    let stands = |argument: &Argument| argument.capture.map_or(params[argument.param as usize], part);
    let mut blocks = blocks.to_vec();
    for &(block, at) in hands_over {
        blocks[block.0 as usize].stmts.truncate(at);
        blocks[block.0 as usize].terminator = Terminator::Unreachable;
    }
    if captured > 0 {
        let mut apart = |place: &mut Place| {
            if place.local == params[0]
                && let Some(&Proj::Field(capture)) = place.path.first()
                && (capture as usize) < captured
            {
                place.local = part(capture);
                place.path.remove(0);
            }
        };
        for block in &mut blocks {
            for statement in &mut block.stmts {
                crate::inline::visit_statement(statement, &mut apart);
                if let Statement::Moved(place) = statement
                    && place.path.is_empty()
                {
                    *statement = Statement::Clear(place.local);
                }
            }
            crate::inline::visit_terminator(&mut block.terminator, &mut apart);
        }
    }
    let count = locals.len() + captured;
    let mut named: Vec<bool> = origins.iter().map(|origin| !matches!(origin, Origin::Made(..))).collect();
    named.resize(count, true);
    let read = crate::mir::needed_in(&blocks, count, Some(named));
    let gone = crate::mir::gone_in(&blocks, count, false);
    for point in points {
        let at = point.continues.0 as usize;
        let among = |bits: &[u64]| -> Vec<Argument> {
            let has = |local: Local| bits[local.0 as usize / 64] & (1 << (local.0 % 64)) != 0;
            owned.iter().filter(|argument| has(stands(argument))).copied().collect()
        };
        (point.given, point.needs) = (among(&gone[at]), among(&read[at]));
    }
}

/// Whether a function owns what it is given for a parameter: a value that
/// is not `Copy`, passed as one and not lent (8.10).
fn owns_argument(types: &Types, mode: crate::ast::Mode, ty: Ty) -> bool {
    mode == crate::ast::Mode::Value && types.needs_drop(ty) && !types.is_copy(ty)
}

impl Builder<'_> {
    fn needs_drop(&self, ty: Ty) -> bool {
        self.types.needs_drop(ty)
    }

    /// Whether a statement only computes with floats, which never panics:
    /// their arithmetic, and the functions of `std.math` the processor
    /// computes.
    fn computes_floats(&self, statement: &Statement) -> bool {
        let Statement::Assign(place, rvalue, _) = statement else { return false };
        let plain = |operand: &Operand| match operand {
            Operand::Copy(place) => !place.path.iter().any(|p| matches!(p, Proj::Index(..))),
            Operand::Const(_) => true,
        };
        let float = matches!(self.types.kind(self.place_ty(place)), TyKind::Float(_));
        plain(&Operand::Copy(place.clone()))
            && match &**rvalue {
                Rvalue::Binary(_, a, b) => float && plain(a) && plain(b),
                Rvalue::Unary(_, a) => float && plain(a),
                Rvalue::Call(hir::Callee::Std(hir::StdFn::Native(index)), arguments) => {
                    arguments.iter().all(plain)
                        && matches!(
                            hir::NATIVES[*index as usize].symbol,
                            "tondo_rt_math_sqrt"
                                | "tondo_rt_math_floor"
                                | "tondo_rt_math_ceil"
                                | "tondo_rt_math_trunc"
                                | "tondo_rt_math_round"
                        )
                }
                _ => false,
            }
    }

    fn place_ty(&self, place: &Place) -> Ty {
        place.path.iter().fold(self.locals[place.local.0 as usize], |ty, &proj| project(self.types, ty, proj))
    }

    fn new_local(&mut self, ty: Ty) -> Local {
        self.locals.push(ty);
        self.names.push(None);
        // What a `defer` runs on the way out is not counted: a statement's
        // values keep their places when a `defer` is written above it.
        let made = self.made_by.entry(self.path.clone()).or_insert(0);
        let ordinal = if self.deferring > 0 { u32::MAX } else { *made };
        self.origins.push(Origin::Made(self.path.clone(), ordinal));
        *made += u32::from(self.deferring == 0);
        Local(self.locals.len() as u32 - 1)
    }

    fn bind(&mut self, id: LocalId) -> Local {
        if let Some(local) = self.hir_locals[id.0 as usize] {
            return local;
        }
        let declared = &self.function.locals[id.0 as usize];
        let local = self.new_local(declared.ty);
        // The compiler's own are `_` and `<...>`.
        if declared.name != "_" && !declared.name.starts_with('<') {
            self.names[local.0 as usize] = Some(declared.name.clone());
            self.origins[local.0 as usize] = Origin::Named(declared.name.clone());
        }
        // A `var` may be given a value of its own in more ways than a store.
        if declared.mutable {
            self.owners.insert(local);
        }
        self.hir_locals[id.0 as usize] = Some(local);
        local
    }

    fn new_block(&mut self) -> BlockId {
        if self.template.is_some() {
            self.sources.resize(self.blocks.len(), None);
            self.sources.push(self.template);
        }
        self.blocks.push((Vec::new(), None));
        BlockId(self.blocks.len() as u32 - 1)
    }

    fn switch_to(&mut self, block: BlockId) {
        self.current = block;
    }

    /// A statement the program wrote starts to run here.
    fn start(&mut self, span: Span) {
        if span != Span::default() {
            let at = self.blocks[self.current.0 as usize].0.len();
            self.starts.push((self.current, at, span));
        }
    }

    /// A way of a branch, which starts here, or at the start of `block`.
    fn way(&mut self, block: Option<BlockId>, branch: Span, span: Span, label: &'static str) {
        let (block, at) = match block {
            Some(block) => (block, 0),
            None => (self.current, self.blocks[self.current.0 as usize].0.len()),
        };
        self.ways.push(Way { block, at, branch, span, label });
    }

    fn push(&mut self, stmt: Statement) {
        let check = self.recovering
            && self.cleaning == 0
            && (may_panic(self.types, &|place| self.place_ty(place), &stmt) || self.rethrows(&stmt))
            && !self.computes_floats(&stmt);
        let releases = self.cleaning == 0
            && self
                .waits
                .is_some_and(|w| w.lets_go_of_tasks(self.types, self.held, &stmt, &|place| self.place_ty(place)));
        let block = self.current.0 as usize;
        self.blocks[block].0.push(stmt);
        let after = self.blocks[block].0.len();
        if check {
            self.unwind_check();
        }
        // The wait for the task or the process let go of, which a cancel ends
        // (11.15).
        if releases {
            self.cancellation_point_after(Span::default(), Stops::WhenCut, false, |_| {});
            // A release has no place of its own: the check after it says it
            // (`mir::release_place`).
            if let Some(Statement::Assign(_, _, span)) = self.blocks[block].0.get_mut(after) {
                *span = self.ending;
            }
        }
    }

    /// Whether a statement may give a panic another task ended with: it lets
    /// go of a task no one waited for, waits for one, or ends a `recover`
    /// whose task panicked (15.9). So may what a deadline or an alarm that
    /// ends its wait starts to unwind, as the release of a process.
    fn rethrows(&self, statement: &Statement) -> bool {
        // A `recover`'s end asks with its own result.
        let ends = matches!(statement, Statement::Assign(_, rvalue, _)
            if matches!(**rvalue, Rvalue::Call(hir::Callee::Std(hir::StdFn::RecoverEnd), _)));
        !ends && crate::verify::rethrower(self.types, self.held, statement, &|place| self.place_ty(place)).is_some()
    }

    /// After a statement that may panic: whether it did, and if so, the
    /// way to the nearest `recover` (15.9).
    fn unwind_check(&mut self) {
        let hears = if self.gives_unowned() || self.lets_go_of_a_copy() || self.returned_in_a_live_build() {
            Hears::Own
        } else if self.undone_later() {
            Hears::Later
        } else {
            Hears::All
        };
        self.unwind_check_that(hears);
    }

    fn unwind_check_that(&mut self, hears: Hears) {
        // The unwinding's way is made after it is known what the check hears,
        // which the scopes and frames it releases say.
        let unwind = self.unwind_target();
        let unwind = self.held_panic(unwind);
        let asked = self.new_local(Ty::BOOL);
        let check = Statement::Assign(Place::local(asked), Box::new(Rvalue::Unwinding(hears)), Span::default());
        self.blocks[self.current.0 as usize].0.push(check);
        let next = self.new_block();
        self.terminate(Terminator::Branch(Operand::local(asked), unwind, next));
        self.switch_to(next);
    }

    /// Whether the statement just made did what only a `defer` that the code
    /// registers next undoes: an operation of an atomic that writes, or a call of
    /// C. Any of the library's counts too, as it may be on its way to give what
    /// needs a call of its own to end, as a server, and the program then waits
    /// for no more of it than of a call of C. If it did not panic, it is done: a
    /// panic of a task of the `recover` waits for the next check (`Hears::Later`).
    /// A swap or an exchange that changed nothing takes that panic itself, as a
    /// loop may wait with one for ever.
    ///
    /// Not where something is let go of, the library's too: that may be a task that
    /// panicked before, whose panic its `recover` has, and only this check stops a
    /// block that counts on it.
    fn undone_later(&self) -> bool {
        let Some(Statement::Assign(_, rvalue, _)) = self.blocks[self.current.0 as usize].0.last() else {
            return false;
        };
        if self.library {
            return true;
        }
        match &**rvalue {
            Rvalue::TaskOp(hir::TaskOp::Atomic(op), ..) => *op != hir::AtomicOp::Load,
            Rvalue::Call(hir::Callee::Extern(_), _) => true,
            Rvalue::CallIndirect(Operand::Copy(callee), _) => {
                matches!(self.types.kind(self.place_ty(callee)), TyKind::CFn(..))
            }
            _ => false,
        }
    }

    /// Whether the statement just made is a call of compiled code in a live
    /// build. In the others such a call that returns needs no check, as its
    /// panic goes to the unwinding itself (`try_call`): that of a task of the
    /// `recover` waits for the next statement that asks, by when the caller
    /// has registered the `defer` that undoes what the function did. A live
    /// build calls through the function's place, and its check says the same:
    /// only whether the callee unwinds.
    fn returned_in_a_live_build(&self) -> bool {
        self.live
            && matches!(self.blocks[self.current.0 as usize].0.last(), Some(Statement::Assign(_, rvalue, _))
                if matches!(**rvalue, Rvalue::Call(hir::Callee::Fn(_), _) | Rvalue::CallIndirect(..) | Rvalue::CallOsr(..)))
    }

    /// Whether the statement just made let go of a counted copy, as of a
    /// binding of a pattern. The check after it is there for a function value
    /// that may hold a task, as some closure of the program does. Most often
    /// what it was copied from still holds the value and no task goes with
    /// it; when it does not, the release makes the panic of the one that goes
    /// the running task's own, which `Hears::Own` sees. With a full check,
    /// what the code did before, for a `defer` registered next to undo, would
    /// be left when a task of the `recover` panics. A loop that starts tasks
    /// and keeps them in function values lets go of a value of its own too,
    /// whose check is full.
    fn lets_go_of_a_copy(&self) -> bool {
        matches!(self.blocks[self.current.0 as usize].0.last(), Some(Statement::Release(place))
            if place.path.is_empty() && self.copies.contains(&place.local) && !self.owners.contains(&place.local))
    }

    /// Whether the statement just made gave a counted value to a local that
    /// the unwinding's way from here does not release, being in none of the
    /// scopes and frames it releases: a callee that panicked leaves it zeros,
    /// but a panic of a task of the `recover`, or a passed deadline, that
    /// the check delivered would drop it whole with its count. The check
    /// then answers only for the task's own unwinding (`Hears::Own`), and
    /// leaves the other to the next check, by when the value is the frame's.
    fn gives_unowned(&self) -> bool {
        let Some(Statement::Assign(place, rvalue, _)) = self.blocks[self.current.0 as usize].0.last() else {
            return false;
        };
        // What a case of a `select` took is its arm's, which comes later.
        if let Rvalue::Select(cases, ..) = &**rvalue {
            return cases.iter().any(|case| self.needs_drop(self.locals[case.out.0 as usize]));
        }
        if !place.path.is_empty() || matches!(**rvalue, Rvalue::Use(_)) {
            return false;
        }
        let result = place.local;
        if !self.needs_drop(self.locals[result.0 as usize]) {
            return false;
        }
        let (scope_depth, frame_depth) = self.recovers.last().map_or((0, 0), |&(scopes, frames, _)| (scopes, frames));
        let released = self.frames[frame_depth..].iter().flatten().any(|&(local, _)| local == result)
            || self.scopes[scope_depth..]
                .iter()
                .flatten()
                .any(|exit| matches!(exit, Exit::Release(local) if *local == result));
        !released
    }

    /// In a live build, the way of a panic through this statement: it may
    /// wait for the code to change, and then the statement starts again, with
    /// all the frame has, on the new code; or go on by `unwind`.
    fn held_panic(&mut self, unwind: BlockId) -> BlockId {
        let Some(again) = self.restart.and_then(|_| self.whole_statement()) else { return unwind };
        let key = (unwind, again.block, self.frames.iter().flatten().count(), self.scopes.iter().flatten().count());
        if let Some(&block) = self.held_panics.get(&key) {
            return block;
        }
        let current = self.current;
        let block = self.new_block();
        self.switch_to(block);
        self.cleaning += 1;
        let held = self.new_local(Ty::BOOL);
        let call = Rvalue::Call(hir::Callee::Std(hir::StdFn::PanicHeld), Vec::new());
        // The frame waits at the statement whose panic it holds, which is
        // where `tondo values` finds it and where the fix starts it again.
        self.blocks[self.current.0 as usize].0.push(Statement::Assign(Place::local(held), Box::new(call), again.span));
        let back = self.new_block();
        self.terminate(Terminator::Branch(Operand::local(held), back, unwind));
        self.switch_to(back);
        self.start_again(again);
        self.cleaning -= 1;
        self.held_panics.insert(key, block);
        self.switch_to(current);
        block
    }

    /// The innermost statement that can start again from here: one that has
    /// all it started with. On a way out of a block, as a `?`'s, a `return`'s
    /// or a `break`'s, what the block bound before a statement of its own goes
    /// while that statement still runs: if a `defer` panics then, it is the
    /// statement around the block that starts again, and with none that is
    /// whole, the panic goes on to the caller.
    fn whole_statement(&self) -> Option<Again> {
        let around = self.outer.iter().rev().copied();
        // One that gave a binding away cannot, nor can those around it.
        let may = std::iter::once(self.again).chain(around).map_while(|again| again.filter(|again| !again.moved));
        let whole = |again: &Again| {
            let holds = |at: usize| self.scopes.get(at).is_some_and(|scope| scope.len() >= again.exits);
            // A way out takes off the frames that hold nothing.
            self.frames.get(again.frames).map_or(0, Vec::len) >= again.temps
                && again.scopes.checked_sub(1).is_none_or(holds)
        };
        may.into_iter().find(whole)
    }

    /// What the statement made since it started goes, and it starts again.
    /// Each value it made is let go and zeroed: the statement run again may
    /// take a way that makes it no more, and releases it all the same.
    fn start_again(&mut self, again: Again) {
        let last = self.frames.get(again.frames).map_or(&[][..], |frame| &frame[again.temps..]);
        let temps: Vec<_> = last.iter().chain(self.frames.iter().skip(again.frames + 1).flatten()).copied().collect();
        let in_hand = self.in_hand.iter().skip(again.in_hand).rev().copied();
        for local in in_hand.chain(temps.into_iter().rev().map(|(local, _)| local)).collect::<Vec<_>>() {
            self.push(Statement::Release(Place::local(local)));
            self.push(Statement::Clear(local));
        }
        // Its own bindings too, of the scope that it is in.
        let around = again.scopes.checked_sub(1).map(|at| self.scopes[at].iter().skip(again.exits));
        let own = around.into_iter().flatten().chain(self.scopes[again.scopes..].iter().flatten());
        let own: Vec<Exit> = own.cloned().collect();
        let defers = own.iter().any(|exit| matches!(exit, Exit::Defer(..)));
        for exit in own.into_iter().rev() {
            self.exit_action(exit);
        }
        self.std_call(hir::StdFn::DefersRan, Span::default());
        if defers && self.recovering {
            self.panicked_again(again);
        }
        self.terminate(Terminator::Goto(again.block));
    }

    /// One of the `defer`s that ran for a statement to start again may have
    /// panicked: that waits for a fix too, and then the statement starts, or
    /// unwinds through what is around the statement.
    fn panicked_again(&mut self, again: Again) {
        let now = (self.scopes.clone(), self.frames.clone(), self.recovers.clone(), self.in_hand.clone());
        self.scopes.truncate(again.scopes);
        if let Some(around) = self.scopes.last_mut() {
            around.truncate(again.exits);
        }
        self.frames.truncate(again.frames + 1);
        if let Some(frame) = self.frames.last_mut() {
            frame.truncate(again.temps);
        }
        self.recovers.retain(|&(scopes, ..)| scopes <= again.scopes);
        self.in_hand.truncate(again.in_hand);
        let unwind = self.unwind_target();
        (self.scopes, self.frames, self.recovers, self.in_hand) = now;
        let (asked, held) = (self.new_local(Ty::BOOL), self.new_local(Ty::BOOL));
        self.assign(Place::local(asked), Rvalue::Unwinding(Hears::Own), Span::default());
        let (panicked, start) = (self.new_block(), self.new_block());
        self.terminate(Terminator::Branch(Operand::local(asked), panicked, start));
        self.switch_to(panicked);
        let call = Rvalue::Call(hir::Callee::Std(hir::StdFn::PanicHeld), Vec::new());
        self.assign(Place::local(held), call, again.span);
        self.terminate(Terminator::Branch(Operand::local(held), start, unwind));
        self.switch_to(start);
    }

    /// The way a panic unwinds from here: the panic waits while what the
    /// scopes and frames hold is released and their cleanups run, then it
    /// goes on to the caller, or to the `recover` that stops it. Made once
    /// for each state of the scopes and frames.
    fn unwind_target(&mut self) -> BlockId {
        let (scope_depth, frame_depth, catch) = match self.recovers.last() {
            Some(&(scopes, frames, catch)) => (scopes, frames, Some(catch)),
            None => (0, 0, None),
        };
        let mut key: Vec<u64> = Vec::new();
        for scope in &self.scopes[scope_depth..] {
            for exit in scope {
                key.push(match exit {
                    Exit::Release(local) => u64::from(local.0),
                    Exit::Defer(_, closure) => u64::from(closure.0) | 1 << 63,
                    Exit::Recover => u64::MAX - 1,
                    Exit::Within => u64::MAX - 2,
                    Exit::Limit => u64::MAX - 3,
                    Exit::Restore(local) => u64::from(local.0) | 1 << 61,
                    Exit::Ended(local) => u64::from(local.0) | 1 << 60,
                });
            }
            key.push(u64::MAX);
        }
        for frame in &self.frames[frame_depth..] {
            key.extend(frame.iter().flat_map(|&(local, scopes)| [u64::from(local.0) | 1 << 62, scopes as u64]));
            key.push(u64::MAX);
        }
        key.push(catch.map_or(u64::MAX, |c| u64::from(c.0)));
        key.push(u64::MAX);
        key.extend(self.in_hand.iter().map(|local| u64::from(local.0)));
        if let Some(&block) = self.unwinds.get(&key) {
            return block;
        }
        let current = self.current;
        let block = self.new_block();
        self.switch_to(block);
        self.cleaning += 1;
        self.std_call(hir::StdFn::UnwindHold, Span::default());
        self.let_go_in_hand();
        self.cleanup_to(scope_depth, frame_depth);
        match catch {
            Some(catch) => self.goto(catch),
            None => {
                self.std_call(hir::StdFn::UnwindResume, Span::default());
                let result = match self.ret {
                    Some(ret) => {
                        self.push(Statement::Clear(ret));
                        Operand::local(ret)
                    }
                    None => Operand::Const(Const::Unit),
                };
                self.terminate(Terminator::Return(result));
            }
        }
        self.cleaning -= 1;
        self.unwinds.insert(key, block);
        self.switch_to(current);
        block
    }

    /// Lets go of what was on its way out (`in_hand`), which a panic or a
    /// cancellation took the place of.
    fn let_go_in_hand(&mut self) {
        for local in self.in_hand.clone().into_iter().rev() {
            self.push(Statement::Release(Place::local(local)));
            self.push(Statement::Clear(local));
        }
    }

    /// A call of the runtime for its effect.
    fn std_call(&mut self, function: hir::StdFn, span: Span) {
        let unit = self.new_local(Ty::UNIT);
        let call = Rvalue::Call(hir::Callee::Std(function), Vec::new());
        self.push(Statement::Assign(Place::local(unit), Box::new(call), span));
    }

    fn spawn(&mut self, e: &hir::Expr, body: &hir::Expr, detached: bool) -> Operand {
        let ty = body.ty;
        let value = self.expr(body);
        let retain = self.move_flags(std::slice::from_ref(&value), &[true], &[ty])[0];
        if detached {
            self.std_call(hir::StdFn::SpawnDetached, e.span);
        }
        let spawn = Rvalue::Spawn(value, retain, detached);
        if detached || self.cleaning > 0 || !self.waits.is_some_and(|w| w.limits) {
            return self.temp(e.ty, spawn, e.span);
        }
        // A wait for a place that ended early gives no join, and only then
        // does the task stop here: one that took its places, or needed
        // none, goes on to its next wait even when cancelled (11.15). A
        // deadline or an alarm unwinds; a cancellation returns through the
        // frame's cleanups, which let go of no join, as the frame owns it
        // only once there is one. Only a `within` with a deadline, a
        // `recover` or a live build makes a task unwind. The body was
        // moved, so this wait cannot start again.
        let join = self.new_local(e.ty);
        self.assign(Place::local(join), spawn, e.span);
        self.waited += 1;
        let started = self.temp(Ty::BOOL, Rvalue::Started(Operand::local(join)), e.span);
        let (refused, next) = (self.new_block(), self.new_block());
        self.terminate(Terminator::Branch(started, next, refused));
        self.switch_to(refused);
        if self.recovering {
            self.unwind_check();
        }
        self.cancel_return(e.span);
        self.switch_to(next);
        self.own(join);
        Operand::local(join)
    }

    /// `recover { ... }` (15.9): `ok` with the block's value, or `err` with
    /// the panic that stopped it, which `caught` reads; and `within limit {
    /// ... }` (11.17): the block's value, already the result's, or `err` with
    /// `failure` when its deadline passed first. What unwinds to one of them
    /// and is not its own, a deadline to a `recover` or a panic to a
    /// `within`, goes on unwinding, after the cleanups of what it abandoned.
    /// `within tasks.limit(n) { ... }` (11.17): the tasks the block's own
    /// task starts take a place of the limit while the block runs, which
    /// ends however it is left; its value is the block's.
    fn limited(&mut self, e: &hir::Expr, limit: &hir::Expr, block: &hir::Block) -> Operand {
        let limit = self.expr(limit);
        let unit = self.new_local(Ty::UNIT);
        let enter = Rvalue::Call(hir::Callee::Std(hir::StdFn::LimitEnter), vec![limit]);
        self.push(Statement::Assign(Place::local(unit), Box::new(enter), e.span));
        let result = self.new_local(e.ty);
        self.scopes.push(vec![Exit::Limit]);
        self.in_frame(|b| {
            let value = b.block(block);
            if block.ty != Ty::NEVER {
                b.store_in_hand(result, value, e.span);
            }
        });
        self.out_of_hand(result);
        self.scopes.pop();
        self.std_call(hir::StdFn::LimitLeave, e.span);
        self.own(result);
        Operand::local(result)
    }

    fn catcher(&mut self, e: &hir::Expr, block: &hir::Block, catch_kind: Catch) -> Operand {
        let result = self.new_local(e.ty);
        let exit = match catch_kind {
            Catch::Recover(_) => {
                self.std_call(hir::StdFn::RecoverEnter, e.span);
                Exit::Recover
            }
            Catch::Within(limit, _) => {
                let limit = self.expr(limit);
                let unit = self.new_local(Ty::UNIT);
                let enter = Rvalue::Call(hir::Callee::Std(hir::StdFn::WithinEnter), vec![limit]);
                self.push(Statement::Assign(Place::local(unit), Box::new(enter), e.span));
                Exit::Within
            }
        };
        let (catch, join) = (self.new_block(), self.new_block());
        // Leaving the block another way, by `return`, `break`, `?`, `fail`
        // or a cancellation, ends it too.
        self.scopes.push(vec![exit]);
        self.recovers.push((self.scopes.len(), self.frames.len(), catch));
        self.in_frame(|b| {
            let value = b.block(block);
            if block.ty != Ty::NEVER {
                // A `within`'s block that fails as `R ! E` gives `R ! (E |
                // time.TimedOut)`; the result that a type parameter stands
                // for is a value as another.
                let value = match (b.types.kind(block.ty), b.types.kind(e.ty)) {
                    _ if block.ty == e.ty => value,
                    (TyKind::Result(given, _), TyKind::Result(ok, _)) if given == ok => {
                        b.widen_result(value, block.ty, e.ty, e.span)
                    }
                    _ => b.variant(e.ty, OK, vec![value], e.span),
                };
                b.store_in_hand(result, value, e.span);
            }
        });
        self.out_of_hand(result);
        self.recovers.pop();
        self.scopes.pop();
        // The way out for what is not its own.
        let outer = self.unwind_target();
        match catch_kind {
            // Its tasks are done: if one ended with a panic, the block's
            // value goes and the `recover` stops the panic.
            Catch::Recover(_) => {
                let call = Rvalue::Call(hir::Callee::Std(hir::StdFn::RecoverEnd), Vec::new());
                let failed = self.temp(Ty::BOOL, call, e.span);
                let given = self.new_block();
                self.terminate(Terminator::Branch(failed, given, join));
                self.switch_to(given);
                // The panic waits for the `recover` meanwhile, as in a
                // cleanup: another a task gives there is reported.
                self.cleaning += 1;
                if block.ty != Ty::NEVER {
                    self.push(Statement::Release(Place::local(result)));
                }
                self.cleaning -= 1;
                self.goto(catch);
            }
            Catch::Within(..) => {
                self.std_call(hir::StdFn::WithinLeave, e.span);
                self.goto(join);
            }
        }
        self.switch_to(catch);
        let asked = match catch_kind {
            Catch::Recover(_) => hir::StdFn::RecoverCatch,
            Catch::Within(..) => hir::StdFn::WithinCatch,
        };
        let mine = self.temp(Ty::BOOL, Rvalue::Call(hir::Callee::Std(asked), Vec::new()), e.span);
        let (stop, pass) = (self.new_block(), self.new_block());
        self.terminate(Terminator::Branch(mine, stop, pass));
        self.switch_to(pass);
        self.std_call(hir::StdFn::UnwindResume, Span::default());
        self.goto(outer);
        self.switch_to(stop);
        // Nobody reads the panic of a task of the block where a cancel stops the
        // task that runs it (15.9). Without callers that ask it has none (`waiting`).
        if matches!(catch_kind, Catch::Recover(_)) && self.asked && self.cleaning == 0 {
            self.waited += 1;
            let call = Rvalue::Call(hir::Callee::Std(hir::StdFn::RecoverUnread), Vec::new());
            let unread = self.temp(Ty::BOOL, call, e.span);
            let (cancelled, read) = (self.new_block(), self.new_block());
            self.terminate(Terminator::Branch(unread, cancelled, read));
            self.switch_to(cancelled);
            self.cancel_return(e.span);
            self.switch_to(read);
        }
        self.in_frame(|b| {
            // Making it waits for nothing, and the block ran: no way goes
            // back from here to run it again.
            let again = b.again.take();
            let error = match catch_kind {
                Catch::Recover(caught) => b.expr(caught),
                Catch::Within(_, failure) => b.expr(failure),
            };
            b.again = again;
            let err = b.variant(e.ty, ERR, vec![error], e.span);
            b.store(Place::local(result), err, e.span);
        });
        self.goto(join);
        self.switch_to(join);
        self.own(result);
        Operand::local(result)
    }

    /// A panic with `code` and `message`: where a `recover` may stop it,
    /// a call that returns and unwinds (15.9); otherwise the end.
    fn panic_with(&mut self, code: u32, message: Operand, span: Span) {
        if self.recovering && self.cleaning == 0 && code < 2000 {
            let unit = self.new_local(Ty::UNIT);
            let call = Rvalue::Call(hir::Callee::Std(hir::StdFn::PanicUnwind(code)), vec![message]);
            self.push(Statement::Assign(Place::local(unit), Box::new(call), span));
            self.terminate(Terminator::Unreachable);
            return;
        }
        self.terminate(Terminator::Panic { code, message: Some(message), span });
    }

    /// Ends the current block. Code lowered afterwards lands in a fresh,
    /// unreachable block until the caller switches elsewhere.
    fn terminate(&mut self, terminator: Terminator) {
        self.blocks[self.current.0 as usize].1 = Some(terminator);
        self.current = self.new_block();
        self.ended = Some(self.current);
    }

    fn goto(&mut self, target: BlockId) {
        self.terminate(Terminator::Goto(target));
    }

    fn assign(&mut self, place: Place, rvalue: Rvalue, span: Span) {
        self.push(Statement::Assign(place, Box::new(rvalue), span));
    }

    fn own(&mut self, local: Local) {
        if self.needs_drop(self.locals[local.0 as usize]) {
            self.hold(local);
        }
    }

    /// Gives a local to the current frame.
    fn hold(&mut self, local: Local) {
        let scopes = self.scopes.len();
        self.frames.last_mut().unwrap().push((local, scopes));
    }

    /// Evaluates `rvalue` into a new temporary; owned results join the frame.
    /// In a test or a setup, tells the runner where an error leaves it;
    /// in a debug build, the debugger, with the error and, for a `?` on a
    /// call, the function called.
    fn note_failure(&mut self, span: Span, error: &Operand, from: Option<&hir::Expr>) {
        if self.function.test {
            let call = Rvalue::Call(hir::Callee::Std(hir::StdFn::TestWhere), Vec::new());
            self.temp(Ty::UNIT, call, span);
        }
        if self.debug {
            let called = match from.map(|e| &e.kind) {
                Some(hir::ExprKind::Call(hir::Callee::Fn(id), ..)) => Some(self.functions[id.0 as usize].span),
                _ => None,
            };
            self.push(Statement::Failing(error.clone(), span, called));
        }
    }

    fn temp(&mut self, ty: Ty, rvalue: Rvalue, span: Span) -> Operand {
        // Everything but a copy of a place produces a new value.
        let owned = !matches!(rvalue, Rvalue::Use(_));
        let local = self.new_local(ty);
        // A call of the runtime whose wait a deadline or a `recover`'s alarm
        // ended starts the unwinding itself, and comes back with what it has,
        // as the bytes read so far or why there are none: the way of that
        // unwinding lets go of it, so that no function of the runtime has to
        // give nothing then. One that panicked gives zeros.
        let given = crate::verify::may_give_unwinding(&rvalue) && self.needs_drop(ty);
        let stops = self.waits.map_or(Stops::Never, |waits| waits.writes(&rvalue, &|place| self.place_ty(place)));
        self.in_hand.extend(given.then_some(local));
        self.assign(Place::local(local), rvalue, span);
        self.in_hand.truncate(self.in_hand.len() - usize::from(given));
        if owned {
            self.own(local);
        }
        if stops != Stops::Never {
            self.cancellation_point_after(span, stops, stops == Stops::AtEachCall, |_| {});
        }
        Operand::local(local)
    }

    /// Whether a local is a temporary the current frame owns.
    fn owned(&self, local: Local) -> bool {
        self.frames.last().unwrap().iter().any(|&(held, _)| held == local)
    }

    /// Moves the value at `place`, inside a temporary of the frame, into a
    /// new temporary of its own, and leaves zero where it was: what a
    /// binding then takes without a retain, and the temporary's release no
    /// longer releases.
    fn move_out(&mut self, place: Place, span: Span) -> Operand {
        let local = self.new_local(self.place_ty(&place));
        self.assign(Place::local(local), Rvalue::Use(Operand::Copy(place.clone())), span);
        self.own(local);
        self.push(Statement::Moved(place));
        Operand::local(local)
    }

    /// What the variant of the enum value at `place` holds, to go elsewhere:
    /// lent, for what takes it to count, but one that is not `Copy`, which a
    /// temporary of the frame gives up.
    fn payload(&mut self, place: &Place, variant: u32, span: Span) -> Operand {
        let payload = place.variant_field(variant, 0);
        let alone = !self.types.is_copy(self.place_ty(&payload));
        match alone && place.path.is_empty() && self.owned(place.local) {
            true => self.move_out(payload, span),
            false => Operand::Copy(payload),
        }
    }

    /// Moves a value that is not `Copy` out of where a closure or a binding
    /// holds it, which the statement could not do again.
    fn give(&mut self, place: Place, span: Span) -> Operand {
        if let Some(again) = &mut self.again {
            again.moved = true;
        }
        self.move_out(place, span)
    }

    /// Whether `value` is a whole temporary owned by the current frame, which
    /// can then be moved instead of retained. Removes it from the frame.
    fn take_temporary(&mut self, value: &Operand) -> bool {
        let Operand::Copy(Place { local, path }) = value else { return false };
        if !path.is_empty() {
            return false;
        }
        let frame = self.frames.last_mut().unwrap();
        let index = frame.iter().position(|(held, _)| held == local);
        index.map(|i| frame.remove(i)).is_some()
    }

    /// Stores `value` into `dst`, taking ownership: a temporary of the
    /// current frame is moved, anything else is retained.
    /// Stores a branch's or a block's value into its result, which nothing
    /// owns until the frame and the scope it comes out of are let go of: a
    /// panic that comes meanwhile lets go of it (`in_hand`).
    fn store_in_hand(&mut self, result: Local, value: Operand, span: Span) {
        self.store(Place::local(result), value, span);
        if self.needs_drop(self.locals[result.0 as usize]) {
            self.in_hand.push(result);
        }
    }

    /// Once its frame and its scope were let go of.
    fn out_of_hand(&mut self, result: Local) {
        self.in_hand.retain(|&local| local != result);
    }

    fn store(&mut self, dst: Place, value: Operand, span: Span) {
        let counted = self.needs_drop(self.place_ty(&dst));
        let moved = counted && self.take_temporary(&value);
        let copied = matches!(value, Operand::Copy(_));
        self.assign(dst.clone(), Rvalue::Use(value), span);
        if counted && copied && !moved {
            self.retain(dst);
        } else if moved {
            self.owners.insert(dst.local);
        }
    }

    /// Stores into `local` what `ref` bindings observe, which may not be
    /// `Copy`. Where it is neither changes nor is given away until they end
    /// (13.3, 14.1), so nothing sees the count that keeps it meanwhile.
    fn lend(&mut self, local: Local, value: Operand, span: Span) {
        if self.types.is_copy(self.locals[local.0 as usize])
            || matches!(&value, Operand::Copy(place) if place.path.is_empty() && self.owned(place.local))
        {
            return self.store(Place::local(local), value, span);
        }
        self.assign(Place::local(local), Rvalue::Use(value), span);
        self.count(Place::local(local));
    }

    /// Counts the copy just made at `place`, a second owner of its value.
    fn retain(&mut self, place: Place) {
        self.shareable(self.place_ty(&place));
        self.count(place);
    }

    /// A value whose type is not `Copy` has one owner, who closes a channel
    /// or waits for a task as it lets go of it: what it goes to takes it from
    /// where it was, and never beside it. But for the functions that make a
    /// value of a type's new shape (`live::migrate`): the reload lets go of
    /// the old one as it has the new.
    fn shareable(&self, ty: Ty) {
        debug_assert!(
            self.types.is_copy(ty) || self.function.name.starts_with("migrate "),
            "the lowering gives a `{}` a second owner",
            self.types.display(ty)
        );
    }

    fn count(&mut self, place: Place) {
        if place.path.is_empty() {
            self.copies.insert(place.local);
        }
        self.push(Statement::Retain(place));
    }

    /// Builds an aggregate into a new owned temporary. Each component is
    /// moved if it is a temporary of the frame, and retained otherwise.
    fn aggregate(&mut self, ty: Ty, components: Vec<Operand>, span: Span) -> Operand {
        let types = self.types.components(ty).expect("aggregate type");
        self.construct(ty, None, types, components, span)
    }

    fn variant(&mut self, ty: Ty, variant: u32, components: Vec<Operand>, span: Span) -> Operand {
        let types = self.types.variants(ty).expect("enum type")[variant as usize].clone();
        self.construct(ty, Some(variant), types, components, span)
    }

    fn construct(
        &mut self,
        ty: Ty,
        variant: Option<u32>,
        types: Vec<Ty>,
        components: Vec<Operand>,
        span: Span,
    ) -> Operand {
        let components = match self.takes_a_temporary(&components, &types) {
            true => self.read_before_taking(components, &types, span),
            false => components,
        };
        let mut retains = Vec::new();
        for ((index, component), &component_ty) in components.iter().enumerate().zip(&types) {
            let copied = matches!(component, Operand::Copy(_));
            if self.needs_drop(component_ty) && copied && !self.take_temporary(component) {
                retains.push(index as u32);
            }
        }
        let local = self.new_local(ty);
        let place = Place::local(local);
        let rvalue = match variant {
            Some(variant) => Rvalue::Variant(variant, components),
            None => Rvalue::Aggregate(components),
        };
        self.assign(place.clone(), rvalue, span);
        for index in retains {
            let component = match variant {
                Some(variant) => place.variant_field(variant, index),
                None => place.field(index),
            };
            self.retain(component);
        }
        self.own(local);
        Operand::local(local)
    }

    /// A place holding `value`; constants are materialized in a temporary.
    fn place_of(&mut self, value: Operand, ty: Ty) -> Place {
        match value {
            Operand::Copy(place) => place,
            constant => {
                let local = self.new_local(ty);
                self.assign(Place::local(local), Rvalue::Use(constant), Span::default());
                Place::local(local)
            }
        }
    }

    /// Branches to `fail` unless the value at `place` matches `pattern`.
    fn test_pattern(&mut self, pattern: &hir::Pattern, place: &Place, fail: BlockId) {
        match &pattern.kind {
            hir::PatKind::Wildcard | hir::PatKind::Binding(_) | hir::PatKind::Literal(hir::Literal::Unit) => {}
            // Each alternative in turn: the first that matches goes on, and
            // the last that does not fails.
            hir::PatKind::Or(alternatives) => {
                let matched = self.new_block();
                for (index, alternative) in alternatives.iter().enumerate() {
                    let next = if index + 1 == alternatives.len() { fail } else { self.new_block() };
                    self.test_pattern(alternative, place, next);
                    self.goto(matched);
                    if next != fail {
                        self.switch_to(next);
                    }
                }
                self.switch_to(matched);
            }
            hir::PatKind::Literal(literal) => {
                let constant = match literal {
                    hir::Literal::Int(value) => Const::Int(*value, pattern.ty),
                    hir::Literal::Float(bits) => Const::Float(*bits, pattern.ty),
                    hir::Literal::Char(c) => Const::Char(*c),
                    hir::Literal::Bool(value) => Const::Bool(*value),
                    hir::Literal::Str(text) => Const::Str(text.clone()),
                    hir::Literal::Unit => unreachable!(),
                };
                let rvalue = Rvalue::Binary(BinOp::Eq, Operand::Copy(place.clone()), Operand::Const(constant));
                self.branch_on(rvalue, pattern.span, fail);
            }
            hir::PatKind::Fields(fields) => {
                for (index, field) in fields.iter().enumerate() {
                    self.test_pattern(field, &place.field(index as u32), fail);
                }
            }
            hir::PatKind::Variant(variant, fields) => {
                if self.types.variants(pattern.ty).is_some_and(|v| v.len() > 1) {
                    let tag_ty = self.types.tag_ty(pattern.ty);
                    let tag = self.temp(tag_ty, Rvalue::Discriminant(place.clone()), pattern.span);
                    let expected = Operand::Const(Const::Int(*variant as i128, tag_ty));
                    self.branch_on(Rvalue::Binary(BinOp::Eq, tag, expected), pattern.span, fail);
                }
                for (index, field) in fields.iter().enumerate() {
                    self.test_pattern(field, &place.variant_field(*variant, index as u32), fail);
                }
            }
            hir::PatKind::Newtype(inner) => self.test_pattern(inner, place, fail),
            hir::PatKind::Member(inner) => match self.member(pattern.ty, inner.ty) {
                Member::Whole => self.test_pattern(inner, place, fail),
                Member::One(variant) => {
                    let is = self.tag_is(place, pattern.ty, variant, pattern.span);
                    self.go_on_if(is, fail);
                    self.test_pattern(inner, &place.variant_field(variant, 0), fail);
                }
                // The pattern of a type parameter's value looks no further.
                Member::Many(variants) => {
                    let matched = self.new_block();
                    for variant in variants {
                        let is = self.tag_is(place, pattern.ty, variant, pattern.span);
                        let next = self.new_block();
                        self.terminate(Terminator::Branch(is, matched, next));
                        self.switch_to(next);
                    }
                    self.goto(fail);
                    self.switch_to(matched);
                }
            },
            hir::PatKind::Array { items, rest } => {
                let length = self.temp(Ty::INT, Rvalue::Length(Operand::Copy(place.clone())), pattern.span);
                let compare = if rest.is_some() { BinOp::Ge } else { BinOp::Eq };
                let count = Operand::Const(Const::Int(items.len() as i128, Ty::INT));
                self.branch_on(Rvalue::Binary(compare, length, count), pattern.span, fail);
                for (index, item) in items.iter().enumerate() {
                    let element = self.element(place, index, pattern.span);
                    self.test_pattern(item, &element, fail);
                }
            }
        }
    }

    /// The element at a constant position of the array at `place`.
    fn element(&mut self, place: &Place, index: usize, span: Span) -> Place {
        let local = self.new_local(Ty::INT);
        self.assign(Place::local(local), Rvalue::Use(Operand::Const(Const::Int(index as i128, Ty::INT))), span);
        // The test of the pattern asked for the length.
        place.in_bounds(local)
    }

    fn branch_on(&mut self, condition: Rvalue, span: Span, fail: BlockId) {
        let matched = self.temp(Ty::BOOL, condition, span);
        self.go_on_if(matched, fail);
    }

    fn go_on_if(&mut self, matched: Operand, fail: BlockId) {
        let next = self.new_block();
        self.terminate(Terminator::Branch(matched, next, fail));
        self.switch_to(next);
    }

    /// Evaluates a value into its binding, which owns it. One that names what
    /// a call is `lent` counts a place it stays in, `Copy` or not.
    fn bind_value(&mut self, id: LocalId, value: &hir::Expr, lent: bool) -> Local {
        let value = self.expr(value);
        let local = self.bind(id);
        let stays = matches!(&value, Operand::Copy(place) if !place.path.is_empty() || !self.owned(place.local));
        if lent && stays && self.needs_drop(self.locals[local.0 as usize]) {
            self.assign(Place::local(local), Rvalue::Use(value), Span::default());
            self.count(Place::local(local));
        } else {
            self.store(Place::local(local), value, Span::default());
        }
        local
    }

    /// Binds a pattern that every value matches, whose bindings take the
    /// parts out of `place`, when it `gives` them, rather than copy them.
    fn bind_moving(&mut self, pattern: &hir::Pattern, place: &Place, gives: bool) {
        self.moving = gives.then_some(place.local);
        self.bind_pattern(pattern, place);
        self.moving = None;
        let rests = std::mem::take(&mut self.rests);
        self.leave_rests(rests, pattern.span);
    }

    /// Copies the matched components into the pattern's bindings, which the
    /// current scope then owns.
    fn bind_pattern(&mut self, pattern: &hir::Pattern, place: &Place) {
        match &pattern.kind {
            hir::PatKind::Wildcard | hir::PatKind::Literal(_) | hir::PatKind::Or(_) => {}
            hir::PatKind::Binding(id) => {
                let local = self.bind(*id);
                let inside = |p: &Proj| matches!(p, Proj::Field(_) | Proj::Variant(..));
                let affine = !self.types.is_copy(self.locals[local.0 as usize]);
                match self.moving == Some(place.local) && (affine || place.path.iter().all(inside)) {
                    true => {
                        self.assign(Place::local(local), Rvalue::Use(Operand::Copy(place.clone())), pattern.span);
                        if self.needs_drop(self.locals[local.0 as usize]) {
                            self.push(Statement::Moved(place.clone()));
                            self.taken.push((local, place.clone(), None));
                        }
                    }
                    false if self.function.locals[id.0 as usize].lent => {
                        self.lend(local, Operand::Copy(place.clone()), pattern.span)
                    }
                    false => self.store(Place::local(local), Operand::Copy(place.clone()), pattern.span),
                }
                if self.needs_drop(self.locals[local.0 as usize]) {
                    self.scopes.last_mut().unwrap().push(Exit::Release(local));
                }
            }
            hir::PatKind::Fields(fields) => {
                for (index, field) in fields.iter().enumerate() {
                    self.bind_pattern(field, &place.field(index as u32));
                }
            }
            hir::PatKind::Variant(variant, fields) => {
                for (index, field) in fields.iter().enumerate() {
                    self.bind_pattern(field, &place.variant_field(*variant, index as u32));
                }
            }
            hir::PatKind::Newtype(inner) => self.bind_pattern(inner, place),
            hir::PatKind::Member(inner) => match self.member(pattern.ty, inner.ty) {
                Member::Whole => self.bind_pattern(inner, place),
                Member::One(variant) => self.bind_pattern(inner, &place.variant_field(variant, 0)),
                // The union with fewer members that a type parameter is.
                Member::Many(variants) => {
                    let hir::PatKind::Binding(id) = inner.kind else { return };
                    let local = self.bind(id);
                    if variants.is_empty() {
                        return;
                    }
                    // What is not `Copy` and stays is observed.
                    let payload = match self.moving == Some(place.local) {
                        true => Payload::Moved,
                        false if self.types.is_copy(inner.ty) => Payload::Copied,
                        false => Payload::Lent,
                    };
                    self.retag(place, pattern.ty, local, payload, pattern.span);
                    if self.needs_drop(inner.ty) {
                        if payload == Payload::Moved {
                            self.taken.push((local, place.clone(), Some(pattern.ty)));
                        }
                        self.scopes.last_mut().unwrap().push(Exit::Release(local));
                    }
                }
            },
            hir::PatKind::Array { items, rest } => {
                // The remainder is a new array (14.3), made while the array
                // still holds every element.
                let rest = rest.flatten().map(|id| {
                    let local = self.bind(id);
                    let start = Some(Operand::Const(Const::Int(items.len() as i128, Ty::INT)));
                    let remainder = Rvalue::Slice(Operand::Copy(place.clone()), [start, None, None], pattern.span);
                    self.assign(Place::local(local), remainder, pattern.span);
                    local
                });
                for (index, item) in items.iter().enumerate() {
                    let element = self.element(place, index, pattern.span);
                    self.bind_pattern(item, &element);
                }
                if let Some(local) = rest {
                    self.scopes.last_mut().unwrap().push(Exit::Release(local));
                    if self.moving == Some(place.local) && !self.types.is_copy(self.locals[local.0 as usize]) {
                        self.rests.push((place.clone(), items.len()));
                    }
                }
            }
        }
    }

    /// Lets go of the elements that the remainder a pattern bound took from
    /// the array it is of, which are not `Copy`: the remainder is their one
    /// owner.
    fn leave_rests(&mut self, rests: Vec<(Place, usize)>, span: Span) {
        for (array, start) in rests {
            let length = self.temp(Ty::INT, Rvalue::Length(Operand::Copy(array.clone())), span);
            let cursor = self.new_local(Ty::INT);
            let start = Rvalue::Use(Operand::Const(Const::Int(start as i128, Ty::INT)));
            self.assign(Place::local(cursor), start, span);
            let (head, body, exit) = (self.new_block(), self.new_block(), self.new_block());
            self.goto(head);
            self.switch_to(head);
            let more = self.temp(Ty::BOOL, Rvalue::Binary(BinOp::Lt, Operand::local(cursor), length), span);
            self.terminate(Terminator::Branch(more, body, exit));
            self.switch_to(body);
            let element = array.in_bounds(cursor);
            let ty = self.place_ty(&element);
            let left = self.new_local(ty);
            self.assign(Place::local(left), Rvalue::Use(Operand::Copy(element.clone())), span);
            self.push(Statement::Moved(element));
            self.push(Statement::Release(Place::local(left)));
            self.assign(Place::local(cursor), Rvalue::Increment(Operand::local(cursor)), span);
            self.goto(head);
            self.switch_to(exit);
        }
    }

    fn match_expr(&mut self, e: &hir::Expr, scrutinee: &hir::Expr, arms: &[hir::Arm]) -> Operand {
        let value = self.expr(scrutinee);
        let made = matches!(&value, Operand::Copy(place) if place.path.is_empty() && self.owned(place.local));
        // A guard neither changes nor gives away the place its match looks at
        // (14.1). What a block or an `if` gives is no place, though it may be
        // read in one: a guard may change that one, and the arms look at the
        // value the match began with.
        let guards = arms.iter().filter_map(|arm| arm.guard.as_ref());
        let changed: Vec<Changed> = guards.flat_map(|guard| self.changed_in(guard)).collect();
        let value = self.kept(value, &changed, scrutinee);
        // The arms are lowered one after another, so a binding of the whole
        // value must not move it: the match holds it and releases it after
        // every arm.
        let held = self.take_temporary(&value);
        let place = self.place_of(value, scrutinee.ty);
        self.scopes.push(Vec::new());
        if held {
            self.scopes.last_mut().unwrap().push(Exit::Release(place.local));
        }
        let has_value = e.ty != Ty::UNIT && e.ty != Ty::NEVER;
        let result = has_value.then(|| self.new_local(e.ty));
        let join = self.new_block();
        for arm in arms {
            let next = self.new_block();
            let scope_depth = self.scopes.len();
            self.scopes.push(Vec::new());
            self.test_pattern(&arm.pattern, &place, next);
            // A value that is not `Copy` has one owner, so its parts move
            // before a guard too, which cannot use them (14.1).
            let moves = held && if self.types.is_copy(scrutinee.ty) { arm.guard.is_none() } else { made };
            self.moving = moves.then_some(place.local);
            self.taken.clear();
            self.bind_pattern(&arm.pattern, &place);
            self.moving = None;
            // Kept apart from what a `match` inside the guard binds.
            let (taken, rests) = (std::mem::take(&mut self.taken), std::mem::take(&mut self.rests));
            if let Some(guard) = &arm.guard {
                let passed = self.in_frame(|b| b.expr(guard));
                let (body, failed) = (self.new_block(), self.new_block());
                self.terminate(Terminator::Branch(passed, body, failed));
                // A false guard releases the arm's bindings before trying the next arm.
                self.switch_to(failed);
                for (local, from, union) in taken {
                    let value = union.map_or(local, |union| {
                        let (part, value) = (self.locals[local.0 as usize], self.new_local(union));
                        self.retag(&Place::local(local), part, value, Payload::Moved, arm.pattern.span);
                        value
                    });
                    self.assign(from, Rvalue::Use(Operand::local(value)), arm.pattern.span);
                    self.push(Statement::Clear(local));
                }
                let frames = self.frames.len();
                self.cleanup_to(scope_depth, frames);
                self.goto(next);
                self.switch_to(body);
            }
            self.leave_rests(rests, arm.pattern.span);
            // A branch is each arm of a match the program wrote, and the
            // two ways of a `??` or a `?.`, whose patterns are where the
            // value they look at is: it was there, or it was none or an
            // error (testing 10.3). Another match the compiler wrote, whose
            // patterns are the whole expression, has none.
            if arm.pattern.span == scrutinee.span {
                let label = match (&arm.pattern.kind, self.types.kind(scrutinee.ty)) {
                    (hir::PatKind::Variant(NONE, _), TyKind::Option(_)) => "none",
                    (hir::PatKind::Variant(ERR, _), TyKind::Result(..)) => "error",
                    _ => "value",
                };
                self.way(None, e.span, arm.pattern.span, label);
            } else if arm.pattern.span != e.span {
                self.way(None, e.span, arm.pattern.span, "arm");
            }
            self.start(arm.body.span);
            self.in_frame(|b| {
                let value = b.expr(&arm.body);
                if let Some(result) = result.filter(|_| arm.body.ty != Ty::NEVER) {
                    b.store_in_hand(result, value, e.span);
                }
            });
            self.leave_scope();
            result.into_iter().for_each(|result| self.out_of_hand(result));
            self.goto(join);
            self.switch_to(next);
        }
        // Exhaustiveness was checked; no value reaches past the last arm.
        self.terminate(Terminator::Unreachable);
        self.switch_to(join);
        // Letting go of the value the match looked at may wait for a task in
        // it, which a cancel ends with the result given to nobody yet.
        self.in_hand.extend(result.filter(|_| self.needs_drop(e.ty)));
        self.leave_scope();
        match result {
            Some(result) => {
                self.out_of_hand(result);
                self.own(result);
                Operand::local(result)
            }
            None => Operand::Const(Const::Unit),
        }
    }

    /// Leaves the innermost scope: its exits run in reverse order of
    /// registration, each taken off the scope before it runs, so that a
    /// panic one gives unwinds through the others alone (15.9).
    fn leave_scope(&mut self) {
        while let Some(exit) = self.scopes.last_mut().and_then(Vec::pop) {
            self.exit_action(exit);
        }
        self.scopes.pop();
        // What was made inside it and stays is now in the one around it.
        let scopes = self.scopes.len();
        self.frames.last_mut().unwrap().iter_mut().for_each(|(_, within)| *within = scopes.min(*within));
    }

    /// A binding that was just lent what it names, until its scope ends.
    fn refers(&mut self, local: Local) {
        if self.debug {
            self.scopes.last_mut().unwrap().push(Exit::Ended(local));
        }
    }

    fn exit_action(&mut self, exit: Exit) {
        match exit {
            Exit::Release(local) => self.push(Statement::Release(Place::local(local))),
            Exit::Recover => self.std_call(hir::StdFn::RecoverLeave, Span::default()),
            Exit::Within => self.std_call(hir::StdFn::WithinLeave, Span::default()),
            Exit::Limit => self.std_call(hir::StdFn::LimitLeave, Span::default()),
            Exit::Ended(local) => self.push(Statement::Ended(local)),
            Exit::Restore(saved) => {
                let unit = self.new_local(Ty::UNIT);
                let call = Rvalue::Call(hir::Callee::Std(hir::StdFn::ContextRestore), vec![Operand::local(saved)]);
                self.push(Statement::Assign(Place::local(unit), Box::new(call), Span::default()));
            }
            Exit::Defer(call, _) => {
                // Unregister it first, so a panic in the cleanup cannot run it again.
                self.push(Statement::DeferPop);
                self.cleaning += 1;
                self.deferring += 1;
                self.in_frame(|b| {
                    b.expr(&call);
                });
                self.std_call(hir::StdFn::DeferEnd, Span::default());
                self.deferring -= 1;
                self.cleaning -= 1;
                // Run as code goes on, its panic prevails over the way out
                // that ran it (13.7): it unwinds through the rest. The panic
                // of a task of the `recover` waits if there is a value on its
                // way out, which it would take.
                if self.recovering && self.cleaning == 0 {
                    self.unwind_check_that(if self.giving { Hears::Later } else { Hears::All });
                }
            }
        }
    }

    /// Releases everything owned by scopes and frames deeper than the given
    /// depths, without popping them: lowering continues structurally. Each
    /// local and exit is taken off its frame or scope while it goes, and a
    /// `recover` or `within` it leaves is left after all that is inside it,
    /// so that a panic one of them gives unwinds through what is still held
    /// alone, to the `recover` around that (15.9).
    fn cleanup_to(&mut self, scope_depth: usize, frame_depth: usize) {
        let held = (self.scopes.clone(), self.frames.clone(), self.recovers.clone());
        loop {
            let inner = self.recovers.last().copied().filter(|&(scopes, ..)| scopes > scope_depth);
            let (scopes, frames) =
                inner.map_or((scope_depth, frame_depth), |(scopes, frames, _)| (scopes, frames.max(frame_depth)));
            self.release_to(scopes, frames);
            if inner.is_none() {
                break;
            }
            // Its own scope, whose exit leaves it.
            self.recovers.pop();
            self.release_to(scopes - 1, frames);
        }
        (self.scopes, self.frames, self.recovers) = held;
    }

    /// Lets go of the frames and runs the scopes' exits down to the given
    /// depths, the last made first, each taken off before it goes.
    fn release_to(&mut self, scopes: usize, frames: usize) {
        loop {
            while self.frames.len() > frames && self.frames.last().is_some_and(Vec::is_empty) {
                self.frames.pop();
            }
            let open = self.scopes.len() > scopes;
            let made = self.frames[frames..].last().and_then(|frame| frame.last()).copied();
            if let Some((local, _)) = made.filter(|&(_, within)| !open || within >= self.scopes.len()) {
                self.frames.last_mut().unwrap().pop();
                self.push(Statement::Release(Place::local(local)));
            } else if !open {
                break;
            } else if let Some(exit) = self.scopes.last_mut().and_then(Vec::pop) {
                self.exit_action(exit);
            } else {
                self.scopes.pop();
            }
        }
    }

    /// After an operation that may wait: a cancelled task unwinds from here
    /// as a `return` does, releasing what the function owns and running its
    /// cleanups, and returns zeros its caller never uses (11.15).
    /// A wait that may start its statement again changes nothing when it
    /// ends early: it had not taken, released or changed anything yet.
    fn cancellation_point(&mut self, span: Span, restartable: bool) {
        self.cancellation_point_after(span, Stops::AtEachCall, restartable, |_| {});
    }

    /// The same after an operation that took what nothing owns yet, which
    /// `taken` lets go of on the way of the cancellation, or after a call that
    /// `stops` a cancelled task only when its wait was cut.
    fn cancellation_point_after(&mut self, span: Span, stops: Stops, restartable: bool, taken: impl FnOnce(&mut Self)) {
        if self.waits.is_none() || self.cleaning > 0 {
            return;
        }
        self.waited += 1;
        // 1: cancelled; 2, in a live build: the statement starts again.
        let byte = Ty::int(crate::types::IntTy::U8);
        let asked = self.temp(byte, Rvalue::Cancelled(stops), span);
        let is = |b: &mut Self, code: i128| {
            let compare = Rvalue::Binary(BinOp::Eq, asked.clone(), Operand::Const(Const::Int(code, byte)));
            b.temp(Ty::BOOL, compare, span)
        };
        let cancelled = is(self, 1);
        let (unwind, next) = (self.new_block(), self.new_block());
        self.terminate(Terminator::Branch(cancelled, unwind, next));
        self.switch_to(unwind);
        self.cleaning += 1;
        taken(self);
        self.cleaning -= 1;
        self.cancel_return(span);
        self.switch_to(next);
        // What the statement made since it started goes, and it starts
        // again, unless it gave a binding away.
        let again = self.again.filter(|again| restartable && !again.moved);
        if self.restart.is_some() && !self.entering {
            self.pauses.push((span, again.is_some()));
        }
        let Some(again) = again else { return };
        let restart = is(self, 2);
        let (back, next) = (self.new_block(), self.new_block());
        self.terminate(Terminator::Branch(restart, back, next));
        self.switch_to(back);
        self.cleaning += 1;
        self.start_again(again);
        self.cleaning -= 1;
        self.switch_to(next);
    }

    /// Where a wait ended by a cancellation goes: the function returns as
    /// a `return` does, releasing what it owns and running its cleanups,
    /// with zeros its caller never uses (11.15).
    fn cancel_return(&mut self, span: Span) {
        self.cleaning += 1;
        self.let_go_in_hand();
        let result = match self.ret {
            Some(ret) => {
                self.push(Statement::Clear(ret));
                Operand::local(ret)
            }
            None => Operand::Const(Const::Unit),
        };
        self.cleanup_to(0, 0);
        self.std_call(hir::StdFn::CancelReturn, span);
        self.cleaning -= 1;
        self.terminate(Terminator::Return(result));
    }

    /// In a live build, where a statement starts (toolchain 7.10). The
    /// probe of its line says what to do: go on; restart the frame, which
    /// returns as `return` would, running its cleanups, and calls its
    /// function again with the same arguments; or move the frame to the
    /// new code, which takes its state as it is here and goes on from the
    /// same point, while this frame returns what the new one does.
    fn restart_point(&mut self, span: Span, kind: &'static str) {
        let Some(function) = self.restart else { return };
        if self.cleaning > 0 || self.entering {
            return;
        }
        let point = self.points.len() as u32;
        let asked = |entries: &crate::live::Entries| {
            entries.iter().any(|(&target, each)| target == point || each.iter().flatten().any(|&at| at == point))
        };
        if self.entries.is_some_and(asked) {
            let (scopes, frames) = (self.scopes.clone(), self.frames.clone());
            let (loops, recovers, in_hand) = (self.loops.clone(), self.recovers.clone(), self.in_hand.clone());
            self.around.insert(point, Around { scopes, frames, loops, recovers, in_hand });
        }
        self.probe(function, span, kind);
    }

    /// What `restart_point` puts where a statement starts.
    fn probe(&mut self, function: hir::FnId, span: Span, kind: &'static str) {
        let point = self.points.len() as u32;
        let start = self.new_block();
        self.terminate(Terminator::Goto(start));
        self.switch_to(start);
        let frames = self.frames.len() - 1;
        let temps = self.frames[frames].len();
        let (scopes, in_hand) = (self.scopes.len(), self.in_hand.len());
        let exits = self.scopes.last().map_or(0, Vec::len);
        self.again = Some(Again { block: start, span, scopes, exits, in_hand, frames, temps, moved: false });
        let asked = self.new_local(Ty::INT);
        self.assign(Place::local(asked), Rvalue::Restart(point), span);
        let (again, check, transfer, moving, next) =
            (self.new_block(), self.new_block(), self.new_block(), self.new_block(), self.new_block());
        let is = |b: &mut Self, code: i128| {
            let compare = Rvalue::Binary(BinOp::Eq, Operand::local(asked), Operand::Const(Const::Int(code, Ty::INT)));
            let yes = b.new_local(Ty::BOOL);
            b.assign(Place::local(yes), compare, span);
            Operand::local(yes)
        };
        let restart = is(self, 1);
        self.terminate(Terminator::Branch(restart, again, check));
        self.switch_to(check);
        let moves = is(self, 2);
        self.terminate(Terminator::Branch(moves, transfer, next));
        // The parameters it owns, in its outermost scope, go to the call.
        let owns = |p: &Local| self.scopes[0].iter().any(|exit| matches!(exit, Exit::Release(own) if own == p));
        let owned: Vec<Local> = self.params.iter().copied().filter(|p| self.owns_parameters && owns(p)).collect();
        let params = self.params.clone();
        let arguments = |b: &mut Self| -> Vec<Operand> {
            let give = |p: Local| match owned.contains(&p) {
                true => {
                    let given = b.new_local(b.locals[p.0 as usize]);
                    b.assign(Place::local(given), Rvalue::Use(Operand::local(p)), span);
                    b.push(Statement::Clear(p));
                    Operand::local(given)
                }
                false => Operand::local(p),
            };
            params.iter().copied().map(give).collect()
        };
        // The new code returns for this frame, which returns its result.
        let finish = |b: &mut Self, call: Rvalue| {
            let result = match b.ret {
                Some(ret) => {
                    b.assign(Place::local(ret), call, span);
                    Operand::local(ret)
                }
                None => {
                    let unit = b.new_local(Ty::UNIT);
                    b.assign(Place::local(unit), call, span);
                    Operand::Const(Const::Unit)
                }
            };
            b.terminate(Terminator::Return(result));
        };
        // The call that takes over is made with nothing of this frame: what
        // it held is released by then, or the new frame's, so a panic of the
        // call goes on to this frame's caller with nothing more to release
        // or run, and no `recover` or held panic of this frame stops it.
        let alone = |b: &mut Self, call: Rvalue| {
            let scopes = std::mem::take(&mut b.scopes);
            let frames = std::mem::take(&mut b.frames);
            let recovers = std::mem::take(&mut b.recovers);
            let again = b.again.take();
            finish(b, call);
            (b.scopes, b.frames, b.recovers, b.again) = (scopes, frames, recovers, again);
        };
        self.switch_to(again);
        self.cleaning += 1;
        self.cleanup_to(usize::from(self.owns_parameters), 0);
        self.std_call(hir::StdFn::DefersRan, span);
        self.cleaning -= 1;
        self.hands_over.push((self.current, self.blocks[self.current.0 as usize].0.len()));
        let again = arguments(self);
        alone(self, Rvalue::Call(hir::Callee::Fn(function), again));
        // What the frame owns goes to the new one, which releases it.
        self.switch_to(transfer);
        let state = self.new_local(Ty::INT);
        self.assign(Place::local(state), Rvalue::Transfer(point), span);
        let given = self.new_local(Ty::BOOL);
        let compare = Rvalue::Binary(BinOp::Ne, Operand::local(state), Operand::Const(Const::Int(0, Ty::INT)));
        self.assign(Place::local(given), compare, span);
        self.terminate(Terminator::Branch(Operand::local(given), moving, next));
        self.switch_to(moving);
        self.hands_over.push((moving, 0));
        let given = arguments(self);
        alone(self, Rvalue::CallOsr(function, given, Operand::local(state)));
        let defers = self.scopes.iter().flatten().filter(|exit| matches!(exit, Exit::Defer(..))).count() as u32;
        let loops = self.loops.len() as u32;
        let (binds, reads, entry_of, runs, path) = (Vec::new(), Vec::new(), None, Vec::new(), self.path.clone());
        self.points.push(Point {
            path,
            span,
            begins: start,
            continues: next,
            state: Vec::new(),
            gone: Vec::new(),
            unread: Vec::new(),
            holed: Vec::new(),
            spent: Vec::new(),
            given: Vec::new(),
            needs: Vec::new(),
            kind,
            defers,
            binds,
            reads,
            changes: false,
            waits: false,
            loops,
            entry_of,
            runs,
        });
        self.switch_to(next);
    }

    /// The first block of a live build's function: a frame that comes from
    /// the old code loads the state of its point and goes on from there.
    fn osr_entry(&mut self, osr: Local, start: BlockId) {
        self.catch_up_entries();
        let first = std::mem::take(&mut self.blocks[0]);
        debug_assert!(first.0.is_empty());
        self.switch_to(BlockId(0));
        let given = self.new_local(Ty::BOOL);
        let compare = Rvalue::Binary(BinOp::Ne, Operand::local(osr), Operand::Const(Const::Int(0, Ty::INT)));
        self.assign(Place::local(given), compare, Span::default());
        let dispatch = self.new_block();
        self.terminate(Terminator::Branch(Operand::local(given), dispatch, start));
        self.switch_to(dispatch);
        let point = self.new_local(Ty::INT);
        self.assign(Place::local(point), Rvalue::OsrPoint, Span::default());
        for index in 0..self.points.len() {
            let (load, other) = (self.new_block(), self.new_block());
            let compare =
                Rvalue::Binary(BinOp::Eq, Operand::local(point), Operand::Const(Const::Int(index as i128, Ty::INT)));
            let this = self.new_local(Ty::BOOL);
            self.assign(Place::local(this), compare, Span::default());
            self.terminate(Terminator::Branch(Operand::local(this), load, other));
            self.switch_to(load);
            self.push(Statement::OsrLoad(index as u32));
            let continues = self.points[index].continues;
            self.terminate(Terminator::Goto(continues));
            self.switch_to(other);
        }
        self.terminate(Terminator::Goto(start));
    }

    /// The entries a patch asks for: each runs bindings and `defer`s a frame
    /// already passed, which the new code needs or wrote anew, and goes on at
    /// its point. Each runs with what is open around that point, as the frame
    /// holds it all, but for what is still to be made; and in the loops and
    /// the `recover`s around its own line, as one opened since is not where
    /// its panic stops.
    fn catch_up_entries(&mut self) {
        let Some(function) = self.restart else { return };
        self.entering = true;
        let entries = self.entries.into_iter().flatten();
        for (&target, lets) in entries.flat_map(|(target, each)| each.iter().map(move |lets| (target, lets))) {
            let Some(point) = self.points.get(target as usize).cloned() else { continue };
            let Some(around) = self.around.get(&target).cloned() else { continue };
            let first = self.new_block();
            self.switch_to(first);
            // What they make that no scope around the point holds goes as the
            // entry ends.
            let mut passing: Vec<Exit> = Vec::new();
            for (index, at) in lets.iter().enumerate() {
                let Some(stmt) = self.lets.get(at).cloned() else { continue };
                let unmade: Vec<Local> = lets[index..].iter().flat_map(|at| self.made_by_let(*at)).collect();
                self.frames = around.frames.clone();
                self.scopes = around.scopes.clone();
                self.scopes.iter_mut().for_each(|scope| scope.retain(|exit| !holds_one_of(exit, &unmade)));
                self.scopes.push(std::mem::take(&mut passing));
                (self.loops, self.recovers) = (self.around[at].loops.clone(), self.around[at].recovers.clone());
                self.in_hand = around.in_hand.clone();
                self.in_frame(|b| {
                    b.entry_point(function, target, &point, &lets[index..]);
                    // Its panic waits in this statement, not in the point's.
                    if let Some(again) = &mut b.again {
                        again.span = stmt_span(&stmt);
                    }
                    b.ends_at(stmt_span(&stmt));
                    b.stmt(&stmt);
                });
                self.again = None;
                passing = self.scopes.pop().unwrap_or_default();
                let open = |exit: &Exit| {
                    let held = |other: &Exit| exit_local(exit).is_some_and(|local| holds_one_of(other, &[local]));
                    around.scopes.iter().flatten().any(held)
                };
                passing.retain(|exit| !open(exit));
            }
            (self.scopes, self.frames) = (around.scopes, around.frames);
            (self.recovers, self.in_hand) = (around.recovers, around.in_hand);
            self.scopes.push(passing);
            self.leave_scope();
            self.terminate(Terminator::Goto(point.continues));
            (self.scopes, self.frames, self.recovers) = (Vec::new(), vec![Vec::new()], Vec::new());
            (self.loops, self.in_hand) = (Vec::new(), Vec::new());
        }
        self.entering = false;
    }

    /// Where a frame that comes for the statement of the first of `runs`, by
    /// their points, enters, on its way to `target`. The code before it goes
    /// by; after the fix of its held panic, a frame moves from there to the
    /// newer code, as from the target, with what is left to run.
    fn entry_point(&mut self, function: hir::FnId, target: u32, point: &Point, runs: &[u32]) {
        let (probed, runs_it) = (self.new_block(), self.new_block());
        self.terminate(Terminator::Goto(runs_it));
        self.switch_to(probed);
        self.probe(function, point.span, "entry");
        self.terminate(Terminator::Goto(runs_it));
        self.switch_to(runs_it);
        let made = self.points.last_mut().expect("the entry's point");
        made.path.clone_from(&point.path);
        (made.defers, made.loops) = (point.defers, point.loops);
        (made.entry_of, made.runs) = (Some(target), runs.to_vec());
    }

    /// The locals that the statement of the point `at`, which an entry runs,
    /// gives a value.
    fn made_by_let(&self, at: u32) -> Vec<Local> {
        let mut made = Vec::new();
        match self.lets.get(&at) {
            Some(hir::Stmt::Let(id, _) | hir::Stmt::Observe(id, _)) => made.push(*id),
            Some(hir::Stmt::Destructure(pattern, _)) => pattern_locals(pattern, &mut made),
            Some(hir::Stmt::Defer { local, .. }) => made.push(*local),
            _ => {}
        }
        made.iter().filter_map(|id| self.hir_locals[id.0 as usize]).collect()
    }

    /// Whether a cancelled task stops after a call (see `waiting`).
    fn call_stops(&self, callee: hir::Callee) -> Stops {
        self.waits.map_or(Stops::Never, |waits| waits.stops(callee))
    }

    /// Whether the function is fallible (`T ! E`, 9.8).
    fn fallible(&self) -> bool {
        self.function.fallible
    }

    /// The type that `return` takes: the success type of a fallible function.
    fn success_ty(&self) -> Ty {
        match self.types.kind(self.function.result) {
            TyKind::Result(ok, _) if self.fallible() => *ok,
            _ => self.function.result,
        }
    }

    /// An error that `?` propagates, as a value of the error union the
    /// function fails with when it is a member or a smaller union (15.3).
    fn widen(&mut self, error: Operand, from: Ty, span: Span) -> Operand {
        let TyKind::Result(_, to) = *self.types.kind(self.function.result) else { unreachable!() };
        self.widen_into(error, from, to, span)
    }

    /// A result `R ! E` as one of type `to`, `R ! U`, whose error union
    /// holds `E`: what a `within` gives when its block fails (11.17).
    fn widen_result(&mut self, value: Operand, from: Ty, to: Ty, span: Span) -> Operand {
        let (&TyKind::Result(_, error), &TyKind::Result(_, union)) = (self.types.kind(from), self.types.kind(to))
        else {
            unreachable!("results")
        };
        let place = self.place_of(value, from);
        // One that cannot fail has only its value to give.
        if error == Ty::NEVER {
            let success = self.payload(&place, OK, span);
            return self.variant(to, OK, vec![success], span);
        }
        let tag_ty = self.types.tag_ty(from);
        let tag = self.temp(tag_ty, Rvalue::Discriminant(place.clone()), span);
        let failed = Rvalue::Binary(BinOp::Eq, tag, Operand::Const(Const::Int(ERR as i128, tag_ty)));
        let failed = self.temp(Ty::BOOL, failed, span);
        let result = self.new_local(to);
        let (bad, good, done) = (self.new_block(), self.new_block(), self.new_block());
        self.terminate(Terminator::Branch(failed, bad, good));
        self.switch_to(bad);
        let failure = self.payload(&place, ERR, span);
        let widened = self.widen_into(failure, error, union, span);
        let value = self.variant(to, ERR, vec![widened], span);
        self.store(Place::local(result), value, span);
        self.goto(done);
        self.switch_to(good);
        let success = self.payload(&place, OK, span);
        let value = self.variant(to, OK, vec![success], span);
        self.store(Place::local(result), value, span);
        self.goto(done);
        self.switch_to(done);
        self.own(result);
        Operand::local(result)
    }

    /// A value of type `from` as one of the union `to`, which has it as a
    /// member or has each member of it (15.3). The types are known here:
    /// with a type parameter's, `to` may be `from` itself.
    fn widen_into(&mut self, value: Operand, from: Ty, to: Ty, span: Span) -> Operand {
        if from == Ty::NEVER && to != Ty::NEVER {
            // There is no such value.
            self.terminate(Terminator::Unreachable);
            let none = self.new_local(to);
            self.own(none);
            return Operand::local(none);
        }
        match self.member(to, from) {
            Member::Whole => value,
            Member::One(variant) => self.variant(to, variant, vec![value], span),
            Member::Many(_) => {
                // One that is not `Copy` is let go of here: each way moves
                // out what it holds.
                let payload = match !self.types.is_copy(from) && self.take_temporary(&value) {
                    true => Payload::Moved,
                    false => Payload::Copied,
                };
                let source = self.place_of(value, from);
                let result = self.new_local(to);
                self.retag(&source, from, result, payload, span);
                self.own(result);
                Operand::local(result)
            }
        }
    }

    /// The place of a type in `union`, whose member it is.
    fn member(&self, union: Ty, ty: Ty) -> Member {
        if union == ty {
            return Member::Whole;
        }
        let members = self.types.members(union).unwrap_or_default();
        let index = |ty: Ty| members.iter().position(|&m| m == ty).expect("a member of the union") as u32;
        match self.types.members(ty) {
            Some(parts) => Member::Many(parts.iter().map(|&part| index(part)).collect()),
            None if ty == Ty::NEVER => Member::Many(Vec::new()),
            None => Member::One(index(ty)),
        }
    }

    /// Makes of the union at `source` the one of `to`, which has the member
    /// it holds.
    fn retag(&mut self, source: &Place, from: Ty, to: Local, how: Payload, span: Span) {
        let to_ty = self.locals[to.0 as usize];
        let members = |types: &Types, ty: Ty| types.members(ty).expect("a union").to_vec();
        let (from_members, to_members) = (members(self.types, from), members(self.types, to_ty));
        let tag_ty = self.types.tag_ty(from);
        let tag = self.temp(tag_ty, Rvalue::Discriminant(source.clone()), span);
        let done = self.new_block();
        for (variant, &member) in from_members.iter().enumerate() {
            let Some(index) = to_members.iter().position(|&m| m == member) else { continue };
            let (this, next) = (self.new_block(), self.new_block());
            let test = Rvalue::Binary(BinOp::Eq, tag.clone(), Operand::Const(Const::Int(variant as i128, tag_ty)));
            let test = self.temp(Ty::BOOL, test, span);
            self.terminate(Terminator::Branch(test, this, next));
            self.switch_to(this);
            let payload = source.variant_field(variant as u32, 0);
            let (index, counted) = (index as u32, self.needs_drop(member));
            if how == Payload::Lent {
                self.assign(Place::local(to), Rvalue::Variant(index, vec![Operand::Copy(payload)]), span);
                if counted {
                    self.count(Place::local(to).variant_field(index, 0));
                }
            } else {
                let payload = match how == Payload::Moved && counted {
                    true => self.move_out(payload, span),
                    false => Operand::Copy(payload),
                };
                let value = self.variant(to_ty, index, vec![payload], span);
                self.store(Place::local(to), value, span);
            }
            self.goto(done);
            self.switch_to(next);
        }
        self.terminate(Terminator::Unreachable);
        self.switch_to(done);
    }

    /// `next` of an intrinsic cursor (10.17): `some` of the entry, key or
    /// value at its position, which then advances, or `none` at the end.
    fn cursor_next(&mut self, cursor: &hir::Place, kind: CursorKind, e: &hir::Expr) -> Operand {
        let cursor = self.place(cursor.local, &cursor.path);
        let (collection, position) = (cursor.field(0), cursor.field(1));
        let length = self.temp(Ty::INT, Rvalue::Length(Operand::Copy(collection.clone())), e.span);
        let more = Rvalue::Binary(BinOp::Lt, Operand::Copy(position.clone()), length);
        let more = self.temp(Ty::BOOL, more, e.span);
        let result = self.new_local(e.ty);
        let (found, done, join) = (self.new_block(), self.new_block(), self.new_block());
        self.terminate(Terminator::Branch(more, found, done));
        self.switch_to(found);
        let index = self.new_local(Ty::INT);
        self.assign(Place::local(index), Rvalue::Use(Operand::Copy(position.clone())), e.span);
        let element = collection.index(index, e.span);
        let is_map = matches!(self.types.kind(self.place_ty(&collection)), TyKind::Map(..));
        let value = match (kind, is_map) {
            (CursorKind::Keys, true) => element.field(0),
            (CursorKind::Values, true) => element.field(1),
            _ => element,
        };
        let some = self.variant(e.ty, SOME, vec![Operand::Copy(value)], e.span);
        self.store(Place::local(result), some, e.span);
        self.assign(position.clone(), Rvalue::Increment(Operand::Copy(position)), e.span);
        self.goto(join);
        self.switch_to(done);
        let none = self.variant(e.ty, NONE, Vec::new(), e.span);
        self.store(Place::local(result), none, e.span);
        self.goto(join);
        self.switch_to(join);
        self.own(result);
        Operand::local(result)
    }

    /// A copy of `value` in a new temporary of the frame.
    /// The operands of expressions evaluated in order (5.12): a binding read
    /// is copied when an expression after it may change it, as in
    /// `f(xs, xs.removeAt(0))`, so that it gives the value it had then.
    fn in_order<'h>(&mut self, exprs: impl IntoIterator<Item = &'h hir::Expr>) -> Vec<Operand> {
        let exprs: Vec<&hir::Expr> = exprs.into_iter().collect();
        let later = self.later_changed(&exprs);
        (0..exprs.len())
            .zip(later)
            .map(|(at, later)| {
                let e = exprs[at];
                let operand = self.expr(e);
                // An indexed read can panic: it comes before what a later
                // operand may do or fail with (5.12).
                if matches!(&operand, Operand::Copy(place) if indexed(place))
                    && !exprs[at + 1..].iter().all(|e| read_late(e, true))
                {
                    return self.copy_operand(operand, e.ty, e.span);
                }
                self.kept(operand, &later, e)
            })
            .collect()
    }

    /// Whether what is made of these takes one that is a temporary of the
    /// frame.
    fn takes_a_temporary(&self, operands: &[Operand], types: &[Ty]) -> bool {
        operands.iter().zip(types).any(|(operand, &ty)| {
            self.needs_drop(ty)
                && matches!(operand, Operand::Copy(place) if place.path.is_empty() && self.owned(place.local))
        })
    }

    /// The operands of what is about to take temporaries of the frame, those
    /// an index reads read now, where a `recover` may stop the panic of one
    /// out of bounds: the frame still owns the temporaries then and lets go
    /// of them, and once they are taken nothing would until what takes them
    /// is made (15.9).
    fn read_before_taking(&mut self, operands: Vec<Operand>, types: &[Ty], span: Span) -> Vec<Operand> {
        if !self.recovering || self.cleaning > 0 {
            return operands;
        }
        let read = |(operand, &ty): (Operand, &Ty)| match &operand {
            Operand::Copy(place) if indexed(place) => self.copy_operand(operand, ty, span),
            _ => operand,
        };
        operands.into_iter().zip(types).map(read).collect()
    }

    /// The bounds of an indexed place checked now, at its turn (5.12): it
    /// is lent to a binding that nothing reads, so that nothing is copied
    /// and the call that lends it later writes it back.
    fn check_bounds(&mut self, place: &Place) {
        let local = self.new_local(self.place_ty(place));
        self.push(Statement::Lend(local, place.clone()));
    }

    /// Reordered loans are projected places, not bindings. Alias
    /// checks still compare the local that owns the whole place.
    fn root_local(&self, id: LocalId) -> Option<Local> {
        self.argument_places.get(&id).map(|p| p.local).or(self.hir_locals[id.0 as usize])
    }

    /// An operand, copied if it reads a binding that `later` may change.
    fn kept(&mut self, operand: Operand, later: &[Changed], e: &hir::Expr) -> Operand {
        let changed = |this: &Self, place: &Place| {
            later.iter().any(|&(root, capture)| {
                let another = |capture| matches!(place.path.first(), Some(Proj::Field(field)) if *field != capture);
                this.root_local(root) == Some(place.local) && !capture.is_some_and(another)
            })
        };
        match &operand {
            Operand::Copy(place) if changed(self, place) => self.copy_operand(operand, e.ty, e.span),
            _ => operand,
        }
    }

    /// The bindings an expression may change, and those it gives away, which
    /// leaves nothing in them.
    fn changed_in(&self, e: &hir::Expr) -> Vec<Changed> {
        let mut changed = self.given_in(e);
        hir::written(e, &mut |local, _| changed.push((local, None)));
        changed
    }

    /// The bindings that an expression gives away, as a call does with an
    /// argument whose type is not `Copy`: what an operand before it read out
    /// of one, as `f(own.name, own)` does, is read first.
    fn given_in(&self, e: &hir::Expr) -> Vec<Changed> {
        let mut given = Vec::new();
        if !self.function.moves.is_empty() {
            crate::check::each_in(e, &mut |e| {
                let root = match &e.kind {
                    hir::ExprKind::Local(local) => (*local, None),
                    hir::ExprKind::Field(base, index) if let hir::ExprKind::Local(env) = base.kind => {
                        (env, Some(*index))
                    }
                    _ => return,
                };
                if !self.types.is_copy(e.ty) && self.function.moves.contains(&(root.0, e.span)) {
                    given.push(root);
                }
            });
        }
        given
    }

    /// For each expression, what the ones after it may change.
    fn later_changed(&self, exprs: &[&hir::Expr]) -> Vec<Vec<Changed>> {
        let mut later = vec![Vec::new(); exprs.len()];
        for at in (0..exprs.len().saturating_sub(1)).rev() {
            let mut changed = later[at + 1].clone();
            changed.extend(self.changed_in(exprs[at + 1]));
            later[at] = changed;
        }
        later
    }

    /// Whether `value`, of type `ty` and read from the binding that `place`
    /// is in, may be or hold an array or a map that a store at `place`
    /// changes. Only a type that holds itself can.
    fn shares_written(&self, place: &Place, value: &Operand, ty: Ty) -> bool {
        let Operand::Copy(read) = value else { return false };
        read.local == place.local
            && place
                .path
                .iter()
                .enumerate()
                .filter(|(_, step)| matches!(step, Proj::Index(..) | Proj::InBounds(_)))
                .any(|(at, _)| {
                    let written = self.place_ty(&Place { local: place.local, path: place.path[..at].to_vec() });
                    let (written, ty) = (self.types.repr(written), self.types.repr(ty));
                    written == ty || self.types.reaches(ty, written)
                })
    }

    fn copy_operand(&mut self, value: Operand, ty: Ty, span: Span) -> Operand {
        let local = self.new_local(ty);
        self.assign(Place::local(local), Rvalue::Use(value), span);
        if self.needs_drop(ty) {
            // What a call is lent, which may not be `Copy`, keeps a count
            // while a later argument, or the call, changes where it was.
            self.count(Place::local(local));
            self.own(local);
        }
        Operand::local(local)
    }

    /// Two loans can overlap only if every step selects the same
    /// place. On equality keep comparing, since grid[i][j] and
    /// grid[k][l] may name disjoint elements of one row (16.4).
    /// `checked` when the bounds of all of them already are.
    fn check_disjoint(&mut self, loans: &[Lent], checked: bool, span: Span) {
        for (index, first) in loans.iter().enumerate() {
            for second in &loans[index + 1..] {
                if first.place.local == second.place.local && !(first.shared && second.shared) {
                    self.check_pair(first, second, if checked { &[] } else { loans }, span);
                }
            }
        }
    }

    /// `unchecked` are the loans whose bounds come before an overlap.
    fn check_pair(&mut self, first: &Lent, second: &Lent, unchecked: &[Lent], span: Span) {
        let (left, right) = (&first.place, &second.place);
        let mut last_index = None;
        let mut done = None;
        for (depth, (a, b)) in left.path.iter().zip(&right.path).enumerate() {
            let (Proj::Index(a, _), Proj::Index(b, _)) = (a, b) else {
                if a != b {
                    if let Some(done) = done {
                        self.goto(done);
                        self.switch_to(done);
                    }
                    return;
                }
                continue;
            };
            let array = Place { local: left.local, path: left.path[..depth].to_vec() };
            let length = self.temp(Ty::INT, Rvalue::Length(Operand::Copy(array)), span);
            let a = self.position(Operand::local(*a), length.clone(), span);
            let b = self.position(Operand::local(*b), length, span);
            let same = Rvalue::Binary(BinOp::Eq, Operand::local(a), Operand::local(b));
            let same = self.temp(Ty::BOOL, same, span);
            let next = self.new_block();
            let distinct = *done.get_or_insert_with(|| self.new_block());
            self.terminate(Terminator::Branch(same, next, distinct));
            self.switch_to(next);
            last_index = Some(a);
        }
        let common = left.path.len().min(right.path.len());
        let overlap = match (left.path.get(common), right.path.get(common), &first.region, &second.region) {
            (None, None, Some(a), Some(b)) => Some((left, a, Overlap::Region(b.clone()))),
            (None, Some(Proj::Index(b, _)), Some(a), _) => Some((left, a, Overlap::Index(Operand::local(*b)))),
            (Some(Proj::Index(a, _)), None, _, Some(b)) => Some((right, b, Overlap::Index(Operand::local(*a)))),
            _ => None,
        };
        if let Some((array, region, other)) = overlap {
            let check = Rvalue::CheckRegion(Operand::Copy(array.clone()), region.clone(), other, span);
            self.temp(Ty::UNIT, check, span);
            if let Some(done) = done {
                self.goto(done);
            }
        } else if let Some(index) = last_index {
            for loan in unchecked.iter().filter(|loan| indexed(&loan.place)) {
                self.check_bounds(&loan.place);
            }
            // The message goes on this way alone, as an `assert`'s does.
            self.in_frame(|builder| {
                let pieces = vec![
                    Piece::Text("one call cannot lend an element twice: two of its arguments reach index ".into()),
                    Piece::Value(Operand::local(index), Ty::INT),
                    Piece::Text(" of the same array".into()),
                ];
                let message = builder.temp(Ty::STRING, Rvalue::Concat(pieces), span);
                builder.panic_with(4, message, span);
            });
        }
        if let Some(done) = done {
            self.switch_to(done);
        }
    }

    /// An index as a position, counting from the end when negative (10.3).
    fn position(&mut self, index: Operand, length: Operand, span: Span) -> Local {
        let result = self.new_local(Ty::INT);
        self.assign(Place::local(result), Rvalue::Use(index.clone()), span);
        let zero = Operand::Const(Const::Int(0, Ty::INT));
        let negative = self.temp(Ty::BOOL, Rvalue::Binary(BinOp::Lt, index.clone(), zero), span);
        let (from_end, done) = (self.new_block(), self.new_block());
        self.terminate(Terminator::Branch(negative, from_end, done));
        self.switch_to(from_end);
        self.assign(Place::local(result), Rvalue::Binary(BinOp::Add, index, length), span);
        self.goto(done);
        self.switch_to(done);
        result
    }

    /// Returns `value`, as `ok(value)` from a fallible function.
    /// Returns the value of the expression at `span`, which a debugger
    /// stops at.
    fn emit_return(&mut self, value: Operand, span: Span) {
        let value =
            if self.fallible() { self.variant(self.function.result, OK, vec![value], Span::default()) } else { value };
        self.exit(value, span);
    }

    /// Returns `err(error)` from a fallible function.
    fn emit_fail(&mut self, error: Operand, span: Span) {
        let value = self.variant(self.function.result, ERR, vec![error], Span::default());
        self.exit(value, span);
    }

    fn exit(&mut self, value: Operand, span: Span) {
        let operand = match self.ret {
            Some(ret) => {
                self.store(Place::local(ret), value, span);
                Operand::local(ret)
            }
            None => Operand::Const(Const::Unit),
        };
        let returning = self.ret.filter(|&ret| self.needs_drop(self.locals[ret.0 as usize]));
        self.in_hand.extend(returning);
        let giving = std::mem::replace(&mut self.giving, self.ret.is_some());
        self.cleanup_to(0, 0);
        self.giving = giving;
        self.in_hand.truncate(self.in_hand.len() - usize::from(returning.is_some()));
        self.terminate(Terminator::Return(operand));
    }

    /// Runs `f` in a fresh temporary frame that is released before
    /// returning, each local taken off the frame as it goes.
    fn in_frame<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        self.frames.push(Vec::new());
        let result = f(self);
        let (scopes, frames) = (self.scopes.len(), self.frames.len() - 1);
        self.release_to(scopes, frames);
        result
    }

    // ---- blocks and statements --------------------------------------------

    fn block(&mut self, block: &hir::Block) -> Operand {
        self.scopes.push(Vec::new());
        // Each statement's place: its block's among those of the statement
        // around it, then its own.
        let around = self.path.clone();
        let count = self.blocks_of.entry(around.clone()).or_insert(0);
        let ordinal = *count;
        *count += 1;
        let at = |index: usize| -> Vec<u32> { around.iter().copied().chain([ordinal, index as u32]).collect() };
        let ending = self.ending;
        for (index, stmt) in block.stmts.iter().enumerate() {
            self.path = at(index);
            self.ends_at(stmt_span(stmt));
            let outer = self.enter_statement();
            self.in_frame(|b| b.stmt(stmt));
            self.leave_statement(outer);
        }
        self.path = at(block.stmts.len());
        let mut value = match &block.tail {
            Some(tail) => {
                let outer = self.enter_statement();
                self.ends_at(tail.span);
                self.restart_point(tail.span, "tail");
                self.start(tail.span);
                let mut value = self.expr(tail);
                // Read before its statement is left, which is the one that waits
                // for a fix and starts again if the index is out of bounds.
                if self.restart.is_some() && matches!(&value, Operand::Copy(place) if indexed(place)) {
                    value = self.read_out(value, block.ty);
                }
                self.leave_statement(outer);
                value
            }
            None => Operand::Const(Const::Unit),
        };
        self.path = around;
        // Leaving the scope releases its bindings and runs its cleanups, so
        // a value read from a place is copied first into a temporary of the
        // enclosing frame, unless it is one, which is its only owner.
        if let Operand::Copy(place) = &value
            && !(place.path.is_empty() && self.owned(place.local))
            && !self.scopes.last().unwrap().is_empty()
        {
            value = self.read_out(value, block.ty);
        }
        let giving = std::mem::replace(&mut self.giving, block.ty != Ty::UNIT);
        self.leave_scope();
        self.giving = giving;
        // The function's own end, which lets go of its parameters, is where
        // its body ends.
        if !self.path.is_empty() {
            self.ending = ending;
        }
        value
    }

    /// A copy of what a place holds, in a temporary of the frame.
    fn read_out(&mut self, value: Operand, ty: Ty) -> Operand {
        let copy = self.new_local(ty);
        self.assign(Place::local(copy), Rvalue::Use(value), Span::default());
        if self.needs_drop(ty) {
            self.retain(Place::local(copy));
            self.hold(copy);
        }
        Operand::local(copy)
    }

    /// What is let go of from here on, at the end of a statement at `span` or
    /// of the block it is the last of, is right after it: the place of no
    /// call, so that a reload tells the wait from one of the statement.
    fn ends_at(&mut self, span: Span) {
        if span != Span::default() {
            self.ending = Span::new(span.end, span.end);
        }
    }

    /// The statement around one that starts, which has a start of its own but
    /// in an entry: there the statement that the entry runs starts again, whole.
    fn enter_statement(&mut self) -> Option<Again> {
        self.outer.push(self.again);
        match self.entering {
            true => self.again,
            false => self.again.take(),
        }
    }

    /// Back in the statement around one that ends: a binding the inner one
    /// gave away, the outer gave away too.
    fn leave_statement(&mut self, outer: Option<Again>) {
        self.outer.pop();
        let inner = std::mem::replace(&mut self.again, outer);
        if let (Some(outer), Some(inner)) = (&mut self.again, inner) {
            outer.moved |= inner.moved;
        }
    }

    fn stmt(&mut self, stmt: &hir::Stmt) {
        let point = self.points.len() as u32;
        self.restart_point(stmt_span(stmt), stmt_kind(stmt));
        let mut declared = Vec::new();
        match stmt {
            hir::Stmt::Let(id, _) | hir::Stmt::Observe(id, _) => declared.push(*id),
            hir::Stmt::Destructure(pattern, _) => pattern_locals(pattern, &mut declared),
            _ => {}
        }
        let locals = &self.function.locals;
        let pointed = self.points.len() > point as usize;
        if let Some(made) = self.points.get_mut(point as usize) {
            made.binds = declared.iter().map(|id| locals[id.0 as usize].name.clone()).collect();
            made.changes = declared.iter().any(|id| locals[id.0 as usize].mutable);
        }
        let waited = self.waited;
        if self.entries.is_some_and(|entries| entries.values().flatten().flatten().any(|&at| at == point)) {
            self.lets.insert(point, stmt.clone());
        }
        // A loop starts again at its head, each time it checks.
        if !matches!(stmt, hir::Stmt::Loop { .. } | hir::Stmt::ForEach { .. } | hir::Stmt::ForRange { .. }) {
            self.start(stmt_span(stmt));
        }
        match stmt {
            hir::Stmt::Let(id, value) | hir::Stmt::Observe(id, value) => {
                let local = self.bind_value(*id, value, matches!(stmt, hir::Stmt::Observe(..)));
                if self.needs_drop(self.locals[local.0 as usize]) {
                    self.scopes.last_mut().unwrap().push(Exit::Release(local));
                }
            }
            hir::Stmt::Lend { local, place, argument, .. } => {
                let place = self.place(place.local, &place.path);
                if argument.is_some() {
                    self.argument_places.insert(*local, place);
                } else {
                    let local = self.bind(*local);
                    self.push(Statement::Lend(local, place));
                    self.refers(local);
                }
            }
            hir::Stmt::CheckLent(local) => {
                let place = self.place(*local, &[]);
                if indexed(&place) {
                    self.check_bounds(&place);
                }
            }
            // The context has a new value until the block ends, which
            // restores what the call saved (11.16).
            hir::Stmt::ContextSet { context, value, fields, span } => {
                let made = self.expr(value);
                let saved = self.new_local(Ty::int(crate::types::IntTy::U64));
                let (near, far): (Vec<u32>, Vec<u32>) = fields.iter().partition(|&&field| field < 64);
                let near = near.iter().fold(0u64, |set, field| set | 1 << field);
                let far = far.into_iter().map(|field| Operand::Const(Const::Int(field.into(), Ty::INT)));
                let operands = std::iter::once(made).chain(far).collect();
                let set = Rvalue::Call(hir::Callee::Std(hir::StdFn::ContextSet(*context, near)), operands);
                self.assign(Place::local(saved), set, *span);
                self.scopes.last_mut().unwrap().push(Exit::Restore(saved));
            }
            hir::Stmt::ContextsActivate { activate, span } => {
                let saved = self.new_local(Ty::int(crate::types::IntTy::U64));
                let table = self.expr(activate);
                self.assign(Place::local(saved), Rvalue::Use(table), *span);
                self.scopes.last_mut().unwrap().push(Exit::Restore(saved));
            }
            hir::Stmt::LockSync { guard, inner, handle, mode, span } => {
                let handle = self.expr(handle);
                let guard = self.bind(*guard);
                let lock = Rvalue::TaskOp(hir::TaskOp::Lock(*mode), vec![handle], vec![false], *span);
                self.assign(Place::local(guard), lock, *span);
                // A cancelled task gets an empty guard, which releases nothing.
                self.scopes.last_mut().unwrap().push(Exit::Release(guard));
                if *mode != hir::LockMode::Try {
                    self.cancellation_point(*span, true);
                }
                let inner = self.bind(*inner);
                self.push(Statement::LendAt(inner, Operand::local(guard)));
                self.refers(inner);
            }
            hir::Stmt::AwaitChange(guard, span) => {
                let guard = self.bind(*guard);
                let wait = Rvalue::TaskOp(hir::TaskOp::SyncAwait, vec![Operand::local(guard)], vec![false], *span);
                self.assign(Place::local(guard), wait, *span);
                // It let go of the lock.
                self.cancellation_point(*span, false);
            }
            hir::Stmt::Destructure(pattern, value) => {
                let value = self.expr(value);
                let place = self.place_of(value, pattern.ty);
                let takes = !self.types.is_copy(pattern.ty) && place.path.is_empty() && self.owned(place.local);
                self.bind_moving(pattern, &place, takes);
            }
            hir::Stmt::Assign { local, path, op, value, span } => {
                if op.is_none()
                    && let Some(arms) = in_arms(value, *local, path, self.types)
                {
                    self.expr(&arms);
                    return;
                }
                if op.is_none() && !self.loops.is_empty() && crate::mir_text::remarking() {
                    let name = &self.function.locals[local.0 as usize].name;
                    let mut leaves = Vec::new();
                    arm_values(value, &mut leaves);
                    for leaf in leaves {
                        if let Some(text) = copied_append(leaf, *local, path, self.types, name) {
                            self.remarks.push((leaf.span, text));
                        }
                    }
                }
                // The location (and its indices) is resolved before the value (13.8).
                let place = self.place(*local, path);
                // The string at the place grows in place, and releases
                // itself when it cannot.
                if let Some(rest) = appended(value, *local, path, self.types).filter(|_| op.is_none()) {
                    let mut pieces = vec![Piece::Taken(place.clone())];
                    pieces.extend(self.pieces(rest));
                    self.assign(place, Rvalue::Concat(pieces), *span);
                    return;
                }
                let ty = self.place_ty(&place);
                // `op=` reads the place before its value (5.12): a value
                // that changes the binding, as `n += bump(var n)`, finds the
                // old one kept, and an element is read, its bounds checked,
                // before a value that may act or fail. The checker refuses a
                // value that changes a place with steps (13.8).
                let old = op.map(|_| {
                    let mut changed = false;
                    hir::written(value, &mut |root, _| changed |= self.root_local(root) == Some(place.local));
                    match changed || indexed(&place) && !read_late(value, true) {
                        true => self.copy_operand(Operand::Copy(place.clone()), ty, *span),
                        false => Operand::Copy(place.clone()),
                    }
                });
                let value = self.expr(value);
                let rvalue = match (op, old) {
                    (Some(op), Some(old)) => Rvalue::Binary(*op, old, value),
                    _ => Rvalue::Use(value),
                };
                if self.needs_drop(ty) {
                    // Keep the old value until the new one is stored, so
                    // `x = x` and `x = f(x.field)` stay valid. A compound
                    // assignment (lifted array arithmetic) builds a new value.
                    let value = match rvalue {
                        Rvalue::Use(value) => value,
                        rvalue => self.temp(ty, rvalue, *span),
                    };
                    // A value that shares what the store writes in, as in
                    // `one.next[0] = one`, is counted first: the store then
                    // copies it, and does not put it inside itself.
                    let value = match self.shares_written(&place, &value, ty) {
                        true => self.copy_operand(value, ty, *span),
                        false => value,
                    };
                    let old = self.new_local(ty);
                    self.assign(Place::local(old), Rvalue::Use(Operand::Copy(place.clone())), *span);
                    self.store(place, value, *span);
                    self.push(Statement::Release(Place::local(old)));
                } else {
                    self.assign(place, rvalue, *span);
                }
            }
            hir::Stmt::AssignSlice { local, path, bounds, op, value, span } => {
                let place = self.place(*local, path);
                // The bounds are fixed with the place, before the value
                // runs, as its indices are (13.8).
                let bounds = bounds.each_ref().map(|bound| bound.as_ref().map(|b| Operand::local(self.index_local(b))));
                let value = self.expr(value);
                let ty = self.place_ty(&place);
                let value = match op {
                    Some(op) => {
                        let current = Rvalue::Slice(Operand::Copy(place.clone()), bounds.clone(), *span);
                        let current = self.temp(ty, current, *span);
                        self.temp(ty, Rvalue::Binary(*op, current, value), *span)
                    }
                    // The elements are counted as they are copied, after the
                    // arrays on the way to the place are made its own: one
                    // that is the value, or in it, is counted before.
                    None if self.shares_written(&place, &value, ty) => self.copy_operand(value, ty, *span),
                    None => value,
                };
                self.temp(Ty::UNIT, Rvalue::AssignSlice(place, bounds, value, *span), *span);
            }
            hir::Stmt::Expr(value) => {
                // A discarded place is still read, for its checks.
                if let Operand::Copy(place) = self.expr(value)
                    && !place.path.is_empty()
                {
                    self.temp(value.ty, Rvalue::Use(Operand::Copy(place)), value.span);
                }
            }
            hir::Stmt::Defer { local, closure, call } => {
                // The closure is stored now; the runtime keeps its body and
                // address to run it if a panic unwinds this scope (15.7).
                let value = self.expr(closure);
                let local = self.bind(*local);
                self.store(Place::local(local), value, closure.span);
                if self.needs_drop(closure.ty) {
                    self.scopes.last_mut().unwrap().push(Exit::Release(local));
                }
                let hir::ExprKind::Call(hir::Callee::Fn(body), _, _) = &call.kind else {
                    unreachable!("monomorphization calls a deferred closure directly")
                };
                self.push(Statement::DeferPush(*body, Place::local(local)));
                self.scopes.last_mut().unwrap().push(Exit::Defer(Rc::new(call.clone()), local));
            }
            hir::Stmt::Return(value) => {
                let span = value.as_ref().map_or(Span::default(), |v| v.span);
                let value = value.as_ref().map_or(Operand::Const(Const::Unit), |v| self.expr(v));
                self.emit_return(value, span);
            }
            hir::Stmt::Fail(error) => {
                let (span, ty) = (error.span, error.ty);
                let error = self.expr(error);
                self.note_failure(span, &error, None);
                // A script fails with the errors of all of it (20.3), more
                // than those before this one.
                let error = self.widen(error, ty, span);
                self.emit_fail(error, span);
            }
            hir::Stmt::Break | hir::Stmt::Continue => {
                let lp = self.loops.last().unwrap();
                let target = if matches!(stmt, hir::Stmt::Break) { lp.break_to } else { lp.continue_to };
                let (scope_depth, frame_depth) = (lp.scope_depth, lp.frame_depth);
                self.cleanup_to(scope_depth, frame_depth);
                self.goto(target);
            }
            hir::Stmt::Loop { condition, body, span } => {
                // Where a loop without a condition is written, which
                // nothing in its code tells (`Body::loop_spans`).
                if condition.is_none() && *span != Span::default() {
                    self.loop_spans.push(*span);
                }
                let head = self.new_block();
                let body_block = self.new_block();
                let exit = self.new_block();
                self.goto(head);
                self.switch_to(head);
                self.start(stmt_span(stmt));
                match condition {
                    Some(condition) => {
                        let value = self.in_frame(|b| b.expr(condition));
                        self.terminate(Terminator::Branch(value, body_block, exit));
                    }
                    None => self.goto(body_block),
                }
                self.switch_to(body_block);
                self.loop_body(body, exit, head);
                self.switch_to(exit);
            }
            hir::Stmt::ForEach { pattern, source: array, body } => {
                // Iterate a snapshot: the loop sees the collection as it was
                // when the loop started, even if the body changes the binding.
                let value = self.expr(array);
                // Elements that are not `Copy` move out of a collection the
                // loop took, one at a time, to their one owner.
                let takes = !self.types.is_copy(array.ty)
                    && matches!(&value, Operand::Copy(place) if place.path.is_empty() && self.owned(place.local));
                let snapshot = self.new_local(array.ty);
                match pattern.binds(&|local| self.function.locals[local.0 as usize].lent) {
                    true => self.lend(snapshot, value, array.span),
                    false => self.store(Place::local(snapshot), value, array.span),
                }
                self.hold(snapshot);
                // A string is walked by byte offsets, one scalar at a time.
                let text = array.ty == Ty::STRING;
                let length = if text {
                    Rvalue::StrOp(hir::StrOp::ByteLength, vec![Operand::local(snapshot)], array.span)
                } else {
                    Rvalue::Length(Operand::local(snapshot))
                };
                let length = self.temp(Ty::INT, length, array.span);
                let cursor = self.new_local(Ty::INT);
                let zero = Rvalue::Use(Operand::Const(Const::Int(0, Ty::INT)));
                self.assign(Place::local(cursor), zero, array.span);
                let (head, body_block, step, exit) =
                    (self.new_block(), self.new_block(), self.new_block(), self.new_block());
                self.goto(head);
                self.switch_to(head);
                self.start(stmt_span(stmt));
                let more = Rvalue::Binary(BinOp::Lt, Operand::local(cursor), length);
                let more = self.temp(Ty::BOOL, more, array.span);
                self.terminate(Terminator::Branch(more, body_block, exit));
                self.switch_to(body_block);
                self.loops.push(LoopCx {
                    break_to: exit,
                    continue_to: step,
                    scope_depth: self.scopes.len(),
                    frame_depth: self.frames.len(),
                });
                // The element bindings belong to one iteration.
                self.scopes.push(Vec::new());
                let element = if text {
                    let operands = vec![Operand::local(snapshot), Operand::local(cursor)];
                    let scalar =
                        self.temp(Ty::CHAR, Rvalue::StrOp(hir::StrOp::Decode, operands, array.span), array.span);
                    let Operand::Copy(place) = scalar else { unreachable!() };
                    place
                } else {
                    // An array's snapshot keeps its length, which the cursor
                    // stays under: no check (but in a live build, whose
                    // frames may move to code that reads them differently).
                    let sequence =
                        matches!(self.types.kind(self.types.repr(array.ty)), TyKind::Array(_) | TyKind::Deque(_));
                    match sequence && self.restart.is_none() {
                        true => Place::local(snapshot).in_bounds(cursor),
                        false => Place::local(snapshot).index(cursor, array.span),
                    }
                };
                self.bind_moving(pattern, &element, takes);
                self.in_frame(|b| b.block(body));
                self.leave_scope();
                self.loops.pop();
                self.goto(step);
                self.switch_to(step);
                let next = if text {
                    let operands = vec![Operand::local(snapshot), Operand::local(cursor)];
                    Rvalue::StrOp(hir::StrOp::Next, operands, array.span)
                } else {
                    Rvalue::Increment(Operand::local(cursor))
                };
                self.assign(Place::local(cursor), next, array.span);
                self.goto(head);
                self.switch_to(exit);
            }
            hir::Stmt::ForRange { local, start, end, inclusive, body } => {
                let ty = start.ty;
                // The range's code, which the loop's test is of.
                let range = start.span.to(end.span);
                // The start is what it was before the end ran (5.12).
                let [start, end]: [Operand; 2] = self.in_order([start, end]).try_into().expect("two bounds");
                let cursor = self.new_local(ty);
                self.assign(Place::local(cursor), Rvalue::Use(start), Span::default());
                let last = self.new_local(ty);
                self.assign(Place::local(last), Rvalue::Use(end), Span::default());
                let (head, body_block, step, exit) =
                    (self.new_block(), self.new_block(), self.new_block(), self.new_block());
                self.goto(head);
                self.switch_to(head);
                self.start(stmt_span(stmt));
                let compare = if *inclusive { BinOp::Le } else { BinOp::Lt };
                let more =
                    self.temp(Ty::BOOL, Rvalue::Binary(compare, Operand::local(cursor), Operand::local(last)), range);
                self.terminate(Terminator::Branch(more, body_block, exit));
                self.switch_to(body_block);
                let binding = self.bind(*local);
                self.assign(Place::local(binding), Rvalue::Use(Operand::local(cursor)), Span::default());
                self.loop_body(body, exit, step);
                // The successor is only computed while `cursor < last`, so the
                // increment cannot overflow even at the type's maximum.
                self.switch_to(step);
                if *inclusive {
                    let done = self.temp(
                        Ty::BOOL,
                        Rvalue::Binary(BinOp::Eq, Operand::local(cursor), Operand::local(last)),
                        Span::default(),
                    );
                    let next = self.new_block();
                    self.terminate(Terminator::Branch(done, exit, next));
                    self.switch_to(next);
                }
                self.assign(Place::local(cursor), Rvalue::Increment(Operand::local(cursor)), Span::default());
                self.goto(head);
                self.switch_to(exit);
            }
        }
        if pointed && self.waited > waited {
            self.points[point as usize].waits = true;
        }
    }

    /// The pieces of an interpolation, those of one inside it among them, as
    /// a generic value's `Display` is.
    fn pieces(&mut self, segments: &[hir::Segment]) -> Vec<Piece> {
        fn flat<'h>(segments: &'h [hir::Segment], out: &mut Vec<&'h hir::Segment>) {
            for segment in segments {
                match segment {
                    hir::Segment::Value(hir::Expr { kind: hir::ExprKind::Interpolate(inner), .. }) => flat(inner, out),
                    segment => out.push(segment),
                }
            }
        }
        let mut segments_flat = Vec::new();
        flat(segments, &mut segments_flat);
        let values: Vec<&hir::Expr> = segments_flat
            .iter()
            .filter_map(|segment| match segment {
                hir::Segment::Value(value) => Some(value),
                hir::Segment::Text(_) => None,
            })
            .collect();
        let mut operands = self.in_order(values.iter().copied()).into_iter();
        segments_flat
            .into_iter()
            .map(|segment| match segment {
                hir::Segment::Text(text) => Piece::Text(text.clone()),
                hir::Segment::Value(value) => Piece::Value(operands.next().expect("one per value"), value.ty),
            })
            .collect()
    }

    /// For operands that move into a collection: which must be retained
    /// because they were copied rather than taken from a temporary.
    fn move_flags(&mut self, operands: &[Operand], moves: &[bool], types: &[Ty]) -> Vec<bool> {
        operands
            .iter()
            .zip(moves)
            .zip(types)
            .map(|((operand, &moves), &ty)| {
                let counted = moves
                    && self.needs_drop(ty)
                    && matches!(operand, Operand::Copy(_))
                    && !self.take_temporary(operand);
                if counted {
                    self.shareable(ty);
                }
                counted
            })
            .collect()
    }

    /// The operands of what takes those that `moves` says, with which of them
    /// it retains (`move_flags`), once each index that may panic was read,
    /// as those of the place it changes were (`read_before_taking`): it takes
    /// a temporary, or a count more of what is not one, before it reads the
    /// others and that place.
    fn taken(
        &mut self,
        operands: Vec<Operand>,
        moves: &[bool],
        types: &[Ty],
        changed: Option<&Place>,
        span: Span,
    ) -> (Vec<Operand>, Vec<bool>) {
        let mut operands = operands;
        let counted = |at: usize| moves[at] && self.needs_drop(types[at]) && matches!(operands[at], Operand::Copy(_));
        let read = |at: usize| matches!(&operands[at], Operand::Copy(place) if indexed(place));
        // One counted alone is read before it is, and nothing panics after.
        let changed = changed.filter(|place| indexed(place));
        let all = 0..operands.len();
        let lost =
            |at: usize| counted(at) && (changed.is_some() || all.clone().any(|other| other != at && read(other)));
        if all.clone().any(lost) {
            operands = self.read_before_taking(operands, types, span);
            if let Some(place) = changed
                && self.recovering
                && self.cleaning == 0
            {
                self.check_bounds(place);
            }
        }
        let flags = self.move_flags(&operands, moves, types);
        (operands, flags)
    }

    /// A local holding the value of an index expression.
    fn index_local(&mut self, index: &hir::Expr) -> Local {
        // Fix each index before evaluating the next projection. Copying
        // all indices at the end is too late for grid[i][advance(var i)],
        // and for `grid[{ i }][advance(var i)]`, whose block gives `i`.
        let mut value = index;
        while let hir::ExprKind::Block(block) = &value.kind
            && let Some(tail) = &block.tail
        {
            value = tail;
        }
        let mutable = matches!(value.kind, hir::ExprKind::Local(id) if self.function.locals[id.0 as usize].mutable);
        match self.expr(index) {
            Operand::Copy(Place { local, path }) if path.is_empty() && !mutable => local,
            value => {
                let local = self.new_local(Ty::INT);
                self.assign(Place::local(local), Rvalue::Use(value), index.span);
                local
            }
        }
    }

    fn place(&mut self, local: LocalId, path: &[hir::PlaceStep]) -> Place {
        if let Some(place) = self.argument_places.get(&local) {
            debug_assert!(path.is_empty());
            return place.clone();
        }
        let mut place = Place::local(self.bind(local));
        for step in path {
            place = match step {
                hir::PlaceStep::Field(index) => place.field(*index),
                hir::PlaceStep::Index(index) => {
                    let local = self.index_local(index);
                    place.index(local, index.span)
                }
                hir::PlaceStep::Entry { key, default } => self.entry(place, key, default),
            };
        }
        place
    }

    /// The value of the entry of `key` in the map at `map`, put there with
    /// `default` first when it is missing (10.11): the entry at the key's
    /// position, or at the last one after the insertion, which evaluates
    /// `default` only then.
    fn entry(&mut self, map: Place, key: &hir::Expr, default: &hir::Expr) -> Place {
        let (span, key_ty) = (key.span, key.ty);
        let changed = self.changed_in(default);
        let operand = self.expr(key);
        let key = match self.kept(operand, &changed, key) {
            Operand::Copy(Place { local, path }) if path.is_empty() => Operand::local(local),
            value => {
                let local = self.new_local(key_ty);
                self.assign(Place::local(local), Rvalue::Use(value), span);
                Operand::local(local)
            }
        };
        let position = self.new_local(Ty::INT);
        let find = Rvalue::MapOp(hir::MapOp::Position, vec![Operand::Copy(map.clone()), key.clone()], span);
        self.assign(Place::local(position), find, span);
        let zero = Operand::Const(Const::Int(0, Ty::INT));
        let missing = self.temp(Ty::BOOL, Rvalue::Binary(BinOp::Lt, Operand::local(position), zero), span);
        let (insert, done) = (self.new_block(), self.new_block());
        self.terminate(Terminator::Branch(missing, insert, done));
        self.switch_to(insert);
        self.in_frame(|b| {
            let value = b.expr(default);
            // The map takes a reference of its own to the key, which stays
            // its owner's, and the value, unless it is a temporary.
            let retain =
                vec![b.needs_drop(key_ty), b.move_flags(std::slice::from_ref(&value), &[true], &[default.ty])[0]];
            let TyKind::Map(_, entry) = *b.types.kind(b.place_ty(&map)) else { unreachable!("an entry of a map") };
            let replaced = b.types.lookup(&TyKind::Option(entry)).expect("the checker interns `V?` with every map");
            let insert = Rvalue::Mutate(hir::Mutation::Insert, map.clone(), vec![key, value], retain, span);
            b.temp(replaced, insert, span);
            let length = b.temp(Ty::INT, Rvalue::Length(Operand::Copy(map.clone())), span);
            // A length less one cannot overflow.
            let last = Rvalue::Exact(BinOp::Sub, length, Operand::Const(Const::Int(1, Ty::INT)));
            b.assign(Place::local(position), last, span);
        });
        self.goto(done);
        self.switch_to(done);
        // Within bounds: where the key was found, or the last entry, the
        // one just added.
        map.in_bounds(position).field(1)
    }

    fn loop_body(&mut self, body: &hir::Block, break_to: BlockId, continue_to: BlockId) {
        self.loops.push(LoopCx {
            break_to,
            continue_to,
            scope_depth: self.scopes.len(),
            frame_depth: self.frames.len(),
        });
        // Each iteration owns its temporaries, including those of the
        // body's final expression.
        self.in_frame(|b| b.block(body));
        self.loops.pop();
        self.goto(continue_to);
    }

    // ---- expressions -------------------------------------------------------

    /// The operands of a call's arguments, in order. Values read from a
    /// place the call lends are copied first, so the callee's changes
    /// through the loan cannot reach them; a region is lent as a copy of its
    /// elements, which the callee changes but cannot resize and which go
    /// back in place after the call (16.4).
    fn call_operands(
        &mut self,
        args: &[hir::Expr],
        modes: &[crate::ast::Mode],
        span: Span,
    ) -> (Vec<Operand>, Vec<RegionCopy>) {
        let lent: Vec<hir::LocalId> = args
            .iter()
            .filter_map(|a| match &a.kind {
                hir::ExprKind::Loan(place) | hir::ExprKind::Region(place, _) => Some(place.local),
                _ => None,
            })
            .collect();
        let mut operands = Vec::new();
        let consumes = self.consumes_callee(args);
        let transfers = consumes || self.takes_some(args, modes);
        let mut loans: Vec<Lent> = Vec::new();
        let mut regions = Vec::new();
        let later = self.later_changed(&args.iter().collect::<Vec<_>>());
        // The regions whose bases are not checked yet; the call checks those
        // left at the end.
        let mut unchecked: Vec<(&hir::Place, Place)> = Vec::new();
        for (index, arg) in args.iter().enumerate() {
            for (_, place) in unchecked.extract_if(.., |(region, _)| checked_before(region, arg)) {
                self.check_bounds(&place);
            }
            // What a later argument may do or fail with comes after the
            // bounds of an indexed loan or region's base (5.12).
            let effects = !args[index + 1..].iter().all(waits_for_call);
            if let hir::ExprKind::Region(place, bounds) | hir::ExprKind::SharedRegion(place, bounds) = &arg.kind {
                let origin = place;
                // The place and bounds are fixed now, for the copy back.
                let place = self.place(place.local, &place.path);
                let bounds = bounds.each_ref().map(|b| {
                    b.as_ref().map(|b| match self.expr(b) {
                        read @ Operand::Copy(_) => self.copy_operand(read, Ty::INT, b.span),
                        constant => constant,
                    })
                });
                // The bounds are operands of the place, as its indices are:
                // they run before its base is checked, whatever follows.
                if indexed(&place) {
                    unchecked.push((origin, place.clone()));
                }
                let shared = matches!(arg.kind, hir::ExprKind::SharedRegion(..));
                loans.push(Lent { place: place.clone(), region: Some(bounds.clone()), shared });
                // Every view, shared or not, is made once all bases and
                // bounds are evaluated (16.4).
                regions.push(RegionCopy {
                    index: operands.len(),
                    place,
                    bounds,
                    ty: arg.ty,
                    span: arg.span,
                    copy: None,
                    shared,
                });
                operands.push(Operand::Const(Const::Unit));
                continue;
            }
            let operand = self.expr(arg);
            let loan = matches!(arg.kind, hir::ExprKind::Loan(_));
            let reads_lent = !loan
                && matches!(&operand, Operand::Copy(place)
                    if lent.iter().any(|&l| self.root_local(l) == Some(place.local)));
            if let (true, Operand::Copy(place)) = (loan, &operand) {
                loans.push(Lent { place: place.clone(), region: None, shared: false });
                if (effects || transfers) && indexed(place) {
                    // Bounds are checked in the order of the arguments.
                    for (_, region) in unchecked.drain(..) {
                        self.check_bounds(&region);
                    }
                    self.check_bounds(place);
                }
            }
            // An indexed read can panic. Force it before evaluating a
            // later argument even when that argument writes nothing, and
            // before the call takes any.
            let indexed = (index + 1 < args.len() || transfers)
                && !loan
                && matches!(&operand, Operand::Copy(place)
                if place.path.iter().any(|step| matches!(step, Proj::Index(..))));
            let operand = match (reads_lent || indexed, loan) {
                (true, _) => self.copy_operand(operand, arg.ty, arg.span),
                (false, false) => self.kept(operand, &later[index], arg),
                (false, true) => operand,
            };
            operands.push(operand);
        }
        // All the bounds are checked before any overlap (16.4): each place's,
        // then those of each region, as its view is made. Two loans of
        // elements leave theirs to the call, and to the way that finds them
        // the same.
        let early = loans.len() > 1 && !regions.is_empty() || loans.len() > 2;
        for loan in loans.iter().filter(|loan| early && indexed(&loan.place)) {
            self.check_bounds(&loan.place);
        }
        for region in &mut regions {
            let copy = Rvalue::Slice(Operand::Copy(region.place.clone()), region.bounds.clone(), region.span);
            operands[region.index] = self.temp(region.ty, copy, region.span);
            region.copy = Some(operands[region.index].clone());
        }
        self.check_disjoint(&loans, early, span);
        // A shared view goes back nowhere.
        regions.retain(|region| !region.shared);
        // Only now does the callee take the arguments: until the call is
        // entered, what leaves the evaluation of one finds the others here.
        // The call of a `defer` or a `spawn` takes them from what the
        // closure captured. The closure that a call consumes goes to a
        // temporary, which the call borrows.
        if consumes && let Operand::Copy(place) = &operands[0] {
            operands[0] = self.give(place.clone(), args[0].span);
        }
        if transfers {
            for (index, operand) in operands.iter_mut().enumerate() {
                let takes = modes.get(index).is_some_and(|&mode| owns_argument(self.types, mode, args[index].ty));
                if !takes || self.take_temporary(operand) {
                    continue;
                }
                if let Operand::Copy(place) = operand {
                    *operand = self.give(place.clone(), args[index].span);
                    self.take_temporary(operand);
                }
            }
        }
        (operands, regions)
    }

    /// Whether a call with these arguments takes any of them.
    fn takes_some(&self, args: &[hir::Expr], modes: &[crate::ast::Mode]) -> bool {
        args.iter().zip(modes).any(|(arg, &mode)| owns_argument(self.types, mode, arg.ty))
    }

    /// Whether a call consumes the closure it calls (`CallOnce`, 11.8), which
    /// a binding, a capture or a value that holds it lends.
    fn consumes_callee(&self, args: &[hir::Expr]) -> bool {
        args.first().is_some_and(|callee| {
            matches!(&callee.kind, hir::ExprKind::Loan(place)
                if self.function.moves.contains(&(place.local, callee.span)))
                && !self.types.is_copy(callee.ty)
                && self.needs_drop(callee.ty)
        })
    }

    /// After a call: the regions it borrowed go back in place.
    fn give_back(&mut self, regions: Vec<RegionCopy>) {
        for region in regions {
            let copy = region.copy.expect("made before the call");
            self.temp(Ty::UNIT, Rvalue::AssignSlice(region.place, region.bounds, copy, region.span), region.span);
        }
    }

    /// What an expression gives. One of type `Never` gives nothing: the code
    /// ends there, after the way out of a cancelled task when it is a call,
    /// which does come back then (11.15).
    fn expr(&mut self, e: &hir::Expr) -> Operand {
        let value = self.evaluated(e);
        if e.ty == Ty::NEVER && self.ended != Some(self.current) {
            self.terminate(Terminator::Unreachable);
        }
        value
    }

    fn evaluated(&mut self, e: &hir::Expr) -> Operand {
        match &e.kind {
            hir::ExprKind::Int(value) => Operand::Const(Const::Int(*value, e.ty)),
            hir::ExprKind::Float(value) => Operand::Const(Const::Float(value.to_bits(), e.ty)),
            hir::ExprKind::Char(c) => Operand::Const(Const::Char(*c)),
            hir::ExprKind::Convert(value) => {
                let value = self.expr(value);
                self.temp(e.ty, Rvalue::Convert(value), e.span)
            }
            hir::ExprKind::Bool(value) => Operand::Const(Const::Bool(*value)),
            hir::ExprKind::Str(text) => Operand::Const(Const::Str(text.clone())),
            hir::ExprKind::Bytes(bytes) => Operand::Const(Const::Bytes(bytes.clone(), e.ty)),
            hir::ExprKind::Unit => Operand::Const(Const::Unit),
            hir::ExprKind::Local(id) => {
                let local = self.hir_locals[id.0 as usize].expect("local lowered before use");
                // A binding whose type is not `Copy` gives its references
                // away where it moves, so a `Sender` closes its channel and a
                // `Join` waits when its new owner is done with it.
                if !self.types.is_copy(e.ty) && self.function.moves.contains(&(*id, e.span)) {
                    let moved = self.temp(e.ty, Rvalue::Use(Operand::local(local)), e.span);
                    let Operand::Copy(Place { local: temp, .. }) = moved else { unreachable!() };
                    self.own(temp);
                    if let Some(again) = &mut self.again {
                        again.moved = true;
                    }
                    self.push(Statement::Clear(local));
                    return moved;
                }
                Operand::local(local)
            }
            hir::ExprKind::Aggregate(items) => {
                let components = self.in_order(items);
                self.aggregate(e.ty, components, e.span)
            }
            hir::ExprKind::Record(values) => {
                // Evaluate in source order, then place in declaration order.
                let mut components = vec![Operand::Const(Const::Unit); values.len()];
                let evaluated = self.in_order(values.iter().map(|(_, value)| value));
                for ((index, _), value) in values.iter().zip(evaluated) {
                    components[*index as usize] = value;
                }
                self.aggregate(e.ty, components, e.span)
            }
            hir::ExprKind::With(base, updates) => {
                // The base first and then each value, as they are written (9.3).
                let values = std::iter::once(&**base).chain(updates.iter().map(|(_, value)| value));
                let mut values = self.in_order(values).into_iter();
                let Some(mut base) = values.next() else { unreachable!("records are places") };
                let count = self.types.components(e.ty).expect("record").len() as u32;
                // An element is read here where a value may be out of bounds
                // too, and where all its fields are replaced, which reads
                // none of them.
                let read = |(_, value): &(_, hir::Expr)| read_late(value, false);
                if matches!(&base, Operand::Copy(place) if indexed(place))
                    && (updates.len() as u32 == count || !updates.iter().all(read))
                {
                    base = self.copy_operand(base, e.ty, e.span);
                }
                let Operand::Copy(base) = base else { unreachable!("a record is read from a place") };
                let mut components: Vec<Operand> = (0..count).map(|i| Operand::Copy(base.field(i))).collect();
                for ((index, _), value) in updates.iter().zip(values) {
                    components[*index as usize] = value;
                }
                // A base that is not `Copy` gives the rest of its fields up.
                if !self.types.is_copy(e.ty) && base.path.is_empty() && self.owned(base.local) {
                    for index in (0..count).filter(|index| updates.iter().all(|(updated, _)| updated != index)) {
                        let part = base.field(index);
                        if !self.types.is_copy(self.place_ty(&part)) {
                            components[index as usize] = self.move_out(part, e.span);
                        }
                    }
                }
                self.aggregate(e.ty, components, e.span)
            }
            // A field whose initial value is computed, in the `Ref` that
            // holds it where the code runs, which the first read computes:
            // a wait (11.16).
            hir::ExprKind::Field(base, index)
                if let hir::ExprKind::ContextRead(context, reference) = base.kind
                    && self.computed.get(context as usize).is_some_and(|set| set & 1 << (*index).min(63) != 0) =>
            {
                let held = self.new_local(reference);
                let get = Rvalue::Call(hir::Callee::Std(hir::StdFn::ContextField(context, *index)), Vec::new());
                self.push(Statement::Assign(Place::local(held), Box::new(get), e.span));
                self.cancellation_point(e.span, true);
                Operand::Copy(Place::local(held).deref().field(*index))
            }
            // A capture its closure gives away, as the call consumes it.
            hir::ExprKind::Field(base, index)
                if let hir::ExprKind::Local(env) = base.kind
                    && !self.types.is_copy(e.ty)
                    && self.function.moves.contains(&(env, e.span)) =>
            {
                let local = self.hir_locals[env.0 as usize].expect("the closure is a parameter");
                self.give(Place::local(local).field(*index), e.span)
            }
            hir::ExprKind::Field(base, index) => match self.expr(base) {
                Operand::Copy(place) => {
                    let part = place.field(*index);
                    // A temporary gives up a part that is not `Copy`.
                    match self.types.is_copy(e.ty) || !place.path.is_empty() || !self.owned(place.local) {
                        true => Operand::Copy(part),
                        false => self.move_out(part, e.span),
                    }
                }
                Operand::Const(_) => unreachable!("aggregates are places"),
            },
            // Newtypes share their value's representation.
            hir::ExprKind::Retype(inner) => {
                let value = self.expr(inner);
                // A C function from an address is called through a value of
                // its type, as a function of a library is (standard library
                // 19.3).
                match self.types.kind(e.ty) {
                    TyKind::CFn(..) if inner.ty != e.ty => self.temp(e.ty, Rvalue::Use(value), e.span),
                    _ => value,
                }
            }
            // The task's value of the context, read in place: the task's
            // contexts hold its `Ref` while the code runs (11.16).
            hir::ExprKind::ContextRead(context, reference) => {
                let held = self.new_local(*reference);
                let get = Rvalue::Call(hir::Callee::Std(hir::StdFn::ContextGet(*context)), Vec::new());
                self.push(Statement::Assign(Place::local(held), Box::new(get), e.span));
                Operand::Copy(Place::local(held).deref())
            }
            hir::ExprKind::RefValue(reference) => {
                let value = self.expr(reference);
                Operand::Copy(self.place_of(value, reference.ty).deref())
            }
            hir::ExprKind::Variant(variant, values) => {
                let count = self.types.variants(e.ty).expect("enum")[*variant as usize].len();
                let mut components = vec![Operand::Const(Const::Unit); count];
                let evaluated = self.in_order(values.iter().map(|(_, value)| value));
                for ((index, _), value) in values.iter().zip(evaluated) {
                    components[*index as usize] = value;
                }
                self.variant(e.ty, *variant, components, e.span)
            }
            hir::ExprKind::Widen(inner) => {
                let value = self.expr(inner);
                self.widen_into(value, inner.ty, e.ty, e.span)
            }
            hir::ExprKind::Match(scrutinee, arms) => self.match_expr(e, scrutinee, arms),
            hir::ExprKind::Array(items) => {
                let TyKind::Array(element) = *self.types.kind(e.ty) else { unreachable!() };
                let values: Vec<Operand> = self.in_order(items);
                // The array itself is made before its elements are read.
                let values = self.read_before_taking(values, &vec![element; items.len()], e.span);
                let counted = self.needs_drop(element);
                let retain = values
                    .iter()
                    .map(|v| counted && matches!(v, Operand::Copy(_)) && !self.take_temporary(v))
                    .collect();
                self.temp(e.ty, Rvalue::Array(values, retain), e.span)
            }
            hir::ExprKind::Index(base, index) => {
                let array = self.expr(base);
                // Read before its index runs (5.12), which may change it.
                let array = self.kept(array, &self.changed_in(index), base);
                let base = self.place_of(array, base.ty);
                let index = self.index_local(index);
                Operand::Copy(base.index(index, e.span))
            }
            hir::ExprKind::Slice(base, parts) => {
                let array = self.expr(base);
                let changed: Vec<Changed> = parts.iter().flatten().flat_map(|part| self.changed_in(part)).collect();
                let base = self.kept(array, &changed, base);
                // Each bound is read at its turn: a later one may change it.
                let mut bounds = self.in_order(parts.iter().flatten().map(|part| &**part)).into_iter();
                let parts = parts.each_ref().map(|part| part.as_ref().and_then(|_| bounds.next()));
                self.temp(e.ty, Rvalue::Slice(base, parts, e.span), e.span)
            }
            hir::ExprKind::ArrayOp(op, operands) => {
                let operands = self.in_order(operands);
                self.temp(e.ty, Rvalue::ArrayOp(*op, operands, e.span), e.span)
            }
            // The callee receives the place's address (see `Body::loans`).
            hir::ExprKind::Loan(place) => Operand::Copy(self.place(place.local, &place.path)),
            // A map's entry, found or added, read where it is.
            hir::ExprKind::PlaceValue(place) => Operand::Copy(self.place(place.local, &place.path)),
            hir::ExprKind::Region(..) | hir::ExprKind::SharedRegion(..) => {
                unreachable!("a region is only lent to a call")
            }
            hir::ExprKind::Length(collection) => {
                let collection = self.expr(collection);
                self.temp(e.ty, Rvalue::Length(collection), e.span)
            }
            hir::ExprKind::StrOp(op, operands) => {
                let operands = self.in_order(operands);
                self.temp(e.ty, Rvalue::StrOp(*op, operands, e.span), e.span)
            }
            hir::ExprKind::Pointer(op, operands) => {
                let types: Vec<Ty> = operands.iter().map(|o| o.ty).collect();
                let operands: Vec<Operand> = self.in_order(operands);
                let write = *op == hir::PointerOp::Write;
                let moves: Vec<bool> = (0..operands.len()).map(|at| write && at == 1).collect();
                let (operands, flags) = self.taken(operands, &moves, &types, None, e.span);
                let retain = flags.contains(&true);
                self.temp(e.ty, Rvalue::Pointer(*op, operands, retain), e.span)
            }
            hir::ExprKind::Map(entries) => {
                let map = self.temp(e.ty, Rvalue::MapOp(hir::MapOp::New, Vec::new(), e.span), e.span);
                let Operand::Copy(place) = map.clone() else { unreachable!() };
                let TyKind::Map(_, value) = *self.types.kind(e.ty) else { unreachable!() };
                let result = self.types.lookup(&TyKind::Option(value));
                for (key, value) in entries {
                    let operands = self.in_order([key, value]);
                    let (operands, flags) = self.taken(operands, &[true, true], &[key.ty, value.ty], None, e.span);
                    let rvalue = Rvalue::Mutate(hir::Mutation::Insert, place.clone(), operands, flags, e.span);
                    // A repeated dynamic key replaces the value (10.12); the
                    // replaced one is released with this temporary.
                    self.temp(result.expect("the checker interns `V?` with every map"), rvalue, e.span);
                }
                map
            }
            hir::ExprKind::Set(items) => {
                let set = self.temp(e.ty, Rvalue::MapOp(hir::MapOp::New, Vec::new(), e.span), e.span);
                let Operand::Copy(place) = set.clone() else { unreachable!() };
                for item in items {
                    let operands = vec![self.expr(item)];
                    let flags = self.move_flags(&operands, &[true], &[item.ty]);
                    let rvalue = Rvalue::Mutate(hir::Mutation::Insert, place.clone(), operands, flags, e.span);
                    self.temp(Ty::BOOL, rvalue, e.span);
                }
                set
            }
            hir::ExprKind::MapOp(op, operands) => {
                let operands = self.in_order(operands);
                self.temp(e.ty, Rvalue::MapOp(*op, operands, e.span), e.span)
            }
            hir::ExprKind::Mutate(mutation, place, values) => {
                let place = self.place(place.local, &place.path);
                // The bounds of what changes come before what its arguments
                // do or fail with (5.12), an element out of bounds too: read
                // into a value of no size, which only checks them. They
                // cannot change it, so nothing of the place panics after.
                let checked = *mutation != hir::Mutation::Put
                    && indexed(&place)
                    && !values.iter().all(|value| read_late(value, false));
                if checked {
                    self.temp(Ty::UNIT, Rvalue::Use(Operand::Copy(place.clone())), e.span);
                }
                let types: Vec<Ty> = values.iter().map(|v| v.ty).collect();
                let operands: Vec<Operand> = self.in_order(values);
                // Inserted values move into the collection; positions and
                // looked-up keys do not.
                let moves = mutation.moves(operands.len());
                let (operands, flags) = self.taken(operands, &moves, &types, (!checked).then_some(&place), e.span);
                let mutation = match mutation {
                    hir::Mutation::Put => hir::Mutation::Insert,
                    mutation => *mutation,
                };
                self.temp(e.ty, Rvalue::Mutate(mutation, place, operands, flags, e.span), e.span)
            }
            hir::ExprKind::Try(inner) => {
                let value = self.expr(inner);
                let place = self.place_of(value, inner.ty);
                if let TyKind::Result(_, Ty::NEVER) = *self.types.kind(inner.ty) {
                    return self.payload(&place, OK, e.span);
                }
                let is_option = matches!(self.types.kind(inner.ty), TyKind::Option(_));
                let (failure, success) = if is_option { (NONE, SOME) } else { (ERR, OK) };
                let tag_ty = self.types.tag_ty(inner.ty);
                let tag = self.temp(tag_ty, Rvalue::Discriminant(place.clone()), e.span);
                let failed = Rvalue::Binary(BinOp::Eq, tag, Operand::Const(Const::Int(failure as i128, tag_ty)));
                let failed = self.temp(Ty::BOOL, failed, e.span);
                let (exit, next) = (self.new_block(), self.new_block());
                self.terminate(Terminator::Branch(failed, exit, next));
                self.switch_to(exit);
                if is_option {
                    let none = self.variant(self.success_ty(), NONE, Vec::new(), e.span);
                    self.emit_return(none, e.span);
                } else {
                    let TyKind::Result(_, error_ty) = *self.types.kind(inner.ty) else { unreachable!() };
                    // The error as it came, before a union takes it in.
                    let came = self.payload(&place, ERR, e.span);
                    self.note_failure(e.span, &came, Some(inner));
                    let error = self.widen(came, error_ty, e.span);
                    self.emit_fail(error, e.span);
                }
                self.switch_to(next);
                let payload = place.variant_field(success, 0);
                // A temporary gives its payload up rather than lend it.
                match place.path.is_empty() && self.owned(place.local) && self.needs_drop(self.place_ty(&payload)) {
                    true => self.move_out(payload, e.span),
                    false => Operand::Copy(payload),
                }
            }
            hir::ExprKind::FnValue(id, _) => self.temp(e.ty, Rvalue::FnValue(*id), e.span),
            hir::ExprKind::ExternFn(id) => self.temp(e.ty, Rvalue::ExternFn(*id), e.span),
            // A function or a closure without captures: nothing to evaluate.
            hir::ExprKind::Callback(inner, id) => {
                let closure = !matches!(inner.kind, hir::ExprKind::FnValue(..));
                self.temp(e.ty, Rvalue::Callback(*id, closure), e.span)
            }
            hir::ExprKind::Layout(ty, align) => self.temp(Ty::INT, Rvalue::Layout(*ty, *align), e.span),
            hir::ExprKind::Lanes(ty) => {
                let lanes = crate::simd::lane_count(self.types, *ty).expect("a vector") as i128;
                Operand::Const(Const::Int(lanes, Ty::INT))
            }
            hir::ExprKind::Reflect(op, ty, values) => {
                let operands: Vec<Operand> = self.in_order(values);
                // A boxed value moves into the box, or is retained there.
                let retain = *op == hir::ReflectOp::Box && self.move_flags(&operands, &[true], &[values[0].ty])[0];
                self.temp(e.ty, Rvalue::Reflect(*op, *ty, operands, retain), e.span)
            }
            hir::ExprKind::Fixed(value) => {
                let value = self.expr(value);
                self.temp(e.ty, Rvalue::Fixed(value, e.span), e.span)
            }
            hir::ExprKind::CursorNext(cursor, kind) => self.cursor_next(cursor, *kind, e),
            hir::ExprKind::CallValue(callee, args) => {
                let modes = match self.types.kind(callee.ty) {
                    TyKind::Fn(_, _, _, modes, _) => modes.as_slice(),
                    _ => &[],
                };
                let value = self.expr(callee);
                let changed: Vec<Changed> = args.iter().flat_map(|arg| self.changed_in(arg)).collect();
                // An indexed callee can panic before the arguments run (5.12),
                // and always does before the call takes any of them.
                let early = !args.iter().all(waits_for_call) || self.takes_some(args, modes);
                let callee = match matches!(&value, Operand::Copy(place) if indexed(place)) && early {
                    true => self.copy_operand(value, callee.ty, callee.span),
                    false => self.kept(value, &changed, callee),
                };
                let (operands, regions) = self.call_operands(args, modes, e.span);
                let result = self.temp(e.ty, Rvalue::CallIndirect(callee, operands), e.span);
                self.give_back(regions);
                self.cancellation_point(e.span, true);
                result
            }
            hir::ExprKind::Erase(closure, body) => {
                let ty = closure.ty;
                let value = self.expr(closure);
                let retain = self.move_flags(std::slice::from_ref(&value), &[true], &[ty])[0];
                self.temp(e.ty, Rvalue::Erase(value, *body, retain), e.span)
            }
            hir::ExprKind::TestMembers(members) => {
                let mut values = Vec::new();
                for (node, member) in members {
                    let value = self.expr(member);
                    let retain = self.move_flags(std::slice::from_ref(&value), &[true], &[member.ty])[0];
                    values.push((*node, value, retain));
                }
                self.temp(Ty::UNIT, Rvalue::TestMembers(values), e.span)
            }
            hir::ExprKind::Spawn(body) => self.spawn(e, body, false),
            // `spawn detached`: the task starts detached, so that it never
            // belongs to a `recover` nor holds a deadline (11.11, 11.17).
            hir::ExprKind::TaskOp(hir::TaskOp::Detach, operands)
                if let hir::ExprKind::Spawn(body) = &operands[0].kind =>
            {
                let join = self.spawn(&operands[0], body, true);
                self.temp(e.ty, Rvalue::TaskOp(hir::TaskOp::Detach, vec![join], vec![false], e.span), e.span)
            }
            hir::ExprKind::TaskOp(hir::TaskOp::GroupWait, operands) => self.group_wait(e, &operands[0]),
            hir::ExprKind::Select(arms, otherwise) => self.select(e, arms, otherwise.as_deref()),
            hir::ExprKind::TaskOp(op, operands) => {
                let types: Vec<Ty> = operands.iter().map(|o| o.ty).collect();
                let values: Vec<Operand> = self.in_order(operands);
                // A join moves into a group, a value into a channel, and a
                // state into its cell.
                let moves: Vec<bool> = (0..values.len()).map(|i| op.moves_in(i)).collect();
                let (values, flags) = self.taken(values, &moves, &types, None, e.span);
                let result = self.temp(e.ty, Rvalue::TaskOp(*op, values, flags, e.span), e.span);
                if op.waits() {
                    // A barrier counted the task.
                    self.cancellation_point(e.span, *op != hir::TaskOp::BarrierWait);
                }
                result
            }
            hir::ExprKind::Call(callee, _, args) => {
                if let Some(known) = known_cpu(e, self.level) {
                    return Operand::Const(Const::Bool(known));
                }
                let modes = match callee {
                    hir::Callee::Fn(id) => self.functions[id.0 as usize].modes.as_slice(),
                    _ => &[],
                };
                let (operands, regions) = self.call_operands(args, modes, e.span);
                let once = self.consumes_callee(args).then(|| operands[0].clone());
                let result = self.temp(e.ty, Rvalue::Call(*callee, operands), e.span);
                self.give_back(regions);
                // The call consumed the closure: what it did not give away
                // goes as the call ends, once what it lent is written back,
                // as a cancellation may end the wait for a task of its there.
                if let Some(Operand::Copy(closure)) = once
                    && self.take_temporary(&Operand::Copy(closure.clone()))
                {
                    self.push(Statement::Release(closure));
                }
                let mut stops = match callee {
                    // The check is the caller's: it is where a function ends.
                    hir::Callee::Std(hir::StdFn::CutCheckpoint) => Stops::Never,
                    _ => self.call_stops(*callee),
                };
                // The library's methods of `Sink` and `Source` ask nothing, so
                // that those who write a value to memory do not pay for it.
                if stops == Stops::Never
                    && self.waits.is_none_or(|waits| waits.streams)
                    && self.by_events.contains(&e.span)
                {
                    self.std_call(hir::StdFn::CutCheckpoint, e.span);
                    stops = Stops::WhenCut;
                }
                if stops != Stops::Never {
                    // Not again: a virtual clock moved, a part was written, or
                    // a native may have done part of its work.
                    use hir::StdFn;
                    let moved = stops == Stops::WhenCut
                        || matches!(
                            callee,
                            hir::Callee::Std(StdFn::ClockSettle | StdFn::ClockAdvance | StdFn::Native(_))
                        );
                    self.cancellation_point_after(e.span, stops, !moved, |_| {});
                }
                result
            }
            hir::ExprKind::Unary(op, operand) => {
                let operand = self.expr(operand);
                self.temp(e.ty, Rvalue::Unary(*op, operand), e.span)
            }
            hir::ExprKind::Binary(op @ (BinOp::And | BinOp::Or), left, right) => {
                let sides = (left.span, right.span);
                let result = self.new_local(Ty::BOOL);
                let left = self.expr(left);
                let (rhs, short, join) = (self.new_block(), self.new_block(), self.new_block());
                self.way(Some(rhs), e.span, sides.1, "evaluated");
                self.way(Some(short), e.span, sides.0, "short-circuited");
                let branch = if *op == BinOp::And {
                    Terminator::Branch(left, rhs, short)
                } else {
                    Terminator::Branch(left, short, rhs)
                };
                self.terminate(branch);
                self.switch_to(short);
                let short_value = Rvalue::Use(Operand::Const(Const::Bool(*op == BinOp::Or)));
                self.assign(Place::local(result), short_value, e.span);
                self.goto(join);
                self.switch_to(rhs);
                self.in_frame(|b| {
                    let right = b.expr(right);
                    b.assign(Place::local(result), Rvalue::Use(right), e.span);
                });
                self.goto(join);
                self.switch_to(join);
                Operand::local(result)
            }
            hir::ExprKind::Binary(op, left, right) => {
                let [left, right]: [Operand; 2] = self.in_order([&**left, &**right]).try_into().expect("two operands");
                self.temp(e.ty, Rvalue::Binary(*op, left, right), e.span)
            }
            hir::ExprKind::If(condition, then, otherwise) => self.if_expr(e, condition, then, otherwise.as_deref()),
            hir::ExprKind::Block(block) | hir::ExprKind::Arguments(block) => self.block(block),
            hir::ExprKind::Template(block, origin) => {
                let parent = self.template;
                self.template = Some(self.templates.len() as u32);
                self.templates.push(Inlined { name: "template".into(), span: *origin, call: e.span, parent });
                let entry = self.new_block();
                self.goto(entry);
                self.switch_to(entry);
                let value = self.block(block);
                self.template = parent;
                let after = self.new_block();
                self.goto(after);
                self.switch_to(after);
                value
            }
            hir::ExprKind::Interpolate(segments) => {
                let pieces = self.pieces(segments);
                self.temp(Ty::STRING, Rvalue::Concat(pieces), e.span)
            }
            hir::ExprKind::Recover(block, caught) => self.catcher(e, block, Catch::Recover(caught)),
            hir::ExprKind::Within(limit, block, Some(failure)) => self.catcher(e, block, Catch::Within(limit, failure)),
            hir::ExprKind::Within(limit, block, None) => self.limited(e, limit, block),
            hir::ExprKind::Panic(message, code) => {
                let message = self.expr(message);
                self.panic_with(*code, message, e.span);
                Operand::Const(Const::Unit)
            }
            hir::ExprKind::Assert { condition, parts, source, detail } => {
                let condition = self.expr(condition);
                let parts: Vec<Operand> = parts.iter().map(|p| self.expr(p)).collect();
                let (ok, failed) = (self.new_block(), self.new_block());
                self.terminate(Terminator::Branch(condition, ok, failed));
                self.switch_to(failed);
                // What this way alone makes goes with it: released on the
                // other too, it would be again once a `recover` around a
                // failure lets the statement run another time, in a loop.
                self.in_frame(|b| {
                    // The message, or the condition, then the condition's sides.
                    let mut pieces: Vec<Piece> = if parts.is_empty() {
                        vec![Piece::Text(source.clone())]
                    } else {
                        let mut pieces: Vec<Piece> = parts.into_iter().map(|p| Piece::Value(p, Ty::STRING)).collect();
                        pieces.push(Piece::Text(format!("\n  condition: {source}")));
                        pieces
                    };
                    if let Some(detail) = detail {
                        pieces.push(Piece::Value(b.expr(detail), Ty::STRING));
                    }
                    let message = b.temp(Ty::STRING, Rvalue::Concat(pieces), e.span);
                    b.panic_with(7, message, e.span);
                });
                self.switch_to(ok);
                Operand::Const(Const::Unit)
            }
            hir::ExprKind::Error => unreachable!("programs with errors are not lowered"),
        }
    }

    /// `group.wait()` (11.12): the results in the order the tasks were
    /// added or, when they are `R ! E`, the first error. The runtime first
    /// waits for every task or, for results, for the first that fails,
    /// which cancels the others and is then the only one taken. Each result
    /// taken is moved into the array or the error.
    fn group_wait(&mut self, e: &hir::Expr, group: &hir::Expr) -> Operand {
        let span = e.span;
        let item = self.types.handle_result(group.ty);
        let option = self.types.lookup(&TyKind::Option(item)).expect("interned with the group's type");
        let (array, fallible) = match *self.types.kind(e.ty) {
            TyKind::Result(array, _) => (array, true),
            _ => (e.ty, false),
        };
        let group = self.expr(group);
        // `waitOrCancel()` stops at the first error and cancels the rest.
        let stops = Operand::Const(Const::Bool(fallible));
        let settle = Rvalue::TaskOp(hir::TaskOp::GroupSettle, vec![group.clone(), stops], vec![false, false], span);
        let index = self.temp(Ty::INT, settle, span);
        self.cancellation_point(span, true);
        let values = self.new_local(array);
        self.assign(Place::local(values), Rvalue::ArrayOp(hir::ArrayOp::New, Vec::new(), span), span);
        let result = self.new_local(e.ty);
        let (head, body, done, exit) = (self.new_block(), self.new_block(), self.new_block(), self.new_block());
        self.goto(head);
        self.switch_to(head);
        // Nothing else holds what was taken so far, and the panic of another
        // task of the `recover` may come after each.
        self.in_hand.push(values);
        let taken = self.new_local(option);
        let take = Rvalue::TaskOp(hir::TaskOp::GroupTake, vec![group, index], vec![false, false], span);
        self.assign(Place::local(taken), take, span);
        let taken = Place::local(taken);
        let some = self.tag_is(&taken, option, SOME, span);
        self.terminate(Terminator::Branch(some, body, done));
        self.switch_to(body);
        let mut element = taken.variant_field(SOME, 0);
        if fallible {
            let (failed, succeeded) = (self.new_block(), self.new_block());
            let error = self.tag_is(&element, item, ERR, span);
            self.terminate(Terminator::Branch(error, failed, succeeded));
            self.switch_to(failed);
            self.out_of_hand(values);
            let error = Rvalue::Variant(ERR, vec![Operand::Copy(element.variant_field(ERR, 0))]);
            self.assign(Place::local(result), error, span);
            if self.needs_drop(e.ty) {
                self.in_hand.push(result);
            }
            self.push(Statement::Release(Place::local(values)));
            self.out_of_hand(result);
            self.goto(exit);
            self.switch_to(succeeded);
            self.in_hand.push(values);
            element = element.variant_field(OK, 0);
        }
        let push =
            Rvalue::Mutate(hir::Mutation::Push, Place::local(values), vec![Operand::Copy(element)], vec![false], span);
        self.temp(Ty::UNIT, push, span);
        self.goto(head);
        self.switch_to(done);
        self.out_of_hand(values);
        let all = if fallible {
            Rvalue::Variant(OK, vec![Operand::local(values)])
        } else {
            Rvalue::Use(Operand::local(values))
        };
        self.assign(Place::local(result), all, span);
        self.goto(exit);
        self.switch_to(exit);
        self.own(result);
        Operand::local(result)
    }

    /// `select` (11.14): evaluates the operations' operands in order, lets
    /// the runtime complete one, and runs its arm with the result in the
    /// case's `out`, which the arm owns; or runs the `else` arm. A value to
    /// send stays the sender's unless its send completes.
    fn select(&mut self, e: &hir::Expr, arms: &[hir::SelectArm], otherwise: Option<&hir::Expr>) -> Operand {
        let span = e.span;
        let mut cases = Vec::new();
        // Of each arm, the binding of the value it sends, when it is not
        // `Copy`: it moves only when its send wins, which empties it.
        let mut given = Vec::new();
        let operations = arms.iter().map(|arm| match &arm.operation.kind {
            hir::ExprKind::TaskOp(op, operands) => (Some(*op), operands),
            hir::ExprKind::Call(_, _, operands) => (None, operands),
            _ => unreachable!("the checker allows only these operations"),
        });
        // The operands of every arm run before any operation.
        let mut values = self.in_order(operations.clone().flat_map(|(_, operands)| operands)).into_iter();
        for (arm, (op, operands)) in arms.iter().zip(operations) {
            let types: Vec<Ty> = operands.iter().map(|o| o.ty).collect();
            let values: Vec<Operand> = values.by_ref().take(operands.len()).collect();
            let values = self.read_before_taking(values, &types, arm.operation.span);
            let out = self.new_local(arm.operation.ty);
            cases.push(SelectCase { op, operands: values, out, retain: false, stays: false });
        }
        // Taken once every operand was read, whose panic lets go of them.
        for (case, arm) in cases.iter_mut().zip(arms) {
            let mut sent = None;
            if case.op == Some(hir::TaskOp::Send)
                && let hir::ExprKind::TaskOp(_, operands) = &arm.operation.kind
            {
                let ty = operands[1].ty;
                let held = self.needs_drop(ty)
                    && matches!(case.operands[1], Operand::Copy(_))
                    && !self.take_temporary(&case.operands[1]);
                case.stays = held && !self.types.is_copy(ty);
                case.retain = held && !case.stays;
                if case.stays
                    && let Operand::Copy(place) = &case.operands[1]
                {
                    sent = Some(place.clone());
                }
            }
            given.push(sent);
        }
        let outs: Vec<Local> = cases.iter().map(|c| c.out).collect();
        let won = self.temp(Ty::INT, Rvalue::Select(cases, otherwise.is_none(), span), span);
        // A reload ends only a wait that nothing won, which sent nothing: the
        // statement starts again. From here on it could not send it (`give`).
        // A cancellation that comes once a case won finds what it took with no
        // owner but this way: the arm that would own it does not run.
        let taken = won.clone();
        self.cancellation_point_after(span, Stops::AtEachCall, true, |b| {
            for (index, &out) in outs.iter().enumerate() {
                if b.needs_drop(b.locals[out.0 as usize]) {
                    let next = b.enter_case(&taken, index, span);
                    b.push(Statement::Release(Place::local(out)));
                    b.goto(next);
                    b.switch_to(next);
                }
            }
        });
        if let Some(again) = &mut self.again {
            again.moved |= given.iter().any(Option::is_some);
        }
        let has_value = e.ty != Ty::UNIT && e.ty != Ty::NEVER;
        let result = has_value.then(|| self.new_local(e.ty));
        let join = self.new_block();
        let bodies = arms.iter().map(|a| (a.pattern.as_ref(), &a.body)).chain(otherwise.map(|o| (None, o)));
        for (index, (pattern, body)) in bodies.enumerate() {
            let next = if index < outs.len() { self.enter_case(&won, index, span) } else { self.new_block() };
            match given.get_mut(index).and_then(Option::take) {
                Some(Place { local, path }) if path.is_empty() => self.push(Statement::Clear(local)),
                Some(place) => self.push(Statement::Moved(place)),
                None => {}
            }
            self.scopes.push(Vec::new());
            if let Some(&out) = outs.get(index) {
                if self.needs_drop(self.locals[out.0 as usize]) {
                    self.scopes.last_mut().unwrap().push(Exit::Release(out));
                }
                if let Some(pattern) = pattern {
                    // What the operation gave is the arm's alone.
                    let takes = !self.types.is_copy(self.locals[out.0 as usize]);
                    self.bind_moving(pattern, &Place::local(out), takes);
                }
            }
            self.in_frame(|b| {
                let value = b.expr(body);
                if let Some(result) = result.filter(|_| body.ty != Ty::NEVER) {
                    b.store_in_hand(result, value, span);
                }
            });
            self.leave_scope();
            result.into_iter().for_each(|result| self.out_of_hand(result));
            self.goto(join);
            self.switch_to(next);
        }
        self.terminate(Terminator::Unreachable);
        self.switch_to(join);
        match result {
            Some(result) => {
                self.own(result);
                Operand::local(result)
            }
            None => Operand::Const(Const::Unit),
        }
    }

    /// Goes on where the case `index` of a `select` won: gives the block where
    /// another did.
    fn enter_case(&mut self, won: &Operand, index: usize, span: Span) -> BlockId {
        let next = self.new_block();
        let expected = Operand::Const(Const::Int(index as i128, Ty::INT));
        let this = self.temp(Ty::BOOL, Rvalue::Binary(BinOp::Eq, won.clone(), expected), span);
        let block = self.new_block();
        self.terminate(Terminator::Branch(this, block, next));
        self.switch_to(block);
        next
    }

    /// Whether the enum value at `place` holds `variant`.
    fn tag_is(&mut self, place: &Place, ty: Ty, variant: u32, span: Span) -> Operand {
        let tag_ty = self.types.tag_ty(ty);
        let tag = self.temp(tag_ty, Rvalue::Discriminant(place.clone()), span);
        let expected = Operand::Const(Const::Int(variant as i128, tag_ty));
        self.temp(Ty::BOOL, Rvalue::Binary(BinOp::Eq, tag, expected), span)
    }

    fn if_expr(
        &mut self,
        e: &hir::Expr,
        condition: &hir::Expr,
        then: &hir::Block,
        otherwise: Option<&hir::Expr>,
    ) -> Operand {
        let has_value = e.ty != Ty::UNIT && e.ty != Ty::NEVER;
        let result = has_value.then(|| self.new_local(e.ty));
        // A test of the processor its level answers: only the way that
        // runs is compiled (toolchain 7.8).
        if let Some(known) = known_cpu(condition, self.level) {
            self.in_frame(|b| {
                let (value, ty) = match (known, otherwise) {
                    (true, _) => (b.block(then), then.ty),
                    (false, Some(otherwise)) => (b.expr(otherwise), otherwise.ty),
                    (false, None) => return,
                };
                if let Some(result) = result.filter(|_| ty != Ty::NEVER) {
                    b.store_in_hand(result, value, e.span);
                }
            });
            result.into_iter().for_each(|result| self.out_of_hand(result));
            return match result {
                Some(result) => {
                    self.own(result);
                    Operand::local(result)
                }
                None => Operand::Const(Const::Unit),
            };
        }
        let condition = self.expr(condition);
        let (then_block, else_block, join) = (self.new_block(), self.new_block(), self.new_block());
        let first = then.tail.as_ref().map(|tail| tail.span).filter(|_| then.stmts.is_empty());
        self.way(Some(then_block), e.span, first.unwrap_or(e.span), "then");
        self.way(Some(else_block), e.span, otherwise.map_or(e.span, |o| o.span), "else");
        self.terminate(Terminator::Branch(condition, then_block, else_block));

        self.switch_to(then_block);
        self.in_frame(|b| {
            let value = b.block(then);
            if let Some(result) = result.filter(|_| then.ty != Ty::NEVER) {
                b.store_in_hand(result, value, e.span);
            }
        });
        result.into_iter().for_each(|result| self.out_of_hand(result));
        self.goto(join);

        self.switch_to(else_block);
        if let Some(otherwise) = otherwise {
            self.in_frame(|b| {
                let value = b.expr(otherwise);
                if let Some(result) = result.filter(|_| otherwise.ty != Ty::NEVER) {
                    b.store_in_hand(result, value, e.span);
                }
            });
            result.into_iter().for_each(|result| self.out_of_hand(result));
        }
        self.goto(join);

        self.switch_to(join);
        match result {
            Some(result) => {
                self.own(result);
                Operand::local(result)
            }
            None => Operand::Const(Const::Unit),
        }
    }
}

/// Where a statement is, for its line's probe: a restart point comes first
/// on the line, after the probe.
fn stmt_span(stmt: &hir::Stmt) -> Span {
    match stmt {
        hir::Stmt::Let(_, value)
        | hir::Stmt::Observe(_, value)
        | hir::Stmt::Destructure(_, value)
        | hir::Stmt::Expr(value)
        | hir::Stmt::Fail(value)
        | hir::Stmt::Return(Some(value)) => value.span,
        hir::Stmt::Assign { span, .. }
        | hir::Stmt::Lend { argument: Some(span), .. }
        | hir::Stmt::AssignSlice { span, .. }
        | hir::Stmt::LockSync { span, .. }
        | hir::Stmt::ContextSet { span, .. }
        | hir::Stmt::ContextsActivate { span, .. }
        | hir::Stmt::AwaitChange(_, span) => *span,
        hir::Stmt::Defer { closure, .. } => closure.span,
        hir::Stmt::Loop { condition: Some(condition), .. } => condition.span,
        hir::Stmt::ForEach { source, .. } => source.span,
        hir::Stmt::ForRange { start, .. } => start.span,
        _ => Span::default(),
    }
}

/// The local that an exit lets go of, calls or ends.
fn exit_local(exit: &Exit) -> Option<Local> {
    match exit {
        Exit::Release(local) | Exit::Defer(_, local) | Exit::Ended(local) => Some(*local),
        _ => None,
    }
}

fn holds_one_of(exit: &Exit, locals: &[Local]) -> bool {
    exit_local(exit).is_some_and(|local| locals.contains(&local))
}

/// The locals a pattern binds.
fn pattern_locals(pattern: &hir::Pattern, found: &mut Vec<LocalId>) {
    match &pattern.kind {
        hir::PatKind::Binding(id) => found.push(*id),
        hir::PatKind::Fields(items) | hir::PatKind::Variant(_, items) => {
            items.iter().for_each(|item| pattern_locals(item, found))
        }
        hir::PatKind::Newtype(inner) | hir::PatKind::Member(inner) => pattern_locals(inner, found),
        _ => {}
    }
}

/// What a statement is, for matching it with one of the new code.
fn stmt_kind(stmt: &hir::Stmt) -> &'static str {
    match stmt {
        hir::Stmt::Let(..) => "let",
        hir::Stmt::Observe(..) => "observe",
        hir::Stmt::Destructure(..) => "let",
        hir::Stmt::Assign { .. } | hir::Stmt::AssignSlice { .. } => "assign",
        hir::Stmt::Defer { .. } => "defer",
        hir::Stmt::Lend { .. } | hir::Stmt::CheckLent(_) => "lend",
        hir::Stmt::LockSync { .. } | hir::Stmt::AwaitChange(..) => "lock",
        hir::Stmt::ContextSet { .. } | hir::Stmt::ContextsActivate { .. } => "with",
        hir::Stmt::Expr(_) => "expr",
        hir::Stmt::Return(_) => "return",
        hir::Stmt::Fail(_) => "fail",
        hir::Stmt::Break => "break",
        hir::Stmt::Continue => "continue",
        hir::Stmt::Loop { .. } | hir::Stmt::ForEach { .. } | hir::Stmt::ForRange { .. } => "for",
    }
}

/// Whether a place selects an element by an index, which may panic.
fn indexed(place: &Place) -> bool {
    place.path.iter().any(|step| matches!(step, Proj::Index(..)))
}

/// Whether an operand does nothing before the statement that uses it reads
/// it: a literal, a binding, or a field read through them, and with
/// `elements`, an element read by an index of those, whose bounds that
/// statement checks in its order.
fn read_late(e: &hir::Expr, elements: bool) -> bool {
    match &e.kind {
        hir::ExprKind::Int(_)
        | hir::ExprKind::Float(_)
        | hir::ExprKind::Bool(_)
        | hir::ExprKind::Char(_)
        | hir::ExprKind::Str(_)
        | hir::ExprKind::Unit
        | hir::ExprKind::Local(_) => true,
        hir::ExprKind::Field(base, _) => read_late(base, elements),
        hir::ExprKind::Index(base, index) => elements && read_late(base, true) && read_late(index, false),
        _ => false,
    }
}

/// Whether a call's argument does nothing before the call: what `read_late`
/// says but for an element, which an argument reads at its turn, and a loan
/// indexed by such operands, whose bounds the call checks in its order.
fn waits_for_call(e: &hir::Expr) -> bool {
    match &e.kind {
        hir::ExprKind::Loan(place) => place.path.iter().all(|step| match step {
            hir::PlaceStep::Field(_) => true,
            hir::PlaceStep::Index(index) => read_late(index, false),
            hir::PlaceStep::Entry { .. } => false,
        }),
        _ => read_late(e, false),
    }
}

/// Whether the base of a region already evaluated is checked before the next
/// argument runs: when that one may act or fail (5.12), but for another
/// region of the same origin. Several of one origin run their bases, indices
/// and bounds first, and are checked after (16.4).
pub(crate) fn checked_before(region: &hir::Place, next: &hir::Expr) -> bool {
    !waits_for_call(next)
        && !matches!(&next.kind, hir::ExprKind::Region(p, _) | hir::ExprKind::SharedRegion(p, _) if !p.apart(region))
}

/// What a test of the processor gives when the build's level says
/// (toolchain 7.8): `cpu.has` of a variant written there, or several joined
/// with `and`; none for any other condition, or one that needs the test.
fn known_cpu(e: &hir::Expr, level: &crate::target::Cpu) -> Option<bool> {
    match &e.kind {
        hir::ExprKind::Call(hir::Callee::Std(hir::StdFn::CpuHas), _, args) => match &args[0].kind {
            hir::ExprKind::Variant(feature, fields) if fields.is_empty() => level.has(*feature),
            _ => None,
        },
        // A side that is false makes the whole false, as long as the other
        // is a test of the processor too, which does nothing else.
        hir::ExprKind::Binary(BinOp::And, left, right) => match (known_cpu(left, level), known_cpu(right, level)) {
            (Some(false), _) => Some(false),
            (_, Some(false)) if is_cpu_test(left) => Some(false),
            (Some(true), right) => right,
            _ => None,
        },
        _ => None,
    }
}

/// Whether a condition only tests the processor.
fn is_cpu_test(e: &hir::Expr) -> bool {
    match &e.kind {
        hir::ExprKind::Call(hir::Callee::Std(hir::StdFn::CpuHas), _, args) => {
            matches!(args[0].kind, hir::ExprKind::Variant(_, ref fields) if fields.is_empty())
        }
        hir::ExprKind::Binary(BinOp::And, left, right) => is_cpu_test(left) && is_cpu_test(right),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hir::{Callee, StdFn};

    fn analyzed(name: &str, source: &str) -> hir::Program {
        let dir = std::env::temp_dir().join(format!("tondo-lower-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("main.to");
        std::fs::write(&path, source).unwrap();
        let program = crate::driver::analyze(&path).unwrap().program.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        program
    }

    /// What is left of two checks for a cancellation, one after the other and
    /// each with what it asks, once the pass has seen that only `call` comes
    /// before them: what each asks then, or nothing when it is gone.
    fn left_of(call: StdFn, first: Stops, second: Stops) -> [Option<Stops>; 2] {
        static LOWERED: std::sync::OnceLock<(Body, Types)> = std::sync::OnceLock::new();
        let (body, types) = LOWERED.get_or_init(|| {
            let program = analyzed("checks", "fn main() {}\n");
            (lower(&program, false, false, None).swap_remove(0), program.types)
        });
        let mut body = body.clone();
        let mut local = |ty| {
            body.locals.push(ty);
            Local(body.locals.len() as u32 - 1)
        };
        let byte = Ty::int(crate::types::IntTy::U8);
        let (unit, asked, is) = (local(Ty::UNIT), local(byte), local(Ty::BOOL));
        let set = |local, value| Statement::Assign(Place::local(local), Box::new(value), Span::default());
        let gives = |function| set(unit, Rvalue::Call(Callee::Std(function), Vec::new()));
        let check = |stops, next| BlockData {
            stmts: vec![
                set(asked, Rvalue::Cancelled(stops)),
                set(is, Rvalue::Binary(BinOp::Eq, Operand::local(asked), Operand::Const(Const::Int(1, byte)))),
            ],
            terminator: Terminator::Branch(Operand::local(is), BlockId(3), BlockId(next)),
        };
        let back = |stmts| BlockData { stmts, terminator: Terminator::Return(Operand::Const(Const::Unit)) };
        body.blocks = vec![check(first, 1), check(second, 2), back(Vec::new()), back(vec![gives(StdFn::CancelReturn)])];
        body.blocks[0].stmts.insert(0, gives(call));
        body.names.resize(body.locals.len(), None);
        let mut bodies = [body];
        drop_dead_cancellations(&mut bodies, types, &HashMap::new(), true);
        [0, 1].map(|block| cancellation_check(&bodies[0].blocks[block]).map(|check| check.stops))
    }

    /// A check answers for what it asks and no more: after a call that stops a
    /// cancelled task whether or not it waited, one that asks only for a wait
    /// that was cut, as of a closure let go of, leaves the rest to the next.
    #[test]
    fn a_check_leaves_to_the_next_what_it_does_not_ask() {
        use Stops::{AtEachCall, WhenCut};
        let each = StdFn::Checkpoint;
        assert_eq!(left_of(each, WhenCut, AtEachCall), [Some(WhenCut), Some(AtEachCall)]);
        assert_eq!(left_of(each, WhenCut, WhenCut), [Some(WhenCut), Some(WhenCut)]);
        assert_eq!(left_of(each, AtEachCall, WhenCut), [Some(AtEachCall), None]);
        assert_eq!(left_of(each, AtEachCall, AtEachCall), [Some(AtEachCall), None]);
        // What only gives something out needs one check, which asks no more.
        let gives = StdFn::Io(hir::IoFn::Write);
        assert_eq!(left_of(gives, WhenCut, AtEachCall), [Some(WhenCut), None]);
        assert_eq!(left_of(gives, AtEachCall, WhenCut), [Some(WhenCut), None]);
        assert_eq!(left_of(StdFn::DefersRan, AtEachCall, WhenCut), [None, None]);
    }

    /// Code that writes a value by events asks for a cancel after each call,
    /// in a program that has a stream to write to and in no other: one that
    /// writes to memory pays nothing. The program's own `Encode`, a part of a
    /// value, asks in neither.
    #[test]
    fn who_writes_by_events_asks_only_beside_a_stream() {
        let source = "import std.io\nimport std.json\nimport std.serialization\n\n\
            type Pair = { a: Int }\n\n\
            impl serialization.Encode for Pair {\n    \
                fn encode[S: serialization.Sink](self, out: S) {\n        out.int(self.a)\n    }\n}\n\n\
            fn writes[S: serialization.Sink](out: S) {\n    out.beginList(1)\n    Pair { a: 1 }.encode(out)\n}\n\n\
            fn main() {\n    writes(json.writer())\n    MORE\n}\n";
        let checks = |name: &str, more: &str| {
            let program = analyzed(name, &source.replace("MORE", more));
            let bodies = lower(&program, false, false, None);
            ["writes[json.Writer]", "Pair.encode[json.Writer]"].map(|name| {
                let body = bodies.iter().find(|body| body.name == name).expect(name);
                body.blocks.iter().filter(|block| cancellation_check(block).is_some()).count()
            })
        };
        assert_eq!(checks("memory", "_ = io.Buffer()"), [0, 0]);
        assert_eq!(checks("stream", "_ = json.encodeTo([1], io.Buffer().writer())"), [2, 0]);
    }
}
