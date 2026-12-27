//! Inlining of small functions into their callers, in the MIR of a build
//! that neither steps through code, counts it nor replaces it while it
//! runs.
//!
//! A call of a small function becomes the function's blocks: its parameters
//! are the caller's arguments, a loan the caller's place itself, and each
//! `return` assigns the result where the call did and goes on after it.
//! The MIR's ownership is explicit, so the copied code keeps it: a
//! parameter is borrowed, and the result is owned by where it goes.
//! Each block of inlined code knows the call it came from, so that a stack
//! trace still shows the inlined function's frame. A call that stays, of
//! a larger function or of the caller itself, makes the function's first
//! test before it when that test may return at once (`Guard`).

use crate::hir::Callee;
use crate::mir::*;
use crate::source::Span;
use std::collections::{HashMap, HashSet};

/// The most a function may cost, in statements and branches, to be
/// inlined. It was 30; at 31 it takes `json.numeral` and a few others,
/// whose rows gain for bytes not worth naming (docs/decisions.md). A
/// constant, not a design: the weighing of a call by what it buys is to
/// take its place.
const SMALL: usize = 31;
/// How many times calls in code just inlined are inlined in turn.
const ROUNDS: usize = 3;
/// The most statements a function's guard may have, its test and its way
/// out together, to be copied into its callers.
const GUARD: usize = 4;
/// The most statements a function may have to be copied for a `fn` value
/// it is passed, and how many such copies a program may have.
const SPECIALIZED: usize = 400;
const COPIES: usize = 256;

/// The largest function a trial opens, in statements and branches on the
/// ways that do not panic.
const TRIAL_CEILING: usize = 140;
/// What an allocation that an opening drops is worth, in statements.
const DROPPED: usize = 16;
/// What one caller may gain by opening calls past `SMALL`: four of what
/// inlining takes anyway, however large the caller, since a loop opened in a
/// large one is where registers run out.
const CALLER_ROOM: usize = 4 * SMALL;
/// What the whole program may gain so: this much, or a fiftieth of its cost
/// when that is more.
const PROGRAM_ROOM: usize = 1024;
const PROGRAM_SHARE: usize = 50;
/// How many calls one caller weighs by trial, the first in the order of its
/// blocks: each trial copies a function and simplifies it.
const TRIALS: usize = 64;
/// How far a caller's growth, measured once its calls are opened and
/// simplified, may pass what their trials foresaw, in statements, before
/// it keeps its old body: the trials measure each call alone.
const SLACK: usize = 8;
/// The bytes that a value may take for a function that holds it to be
/// inlined: a page. A caller takes its whole frame at each call, also on the
/// ways that never come to the code inlined, and touches each page of it.
const WIDE: u64 = 4096;

pub fn inline(bodies: &mut Vec<Body>, types: &crate::types::Types) {
    inline_small(bodies, types);
    let widths = widths(bodies, types);
    let refused = inline_by_trial(bodies, types, &widths);
    let guards: Vec<Option<Guard>> = bodies.iter().map(Guard::of).collect();
    if guards.iter().any(Option::is_some) {
        crate::parallel::each_mut(bodies, |body| {
            if let Some(guarded) = guard_calls(body, &guards) {
                *body = guarded;
            }
        });
    }
    note_calls(bodies, &refused, &widths);
}

/// Notes, in a function whose MIR is to be written, why each call left
/// stays a call: for one a trial weighed, the reason it gave (`refused`).
/// A call in a block no way reaches, as a test a trial folded leaves, is
/// not one.
fn note_calls(bodies: &mut [Body], refused: &HashMap<CallSite, String>, widths: &[u64]) {
    let remarking = crate::mir_text::remarking();
    for index in 0..bodies.len() {
        let noting = crate::mir_text::noting(&bodies[index].name);
        if !noting && !remarking {
            continue;
        }
        let (mut notes, mut remarks) = (Vec::new(), Vec::new());
        let reached = reachable(&bodies[index]);
        let blocks = bodies[index].blocks.iter().enumerate().filter(|(block, _)| reached[*block]);
        for (block, statement) in blocks.flat_map(|(block, data)| data.stmts.iter().map(move |s| (block, s))) {
            let Statement::Assign(_, rvalue, span) = statement else { continue };
            let Rvalue::Call(Callee::Fn(callee), _) = &**rvalue else { continue };
            let callee = callee.0 as usize;
            let why = match callee == index {
                true => "it is this one".to_string(),
                false if bodies[callee].widest && !bodies[index].widest => {
                    "its `Vector[T]` has the width of the code it runs in, and this function has one width".to_string()
                }
                false if !fits(&bodies[callee], &bodies[index]) => {
                    "it needs features of the processor this function does not (toolchain 7.8)".to_string()
                }
                false if widths[callee] > WIDE => format!(
                    "it holds a value of {}, room that this function would take at every call",
                    match widths[callee] >> 10 {
                        kib @ ..1024 => format!("{kib} KiB"),
                        kib => format!("{} MiB", kib >> 10),
                    }
                ),
                false => match refused.get(&(index, bodies[index].scope(block), *span, callee)) {
                    Some(why) => why.clone(),
                    None => {
                        not_small(&bodies[callee]).unwrap_or_else(|| format!("inlining stops after {ROUNDS} rounds"))
                    }
                },
            };
            let name = &bodies[callee].name;
            if noting {
                notes.push(format!("inline: the call of `{name}` stays: {why}"));
            }
            let why = match callee == index {
                true => "the function calls itself".to_string(),
                false => why,
            };
            remarks.push((*span, callee as u32, format!("stays a call of `{name}`: {why}")));
        }
        notes.dedup();
        bodies[index].notes.append(&mut notes);
        for (span, callee, text) in remarks {
            crate::mir_text::remark_call(&mut bodies[index], span, callee, || text);
        }
    }
}

/// The bytes of the largest value that each function holds, which what is
/// inlined into it never brings past `WIDE`.
fn widths(bodies: &[Body], types: &crate::types::Types) -> Vec<u64> {
    let mut known = HashMap::new();
    let mut widest = |body: &Body| body.locals.iter().map(|&ty| types.bytes(ty, &mut known)).max().unwrap_or(0);
    bodies.iter().map(&mut widest).collect()
}

fn inline_small(bodies: &mut Vec<Body>, types: &crate::types::Types) {
    let mut copies = HashMap::new();
    // What each copy knows of its parameters, which code inlined into it
    // later calls through too.
    let mut seeds: Vec<Made> = vec![Made::new(); bodies.len()];
    for _ in 0..ROUNDS {
        let mut written: Vec<Writes> = bodies.iter().map(writes).collect();
        specialize(bodies, &mut copies, &mut seeds, &mut written);
        let shapes: Vec<Shape> = bodies.iter().map(Shape::of).collect();
        for (body, seed) in bodies.iter_mut().zip(&seeds) {
            let made = made(body, &written, seed);
            call_bodies(body, &made, &shapes);
        }
        let widths = widths(bodies, types);
        let small: Vec<Option<Body>> = bodies
            .iter()
            .zip(widths)
            .map(|(body, width)| (width <= WIDE && small(body)).then(|| body.clone()))
            .collect();
        if small.iter().all(Option::is_none) {
            return;
        }
        let indices: Vec<usize> = (0..bodies.len()).collect();
        let inlined = crate::parallel::map(&indices, 16, |&index| inline_into(&bodies[index], index, &small));
        let mut changed = false;
        for (body, inlined) in bodies.iter_mut().zip(inlined) {
            if let Some(inlined) = inlined {
                *body = inlined;
                changed = true;
            }
        }
        if !changed {
            return;
        }
    }
}

/// What a call of a function's body needs to know of it: how many
/// parameters it takes, and the type of the first, which a closure's
/// captures are, lent by the `fn` value that holds them.
struct Shape {
    params: usize,
    captures: Option<crate::types::Ty>,
    /// Where the function is written, as a closure in the program.
    span: Span,
}

impl Shape {
    fn of(body: &Body) -> Shape {
        let first = body.params.first();
        let captures = first.map(|param| body.locals[param.0 as usize]);
        Shape { params: body.params.len(), captures, span: body.span }
    }
}

/// A `fn` value a local holds, whole or at a path of fields of a record
/// or a tuple: the function, and whether it is a closure's body, which
/// takes its captures first.
type Made = HashMap<(Local, Vec<u32>), Held>;

/// A `fn` value's function, and whether it is a closure's body.
type Held = (crate::hir::FnId, bool);

/// The fields a path names, as far as it names fields.
fn fields(path: &[Proj]) -> Vec<u32> {
    path.iter().map_while(|projection| if let Proj::Field(index) = projection { Some(*index) } else { None }).collect()
}

/// What a function may change of each place lent to it, by parameter: for
/// a loan, the paths of fields its statements write, move or lend on, a
/// call it lends a part to changing all of that part; none for a parameter
/// passed by value.
type Writes = Vec<Option<Vec<Vec<u32>>>>;

fn writes(body: &Body) -> Writes {
    let mut written: Vec<Option<Vec<Vec<u32>>>> = body.loans.iter().map(|&lent| lent.then(Vec::new)).collect();
    let mut add = |place: &Place| {
        if let Some(at) = body.params.iter().position(|param| *param == place.local)
            && let Some(Some(paths)) = written.get_mut(at)
        {
            paths.push(fields(&place.path));
        }
    };
    for statement in body.blocks.iter().flat_map(|block| &block.stmts) {
        match statement {
            Statement::Assign(place, rvalue, _) => {
                add(place);
                match &**rvalue {
                    Rvalue::Mutate(_, target, ..) | Rvalue::AssignSlice(target, ..) => add(target),
                    Rvalue::Call(_, arguments) | Rvalue::CallIndirect(_, arguments) => {
                        // What a call is lent it may change whole.
                        for argument in arguments {
                            if let Operand::Copy(place) = argument {
                                add(place);
                            }
                        }
                    }
                    _ => {}
                }
            }
            Statement::Moved(place) | Statement::Lend(_, place) | Statement::LendAt(_, Operand::Copy(place)) => {
                add(place)
            }
            Statement::Clear(local) => add(&Place::local(*local)),
            _ => {}
        }
    }
    written
}

