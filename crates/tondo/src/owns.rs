//! Who owns each counted value: one check that walks the ways of a body as the
//! program would, and keeps on each what every value's count is: how many the
//! frame holds of it, and who else keeps it alive, as the caller, another
//! value or a region. It refuses a body that lets go of what it does not hold,
//! that forgets what it holds, or that uses what is gone or was given away.
//!
//! It takes both ways of a branch, and remembers what the branch said: the
//! case of an enum, the case of a `select`, a flag, whether the task unwinds.
//! Where ways join, a state that was met there is not walked again (`joins`).
//! What each operation does with each of its operands is in `assigned`.
//!
//! A body with very many ways is judged in part, or not at all, and is told so
//! (`Outcome::Cut`): it is never taken for right. `looks` says when the check
//! looks, and what it remembers.

mod before;
pub mod looks;
mod table;
#[cfg(test)]
mod tests;

use crate::hash::{FastMap, FastSet};
use crate::hir::{ArrayOp, Callee, Mutation, StdFn, TaskOp};
use crate::mir::*;
use crate::types::{Ty, TyKind, Types};
use std::collections::BTreeMap;

type Id = u32;

/// What a place holds.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Node {
    /// Zeros; `true` when what was there was given away.
    Zero(bool),
    Const(i128),
    /// A value with nothing to count.
    Plain(Id),
    /// What is in the program's data, which no count holds.
    Static,
    /// A counted value, or one of a type that holds some, not looked into.
    Object(Id),
    Parts(Vec<Node>),
    Variant(u32, Vec<Node>),
    /// The address of a place, which the local that holds it stands for.
    Address(Box<Loc>),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Loc {
    root: Root,
    path: Vec<usize>,
    ty: Ty,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Root {
    Local(Local),
    /// Inside a value: the whole of a box, a `Ref` or a cell, or the element
    /// an index names.
    In(Id, Option<Node>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Home {
    /// The caller holds it.
    Caller,
    /// Another value holds it.
    In(Id),
}

/// What is known of the count that the runtime has of one that has none here:
/// it is at least this, and whether it is just this.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Counts {
    least: u8,
    just: bool,
}

impl Counts {
    const SOME: Counts = Counts { least: 1, just: false };
    const ONE: Counts = Counts { least: 1, just: true };
    /// Its names may be of two arrays, so a count taken by one of them says
    /// nothing of what another has.
    const OF_TWO: Counts = Counts { least: 0, just: false };

    /// With one more. Past three it says no more, as a loop may take one a turn.
    fn more(self) -> Counts {
        match self.least {
            0 => self,
            1 | 2 => Counts { least: self.least + 1, ..self },
            _ => Counts { just: false, ..self },
        }
    }

    /// With one less, but for the last, which stays of one of a region.
    fn less(self) -> Counts {
        Counts { least: if self.least > 1 { self.least - 1 } else { self.least }, ..self }
    }

    fn several(self) -> bool {
        self.least > 1
    }
}

#[derive(Clone, Debug)]
struct Info {
    ty: Ty,
    /// The counts the frame holds of it.
    count: i32,
    homes: Vec<Home>,
    /// Of a region, or of the data: its count says nothing.
    loose: bool,
    /// Of the program's data, which a write copies: the copy has a count.
    data: bool,
    /// Whether it lives in a region that ends with the function, and whether
    /// something in it does.
    region: bool,
    /// Whether it was surely made in a region, that one or one its caller gave,
    /// and so lets go of nothing it holds. One that is not `loose` too is there
    /// or on the heap, as its last change found it: the frame lets go of it
    /// once, which is right of both.
    sure: bool,
    holds: bool,
    /// The runtime's count of one that is `loose`, by which a change of it is in
    /// place or in a copy.
    counts: Counts,
    /// Whether one of a region holds something with a count of the frame's.
    lent: bool,
    /// Whether it was met inside another value, and not made by a statement.
    found: bool,
    made: (u32, u32),
}

impl Info {
    /// Whether two are held alike, and end alike.
    fn held_as(&self, other: &Info) -> bool {
        let flags = |info: &Info| (info.loose, info.data, info.region, info.sure, info.holds, info.found);
        (self.counts, self.lent) == (other.counts, other.lent)
            && self.count == other.count
            && self.homes == other.homes
            && flags(self) == flags(other)
    }

    fn counts_are(&mut self, counts: Counts) {
        if self.loose {
            self.counts = counts;
        }
    }

    /// Something else may have taken a count of it.
    fn counted_by_more(&mut self) {
        self.counts_are(Counts { just: false, ..self.counts });
    }

    /// A count of it went to something else, that may let go of it.
    fn given_on(&mut self) {
        self.counts_are(Counts { just: false, ..self.counts.less() });
    }
}

#[derive(Clone, Debug, Default)]
struct Contents {
    whole: Option<Node>,
    elements: Vec<(Node, Node)>,
    /// The indices that were in bounds since its length may have changed.
    within: Vec<Node>,
    /// The number past which a loop gave elements away one by one, at numbers
    /// that nothing says any more.
    gone: Option<i128>,
}

#[derive(Clone, Debug)]
enum Fact {
    /// The variant of the value.
    Tag(Id),
    /// Whether the number is the constant, or is not.
    Is(Id, i128, bool),
    Not(Id),
    /// Whether the task unwinds, after the statement before, and whether a
    /// value may have come with it.
    Unwinding(Last, bool),
    /// Whether the task is cancelled, after the same.
    Cancelled(Last),
    /// Whether the task of a `Join` started: one that did not is zeros.
    Started(Id),
    /// Whether what a `recover` holds failed: if not, it is left there.
    Failed,
    /// Whether the panic that unwinds waited for new code: then it is over.
    Held,
}

/// Which panics a check can hear, apart from a failing index.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Panics {
    #[default]
    Any,
    /// The generated code skips the check just after an inline operation.
    Inline,
    /// After a jump, another check or a release of nothing, only a panic
    /// from another task can arrive.
    OtherTasks,
}

/// What a check for a panic or a cancel asks of the statement before it.
#[derive(Clone, Debug, Default)]
struct Last {
    /// What it writes, which a panic leaves zeros.
    written: Vec<Local>,
    /// Whether it may give a value while the task unwinds.
    may: bool,
    /// What there was before it, when an index it reads may panic: then it
    /// did nothing.
    before: Option<std::rc::Rc<State>>,
    panics: Panics,
    /// Whether it is a call, which may give what it has when a reload ends its
    /// wait. Any other operation then gave nothing.
    calls: bool,
}

#[derive(Clone, Debug, Default)]
struct State {
    env: Vec<Node>,
    ids: BTreeMap<Id, Info>,
    contents: BTreeMap<Id, Contents>,
    facts: BTreeMap<Id, Fact>,
    known: BTreeMap<Id, i128>,
    not: BTreeMap<Id, Vec<i128>>,
    next: Id,
    lost: Option<String>,
    last: Option<Last>,
    /// Whether the task is known to end what it runs, which the next check of
    /// a caller put in place asks: 1 cancelled, 3 as a panic unwinds, 4 as a
    /// deadline's does, whose wait gave a value.
    ending: i64,
    /// The `recover`s and the `within`s the function is in.
    inside: u32,
    /// Whether the statement at hand asks an index not known to be in bounds.
    misses: bool,
}

enum Stop {
    /// No run goes this way.
    Never,
    Unknown(Why),
    Refused(String),
}

type Go<T> = Result<T, Stop>;

pub struct Signatures {
    takes: Vec<Vec<bool>>,
    loans: Vec<Vec<bool>>,
}

struct Walk<'a> {
    body: &'a Body,
    types: &'a Types,
    signatures: &'a Signatures,
    at: (u32, u32),
    in_region: FastSet<(u32, u32)>,
    own_region: FastSet<(u32, u32)>,
    /// The calls that are given one, for what they return and nothing else.
    called_in: FastSet<(u32, u32)>,
    /// How it tells the states of a crowded block apart: 0 whole, 1 by pairs
    /// of their parts, 2 by parts.
    level: u8,
    /// Whether it tells them so from the first, and not only once there are
    /// many.
    sparing: bool,
    /// How much a walk may take, three times as much when `sparing`.
    work: u64,
    /// Whether each local has something to let go of, which its type is asked
    /// once: folding wants it of every local each time.
    drops: Vec<bool>,
    decides: Vec<bool>,
    endless: Vec<Option<FastSet<usize>>>,
    rewrites: Vec<Vec<u64>>,
    /// The indexes that a statement asks again, on every way to it, with
    /// nothing between that makes the array shorter or changes the index.
    asked: FastSet<((u32, u32), Place)>,
}

pub enum Outcome {
    Right,
    Refused(String),
    Cut(Why),
}

/// Why a body is not judged whole: it has very many ways, and those of a
/// crowded block were told apart by pairs of their parts, or by each part; it
/// has more than are walked, or the walk is longer than it may be; or it has
/// what the check does not know, which is no fault of the body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    ByPairs,
    ByParts,
    Ways,
    Steps,
    CArray,
    Array,
    Changed,
    Condition,
    Indexed,
    Loan,
    LookedInto,
    Shape,
    Variant,
}

impl Why {
    /// Each at its own number, which is what is remembered of it.
    const ALL: [Why; 13] = [
        Why::ByPairs,
        Why::ByParts,
        Why::Ways,
        Why::Steps,
        Why::CArray,
        Why::Array,
        Why::Changed,
        Why::Condition,
        Why::Indexed,
        Why::Loan,
        Why::LookedInto,
        Why::Shape,
        Why::Variant,
    ];

    fn text(self) -> &'static str {
        match self {
            Why::ByPairs => "by pairs",
            Why::ByParts => "by parts",
            Why::Ways => "ways",
            Why::Steps => "steps",
            Why::CArray => "C array",
            Why::Array => "array",
            Why::Changed => "changed",
            Why::Condition => "condition",
            Why::Indexed => "indexed",
            Why::Loan => "loan",
            Why::LookedInto => "looked into",
            Why::Shape => "shape",
            Why::Variant => "variant",
        }
    }
}

/// The states told apart where ways join. Past `WIDEN` of them, numbers are no
/// longer told apart by their value. Past `MANY`, a state goes on only if two
/// of its parts were not met together there, and past `PAIRS`, if one was not
/// met. At `END` the walk ends, as it does past its work: it is made once more
/// with the parts alone told apart from the first, and if that ends so too, the
/// check gives up.
const WIDEN: usize = 16;
const MANY: usize = 96;
const PAIRS: usize = 400;
const END: usize = 3000;
/// How much a body may take, and three times as much by its parts, where time
/// is no matter. It is counted and not timed, so that the answer is the same on
/// every machine and in every build of the compiler.
pub const WORK: u64 = 20_000_000;
/// The values that a state may have where ways join, as a loop that puts one
/// more in what it makes at each turn never comes back to a state it had. The
/// most in a function judged whole was 64, in a hundred programs of the cases.
const VALUES: usize = 256;

pub fn signatures(bodies: &[Body]) -> Signatures {
    Signatures {
        takes: bodies.iter().map(|body| body.takes.clone()).collect(),
        loans: bodies.iter().map(|body| body.loans.clone()).collect(),
    }
}

/// Judges `body` with no more than `work`, and three times that by its parts.
pub fn check(body: &Body, types: &Types, signatures: &Signatures, work: u64) -> Outcome {
    if body.blocks.is_empty() {
        return Outcome::Right;
    }
    let regional = body.region.iter().map(|&(at, _)| at);
    let calls = body.region_calls.iter().map(|&(at, _)| at);
    let mut walk = Walk {
        body,
        types,
        signatures,
        at: (0, 0),
        in_region: regional.chain(calls).chain(body.given.iter().copied()).map(from_one).collect(),
        own_region: (body.region.iter().map(|&(at, _)| at))
            .chain(body.region_calls.iter().filter(|(_, region)| region.is_some()).map(|&(at, _)| at))
            .map(from_one)
            .collect(),
        called_in: body.region_calls.iter().map(|&(at, _)| from_one(at)).collect(),
        level: 0,
        sparing: false,
        work,
        drops: body.locals.iter().map(|&ty| types.needs_drop(ty)).collect(),
        decides: before::decides(body),
        endless: before::endless(body),
        rewrites: before::rewrites(body),
        asked: before::asked(body, types, signatures),
    };
    let mut outcome = walk.run();
    // A long body is judged in part rather than not at all.
    if let Outcome::Cut(Why::Steps | Why::Ways) = outcome {
        (walk.sparing, walk.level) = (true, 2);
        outcome = walk.run();
    }
    match outcome {
        Outcome::Right if walk.level == 1 => Outcome::Cut(Why::ByPairs),
        Outcome::Right if walk.level > 1 => Outcome::Cut(Why::ByParts),
        outcome => outcome,
    }
}

/// `Walk::at` counts the statements of a block from one.
fn from_one((block, at): (u32, u32)) -> (u32, u32) {
    (block, at + 1)
}

impl Last {
    /// The next check does not come just after the statement.
    fn past_inline(&mut self) {
        if self.panics == Panics::Inline {
            self.panics = Panics::OtherTasks;
        }
    }
}

impl State {
    fn alive(&self, id: Id) -> bool {
        self.alive_beside(id, &mut Vec::new())
    }

    /// Whether it lives by a holder that is not one of `asked`: two that hold
    /// each other keep neither alive.
    fn alive_beside(&self, id: Id, asked: &mut Vec<Id>) -> bool {
        let Some(info) = self.ids.get(&id) else { return false };
        // Stored and not counted yet: one of its holders has no count of it.
        let owed = -info.count;
        if info.loose || owed < 0 {
            return true;
        }
        asked.push(id);
        let lives = |home: &&Home| match home {
            Home::Caller => true,
            Home::In(holder) => !asked.contains(holder) && self.alive_beside(*holder, asked),
        };
        let lives = info.homes.iter().filter(lives).take(owed as usize + 1).count() > owed as usize;
        asked.pop();
        lives
    }

    fn add(&mut self, id: Id, by: i32) {
        if let Some(info) = self.ids.get_mut(&id)
            && !info.loose
        {
            info.count += by;
        }
    }

