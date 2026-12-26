//! Timers: the waits that end at a time, which the workers fire when due, and
//! those of waits that ended another way, dropped once they are most of them
//! (docs/refactor.md, phase 2).

use super::*;
use std::sync::atomic::AtomicIsize;

/// How many of the queue's timers are of waits that ended another way. Each
/// is counted once its wait ended, by the task that waited, and taken out as
/// the timer goes, which may come first: below zero in between. It only says
/// when to look and what to show, so nothing is ordered by it.
static STALE: AtomicIsize = AtomicIsize::new(0);

/// How many stale timers are left alone, and how many more come between two
/// looks at whether they are most.
const FEW: usize = 64;
const LOOKS: usize = 32;

/// Fires the timers that are due; their tasks join `runnable`.
pub(super) fn fire_timers(queue: &mut Queue) {
    if queue.timers.is_empty() {
        return;
    }
    let now = clock_now();
    while queue.timers.peek().is_some_and(|t| t.at <= now) {
        let Timer { wait, index, .. } = queue.timers.pop().unwrap();
        match wait.claim(index) {
            Some(claim) => {
                // The task holds the wait until the claim is delivered.
                drop(wait);
                claim.deliver_with(|task| {
                    queue.runnable.push_back(task);
                    Owed::Nothing
                });
            }
            None => {
                STALE.fetch_sub(1, Ordering::Relaxed);
            }
        }
    }
}

/// Notes `count` timers of the queue whose wait ended another way, and drops
/// those there are once they are most of the timers. The queue's lock is
/// taken only to look, once in `LOOKS`: a wait in a `within` comes here each
/// time.
pub(super) fn timers_ended(count: usize) {
    let before = STALE.fetch_add(count as isize, Ordering::Relaxed).max(0) as usize;
    let stale = before + count;
    if stale > FEW && before / LOOKS != stale / LOOKS {
        drop_stale();
    }
}

#[cold]
#[inline(never)]
fn drop_stale() {
    let mut queue = queue();
    let timers = queue.timers.len();
    if stale_timers() * 2 > timers {
        queue.timers.retain(|t| !t.wait.over());
        STALE.fetch_sub((timers - queue.timers.len()) as isize, Ordering::Relaxed);
    }
}

/// How many timers are of waits that ended another way.
pub(super) fn stale_timers() -> usize {
    STALE.load(Ordering::Relaxed).max(0) as usize
}

/// Whether a timer, of before `until` where it is given, may yet wake a task:
/// one of a wait that goes on, or that was claimed and not delivered, whose
/// task is about to run. One whose wait is over wakes nobody as its time
/// comes, so a program that has only those stands still already. The first to
/// come is asked, and then the list from its end, where the latest often are:
/// one of the two answers unless timers whose waits are over stand at both.
pub(super) fn timer_awaited(queue: &Queue, until: Option<Instant>) -> bool {
    let comes = |timer: &Timer| until.is_none_or(|until| timer.at < until);
    queue.timers.peek().is_some_and(|first| {
        comes(first)
            && (!first.wait.over() || queue.timers.iter().rev().any(|timer| comes(timer) && !timer.wait.over()))
    })
}

/// No timer is left, at the end of a library's runtime.
pub(super) fn no_timers(queue: &mut Queue) {
    queue.timers.clear();
    STALE.store(0, Ordering::Relaxed);
}

/// A timer of a virtual clock that ended, `left` before its time: the host's
/// clock has it from here on, if its wait goes on. That wait was told that its
/// timer is no queue's, so it notes none if it ends another way, and the count
/// of the stale ones is short by one, which only delays a look at them.
pub(crate) fn goes_on(left: Duration, wait: Arc<Wait>, index: usize) {
    if wait.index() == NONE {
        let _ = add_timer(left, wait, index);
    }
}

/// Sets a timer that ends `wait` with operation `index` after `delay`. Says
/// whether it is the queue's, which hears of it if the wait ends another way
/// (`timers_ended`), and not a virtual clock's. A condition that runs alone waits
/// for none (`parked`), and one left behind would wake a worker of the run.
#[must_use = "a timer of the queue's is noted when its wait ends another way"]
pub(super) fn add_timer(delay: Duration, wait: Arc<Wait>, index: usize) -> bool {
    if crate::replay::on() && unsafe { current().as_ref() }.is_some_and(|task| task.is_showing(ALONE)) {
        return false;
    }
    if crate::clock::add_timer(delay.as_nanos() as u64, &wait, index) {
        return false;
    }
    let mut queue = queue();
    queue.sequence += 1;
    let sequence = queue.sequence;
    queue.timers.push(Timer { at: clock_now() + delay, sequence, wait, index });
    // An idle worker recomputes how long to sleep.
    wake_one(queue);
    true
}
