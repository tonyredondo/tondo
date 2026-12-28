//! `tasks.limit(n)` (language 11.17): places that the `within` blocks of
//! one limit share. A task that a block's own task starts, not detached,
//! takes a place in every limit around it, all of them or none, before it
//! is made, and gives each back as it ends. The tasks it starts take none
//! of them: a limit is not inherited.

use super::*;
use crate::native::NativeObject;
use crate::sync::PermitObject;

/// A limit: how many places it has, and, under its lock, how many are
/// taken and the tasks that wait for one.
pub(crate) struct Limit {
    places: usize,
    lock: AtomicBool,
    state: std::cell::UnsafeCell<Places>,
}

struct Places {
    taken: usize,
    waiting: VecDeque<*const Wait>,
}

// Its state is read and changed under its lock alone.
unsafe impl Send for Limit {}
unsafe impl Sync for Limit {}

impl Limit {
    /// Its state, which only the holder of its lock may touch.
    fn places(&self) -> *mut Places {
        self.state.get()
    }

    /// Whether every place is taken, for the holder of its lock.
    fn full(&self) -> bool {
        unsafe { (*self.places()).taken >= self.places }
    }

    /// Gives a place back and wakes the first task that waits for one,
    /// which tries again.
    fn give_back(&self) {
        lock_alone(&self.lock);
        unsafe { (*self.places()).taken -= 1 };
        self.wake_next();
    }

    /// Passes on the wake of a task that will not try again, to the next
    /// task that waits, if a place is still free: the wake was all that
    /// told the others.
    fn pass_on(&self) {
        lock_alone(&self.lock);
        self.wake_next();
    }

    /// Wakes the first task that waits for a place, if one is free, and
    /// lets go of the lock the caller took.
    fn wake_next(&self) {
        let places = unsafe { &mut *self.places() };
        let mut woken = None;
        while places.taken < self.places
            && let Some(wait) = places.waiting.pop_front()
        {
            woken = unsafe { (*wait).claim(0) };
            if woken.is_some() {
                break;
            }
        }
        unlock(&self.lock);
        deliver_all(woken);
    }
}

/// Whether the program made a limit, or a task kept a permit: until then, a
/// `spawn` and a task's end look at nothing else of limits, one load of this.
pub(super) static USED: AtomicBool = AtomicBool::new(false);

fn limit_of<'a>(object: *mut NativeObject) -> &'a Limit {
    crate::native::get::<Limit>(object).unwrap_or_else(|| runtime_fault("a tasks.Limit that is none"))
}

/// `tasks.limit(places)`: a limit with that many places, on the heap, as
/// tasks and blocks share it.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_tasks_limit(places: i64) -> *mut NativeObject {
    let limit = Limit {
        places: places.max(1) as usize,
        lock: AtomicBool::new(false),
        state: std::cell::UnsafeCell::new(Places { taken: 0, waiting: VecDeque::new() }),
    };
    USED.store(true, Ordering::Relaxed);
    crate::native::new(limit)
}

/// What a task holds of limits: the `within tasks.limit(...)` blocks it
/// runs, innermost last, each of whose places the tasks it starts take;
/// and what it holds until it has ended: the places of the limits around the
/// `spawn` that started it, and the permits it kept.
#[derive(Default)]
pub(crate) struct Limits {
    entered: Vec<*mut NativeObject>,
    held: Vec<*mut NativeObject>,
    permits: Vec<*mut PermitObject>,
}

/// `keep(permit)` of `std.internal.tasks`: the running task holds `permit`,
/// which it takes over, until it has ended. One that its body holds goes back
/// as the body unwinds, before the panic it ends with has reached its
/// `recover`: who took that permit would go on as if the task had ended well.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_permit_keep(permit: *mut PermitObject) {
    let task = unsafe { current().as_mut() }.unwrap_or_else(|| runtime_fault("a permit that no task keeps"));
    USED.store(true, Ordering::Relaxed);
    limits_of(task).permits.push(permit);
}

/// The limits of the running task, made with the first thing they hold.
fn limits_of(task: &mut Task) -> &mut Limits {
    if task.limits.is_null() {
        task.limits = Box::into_raw(Box::default());
    }
    unsafe { &mut *task.limits }
}

/// The start of `within limit { ... }` in the running task: the tasks the
/// block starts take a place of it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_tasks_limit_enter(limit: *mut NativeObject) {
    let Some(task) = (unsafe { current().as_mut() }) else { return };
    unsafe { crate::native::retain(limit) };
    limits_of(task).entered.push(limit);
}

/// The end of the innermost `within limit { ... }`, however it is left.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_tasks_limit_leave() {
    let Some(task) = (unsafe { current().as_mut() }) else { return };
    if let Some(limit) = unsafe { task.limits.as_mut() }.and_then(|limits| limits.entered.pop()) {
        unsafe { crate::native::tondo_rt_native_release(limit) };
    }
}

/// The places of the new task, null when it needs none. Only an
/// interrupted wait gives `None`: there must be no new task then.
#[inline(never)]
pub(super) fn take_places() -> Option<*mut Limits> {
    if let Some(task) = unsafe { current().as_ref() }
        && !task.detaching
        && let Some(limits) = unsafe { task.limits.as_ref() }
        && !limits.entered.is_empty()
    {
        return taken(limits.entered.clone()).map(Box::into_raw);
    }
    Some(std::ptr::null_mut())
}