/// The `fn` values the function's locals hold: a value it makes, of a
/// closure or of a named function, in a local it assigns once and never
/// another; and one in a field of a record or a tuple made of such a local,
/// or of a copy of one, whose field nothing changes, moves or lends, as
/// the closures of an iterator's adapters. `seed` is what a copy of a
/// function knows of its parameters, which it never assigns; `writes`
/// what each function may change of what it is lent.
fn made(body: &Body, writes: &[Writes], seed: &Made) -> Made {
    let statements = || body.blocks.iter().flat_map(|block| &block.stmts);
    // Most functions make no `fn` value, and are told of none.
    let makes = |statement: &Statement| matches!(statement, Statement::Assign(_, rvalue, _) if matches!(&**rvalue, Rvalue::Erase(..) | Rvalue::FnValue(_)));
    if seed.is_empty() && !statements().any(makes) {
        return Made::new();
    }
    let mut definitions: HashMap<Local, usize> = HashMap::new();
    for statement in statements() {
        match statement {
            Statement::Assign(place, ..) if place.path.is_empty() => {
                *definitions.entry(place.local).or_default() += 1;
            }
            Statement::Clear(local) | Statement::Lend(local, _) | Statement::LendAt(local, _) => {
                *definitions.entry(*local).or_default() += 2;
            }
            _ => {}
        }
    }
    // A local assigned again, or a parameter assigned at all, holds what
    // it was last given; a field changed, moved or lent holds anything,
    // and so does every copy of the record, whenever it was made. Known
    // first, so that nothing is taken from either.
    let seeded: HashSet<Local> = seed.keys().map(|(local, _)| *local).collect();
    let valid = |local: Local| match definitions.get(&local) {
        None => seeded.contains(&local),
        Some(&1) => !seeded.contains(&local),
        Some(_) => false,
    };
    let mut changed: HashMap<Local, Vec<Vec<u32>>> = HashMap::new();
    let mut change = |local: Local, path: Vec<u32>| changed.entry(local).or_default().push(path);
    for statement in statements() {
        match statement {
            Statement::Assign(place, rvalue, _) => {
                if !place.path.is_empty() {
                    change(place.local, fields(&place.path));
                }
                match &**rvalue {
                    Rvalue::Mutate(_, target, ..) | Rvalue::AssignSlice(target, ..) => {
                        change(target.local, fields(&target.path));
                    }
                    Rvalue::Call(Callee::Fn(id), arguments) => {
                        let lends = writes.get(id.0 as usize).map_or(&[][..], Vec::as_slice);
                        for (argument, lent) in arguments.iter().zip(lends) {
                            let (Operand::Copy(lent_place), Some(paths)) = (argument, lent) else { continue };
                            let prefix = fields(&lent_place.path);
                            // The whole place when it is more than fields.
                            if prefix.len() != lent_place.path.len() {
                                change(lent_place.local, prefix);
                                continue;
                            }
                            for path in paths {
                                change(lent_place.local, [prefix.clone(), path.clone()].concat());
                            }
                        }
                    }
                    // A function called through a `fn` value is not known:
                    // what it is lent it may change whole, as `writes` says.
                    Rvalue::CallIndirect(_, arguments) => {
                        for argument in arguments {
                            if let Operand::Copy(place) = argument {
                                change(place.local, fields(&place.path));
                            }
                        }
                    }
                    _ => {}
                }
            }
            Statement::Moved(place) | Statement::Lend(_, place) | Statement::LendAt(_, Operand::Copy(place)) => {
                change(place.local, fields(&place.path));
            }
            _ => {}
        }
    }
    let spoiled = |local: Local, path: &[u32]| {
        // An assignment through a loan can replace a function value
        // itself, including one held directly in a local.
        changed
            .get(&local)
            .is_some_and(|paths| paths.iter().any(|prefix| path.starts_with(prefix) || prefix.starts_with(path)))
    };
    let holds = |local: Local, path: &[u32]| valid(local) && !spoiled(local, path);
    // By local, what each holds, as copies find it.
    let mut held: HashMap<Local, Vec<(Vec<u32>, Held)>> = HashMap::new();
    for ((local, path), value) in seed {
        if holds(*local, path) {
            held.entry(*local).or_default().push((path.clone(), *value));
        }
    }
    // Until nothing more is found: a copy may come before, in the blocks,
    // what it copies.
    loop {
        let mut grew = false;
        for statement in statements() {
            let Statement::Assign(place, rvalue, _) = statement else { continue };
            if !place.path.is_empty() {
                continue;
            }
            let found: Vec<(Vec<u32>, Held)> = match &**rvalue {
                Rvalue::Erase(_, id, _) => vec![(Vec::new(), (*id, true))],
                Rvalue::FnValue(id) => vec![(Vec::new(), (*id, false))],
                Rvalue::Use(Operand::Copy(from)) if fields(&from.path).len() == from.path.len() => {
                    let prefix = fields(&from.path);
                    let inside = held.get(&from.local).into_iter().flatten();
                    let inside = inside.filter(|(path, _)| path.starts_with(&prefix));
                    inside.map(|(path, value)| (path[prefix.len()..].to_vec(), *value)).collect()
                }
                Rvalue::Aggregate(operands) => operands
                    .iter()
                    .enumerate()
                    .filter_map(|(at, operand)| match operand {
                        Operand::Copy(from) if from.path.is_empty() => Some((at as u32, held.get(&from.local)?)),
                        _ => None,
                    })
                    .flat_map(|(at, inside)| {
                        inside.iter().map(move |(path, value)| ([vec![at], path.clone()].concat(), *value))
                    })
                    .collect(),
                _ => Vec::new(),
            };
            for (path, value) in found {
                if !holds(place.local, &path) {
                    continue;
                }
                let list = held.entry(place.local).or_default();
                if !list.iter().any(|(known, _)| *known == path) {
                    list.push((path, value));
                    grew = true;
                }
            }
        }
        if !grew {
            break;
        }
    }
    held.into_iter()
        .flat_map(|(local, list)| list.into_iter().map(move |(path, value)| ((local, path), value)))
        .collect()
}

/// Calls through the `fn` values of `made` as calls of their bodies, which
/// can be inlined: a closure's takes its captures, which the value holds.
/// How many calls it made so.
fn call_bodies(body: &mut Body, made: &Made, shapes: &[Shape]) -> usize {
    if made.is_empty() {
        return 0;
    }
    let (mut resolved, mut held) = (0, Vec::new());
    for statement in body.blocks.iter_mut().flat_map(|block| &mut block.stmts) {
        let Statement::Assign(_, rvalue, _) = statement else { continue };
        let Rvalue::CallIndirect(Operand::Copy(callee), arguments) = &**rvalue else { continue };
        let path = fields(&callee.path);
        if path.len() != callee.path.len() {
            continue;
        }
        let Some(&(id, closure)) = made.get(&(callee.local, path)) else { continue };
        let shape = &shapes[id.0 as usize];
        let mut direct = Vec::with_capacity(arguments.len() + 1);
        match (closure, shape.captures) {
            (true, Some(captures)) if shape.params == arguments.len() + 1 => {
                let mut held = callee.clone();
                held.path.push(Proj::Captures(captures));
                direct.push(Operand::Copy(held));
            }
            (false, _) if shape.params == arguments.len() => {}
            _ => continue,
        }
        direct.extend(arguments.iter().cloned());
        if !callee.path.is_empty() {
            held.push(shape.span);
        }
        **rvalue = Rvalue::Call(Callee::Fn(id), direct);
        resolved += 1;
    }
    // Said where the program wrote the function: its record, as an
    // iterator's adapter, no longer hides it from the call.
    for span in held {
        crate::mir_text::remark(body, span, "call", || {
            "is called by its body where a record holds it, as an iterator's adapter does".to_string()
        });
    }
    resolved
}

/// What a copy of a function is made for: the function, and each `fn`
/// value its arguments hold, by parameter and path of fields, with the
/// value's function and whether it is a closure's body.
type Copied = (usize, Vec<(usize, Vec<u32>, u32, bool)>);

/// Calls that pass a `fn` value the caller made to a function too large
/// to inline, which calls it, or a record that holds one, as an iterator
/// its adapters' closures: calls of a copy of the function where those
/// calls are of the value's body, as Go's generics make `slices.Sort` of
/// `cmp.Less` for a type. `copies` keeps each copy, by what it is made
/// for, for the calls that pass the same, and none where a copy would
/// call nothing more directly.
fn specialize(
    bodies: &mut Vec<Body>,
    copies: &mut HashMap<Copied, Option<u32>>,
    seeds: &mut Vec<Made>,
    written: &mut Vec<Writes>,
) {
    let count = bodies.len();
    // The locals each function assigns whole, as they are asked for.
    let mut assigned: HashMap<usize, HashSet<Local>> = HashMap::new();
    for index in 0..count {
        let held = made(&bodies[index], written, &seeds[index]);
        if held.is_empty() {
            continue;
        }
        let mut changes = Vec::new();
        for (block, statements) in bodies[index].blocks.iter().enumerate() {
            for (at, statement) in statements.stmts.iter().enumerate() {
                let Statement::Assign(_, rvalue, _) = statement else { continue };
                let Rvalue::Call(Callee::Fn(callee), arguments) = &**rvalue else { continue };
                let target = &bodies[callee.0 as usize];
                if small(target) || cost(target) > SPECIALIZED {
                    continue;
                }
                // Each argument that holds one, and each path in it, in
                // order, so that every build makes the same copies: the
                // first that calls something more directly is taken.
                let mut candidates = Vec::new();
                for (param, argument) in arguments.iter().enumerate() {
                    let Operand::Copy(place) = argument else { continue };
                    let prefix = fields(&place.path);
                    if prefix.len() != place.path.len() {
                        continue;
                    }
                    // Of a part of a local, as a loan of an adapter's
                    // source, the paths inside that part.
                    let mut inside: Vec<(Vec<u32>, Held)> = held
                        .iter()
                        .filter(|((local, path), _)| *local == place.local && path.starts_with(&prefix))
                        .map(|((_, path), value)| (path[prefix.len()..].to_vec(), *value))
                        .collect();
                    if inside.is_empty() {
                        continue;
                    }
                    let whole = assigned.entry(callee.0 as usize).or_insert_with(|| defined(target));
                    if whole.contains(&target.params[param]) {
                        continue;
                    }
                    inside.sort_by(|a, b| a.0.cmp(&b.0));
                    candidates.extend(inside.into_iter().map(|(path, value)| (param, path, value)));
                }
                if !candidates.is_empty() {
                    changes.push((block, at, callee.0 as usize, candidates));
                }
            }
        }
        for (block, at, callee, candidates) in changes {
            // Everything the arguments hold, at once, so that one copy
            // calls them all directly.
            let known: Vec<(usize, Vec<u32>, u32, bool)> = candidates
                .iter()
                .map(|(param, path, (value, closure))| (*param, path.clone(), value.0, *closure))
                .collect();
            let key = (callee, known);
            let copy = match copies.get(&key) {
                Some(&copy) => copy,
                None if copies.len() == COPIES => None,
                None => {
                    let mut made_copy = bodies[callee].clone();
                    let shapes: Vec<Shape> = bodies.iter().map(Shape::of).collect();
                    let seed: Made = candidates
                        .into_iter()
                        .map(|(param, path, value)| ((made_copy.params[param], path), value))
                        .collect();
                    let known = made(&made_copy, written, &seed);
                    let kept = (call_bodies(&mut made_copy, &known, &shapes) > 0).then(|| {
                        written.push(writes(&made_copy));
                        bodies.push(made_copy);
                        seeds.push(seed);
                        bodies.len() as u32 - 1
                    });
                    copies.insert(key, kept);
                    kept
                }
            };
            let Some(copy) = copy else { continue };
            let Statement::Assign(_, rvalue, _) = &mut bodies[index].blocks[block].stmts[at] else { unreachable!() };
            let Rvalue::Call(callee, _) = &mut **rvalue else { unreachable!() };
            *callee = Callee::Fn(crate::hir::FnId(copy));
        }
    }
}

