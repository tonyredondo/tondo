//! What the check of who owns each value works out of a body before it walks
//! it: the indexes that cannot miss, the locals written again, the loops that
//! nothing leaves, and the numbers that some test asks about.

use super::Signatures;
use crate::hash::{FastMap, FastSet};
use crate::hir::Callee;
use crate::mir::*;
use crate::types::{TyKind, Types};

/// A place up to an index of it, which the span does not tell from another.
pub(super) fn bounds_of(place: &Place, step: usize) -> Place {
    let plain = |proj: &Proj| match *proj {
        Proj::Index(local, _) => Proj::InBounds(local),
        other => other,
    };
    Place { local: place.local, path: place.path[..=step].iter().map(plain).collect() }
}

/// The indexes already in bounds where a statement asks for them.
pub(super) fn asked(body: &Body, types: &Types, signatures: &Signatures) -> FastSet<((u32, u32), Place)> {
    // What a local is lent changes under its name, and under that of the locals
    // that lent it. Lent out of a cell or a guard, it may under any.
    let locals = || vec![false; body.locals.len()];
    let (mut lends, mut lenders, mut open) = (locals(), locals(), locals());
    let mut lent_by: FastSet<(Local, Local)> = FastSet::default();
    let mut more = true;
    while std::mem::take(&mut more) {
        for statement in body.blocks.iter().flat_map(|block| &block.stmts) {
            let (local, out) = match statement {
                Statement::Lend(local, place) => {
                    lenders[place.local.0 as usize] = true;
                    let first: Vec<Local> =
                        lent_by.iter().filter(|(lent, _)| *lent == place.local).map(|&(_, by)| by).collect();
                    for by in first.into_iter().chain([place.local]) {
                        more |= lent_by.insert((*local, by));
                    }
                    let cell = place.path.iter().any(|proj| matches!(proj, Proj::Deref | Proj::Captures(_)));
                    (local.0 as usize, cell || open[place.local.0 as usize])
                }
                Statement::LendAt(local, _) => (local.0 as usize, true),
                _ => continue,
            };
            lends[local] = true;
            more |= out && !std::mem::replace(&mut open[local], out);
        }
    }
    let asks = |statement: &Statement, visit: &mut dyn FnMut(Place, bool)| {
        let mut each = |place: &Place| {
            for (step, proj) in place.path.iter().enumerate() {
                match proj {
                    Proj::Deref | Proj::Captures(_) => return,
                    Proj::Index(..) | Proj::InBounds(_) if !open[place.local.0 as usize] => {
                        visit(bounds_of(place, step), matches!(proj, Proj::Index(..)));
                    }
                    _ => {}
                }
            }
        };
        match statement {
            Statement::Assign(place, rvalue, _) => {
                rvalue_places(rvalue, &mut each);
                each(place);
            }
            Statement::Retain(place)
            | Statement::Release(place)
            | Statement::Moved(place)
            | Statement::Lend(_, place) => each(place),
            _ => {}
        }
    };
    let mut names: FastMap<Place, usize> = FastMap::default();
    for statement in body.blocks.iter().flat_map(|block| &block.stmts) {
        asks(statement, &mut |place, _| {
            let next = names.len();
            names.entry(place).or_insert(next);
        });
    }
    let mut places: Vec<(&Place, usize)> = names.iter().map(|(place, &name)| (place, name)).collect();
    places.sort_unstable_by_key(|&(_, name)| name);
    if places.is_empty() {
        return FastSet::default();
    }
    let words = places.len().div_ceil(64);
    let mut told: Vec<bool> = lends.iter().zip(&lenders).map(|(lent, lender)| *lent || *lender).collect();
    for (place, _) in &places {
        told[place.local.0 as usize] = true;
        for proj in &place.path {
            if let Proj::InBounds(local) = proj {
                told[local.0 as usize] = true;
            }
        }
    }
    let lost = |facts: &mut Vec<u64>, written: &Place| {
        if !told[written.local.0 as usize] {
            return;
        }
        if lends[written.local.0 as usize] {
            facts.fill(0);
        }
        for &(place, name) in &places {
            let index = |proj: &Proj| matches!(proj, Proj::InBounds(local) if *local == written.local);
            // The array itself, or what holds it.
            let covers = written.local == place.local
                && written.path.len() < place.path.len()
                && written.path.iter().zip(&place.path).all(|pair| match pair {
                    (Proj::Index(..) | Proj::InBounds(_), Proj::InBounds(_)) => true,
                    (a, b) => a == b,
                });
            let lent = lent_by.contains(&(place.local, written.local));
            if covers || lent || place.path.iter().any(index) {
                facts[name / 64] &= !(1 << (name % 64));
            }
        }
    };
    let step = |facts: &mut Vec<u64>, statement: &Statement| {
        asks(statement, &mut |place, _| {
            let name = names[&place];
            facts[name / 64] |= 1 << (name % 64);
        });
        match statement {
            Statement::Assign(place, rvalue, _) => {
                match &**rvalue {
                    Rvalue::Mutate(_, target, ..) | Rvalue::AssignSlice(target, ..) => lost(facts, target),
                    Rvalue::Concat(pieces) => pieces.iter().for_each(|piece| {
                        if let Piece::Taken(taken) = piece {
                            lost(facts, taken);
                        }
                    }),
                    Rvalue::Select(cases, ..) => cases.iter().for_each(|case| {
                        lost(facts, &Place::local(case.out));
                        case.operands.iter().for_each(|operand| {
                            if let Operand::Copy(place) = operand {
                                lost(facts, place);
                            }
                        });
                    }),
                    Rvalue::Call(Callee::Fn(id), operands) => {
                        let lent = signatures.loans.get(id.0 as usize);
                        for (index, operand) in operands.iter().enumerate() {
                            if let Operand::Copy(place) = operand
                                && lent.is_none_or(|lent| lent.get(index) == Some(&true))
                            {
                                lost(facts, place);
                            }
                        }
                    }
                    Rvalue::Use(_)
                    | Rvalue::Unary(..)
                    | Rvalue::Binary(..)
                    | Rvalue::Exact(..)
                    | Rvalue::Increment(_)
                    | Rvalue::Convert(_)
                    | Rvalue::Length(_)
                    | Rvalue::Fixed(..)
                    | Rvalue::Discriminant(_)
                    | Rvalue::Slice(..)
                    | Rvalue::CheckRegion(..)
                    | Rvalue::Array(..)
                    | Rvalue::Aggregate(_)
                    | Rvalue::Variant(..)
                    | Rvalue::Unwinding(_)
                    | Rvalue::Cancelled(_) => {}
                    // A number too, given to a `var` parameter.
                    Rvalue::CallIndirect(..) => rvalue_places(rvalue, &mut |place| lost(facts, place)),
                    // What is not known to leave it alone may change in place
                    // what it is given, but for a text.
                    _ => rvalue_places(rvalue, &mut |place| {
                        let ty = body.place_ty(types, place);
                        if types.needs_drop(ty) && !matches!(types.kind(types.repr(ty)), TyKind::String) {
                            lost(facts, place);
                        }
                    }),
                }
                lost(facts, place);
            }
            Statement::Clear(local) | Statement::Lend(local, _) | Statement::LendAt(local, _) => {
                lost(facts, &Place::local(*local))
            }
            Statement::Moved(place) => lost(facts, place),
            _ => {}
        }
    };
    let mut unwinds = vec![false; body.locals.len()];
    for statement in body.blocks.iter().flat_map(|block| &block.stmts) {
        if let Statement::Assign(place, rvalue, _) = statement
            && matches!(**rvalue, Rvalue::Unwinding(_))
        {
            unwinds[place.local.0 as usize] = true;
        }
    }
    // A way that a panic takes says only what was so before the block: the
    // index may be what missed. So a statement that may panic and the check
    // that asks after it are to be in one block, as every pass leaves them.
    let ways = |block: usize| -> Vec<(usize, bool)> {
        let data = &body.blocks[block];
        match &data.terminator {
            Terminator::Branch(Operand::Copy(place), then, otherwise) => {
                vec![(then.0 as usize, !unwinds[place.local.0 as usize]), (otherwise.0 as usize, true)]
            }
            other => crate::mir::successors(other).into_iter().map(|to| (to, true)).collect(),
        }
    };
    let mut before: Vec<Option<Vec<u64>>> = vec![None; body.blocks.len()];
    before[0] = Some(vec![0; words]);
    let mut pending = vec![0];
    while let Some(block) = pending.pop() {
        // The values of a live point are those that another way came with.
        if body.blocks[block].stmts.iter().any(|statement| matches!(statement, Statement::OsrLoad(_))) {
            continue;
        }
        let mut facts = before[block].clone().unwrap();
        let mut sure = facts.clone();
        for statement in &body.blocks[block].stmts {
            step(&mut facts, statement);
            sure.iter_mut().zip(&facts).for_each(|(sure, now)| *sure &= now);
        }
        for (to, says) in ways(block) {
            let facts = if says { facts.clone() } else { sure.clone() };
            let changed = match &mut before[to] {
                Some(had) => {
                    let mut changed = false;
                    for (had, now) in had.iter_mut().zip(&facts) {
                        changed |= *had & !now != 0;
                        *had &= now;
                    }
                    changed
                }
                none => {
                    *none = Some(facts);
                    true
                }
            };
            if changed {
                pending.push(to);
            }
        }
    }
    let mut asked = FastSet::default();
    for (block, data) in body.blocks.iter().enumerate() {
        let Some(mut facts) = before[block].clone() else { continue };
        for (at, statement) in data.stmts.iter().enumerate() {
            asks(statement, &mut |place, index| {
                let name = names[&place];
                if index && facts[name / 64] >> (name % 64) & 1 == 1 {
                    asked.insert(((block as u32, at as u32 + 1), place));
                }
            });
            step(&mut facts, statement);
        }
    }
    asked
}

