//! Checks the MIR that lowering and each pass of a release build leave, in
//! a debug build of `tondo`, as the tests run it: no local is read on a
//! path that has not assigned it, which the generated code would read as
//! zeros. A local starts as zeros, so releasing one that no path assigned
//! releases nothing, and reading one whose only value is zeros, as `Unit`
//! or `!Never`, reads that value: those are not reads here.
//!
//! Nor is a local read, or released again, after a `release` of it on a way
//! that gives it no value of its own between: what it held may be gone. A
//! release of a local no path to it may have assigned is not one: the
//! message of a failing `assert` is made only on the way that panics, and
//! released on the way that passes, where it holds zeros.
//!
//! And each part a record, a tuple or a variant is made of has the type of
//! its field.
//!
//! And nothing takes a call for one that never comes back when a cancelled
//! task leaves what it calls.

use crate::hir;
use crate::mir::*;
use crate::source::{SourceMap, Span};
use crate::types::{Handle, Ty, TyKind, Types};

/// Whether the only value of a type is zeros: what holds nothing, and a
/// result that cannot fail of it, which a function that gives nothing
/// gives where one is expected.
pub(crate) fn nothing(types: &Types, ty: Ty) -> bool {
    match types.kind(types.repr(ty)) {
        TyKind::Unit | TyKind::Never | TyKind::Error => true,
        TyKind::Result(ok, error) => nothing(types, *ok) && types.repr(*error) == Ty::NEVER,
        TyKind::Tuple(items) => items.iter().all(|&item| nothing(types, item)),
        _ => false,
    }
}

/// Panics, in a debug build of `tondo`, at the first body that reads a
/// local before every path to the read assigns it, after `stage`, with
/// its MIR. `live` is whether the bodies are a live build's.
pub fn verify(stage: &str, bodies: &[Body], types: &Types, sources: &SourceMap, live: bool) {
    if !cfg!(debug_assertions) {
        return;
    }
    let given = || bodies.iter().find_map(|body| Some((body, given_read(body)?))).filter(|_| stage == "lower" && !live);
    let left = || left_without_a_way(bodies, types);
    let owned = || {
        let (body, problem) = crate::owns::looks::look(stage, bodies, types, sources)?;
        Some((body, format!("does not hold who owns each value: {problem}{}", crate::owns::looks::hint(stage))))
    };
    if let Some((body, problem)) = problem(bodies, types, sources, live).or_else(given).or_else(left).or_else(owned) {
        let text = crate::mir_text::text(body, types, Some(sources));
        panic!("the MIR of `{}` after {stage} {problem}\n{text}", body.name);
    }
}

/// The first body that breaks a rule, and how. A live build checks every
/// spawn as if a limit could be entered, as its lowering does (11.17).
fn problem<'a>(bodies: &'a [Body], types: &Types, sources: &SourceMap, live: bool) -> Option<(&'a Body, String)> {
    let unwinds = bodies.iter().any(asks_for_unwinding);
    let held = if unwinds { holders(bodies, types) } else { Holders::default() };
    let limits = live || bodies.iter().any(enters_a_limit);
    bodies.iter().find_map(|body| {
        misplaced(body, sources)
            .or_else(|| mistyped(body, types))
            .or_else(|| unassigned(body, types))
            .or_else(|| moved_read(body))
            .or_else(|| released_read(body))
            .or_else(|| taken_once(body))
            .or_else(|| delivered_in_hand(body, types))
            .or_else(|| unwinds.then(|| rethrown_unchecked(body, types, held)).flatten())
            .or_else(|| limits.then(|| spawn_unchecked(body, unwinds)).flatten())
            .map(|problem| (body, problem))
    })
}

/// Where the code ends right after a call that may come back: one of type
/// `Never` gives nothing to go on with, but when its task is cancelled what
/// it calls leaves by a way of its own (`CancelReturn`), and so has its
/// caller to (11.15). A function value may be any function.
fn left_without_a_way<'a>(bodies: &'a [Body], types: &Types) -> Option<(&'a Body, String)> {
    let leaves = |statement: &Statement| {
        matches!(statement, Statement::Assign(_, rvalue, _)
            if matches!(**rvalue, Rvalue::Call(hir::Callee::Std(hir::StdFn::CancelReturn), _)))
    };
    let reached: Vec<Vec<bool>> = bodies.iter().map(crate::inline::reachable).collect();
    let returns: Vec<bool> = bodies
        .iter()
        .zip(&reached)
        .map(|(body, reached)| body.blocks.iter().zip(reached).any(|(b, &r)| r && b.stmts.iter().any(leaves)))
        .collect();
    let any = returns.contains(&true);
    bodies.iter().zip(&reached).find_map(|(body, reached)| {
        let ends = |block: &BlockData| match block.terminator {
            Terminator::Goto(to) => {
                let to = &body.blocks[to.0 as usize];
                to.stmts.is_empty() && matches!(to.terminator, Terminator::Unreachable)
            }
            Terminator::Unreachable => true,
            _ => false,
        };
        body.blocks.iter().enumerate().filter(|&(index, block)| reached[index] && ends(block)).find_map(
            |(index, block)| {
                let at = block.stmts.iter().position(|statement| {
                    let Statement::Assign(place, rvalue, _) = statement else { return false };
                    let never = || types.repr(body.place_ty(types, place)) == Ty::NEVER;
                    match &**rvalue {
                        Rvalue::Call(hir::Callee::Fn(id), _) => returns[id.0 as usize] && never(),
                        Rvalue::CallIndirect(..) | Rvalue::CallOsr(..) => any && never(),
                        _ => leaves(statement),
                    }
                })?;
                let problem = "a call that comes back when its task is cancelled";
                Some((body, format!("ends in b{index} after its statement {at}, {problem}")))
            },
        )
    })
}

/// A trace encodes a line number relative to the file of its scope.
/// A declaration spans the signature alone, so compare files. The
/// optional callee of a Failing statement has its own declaration.
fn misplaced(body: &Body, sources: &SourceMap) -> Option<String> {
    for (index, block) in body.blocks.iter().enumerate() {
        let scope = body.scope(index);
        let owner = scope.map_or(body.span, |scope| body.inlined[scope as usize].span);
        let file = (owner != Span::default()).then(|| sources.file_of(owner.start));
        let check = |span: Span| {
            if span == Span::default()
                || file.is_some_and(|file| (file.base..=file.base + file.text.len() as u32).contains(&span.start))
            {
                return None;
            }
            let at = file.map_or_else(|| "no source".to_string(), |_| sources.location(owner));
            Some(format!(
                "has a site in b{index} at {} outside the file of scope {scope:?} at {at}",
                sources.location(span)
            ))
        };
        // An index can panic at its own site even when the enclosing
        // statement has no site. Check both reads and destinations.
        let place = |p: &Place| {
            p.path.iter().find_map(|step| match step {
                Proj::Index(_, at) => check(*at),
                _ => None,
            })
        };
        let operand = |value: &Operand| match value {
            Operand::Copy(p) => place(p),
            Operand::Const(_) => None,
        };
        for stmt in &block.stmts {
            let problem = match stmt {
                Statement::Assign(target, value, _) => {
                    let mut found = place(target);
                    rvalue_places(value, &mut |p| {
                        if found.is_none() {
                            found = place(p);
                        }
                    });
                    found
                }
                Statement::Retain(p)
                | Statement::Release(p)
                | Statement::DeferPush(_, p)
                | Statement::Lend(_, p)
                | Statement::Moved(p) => place(p),
                Statement::LendAt(_, value) | Statement::Failing(value, ..) => operand(value),
                Statement::Clear(_) | Statement::DeferPop | Statement::OsrLoad(_) | Statement::Ended(_) => None,
            };
            if problem.is_some() {
                return problem;
            }
            let at = match stmt {
                Statement::Assign(_, value, span) => check(*span).or_else(|| match &**value {
                    Rvalue::Fixed(_, at)
                    | Rvalue::TaskOp(.., at)
                    | Rvalue::Select(.., at)
                    | Rvalue::ArrayOp(.., at)
                    | Rvalue::Slice(.., at)
                    | Rvalue::AssignSlice(.., at)
                    | Rvalue::CheckRegion(.., at)
                    | Rvalue::StrOp(.., at)
                    | Rvalue::MapOp(.., at)
                    | Rvalue::Mutate(.., at) => check(*at),
                    _ => None,
                }),
                Statement::Failing(_, span, _) => check(*span),
                _ => None,
            };
            if at.is_some() {
                return at;
            }
        }
        let problem = match &block.terminator {
            Terminator::Panic { span, message, .. } => check(*span).or_else(|| message.as_ref().and_then(operand)),
            Terminator::Branch(value, ..) | Terminator::Return(value) => operand(value),
            _ => None,
        };
        if problem.is_some() {
            return problem;
        }
    }
    None
}

/// Where a body makes a record, a tuple or a variant of a part whose type
/// is not its field's: the code writes the part as its own type is laid out,
/// and reads it as the field's. A part that never comes, as a call that never
/// returns, has no type of its own, and nothing reaches what takes it.
fn mistyped(body: &Body, types: &Types) -> Option<String> {
    let reached = crate::inline::reachable(body);
    for (block, data) in body.blocks.iter().enumerate().filter(|&(block, _)| reached[block]) {
        for (at, statement) in data.stmts.iter().enumerate() {
            let Statement::Assign(to, value, _) = statement else { continue };
            let (fields, parts) = match &**value {
                Rvalue::Aggregate(parts) => (types.components(body.place_ty(types, to)), parts),
                Rvalue::Variant(variant, parts) => {
                    let variants = types.variants(body.place_ty(types, to));
                    (variants.and_then(|all| all.into_iter().nth(*variant as usize)), parts)
                }
                _ => continue,
            };
            let fields = fields.unwrap_or_default();
            let made: Vec<Ty> = parts.iter().map(|part| body.operand_ty(types, part)).collect();
            if made.len() == fields.len() && made.iter().zip(&fields).all(|(&part, &field)| fits(types, part, field)) {
                continue;
            }
            let names = |list: &[Ty]| list.iter().map(|&ty| types.display(ty)).collect::<Vec<_>>().join(", ");
            let (made, fields) = (names(&made), names(&fields));
            return Some(format!("makes a value in b{block}[{at}] of ({made}), whose fields are ({fields})"));
        }
    }
    None
}

/// Whether a part of a type goes in a field of another: they are the same,
/// but for newtypes, or one of the two pairs that `ExprKind::Retype` makes
/// without a local of the new type, as each is one machine word that means
/// the same in both.
fn fits(types: &Types, part: Ty, field: Ty) -> bool {
    let (part, field) = (types.repr(part), types.repr(field));
    let address = |ty| matches!(types.kind(ty), TyKind::Pointer(_)) || ty == Ty::int(crate::types::IntTy::U64);
    let handle = |ty| matches!(types.kind(ty), TyKind::Handle(..));
    part == field
        // An address: a pointer to one type as a pointer to another, given
        // as a `Pointer[ffi.Void]` or by `cast`, and as the `UInt` that
        // `address` gives and `toPointer` takes.
        || address(part) && address(field)
        // The object of a handle, as an `fs.File` whose `reader` is itself.
        || handle(part) && handle(field)
}

/// A set of locals, one bit each.
#[derive(Clone, PartialEq)]
struct Set(Vec<u64>);

impl Set {
    fn new(count: usize, all: bool) -> Set {
        Set(vec![if all { u64::MAX } else { 0 }; count.div_ceil(64)])
    }

    fn has(&self, local: Local) -> bool {
        self.0[local.0 as usize / 64] >> (local.0 % 64) & 1 == 1
    }

    fn add(&mut self, local: Local) {
        self.0[local.0 as usize / 64] |= 1 << (local.0 % 64);
    }

    fn meet(&mut self, other: &Set) {
        self.0.iter_mut().zip(&other.0).for_each(|(a, b)| *a &= b);
    }

    fn join(&mut self, other: &Set) {
        self.0.iter_mut().zip(&other.0).for_each(|(a, b)| *a |= b);
    }

    fn remove(&mut self, local: Local) {
        self.0[local.0 as usize / 64] &= !(1 << (local.0 % 64));
    }
}

/// What some path to the start of each block may have assigned; a block no
/// path reaches has none.
fn maybe_assigned(body: &Body) -> Vec<Option<Set>> {
    let (count, blocks) = (body.locals.len(), body.blocks.len());
    let mut entry: Vec<Option<Set>> = vec![None; blocks];
    if blocks == 0 {
        return entry;
    }
    let mut start = Set::new(count, false);
    body.params.iter().chain(&body.osr).for_each(|&local| start.add(local));
    entry[0] = Some(start);
    let mut changed = true;
    while changed {
        changed = false;
        for block in 0..blocks {
            let Some(mut set) = entry[block].clone() else { continue };
            body.blocks[block].stmts.iter().for_each(|statement| assigning(statement, &mut set, &body.points, &entry));
            let unwound = unwound_by_its_own(&body.blocks[block]);
            for to in successors(&body.blocks[block].terminator) {
                // On the way of a callee's own panic, what it was to give is
                // zeros (`Hears::Own`), unless the runtime's wait ended.
                let mut set = set.clone();
                if let Some((way, local)) = unwound
                    && way == to
                {
                    set.remove(local);
                }
                let joined = match &entry[to] {
                    None => set.clone(),
                    Some(old) => {
                        let mut joined = old.clone();
                        joined.join(&set);
                        joined
                    }
                };
                if entry[to].as_ref() != Some(&joined) {
                    entry[to] = Some(joined);
                    changed = true;
                }
            }
        }
    }
    entry
}