/// A function's statements and branches, but the way a panic unwinds:
/// its checks and the cleanups they lead to cost nothing until one does.
fn cost(body: &Body) -> usize {
    let warm = warm(body);
    body.blocks.iter().zip(warm).filter(|(_, warm)| *warm).map(|(block, _)| block_cost(block)).sum()
}

fn block_cost(block: &BlockData) -> usize {
    match checked(block) {
        Some(_) => block.stmts.len() - 1,
        None => {
            block.stmts.len() + usize::from(!matches!(block.terminator, Terminator::Goto(_) | Terminator::Return(_)))
        }
    }
}

/// Where the check that ends the block unwinds to, if one does: after a
/// statement, or alone, as where a spawn gave no join.
fn checked(block: &BlockData) -> Option<BlockId> {
    let [.., Statement::Assign(asked, rvalue, _)] = &block.stmts[..] else { return None };
    match &block.terminator {
        Terminator::Branch(Operand::Copy(condition), unwind, _)
            if condition == asked && matches!(**rvalue, Rvalue::Unwinding | Rvalue::UnwindingOwn) =>
        {
            Some(*unwind)
        }
        _ => None,
    }
}

/// The blocks a call runs unless a panic unwinds it (15.9).
fn warm(body: &Body) -> Vec<bool> {
    let mut warm = vec![false; body.blocks.len()];
    let mut pending = vec![0];
    while let Some(block) = pending.pop() {
        if std::mem::replace(&mut warm[block], true) {
            continue;
        }
        let data = &body.blocks[block];
        match (&data.terminator, checked(data)) {
            (Terminator::Branch(_, _, next), Some(_)) => pending.push(next.0 as usize),
            (Terminator::Branch(_, then, otherwise), None) => pending.extend([then.0 as usize, otherwise.0 as usize]),
            (Terminator::Goto(next), _) => pending.push(next.0 as usize),
            _ => {}
        }
    }
    warm
}

/// Whether a function's code may go into a caller's: it needs no feature
/// of the processor the caller does not, as the caller is compiled for its
/// own (toolchain 7.8).
fn fits(callee: &Body, caller: &Body) -> bool {
    callee.needs & !caller.needs == 0 && (!callee.widest || caller.widest)
}

/// Whether a function is worth inlining and can be: it is small,
/// registers no `defer`, and uses its loans only as places. A call of
/// itself it makes is not inlined, and each round inlines one level more.
fn small(body: &Body) -> bool {
    not_small(body).is_none()
}

/// Why a function is not inlined, or none when it is small enough.
fn not_small(body: &Body) -> Option<String> {
    let cost = self::cost(body);
    never_inlined(body)
        .or_else(|| (cost > SMALL).then(|| format!("its body costs {cost}, more than the {SMALL} inlining takes")))
        .or_else(|| loans_misplaced(body))
}

/// Why a function is never inlined, whatever it costs.
fn never_inlined(body: &Body) -> Option<String> {
    if body.osr.is_some() || !body.points.is_empty() {
        return Some("it is a live build's".to_string());
    }
    for block in &body.blocks {
        for statement in &block.stmts {
            match statement {
                Statement::DeferPush(..) | Statement::DeferPop => return Some("it has a `defer`".to_string()),
                Statement::OsrLoad(_) => return Some("it is a live build's".to_string()),
                Statement::Assign(_, rvalue, _) => match &**rvalue {
                    Rvalue::CallOsr(..) | Rvalue::Restart(_) | Rvalue::Transfer(_) | Rvalue::OsrPoint => {
                        return Some("it is a live build's".to_string());
                    }
                    Rvalue::TestMembers(_) => return Some("it runs tests".to_string()),
                    _ => {}
                },
                _ => {}
            }
        }
    }
    None
}

/// Why the loans a function takes cannot become the places lent, which
/// cannot be an index or a local a statement defines whole; a place can be
/// assigned, as `(count) { count += 1 }` does a cell's value.
fn loans_misplaced(body: &Body) -> Option<String> {
    let mut named = bound(body);
    let mut copy = body.blocks.clone();
    for block in &mut copy {
        let mut indexes = |place: &mut Place| {
            for projection in &place.path {
                if let Proj::Index(index, _) | Proj::InBounds(index) = projection {
                    named.insert(*index);
                }
            }
        };
        block.stmts.iter_mut().for_each(|statement| visit_statement(statement, &mut indexes));
        visit_terminator(&mut block.terminator, &mut indexes);
    }
    let fits = body.params.iter().enumerate().all(|(index, param)| !loan(body, index) || !named.contains(param));
    (!fits).then(|| "a loan it takes is an index, or what a statement binds".to_string())
}

/// Whether a parameter is a loan; a closure's body lists none for its
/// captures.
fn loan(body: &Body, index: usize) -> bool {
    body.loans.get(index).copied().unwrap_or(false)
}

/// The locals a body's statements bind, which take a local and not a
/// place: what it lends, clears, and what a `select` receives into.
fn bound(body: &Body) -> HashSet<Local> {
    let mut named = HashSet::new();
    for statement in body.blocks.iter().flat_map(|block| &block.stmts) {
        match statement {
            Statement::Lend(local, _) | Statement::Clear(local) | Statement::LendAt(local, _) => {
                named.insert(*local);
            }
            Statement::Assign(_, rvalue, _) => {
                if let Rvalue::Select(cases, ..) = &**rvalue {
                    named.extend(cases.iter().map(|case| case.out));
                }
            }
            _ => {}
        }
    }
    named
}

/// The locals a body defines whole: those it binds, and those it assigns.
fn defined(body: &Body) -> HashSet<Local> {
    let mut named = bound(body);
    for statement in body.blocks.iter().flat_map(|block| &block.stmts) {
        if let Statement::Assign(place, ..) = statement
            && place.path.is_empty()
        {
            named.insert(place.local);
        }
    }
    named
}

/// The caller with its calls of small functions inlined, unless it has
/// none.
fn inline_into(caller: &Body, index: usize, small: &[Option<Body>]) -> Option<Body> {
    inline_matching(caller, |_, _, statement| match statement {
        Statement::Assign(_, rvalue, _) => match &**rvalue {
            Rvalue::Call(Callee::Fn(id), _) if id.0 as usize != index => {
                small[id.0 as usize].as_ref().filter(|callee| fits(callee, caller))
            }
            _ => None,
        },
        _ => None,
    })
}

