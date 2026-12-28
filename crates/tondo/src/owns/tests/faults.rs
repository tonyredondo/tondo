//! The faults of the compiler that the check was made for, each as the
//! lowering or a pass left it before its mend, and beside it what they leave
//! now. Each is named by the commit that mended it, whose case holds the
//! program.

use super::*;
use crate::hir::{NATIVES, StdFn};

/// `chain`, `node`: what the body owns of what it is called with.
const CHAIN: [bool; 4] = [false, false, true, false];
const NODE: [bool; 4] = [false, false, false, true];

fn runtime(names: &Names, call: StdFn) -> Statement {
    set(at(names.b), Rvalue::Call(Callee::Std(call), vec![]))
}
/// A value that a function of the program gives.
fn made_by_a_call(to: Local) -> Statement {
    set(at(to), Rvalue::Call(Callee::Fn(FnId(9)), vec![]))
}
fn array_of(to: Local, element: Place, counted: bool) -> Statement {
    set(at(to), Rvalue::Array(vec![Operand::Copy(element)], vec![counted]))
}
fn leaves(names: &Names, released: Vec<Statement>) -> BlockData {
    let resumed = [runtime(names, StdFn::UnwindHold), runtime(names, StdFn::UnwindResume)];
    block([released, resumed.to_vec()].concat(), end())
}
fn cancelled(names: &Names, released: Vec<Statement>) -> BlockData {
    block([released, vec![runtime(names, StdFn::CancelReturn)]].concat(), end())
}

/// b0101ea84: `[text(1), all[9]]` took the text in the statement that read
/// the index, and nobody had it when that panicked.
#[test]
fn an_array_made_half_way() {
    let body = |read_first: bool| {
        move |l: &Names| {
            let element = || at(l.values).index(l.i, Span::default());
            let array = |second: Place, counted: bool| {
                let parts = vec![Operand::local(l.text), Operand::Copy(second)];
                set(at(l.array), Rvalue::Array(parts, vec![false, counted]))
            };
            let mut blocks = vec![block(vec![made_by_a_call(l.text)], go(1))];
            match read_first {
                true => blocks.push(block(vec![copy(at(l.other), element())], go(2))),
                false => blocks.push(block(vec![array(element(), true)], go(2))),
            }
            blocks.push(block(vec![set(at(l.b), Rvalue::Unwinding(Hears::Own))], branch(l.b, 3, 4)));
            blocks.push(leaves(l, if read_first { vec![release(at(l.text))] } else { vec![] }));
            let mut last = vec![release(at(l.array))];
            if read_first {
                last.splice(0..0, [retain(at(l.other)), array(at(l.other), false)]);
            }
            blocks.push(block(last, end()));
            blocks
        }
    };
    refused(NONE, "returns still holding the `String`", body(false));
    right(NONE, body(true));
}

/// c8ae1ddae: a cancel that came as a `select` ended lost what it had taken.
#[test]
fn what_a_select_took_as_its_task_was_stopped() {
    let body = |let_go: bool| {
        move |l: &Names| {
            let taken = SelectCase {
                stays: false,
                op: Some(TaskOp::Receive),
                operands: vec![Operand::local(l.values)],
                out: l.maybe,
                retain: false,
            };
            let won = |case: i128| {
                let won = Operand::Const(Const::Int(case, Ty::INT));
                set(at(l.b), Rvalue::Binary(BinOp::Eq, Operand::local(l.n), won))
            };
            let mut blocks = vec![
                block(vec![set(at(l.n), Rvalue::Select(vec![taken], true, Span::default()))], go(1)),
                block(vec![set(at(l.b), Rvalue::Cancelled(crate::hir::Stops::AtEachCall))], branch(l.b, 2, 3)),
                block(vec![won(0)], branch(l.b, 5, 4)),
                block(vec![won(0)], branch(l.b, 6, 7)),
                cancelled(l, vec![]),
                cancelled(l, vec![release(at(l.maybe))]),
                block(vec![release(at(l.maybe))], end()),
                block(vec![], end()),
            ];
            if !let_go {
                blocks[2] = block(vec![], go(4));
            }
            blocks
        }
    };
    refused(NONE, "returns still holding the `String?`", body(false));
    right(NONE, body(true));
}

