//! Where each value is after a statement: in a region, on the heap or in the
//! program's data. The check has been wrong here in both ways, and what mended
//! one brought the other: it refused programs made at random that were right,
//! and then let pass bodies that lose a value or let go of one twice. So both
//! are here, for each change of the check to run over: `right_…`, the shapes
//! of those programs, and `wrong_…`, those bodies. The programs themselves are
//! in `tests/cases/run/regions/stored_once_grown.to`. `passes_…` are wrong too
//! and not refused yet (docs/pending.md).
//!
//! In the names of the bodies `@R` is a statement given the function's region,
//! `v` an array of texts that the caller lends and `t` a text of its.

use super::*;

/// A value that a call makes.
fn made(place: Local) -> Statement {
    set(at(place), Rvalue::Call(Callee::Fn(FnId(9)), vec![]))
}

fn change(change: Mutation, of: Local, to: Local, given: Vec<Operand>) -> Statement {
    let counted = vec![false; given.len()];
    set(at(to), Rvalue::Mutate(change, at(of), given, counted, Span::default()))
}

fn change_at(change: Mutation, of: Place, to: Local) -> Statement {
    set(at(to), Rvalue::Mutate(change, of, vec![], vec![], Span::default()))
}

fn push(l: &Names, of: Local) -> Statement {
    change(Mutation::Push, of, l.n, vec![Operand::local(l.text)])
}

fn slice(l: &Names, of: Local, from: Local) -> Statement {
    set(at(l.n), Rvalue::AssignSlice(at(of), [None, None, None], Operand::local(from), Span::default()))
}

/// A new array, whose count is known to be one.
fn listed(l: &Names, place: Local) -> Statement {
    set(at(place), Rvalue::Array(vec![Operand::local(l.was)], vec![false]))
}

/// Another name of the array, which is counted.
fn name_more(l: &Names) -> [Statement; 2] {
    [copy(at(l.values), at(l.array)), retain(at(l.values))]
}

fn number(value: i128) -> Operand {
    Operand::Const(Const::Int(value, Ty::INT))
}

fn data(l: &Names) -> Statement {
    set(at(l.array), Rvalue::Array(vec![Operand::Const(Const::Str("a".into()))], vec![false]))
}

/// What the check says of the statements, the ones at `region` given it, in a
/// function that owns no parameter.
fn at_regions(region: &'static [(u32, u32)], stmts: impl Fn(&Names) -> Vec<Statement>) -> Result<(), String> {
    said_with(Given { region, ..Given::default() }, |l| vec![block(stmts(l), end())])
}

/// With `values` taken, to be another name of the array.
fn at_regions_of(region: &'static [(u32, u32)], stmts: impl Fn(&Names) -> Vec<Statement>) -> Result<(), String> {
    let given = Given { takes: [false, true, false, false], region, ..Given::default() };
    said_with(given, |l| vec![block(stmts(l), end())])
}