/// The caller with the calls `callee_at` selects inlined, unless none match.
fn inline_matching<'b>(
    caller: &Body,
    callee_at: impl Fn(usize, usize, &Statement) -> Option<&'b Body>,
) -> Option<Body> {
    let any = caller
        .blocks
        .iter()
        .enumerate()
        .any(|(b, block)| block.stmts.iter().enumerate().any(|(at, stmt)| callee_at(b, at, stmt).is_some()));
    if !any {
        return None;
    }
    let mut body = caller.clone();
    let mut blocks: Vec<BlockData> = Vec::new();
    let mut scopes: Vec<Option<u32>> = Vec::new();
    // Where each block of the caller starts now, and the blocks that end
    // as one of the caller's did, whose targets are its old numbers.
    let mut starts = Vec::with_capacity(caller.blocks.len());
    let mut ends = Vec::new();
    // The blocks that check for a panic as a call did, and those of the
    // callee that unwound to its caller, whose unwinding is the caller's
    // old number.
    let mut checks = Vec::new();
    let mut unwound = Vec::new();
    for (index, block) in caller.blocks.iter().enumerate() {
        // The call `quieted` looks at is the third statement from the end,
        // before the check for a cancellation.
        let last_call = block.stmts.len().saturating_sub(3);
        let quiet = quieted(block, &|stmt| callee_at(index, last_call, stmt));
        let block = quiet.as_ref().unwrap_or(block);
        starts.push(BlockId(blocks.len() as u32));
        let scope = caller.scope(index);
        let mut current = Vec::new();
        // A call inlined unwinds to the caller's way itself: the check
        // after it goes, and so does the check for a cancellation after
        // that when the code inlined cannot wait.
        let mut then = None;
        for (at, statement) in block.stmts.iter().enumerate() {
            if then.is_some() {
                break;
            }
            let Some(callee) = callee_at(index, at, statement) else {
                current.push(statement.clone());
                continue;
            };
            let Statement::Assign(destination, rvalue, span) = statement else { unreachable!() };
            let Rvalue::Call(_, arguments) = &**rvalue else { unreachable!() };
            let mut assigns = Vec::new();
            crate::mir_text::remark(&mut body, *span, "inlined", || {
                format!("is inlined: the body of `{}` is copied here", callee.name)
            });
            let rename = bind(&mut body, callee, arguments, &mut assigns, *span, &|_| true);
            // A parameter that takes an argument read by an index may
            // panic: it unwinds as the call would have (15.9).
            let unwind = unwinds(block, at);
            for assign in assigns {
                let checked = unwind.is_some() && reads_index(&assign);
                current.push(assign);
                if let (true, Some(unwind)) = (checked, unwind) {
                    let asked = Local(body.locals.len() as u32);
                    body.locals.push(crate::types::Ty::BOOL);
                    body.names.push(None);
                    body.origins.push(Origin::Made(Vec::new(), 0));
                    // The index's own panic, with the parameter's value in hand,
                    // which the call's unwinding does not release.
                    let own = Box::new(Rvalue::UnwindingOwn);
                    current.push(Statement::Assign(Place::local(asked), own, Span::default()));
                    checks.push(blocks.len());
                    let next = BlockId(blocks.len() as u32 + 1);
                    let terminator = Terminator::Branch(Operand::local(asked), unwind, next);
                    blocks.push(BlockData { stmts: std::mem::take(&mut current), terminator });
                    scopes.push(scope);
                }
            }
            let entry = BlockId(blocks.len() as u32 + 1);
            blocks.push(BlockData { stmts: std::mem::take(&mut current), terminator: Terminator::Goto(entry) });
            scopes.push(scope);
            // The call, and the calls inlined into the callee, inside it.
            let call = body.inlined.len() as u32;
            body.inlined.push(Inlined { name: callee.name.clone(), span: callee.span, call: *span, parent: scope });
            body.loop_spans.extend(callee.loop_spans.iter().copied());
            let base = body.inlined.len() as u32;
            // Its bindings, and those of what was inlined into it.
            let local_of = |local: Local| match rename.places.get(&local) {
                Some(place) if place.path.is_empty() => Some(place.local),
                Some(_) => None,
                None => rename.locals.get(&local).copied(),
            };
            // A parameter given the caller's own local is named there only
            // if that local has its type: an argument made of a newtype, as
            // a secret one, is a local of the type it wraps, which a dump
            // would show.
            let named_local = |local: Local| {
                let found = local_of(local)?;
                (callee.locals[local.0 as usize] == body.locals[found.0 as usize]).then_some(found)
            };
            let named = callee
                .names
                .iter()
                .enumerate()
                .filter_map(|(index, name)| Some((named_local(Local(index as u32))?, name.clone()?, call)));
            let scoped = callee
                .scoped
                .iter()
                .filter_map(|(local, name, scope)| Some((named_local(*local)?, name.clone(), base + scope)));
            let found: Vec<_> = named.chain(scoped).collect();
            body.scoped.extend(found);
            let given: Vec<Local> =
                callee.params.iter().chain(&callee.arguments).filter_map(|l| local_of(*l)).collect();
            body.arguments.extend(given);
            // Keep each affine parameter's ownership tied to the call
            // that receives it, including calls already inlined inside.
            for (&param, &owned) in callee.params.iter().zip(&callee.takes) {
                if owned {
                    body.inlined_takes.push((rename.locals[&param], call));
                }
            }
            for &(param, scope) in &callee.inlined_takes {
                body.inlined_takes.push((rename.locals[&param], base + scope));
            }
            body.inlined.extend(callee.inlined.iter().map(|inlined| Inlined {
                parent: Some(inlined.parent.map_or(call, |parent| base + parent)),
                ..inlined.clone()
            }));
            let after = BlockId(entry.0 + callee.blocks.len() as u32);
            for (at, callee_block) in callee.blocks.iter().enumerate() {
                let inner = callee.scope(at);
                scopes.push(Some(inner.map_or(call, |inner| base + inner)));
                let mut copied = callee_block.clone();
                for statement in &mut copied.stmts {
                    rename.statement(statement);
                }
                copied.terminator = match copied.terminator {
                    Terminator::Return(_) if unwind.is_some() && resumes(callee_block) => {
                        unwound.push((blocks.len(), unwind.unwrap_or(BlockId(0))));
                        Terminator::Goto(BlockId(0))
                    }
                    Terminator::Return(mut value) => {
                        rename.operand(&mut value);
                        // Of no line: it is neither the callee's nor the call's.
                        if !matches!(value, Operand::Const(Const::Unit)) {
                            let result = Box::new(Rvalue::Use(value));
                            copied.stmts.push(Statement::Assign(destination.clone(), result, Span::default()));
                        }
                        Terminator::Goto(after)
                    }
                    Terminator::Goto(target) => Terminator::Goto(BlockId(entry.0 + target.0)),
                    Terminator::Branch(mut condition, then, otherwise) => {
                        rename.operand(&mut condition);
                        Terminator::Branch(condition, BlockId(entry.0 + then.0), BlockId(entry.0 + otherwise.0))
                    }
                    mut terminator => {
                        visit_terminator(&mut terminator, &mut |place| rename.place(place));
                        terminator
                    }
                };
                blocks.push(copied);
            }
            if let (Some(_), Terminator::Branch(_, _, next)) = (unwind, &block.terminator) {
                then = Some(past_cancellation(&caller.blocks, *next, callee));
            }
        }
        ends.push(blocks.len());
        let terminator = then.map_or_else(|| block.terminator.clone(), Terminator::Goto);
        blocks.push(BlockData { stmts: current, terminator });
        scopes.push(scope);
    }
    for check in checks {
        if let Terminator::Branch(condition, unwind, entry) = &blocks[check].terminator {
            blocks[check].terminator = Terminator::Branch(condition.clone(), starts[unwind.0 as usize], *entry);
        }
    }
    for (block, unwind) in unwound {
        blocks[block].terminator = Terminator::Goto(starts[unwind.0 as usize]);
    }
    for end in ends {
        let at = |target: BlockId| starts[target.0 as usize];
        blocks[end].terminator = match &blocks[end].terminator {
            Terminator::Goto(target) => Terminator::Goto(at(*target)),
            Terminator::Branch(condition, then, otherwise) => {
                Terminator::Branch(condition.clone(), at(*then), at(*otherwise))
            }
            other => other.clone(),
        };
    }
    body.blocks = blocks;
    body.scopes = scopes;
    // What coverage and live builds keep is of the code before inlining,
    // which they do not inline.
    body.starts.clear();
    body.ways.clear();
    Some(body)
}

/// Where a guard's test goes for the rest of the function.
const REST: BlockId = BlockId(u32::MAX);

/// A function's guard, when it starts with a test of its parameters that
/// may return at once, as `if n < 2 { return n }`: its entry, whose test
/// goes to `REST` for the rest, and the blocks from the test to that
/// return, which only compute; and the locals they name. A caller makes
/// the test itself, as GCC splits a function's head from its body, and
/// calls the function only for the rest: a call less where the test
/// returns, as for half the calls of a recursion, and a test more where
/// it does not.
struct Guard {
    body: Body,
    named: HashSet<Local>,
}

impl Guard {
    fn of(body: &Body) -> Option<Guard> {
        if body.osr.is_some() || !body.points.is_empty() {
            return None;
        }
        // The test, and the blocks that only compute on the way to it.
        let (mut test, mut before) = (Vec::new(), Vec::new());
        let mut at = BlockId(0);
        let (condition, then, otherwise) = loop {
            let block = body.blocks.get(at.0 as usize)?;
            if before.contains(&at) || !block.stmts.iter().all(crate::thread::pure) {
                return None;
            }
            before.push(at);
            test.extend(block.stmts.iter().cloned());
            match &block.terminator {
                Terminator::Goto(next) => at = *next,
                Terminator::Branch(condition, then, otherwise) => break (condition, then, otherwise),
                _ => return None,
            }
        };
        // The blocks from a way of the test to a return, if they only
        // compute.
        let way_out = |start: BlockId| {
            let mut path: Vec<BlockId> = Vec::new();
            let mut at = start;
            loop {
                let block = &body.blocks[at.0 as usize];
                if before.contains(&at) || path.contains(&at) || !block.stmts.iter().all(crate::thread::pure) {
                    return None;
                }
                path.push(at);
                match block.terminator {
                    Terminator::Goto(next) => at = next,
                    Terminator::Return(_) => return Some(path),
                    _ => return None,
                }
            }
        };
        let path = way_out(*then).or_else(|| way_out(*otherwise))?;
        if test.len() + path.iter().map(|at| body.blocks[at.0 as usize].stmts.len()).sum::<usize>() > GUARD {
            return None;
        }
        let new = |target: BlockId| match path.iter().position(|&at| at == target) {
            Some(index) => BlockId(index as u32 + 1),
            None => REST,
        };
        let mut blocks = vec![BlockData {
            stmts: test,
            terminator: Terminator::Branch(condition.clone(), new(*then), new(*otherwise)),
        }];
        for at in &path {
            let mut block = body.blocks[at.0 as usize].clone();
            if let Terminator::Goto(next) = block.terminator {
                block.terminator = Terminator::Goto(new(next));
            }
            blocks.push(block);
        }
        let (mut named, mut defined) = (Vec::new(), Vec::new());
        for block in &blocks {
            block.stmts.iter().for_each(|statement| statement_locals(statement, &mut named, &mut defined));
            terminator_uses(&block.terminator, &mut named);
        }
        named.extend(defined);
        Some(Guard { body: Body { blocks, ..body.clone() }, named: named.into_iter().collect() })
    }
}

