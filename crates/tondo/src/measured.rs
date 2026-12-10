//! A text the function only measures is its length. A temporary text whose
//! every use reads its length in bytes, through the moves and copies that
//! inlining leaves, as `line.trim().byteLength()` and `line.trim().isEmpty()`
//! leave one, becomes an `Int` where one of its values is a cut made with
//! `textNative.betweenWithin(text, start, end)`: there its length is
//! `end - start`, and the cut is not made. Where it copies another text,
//! its length is that text's; where it is a literal, the literal's; and
//! where a call makes it, the call stays and its text is measured and let
//! go at once. What a text holds or how it is laid out is never read here.

use crate::hir::{Callee, NATIVES, StdFn, StrOp};
use crate::mir::*;
use crate::types::{Ty, Types};

/// Whether it changed any function.
pub fn measured(bodies: &mut [Body], types: &Types) -> bool {
    let changed = std::sync::atomic::AtomicBool::new(false);
    crate::parallel::each_mut(bodies, |body| {
        if measured_in(body, types) {
            changed.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    });
    changed.into_inner()
}

/// The offsets of a cut whose length in bytes is the one less the other.
fn cut(rvalue: &Rvalue) -> Option<(&Operand, &Operand)> {
    let Rvalue::Call(Callee::Std(StdFn::Native(index)), arguments) = rvalue else { return None };
    match &arguments[..] {
        [_, start, end] if NATIVES[*index as usize].name == "betweenWithin" => Some((start, end)),
        _ => None,
    }
}

/// The text a statement measures, and where the length goes.
fn measure(statement: &Statement) -> Option<(Local, &Place)> {
    let Statement::Assign(length, rvalue, _) = statement else { return None };
    match &**rvalue {
        Rvalue::StrOp(StrOp::ByteLength, arguments, _) => match &arguments[..] {
            [Operand::Copy(text)] if text.path.is_empty() => Some((text.local, length)),
            _ => None,
        },
        _ => None,
    }
}

/// Where the code that follows a statement goes on when nothing panicked:
/// the same block, or the one after the check that ends it (15.9).
fn after(statements: &[Statement], terminator: &Terminator, at: usize) -> Option<Option<BlockId>> {
    let Some(Statement::Assign(asked, rvalue, _)) = statements.get(at + 1) else { return Some(None) };
    if !matches!(**rvalue, Rvalue::Unwinding | Rvalue::UnwindingOwn) {
        return Some(None);
    }
    match terminator {
        Terminator::Branch(Operand::Copy(condition), _, next) if condition == asked && at + 2 == statements.len() => {
            Some(Some(*next))
        }
        _ => None,
    }
}

fn measured_in(body: &mut Body, types: &Types) -> bool {
    if body.osr.is_some() || !body.starts.is_empty() {
        return false;
    }
    let cuts = |block: &BlockData| {
        block
            .stmts
            .iter()
            .any(|statement| matches!(statement, Statement::Assign(_, rvalue, _) if cut(rvalue).is_some()))
    };
    if !body.blocks.iter().any(cuts) {
        return false;
    }
    let reached = crate::inline::reachable(body);
    let mut ways_in = vec![0; body.blocks.len()];
    for (block, _) in body.blocks.iter().enumerate().filter(|(block, _)| reached[*block]) {
        for next in successors(&body.blocks[block].terminator) {
            ways_in[next] += 1;
        }
    }
    // The texts that stay texts: the program's bindings, the parameters
    // and the result, what a loan or the frame holds, and every text read
    // but by a measure, a copy, a retain or a release.
    let count = body.locals.len();
    let mut kept: Vec<bool> =
        (0..count).map(|local| types.repr(body.locals[local]) != Ty::STRING || body.names[local].is_some()).collect();
    for &local in body.params.iter().chain(&body.ret).chain(&body.arguments).chain(&body.framed) {
        kept[local.0 as usize] = true;
    }
    for &(local, ..) in &body.scoped {
        kept[local.0 as usize] = true;
    }
    let mut cut_into = vec![false; count];
    // Each copy of a text whole: its block, place, and the two locals.
    let mut copies: Vec<(usize, usize, Local, Local)> = Vec::new();
    let mut used = Vec::new();
    let keep = |kept: &mut Vec<bool>, used: &mut Vec<Local>| {
        for local in used.drain(..) {
            kept[local.0 as usize] = true;
        }
    };
    for (index, block) in body.blocks.iter().enumerate().filter(|(block, _)| reached[*block]) {
        terminator_uses(&block.terminator, &mut used);
        keep(&mut kept, &mut used);
        for (at, statement) in block.stmts.iter().enumerate() {
            if measure(statement).is_some() {
                continue;
            }
            match statement {
                Statement::Assign(place, rvalue, _) if place.path.is_empty() => {
                    let to = place.local.0 as usize;
                    match &**rvalue {
                        Rvalue::Use(Operand::Copy(from)) if from.path.is_empty() => {
                            copies.push((index, at, place.local, from.local));
                            continue;
                        }
                        Rvalue::Use(Operand::Const(Const::Str(_))) => {}
                        rvalue if cut(rvalue).is_some() => cut_into[to] = true,
                        // A text a call makes is measured once it is made.
                        Rvalue::Call(..) | Rvalue::Concat(..) => match after(&block.stmts, &block.terminator, at) {
                            Some(Some(next)) if ways_in[next.0 as usize] == 1 => {}
                            Some(None) => {}
                            _ => kept[to] = true,
                        },
                        _ => kept[to] = true,
                    }
                    rvalue_uses(rvalue, &mut used);
                }
                Statement::Retain(place) | Statement::Release(place) if place.path.is_empty() => {}
                Statement::Clear(_) => {}
                _ => {
                    let mut defined = Vec::new();
                    statement_locals(statement, &mut used, &mut defined);
                    used.append(&mut defined);
                }
            }
            keep(&mut kept, &mut used);
        }
    }
    // A copy into a text that stays one keeps its source a text; a copy
    // of a text that stays one is measured from it, when the copy takes a
    // reference of its own at once, and otherwise stays a text too, as it
    // may own what it moved.
    let retained = |block: usize, at: usize, to: Local| matches!(body.blocks[block].stmts.get(at + 1), Some(Statement::Retain(place)) if *place == Place::local(to));
    loop {
        let mut changed = false;
        for &(block, at, to, from) in &copies {
            let (to_kept, from_kept) = (kept[to.0 as usize], kept[from.0 as usize]);
            if to_kept && !from_kept {
                kept[from.0 as usize] = true;
                changed = true;
            } else if !to_kept && from_kept && !retained(block, at, to) {
                kept[to.0 as usize] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    // The texts that copy one another are one: a length for each, where one
    // of them is a cut.
    let mut root: Vec<usize> = (0..count).collect();
    fn find(root: &mut [usize], mut local: usize) -> usize {
        while root[local] != local {
            root[local] = root[root[local]];
            local = root[local];
        }
        local
    }
    for &(_, _, to, from) in &copies {
        if !kept[to.0 as usize] && !kept[from.0 as usize] {
            let (a, b) = (find(&mut root, to.0 as usize), find(&mut root, from.0 as usize));
            root[a] = b;
        }
    }
    let mut with_cut = vec![false; count];
    for local in (0..count).filter(|&local| cut_into[local] && !kept[local]) {
        let at = find(&mut root, local);
        with_cut[at] = true;
    }
    let mut length: Vec<Option<Local>> = vec![None; count];
    for local in (0..count).filter(|&local| !kept[local]) {
        if with_cut[find(&mut root, local)] {
            body.locals.push(Ty::INT);
            body.names.push(None);
            length[local] = Some(Local(body.locals.len() as u32 - 1));
        }
    }
    if length.iter().all(Option::is_none) {
        return false;
    }
    for (text, of) in length.iter().enumerate().filter_map(|(text, of)| Some((text, (*of)?))) {
        crate::mir_text::note(body, "measured", || format!("l{text} is only measured: its length is l{}", of.0));
    }
    let length_of = |local: Local| length[local.0 as usize];
    // What a text a call made needs once it is made, in the block where
    // the code goes on.
    let mut first: Vec<Vec<Statement>> = vec![Vec::new(); body.blocks.len()];
    let mut spans = Vec::new();
    for index in (0..body.blocks.len()).filter(|&block| reached[block]) {
        let statements = std::mem::take(&mut body.blocks[index].stmts);
        let mut kept_statements = Vec::with_capacity(statements.len());
        for (at, statement) in statements.iter().enumerate() {
            if let Some((text, to)) = measure(statement)
                && let Some(of) = length_of(text)
            {
                let Statement::Assign(.., span) = statement else { unreachable!() };
                spans.push(*span);
                kept_statements.push(Statement::Assign(to.clone(), Box::new(Rvalue::Use(Operand::local(of))), *span));
                continue;
            }
            match statement {
                Statement::Retain(place) | Statement::Release(place)
                    if place.path.is_empty() && length_of(place.local).is_some() => {}
                Statement::Clear(local) if length_of(*local).is_some() => {}
                Statement::Assign(place, rvalue, span) if place.path.is_empty() && length_of(place.local).is_some() => {
                    let to = Place::local(length_of(place.local).unwrap());
                    let length_in_bytes = |text: Operand| Rvalue::StrOp(StrOp::ByteLength, vec![text], *span);
                    let value = match &**rvalue {
                        Rvalue::Use(Operand::Copy(from)) => match length_of(from.local) {
                            Some(of) => Rvalue::Use(Operand::local(of)),
                            None => length_in_bytes(Operand::Copy(from.clone())),
                        },
                        Rvalue::Use(Operand::Const(Const::Str(text))) => {
                            Rvalue::Use(Operand::Const(Const::Int(text.len() as i128, Ty::INT)))
                        }
                        rvalue if cut(rvalue).is_some() => {
                            let (start, end) = cut(rvalue).unwrap();
                            Rvalue::Exact(crate::ast::BinOp::Sub, end.clone(), start.clone())
                        }
                        _ => {
                            kept_statements.push(statement.clone());
                            let made = [
                                Statement::Assign(to, Box::new(length_in_bytes(Operand::Copy(place.clone()))), *span),
                                Statement::Release(place.clone()),
                            ];
                            match after(&statements, &body.blocks[index].terminator, at) {
                                Some(Some(next)) => first[next.0 as usize].extend(made),
                                _ => kept_statements.extend(made),
                            }
                            continue;
                        }
                    };
                    kept_statements.push(Statement::Assign(to, Box::new(value), *span));
                }
                _ => kept_statements.push(statement.clone()),
            }
        }
        body.blocks[index].stmts = kept_statements;
    }
    for (block, mut statements) in first.into_iter().enumerate().filter(|(_, statements)| !statements.is_empty()) {
        statements.append(&mut body.blocks[block].stmts);
        body.blocks[block].stmts = statements;
    }
    for span in spans {
        crate::mir_text::remark(body, span, "frame", || {
            "measures without copying: the length of a cut is where it ends less where it starts".to_string()
        });
    }
    true
}