/// An empty array is the program's data until what goes in it makes it one of
/// the region that the change is given, and it is of it still once something is
/// taken out. It leaves with nobody to let go of it, and may not leave the
/// function; one that grows on the heap is the other way around.
#[test]
fn right_an_array_that_grows_in_a_region_is_of_it() {
    for taken_out in [false, true] {
        let body = |end: fn(&Names) -> (Vec<Statement>, Terminator)| {
            move |l: &Names| {
                let empty = set(at(l.array), Rvalue::ArrayOp(ArrayOp::New, vec![], Span::default()));
                let mut stmts = vec![made(l.text), empty, push(l, l.array)];
                if taken_out {
                    stmts.extend([change(Mutation::Pop, l.array, l.maybe, vec![]), release(at(l.maybe))]);
                }
                let (last, terminator) = end(l);
                stmts.extend(last);
                vec![block(stmts, terminator)]
            }
        };
        let kept = body(|_| (vec![], end()));
        let let_go = body(|l| (vec![release(at(l.array))], end()));
        let leaves = body(|l| (vec![], Terminator::Return(Operand::local(l.array))));
        let region = Given { region: &[(0, 0), (0, 2)], ..Given::default() };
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
fn right_what_is_taken_out_of_an_array_of_a_region_is_not_counted() {
    let body = |let_go: bool| {
        move |l: &Names| {
            let mut stmts = vec![listed(l, l.array), change(Mutation::Pop, l.array, l.maybe, vec![])];
            stmts.extend(let_go.then(|| release(at(l.maybe))));
            stmts.push(release(at(l.array)));
            stmts
        }
    };
    assert_eq!(at_regions(&[(0, 0)], body(false)), Ok(()));
    assert_eq!(at_regions(&[(0, 0)], body(true)), Ok(()));
    told(at_regions(&[], body(false)), "returns still holding");
    assert_eq!(at_regions(&[], body(true)), Ok(()));
}

/// The copy that a write makes of an array of a region is where the write is
/// given, and on the heap where it is given none: what is stored in it is lost
/// in a region, and only there.
#[test]
fn right_the_copy_of_an_array_of_a_region_is_where_its_write_is_given() {
    let body = |l: &Names| {
        let shared = vec![
            made(l.array),
            release(at(l.values)),
            copy(at(l.values), at(l.array)),
            retain(at(l.values)),
            copy(at(l.text), at(l.p).field(1)),
            retain(at(l.text)),
        ];
        let stored = put(at(l.values).in_bounds(l.i), l.text, l.was).to_vec();
        let last = vec![release(at(l.values)), release(at(l.array))];
        [shared, stored, last].concat()
    };
    assert_eq!(at_regions_of(&[(0, 0)], body), Ok(()));
    told(at_regions_of(&[(0, 0), (0, 7)], body), "still holding");
    assert_eq!(at_regions_of(&[], body), Ok(()));
}

/// A collection that is emptied is so in place, or becomes the program's empty
/// one when something else has it: neither is the frame's to let go of where it
/// was a region's. What goes in it next is where that change puts it.
#[test]
fn right_a_collection_of_a_region_that_is_emptied_is_not_copied() {
    for emptied in [Mutation::Clear, Mutation::Empty] {
        let body = |shared: bool, pushed: bool, let_go: bool| {
            move |l: &Names| {
                let nothing = || unknown(l, l.b);
                let mut stmts = vec![listed(l, l.array), release(at(l.values))];
                stmts.extend(if shared { name_more(l) } else { [nothing(), nothing()] });
                stmts.push(change(emptied, l.array, l.n, vec![]));
                stmts.extend(if pushed { [made(l.text), push(l, l.array)] } else { [nothing(), nothing()] });
                stmts.extend(let_go.then(|| release(at(l.array))));
                stmts
            }
        };
        let grown: &[_] = &[(0, 0), (0, 5), (0, 6)];
        for (shared, let_go) in [(false, false), (false, true), (true, false), (true, true)] {
            let said = at_regions_of(&[(0, 0)], body(shared, false, let_go));
            assert_eq!(said, Ok(()), "{emptied:?} {shared} {let_go}");
            assert_eq!(at_regions_of(grown, body(shared, true, let_go)), Ok(()), "{emptied:?} {shared} {let_go}");
        }
        // The empty one of the program that grows on the heap is of the heap,
        // and one emptied in place, with room, is of the region still.
        told(at_regions_of(&[(0, 0)], body(true, true, false)), "still holding");
        assert_eq!(at_regions_of(&[(0, 0)], body(true, true, true)), Ok(()));
        for let_go in [false, true] {
            told(at_regions_of(&[(0, 0)], body(false, true, let_go)), "gives a count of");
        }
        told(at_regions_of(&[], body(false, false, false)), "still holding");
        assert_eq!(at_regions_of(&[], body(false, false, true)), Ok(()));
    }
    // `x = []` after `x` was given away.
    let given_away = |l: &Names| {
        let emptied = change(Mutation::Empty, l.array, l.n, vec![]);
        vec![listed(l, l.array), Statement::Moved(at(l.array)), emptied, made(l.text), push(l, l.array)]
    };
    assert_eq!(at_regions(&[(0, 0), (0, 3), (0, 4)], given_away), Ok(()));
    told(at_regions(&[(0, 0)], given_away), "still holding");
}

/// One whose slice is written, as `sort()` does, is where it was, and its copy,
/// when something else has it, where the statement is given.
#[test]
fn right_an_array_of_a_region_whose_slice_is_written_is_of_it() {
    let body = |shared: bool, let_go: bool| {
        move |l: &Names| {
            let mut stmts = vec![listed(l, l.array), release(at(l.values))];
            stmts.extend(if shared { name_more(l) } else { [unknown(l, l.b), unknown(l, l.b)] });
            stmts.push(slice(l, l.array, l.array));
            stmts.extend(let_go.then(|| release(at(l.array))));
            stmts
        }
    };
    for let_go in [false, true] {
        assert_eq!(at_regions_of(&[(0, 0)], body(false, let_go)), Ok(()));
        assert_eq!(at_regions_of(&[(0, 0), (0, 4)], body(true, let_go)), Ok(()));
    }
    told(at_regions_of(&[(0, 0)], body(true, false)), "still holding");
    assert_eq!(at_regions_of(&[(0, 0)], body(true, true)), Ok(()));
    told(at_regions_of(&[], body(false, false)), "still holding");
    assert_eq!(at_regions_of(&[], body(false, true)), Ok(()));
}

/// What the program's data holds is of the data: a write into an array of it
/// copies the array, and lets go of nothing that was there.
#[test]
fn right_what_an_array_of_the_data_holds_is_of_the_data() {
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
            stmts
        }
    };
    assert_eq!(at_regions(&[(0, 3)], body(false)), Ok(()));
    assert_eq!(at_regions(&[], body(true)), Ok(()));
    told(at_regions(&[], body(false)), "held once too often");
}

