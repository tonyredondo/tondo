//! How long SQLite waits for a lock where one worker runs the program: an
//! order of the tasks, a recording or its replay (`sqlite/orders.rs`). The
//! limit is a moment of the machine's clock and no timer, so neither a choice
//! of the order, nor the jumps of its clock, nor a virtual one bring it.

use super::*;

/// When a wait ends, whatever else can run.
pub(super) struct Limit {
    at: Instant,
    /// When to check for a release by another process, at most `at`.
    retry: Instant,
    wait: Arc<Wait>,
}

/// What ends a wait by its limit.
const LIMIT: usize = DEADLINE - 1;

/// Whether the lock might be free before the limit, or None if the task
/// stopped. It is work on the host while it lasts, for who asks whether
/// the program stands still, and for a virtual clock. It holds no order's clock
/// (`holds_clock`), as another task has the lock.
pub(crate) fn blocks_until(wait: &Arc<Wait>, at: Instant, retry: Instant, interruptible: bool) -> Option<bool> {
    HOST_WORK.fetch_add(1, Ordering::SeqCst);
    let clock = crate::clock::host_begins();
    let mut queue = queue();
    queue.limits.push(Limit { at, retry, wait: wait.clone() });
    // An idle worker recomputes how long to sleep.
    wake_one(queue);
    tools::note(|| "b\n".to_string());
    let fired = if interruptible { wait.block() } else { wait.block_fully() };
    self::queue().limits.retain(|limit| !Arc::ptr_eq(&limit.wait, wait));
    crate::clock::host_ended(clock);
    HOST_WORK.fetch_sub(1, Ordering::SeqCst);
    (fired != CANCELLED).then_some(fired != LIMIT)
}

/// End one wait. A real timeout always counts, even with other work ready.
pub(super) fn come(queue: &mut Queue, retries: bool) {
    if let Some((index, at)) = next(queue, retries)
        && at <= Instant::now()
    {
        let Limit { wait, .. } = queue.limits.remove(index);
        timers::ends(queue, wait, LIMIT, orders::clock_wakes());
    }
}

fn next(queue: &Queue, retries: bool) -> Option<(usize, Instant)> {
    queue.limits.iter().map(|limit| if retries { limit.retry } else { limit.at }).enumerate().min_by_key(|&(_, at)| at)
}

/// An idle worker sleeps only up to the next retry.
pub(super) fn first(queue: &Queue) -> Option<Instant> {
    next(queue, true).map(|(_, at)| at)
}

#[test]
fn an_early_retry_cannot_hide_another_waits_limit() {
    let mut queue = Queue::new();
    let now = Instant::now();
    let sooner = now + Duration::from_millis(100);
    let later = now + Duration::from_secs(5);
    queue.limits.push(Limit { at: later, retry: now, wait: Wait::new() });
    queue.limits.push(Limit { at: sooner, retry: sooner, wait: Wait::new() });

    assert_eq!(next(&queue, false), Some((1, sooner)));
    assert_eq!(first(&queue), Some(now));
    assert_eq!(next(&queue, true), Some((0, now)));
}

/// A slow machine can already be past the first retry when the worker
/// gets the turn. The order can still jump to the timer that ends the wait.
#[test]
fn an_order_reaches_its_timer_before_a_retry() {
    if !crate::passes_alone("tasks::patience::an_order_reaches_its_timer_before_a_retry", None) {
        return;
    }
    // In the child before a worker starts, take the first choice.
    unsafe { std::env::set_var("TONDO_RT_ORDER", "0") };
    unsafe extern "C" fn main() -> i32 {
        let wait = Wait::new();
        let now = Instant::now();
        assert!(add_timer(Duration::from_secs(3600), wait.clone(), 0));
        assert_eq!(blocks_until(&wait, now + Duration::from_secs(60), now, false), Some(true));
        0
    }
    assert_eq!(run_main(main), 0);
}
