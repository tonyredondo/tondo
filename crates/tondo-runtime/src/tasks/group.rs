//! Groups of tasks: a `Group` gives the results of the tasks added to it in
//! the order they finish, or all of them, and with results, the first error
//! may cancel the others (docs/refactor.md, phase 2).

use super::*;

/// `Group[T]` (11.12): the joins added, in order, which tasks finished and
/// `next` has not returned yet, and how many may have ended in a panic or,
/// when `T` is a result, with an error.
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
    /// Counted as the tasks finish, so that a group none of whose tasks
    /// failed pays a compare; the waits look for which in the order they
    /// finished, and count none again when they find none.
    panics: usize,
    errors: usize,
    /// How many ended with no value.
    empty: usize,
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

    /// The first task, in the order they finished, whose result is not
    /// taken and that ended in a panic, and the first that ended with an
    /// error: what `wait()` and `waitOrCancel()` stop at.
    unsafe fn failed(&mut self) -> (Option<usize>, Option<usize>) {
        let (mut panicked, mut erred) = (None, None);
        let mut index = self.finished.0;
        while index != NO_ENTRY && (panicked.is_none() || erred.is_none()) {
            let entry = &self.entries[index];
            if !entry.taken {
                let join = unsafe { &*entry.join };
                if join.panic.is_some() {
                    panicked = panicked.or(Some(index));
                } else if entry.fallible && unsafe { *join.result } != 0 {
                    erred = erred.or(Some(index));
                }
            }
            index = if index == self.finished.1 { NO_ENTRY } else { entry.next };
        }
        if panicked.is_none() {
            self.panics = 0;
        }
        if erred.is_none() {
            self.errors = 0;
        }
        (panicked, erred)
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
        panics: 0,
        empty: 0,
        errors: 0,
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
/// thread. A thread that ends lets go of it as before. As many as the
/// list's room.
#[inline(never)]
fn keep_group(group: Box<GroupObject>) {
    let _ = SPARE_GROUPS.try_with(|spare| {
        let mut spare = spare.borrow_mut();
        if spare.len() < spare.capacity() {
            spare.push(group);
        } else if spare.capacity() == 0 {
            first_spare_group(&mut spare, group);
        }
    });
}

/// Makes the room of this thread's list of spare groups as it keeps its
/// first, and keeps it: none under the heap's check, which a group's stale
/// use is to fault for. Apart, as it is once a thread.
#[cold]
#[inline(never)]
#[allow(clippy::vec_box)]
fn first_spare_group(spare: &mut Vec<Box<GroupObject>>, group: Box<GroupObject>) {
    if !crate::heap::checked::on() {
        spare.reserve_exact(SPARE_GROUPS_KEPT);
        spare.push(group);
    }
}

/// How many groups a thread keeps, and the most entries a kept one has room for.
const SPARE_GROUPS_KEPT: usize = 8;

/// Whether this thread has a list for them.
#[cfg(test)]
pub(crate) fn keeps_groups() -> bool {
    SPARE_GROUPS.with(|spare| spare.borrow().capacity() > 0)
}
const KEPT_ENTRIES: usize = 1024;

/// `group.add(job)`: the group takes over the join's reference, which the
/// caller retained for it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_group_add(group: *mut GroupObject, join: *mut JoinObject, fallible: u8) {
    unsafe {
        let g = &mut *group;
        lock_alone(&g.lock);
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
        deliver_all(woken);
    }
}

/// Records that the task at `index` finished; called under its join's
/// lock. Returns the claim to deliver, if a task waits.
pub(super) unsafe fn group_completed(group: *mut GroupObject, index: usize) -> Option<Claim> {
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
        if (*join).panic.is_some() {
            g.panics += 1;
        } else if (*join).empty {
            g.empty += 1;
        } else if g.entries[index].fallible && *(*join).result != 0 {
            g.errors += 1;
        }
        let woken = g.waiter.take().and_then(|(wait, i)| (*wait).claim(i));
        unlock(&g.lock);
        woken
    }
}

/// Waits, with the group locked, until a task finishes; returns locked,
/// and false if the waiting task is cancelled. `kind` says whether it waits
/// for every task (`GROUP`) or for the next (`GROUP_NEXT`).
pub(super) unsafe fn group_block(g: &mut GroupObject, kind: u8) -> bool {
    let wait = Wait::new();
    g.waiter = Some((Arc::as_ptr(&wait), 0));
    unlock(&g.lock);
    let fired = blocked_in(kind, g as *const GroupObject as usize, || wait.block_on_task());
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
        lock_alone(&g.lock);
        let count = g.left;
        unlock(&g.lock);
        count as i64
    }
}

/// Takes the next finished result into `out`, with the group locked:
/// `Some(true)` when there was one, `Some(false)` when no task is left, and
/// `None` when it must wait. A task that ended in a panic gives it in
/// `gave`, to go on once the group is unlocked, and `Some(false)`: no
/// value of zeros for it (language 15.9).
pub(super) unsafe fn group_try_next(g: &mut GroupObject, out: *mut u8, gave: &mut Gave) -> Option<bool> {
    if g.left == 0 {
        return Some(false);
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
            *gave = unsafe { take(join, out) };
            return Some(matches!(gave, Gave::Value));
        }
    }
}