/// The region that a call is given is for what it returns: the copy of a shared
/// array of a region, made to lend an element of it to the call, is of the heap.
#[test]
fn right_the_region_of_a_call_is_not_for_what_it_is_lent() {
    let body = |let_go: bool| {
        move |l: &Names| {
            let mut operands = vec![number(0); 9];
            operands[3] = Operand::Copy(at(l.others).in_bounds(l.i));
            let mut stmts = vec![
                made(l.others),
                copy(at(l.parts), at(l.others)),
                retain(at(l.parts)),
                set(at(l.n), Rvalue::Call(Callee::Fn(FnId(0)), operands)),
            ];
            stmts.extend(let_go.then(|| release(at(l.others))));
            vec![block(stmts, end())]
        }
    };
    let given = Given { lent: true, region: &[(0, 0)], called: &[(0, 3)], ..Given::default() };
    assert_eq!(said_with(given, body(true)), Ok(()));
    told(said_with(given, body(false)), "still holding");
}

/// The region that a caller gives lets go of nothing either: what is read of an
/// array made in it is of it, and may be put in another of the same with no
/// count, and leave with it.
#[test]
fn right_what_the_region_of_a_caller_holds_is_not_counted() {
    let body = |l: &Names| {
        let empty = set(at(l.array), Rvalue::ArrayOp(ArrayOp::New, vec![], Span::default()));
        let read = copy(at(l.text), at(l.values).in_bounds(l.i));
        let stmts = vec![release(at(l.values)), made(l.values), empty, read, push(l, l.array)];
        vec![block(stmts, Terminator::Return(Operand::local(l.array)))]
    };
    let given = Given { takes: [false, true, false, false], ..Given::default() };
    assert_eq!(said_with(Given { by_caller: &[(0, 1), (0, 4)], ..given }, body), Ok(()));
    told(said_with(Given { by_caller: &[(0, 4)], ..given }, body), "gives");
}

/// An array of a region that grows with no region given goes on the heap, and
/// stays where there was room: it is let go of once, and may not leave. The
/// compiler writes it so where another change keeps the array out of a region.
#[test]
fn wrong_an_array_of_a_region_that_grows_on_the_heap() {
    let both: &[_] = &[(0, 0), (0, 1)];
    let grown: [fn(&Names) -> Statement; 3] = [
        |l| push(l, l.array),
        |l| change(Mutation::InsertAt, l.array, l.n, vec![number(0), Operand::local(l.text)]),
        |l| change(Mutation::Reserve, l.array, l.n, vec![number(40)]),
    ];
    for grown in grown {
        let released = |times: usize| {
            move |l: &Names| {
                let mut stmts = vec![listed(l, l.array), made(l.text), grown(l)];
                stmts.resize(3 + times, release(at(l.array)));
                stmts
            }
        };
        told(at_regions(both, released(0)), "still holding");
        assert_eq!(at_regions(both, released(1)), Ok(()));
        told(at_regions(both, released(2)), "lets go twice");
        let returned = |l: &Names| {
            vec![block(vec![listed(l, l.array), made(l.text), grown(l)], Terminator::Return(Operand::local(l.array)))]
        };
        told(said_with(Given { region: both, ..Given::default() }, returned), "whose region ends here");
        // Given one it is right with no release.
        assert_eq!(at_regions(&[(0, 0), (0, 1), (0, 2)], released(0)), Ok(()));
    }
    // What the frame put there with no count of its own the heap lets go of.
    let stored = |l: &Names| {
        let first = vec![listed(l, l.array), copy(at(l.text), at(l.p).field(1))];
        let last = vec![change(Mutation::Reserve, l.array, l.n, vec![number(40)]), release(at(l.array))];
        [first, put(at(l.array).in_bounds(l.i), l.text, l.was).to_vec(), last].concat()
    };
    told(at_regions(&[(0, 0)], stored), "what the frame holds");
}

/// The copy that a write makes in a region of a shared array of the heap counts
/// each element, and the region lets go of none.
#[test]
fn wrong_a_copy_in_a_region_of_what_the_heap_counts() {
    let why = "for a copy in a region";
    for releases in 0..3 {
        let popped = |l: &Names| {
            let mut stmts = vec![retain(at(l.values)), change(Mutation::Pop, l.values, l.maybe, vec![])];
            stmts.resize(2 + releases, release(at(l.maybe)));
            stmts
        };
        told(at_regions(&[(0, 1)], popped), why);
    }
    let shared = |l: &Names| vec![retain(at(l.values)), made(l.text)];
    told(at_regions(&[(0, 1), (0, 2)], |l| [shared(l), vec![push(l, l.values)]].concat()), why);
    let stored = |l: &Names| [shared(l), put(at(l.values).in_bounds(l.i), l.text, l.was).to_vec()].concat();
    told(at_regions(&[(0, 1), (0, 3)], stored), why);
    told(at_regions(&[(0, 1)], |l| vec![retain(at(l.values)), slice(l, l.values, l.values)]), why);
}

