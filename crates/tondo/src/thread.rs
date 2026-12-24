//! Branches that each way into them already decides, as inlining leaves
//! them: a function that returns `ok(value)` on one way and `err(...)` on
//! another, whose caller then tests which it got, or `a and b`, whose
//! short way is `false`. A short block that ends in such a test is copied
//! into each way that reaches it, and there what the way knows of the
//! tested value folds the test into a jump: the variant an enum local was
//! given and its payload, a constant, or the local a value was copied
//! from. A value read only by the tests it decided is then not made.
//!
//! Copies keep their block's scope of inlining, so traces still name
//! the function each line is in; a block is merged into the way before it
//! only when both are in the same one.

use crate::ast::BinOp;
use crate::mir::*;
use crate::types::Types;
use std::collections::HashMap;

/// The statements a block may hold to be copied into the ways into it.
const SHORT: usize = 4;

pub fn thread(bodies: &mut [Body], types: &Types) {
    crate::parallel::each_mut(bodies, |body| thread_one(body, types));
}

/// What `thread` does to one body, which a trial does too (`elide_one`).
pub(crate) fn thread_one(body: &mut Body, types: &Types) {
    {
        let (aliases, changing) = changing(body);
        // What a fact about may fold something: a test, the enum whose
        // tag is read, a tag compared with a constant, or a payload read.
        let mut wanted = vec![false; body.locals.len()];
        for block in &body.blocks {
            if let Terminator::Branch(Operand::Copy(place), ..) = &block.terminator {
                wanted[place.local.0 as usize] = true;
            }
            for statement in &block.stmts {
                let Statement::Assign(_, value, _) = statement else { continue };
                match &**value {
                    Rvalue::Discriminant(place) => wanted[place.local.0 as usize] = true,
                    Rvalue::Binary(BinOp::Eq | BinOp::Ne, Operand::Copy(place), Operand::Const(_)) => {
                        wanted[place.local.0 as usize] = true
                    }
                    Rvalue::Use(Operand::Copy(place)) if matches!(place.path.first(), Some(Proj::Variant(..))) => {
                        wanted[place.local.0 as usize] = true
                    }
                    _ => {}
                }
            }
        }
        if !wanted.iter().any(|&w| w) {
            return;
        }
        // What facts are kept about.
        let followed: Vec<bool> = changing.iter().zip(&wanted).map(|(c, w)| !*c && *w).collect();
        for _ in 0..3 {
            let copied = duplicate(body);
            let folded = fold(body, types, &changing, &followed);
            if !copied && !folded {
                break;
            }
        }
        unused(body, types, &aliases);
    }
}

/// The bindings that borrow, and what may change with no statement that
/// names it: a binding that borrows writes through to what it borrows,
/// which may change under it, so it is never known, and always written;
/// nor is what is lent known, which a binding may change.
fn changing(body: &Body) -> (Vec<bool>, Vec<bool>) {
    let mut aliases = vec![false; body.locals.len()];
    let mut lent = vec![false; body.locals.len()];
    for statement in body.blocks.iter().flat_map(|block| &block.stmts) {
        match statement {
            Statement::Lend(alias, place) => {
                aliases[alias.0 as usize] = true;
                lent[place.local.0 as usize] = true;
            }
            Statement::LendAt(alias, _) => aliases[alias.0 as usize] = true,
            _ => {}
        }
    }
    let changing = aliases.iter().zip(&lent).map(|(a, l)| *a || *l).collect();
    (aliases, changing)
}

/// What `thread` may know of a value.
pub(crate) enum Fact {
    Const(Const),
    Variant(u32),
}