/// The caller with the guards of the functions it calls before the calls,
/// unless it calls none that has one.
fn guard_calls(caller: &Body, guards: &[Option<Guard>]) -> Option<Body> {
    let guard_of = |statement: &Statement| match statement {
        Statement::Assign(_, rvalue, _) => match &**rvalue {
            Rvalue::Call(Callee::Fn(id), _) => guards[id.0 as usize].as_ref().filter(|guard| fits(&guard.body, caller)),
            _ => None,
        },
        _ => None,
    };
    if !caller.blocks.iter().flat_map(|block| &block.stmts).any(|statement| guard_of(statement).is_some()) {
        return None;
    }
    let mut body = caller.clone();
    let (mut blocks, mut scopes): (Vec<BlockData>, Vec<Option<u32>>) = (Vec::new(), Vec::new());
    let mut starts = Vec::with_capacity(caller.blocks.len());
    let mut ends = Vec::new();
    // The calls that keep the check for a panic after them (15.9), whose
    // unwinding is the caller's old number.
    let mut checks = Vec::new();
    for (index, block) in caller.blocks.iter().enumerate() {
        starts.push(BlockId(blocks.len() as u32));
        let scope = caller.scope(index);
        let mut current = Vec::new();
        let mut resume = None;
        for (at, statement) in block.stmts.iter().enumerate() {
            if resume.is_some() {
                break;
            }
            let Some(guard) = guard_of(statement) else {
                current.push(statement.clone());
                continue;
            };
            let Statement::Assign(destination, rvalue, span) = statement else { unreachable!() };
            let Rvalue::Call(_, arguments) = &**rvalue else { unreachable!() };
            // Arguments read by an index, where a panic may unwind: the
            // call stays as it is (15.9).
            if indexed(arguments) && unwinds(block, at).is_some() {
                current.push(statement.clone());
                continue;
            }
            let checked = unwinds(block, at).map(|unwind| (unwind, block.stmts[at + 1].clone()));
            // An argument read by an index checks its bounds before the
            // test, as the call does, though the guard never reads it.
            let read: HashSet<Local> = (guard.body.params.iter().zip(arguments))
                .filter(|(_, argument)| indexed(std::slice::from_ref(argument)))
                .map(|(&param, _)| param)
                .collect();
            let keep = |local| guard.named.contains(&local) || read.contains(&local);
            let rename = bind(&mut body, &guard.body, arguments, &mut current, *span, &keep);
            // Unlike a whole inlined call, the guard runs in the
            // caller's block and scope. Its pure tests and early return
            // belong to the call site, even when the callee is elsewhere.
            let copy = |statement: &mut Statement| {
                rename.statement(statement);
                if let Statement::Assign(_, _, site) = statement {
                    *site = *span;
                }
            };
            // The test, then the way out, then the call, then the rest of
            // the caller's block.
            let test = &guard.body.blocks[0];
            current.extend(test.stmts.iter().map(|statement| {
                let mut statement = statement.clone();
                copy(&mut statement);
                statement
            }));
            let first = blocks.len() as u32;
            let call = BlockId(first + guard.body.blocks.len() as u32);
            let after = BlockId(call.0 + 1);
            let at = |target: BlockId| if target == REST { call } else { BlockId(first + target.0) };
            let Terminator::Branch(mut condition, then, otherwise) = test.terminator.clone() else { unreachable!() };
            rename.operand(&mut condition);
            blocks.push(BlockData {
                stmts: std::mem::take(&mut current),
                terminator: Terminator::Branch(condition, at(then), at(otherwise)),
            });
            for out in &guard.body.blocks[1..] {
                let mut copied = out.clone();
                for statement in &mut copied.stmts {
                    copy(statement);
                }
                copied.terminator = match copied.terminator {
                    Terminator::Return(mut value) => {
                        rename.operand(&mut value);
                        if !matches!(value, Operand::Const(Const::Unit)) {
                            let result = Box::new(Rvalue::Use(value));
                            copied.stmts.push(Statement::Assign(destination.clone(), result, Span::default()));
                        }
                        Terminator::Goto(after)
                    }
                    Terminator::Goto(target) => Terminator::Goto(at(target)),
                    _ => unreachable!(),
                };
                blocks.push(copied);
            }
            // The call keeps the check after it, where a panic it unwinds
            // from goes on; the way out cannot panic.
            match (checked, &block.terminator) {
                (Some((unwind, check)), Terminator::Branch(Operand::Copy(asked), _, next)) => {
                    checks.push((blocks.len(), unwind));
                    let terminator = Terminator::Branch(Operand::Copy(asked.clone()), unwind, after);
                    blocks.push(BlockData { stmts: vec![statement.clone(), check], terminator });
                    resume = Some(*next);
                }
                _ => blocks.push(BlockData { stmts: vec![statement.clone()], terminator: Terminator::Goto(after) }),
            }
            scopes.resize(blocks.len(), scope);
        }
        ends.push(blocks.len());
        let terminator = resume.map_or_else(|| block.terminator.clone(), Terminator::Goto);
        blocks.push(BlockData { stmts: current, terminator });
        scopes.push(scope);
    }
    for (check, unwind) in checks {
        if let Terminator::Branch(condition, _, after) = &blocks[check].terminator {
            blocks[check].terminator = Terminator::Branch(condition.clone(), starts[unwind.0 as usize], *after);
        }
    }
    for end in ends {
        let at = |target: BlockId| starts[target.0 as usize];
        blocks[end].terminator = match &blocks[end].terminator {
            Terminator::Goto(target) => Terminator::Goto(at(*target)),
            Terminator::Branch(condition, then, otherwise) => {
                Terminator::Branch(condition.clone(), at(*then), at(*otherwise))
            }
            other => other.clone(),
        };
    }
    body.blocks = blocks;
    body.scopes = scopes;
    body.starts.clear();
    body.ways.clear();
    Some(body)
}

/// The block without the check for cancellation after its last call, when
/// that call is inlined and the code inlined cannot wait: only a wait
/// lets a task be cancelled, and none is left in the call to check after.
fn quieted<'b>(block: &BlockData, callee_of: &impl Fn(&Statement) -> Option<&'b Body>) -> Option<BlockData> {
    let [.., call, Statement::Assign(asked, rvalue, _), Statement::Assign(is, compare, _)] = &block.stmts[..] else {
        return None;
    };
    let Terminator::Branch(Operand::Copy(condition), _, next) = &block.terminator else { return None };
    let checks = matches!(**rvalue, Rvalue::Cancelled(_))
        && matches!(&**compare, Rvalue::Binary(crate::ast::BinOp::Eq, Operand::Copy(read), _) if *read == *asked)
        && *condition == *is;
    if !checks || callee_of(call).is_none_or(waits) {
        return None;
    }
    let mut quiet = block.clone();
    quiet.stmts.truncate(block.stmts.len() - 2);
    quiet.terminator = Terminator::Goto(*next);
    Some(quiet)
}

/// Whether a block ends the way a panic unwinds a function, to its caller.
fn resumes(block: &BlockData) -> bool {
    block.stmts.iter().any(|statement| {
        matches!(statement, Statement::Assign(_, rvalue, _)
            if matches!(**rvalue, Rvalue::Call(Callee::Std(crate::hir::StdFn::UnwindResume), _)))
    })
}

/// Where the code after an inlined call goes on: `next`, or past the
/// check for a cancellation there when the code inlined cannot wait.
fn past_cancellation(blocks: &[BlockData], next: BlockId, callee: &Body) -> BlockId {
    let block = &blocks[next.0 as usize];
    let [Statement::Assign(asked, rvalue, _), Statement::Assign(is, compare, _)] = &block.stmts[..] else {
        return next;
    };
    let Terminator::Branch(Operand::Copy(condition), _, after) = &block.terminator else { return next };
    let checks = matches!(**rvalue, Rvalue::Cancelled(_))
        && matches!(&**compare, Rvalue::Binary(crate::ast::BinOp::Eq, Operand::Copy(read), _) if *read == *asked)
        && *condition == *is;
    if !checks || waits(callee) {
        return next;
    }
    *after
}

/// Whether a function may wait, and so be cancelled there: it asks
/// whether its task was, or whether a spawn whose wait for a place may
/// end early started its task, or whether a cancel goes on from a `recover` of
/// its, or it leaves the question to its caller.
fn waits(callee: &Body) -> bool {
    use crate::hir::StdFn;
    callee.blocks.iter().flat_map(|b| &b.stmts).any(|s| {
        matches!(s, Statement::Assign(_, r, _) if matches!(
            **r,
            Rvalue::Cancelled(_)
                | Rvalue::Started(_)
                | Rvalue::Call(Callee::Std(StdFn::CutCheckpoint | StdFn::RecoverUnread), _)
        ))
    })
}

/// How the callee's locals are the caller's: a parameter is the argument,
/// a local of the caller, when the argument is one, and a loan the place
/// lent; any other local is a new one of the caller, a parameter assigned
/// its argument.
struct Rename {
    locals: HashMap<Local, Local>,
    places: HashMap<Local, Place>,
}

fn bind(
    body: &mut Body,
    callee: &Body,
    arguments: &[Operand],
    into: &mut Vec<Statement>,
    span: Span,
    keep: &dyn Fn(Local) -> bool,
) -> Rename {
    let mut rename = Rename { locals: HashMap::new(), places: HashMap::new() };
    let defined = defined(callee);
    for (index, (&param, argument)) in callee.params.iter().zip(arguments).enumerate() {
        match argument {
            // An indexed loan must check its bounds at the call,
            // even if the callee never uses it. Its site belongs to
            // the caller, so pass the checked address into the body.
            Operand::Copy(place) if loan(callee, index) => {
                if !place.path.iter().any(|p| matches!(p, Proj::Index(..))) {
                    rename.places.insert(param, place.clone());
                }
            }
            Operand::Copy(place)
                if place.path.is_empty() && !defined.contains(&param) && callee.takes.get(index) != Some(&true) =>
            {
                rename.locals.insert(param, place.local);
            }
            _ => {}
        }
    }
    for (index, &ty) in callee.locals.iter().enumerate() {
        let local = Local(index as u32);
        if rename.locals.contains_key(&local) || rename.places.contains_key(&local) || !keep(local) {
            continue;
        }
        rename.locals.insert(local, Local(body.locals.len() as u32));
        body.locals.push(ty);
        body.names.push(None);
        body.origins.push(Origin::Made(Vec::new(), 0));
    }
    for (index, (param, argument)) in callee.params.iter().zip(arguments).enumerate() {
        let Some(&local) = rename.locals.get(param) else { continue };
        if let Operand::Copy(place) = argument
            && loan(callee, index)
        {
            into.push(Statement::Lend(local, place.clone()));
            continue;
        }
        // A parameter that is the argument's local needs no copy.
        if !matches!(argument, Operand::Copy(place) if place.path.is_empty() && place.local == local) {
            into.push(Statement::Assign(Place::local(local), Box::new(Rvalue::Use(argument.clone())), span));
        }
    }
    rename
}

impl Rename {
    fn local(&self, local: Local) -> Local {
        self.locals[&local]
    }

    fn place(&self, place: &mut Place) {
        for projection in &mut place.path {
            if let Proj::Index(index, _) | Proj::InBounds(index) = projection {
                *index = self.local(*index);
            }
        }
        match self.places.get(&place.local) {
            Some(lent) => {
                let mut path = lent.path.clone();
                path.append(&mut place.path);
                *place = Place { local: lent.local, path };
            }
            None => place.local = self.local(place.local),
        }
    }

    fn operand(&self, operand: &mut Operand) {
        if let Operand::Copy(place) = operand {
            self.place(place);
        }
    }

    fn statement(&self, statement: &mut Statement) {
        match statement {
            Statement::Lend(local, _) | Statement::Clear(local) | Statement::LendAt(local, _) => {
                *local = self.local(*local)
            }
            Statement::Assign(_, rvalue, _) => {
                if let Rvalue::Select(cases, ..) = &mut **rvalue {
                    for case in cases {
                        case.out = self.local(case.out);
                    }
                }
            }
            _ => {}
        }
        visit_statement(statement, &mut |place| self.place(place));
    }
}

/// Every place a statement names, operands' included.
pub(crate) fn visit_statement(statement: &mut Statement, f: &mut impl FnMut(&mut Place)) {
    match statement {
        Statement::Assign(place, rvalue, _) => {
            f(place);
            visit_rvalue(rvalue, f);
        }
        Statement::Retain(place) | Statement::Release(place) | Statement::DeferPush(_, place) => f(place),
        Statement::Lend(_, place) | Statement::Moved(place) => f(place),
        Statement::LendAt(_, operand) | Statement::Failing(operand, ..) => visit_operand(operand, f),
        Statement::Clear(_) | Statement::DeferPop | Statement::OsrLoad(_) => {}
    }
}

pub(crate) fn visit_terminator(terminator: &mut Terminator, f: &mut impl FnMut(&mut Place)) {
    match terminator {
        Terminator::Branch(operand, ..) | Terminator::Return(operand) => visit_operand(operand, f),
        Terminator::Panic { message: Some(operand), .. } => visit_operand(operand, f),
        _ => {}
    }
}