/// What is given to an array of a region with a count is lost, and what comes out
/// of one again is let go of by who still has it.
#[test]
fn wrong_a_count_given_to_an_array_of_a_region() {
    let given = |l: &Names| set(at(l.array), Rvalue::Array(vec![Operand::Copy(at(l.p).field(1))], vec![true]));
    for releases in 0..3 {
        let popped = |l: &Names| {
            let mut stmts = vec![given(l), change(Mutation::Pop, l.array, l.maybe, vec![])];
            stmts.resize(2 + releases, release(at(l.maybe)));
            stmts
        };
        told(at_regions(&[(0, 0)], popped), "gives a count of");
    }
    told(
        at_regions(&[(0, 0), (0, 2)], |l| vec![listed(l, l.array), made(l.text), push(l, l.array)]),
        "gives a count of",
    );
    // Stored with no count, the frame's own, it comes out as nobody's.
    let stored = |l: &Names| {
        let first = vec![listed(l, l.array), copy(at(l.text), at(l.p).field(1))];
        let popped = vec![change(Mutation::Pop, l.array, l.maybe, vec![]), release(at(l.maybe))];
        [first, put(at(l.array).in_bounds(l.i), l.text, l.was).to_vec(), popped].concat()
    };
    told(at_regions(&[(0, 0)], stored), "what the frame holds");
}

/// A slice that is written counts each element of what it is given, which a
/// region that has the array lets go of no more; what the array itself holds is
/// let go of as it is counted.
#[test]
fn wrong_a_slice_of_what_is_counted_written_in_a_region() {
    let why = "lets go of nothing";
    let written = |l: &Names| vec![listed(l, l.array), slice(l, l.array, l.values)];
    told(at_regions(&[(0, 0)], written), why);
    told(at_regions(&[(0, 0), (0, 1)], written), why);
    told(at_regions(&[(0, 1)], |l| vec![data(l), slice(l, l.array, l.values)]), why);
    assert_eq!(at_regions(&[(0, 0)], |l| vec![listed(l, l.array), slice(l, l.array, l.array)]), Ok(()));
    let on_the_heap = |l: &Names| [written(l), vec![release(at(l.array))]].concat();
    assert_eq!(at_regions(&[], on_the_heap), Ok(()));
}

/// The runtime copies by the count and not by how many name the array: one that
/// is counted twice under one name is copied on the heap, and one that two name
/// and that is counted once is changed where it is.
#[test]
fn wrong_a_copy_where_the_names_say_there_is_none() {
    let counted = |changed: fn(&Names) -> Vec<Statement>, let_go: bool| {
        at_regions(&[(0, 0)], move |l| {
            let first = vec![listed(l, l.array), retain(at(l.array))];
            [first, changed(l), if let_go { vec![release(at(l.array))] } else { vec![] }].concat()
        })
    };
    let changes: [fn(&Names) -> Vec<Statement>; 3] = [
        |l| vec![change(Mutation::Pop, l.array, l.maybe, vec![]), release(at(l.maybe))],
        |l| vec![slice(l, l.array, l.array)],
        |l| vec![change(Mutation::Reserve, l.array, l.n, vec![number(40)])],
    ];
    for changed in changes {
        told(counted(changed, false), "still holding");
        assert_eq!(counted(changed, true), Ok(()));
    }
    let nested = |l: &Names| change_at(Mutation::Clear, at(l.others).in_bounds(l.i).field(1), l.n);
    let of_a_shared = |l: &Names| vec![made(l.others), retain(at(l.others)), nested(l)];
    told(at_regions(&[(0, 0)], of_a_shared), "still holding");
    assert_eq!(at_regions(&[(0, 0)], |l| [of_a_shared(l), vec![release(at(l.others))]].concat()), Ok(()));
    let named = |l: &Names| {
        let stmts = vec![made(l.others), copy(at(l.parts), at(l.others)), nested(l)];
        vec![block(stmts, Terminator::Return(Operand::local(l.others)))]
    };
    told(said_with(Given { region: &[(0, 0)], ..Given::default() }, named), "whose region ends here");
}