/// What `thread` knows of the arguments of each call `pick` chooses, by its
/// block and place there, just before it: the facts a trial may give a
/// call. The locals passed to those calls that nothing changes unseen are
/// followed, as `thread` follows each one opened code tests, so that once
/// a call is opened the caller's own simplification knows them too, but in
/// three cases: a callee that assigns a parameter it takes by value, which
/// inlining copies from the argument, a copy `thread` does not follow when
/// the argument is set in an earlier block or read after the call; a
/// variant whose payload was released before the call, which a trial opens
/// with a payload it reads; and a callee that lends a parameter it takes by
/// value, which once opened lends the caller's local, so that `thread`
/// follows that local nowhere in the caller. In each the caller grows past
/// what its trials foresaw, by at most `inline::SLACK` statements before it
/// keeps its body.
pub(crate) fn known_arguments(
    body: &Body,
    types: &Types,
    pick: impl Fn(&Statement) -> bool,
) -> HashMap<(usize, usize), Vec<Option<Fact>>> {
    let (_, changing) = changing(body);
    let mut followed = vec![false; body.locals.len()];
    for statement in body.blocks.iter().flat_map(|block| &block.stmts) {
        if pick(statement)
            && let Statement::Assign(_, value, _) = statement
            && let Rvalue::Call(_, operands) = &**value
        {
            for local in operands.iter().filter_map(|operand| match operand {
                Operand::Copy(place) => whole(place),
                Operand::Const(_) => None,
            }) {
                followed[local.0 as usize] = !changing[local.0 as usize];
            }
        }
    }
    let about = About { types, locals: &body.locals, changing: &changing, followed: &followed };
    let (blocks, entry) = entries(body, &about);
    let mut found = HashMap::new();
    for block in blocks {
        let Some(mut known) = entry[block].clone() else { continue };
        let statements = &body.blocks[block].stmts;
        for (at, statement) in statements.iter().enumerate() {
            if pick(statement)
                && let Statement::Assign(_, value, _) = statement
                && let Rvalue::Call(_, operands) = &**value
            {
                let facts = operands
                    .iter()
                    .map(|operand| match operand {
                        Operand::Const(constant) => Some(Fact::Const(constant.clone())),
                        Operand::Copy(place) => match whole(place).and_then(|local| known.get(&local)) {
                            Some(Known::Const(constant)) => Some(Fact::Const(constant.clone())),
                            Some(Known::Variant(variant, _)) => Some(Fact::Variant(*variant)),
                            _ => None,
                        },
                    })
                    .collect();
                found.insert((block, at), facts);
            }
            learn(&statements[at..], &mut known, &about);
        }
    }
    found
}

/// What a way knows of a local's value.
#[derive(Clone, PartialEq, Debug)]
enum Known {
    /// An enum's variant and its payload's components, shared by the
    /// facts of every block that knows them; none for one whose count the
    /// enum took over (`handed_over`).
    Variant(u32, std::rc::Rc<[Option<Operand>]>),
    Const(Const),
    /// The same value as another local.
    Copy(Local),
}

/// What `learn` goes by in a body: the locals that change with no statement
/// that names them, and those facts are kept about.
struct About<'a> {
    types: &'a Types,
    locals: &'a [crate::types::Ty],
    changing: &'a [bool],
    followed: &'a [bool],
}

fn successors(terminator: &Terminator) -> Vec<usize> {
    match terminator {
        Terminator::Goto(to) => vec![to.0 as usize],
        Terminator::Branch(_, then, otherwise) => vec![then.0 as usize, otherwise.0 as usize],
        _ => Vec::new(),
    }
}

fn whole(place: &Place) -> Option<Local> {
    place.path.is_empty().then_some(place.local)
}

/// A statement that only computes a value, which a copy may repeat and an
/// unused one may drop: not a read of an element by an index it checks,
/// which may panic.
pub(crate) fn pure(statement: &Statement) -> bool {
    let checked =
        |place: &Place| place.path.iter().any(|projection| matches!(projection, Proj::Index(..) | Proj::Deref));
    let read = |operand: &Operand| matches!(operand, Operand::Copy(place) if checked(place));
    match statement {
        Statement::Assign(place, value, _) => {
            let checked = match &**value {
                Rvalue::Use(operand) => read(operand),
                Rvalue::Variant(_, operands) | Rvalue::Aggregate(operands) => operands.iter().any(read),
                Rvalue::Discriminant(place) => checked(place),
                Rvalue::Binary(_, a, b) => read(a) || read(b),
                _ => false,
            };
            place.path.is_empty()
                && !checked
                && matches!(
                    &**value,
                    Rvalue::Use(_)
                        | Rvalue::Variant(..)
                        | Rvalue::Aggregate(_)
                        | Rvalue::Discriminant(_)
                        | Rvalue::Binary(BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge, ..)
                )
        }
        _ => false,
    }
}