    fn new_id(&mut self) -> Id {
        self.next += 1;
        self.next
    }

    fn plain(&mut self) -> Node {
        Node::Plain(self.new_id())
    }

    fn base(&self, root: &Root) -> Option<&Node> {
        match root {
            Root::Local(local) => self.env.get(local.0 as usize),
            Root::In(id, None) => self.contents.get(id)?.whole.as_ref(),
            Root::In(id, Some(key)) => {
                self.contents.get(id)?.elements.iter().find(|(known, _)| known == key).map(|(_, node)| node)
            }
        }
    }

    fn base_mut(&mut self, root: &Root) -> &mut Node {
        match root {
            Root::Local(local) => &mut self.env[local.0 as usize],
            Root::In(id, None) => self.contents.entry(*id).or_default().whole.get_or_insert(Node::Zero(false)),
            Root::In(id, Some(key)) => {
                let elements = &mut self.contents.entry(*id).or_default().elements;
                let at = elements.iter().position(|(known, _)| known == key).unwrap_or_else(|| {
                    elements.push((key.clone(), Node::Zero(false)));
                    elements.len() - 1
                });
                &mut elements[at].1
            }
        }
    }

    fn get(&self, loc: &Loc) -> Node {
        let Some(mut node) = self.base(&loc.root) else { return Node::Zero(false) };
        for &step in &loc.path {
            match node {
                Node::Parts(parts) | Node::Variant(_, parts) if step < parts.len() => node = &parts[step],
                _ => return Node::Zero(false),
            }
        }
        node.clone()
    }

    fn set(&mut self, loc: &Loc, value: Node) {
        let mut node = self.base_mut(&loc.root);
        for &step in &loc.path {
            match node {
                Node::Parts(parts) | Node::Variant(_, parts) if step < parts.len() => node = &mut parts[step],
                _ => return,
            }
        }
        *node = value;
    }

    /// Puts another node wherever one is.
    fn substitute(&mut self, from: &Node, to: &Node) {
        fn within(node: &mut Node, from: &Node, to: &Node) {
            if node == from {
                *node = to.clone();
                return;
            }
            match node {
                Node::Parts(parts) | Node::Variant(_, parts) => {
                    parts.iter_mut().for_each(|part| within(part, from, to))
                }
                Node::Address(loc) => {
                    if let Root::In(_, Some(key)) = &mut loc.root {
                        within(key, from, to);
                    }
                }
                _ => {}
            }
        }
        self.env.iter_mut().for_each(|node| within(node, from, to));
        for contents in self.contents.values_mut() {
            contents.whole.iter_mut().for_each(|node| within(node, from, to));
            for (key, node) in &mut contents.elements {
                within(key, from, to);
                within(node, from, to);
            }
            contents.within.iter_mut().for_each(|key| within(key, from, to));
        }
    }
}

fn leaves(node: &Node, found: &mut Vec<Id>) {
    match node {
        Node::Object(id) => found.push(*id),
        Node::Parts(parts) | Node::Variant(_, parts) => parts.iter().for_each(|part| leaves(part, found)),
        _ => {}
    }
}

fn objects(node: &Node) -> Vec<Id> {
    let mut found = Vec::new();
    leaves(node, &mut found);
    found
}

fn given_away(node: &Node) -> bool {
    match node {
        Node::Zero(given) => *given,
        Node::Parts(parts) | Node::Variant(_, parts) => parts.iter().any(given_away),
        _ => false,
    }
}

