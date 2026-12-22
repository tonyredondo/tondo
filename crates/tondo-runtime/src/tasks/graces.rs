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

use super::*;

/// The words of a shard's slots, in blocks each twice the one before: made
/// when a task of theirs first gives a cleanup time, and never moved, so
/// that a word is read while others are made.
static WORDS: [[AtomicPtr<AtomicU64>; BLOCKS]; SHARDS] =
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
    std::alloc::Layout::array::<AtomicU64>(FIRST << block).expect("a block of words")
}

/// The task's word; made, if it is not, when `make` says so.
fn word(task: &Task, make: bool) -> Option<&'static AtomicU64> {
    word_of(slot(task), make)
}

/// The shard and the slot of a task, which name its word once it is gone.
pub(super) fn slot(task: &Task) -> (u8, usize) {
    (task.shard, task.slot)
}

fn word_of((shard, slot): (u8, usize), make: bool) -> Option<&'static AtomicU64> {
    let (block, at) = place(slot);
    let words = &WORDS[shard as usize][block];
    let mut start = words.load(Ordering::Acquire);
    if start.is_null() {
        if !make {
            return None;
        }
        let new = unsafe { std::alloc::alloc_zeroed(layout(block)) } as *mut AtomicU64;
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
fn unwinds(task: &Task) -> bool {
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
        word.store(said, Ordering::SeqCst);
    }
}

/// While `wait` waits for the end of the task of `other`, which the running
/// task cancelled, this one has the time of that one's cleanups besides its
/// own, if it unwinds for good: as it says as the wait begins, and then what
/// it left. That is no more than `PANIC_GRACE` from its end, whatever a task
/// that took its slot since says.
pub(super) fn waiting_for(other: Option<(u8, usize)>, wait: impl FnOnce()) {
    let words = other.and_then(|other| {
        let task = unsafe { current().as_ref() }.filter(|task| unwinds(task))?;
        Some((word(task, true)?, word_of(other, true)?))
    });
    let Some((own, theirs)) = words else { return wait() };
    let before = own.load(Ordering::SeqCst);
    own.fetch_max(theirs.load(Ordering::SeqCst), Ordering::SeqCst);
    wait();
    own.store(before.max(theirs.load(Ordering::SeqCst).min(after(now()))), Ordering::SeqCst);
}

/// The task finishes where it is, with no end for the `within`s it runs.
pub(super) fn finish(task: &Task) {
    if let Some(word) = word(task, false) {
        word.fetch_min(after(now()), Ordering::SeqCst);
    }
}

/// The word of the task, for the thread that ends the program to read once
/// the task is gone too.
pub(super) fn of(task: &Task) -> &'static AtomicU64 {
    word(task, true).expect("a word made")
}

/// The moment that a word says, or `EPOCH`.
pub(super) fn said(word: &AtomicU64) -> Instant {
    *EPOCH + Duration::from_nanos(word.load(Ordering::SeqCst))
}

/// The last moment that a word says, or `EPOCH` when none does.
pub(super) fn last() -> Instant {
    let mut last = 0;
    for shard in &WORDS {
        for (block, words) in shard.iter().enumerate() {
            let start = words.load(Ordering::Acquire);
            if !start.is_null() {
                let words = unsafe { std::slice::from_raw_parts(start, FIRST << block) };
                last = words.iter().map(|word| word.load(Ordering::SeqCst)).fold(last, u64::max);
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
}
