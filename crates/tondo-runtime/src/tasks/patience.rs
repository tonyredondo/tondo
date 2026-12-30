//! How long SQLite waits for a lock where one worker runs the program: an
//! order of the tasks, a recording or its replay (`sqlite/orders.rs`). The
//! limit is a moment of the machine's clock and no timer, so neither a choice
//! of the order, nor the jumps of its clock, nor a virtual one bring it.

use super::*;

/// When a wait ends, whatever else can run.
pub(super) struct Limit {
    at: Instant,
    wait: Arc<Wait>,
}

/// What ends a wait by its limit.
const LIMIT: usize = DEADLINE - 1;

/// Whether the lock might be free before the limit, or None if the task
/// stopped. It is work on the host while it lasts, for who asks whether
/// the program stands still, and for a virtual clock. It holds no order's clock
/// (`holds_clock`), as another task has the lock.
pub(crate) fn blocks_until(wait: &Arc<Wait>, at: Instant, interruptible: bool) -> Option<bool> {
    HOST_WORK.fetch_add(1, Ordering::SeqCst);
    let clock = crate::clock::host_begins();
    let mut queue = queue();
    queue.limits.push(Limit { at, wait: wait.clone() });
    // An idle worker recomputes how long to sleep.
    wake_one(queue);
    tools::note(|| "b\n".to_string());
    let fired = if interruptible { wait.block() } else { wait.block_fully() };
    self::queue().limits.retain(|limit| !Arc::ptr_eq(&limit.wait, wait));
    crate::clock::host_ended(clock);
    HOST_WORK.fetch_sub(1, Ordering::SeqCst);
    (fired != CANCELLED).then_some(fired != LIMIT)
}

/// Ends the first wait whose limit came, at each look of the worker.
pub(super) fn come(queue: &mut Queue) {
    let Some(at) = first(queue).filter(|&at| at <= Instant::now()) else { return };
    if let Some(first) = queue.limits.iter().position(|limit| limit.at == at) {
        let Limit { wait, .. } = queue.limits.remove(first);
        timers::ends(queue, wait, LIMIT, orders::clock_wakes());
    }
}

/// When the first of them comes.
pub(super) fn first(queue: &Queue) -> Option<Instant> {
    queue.limits.iter().map(|limit| limit.at).min()
}