/// The blocks in reverse postorder, each one's number in it.
fn order(body: &Body) -> Vec<usize> {
    let count = body.blocks.len();
    let mut number = vec![usize::MAX; count];
    let (mut seen, mut post) = (vec![false; count], Vec::new());
    let mut stack = vec![(0usize, 0usize)];
    seen[0] = true;
    while let Some(&mut (block, ref mut next)) = stack.last_mut() {
        let ways = successors(&body.blocks[block].terminator);
        if let Some(&to) = ways.get(*next) {
            *next += 1;
            if !seen[to] {
                seen[to] = true;
                stack.push((to, 0));
            }
        } else {
            post.push(block);
            stack.pop();
        }
    }
    for (index, &block) in post.iter().rev().enumerate() {
        number[block] = index;
    }
    number
}

/// What a copy of a block may repeat: what `pure` says, and a read of
/// whether the task was cancelled, which an inlined call leaves between
/// the join of a callee's ways and the caller's test of what it gave.
fn copyable(statement: &Statement) -> bool {
    pure(statement)
        || matches!(statement, Statement::Assign(place, value, _) if place.path.is_empty() && matches!(**value, Rvalue::Cancelled(_)))
}

/// The edge of a way into `target`: a jump, or one of a branch's two.
fn edge_into(terminator: &Terminator, target: usize) -> bool {
    match terminator {
        Terminator::Goto(to) => to.0 as usize == target,
        Terminator::Branch(_, then, otherwise) => (then.0 as usize == target) != (otherwise.0 as usize == target),
        _ => false,
    }
}

/// Copies each short block that ends in a test into the ways into it that
/// end in a jump to it or branch to it, but a loop's head: the copy is
/// merged into a way that jumps when both are in one scope, or follows the
/// way as a block of its own, as it does a branch's edge.
fn duplicate(body: &mut Body) -> bool {
    let number = order(body);
    let mut predecessors = vec![Vec::new(); body.blocks.len()];
    for (block, data) in body.blocks.iter().enumerate() {
        if number[block] == usize::MAX {
            continue;
        }
        for to in successors(&data.terminator) {
            predecessors[to].push(block);
        }
    }
    let mut changed = false;
    // Blocks a copy jumps to have ways into them this round does not know.
    let mut stale = vec![false; body.blocks.len()];
    for target in 0..body.blocks.len() {
        let ways = predecessors[target].clone();
        if stale[target]
            || ways.len() < 2
            || ways.iter().any(|&way| number[way] >= number[target])
            || !ways.iter().all(|&way| edge_into(&body.blocks[way].terminator, target))
        {
            continue;
        }
        // The block and those only it jumps to, down to a test.
        let mut chain = vec![target];
        let mut statements = 0;
        let ends = loop {
            let block = *chain.last().unwrap();
            let data = &body.blocks[block];
            statements += data.stmts.len();
            if statements > SHORT || !data.stmts.iter().all(copyable) {
                break false;
            }
            match data.terminator {
                Terminator::Branch(..) => break true,
                Terminator::Goto(next) => {
                    let next = next.0 as usize;
                    // A block this round made is one it does not know.
                    if chain.len() == SHORT
                        || next >= stale.len()
                        || stale[next]
                        || predecessors[next].len() != 1
                        || number[next] <= number[block]
                    {
                        break false;
                    }
                    chain.push(next);
                }
                _ => break false,
            }
        };
        if !ends {
            continue;
        }
        let test = *chain.last().unwrap();
        // A copy this round made, which a branch's edge now goes to, is
        // past what the round knows, and no target of it.
        for to in successors(&body.blocks[test].terminator) {
            if let Some(stale) = stale.get_mut(to) {
                *stale = true;
            }
        }
        let branching =
            ways.iter().filter(|&&way| matches!(body.blocks[way].terminator, Terminator::Branch(..))).count();
        let (count, at) = (ways.len(), target);
        crate::mir_text::note(body, "thread", || match branching {
            0 => format!("b{at}, short and ending in a test, copied into the {count} ways that jump to it"),
            _ => format!(
                "b{at}, short and ending in a test, copied into its {count} ways, {branching} of them a branch's edge"
            ),
        });
        for way in ways {
            // Each block of the chain in turn: merged into the one before
            // when both are in one scope and that one jumps, or after it as
            // its own, where a branch's edge into the chain goes.
            let mut current = way;
            for &block in &chain {
                let copy = body.blocks[block].clone();
                let scope = body.scopes.get(block).copied().flatten();
                let jumps = matches!(body.blocks[current].terminator, Terminator::Goto(_));
                if jumps && body.scopes.get(current).copied().flatten() == scope {
                    let into = &mut body.blocks[current];
                    into.stmts.extend(copy.stmts);
                    into.terminator = copy.terminator;
                } else {
                    body.blocks.push(copy);
                    body.scopes.resize(body.blocks.len() - 1, None);
                    body.scopes.push(scope);
                    let new = BlockId((body.blocks.len() - 1) as u32);
                    match &mut body.blocks[current].terminator {
                        Terminator::Branch(_, then, otherwise) => {
                            let edge = if then.0 as usize == block { then } else { otherwise };
                            *edge = new;
                        }
                        terminator => *terminator = Terminator::Goto(new),
                    }
                    current = new.0 as usize;
                }
            }
        }
        for &block in &chain {
            body.blocks[block] = BlockData { stmts: Vec::new(), terminator: Terminator::Unreachable };
            stale[block] = true;
        }
        changed = true;
    }
    changed
}