fn visit_operand(operand: &mut Operand, f: &mut impl FnMut(&mut Place)) {
    if let Operand::Copy(place) = operand {
        f(place);
    }
}

fn visit_operands(operands: &mut [Operand], f: &mut impl FnMut(&mut Place)) {
    operands.iter_mut().for_each(|operand| visit_operand(operand, f));
}

fn visit_bounds(bounds: &mut [Option<Operand>; 3], f: &mut impl FnMut(&mut Place)) {
    bounds.iter_mut().flatten().for_each(|operand| visit_operand(operand, f));
}

pub(crate) fn visit_rvalue(rvalue: &mut Rvalue, f: &mut impl FnMut(&mut Place)) {
    match rvalue {
        Rvalue::Use(o)
        | Rvalue::Unary(_, o)
        | Rvalue::Increment(o)
        | Rvalue::Convert(o)
        | Rvalue::Length(o)
        | Rvalue::Fixed(o, _)
        | Rvalue::Erase(o, ..)
        | Rvalue::Spawn(o, ..)
        | Rvalue::Started(o) => visit_operand(o, f),
        Rvalue::Binary(_, a, b) | Rvalue::Exact(_, a, b) => {
            visit_operand(a, f);
            visit_operand(b, f);
        }
        Rvalue::Call(_, operands)
        | Rvalue::Array(operands, _)
        | Rvalue::Aggregate(operands)
        | Rvalue::Variant(_, operands)
        | Rvalue::Reflect(_, _, operands, _)
        | Rvalue::TaskOp(_, operands, ..)
        | Rvalue::ArrayOp(_, operands, _)
        | Rvalue::StrOp(_, operands, _)
        | Rvalue::Pointer(_, operands, _)
        | Rvalue::MapOp(_, operands, _) => visit_operands(operands, f),
        Rvalue::CallIndirect(callee, operands) => {
            visit_operand(callee, f);
            visit_operands(operands, f);
        }
        Rvalue::CallOsr(_, operands, state) => {
            visit_operands(operands, f);
            visit_operand(state, f);
        }
        Rvalue::TestMembers(members) => members.iter_mut().for_each(|(_, o, _)| visit_operand(o, f)),
        Rvalue::Select(cases, ..) => cases.iter_mut().for_each(|case| visit_operands(&mut case.operands, f)),
        Rvalue::Concat(pieces) => pieces.iter_mut().for_each(|piece| match piece {
            Piece::Value(o, _) => visit_operand(o, f),
            Piece::Taken(place) => f(place),
            Piece::Text(_) => {}
        }),
        Rvalue::Discriminant(place) => f(place),
        Rvalue::Slice(o, bounds, _) => {
            visit_operand(o, f);
            visit_bounds(bounds, f);
        }
        Rvalue::AssignSlice(place, bounds, o, _) => {
            f(place);
            visit_bounds(bounds, f);
            visit_operand(o, f);
        }
        Rvalue::CheckRegion(o, bounds, overlap, _) => {
            visit_operand(o, f);
            visit_bounds(bounds, f);
            match overlap {
                Overlap::Region(bounds) => visit_bounds(bounds, f),
                Overlap::Index(o) => visit_operand(o, f),
            }
        }
        Rvalue::Mutate(_, place, operands, ..) => {
            f(place);
            visit_operands(operands, f);
        }
        Rvalue::FnValue(_)
        | Rvalue::ExternFn(_)
        | Rvalue::Callback(..)
        | Rvalue::Layout(..)
        | Rvalue::Cancelled(_)
        | Rvalue::Unwinding
        | Rvalue::UnwindingOwn
        | Rvalue::Restart(_)
        | Rvalue::Transfer(_)
        | Rvalue::OsrPoint => {}
    }
}

/// Where the check that follows the statement at `at` unwinds a panic to,
/// when one does: `asked = Unwinding` and a branch on it end the block
/// (15.9).
fn unwinds(block: &BlockData, at: usize) -> Option<BlockId> {
    let Some(Statement::Assign(asked, rvalue, _)) = block.stmts.get(at + 1) else { return None };
    if !matches!(**rvalue, Rvalue::Unwinding | Rvalue::UnwindingOwn) || at + 2 != block.stmts.len() {
        return None;
    }
    match &block.terminator {
        Terminator::Branch(Operand::Copy(condition), unwind, _) if condition == asked => Some(*unwind),
        _ => None,
    }
}

/// Whether arguments read an element by an index, which may panic.
fn indexed(arguments: &[Operand]) -> bool {
    arguments.iter().any(
        |argument| matches!(argument, Operand::Copy(place) if place.path.iter().any(|p| matches!(p, Proj::Index(..)))),
    )
}

/// Whether a parameter's assignment reads its argument by an index.
fn reads_index(statement: &Statement) -> bool {
    match statement {
        Statement::Assign(_, rvalue, _) => {
            matches!(&**rvalue, Rvalue::Use(argument) if indexed(std::slice::from_ref(argument)))
        }
        Statement::Lend(_, place) => place.path.iter().any(|p| matches!(p, Proj::Index(..))),
        _ => false,
    }
}

/// What a body costs on the ways that do not panic: its statements and
/// branches, and the values it allocates.
#[derive(Clone, Copy, Debug)]
struct Metrics {
    cost: usize,
    allocs: usize,
}

impl Metrics {
    fn of(body: &Body) -> Metrics {
        let warm = warm(body);
        let (mut cost, mut allocs) = (0, 0);
        for (block, is_warm) in body.blocks.iter().zip(warm) {
            if !is_warm {
                continue;
            }
            cost += block_cost(block);
            for statement in &block.stmts {
                if let Statement::Assign(_, rvalue, _) = statement
                    && is_alloc(rvalue)
                {
                    allocs += 1;
                }
            }
        }
        Metrics { cost, allocs }
    }
}

/// Whether a value is made on the heap or in a region.
fn is_alloc(rvalue: &Rvalue) -> bool {
    match rvalue {
        Rvalue::Array(..) | Rvalue::Concat(..) | Rvalue::Erase(..) => true,
        Rvalue::ArrayOp(
            crate::hir::ArrayOp::New
            | crate::hir::ArrayOp::WithCapacity
            | crate::hir::ArrayOp::Concat
            | crate::hir::ArrayOp::Repeat
            | crate::hir::ArrayOp::Join,
            ..,
        )
        | Rvalue::MapOp(crate::hir::MapOp::New, ..) => true,
        Rvalue::Call(Callee::Std(crate::hir::StdFn::Native(n)), _) => {
            crate::hir::NATIVES[*n as usize].makes_in_region()
        }
        _ => false,
    }
}

/// A function a trial may open, as it is when its callers are weighed.
struct CalleeSlot {
    body: Body,
    /// What it costs opened at a call that knows nothing, worked out once.
    base: std::sync::OnceLock<Metrics>,
    /// What it cost opened at calls that knew something, by what they knew,
    /// kept once for calls alike in every caller.
    tried: std::sync::Mutex<Vec<(Vec<ArgClue>, Metrics)>>,
}

impl CalleeSlot {
    fn new(body: &Body) -> CalleeSlot {
        CalleeSlot { body: body.clone(), base: std::sync::OnceLock::new(), tried: std::sync::Mutex::new(Vec::new()) }
    }

    fn base_metrics(&self, types: &crate::types::Types, loans: &[Vec<bool>]) -> Metrics {
        *self
            .base
            .get_or_init(|| evaluate_trial(&self.body, &vec![ArgClue::Param; self.body.params.len()], types, loans))
    }

    fn trial_metrics(&self, clues: &[ArgClue], types: &crate::types::Types, loans: &[Vec<bool>]) -> Metrics {
        let tried = || self.tried.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let find =
            |list: &[(Vec<ArgClue>, Metrics)]| list.iter().find(|(c, _)| c == clues).map(|&(_, metrics)| metrics);
        if let Some(metrics) = find(&tried()) {
            return metrics;
        }
        // Worked out without the lock, which a caller weighed on another
        // thread may take meanwhile for the same call: the first kept stays.
        let metrics = evaluate_trial(&self.body, clues, types, loans);
        let mut list = tried();
        find(&list).unwrap_or_else(|| {
            list.push((clues.to_vec(), metrics));
            metrics
        })
    }
}

/// Whether a trial may open a function: past `SMALL`, up to `TRIAL_CEILING`,
/// and of a shape inlining takes.
fn trial_eligible(body: &Body) -> bool {
    let c = cost(body);
    c > SMALL && c <= TRIAL_CEILING && never_inlined(body).is_none() && loans_misplaced(body).is_none()
}

/// What `elide` and `thread` fold of a body, done to it alone.
fn simplify_trial(body: &mut Body, types: &crate::types::Types, loans: &[Vec<bool>]) {
    crate::elide::elide_one(body, types, loans);
    crate::thread::thread_one(body, types);
}

/// What a call knows of an argument.
#[derive(Clone, PartialEq)]
enum ArgClue {
    Param,
    Const(Const),
    Variant(u32),
}

/// A call: its caller, the copy of inlined code its block is of, its place
/// and its callee, which tell it from another copy of the same call.
type CallSite = (usize, Option<u32>, Span, usize);

/// A caller's trials, and why the calls past its bound stay calls.
type Weighed = (Vec<Trial>, Vec<(CallSite, String)>);

/// The blocks a way from the entry reaches.
pub(crate) fn reachable(body: &Body) -> Vec<bool> {
    let mut reached = vec![false; body.blocks.len()];
    let mut stack = Vec::new();
    if !body.blocks.is_empty() {
        reached[0] = true;
        stack.push(0);
    }
    while let Some(b) = stack.pop() {
        for next in successors(&body.blocks[b].terminator) {
            if !reached[next] {
                reached[next] = true;
                stack.push(next);
            }
        }
    }
    reached
}