/// `group.next()`: moves the result of the next task to finish into `out`
/// and returns 1, or returns 0 when no task is left, or with the panic of
/// that task, which goes on here.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_group_next(group: *mut GroupObject, out: *mut u8) -> u8 {
    unsafe {
        let g = &mut *group;
        let mut stopped = stops();
        lock_alone(&g.lock);
        let mut gave = Gave::Value;
        loop {
            if !stopped && let Some(found) = group_try_next(g, out, &mut gave) {
                unlock(&g.lock);
                gave.go_on();
                return found as u8;
            }
            if stopped || !group_block(g, GROUP_NEXT) {
                unlock(&g.lock);
                crate::panics::start_noted();
                return 0;
            }
            stopped = stops_here();
        }
    }
}

/// The first part of `group.wait()` and `group.waitOrCancel()`: waits
/// until every task finished or, with `on_error`, one finished with an
/// error, which cancels the others; returns the index of that task, -1, or
/// -2 if the waiting task is cancelled. A task that ended in a panic ends
/// the wait, `waitOrCancel()`'s after cancelling the others, and its panic
/// goes on here (language 15.9): -2, as the code unwinds; one among the
/// tasks an error cancelled goes before the error.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_group_settle(group: *mut GroupObject, on_error: u8) -> i64 {
    unsafe {
        let g = &mut *group;
        let mut stopped = stops();
        lock_alone(&g.lock);
        loop {
            if stopped {
                unlock(&g.lock);
                crate::panics::start_noted();
                return -2;
            }
            if g.panics > 0 || (on_error != 0 && g.errors > 0) {
                match g.failed() {
                    (Some(index), _) => {
                        unlock(&g.lock);
                        if on_error != 0 {
                            tondo_rt_group_cancel(group);
                        }
                        return group_panic(group, index);
                    }
                    (None, Some(index)) if on_error != 0 => {
                        unlock(&g.lock);
                        tondo_rt_group_cancel(group);
                        lock(&g.lock);
                        let (panicked, _) = g.failed();
                        unlock(&g.lock);
                        return match panicked {
                            Some(panicked) => group_panic(group, panicked),
                            None => index as i64,
                        };
                    }
                    _ => {}
                }
            }
            if g.empty > 0 {
                unlock(&g.lock);
                given_nothing();
                return -2;
            }
            if g.running == 0 {
                unlock(&g.lock);
                return -1;
            }
            if !group_block(g, GROUP) {
                unlock(&g.lock);
                crate::panics::start_noted();
                return -2;
            }
            stopped = stops_here();
        }
    }
}

/// Gives the panic of the task at `index`, which ended the wait: -2.
unsafe fn group_panic(group: *mut GroupObject, index: usize) -> i64 {
    unsafe {
        let g = &mut *group;
        lock(&g.lock);
        let join = g.take(index);
        unlock(&g.lock);
        if let Some(panic) = (*join).take_panic() {
            Gave::of((*join).delivered, panic).go_on();
        }
        -2
    }
}

/// `group.cancel()`: cancels the tasks still running and waits for them,
/// every task told before any is waited for (11.15), so that none goes on
/// working while another stops.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_group_cancel(group: *mut GroupObject) {
    if crate::panics::alone_cannot("cancels a task") {
        return;
    }
    unsafe {
        let entries = &(*group).entries;
        for entry in entries.iter() {
            let j = &mut *entry.join;
            lock_alone(&j.lock);
            if !j.done {
                cancel_task(j.task);
            }
            unlock(&j.lock);
        }
        for index in 0..(*group).entries.len() {
            cancel_join((&(*group).entries)[index].join);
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
        lock_alone(&g.lock);
        let found = if index >= 0 { Some(index as usize) } else { g.first_left() };
        let Some(index) = found else {
            unlock(&g.lock);
            return 0;
        };
        let join = g.take(index);
        unlock(&g.lock);
        finish(join, true);
        take(join, out).go_on();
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
        // that no wait gave goes on here, as where the join is freed
        // (language 15.9), taken from the join so that it goes on once;
        // once one goes on, the tasks still running are cancelled. A
        // collection waits for none: each task that still runs forgets the
        // group, under the lock it would tell it under, and keeps its join.
        let collecting = cycles::collecting_here();
        for index in 0..(*group).entries.len() {
            let join = (&(*group).entries)[index].join;
            if collecting {
                lock(&(*join).lock);
                (*join).group = std::ptr::null_mut();
                unlock(&(*join).lock);
                tondo_rt_join_release(join);
                continue;
            }
            finish_owned(join);
            if !(*join).delivered
                && let Some(panic) = (*join).take_panic()
            {
                crate::panics::rethrow(panic, false);
            }
            tondo_rt_join_release(join);
        }
        LIVE_OBJECTS.gone_at(group as usize, std::mem::size_of::<GroupObject>());
        let mut group = Box::from_raw(group);
        group.entries.clear();
        // A collection may be there for a shortage, and its thread makes no groups.
        if !collecting && group.entries.capacity() <= KEPT_ENTRIES {
            keep_group(group);
        }
    }
}

// ---------------------------------------------------------------------------
