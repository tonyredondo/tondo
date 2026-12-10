//! Groups of tasks: a `Group` gives the results of the tasks added to it in
//! the order they finish, or all of them, and with results, the first error
//! may cancel the others (docs/refactor.md, phase 2).

use super::*;

/// `Group[T]` (11.12): the joins added, in order, which tasks finished and
/// `next` has not returned yet, and, when `T` is a result, the first task
/// that finished with an error.
#[repr(C)]
pub struct GroupObject {
    pub(super) rc: AtomicUsize,
    pub(super) lock: AtomicBool,
    pub(super) entries: Vec<Entry>,
    /// The tasks that finished and `next` has not returned, first to last,
    /// linked through their entries.
    finished: (usize, usize),
    /// How many results are not taken, and the first entry that may not be.
    left: usize,
    first_left: usize,
    pub(super) running: usize,
    pub(super) failed: Option<usize>,
    pub(super) waiter: Option<(*const Wait, usize)>,
}

/// A task of a group: its join, whether its result was taken, the one
/// that finished after it, and whether its result is `R ! E`, which starts
/// with its tag, `1` for `err`: a tuple's tasks share a group, each with
/// its own result (language 11.11).
pub(super) struct Entry {
    pub(super) join: *mut JoinObject,
    taken: bool,
    next: usize,
    fallible: bool,
}

const NO_ENTRY: usize = usize::MAX;

impl GroupObject {
    /// Marks the result of the entry at `index` taken.
    fn take(&mut self, index: usize) -> *mut JoinObject {
        let entry = &mut self.entries[index];
        if !entry.taken {
            entry.taken = true;
            self.left -= 1;
        }
        entry.join
    }

    /// The first entry whose result is not taken.
    fn first_left(&mut self) -> Option<usize> {
        while self.first_left < self.entries.len() && self.entries[self.first_left].taken {
            self.first_left += 1;
        }
        (self.first_left < self.entries.len()).then_some(self.first_left)
    }
}

/// `Group[T]()`.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_group_new() -> *mut GroupObject {
    LIVE_OBJECTS.made();
    let fresh = |entries| GroupObject {
        rc: AtomicUsize::new(1),
        lock: AtomicBool::new(false),
        entries,
        finished: (NO_ENTRY, NO_ENTRY),
        left: 0,
        first_left: 0,
        running: 0,
        failed: None,
        waiter: None,
    };
    let group = match spare_group() {
        Some(mut group) => {
            *group = fresh(std::mem::take(&mut group.entries));
            group
        }
        None => Box::new(fresh(Vec::new())),
    };
    Box::into_raw(group)
}

thread_local! {
    /// Groups let go on this thread, with the room their entries grew to,
    /// for the next: making a group and its first entries took two
    /// allocations each time.
    // The boxes are what is kept: a program holds a group by its box.
    #[allow(clippy::vec_box)]
    static SPARE_GROUPS: std::cell::RefCell<Vec<Box<GroupObject>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A group this thread let go of. Never inlined, as `worker` is not: the
/// thread-local's address is the thread's that calls, whatever the caller
/// waited for before.
#[inline(never)]
fn spare_group() -> Option<Box<GroupObject>> {
    SPARE_GROUPS.try_with(|spare| spare.borrow_mut().pop()).ok().flatten()
}

/// Keeps a group let go of for this thread's next, as `spare_group` takes
/// it: freeing its joins may have waited, and moved the task to another
/// thread. A thread that ends lets go of it as before.
#[inline(never)]
fn keep_group(group: Box<GroupObject>) {
    let _ = SPARE_GROUPS.try_with(|spare| {
        let mut spare = spare.borrow_mut();
        if spare.len() < SPARE_GROUPS_KEPT {
            spare.push(group);
        }
    });
}

/// How many groups a thread keeps, and the most entries a kept one has room for.
const SPARE_GROUPS_KEPT: usize = 8;
const KEPT_ENTRIES: usize = 1024;

/// `group.add(job)`: the group takes over the join's reference, which the
/// caller retained for it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_group_add(group: *mut GroupObject, join: *mut JoinObject, fallible: u8) {
    unsafe {
        let g = &mut *group;
        lock(&g.lock);
        let index = g.entries.len();
        g.entries.push(Entry { join, taken: false, next: NO_ENTRY, fallible: fallible != 0 });
        g.left += 1;
        g.running += 1;
        unlock(&g.lock);
        let j = &mut *join;
        lock(&j.lock);
        let woken = if j.done {
            group_completed(group, index)
        } else {
            j.group = group;
            j.index = index;
            None
        };
        unlock(&j.lock);
        woken.into_iter().for_each(notify);
    }
}