/// What the walks after a move (`read_after_move`) and after a release
/// (`read_after_release`) may still find from the start of each block on: the
/// locals that some way from there names before a statement that ends the walk
/// of any part of them. A way to a block that has nothing ahead of the local
/// ends there, as going on would find nothing: a function has as many of
/// those walks as places that let go of something, each through all that comes
/// after it. A release ends a walk after a move, and is what one after a
/// `release` looks for.
fn ahead(body: &Body, after_move: bool) -> Vec<Set> {
    let count = body.locals.len();
    let mut ahead = Vec::with_capacity(body.blocks.len());
    let mut given = Vec::with_capacity(body.blocks.len());
    let mut before: Vec<Vec<usize>> = vec![Vec::new(); body.blocks.len()];
    for (block, data) in body.blocks.iter().enumerate() {
        let (mut names, mut gives) = (Set::new(count, false), Set::new(count, false));
        for statement in &data.stmts {
            let ends: Vec<Local> = match statement {
                Statement::Clear(local) => vec![*local],
                Statement::Release(place) if after_move && place.path.is_empty() => vec![place.local],
                Statement::Assign(target, value, _) => {
                    let outs = match &**value {
                        Rvalue::Select(cases, ..) => cases.iter().map(|case| case.out).collect(),
                        _ => Vec::new(),
                    };
                    let whole = target.path.is_empty() && !read_besides_target(statement, &Place::local(target.local));
                    outs.into_iter().chain(whole.then_some(target.local)).collect()
                }
                // Zeroing a part is no read of it.
                Statement::Moved(_) if !after_move => continue,
                _ => Vec::new(),
            };
            crate::inline::visit_statement(&mut statement.clone(), &mut |place: &mut Place| {
                if !ends.contains(&place.local) && !gives.has(place.local) {
                    names.add(place.local);
                }
            });
            ends.into_iter().filter(|&local| !names.has(local)).for_each(|local| gives.add(local));
        }
        crate::inline::visit_terminator(&mut data.terminator.clone(), &mut |place: &mut Place| {
            if !gives.has(place.local) {
                names.add(place.local);
            }
        });
        successors(&data.terminator).into_iter().for_each(|to| before[to].push(block));
        ahead.push(names);
        given.push(gives);
    }
    // Back from each block to those that come to it, but for what these give.
    let mut pending: Vec<usize> = (0..body.blocks.len()).collect();
    let mut waits = vec![true; body.blocks.len()];
    while let Some(block) = pending.pop() {
        waits[block] = false;
        for &from in &before[block] {
            let mut grown = false;
            for word in 0..ahead[from].0.len() {
                let more = ahead[from].0[word] | ahead[block].0[word] & !given[from].0[word];
                grown |= more != ahead[from].0[word];
                ahead[from].0[word] = more;
            }
            if grown && !std::mem::replace(&mut waits[from], true) {
                pending.push(from);
            }
        }
    }
    ahead
}

/// The way a block takes when the callee of its last statement but one
/// panicked, as `Hears::Own` asks, and the local that call was to give:
/// a callee that panicked leaves it zeros.
fn unwound_by_its_own(block: &BlockData) -> Option<(usize, Local)> {
    let Terminator::Branch(Operand::Copy(asked), unwind, _) = &block.terminator else { return None };
    let [.., Statement::Assign(given, value, _), Statement::Assign(check, own, _)] = &block.stmts[..] else {
        return None;
    };
    let own = matches!(**own, Rvalue::Unwinding(Hears::Own)) && check.local == asked.local && check.path.is_empty();
    (own && given.path.is_empty() && !matches!(**value, Rvalue::Unwinding(Hears::Own)) && !may_give_unwinding(value))
        .then_some((unwind.0 as usize, given.local))
}

/// Whether a call may come back with a value of its own while the task
/// unwinds: one of the runtime whose wait a deadline or an alarm ended
/// (language 11.15). The way of that unwinding lets go of the value
/// (`Builder::temp`). A context's field is lent, not given.
pub(crate) fn may_give_unwinding(rvalue: &Rvalue) -> bool {
    use hir::{Callee, StdFn};
    match rvalue {
        Rvalue::Call(Callee::Std(StdFn::ContextField(..)), _) => false,
        Rvalue::Call(Callee::Std(function), _) => function.may_wait(),
        _ => false,
    }
}

/// What a statement may give a value of its own, into `set`: a live build's
/// frame that comes from the old code takes, of the locals live at its point
/// (`Point::state`), those the function may have there itself, as `entry`
/// says so far; a cleared local holds zeros again.
fn assigning(statement: &Statement, set: &mut Set, points: &[Point], entry: &[Option<Set>]) {
    if let Statement::OsrLoad(point) = statement {
        if let Some(point) = points.get(*point as usize)
            && let Some(Some(there)) = entry.get(point.continues.0 as usize)
        {
            point.state.iter().filter(|&&local| there.has(local)).for_each(|&local| set.add(local));
        }
        return;
    }
    if let Statement::Clear(local) = statement {
        set.remove(*local);
        return;
    }
    effects(statement).1.into_iter().for_each(|local| set.add(local));
}

/// What a statement reads and assigns, for this check.
fn effects(statement: &Statement) -> (Vec<Local>, Vec<Local>) {
    let (mut used, mut defined) = (Vec::new(), Vec::new());
    statement_locals(statement, &mut used, &mut defined);
    if matches!(statement, Statement::Release(_)) {
        used.clear();
    }
    // A `select` writes a case's local when the case completes, and the
    // code after it reads it only there.
    if let Statement::Assign(_, rvalue, _) = statement
        && let Rvalue::Select(cases, ..) = &**rvalue
    {
        used.retain(|local| !cases.iter().any(|case| case.out == *local));
        defined.extend(cases.iter().map(|case| case.out));
    }
    (used, defined)
}

/// Where a body first reads a local some path to the read has not
/// assigned, in the order of its blocks.
pub fn unassigned(body: &Body, types: &Types) -> Option<String> {
    let (count, blocks) = (body.locals.len(), body.blocks.len());
    if blocks == 0 {
        return None;
    }
    let empty: Vec<bool> = body.locals.iter().map(|&ty| nothing(types, ty)).collect();
    let successors = |block: usize| match &body.blocks[block].terminator {
        Terminator::Goto(to) => vec![to.0 as usize],
        Terminator::Branch(_, then, otherwise) => vec![then.0 as usize, otherwise.0 as usize],
        _ => Vec::new(),
    };
    // What every path to the start of each block assigns; a block no path
    // reaches has none.
    let mut entry: Vec<Option<Set>> = vec![None; blocks];
    let mut start = Set::new(count, false);
    body.params.iter().chain(&body.osr).for_each(|&local| start.add(local));
    entry[0] = Some(start);
    let step = |statement: &Statement, set: &mut Set| {
        // A live build's frame takes every local from the old code.
        if matches!(statement, Statement::OsrLoad(_)) {
            *set = Set::new(count, true);
        }
        effects(statement).1.into_iter().for_each(|local| set.add(local));
    };
    let mut changed = true;
    while changed {
        changed = false;
        for block in 0..blocks {
            let Some(mut set) = entry[block].clone() else { continue };
            body.blocks[block].stmts.iter().for_each(|statement| step(statement, &mut set));
            for to in successors(block) {
                let met = match &entry[to] {
                    None => set.clone(),
                    Some(old) => {
                        let mut met = old.clone();
                        met.meet(&set);
                        met
                    }
                };
                if entry[to].as_ref() != Some(&met) {
                    entry[to] = Some(met);
                    changed = true;
                }
            }
        }
    }
    let unread = |set: &Set, used: &[Local]| used.iter().copied().find(|&l| !set.has(l) && !empty[l.0 as usize]);
    for (block, set) in entry.into_iter().enumerate() {
        let Some(mut set) = set else { continue };
        for (index, statement) in body.blocks[block].stmts.iter().enumerate() {
            if !matches!(statement, Statement::OsrLoad(_))
                && let Some(local) = unread(&set, &effects(statement).0)
            {
                return Some(format!("reads l{} in b{block}[{index}] before every path to it assigns it", local.0));
            }
            step(statement, &mut set);
        }
        let mut used = Vec::new();
        terminator_uses(&body.blocks[block].terminator, &mut used);
        if let Some(local) = unread(&set, &used) {
            return Some(format!("reads l{} at the end of b{block} before every path to it assigns it", local.0));
        }
    }
    None
}

/// Where a body reads a part of a local that a move zeroed: on every way on
/// from a `moved`, the local is written whole, released, or copied whole
/// into another that then is, as `old = x; x = new; release old` does,
/// before anything reads the part.
pub fn moved_read(body: &Body) -> Option<String> {
    read_after(body, "moved", |statement| match statement {
        Statement::Moved(moved) => Some(moved.clone()),
        _ => None,
    })
}

/// Where a body, as the lowering leaves it, reads a binding or a part of it
/// after it gave its value away, which zeroed it, as `see(own.name, own)`
/// would if it read the name where it is. A pass copies those zeros about,
/// as those of a result that nobody reads, and in a live build a statement
/// that starts again leaves them in what it lets go of.
fn given_read(body: &Body) -> Option<String> {
    read_after(body, "clear", |statement| match statement {
        Statement::Clear(local) if Some(*local) != body.ret => Some(Place::local(*local)),
        _ => None,
    })
}

fn read_after(body: &Body, what: &str, zeroed: impl Fn(&Statement) -> Option<Place>) -> Option<String> {
    let mut known = None;
    // A way that an earlier walk took found nothing, and is not taken again.
    let mut seen = std::collections::HashSet::new();
    for (block, data) in body.blocks.iter().enumerate() {
        for (at, statement) in data.stmts.iter().enumerate() {
            let Some(moved) = zeroed(statement) else { continue };
            let (indices, ahead) = known.get_or_insert_with(|| (Indices::of(body), ahead(body, true)));
            if let Some(problem) = read_after_move(body, indices, ahead, &mut seen, (block, at + 1, moved)) {
                return Some(format!("{problem} after `{what}` in b{block} zeroed it"));
            }
        }
    }
    None
}

/// Where a body reads a local after a `release` of it, on a way that
/// gives it no value of its own between: what it held may be gone, and a
/// read of it reads freed memory, or what a pass made of it. A second
/// release on that way is such a read too.
pub fn released_read(body: &Body) -> Option<String> {
    let (mut known, mut maybe) = (None, None);
    for (block, data) in body.blocks.iter().enumerate() {
        for (at, statement) in data.stmts.iter().enumerate() {
            let local = match statement {
                Statement::Release(released) if released.path.is_empty() => released.local,
                _ => continue,
            };
            let ahead = known.get_or_insert_with(|| ahead(body, false));
            let Some(problem) = read_after_release(body, ahead, block, at + 1, local) else { continue };
            // A local no path gave a value holds zeros, whose release
            // releases nothing. Few come to be asked about.
            let maybe = maybe.get_or_insert_with(|| maybe_assigned(body));
            let Some(mut assigned) = maybe[block].clone() else { continue };
            data.stmts[..=at].iter().for_each(|statement| assigning(statement, &mut assigned, &body.points, maybe));
            if assigned.has(local) {
                return Some(format!("{problem} after `release` in b{block} let it go"));
            }
        }
    }
    None
}

fn read_after_release(body: &Body, ahead: &[Set], block: usize, from: usize, local: Local) -> Option<String> {
    let whole = Place::local(local);
    let mut seen: std::collections::HashSet<usize> = std::collections::HashSet::new();
    let mut ways = vec![(block, from)];
    while let Some((block, from)) = ways.pop() {
        let data = &body.blocks[block];
        let mut done = false;
        for statement in data.stmts.iter().skip(from) {
            match statement {
                // Written whole, which gives it a value of its own again.
                Statement::Assign(target, _, _)
                    if target.local == local && target.path.is_empty() && !read_besides_target(statement, &whole) =>
                {
                    done = true;
                    break;
                }
                Statement::Clear(cleared) if *cleared == local => {
                    done = true;
                    break;
                }
                // A `select` writes a case's local when the case completes,
                // as a live build's statement that starts again runs it anew.
                Statement::Assign(_, rvalue, _) if matches!(&**rvalue, Rvalue::Select(cases, ..) if cases.iter().any(|case| case.out == local)) =>
                {
                    done = true;
                    break;
                }
                // Zeroing a part is no read of it.
                Statement::Moved(place) if place.local == local => continue,
                _ => {}
            }
            let mut read = false;
            crate::inline::visit_statement(&mut statement.clone(), &mut |place: &mut Place| {
                read |= place.local == local;
            });
            if read {
                return Some(format!("b{block} reads `l{}`", local.0));
            }
        }
        if done {
            continue;
        }
        let mut read = false;
        crate::inline::visit_terminator(&mut data.terminator.clone(), &mut |place: &mut Place| {
            read |= place.local == local;
        });
        if read {
            return Some(format!("b{block}'s end reads `l{}`", local.0));
        }
        for next in successors(&data.terminator).into_iter().filter(|&next| ahead[next].has(local)) {
            if seen.insert(next) {
                ways.push((next, 0));
            }
        }
    }
    None
}

/// Whether `a` and `b` may name the same memory: one is a part of the
/// other, or they are the same.
fn overlap(a: &Place, b: &Place) -> bool {
    a.local == b.local
        && a.path.iter().zip(&b.path).all(|pair| match pair {
            (Proj::Field(i), Proj::Field(j)) => i == j,
            (Proj::Variant(v, i), Proj::Variant(w, j)) => v != w || i == j,
            _ => true,
        })
}

/// What is known of the locals that hold indices: the first element each
/// names, and whether it goes on from there one by one, as the cursor of a
/// loop does, or stays, as the place of an element in a pattern.
struct Indices(std::collections::HashMap<Local, (i128, bool)>);

/// The index of an element that a cursor which began at it, or before, has
/// passed: no local of a body.
const PASSED: u32 = 1 << 31;

impl Indices {
    fn of(body: &Body) -> Indices {
        let (mut known, mut other) = (std::collections::HashMap::new(), std::collections::HashSet::new());
        other.extend(body.params.iter().chain(&body.osr).copied());
        for statement in body.blocks.iter().flat_map(|block| &block.stmts) {
            if let Statement::Assign(target, value, _) = statement
                && target.path.is_empty()
            {
                match &**value {
                    Rvalue::Use(Operand::Const(Const::Int(at, _))) => {
                        let (first, goes) = known.entry(target.local).or_insert((*at, false));
                        // Two places it may hold are told as a cursor's are.
                        (*first, *goes) = ((*first).min(*at), *goes || first != at);
                        continue;
                    }
                    Rvalue::Increment(Operand::Copy(from)) if from == target => {
                        known.entry(target.local).or_insert((i128::MAX, true)).1 = true;
                        continue;
                    }
                    _ => {}
                }
            }
            other.extend(effects(statement).1);
            if let Statement::Lend(_, place) = statement {
                other.insert(place.local);
            }
        }
        known.retain(|local, _| !other.contains(local));
        Indices(known)
    }

    fn get(&self, local: Local) -> Option<(i128, bool)> {
        self.0.get(&Local(local.0 & !PASSED)).copied()
    }

    /// Whether two indices name different elements, whatever the way.
    fn differ(&self, a: Local, b: Local) -> bool {
        match (self.get(a), self.get(b)) {
            (Some((a, false)), Some((b, false))) => a != b,
            (Some((at, false)), Some((first, true))) | (Some((first, true)), Some((at, false))) => at < first,
            _ => false,
        }
    }

