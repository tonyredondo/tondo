//! References an owner gives up, taken instead of counted again: after
//! inlining, a value read out of a local that owns it, as a match binds a
//! payload or a call's result is unwrapped, is retained for where it goes,
//! and the local is released later with nothing having read that part of
//! it since. The retain becomes a move: the part is zeroed in the local,
//! which then releases the rest, and the copy keeps the local's reference.
//! A string decoded from an event went through three atomic operations;
//! now it is moved.
//!
//! The local must own what it holds: neither a parameter, which is the
//! caller's, nor the result, nor what a binding borrows or lends; and on
//! every way on, before the function returns or the part is written, the
//! local is released whole or by a part that holds this one. Nothing on
//! the way may read the part, which is zero then.
//!
//! A value whose end others see, as a channel's end or a file, ends where
//! its last owner's scope does (8.10, 16.8), and a move must not end it
//! before: a copy in an inner block, or that of a `ref` binding, would.
//! Such a one moves only when the copy still holds it where the local is
//! released, or when all that runs between the two ends is what nobody sees.

use crate::mir::*;

/// How far a way is followed, in statements, before giving up.
const REACH: usize = 4000;

pub fn moves(bodies: &mut [Body], types: &crate::types::Types, sources: &crate::source::SourceMap) {
    crate::parallel::each_mut(bodies, |body| {
        moves_in(body, types);
        // The calls inlined from the standard library, whose bindings a dump
        // of the program's own code need not show.
        let standard: Vec<bool> =
            body.inlined.iter().map(|call| sources.file_of(call.span.start).logical.starts_with("<std>/")).collect();
        drop_empty_values(body, types, &standard);
    });
}

fn moves_in(body: &mut Body, types: &crate::types::Types) {
    if !body.blocks.iter().flat_map(|block| &block.stmts).any(|s| matches!(s, Statement::Retain(_))) {
        return;
    }
    // What is not the function's own to give up: a parameter it borrows,
    // not one it takes (`takes`), and its result.
    let mut foreign = vec![false; body.locals.len()];
    for (at, local) in body.params.iter().enumerate() {
        foreign[local.0 as usize] = !body.takes.get(at).copied().unwrap_or(false);
    }
    if let Some(ret) = body.ret {
        foreign[ret.0 as usize] = true;
    }
    for statement in body.blocks.iter().flat_map(|block| &block.stmts) {
        match statement {
            Statement::Lend(alias, place) => {
                foreign[alias.0 as usize] = true;
                foreign[place.local.0 as usize] = true;
            }
            Statement::LendAt(alias, _) => foreign[alias.0 as usize] = true,
            _ => {}
        }
    }
    for block in 0..body.blocks.len() {
        for at in 0..body.blocks[block].stmts.len() {
            let Statement::Retain(place) = &body.blocks[block].stmts[at] else { continue };
            let Some(source) = copied_from(&body.blocks[block].stmts[..at], place) else { continue };
            if foreign[source.local.0 as usize] || !exact(&source) {
                continue;
            }
            let outlives = types.holds_outside(body.place_ty(types, &source)).then_some(place);
            if !given_up(body, types, block, at, &source, outlives) {
                continue;
            }
            body.blocks[block].stmts[at] = Statement::Moved(source);
        }
    }
    drop_released_moves(body, types);
}

/// Whether a statement reads, writes or lets go of `local` or a part of it.
fn names(statement: &Statement, local: Local) -> bool {
    let (mut used, mut defined) = (Vec::new(), Vec::new());
    statement_locals(statement, &mut used, &mut defined);
    used.contains(&local) || defined.contains(&local)
}

/// A place reached only through fields and variants, which a zero written
/// there leaves the rest of the local's value as it was.
fn exact(place: &Place) -> bool {
    place.path.iter().all(|projection| matches!(projection, Proj::Field(_) | Proj::Variant(..)))
}