/// The reachable blocks in the order `fold` walks them, and what each
/// knows at its start: the same on every way into it.
#[allow(clippy::type_complexity)]
fn entries(body: &Body, about: &About) -> (Vec<usize>, Vec<Option<crate::hash::FastMap<Local, Known>>>) {
    let count = body.blocks.len();
    let number = order(body);
    let mut blocks: Vec<usize> = (0..count).filter(|&b| number[b] != usize::MAX).collect();
    blocks.sort_by_key(|&b| number[b]);
    let mut entry: Vec<Option<crate::hash::FastMap<Local, Known>>> = vec![None; count];
    entry[0] = Some(crate::hash::FastMap::default());
    let mut changed = true;
    let mut rounds = 0;
    while changed && rounds < 20 {
        changed = false;
        rounds += 1;
        for &block in &blocks {
            let Some(mut known) = entry[block].clone() else { continue };
            let statements = &body.blocks[block].stmts;
            for at in 0..statements.len() {
                learn(&statements[at..], &mut known, about);
            }
            for to in successors(&body.blocks[block].terminator) {
                let merged = match &entry[to] {
                    None => known.clone(),
                    // What the way in knows already, it keeps.
                    Some(old) if old.iter().all(|(l, k)| known.get(l) == Some(k)) => continue,
                    Some(old) => {
                        old.iter().filter(|(l, k)| known.get(l) == Some(k)).map(|(l, k)| (*l, k.clone())).collect()
                    }
                };
                if entry[to].as_ref() != Some(&merged) {
                    entry[to] = Some(merged);
                    changed = true;
                }
            }
        }
    }
    (blocks, entry)
}

/// Folds what each way knows into the tests and reads it reaches.
fn fold(body: &mut Body, types: &Types, changing: &[bool], followed: &[bool]) -> bool {
    let locals = body.locals.clone();
    let about = About { types, locals: &locals, changing, followed };
    let (blocks, entry) = entries(body, &about);
    let mut folded = false;
    for &block in &blocks {
        let Some(mut known) = entry[block].clone() else { continue };
        let mut statements = std::mem::take(&mut body.blocks[block].stmts);
        for at in 0..statements.len() {
            folded |= rewrite(&mut statements[at], &known, &locals);
            learn(&statements[at..], &mut known, &about);
        }
        body.blocks[block].stmts = statements;
        let terminator = &mut body.blocks[block].terminator;
        if let Terminator::Branch(Operand::Copy(place), then, otherwise) = terminator
            && let Some(local) = whole(place)
        {
            match known.get(&local) {
                Some(Known::Const(Const::Bool(value))) => {
                    let to = if *value { *then } else { *otherwise };
                    *terminator = Terminator::Goto(to);
                    folded = true;
                    crate::mir_text::note(body, "thread", || {
                        format!("b{block}'s test of l{} goes to b{}: every way into it knows it", local.0, to.0)
                    });
                }
                Some(Known::Copy(other)) => {
                    *place = Place::local(*other);
                    folded = true;
                }
                _ => {}
            }
        }
    }
    folded
}

