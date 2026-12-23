//! Until when a program that ends waits for its cleanups (language 11.11):
//! all of the `within` that a `defer` entered, and `PANIC_GRACE` after it.
//! Each task says it in a word of its own, that of its slot in the registry,
//! and the thread that ends the program reads them all with no lock, which a
//! thread that will never run again might hold.
//!
//! A word says the deadline and the time after it from the start of the
//! `within`, as its task wakes a moment after the deadline. When the
//! `within` ends it says that time from then on, for the code that follows:
//! the rest of that cleanup, the next one, or another task's that waited for
//! this. It runs out by itself, so nothing clears it: whoever takes the slot
//! next finds it at most `PANIC_GRACE` ahead. Only a task that unwinds for
//! good, cancelled or with the panic that ends the program, leaves that time:
//! what follows a `within` in the `defer` of one that goes on is code as any
//! other, and one that serves would put the end off.
//!
//! A task that cancelled another and waits for its end has that one's time
//! besides its own: its word names whom it follows, whose own is read while
//! the wait lasts, and that of the one it follows in turn. The one followed
//! leaves it what is left as it ends, before its slot is another's.

use super::*;

/// What the task of a slot says.
pub(super) struct Word {
    /// Until when its cleanups have time, in nanoseconds after `EPOCH`.
    until: AtomicU64,
    /// Whom it follows, as `named` gives it, or 0.
    follows: AtomicUsize,
}

/// How many times a task left its time to one that followed it. Whoever goes
/// from word to word reads it before and after: a task that ended meanwhile
/// may have left its time where it had looked, and its slot to another.
static LEFT: AtomicU64 = AtomicU64::new(0);

/// The words of a shard's slots, in blocks each twice the one before: made
/// when a task of theirs first gives a cleanup time, and never moved, so
/// that a word is read while others are made.
static WORDS: [[AtomicPtr<Word>; BLOCKS]; SHARDS] =
    [const { [const { AtomicPtr::new(std::ptr::null_mut()) }; BLOCKS] }; SHARDS];
const FIRST: usize = 64;
/// More slots than there is memory for tasks.
const BLOCKS: usize = 32;

/// The block of a slot and its place there.
fn place(slot: usize) -> (usize, usize) {
    let block = (slot / FIRST + 1).ilog2() as usize;
    (block, slot - FIRST * ((1 << block) - 1))
}

fn layout(block: usize) -> std::alloc::Layout {
    std::alloc::Layout::array::<Word>(FIRST << block).expect("a block of words")
}

/// The task's word; made, if it is not, when `make` says so.
fn word(task: &Task, make: bool) -> Option<&'static Word> {
    word_of(named(task), make)
}

/// The task's shard and slot in one number, never 0.
fn named(task: &Task) -> usize {
    task.slot * SHARDS + task.shard as usize + 1
}

fn word_of(name: usize, make: bool) -> Option<&'static Word> {
    let (block, at) = place((name - 1) / SHARDS);
    let words = &WORDS[(name - 1) % SHARDS][block];
    let mut start = words.load(Ordering::Acquire);
    if start.is_null() {
        if !make {
            return None;
        }
        let new = unsafe { std::alloc::alloc_zeroed(layout(block)) } as *mut Word;
        if new.is_null() {
            std::alloc::handle_alloc_error(layout(block));
        }
        start = match words.compare_exchange(std::ptr::null_mut(), new, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => new,
            Err(theirs) => {
                unsafe { std::alloc::dealloc(new.cast(), layout(block)) };
                theirs
            }
        };
    }
    Some(unsafe { &*start.add(at) })
}

/// `PANIC_GRACE` after `at`, as a word says it: in nanoseconds after `EPOCH`.
fn after(at: Instant) -> u64 {
    (at + PANIC_GRACE).saturating_duration_since(*EPOCH).as_nanos().min(u64::MAX as u128) as u64
}

/// Now, which is no part of a recording: a replay asks it again.
fn now() -> Instant {
    let _outside = crate::replay::Outside::enter();
    Instant::now()
}

/// Whether the task unwinds for good, and does no more than its cleanups.
pub(super) fn unwinds(task: &Task) -> bool {
    task.cancelled.load(Ordering::SeqCst) || task.ends.load(Ordering::SeqCst)
}

/// A `within` of a cleanup of the task started or ended. One entered past
/// the deadline of another around it has that one, which is over: the time
/// after it counts from now, and so never takes back what was given before.
/// The last one that ends leaves time to the cleanups of a task that unwinds
/// for good.
pub(super) fn say(task: &Task) {
    let last = task.withins.iter().filter(|within| within.gives()).map(|within| within.at).max();
    if let Some(word) = word(task, true) {
        let now = now();
        let said = match last {
            None if !unwinds(task) => 0,
            last => after(last.map_or(now, |last| last.max(now))),
        };
        word.until.store(said, Ordering::SeqCst);
    }
}

/// The running task cancelled `other`, which has not ended, and waits for
/// its end from here on: until then it has the time of that one's cleanups
/// too. Called with the lock of the join of `other` held.
pub(super) fn follow(other: &Task) {
    if let Some(word) = unsafe { current().as_ref() }.and_then(|task| word(task, true)) {
        word.follows.store(named(other), Ordering::SeqCst);
    }
}