/// Where the value retained at `place` was read from, by the statement
/// before that made it, with nothing in between naming either local.
fn copied_from(before: &[Statement], place: &Place) -> Option<Place> {
    for (at, statement) in before.iter().enumerate().rev() {
        if let Statement::Assign(target, value, _) = statement
            && target.path.is_empty()
            && target.local == place.local
        {
            let operand = match (&**value, &place.path[..]) {
                (Rvalue::Use(operand), []) => operand,
                (Rvalue::Variant(variant, operands), [Proj::Variant(of, index)]) if variant == of => {
                    operands.get(*index as usize)?
                }
                (Rvalue::Aggregate(operands), [Proj::Field(index)]) => operands.get(*index as usize)?,
                _ => return None,
            };
            let Operand::Copy(source) = operand else { return None };
            let untouched = !before[at + 1..].iter().any(|statement| names(statement, source.local));
            return (source.local != place.local && untouched).then(|| source.clone());
        }
        if names(statement, place.local) {
            return None;
        }
    }
    None
}

/// Whether `part` covers `place`: the same place, or one inside it.
fn covers(part: &Place, place: &Place) -> bool {
    part.local == place.local && place.path.starts_with(&part.path)
}

/// Whether two places may share memory: one inside the other, or in two
/// variants of one enum, whose payloads overlap.
fn overlap(a: &Place, b: &Place) -> bool {
    if a.local != b.local {
        return false;
    }
    for (x, y) in a.path.iter().zip(&b.path) {
        match (x, y) {
            (Proj::Field(i), Proj::Field(j)) if i != j => return false,
            (Proj::Variant(v, i), Proj::Variant(w, j)) if v == w && i != j => return false,
            _ => {}
        }
    }
    true
}

/// How the count that a copy took stands, on a way from it, for a value
/// whose end others see.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Count {
    /// Nothing named the copy yet, so it has it.
    Untouched,
    /// A call may have taken it, which nothing says, and the value ended
    /// there: the copy has it still if a way from here lets go of it.
    Read,
    /// The copy was released, and the local was not yet.
    Ended,
    /// The local was released after a `Read`.
    Alone,
}

/// Where a way from the retain is: a block, the statement it goes on from,
/// where `source` is held, and how the copy's count stands, with the places
/// of the copy, where it was made and what was made of it.
type Way = (usize, usize, Place, Option<(Count, Vec<Place>)>);