    /// Whether two indices may name one element. Nothing tells of those
    /// held by two locals: they are taken for different, as those of a
    /// pattern are, but where both are known.
    fn same(&self, a: Local, b: Local) -> bool {
        a == b
            || match (self.get(a), self.get(b)) {
                (Some((_, true)), Some((_, true))) => false,
                (Some(_), Some(_)) => !self.differ(a, b),
                _ => false,
            }
    }

    /// Whether a read of `read` reads what `moved` named.
    fn reads(&self, read: &Place, moved: &Place) -> bool {
        overlap(read, moved) && indices(read, moved).all(|(a, b)| self.same(a, b))
    }

    /// Whether a write of `target` may write what `moved` named, or a part
    /// of it.
    fn writes(&self, target: &Place, moved: &Place) -> bool {
        overlap(target, moved) && !indices(target, moved).any(|(a, b)| self.differ(a, b))
    }
}

/// The indices that two places have at the same step.
fn indices<'a>(a: &'a Place, b: &'a Place) -> impl Iterator<Item = (Local, Local)> + 'a {
    a.path.iter().zip(&b.path).filter_map(|pair| match pair {
        (Proj::Index(a, _) | Proj::InBounds(a), Proj::Index(b, _) | Proj::InBounds(b)) => Some((*a, *b)),
        _ => None,
    })
}

/// A way of `read_after_move`: from a statement of a block on, with a part
/// moved. The same local comes to a block with another part moved, or is given
/// another copy further on in it.
type Zeroed = (usize, usize, Place);

fn read_after_move(
    body: &Body,
    known: &Indices,
    ahead: &[Set],
    seen: &mut std::collections::HashSet<Zeroed>,
    from: Zeroed,
) -> Option<String> {
    let mut ways = vec![from];
    while let Some((block, from, mut place)) = ways.pop() {
        let data = &body.blocks[block];
        let mut done = false;
        for (index, statement) in data.stmts.iter().enumerate().skip(from) {
            // The local copied whole, or the part of it that holds the moved
            // one, as `split` takes a record's old value field by field, and
            // written next without being read: its old value, with the moved
            // part zeroed, is the copy's.
            if let Statement::Assign(target, value, _) = statement
                && let Rvalue::Use(Operand::Copy(source)) = &**value
                && holds(source, &place)
                && target.path.is_empty()
                && target.local != place.local
                && data.stmts[index + 1..].iter().find_map(|s| writes_first(s, source)) == Some(true)
            {
                place = Place { local: target.local, path: place.path[source.path.len()..].to_vec() };
                continue;
            }
            // The moved part, or a part of it, copied into a whole local,
            // as `split` takes a record's old value field by field: the copy
            // holds the zero from then on, and is followed too.
            if let Statement::Assign(target, value, _) = statement
                && let Rvalue::Use(Operand::Copy(source)) = &**value
                && source.local == place.local
                && source.path.len() >= place.path.len()
                && source.path[..place.path.len()] == place.path[..]
                && target.path.is_empty()
            {
                let way = (block, index + 1, Place::local(target.local));
                if seen.insert(way.clone()) {
                    ways.push(way);
                }
                // The local takes its own part, and what it was is gone.
                if target.local == place.local {
                    done = true;
                    break;
                }
                continue;
            }
            match statement {
                // Released whole, or by a part that holds the moved one.
                Statement::Release(released)
                    if released.local == place.local
                        && released.path.len() <= place.path.len()
                        && place.path[..released.path.len()] == released.path[..] =>
                {
                    done = true;
                    break;
                }
                Statement::Moved(again) if overlap(again, &place) => continue,
                Statement::Clear(local) if *local == place.local => {
                    done = true;
                    break;
                }
                Statement::Assign(target, _, _) if target.local == place.local && target.path.is_empty() => {
                    done = true;
                    break;
                }
                // A `select` writes a case's local when the case completes, and
                // only then does the case's arm read it.
                Statement::Assign(_, value, _) if matches!(&**value, Rvalue::Select(cases, ..) if cases.iter().any(|case| case.out == place.local)) =>
                {
                    done = true;
                    break;
                }
                // Emptied whole, which gives it a value of its own again.
                Statement::Assign(_, value, _)
                    if matches!(&**value, Rvalue::Mutate(crate::hir::Mutation::Empty, target, ..)
                        if target.local == place.local && target.path.is_empty()) =>
                {
                    done = true;
                    break;
                }
                _ => {}
            }
            // The element moved out is another one once its index is written.
            // Where a loop goes on to the next, it is one its cursor passed.
            let (mut used, mut defined) = (Vec::new(), Vec::new());
            statement_locals(statement, &mut used, &mut defined);
            let index = |proj: &Proj| match proj {
                Proj::Index(i, _) | Proj::InBounds(i) if defined.contains(i) => Some(*i),
                _ => None,
            };
            if let Some(index) = place.path.iter().find_map(index) {
                let on = matches!(statement, Statement::Assign(_, value, _) if matches!(**value, Rvalue::Increment(_)));
                match known.get(index) {
                    // The same element, written again.
                    Some((_, false)) => continue,
                    Some(_) if on => {
                        for step in &mut place.path {
                            match step {
                                Proj::Index(i, _) | Proj::InBounds(i) if *i == index => i.0 |= PASSED,
                                _ => {}
                            }
                        }
                        continue;
                    }
                    _ => {
                        done = true;
                        break;
                    }
                }
            }
            // Nor is an array's length one of its elements.
            if let Statement::Assign(target, value, _) = statement
                && let Rvalue::Length(Operand::Copy(of)) = &**value
                && of.local == place.local
                && of.path.len() < place.path.len()
                && place.path[..of.path.len()] == of.path[..]
                && !overlap(target, &place)
            {
                continue;
            }
            // A tag is not the payload moved out of it.
            if let Statement::Assign(target, value, _) = statement
                && let Rvalue::Discriminant(of) = &**value
                && of.local == place.local
                && of.path.len() < place.path.len()
                && place.path[..of.path.len()] == of.path[..]
                && !overlap(target, &place)
            {
                continue;
            }
            // A live build's frame hands on what it was called with as it is,
            // to the new code or to the call that starts it again, which the
            // debugger refuses past a move.
            if body.osr.is_some()
                && body.params.contains(&place.local)
                && let Statement::Assign(_, value, _) = statement
                && matches!(&**value, Rvalue::Call(crate::hir::Callee::Fn(_), args) | Rvalue::CallOsr(_, args, _)
                    if args.contains(&Operand::local(place.local)))
            {
                continue;
            }
            let mut read = false;
            crate::inline::visit_statement(&mut statement.clone(), &mut |seen_place: &mut Place| {
                read |= known.reads(seen_place, &place);
            });
            // A write of the part, or of one that holds it, gives it a value
            // again.
            if let Statement::Assign(target, _, _) = statement
                && known.writes(target, &place)
                && !read_besides_target(statement, &place)
            {
                done = true;
                break;
            }
            if read {
                return Some(format!("b{block} reads `l{}`", place.local.0));
            }
        }
        if done {
            continue;
        }
        let mut read = false;
        crate::inline::visit_terminator(&mut data.terminator.clone(), &mut |seen_place: &mut Place| {
            read |= known.reads(seen_place, &place);
        });
        if read {
            return Some(format!("b{block}'s end reads `l{}`", place.local.0));
        }
        for next in successors(&data.terminator).into_iter().filter(|&next| ahead[next].has(place.local)) {
            let way = (next, 0, place.clone());
            if seen.insert(way.clone()) {
                ways.push(way);
            }
        }
    }
    None
}

/// Whether `holder` is the whole local of `place`, or a field or a payload of
/// it that holds `place` and more.
fn holds(holder: &Place, place: &Place) -> bool {
    holder.local == place.local
        && (holder.path.is_empty() || holder.path.len() < place.path.len() && place.path.starts_with(&holder.path))
        && holder.path.iter().all(|p| matches!(p, Proj::Field(_) | Proj::Variant(..)))
}

/// Whether a statement writes `place` whole without reading it, or `None`
/// where it does not name it.
fn writes_first(statement: &Statement, place: &Place) -> Option<bool> {
    let (mut used, mut defined) = (Vec::new(), Vec::new());
    statement_locals(statement, &mut used, &mut defined);
    if defined.contains(&place.local) {
        return Some(!used.contains(&place.local));
    }
    let mut named = false;
    crate::inline::visit_statement(&mut statement.clone(), &mut |seen: &mut Place| named |= overlap(seen, place));
    let covers = |target: &Place| place.path.starts_with(&target.path) && !read_besides_target(statement, place);
    named.then(|| matches!(statement, Statement::Assign(target, ..) if target.local == place.local && covers(target)))
}

/// Whether an assignment reads `place` other than by writing it.
fn read_besides_target(statement: &Statement, place: &Place) -> bool {
    let Statement::Assign(_, value, _) = statement else { return false };
    let mut read = false;
    crate::inline::visit_rvalue(&mut (**value).clone(), &mut |seen_place: &mut Place| {
        read |= overlap(seen_place, place);
    });
    read
}

/// Where a check that may deliver a panic of a task of the `recover`, or a
/// passed deadline, follows a statement that gave a counted
/// value to a local its unwinding's way does not release: delivered there,
/// the value would go with its count. Such a check answers only for the
/// task's own unwinding (`Hears::Own`), which the lowering chooses and
/// every pass after it must keep.
pub fn delivered_in_hand(body: &Body, types: &Types) -> Option<String> {
    for (block, data) in body.blocks.iter().enumerate() {
        let count = data.stmts.len();
        let Some(Statement::Assign(asked, rvalue, _)) = data.stmts.last() else { continue };
        if !matches!(**rvalue, Rvalue::Unwinding(Hears::All | Hears::Later)) || count < 2 {
            continue;
        }
        let Terminator::Branch(Operand::Copy(condition), unwind, _) = &data.terminator else { continue };
        if condition != asked {
            continue;
        }
        let Statement::Assign(place, given, _) = &data.stmts[count - 2] else { continue };
        if !place.path.is_empty()
            || matches!(**given, Rvalue::Use(_))
            || !types.needs_drop(body.locals[place.local.0 as usize])
        {
            continue;
        }
        if !released_on_the_way(body, unwind.0 as usize, place.local) {
            return Some(format!(
                "delivers a panic at the check of b{block} with `l{}` in hand, which its unwinding does not release",
                place.local.0
            ));
        }
    }
    None
}

/// Whether the way of an unwinding from `from`, through the blocks it goes
/// to, releases `local`: past the cleanup of a call inlined there, which
/// goes on to the caller's, up to the function's return or the `recover`
/// or `within` that stops it.
fn released_on_the_way(body: &Body, from: usize, local: Local) -> bool {
    use crate::hir::{Callee, StdFn};
    let mut seen = vec![false; body.blocks.len()];
    let mut ways = vec![from];
    while let Some(block) = ways.pop() {
        if std::mem::replace(&mut seen[block], true) {
            continue;
        }
        let data = &body.blocks[block];
        if data.stmts.iter().any(|s| matches!(s, Statement::Release(place) if place.local == local)) {
            return true;
        }
        match (data.stmts.last(), &data.terminator) {
            // The block that stops the panic ends its way; the other goes on.
            (Some(Statement::Assign(mine, rvalue, _)), Terminator::Branch(Operand::Copy(asked), _, passes))
                if asked == mine
                    && matches!(**rvalue, Rvalue::Call(Callee::Std(StdFn::RecoverCatch | StdFn::WithinCatch), _)) =>
            {
                ways.push(passes.0 as usize);
            }
            (_, terminator) => ways.extend(successors(terminator)),
        }
    }
    false
}

/// What a taken parameter holds at a point: the reference its caller gave,
/// or none, released or moved away; or, past a join of a way that holds it
/// and one that moved it, either of the two.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Taken {
    Owned,
    Released,
    Moved,
    /// The reference on one way, the zeros of a move on another. Releasing
    /// it lets go of the reference once, as two facts hold: every kind of
    /// build zeroes a moved place, a release build, a debug one, a live
    /// build's new code and an entry by OSR alike, as they share the one
    /// code generator (`Statement::Moved`); and every release finds
    /// nothing to let go of in zeros, the runtime's calls by testing for
    /// null and those written in place by testing the word, which a local
    /// released on a way that never assigned it rests on too. Anything
    /// else that names it reads zeros on one way.
    Either,
}

/// The state past a join of two ways, or none where one released the
/// parameter and the other may still hold it: whatever follows, a release
/// or none, is wrong on one of them.
fn joined(a: Taken, b: Taken) -> Option<Taken> {
    use Taken::*;
    match (a, b) {
        _ if a == b => Some(a),
        (Owned | Moved | Either, Owned | Moved | Either) => Some(Either),
        (Released, Moved) | (Moved, Released) => Some(Released),
        _ => None,
    }
}