/// Records that the task at `index` finished; called under its join's
/// lock. Returns the task to notify, if one waits.
pub(super) unsafe fn group_completed(group: *mut GroupObject, index: usize) -> Option<*mut Task> {
    unsafe {
        let g = &mut *group;
        lock(&g.lock);
        match g.finished {
            (NO_ENTRY, _) => g.finished = (index, index),
            (_, last) => {
                g.entries[last].next = index;
                g.finished.1 = index;
            }
        }
        g.running -= 1;
        let join = g.entries[index].join;
        // A panic the task ended with settles `waitOrCancel()` as an error
        // does, the first to happen (`settled`).
        let failed = (g.entries[index].fallible && *(*join).result != 0) || (*join).panic.is_some();
        if failed && g.failed.is_none() {
            g.failed = Some(index);
        }
        let woken = g.waiter.take().filter(|&(wait, i)| (*wait).claim(i)).map(|(wait, _)| (*wait).task);
        unlock(&g.lock);
        woken
    }
}

/// Waits, with the group locked, until a task finishes; returns locked,
/// and false if the waiting task is cancelled.
pub(super) unsafe fn group_block(g: &mut GroupObject) -> bool {
    let wait = Wait::new();
    g.waiter = Some((Arc::as_ptr(&wait), 0));
    unlock(&g.lock);
    let fired = wait.block_on_task();
    lock(&g.lock);
    if g.waiter.is_some_and(|(w, _)| w == Arc::as_ptr(&wait)) {
        g.waiter = None;
    }
    fired != CANCELLED
}

/// `group.length()`: the tasks whose results the group still holds.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_group_length(group: *mut GroupObject) -> i64 {
    unsafe {
        let g = &*group;
        lock(&g.lock);
        let count = g.left;
        unlock(&g.lock);
        count as i64
    }
}

/// Takes the next finished result into `out`, with the group locked:
/// `Some` of the join it was of, `Some(None)` when no task is left, and
/// `None` when it must wait.
pub(super) unsafe fn group_try_next(g: &mut GroupObject, out: *mut u8) -> Option<Option<*mut JoinObject>> {
    if g.left == 0 {
        return Some(None);
    }
    loop {
        let (index, last) = g.finished;
        if index == NO_ENTRY {
            return None;
        }
        g.finished = match index == last {
            true => (NO_ENTRY, NO_ENTRY),
            false => (g.entries[index].next, last),
        };
        if !g.entries[index].taken {
            let join = g.take(index);
            unsafe { take(join, out) };
            return Some(Some(join));
        }
    }
}

/// `group.next()`: moves the result of the next task to finish into `out`
/// and returns 1, or returns 0 when no task is left. A task that ended with
/// a panic gives it instead, as `job.wait()` does (language 15.9).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_group_next(group: *mut GroupObject, out: *mut u8) -> u8 {
    unsafe {
        let g = &mut *group;
        lock(&g.lock);
        loop {
            if let Some(found) = group_try_next(g, out).filter(|_| !stops()) {
                unlock(&g.lock);
                if let Some(join) = found
                    && let Some(panic) = (*join).panic.take()
                {
                    std::ptr::write_bytes(out, 0, (*join).size);
                    crate::panics::rethrow(panic);
                }
                return found.is_some() as u8;
            }
            if stops() || !group_block(g) {
                unlock(&g.lock);
                crate::panics::start_noted();
                return 0;
            }
        }
    }
}

/// The first part of `group.wait()` and `group.waitOrCancel()`: waits
/// until every task finished or, with `on_error`, one finished with an
/// error, which cancels the others; returns the index of that task, -1, or
/// -2 if the waiting task is cancelled.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_group_settle(group: *mut GroupObject, on_error: u8) -> i64 {
    unsafe {
        let g = &mut *group;
        lock(&g.lock);
        loop {
            if stops() {
                unlock(&g.lock);
                return -2;
            }
            if let Some(index) = g.failed.filter(|&i| on_error != 0 && !g.entries[i].taken) {
                unlock(&g.lock);
                tondo_rt_group_cancel(group);
                return settled(group, Some(index));
            }
            if g.running == 0 {
                unlock(&g.lock);
                return settled(group, None);
            }
            if !group_block(g) {
                unlock(&g.lock);
                return -2;
            }
        }
    }
}