/// Whether, on every way on from the retain at `at` in `block`, `source`
/// is released, by itself or a place that holds it, before anything reads
/// it, writes it or the function returns. A local copied whole into
/// another that then takes its place, as `x = Variant(x, y)` keeps the old
/// value of `x` to release it once the new one is in, hands the value on:
/// what is followed then is that other local. Of a value whose end others
/// see, given with its copy, that end must not come before either.
fn given_up(
    body: &Body,
    types: &crate::types::Types,
    block: usize,
    at: usize,
    source: &Place,
    copy: Option<&Place>,
) -> bool {
    // Each way once, those it came from, those where a call may have taken
    // the copy's count, and those that show that none did.
    let mut ways: Vec<Way> =
        vec![(block, at + 1, source.clone(), copy.map(|copy| (Count::Untouched, vec![copy.clone()])))];
    let mut known: std::collections::HashMap<Way, usize> = std::collections::HashMap::new();
    let (mut from, mut asks, mut shows) = (vec![Vec::new()], Vec::new(), Vec::new());
    let mut steps = 0;
    let mut now = 0;
    'ways: while let Some((block, start, mut source, mut count)) = ways.get(now).cloned() {
        let way = now;
        now += 1;
        let data = &body.blocks[block];
        for (index, statement) in data.stmts.iter().enumerate().skip(start) {
            steps += 1;
            if steps > REACH {
                return false;
            }
            if let Some((count, copies)) = &mut count {
                let did = copy_step(body, types, statement, copies);
                match (*count, did) {
                    (Count::Alone, Step::Released) => {
                        shows.push(way);
                        continue 'ways;
                    }
                    (Count::Alone, Step::Conflict) => {
                        asks.push(way);
                        continue 'ways;
                    }
                    (Count::Alone, Step::Unrelated | Step::Read) => continue,
                    (Count::Ended, _) if !releases(statement, &source) && !unseen(body, types, statement) => {
                        return false;
                    }
                    (Count::Ended, _) => {}
                    (_, Step::Released) => {
                        shows.push(way);
                        *count = Count::Ended;
                    }
                    (_, Step::Conflict) => return false,
                    (_, Step::Read) => *count = Count::Read,
                    (_, Step::Unrelated) => {}
                }
            }
            if let Some(holder) = handed_on(&data.stmts[index..], &source) {
                source = holder;
                continue;
            }
            match (step(statement, &source), &mut count) {
                (Step::Released, Some((count @ Count::Read, _))) => *count = Count::Alone,
                (Step::Released, _) => continue 'ways,
                (Step::Conflict | Step::Read, _) => return false,
                (Step::Unrelated, _) => {}
            }
        }
        let stands = count.as_ref().map(|(count, _)| *count);
        let alone = stands == Some(Count::Alone);
        let mut read = false;
        crate::inline::visit_terminator(&mut data.terminator.clone(), &mut |place: &mut Place| {
            read |= !alone && overlap(place, &source);
            // An index out of bounds panics with the value ended.
            read |= stands == Some(Count::Ended) && place.path.iter().any(|p| matches!(p, Proj::Index(..)));
        });
        if read {
            return false;
        }
        // Nothing runs where a `match` that covers every case takes none of
        // them, so it has nothing to show. After a call that never returns,
        // the block of the call has.
        let never = matches!(data.terminator, Terminator::Unreachable) && data.stmts.is_empty();
        if matches!(stands, Some(Count::Read | Count::Alone)) && !never {
            asks.push(way);
        }
        match &data.terminator {
            // The copy's count is what the function gives.
            Terminator::Return(Operand::Copy(place))
                if alone && count.iter().any(|(_, copies)| copies.iter().any(|copy| covers(place, copy))) =>
            {
                shows.push(way);
            }
            Terminator::Return(_) if alone => {}
            // Its reference would leave with the function, or the local
            // never owned one.
            Terminator::Return(_) => return false,
            // The value ended before the panic that others hear of.
            Terminator::Panic { .. } if stands == Some(Count::Ended) => return false,
            terminator => {
                for to in successors(terminator) {
                    let next = (to, 0, source.clone(), count.clone());
                    match known.get(&next) {
                        // It may go round for ever, with the value ended.
                        Some(_) if stands == Some(Count::Ended) => return false,
                        Some(&next) => from[next].push(way),
                        None => {
                            known.insert(next.clone(), ways.len());
                            ways.push(next);
                            from.push(vec![way]);
                        }
                    }
                }
            }
        }
    }
    // A count is there or not at a place of the code, whichever way led to
    // it: one way on that lets go of it shows that it was.
    let mut shown = vec![false; ways.len()];
    while let Some(way) = shows.pop() {
        if !std::mem::replace(&mut shown[way], true) {
            shows.extend(&from[way]);
        }
    }
    asks.iter().all(|&way| shown[way])
}