/// A change that takes something out of an empty array copies nothing: what is
/// written in the array next is what copies it, where that one is given.
#[test]
fn wrong_a_copy_after_a_change_that_did_nothing() {
    let body = |let_go: bool| {
        move |l: &Names| {
            let empty = set(at(l.array), Rvalue::ArrayOp(ArrayOp::New, vec![], Span::default()));
            let popped = change(Mutation::Pop, l.array, l.maybe, vec![]);
            let mut stmts = vec![empty, popped, slice(l, l.array, l.array)];
            stmts.extend(let_go.then(|| release(at(l.array))));
            stmts
        }
    };
    told(at_regions(&[(0, 1)], body(false)), "still holding");
    assert_eq!(at_regions(&[(0, 1)], body(true)), Ok(()));
    assert_eq!(at_regions(&[(0, 1), (0, 2)], body(false)), Ok(()));
}

/// The count of an array is known to be one only until something may have taken
/// another: a slice that is written counts each element of its source.
#[test]
fn wrong_a_copy_of_an_element_that_a_slice_counted() {
    let element = |l: &Names| at(l.others).in_bounds(l.i).field(1);
    let body = |sliced: bool| {
        move |l: &Names| {
            let pushed = vec![Operand::local(l.piece)];
            let push = Rvalue::Mutate(Mutation::Push, element(l), pushed, vec![false], Span::default());
            let itself = Operand::Copy(element(l));
            vec![
                made(l.others),
                made(l.piece),
                set(at(l.n), push),
                made(l.parts),
                if sliced { slice(l, l.parts, l.others) } else { unknown(l, l.b) },
                set(at(l.n), Rvalue::AssignSlice(element(l), [None, None, None], itself, Span::default())),
                release(at(l.parts)),
            ]
        }
    };
    let region: &[_] = &[(0, 0), (0, 1), (0, 2)];
    told(at_regions(region, body(true)), "in what lets go of nothing");
    assert_eq!(at_regions(region, body(false)), Ok(()));
}

/// Nor is it known of what a call gives, which may be an array of the program's
/// data though the call is given a region: a change with none may copy it.
#[test]
fn wrong_a_copy_of_what_a_call_gave() {
    let body = |new: fn(&Names) -> Statement, let_go: bool| {
        move |l: &Names| {
            let mut stmts = vec![new(l), change(Mutation::Pop, l.array, l.maybe, vec![])];
            stmts.extend(let_go.then(|| release(at(l.array))));
            stmts
        }
    };
    let called: fn(&Names) -> Statement = |l| made(l.array);
    told(at_regions(&[(0, 0)], body(called, false)), "still holding");
    assert_eq!(at_regions(&[(0, 0)], body(called, true)), Ok(()));
    assert_eq!(at_regions(&[(0, 0), (0, 1)], body(called, false)), Ok(()));
    assert_eq!(at_regions(&[(0, 0)], body(|l| listed(l, l.array), false)), Ok(()));
}

/// An element of an array of a region that the frame has a count of too is
/// counted twice, so its change is a copy of the heap, which may be given what
/// has a count. It is so after a third count comes and goes, and no more once
/// the frame's own has gone, or the array that had the other lets go of it.
#[test]
fn right_an_element_counted_twice_is_copied_on_the_heap() {
    let body = |between: fn(&Names) -> Statement, counts: usize| {
        move |l: &Names| {
            let mut stmts = vec![made(l.others), copy(at(l.parts), at(l.others).in_bounds(l.i).field(1))];
            stmts.resize(2 + counts, retain(at(l.parts)));
            let pushed = vec![Operand::local(l.piece)];
            let grown = change(Mutation::Push, l.parts, l.n, pushed);
            stmts.extend([between(l), made(l.piece), grown, release(at(l.parts))]);
            stmts
        }
    };
    let nothing: fn(&Names) -> Statement = |l| unknown(l, l.b);
    let one_gone: fn(&Names) -> Statement = |l| release(at(l.parts));
    let emptied: fn(&Names) -> Statement = |l| change(Mutation::Clear, l.others, l.n, vec![]);
    assert_eq!(at_regions(&[(0, 0)], body(nothing, 1)), Ok(()));
    assert_eq!(at_regions(&[(0, 0)], body(one_gone, 2)), Ok(()));
    for (between, counts) in [(nothing, 0), (one_gone, 1), (emptied, 1)] {
        told(at_regions(&[(0, 0)], body(between, counts)), "gives a count of");
    }
}

/// Under two names of one that may be shared, what is written by one is there by
/// the other if it was not.
#[test]
fn wrong_what_the_frame_holds_let_go_of_by_another_name() {
    let body = |stored: bool| {
        move |l: &Names| {
            let named = vec![made(l.array), release(at(l.values)), copy(at(l.values), at(l.array))];
            let text = vec![copy(at(l.text), at(l.p).field(1)), unknown(l, l.b)];
            let store = if stored { copy(at(l.values).in_bounds(l.i), at(l.text)) } else { unknown(l, l.b) };
            [named, text, vec![store, change(Mutation::Clear, l.array, l.n, vec![])]].concat()
        }
    };
    told(at_regions_of(&[(0, 0), (0, 5)], body(true)), "what the frame holds");
    assert_eq!(at_regions_of(&[(0, 0), (0, 5)], body(false)), Ok(()));
}