/// What `callee` costs opened at a call that knows `arg_clues`: a function
/// of one block that makes the arguments known and calls it, opened and
/// simplified.
fn evaluate_trial(callee: &Body, arg_clues: &[ArgClue], types: &crate::types::Types, lent: &[Vec<bool>]) -> Metrics {
    use crate::types::Ty;

    let mut locals: Vec<Ty> = Vec::new();
    let mut params: Vec<Local> = Vec::new();
    let mut loans: Vec<bool> = Vec::new();
    let mut stmts: Vec<Statement> = Vec::new();
    let mut call_args: Vec<Operand> = Vec::with_capacity(callee.params.len());

    let push_local = |locals: &mut Vec<Ty>, ty: Ty| -> Local {
        let local = Local(locals.len() as u32);
        locals.push(ty);
        local
    };

    for (idx, (&callee_param, clue)) in callee.params.iter().zip(arg_clues).enumerate() {
        let param_ty = callee.locals[callee_param.0 as usize];
        let is_loan = loan(callee, idx);
        match clue {
            ArgClue::Const(c) if !is_loan => {
                let local = push_local(&mut locals, param_ty);
                stmts.push(Statement::Assign(
                    Place::local(local),
                    Box::new(Rvalue::Use(Operand::Const(c.clone()))),
                    Span::default(),
                ));
                call_args.push(Operand::local(local));
            }
            ArgClue::Variant(tag) if !is_loan => {
                if let Some(variants) = types.variants(param_ty)
                    && let Some(payload_tys) = variants.get(*tag as usize)
                {
                    let mut payload = Vec::with_capacity(payload_tys.len());
                    for &ty in payload_tys {
                        let p = push_local(&mut locals, ty);
                        params.push(p);
                        loans.push(false);
                        payload.push(Operand::local(p));
                    }
                    let local = push_local(&mut locals, param_ty);
                    stmts.push(Statement::Assign(
                        Place::local(local),
                        Box::new(Rvalue::Variant(*tag, payload)),
                        Span::default(),
                    ));
                    call_args.push(Operand::local(local));
                } else {
                    let p = push_local(&mut locals, param_ty);
                    params.push(p);
                    loans.push(false);
                    call_args.push(Operand::local(p));
                }
            }
            _ => {
                let p = push_local(&mut locals, param_ty);
                params.push(p);
                loans.push(is_loan);
                call_args.push(Operand::local(p));
            }
        }
    }

    let sentinel = crate::hir::FnId(u32::MAX);
    let dest = push_local(&mut locals, callee.result);
    stmts.push(Statement::Assign(
        Place::local(dest),
        Box::new(Rvalue::Call(Callee::Fn(sentinel), call_args)),
        Span::default(),
    ));

    let (ret_local, terminator) = match crate::verify::nothing(types, callee.result) {
        true => (None, Terminator::Return(Operand::Const(Const::Unit))),
        false => (Some(dest), Terminator::Return(Operand::local(dest))),
    };

    let n_locals = locals.len();
    let wrapper = Body {
        name: format!("<trial:{}>", callee.name),
        notes: Vec::new(),
        remarks: Vec::new(),
        locals,
        framed: Vec::new(),
        names: vec![None; n_locals],
        scoped: Vec::new(),
        arguments: Vec::new(),
        split: Vec::new(),
        parts: Vec::new(),
        params,
        loans,
        takes: Vec::new(),
        inlined_takes: Vec::new(),
        ret: ret_local,
        result: callee.result,
        blocks: vec![BlockData { stmts, terminator }],
        osr: None,
        points: Vec::new(),
        origins: vec![Origin::Made(Vec::new(), 0); n_locals],
        pauses: Vec::new(),
        span: callee.span,
        starts: Vec::new(),
        loop_spans: Vec::new(),
        ways: Vec::new(),
        inlined: Vec::new(),
        scopes: vec![None],
        needs: callee.needs,
        widest: callee.widest,
        lasting: None,
        region: Vec::new(),
        loops: Vec::new(),
        copy_of: None,
        given: Vec::new(),
        region_calls: Vec::new(),
        growable: Vec::new(),
    };

    let Some(mut inlined) = inline_matching(&wrapper, |_, _, stmt| {
        matches!(stmt, Statement::Assign(_, r, _) if matches!(&**r, Rvalue::Call(Callee::Fn(id), _) if *id == sentinel))
            .then_some(callee)
    }) else {
        return Metrics::of(callee);
    };
    simplify_trial(&mut inlined, types, lent);
    Metrics::of(&inlined)
}

/// What a trial found at a call of a function past `SMALL`: the callee
/// opened at a call that knows nothing and at this one, simplified, and how
/// many loops hold the call.
struct Trial {
    caller: usize,
    block: usize,
    at: usize,
    callee: usize,
    scope: Option<u32>,
    span: Span,
    before: Metrics,
    after: Metrics,
    depth: usize,
}

impl Trial {
    /// What opening it saves: the statements the call's own code folds, and
    /// each allocation it drops, which costs more than a statement.
    fn buys(&self) -> usize {
        let dropped = self.before.allocs.saturating_sub(self.after.allocs);
        self.before.cost.saturating_sub(self.after.cost) + DROPPED * dropped
    }

    /// The statements opening it adds to its caller, as the trial measured
    /// them alone: what the caller gains is measured too, once its calls are
    /// opened together (`SLACK`).
    fn adds(&self) -> usize {
        self.after.cost
    }

    fn site(&self) -> CallSite {
        (self.caller, self.scope, self.span, self.callee)
    }

    /// Whether it is worth opening: what is left costs no more than what
    /// inlining takes anyway, or, in a loop, it saves more than it adds.
    fn pays(&self) -> bool {
        self.after.cost <= SMALL || (self.depth > 0 && self.buys() > self.adds())
    }
}

/// How many loops hold each block.
fn depths(body: &Body) -> Vec<usize> {
    let mut depth = vec![0; body.blocks.len()];
    for (_, inside) in crate::regions::loops(body) {
        for (block, within) in inside.into_iter().enumerate() {
            depth[block] += usize::from(within);
        }
    }
    depth
}

/// The order in which callers are weighed: a function after every function
/// it calls, so that a trial copies a callee whose own calls are decided; a
/// function in a cycle of calls takes the others as they are then.
fn callees_first(bodies: &[Body]) -> Vec<Vec<usize>> {
    let calls: Vec<Vec<usize>> = bodies
        .iter()
        .enumerate()
        .map(|(index, body)| {
            let mut callees: Vec<usize> = body
                .blocks
                .iter()
                .flat_map(|block| &block.stmts)
                .filter_map(|statement| match statement {
                    Statement::Assign(_, rvalue, _) => match &**rvalue {
                        Rvalue::Call(Callee::Fn(id), _) if id.0 as usize != index => Some(id.0 as usize),
                        _ => None,
                    },
                    _ => None,
                })
                .collect();
            callees.sort_unstable();
            callees.dedup();
            callees
        })
        .collect();
    // Each function's height: one more than its highest callee's, a callee
    // still being walked counting as none.
    const WALKING: usize = usize::MAX;
    let mut height: Vec<Option<usize>> = vec![None; bodies.len()];
    for root in 0..bodies.len() {
        if height[root].is_some() {
            continue;
        }
        let mut stack = vec![(root, 0usize)];
        height[root] = Some(WALKING);
        while let Some(&mut (function, ref mut next)) = stack.last_mut() {
            match calls[function].get(*next).copied() {
                Some(callee) => {
                    *next += 1;
                    if height[callee].is_none() {
                        height[callee] = Some(WALKING);
                        stack.push((callee, 0));
                    }
                }
                None => {
                    let highest =
                        calls[function].iter().filter_map(|&callee| height[callee].filter(|&h| h != WALKING)).max();
                    height[function] = Some(highest.map_or(0, |h| h + 1));
                    stack.pop();
                }
            }
        }
    }
    let mut levels: Vec<Vec<usize>> = Vec::new();
    for (function, height) in height.into_iter().enumerate() {
        let height = height.unwrap_or(0);
        if levels.len() <= height {
            levels.resize(height + 1, Vec::new());
        }
        levels[height].push(function);
    }
    levels
}