impl Walk<'_> {
    fn info(&self, ty: Ty, count: i32, homes: Vec<Home>, loose: bool) -> Info {
        Info {
            ty,
            count,
            homes,
            loose,
            data: false,
            region: false,
            sure: false,
            holds: false,
            counts: Counts::SOME,
            lent: false,
            found: false,
            made: self.at,
        }
    }

    /// A value nothing is known of.
    fn fresh(&self, state: &mut State, ty: Ty, count: i32, homes: Vec<Home>) -> Node {
        if !self.types.needs_drop(ty) {
            return state.plain();
        }
        let loose = count > 0 && self.in_region.contains(&self.at);
        let id = state.new_id();
        let region = loose && self.own_region.contains(&self.at);
        state.ids.insert(id, Info { region, sure: loose, ..self.info(ty, count, homes, loose) });
        Node::Object(id)
    }

    /// An array of constants, or an empty one, which an ordinary build makes
    /// once, in the program's data. A live one makes it each time.
    fn of_the_data(&self, state: &mut State, id: Id) {
        if self.body.osr.is_none() {
            let info = state.ids.get_mut(&id).unwrap();
            (info.loose, info.data, info.region, info.sure) = (true, true, false, false);
        }
    }

    fn object(&self, state: &mut State, info: Info) -> Node {
        let id = state.new_id();
        state.ids.insert(id, info);
        Node::Object(id)
    }

    fn parts(&self, ty: Ty, variant: Option<u32>) -> Go<Vec<Ty>> {
        match variant {
            None => self.types.components(ty),
            Some(variant) => self.types.variants(ty).and_then(|all| all.into_iter().nth(variant as usize)),
        }
        .ok_or(Stop::Unknown(Why::Shape))
    }

    /// Looks into an object: what holds it holds its parts, each with the
    /// counts it had.
    fn expand(&self, state: &mut State, id: Id, variant: Option<u32>) -> Go<()> {
        let Some(info) = state.ids.get(&id).cloned() else { return Ok(()) };
        if let Some(variant) = variant
            && state.not.get(&id).is_some_and(|not| not.contains(&(variant as i128)))
        {
            return Err(Stop::Never);
        }
        // An operation makes its value in a region, and its error never. What
        // is read out of another value is all of one region.
        let mut info = info;
        if variant == Some(1)
            && info.loose
            && !info.found
            && matches!(self.types.kind(self.types.repr(info.ty)), TyKind::Result(..))
            && !self.made_by_a_function(info.made)
        {
            (info.loose, info.region, info.sure) = (false, false, false);
        }
        let mut made = Vec::new();
        let parts = self.parts(info.ty, variant)?;
        // A part may be something else's too.
        info.counts = Counts::SOME;
        for part in parts {
            let boxed = self.types.is_boxed(self.types.repr(info.ty), part);
            made.push(match boxed || self.types.needs_drop(part) {
                true => self.object(state, Info { ty: part, ..info.clone() }),
                false => state.plain(),
            });
        }
        let to = match variant {
            None => Node::Parts(made),
            Some(variant) => Node::Variant(variant, made),
        };
        state.substitute(&Node::Object(id), &to);
        state.ids.remove(&id);
        if let Some(variant) = variant {
            let tags: Vec<Id> = state
                .facts
                .iter()
                .filter(|(_, fact)| matches!(fact, Fact::Tag(of) if *of == id))
                .map(|(&p, _)| p)
                .collect();
            for tag in tags {
                state.substitute(&Node::Plain(tag), &Node::Const(variant as i128));
                state.known.insert(tag, variant as i128);
            }
        }
        Ok(())
    }

    fn made_by_a_function(&self, (block, at): (u32, u32)) -> bool {
        let statement = (at as usize).checked_sub(1).and_then(|at| self.body.blocks[block as usize].stmts.get(at));
        matches!(statement, Some(Statement::Assign(_, rvalue, _)) if matches!(**rvalue, Rvalue::Call(Callee::Fn(_), _)))
    }

    /// Makes the node at a place show its parts.
    fn shape(&self, state: &mut State, loc: &Loc, variant: Option<u32>) -> Go<()> {
        match state.get(loc) {
            Node::Parts(_) if variant.is_none() => Ok(()),
            Node::Variant(known, _) if variant == Some(known) => Ok(()),
            Node::Variant(..) => Err(Stop::Never),
            Node::Object(id) => self.expand(state, id, variant),
            Node::Zero(given) => {
                if variant.is_some_and(|variant| variant != 0) {
                    return Err(Stop::Never);
                }
                let zeros = vec![Node::Zero(given); self.parts(loc.ty, variant)?.len()];
                state.set(loc, variant.map_or_else(|| Node::Parts(zeros.clone()), |v| Node::Variant(v, zeros.clone())));
                Ok(())
            }
            Node::Plain(id) => {
                if let Some(variant) = variant
                    && (state.known.get(&id).is_some_and(|&known| known != variant as i128)
                        || state.not.get(&id).is_some_and(|not| not.contains(&(variant as i128))))
                {
                    return Err(Stop::Never);
                }
                let parts: Vec<Node> = self.parts(loc.ty, variant)?.iter().map(|_| state.plain()).collect();
                state.set(loc, variant.map_or_else(|| Node::Parts(parts.clone()), |v| Node::Variant(v, parts.clone())));
                Ok(())
            }
            _ => Err(Stop::Unknown(Why::Shape)),
        }
    }

    /// What holds one count of it more than one holder, as a copy does.
    fn shared(info: &Info) -> bool {
        info.count + info.homes.len() as i32 > 1
    }

    /// Whether nothing else has one of a region, which has a count too that
    /// is not followed: its names say it.
    fn named_once(state: &State, id: Id) -> bool {
        let held = state
            .contents
            .values()
            .flat_map(|contents| contents.whole.iter().chain(contents.elements.iter().map(|(_, node)| node)));
        state.env.iter().chain(held).flat_map(objects).filter(|&other| other == id).count() <= 1
    }

    /// Whether something a collection holds has a count: one of the heap counts
    /// all it holds, and one of a region what the frame put there.
    fn counts(&self, state: &State, id: Id) -> bool {
        let info = &state.ids[&id];
        self.elements(info.ty) == Some(true) && if info.sure { info.lent } else { !info.loose }
    }

    /// Whether the elements of a collection have something to let go of, and
    /// none of what is no collection.
    fn elements(&self, ty: Ty) -> Option<bool> {
        match self.types.kind(self.types.repr(ty)) {
            TyKind::Array(of) | TyKind::Deque(of) | TyKind::Set(of) => Some(self.types.needs_drop(*of)),
            TyKind::Map(key, value) => Some(self.types.needs_drop(*key) || self.types.needs_drop(*value)),
            _ => None,
        }
    }

    /// Before a write into a value at a place: a shared one is copied.
    fn unique(&self, state: &mut State, loc: &Loc, id: Id) -> Go<Id> {
        let info = state.ids[&id].clone();
        if self.elements(info.ty).is_some() && (info.data || info.sure) {
            return self.unique_of_a_region(state, loc, id, false);
        }
        if info.data {
            // The data stays as it is for whatever else names it.
        } else if info.loose {
            if Self::named_once(state, id) {
                return Ok(id);
            }
        } else if info.count <= 0 && info.homes.iter().all(|home| *home == Home::Caller) && !info.homes.is_empty() {
            return Err(Stop::Refused("writes into a value its caller only lends".into()));
        } else if !Self::shared(&info) {
            return Ok(id);
        }
        let given = self.elements(info.ty).is_some() && self.given_a_region();
        if given && self.counts(state, id) {
            let copied = self.tell(state, id);
            return Err(Stop::Refused(format!(
                "counts what is in {copied} for a copy in a region, which lets go of nothing"
            )));
        }
        let region = given && self.own_region.contains(&self.at);
        let made = Info { region, sure: given, holds: info.holds, ..self.info(info.ty, 1, Vec::new(), given) };
        self.copied(state, loc, id, made)
    }

    /// Whether the statement is given a region for the room of what it writes.
    /// That of a call is for what it returns, and not for what it is lent.
    fn given_a_region(&self) -> bool {
        self.in_region.contains(&self.at) && !self.called_in.contains(&self.at)
    }

    /// Before a change of a collection of a region or of the program's data,
    /// which `grows` it or not. It is there still only as far as that is proven:
    /// the change is given a region, and nothing in it has a count; or it is in
    /// place, as the runtime does for one whose count is one and that has the
    /// room. Else it may go on the heap, where it is let go of, with all that
    /// it holds then. What is of neither is refused, right or wrong. A change
    /// of one that is empty may do nothing, so whether its count is one after it
    /// is for who knows that it wrote to say (`wrote`).
    fn unique_of_a_region(&self, state: &mut State, loc: &Loc, id: Id, grows: bool) -> Go<Id> {
        let info = state.ids[&id].clone();
        let held = matches!(loc.root, Root::In(holder, _) if !self.lets_go(state, holder));
        let refused = |state: &State, why: &str| Err(Stop::Refused(format!("{why} {}", self.tell(state, id))));
        let given = self.given_a_region();
        let region = given && self.own_region.contains(&self.at) || info.region;
        let there = Info { region, sure: true, ..self.info(info.ty, 1, Vec::new(), true) };
        if info.data {
            return match (given, held) {
                (true, _) => self.copied(state, loc, id, there),
                (false, true) => refused(state, "puts on the heap, in what lets go of nothing, a copy of"),
                (false, false) => self.copied(state, loc, id, self.info(info.ty, 1, Vec::new(), false)),
            };
        }
        // One of the two places, which has the count the check has.
        if !info.loose && !Self::shared(&info) {
            return Ok(id);
        }
        if info.loose && info.counts == Counts::ONE && (given || !grows) {
            state.ids.get_mut(&id).unwrap().region = region;
            // One that grows is moved, and what was there is there still.
            if grows {
                self.may_be_two(state, id);
            }
            return Ok(id);
        }
        if given {
            if info.lent {
                return refused(state, "copies in a region, which lets go of nothing, what is counted in");
            }
            // In place or a copy: what is written there may be under the other
            // names of it too, and is taken to be.
            if info.loose && !info.counts.several() {
                state.ids.get_mut(&id).unwrap().region = region;
                self.may_be_two(state, id);
                self.counted_more(state, &Node::Object(id), false);
                return Ok(id);
            }
            return self.copied(state, loc, id, Info { holds: info.holds, ..there });
        }
        if held {
            return refused(state, "may put on the heap, in what lets go of nothing,");
        }
        // The copy of a shared one counts all that it holds.
        let copied = info.loose && info.counts.several();
        if info.lent && !copied {
            return refused(state, "may let go on the heap of what the frame holds in");
        }
        let made = Info { holds: info.holds || info.region, ..self.info(info.ty, 1, Vec::new(), false) };
        let made = if copied { made } else { Info { region: info.region, holds: info.holds, sure: true, ..made } };
        self.copied(state, loc, id, made)
    }

    /// A change by one of its names may have left the others what was there.
    fn may_be_two(&self, state: &mut State, id: Id) {
        if !Self::named_once(state, id) {
            state.ids.get_mut(&id).unwrap().counts_are(Counts::OF_TWO);
        }
    }

    /// A count of one of a value is given, and with the last goes what it holds.
    fn may_let_go_of_all(&self, state: &mut State, id: Id) {
        if state.ids.values().all(|info| info.counts == Counts::SOME) {
            return;
        }
        let mut gone = vec![id];
        let mut at = 0;
        while at < gone.len() {
            let holder = gone[at];
            at += 1;
            state.ids.get_mut(&holder).unwrap().given_on();
            let held = state.ids.iter().filter(|(_, info)| info.homes.contains(&Home::In(holder)));
            let held: Vec<Id> = held.map(|(&id, _)| id).filter(|id| !gone.contains(id)).collect();
            gone.extend(held);
        }
    }

    /// Something was written in it by one of its names, so nothing else has the
    /// one that this name has from then on.
    fn wrote(&self, state: &mut State, id: Id) {
        if state.ids[&id].sure && Self::named_once(state, id) {
            state.ids.get_mut(&id).unwrap().counts_are(Counts::ONE);
        }
    }

    /// Something may have taken a count of what a value holds, however deep, and
    /// of the value itself if `whole`.
    fn counted_more(&self, state: &mut State, node: &Node, whole: bool) {
        let (first, mut seen) = (objects(node), Vec::new());
        let mut next = first.clone();
        while let Some(id) = next.pop() {
            if seen.contains(&id) {
                continue;
            }
            seen.push(id);
            if let Some(info) = state.ids.get_mut(&id).filter(|_| whole || !first.contains(&id)) {
                info.counted_by_more();
            }
            if let Some(contents) = state.contents.get(&id) {
                next.extend(contents.whole.iter().flat_map(objects));
                next.extend(contents.elements.iter().flat_map(|(_, node)| objects(node)));
            }
        }
    }

    /// Puts `made` where one was, with all that it held, for a change to write.
    fn copied(&self, state: &mut State, loc: &Loc, id: Id, mut made: Info) -> Go<Id> {
        let new = state.new_id();
        match &loc.root {
            Root::Local(_) => self.spend(state, &Node::Object(id), "copies to write")?,
            Root::In(holder, _) => {
                let info = state.ids.get_mut(&id).unwrap();
                if let Some(at) = info.homes.iter().position(|home| *home == Home::In(*holder)) {
                    info.homes.remove(at);
                }
                info.given_on();
                (made.count, made.homes) = (!self.lets_go(state, *holder) as i32, vec![Home::In(*holder)]);
            }
        }
        state.ids.insert(new, made);
        if let Some(contents) = state.contents.get(&id).cloned() {
            for node in contents.whole.iter().chain(contents.elements.iter().map(|(_, node)| node)) {
                for leaf in objects(node) {
                    if let Some(info) = state.ids.get_mut(&leaf) {
                        info.homes.push(Home::In(new));
                        info.counted_by_more();
                    }
                }
            }
            state.contents.insert(new, contents);
        }
        state.set(loc, Node::Object(new));
        Ok(new)
    }

    fn resolve(&self, state: &mut State, place: &Place, write: bool) -> Go<Loc> {
        let mut loc =
            Loc { root: Root::Local(place.local), path: Vec::new(), ty: self.body.locals[place.local.0 as usize] };
        if let Node::Address(target) = &state.env[place.local.0 as usize] {
            loc = (**target).clone();
            if matches!(loc.root, Root::In(id, _) if !state.ids.contains_key(&id)) {
                return Err(Stop::Unknown(Why::Loan));
            }
        }
        for (step, proj) in place.path.iter().enumerate() {
            let ty = project(self.types, loc.ty, *proj);
            match *proj {
                Proj::Field(index) => self.part(state, &mut loc, None, index, ty, write)?,
                Proj::Variant(variant, index) => self.part(state, &mut loc, Some(variant), index, ty, write)?,
                Proj::Index(index, _) | Proj::InBounds(index) => {
                    let of_c = matches!(self.types.kind(self.types.repr(loc.ty)), TyKind::CArray(..));
                    if of_c && self.types.needs_drop(ty) {
                        return Err(Stop::Unknown(Why::CArray));
                    }
                    let id = match state.get(&loc) {
                        // An array of C holds nothing that is counted: which
                        // element it is says nothing.
                        _ if of_c => {
                            let info = self.info(loc.ty, 1, Vec::new(), true);
                            let Node::Object(id) = self.object(state, info) else { unreachable!() };
                            id
                        }
                        Node::Object(id) => id,
                        Node::Zero(true) => return Err(Stop::Refused("reads an element of what it gave away".into())),
                        Node::Zero(false) => return Err(Stop::Never),
                        Node::Static => {
                            // The program's data, which a write copies.
                            let info = Info { data: true, ..self.info(loc.ty, 1, Vec::new(), true) };
                            let node = self.object(state, info);
                            state.set(&loc, node.clone());
                            let Node::Object(id) = node else { unreachable!() };
                            id
                        }
                        _ => return Err(Stop::Unknown(Why::Indexed)),
                    };
                    if !state.alive(id) {
                        return Err(Stop::Refused(format!("reads an element of {} let go of", self.tell(state, id))));
                    }
                    let id = if write && !of_c { self.unique(state, &loc, id)? } else { id };
                    if write {
                        self.wrote(state, id);
                    }
                    let key = state.env[index.0 as usize].clone();
                    if given_away(&key) {
                        return Err(Stop::Refused("finds an element by what it gave away".into()));
                    }
                    if matches!(proj, Proj::Index(..)) {
                        let within = &mut state.contents.entry(id).or_default().within;
                        if !within.contains(&key) {
                            within.push(key.clone());
                            state.misses |= !self.asked.contains(&(self.at, before::bounds_of(place, step)));
                        }
                    }
                    self.enter(state, id, Some(key), ty, &mut loc);
                }
                Proj::Deref | Proj::Captures(_) => {
                    let id = match state.get(&loc) {
                        Node::Object(id) => id,
                        Node::Zero(true) => return Err(Stop::Refused("looks into what it gave away".into())),
                        Node::Zero(false) => return Err(Stop::Never),
                        _ => return Err(Stop::Unknown(Why::LookedInto)),
                    };
                    if !state.alive(id) {
                        return Err(Stop::Refused(format!("looks into {} let go of", self.tell(state, id))));
                    }
                    self.enter(state, id, None, ty, &mut loc);
                }
            }
        }
        Ok(loc)
    }

    /// Goes into the value `id` holds.
    fn enter(&self, state: &mut State, id: Id, key: Option<Node>, ty: Ty, loc: &mut Loc) {
        let past = |state: &State, at: &Node| match at {
            Node::Const(at) => {
                state.contents.get(&id).and_then(|contents| contents.gone).is_some_and(|gone| *at > gone)
            }
            _ => false,
        };
        let taken = key.as_ref().is_some_and(|at| past(state, at));
        let root = Root::In(id, key);
        if taken && state.base(&root).is_none() {
            *state.base_mut(&root) = Node::Zero(true);
        } else if state.base(&root).is_none() {
            let node = self.fresh(state, ty, 0, vec![Home::In(id)]);
            self.taint(state, id, &node);
            for id in objects(&node) {
                state.ids.get_mut(&id).unwrap().found = true;
            }
            // What was in one of a region before the frame gave it anything
            // is of a region too, or of what outlives it: nobody's to count.
            if let Some(&Info { sure: true, lent, .. }) = state.ids.get(&id) {
                for id in objects(&node) {
                    let info = state.ids.get_mut(&id).unwrap();
                    (info.loose, info.sure, info.lent) = (true, true, lent);
                }
            } else if state.ids.get(&id).is_some_and(|info| info.data) {
                // What the program's data holds is of the data.
                for id in objects(&node) {
                    let info = state.ids.get_mut(&id).unwrap();
                    (info.loose, info.data) = (true, true);
                }
            }
            *state.base_mut(&root) = node;
        }
        *loc = Loc { root, path: Vec::new(), ty };
    }

    fn part(&self, state: &mut State, loc: &mut Loc, variant: Option<u32>, index: u32, ty: Ty, write: bool) -> Go<()> {
        let container = self.types.repr(loc.ty);
        self.shape(state, loc, variant)?;
        loc.path.push(index as usize);
        loc.ty = ty;
        if !self.types.is_boxed(container, ty) {
            return Ok(());
        }
        let id = match state.get(loc) {
            Node::Object(id) => id,
            _ => {
                let info = self.info(ty, 1, Vec::new(), true);
                let node = self.object(state, info);
                state.set(loc, node.clone());
                let Node::Object(id) = node else { unreachable!() };
                state.contents.entry(id).or_default().whole = Some(Node::Zero(false));
                id
            }
        };
        if !state.alive(id) {
            return Err(Stop::Refused(format!("looks into {} let go of", self.tell(state, id))));
        }
        // A write into a box that others hold too is into a copy of it.
        let id = if write { self.unique(state, loc, id)? } else { id };
        self.enter(state, id, None, ty, loc);
        Ok(())
    }

    fn tell(&self, state: &State, id: Id) -> String {
        let Some(info) = state.ids.get(&id) else { return "a value".into() };
        let ty = self.types.display(info.ty);
        match info.made {
            (0, 0) => format!("a `{ty}` it was called with"),
            (block, at) => format!("the `{ty}` of b{block}[{}]", at - 1),
        }
    }

    fn alive(&self, state: &State, node: &Node, what: &str) -> Go<()> {
        match objects(node).into_iter().find(|&id| !state.alive(id)) {
            Some(id) => Err(Stop::Refused(format!("{what} {} once let go of", self.tell(state, id)))),
            None => Ok(()),
        }
    }

    fn operand(&self, state: &mut State, operand: &Operand) -> Go<Node> {
        Ok(match operand {
            Operand::Const(Const::Int(value, _)) => Node::Const(*value),
            Operand::Const(Const::Bool(value)) => Node::Const(*value as i128),
            Operand::Const(Const::Char(value)) => Node::Const(*value as i128),
            Operand::Const(Const::Unit) => Node::Const(0),
            Operand::Const(Const::Float(..)) => state.plain(),
            Operand::Const(Const::Str(_) | Const::Bytes(..)) => Node::Static,
            Operand::Copy(place) => {
                let loc = self.resolve(state, place, false)?;
                state.get(&loc)
            }
        })
    }

    /// Reads an operand to work with it.
    fn borrow(&self, state: &mut State, operand: &Operand) -> Go<Node> {
        let node = self.operand(state, operand)?;
        self.alive(state, &node, "reads")?;
        if given_away(&node) {
            return Err(Stop::Refused("reads what it gave away".into()));
        }
        Ok(node)
    }

    /// Whether something in a value was given away, in what it holds too.
    fn lacks(&self, state: &State, node: &Node, seen: &mut Vec<Id>) -> bool {
        given_away(node)
            || objects(node).into_iter().any(|id| {
                if seen.contains(&id) {
                    return false;
                }
                seen.push(id);
                state.contents.get(&id).is_some_and(|contents| {
                    contents
                        .whole
                        .iter()
                        .chain(contents.elements.iter().map(|(_, node)| node))
                        .any(|node| self.lacks(state, node, seen))
                })
            })
    }

    /// What goes somewhere whole has all that it had.
    fn full(&self, state: &State, node: &Node, what: &str) -> Go<()> {
        match state.ending == 0 && self.lacks(state, node, &mut Vec::new()) {
            true => Err(Stop::Refused(format!("{what} what it gave away"))),
            false => Ok(()),
        }
    }

    /// Gives an operand to what holds it from then on, unless it takes a
    /// count of its own.
    fn give(&self, state: &mut State, operand: &Operand, counted: bool) -> Go<Node> {
        let node = self.borrow(state, operand)?;
        self.full(state, &node, "gives")?;
        if !counted {
            self.spend(state, &node, "gives")?;
        }
        Ok(node)
    }

    /// Takes a count that the frame has of what it gives, lets go of or writes
    /// over. All that uses one up does it here, where one that is not there is
    /// refused: who got it may let go of the value, and a retain after comes
    /// too late. Only what is stored may be counted after, in `put_in`.
    fn spend(&self, state: &mut State, node: &Node, what: &str) -> Go<()> {
        for id in objects(node) {
            state.add(id, -1);
            self.may_let_go_of_all(state, id);
            let info = &state.ids[&id];
            if !info.loose && info.count < 0 {
                return Err(Stop::Refused(format!("{what} {}, which it does not own", self.tell(state, id))));
            }
        }
        Ok(())
    }

    /// What comes out of a value may live where something in it does.
    fn taint(&self, state: &mut State, holder: Id, node: &Node) {
        if state.ids.get(&holder).is_some_and(|info| info.holds) {
            for id in objects(node) {
                let info = state.ids.get_mut(&id).unwrap();
                (info.region, info.holds) = (true, true);
            }
        }
    }

    /// And what goes in one is in it.
    fn held_in(&self, state: &mut State, holder: Id, node: &Node) {
        let regional = objects(node).iter().any(|id| state.ids.get(id).is_some_and(|info| info.region || info.holds));
        // And so is it in what holds that one.
        let mut holders = if regional { vec![holder] } else { vec![] };
        while let Some(id) = holders.pop() {
            if let Some(info) = state.ids.get_mut(&id).filter(|info| !info.holds) {
                info.holds = true;
                holders.extend(
                    info.homes.iter().filter_map(|home| if let Home::In(id) = home { Some(*id) } else { None }),
                );
            }
        }
    }

    /// Whether a value lets go of what it holds as it ends, which one of a
    /// region does not: what the frame gives it stays the frame's.
    fn lets_go(&self, state: &State, holder: Id) -> bool {
        !state.ids.get(&holder).is_some_and(|info| info.sure)
    }

    /// What is put in another is held by it, and may be counted with it. What one
    /// of a region is given with a count is the frame's still, or lost.
    fn shares(&self, state: &mut State, holder: Id, node: &Node) {
        let mut lent = false;
        for id in objects(node) {
            if let Some(info) = state.ids.get_mut(&id) {
                info.counted_by_more();
                lent |= !info.loose || info.lent;
            }
        }
        let mut holders = if lent { vec![holder] } else { vec![] };
        while let Some(id) = holders.pop() {
            if let Some(info) = state.ids.get_mut(&id).filter(|info| info.sure && !info.lent) {
                info.lent = true;
                let homes = info.homes.iter();
                holders.extend(homes.filter_map(|home| if let Home::In(id) = home { Some(*id) } else { None }));
            }
        }
    }

    fn put_in(&self, state: &mut State, holder: Id, node: &Node) {
        self.held_in(state, holder, node);
        self.shares(state, holder, node);
        let takes = self.lets_go(state, holder);
        for id in objects(node) {
            if takes {
                state.add(id, -1);
            }
            if let Some(info) = state.ids.get_mut(&id) {
                info.given_on();
                info.homes.push(Home::In(holder));
            }
        }
    }

    fn out_of(&self, state: &mut State, holder: Id, node: &Node) {
        let takes = self.lets_go(state, holder);
        for id in objects(node) {
            if takes {
                state.add(id, 1);
            }
            if let Some(info) = state.ids.get_mut(&id)
                && let Some(at) = info.homes.iter().position(|home| *home == Home::In(holder))
            {
                info.homes.remove(at);
            }
        }
    }

    fn assign(&self, state: &mut State, loc: &Loc, node: Node) {
        if let Root::In(holder, _) = &loc.root {
            let old = state.get(loc);
            self.out_of(state, *holder, &old);
            self.put_in(state, *holder, &node);
        }
        if let Root::In(holder, Some(key)) = &loc.root {
            self.may_be_written(state, *holder, key);
        }
        state.set(loc, node);
    }

    /// An element is written, and one under another name may be the same: an
    /// index that was in bounds of what it held may not be in bounds now.
    fn may_be_written(&self, state: &mut State, holder: Id, key: &Node) {
        let Some(contents) = state.contents.get(&holder) else { return };
        let other = |at: &Node| at != key && !matches!((at, key), (Node::Const(_), Node::Const(_)));
        let same = contents.elements.iter().filter(|(at, _)| other(at)).flat_map(|(_, node)| objects(node));
        for id in same.collect::<Vec<_>>() {
            if let Some(contents) = state.contents.get_mut(&id) {
                contents.within.clear();
            }
        }
    }

    /// What a call that may write a place leaves there: another value, and
    /// what was read of the one before may be gone.
    fn rewritten(&self, state: &mut State, place: &Place) -> Go<()> {
        let loc = self.resolve(state, place, true)?;
        let old = state.get(&loc);
        if let Root::In(holder, _) = &loc.root {
            self.out_of(state, *holder, &old);
        }
        self.spend(state, &old, "writes over")?;
        let holds = objects(&old).iter().any(|id| state.ids.get(id).is_some_and(|info| info.holds));
        let new = match self.types.needs_drop(loc.ty) {
            true => self.object(state, Info { holds, ..self.info(loc.ty, 1, Vec::new(), false) }),
            false => state.plain(),
        };
        if let Root::In(holder, _) = &loc.root {
            self.put_in(state, *holder, &new);
        }
        state.set(&loc, new);
        Ok(())
    }

    fn built(&self, state: &mut State, ty: Ty, variant: Option<u32>, operands: &[Operand]) -> Go<Node> {
        let container = self.types.repr(ty);
        let types = self.parts(ty, variant)?;
        let mut parts = Vec::new();
        for (operand, part) in operands.iter().zip(types) {
            let node = self.operand(state, operand)?;
            self.alive(state, &node, "builds a value of")?;
            self.full(state, &node, "builds a value of")?;
            parts.push(match self.types.is_boxed(container, part) {
                false => node,
                true => {
                    let loose = self.in_region.contains(&self.at);
                    let made = self.object(state, self.info(part, 1, Vec::new(), loose));
                    let Node::Object(id) = made else { unreachable!() };
                    self.put_in(state, id, &node);
                    state.contents.entry(id).or_default().whole = Some(node);
                    made
                }
            });
        }
        Ok(variant.map_or_else(|| Node::Parts(parts.clone()), |variant| Node::Variant(variant, parts.clone())))
    }

    /// What a call or an operation is given may be held with a count more, by what
    /// it gives or by another task. What only reads it and gives a text, or what
    /// has no count, holds nothing; and what puts it somewhere that is followed
    /// says so there (`shares`, and `counted_more` for the source of a slice).
    fn may_be_kept(&self, state: &mut State, ty: Ty, rvalue: &Rvalue, given: &[Place]) {
        let known = match rvalue {
            Rvalue::Use(_) | Rvalue::Aggregate(_) | Rvalue::Variant(..) | Rvalue::Array(..) => true,
            Rvalue::Mutate(..) | Rvalue::AssignSlice(..) => true,
            Rvalue::Unary(..) | Rvalue::Binary(..) | Rvalue::Discriminant(_) | Rvalue::Length(_) => true,
            Rvalue::StrOp(..) | Rvalue::ArrayOp(..) | Rvalue::MapOp(..) | Rvalue::Concat(_) => {
                !self.types.needs_drop(ty) || self.types.repr(ty) == Ty::STRING
            }
            _ => false,
        };
        for place in given.iter().filter(|_| !known) {
            let Ok(loc) = self.resolve(state, place, false) else { continue };
            let node = state.get(&loc);
            self.counted_more(state, &node, true);
        }
    }

    /// The states after an assignment.
    fn assigned(&self, mut state: State, place: &Place, rvalue: &Rvalue) -> Go<Vec<State>> {
        let types = self.types;
        let ty = self.body.place_ty(types, place);
        // Looking into a value gives its parts names of their own, in place
        // of its own. All that the statement looks into is looked into first:
        // `(x, x.part)` would else have the old name of `x` in hand.
        let mut looked = Vec::new();
        rvalue_places(rvalue, &mut |place| looked.push(place.clone()));
        for place in looked.iter().chain([place]).filter(|place| !place.path.is_empty()) {
            // What it refuses it refuses again below, in its order.
            let _ = self.resolve(&mut state, place, false);
        }
        self.may_be_kept(&mut state, ty, rvalue, &looked);
        let node = match rvalue {
            Rvalue::Use(operand) => {
                let node = self.operand(&mut state, operand)?;
                self.alive(&state, &node, "copies")?;
                // A copy of the zeros left by a gift is right, as on the way
                // of a cancel, and so is a count of them. Only a use is not.
                node
            }
            Rvalue::Unary(op, operand) => match (op, self.borrow(&mut state, operand)?) {
                (crate::ast::UnaryOp::Not, Node::Const(value)) if ty == Ty::BOOL => Node::Const((value == 0) as i128),
                (crate::ast::UnaryOp::Not, Node::Plain(id)) if ty == Ty::BOOL => {
                    let new = state.new_id();
                    state.facts.insert(new, Fact::Not(id));
                    Node::Plain(new)
                }
                _ => self.fresh(&mut state, ty, 1, Vec::new()),
            },
            Rvalue::Binary(op, a, b) => {
                let (left, right) = (self.borrow(&mut state, a)?, self.borrow(&mut state, b)?);
                let equal = *op == crate::ast::BinOp::Eq;
                match (left, right) {
                    (Node::Const(a), Node::Const(b)) if equal || *op == crate::ast::BinOp::Ne => {
                        Node::Const(((a == b) == equal) as i128)
                    }
                    (Node::Plain(id), Node::Const(value)) | (Node::Const(value), Node::Plain(id))
                        if equal || *op == crate::ast::BinOp::Ne =>
                    {
                        let new = state.new_id();
                        state.facts.insert(new, Fact::Is(id, value, equal));
                        Node::Plain(new)
                    }
                    _ => self.fresh(&mut state, ty, 1, Vec::new()),
                }
            }
            Rvalue::Discriminant(of) => {
                let loc = self.resolve(&mut state, of, false)?;
                match state.get(&loc) {
                    Node::Variant(variant, _) => Node::Const(variant as i128),
                    Node::Zero(true) => {
                        return Err(Stop::Refused("asks the variant of what it gave away".into()));
                    }
                    Node::Zero(_) => Node::Const(0),
                    Node::Const(value) => Node::Const(value),
                    node @ (Node::Plain(id) | Node::Object(id)) => {
                        self.alive(&state, &node, "asks the variant of")?;
                        match state.known.get(&id) {
                            Some(&known) => Node::Const(known),
                            None => {
                                let new = state.new_id();
                                state.facts.insert(new, Fact::Tag(id));
                                Node::Plain(new)
                            }
                        }
                    }
                    _ => return Err(Stop::Unknown(Why::Variant)),
                }
            }
            Rvalue::Aggregate(operands) => self.built(&mut state, ty, None, operands)?,
            Rvalue::Variant(variant, operands) => self.built(&mut state, ty, Some(*variant), operands)?,
            Rvalue::FnValue(_) => Node::Static,
            Rvalue::Unwinding(_) if state.ending >= 3 => Node::Const(1),
            Rvalue::Cancelled(_) if state.ending != 0 => Node::Const(state.ending.min(3) as i128),
            Rvalue::Unwinding(hears) => {
                let last = state.last.clone().unwrap_or_default();
                let own = matches!(hears, Hears::Own);
                // Keep a known answer in the value itself. Two checks may
                // meet at a branch after the last statement has changed.
                if last.before.is_none() && (last.panics == Panics::Inline || own && last.panics == Panics::OtherTasks)
                {
                    Node::Const(0)
                } else {
                    let new = state.new_id();
                    let may = last.may || !own;
                    state.facts.insert(new, Fact::Unwinding(last, may));
                    Node::Plain(new)
                }
            }
            Rvalue::Cancelled(_) => {
                let last = state.last.clone().unwrap_or_default();
                let new = state.new_id();
                state.facts.insert(new, Fact::Cancelled(last));
                Node::Plain(new)
            }
            Rvalue::Started(join) => match self.borrow(&mut state, join)? {
                Node::Object(id) => {
                    let new = state.new_id();
                    state.facts.insert(new, Fact::Started(id));
                    Node::Plain(new)
                }
                Node::Zero(_) => Node::Const(0),
                _ => state.plain(),
            },
            Rvalue::Array(operands, counted) => {
                let nothing = operands.iter().all(|operand| matches!(operand, Operand::Const(_)));
                let made = self.fresh(&mut state, ty, 1, Vec::new());
                let Node::Object(holder) = made else { return Err(Stop::Unknown(Why::Array)) };
                if nothing {
                    self.of_the_data(&mut state, holder);
                }
                for (index, operand) in operands.iter().enumerate() {
                    let node = self.give(&mut state, operand, counted.get(index) == Some(&true))?;
                    if state.ids[&holder].sure {
                        self.uncounted(&state, holder, &node)?;
                    }
                    self.keep(&mut state, holder, &node);
                }
                // What a call gives may be an array of the program's data, or
                // one that something else has, but not this one.
                self.wrote(&mut state, holder);
                made
            }
            Rvalue::Erase(operand, _, counted) | Rvalue::Spawn(operand, counted, _) => {
                let node = self.give(&mut state, operand, *counted)?;
                let made = self.fresh(&mut state, ty, 1, Vec::new());
                if let (Node::Object(holder), Rvalue::Erase(..)) = (&made, rvalue) {
                    self.keep(&mut state, *holder, &node);
                }
                made
            }
            Rvalue::Reflect(crate::hir::ReflectOp::Box, _, operands, counted) => {
                self.give(&mut state, &operands[0], *counted)?;
                self.fresh(&mut state, ty, 1, Vec::new())
            }
            Rvalue::Reflect(crate::hir::ReflectOp::Name, ..) => Node::Static,
            Rvalue::Pointer(op, operands, counted) => {
                for (index, operand) in operands.iter().enumerate() {
                    let written = *op == crate::hir::PointerOp::Write && index == 1;
                    self.give(&mut state, operand, !written || *counted)?;
                }
                self.fresh(&mut state, ty, 1, Vec::new())
            }
            Rvalue::TestMembers(members) => {
                for (_, operand, counted) in members {
                    self.give(&mut state, operand, *counted)?;
                }
                state.plain()
            }
            Rvalue::TaskOp(TaskOp::Zeroed, ..) => Node::Zero(false),
            // The wait of what it is given, and that text itself.
            Rvalue::TaskOp(TaskOp::SyncAwait, operands, ..) => self.borrow(&mut state, &operands[0])?,
            Rvalue::StrOp(op, operands, _) => match table::given_by_text(*op) {
                table::Text::New => {
                    self.reads(&mut state, rvalue)?;
                    self.fresh(&mut state, ty, 1, Vec::new())
                }
                table::Text::Same => self.borrow(&mut state, &operands[0])?,
                // One that no count holds is given back as it is. It is the
                // function's return, so what a call that ends early left
                // empty goes out empty, as in `returned`.
                table::Text::CopiedOut => {
                    let node = self.operand(&mut state, &operands[0])?;
                    self.alive(&state, &node, "returns")?;
                    self.full(&state, &node, "returns")?;
                    let given = objects(&node);
                    self.spend(&mut state, &node, "copies out")?;
                    if given.is_empty() { node } else { self.fresh(&mut state, ty, 1, Vec::new()) }
                }
            },
            Rvalue::TaskOp(TaskOp::IsZeroed, operands, ..) => match self.operand(&mut state, &operands[0])? {
                Node::Zero(_) => Node::Const(1),
                _ => state.plain(),
            },
            Rvalue::TaskOp(op, operands, counted, _) => {
                let out = matches!(op, TaskOp::Shared(crate::hir::SharedOp::Exchange)).then_some(4);
                for (index, operand) in operands.iter().enumerate() {
                    if Some(index) == out {
                        continue;
                    }
                    let counted =
                        !table::kept_by_task(*op).contains(&index) || counted.get(index).copied().unwrap_or(false);
                    self.give(&mut state, operand, counted)?;
                }
                let seen = match out.and_then(|out| operands.get(out)) {
                    Some(Operand::Copy(seen)) => seen,
                    _ => {
                        let node = self.fresh(&mut state, ty, 1, Vec::new());
                        return self.written(state, place, rvalue, node);
                    }
                };
                // What it saw there comes beside the result, and neither does
                // once it panicked.
                let node = self.fresh(&mut state, self.body.place_ty(types, seen), 1, Vec::new());
                let loc = self.resolve(&mut state, seen, true)?;
                self.assign(&mut state, &loc, node);
                let node = self.fresh(&mut state, ty, 1, Vec::new());
                let mut states = self.written(state, place, rvalue, node)?;
                let lasts = states.iter_mut().filter_map(|state| state.last.as_mut());
                lasts.for_each(|last| last.written.push(seen.local));
                return Ok(states);
            }
            Rvalue::Select(cases, blocking, _) => return self.selected(state, place, cases, *blocking),
            Rvalue::Concat(pieces) => {
                for piece in pieces {
                    match piece {
                        Piece::Text(_) => {}
                        Piece::Value(operand, _) => {
                            self.borrow(&mut state, operand)?;
                        }
                        Piece::Taken(taken) => {
                            let node = self.borrow(&mut state, &Operand::Copy(taken.clone()))?;
                            let loc = self.resolve(&mut state, taken, false)?;
                            self.assign(&mut state, &loc, Node::Zero(false));
                            self.spend(&mut state, &node, "appends to")?;
                        }
                    }
                }
                self.fresh(&mut state, ty, 1, Vec::new())
            }
            Rvalue::ArrayOp(op, operands, _) => {
                for operand in operands {
                    self.borrow(&mut state, operand)?;
                }
                let made = self.fresh(&mut state, ty, 1, Vec::new());
                if let (ArrayOp::New, Node::Object(id)) = (op, &made) {
                    self.of_the_data(&mut state, *id);
                }
                made
            }
            // An empty map is the program's data until something goes in it.
            Rvalue::MapOp(crate::hir::MapOp::New, ..) => {
                self.object(&mut state, Info { data: true, ..self.info(ty, 1, Vec::new(), true) })
            }
            Rvalue::AssignSlice(target, bounds, from, _) => {
                for operand in bounds.iter().flatten() {
                    self.borrow(&mut state, operand)?;
                }
                let source = self.borrow(&mut state, from)?;
                self.borrow(&mut state, &Operand::Copy(target.clone()))?;
                let loc = self.resolve(&mut state, target, true)?;
                if state.get(&loc) == Node::Static {
                    let data = self.object(&mut state, Info { data: true, ..self.info(loc.ty, 1, Vec::new(), true) });
                    state.set(&loc, data);
                }
                let before = state.get(&loc);
                match before {
                    Node::Object(id) => {
                        let itself = source == before;
                        // Each element is counted for the array it is written into.
                        let counted = objects(&source).into_iter().find(|&id| !itself && self.counts(&state, id));
                        let into = self.unique(&mut state, &loc, id)?;
                        if !itself {
                            self.counted_more(&mut state, &source, false);
                        }
                        if state.ids[&into].sure {
                            if let Some(from) = counted {
                                let (from, into) = (self.tell(&state, from), self.tell(&state, into));
                                return Err(Stop::Refused(format!(
                                    "counts what is in {from} for {into}, whose region lets go of nothing"
                                )));
                            }
                            if !itself {
                                self.lets_go_of_none(&state, into)?;
                            }
                            // Written whole over itself, it has what it had.
                            if !itself || bounds.iter().any(Option::is_some) {
                                self.forget(&mut state, into, !itself);
                            }
                        } else {
                            self.rewritten(&mut state, target)?;
                        }
                    }
                    _ => self.rewritten(&mut state, target)?,
                }
                state.plain()
            }
            Rvalue::Mutate(..) => return self.mutated(state, place, ty, rvalue),
            Rvalue::Call(callee, operands) => {
                let none = Vec::new();
                let (takes, loans) = match callee {
                    Callee::Fn(id) => (
                        self.signatures.takes.get(id.0 as usize).unwrap_or(&none),
                        self.signatures.loans.get(id.0 as usize).unwrap_or(&none),
                    ),
                    _ => (&none, &none),
                };
                for (index, operand) in operands.iter().enumerate() {
                    if loans.get(index) == Some(&true) {
                        self.lent(&mut state, operand)?;
                        continue;
                    }
                    self.give(&mut state, operand, takes.get(index) != Some(&true))?;
                }
                for (_, operand) in operands.iter().enumerate().filter(|(index, _)| loans.get(*index) == Some(&true)) {
                    if let Operand::Copy(place) = operand {
                        self.rewritten(&mut state, place)?;
                    }
                }
                match callee {
                    Callee::Std(StdFn::CancelReturn) => state.ending = 1,
                    Callee::Std(StdFn::UnwindResume) => state.ending = 3,
                    Callee::Std(
                        StdFn::UnwindHold
                        | StdFn::RecoverEnd
                        | StdFn::RecoverCatch
                        | StdFn::WithinCatch
                        | StdFn::DeferEnd
                        | StdFn::DefersRan,
                    ) => state.ending = 0,
                    _ => {}
                }
                match callee {
                    Callee::Std(StdFn::RecoverEnter | StdFn::WithinEnter) => state.inside += 1,
                    Callee::Std(
                        StdFn::RecoverLeave | StdFn::WithinLeave | StdFn::RecoverCatch | StdFn::WithinCatch,
                    ) => state.inside = state.inside.saturating_sub(1),
                    _ => {}
                }
                match callee {
                    Callee::Std(StdFn::ContextField(..) | StdFn::ContextGet(_)) => {
                        self.fresh(&mut state, ty, 0, vec![Home::Caller])
                    }
                    // A deadline is no panic that new code may mend.
                    Callee::Std(StdFn::PanicHeld) if state.ending == 4 => Node::Const(0),
                    Callee::Std(StdFn::PanicHeld) => {
                        let held = state.new_id();
                        state.facts.insert(held, Fact::Held);
                        Node::Plain(held)
                    }
                    Callee::Std(StdFn::RecoverEnd) => {
                        let failed = state.new_id();
                        state.facts.insert(failed, Fact::Failed);
                        Node::Plain(failed)
                    }
                    _ => self.fresh(&mut state, ty, 1, Vec::new()),
                }
            }
            Rvalue::CallIndirect(callee, operands) => {
                self.borrow(&mut state, callee)?;
                let callee = self.body.operand_ty(types, callee);
                let TyKind::Fn(_, _, _, modes, _) = types.kind(types.repr(callee)) else {
                    // A function of C, which owns nothing of the program's.
                    for operand in operands {
                        self.borrow(&mut state, operand)?;
                    }
                    let node = self.fresh(&mut state, ty, 1, Vec::new());
                    return self.written(state, place, rvalue, node);
                };
                let value = |index: usize| modes.get(index).is_none_or(|mode| *mode == crate::ast::Mode::Value);
                for (index, operand) in operands.iter().enumerate() {
                    if !value(index) {
                        self.lent(&mut state, operand)?;
                        continue;
                    }
                    let ty = self.body.operand_ty(types, operand);
                    self.give(&mut state, operand, !types.needs_drop(ty) || types.is_copy(ty))?;
                }
                for (index, operand) in operands.iter().enumerate() {
                    if let (false, Operand::Copy(place)) = (value(index), operand) {
                        self.rewritten(&mut state, place)?;
                    }
                }
                self.fresh(&mut state, ty, 1, Vec::new())
            }
            // What the debugger answers where a statement of a live build
            // starts. It starts no frame again that has not all that it was
            // called with, which nobody can pass a second time.
            Rvalue::Restart(_) => {
                let asked = state.new_id();
                let whole = |&param: &Local| {
                    let node = &state.env[param.0 as usize];
                    !self.lacks(&state, node, &mut Vec::new()) && self.alive(&state, node, "").is_ok()
                };
                if !self.body.params.iter().all(whole) {
                    state.not.insert(asked, vec![1]);
                }
                Node::Plain(asked)
            }
            Rvalue::Transfer(_) | Rvalue::OsrPoint => state.plain(),
            // The new code of a frame that moves has all that this one held
            // from there on, and lets go of it. It goes only where nothing
            // reads what the frame gave away of what it was called with.
            Rvalue::CallOsr(_, operands, _) => {
                for operand in operands {
                    let node = self.operand(&mut state, operand)?;
                    self.alive(&state, &node, "hands on")?;
                }
                for info in state.ids.values_mut() {
                    (info.count, info.homes, info.loose) = (0, Vec::new(), false);
                }
                state.inside = 0;
                for (index, &param) in self.body.params.iter().enumerate() {
                    if self.lent_param(index) {
                        let node = self.fresh(&mut state, self.body.locals[param.0 as usize], 1, Vec::new());
                        state.env[param.0 as usize] = node;
                    }
                }
                self.fresh(&mut state, ty, 1, Vec::new())
            }
            Rvalue::Increment(_)
            | Rvalue::Exact(..)
            | Rvalue::ExternFn(_)
            | Rvalue::Callback(..)
            | Rvalue::Layout(..)
            | Rvalue::Reflect(..)
            | Rvalue::Fixed(..)
            | Rvalue::Convert(_)
            | Rvalue::Slice(..)
            | Rvalue::CheckRegion(..)
            | Rvalue::Length(_)
            | Rvalue::MapOp(..) => {
                self.reads(&mut state, rvalue)?;
                self.fresh(&mut state, ty, 1, Vec::new())
            }
        };
        self.written(state, place, rvalue, node)
    }

    /// What an operation that keeps none of its operands asks of them.
    fn reads(&self, state: &mut State, rvalue: &Rvalue) -> Go<()> {
        let mut read = Vec::new();
        rvalue_places(rvalue, &mut |place| read.push(Operand::Copy(place.clone())));
        read.iter().try_for_each(|operand| self.borrow(state, operand).map(drop))
    }

    /// What a collection of a region is given with a count is lost: the region
    /// lets go of nothing that was in it.
    fn uncounted(&self, state: &State, holder: Id, node: &Node) -> Go<()> {
        match objects(node).into_iter().find(|id| !state.ids[id].loose) {
            Some(id) => {
                let (given, holder) = (self.tell(state, id), self.tell(state, holder));
                Err(Stop::Refused(format!("gives a count of {given} to {holder}, whose region lets go of nothing")))
            }
            None => Ok(()),
        }
    }

    /// What an element put in a value is held by it.
    fn keep(&self, state: &mut State, holder: Id, node: &Node) {
        self.held_in(state, holder, node);
        self.shares(state, holder, node);
        for id in objects(node) {
            if let Some(info) = state.ids.get_mut(&id) {
                info.homes.push(Home::In(holder));
            }
        }
    }

    fn lent(&self, state: &mut State, operand: &Operand) -> Go<()> {
        let node = self.operand(state, operand)?;
        self.alive(state, &node, "lends")?;
        self.full(state, &node, "lends")
    }

    fn written(&self, mut state: State, place: &Place, rvalue: &Rvalue, node: Node) -> Go<Vec<State>> {
        let asks = matches!(rvalue, Rvalue::Unwinding(_) | Rvalue::Cancelled(_));
        let loc = self.resolve(&mut state, place, true)?;
        if let Root::In(holder, _) = loc.root {
            self.full(&state, &node, "stores")?;
            // One that is there or on the heap lets go of it or not.
            if state.ids.get(&holder).is_some_and(|info| info.sure && !info.loose) {
                self.uncounted(&state, holder, &node)?;
            }
        }
        self.assign(&mut state, &loc, node);
        if asks {
            state.last.iter_mut().for_each(Last::past_inline);
        } else {
            let gives = place.path.is_empty() && !matches!(rvalue, Rvalue::Use(_));
            state.last = Some(Last {
                written: if gives { vec![place.local] } else { Vec::new() },
                may: crate::verify::may_give_unwinding(rvalue),
                before: None,
                panics: match rvalue {
                    Rvalue::Use(_) | Rvalue::Aggregate(_) | Rvalue::Variant(..) => Panics::Inline,
                    _ => Panics::Any,
                },
                calls: matches!(rvalue, Rvalue::Call(..) | Rvalue::CallIndirect(..)),
            });
        }
        Ok(vec![state])
    }

    /// Whether a statement that is no call reads an index that may panic.
    fn may_miss(&self, statement: &Statement) -> bool {
        let index = |place: &Place| place.path.iter().any(|step| matches!(step, Proj::Index(..)));
        match statement {
            Statement::Assign(place, rvalue, _) => {
                let mut any = index(place);
                rvalue_places(rvalue, &mut |place| any |= index(place));
                any && !matches!(**rvalue, Rvalue::Call(..) | Rvalue::CallIndirect(..))
            }
            Statement::Retain(place) | Statement::Moved(place) | Statement::Lend(_, place) => index(place),
            _ => false,
        }
    }

    /// Whether it is a collection of a region or of the program's data, whose
    /// changes are followed by where they put it.
    fn of_a_region(&self, state: &State, id: Id) -> bool {
        let info = &state.ids[&id];
        self.elements(info.ty).is_some() && (info.data || info.sure)
    }

    /// A change of one of a region that lets go of what was in it, or gives it to
    /// the frame, with a count that only the frame has.
    fn lets_go_of_none(&self, state: &State, id: Id) -> Go<()> {
        match self.counts(state, id) {
            true => Err(Stop::Refused(format!("lets go of what the frame holds in {}", self.tell(state, id)))),
            false => Ok(()),
        }
    }

    /// Which elements a collection has after a change is not known, and what it
    /// had may be let go of. It may be there still, if they did not `all` go.
    fn forget(&self, state: &mut State, id: Id, all: bool) {
        state.contents.remove(&id);
        for info in state.ids.values_mut().filter(|info| info.homes.contains(&Home::In(id))) {
            if all {
                info.homes.retain(|home| *home != Home::In(id));
            }
            info.given_on();
        }
    }

    /// Empties one of a region, or of the data. It is so in place when nothing
    /// else has it, and lets go of what was in it; or else it is the program's
    /// empty one from then on, and it is never copied. A live build makes that.
    fn emptied(&self, state: &mut State, loc: &Loc, id: Id) -> Go<()> {
        let info = state.ids[&id].clone();
        let live = self.body.osr.is_some();
        if info.data && !live {
            return Ok(());
        }
        let (several, one) = match info.loose {
            true => (info.counts.several(), info.counts == Counts::ONE),
            false => (Self::shared(&info), !Self::shared(&info)),
        };
        if !several {
            self.lets_go_of_none(state, id)?;
        }
        let id = match several {
            true => {
                let empty = Info { data: !live, ..self.info(info.ty, 1, Vec::new(), !live) };
                self.copied(state, loc, id, empty)?
            }
            false if one => id,
            false if !live => {
                self.may_be_two(state, id);
                id
            }
            false => self.unique_of_a_region(state, loc, id, true)?,
        };
        self.forget(state, id, true);
        Ok(())
    }

    fn mutated(&self, mut state: State, place: &Place, ty: Ty, rvalue: &Rvalue) -> Go<Vec<State>> {
        let Rvalue::Mutate(mutation, target, operands, counted, _) = rvalue else {
            return Err(Stop::Unknown(Why::Changed));
        };
        let (kept, removes) = table::kept_by_change(*mutation);
        let mut given = Vec::new();
        for (index, operand) in operands.iter().enumerate() {
            let taken = kept.contains(&index) && counted.get(index) != Some(&true);
            given.push(self.give(&mut state, operand, !taken)?);
        }
        let loc = self.resolve(&mut state, target, true)?;
        let before = state.get(&loc);
        self.alive(&state, &before, "changes")?;
        // `Empty` stands for `x = []`, which writes the place and reads nothing.
        if *mutation != Mutation::Empty {
            self.full(&state, &before, "changes")?;
        }
        // One that is empty is the program's data until something goes in it.
        // A live build makes the one that `x = []` leaves.
        let empties = matches!(mutation, Mutation::Clear | Mutation::Empty);
        if (!removes || empties && self.body.osr.is_none()) && matches!(before, Node::Zero(_) | Node::Static) {
            let empty = self.object(&mut state, Info { data: true, ..self.info(loc.ty, 1, Vec::new(), true) });
            state.set(&loc, empty);
        }
        let mut taken_of_a_region = false;
        match state.get(&loc) {
            Node::Object(id) if empties && self.of_a_region(&state, id) => self.emptied(&mut state, &loc, id)?,
            Node::Object(id) if removes && !empties => {
                let id = self.unique(&mut state, &loc, id)?;
                taken_of_a_region = state.ids[&id].sure;
                if taken_of_a_region {
                    self.lets_go_of_none(&state, id)?;
                    self.forget(&mut state, id, false);
                } else {
                    self.rewritten(&mut state, target)?;
                }
            }
            Node::Object(id) if !removes => {
                let id = match self.of_a_region(&state, id) {
                    true => self.unique_of_a_region(&mut state, &loc, id, true)?,
                    false => self.unique(&mut state, &loc, id)?,
                };
                taken_of_a_region = state.ids[&id].sure;
                if taken_of_a_region {
                    let kept = given.iter().enumerate().filter(|(index, _)| kept.contains(index));
                    kept.map(|(_, node)| node).try_for_each(|node| self.uncounted(&state, id, node))?;
                    // What a map had at the key is let go of.
                    if matches!(mutation, Mutation::Insert | Mutation::Put) {
                        self.lets_go_of_none(&state, id)?;
                    }
                }
                // Room leaves each element where it was. One more at the end is
                // what an index from there finds.
                if *mutation != Mutation::Reserve
                    && let Some(contents) = state.contents.get_mut(&id)
                {
                    *contents = Contents { whole: contents.whole.take(), ..Contents::default() };
                }
                for (index, node) in given.iter().enumerate() {
                    if kept.contains(&index) {
                        self.keep(&mut state, id, node);
                        self.wrote(&mut state, id);
                    }
                }
            }
            _ if removes => self.rewritten(&mut state, target)?,
            _ => return Err(Stop::Unknown(Why::Changed)),
        }
        // The region a change is given is for the room of the collection. What it
        // takes out of one of a region, as what a map had at a key, is nobody's
        // to count, as what is read.
        let node = match self.types.needs_drop(ty) {
            true => {
                let info = self.info(ty, 1, Vec::new(), taken_of_a_region);
                self.object(&mut state, Info { sure: taken_of_a_region, ..info })
            }
            false => state.plain(),
        };
        if objects(&before).iter().any(|id| state.ids.get(id).is_some_and(|info| info.holds)) {
            for id in objects(&node) {
                state.ids.get_mut(&id).unwrap().region = true;
            }
        }
        self.written(state, place, rvalue, node)
    }

    fn selected(&self, mut state: State, place: &Place, cases: &[SelectCase], blocking: bool) -> Go<Vec<State>> {
        for case in cases {
            for (index, operand) in case.operands.iter().enumerate() {
                let sent = case.op == Some(TaskOp::Send) && index == 1;
                self.give(&mut state, operand, !sent || case.retain || case.stays)?;
            }
        }
        let outs: Vec<Local> = cases.iter().map(|case| case.out).collect();
        let mut states = Vec::new();
        for won in (0..cases.len() as i128).chain([-2]).chain((!blocking).then_some(-1)) {
            let mut state = state.clone();
            if let Some(case) = usize::try_from(won).ok().map(|won| &cases[won]) {
                if case.stays
                    && let Operand::Copy(sent) = &case.operands[1]
                {
                    let node = self.operand(&mut state, &case.operands[1])?;
                    let loc = self.resolve(&mut state, sent, true)?;
                    self.assign(&mut state, &loc, Node::Zero(false));
                    self.spend(&mut state, &node, "gives")?;
                }
                let node = self.fresh(&mut state, self.body.locals[case.out.0 as usize], 1, Vec::new());
                state.env[case.out.0 as usize] = node;
            }
            let loc = self.resolve(&mut state, place, true)?;
            self.assign(&mut state, &loc, Node::Const(won));
            state.last = Some(Last { written: outs.clone(), ..Last::default() });
            states.push(state);
        }
        Ok(states)
    }

    fn step(&self, state: State, statement: &Statement) -> Go<Vec<State>> {
        let before = self.may_miss(statement).then(|| std::rc::Rc::new(State { last: None, ..state.clone() }));
        let mut state = state;
        state.misses = false;
        let mut states = self.stepped(state, statement)?;
        if before.is_some() {
            for state in &mut states {
                let last = state.last.get_or_insert_with(|| Last { panics: Panics::Inline, ..Last::default() });
                last.before = before.clone().filter(|_| state.misses);
            }
        }
        Ok(states)
    }

    fn stepped(&self, mut state: State, statement: &Statement) -> Go<Vec<State>> {
        // A copy may be stored before it is counted, and then nothing else goes
        // on until it is, but what asks whether the task does.
        let waits = match statement {
            Statement::Retain(_) | Statement::Ended(_) => true,
            Statement::Assign(_, rvalue, _) => {
                matches!(**rvalue, Rvalue::Use(_) | Rvalue::Unwinding(_) | Rvalue::Cancelled(_))
            }
            _ => false,
        };
        if !waits && let Some((&id, _)) = state.ids.iter().find(|(_, info)| !info.loose && info.count < 0) {
            return Err(Stop::Refused(format!("goes on with {} held once too often", self.tell(&state, id))));
        }
        // What the frame stored in one of two arrays would be found in the other.
        if let Some((&id, _)) = state.ids.iter().find(|(_, info)| info.lent && info.counts == Counts::OF_TWO) {
            return Err(Stop::Refused(format!(
                "keeps what the frame holds in one of two of {}",
                self.tell(&state, id)
            )));
        }
        match statement {
            Statement::Assign(place, rvalue, _) => return self.assigned(state, place, rvalue),
            Statement::Retain(place) => {
                let loc = self.resolve(&mut state, place, false)?;
                let node = state.get(&loc);
                // A copy stored where its count is still to come is held by
                // the count of where it was copied from.
                let leaves = objects(&node);
                self.alive(&state, &node, "counts")?;
                for &id in &leaves {
                    state.add(id, 1);
                    if let Some(info) = state.ids.get_mut(&id) {
                        info.counts_are(info.counts.more());
                    }
                }
                if let Some(&id) = leaves.iter().find(|&&id| {
                    let info = &state.ids[&id];
                    !info.loose && info.count == 1 && info.homes.is_empty()
                }) {
                    return Err(Stop::Refused(format!("counts {} once let go of", self.tell(&state, id))));
                }
            }
            Statement::Release(place) => {
                let loc = self.resolve(&mut state, place, false)?;
                let node = state.get(&loc);
                // Its release may give the panic of a task, which is its
                // caller's to catch, and nothing of the function's.
                let taken = (self.body.params.iter().zip(&self.body.takes))
                    .any(|(&own, &taken)| taken && *place == Place::local(own));
                if taken && state.inside > 0 && !objects(&node).is_empty() {
                    return Err(Stop::Refused("lets go of a parameter inside a `recover` it was passed into".into()));
                }
                let held = objects(&node);
                if held.is_empty() {
                    state.last = Some(Last { panics: Panics::OtherTasks, ..Last::default() });
                    return Ok(vec![state]);
                }
                for id in held {
                    if !state.alive(id) {
                        return Err(Stop::Refused(format!("lets go twice of {}", self.tell(&state, id))));
                    }
                    // The count of another value goes with that one, which
                    // may have more holders than this way has met.
                    // One of a region lets go of nothing it holds.
                    let info = state.ids.get_mut(&id).unwrap();
                    match info.loose && info.sure {
                        true => info.counts = info.counts.less(),
                        false => self.spend(&mut state, &Node::Object(id), "lets go of")?,
                    }
                }
            }
            Statement::Clear(local) => state.env[local.0 as usize] = Node::Zero(true),
            Statement::Moved(place) => {
                let loc = self.resolve(&mut state, place, true)?;
                self.assign(&mut state, &loc, Node::Zero(true));
            }
            Statement::Lend(local, place) => {
                let loc = self.resolve(&mut state, place, true)?;
                if self.body.locals[local.0 as usize] != Ty::UNIT {
                    state.env[local.0 as usize] = Node::Address(Box::new(loc));
                }
            }
            Statement::LendAt(local, guard) => {
                self.borrow(&mut state, guard)?;
                let ty = self.body.locals[local.0 as usize];
                let cell = self.object(&mut state, self.info(ty, 1, Vec::new(), true));
                let Node::Object(id) = cell else { unreachable!() };
                let mut loc = Loc { root: Root::Local(*local), path: Vec::new(), ty };
                self.enter(&mut state, id, None, ty, &mut loc);
                state.env[local.0 as usize] = Node::Address(Box::new(loc));
            }
            Statement::DeferPush(_, place) => {
                let loc = self.resolve(&mut state, place, false)?;
                let node = state.get(&loc);
                self.alive(&state, &node, "keeps for a cleanup")?;
            }
            Statement::Failing(operand, ..) => {
                self.borrow(&mut state, operand)?;
            }
            Statement::DeferPop => {}
            // As if it were not here: what a check asks of the statement
            // before it is still asked.
            Statement::Ended(_) => return Ok(vec![state]),
            // A frame of the old code goes on from a point that the ways from
            // the start of the function come to too, and are judged at. What
            // it brings is not (docs/pending.md).
            Statement::OsrLoad(_) => return Err(Stop::Never),
        }
        state.last = None;
        Ok(vec![state])
    }

    /// The states of a way of a branch.
    fn way(&self, mut state: State, condition: &Node, truth: bool) -> Go<Vec<State>> {
        let id = match condition {
            Node::Const(value) if (*value != 0) == truth => return Ok(vec![state]),
            Node::Const(_) => return Ok(Vec::new()),
            Node::Zero(true) => return Err(Stop::Refused("decides by what it gave away".into())),
            Node::Zero(false) => return Ok(if truth { Vec::new() } else { vec![state] }),
            Node::Plain(id) => *id,
            _ => return Err(Stop::Unknown(Why::Condition)),
        };
        let fact = state.facts.get(&id).cloned();
        state.substitute(condition, &Node::Const(truth as i128));
        state.known.insert(id, truth as i128);
        match fact {
            Some(Fact::Not(of)) => {
                let of = Node::Plain(of);
                self.way(state, &of, !truth)
            }
            Some(Fact::Failed) if !truth => {
                state.inside = state.inside.saturating_sub(1);
                Ok(vec![state])
            }
            Some(Fact::Held) if truth => {
                state.ending = 0;
                Ok(vec![state])
            }
            Some(Fact::Started(join)) if !truth => {
                state.substitute(&Node::Object(join), &Node::Zero(false));
                state.ids.remove(&join);
                Ok(vec![state])
            }
            Some(Fact::Unwinding(last, may)) if truth => {
                state.ending = 3;
                Ok(self.cut_short(state, &last, may))
            }
            Some(Fact::Is(of, value, equal)) if truth == equal => {
                if state.known.get(&of).is_some_and(|&known| known != value)
                    || state.not.get(&of).is_some_and(|not| not.contains(&value))
                {
                    return Ok(Vec::new());
                }
                state.substitute(&Node::Plain(of), &Node::Const(value));
                state.known.insert(of, value);
                match state.facts.get(&of).cloned() {
                    Some(Fact::Tag(object)) => {
                        if state.not.get(&object).is_some_and(|not| not.contains(&value)) {
                            return Ok(Vec::new());
                        }
                        state.known.insert(object, value);
                        self.expand(&mut state, object, Some(value as u32))?;
                        Ok(vec![state])
                    }
                    // A reload ended the wait: the statement starts again.
                    Some(Fact::Cancelled(last)) if value == 2 => {
                        Ok(self.cut_short(state, &Last { before: None, ..last.clone() }, last.calls))
                    }
                    Some(Fact::Cancelled(last)) if value == 1 || value == 3 => {
                        state.ending = value as i64;
                        Ok(self.cut_short(state, &last, true))
                    }
                    _ => Ok(vec![state]),
                }
            }
            Some(Fact::Is(of, value, _)) => {
                if state.known.get(&of) == Some(&value) {
                    return Ok(Vec::new());
                }
                state.not.entry(of).or_default().push(value);
                if let Some(&Fact::Tag(object)) = state.facts.get(&of) {
                    state.not.entry(object).or_default().push(value);
                    if let Some(info) = state.ids.get(&object) {
                        let count = self.types.variants(info.ty).map_or(0, |all| all.len()) as i128;
                        let not = &state.not[&object];
                        let left: Vec<i128> = (0..count).filter(|variant| !not.contains(variant)).collect();
                        match left[..] {
                            [] => return Ok(Vec::new()),
                            [one] => self.expand(&mut state, object, Some(one as u32))?,
                            _ => {}
                        }
                    }
                }
                Ok(vec![state])
            }
            _ => Ok(vec![state]),
        }
    }

    /// After a statement that a panic or a cancellation cut short: what it
    /// was to give is zeros, or, when it may, came all the same.
    fn cut_short(&self, state: State, last: &Last, may: bool) -> Vec<State> {
        let written = &last.written;
        if let Some(before) = &last.before {
            let before = State { ending: state.ending, ..(**before).clone() };
            let after = may && last.panics != Panics::Inline;
            return std::iter::once(before).chain(after.then_some(state)).collect();
        }
        let mut zeros = state.clone();
        for &local in written {
            if matches!(zeros.env[local.0 as usize], Node::Address(_)) {
                continue;
            }
            for id in objects(&zeros.env[local.0 as usize]) {
                let info = zeros.ids.get_mut(&id).unwrap();
                info.loose = true;
            }
            zeros.env[local.0 as usize] = Node::Zero(false);
        }
        let mut states = vec![zeros];
        if may && written.iter().any(|local| !objects(&state.env[local.0 as usize]).is_empty()) {
            states.push(State { ending: if state.ending == 3 { 4 } else { state.ending }, ..state });
        }
        states
    }

    /// What leaves the function is of no region that ends with it, nor holds
    /// something that is.
    fn outlives(&self, state: &State, node: &Node, what: &str) -> Go<()> {
        let ends = |id: &Id| state.ids.get(id).is_some_and(|info| info.region || info.holds);
        match objects(node).into_iter().find(ends) {
            Some(id) => Err(Stop::Refused(format!("{what} {}, whose region ends here", self.tell(state, id)))),
            None => Ok(()),
        }
    }

    fn returned(&self, mut state: State, operand: &Operand) -> Go<()> {
        let node = self.operand(&mut state, operand)?;
        self.alive(&state, &node, "returns")?;
        self.full(&state, &node, "returns")?;
        self.outlives(&state, &node, "returns")?;
        self.spend(&mut state, &node, "gives away")?;
        for (index, &param) in self.body.params.iter().enumerate() {
            if self.lent_param(index) {
                let node = state.env[param.0 as usize].clone();
                self.alive(&state, &node, "gives back")?;
                self.outlives(&state, &node, "gives back")?;
                self.spend(&mut state, &node, "gives back")?;
            }
        }
        if let Some(lost) = state.lost {
            return Err(Stop::Refused(lost));
        }
        match state.ids.iter().find(|(_, info)| !info.loose && info.count != 0) {
            Some((&id, info)) if info.count > 0 => {
                Err(Stop::Refused(format!("returns still holding {}", self.tell(&state, id))))
            }
            Some((&id, _)) => {
                Err(Stop::Refused(format!("gives away {}, which it does not own", self.tell(&state, id))))
            }
            None => Ok(()),
        }
    }

    fn lent_param(&self, index: usize) -> bool {
        self.body.loans.get(index) == Some(&true)
    }

    fn start(&self) -> State {
        let mut state = State { env: vec![Node::Zero(false); self.body.locals.len()], ..State::default() };
        for (index, &param) in self.body.params.iter().enumerate() {
            let owned = self.body.takes.get(index) == Some(&true) || self.lent_param(index);
            let (count, homes) = if owned { (1, Vec::new()) } else { (0, vec![Home::Caller]) };
            let node = self.fresh(&mut state, self.body.locals[param.0 as usize], count, homes);
            state.env[param.0 as usize] = node;
        }
        if let Some(live) = self.body.osr {
            state.env[live.0 as usize] = state.plain();
        }
        state
    }

    fn run(&mut self) -> Outcome {
        let live = live_in_bits(&self.body.blocks, self.body.locals.len());
        let mut seen: Vec<FastSet<Vec<i64>>> = vec![FastSet::default(); self.body.blocks.len()];
        let mut met: Vec<FastSet<(u64, u64)>> = vec![FastSet::default(); self.body.blocks.len()];
        let mut pending = vec![(0usize, self.start())];
        // Only where ways join can a state be one that was met.
        let mut into = vec![0u32; self.body.blocks.len()];
        into[0] = 1;
        for to in self.body.blocks.iter().flat_map(|block| crate::mir::successors(&block.terminator)) {
            into[to] += 1;
        }
        let mut work = 0u64;
        while let Some((block, mut state)) = pending.pop() {
            if into[block] > 1 {
                let values = state.ids.len();
                if values > VALUES {
                    return Outcome::Cut(Why::Steps);
                }
                work += (state.env.len() + 8 * values) as u64;
                match self.joins(&mut state, block, &live[block], &mut seen[block], &mut met[block]) {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(outcome) => return outcome,
                }
            }
            let data = &self.body.blocks[block];
            let mut states = vec![state];
            for (index, statement) in data.stmts.iter().enumerate() {
                self.at = (block as u32, index as u32 + 1);
                work += 1 + states.iter().map(|state| 1 + state.ids.len() as u64 / 8).sum::<u64>();
                let mut after = Vec::new();
                for state in states {
                    match self.step(state, statement) {
                        Ok(states) => after.extend(states),
                        Err(Stop::Never) => {}
                        Err(Stop::Unknown(why)) => return Outcome::Cut(why),
                        Err(Stop::Refused(text)) => return Outcome::Refused(format!("b{block}[{index}] {text}")),
                    }
                }
                states = after;
            }
            if work > if self.sparing { 3 * self.work } else { self.work } {
                return Outcome::Cut(Why::Steps);
            }
            for mut state in states {
                state.misses = false;
                state.last.iter_mut().for_each(Last::past_inline);
                let result = match &data.terminator {
                    Terminator::Goto(to) => {
                        pending.push((to.0 as usize, state));
                        Ok(())
                    }
                    Terminator::Branch(operand, then, otherwise) => {
                        self.operand(&mut state, operand).and_then(|node| {
                            for (to, truth) in [(then, true), (otherwise, false)] {
                                let states = self.way(state.clone(), &node, truth)?;
                                pending.extend(states.into_iter().map(|state| (to.0 as usize, state)));
                            }
                            Ok(())
                        })
                    }
                    Terminator::Return(operand) => self.returned(state, operand),
                    Terminator::Panic { .. } | Terminator::Unreachable => Ok(()),
                };
                match result {
                    Ok(()) | Err(Stop::Never) => {}
                    Err(Stop::Unknown(why)) => return Outcome::Cut(why),
                    Err(Stop::Refused(text)) => return Outcome::Refused(format!("b{block} at its end {text}")),
                }
            }
        }
        Outcome::Right
    }

    /// Whether a state that comes to a block where ways join is one to go on
    /// with, and not one met there before.
    fn joins(
        &mut self,
        state: &mut State,
        block: usize,
        live: &[u64],
        seen: &mut FastSet<Vec<i64>>,
        met: &mut FastSet<(u64, u64)>,
    ) -> Result<bool, Outcome> {
        let refused = |text| Outcome::Refused(format!("before b{block} {text}"));
        self.settle(state, live, block).map_err(refused)?;
        if seen.len() >= WIDEN {
            self.widen(state);
            self.settle(state, live, block).map_err(refused)?;
        }
        if !seen.insert(self.key(state)) {
            return Ok(false);
        }
        let count = seen.len();
        let pairs = count <= PAIRS && !self.sparing;
        if count > MANY || self.sparing {
            self.level = self.level.max(1 + u8::from(!pairs));
            let parts = self.parts_met(state);
            let mut new = false;
            for (index, &a) in parts.iter().enumerate() {
                new |= met.insert((a, a));
                if pairs {
                    for &b in &parts[index + 1..] {
                        new |= met.insert((a.min(b), a.max(b)));
                    }
                }
            }
            if !new {
                return Ok(false);
            }
        }
        if count > END { Err(Outcome::Cut(Why::Ways)) } else { Ok(true) }
    }

    /// Forgets what no way on names, and notes what the frame still holds of
    /// it. What was let go of too often is refused there, and so is a value
    /// made at each turn of a loop that never returns, and lost at each.
    fn settle(&self, state: &mut State, live: &[u64], block: usize) -> Result<(), String> {
        let mut kept: Vec<bool> = (0..state.env.len()).map(|local| live[local / 64] >> (local % 64) & 1 == 1).collect();
        for (index, param) in self.body.params.iter().enumerate() {
            if self.lent_param(index) {
                kept[param.0 as usize] = true;
            }
        }
        for index in 0..kept.len() {
            if kept[index]
                && let Node::Address(loc) = &state.env[index]
                && let Root::Local(local) = loc.root
            {
                kept[local.0 as usize] = true;
            }
        }
        let mut over = Vec::new();
        for (index, kept) in kept.iter().enumerate() {
            if !kept {
                if self.rewrites[block][index / 64] >> (index % 64) & 1 == 1 {
                    leaves(&state.env[index], &mut over);
                }
                state.env[index] = Node::Zero(false);
            }
        }
        // An element at a number that nothing says any more is not met again
        // under it, so it names nothing: what only it named is lost here.
        let mut names = Names::default();
        state.env.iter().for_each(|node| names.of(state, node));
        for contents in state.contents.values_mut() {
            let known = |key: &Node| match key {
                Node::Plain(id) => names.numbers.contains(id),
                Node::Const(_) => true,
                _ => false,
            };
            // A loop over the elements starts at a number that is known.
            if contents.elements.iter().any(|(key, node)| !known(key) && given_away(node)) {
                let away = contents.elements.iter().filter(|(_, node)| given_away(node));
                let numbers = away.filter_map(|(key, _)| if let Node::Const(at) = key { Some(*at) } else { None });
                contents.gone = contents.gone.or(numbers.max());
            }
            contents.elements.retain(|(key, _)| known(key));
            contents.within.retain(known);
        }
        let mut names = Names::default();
        state.env.iter().for_each(|node| names.of(state, node));
        // What holds something named and has no name itself says only whether
        // that one lives: what holds it in turn takes its place.
        let named = names.objects.clone();
        fn lasting(state: &State, named: &FastSet<Id>, home: Home, seen: &mut Vec<Id>, found: &mut Vec<Home>) {
            let Home::In(holder) = home else { return found.push(home) };
            if named.contains(&holder) {
                return found.push(home);
            }
            let Some(info) = state.ids.get(&holder).filter(|_| !seen.contains(&holder)) else { return };
            seen.push(holder);
            if info.loose || info.count > 0 {
                return found.push(Home::Caller);
            }
            info.homes.iter().for_each(|&home| lasting(state, named, home, seen, found));
        }
        let mut homes = Vec::new();
        for &id in &named {
            let Some(info) = state.ids.get(&id) else { continue };
            let mut found = Vec::new();
            info.homes.iter().for_each(|&home| lasting(state, &named, home, &mut vec![id], &mut found));
            found.sort_by_key(|home| match home {
                Home::Caller => 0,
                Home::In(id) => id + 1,
            });
            // Two of a kind say all that more would.
            let mut kept: Vec<Home> = Vec::new();
            for home in found {
                let most = if home == Home::Caller { 1 } else { 2 };
                if kept.iter().filter(|&&other| other == home).count() < most {
                    kept.push(home);
                }
            }
            homes.push((id, kept));
        }
        if let Some((&id, _)) = state.ids.iter().find(|(id, info)| !info.loose && info.count < 0 && !named.contains(id))
        {
            return Err(format!("let go of {}, which it does not own", self.tell(state, id)));
        }
        if let Some(turns) = &self.endless[block]
            && let Some((&id, _)) = state.ids.iter().find(|(id, info)| {
                !info.loose
                    && info.count > 0
                    && !named.contains(id)
                    && info.made != (0, 0)
                    && turns.contains(&(info.made.0 as usize))
            })
        {
            return Err(format!("loses {} at each turn", self.tell(state, id)));
        }
        if let Some(&id) = over
            .iter()
            .find(|&&id| !named.contains(&id) && state.ids.get(&id).is_some_and(|info| !info.loose && info.count > 0))
        {
            return Err(format!("holds {} in what is written over later", self.tell(state, id)));
        }
        if state.lost.is_none()
            && let Some((&id, _)) =
                state.ids.iter().find(|(id, info)| !info.loose && info.count > 0 && !named.contains(id))
        {
            state.lost = Some(format!("returns still holding {}", self.tell(state, id)));
        }
        state.ids.retain(|id, _| named.contains(id));
        for (id, homes) in homes {
            state.ids.get_mut(&id).unwrap().homes = homes;
        }
        state.contents.retain(|id, _| named.contains(id));
        // The facts of what is named, and of what they speak of.
        let mut asked: Vec<Id> = names.numbers.iter().copied().collect();
        let mut spoken = names.numbers.clone();
        while let Some(id) = asked.pop() {
            if let Some(Fact::Is(of, ..) | Fact::Not(of) | Fact::Tag(of) | Fact::Started(of)) = state.facts.get(&id)
                && spoken.insert(*of)
            {
                asked.push(*of);
            }
        }
        state.facts.retain(|id, _| spoken.contains(id));
        let speaks = |id: &Id| spoken.contains(id) || named.contains(id);
        state.known.retain(|id, _| speaks(id));
        state.not.retain(|id, _| speaks(id));
        Ok(())
    }

    /// With many states at a block, tells fewer apart: numbers no longer by
    /// their value, but a `Bool`'s, and a value looked into whose parts are
    /// held alike, whole again. It forgets which ways there are, and nothing
    /// of who holds what: a fault may show on a way that no run goes, and none
    /// is hidden. So what a loan points into stays, as what is written through
    /// it would else go to a value that is no more, and so does what holds
    /// something that is not as it would be met again. And so does what two
    /// names lead to, as each would meet it as another value, whose elements are
    /// others too: what one holds would no longer be said by the other.
    fn widen(&self, state: &mut State) {
        let mut times: FastMap<Id, u32> = FastMap::default();
        let nodes = state.env.iter().chain(
            state
                .contents
                .values()
                .flat_map(|contents| contents.whole.iter().chain(contents.elements.iter().map(|(_, node)| node))),
        );
        nodes.for_each(|node| objects(node).into_iter().for_each(|id| *times.entry(id).or_default() += 1));
        // What is in a value and only there is met again when it is read.
        let ids = &state.ids;
        let only = |holder: Id, node: &Node| {
            whole(node)
                && objects(node).iter().all(|id| {
                    // What is of a region is met again so in one of a region.
                    let of_a_region = ids.get(&holder).is_some_and(|info| info.sure);
                    let alike = |info: &Info| match info.loose {
                        true => info.sure && of_a_region,
                        false => info.count == 0 && !of_a_region,
                    };
                    times[id] == 1 && ids.get(id).is_some_and(alike)
                })
        };
        let lent: FastSet<Root> = (state.env.iter())
            .filter_map(|node| if let Node::Address(loc) = node { Some(loc.root.clone()) } else { None })
            .collect();
        // What stays, and with it all that holds it, however far up.
        let mut stay: Vec<Id> =
            lent.iter().filter_map(|root| if let Root::In(id, _) = root { Some(*id) } else { None }).collect();
        let mut held_by: FastMap<Id, Vec<Id>> = FastMap::default();
        for (&id, contents) in &state.contents {
            let nodes = || contents.whole.iter().chain(contents.elements.iter().map(|(_, node)| node));
            if contents.gone.is_some() || nodes().any(|node| !only(id, node)) {
                stay.push(id);
            }
            nodes().flat_map(objects).for_each(|inner| held_by.entry(inner).or_default().push(id));
        }
        let mut kept: FastSet<Id> = FastSet::default();
        while let Some(id) = stay.pop() {
            if kept.insert(id) {
                stay.extend(held_by.get(&id).into_iter().flatten());
            }
        }
        let met_again = |id: Id, root: Root, node: &Node| {
            only(id, node) && !lent.contains(&root) && !objects(node).iter().any(|id| kept.contains(id))
        };
        for (&id, contents) in &mut state.contents {
            contents.elements.retain(|(key, node)| !met_again(id, Root::In(id, Some(key.clone())), node));
            let whole = contents.whole.as_ref();
            if whole.is_some_and(|node| !objects(node).is_empty() && met_again(id, Root::In(id, None), node)) {
                contents.whole = None;
            }
        }
        for contents in state.contents.values_mut() {
            // An index that was in bounds is asked again.
            contents.within.clear();
        }
        // A number is told from another, and no longer what each is.
        // One that names an element that stays is what it is, as another
        // place may name that element by the same number.
        let named: FastSet<i128> = (state.contents.values().flat_map(|contents| &contents.elements))
            .filter_map(|(key, _)| if let Node::Const(value) = key { Some(*value) } else { None })
            .collect();
        let mut numbers: FastMap<i128, Id> = FastMap::default();
        let mut asked: FastSet<Id> = FastSet::default();
        for index in 0..state.env.len() {
            let ty = self.body.locals[index];
            if let Node::Plain(id) = state.env[index]
                && ty == Ty::BOOL
            {
                let mut next = Some(id);
                while let Some(id) = next.filter(|id| asked.insert(*id)) {
                    next = match state.facts.get(&id) {
                        Some(Fact::Is(of, ..) | Fact::Not(of)) => Some(*of),
                        _ => None,
                    };
                }
            }
            if ty == Ty::BOOL || ty == Ty::UNIT || self.drops[index] {
                continue;
            }
            if let Node::Const(value) = state.env[index]
                && !self.decides[index]
                && !named.contains(&value)
            {
                let next = state.next + 1;
                let id = *numbers.entry(value).or_insert(next);
                state.next = state.next.max(id);
                state.env[index] = Node::Plain(id);
            }
        }
        let renamed = |node: &mut Node| {
            if let Node::Const(value) = node
                && let Some(&id) = numbers.get(value)
            {
                *node = Node::Plain(id);
            }
        };
        for contents in state.contents.values_mut() {
            contents.elements.iter_mut().for_each(|(key, _)| renamed(key));
            contents.within.iter_mut().for_each(renamed);
        }
        for node in &mut state.env {
            if let Node::Address(loc) = node
                && let Root::In(_, Some(key)) = &mut loc.root
            {
                renamed(key);
            }
        }
        // What holds another by which that one lives stays.
        let homes = state.ids.values().flat_map(|info| &info.homes);
        let holders: FastSet<Id> =
            homes.filter_map(|home| if let Home::In(id) = home { Some(*id) } else { None }).collect();
        state.known.retain(|id, _| asked.contains(id));
        state.not.retain(|id, _| asked.contains(id));
        state.facts.retain(|id, _| asked.contains(id));
        for index in 0..state.env.len() {
            let ty = self.body.locals[index];
            let node = &state.env[index];
            if !self.drops[index] || !matches!(node, Node::Variant(..) | Node::Parts(_)) || !whole(node) {
                continue;
            }
            if lent.contains(&Root::Local(Local(index as u32))) {
                continue;
            }
            let ids = objects(node);
            if ids.iter().any(|id| holders.contains(id)) {
                continue;
            }
            let Some(first) = ids.first().and_then(|id| state.ids.get(id)).cloned() else { continue };
            let alike = ids.iter().all(|id| {
                times[id] == 1
                    && !kept.contains(id)
                    && state.contents.get(id).is_none_or(|c| c.whole.is_none() && c.elements.is_empty())
                    && state.ids.get(id).is_some_and(|info| info.held_as(&first))
            });
            if alike {
                ids.iter().for_each(|id| {
                    state.ids.remove(id);
                });
                state.env[index] = self.object(state, Info { ty, ..first });
            }
        }
    }

    /// The groups of locals whose values have to do with each other, each by
    /// what tells it from another.
    fn parts_met(&self, state: &State) -> Vec<u64> {
        use std::hash::{Hash, Hasher};
        // The fields of a record are told apart as locals are.
        fn units<'a>(node: &'a Node, name: i64, found: &mut Vec<(i64, &'a Node)>) {
            match node {
                Node::Zero(false) => {}
                Node::Parts(parts) => {
                    for (at, part) in parts.iter().enumerate() {
                        units(part, name.wrapping_mul(1_000_003).wrapping_add(at as i64 + 1), found);
                    }
                }
                _ => found.push((name, node)),
            }
        }
        let mut found = Vec::new();
        state.env.iter().enumerate().for_each(|(index, node)| units(node, index as i64, &mut found));
        let mut owner: FastMap<Id, usize> = FastMap::default();
        let mut group: Vec<usize> = (0..found.len()).collect();
        fn root(group: &mut [usize], mut at: usize) -> usize {
            while group[at] != at {
                group[at] = group[group[at]];
                at = group[at];
            }
            at
        }
        for (index, (_, node)) in found.iter().enumerate() {
            let mut key = Key { state, numbers: FastMap::default(), out: Vec::new(), next: Vec::new() };
            key.node(node);
            self.rest_of(&mut key);
            for id in key.numbers.keys() {
                let first = *owner.entry(*id).or_insert(index);
                let (a, b) = (root(&mut group, first), root(&mut group, index));
                group[a.max(b)] = a.min(b);
            }
        }
        let mut keys: BTreeMap<usize, Key> = BTreeMap::new();
        for (index, (name, node)) in found.iter().enumerate() {
            let of = root(&mut group, index);
            let key = keys.entry(of).or_insert_with(|| Key {
                state,
                numbers: FastMap::default(),
                out: Vec::new(),
                next: Vec::new(),
            });
            key.out.push(*name);
            key.node(node);
        }
        let mut parts: Vec<u64> = keys
            .into_values()
            .map(|mut key| {
                self.rest_of(&mut key);
                let mut hasher = std::hash::DefaultHasher::new();
                key.out.hash(&mut hasher);
                hasher.finish()
            })
            .collect();
        let mut hasher = std::hash::DefaultHasher::new();
        self.tail_of(state).hash(&mut hasher);
        parts.push(hasher.finish());
        parts
    }

    /// What tells a state from another: its values numbered as they are met.
    fn key(&self, state: &State) -> Vec<i64> {
        let mut key = Key { state, numbers: FastMap::default(), out: Vec::new(), next: Vec::new() };
        state.env.iter().for_each(|node| key.node(node));
        self.rest_of(&mut key);
        key.out.extend(self.tail_of(state));
        key.out
    }

    fn rest_of(&self, key: &mut Key) {
        let state = key.state;
        while let Some(id) = key.next.pop() {
            key.out.push(-90);
            if let Some(info) = state.ids.get(&id) {
                let flags = info.loose as i64
                    | (info.region as i64) << 1
                    | (info.holds as i64) << 2
                    | (info.sure as i64) << 3
                    | (info.found as i64) << 4
                    | (info.data as i64) << 5
                    | (info.lent as i64) << 6
                    | (info.counts.just as i64) << 7
                    | (info.counts.least as i64) << 8;
                key.out.extend([info.count as i64, flags, info.homes.len() as i64]);
                for home in &info.homes {
                    match home {
                        Home::Caller => key.out.push(-91),
                        Home::In(id) => key.id(*id, true),
                    }
                }
            }
            if let Some(contents) = state.contents.get(&id) {
                contents.whole.iter().for_each(|node| key.node(node));
                for (at, node) in &contents.elements {
                    key.node(at);
                    key.node(node);
                }
                key.out.push(-92);
                contents.within.iter().for_each(|at| key.node(at));
                key.out.extend(contents.gone.iter().flat_map(|&gone| [-93, gone as i64]));
            }
        }
    }

    fn tail_of(&self, state: &State) -> Vec<i64> {
        let mut out = vec![state.lost.is_some() as i64, state.ending, state.inside as i64];
        if let Some(last) = &state.last {
            let asks = [last.may as i64, last.panics as i64, last.before.is_some() as i64];
            out.extend(last.written.iter().map(|local| local.0 as i64).chain(asks));
        }
        out
    }
}