/// `task` ends, and `waiter`, which waits for that, goes on without it: if it
/// followed it and unwinds for good, with the time that this one leaves, no
/// more than `PANIC_GRACE` from now. Called with the lock of the join of
/// `task` held, before its slot is another's.
pub(super) fn leave(task: &Task, waiter: *mut Task) {
    let Some(waiter) = (unsafe { waiter.as_ref() }) else { return };
    let Some(theirs) = word(waiter, false).filter(|word| word.follows.load(Ordering::SeqCst) == named(task)) else {
        return;
    };
    if unwinds(waiter)
        && let Some(own) = word(task, false)
    {
        let left = own.until.load(Ordering::SeqCst).min(after(now()));
        theirs.until.fetch_max(left, Ordering::SeqCst);
        LEFT.fetch_add(1, Ordering::SeqCst);
    }
    theirs.follows.store(0, Ordering::SeqCst);
}

/// The task finishes where it is, with no end for the `within`s it runs.
pub(super) fn finish(task: &Task) {
    if let Some(word) = word(task, false) {
        word.until.fetch_min(after(now()), Ordering::SeqCst);
    }
}

/// The word of the task, for the thread that ends the program to read once
/// the task is gone too.
pub(super) fn of(task: &Task) -> &'static Word {
    word(task, true).expect("a word made")
}

/// The last moment that a word says, and those of the tasks it follows, one
/// after another, or `EPOCH`.
pub(super) fn said(word: &Word) -> Instant {
    loop {
        let before = LEFT.load(Ordering::SeqCst);
        let mut last = word.until.load(Ordering::SeqCst);
        let mut next = word.follows.load(Ordering::SeqCst);
        // Tasks that wait for each other make a ring, which comes back to
        // the one marked, marked anew at each power of two steps.
        let (mut marked, mut steps) = (0, 0usize);
        while next != 0
            && next != marked
            && let Some(followed) = word_of(next, false)
        {
            last = last.max(followed.until.load(Ordering::SeqCst));
            steps += 1;
            if steps.is_power_of_two() {
                marked = next;
            }
            next = followed.follows.load(Ordering::SeqCst);
        }
        if LEFT.load(Ordering::SeqCst) == before {
            return *EPOCH + Duration::from_nanos(last);
        }
    }
}

/// The last moment that a word says, or `EPOCH` when none does.
pub(super) fn last() -> Instant {
    let mut last = 0;
    for shard in &WORDS {
        for (block, words) in shard.iter().enumerate() {
            let start = words.load(Ordering::Acquire);
            if !start.is_null() {
                let words = unsafe { std::slice::from_raw_parts(start, FIRST << block) };
                last = words.iter().map(|word| word.until.load(Ordering::SeqCst)).fold(last, u64::max);
            }
        }
    }
    *EPOCH + Duration::from_nanos(last)
}

/// Frees the words, at the end of a library's runtime: no task is left.
pub(super) fn give_back() {
    for (block, words) in WORDS.iter().flat_map(|shard| shard.iter().enumerate()) {
        let start = words.swap(std::ptr::null_mut(), Ordering::AcqRel);
        if !start.is_null() {
            unsafe { std::alloc::dealloc(start.cast(), layout(block)) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every slot has a word of its own: the blocks follow one another with
    /// neither a gap nor a word of two slots.
    #[test]
    fn each_slot_has_a_word() {
        let mut next = (0, 0);
        for slot in 0..100_000 {
            assert_eq!(place(slot), next, "slot {slot}");
            next.1 += 1;
            if next.1 == FIRST << next.0 {
                next = (next.0 + 1, 0);
            }
        }
    }

    /// A task that waits for others has the time of each of them, however
    /// they wait for one another. The slots are past any that a test's own
    /// tasks take.
    #[test]
    fn a_word_is_followed_to_the_end_or_around() {
        std::sync::LazyLock::force(&EPOCH);
        let names: Vec<usize> = (0..7).map(|at| (100_000 + at) * SHARDS + 1).collect();
        let words: Vec<&Word> = names.iter().map(|&name| word_of(name, true).unwrap()).collect();
        let said = |at: usize| (said(words[at]) - *EPOCH).as_nanos();
        for (at, word) in words.iter().enumerate() {
            word.until.store(10 + at as u64, Ordering::SeqCst);
            if let Some(&next) = names.get(at + 1) {
                word.follows.store(next, Ordering::SeqCst);
            }
        }
        assert_eq!(said(0), 16);
        // Its own time stays when the others' is shorter.
        words[0].until.store(50, Ordering::SeqCst);
        assert_eq!(said(0), 50);
        words[0].until.store(10, Ordering::SeqCst);
        // From the last one back to each of them, itself too.
        for (back, &name) in names.iter().enumerate() {
            words[6].follows.store(name, Ordering::SeqCst);
            assert!((0..=back).all(|at| said(at) == 16), "a ring from {back}");
        }
        words[2].follows.store(0, Ordering::SeqCst);
        assert_eq!(said(0), 12);
        for word in words {
            word.until.store(0, Ordering::SeqCst);
            word.follows.store(0, Ordering::SeqCst);
        }
    }
}