/// What a statement does with the count that one of `copies` has, which are
/// the places of one value: nothing, though it may read it; lets go of it, or
/// gives it to what is followed no more; or something else, as a loan of the
/// copy or a write of it, after which it may be gone. What takes a copy whole
/// is one from then on, or holds it, unless it counts it for itself.
fn copy_step(body: &Body, types: &crate::types::Types, statement: &Statement, copies: &mut Vec<Place>) -> Step {
    let named = |place: &Place, copies: &[Place]| copies.iter().any(|copy| overlap(place, copy));
    match statement {
        Statement::Release(place) if copies.iter().any(|copy| covers(place, copy)) => return Step::Released,
        Statement::Retain(place) => {
            if copies.len() > 1 {
                copies.retain(|copy| copy != place);
            }
            return Step::Unrelated;
        }
        Statement::Moved(place) if copies.iter().any(|copy| !covers(place, copy)) => {
            copies.retain(|copy| !covers(place, copy));
            return if named(place, copies) { Step::Conflict } else { Step::Unrelated };
        }
        _ if !copies.iter().any(|copy| names(statement, copy.local)) => return Step::Unrelated,
        _ => {}
    }
    let Statement::Assign(target, value, _) = statement else { return Step::Conflict };
    // A part whose end nobody sees may change.
    if named(target, copies) && types.holds_outside(body.place_ty(types, target)) {
        return Step::Conflict;
    }
    let part = |projection: Proj| {
        let mut path = target.path.clone();
        path.push(projection);
        Place { local: target.local, path }
    };
    let made: Vec<(&Operand, Place)> = match &**value {
        Rvalue::Use(operand) | Rvalue::Erase(operand, _, false) => vec![(operand, target.clone())],
        Rvalue::Array(operands, counted) => {
            let given = operands.iter().zip(counted).filter(|&(_, &counted)| !counted);
            given.map(|(operand, _)| (operand, target.clone())).collect()
        }
        Rvalue::Aggregate(operands) => (0..).zip(operands).map(|(at, o)| (o, part(Proj::Field(at)))).collect(),
        Rvalue::Variant(of, operands) => (0..).zip(operands).map(|(at, o)| (o, part(Proj::Variant(*of, at)))).collect(),
        Rvalue::Select(..) => return Step::Conflict,
        Rvalue::Mutate(_, of, ..) | Rvalue::AssignSlice(of, ..) if named(of, copies) => return Step::Conflict,
        _ => Vec::new(),
    };
    let new = exact(target) && !named(target, copies);
    for (operand, holder) in made {
        if let Operand::Copy(from) = operand
            && new
            && copies.iter().any(|copy| covers(from, copy))
        {
            copies.push(holder);
        }
    }
    Step::Read
}

/// Whether a statement is the release of `source`, or of what holds it.
fn releases(statement: &Statement, source: &Place) -> bool {
    matches!(step(statement, source), Step::Released)
}

/// Whether nobody sees when a statement runs: it cannot panic, as a caller's
/// `defer` would run, and it computes, or lets go of what only takes memory.
fn unseen(body: &Body, types: &crate::types::Types, statement: &Statement) -> bool {
    if crate::lower::may_panic(types, &|place| body.place_ty(types, place), statement) {
        return false;
    }
    match statement {
        Statement::Assign(_, value, _) => crate::pairs::plain(body, types, value),
        Statement::Release(place) => !types.holds_outside(body.place_ty(types, place)),
        Statement::Retain(_) | Statement::Moved(_) | Statement::Clear(_) => true,
        _ => false,
    }
}

/// Where `source` is held once the first of `statements` copies its local
/// whole into another and the next statement naming its local writes it
/// whole without reading it, as `old = x; x = new; release old` does: its
/// old value, and the part `source` names, are the other local's from then
/// on.
fn handed_on(statements: &[Statement], source: &Place) -> Option<Place> {
    let Statement::Assign(target, value, _) = &statements[0] else { return None };
    let Rvalue::Use(Operand::Copy(from)) = &**value else { return None };
    if !from.path.is_empty() || !target.path.is_empty() || from.local != source.local || target.local == source.local {
        return None;
    }
    let names = |statement: &Statement| {
        let (mut used, mut defined) = (Vec::new(), Vec::new());
        statement_locals(statement, &mut used, &mut defined);
        (used.contains(&source.local), defined.contains(&source.local))
    };
    let next = statements[1..].iter().find(|statement| names(statement) != (false, false))?;
    match names(next) {
        (false, true) => Some(Place { local: target.local, path: source.path.clone() }),
        _ => None,
    }
}