/// One place of every distinct limit the task runs within, all or none,
/// in one step under the locks of all of them. While one is full it takes
/// none, so that two tasks whose blocks nest the same limits in other
/// orders cannot wait for each other; nor can they go on for ever taking
/// one each and giving it back, which a place taken before the next limit
/// is looked at would let them. It waits for the first that is full and
/// tries again unless a deadline, cancellation or alarm ended the wait, and
/// with all of them taken still gives them back if one came meanwhile
/// (`refused`).
#[inline(never)]
fn taken(mut limits: Vec<*mut NativeObject>) -> Option<Box<Limits>> {
    // Two callers may have entered the same limit. Keep both entries
    // on the scope stack, but take and give back just one place. Compact
    // the copy once, in order of entry, even if admission has to retry.
    let mut distinct = 0;
    for i in 0..limits.len() {
        let object = limits[i];
        if !limits[..distinct].contains(&object) {
            limits[distinct] = object;
            distinct += 1;
        }
    }
    limits.truncate(distinct);
    // Their locks are taken in the order of their addresses, which is the
    // same in every task.
    let mut sorted = Vec::new();
    if limits.len() > 1 {
        sorted.clone_from(&limits);
        sorted.sort_unstable();
    }
    let locks = if sorted.is_empty() { &limits } else { &sorted };
    // The limit whose place, given back, woke the task: until the task
    // takes that place or gives it back, the wake was all that told the
    // limit's other waiters.
    let mut woken: Option<*mut NativeObject> = None;
    // Whether it waited for a place, under the deadline it had then.
    let mut waited = false;
    loop {
        // A task that must stop stops here before it takes a place, as a
        // receive does before it takes a value (11.15, 11.17): at the
        // spawn, and woken, when it still waits for a place, with the wake
        // passed on to the next task that waits.
        if stops() {
            if let Some(woke) = woken {
                limit_of(woke).pass_on();
            }
            return None;
        }
        apart();
        locks.iter().for_each(|&each| lock(&limit_of(each).lock));
        let full = limits.iter().copied().find(|&each| limit_of(each).full());
        if let Some(object) = full {
            // A place that woke it and that it does not take, as another
            // limit is full, goes to the next task that waits for it, before
            // this one waits elsewhere.
            if let Some(woke) = woken.take()
                && woke != object
            {
                locks.iter().for_each(|&each| unlock(&limit_of(each).lock));
                limit_of(woke).pass_on();
                continue;
            }
            let limit = limit_of(object);
            let wait = Wait::new();
            unsafe { (*limit.places()).waiting.push_back(Arc::as_ptr(&wait)) };
            locks.iter().for_each(|&each| unlock(&limit_of(each).lock));
            let fired = blocked_in(PLACE, object as usize, || wait.block_on_task());
            if fired == CANCELLED {
                lock(&limit.lock);
                unsafe { (*limit.places()).waiting.retain(|&w| w != Arc::as_ptr(&wait)) };
                unlock(&limit.lock);
                return None;
            }
            woken = Some(object);
            waited = true;
            super::stalls::here(super::stalls::Point::Woken);
            continue;
        }
        for &each in &limits {
            unsafe { (*limit_of(each).places()).taken += 1 };
        }
        locks.iter().for_each(|&each| unlock(&limit_of(each).lock));
        // Every one taken: the new task may start, unless what ends a wait
        // came while the task took them, which it gives back, each to the
        // next task that waits for it.
        super::stalls::here(super::stalls::Point::Place);
        if refused(waited) {
            limits.iter().for_each(|&taken| limit_of(taken).give_back());
            return None;
        }
        // The task keeps a reference to each.
        for &object in &limits {
            unsafe { crate::native::retain(object) };
        }
        return Some(Box::new(Limits { held: limits, ..Limits::default() }));
    }
}

/// Whether a spawn that took its places starts no task: its task must
/// stop now (11.15), as it may have come to between the first take and the
/// last; or the spawn waited, and the deadline of the wait passed before
/// it took them (11.17). The wake of a place claimed that wait first, and
/// its deadline's timer then claimed nothing, so the clock alone says so,
/// in a `defer` too, whose waits a passed deadline ends. A cancelled
/// task's `defer` without a `within` still takes places that were free,
/// as it does what needs no wait.
fn refused(waited: bool) -> bool {
    if stops() {
        return true;
    }
    if !waited {
        return false;
    }
    let Some(task) = (unsafe { current().as_mut() }) else { return false };
    let late = task.nearest_to_stop().filter(|&level| deadline_now(task.clock) >= task.withins[level].at);
    // As after a wait that the deadline ended (`Wait::parked`).
    if let Some(stop) = late.and_then(|level| task.wait_stops(task.deadline(level))) {
        task.is_told_to(stop);
    }
    task.told.is_some()
}

/// Gives back the places and the permits a task that ends holds, and lets go
/// of the limits it ran within that unwinding left: nothing to look at in a
/// program that made no limit and kept no permit.
#[inline(always)]
pub(super) fn give_places(task: &mut Task) {
    if USED.load(Ordering::Relaxed) && !task.limits.is_null() {
        let limits = std::mem::replace(&mut task.limits, std::ptr::null_mut());
        given(*unsafe { Box::from_raw(limits) });
    }
}

#[inline(never)]
fn given(limits: Limits) {
    for object in limits.held {
        limit_of(object).give_back();
        unsafe { crate::native::tondo_rt_native_release(object) };
    }
    for permit in limits.permits {
        unsafe { crate::sync::tondo_rt_permit_release(permit) };
    }
    for object in limits.entered {
        unsafe { crate::native::tondo_rt_native_release(object) };
    }
}

/// What a task waiting for a place waits for, in words: how many places
/// the limit has, all taken.
pub(crate) fn described(object: usize) -> String {
    let limit = limit_of(object as *mut NativeObject);
    format!("a place of a tasks.limit({}), all taken", limit.places)
}