/// After a change of one that may be shared, or that grows, its names may be of
/// two arrays: a count taken by one says nothing of what a change by the other
/// finds.
#[test]
fn wrong_a_count_of_one_name_believed_of_another() {
    let grown: fn(&Names) -> Statement = |l| change(Mutation::Reserve, l.array, l.n, vec![number(9)]);
    let popped: fn(&Names) -> Statement = |l| change(Mutation::Pop, l.array, l.maybe, vec![]);
    let cleared: fn(&Names) -> Statement = |l| change(Mutation::Clear, l.array, l.n, vec![]);
    // What a call gives, whose count is not known, and a literal, whose is one.
    let called: fn(&Names) -> Statement = |l| made(l.array);
    let literal: fn(&Names) -> Statement = |l| listed(l, l.array);
    let emptied = |new: fn(&Names) -> Statement, changed: fn(&Names) -> Statement| {
        move |l: &Names| {
            let named = vec![new(l), release(at(l.values)), copy(at(l.values), at(l.array)), changed(l)];
            let text = vec![copy(at(l.text), at(l.p).field(1)), copy(at(l.values).in_bounds(l.i), at(l.text))];
            [named, text, vec![retain(at(l.array)), change(Mutation::Clear, l.values, l.n, vec![])]].concat()
        }
    };
    let pushed = |new: fn(&Names) -> Statement, changed: fn(&Names) -> Statement| {
        move |l: &Names| {
            let named = vec![new(l), release(at(l.values)), copy(at(l.values), at(l.array)), changed(l)];
            let last = vec![retain(at(l.array)), made(l.text), push(l, l.values), release(at(l.values))];
            [named, last].concat()
        }
    };
    let (emptied_at, pushed_at): (&[_], &[_]) = (&[(0, 0), (0, 3), (0, 5)], &[(0, 0), (0, 3)]);
    for (changed, grows) in [(grown, true), (popped, false), (cleared, false)] {
        for (new, one) in [(called, false), (literal, true)] {
            let said =
                (at_regions_of(emptied_at, emptied(new, changed)), at_regions_of(pushed_at, pushed(new, changed)));
            if grows || !one {
                told(said.0, "in one of two of");
                told(said.1, "gives a count of");
            } else {
                assert_eq!(said, (Ok(()), Ok(())));
            }
        }
    }
}

/// What the frame stored in an array of a region is its own still, and a change
/// that empties the array, or writes all of it, lets go of it there: so it does
/// after another change, when which elements it has is not known any more.
#[test]
fn wrong_what_the_frame_holds_let_go_of_in_a_region() {
    let last: [fn(&Names) -> Vec<Statement>; 5] = [
        |l| vec![change(Mutation::Clear, l.array, l.n, vec![])],
        |l| vec![change(Mutation::Empty, l.array, l.n, vec![])],
        |l| vec![set(at(l.values), Rvalue::Array(vec![], vec![])), slice(l, l.array, l.values)],
        |l| vec![change(Mutation::Pop, l.array, l.maybe, vec![])],
        |l| vec![change(Mutation::RemoveAt, l.array, l.maybe, vec![number(0)])],
    ];
    let between: [fn(&Names) -> Statement; 3] = [
        |l| unknown(l, l.b),
        |l| slice(l, l.array, l.array),
        |l| change(Mutation::Reserve, l.array, l.n, vec![number(9)]),
    ];
    for last in last {
        for between in between {
            let body = |stored: bool| {
                move |l: &Names| {
                    let mut stmts = vec![listed(l, l.array), release(at(l.values)), copy(at(l.text), at(l.p).field(1))];
                    if stored {
                        stmts.extend(put(at(l.array).in_bounds(l.i), l.text, l.was));
                    } else {
                        stmts.extend([unknown(l, l.b), unknown(l, l.b), unknown(l, l.b)]);
                    }
                    stmts.push(between(l));
                    [stmts, last(l)].concat()
                }
            };
            told(at_regions_of(&[(0, 0), (0, 6)], body(true)), "what the frame holds");
            assert_eq!(at_regions_of(&[(0, 0), (0, 6)], body(false)), Ok(()));
        }
    }
}