/// What `tondo_rt_group_settle` returns once its tasks settled: the index of
/// the first to fail, or -1. A task that ended with a panic gives it to
/// the task that waits instead, as `job.wait()` does (language 15.9): the
/// first to fail, or the first to finish of all. The wait then returns -2,
/// as a cancelled one does, and compiled code unwinds. Its entry is taken,
/// and its join no longer holds the panic, which goes on once.
unsafe fn settled(group: *mut GroupObject, failed: Option<usize>) -> i64 {
    unsafe {
        let g = &mut *group;
        lock(&g.lock);
        let mut at = failed.unwrap_or(g.finished.0);
        let panicked = loop {
            if at == NO_ENTRY {
                break None;
            }
            let entry = &g.entries[at];
            if !entry.taken && (*entry.join).panic.is_some() {
                break Some(at);
            }
            at = match failed {
                Some(_) => NO_ENTRY,
                None => entry.next,
            };
        };
        let panic = panicked.and_then(|index| (*g.take(index)).panic.take());
        unlock(&g.lock);
        match panic {
            Some(panic) => {
                crate::panics::rethrow(panic);
                -2
            }
            None => failed.map_or(-1, |index| index as i64),
        }
    }
}

/// `group.cancel()`: cancels the tasks still running and waits for them,
/// every task told before any is waited for (11.15), so that none goes on
/// working while another stops.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_group_cancel(group: *mut GroupObject) {
    unsafe {
        let entries = &(*group).entries;
        for entry in entries.iter() {
            let j = &mut *entry.join;
            lock(&j.lock);
            if !j.done {
                cancel_task(j.task);
            }
            unlock(&j.lock);
        }
        for index in 0..(*group).entries.len() {
            finish((&(*group).entries)[index].join, true);
        }
    }
}

/// Moves the result of the finished task at `index`, or of the first one
/// not taken yet when `index` is -1, into `out` and returns 1; returns 0
/// when every result was taken.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_group_take(group: *mut GroupObject, index: i64, out: *mut u8) -> u8 {
    unsafe {
        let g = &mut *group;
        lock(&g.lock);
        let found = if index >= 0 { Some(index as usize) } else { g.first_left() };
        let Some(index) = found else {
            unlock(&g.lock);
            return 0;
        };
        let join = g.take(index);
        unlock(&g.lock);
        finish(join, true);
        take(join, out);
        1
    }
}

/// Releases a `Group`: the last reference waits for its remaining tasks,
/// cancelling them as a join's last reference does, and lets go of its
/// reference to each join, which frees those that nothing else holds.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_group_release(group: *mut GroupObject) {
    if group.is_null() {
        return;
    }
    unsafe {
        if (*group).rc.fetch_sub(1, Ordering::Release) != 1 {
            return;
        }
        std::sync::atomic::fence(Ordering::Acquire);
        // Each task finishes before the group goes, and with it the last
        // use of the group by its task; tasks still running read `entries`.
        // A join may be held elsewhere too, as an array's whose tasks
        // `waitOrCancel()` gathered here: the group lets go of its own
        // reference only (`tondo_rt_group_add`). A panic a task ended with
        // that no wait gave, as after `cancel()`, goes on here, where the
        // group's last use waited for it (language 15.9): taken from the
        // join, it goes on once. `panics::rethrow` keeps the first while
        // the task unwinds already, reporting another in a cleanup as
        // suppressed.
        for index in 0..(*group).entries.len() {
            let join = (&(*group).entries)[index].join;
            if cancelled() || crate::panics::cleaning() {
                cancel_join(join);
            }
            finish(join, true);
            if let Some(panic) = (*join).panic.take() {
                crate::panics::rethrow(panic);
            }
            tondo_rt_join_release(join);
        }
        LIVE_OBJECTS.gone();
        let mut group = Box::from_raw(group);
        group.entries.clear();
        if group.entries.capacity() <= KEPT_ENTRIES {
            keep_group(group);
        }
    }
}

// ---------------------------------------------------------------------------