/// Weighs each call of a function past `SMALL`, up to `TRIAL_CEILING`, by
/// opening it alone with what the call site knows, as `thread` knows it: its
/// constant and variant arguments, simplified as `elide` and `thread` would.
/// A call is opened when it pays (`Trial::pays`); what it adds is bounded
/// for each caller and for the program (`CALLER_ROOM`, `PROGRAM_ROOM`), by
/// what the trials foresaw and again by what each caller grew once its calls
/// were opened and simplified, which the program's room is charged in the
/// order of the callers. Functions are weighed callees first; in each round,
/// the calls that save the most for what they add go first. The reason each
/// refused call stays a call is returned for its remark.
fn inline_by_trial(bodies: &mut [Body], types: &crate::types::Types, widths: &[u64]) -> HashMap<CallSite, String> {
    let mut refused: HashMap<CallSite, String> = HashMap::new();
    let total: usize = bodies.iter().map(cost).sum();
    // What each function takes lent, which opening a call does not change.
    let loans: &[Vec<bool>] = &bodies.iter().map(|body| body.loans.clone()).collect::<Vec<_>>();
    let mut program_room = room_for_program(total);
    let program_limit = program_room;
    // The functions a trial may open, made when a caller first calls them:
    // a function's body changes only when its own calls are opened, which
    // makes it again.
    let mut candidates: Vec<Option<CalleeSlot>> = (0..bodies.len()).map(|_| None).collect();
    let mut made = vec![false; bodies.len()];
    for callers in callees_first(bodies) {
        let mut wanted = vec![false; bodies.len()];
        for &caller in &callers {
            for statement in bodies[caller].blocks.iter().flat_map(|block| &block.stmts) {
                if let Statement::Assign(_, rvalue, _) = statement
                    && let Rvalue::Call(Callee::Fn(id), _) = &**rvalue
                    && id.0 as usize != caller
                {
                    wanted[id.0 as usize] = true;
                }
            }
        }
        let indices: Vec<usize> = (0..bodies.len()).filter(|&index| wanted[index] && !made[index]).collect();
        let slots: Vec<Option<CalleeSlot>> = crate::parallel::map(&indices, 16, |&index| {
            (widths[index] <= WIDE && trial_eligible(&bodies[index])).then(|| CalleeSlot::new(&bodies[index]))
        });
        for (index, slot) in indices.into_iter().zip(slots) {
            candidates[index] = slot;
            made[index] = true;
        }
        if !(0..bodies.len()).any(|index| wanted[index] && candidates[index].is_some()) {
            continue;
        }
        let tried: Vec<Weighed> =
            crate::parallel::map(&callers, 16, |&caller| trials(bodies, caller, &candidates, types, loans));
        let mut trials: Vec<Trial> = Vec::new();
        for (found, unweighed) in tried {
            trials.extend(found);
            refused.extend(unweighed);
        }
        // What saves the most for each statement it adds goes first; the
        // order of the code breaks ties, so that every build is the same.
        trials.sort_by(|a, b| {
            let (a_rate, b_rate) = (a.buys() * (b.adds() + 1), b.buys() * (a.adds() + 1));
            b_rate.cmp(&a_rate).then((a.caller, a.block, a.at).cmp(&(b.caller, b.block, b.at)))
        });
        // Each caller's room, and the program's: a caller's first call
        // opened takes `SLACK` of the program's too, which is as far as
        // what it grows may pass what its trials foresaw.
        let mut caller_room: HashMap<usize, usize> = HashMap::new();
        let mut foreseen_room = program_room;
        let mut accepted: std::collections::BTreeMap<usize, Vec<&Trial>> = std::collections::BTreeMap::new();
        for trial in &trials {
            let reserve = if accepted.contains_key(&trial.caller) { 0 } else { SLACK };
            let room = caller_room.entry(trial.caller).or_insert(CALLER_ROOM);
            let verdict = if !trial.pays() {
                // A trial's costs count the copies that pass the arguments in
                // and the result out, which the body's own cost does not:
                // the reason names them, so that its figures add up.
                Err(match trial.depth {
                    0 => format!(
                        "its body costs {}, more than the {SMALL} inlining takes, and {}: out of a loop, a call is \
                         opened only when what is left costs {SMALL} or less",
                        cost(&bodies[trial.callee]),
                        match trial.after.cost < trial.before.cost {
                            true => format!(
                                "opened with the copies of its arguments and result, it would cost {} at a call that \
                                 knows nothing and {} here",
                                trial.before.cost, trial.after.cost
                            ),
                            false => "what this call knows of its arguments folds none of it".to_string(),
                        }
                    ),
                    _ => format!(
                        "its body costs {}, more than the {SMALL} inlining takes, and opened here with the copies of \
                         its arguments and result it would add {} statements and save {}{}: in a loop, a call is \
                         opened when what is left costs {SMALL} or less, or when it saves more than it adds",
                        cost(&bodies[trial.callee]),
                        trial.adds(),
                        trial.before.cost.saturating_sub(trial.after.cost),
                        match trial.before.allocs.saturating_sub(trial.after.allocs) {
                            0 => String::new(),
                            1 => format!(" and an allocation, which counts as {DROPPED}"),
                            dropped => format!(" and {dropped} allocations, each counted as {DROPPED}"),
                        }
                    ),
                })
            } else if trial.adds() > *room {
                Err(format!(
                    "opened here it would add {} statements, and `{}` may gain only {} more by opening calls: \
                     split into smaller functions, each has room of its own",
                    trial.adds(),
                    bodies[trial.caller].name,
                    room
                ))
            } else if trial.adds() + reserve > foreseen_room {
                Err(format!(
                    "opened here it would add {} statements, past what is left of the {program_limit} the program \
                     may gain by opening calls, which goes first to the functions this one calls, then to the \
                     calls that save the most for what they add",
                    trial.adds()
                ))
            } else {
                Ok(())
            };
            match verdict {
                Ok(()) => {
                    *room -= trial.adds();
                    foreseen_room -= trial.adds() + reserve;
                    accepted.entry(trial.caller).or_default().push(trial);
                }
                Err(why) => {
                    refused.insert(trial.site(), why);
                }
            }
        }
        let openings: Vec<(usize, Vec<&Trial>)> = accepted.into_iter().collect();
        // Each caller with its calls opened and simplified, as `elide` and
        // `thread` would after, so that a caller of this one weighs it by
        // what it is, and what that grew it by, against it simplified alone.
        let opened: Vec<Option<(Body, usize)>> = crate::parallel::map(&openings, 16, |(caller, sites)| {
            let caller_body = &bodies[*caller];
            let places: HashSet<(usize, usize)> = sites.iter().map(|trial| (trial.block, trial.at)).collect();
            let mut inlined = inline_matching(caller_body, |b, at, statement| {
                if !places.contains(&(b, at)) {
                    return None;
                }
                let Statement::Assign(_, rvalue, _) = statement else { return None };
                let Rvalue::Call(Callee::Fn(id), _) = &**rvalue else { return None };
                candidates[id.0 as usize].as_ref().map(|slot| &slot.body)
            })?;
            simplify_trial(&mut inlined, types, loans);
            let mut alone = caller_body.clone();
            simplify_trial(&mut alone, types, loans);
            let grown = cost(&inlined).saturating_sub(cost(&alone));
            Some((inlined, grown))
        });
        // What each caller grew is what the program's room is charged, in
        // the order of the callers; one that grew past what its trials
        // foresaw keeps its old body.
        for ((caller, sites), opened) in openings.iter().zip(opened) {
            let Some((body, grown)) = opened else { continue };
            let foreseen: usize = sites.iter().map(|trial| trial.adds()).sum();
            let allowed = growth_allowed(foreseen);
            let name = &bodies[*caller].name;
            let why = (grown > allowed).then(|| match sites.len() {
                1 => format!(
                    "opened here it would grow `{name}` by {grown} statements, past the {allowed} its trial allows: \
                     in `{name}` it folds less than in a function of its own"
                ),
                n => format!(
                    "opened here with the {} other calls `{name}` would open, they would grow it by {grown} \
                     statements, past the {allowed} their trials allow: in `{name}` they fold less than each in a \
                     function of its own",
                    n - 1
                ),
            });
            match why {
                Some(why) => {
                    crate::mir_text::note(&mut bodies[*caller], "inline", || format!("trial inline: kept: {why}"));
                    for trial in sites {
                        refused.insert(trial.site(), why.clone());
                    }
                }
                None => {
                    program_room -= grown;
                    let mut body = body;
                    crate::mir_text::note(&mut body, "inline", || {
                        format!(
                            "trial inline: {} calls opened, {grown} statements gained of {foreseen} foreseen",
                            sites.len()
                        )
                    });
                    bodies[*caller] = body;
                    candidates[*caller] = None;
                    made[*caller] = false;
                }
            }
        }
    }
    refused
}

/// What a program may gain by opening calls past `SMALL`, by what it costs.
fn room_for_program(total: usize) -> usize {
    PROGRAM_ROOM.max(total / PROGRAM_SHARE)
}

/// What a caller may grow by once its calls are opened, by what their
/// trials foresaw.
fn growth_allowed(foreseen: usize) -> usize {
    (foreseen + SLACK).min(CALLER_ROOM)
}

/// The trials of one caller's calls of functions past `SMALL`, the first
/// `TRIALS` of them in the order of its blocks, and why the others stay
/// calls. A live build, whose frames move to new code at its points
/// (toolchain 7.10), is a debug build and is never weighed.
fn trials(
    bodies: &[Body],
    index: usize,
    candidates: &[Option<CalleeSlot>],
    types: &crate::types::Types,
    loans: &[Vec<bool>],
) -> Weighed {
    let caller = &bodies[index];
    let candidate = |rvalue: &Rvalue| match rvalue {
        Rvalue::Call(Callee::Fn(id), args) if id.0 as usize != index => candidates[id.0 as usize]
            .as_ref()
            .filter(|slot| fits(&slot.body, caller) && args.len() == slot.body.params.len())
            .map(|slot| (id.0 as usize, slot)),
        _ => None,
    };
    let calls =
        |statement: &Statement| matches!(statement, Statement::Assign(_, rvalue, _) if candidate(rvalue).is_some());
    if !caller.blocks.iter().flat_map(|block| &block.stmts).any(calls) {
        return (Vec::new(), Vec::new());
    }
    let known = crate::thread::known_arguments(caller, types, calls);
    let mut sites: Vec<(usize, usize)> = known.keys().copied().collect();
    sites.sort_unstable();
    let depth = depths(caller);
    let (mut found, mut unweighed) = (Vec::new(), Vec::new());
    for (b, at) in sites {
        let Statement::Assign(_, rvalue, span) = &caller.blocks[b].stmts[at] else { continue };
        let Some((callee, info)) = candidate(rvalue) else { continue };
        let clues: Vec<ArgClue> = known[&(b, at)]
            .iter()
            .enumerate()
            .map(|(p_idx, fact)| match fact {
                _ if loan(&info.body, p_idx) => ArgClue::Param,
                Some(crate::thread::Fact::Const(c)) => ArgClue::Const(c.clone()),
                Some(crate::thread::Fact::Variant(tag)) => ArgClue::Variant(*tag),
                None => ArgClue::Param,
            })
            .collect();
        if clues.iter().all(|c| matches!(c, ArgClue::Param)) {
            continue;
        }
        let site = (index, caller.scope(b), *span, callee);
        if found.len() == TRIALS {
            unweighed.push((
                site,
                format!(
                    "`{}` weighs only its first {TRIALS} calls by trial: split into smaller functions, each \
                     weighs its own",
                    caller.name
                ),
            ));
            continue;
        }
        found.push(Trial {
            caller: index,
            block: b,
            at,
            callee,
            scope: site.1,
            span: *span,
            before: info.base_metrics(types, loans),
            after: info.trial_metrics(&clues, types, loans),
            depth: depth[b],
        });
    }
    (found, unweighed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_caller_grows_by_its_forecast_and_the_slack_but_never_past_its_room() {
        assert_eq!(growth_allowed(29), 37);
        assert_eq!(growth_allowed(116), 124);
        assert_eq!(growth_allowed(120), 124);
    }

    #[test]
    fn a_large_program_may_gain_a_fiftieth_of_its_cost() {
        assert_eq!(room_for_program(1_000), 1024);
        assert_eq!(room_for_program(51_200), 1024);
        assert_eq!(room_for_program(102_400), 2048);
    }

    /// Lowering reads a loan used as an index into a local of its own, so
    /// no program reaches the rule: a body that indexes by the loan itself,
    /// which would index by the caller's place once opened, is refused.
    #[test]
    fn a_body_that_indexes_by_a_loan_is_not_opened() {
        let dir = std::env::temp_dir().join(format!("tondo-inline-loan-index-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("main.to");
        let source = "fn element(at: var Int, xs: Array[Int]): Int {\n    xs[at]\n}\n\n\
            fn main() {\n    var at = 0\n    let _ = element(var at, [1])\n}\n";
        std::fs::write(&path, source).unwrap();
        let analysis = crate::driver::analyze(&path).unwrap();
        let bodies = crate::lower::lower(analysis.program.as_ref().unwrap(), false, false, None);
        let _ = std::fs::remove_dir_all(&dir);
        let mut body = bodies.into_iter().find(|body| body.name.ends_with("element")).unwrap();
        assert_eq!(loans_misplaced(&body), None, "lowering reads the loan before it indexes");
        let at = body.params[0];
        let mut indexes = 0;
        for statement in body.blocks.iter_mut().flat_map(|block| &mut block.stmts) {
            visit_statement(statement, &mut |place: &mut Place| {
                for projection in &mut place.path {
                    if let Proj::Index(index, _) = projection {
                        *index = at;
                        indexes += 1;
                    }
                }
            });
        }
        assert_eq!(indexes, 1);
        assert!(loans_misplaced(&body).is_some());
    }
}
