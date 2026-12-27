//! Random bodies about two names for one value: the test of what the check
//! forgets when many states meet at a block. A body made at random hardly ever
//! has two, and an earlier rule that forgot too much passed very many of those.
//! Here a step gives a part of a tree of nodes a second holder, and on one way
//! of many a text there is replaced by one name and used by the other. Whether
//! that is right goes by who else holds it, which is what must not be forgotten.
//!
//! With no more flags too few states meet for anything to be forgotten, so what
//! is said then of a body is what must be said of it with more.

use super::*;

/// The same numbers on every machine.
struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % n
    }
}

/// A body as it is made, and the block it goes on in.
struct Made {
    body: Body,
    now: usize,
    random: Random,
    /// An owned node, arrays of them, and an index.
    node: Local,
    arrays: [Local; 3],
    i: Local,
    of_node: Ty,
    of_array: Ty,
}

fn called(to: Place) -> Statement {
    set(to, Rvalue::Call(Callee::Fn(FnId(9)), vec![]))
}

impl Made {
    fn local(&mut self, ty: Ty) -> Local {
        self.body.locals.push(ty);
        Local(self.body.locals.len() as u32 - 1)
    }

    fn add(&mut self, stmts: Vec<Statement>) {
        self.body.blocks[self.now].stmts.extend(stmts);
    }

    /// Two ways from here that meet again.
    fn ways(&mut self, on: Local, yes: Vec<Statement>, no: Vec<Statement>) {
        let next = self.body.blocks.len();
        self.body.blocks[self.now].terminator = branch(on, next, next + 1);
        self.body.blocks.extend([block(yes, go(next + 2)), block(no, go(next + 2)), block(vec![], end())]);
        self.now = next + 2;
    }

    /// A `Bool` that nothing says.
    fn unknown(&mut self) -> Local {
        let (a, b, to) = (self.local(Ty::INT), self.local(Ty::INT), self.local(Ty::BOOL));
        let less = set(at(to), Rvalue::Binary(BinOp::Lt, Operand::local(a), Operand::local(b)));
        self.add(vec![called(at(a)), called(at(b)), less]);
        to
    }

    /// One that is true on one way to here and false on the other.
    fn flag(&mut self) -> Local {
        let (flag, unknown) = (self.local(Ty::BOOL), self.unknown());
        self.ways(unknown, vec![truth(flag, true)], vec![truth(flag, false)]);
        flag
    }

    fn array(&mut self) -> Place {
        at(self.arrays[self.random.below(3)])
    }

    /// The node `deep` elements below one.
    fn below(&self, node: Place, deep: usize) -> Place {
        (0..deep).fold(node, |node, _| node.field(1).in_bounds(self.i))
    }

    fn any(&mut self) -> Place {
        let from = if self.random.below(4) == 0 { at(self.node) } else { self.array().in_bounds(self.i) };
        let deep = self.random.below(4);
        self.below(from, deep)
    }

    /// Puts what is in one place in another too, and lets go of what was there.
    fn share(&mut self, ty: Ty, from: Place, to: Place) -> Vec<Statement> {
        let (new, old) = (self.local(ty), self.local(ty));
        let taken = [copy(at(new), from), retain(at(new)), copy(at(old), to.clone())];
        taken.into_iter().chain([copy(to, at(new)), release(at(old))]).collect()
    }

    fn step(&mut self) -> Vec<Statement> {
        let (from, to) = (self.any(), self.any());
        match self.random.below(6) {
            0 | 1 => self.share(self.of_node, from, to),
            2 => self.share(self.of_array, from.field(1), to.field(1)),
            3 => {
                let to = self.array();
                self.share(self.of_array, from.field(1), to)
            }
            4 => {
                let from = self.array();
                self.share(self.of_array, from, to.field(1))
            }
            _ => {
                let old = self.local(Ty::STRING);
                vec![copy(at(old), to.clone().field(0)), called(to.field(0)), release(at(old))]
            }
        }
    }

    /// A step on every way, or on one of two, with another or none on the other.
    fn steps(&mut self, step: Vec<Statement>) {
        if self.random.below(3) > 0 {
            return self.add(step);
        }
        let other = if self.random.below(2) == 0 { self.step() } else { vec![] };
        let on = self.unknown();
        self.ways(on, step, other);
    }
}