/// df34bea49: a call whose deadline passed gave a value all the same.
#[test]
fn what_a_call_gave_as_its_deadline_passed() {
    let waits = NATIVES.iter().position(|native| native.may_wait()).unwrap();
    let body = |let_go: bool| {
        move |l: &Names| {
            let released = if let_go { vec![release(at(l.array))] } else { vec![] };
            vec![
                block(vec![set(at(l.array), Rvalue::Call(Callee::Std(StdFn::Native(waits as u16)), vec![]))], go(1)),
                block(vec![set(at(l.b), Rvalue::Unwinding(Hears::All))], branch(l.b, 2, 3)),
                leaves(l, released),
                block(vec![release(at(l.array))], end()),
            ]
        }
    };
    refused(NONE, "returns still holding the `Array[String]`", body(false));
    right(NONE, body(true));
}

/// db8213263: `thread` read a payload under the name of what the variant was
/// made of, once the variant had been given away with it.
#[test]
fn a_payload_read_by_the_name_it_had_before() {
    let body = |late: bool| {
        move |l: &Names| {
            let read = [copy(at(l.other), at(l.text)), retain(at(l.other))].to_vec();
            let some = vec![made_by_a_call(l.text), set(at(l.maybe), Rvalue::Variant(1, vec![Operand::local(l.text)]))];
            let gone = vec![release(at(l.maybe))];
            let stmts = if late { [some, gone, read] } else { [some, read, gone] };
            vec![block([stmts.concat(), vec![release(at(l.other))]].concat(), end())]
        }
    };
    refused(NONE, "copies the `String` of b0[0] once let go of", body(true));
    right(NONE, body(false));
}

/// cecc7b95d: `moves` dropped the release of a value whose one counted part
/// moved out, and the part was in a box, which stayed.
#[test]
fn a_part_that_moved_out_of_its_box() {
    let body = |released: bool| {
        move |l: &Names| {
            let part = || at(l.chain).variant_field(1, 0);
            let holds = set(at(l.n), Rvalue::Discriminant(at(l.chain)));
            let is_some = Rvalue::Binary(BinOp::Eq, Operand::local(l.n), Operand::Const(Const::Int(1, Ty::INT)));
            let mut taken = vec![copy(at(l.link), part())];
            if released {
                taken.extend([moved(part()), release(at(l.chain))]);
            }
            taken.push(release(at(l.link)));
            vec![
                block(vec![holds, set(at(l.b), is_some)], branch(l.b, 1, 2)),
                block(taken, go(3)),
                block(vec![release(at(l.chain))], go(3)),
                block(vec![], end()),
            ]
        }
    };
    refused(CHAIN, "`Chain", body(false));
    right(CHAIN, body(true));
}

/// c7ead5aa8: a text popped from an array was returned, and the region it was
/// made in ended with the function.
#[test]
fn a_text_returned_from_a_region_that_ends() {
    let body = |l: &Names| {
        let popped = Rvalue::Mutate(Mutation::Pop, at(l.array), vec![], vec![], Span::default());
        let part = || at(l.maybe).variant_field(1, 0);
        let stmts = vec![
            set(at(l.text), Rvalue::Concat(vec![Piece::Value(Operand::local(l.i), Ty::INT)])),
            array_of(l.array, at(l.text), false),
            set(at(l.maybe), popped),
            set(at(l.n), Rvalue::Discriminant(at(l.maybe))),
            set(at(l.b), Rvalue::Binary(BinOp::Eq, Operand::local(l.n), Operand::Const(Const::Int(1, Ty::INT)))),
        ];
        let taken = vec![copy(at(l.other), part()), moved(part())];
        let last = vec![release(at(l.maybe)), release(at(l.array))];
        vec![
            block(stmts, branch(l.b, 1, 2)),
            block([taken, last.clone()].concat(), Terminator::Return(Operand::local(l.other))),
            block(last, Terminator::Return(Operand::Const(Const::Str(String::new())))),
        ]
    };
    told(said_with(Given { region: &[(0, 0), (0, 1)], ..Given::default() }, body), "whose region ends here");
    right(NONE, body);
}