enum Step {
    Released,
    Read,
    Conflict,
    Unrelated,
}

/// What a statement does with `source`, zeroed after the move.
fn step(statement: &Statement, source: &Place) -> Step {
    match statement {
        Statement::Release(place) if covers(place, source) => return Step::Released,
        // Zeroing it again changes nothing.
        Statement::Moved(place) if overlap(place, source) => return Step::Unrelated,
        // A tag is not the payload moved out of it.
        Statement::Assign(target, value, _) if matches!(&**value, Rvalue::Discriminant(of) if !covers(source, of)) => {
            return if overlap(target, source) { Step::Conflict } else { Step::Unrelated };
        }
        _ => {}
    }
    let mut conflict = false;
    let mut statement = statement.clone();
    crate::inline::visit_statement(&mut statement, &mut |place: &mut Place| {
        if overlap(place, source) {
            conflict = true;
        }
    });
    let cleared = matches!(statement, Statement::Clear(local) if local == source.local);
    if conflict || cleared { Step::Conflict } else { Step::Unrelated }
}

/// A temporary only ever made of variants that hold nothing to release, and
/// then released, with nothing reading it: as inlining leaves the result of
/// `math.checkedSqrt(x)`, `Float ! MathError`, whose error may hold a text, after
/// `??` took its value from where it was made. Its releases, which
/// read its tag to find nothing to free, and what it is made of, go.
fn drop_empty_values(body: &mut Body, types: &crate::types::Types, standard: &[bool]) {
    let count = body.locals.len();
    // Where each local is named, and whether a terminator names it.
    let mut named: Vec<Vec<(usize, usize)>> = vec![Vec::new(); count];
    let mut in_terminator = vec![false; count];
    for (block, data) in body.blocks.iter().enumerate() {
        for (at, statement) in data.stmts.iter().enumerate() {
            let (mut used, mut defined) = (Vec::new(), Vec::new());
            statement_locals(statement, &mut used, &mut defined);
            used.extend(defined);
            used.sort_by_key(|local| local.0);
            used.dedup();
            for local in used {
                named[local.0 as usize].push((block, at));
            }
        }
        let mut used = Vec::new();
        terminator_uses(&data.terminator, &mut used);
        for local in used {
            in_terminator[local.0 as usize] = true;
        }
    }
    // The program's own bindings stay, as a dump shows them, those of its
    // code inlined here too, and so do what the function is given and
    // gives. One of the standard library's code inlined here that nothing
    // writes then, a dump leaves out, as an argument the inliner found
    // unused.
    let mut kept = vec![false; count];
    for local in body.params.iter().chain(&body.ret).chain(&body.framed) {
        kept[local.0 as usize] = true;
    }
    for (local, _, scope) in &body.scoped {
        if !standard.get(*scope as usize).copied().unwrap_or(false) {
            kept[local.0 as usize] = true;
        }
    }
    for (index, name) in body.names.iter().enumerate() {
        kept[index] |= name.is_some();
    }
    let free = |local: usize| !kept[local] && !in_terminator[local];
    fn statement(body: &Body, (block, at): (usize, usize)) -> &Statement {
        &body.blocks[block].stmts[at]
    }
    // A temporary named, besides at `held`, only where it is made of a
    // variant without anything: the one thing another variant holds.
    let bare = |body: &Body, local: usize, held: (usize, usize)| {
        free(local)
            && named[local].iter().filter(|&&at| at == held).count() == 1
            && named[local].iter().filter(|&&at| at != held).count() >= 1
            && named[local].iter().filter(|&&at| at != held).all(|&at| match statement(body, at) {
                Statement::Assign(place, rvalue, _) => {
                    *place == Place::local(Local(local as u32))
                        && matches!(&**rvalue, Rvalue::Variant(_, operands) if operands.is_empty())
                }
                _ => false,
            })
    };
    let mut gone: Vec<(usize, usize)> = Vec::new();
    for local in 0..count {
        let ty = body.locals[local];
        if !free(local) || !types.needs_drop(ty) || named[local].is_empty() {
            continue;
        }
        let mut parts = Vec::new();
        let empty = named[local].iter().all(|&at| match statement(body, at) {
            Statement::Release(place) => *place == Place::local(Local(local as u32)),
            Statement::Assign(place, rvalue, _) if *place == Place::local(Local(local as u32)) => {
                let Rvalue::Variant(_, operands) = &**rvalue else { return false };
                operands.iter().all(|operand| match operand {
                    Operand::Const(_) => true,
                    Operand::Copy(place) if !place.path.is_empty() => false,
                    Operand::Copy(place) if !types.needs_drop(body.locals[place.local.0 as usize]) => true,
                    Operand::Copy(place) => {
                        let part = place.local.0 as usize;
                        let ok = part != local && bare(body, part, at);
                        if ok {
                            parts.push(part);
                        }
                        ok
                    }
                })
            }
            _ => false,
        });
        if !empty {
            continue;
        }
        gone.extend(named[local].iter().copied());
        for part in parts {
            gone.extend(named[part].iter().copied().filter(
                |&at| matches!(statement(body, at), Statement::Assign(place, ..) if place.local.0 as usize == part),
            ));
        }
    }
    if gone.is_empty() {
        return;
    }
    gone.sort_unstable();
    gone.dedup();
    for &(block, at) in gone.iter().rev() {
        body.blocks[block].stmts.remove(at);
    }
    crate::mir_text::note(body, "moves", || {
        format!("dropped {} statements of values with nothing to release", gone.len())
    });
}