/// The locals written whole at or after each block.
pub(super) fn rewrites(body: &Body) -> Vec<Vec<u64>> {
    let mut found: Vec<Vec<u64>> = body
        .blocks
        .iter()
        .map(|block| {
            let mut written = vec![0u64; body.locals.len().div_ceil(64)];
            for statement in &block.stmts {
                if let Statement::Assign(place, ..) = statement
                    && place.path.is_empty()
                {
                    written[place.local.0 as usize / 64] |= 1 << (place.local.0 % 64);
                }
            }
            written
        })
        .collect();
    loop {
        let mut changed = false;
        for block in (0..body.blocks.len()).rev() {
            for to in crate::mir::successors(&body.blocks[block].terminator) {
                for word in 0..found[block].len() {
                    let more = found[to][word] & !found[block][word];
                    found[block][word] |= more;
                    changed |= more != 0;
                }
            }
        }
        if !changed {
            return found;
        }
    }
}

/// For each block of a loop that no way leaves for a return, the blocks of a
/// turn of it.
pub(super) fn endless(body: &Body) -> Vec<Option<FastSet<usize>>> {
    let blocks = body.blocks.len();
    let to: Vec<Vec<usize>> = body
        .blocks
        .iter()
        .map(|block| match &block.terminator {
            Terminator::Goto(to) => vec![to.0 as usize],
            Terminator::Branch(_, a, b) => vec![a.0 as usize, b.0 as usize],
            _ => Vec::new(),
        })
        .collect();
    let mut from = vec![Vec::new(); blocks];
    to.iter().enumerate().for_each(|(block, to)| to.iter().for_each(|&to| from[to].push(block)));
    let reached = |starts: Vec<usize>, next: &Vec<Vec<usize>>| {
        let mut met = vec![false; blocks];
        let mut pending = starts;
        while let Some(block) = pending.pop() {
            if !std::mem::replace(&mut met[block], true) {
                pending.extend(&next[block]);
            }
        }
        met
    };
    let returning = (0..blocks).filter(|&b| matches!(body.blocks[b].terminator, Terminator::Return(_))).collect();
    let returns = reached(returning, &from);
    (0..blocks)
        .map(|block| {
            if returns[block] {
                return None;
            }
            let (after, before) = (reached(to[block].clone(), &to), reached(from[block].clone(), &from));
            after[block].then(|| (0..blocks).filter(|&b| after[b] && before[b]).collect())
        })
        .collect()
}

/// The locals a test compares with a constant, and those that reach them:
/// what each holds is told apart to the end.
pub(super) fn decides(body: &Body) -> Vec<bool> {
    let mut decides = vec![false; body.locals.len()];
    let mut from = Vec::new();
    for statement in body.blocks.iter().flat_map(|block| &block.stmts) {
        let Statement::Assign(place, rvalue, _) = statement else { continue };
        match &**rvalue {
            Rvalue::Binary(crate::ast::BinOp::Eq | crate::ast::BinOp::Ne, Operand::Copy(a), Operand::Const(_))
                if a.path.is_empty() =>
            {
                decides[a.local.0 as usize] = true;
            }
            Rvalue::Use(Operand::Copy(a)) if a.path.is_empty() && place.path.is_empty() => {
                from.push((a.local.0 as usize, place.local.0 as usize));
            }
            _ => {}
        }
    }
    loop {
        let before = decides.iter().filter(|&&d| d).count();
        for &(a, to) in &from {
            decides[a] |= decides[to];
        }
        if decides.iter().filter(|&&d| d).count() == before {
            return decides;
        }
    }
}
