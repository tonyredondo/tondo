//! Counts taken and let go with nothing between that could need them, as
//! that of each element in `iter().filter(...).sumBy(...)` once its
//! closures are inlined: the loop copies it out of the array with a count
//! of its own, reads its fields and lets it go.
//!
//! A retain goes with its releases when, on every way from it, all that
//! runs before the release of what it counted is on a short list (`plain`):
//! copies between locals, arithmetic and jumps. None of those lets go of a
//! value, writes one that others see, waits or calls the program's code.
//! So what held the value at the retain, whoever it is and under whichever
//! name, holds it still at the release, and the two change nothing; another
//! task lets go of nothing that this one can read in place, as what tasks
//! share is read by calls. What is not on the list, or not understood,
//! leaves the count.

use crate::hir::{Callee, StdFn};
use crate::mir::*;
use crate::types::Types;
use std::collections::{HashMap, HashSet};

/// A statement, by its block and its place there.
type At = (usize, usize);

pub fn pairs(bodies: &mut [Body], types: &Types) {
    crate::parallel::each_mut(bodies, |body| pairs_in(body, types));
}

fn pairs_in(body: &mut Body, types: &Types) {
    let mut gone = HashSet::new();
    loop {
        let before = gone.len();
        let mut into = vec![Vec::new(); body.blocks.len()];
        for (block, data) in body.blocks.iter().enumerate() {
            successors(&data.terminator).into_iter().for_each(|next| into[next].push(block));
        }
        let pairs = Pairs { body, types, into, seen_elsewhere: seen_elsewhere(body), gone: &gone };
        let mut found = Vec::new();
        for (block, data) in body.blocks.iter().enumerate() {
            for (at, statement) in data.stmts.iter().enumerate() {
                if let Statement::Retain(place) = statement
                    && place.path.is_empty()
                    && !gone.contains(&(block, at))
                    && let Some(ends) = pairs.ends((block, at), place.local)
                    && ends.iter().all(|(&end, &local)| pairs.only_from((block, at), place.local, &ends, end, local))
                {
                    found.push(((block, at), ends));
                }
            }
        }
        // One pair may stand between the two of another, and two retains
        // may each take one release for theirs.
        for (retain, ends) in found {
            if ends.keys().all(|end| !gone.contains(end)) {
                gone.insert(retain);
                gone.extend(ends.keys());
            }
        }
        if gone.len() == before {
            break;
        }
    }
    if gone.is_empty() {
        return;
    }
    // What a call written in place was given goes with its caller's count:
    // `verify` looks no more for where the call lets go of it.
    let released = gone.iter().filter_map(|&(block, at)| match &body.blocks[block].stmts[at] {
        Statement::Release(place) => Some(place.local),
        _ => None,
    });
    let released = released.collect::<HashSet<_>>();
    body.inlined_takes.retain(|(param, _)| !released.contains(param));
    for (block, data) in body.blocks.iter_mut().enumerate() {
        let mut at = 0;
        data.stmts.retain(|_| {
            at += 1;
            !gone.contains(&(block, at - 1))
        });
    }
    crate::mir_text::note(body, "pairs", || {
        format!("{} retains and releases go: nothing between them lets go of a value", gone.len())
    });
}

/// The locals that a statement which does not name them may change, or
/// whose value others see: places of the caller, bindings that borrow and
/// what they borrow, and the function's result.
fn seen_elsewhere(body: &Body) -> Vec<bool> {
    let mut seen = vec![false; body.locals.len()];
    for (at, param) in body.params.iter().enumerate() {
        seen[param.0 as usize] = body.loans.get(at).copied().unwrap_or(false);
    }
    for statement in body.blocks.iter().flat_map(|block| &block.stmts) {
        match statement {
            Statement::Lend(alias, place) => {
                seen[alias.0 as usize] = true;
                seen[place.local.0 as usize] = true;
            }
            Statement::LendAt(alias, _) => seen[alias.0 as usize] = true,
            _ => {}
        }
    }
    if let Some(ret) = body.ret {
        seen[ret.0 as usize] = true;
    }
    seen
}

struct Pairs<'a> {
    body: &'a Body,
    types: &'a Types,
    /// The blocks that go to each.
    into: Vec<Vec<usize>>,
    seen_elsewhere: Vec<bool>,
    /// The retains and releases already dropped.
    gone: &'a HashSet<At>,
}