/// The components of the variant that the first of `statements` gives
/// `local`, but those whose count it took over, which no `retain` right after
/// it counts again. Such a one lives from then on by the count of `local`,
/// and is read through it: read as the local it came from, nothing would say
/// that `local` still holds it, and `moves` would hand its count to a copy
/// of it that lets go of the value before the read.
///
/// A `retain` says that `local` has a count of its own, and not that what it
/// was made of has one: the parameter of a call opened here may be a bare copy
/// of a part of the caller's value (`bind` in inline.rs), which nothing says
/// when that value goes. No such component is read after it, as `elide` does
/// not move a variant that a `retain` follows into a binding: it is known only
/// in the statement that makes it.
fn kept_apart(
    statements: &[Statement],
    local: Local,
    variant: u32,
    components: &[Operand],
    about: &About,
) -> std::rc::Rc<[Option<Operand>]> {
    let counted = about.types.variants(about.locals[local.0 as usize]);
    let counted = counted.as_ref().and_then(|variants| variants.get(variant as usize));
    let again = |index: usize| {
        let part = [Proj::Variant(variant, index as u32)];
        let mut after = statements[1..].iter().map_while(|statement| match statement {
            Statement::Retain(place) if place.local == local => Some(place),
            _ => None,
        });
        after.any(|place| place.path == part)
    };
    let kept = |index: usize| {
        counted.is_some_and(|fields| fields.get(index).is_some_and(|&ty| !about.types.needs_drop(ty))) || again(index)
    };
    components.iter().enumerate().map(|(index, component)| kept(index).then(|| component.clone())).collect()
}

/// What the first of `statements` teaches of the locals followed, and what it
/// makes stale; a fact never rests on what may change unseen.
fn learn(statements: &[Statement], known: &mut crate::hash::FastMap<Local, Known>, about: &About) {
    let (statement, changing) = (&statements[0], about.changing);
    let (mut used, mut defined) = (Vec::new(), Vec::new());
    statement_locals(statement, &mut used, &mut defined);
    // A loan of a local may change it, as a call it is passed to.
    if let Statement::Assign(_, value, _) = statement
        && matches!(&**value, Rvalue::Call(..) | Rvalue::CallIndirect(..) | Rvalue::CallOsr(..) | Rvalue::Mutate(..))
    {
        defined.extend(used.iter().copied());
    }
    if let Statement::Lend(_, place) | Statement::Moved(place) = statement {
        defined.push(place.local);
    }
    if let Statement::Assign(place, ..) = statement
        && !place.path.is_empty()
    {
        defined.push(place.local);
    }
    for local in &defined {
        known.remove(local);
        known.retain(|_, fact| !mentions(fact, *local));
    }
    // What is released is no longer read: a variant's payload that names
    // it is no longer known, though its variant still is, and a copy of it
    // is no longer one.
    if let Statement::Release(place) = statement {
        let released = place.local;
        known.retain(|_, fact| !matches!(fact, Known::Copy(other) if *other == released));
        for fact in known.values_mut() {
            if mentions(fact, released)
                && let Known::Variant(variant, _) = fact
            {
                *fact = Known::Variant(*variant, std::rc::Rc::from([]));
            }
        }
    }
    let Statement::Assign(place, value, _) = statement else { return };
    let Some(local) = whole(place) else { return };
    if !about.followed[local.0 as usize] {
        return;
    }
    let fact = match &**value {
        Rvalue::Variant(variant, components) => {
            Some(Known::Variant(*variant, kept_apart(statements, local, *variant, components, about)))
        }
        Rvalue::Use(Operand::Const(constant)) => Some(Known::Const(constant.clone())),
        Rvalue::Use(Operand::Copy(source)) => {
            whole(source).filter(|&s| s != local && !changing[s.0 as usize]).map(Known::Copy)
        }
        _ => None,
    };
    let stale = |fact: &Known| match fact {
        Known::Variant(_, components) => components.iter().flatten().any(|operand| {
            let mut used = Vec::new();
            operand_uses(operand, &mut used);
            used.iter().any(|local| changing[local.0 as usize])
        }),
        Known::Copy(other) => changing[other.0 as usize],
        Known::Const(_) => false,
    };
    if let Some(fact) = fact.filter(|fact| !mentions(fact, local) && !stale(fact)) {
        known.insert(local, fact);
    }
}