/// Where a function lets go of a parameter it takes (`takes`) other than
/// once on every way out: it releases it twice, reads it once released or
/// where one way moved it, returns still holding it on a way, or comes to
/// one block having released it on one way and holding it on another.
pub fn taken_once(body: &Body) -> Option<String> {
    use crate::hir::{Callee, StdFn};
    let own = body.params.iter().zip(&body.takes).filter_map(|(&p, &taken)| taken.then_some((p, None)));
    let inlined = body.inlined_takes.iter().map(|&(p, call)| (p, Some(call)));
    for (param, owner) in own.chain(inlined) {
        let inside = |block| {
            let mut scope = body.scope(block);
            while scope != owner {
                let Some(call) = scope else { return false };
                scope = body.inlined[call as usize].parent;
            }
            true
        };
        let names = |statement: &Statement| {
            let (mut used, mut defined) = (Vec::new(), Vec::new());
            statement_locals(statement, &mut used, &mut defined);
            used.contains(&param) || defined.contains(&param)
        };
        // A copy of it, or of a part, that the parameter's every other
        // naming after, in its block or in any other, is a copy of a part
        // too: as the moves pass leaves a move it found released at once
        // (`drop_released_moves`), and `split` takes that copy field by
        // field. The copies hold its reference.
        let part_copy = |statement: &Statement| {
            matches!(statement, Statement::Assign(target, value, _)
                if target.local != param
                    && matches!(&**value, Rvalue::Use(Operand::Copy(source)) if source.local == param))
        };
        let handed = |block: usize, index: usize| {
            body.blocks.iter().enumerate().all(|(other, data)| {
                if !inside(other) {
                    return true;
                }
                let statements = if other == block { &data.stmts[index + 1..] } else { &data.stmts[..] };
                let mut used = Vec::new();
                terminator_uses(&data.terminator, &mut used);
                !used.contains(&param) && statements.iter().all(|statement| !names(statement) || part_copy(statement))
            })
        };
        let mut entry: Vec<Option<(Taken, usize)>> = vec![None; body.blocks.len()];
        let mut pending = Vec::new();
        // An inlined call begins on an edge entering its scope. A loop
        // can enter it many times, each time with a fresh owner.
        if owner.is_none() {
            pending.push(0);
        } else {
            for (block, data) in body.blocks.iter().enumerate() {
                if !inside(block) {
                    pending.extend(successors(&data.terminator).into_iter().filter(|&b| inside(b)));
                }
            }
        }
        for &block in &pending {
            entry[block] = Some((Taken::Owned, 0));
        }
        while let Some(block) = pending.pop() {
            let (mut state, mut handlers) = entry[block].expect("a block reached");
            // A frame of the old code comes to a point with what the point's
            // other ways give: one that gave the parameter on does not come
            // where it is still held (`osr`).
            if body.blocks[block].stmts.iter().any(|statement| matches!(statement, Statement::OsrLoad(_))) {
                continue;
            }
            let mut ends = false;
            for (index, statement) in body.blocks[block].stmts.iter().enumerate() {
                // A parameter belongs outside all handlers its function
                // enters. A move into a local can put it inside one.
                if body.scope(block) == owner
                    && let Statement::Assign(_, value, _) = statement
                    && let Rvalue::Call(Callee::Std(op), _) = &**value
                {
                    match op {
                        StdFn::RecoverEnter | StdFn::WithinEnter => handlers += 1,
                        StdFn::RecoverLeave | StdFn::WithinLeave | StdFn::RecoverCatch | StdFn::WithinCatch => {
                            handlers = handlers.saturating_sub(1)
                        }
                        // A failed end goes to RecoverCatch with the
                        // handler still in place. Success leaves it.
                        StdFn::RecoverEnd => ends = true,
                        _ => {}
                    }
                }
                // The new code of a live frame that moves takes its handlers
                // with it, and leaves them before it returns or unwinds here.
                if let Statement::Assign(_, value, _) = statement
                    && let Rvalue::CallOsr(..) = &**value
                {
                    handlers = 0;
                }
                if part_copy(statement) && state == Taken::Owned && handed(block, index) {
                    state = Taken::Moved;
                    continue;
                }
                let (mut used, mut defined) = (Vec::new(), Vec::new());
                statement_locals(statement, &mut used, &mut defined);
                state = match (statement, state) {
                    (Statement::Release(place), Taken::Owned | Taken::Either)
                        if place.local == param && place.path.is_empty() =>
                    {
                        if body.scope(block) != owner || handlers != 0 {
                            return Some(format!(
                                "releases its parameter `l{}` in the wrong cleanup scope in b{block}",
                                param.0
                            ));
                        }
                        Taken::Released
                    }
                    (Statement::Release(place), Taken::Released) if place.local == param => {
                        return Some(format!("releases its parameter `l{}` twice, in b{block}", param.0));
                    }
                    (Statement::Release(place), Taken::Moved) if place.local == param => Taken::Moved,
                    // A part held in the parameter's own room, which the
                    // move zeroed with the rest.
                    (Statement::Release(place), Taken::Either)
                        if place.local == param
                            && place.path.iter().all(|step| matches!(step, Proj::Field(_) | Proj::Variant(..))) =>
                    {
                        Taken::Either
                    }
                    (Statement::Moved(place), _) if place.local == param && place.path.is_empty() => Taken::Moved,
                    (Statement::Clear(local), _) if *local == param => Taken::Moved,
                    (_, Taken::Released) if used.contains(&param) => {
                        return Some(format!("reads its parameter `l{}` after releasing it, in b{block}", param.0));
                    }
                    // A live build's frame hands it to the call that starts
                    // it again, which the debugger refuses past a move.
                    (Statement::Assign(..), Taken::Either)
                        if body.osr.is_some()
                            && matches!(body.blocks[block].stmts.get(index + 1),
                                Some(Statement::Clear(local)) if *local == param) =>
                    {
                        Taken::Either
                    }
                    (_, Taken::Either) if used.contains(&param) || defined.contains(&param) => {
                        return Some(format!(
                            "uses its parameter `l{}` in b{block}, where one way moved it and another holds it",
                            param.0
                        ));
                    }
                    (_, state) => state,
                };
            }
            let data = &body.blocks[block];
            let mut used = Vec::new();
            terminator_uses(&data.terminator, &mut used);
            if state == Taken::Either && used.contains(&param) {
                return Some(format!(
                    "uses its parameter `l{}` at the end of b{block}, where one way moved it and another holds it",
                    param.0
                ));
            }
            if matches!(data.terminator, Terminator::Return(_)) && matches!(state, Taken::Owned | Taken::Either) {
                return Some(format!("returns from b{block} still holding its parameter `l{}` ({state:?})", param.0));
            }
            for (way, next) in successors(&data.terminator).into_iter().enumerate() {
                if !inside(next) {
                    if matches!(state, Taken::Owned | Taken::Either) {
                        return Some(format!("leaves the inlined call at b{block} still holding `l{}`", param.0));
                    }
                    continue;
                }
                let depth = handlers.saturating_sub(usize::from(ends && way == 1));
                let Some((before, previous)) = entry[next] else {
                    entry[next] = Some((state, depth));
                    pending.push(next);
                    continue;
                };
                if depth != previous {
                    return Some(format!("reaches b{next} under different handlers for `l{}`", param.0));
                }
                match joined(before, state) {
                    None => {
                        return Some(format!(
                            "comes to b{next} having released its parameter `l{}` on one way and holding it on \
                             another ({before:?}, {state:?})",
                            param.0
                        ));
                    }
                    Some(after) if after != before => {
                        entry[next] = Some((after, depth));
                        pending.push(next);
                    }
                    Some(_) => {}
                }
            }
        }
    }
    None
}

/// What in the MIR calls a function of the runtime that may rethrow a
/// panic another task ended with, or start the unwinding to a `within` whose
/// deadline ended its wait: one that leaves the running task unwinding and
/// returns, as `panics::rethrow` does, so that the code after the call must
/// ask for the unwinding before it goes on (language 15.9).
#[derive(Clone, Copy, Debug)]
pub(crate) enum Rethrower {
    /// The release of a value that holds a handle of this kind, or may, as
    /// a function value or a reflected value may hold anything: the last
    /// reference waits for the tasks no one waited for (11.11, 11.12), or
    /// for the process (19.2 of the library).
    Releasing(Handle),
    /// A call of the runtime's for the language.
    Std(hir::StdFn),
    /// An operation on tasks.
    Task(hir::TaskOp),
    /// A `select`, whose cases may wait for a task or a group.
    Select,
    /// A wait that a `recover`'s alarm may end: it takes the panic a task
    /// of the `recover` delivered (`panics::start_noted`).
    Waiting,
}

/// The runtime's functions that may rethrow a panic another task ended
/// with, and what in the MIR calls each. A function that comes to call
/// `panics::rethrow`, or one of these, joins the list.
pub(crate) const RETHROWS: &[(&str, Rethrower)] = &[
    ("tondo_rt_join_release", Rethrower::Releasing(Handle::Join)),
    ("tondo_rt_group_release", Rethrower::Releasing(Handle::Group)),
    ("tondo_rt_process_release", Rethrower::Releasing(Handle::Process)),
    ("tondo_rt_recover_end", Rethrower::Std(hir::StdFn::RecoverEnd)),
    ("tondo_rt_recover_leave", Rethrower::Std(hir::StdFn::RecoverLeave)),
    ("tondo_rt_join_wait", Rethrower::Task(hir::TaskOp::Wait)),
    ("tondo_rt_join_wait_timeout", Rethrower::Task(hir::TaskOp::WaitTimeout)),
    ("tondo_rt_group_next", Rethrower::Task(hir::TaskOp::GroupNext)),
    ("tondo_rt_group_settle", Rethrower::Task(hir::TaskOp::GroupSettle)),
    ("tondo_rt_group_take", Rethrower::Task(hir::TaskOp::GroupTake)),
    ("tondo_rt_select", Rethrower::Select),
    ("tondo_rt_atomic_swap", Rethrower::Task(hir::TaskOp::Atomic(hir::AtomicOp::Swap))),
    ("tondo_rt_atomic_exchange", Rethrower::Task(hir::TaskOp::Atomic(hir::AtomicOp::Exchange))),
    ("panics::start_noted", Rethrower::Waiting),
];

/// Whether a body asks for the unwinding after a statement: a program
/// with a `recover` or a `within` does, after each that may panic, and
/// only such a program rethrows a panic rather than ends with it.
fn asks_for_unwinding(body: &Body) -> bool {
    body.blocks.iter().any(|block| unwinding_check(block).is_some())
}

/// The way a block takes when the unwinding check it ends with finds a
/// panic, and the way it takes when it finds none.
fn unwinding_check(block: &BlockData) -> Option<(BlockId, BlockId)> {
    let Some(Statement::Assign(asked, rvalue, _)) = block.stmts.last() else { return None };
    let Terminator::Branch(Operand::Copy(condition), unwind, next) = &block.terminator else { return None };
    (matches!(**rvalue, Rvalue::Unwinding(_)) && condition == asked).then_some((*unwind, *next))
}

/// The function of `RETHROWS` a statement may call.
pub(crate) fn rethrower(
    types: &Types,
    held: Holders,
    statement: &Statement,
    place_ty: &dyn Fn(&Place) -> Ty,
) -> Option<&'static str> {
    let released = match statement {
        Statement::Release(place) => Some(place_ty(place)),
        Statement::Assign(_, rvalue, _) => match &**rvalue {
            Rvalue::Mutate(hir::Mutation::Clear | hir::Mutation::Empty, place, ..) => Some(place_ty(place)),
            _ => None,
        },
        _ => None,
    };
    let rvalue = match statement {
        Statement::Assign(_, rvalue, _) => Some(&**rvalue),
        _ => None,
    };
    RETHROWS.iter().find_map(|&(name, calls)| {
        let found = match calls {
            Rethrower::Releasing(handle) => released.is_some_and(|ty| releases(types, ty, handle, held)),
            Rethrower::Std(function) => {
                matches!(rvalue, Some(Rvalue::Call(hir::Callee::Std(called), _)) if *called == function)
            }
            Rethrower::Task(op) => matches!(rvalue, Some(Rvalue::TaskOp(done, ..)) if *done == op),
            Rethrower::Select => matches!(rvalue, Some(Rvalue::Select(..))),
            Rethrower::Waiting => match rvalue {
                Some(Rvalue::TaskOp(op, ..)) => op.waits(),
                Some(Rvalue::Call(hir::Callee::Std(function), _)) => {
                    function.may_wait() && *function != hir::StdFn::CutCheckpoint
                }
                _ => false,
            },
        };
        found.then_some(name)
    })
}

/// What of a program may hold a task or a process, beyond what its type
/// shows: function values, when a closure of it captures a value that holds
/// one, and reflected values, when it boxes such a value.
#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) struct Holders {
    pub(crate) functions: bool,
    pub(crate) reflected: bool,
}

/// What of the program's function values and reflected values may hold a
/// `Join`, a `Group` or a `Process`: what a closure captures and what is boxed
/// for reflection, until nothing more is found.
pub(crate) fn holders(bodies: &[Body], types: &Types) -> Holders {
    let mut held = Holders::default();
    loop {
        let mut found = held;
        for body in bodies {
            for statement in body.blocks.iter().flat_map(|block| &block.stmts) {
                let Statement::Assign(_, rvalue, _) = statement else { continue };
                let (holder, ty) = match &**rvalue {
                    Rvalue::Erase(Operand::Copy(captures), ..) => {
                        (&mut found.functions, body.place_ty(types, captures))
                    }
                    Rvalue::Reflect(hir::ReflectOp::Box, ty, ..) => (&mut found.reflected, *ty),
                    _ => continue,
                };
                if !*holder && holds_tasks(types, ty, held) {
                    *holder = true;
                }
            }
        }
        if found == held {
            return held;
        }
        held = found;
    }
}

/// Whether letting go of a value of `ty` may wait for a task or a process,
/// as the last reference to a `Join`, a `Group` or a `Process` does: one it
/// holds, or one a function value or a reflected value it holds may hold.
pub(crate) fn holds_tasks(types: &Types, ty: Ty, held: Holders) -> bool {
    [Handle::Join, Handle::Group, Handle::Process].iter().any(|&handle| releases(types, ty, handle, held))
}

/// Whether a statement may let go of a `Join`, a `Group` or a `Process`, and
/// so wait for its tasks or for it.
pub(crate) fn waits_for_tasks(
    types: &Types,
    held: Holders,
    statement: &Statement,
    place_ty: &dyn Fn(&Place) -> Ty,
) -> bool {
    matches!(
        rethrower(types, held, statement, place_ty),
        Some("tondo_rt_join_release" | "tondo_rt_group_release" | "tondo_rt_process_release")
    )
}

/// Whether letting go of a value of `ty` may let go of a handle of the
/// kind `handle`.
fn releases(types: &Types, ty: Ty, handle: Handle, held: Holders) -> bool {
    types.reach(ty).iter().any(|&part| match types.kind(types.repr(part)) {
        TyKind::Handle(Handle::ReflectBox, _) => held.reflected,
        TyKind::Handle(kind, _) => *kind == handle,
        TyKind::Fn(..) => held.functions,
        _ => false,
    })
}