/// An array put in another is there still after a change of that one, and has
/// what was stored in it by its own name.
#[test]
fn wrong_what_the_frame_holds_let_go_of_through_the_holder() {
    let inner = |l: &Names| at(l.others).in_bounds(l.i).field(1);
    let changes: [fn(&Names) -> Statement; 3] = [
        |l| change(Mutation::Pop, l.others, l.maybe, vec![]),
        |l| slice(l, l.others, l.others),
        |l| change(Mutation::Reserve, l.others, l.n, vec![number(9)]),
    ];
    for changed in changes {
        let body = |stored: bool| {
            move |l: &Names| {
                let text = copy(at(l.text), at(l.p).field(1));
                let store = copy(at(l.parts).in_bounds(l.j).field(0), at(l.text));
                vec![
                    set(at(l.others), Rvalue::Array(vec![Operand::local(l.piece)], vec![false])),
                    made(l.parts),
                    copy(inner(l), at(l.parts)),
                    changed(l),
                    text,
                    if stored { store } else { unknown(l, l.b) },
                    change_at(Mutation::Clear, inner(l), l.n),
                ]
            }
        };
        let region: &[_] = &[(0, 0), (0, 1), (0, 3), (0, 5)];
        told(at_regions(region, body(true)), "what the frame holds");
        assert_eq!(at_regions(region, body(false)), Ok(()));
    }
}

/// An array of a region from which something was taken has room, and what grows
/// with no region given stays in it: a count that it is given there is lost.
#[test]
fn wrong_a_count_given_to_an_array_of_a_region_with_room() {
    let body = |l: &Names| {
        vec![
            listed(l, l.array),
            change(Mutation::Pop, l.array, l.maybe, vec![]),
            made(l.text),
            push(l, l.array),
            release(at(l.array)),
        ]
    };
    told(at_regions(&[(0, 0)], body), "gives a count of");
    assert_eq!(at_regions(&[(0, 0), (0, 2)], body), Ok(()));
}

/// The copy on the heap of what an array of a region holds is nobody's to let
/// go of, whether the program's data had it or something else does too.
#[test]
fn wrong_a_copy_on_the_heap_in_an_array_of_a_region() {
    let inner = |l: &Names| at(l.others).in_bounds(l.i).field(1);
    let body = |retained: bool, changed: Mutation| {
        move |l: &Names| {
            let empty = set(at(l.parts), Rvalue::Array(vec![], vec![]));
            let mut stmts = vec![
                set(at(l.others), Rvalue::Array(vec![Operand::local(l.piece)], vec![false])),
                empty,
                copy(inner(l), at(l.parts)),
            ];
            stmts.push(if retained { retain(inner(l)) } else { unknown(l, l.b) });
            let given = if changed == Mutation::Reserve { vec![number(9)] } else { vec![] };
            stmts.push(set(at(l.n), Rvalue::Mutate(changed, inner(l), given, vec![], Span::default())));
            stmts
        }
    };
    for retained in [false, true] {
        told(at_regions(&[(0, 0)], body(retained, Mutation::Reserve)), "in what lets go of nothing");
        assert_eq!(at_regions(&[(0, 0), (0, 4)], body(retained, Mutation::Reserve)), Ok(()));
        assert_eq!(at_regions(&[(0, 0)], body(retained, Mutation::Clear)), Ok(()));
    }
}

/// What is read out of an array of a region, or taken out of it, and leaves.
#[test]
fn passes_what_comes_out_of_an_array_of_a_region_and_leaves() {
    let given = Given { region: &[(0, 0)], ..Given::default() };
    let read = |l: &Names| {
        let stmts = vec![listed(l, l.array), copy(at(l.text), at(l.array).in_bounds(l.i))];
        vec![block(stmts, Terminator::Return(Operand::local(l.text)))]
    };
    let popped = |l: &Names| {
        let stmts = vec![listed(l, l.array), change(Mutation::Pop, l.array, l.maybe, vec![])];
        vec![block(stmts, Terminator::Return(Operand::local(l.maybe)))]
    };
    assert_eq!(said_with(given, read), Ok(()));
    assert_eq!(said_with(given, popped), Ok(()));
}

/// An array of the heap that its change moves into a region: a copy, if it was
/// shared, that then leaves, and what it held with a count.
#[test]
fn passes_an_array_of_the_heap_that_goes_in_a_region() {
    let copied = |l: &Names| {
        let popped = change(Mutation::Pop, l.values, l.maybe, vec![]);
        vec![block(vec![popped, release(at(l.maybe))], Terminator::Return(Operand::local(l.values)))]
    };
    let taken = Given { takes: [false, true, false, false], region: &[(0, 0)], ..Given::default() };
    assert_eq!(said_with(taken, copied), Ok(()));
    let grown = |l: &Names| vec![listed(l, l.array), made(l.text), push(l, l.array), release(at(l.array))];
    assert_eq!(at_regions(&[(0, 2)], grown), Ok(()));
}