fn mentions(fact: &Known, local: Local) -> bool {
    match fact {
        Known::Variant(_, components) => components.iter().flatten().any(|operand| {
            let mut used = Vec::new();
            operand_uses(operand, &mut used);
            used.contains(&local)
        }),
        Known::Const(_) => false,
        Known::Copy(other) => *other == local,
    }
}

/// Folds what is known into a statement: a known variant's tag and the
/// components of its payload, and tests of known constants.
fn rewrite(statement: &mut Statement, known: &crate::hash::FastMap<Local, Known>, locals: &[crate::types::Ty]) -> bool {
    let mut folded = false;
    let Statement::Assign(place, value, _) = statement else { return false };
    match &mut **value {
        Rvalue::Discriminant(of) => {
            if let Some(local) = whole(of)
                && let Some(Known::Variant(variant, _)) = known.get(&local)
            {
                // The tag, of the type the local that takes it has.
                let ty = locals[place.local.0 as usize];
                **value = Rvalue::Use(Operand::Const(Const::Int(*variant as i128, ty)));
                folded = true;
            }
        }
        Rvalue::Binary(op @ (BinOp::Eq | BinOp::Ne), left, right) => {
            if let Operand::Copy(tag) = left
                && let Some(local) = whole(tag)
                && let Some(Known::Const(Const::Int(value_known, _))) = known.get(&local)
                && let Operand::Const(Const::Int(compared, _)) = right
            {
                let equal = value_known == compared;
                **value = Rvalue::Use(Operand::Const(Const::Bool(if *op == BinOp::Eq { equal } else { !equal })));
                folded = true;
            }
        }
        _ => {}
    }
    // Reads of a known variant's payload are its components: what the
    // statement computes, not where it writes.
    crate::inline::visit_rvalue(value, &mut |place: &mut Place| {
        if let [Proj::Variant(variant, index), rest @ ..] = &place.path[..]
            && let Some(Known::Variant(known_variant, components)) = known.get(&place.local)
            && known_variant == variant
            && let Some(Some(Operand::Copy(source))) = components.get(*index as usize)
        {
            let mut path = source.path.clone();
            path.extend_from_slice(rest);
            *place = Place { local: source.local, path };
            folded = true;
        }
    });
    folded
}

/// Drops the values made for nothing: a local nothing reads, without
/// references to count, loses the statements that only compute it.
fn unused(body: &mut Body, types: &Types, aliases: &[bool]) {
    loop {
        let mut read = vec![false; body.locals.len()];
        for block in &body.blocks {
            for statement in &block.stmts {
                let (mut used, mut defined) = (Vec::new(), Vec::new());
                statement_locals(statement, &mut used, &mut defined);
                for local in used {
                    read[local.0 as usize] = true;
                }
            }
            let mut used = Vec::new();
            terminator_uses(&block.terminator, &mut used);
            for local in used {
                read[local.0 as usize] = true;
            }
        }
        for local in body.params.iter().chain(&body.ret) {
            read[local.0 as usize] = true;
        }
        for (local, &alias) in aliases.iter().enumerate() {
            read[local] |= alias;
        }
        let mut dropped = false;
        for block in &mut body.blocks {
            block.stmts.retain(|statement| {
                let keep = !pure(statement)
                    || match statement {
                        Statement::Assign(place, ..) => {
                            read[place.local.0 as usize] || types.needs_drop(body.locals[place.local.0 as usize])
                        }
                        _ => true,
                    };
                dropped |= !keep;
                keep
            });
        }
        if !dropped {
            break;
        }
    }
}