impl Pairs<'_> {
    /// The first release of what `retain` counted on each way from it, and
    /// the local it names; none when something else than `plain` operations
    /// may run before one, or a way has none.
    fn ends(&self, retain: At, local: Local) -> Option<HashMap<At, Local>> {
        let mut ends = HashMap::new();
        // The locals that hold what was counted, on every way to a block.
        let mut entry: HashMap<usize, Vec<Local>> = HashMap::new();
        let mut pending = vec![(retain.0, retain.1 + 1, vec![local])];
        'ways: while let Some((block, start, mut names)) = pending.pop() {
            let data = &self.body.blocks[block];
            for (at, statement) in data.stmts.iter().enumerate().skip(start) {
                if (block, at) == retain {
                    return None;
                }
                if self.gone.contains(&(block, at)) {
                    continue;
                }
                match statement {
                    Statement::Retain(_) => {}
                    Statement::Clear(local) => names.retain(|name| name != local),
                    Statement::Release(place) if place.path.is_empty() && names.contains(&place.local) => {
                        ends.insert((block, at), place.local);
                        continue 'ways;
                    }
                    Statement::Assign(place, rvalue, _)
                        if place.path.is_empty()
                            && !self.seen_elsewhere[place.local.0 as usize]
                            && self.plain(rvalue) =>
                    {
                        let named = copied(rvalue).is_some_and(|from| names.contains(&from));
                        names.retain(|&name| name != place.local);
                        if named {
                            names.push(place.local);
                        }
                    }
                    _ => return None,
                }
            }
            match data.terminator {
                Terminator::Goto(_) | Terminator::Branch(..) | Terminator::Unreachable => {}
                Terminator::Return(_) | Terminator::Panic { .. } => return None,
            }
            for next in successors(&data.terminator) {
                let known = entry.get(&next);
                let met = match known {
                    Some(before) => before.iter().copied().filter(|name| names.contains(name)).collect(),
                    None => names.clone(),
                };
                if known.is_none_or(|before| before.len() != met.len()) {
                    entry.insert(next, met.clone());
                    pending.push((next, 0, met));
                }
            }
        }
        Some(ends)
    }

    /// Whether every way to a release brings its local what `retain`
    /// counted, with no other of the `ends` between, or zeros, which it
    /// lets go of for nothing: on any other, the count it lets go of is
    /// not that one.
    fn only_from(&self, retain: At, counted: Local, ends: &HashMap<At, Local>, end: At, local: Local) -> bool {
        let mut seen = HashSet::new();
        let mut pending = vec![(end, local, false)];
        'ways: while let Some(((block, at), mut name, mut ended)) = pending.pop() {
            for (at, statement) in self.body.blocks[block].stmts[..at].iter().enumerate().rev() {
                if self.seen_elsewhere[name.0 as usize] {
                    return false;
                }
                if (block, at) == retain {
                    if ended || name != counted {
                        return false;
                    }
                    continue 'ways;
                }
                ended |= ends.contains_key(&(block, at));
                match statement {
                    Statement::Clear(local) if *local == name => continue 'ways,
                    Statement::Assign(place, rvalue, _) if place.local == name => match copied(rvalue) {
                        Some(from) if place.path.is_empty() => name = from,
                        _ => return false,
                    },
                    Statement::Retain(_) | Statement::Release(_) => {}
                    Statement::Assign(_, rvalue, _) if self.plain(rvalue) => {}
                    _ => {
                        let (mut used, mut defined) = (Vec::new(), Vec::new());
                        statement_locals(statement, &mut used, &mut defined);
                        if used.contains(&name) || defined.contains(&name) {
                            return false;
                        }
                    }
                }
            }
            // At the start, a local holds zeros and a parameter its value.
            if self.seen_elsewhere[name.0 as usize] || block == 0 && self.body.params.contains(&name) {
                return false;
            }
            for &from in &self.into[block] {
                if seen.insert((from, name, ended)) {
                    pending.push(((from, self.body.blocks[from].stmts.len()), name, ended));
                }
            }
        }
        true
    }

    /// Whether an operation only computes from locals and memory it reads:
    /// it lets go of nothing, writes only its own result, neither waits nor
    /// calls the program's code. One that panics may run the program's
    /// `defer`s, and the program ends there; or it goes on to its cleanups
    /// (`Unwinding`), statements of this body like the others.
    fn plain(&self, rvalue: &Rvalue) -> bool {
        let number = |operand: &Operand| match operand {
            Operand::Copy(place) => !self.types.needs_drop(self.body.place_ty(self.types, place)),
            Operand::Const(_) => true,
        };
        match rvalue {
            Rvalue::Use(_) | Rvalue::Length(_) | Rvalue::Discriminant(_) | Rvalue::Unwinding => true,
            Rvalue::Unary(_, operand) | Rvalue::Increment(operand) => number(operand),
            Rvalue::Binary(_, left, right) | Rvalue::Exact(_, left, right) => number(left) && number(right),
            // They only note, in the task, that a panic waits for the
            // cleanups or goes on.
            Rvalue::Call(Callee::Std(StdFn::UnwindHold | StdFn::UnwindResume), _) => true,
            _ => false,
        }
    }
}

/// The local an operation copies whole, when it does.
fn copied(rvalue: &Rvalue) -> Option<Local> {
    match rvalue {
        Rvalue::Use(Operand::Copy(from)) if from.path.is_empty() => Some(from.local),
        _ => None,
    }
}