/// Room for more and an array written whole over itself leave each element where
/// it was, so what the frame stored there is known still: it is not of the
/// region. One more at the end is what an index from there finds.
#[test]
fn wrong_what_the_frame_stored_let_go_of_as_it_is_read_again() {
    let reserved: fn(&Names) -> Statement = |l| change(Mutation::Reserve, l.array, l.n, vec![number(9)]);
    let sliced: fn(&Names) -> Statement = |l| slice(l, l.array, l.array);
    let body = |changed: fn(&Names) -> Statement, let_go: bool| {
        move |l: &Names| {
            let stored = vec![listed(l, l.array), made(l.was), copy(at(l.array).in_bounds(l.i), at(l.was))];
            let read = vec![changed(l), copy(at(l.text), at(l.array).in_bounds(l.i)), release(at(l.was))];
            [stored, read, let_go.then(|| release(at(l.text))).into_iter().collect()].concat()
        }
    };
    for changed in [reserved, sliced] {
        told(at_regions(&[(0, 0), (0, 2), (0, 3)], body(changed, true)), "lets go");
        assert_eq!(at_regions(&[(0, 0), (0, 2), (0, 3)], body(changed, false)), Ok(()));
    }
    let from_the_end = |again: Local, l: &Names| {
        let last = || Place { local: l.array, path: vec![Proj::Index(l.j, Span::default())] };
        let stored = vec![listed(l, l.array), made(l.was), copy(last(), at(l.was)), made(l.text), push(l, l.array)];
        [stored, vec![copy(at(l.other), last()), retain(at(l.other)), release(at(l.was)), release(at(again))]].concat()
    };
    told(at_regions(&[(0, 0), (0, 2), (0, 3), (0, 4)], |l| from_the_end(l.was, l)), "lets go");
}

/// What the frame stores by one name in what may be two arrays would be found by
/// the other name, which may not have it: before the change, or after it.
#[test]
fn wrong_what_the_frame_stored_in_one_of_two_arrays() {
    let body = |named: bool, first: bool, grown: bool| {
        move |l: &Names| {
            let other = if named { copy(at(l.values), at(l.array)) } else { unknown(l, l.b) };
            let store = || copy(at(l.array).in_bounds(l.i), at(l.was));
            let change = || match grown {
                true => change(Mutation::Reserve, l.array, l.n, vec![number(9)]),
                false => unknown(l, l.b),
            };
            let both = if first { [store(), change()] } else { [change(), store()] };
            let new = vec![listed(l, l.array), release(at(l.values)), other, made(l.was)];
            [new, both.to_vec(), vec![release(at(l.was))]].concat()
        }
    };
    let region: &[_] = &[(0, 0), (0, 4), (0, 5)];
    for first in [false, true] {
        told(at_regions_of(region, body(true, first, true)), "in one of two of");
        assert_eq!(at_regions_of(region, body(false, first, true)), Ok(()));
        assert_eq!(at_regions_of(region, body(true, first, false)), Ok(()));
    }
}

/// Counts are kept by value, and an array that is met by two indexes, which may
/// be the same, or again after a change that forgets the elements, is two here.
#[test]
fn passes_a_count_taken_of_an_array_met_twice() {
    let element = |l: &Names, index: Local| at(l.others).in_bounds(index).field(1);
    let body = |l: &Names| {
        let pushed = vec![Operand::local(l.piece)];
        let push = Rvalue::Mutate(Mutation::Push, element(l, l.i), pushed, vec![false], Span::default());
        let copied =
            Rvalue::AssignSlice(element(l, l.i), [None, None, None], Operand::Copy(element(l, l.i)), Span::default());
        let counted = vec![copy(at(l.parts), element(l, l.j)), retain(at(l.parts))];
        let first = vec![made(l.others), made(l.piece), set(at(l.n), push)];
        [first, counted, vec![set(at(l.n), copied), release(at(l.parts))]].concat()
    };
    assert_eq!(at_regions(&[(0, 0), (0, 1), (0, 2)], body), Ok(()));
}

/// The index is a loan of a number that is written between the two reads.
#[test]
fn passes_a_lent_number_that_is_an_index() {
    let (body, types) = super::made();
    let mut body = body.clone();
    let [_, values, _, _, _, _, i, ..] = body.params[..] else { panic!("nine parameters") };
    let index = Local(body.locals.len() as u32);
    body.locals.extend([Ty::INT; 2]);
    body.names.extend([None, None]);
    let element = || Place { local: values, path: vec![Proj::Index(index, Span::default())] };
    let read = || set(at(Local(index.0 + 1)), Rvalue::Length(Operand::Copy(element())));
    let written = set(at(i), Rvalue::Use(number(1)));
    body.blocks = vec![block(vec![Statement::Lend(index, at(i)), read(), written, read()], end())];
    let asked = before::asked(&body, types, &signatures(std::slice::from_ref(&body)));
    assert!(asked.contains(&((0, 4), before::bounds_of(&element(), 0))));
}