fn whole(node: &Node) -> bool {
    match node {
        Node::Zero(_) | Node::Static | Node::Address(_) => false,
        Node::Parts(parts) | Node::Variant(_, parts) => parts.iter().all(whole),
        _ => true,
    }
}

#[derive(Default)]
struct Names {
    objects: FastSet<Id>,
    numbers: FastSet<Id>,
}

impl Names {
    fn of(&mut self, state: &State, node: &Node) {
        match node {
            Node::Plain(id) => {
                self.numbers.insert(*id);
            }
            Node::Object(id) => self.object(state, *id),
            Node::Parts(parts) | Node::Variant(_, parts) => parts.iter().for_each(|part| self.of(state, part)),
            Node::Address(loc) => {
                if let Root::In(id, key) = &loc.root {
                    self.object(state, *id);
                    key.iter().for_each(|key| self.of(state, key));
                }
            }
            _ => {}
        }
    }

    fn object(&mut self, state: &State, id: Id) {
        if !self.objects.insert(id) {
            return;
        }
        if let Some(contents) = state.contents.get(&id) {
            contents.whole.iter().for_each(|node| self.of(state, node));
            contents.elements.iter().for_each(|(_, node)| self.of(state, node));
        }
    }
}

struct Key<'a> {
    state: &'a State,
    numbers: FastMap<Id, i64>,
    out: Vec<i64>,
    next: Vec<Id>,
}