/// Whether `place` is the only field of an enum variant (including `Option`
/// and `Result`) or of a record/tuple that needs dropping, so moving it leaves
/// releasing the whole local as a no-op. A field in a box, as one of a
/// recursive type, leaves its box behind.
fn sole_counted_part(types: &crate::types::Types, local_ty: crate::types::Ty, path: &[Proj]) -> bool {
    let container = types.repr(local_ty);
    let sole = |fields: &[crate::types::Ty], index: u32| {
        fields.get(index as usize).is_some_and(|&ty| !types.is_boxed(container, ty))
            && fields.iter().enumerate().all(|(i, &ty)| i == index as usize || !types.needs_drop(ty))
    };
    match path {
        [Proj::Variant(variant, field_index)] => {
            let Some(variants) = types.variants(local_ty) else { return false };
            variants.get(*variant as usize).is_some_and(|fields| sole(fields, *field_index))
        }
        [Proj::Field(field_index)] => types.components(local_ty).is_some_and(|fields| sole(&fields, *field_index)),
        _ => false,
    }
}

/// Whether `local` is never read, modified in part, retained, released or lent
/// on any forward path from `(block, from)` before being overwritten whole or
/// cleared.
fn dead_after(body: &Body, block: usize, from: usize, local: Local) -> bool {
    let mut seen = vec![false; body.blocks.len()];
    let mut work = vec![(block, from)];
    while let Some((b, start)) = work.pop() {
        let data = &body.blocks[b];
        let mut overwritten = false;
        for statement in data.stmts.iter().skip(start) {
            let (mut used, mut defined) = (Vec::new(), Vec::new());
            statement_locals(statement, &mut used, &mut defined);
            if matches!(statement, Statement::Clear(cleared) if *cleared == local) {
                overwritten = true;
                break;
            }
            if let Statement::Assign(target, _, _) = statement
                && target.local == local
                && target.path.is_empty()
                && !used.contains(&local)
            {
                overwritten = true;
                break;
            }
            if used.contains(&local) || defined.contains(&local) {
                return false;
            }
        }
        if overwritten {
            continue;
        }
        let mut used = Vec::new();
        terminator_uses(&data.terminator, &mut used);
        if used.contains(&local) {
            return false;
        }
        for next in successors(&data.terminator) {
            if !seen[next] {
                seen[next] = true;
                work.push((next, 0));
            }
        }
    }
    true
}

