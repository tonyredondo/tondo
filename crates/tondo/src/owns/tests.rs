//! Bodies written by hand, each with a fault and beside it the same without
//! it: a check that refused both would show nothing. `faults` has those that
//! were met in the compiler.

mod faults;
mod two_names;

use super::*;
use crate::ast::BinOp;
use crate::hir::FnId;
use crate::source::Span;

const SHAPES: &str = "\
type In = { a: String, b: String }
type Out = { part: In, c: String, n: Int }
type Chain = { text: String, rest: Chain? }
type Node = { name: String, parts: Array[Node] }

fn given(
    p: Out,
    values: Array[String],
    chain: Chain?,
    node: Node,
    maybe: String?,
    link: Chain,
    i: Int,
    j: Int,
    flag: Bool,
): Int {
    let part = p.part
    let more = node.parts.length() + (maybe ?? (chain ?? link).text).length()
    if flag { values.length() + part.a.length() + i + j + more } else { 0 }
}

fn main() {
    let o = Out { part: In { a: \"a\", b: \"b\" }, c: \"c\", n: 7 }
    let link = Chain { text: \"t\", rest: none }
    let node = Node { name: \"n\", parts: [] }
    let _ = given(o, [\"x\"], some(link), node, none, link, 0, 1, true)
}
";

/// `given` of a program, whose types the bodies here use.
fn made() -> &'static (Body, Types) {
    static MADE: std::sync::OnceLock<(Body, Types)> = std::sync::OnceLock::new();
    MADE.get_or_init(|| {
        let (bodies, types) = lowered("shapes", SHAPES);
        (bodies.into_iter().find(|body| body.name.ends_with("given")).unwrap(), types)
    })
}

/// The MIR a program is lowered to.
fn lowered(name: &str, source: &str) -> (Vec<Body>, Types) {
    lowered_as(name, source, false)
}

/// The same, or that of a live build of it.
fn lowered_as(name: &str, source: &str, live: bool) -> (Vec<Body>, Types) {
    let dir = crate::driver::temporary(&format!("owns-{name}"));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("main.to");
    std::fs::write(&path, source).unwrap();
    let analysis = crate::driver::analyze(&path).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let program = analysis.program.unwrap_or_else(|| panic!("the program of `{name}` does not compile"));
    let bodies = crate::lower::lower(&program, live, live, None);
    (bodies, program.types)
}

/// The names a body here has: parameters, and a local for each type.
#[derive(Clone)]
struct Names {
    /// Parameters, of the type `Out` and so on.
    p: Local,
    values: Local,
    chain: Local,
    node: Local,
    i: Local,
    j: Local,
    flag: Local,
    whole: Local,
    text: Local,
    other: Local,
    n: Local,
    b: Local,
    array: Local,
    maybe: Local,
    link: Local,
    copied: Local,
    /// Arrays of what `node` is, and one more of those.
    parts: Local,
    others: Local,
    piece: Local,
    /// A text that was where another is put.
    was: Local,
    flags: Vec<Local>,
}

/// What a body is besides its blocks: whether it owns `p`, `values`, `chain`
/// and `node`, how many more `Bool`s it has, the statements that make a value
/// in its region, and the calls whose result comes in it.
#[derive(Clone, Copy, Default)]
struct Given {
    takes: [bool; 4],
    flags: u32,
    region: &'static [(u32, u32)],
    called: &'static [(u32, u32)],
    /// Whether `node` is lent to it, to be written.
    lent: bool,
}

/// What the check says of a body of `blocks`.
fn said_with(given: Given, blocks: impl FnOnce(&Names) -> Vec<BlockData>) -> Result<(), String> {
    let (body, types) = made();
    let mut body = body.clone();
    let [p, values, chain, node, maybe, link, i, j, flag] = body.params[..] else { panic!("nine parameters") };
    let first = body.locals.len() as u32;
    let of = |param: Local| body.locals[param.0 as usize];
    let (string, int) = (Ty::STRING, Ty::INT);
    let parts = types.components(of(node)).unwrap()[1];
    let mut locals = vec![of(p), string, string, int, Ty::BOOL, of(values), of(maybe), of(link), of(node)];
    locals.extend([parts, parts, of(node), string]);
    let flags = first + locals.len() as u32;
    locals.resize(locals.len() + given.flags as usize, Ty::BOOL);
    body.locals.extend(locals);
    body.names.resize(body.locals.len(), None);
    let mut new = (first..).map(Local);
    let mut new = || new.next().unwrap();
    let names = Names {
        p,
        values,
        chain,
        node,
        i,
        j,
        flag,
        whole: new(),
        text: new(),
        other: new(),
        n: new(),
        b: new(),
        array: new(),
        maybe: new(),
        link: new(),
        copied: new(),
        parts: new(),
        others: new(),
        piece: new(),
        was: new(),
        flags: (flags..flags + given.flags).map(Local).collect(),
    };
    body.region = given.region.iter().map(|&at| (at, 0)).collect();
    body.region_calls = given.called.iter().map(|&at| (at, Some(0))).collect();
    body.takes = given.takes.to_vec();
    body.takes.resize(body.params.len(), false);
    if given.lent {
        body.loans = body.params.iter().map(|&param| param == node).collect();
    }
    body.blocks = blocks(&names);
    said(&body, types)
}

/// What the check says of a body, which must be what it said of any other of
/// the same key: what it remembers would else pass a fault.
fn said(body: &Body, types: &Types) -> Result<(), String> {
    static SAID: std::sync::Mutex<BTreeMap<u64, u8>> = std::sync::Mutex::new(BTreeMap::new());
    let said = match check(body, types, &signatures(std::slice::from_ref(body)), WORK) {
        Outcome::Right => Ok(()),
        Outcome::Refused(why) => Err(why),
        Outcome::Cut(why) => Err(format!("no answer: {}", why.text())),
    };
    let mut known = SAID.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let kind = match &said {
        Ok(()) => 0,
        Err(why) => 1 + why.starts_with("no answer") as u8,
    };
    let before = *known.entry(key(body, types)).or_insert(kind);
    assert_eq!(before, kind, "another body of the same key was judged otherwise than this one: {said:?}");
    said
}

fn key(body: &Body, types: &Types) -> u64 {
    looks::key(body, &signatures(std::slice::from_ref(body)), types, &mut Default::default())
}

/// Each reason has its number, by which it is remembered.
#[test]
fn a_reason_is_remembered_by_its_number() {
    for (number, why) in Why::ALL.into_iter().enumerate() {
        assert_eq!(why as usize, number, "{}", why.text());
    }
}

/// What is remembered of a body goes by its key, so all that says who owns a
/// value is in it: a pass that loses the count an operand is given, or takes
/// another field, does not leave the key of the body without the fault.
#[test]
fn a_body_with_another_owner_has_another_key() {
    let (made, types) = made();
    let [p, values, ..] = made.params[..] else { panic!("nine parameters") };
    let of = |value: Rvalue| {
        let mut body = made.clone();
        body.blocks = vec![block(vec![set(at(values), value)], end())];
        key(&body, types)
    };
    let (one, two) = (|| Operand::Copy(at(p).field(1)), || Operand::Copy(at(p).field(2)));
    let nowhere = Span::default;
    let sent = |stays, retain| {
        let operands = vec![one(), two()];
        let case = SelectCase { stays, op: Some(TaskOp::Send), operands, out: p, retain };
        Rvalue::Select(vec![case], true, nowhere())
    };
    let values = at(values);
    let pairs = [
        [false, true].map(|counted| Rvalue::Array(vec![one()], vec![counted])),
        [false, true].map(|counted| Rvalue::Array(vec![one(), one()], vec![counted, !counted])),
        [false, true].map(|counted| Rvalue::Erase(one(), FnId(3), counted)),
        [false, true].map(|counted| Rvalue::Spawn(one(), counted, false)),
        [false, true].map(|counted| Rvalue::Spawn(one(), counted, true)),
        [false, true].map(|counted| Rvalue::Reflect(crate::hir::ReflectOp::Box, Ty::STRING, vec![one()], counted)),
        [false, true].map(|counted| Rvalue::Pointer(crate::hir::PointerOp::Write, vec![one(), two()], counted)),
        [crate::hir::PointerOp::Read, crate::hir::PointerOp::Take].map(|op| Rvalue::Pointer(op, vec![one()], false)),
        [false, true].map(|counted| Rvalue::TestMembers(vec![(0, one(), counted)])),
        [false, true].map(|counted| Rvalue::TaskOp(TaskOp::Send, vec![one(), two()], vec![false, counted], nowhere())),
        [false, true]
            .map(|counted| Rvalue::Mutate(Mutation::Push, values.clone(), vec![one()], vec![counted], nowhere())),
        [false, true].map(|stays| sent(stays, false)),
        [false, true].map(|retain| sent(false, retain)),
        [false, true].map(|blocking| Rvalue::Select(Vec::new(), blocking, nowhere())),
        [one(), two()].map(|operand| Rvalue::Fixed(operand, nowhere())),
        [one(), two()].map(|operand| Rvalue::Slice(operand, [None, None, None], nowhere())),
        [one(), two()].map(|operand| Rvalue::CallOsr(FnId(3), vec![operand], one())),
        [Ty::STRING, Ty::INT].map(|ty| {
            let captured = Place { local: p, path: vec![Proj::Captures(ty)] };
            Rvalue::Use(Operand::Copy(captured))
        }),
    ];
    for (index, [one, two]) in pairs.into_iter().enumerate() {
        assert_ne!(of(one), of(two), "the pair {index} differs in who owns a value and not in its key");
    }
    let with = |change: fn(&mut Body)| {
        let mut body = made.clone();
        change(&mut body);
        key(&body, types)
    };
    let same = with(|_| ());
    assert_eq!(same, with(|_| ()));
    assert_ne!(same, with(|body| body.takes = vec![true; body.params.len()]));
    assert_ne!(same, with(|body| body.loans = vec![true; body.params.len()]));
    assert_ne!(same, with(|body| body.region = [((0, 0), 0)].into_iter().collect()));
    assert_ne!(same, with(|body| body.region_calls = [((0, 0), Some(0))].into_iter().collect()));
    assert_ne!(same, with(|body| body.osr = Some(body.params[0])));
}

/// Two closures read as the inliner writes it, by `.captures` of a function's
/// value, whose bodies differ only in a type in the middle of that path: an
/// array of C and an array.
#[test]
fn a_body_with_another_type_on_a_path_has_another_key() {
    let closure = |name: &str, pack: &str| {
        let source = format!(
            "{pack}\nfn reader(p: Pack): fn(Int): Int {{\n    (i: Int): Int {{\n        let s = \"a{{i}}\"\n        \
             p.parts[i] + s.length()\n    }}\n}}\n\nfn main() {{\n    let _ = reader\n}}\n"
        );
        let (bodies, types) = lowered(name, &source);
        let reader = bodies.iter().find(|body| body.name == "reader").unwrap();
        let mut body = bodies.iter().find(|body| body.name.starts_with("closure")).unwrap().clone();
        let captures = std::mem::replace(&mut body.locals[0], reader.locals[1]);
        for statement in body.blocks.iter_mut().flat_map(|block| &mut block.stmts) {
            if let Statement::Assign(_, value, _) = statement
                && let Rvalue::Use(Operand::Copy(place)) = &mut **value
                && place.local == Local(0)
            {
                place.path.insert(0, Proj::Captures(captures));
            }
        }
        for block in &mut body.blocks {
            block.stmts.retain(|statement| !matches!(statement, Statement::Release(_)));
        }
        (body, types)
    };
    let (of_c, its) = closure("captures-c", "extern type Pack = {\n    @count(4)\n    parts: Int\n    n: Int\n}\n");
    let (own, types) = closure("captures-own", "type Pack = { parts: Array[Int], n: Int }\n");
    let text = |body: &Body, types| crate::mir_text::text(body, types, None);
    assert_eq!(text(&of_c, &its), text(&own, &types), "the two differ in more than that type");
    assert_ne!(key(&of_c, &its), key(&own, &types));
    // Neither lets go of its text.
    told(said(&of_c, &its), "still holding");
    told(said(&own, &types), "still holding");
}

/// What it owns of what it is called with: nothing, `p`, or `values`.
const NONE: [bool; 4] = [false; 4];
const P: [bool; 4] = [true, false, false, false];
const VALUES: [bool; 4] = [false, true, false, false];

#[track_caller]
fn right(takes: [bool; 4], blocks: impl FnOnce(&Names) -> Vec<BlockData>) {
    assert_eq!(said_with(Given { takes, ..Given::default() }, blocks), Ok(()));
}

fn with(flags: u32, blocks: impl FnOnce(&Names) -> Vec<BlockData>) -> Result<(), String> {
    said_with(Given { flags, ..Given::default() }, blocks)
}

#[track_caller]
fn refused(takes: [bool; 4], why: &str, blocks: impl FnOnce(&Names) -> Vec<BlockData>) {
    told(said_with(Given { takes, ..Given::default() }, blocks), why);
}

#[track_caller]
fn told(said: Result<(), String>, why: &str) {
    match said {
        Err(said) if said.contains(why) => {}
        said => panic!("it says {said:?} and not `{why}`"),
    }
}

fn at(local: Local) -> Place {
    Place::local(local)
}
fn set(to: Place, value: Rvalue) -> Statement {
    Statement::Assign(to, Box::new(value), Span::default())
}
fn copy(to: Place, from: Place) -> Statement {
    set(to, Rvalue::Use(Operand::Copy(from)))
}
fn release(place: Place) -> Statement {
    Statement::Release(place)
}
fn retain(place: Place) -> Statement {
    Statement::Retain(place)
}
/// Puts another value in a place as the lowering does, which lets go of what
/// was there once it is not there.
fn put(place: Place, new: Local, was: Local) -> [Statement; 3] {
    [copy(at(was), place.clone()), copy(place, at(new)), release(at(was))]
}
fn moved(place: Place) -> Statement {
    Statement::Moved(place)
}
fn read(names: &Names, place: Place) -> Statement {
    set(at(names.n), Rvalue::Length(Operand::Copy(place)))
}
fn number(to: Local, value: i128) -> Statement {
    set(at(to), Rvalue::Use(Operand::Const(Const::Int(value, Ty::INT))))
}
fn truth(to: Local, value: bool) -> Statement {
    set(at(to), Rvalue::Use(Operand::Const(Const::Bool(value))))
}
fn unknown(names: &Names, to: Local) -> Statement {
    set(at(to), Rvalue::Binary(BinOp::Lt, Operand::local(names.i), Operand::local(names.j)))
}
fn call(names: &Names, given: Place) -> Statement {
    set(at(names.n), Rvalue::Call(Callee::Fn(FnId(9)), vec![Operand::Copy(given)]))
}
fn block(stmts: Vec<Statement>, terminator: Terminator) -> BlockData {
    BlockData { stmts, terminator }
}
fn end() -> Terminator {
    Terminator::Return(Operand::Const(Const::Int(0, Ty::INT)))
}
fn go(to: usize) -> Terminator {
    Terminator::Goto(BlockId(to as u32))
}
fn branch(on: Local, yes: usize, no: usize) -> Terminator {
    Terminator::Branch(Operand::local(on), BlockId(yes as u32), BlockId(no as u32))
}
/// `stmts`, then two ways that meet, then `last`.
fn joined(names: &Names, stmts: Vec<Statement>, last: Vec<Statement>) -> Vec<BlockData> {
    vec![block(stmts, branch(names.flag, 1, 2)), block(vec![], go(3)), block(vec![], go(3)), block(last, end())]
}
/// Goes on from the last of `blocks` with a flag for each of `names.flags`,
/// which nothing said before, and all of them asked after `middle`.
fn among_flags(names: &Names, blocks: &mut Vec<BlockData>, middle: impl FnOnce(usize) -> Vec<BlockData>) {
    for &flag in &names.flags {
        let at = blocks.len();
        blocks.push(block(vec![unknown(names, names.b)], branch(names.b, at + 1, at + 2)));
        blocks.push(block(vec![truth(flag, true)], go(at + 3)));
        blocks.push(block(vec![truth(flag, false)], go(at + 3)));
    }
    blocks.extend(middle(blocks.len()));
    for &flag in &names.flags {
        let at = blocks.len();
        blocks.push(block(vec![], branch(flag, at + 1, at + 2)));
        blocks.push(block(vec![unknown(names, names.b)], go(at + 2)));
    }
    blocks.push(block(vec![], end()));
}

/// Rule 1: what the frame has no count of is not let go of, and that is told
/// where it happens or where ways meet, never joined away.
#[test]
fn what_the_frame_does_not_hold_is_not_let_go_of() {
    refused(NONE, "lets go of", |l| vec![block(vec![release(at(l.values))], end())]);
    refused(NONE, "lets go of", |l| joined(l, vec![release(at(l.values))], vec![]));
    right(VALUES, |l| joined(l, vec![release(at(l.values))], vec![]));

    let field = |l: &Names| copy(at(l.text), at(l.p).field(1));
    refused(NONE, "lets go of", |l| joined(l, vec![field(l), release(at(l.text))], vec![]));
    right(NONE, |l| joined(l, vec![field(l), retain(at(l.text)), release(at(l.text))], vec![]));

    let element = |l: &Names| copy(at(l.text), at(l.values).in_bounds(l.i));
    refused(NONE, "does not own", |l| vec![block(vec![element(l), release(at(l.text))], end())]);
    refused(NONE, "does not own", |l| joined(l, vec![element(l), release(at(l.text))], vec![]));
    right(NONE, |l| joined(l, vec![element(l), retain(at(l.text)), release(at(l.text))], vec![]));
}

/// Rule 1 again: each way there is to use up a count the frame has, of what
/// another value holds. Counted before it is right. Counted after it is
/// not, as who got the value may have let go of it.
#[test]
fn what_is_used_up_is_not_counted_after() {
    let one = || Operand::Const(Const::Int(0, Ty::INT));
    let nowhere = Span::default;
    let called = |to: Local| set(at(to), Rvalue::Call(Callee::Fn(FnId(9)), vec![]));
    let text = |l: &Names| (at(l.text), at(l.values).in_bounds(l.i));
    let node = |l: &Names| (at(l.copied), at(l.node).field(1).in_bounds(l.i));
    let parts = |l: &Names| (at(l.others), at(l.node).field(1).in_bounds(l.i).field(1));
    type Held = fn(&Names) -> (Place, Place);
    let told = |name: &str, held: Held, lent: bool, way: &dyn Fn(&Names) -> Vec<Statement>| {
        // Counted before, never and after.
        let said = [(true, false), (false, false), (false, true)].map(|(before, after)| {
            said_with(Given { takes: [false, true, false, !lent], lent, ..Given::default() }, |l| {
                let (used, source) = held(l);
                let count = |counted: bool| counted.then(|| retain(source.clone()));
                let mut stmts = vec![copy(used, source.clone())];
                stmts.extend(count(before));
                let mut way = way(l);
                // Right after the use, before anything else is let go of.
                let used = way.iter().rposition(|statement| !matches!(statement, Statement::Release(_)));
                let used = used.map_or(way.len(), |at| at + 1);
                way.splice(used..used, count(after));
                stmts.extend(way);
                stmts.extend([release(at(l.values))]);
                stmts.extend((!lent).then(|| release(at(l.node))));
                vec![block(stmts, end())]
            })
        });
        assert_eq!(said[0], Ok(()), "{name}, counted before");
        for said in &said[1..] {
            assert!(matches!(said, Err(why) if why.contains("which it does not own")), "{name}: {said:?}");
        }
    };
    let gives = |name: &str, value: fn(Operand) -> Rvalue| {
        told(name, text, false, &|l| vec![set(at(l.n), value(Operand::local(l.text)))]);
    };
    told("let go of", text, false, &|l| vec![release(at(l.text))]);
    gives("sent", |text| {
        let operands = vec![Operand::Const(Const::Int(0, Ty::INT)), text];
        Rvalue::TaskOp(TaskOp::Send, operands, vec![false, false], Span::default())
    });
    gives("boxed for reflection", |text| Rvalue::Reflect(crate::hir::ReflectOp::Box, Ty::STRING, vec![text], false));
    gives("captured", |text| Rvalue::Erase(text, FnId(9), false));
    gives("run by a task", |text| Rvalue::Spawn(text, false, false));
    gives("a member of a suite", |text| Rvalue::TestMembers(vec![(0, text, false)]));
    gives("written through a pointer", |text| {
        Rvalue::Pointer(crate::hir::PointerOp::Write, vec![Operand::Const(Const::Int(0, Ty::INT)), text], false)
    });
    gives("copied out of a region", |text| Rvalue::StrOp(crate::hir::StrOp::CopyOut, vec![text], Span::default()));
    told("appended to in place", text, false, &|l| {
        vec![set(at(l.n), Rvalue::Concat(vec![Piece::Taken(at(l.text)), Piece::Text("x".into())]))]
    });
    told("put in a new array", text, false, &|l| {
        vec![set(at(l.array), Rvalue::Array(vec![Operand::local(l.text)], vec![false])), release(at(l.array))]
    });
    told("put in an array", text, false, &|l| {
        let push = Rvalue::Mutate(Mutation::Push, at(l.array), vec![Operand::local(l.text)], vec![false], nowhere());
        vec![called(l.array), set(at(l.n), push), release(at(l.array))]
    });
    for stays in [false, true] {
        told("sent by a `select`", text, false, &|l| {
            let operands = vec![one(), Operand::local(l.text)];
            let case = SelectCase { stays, op: Some(TaskOp::Send), operands, out: l.b, retain: false };
            let mut stmts = vec![set(at(l.n), Rvalue::Select(vec![case], true, nowhere()))];
            // It is still the frame's when the task was stopped instead.
            stmts.extend(stays.then(|| release(at(l.text))));
            stmts
        });
    }
    // This body itself, called.
    let call = |l: &Names| {
        let mut operands = vec![one(); 9];
        operands[3] = Operand::local(l.copied);
        set(at(l.n), Rvalue::Call(Callee::Fn(FnId(0)), operands))
    };
    told("given to a call", node, false, &|l| vec![call(l)]);
    told("lent to a call, which may write it", node, true, &|l| vec![call(l), release(at(l.copied))]);
    for change in [Mutation::Pop, Mutation::Clear] {
        told("changed", parts, false, &|l| {
            vec![set(at(l.n), Rvalue::Mutate(change, at(l.others), vec![], vec![], nowhere())), release(at(l.others))]
        });
    }
    told("a slice of it assigned", parts, false, &|l| {
        let slice =
            Rvalue::AssignSlice(at(l.others), [None, None, None], Operand::Copy(at(l.node).field(1)), nowhere());
        vec![set(at(l.n), slice), release(at(l.others))]
    });
    // Another value holds it too, so a write copies it.
    told("copied to be written", parts, false, &|l| {
        let mut stmts = put(at(l.node).field(1).in_bounds(l.j).field(1), l.others, l.parts).to_vec();
        stmts.insert(0, retain(at(l.others)));
        stmts.push(called(l.other));
        stmts.extend(put(at(l.others).in_bounds(l.i).field(0), l.other, l.was));
        stmts.push(release(at(l.others)));
        stmts
    });
}

#[test]
fn what_is_let_go_of_at_each_turn_of_a_loop_is_told() {
    let turn = |counted: bool| {
        move |l: &Names| {
            let mut stmts = vec![copy(at(l.text), at(l.values).in_bounds(l.i))];
            stmts.extend(counted.then(|| retain(at(l.text))));
            stmts.extend([release(at(l.text)), set(at(l.i), Rvalue::Increment(Operand::local(l.i)))]);
            vec![block(vec![], go(1)), block(stmts, branch(l.flag, 1, 2)), block(vec![], end())]
        }
    };
    refused(NONE, "does not own", turn(false));
    right(NONE, turn(true));
}

/// Rule 2: what is copied and not counted lives while what holds it does.
#[test]
fn nothing_is_counted_or_read_once_its_holder_is_gone() {
    let element = |l: &Names| copy(at(l.text), at(l.values).in_bounds(l.i));
    let late = |l: &Names| vec![retain(at(l.text)), read(l, at(l.text)), release(at(l.text))];
    refused(VALUES, "once let go of", |l| joined(l, vec![element(l), release(at(l.values))], late(l)));
    right(VALUES, |l| {
        let first = vec![element(l), retain(at(l.text)), release(at(l.values))];
        joined(l, first, vec![read(l, at(l.text)), release(at(l.text))])
    });
    refused(P, "once let go of", |l| {
        let first = vec![copy(at(l.text), at(l.p).field(1)), release(at(l.p))];
        vec![block([first, late(l)].concat(), end())]
    });
    refused(VALUES, "once let go of", |l| {
        vec![block(vec![copy(at(l.array), at(l.values)), release(at(l.values)), read(l, at(l.array))], end())]
    });
    refused(VALUES, "lets go twice", |l| {
        vec![block(vec![copy(at(l.array), at(l.values)), release(at(l.array)), release(at(l.values))], end())]
    });
}

/// Rule 2: what was given away is not used, whole or in part, for a build, a
/// call, a store, an index, a branch or a return.
#[test]
fn what_was_given_away_is_not_used() {
    refused(VALUES, "returns what it gave away", |l| {
        let stmts = vec![copy(at(l.array), at(l.values)), moved(at(l.values)), release(at(l.array))];
        vec![block(stmts, Terminator::Return(Operand::local(l.values)))]
    });
    // `p.c` taken out of `p`, and let go of.
    let taken = |l: &Names| {
        let c = || at(l.p).field(1);
        vec![copy(at(l.text), c()), moved(c()), release(at(l.text))]
    };
    let after = |last: fn(&Names) -> Vec<Statement>| {
        move |l: &Names| vec![block([taken(l), last(l), vec![release(at(l.p))]].concat(), end())]
    };
    right(P, after(|_| vec![]));
    right(P, after(|l| vec![read(l, at(l.p).field(0).field(0))]));
    refused(P, "gave away", after(|l| vec![call(l, at(l.p))]));
    refused(P, "gave away", after(|l| vec![call(l, at(l.p).field(1))]));
    refused(P, "builds a value of what it gave away", |l| {
        let parts = [0, 1, 2].map(|part| Operand::Copy(at(l.p).field(part)));
        let last = vec![set(at(l.whole), Rvalue::Aggregate(parts.to_vec())), moved(at(l.p)), release(at(l.whole))];
        vec![block([taken(l), last].concat(), end())]
    });
    refused(P, "returns what it gave away", |l| vec![block(taken(l), Terminator::Return(Operand::local(l.p)))]);
    refused([true, true, false, false], "stores what it gave away", |l| {
        let element = || at(l.values).in_bounds(l.i);
        let stored = vec![copy(at(l.was), element()), copy(element(), at(l.p).field(1)), release(at(l.was))];
        vec![block([taken(l), stored, vec![release(at(l.p)), release(at(l.values))]].concat(), end())]
    });
    refused(VALUES, "gives what it gave away", |l| {
        let element = || at(l.values).in_bounds(l.i);
        let stmts = vec![copy(at(l.text), element()), moved(element()), release(at(l.text)), call(l, at(l.values))];
        vec![block([stmts, vec![release(at(l.values))]].concat(), end())]
    });
    refused(NONE, "decides by what it gave away", |l| {
        vec![block(vec![moved(at(l.flag))], branch(l.flag, 1, 2)), block(vec![], end()), block(vec![], end())]
    });
}

/// Nor is a part of it that nothing counts, as a number: it is zeros now.
#[test]
fn a_number_of_what_was_given_away_is_not_used() {
    let given = |given: fn(&Names) -> Statement, last: fn(&Names) -> Vec<Statement>| {
        move |l: &Names| {
            let first = vec![copy(at(l.whole), at(l.p)), given(l)];
            vec![block([first, last(l), vec![release(at(l.whole))]].concat(), end())]
        }
    };
    let number = |l: &Names| copy(at(l.n), at(l.p).field(2));
    right(P, given(|l| moved(at(l.p)), |_| vec![]));
    refused(
        P,
        "gave away",
        given(
            |l| moved(at(l.p)),
            |l| vec![copy(at(l.n), at(l.p).field(2)), set(at(l.j), Rvalue::Increment(Operand::local(l.n)))],
        ),
    );
    refused(
        P,
        "gave away",
        given(
            |l| Statement::Clear(l.p),
            |l| vec![set(at(l.b), Rvalue::Binary(BinOp::Lt, Operand::Copy(at(l.p).field(2)), Operand::local(l.j)))],
        ),
    );
    refused(P, "finds an element by what it gave away", |l| {
        let stmts = vec![copy(at(l.whole), at(l.p)), moved(at(l.p)), number(l), read(l, at(l.values).in_bounds(l.n))];
        vec![block([stmts, vec![release(at(l.whole))]].concat(), end())]
    });
}

/// `values[2]` is given away, and read by the same index under another name,
/// with many ways between.
#[test]
fn an_element_given_away_is_told_by_its_index() {
    let body = |asked: i128| {
        move |l: &Names| {
            let given = || at(l.values).in_bounds(l.n);
            let first = vec![number(l.n, 2), copy(at(l.text), given()), moved(given()), release(at(l.text))];
            let mut blocks = vec![block(first, go(1))];
            among_flags(l, &mut blocks, |at_| {
                let last = vec![number(l.j, asked), read(l, at(l.values).in_bounds(l.j)), release(at(l.values))];
                vec![block(last, go(at_ + 1))]
            });
            blocks
        }
    };
    for flags in [0, 3, 6] {
        told(said_with(Given { takes: VALUES, flags, ..Given::default() }, body(2)), "reads what it gave away");
    }
    right(VALUES, body(1));
}

/// Rule 3: a way out holds nothing, and neither does a loop that nothing
/// leaves, whose turns would each lose a value.
#[test]
fn nothing_is_lost() {
    let lost = |l: &Names| vec![copy(at(l.text), at(l.values).in_bounds(l.i)), retain(at(l.text))];
    refused(NONE, "returns still holding", |l| {
        vec![block(vec![], go(1)), block(lost(l), branch(l.flag, 1, 2)), block(vec![], end())]
    });
    let array = |released: bool| {
        move |l: &Names| {
            let mut stmts = vec![set(at(l.array), Rvalue::Array(vec![Operand::Copy(at(l.p).field(1))], vec![true]))];
            stmts.extend(released.then(|| release(at(l.array))));
            vec![block(vec![], go(1)), block(stmts, go(1))]
        }
    };
    refused(NONE, "at each turn", array(false));
    right(NONE, array(true));
    // One that is counted at each turn has no number of states: no answer,
    // which is told as that and never as right.
    refused(NONE, "no answer: ways", |l| vec![block(vec![], go(1)), block(lost(l), go(1))]);
    refused(NONE, "no answer: ways", |l| {
        vec![block(vec![], branch(l.flag, 1, 2)), block(lost(l), branch(l.flag, 1, 2)), block(vec![], end())]
    });
}

/// Rule 4: a value written over while the frame holds it is lost.
#[test]
fn what_is_held_is_not_written_over() {
    let body = |released: bool| {
        move |l: &Names| {
            let made = || set(at(l.array), Rvalue::Array(vec![Operand::Copy(at(l.p).field(1))], vec![true]));
            let mut stmts = vec![made()];
            stmts.extend(released.then(|| release(at(l.array))));
            stmts.extend([made(), release(at(l.array))]);
            vec![block(stmts, end())]
        }
    };
    refused(NONE, "still holding", body(false));
    right(NONE, body(true));
}

/// Rule 5: a region lets go of nothing that its values hold.
#[test]
fn what_is_put_in_a_value_of_a_region_is_not_counted() {
    let store = |l: &Names| {
        let element = || at(l.array).in_bounds(l.i);
        let c = || at(l.p).field(1);
        let made = set(at(l.array), Rvalue::Array(vec![Operand::Copy(c())], vec![true]));
        let counted = vec![made, copy(at(l.text), c()), retain(at(l.text))];
        let stored = put(element(), l.text, l.was).to_vec();
        vec![block([counted, stored, vec![release(at(l.array))]].concat(), end())]
    };
    right(NONE, store);
    told(said_with(Given { region: &[(0, 0)], ..Given::default() }, store), "returns still holding");
}

/// An empty array is the program's data until what goes in it makes it one of
/// the region that the change is given, and it is of it still once something is
/// taken out. It leaves with nobody to let go of it, and may not leave the
/// function; one that grows on the heap is the other way around.
#[test]
fn an_array_that_grows_in_a_region_is_of_it() {
    let change = |l: &Names, change, operands: Vec<Operand>| {
        let counted = vec![true; operands.len()];
        Rvalue::Mutate(change, at(l.array), operands, counted, Span::default())
    };
    for taken_out in [false, true] {
        let body = |end: fn(&Names) -> (Vec<Statement>, Terminator)| {
            move |l: &Names| {
                let empty = set(at(l.array), Rvalue::ArrayOp(ArrayOp::New, vec![], Span::default()));
                let pushed = change(l, Mutation::Push, vec![Operand::Copy(at(l.p).field(1))]);
                let mut stmts = vec![empty, set(at(l.n), pushed)];
                if taken_out {
                    let popped = change(l, Mutation::Pop, vec![]);
                    stmts.extend([set(at(l.maybe), popped), release(at(l.maybe))]);
                }
                let (last, terminator) = end(l);
                stmts.extend(last);
                vec![block(stmts, terminator)]
            }
        };
        let kept = body(|_| (vec![], end()));
        let let_go = body(|l| (vec![release(at(l.array))], end()));
        let leaves = body(|l| (vec![], Terminator::Return(Operand::local(l.array))));
        let region = Given { region: &[(0, 1)], ..Given::default() };
        assert_eq!(said_with(region, kept), Ok(()), "{taken_out}");
        assert_eq!(said_with(region, let_go), Ok(()), "{taken_out}");
        told(said_with(region, leaves), "whose region ends here");
        told(said_with(Given::default(), kept), "returns still holding");
        right(NONE, let_go);
        right(NONE, leaves);
    }
}

/// What is taken out of an array of a region is nobody's to let go of, as what is
/// read of one is not; what is taken out of one of the heap is.
#[test]
fn what_is_taken_out_of_an_array_of_a_region_is_not_counted() {
    let body = |let_go: bool| {
        move |l: &Names| {
            let popped = Rvalue::Mutate(Mutation::Pop, at(l.array), vec![], vec![], Span::default());
            let made = set(at(l.array), Rvalue::Array(vec![Operand::Copy(at(l.p).field(1))], vec![true]));
            let mut stmts = vec![made, set(at(l.maybe), popped)];
            stmts.extend(let_go.then(|| release(at(l.maybe))));
            stmts.push(release(at(l.array)));
            vec![block(stmts, end())]
        }
    };
    let region = Given { region: &[(0, 0)], ..Given::default() };
    assert_eq!(said_with(region, body(false)), Ok(()));
    assert_eq!(said_with(region, body(true)), Ok(()));
    refused(NONE, "returns still holding", body(false));
    right(NONE, body(true));
}

/// The copy that a write makes of an array of a region is where the write is
/// given, and on the heap where it is given none: what is stored in it is lost
/// in a region, and only there.
#[test]
fn the_copy_of_an_array_of_a_region_is_where_its_write_is_given() {
    let body = |l: &Names| {
        let c = || at(l.p).field(1);
        let shared = vec![
            set(at(l.array), Rvalue::Array(vec![Operand::Copy(c())], vec![true])),
            release(at(l.values)),
            copy(at(l.values), at(l.array)),
            retain(at(l.values)),
            copy(at(l.text), c()),
            retain(at(l.text)),
        ];
        let stored = put(at(l.values).in_bounds(l.i), l.text, l.was).to_vec();
        let last = vec![release(at(l.values)), release(at(l.array))];
        vec![block([shared, stored, last].concat(), end())]
    };
    let given = Given { takes: [false, true, false, false], region: &[(0, 0)], ..Given::default() };
    assert_eq!(said_with(given, body), Ok(()));
    told(said_with(Given { region: &[(0, 0), (0, 7)], ..given }, body), "still holding");
    assert_eq!(said_with(Given { region: &[], ..given }, body), Ok(()));
}

/// A collection that is emptied is so in place, or becomes the program's empty
/// one when something else has it: neither is the frame's to let go of where it
/// was a region's. What goes in it next is where that change puts it.
#[test]
fn a_collection_of_a_region_that_is_emptied_is_not_copied() {
    let change = |l: &Names, change, operands: Vec<Operand>| {
        let counted = vec![true; operands.len()];
        set(at(l.n), Rvalue::Mutate(change, at(l.array), operands, counted, Span::default()))
    };
    for emptied in [Mutation::Clear, Mutation::Empty] {
        let body = |shared: bool, pushed: bool, let_go: bool| {
            move |l: &Names| {
                let text = || Operand::Copy(at(l.p).field(1));
                let mut stmts = vec![set(at(l.array), Rvalue::Array(vec![text()], vec![true])), release(at(l.values))];
                stmts.push(if shared { copy(at(l.values), at(l.array)) } else { unknown(l, l.b) });
                stmts.push(change(l, emptied, vec![]));
                stmts.push(if pushed { change(l, Mutation::Push, vec![text()]) } else { unknown(l, l.b) });
                stmts.extend(let_go.then(|| release(at(l.array))));
                vec![block(stmts, end())]
            }
        };
        let own = Given { takes: [false, true, false, false], ..Given::default() };
        let array = Given { region: &[(0, 0)], ..own };
        for (shared, let_go) in [(false, false), (false, true), (true, false), (true, true)] {
            assert_eq!(said_with(array, body(shared, false, let_go)), Ok(()), "{emptied:?} {shared} {let_go}");
            let grown = Given { region: &[(0, 0), (0, 4)], ..own };
            assert_eq!(said_with(grown, body(shared, true, let_go)), Ok(()), "{emptied:?} {shared} {let_go}");
        }
        // The one of the heap that grows after it is, and one that was there.
        told(said_with(array, body(true, true, false)), "still holding");
        assert_eq!(said_with(array, body(true, true, true)), Ok(()));
        told(said_with(own, body(false, false, false)), "still holding");
        assert_eq!(said_with(own, body(false, false, true)), Ok(()));
    }
    // `x = []` after `x` was given away.
    let given_away = |l: &Names| {
        let text = || Operand::Copy(at(l.p).field(1));
        let stmts = vec![
            set(at(l.array), Rvalue::Array(vec![text()], vec![true])),
            Statement::Moved(at(l.array)),
            change(l, Mutation::Empty, vec![]),
            change(l, Mutation::Push, vec![text()]),
        ];
        vec![block(stmts, end())]
    };
    assert_eq!(said_with(Given { region: &[(0, 0), (0, 3)], ..Given::default() }, given_away), Ok(()));
    told(said_with(Given { region: &[(0, 0)], ..Given::default() }, given_away), "still holding");
}

/// One whose slice is written, as `sort()` does, is where it was, and its copy,
/// when something else has it, where the statement is given.
#[test]
fn an_array_of_a_region_whose_slice_is_written_is_of_it() {
    let body = |shared: bool, let_go: bool| {
        move |l: &Names| {
            let made = Rvalue::Array(vec![Operand::Copy(at(l.p).field(1))], vec![true]);
            let mut stmts = vec![set(at(l.array), made), release(at(l.values))];
            stmts.push(if shared { copy(at(l.values), at(l.array)) } else { unknown(l, l.b) });
            let from = Operand::Copy(at(l.array));
            stmts.push(set(at(l.n), Rvalue::AssignSlice(at(l.array), [None, None, None], from, Span::default())));
            stmts.extend(let_go.then(|| release(at(l.array))));
            vec![block(stmts, end())]
        }
    };
    let own = Given { takes: [false, true, false, false], ..Given::default() };
    let (array, both) = (Given { region: &[(0, 0)], ..own }, Given { region: &[(0, 0), (0, 3)], ..own });
    for let_go in [false, true] {
        assert_eq!(said_with(array, body(false, let_go)), Ok(()));
        assert_eq!(said_with(both, body(true, let_go)), Ok(()));
    }
    told(said_with(array, body(true, false)), "still holding");
    assert_eq!(said_with(array, body(true, true)), Ok(()));
    told(said_with(own, body(false, false)), "still holding");
    assert_eq!(said_with(own, body(false, true)), Ok(()));
}

/// What the program's data holds is of the data: a write into an array of it
/// copies the array, and lets go of nothing that was there.
#[test]
fn what_an_array_of_the_data_holds_is_of_the_data() {
    let body = |of_the_heap: bool| {
        move |l: &Names| {
            let first = vec![
                set(at(l.array), Rvalue::ArrayOp(ArrayOp::New, vec![], Span::default())),
                copy(at(l.text), at(l.p).field(1)),
            ];
            let mut stmts = [first, put(at(l.array).in_bounds(l.i), l.text, l.was).to_vec()].concat();
            if of_the_heap {
                stmts.insert(2, retain(at(l.text)));
                stmts.push(release(at(l.array)));
            }
            vec![block(stmts, end())]
        }
    };
    let region = Given { region: &[(0, 3)], ..Given::default() };
    assert_eq!(said_with(region, body(false)), Ok(()));
    right(NONE, body(true));
    refused(NONE, "held once too often", body(false));
}

/// The region that a call is given is for what it returns: the copy of a shared
/// array of a region, made to lend an element of it to the call, is of the heap.
#[test]
fn the_region_of_a_call_is_not_for_what_it_is_lent() {
    let body = |let_go: bool| {
        move |l: &Names| {
            let mut operands = vec![Operand::Const(Const::Int(0, Ty::INT)); 9];
            operands[3] = Operand::Copy(at(l.others).in_bounds(l.i));
            let mut stmts = vec![
                set(at(l.others), Rvalue::Array(vec![Operand::local(l.node)], vec![true])),
                copy(at(l.parts), at(l.others)),
                set(at(l.n), Rvalue::Call(Callee::Fn(FnId(0)), operands)),
            ];
            stmts.extend(let_go.then(|| release(at(l.others))));
            vec![block(stmts, end())]
        }
    };
    let given = Given { lent: true, region: &[(0, 0)], called: &[(0, 2)], ..Given::default() };
    assert_eq!(said_with(given, body(true)), Ok(()));
    told(said_with(given, body(false)), "still holding");
}

/// Nor is it forgotten that it is of a region, with many states: an array of
/// one is put in a node of an array, and on one way of many a text in it is
/// replaced. The new one is lost if the array is of a region, and only then.
#[test]
fn a_value_of_a_region_in_another_is_not_met_again_as_any_other() {
    let called = |to: Place| set(to, Rvalue::Call(Callee::Fn(FnId(9)), vec![]));
    let said = |region: bool, flags: u32| {
        let called_in: &[(u32, u32)] = if region { &[(0, 1)] } else { &[] };
        let given =
            Given { takes: [false, false, false, true], flags: flags + 1, called: called_in, ..Given::default() };
        said_with(given, |l| {
            let (rare, rest) = (l.flags[0], Names { flags: l.flags[1..].to_vec(), ..l.clone() });
            let array = || at(l.node).field(1).in_bounds(l.i).field(1);
            let text = || array().in_bounds(l.j).field(0);
            let first = vec![copy(at(l.parts), array()), called(array()), release(at(l.parts)), unknown(l, l.b)];
            let mut blocks = vec![
                block(first, branch(l.b, 1, 2)),
                block(vec![truth(rare, true)], go(3)),
                block(vec![truth(rare, false)], go(3)),
            ];
            among_flags(&rest, &mut blocks, |at_| {
                let replaced = vec![copy(at(l.was), text()), called(text()), release(at(l.was))];
                let ways = branch(rare, at_ + 1, at_ + 2);
                vec![block(vec![], ways), block(replaced, go(at_ + 2)), block(vec![], go(at_ + 3))]
            });
            blocks.last_mut().unwrap().stmts.push(release(at(l.node)));
            blocks
        })
    };
    for flags in 0..=7 {
        told(said(true, flags), "still holding");
        let good = said(false, flags);
        assert!(good.is_ok() || good.as_ref().is_err_and(|why| why == "no answer: by pairs"), "{flags}: {good:?}");
    }
}

/// Rule 5: what leaves the function holds nothing of a region that ends with
/// it, however deep: an array of one is put so many nodes down, and the first
/// is returned.
#[test]
fn a_value_of_a_region_does_not_leave_inside_another() {
    let body = |deep: usize, leaves: bool| {
        move |l: &Names| {
            let array = (0..deep).fold(at(l.node), |node, _| node.field(1).in_bounds(l.i)).field(1);
            let new = set(array.clone(), Rvalue::Call(Callee::Fn(FnId(9)), vec![]));
            let mut stmts = vec![copy(at(l.parts), array), new, release(at(l.parts))];
            stmts.extend((!leaves).then(|| release(at(l.node))));
            vec![block(stmts, if leaves { Terminator::Return(Operand::local(l.node)) } else { end() })]
        }
    };
    let given = Given { takes: [false, false, false, true], called: &[(0, 1)], ..Given::default() };
    for deep in 0..=3 {
        told(said_with(given, body(deep, true)), "whose region ends here");
        assert_eq!(said_with(given, body(deep, false)), Ok(()), "{deep}");
        assert_eq!(said_with(Given { called: &[], ..given }, body(deep, true)), Ok(()), "{deep}");
        // A parameter lent to the function leaves it too.
        let kept = |l: &Names| vec![BlockData { terminator: end(), ..body(deep, true)(l).remove(0) }];
        told(said_with(Given { takes: NONE, lent: true, ..given }, kept), "gives back");
        assert_eq!(said_with(Given { takes: NONE, lent: true, called: &[], ..given }, kept), Ok(()), "{deep}");
    }
}

/// A flag that says on one way what is not so, met after ways that say
/// nothing of it, however many.
#[test]
fn a_flag_that_says_wrong_on_one_way_is_told() {
    let body = |right: bool| {
        move |l: &Names| {
            let (held, rare) = (l.flags[0], l.flags[1]);
            let take = |says: bool| vec![copy(at(l.text), at(l.p).field(1)), retain(at(l.text)), truth(held, says)];
            let mut blocks = vec![
                block(vec![unknown(l, rare)], branch(rare, 1, 2)),
                block(take(right), go(5)),
                block(vec![unknown(l, l.b)], branch(l.b, 3, 4)),
                block(take(true), go(5)),
                block(vec![truth(held, false)], go(5)),
            ];
            let rest = Names { flags: l.flags[2..].to_vec(), ..l.clone() };
            among_flags(&rest, &mut blocks, |at_| {
                vec![block(vec![], branch(held, at_ + 1, at_ + 2)), block(vec![release(at(l.text))], go(at_ + 2))]
            });
            blocks
        }
    };
    for flags in [2, 6, 11] {
        told(with(2 + flags, body(false)), "returns still holding");
    }
    assert_eq!(with(4, body(true)), Ok(()));
}

/// Held where one of two flags says so. A body judged by pairs of what it
/// holds is told as that, whether it is right or not.
#[test]
fn what_is_judged_in_part_is_told() {
    let body = |l: &Names| {
        let [f, g, rare] = l.flags[..3] else { panic!("three flags") };
        let way = |held: bool, a: bool, b: bool| {
            let mut stmts = vec![truth(f, a), truth(g, b)];
            stmts.extend(held.then(|| [copy(at(l.text), at(l.p).field(1)), retain(at(l.text))]).into_iter().flatten());
            block(stmts, go(7))
        };
        // The rare way is walked last, when the others have been met.
        let mut blocks = vec![
            block(vec![unknown(l, rare)], branch(rare, 1, 2)),
            way(true, false, false),
            block(vec![unknown(l, l.b)], branch(l.b, 3, 4)),
            way(true, true, false),
            block(vec![unknown(l, l.b)], branch(l.b, 5, 6)),
            way(true, false, true),
            way(false, false, false),
        ];
        let rest = Names { flags: l.flags[3..].to_vec(), ..l.clone() };
        among_flags(&rest, &mut blocks, |at_| {
            vec![
                block(vec![], branch(f, at_ + 2, at_ + 1)),
                block(vec![], branch(g, at_ + 2, at_ + 3)),
                block(vec![release(at(l.text))], go(at_ + 3)),
            ]
        });
        blocks
    };
    told(with(3 + 2, body), "returns still holding");
    told(with(3 + 6, body), "returns still holding");
    told(with(3 + 8, body), "no answer: by pairs");
}

/// Two values that hold each other, as a tree put inside itself, live by
/// what else holds one of them.
#[test]
fn two_that_hold_each_other_keep_neither_alive() {
    let held = |by, count| Info {
        ty: Ty::STRING,
        count,
        homes: vec![Home::In(by)],
        loose: false,
        data: false,
        region: false,
        sure: false,
        holds: false,
        found: false,
        made: (0, 0),
    };
    let mut state = State { ids: [(1, held(2, 0)), (2, held(1, 0))].into(), ..State::default() };
    assert!(!state.alive(1) && !state.alive(2));
    state.add(2, 1);
    assert!(state.alive(1) && state.alive(2));
}

/// A live build: where a statement starts, a frame may start again, which
/// lets go of all but what it was called with, or go on in new code, which has
/// all that it held from there on.
#[test]
fn a_live_build_lets_go_of_what_it_does_not_hand_on() {
    let source = "\
fn finish(job: Join[Int], log: var Array[String], n: Int): String {
    let text = \"a {n}\"
    log.push(text)
    let total = job.wait()
    \"{text} {total}\"
}

type Work = { name: Array[String], job: Join[Int] }

fn named(of: Work): Array[String] {
    let Work { name, .. } = of
    name
}

fn told(n: Int): String {
    let text = if n > 0 {
        let _job = spawn work()
        \"started {n}\"
    } else {
        \"\"
    }
    text
}

fn main() {
    var log = [\"x\"]
    let made = finish(spawn work(), var log, 1)
    log.push(made)
    log.push(\"{named(Work { name: [told(1)], job: spawn work() }).length()}\")
}

fn work(): Int { 7 }
";
    let (bodies, types) = lowered_as("live", source, true);
    let signatures = signatures(&bodies);
    let says = |body: &Body| match check(body, &types, &signatures, WORK) {
        Outcome::Right => "right".to_string(),
        Outcome::Refused(why) => why,
        Outcome::Cut(why) => format!("no answer: {}", why.text()),
    };
    bodies.iter().for_each(|body| assert_eq!(says(body), "right", "{}", body.name));
    let finish = bodies.iter().find(|body| body.name.ends_with("finish")).unwrap();
    let calls = |statement: &Statement, live: bool| {
        matches!(statement, Statement::Assign(_, value, _) if match &**value {
            Rvalue::CallOsr(..) => live,
            Rvalue::Call(Callee::Fn(id), _) => !live && bodies[id.0 as usize].name == finish.name,
            _ => false,
        })
    };
    let has = |block: &BlockData, live| block.stmts.iter().any(|statement| calls(statement, live));
    let text = Local(finish.names.iter().position(|name| name.as_deref() == Some("text")).unwrap() as u32);

    // The way that starts the frame again keeps what it has to let go of.
    let mut kept = finish.clone();
    let mut taken = 0;
    for block in kept.blocks.iter_mut().filter(|block| has(block, false)) {
        let before = block.stmts.len();
        block.stmts.retain(|statement| !matches!(statement, Statement::Release(place) if place.local == text));
        taken += before - block.stmts.len();
    }
    assert!(taken > 0, "a restart that lets go of `text`");
    assert!(says(&kept).contains("still holding the `String`"), "{}", says(&kept));

    // What went to the new code is let go of here too.
    let mut twice = finish.clone();
    let last = twice.blocks.iter().rposition(|block| has(block, true)).expect("a frame that moves");
    let at = twice.blocks[last].stmts.iter().position(|statement| calls(statement, true)).unwrap();
    twice.blocks[last].stmts.insert(at + 1, Statement::Release(Place::local(text)));
    assert!(says(&twice).contains("lets go twice of the `String`"), "{}", says(&twice));
}

/// A loop that gives the elements away one by one, from the second on: each
/// of those is gone after it, also one it took at a number that nothing says
/// any more.
#[test]
fn an_element_that_a_loop_gave_away_is_gone() {
    let cursor = |asked: i128| {
        move |l: &Names| {
            let element = || at(l.values).in_bounds(l.i);
            let turn = vec![
                copy(at(l.text), element()),
                moved(element()),
                release(at(l.text)),
                set(at(l.i), Rvalue::Increment(Operand::local(l.i))),
                unknown(l, l.flag),
            ];
            let last = vec![number(l.j, asked), read(l, at(l.values).in_bounds(l.j)), release(at(l.values))];
            vec![
                block(vec![number(l.i, 1)], go(1)),
                block(vec![], branch(l.flag, 2, 3)),
                block(turn, go(1)),
                block(last, end()),
            ]
        }
    };
    right(VALUES, cursor(0));
    refused(VALUES, "reads what it gave away", cursor(1));
    refused(VALUES, "reads what it gave away", cursor(2));
}

/// What the release of a parameter gives of a task's panic is its caller's to
/// catch, and no `recover`'s of the function.
#[test]
fn a_parameter_goes_outside_the_recovers_it_was_passed_into() {
    let ways = |within: bool| {
        move |l: &Names| {
            let runtime = |to, call| set(at(to), Rvalue::Call(Callee::Std(call), vec![]));
            let (mut inside, mut caught, mut ended) =
                (vec![runtime(l.n, StdFn::RecoverEnter)], vec![runtime(l.n, StdFn::RecoverCatch)], vec![]);
            match within {
                true => inside.push(release(at(l.values))),
                false => [&mut caught, &mut ended].into_iter().for_each(|way| way.push(release(at(l.values)))),
            }
            inside.push(runtime(l.flag, StdFn::RecoverEnd));
            vec![block(inside, branch(l.flag, 1, 2)), block(caught, end()), block(ended, end())]
        }
    };
    right(VALUES, ways(false));
    refused(VALUES, "inside a `recover` it was passed into", ways(true));
}

/// What the check says of each function of a program, as an ordinary build and
/// as a live one, that is not right in full.
fn told_of(name: &str, source: &str) -> Vec<String> {
    let builds = [false, true].into_iter().flat_map(|live| {
        let (bodies, types) = lowered_as(name, source, live);
        let signatures = signatures(&bodies);
        let said = bodies.iter().filter_map(|body| {
            let said = match check(body, &types, &signatures, WORK) {
                Outcome::Right => return None,
                Outcome::Cut(why) => format!("no whole answer: {}", why.text()),
                Outcome::Refused(why) => why,
            };
            Some(format!("{}{}: {said}", body.name, if live { ", live" } else { "" }))
        });
        said.collect::<Vec<_>>()
    });
    builds.collect()
}

/// Past `WIDEN` states, a value whose parts are held alike is whole again, but
/// not one that a loan points into: these programs are right.
#[test]
fn a_loan_goes_on_through_many_states() {
    let programs = [
        ("loan_among_ways", include_str!("tests/programs/loan_among_ways.to")),
        ("loan_among_fewer_ways", include_str!("tests/programs/loan_among_fewer_ways.to")),
        ("loan_after_ways", include_str!("tests/programs/loan_after_ways.to")),
        ("loan_put_in_itself", include_str!("tests/programs/loan_put_in_itself.to")),
        ("loan_asked_among_ways", include_str!("tests/programs/loan_asked_among_ways.to")),
    ];
    for (name, source) in programs {
        let own = told_of(name, source).into_iter().filter(|told| !told.starts_with("std."));
        assert_eq!(own.collect::<Vec<_>>(), Vec::<String>::new(), "of `{name}`");
    }
}

/// An index is in bounds of what a local is lent until that may have changed: by
/// its name, by that of what lent it, or by any where a cell did.
#[test]
fn an_index_asked_of_a_loan_is_in_bounds_until_it_may_have_changed() {
    let (made, types) = made();
    let mut body = made.clone();
    let [p, values, _, node, _, _, i, ..] = made.params[..] else { panic!("nine parameters") };
    let new = |body: &mut Body, ty| {
        body.locals.push(ty);
        body.names.push(None);
        Local(body.locals.len() as u32 - 1)
    };
    let of_node = body.locals[node.0 as usize];
    let (lent, n) = (new(&mut body, of_node), new(&mut body, Ty::INT));
    let (first, text) = (new(&mut body, of_node), new(&mut body, Ty::STRING));
    let element = |of: Local| Place { local: of, path: vec![Proj::Field(1), Proj::Index(i, Span::default())] };
    let mut still = |from: Place, middle: Vec<Statement>| {
        let read = || set(at(n), Rvalue::Length(Operand::Copy(element(lent).field(0))));
        // `values` lends too, and nothing of `node`.
        let of_values = Place { local: values, path: vec![Proj::Index(i, Span::default())] };
        let others = [Statement::Lend(text, of_values), Statement::Lend(first, at(node))];
        let lends = [others.to_vec(), vec![Statement::Lend(lent, from), read()]].concat();
        let stmts = [lends, middle, vec![read()]].concat();
        let last = (0, stmts.len() as u32);
        body.blocks = vec![block(stmts, end())];
        let asked = before::asked(&body, types, &signatures(std::slice::from_ref(&body)));
        asked.contains(&(last, before::bounds_of(&element(lent), 1)))
    };
    let pop = |from: Place| set(at(n), Rvalue::Mutate(Mutation::Pop, from, vec![], vec![], Span::default()));
    assert!(still(at(node), vec![]));
    assert!(still(element(node), vec![pop(at(values))]));
    assert!(!still(at(node), vec![pop(at(node).field(1))]), "what lent it");
    assert!(!still(at(first), vec![pop(at(node).field(1))]), "what lent what lent it");
    assert!(!still(at(node), vec![pop(at(lent).field(1))]), "its own name");
    assert!(!still(at(node), vec![number(i, 2)]), "the index");
    assert!(!still(at(node), vec![Statement::Lend(lent, at(node))]), "another loan");
    assert!(!still(Place { local: p, path: vec![Proj::Deref] }, vec![]), "a cell");
}

/// Two random programs, each right, that were refused as live builds by the
/// same: they may have more ways than are walked, and that is told.
#[test]
fn right_random_programs_are_not_refused() {
    let programs = [
        ("random_main", include_str!("tests/programs/random_main.to")),
        ("random_parts", include_str!("tests/programs/random_parts.to")),
    ];
    for (name, source) in programs {
        let refused = told_of(name, source).into_iter().filter(|told| !told.contains(": no whole answer: "));
        assert_eq!(refused.collect::<Vec<_>>(), Vec::<String>::new(), "of `{name}`");
    }
}

/// An error that leaves a statement in the middle of a call's arguments, with
/// an array and a task made before it: what each way lets go of is right, also
/// where the frame of a live build starts its statement again.
#[test]
fn what_an_error_leaves_of_a_statement_is_let_go_of() {
    let own = told_of("left_by_an_error", include_str!("tests/programs/left_by_an_error.to"));
    let own = own.into_iter().filter(|told| !told.starts_with("std."));
    assert_eq!(own.collect::<Vec<_>>(), Vec::<String>::new());
}

/// On one way of many, what a loan of an element holds is written over and
/// lost, or let go of twice: each is refused however many flags there are
/// between, and the same without the fault is right, or told as judged in part.
#[test]
fn a_fault_through_a_loan_is_not_hidden_by_many_states() {
    let called = |to: Local| set(at(to), Rvalue::Call(Callee::Fn(FnId(9)), vec![]));
    let said = |flags: u32, faulty: fn(Statement, [Statement; 3]) -> Vec<Statement>| {
        let given = Given { takes: [false, false, false, true], flags: flags + 1, ..Given::default() };
        said_with(given, |l| {
            let (rare, rest) = (l.flags[0], Names { flags: l.flags[1..].to_vec(), ..l.clone() });
            let name = || at(l.copied).field(0);
            let lend = Statement::Lend(l.copied, at(l.node).field(1).in_bounds(l.i));
            let mut blocks = vec![
                block(vec![lend, unknown(l, l.b)], branch(l.b, 1, 2)),
                block(vec![truth(rare, true)], go(3)),
                block(vec![truth(rare, false)], go(3)),
            ];
            among_flags(&rest, &mut blocks, |at_| {
                let good = [vec![called(l.text)], put(name(), l.text, l.was).to_vec()].concat();
                let bad = faulty(called(l.text), put(name(), l.text, l.was));
                vec![
                    block(vec![], branch(rare, at_ + 1, at_ + 2)),
                    block(bad, go(at_ + 3)),
                    block(good, go(at_ + 3)),
                    block(vec![], go(at_ + 4)),
                ]
            });
            blocks.last_mut().unwrap().stmts.push(release(at(l.node)));
            blocks
        })
    };
    for flags in 0..=6 {
        let good = said(flags, |made, [was, goes_in, goes]| vec![made, was, goes_in, goes]);
        assert!(good.is_ok() || good.as_ref().is_err_and(|why| why == "no answer: by pairs"), "{flags}: {good:?}");
        let lost = said(flags, |made, [was, goes_in, _]| vec![made, was, goes_in]);
        assert!(lost.as_ref().is_err_and(|why| !why.starts_with("no answer")), "{flags}: {lost:?}");
        let twice = said(flags, |made, [was, goes_in, goes]| vec![made, was, goes_in, goes.clone(), goes]);
        told(twice, "lets go twice");
    }
}

/// A text that two arrays hold is forgotten by both or by neither. One array
/// takes another in its place, and the second lets go of the text that a loan
/// of its own points at: a read by that loan before is right. One after, on
/// one way of many, is refused however many flags there are between, as the
/// first array holds the text no more.
#[test]
fn what_two_arrays_hold_is_not_forgotten_by_one() {
    let said = |flags: u32, times: usize, late: bool| {
        let given = Given { takes: VALUES, flags: flags + 1, ..Given::default() };
        said_with(given, |l| {
            let (rare, rest) = (l.flags[0], Names { flags: l.flags[1..].to_vec(), ..l.clone() });
            let called = |to: Local| set(at(to), Rvalue::Call(Callee::Fn(FnId(9)), vec![]));
            let element = |array: Local| at(array).in_bounds(l.i);
            let mut first = vec![called(l.array), called(l.text), retain(at(l.text))];
            for array in [l.values, l.array] {
                first.extend(put(element(array), l.text, l.was));
            }
            first.extend([Statement::Lend(l.copied, element(l.array)), unknown(l, l.b)]);
            let mut blocks = vec![
                block(first, branch(l.b, 1, 2)),
                block(vec![truth(rare, true)], go(3)),
                block(vec![truth(rare, false)], go(3)),
            ];
            among_flags(&rest, &mut blocks, |at_| {
                let all = |times: usize, late: bool| {
                    let mut all = vec![called(l.other)];
                    let [was, goes_in, goes] = put(element(l.values), l.other, l.was);
                    all.extend([was, goes_in]);
                    all.extend(vec![goes; times]);
                    all.push(called(l.other));
                    let (borrowed, reads) = (copy(at(l.text), at(l.copied)), read(l, at(l.text)));
                    let [was, goes_in, goes] = put(element(l.array), l.other, l.was);
                    all.extend(match late {
                        true => [borrowed, was, goes_in, goes, reads],
                        false => [borrowed, reads, was, goes_in, goes],
                    });
                    all
                };
                vec![
                    block(vec![], branch(rare, at_ + 1, at_ + 2)),
                    block(all(times, late), go(at_ + 3)),
                    block(all(1, false), go(at_ + 3)),
                    block(vec![], go(at_ + 4)),
                ]
            });
            blocks.last_mut().unwrap().stmts.extend([release(at(l.array)), release(at(l.values))]);
            blocks
        })
    };
    for flags in 0..=6 {
        let good = said(flags, 1, false);
        assert!(good.is_ok() || good.as_ref().is_err_and(|why| why == "no answer: by pairs"), "{flags}: {good:?}");
        for (times, late) in [(0, false), (2, false), (1, true)] {
            let bad = said(flags, times, late);
            assert!(bad.as_ref().is_err_and(|why| !why.starts_with("no answer")), "{flags}, {times}, {late}: {bad:?}");
        }
    }
}

/// An array of nodes that two names lead to stays one value however many flags
/// there are between. On one way of many, the text of an element is let go of
/// by one name, and by the other too, or read by it, or by a local that borrowed
/// it there; then a new one is put in its place. Each is refused. The names are
/// two values, or a value and a local that has a count of the array, or a value
/// and a loan by that local: on every way, or on one of two that join.
#[test]
fn what_two_names_lead_to_is_one_value_among_many_states() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Second {
        Value,
        Local,
        Loan,
    }
    let called = |to: Place| set(to, Rvalue::Call(Callee::Fn(FnId(9)), vec![]));
    let said = |second: Second, merged: bool, fault: usize, flags: u32, when: bool| {
        let given = Given { takes: [false, false, false, true], flags: flags + 1, ..Given::default() };
        said_with(given, |l| {
            let (rare, rest) = (l.flags[0], Names { flags: l.flags[1..].to_vec(), ..l.clone() });
            let element = |node: Place| node.field(1).in_bounds(l.i);
            let (inner, other) = (element(at(l.node)), at(l.others).in_bounds(l.i));
            let own = at(l.parts).in_bounds(l.i);
            let x = element(inner.clone()).field(0);
            let (named, apart, y) = if second == Second::Value {
                let mut named = vec![copy(at(l.piece), inner), retain(at(l.piece)), copy(at(l.copied), other.clone())];
                named.extend([copy(other.clone(), at(l.piece)), release(at(l.copied))]);
                (named, vec![], element(other).field(0))
            } else {
                // Lent before it has two names, as what is lent is made unique.
                let (mut named, mut apart) = (vec![], vec![called(at(l.parts))]);
                let mut y = own.clone();
                if second == Second::Loan {
                    named.push(Statement::Lend(l.copied, element(inner.clone())));
                    apart.push(Statement::Lend(l.copied, own));
                    y = at(l.copied);
                }
                named.extend([copy(at(l.parts), inner.field(1)), retain(at(l.parts))]);
                (named, apart, y.field(0))
            };
            let first = vec![called(at(l.others)), unknown(l, l.b)];
            let mut blocks = vec![
                block(first, branch(l.b, 1, 2)),
                block(named.clone(), go(3)),
                block(if merged { apart } else { named }, go(3)),
                block(vec![unknown(l, l.b)], branch(l.b, 4, 5)),
                block(vec![truth(rare, true)], go(6)),
                block(vec![truth(rare, false)], go(6)),
            ];
            let bad = match fault {
                0 => vec![],
                1 => vec![release(x.clone()), release(y.clone()), called(x), called(y)],
                2 => vec![release(x.clone()), read(l, y), called(x)],
                _ => vec![copy(at(l.text), y), release(x.clone()), read(l, at(l.text)), called(x)],
            };
            among_flags(&rest, &mut blocks, |at_| {
                let ways = if when { (at_ + 1, at_ + 2) } else { (at_ + 2, at_ + 1) };
                vec![block(vec![], branch(rare, ways.0, ways.1)), block(bad, go(at_ + 2)), block(vec![], go(at_ + 3))]
            });
            let last = if second == Second::Value { vec![] } else { vec![release(at(l.parts))] };
            blocks.last_mut().unwrap().stmts.extend([last, vec![release(at(l.others)), release(at(l.node))]].concat());
            blocks
        })
    };
    for (second, merged) in
        [Second::Value, Second::Local, Second::Loan].into_iter().flat_map(|second| [(second, false), (second, true)])
    {
        for (flags, when) in (0..=7).flat_map(|flags| [(flags, true), (flags, false)]) {
            let good = said(second, merged, 0, flags, when);
            let told = good.as_ref().is_err_and(|why| why == "no answer: by pairs");
            assert!(good.is_ok() || told, "{second:?}, {merged}, {flags}, {when}: {good:?}");
            for fault in 1..=3 {
                let bad = said(second, merged, fault, flags, when);
                let refused = bad.as_ref().is_err_and(|why| !why.starts_with("no answer"));
                assert!(refused, "{second:?}, {merged}, fault {fault}, {flags}, {when}: {bad:?}");
            }
        }
    }
}

/// A loop that makes a chain, a link more at each turn, comes back to no state
/// that it had, as each text is in the array and in its link: the walk ends at
/// `VALUES` and that is told, also in a live build.
#[test]
fn a_chain_made_in_a_loop_is_told_to_have_no_answer() {
    let source = include_str!("tests/programs/chain_in_a_loop.to");
    for live in [false, true] {
        let (bodies, types) = lowered_as("chain_in_a_loop", source, live);
        let signatures = signatures(&bodies);
        let body = bodies.iter().find(|body| body.name.ends_with("built")).unwrap();
        assert!(matches!(check(body, &types, &signatures, WORK), Outcome::Cut(Why::Steps)), "live: {live}");
    }
}

/// An array of constants is the program's data until it is written, which
/// makes a counted copy of it: that one is let go of once.
#[test]
fn an_array_of_constants_is_counted_once_it_is_written() {
    let text = |text: &str| Operand::Const(Const::Str(text.to_string()));
    let element = |l: &Names| at(l.array).in_bounds(l.i);
    let written = |l: &Names, last: Vec<Statement>| {
        let mut all = vec![
            set(at(l.array), Rvalue::Array(vec![text("a"), text("b")], vec![false, false])),
            set(at(l.text), Rvalue::Call(Callee::Fn(FnId(9)), vec![])),
        ];
        all.extend(put(element(l), l.text, l.was));
        all.extend(last);
        vec![block(all, end())]
    };
    right(NONE, |l| written(l, vec![release(at(l.array))]));
    refused(NONE, "still holding", |l| written(l, vec![]));
    refused(NONE, "lets go twice", |l| written(l, vec![release(at(l.array)), release(at(l.array))]));
    refused(NONE, "let go of", |l| written(l, vec![release(at(l.array)), read(l, element(l))]));
    // One that nothing writes is let go of as often as one likes.
    let kept = |l: &Names| set(at(l.array), Rvalue::Array(vec![text("a")], vec![false]));
    right(NONE, |l| vec![block(vec![kept(l)], end())]);
}

/// The same of a function as it is lowered, whose releases are taken out or
/// made twice, also in a live build, which makes such an array each time.
#[test]
fn the_releases_of_an_array_of_constants_are_counted_in_a_program() {
    let source = include_str!("tests/programs/constants_written.to");
    for live in [false, true] {
        let (bodies, types) = lowered_as("constants_written", source, live);
        let signatures = signatures(&bodies);
        let body = bodies.iter().find(|body| body.name.ends_with("swapped")).unwrap();
        let names = body.names.iter().position(|name| name.as_deref() == Some("names")).unwrap() as u32;
        let said = |times: usize| {
            let mut body = body.clone();
            for block in &mut body.blocks {
                let each = block.stmts.drain(..).flat_map(|statement| {
                    let own = matches!(&statement, Statement::Release(place) if *place == at(Local(names)));
                    vec![statement; if own { times } else { 1 }]
                });
                block.stmts = each.collect();
            }
            match check(&body, &types, &signatures, WORK) {
                Outcome::Right => "right".to_string(),
                Outcome::Refused(why) => why,
                Outcome::Cut(why) => format!("no answer: {}", why.text()),
            }
        };
        assert_eq!(said(1), "right", "live: {live}");
        for times in [0, 2] {
            let why = said(times);
            assert!(why != "right" && !why.starts_with("no answer"), "live: {live}, let go of {times} times: {why}");
        }
    }
}

/// The count of what is in a value is that one's: the frame lets go of an
/// element once another is in its place, and not where it is, as the value may
/// have more holders, here or where nothing says so. A copy stored before it is
/// counted is counted before anything else goes on.
#[test]
fn an_element_is_let_go_of_where_it_is_no_more() {
    let called = |to: Local| set(at(to), Rvalue::Call(Callee::Fn(FnId(9)), vec![]));
    let body = |held: bool, middle: &dyn Fn(&Names, Place) -> Vec<Statement>, l: &Names| {
        let mut stmts = vec![called(l.other), called(l.text)];
        let second = [copy(at(l.array), at(l.values)), retain(at(l.array))];
        stmts.extend(second.into_iter().filter(|_| held));
        stmts.extend(middle(l, at(l.values).in_bounds(l.i)));
        stmts.extend([release(at(l.text)), release(at(l.values))]);
        stmts.extend(held.then(|| release(at(l.array))));
        vec![block(stmts, end())]
    };
    for held in [false, true] {
        let in_place = |l: &Names, element: Place| vec![release(element.clone()), copy(element, at(l.other))];
        refused(VALUES, "which it does not own", |l| body(held, &in_place, l));
        let after = |l: &Names, element: Place| put(element, l.other, l.was).to_vec();
        right(VALUES, |l| body(held, &after, l));
    }
    // An element of one array is put in another, and counted after.
    let stored = |between: bool| {
        move |l: &Names| {
            let [from, to] = [l.values, l.array].map(|array| at(array).in_bounds(l.i));
            let [was, goes_in, goes] = put(to.clone(), l.text, l.was);
            let last = if between { [goes, retain(to)] } else { [retain(to), goes] };
            let first = vec![called(l.array), copy(at(l.text), from), was, goes_in];
            vec![block([first, last.to_vec(), vec![release(at(l.array)), release(at(l.values))]].concat(), end())]
        }
    };
    right(VALUES, stored(false));
    refused(VALUES, "held once too often", stored(true));
}

/// What it does not see yet (docs/pending.md): an element that a write lets go
/// of, or that was given away, read by another index that may be the same.
/// Each is refused by the same index.
#[test]
fn two_indexes_that_may_be_the_same_are_taken_for_two() {
    let borrowed = |l: &Names, index: Local| {
        let element = || at(l.values).in_bounds(index);
        let stmts = vec![
            copy(at(l.text), at(l.values).in_bounds(l.i)),
            set(at(l.other), Rvalue::Call(Callee::Fn(FnId(9)), vec![])),
            copy(at(l.was), element()),
            copy(element(), at(l.other)),
            release(at(l.was)),
            read(l, at(l.text)),
            release(at(l.values)),
        ];
        vec![block(stmts, end())]
    };
    let given = |l: &Names, index: Local| {
        let stmts = vec![
            copy(at(l.text), at(l.values).in_bounds(l.i)),
            moved(at(l.values).in_bounds(l.i)),
            release(at(l.text)),
            read(l, at(l.values).in_bounds(index)),
        ];
        vec![block(stmts, Terminator::Panic { code: 1, message: None, span: Span::default() })]
    };
    refused(VALUES, "let go of", |l| borrowed(l, l.i));
    right(VALUES, |l| borrowed(l, l.j));
    refused(VALUES, "gave away", |l| given(l, l.i));
    right(VALUES, |l| given(l, l.j));
}

/// Nor this (docs/pending.md): what is lost at each turn is refused.
#[test]
fn a_value_lost_before_an_endless_loop_passes() {
    let made = |l: &Names| set(at(l.text), Rvalue::Call(Callee::Fn(FnId(9)), vec![]));
    let turns = |l: &Names| block(vec![read(l, at(l.values))], go(1));
    right(NONE, |l| vec![block(vec![made(l)], go(1)), turns(l)]);
    refused(NONE, "loses", |l| vec![block(vec![], go(1)), block(vec![made(l)], go(1))]);
}