impl Key<'_> {
    fn id(&mut self, id: Id, object: bool) {
        let count = self.numbers.len() as i64;
        let number = *self.numbers.entry(id).or_insert(count);
        self.out.push(number);
        if number != count {
            return;
        }
        if object {
            self.next.push(id);
        }
        if let Some(&known) = self.state.known.get(&id) {
            self.out.extend([-80, known as i64]);
        }
        if let Some(not) = self.state.not.get(&id) {
            self.out.push(-81);
            self.out.extend(not.iter().map(|&value| value as i64));
        }
        match self.state.facts.get(&id) {
            Some(Fact::Tag(of)) => {
                self.out.push(-82);
                self.id(*of, self.state.ids.contains_key(of));
            }
            Some(Fact::Is(of, value, equal)) => {
                self.out.extend([-83, *value as i64, *equal as i64]);
                self.id(*of, false);
            }
            Some(Fact::Not(of)) => {
                self.out.push(-84);
                self.id(*of, false);
            }
            Some(Fact::Unwinding(..)) => self.out.push(-85),
            Some(Fact::Cancelled(_)) => self.out.push(-86),
            Some(Fact::Started(of)) => {
                self.out.push(-87);
                self.id(*of, true);
            }
            Some(Fact::Failed) => self.out.push(-88),
            Some(Fact::Held) => self.out.push(-89),
            None => {}
        }
    }

    fn node(&mut self, node: &Node) {
        match node {
            Node::Zero(given) => self.out.push(-1 - *given as i64),
            Node::Const(value) => self.out.extend([-3, *value as i64]),
            Node::Plain(id) => {
                self.out.push(-4);
                self.id(*id, false);
            }
            Node::Static => self.out.push(-5),
            Node::Object(id) => {
                self.out.push(-6);
                self.id(*id, true);
            }
            Node::Parts(parts) => {
                self.out.extend([-7, parts.len() as i64]);
                parts.iter().for_each(|part| self.node(part));
            }
            Node::Variant(variant, parts) => {
                self.out.extend([-8, *variant as i64]);
                parts.iter().for_each(|part| self.node(part));
            }
            Node::Address(loc) => {
                self.out.push(-9);
                match &loc.root {
                    Root::Local(local) => self.out.push(local.0 as i64),
                    Root::In(id, key) => {
                        self.id(*id, true);
                        key.iter().for_each(|key| self.node(key));
                    }
                }
                self.out.extend(loc.path.iter().map(|&step| step as i64));
            }
        }
    }
}