/// The body of `seed`, with `flags` more that nothing says, and a change or none.
fn made_of(seed: u64, flags: usize, fault: usize) -> (Body, &'static Types) {
    let (body, types) = made();
    let mut body = Body { blocks: vec![block(vec![], end())], ..body.clone() };
    let (node, i) = (body.params[3], body.params[6]);
    body.takes = (0..body.params.len()).map(|param| param == 3).collect();
    let of_node = body.locals[node.0 as usize];
    let of_array = types.components(of_node).unwrap()[1];
    let random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let mut made = Made { body, now: 0, random, node, arrays: [node; 3], i, of_node, of_array };
    made.arrays = [(); 3].map(|_| made.local(of_array));
    made.add(made.arrays.map(|array| called(at(array))).to_vec());
    for _ in 0..made.random.below(3) {
        let step = made.step();
        made.steps(step);
    }
    // What gets a second holder: a node, or the array in one.
    let (whole, deep) = (made.random.below(2) == 0, made.random.below(3));
    let (from, to) = (made.below(at(node), deep.max(whole as usize)), made.array());
    let inner = made.random.below(2);
    let (ty, from, to) = match (whole, inner) {
        (true, _) => (of_node, from, made.below(to.in_bounds(i), inner)),
        (false, 0) => (of_array, from.field(1), to),
        (false, _) => (of_array, from.field(1), to.in_bounds(i).field(1)),
    };
    let share = made.share(ty, from.clone(), to.clone());
    made.steps(share);
    let deep = made.random.below(2);
    let text = |place: Place| {
        let node = if whole { place.field(1).in_bounds(i) } else { place.in_bounds(i) };
        made.below(node, deep).field(0)
    };
    let (mut one, mut other) = (text(from), text(to));
    if made.random.below(2) == 0 {
        std::mem::swap(&mut one, &mut other);
    }
    let rare = made.flag();
    let flags: Vec<Local> = (0..flags).map(|_| made.flag()).collect();
    if made.random.below(3) == 0 {
        let step = made.step();
        made.steps(step);
    }
    let n = made.local(Ty::INT);
    let [new, was, borrowed] = [(); 3].map(|_| made.local(Ty::STRING));
    let old = at(was);
    let read = |place: Place| set(at(n), Rvalue::Length(Operand::Copy(place)));
    let [was, goes_in, goes] = put(one.clone(), new, was);
    let first = [called(at(new)), copy(at(borrowed), other.clone())];
    let bad = match fault {
        // In place, where the value may have another holder.
        1 => vec![release(one.clone()), read(other), called(one)],
        2 => vec![was, goes_in, goes.clone(), goes, read(other)],
        // Right if something else still holds what was there.
        3 => vec![was, goes_in, goes, read(old)],
        // Right: what the other name holds is its own by then.
        _ => vec![was, goes_in, goes, read(at(borrowed))],
    };
    let bad = if fault == 0 { vec![] } else { [first.to_vec(), bad].concat() };
    let (yes, no) = if made.random.below(2) == 0 { (bad, vec![]) } else { (vec![], bad) };
    made.ways(rare, yes, no);
    for flag in flags {
        let asked = made.local(Ty::BOOL);
        made.ways(flag, vec![copy(at(asked), at(flag))], vec![]);
    }
    made.add(made.arrays.into_iter().chain([node]).map(|local| release(at(local))).collect());
    made.body.names.resize(made.body.locals.len(), None);
    (made.body, types)
}

#[test]
fn many_states_hide_no_fault_of_a_value_with_two_names() {
    let is_refused = |said: &Result<(), String>| said.as_ref().is_err_and(|why| !why.starts_with("no answer"));
    let mut refused = 0;
    for seed in 1..=40 {
        let flags = 4 + seed as usize % 2;
        for fault in [0, 1 + seed as usize % 4] {
            let [few, many] = [0, flags].map(|flags| {
                let (body, types) = made_of(seed, flags, fault);
                said(&body, types)
            });
            assert!(fault > 0 || few.is_ok(), "{seed}: a body with no fault: {few:?}");
            refused += is_refused(&few) as usize;
            let agrees = is_refused(&many) == is_refused(&few) && (many.is_err() || few.is_ok());
            assert!(agrees, "{seed}, fault {fault}, {flags} flags: {many:?}, and with none: {few:?}");
        }
    }
    assert!((20..=35).contains(&refused), "{refused} of the 40 changed bodies are refused");
}