/// 0970ed30a: `one.parts[0] = one` stored the value before it was counted,
/// and the write made the array its own under it.
#[test]
fn a_record_stored_inside_itself() {
    let body = |counted_before: bool| {
        move |l: &Names| {
            let element = || at(l.node).field(1).index(l.i, Span::default());
            let mut stmts = Vec::new();
            match counted_before {
                true => stmts.extend([
                    copy(at(l.copied), at(l.node)),
                    retain(at(l.copied)),
                    copy(at(l.piece), element()),
                    copy(element(), at(l.copied)),
                ]),
                false => stmts.extend([copy(at(l.piece), element()), copy(element(), at(l.node)), retain(element())]),
            }
            stmts.extend([release(at(l.piece)), release(at(l.node))]);
            vec![block(stmts, end())]
        }
    };
    refused(NODE, "let go of", body(false));
    right(NODE, body(true));

    // And one that another holds: its array has that holder still, and itself.
    let within = |counted: fn(&Names) -> [Option<Place>; 2]| {
        move |l: &Names| {
            let element = at(l.node).field(1).in_bounds(l.i).field(1).in_bounds(l.j);
            let [before, after] = counted(l).map(|place| place.map(retain));
            let mut stmts = vec![copy(at(l.copied), at(l.node).field(1).in_bounds(l.i))];
            stmts.extend(before);
            stmts.extend([copy(at(l.piece), element.clone()), copy(element, at(l.copied))]);
            stmts.extend(after);
            stmts.extend([release(at(l.piece)), release(at(l.node))]);
            vec![block(stmts, end())]
        }
    };
    right(NODE, within(|l| [Some(at(l.copied)), None]));
    refused(NODE, "held once too often", within(|_| [None, None]));
    refused(NODE, "let go of", within(|l| [None, Some(at(l.copied))]));
    refused(NODE, "let go of", within(|l| [None, Some(at(l.node).field(1).in_bounds(l.i))]));
    refused(NODE, "let go of", within(|l| [None, Some(at(l.node).field(1).in_bounds(l.i).field(1).in_bounds(l.j))]));
}

/// 6609da385: `borrowed` dropped a count that something between needed: the
/// holder let go of, the holder written, a parameter that takes what is
/// borrowed, and a value built of borrowed parts.
#[test]
fn a_count_dropped_where_something_between_needs_it() {
    let element = |l: &Names| copy(at(l.text), at(l.values).in_bounds(l.i));
    let counted = |l: &Names, counted: bool| if counted { vec![retain(at(l.text))] } else { vec![] };
    let let_go = |kept: bool| {
        move |l: &Names| {
            let last = vec![release(at(l.values)), read(l, at(l.text))];
            let after = if kept { vec![release(at(l.text))] } else { vec![] };
            vec![block([vec![element(l)], counted(l, kept), last, after].concat(), end())]
        }
    };
    refused(VALUES, "once let go of", let_go(false));
    right(VALUES, let_go(true));

    let written = |kept: bool| {
        move |l: &Names| {
            let place = || at(l.values).in_bounds(l.i);
            let [was, goes_in, goes] = put(place(), l.other, l.was);
            let new = vec![made_by_a_call(l.other), was, goes_in, goes, read(l, at(l.text)), release(at(l.values))];
            let after = if kept { vec![release(at(l.text))] } else { vec![] };
            vec![block([vec![element(l)], counted(l, kept), new, after].concat(), end())]
        }
    };
    refused(VALUES, "once let go of", written(false));
    right(VALUES, written(true));

    // `other` is what the function was called with, and is given an element.
    let put = |kept: bool| {
        move |l: &Names| {
            let first = vec![copy(at(l.text), at(l.p).field(1)), retain(at(l.text)), release(at(l.p).field(1))];
            let stored = vec![copy(at(l.p).field(1), at(l.values).in_bounds(l.i))];
            let count = if kept { vec![retain(at(l.p).field(1))] } else { vec![] };
            let last = vec![release(at(l.text)), release(at(l.p))];
            vec![block([first, stored, count, last].concat(), end())]
        }
    };
    refused(P, "does not own", put(false));
    right(P, put(true));

    let wrapped = |kept: bool| {
        move |l: &Names| {
            let parts = [0, 1, 2].map(|part| Operand::Copy(at(l.p).field(part)));
            let count = if kept { vec![retain(at(l.whole))] } else { vec![] };
            let built = vec![set(at(l.whole), Rvalue::Aggregate(parts.to_vec()))];
            let last = vec![read(l, at(l.whole).field(1)), release(at(l.whole))];
            vec![block([built, count, last].concat(), end())]
        }
    };
    refused(NONE, "does not own", wrapped(false));
    right(NONE, wrapped(true));
}

/// 5408213be: a guard gave a value away, and the arm after it gave it again.
#[test]
fn what_a_guard_gave_away_given_again() {
    let body = |again: bool| {
        move |l: &Names| {
            let guard = vec![copy(at(l.array), at(l.values)), Statement::Clear(l.values), release(at(l.array))];
            let last = if again { l.values } else { l.array };
            let kept = vec![made_by_a_call(l.array)];
            vec![
                block(guard, branch(l.flag, 1, 2)),
                block(kept.clone(), Terminator::Return(Operand::local(l.array))),
                block(if again { vec![] } else { kept }, Terminator::Return(Operand::local(last))),
            ]
        }
    };
    refused(VALUES, "returns what it gave away", body(true));
    right(VALUES, body(false));
}