/// Drops releases of locals whose whole value or sole counted part has already
/// been moved out (or cleared) on every reachable path to the release, and
/// drops zeroing moves whose local is dead on every path forward.
fn drop_released_moves(body: &mut Body, types: &crate::types::Types) {
    // First keep the exact whole-local same-block removal (so dead single-use
    // whole-local moves + releases disappear together cleanly).
    for block in 0..body.blocks.len() {
        let mut at = 0;
        while at < body.blocks[block].stmts.len() {
            let statements = &body.blocks[block].stmts;
            let Statement::Moved(place) = &statements[at] else {
                at += 1;
                continue;
            };
            let local = place.local;
            let release = statements[at + 1..]
                .iter()
                .position(|statement| names(statement, local))
                .map(|index| at + 1 + index)
                .filter(|&index| matches!(&statements[index], Statement::Release(r) if *r == Place::local(local)));
            let elsewhere = |body: &Body, release: usize| {
                body.blocks.iter().enumerate().any(|(index, data)| {
                    let statements = if index == block { &data.stmts[release + 1..] } else { &data.stmts[..] };
                    let mut used = Vec::new();
                    terminator_uses(&data.terminator, &mut used);
                    used.contains(&local) || statements.iter().any(|statement| names(statement, local))
                })
            };
            match release {
                Some(release) if place.path.is_empty() && !elsewhere(body, release) => {
                    body.blocks[block].stmts.remove(release);
                    body.blocks[block].stmts.remove(at);
                }
                _ => at += 1,
            }
        }
    }

    // Forward must-analysis across reachable blocks: a bit is set when every
    // reachable path to this point has moved out the local's whole value or
    // sole counted part (or cleared it) without writing it since.
    let count = body.locals.len();
    if count == 0 || body.blocks.is_empty() {
        return;
    }
    let mut tracked = vec![true; count];
    for &param in &body.params {
        tracked[param.0 as usize] = false;
    }
    if let Some(ret) = body.ret {
        tracked[ret.0 as usize] = false;
    }
    for (i, &ty) in body.locals.iter().enumerate() {
        if !types.needs_drop(ty) {
            tracked[i] = false;
        }
    }
    let mut any_moved = false;
    for data in &body.blocks {
        for statement in &data.stmts {
            match statement {
                Statement::Lend(alias, place) => {
                    tracked[alias.0 as usize] = false;
                    tracked[place.local.0 as usize] = false;
                }
                Statement::LendAt(alias, _) => tracked[alias.0 as usize] = false,
                Statement::DeferPush(_, place) => tracked[place.local.0 as usize] = false,
                Statement::Moved(place) if tracked[place.local.0 as usize] => any_moved = true,
                _ => {}
            }
        }
    }
    if !any_moved {
        return;
    }

    let n_blocks = body.blocks.len();
    let mut reachable = vec![false; n_blocks];
    let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n_blocks];
    let mut stack = vec![0usize];
    reachable[0] = true;
    while let Some(b) = stack.pop() {
        for next in successors(&body.blocks[b].terminator) {
            preds[next].push(b);
            if !reachable[next] {
                reachable[next] = true;
                stack.push(next);
            }
        }
    }

    let words = count.div_ceil(64);
    let set_bit = |bits: &mut [u64], local: Local| {
        let idx = local.0 as usize;
        bits[idx / 64] |= 1u64 << (idx % 64);
    };
    let clear_bit = |bits: &mut [u64], local: Local| {
        let idx = local.0 as usize;
        bits[idx / 64] &= !(1u64 << (idx % 64));
    };
    let has_bit = |bits: &[u64], local: Local| -> bool {
        let idx = local.0 as usize;
        (bits[idx / 64] & (1u64 << (idx % 64))) != 0
    };
    let transfer = |state: &mut Vec<u64>, statement: &Statement| match statement {
        Statement::Moved(place)
            if tracked[place.local.0 as usize]
                && (place.path.is_empty()
                    || sole_counted_part(types, body.locals[place.local.0 as usize], &place.path)) =>
        {
            set_bit(state, place.local);
        }
        Statement::Clear(local) if tracked[local.0 as usize] => set_bit(state, *local),
        Statement::Assign(place, rvalue, _) => {
            clear_bit(state, place.local);
            match &**rvalue {
                Rvalue::Mutate(_, target, ..) | Rvalue::AssignSlice(target, ..) => clear_bit(state, target.local),
                Rvalue::Select(cases, ..) => {
                    for case in cases {
                        clear_bit(state, case.out);
                    }
                }
                _ => {}
            }
        }
        Statement::Retain(place) => clear_bit(state, place.local),
        Statement::OsrLoad(_) => state.fill(0),
        _ => {}
    };

    let mut entry: Vec<Vec<u64>> = vec![vec![0; words]; n_blocks];
    let mut exit: Vec<Option<Vec<u64>>> = vec![None; n_blocks];
    let mut changed = true;
    while changed {
        changed = false;
        for b in 0..n_blocks {
            if !reachable[b] {
                continue;
            }
            let mut cur = if b == 0 {
                vec![0u64; words]
            } else {
                let mut acc: Option<Vec<u64>> = None;
                for &p in &preds[b] {
                    if let Some(p_exit) = &exit[p] {
                        match &mut acc {
                            None => acc = Some(p_exit.clone()),
                            Some(bits) => {
                                for (a, &e) in bits.iter_mut().zip(p_exit) {
                                    *a &= e;
                                }
                            }
                        }
                    }
                }
                let Some(acc) = acc else { continue };
                acc
            };
            entry[b].clone_from(&cur);
            for statement in &body.blocks[b].stmts {
                transfer(&mut cur, statement);
            }
            if exit[b].as_ref() != Some(&cur) {
                exit[b] = Some(cur);
                changed = true;
            }
        }
    }

    let mut dropped_releases = 0usize;
    for (b, &is_reachable) in reachable.iter().enumerate() {
        if !is_reachable {
            continue;
        }
        let mut cur = entry[b].clone();
        let mut keep = Vec::with_capacity(body.blocks[b].stmts.len());
        for statement in &body.blocks[b].stmts {
            let dead = matches!(statement, Statement::Release(r) if r.path.is_empty() && has_bit(&cur, r.local));
            keep.push(!dead);
            if dead {
                dropped_releases += 1;
            } else {
                transfer(&mut cur, statement);
            }
        }
        if keep.iter().any(|&k| !k) {
            let mut it = keep.into_iter();
            body.blocks[b].stmts.retain(|_| it.next().unwrap());
        }
    }

    if dropped_releases == 0 {
        return;
    }

    // Any partial `Moved` whose local is now dead on every forward path no
    // longer needs to zero the payload slot either.
    for (b, &is_reachable) in reachable.iter().enumerate() {
        if !is_reachable {
            continue;
        }
        let mut at = 0;
        while at < body.blocks[b].stmts.len() {
            let drop_move = matches!(
                &body.blocks[b].stmts[at],
                Statement::Moved(place)
                    if !place.path.is_empty()
                        && tracked[place.local.0 as usize]
                        && sole_counted_part(types, body.locals[place.local.0 as usize], &place.path)
                        && dead_after(body, b, at + 1, place.local)
            );
            if drop_move {
                body.blocks[b].stmts.remove(at);
            } else {
                at += 1;
            }
        }
    }
}
