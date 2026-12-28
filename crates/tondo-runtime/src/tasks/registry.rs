//! Every task created and not yet freed, in shards, which a panic cancels, a
//! test checks for leaks and the tools count (docs/refactor.md, phase 2).

use super::*;

/// Every task created and not yet freed: a panic cancels them, and a test
/// runner counts them before and after a test.
/// The tasks alive, in shards that a task's address picks, so that the
/// threads that start and end tasks seldom wait for each other; each in a
/// line of the cache of its own, as otherwise taking one makes the others'
/// lines go from core to core too.
pub(super) static TASKS: [Shard; SHARDS] = [const { Shard(Mutex::new(Tasks::new())) }; SHARDS];

#[repr(align(128))]
pub(super) struct Shard(pub(super) Mutex<Tasks>);
pub(super) const SHARDS: usize = 16;

/// A shard's tasks, each in a slot it knows, so that a task comes and goes
/// without a search; a slot let go of, 0, serves the next.
pub(super) struct Tasks {
    pub(super) slots: Words,
    pub(super) free: Words,
}

/// A list of words in lines of the cache of its own. In the allocator's
/// blocks, the lists of two shards could share a line, which the threads
/// that use each, as threads of C that call the program, then took from
/// each other at every task they started and ended.
pub(super) struct Words {
    start: std::ptr::NonNull<usize>,
    len: usize,
    room: usize,
}

// Only the lock of its shard reaches it.
unsafe impl Send for Words {}

impl Words {
    const LINES: usize = 128;

    const fn new() -> Words {
        Words { start: std::ptr::NonNull::dangling(), len: 0, room: 0 }
    }

    fn layout(room: usize) -> std::alloc::Layout {
        std::alloc::Layout::from_size_align(room * size_of::<usize>(), Self::LINES).expect("a list of tasks")
    }

    #[inline]
    pub(super) fn push(&mut self, word: usize) {
        if self.len == self.room {
            self.grow();
        }
        unsafe { self.start.as_ptr().add(self.len).write(word) };
        self.len += 1;
    }

    #[cold]
    fn grow(&mut self) {
        let room = (self.room * 2).max(Self::LINES / size_of::<usize>());
        let start = unsafe {
            match self.room {
                0 => std::alloc::alloc(Self::layout(room)),
                _ => {
                    std::alloc::realloc(self.start.as_ptr().cast(), Self::layout(self.room), room * size_of::<usize>())
                }
            }
        };
        let Some(start) = std::ptr::NonNull::new(start.cast()) else {
            std::alloc::handle_alloc_error(Self::layout(room))
        };
        (self.start, self.room) = (start, room);
    }

    pub(super) fn pop(&mut self) -> Option<usize> {
        self.len = self.len.checked_sub(1)?;
        Some(unsafe { self.start.as_ptr().add(self.len).read() })
    }
}

impl std::ops::Deref for Words {
    type Target = [usize];

    fn deref(&self) -> &[usize] {
        unsafe { std::slice::from_raw_parts(self.start.as_ptr(), self.len) }
    }
}

impl std::ops::DerefMut for Words {
    fn deref_mut(&mut self) -> &mut [usize] {
        unsafe { std::slice::from_raw_parts_mut(self.start.as_ptr(), self.len) }
    }
}

impl Drop for Words {
    fn drop(&mut self) {
        if self.room > 0 {
            unsafe { std::alloc::dealloc(self.start.as_ptr().cast(), Self::layout(self.room)) };
        }
    }
}