/// 7674dbf8f: `size(own) + own.last` read the part after the call took all.
/// a57263b69: `results[take(job)] = job.id` read it for a store.
#[test]
fn a_part_read_after_the_whole_was_given() {
    let gives = |l: &Names| {
        let whole = Rvalue::Call(Callee::Fn(FnId(9)), vec![Operand::local(l.whole)]);
        vec![copy(at(l.whole), at(l.p)), Statement::Clear(l.p), set(at(l.n), whole), release(at(l.whole))]
    };
    let sum =
        |from: Place, l: &Names| set(at(l.j), Rvalue::Binary(BinOp::Add, Operand::Copy(from), Operand::local(l.n)));
    let number = |l: &Names| at(l.p).field(2);
    refused(P, "reads what it gave away", |l| {
        vec![block([gives(l), vec![sum(number(l), l), release(at(l.p))]].concat(), end())]
    });
    right(P, |l| {
        let first = vec![copy(at(l.i), number(l))];
        vec![block([first, gives(l), vec![sum(at(l.i), l), release(at(l.p))]].concat(), end())]
    });
    refused([true, false, false, true], "stores what it gave away", |l| {
        let element = || at(l.node).field(1).in_bounds(l.i).field(0);
        let stored = vec![copy(at(l.was), element()), copy(element(), at(l.p).field(1)), release(at(l.was))];
        let stored = [stored, vec![release(at(l.node)), release(at(l.p))]].concat();
        vec![block([gives(l), stored].concat(), end())]
    });
}

/// 6c56efa67: the block of a `recover` gave a value away before it panicked,
/// and the code after it used the value.
#[test]
fn a_value_used_after_a_recover_gave_it_away() {
    let body = |used: bool| {
        move |l: &Names| {
            let first = vec![
                runtime(l, StdFn::RecoverEnter),
                copy(at(l.array), at(l.values)),
                Statement::Clear(l.values),
                release(at(l.array)),
                call(l, at(l.text)),
            ];
            let last = if used { vec![read(l, at(l.values))] } else { vec![] };
            vec![
                block([vec![made_by_a_call(l.text)], first].concat(), go(1)),
                block(vec![set(at(l.b), Rvalue::Unwinding(Hears::All))], branch(l.b, 2, 3)),
                block(vec![runtime(l, StdFn::UnwindHold), runtime(l, StdFn::RecoverCatch)], go(4)),
                block(vec![runtime(l, StdFn::RecoverLeave)], go(4)),
                block([last, vec![release(at(l.text)), release(at(l.values))]].concat(), end()),
            ]
        }
    };
    refused(VALUES, "reads what it gave away", body(true));
    right(VALUES, body(false));
}

/// b7be7e7f8: what a pattern binds was moved out before its guard, and the
/// next arm moved it out again.
#[test]
fn an_element_two_arms_took() {
    let body = |before_the_guard: bool| {
        move |l: &Names| {
            let element = || at(l.values).in_bounds(l.i);
            let take = |to: Local| vec![copy(at(to), element()), moved(element())];
            let (first, taken) = match before_the_guard {
                true => (take(l.text), vec![]),
                false => (vec![copy(at(l.text), element())], vec![moved(element())]),
            };
            let one = [taken, vec![call(l, at(l.text)), release(at(l.text))]].concat();
            let two = [take(l.other), vec![call(l, at(l.other)), release(at(l.other))]].concat();
            vec![
                block(first, branch(l.flag, 1, 2)),
                block(one, go(3)),
                block(two, go(3)),
                block(vec![release(at(l.values))], end()),
            ]
        }
    };
    refused(VALUES, "gave away", body(true));
    right(VALUES, body(false));
}

/// cd95bf5df: a text stored in an array that a call had made in the region of
/// its caller, which lets go of nothing it holds.
#[test]
fn a_text_stored_in_what_a_call_left_in_a_region() {
    let body = |l: &Names| {
        let element = || at(l.array).in_bounds(l.i);
        let stmts = vec![
            made_by_a_call(l.array),
            copy(at(l.other), element()),
            copy(element(), at(l.values).in_bounds(l.i)),
            retain(element()),
            release(at(l.other)),
            read(l, element()),
            release(at(l.array)),
        ];
        vec![block(stmts, end())]
    };
    told(said_with(Given { called: &[(0, 0)], ..Given::default() }, body), "gives a count of");
    right(NONE, body);
}