/// Where the code goes on after a statement that may call a function of
/// `RETHROWS` without asking for the unwinding: the check must follow it at
/// once, as the lowering writes it after a statement that may panic, and
/// no pass may take it out. Only the releases of the other parts of the
/// same value may come between, as `split` writes the release of a value
/// it split as one of each of its parts before the value's check
/// (`Body::parts`): a part let go after another's panic is let go as the
/// whole value's release lets it go, the task unwinding, its tasks
/// cancelled and waited for and a second panic reported as suppressed.
/// Another value let go there would be let go as outside the cleanups, as
/// a `Process` that is waited for rather than ended.
/// `recover`'s end asks with its own result. A cleanup makes no check: a
/// panic a task ended with is reported there as suppressed, the running
/// task already unwinding from another.
pub(crate) fn rethrown_unchecked(body: &Body, types: &Types, held: Holders) -> Option<String> {
    let ways = cleanups(body);
    for (index, data) in body.blocks.iter().enumerate() {
        let Some(mut way) = ways[index] else { continue };
        let count = data.stmts.len();
        let asks = unwinding_check(data).is_some();
        for (at, statement) in data.stmts.iter().enumerate() {
            let at_once = asks && at + 2 == count;
            let checked =
                at_once || asks && at + 2 < count && parts_between(body, statement, &data.stmts[at + 1..count - 1]);
            // A `defer` run as code goes on may end with a panic of its own,
            // which prevails over the way out that ran it (13.7).
            let ends_defer = matches!(statement, Statement::Assign(_, rvalue, _)
                if matches!(&**rvalue, Rvalue::Call(hir::Callee::Std(hir::StdFn::DeferEnd), _)));
            if way == Way::Normal(1) && ends_defer && !at_once {
                return Some(format!(
                    "goes on in b{index} after its statement {at}, the end of a `defer` that ran as code goes on, \
                     without asking for the unwinding"
                ));
            }
            if way == Way::Normal(0)
                && let Some(name) = rethrower(types, held, statement, &|place| body.place_ty(types, place))
            {
                let ends_by_its_result = matches!(
                    (statement, &data.terminator),
                    (Statement::Assign(result, _, _), Terminator::Branch(Operand::Copy(asked), ..))
                        if at + 1 == count && result == asked && name == "tondo_rt_recover_end"
                );
                if !checked && !ends_by_its_result {
                    return Some(format!(
                        "goes on in b{index} after its statement {at}, {}, which may call `{name}`, without asking \
                         for the unwinding",
                        described(body, types, statement)
                    ));
                }
            }
            way = way.after(statement);
        }
    }
    None
}

/// Whether `between` lets go only of other parts of the value whose part
/// `statement` lets go of.
fn parts_between(body: &Body, statement: &Statement, between: &[Statement]) -> bool {
    let Statement::Release(released) = statement else { return false };
    body.parts
        .iter()
        .filter(|value| value.contains(&released.local))
        .any(|value| between.iter().all(|next| matches!(next, Statement::Release(part) if value.contains(&part.local))))
}

/// Whether a body enters a `within` of a limit: in a program where one
/// does, a `spawn` may wait for a place (11.17).
fn enters_a_limit(body: &Body) -> bool {
    body.blocks.iter().flat_map(|b| &b.stmts).any(|s| {
        matches!(s, Statement::Assign(_, rvalue, _)
            if matches!(**rvalue, Rvalue::Call(hir::Callee::Std(hir::StdFn::LimitEnter), _)))
    })
}

/// Where a `spawn` that may wait for a place goes on to its join without
/// asking first. A cancellation, a deadline or an alarm that ends that wait
/// leaves no join, so the code after it, as the lowering writes it, tests
/// whether there is one before anything reads it, and where there is none
/// reads nothing of it, and asks whether the task unwinds, in a program
/// that does, before it returns as a cancelled task does. A detached task
/// takes no place, and a cleanup starts no task that waits.
pub(crate) fn spawn_unchecked(body: &Body, unwinds: bool) -> Option<String> {
    let ways = cleanups(body);
    for (index, data) in body.blocks.iter().enumerate() {
        let Some(mut way) = ways[index] else { continue };
        for (at, statement) in data.stmts.iter().enumerate() {
            if let (Way::Normal(_), Statement::Assign(place, rvalue, _)) = (way, statement)
                && matches!(**rvalue, Rvalue::Spawn(_, _, false))
                && let Some(problem) = unasked(body, index, at + 1, place.local, unwinds)
            {
                return Some(format!(
                    "starts a task in b{index} at its statement {at}, whose wait for a place may leave no join, \
                     and {problem}"
                ));
            }
            way = way.after(statement);
        }
    }
    None
}

/// What the code after a `spawn` does before it tested its join, from
/// statement `from` of `block` on: reads it, goes another way than on to
/// the test, or goes on whatever the test said; then what it does where
/// the test found none (`refused`).
fn unasked(body: &Body, mut block: usize, mut from: usize, join: Local, unwinds: bool) -> Option<String> {
    let mut seen = vec![false; body.blocks.len()];
    let refused = loop {
        if std::mem::replace(&mut seen[block], true) {
            return Some(format!("comes back to b{block} without asking whether it started the task"));
        }
        let data = &body.blocks[block];
        let mut tested = None;
        for (at, statement) in data.stmts.iter().enumerate().skip(from) {
            if let Statement::Assign(answer, rvalue, _) = statement
                && matches!(&**rvalue, Rvalue::Started(Operand::Copy(read)) if *read == Place::local(join))
            {
                tested = Some((at, answer));
                break;
            }
            let (mut used, mut defined) = (Vec::new(), Vec::new());
            statement_locals(statement, &mut used, &mut defined);
            if used.contains(&join) || defined.contains(&join) {
                return Some(format!(
                    "uses its join in b{block} at its statement {at} before asking whether it started the task"
                ));
            }
        }
        match (tested, &data.terminator) {
            (Some((at, answer)), Terminator::Branch(Operand::Copy(condition), _, refused))
                if at + 1 == data.stmts.len() && condition == answer =>
            {
                break refused.0 as usize;
            }
            (Some((at, _)), _) => {
                return Some(format!(
                    "asks in b{block} at its statement {at} whether it started the task, and goes on whatever the \
                     answer"
                ));
            }
            (None, Terminator::Goto(to)) => block = to.0 as usize,
            (None, _) => return Some(format!("leaves b{block} without asking whether it started the task")),
        }
        from = 0;
    };
    refused_unchecked(body, refused, join, unwinds)
}

/// What the code does from `refused`, where a `spawn` gave no join: returns
/// as a cancelled task does before it asked whether the task unwinds, in a
/// program that does, or reads the join before a spawn gives it again.
fn refused_unchecked(body: &Body, refused: usize, join: Local, unwinds: bool) -> Option<String> {
    if unwinds && let Some(problem) = returns_unasked(body, refused) {
        return Some(problem);
    }
    let mut seen = vec![false; body.blocks.len()];
    let mut pending = vec![refused];
    while let Some(block) = pending.pop() {
        if std::mem::replace(&mut seen[block], true) {
            continue;
        }
        let data = &body.blocks[block];
        let mut given = false;
        for (at, statement) in data.stmts.iter().enumerate() {
            let (mut used, mut defined) = (Vec::new(), Vec::new());
            statement_locals(statement, &mut used, &mut defined);
            if used.contains(&join) {
                return Some(format!("uses its join in b{block} at its statement {at}, on a way where it gave none"));
            }
            given = defined.contains(&join);
            if given {
                break;
            }
        }
        if given {
            continue;
        }
        let mut used = Vec::new();
        terminator_uses(&data.terminator, &mut used);
        if used.contains(&join) {
            return Some(format!("uses its join as b{block} ends, on a way where it gave none"));
        }
        pending.extend(successors(&data.terminator));
    }
    None
}

/// Where the way from `refused`, where a `spawn` gave no join, returns as a
/// cancelled task does, or leaves, before it asks whether the task unwinds.
fn returns_unasked(body: &Body, refused: usize) -> Option<String> {
    let returns = |s: &Statement| {
        matches!(s, Statement::Assign(_, r, _)
            if matches!(**r, Rvalue::Call(hir::Callee::Std(hir::StdFn::CancelReturn), _)))
    };
    let mut seen = vec![false; body.blocks.len()];
    let mut block = refused;
    loop {
        if std::mem::replace(&mut seen[block], true) {
            return Some(format!("comes back to b{block}, where it gave no join, without asking whether it unwinds"));
        }
        let data = &body.blocks[block];
        // The block that asks may hold code before its question too.
        let asks = unwinding_check(data).is_some();
        let before = &data.stmts[..data.stmts.len() - usize::from(asks)];
        if let Some(at) = before.iter().position(returns) {
            return Some(format!(
                "returns in b{block} at its statement {at}, where it gave no join, as a cancelled task does, \
                 not first asking whether it unwinds"
            ));
        }
        if asks {
            return None;
        }
        let Terminator::Goto(to) = data.terminator else {
            return Some(format!("leaves b{block}, where it gave no join, without asking whether it unwinds"));
        };
        block = to.0 as usize;
    }
}

/// A statement of `RETHROWS`'s, in words.
fn described(body: &Body, types: &Types, statement: &Statement) -> String {
    let of = |place: &Place| {
        format!("`{}`, a `{}`", crate::mir_text::place_text(place), types.display(body.place_ty(types, place)))
    };
    match statement {
        Statement::Release(place) => format!("the release of {}", of(place)),
        Statement::Assign(_, rvalue, _) => match &**rvalue {
            Rvalue::Mutate(mutation, place, ..) => format!("`{mutation:?}` of {}", of(place)),
            Rvalue::Call(hir::Callee::Std(function), _) => format!("a call of `{function:?}`"),
            Rvalue::TaskOp(op, ..) => format!("the operation `{op:?}`"),
            Rvalue::Select(..) => "a `select`".to_string(),
            _ => "a statement".to_string(),
        },
        _ => "a statement".to_string(),
    }
}

/// Where a statement runs: in the code that goes on, inside so many
/// `defer`s that run at the end of their scope, or in the cleanups of an
/// unwinding, a cancellation, or a live build's statement that starts
/// again, inside so many `recover`s and `within`s entered there: the
/// catch of one of them goes on in the cleanup, as a `defer` inlined
/// there that gives itself time with `within` does.
#[derive(Clone, Copy, PartialEq)]
enum Way {
    Normal(u32),
    Cleanup(u32),
}

impl Way {
    fn after(self, statement: &Statement) -> Way {
        use crate::hir::{Callee, StdFn};
        let Statement::Assign(_, rvalue, _) = statement else {
            return match (self, statement) {
                (Way::Normal(deep), Statement::DeferPop) => Way::Normal(deep + 1),
                (way, _) => way,
            };
        };
        let Rvalue::Call(Callee::Std(function), _) = &**rvalue else { return self };
        match (self, function) {
            (Way::Normal(_), StdFn::UnwindHold) => Way::Cleanup(0),
            (Way::Cleanup(inside), StdFn::RecoverEnter | StdFn::WithinEnter) => Way::Cleanup(inside + 1),
            (Way::Cleanup(inside), StdFn::RecoverEnd | StdFn::RecoverLeave | StdFn::WithinLeave) => {
                Way::Cleanup(inside.saturating_sub(1))
            }
            (Way::Cleanup(0) | Way::Normal(_), StdFn::RecoverCatch | StdFn::WithinCatch) => Way::Normal(0),
            (Way::Cleanup(inside), StdFn::RecoverCatch | StdFn::WithinCatch) => Way::Cleanup(inside - 1),
            (Way::Normal(deep), StdFn::DeferEnd) => Way::Normal(deep.saturating_sub(1)),
            (way, _) => way,
        }
    }

    /// Where two ways meet: code that goes on on one of them must ask.
    fn meet(self, other: Way) -> Way {
        match (self, other) {
            (Way::Normal(a), Way::Normal(b)) => Way::Normal(a.min(b)),
            (Way::Normal(a), Way::Cleanup(_)) | (Way::Cleanup(_), Way::Normal(a)) => Way::Normal(a),
            (Way::Cleanup(a), Way::Cleanup(b)) => Way::Cleanup(a.min(b)),
        }
    }
}