impl Tasks {
    const fn new() -> Tasks {
        Tasks { slots: Words::new(), free: Words::new() }
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &usize> {
        self.slots.iter().filter(|&&task| task != 0)
    }

    pub(super) fn len(&self) -> usize {
        self.slots.len() - self.free.len()
    }
}

/// `task` is alive from here on, `detached` from its start or not.
pub(super) fn register(task: *mut Task, detached: bool) {
    let mut shard = TASKS[unsafe { (*task).shard } as usize].0.lock().unwrap_or_else(|e| e.into_inner());
    let slot = match shard.free.pop() {
        Some(slot) => {
            shard.slots[slot] = task as usize;
            slot
        }
        None => {
            shard.slots.push(task as usize);
            shard.slots.len() - 1
        }
    };
    unsafe { (*task).slot = slot };
    ending::starts(unsafe { &*task }, detached);
}

pub(super) fn unregister(task: *mut Task) {
    #[cfg(any(debug_assertions, feature = "heap-checks"))]
    if !unsafe { (*task).context.is_none() } {
        crate::runtime_fault("a task that ended has its contexts still");
    }
    graces::end(unsafe { &*task });
    let mut shard = TASKS[unsafe { (*task).shard } as usize].0.lock().unwrap_or_else(|e| e.into_inner());
    let slot = unsafe { (*task).slot };
    shard.slots[slot] = 0;
    shard.free.push(slot);
}

/// Every task alive, with every shard locked, in order: while they are, no
/// task is freed.
pub(super) struct All(Vec<std::sync::MutexGuard<'static, Tasks>>);

impl All {
    pub(super) fn iter(&self) -> impl Iterator<Item = &usize> {
        self.0.iter().flat_map(|shard| shard.iter())
    }

    /// The tasks in the order they started, which the shards, picked by
    /// addresses that change from run to run, do not keep: what goes
    /// through them all to wake them goes so, the same in a replay as in
    /// its recording.
    pub(super) fn in_start_order(&self) -> Vec<*mut Task> {
        let mut all: Vec<*mut Task> = self.iter().map(|&task| task as *mut Task).collect();
        all.sort_by_key(|&task| unsafe { (*task).id });
        all
    }

    pub(super) fn len(&self) -> usize {
        self.0.iter().map(|shard| shard.len()).sum()
    }
}

pub(super) fn tasks() -> All {
    All(TASKS.iter().map(|shard| shard.0.lock().unwrap_or_else(|e| e.into_inner())).collect())
}

/// What the scheduler holds now, for `tondo counters`.
pub(crate) struct Scheduler {
    pub live: usize,
    pub ready: usize,
    pub workers: usize,
    pub idle: usize,
    /// One while a worker waits for the network's events, which `idle`
    /// does not count.
    pub polling: bool,
    pub timers: usize,
    /// Workers inside a call of C, and the calls of C made so far.
    pub in_c: usize,
    pub c_calls: usize,
}

/// How many times workers looked for a task: what moves while anything
/// does.
pub(crate) fn turns() -> u64 {
    queue().picks as u64
}

/// The tasks ready to run, that wait for a worker.
pub(crate) fn ready_tasks() -> usize {
    scheduler().ready
}

pub(crate) fn scheduler() -> Scheduler {
    let live = tasks().len();
    let queue = queue();
    let waiting = waiting_next().len() + waiting_local().len();
    let (ready, workers, idle, polling) = (queue.runnable.len() + waiting, queue.workers, queue.idle, queue.polling);
    let timers = queue.timers.len().saturating_sub(stale_timers());
    drop(queue);
    let callers = CALLERS.lock().unwrap_or_else(|e| e.into_inner());
    let depths = callers.iter().map(|c| (c.depth.load(Ordering::Relaxed), c.calls.load(Ordering::Relaxed)));
    // `calls` counts entries and exits.
    let (in_c, c_calls) = depths.fold((0, ENDED_C_CALLS.load(Ordering::Relaxed)), |(inside, made), (depth, calls)| {
        (inside + usize::from(depth > 0), made + (calls + depth) / 2)
    });
    Scheduler { live, ready, workers, idle, polling, timers, in_c, c_calls }
}

/// How many tasks are alive.
pub(crate) fn live_tasks() -> usize {
    tasks().len()
}

/// The numbers of every task alive now, the calls of C and those that serve the
/// standard library too. In a set with no hash, whose keys are a thread-local's: the
/// program's end takes them beside calls that may switch a task.
pub(crate) fn every_id() -> std::collections::BTreeSet<u64> {
    tasks().iter().map(|&task| unsafe { (*(task as *mut Task)).id }).collect()
}

/// Whether none of those alive is `one`, or a shard is another thread's now,
/// which this one does not wait for.
pub(super) fn none_or_busy(one: impl Fn(&Task) -> bool) -> bool {
    use std::sync::TryLockError;
    let any = |tasks: &Tasks| tasks.iter().any(|&task| one(unsafe { &*(task as *const Task) }));
    for shard in &TASKS {
        match shard.0.try_lock() {
            Err(TryLockError::WouldBlock) => return true,
            Ok(tasks) if any(&tasks) => return false,
            Err(TryLockError::Poisoned(tasks)) if any(tasks.get_ref()) => return false,
            _ => {}
        }
    }
    true
}

/// The tasks alive now. Never inlined: a set's keys are a thread-local of
/// Rust's, whose address a caller that waits between two sets would take
/// once, for the thread it left.
#[inline(never)]
pub(crate) fn alive() -> std::collections::HashSet<usize> {
    tasks().iter().copied().filter(|&task| !serves(task)).collect()
}

/// The numbers of the tasks alive now, but those that serve the standard
/// library itself: read while the set is locked, so that none is freed.
pub(crate) fn alive_ids() -> Vec<u64> {
    tasks().iter().copied().filter(|&task| !serves(task)).map(|task| unsafe { (*(task as *mut Task)).id }).collect()
}

/// Whether a task serves the standard library itself, which a test leaves
/// running without fault.
fn serves(task: usize) -> bool {
    // While the set is locked no task in it is freed.
    unsafe { (*(task as *mut Task)).service }
}

/// The running task serves the standard library itself, as the server of
/// `App.client` does, and so do the tasks it starts: a test that ends
/// while they run left none of its own.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_task_service() {
    if let Some(task) = unsafe { current().as_mut() } {
        task.service = true;
    }
}

/// The tasks alive now that were not in `before`: where each waits or
/// runs, and where it was started. Never inlined, as `alive`: it makes sets
/// after a wait of its caller's.
#[inline(never)]
pub(crate) fn leaked(before: &std::collections::HashSet<usize>) -> Vec<String> {
    let left = |task: usize| !before.contains(&task) && !serves(task);
    let moving = |task: usize| unsafe { (*(task as *mut Task)).state.load(Ordering::Acquire) } != PARKED;
    // Asked first, as asking takes the set's lock.
    let running = tasks().iter().any(|&task| left(task) && moving(task));
    let shots = if running { snapshot(None, Others::Asked) } else { Vec::new() };
    // While the set is locked no task in it is freed.
    let alive = tasks();
    let mut found: Vec<usize> = alive.iter().copied().filter(|&t| left(t)).collect();
    found.sort_unstable();
    found
        .into_iter()
        .map(|task| unsafe {
            let task = task as *mut Task;
            let origin = || crate::trace::stack(crate::trace::walk(0, (0, 0)), (*task).origin, "TITLE");
            match (*task).state.load(Ordering::Acquire) {
                PARKED => waiting_at(task).replacen("TITLE", "a task waits at", 1),
                PINNED => format!("\na task waits in a call to C{}", origin()),
                _ => shots
                    .iter()
                    .find(|shot| shot.id == (*task).id)
                    .map(|shot| crate::trace::running(&shot.stack, (*task).origin, "a task still runs at"))
                    .filter(|text| text.starts_with("\na task still runs at"))
                    .unwrap_or_else(|| format!("\na task still runs{}", origin())),
            }
        })
        .collect()
}
