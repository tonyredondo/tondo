//! What a build of tests says before it calls the runtime with something that
//! other tasks may see (testing 8.10): the orders of a test come from what its
//! tasks touch, and a program that is no test does not say it, so that its code
//! pays nothing. `hir::touches` and `goes` of `codegen.rs` say where the compiler
//! writes these calls, with the numbers below.

use super::*;
use std::collections::BTreeSet;

/// What `tondo_rt_shares` is told of `object`, but for 0, that the call changes
/// it: that it only reads it, that it is a stream, and, of the console, that the
/// call writes to the stream `object` counts, or that it puts another there.
const READS: u8 = 1;
const STREAM: u8 = 2;
const CONSOLE_USED: u8 = 3;
const CONSOLE_SET: u8 = 4;

/// Compiled code calls something with `object`, which other tasks may share.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_shares(object: usize, what: u8) {
    if !crate::race::on() {
        return;
    }
    match what {
        STREAM => shares_stream(object as _),
        CONSOLE_USED => {
            apart();
            let (console, stream) = crate::io::console_things(object);
            reads_here(console);
            if let Some(things) = stream {
                all(&things);
                // Another could set the console between the two.
                in_one_step();
            }
        }
        CONSOLE_SET => uses(crate::io::console_things(0).0),
        // One in a region is its task's alone, and its address, which the
        // region gives again with nothing told, says nothing.
        _ if object == 0 || unsafe { counted(object) } >= crate::text_layout::MARKS => {}
        READS => reads(object),
        _ => uses(object),
    }
}

/// The runtime itself uses `stream` for the running task.
#[cold]
#[inline(never)]
pub(crate) fn shares_stream(stream: *mut crate::io::StreamObject) {
    apart();
    all(&crate::io::things(stream));
}

/// The running task touches all of `things` in the step it is in.
fn all(things: &[usize]) {
    things.iter().for_each(|&thing| touch(thing));
    if things.len() > 1 {
        in_one_step();
    }
}

/// The count of the object at `object`, its first word; none for a value kept in
/// a word with no object, whose bits are no address.
unsafe fn counted(object: usize) -> usize {
    let count = object as *const AtomicUsize;
    if count.is_aligned() { unsafe { (*count).load(Ordering::Relaxed) } } else { 0 }
}

/// What `tondo_rt_goes` is told that `object` is: a value whose memory goes
/// with its last reference, a `Ref`, whose weak references may outlive it, a
/// `Receiver`, a stream and a function, whose captures may be nothing to let go of.
const REF: u8 = 1;
const RECEIVER: u8 = 2;
const STREAM_END: u8 = 3;
const FUNCTION: u8 = 4;

/// The objects one task let go of while another held them.
static LEFT: Mutex<BTreeSet<usize>> = Mutex::new(BTreeSet::new());

/// Compiled code lets go of a reference to `object`, whose end another task may
/// see: it closes a channel, gives a permit back, waits for a task, empties a
/// `WeakRef`, or lets go in turn of something that does. Who holds the last one
/// ends it, so each that goes before the last comes before it or, in another
/// order, is the last itself; between two of those there is nothing to see. A
/// `get` of a `WeakRef` changes which is the last, so it is no read.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_goes(object: usize, what: u8) {
    if !crate::race::on() || object == 0 {
        return;
    }
    if what == STREAM_END {
        return stream_goes(object as _);
    }
    let count = || unsafe { counted(object) };
    // A region's, a block's or the program's data's: no other task holds it, or
    // it never ends.
    if !(1..crate::text_layout::MARKS).contains(&count()) {
        return;
    }
    let left = || LEFT.lock().unwrap_or_else(|e| e.into_inner());
    match what {
        RECEIVER => return channels::receiver_goes(object as _),
        FUNCTION if unsafe { (*(object as *const crate::functions::FnObject)).release.is_none() } => return,
        // Nobody else had it, nor may a `WeakRef` ask for it. One that did and is
        // gone was given a reference too, which was let go of as this one was held.
        _ if count() == 1
            && !left().contains(&object)
            && !(what == REF && unsafe { crate::references::watched(object as _) }) =>
        {
            return;
        }
        _ => {}
    }
    apart();
    if count() > 1 {
        left().insert(object);
        return reads_here(object);
    }
    left().remove(&object);
    touch(object);
    if what != REF {
        address_gone(object, 1);
    }
}

/// The same for a stream, which a program knows by what it is over: the last
/// reference to an end of a pipe ends what the other reads.
pub(crate) fn stream_goes(stream: *mut crate::io::StreamObject) {
    apart();
    let things = crate::io::things(stream);
    match unsafe { counted(stream as usize) } {
        1 | crate::text_layout::LAST_IN_REGION => all(&things),
        _ => things.iter().for_each(|&thing| reads_here(thing)),
    }
}