/// Where each block starts, by `Way`; none for a block no way reaches. The
/// way a check takes when it finds a panic, or a cancellation, the way a
/// spawn takes when it gave no join, the way a `recover`'s end takes when a
/// task of it panicked, and the way a cancel takes from its catch, are
/// cleanups, up to the `recover` or `within` that stops it.
fn cleanups(body: &Body) -> Vec<Option<Way>> {
    let count = body.blocks.len();
    let mut entry: Vec<Option<Way>> = vec![None; count];
    if count == 0 {
        return entry;
    }
    let assigned = |by: fn(&Rvalue) -> bool| -> Vec<Local> {
        body.blocks
            .iter()
            .flat_map(|b| &b.stmts)
            .filter_map(|s| match s {
                Statement::Assign(place, rvalue, _) if by(rvalue) => Some(place.local),
                _ => None,
            })
            .collect()
    };
    let cancelled = assigned(|rvalue| matches!(rvalue, Rvalue::Cancelled(_)));
    // A spawn that gave no join goes the way a cancellation does.
    let started = assigned(|rvalue| matches!(rvalue, Rvalue::Started(_)));
    // A live build's statement that starts again lets go of what its frame
    // holds first, as a cleanup, and its new code asks.
    let restarts = assigned(|rvalue| matches!(rvalue, Rvalue::Restart(_)));
    entry[0] = Some(Way::Normal(0));
    let mut pending = vec![0usize];
    while let Some(block) = pending.pop() {
        let data = &body.blocks[block];
        let way = data.stmts.iter().fold(entry[block].expect("a block reached"), |way, s| way.after(s));
        // The way to the cleanups of an unwinding or a cancellation.
        let unwound = unwinding_check(data).map(|(unwind, _)| unwind).or_else(|| {
            let Terminator::Branch(Operand::Copy(condition), unwind, _) = &data.terminator else { return None };
            let Some(Statement::Assign(tested, rvalue, _)) = data.stmts.last() else { return None };
            let asks = match &**rvalue {
                Rvalue::Binary(crate::ast::BinOp::Eq, Operand::Copy(read), Operand::Const(constant)) => {
                    read.path.is_empty()
                        && (cancelled.contains(&read.local)
                            || restarts.contains(&read.local) && matches!(constant, Const::Int(1, _)))
                }
                Rvalue::Call(
                    crate::hir::Callee::Std(crate::hir::StdFn::RecoverEnd | crate::hir::StdFn::RecoverUnread),
                    _,
                ) => true,
                _ => false,
            };
            (asks && tested == condition).then_some(*unwind)
        });
        let unwound = unwound.or_else(|| match &data.terminator {
            Terminator::Branch(Operand::Copy(tested), _, refused)
                if tested.path.is_empty() && started.contains(&tested.local) =>
            {
                Some(*refused)
            }
            _ => None,
        });
        // A `recover` whose end finds a panic is left by its catch, on that way.
        let caught = matches!(data.stmts.last(), Some(Statement::Assign(_, rvalue, _))
            if matches!(&**rvalue, Rvalue::Call(crate::hir::Callee::Std(crate::hir::StdFn::RecoverEnd), _)));
        for to in successors(&data.terminator) {
            let given = match unwound {
                Some(unwind) if unwind.0 as usize == to => match way {
                    Way::Normal(_) => Way::Cleanup(0),
                    Way::Cleanup(inside) if caught => Way::Cleanup(inside + 1),
                    cleanup => cleanup,
                },
                _ => way,
            };
            let met = entry[to].map_or(given, |old| old.meet(given));
            if entry[to] != Some(met) {
                entry[to] = Some(met);
                pending.push(to);
            }
        }
    }
    entry
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Span;

    /// A program's MIR passes, and fails once the assignment of a local
    /// read later is taken out.
    #[test]
    fn finds_a_read_no_path_assigns() {
        let dir = std::env::temp_dir().join(format!("tondo-verify-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("main.to");
        let source = "fn twice(n: Int): Int {\n    n * 2\n}\n\nfn main() {\n    let total = twice(21)\n    \
            if total > 40 {\n        panic(\"{total}\")\n    }\n}\n";
        std::fs::write(&path, source).unwrap();
        let analysis = crate::driver::analyze(&path).unwrap();
        let program = analysis.program.as_ref().unwrap();
        let mut bodies = crate::lower::lower(program, false, false, None);
        let main = bodies.iter_mut().find(|body| body.name == "main").unwrap();
        assert_eq!(unassigned(main, &program.types), None);
        let block = main.blocks.iter_mut().find(|block| {
            block.stmts.iter().any(
                |s| matches!(s, Statement::Assign(p, r, _) if p.path.is_empty() && matches!(**r, Rvalue::Call(..))),
            )
        });
        let block = block.unwrap();
        block.stmts.retain(
            |s| !matches!(s, Statement::Assign(p, r, _) if p.path.is_empty() && matches!(**r, Rvalue::Call(..))),
        );
        let found = unassigned(main, &program.types).expect("the read of what the call gave");
        assert!(found.contains("before every path to it assigns it"), "{found}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A value's parts are of the types of its fields, or an address or a
    /// handle that changed its type alone; a part of another type, or one
    /// too few, is refused.
    #[test]
    fn a_part_of_another_type_than_its_field_is_refused() {
        let dir = std::env::temp_dir().join(format!("tondo-verify-parts-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("main.to");
        let source = "import std.ffi\nimport std.fs\nimport std.io\n\n\
            type Name = String\n\ntype Pair = { name: Name, count: Int }\n\n\
            type Words = { any: Pointer[ffi.Void], cast: Pointer[Int], made: Pointer[Byte], number: UInt }\n\n\
            type Input = { from: io.Reader }\n\n\
            fn pair(name: String): Pair {\n    Pair { name: Name(name), count: 1 }\n}\n\n\
            fn words(at: Pointer[Int], any: Pointer[ffi.Void], number: UInt): Words {\n    unsafe {\n        \
            Words { any: at, cast: any.cast[Int](), made: number.toPointer[Byte](), number: at.address() }\n    }\n}\n\n\
            fn input(file: fs.File): Input {\n    Input { from: file.reader() }\n}\n\n\
            fn done(): !String {}\n\n\
            fn main() {\n    _ = pair(\"a\")\n    _ = done()\n    let at = ffi.context(1)\n    \
            unsafe {\n        _ = words(at.cast[Int](), at, 8)\n        ffi.freeContext[Int](at)\n    }\n    \
            match fs.open(\"none\", fs.OpenMode.Read) {\n        ok(file) => _ = input(file)\n        err(_) => {}\n    }\n}\n";
        std::fs::write(&path, source).unwrap();
        let analysis = crate::driver::analyze(&path).unwrap();
        let program = analysis.program.as_ref().unwrap_or_else(|| panic!("the program compiles"));
        let bodies = crate::lower::lower(program, false, false, None);
        for body in &bodies {
            assert_eq!(mistyped(body, &program.types), None, "{}", body.name);
        }
        // The parts of the value `name` makes, changed, and what is said.
        let changed = |name: &str, change: &dyn Fn(&mut Vec<Operand>)| {
            let mut body = bodies.iter().find(|body| body.name == name).unwrap().clone();
            let parts = body.blocks.iter_mut().flat_map(|block| &mut block.stmts).find_map(|s| match s {
                Statement::Assign(_, value, _) => match &mut **value {
                    Rvalue::Aggregate(parts) | Rvalue::Variant(_, parts) => Some(parts),
                    _ => None,
                },
                _ => None,
            });
            change(parts.expect("a value made of parts"));
            mistyped(&body, &program.types).unwrap_or_else(|| panic!("{name}: nothing found"))
        };
        let expect = |found: String, words: &str| assert!(found.contains(words), "{words}: {found}");
        expect(changed("pair", &|parts| parts.swap(0, 1)), "of (Int, String), whose fields are (Name, Int)");
        expect(changed("pair", &|parts| parts.truncate(1)), "of (String), whose fields are (Name, Int)");
        expect(changed("done", &|parts| parts[0] = Operand::Const(Const::Bool(true))), "of (Bool), whose fields are");
        // An address is no other number.
        expect(changed("words", &|parts| parts[3] = Operand::Const(Const::Int(1, Ty::INT))), "Int), whose fields are");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The MIR of a function that takes an array, `p`, and is given a flag,
    /// with `blocks(p, flag, other)` for its code, `other` a local of the
    /// array's type.
    fn taking(blocks: impl FnOnce(Local, Local, Local) -> Vec<BlockData>) -> Body {
        static LOWERED: std::sync::OnceLock<Body> = std::sync::OnceLock::new();
        let lowered = LOWERED.get_or_init(|| {
            let dir = std::env::temp_dir().join(format!("tondo-verify-taking-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("main.to");
            let source = "fn given(values: Array[Int], flag: Bool): Int {\n    if flag { values.length() } else { 0 }\n}\n\n\
                fn main() {\n    let _ = given([1], true)\n}\n";
            std::fs::write(&path, source).unwrap();
            let analysis = crate::driver::analyze(&path).unwrap();
            let bodies = crate::lower::lower(analysis.program.as_ref().unwrap(), false, false, None);
            let _ = std::fs::remove_dir_all(&dir);
            bodies.into_iter().find(|body| body.name.ends_with("given")).unwrap()
        });
        let mut body = lowered.clone();
        let (p, flag) = (body.params[0], body.params[1]);
        let other = Local(body.locals.len() as u32);
        body.locals.push(body.locals[p.0 as usize]);
        body.takes = vec![true, false];
        body.blocks = blocks(p, flag, other);
        body
    }

    #[test]
    fn a_parameter_is_released_outside_the_recover_it_was_passed_into() {
        use crate::hir::{Callee, StdFn};
        let mut body = taking(|p, _, temp| {
            let marker = |op| {
                Statement::Assign(Place::local(temp), Box::new(Rvalue::Call(Callee::Std(op), vec![])), Span::default())
            };
            vec![block(
                vec![marker(StdFn::RecoverEnter), marker(StdFn::RecoverLeave), Statement::Release(Place::local(p))],
                back(),
            )]
        });
        assert_eq!(taken_once(&body), None);
        body.blocks[0].stmts.swap(1, 2);
        let problem = taken_once(&body).expect("a release inside the recover");
        assert!(problem.contains("wrong cleanup scope"), "{problem}");
    }

    /// Inside a `recover`, a live frame that moves to new code comes back with
    /// none, as it does where it moves outside one.
    #[test]
    fn a_frame_that_moved_to_new_code_left_its_recovers_there() {
        use crate::hir::{Callee, FnId, StdFn};
        let ways = |moves: bool| {
            let body = taking(|p, temp, given| {
                let set = |value| Statement::Assign(Place::local(temp), Box::new(value), Span::default());
                let enter = set(Rvalue::Call(Callee::Std(StdFn::RecoverEnter), vec![]));
                let hand = || {
                    let state = Operand::Const(Const::Int(1, Ty::INT));
                    let call = match moves {
                        true => Rvalue::CallOsr(FnId(0), vec![Operand::local(given)], state),
                        false => Rvalue::Use(state),
                    };
                    let give = Rvalue::Use(Operand::local(p));
                    let give = Statement::Assign(Place::local(given), Box::new(give), Span::default());
                    vec![give, Statement::Clear(p), set(call)]
                };
                let inside = std::iter::once(enter).chain(hand()).collect();
                vec![
                    block(Vec::new(), Terminator::Branch(Operand::local(temp), BlockId(1), BlockId(2))),
                    block(inside, Terminator::Goto(BlockId(3))),
                    block(hand(), Terminator::Goto(BlockId(3))),
                    block(Vec::new(), back()),
                ]
            });
            taken_once(&body)
        };
        assert_eq!(ways(true), None);
        let problem = ways(false).expect("one way still inside the recover");
        assert!(problem.contains("different handlers"), "{problem}");
    }

    /// `let x = values[i]` moved out, then `values[j]` read; `i` is written
    /// between them when `next`.
    fn element_moved(same: bool, next: bool) -> Option<String> {
        let mut body = taking(|_, _, _| Vec::new());
        let values = body.params[0];
        let mut local = |ty| {
            body.locals.push(ty);
            Local(body.locals.len() as u32 - 1)
        };
        let (i, j, x, y) = (local(Ty::INT), local(Ty::INT), local(Ty::INT), local(Ty::INT));
        let copy = |to, place| {
            Statement::Assign(Place::local(to), Box::new(Rvalue::Use(Operand::Copy(place))), Span::default())
        };
        let element = Place::local(values).in_bounds(i);
        let mut stmts = vec![copy(x, element.clone()), Statement::Moved(element)];
        if next {
            stmts.push(Statement::Assign(
                Place::local(i),
                Box::new(Rvalue::Increment(Operand::local(i))),
                Span::default(),
            ));
        }
        let read = Place::local(values).in_bounds(if same { i } else { j });
        let sum = Rvalue::Binary(crate::ast::BinOp::Add, Operand::Copy(read), Operand::local(x));
        stmts.push(Statement::Assign(Place::local(y), Box::new(sum), Span::default()));
        body.blocks = vec![block(stmts, back())];
        moved_read(&body)
    }

    #[test]
    fn an_element_moved_out_is_not_read_until_its_index_goes_on() {
        assert!(element_moved(true, false).is_some());
        assert_eq!(element_moved(true, true), None);
        assert_eq!(element_moved(false, false), None);
    }

    /// `moved r.0.0`, then `old = r.0`, and `r` written whole, or not; then
    /// the part of `old` that the move zeroed is retained, or `old` released.
    fn part_replaced(written: bool, read: bool) -> Option<String> {
        let mut body = taking(|_, _, _| Vec::new());
        let r = body.params[0];
        let mut local = |ty| {
            body.locals.push(ty);
            Local(body.locals.len() as u32 - 1)
        };
        let (old, new) = (local(Ty::INT), local(Ty::INT));
        let copy = |to, place| {
            Statement::Assign(Place::local(to), Box::new(Rvalue::Use(Operand::Copy(place))), Span::default())
        };
        let field = |local| Place { local, path: vec![Proj::Field(0)] };
        let moved = Place { local: r, path: vec![Proj::Field(0), Proj::Field(0)] };
        let mut stmts = vec![Statement::Moved(moved), copy(old, field(r))];
        if written {
            stmts.push(copy(r, Place::local(new)));
        }
        stmts.push(if read { Statement::Retain(field(old)) } else { Statement::Release(Place::local(old)) });
        stmts.push(Statement::Release(Place::local(r)));
        body.blocks = vec![block(stmts, back())];
        moved_read(&body)
    }

    #[test]
    fn a_part_copied_before_it_is_replaced_takes_the_zero_along() {
        assert_eq!(part_replaced(true, false), None);
        assert!(part_replaced(true, true).is_some());
        assert!(part_replaced(false, false).is_some());
    }

    /// `r.0.0` moved out; one way takes `r.0` into a local and replaces `r`, the
    /// other the part that is zero; and `old.1`, of which only the second
    /// zeroed anything, is read where they join.
    fn joined(part_first: bool) -> Option<String> {
        let mut body = taking(|_, _, _| Vec::new());
        let r = body.params[0];
        let mut local = |ty| {
            body.locals.push(ty);
            Local(body.locals.len() as u32 - 1)
        };
        let (old, new, way) = (local(Ty::INT), local(Ty::INT), local(Ty::BOOL));
        let part = |local, path: &[u32]| path.iter().fold(Place::local(local), |place, &at| place.field(at));
        let copy = |to, place| {
            Statement::Assign(Place::local(to), Box::new(Rvalue::Use(Operand::Copy(place))), Span::default())
        };
        let replaces = |path| vec![copy(old, part(r, path)), copy(r, Place::local(new))];
        let mut ways = vec![replaces(&[0]), replaces(&[0, 0])];
        if part_first {
            ways.reverse();
        }
        let mut blocks = vec![block(vec![Statement::Moved(part(r, &[0, 0]))], branch(way, 1, 2))];
        blocks.extend(ways.into_iter().map(|stmts| block(stmts, goto(3))));
        blocks.push(block(vec![Statement::Retain(part(old, &[1])), Statement::Release(Place::local(old))], back()));
        body.blocks = blocks;
        moved_read(&body)
    }

    #[test]
    fn each_way_that_joins_is_followed_with_the_part_it_zeroed() {
        assert!(joined(false).is_some());
        assert!(joined(true).is_some());
    }

    /// `values[first..]` moved out by a cursor, then `values[at]` read, or
    /// all of `values` where `at` is `None`.
    fn rest_moved(first: i128, at: Option<i128>) -> Option<String> {
        let mut body = taking(|_, _, _| Vec::new());
        let values = body.params[0];
        let mut local = |ty| {
            body.locals.push(ty);
            Local(body.locals.len() as u32 - 1)
        };
        let (cursor, index, x, flag) = (local(Ty::INT), local(Ty::INT), local(Ty::INT), local(Ty::BOOL));
        let set = |to, value| Statement::Assign(Place::local(to), Box::new(value), Span::default());
        let int = |value| Rvalue::Use(Operand::Const(Const::Int(value, Ty::INT)));
        let read = match at {
            Some(_) => Rvalue::Use(Operand::Copy(Place::local(values).in_bounds(index))),
            None => Rvalue::Slice(Operand::local(values), [None, None, None], Span::default()),
        };
        body.blocks = vec![
            block(vec![set(cursor, int(first)), set(flag, Rvalue::Use(Operand::Const(Const::Bool(true))))], goto(1)),
            block(Vec::new(), branch(flag, 2, 3)),
            block(
                vec![
                    Statement::Moved(Place::local(values).in_bounds(cursor)),
                    set(cursor, Rvalue::Increment(Operand::local(cursor))),
                ],
                goto(1),
            ),
            block(vec![set(index, int(at.unwrap_or(0))), set(x, read)], back()),
        ];
        moved_read(&body)
    }

    #[test]
    fn what_a_cursor_moved_out_is_not_read_by_its_place() {
        assert_eq!(rest_moved(1, Some(0)), None);
        assert!(rest_moved(1, Some(1)).is_some());
        assert!(rest_moved(1, Some(2)).is_some());
        assert!(rest_moved(1, None).is_some());
    }

    fn block(stmts: Vec<Statement>, terminator: Terminator) -> BlockData {
        BlockData { stmts, terminator }
    }

    fn goto(to: u32) -> Terminator {
        Terminator::Goto(BlockId(to))
    }

    fn branch(flag: Local, then: u32, otherwise: u32) -> Terminator {
        Terminator::Branch(Operand::local(flag), BlockId(then), BlockId(otherwise))
    }

    fn back() -> Terminator {
        Terminator::Return(Operand::Const(Const::Unit))
    }

    fn read(target: Local, source: Local) -> Statement {
        Statement::Assign(Place::local(target), Box::new(Rvalue::Use(Operand::local(source))), Default::default())
    }

    fn sites() -> (SourceMap, Span, Span) {
        let mut sources = SourceMap::default();
        sources.add(std::path::Path::new("caller.to"), "caller".into());
        sources.add(std::path::Path::new("callee.to"), "callee".into());
        (sources, Span::new(1, 2), Span::new(8, 9))
    }

    #[test]
    fn checks_statement_and_index_sites_against_their_scope() {
        let (sources, caller, callee) = sites();
        let mut body =
            taking(|p, _, other| vec![block(vec![read(other, p)], Terminator::Return(Operand::local(other)))]);
        let (xs, i) = (body.params[0], body.params[1]);
        let element = Local(body.locals.len() as u32 - 1);
        body.locals[i.0 as usize] = Ty::INT;
        body.locals[element.0 as usize] = Ty::INT;
        body.span = caller;
        body.scopes = vec![None];
        body.inlined = vec![Inlined { name: "inner".into(), span: callee, call: caller, parent: None }];
        let statement = |at, index| {
            let from = Place::local(xs).index(i, index);
            Statement::Assign(Place::local(element), Box::new(Rvalue::Use(Operand::Copy(from))), at)
        };
        for (scope, good, wrong) in [(None, caller, callee), (Some(0), callee, caller)] {
            body.scopes[0] = scope;
            for (at, index) in [(good, good), (Span::default(), good), (good, Span::default())] {
                body.blocks[0].stmts[0] = statement(at, index);
                assert_eq!(misplaced(&body, &sources), None);
            }
            for (at, index) in [(wrong, good), (good, wrong)] {
                body.blocks[0].stmts[0] = statement(at, index);
                let error = misplaced(&body, &sources).expect("a site from the other file");
                assert!(error.contains("caller.to") && error.contains("callee.to"), "{error}");
            }
        }
        body.inlined[0].span = Span::default();
        body.blocks[0].stmts[0] = statement(Span::default(), caller);
        assert!(misplaced(&body, &sources).unwrap().contains("no source"));
    }

    #[test]
    fn range_fusion_keeps_the_scope_of_a_length_read() {
        use crate::ast::BinOp;
        let (sources, caller, callee) = sites();
        let mut types = Types::default();
        let array = types.intern(crate::types::TyKind::Array(Ty::INT));
        let mut body = taking(|_, _, _| Vec::new());
        let [xs, i, negative, length, past, element] = [0, 1, 2, 3, 4, 5].map(Local);
        body.locals = vec![array, Ty::INT, Ty::BOOL, Ty::INT, Ty::BOOL, Ty::INT];
        body.params = vec![xs, i];
        body.span = caller;
        body.inlined = vec![Inlined { name: "inner".into(), span: callee, call: caller, parent: None }];
        let assign = |local, value, span| Statement::Assign(Place::local(local), Box::new(value), span);
        for (scope, at) in [(None, caller), (Some(0), callee)] {
            body.scopes = vec![None, scope, None, scope];
            let zero = Operand::Const(Const::Int(0, Ty::INT));
            let lower = Rvalue::Binary(BinOp::Lt, Operand::local(i), zero.clone());
            let upper = Rvalue::Binary(BinOp::Ge, Operand::local(i), Operand::local(length));
            let get = Rvalue::Use(Operand::Copy(Place::local(xs).index(i, at)));
            body.blocks = vec![
                block(vec![assign(negative, lower, caller)], branch(negative, 2, 1)),
                block(
                    vec![assign(length, Rvalue::Length(Operand::local(xs)), at), assign(past, upper, at)],
                    branch(past, 2, 3),
                ),
                block(Vec::new(), Terminator::Return(zero)),
                block(vec![assign(element, get, at)], Terminator::Return(Operand::local(element))),
            ];
            assert_eq!(misplaced(&body, &sources), None);
            crate::prove::prove(std::slice::from_mut(&mut body), &types);
            assert_eq!(misplaced(&body, &sources), None);
            let fused = body.blocks[0].stmts.iter().any(
                |stmt| matches!(stmt, Statement::Assign(_, rv, _) if matches!(**rv, Rvalue::Exact(BinOp::Ge, ..))),
            );
            assert_eq!(fused, scope.is_none());
        }
    }

    /// Two ways into a block, one that moved the parameter and one that
    /// holds it, then `after`, and the function returns.
    fn joined_after(after: impl FnOnce(Local, Local) -> Vec<Statement>) -> Option<String> {
        taken_once(&taking(|p, flag, other| {
            vec![
                block(vec![], branch(flag, 1, 2)),
                block(vec![read(other, p), Statement::Moved(Place::local(p))], goto(3)),
                block(vec![], goto(3)),
                block(after(p, other), back()),
            ]
        }))
    }

    /// Past a join of a way that moved the parameter and one that holds
    /// it, a release lets it go, as the move zeroed it on the one way; a
    /// read, or a return without the release, is wrong on one of them.
    #[test]
    fn a_join_of_a_moved_way_and_a_held_one_takes_one_release() {
        assert_eq!(joined_after(|p, _| vec![Statement::Release(Place::local(p))]), None);
        let read = joined_after(|p, other| vec![read(other, p), Statement::Release(Place::local(p))]);
        assert!(read.as_ref().is_some_and(|found| found.contains("where one way moved it")), "{read:?}");
        let kept = joined_after(|_, _| vec![]);
        assert!(kept.as_ref().is_some_and(|found| found.contains("still holding")), "{kept:?}");
        let twice = joined_after(|p, _| vec![Statement::Release(Place::local(p)), Statement::Release(Place::local(p))]);
        assert!(twice.as_ref().is_some_and(|found| found.contains("twice")), "{twice:?}");
    }

    /// A way that released the parameter joined with one that holds it,
    /// or with a join that may, leaks it or releases it twice, whatever
    /// follows, which is why the join is the error (here it ends nowhere,
    /// so that nothing after it is); joined with one that moved it, it is
    /// released.
    #[test]
    fn a_released_way_joins_only_one_that_holds_nothing() {
        let release = |p: Local| Statement::Release(Place::local(p));
        let held = taken_once(&taking(|p, flag, _| {
            vec![
                block(vec![], branch(flag, 1, 2)),
                block(vec![release(p)], goto(3)),
                block(vec![], goto(3)),
                block(vec![], Terminator::Unreachable),
            ]
        }));
        assert!(held.as_ref().is_some_and(|found| found.contains("having released")), "{held:?}");
        let either = taken_once(&taking(|p, flag, _| {
            vec![
                block(vec![], branch(flag, 1, 2)),
                block(vec![Statement::Moved(Place::local(p))], goto(3)),
                block(vec![], goto(3)),
                block(vec![], branch(flag, 4, 5)),
                block(vec![release(p)], goto(6)),
                block(vec![], goto(6)),
                block(vec![], Terminator::Unreachable),
            ]
        }));
        assert!(either.as_ref().is_some_and(|found| found.contains("having released")), "{either:?}");
        let moved = |after: fn(Local) -> Vec<Statement>| {
            taken_once(&taking(|p, flag, _| {
                vec![
                    block(vec![], branch(flag, 1, 2)),
                    block(vec![release(p)], goto(3)),
                    block(vec![Statement::Moved(Place::local(p))], goto(3)),
                    block(after(p), back()),
                ]
            }))
        };
        assert_eq!(moved(|_| vec![]), None);
        let twice = moved(|p| vec![Statement::Release(Place::local(p))]);
        assert!(twice.as_ref().is_some_and(|found| found.contains("twice")), "{twice:?}");
    }

    /// A call of type `Never` of a function that a cancelled task leaves ends
    /// the code only where its caller leaves too (`left_without_a_way`).
    #[test]
    fn a_call_that_a_cancelled_task_leaves_needs_a_way_out() {
        use crate::hir::{Callee, FnId, StdFn};
        let call = |target, callee| {
            Statement::Assign(Place::local(target), Box::new(Rvalue::Call(callee, vec![])), Span::default())
        };
        let leaving = |to| call(to, Callee::Std(StdFn::CancelReturn));
        // The second body calls the first, and what follows is `after`.
        let calling = |leaves: bool, after: fn(Local) -> Vec<BlockData>| {
            let called =
                taking(|_, _, other| vec![block(leaves.then(|| leaving(other)).into_iter().collect(), back())]);
            let mut caller = taking(|_, flag, other| {
                let mut blocks = after(flag);
                blocks[0].stmts.insert(0, call(other, Callee::Fn(FnId(0))));
                blocks
            });
            *caller.locals.last_mut().unwrap() = Ty::NEVER;
            left_without_a_way(&[called, caller], &Types::default()).map(|(_, problem)| problem)
        };
        let ends: fn(Local) -> Vec<BlockData> = |_| vec![block(vec![], Terminator::Unreachable)];
        assert_eq!(calling(false, ends), None);
        let found = calling(true, ends);
        assert!(found.as_ref().is_some_and(|found| found.contains("comes back")), "{found:?}");
        let on = calling(true, |_| vec![block(vec![], goto(1)), block(vec![], Terminator::Unreachable)]);
        assert!(on.is_some());
        let asked = calling(true, |flag| {
            vec![block(vec![], branch(flag, 1, 2)), block(vec![], back()), block(vec![], Terminator::Unreachable)]
        });
        assert_eq!(asked, None);
    }

    /// A local read, or released again, after its release on a way that
    /// gives it no value between is refused (`released_read`).
    #[test]
    fn a_read_after_a_release_is_refused() {
        let release = |l: Local| Statement::Release(Place::local(l));
        let twice = released_read(&taking(|p, _, other| {
            vec![block(vec![read(other, p), release(other), release(other)], back())]
        }));
        assert!(twice.as_ref().is_some_and(|found| found.contains("after `release`")), "{twice:?}");
        let read_after = released_read(&taking(|p, _, other| {
            vec![block(vec![read(other, p), release(other), read(p, other)], back())]
        }));
        assert!(read_after.as_ref().is_some_and(|found| found.contains("after `release`")), "{read_after:?}");
    }

    /// What is wrong some blocks after a release or a move is found, through
    /// blocks that name nothing of it, round a loop and in a copy, though the
    /// walks leave out the ways with nothing `ahead`.
    #[test]
    fn a_read_far_from_a_release_or_a_move_is_refused() {
        let clear = Statement::Clear;
        let release = |l: Local| Statement::Release(Place::local(l));
        let reads = |l: Local| Statement::Retain(Place::local(l));
        let zeroes = |l: Local| Statement::Moved(Place::local(l));
        // From the first block to a loop's head, its body and what is after it.
        let far = |start: &dyn Fn(Local) -> Statement, inside: Vec<Statement>, after: Vec<Statement>| {
            taking(|p, flag, other| {
                vec![
                    block(vec![read(other, p), start(other)], goto(1)),
                    block(vec![], goto(2)),
                    block(vec![], branch(flag, 3, 4)),
                    block(inside, goto(1)),
                    block(after, back()),
                ]
            })
        };
        let (mut p, mut l) = (Local(0), Local(0));
        taking(|first, _, other| {
            (p, l) = (first, other);
            Vec::new()
        });
        let copy = Local(l.0 + 1);
        let after_release = [
            (vec![], vec![reads(l)], true),
            (vec![reads(l)], vec![], true),
            (vec![], vec![release(l)], true),
            // Given a value on the way round the loop alone.
            (vec![read(l, p)], vec![release(l)], true),
            (vec![read(l, p), release(l)], vec![], false),
            (vec![], vec![read(l, p), release(l)], false),
            (vec![zeroes(l)], vec![clear(l), release(l)], false),
        ];
        for (inside, after, refused) in after_release {
            let found = released_read(&far(&release, inside, after));
            assert_eq!(found.is_some(), refused, "{found:?}");
        }
        let after_move = [
            (vec![], vec![reads(l)], true),
            (vec![reads(l)], vec![], true),
            (vec![read(copy, l)], vec![reads(copy)], true),
            (vec![], vec![release(l)], false),
            (vec![release(l)], vec![clear(l)], false),
            (vec![], vec![read(l, p), reads(l)], false),
            (vec![read(copy, l)], vec![release(copy)], false),
        ];
        for (inside, after, refused) in after_move {
            let mut body = far(&zeroes, inside, after);
            body.locals.push(Ty::INT);
            let found = moved_read(&body);
            assert_eq!(found.is_some(), refused, "{found:?}");
        }
    }

    /// What the check learned, which must stay learned: a local no way to
    /// its release may have given a value holds zeros, as a failing
    /// `assert`'s message on the way that passes; a cleared local holds
    /// zeros again; and a frame that comes from the old code at a point
    /// brings what the function itself may have there, not every local.
    #[test]
    fn a_release_of_zeros_is_no_read() {
        let release = |l: Local| Statement::Release(Place::local(l));
        // The message is made only on the way that panics; the way that
        // passes releases it in a loop.
        let message = released_read(&taking(|p, flag, other| {
            vec![
                block(vec![], branch(flag, 1, 2)),
                block(vec![read(other, p)], Terminator::Unreachable),
                block(vec![release(other)], goto(0)),
            ]
        }));
        assert_eq!(message, None);
        let cleared = released_read(&taking(|p, _, other| {
            vec![block(vec![read(other, p), release(other), Statement::Clear(other), release(other)], back())]
        }));
        assert_eq!(cleared, None);
        // A frame from the old code at point 0, whose state names the local,
        // which the function never has at that point: no read. Had the
        // function the local there, the loop's second release is one.
        let loaded = |assigned_there: bool| {
            let mut body = taking(|p, flag, other| {
                let made = match assigned_there {
                    true => block(vec![read(other, p)], goto(1)),
                    false => block(vec![read(other, p)], Terminator::Unreachable),
                };
                vec![
                    block(vec![Statement::OsrLoad(0)], goto(1)),
                    block(vec![], branch(flag, 2, 3)),
                    made,
                    block(vec![release(other)], goto(1)),
                ]
            });
            let other = Local(body.locals.len() as u32 - 1);
            body.points = vec![Point {
                path: Vec::new(),
                span: Default::default(),
                begins: BlockId(1),
                continues: BlockId(1),
                state: vec![other],
                gone: Vec::new(),
                unread: Vec::new(),
                holed: Vec::new(),
                spent: Vec::new(),
                kind: "test",
                defers: 0,
                binds: Vec::new(),
                changes: false,
                reads: Vec::new(),
                loops: 0,
                waits: false,
                entry_of: None,
                runs: Vec::new(),
                given: Vec::new(),
                needs: Vec::new(),
            }];
            released_read(&body)
        };
        assert_eq!(loaded(false), None);
        let real = loaded(true);
        assert!(real.as_ref().is_some_and(|found| found.contains("after `release`")), "{real:?}");
    }

    /// A check that may deliver another task's panic, right after a call
    /// gave a counted value its unwinding does not release, is refused: the
    /// value would go with its count. The check of the task's own unwinding
    /// there, or an unwinding that releases the value, passes.
    #[test]
    fn a_delivering_check_with_a_value_in_hand_is_refused() {
        let dir = std::env::temp_dir().join(format!("tondo-verify-delivered-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("main.to");
        let source =
            "fn given(values: Array[Int]): Int {\n    values.length()\n}\n\nfn main() {\n    let _ = given([1])\n}\n";
        std::fs::write(&path, source).unwrap();
        let analysis = crate::driver::analyze(&path).unwrap();
        let program = analysis.program.as_ref().unwrap();
        let lowered = crate::lower::lower(program, false, false, None);
        let _ = std::fs::remove_dir_all(&dir);
        let given = lowered.into_iter().find(|body| body.name.ends_with("given")).unwrap();
        let std = |f: crate::hir::StdFn| Box::new(Rvalue::Call(crate::hir::Callee::Std(f), Vec::new()));
        // The check, then the unwinding's way from block 1, which `way`
        // gives the value made, a flag and a local to assign.
        let check = |own: bool, way: &dyn Fn(Local, Local, Local) -> Vec<BlockData>| {
            let mut body = given.clone();
            let p = body.params[0];
            let other = Local(body.locals.len() as u32);
            body.locals.push(body.locals[p.0 as usize]);
            let asked = Local(body.locals.len() as u32);
            body.locals.push(Ty::BOOL);
            let flag = Local(body.locals.len() as u32);
            body.locals.push(Ty::BOOL);
            let spare = Local(body.locals.len() as u32);
            body.locals.push(Ty::BOOL);
            let made = Statement::Assign(Place::local(other), std(crate::hir::StdFn::UnwindHold), Default::default());
            let check = Rvalue::Unwinding(if own { Hears::Own } else { Hears::All });
            body.blocks = vec![
                block(
                    vec![made, Statement::Assign(Place::local(asked), Box::new(check), Default::default())],
                    Terminator::Branch(Operand::local(asked), BlockId(1), BlockId(2)),
                ),
                block(vec![], goto(3)),
                block(vec![Statement::Release(Place::local(other))], back()),
            ];
            body.blocks.extend(way(other, flag, spare));
            delivered_in_hand(&body, &program.types)
        };
        let release = |local: Local| Statement::Release(Place::local(local));
        let refused = check(false, &|_, _, _| vec![block(vec![], back())]);
        assert!(refused.as_ref().is_some_and(|found| found.contains("in hand")), "{refused:?}");
        assert_eq!(check(true, &|_, _, _| vec![block(vec![], back())]), None);
        assert_eq!(check(false, &|other, _, _| vec![block(vec![release(other)], back())]), None);
        // A call inlined there resumes the panic into its caller's cleanup.
        let resumed = |other, _, spare| {
            let resume =
                Statement::Assign(Place::local(spare), std(crate::hir::StdFn::UnwindResume), Default::default());
            vec![block(vec![resume], goto(4)), block(vec![release(other)], back())]
        };
        assert_eq!(check(false, &resumed), None);
        // A `recover` that stops the panic ends its way; one that lets it
        // pass does not.
        let caught = |released_where_it_stops: bool| {
            move |other, flag, _| {
                let mine =
                    Statement::Assign(Place::local(flag), std(crate::hir::StdFn::RecoverCatch), Default::default());
                let (stops, passes) = if released_where_it_stops {
                    (vec![release(other)], vec![])
                } else {
                    (vec![], vec![release(other)])
                };
                vec![block(vec![mine], branch(flag, 4, 5)), block(stops, back()), block(passes, back())]
            }
        };
        let stopped = check(false, &caught(true));
        assert!(stopped.as_ref().is_some_and(|found| found.contains("in hand")), "{stopped:?}");
        assert_eq!(check(false, &caught(false)), None);
    }

    /// A loop's head is a join: held on the way in and moved on the way
    /// back, the loop's body may not read the parameter, but its way out
    /// releases it.
    #[test]
    fn a_loop_that_moves_its_parameter_joins_at_its_head() {
        let looped = |turn: fn(Local, Local) -> Vec<Statement>| {
            taken_once(&taking(|p, flag, other| {
                vec![
                    block(vec![], goto(1)),
                    block(vec![], branch(flag, 2, 3)),
                    block(turn(p, other), goto(1)),
                    block(vec![Statement::Release(Place::local(p))], back()),
                ]
            }))
        };
        assert_eq!(looped(|p, _| vec![Statement::Moved(Place::local(p))]), None);
        let read = looped(|p, other| vec![read(other, p), Statement::Moved(Place::local(p))]);
        assert!(read.as_ref().is_some_and(|found| found.contains("where one way moved it")), "{read:?}");
    }

    /// The MIR of a program whose `recover` lets go of a task's join, run
    /// on `main`, the block where that release is followed by the check, and
    /// the place released; the rule finds nothing until `run` changes it.
    fn released_join(run: impl FnOnce(&mut Body, usize, Place, &dyn Fn(&Body) -> Option<String>)) {
        // A directory for each test that runs it, as they run at once: in
        // one they wrote and took away the same file under each other.
        static MADE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let made = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("tondo-verify-rethrow-{}-{made}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("main.to");
        let source = "fn one(): Int {\n    1\n}\n\nfn main() {\n    let _ = recover {\n        let job = spawn one()\n        \
            let _ = job.wait()\n    }\n}\n";
        std::fs::write(&path, source).unwrap();
        let analysis = crate::driver::analyze(&path).unwrap();
        let program = analysis.program.as_ref().unwrap();
        let mut bodies = crate::lower::lower(program, false, false, None);
        let held = holders(&bodies, &program.types);
        let main = bodies.iter_mut().find(|body| body.name == "main").unwrap();
        let rule = |main: &Body| rethrown_unchecked(main, &program.types, held);
        assert_eq!(rule(main), None);
        let index = main.blocks.iter().position(|block| {
            let count = block.stmts.len();
            count >= 2 && unwinding_check(block).is_some() && matches!(block.stmts[count - 2], Statement::Release(_))
        });
        let index = index.expect("a release followed by the check");
        let count = main.blocks[index].stmts.len();
        let Statement::Release(released) = main.blocks[index].stmts[count - 2].clone() else { unreachable!() };
        run(main, index, released, &rule);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A local of the type of `place`'s, as another value or another part.
    fn another(body: &mut Body, place: &Place) -> Place {
        body.locals.push(body.locals[place.local.0 as usize]);
        Place::local(Local(body.locals.len() as u32 - 1))
    }

    /// In a program with a `recover`, the release of a task's handle is
    /// followed by the check for the unwinding, which the rule asks for once
    /// it is taken out. The releases of the other parts of the same value
    /// may come between, as `split` writes them; another statement may not.
    #[test]
    fn a_release_that_may_rethrow_is_checked() {
        released_join(|main, index, released, rule| {
            let refused = |main: &Body| {
                let found = rule(main);
                assert!(found.as_ref().is_some_and(|found| found.contains("tondo_rt_join_release")), "{found:?}");
            };
            let check = main.blocks[index].stmts.len() - 1;
            let part = another(main, &released);
            main.parts.push(vec![released.local, part.local]);
            main.blocks[index].stmts.insert(check, Statement::Release(part.clone()));
            assert_eq!(rule(main), None);
            main.blocks[index].stmts[check] = Statement::Retain(part);
            refused(main);
            main.blocks[index].stmts.remove(check);
            let block = &mut main.blocks[index];
            let (_, next) = unwinding_check(block).unwrap();
            block.stmts.pop();
            block.terminator = Terminator::Goto(next);
            refused(main);
        });
    }

    /// Two values let go one after the other before one check: the second
    /// is let go while the first one's panic waits, outside the cleanups,
    /// which the rule refuses, as it does a value let go between two parts.
    #[test]
    fn two_values_let_go_before_one_check_are_refused() {
        released_join(|main, index, released, rule| {
            let check = main.blocks[index].stmts.len() - 1;
            let other = another(main, &released);
            main.blocks[index].stmts.insert(check, Statement::Release(other.clone()));
            let found = rule(main);
            assert!(found.as_ref().is_some_and(|found| found.contains("tondo_rt_join_release")), "{found:?}");
            let part = another(main, &released);
            main.parts.push(vec![released.local, part.local]);
            main.blocks[index].stmts.insert(check + 1, Statement::Release(part));
            let found = rule(main);
            assert!(found.as_ref().is_some_and(|found| found.contains("tondo_rt_join_release")), "{found:?}");
        });
    }

    /// A spawn that may wait for a place tests its join before anything
    /// reads it, and goes on to it only when there is one; where there is
    /// none, it reads nothing of it, and asks whether the task unwinds, in
    /// a program that does, before it returns as a cancelled task does: the
    /// rule finds each of these taken out, in a live build too, which
    /// checks every spawn whether or not a limit is entered.
    #[test]
    fn a_spawn_that_may_wait_asks_before_its_join_is_used() {
        let dir = std::env::temp_dir().join(format!("tondo-verify-spawn-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Without and with a deadline, which makes the program unwind.
        let start = |within: &str, unwinds: bool| {
            let path = dir.join(format!("main{}.to", u8::from(unwinds)));
            let source = format!(
                "import std.tasks\nimport std.time\n\nfn work() {{}}\n\nfn start(limit: tasks.Limit) {{\n    \
                 _ = within {within} {{\n        let job = spawn work()\n        job.wait()\n    }}\n}}\n\n\
                 fn main() {{\n    start(tasks.limit(1))\n}}\n"
            );
            std::fs::write(&path, source).unwrap();
            let analysis = crate::driver::analyze(&path).unwrap();
            let program = analysis.program.as_ref().unwrap();
            let bodies = crate::lower::lower(program, false, false, None);
            assert_eq!(bodies.iter().any(asks_for_unwinding), unwinds);
            let start = bodies.into_iter().find(|body| body.name.ends_with("start")).unwrap();
            assert_eq!(spawn_unchecked(&start, unwinds), None);
            // The spawn's block and statement, its join, and where its
            // test goes when there is one and when there is none.
            let (index, at, join) = start
                .blocks
                .iter()
                .enumerate()
                .find_map(|(index, block)| {
                    block.stmts.iter().enumerate().find_map(|(at, s)| match s {
                        Statement::Assign(join, r, _) if matches!(**r, Rvalue::Spawn(_, _, false)) => {
                            Some((index, at, join.local))
                        }
                        _ => None,
                    })
                })
                .expect("the spawn");
            let Terminator::Branch(_, started, refused) = start.blocks[index].terminator else {
                panic!("the test of the join")
            };
            (start, index, at, join, started, refused.0 as usize)
        };
        let expect = |found: Option<String>, words: &str| {
            assert!(found.as_ref().is_some_and(|found| found.contains(words)), "{words}: {found:?}");
        };
        let (plain, index, at, join, started, refused) = start("limit", false);
        // The answer ignored: the way goes on to the join either way.
        let mut ignored = plain.clone();
        ignored.blocks[index].terminator = Terminator::Goto(started);
        expect(spawn_unchecked(&ignored, false), "goes on whatever the answer");
        // The join read before the test.
        let mut early = plain.clone();
        early.blocks[index].stmts.insert(at + 1, Statement::Retain(Place::local(join)));
        expect(spawn_unchecked(&early, false), "before asking whether it started the task");
        // The join read where there is none.
        let mut read = plain;
        read.blocks[refused].stmts.insert(0, Statement::Release(Place::local(join)));
        expect(spawn_unchecked(&read, false), "on a way where it gave none");
        // Where there is none, the check for an unwinding taken out.
        let (mut unasked, .., refused) = start("time.seconds(1), limit", true);
        let (_, next) = unwinding_check(&unasked.blocks[refused]).expect("the check for an unwinding");
        let mut returned = unasked.clone();
        unasked.blocks[refused].stmts.pop();
        unasked.blocks[refused].terminator = Terminator::Goto(next);
        expect(spawn_unchecked(&unasked, true), "not first asking whether it unwinds");
        // Or the return of a cancelled task put before it, in its block.
        let cancel_return = returned
            .blocks
            .iter()
            .flat_map(|block| &block.stmts)
            .find(|s| {
                matches!(s, Statement::Assign(_, r, _)
                    if matches!(**r, Rvalue::Call(hir::Callee::Std(hir::StdFn::CancelReturn), _)))
            })
            .expect("the return of a cancelled task")
            .clone();
        returned.blocks[refused].stmts.insert(0, cancel_return);
        expect(spawn_unchecked(&returned, true), "not first asking whether it unwinds");
        // A live build checks every spawn, as if a limit could be entered:
        // here none is.
        let path = dir.join("live.to");
        let source = "fn work() {}\n\nfn start() {\n    let job = spawn work()\n    job.wait()\n}\n\nfn main() {\n    start()\n}\n";
        std::fs::write(&path, source).unwrap();
        let analysis = crate::driver::analyze(&path).unwrap();
        let program = analysis.program.as_ref().unwrap();
        let mut bodies = crate::lower::lower(program, true, true, None);
        assert_eq!(problem(&bodies, &program.types, &analysis.sources, true).map(|(_, problem)| problem), None);
        let live = bodies.iter_mut().find(|body| body.name.ends_with("start")).unwrap();
        let index = live
            .blocks
            .iter()
            .position(|block| {
                block.stmts.iter().any(|s| matches!(s, Statement::Assign(_, r, _) if matches!(**r, Rvalue::Spawn(..))))
            })
            .expect("the spawn");
        let Terminator::Branch(_, started, _) = live.blocks[index].terminator else { panic!("the test of the join") };
        live.blocks[index].terminator = Terminator::Goto(started);
        expect(
            problem(&bodies, &program.types, &analysis.sources, true).map(|(_, problem)| problem),
            "goes on whatever the answer",
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
