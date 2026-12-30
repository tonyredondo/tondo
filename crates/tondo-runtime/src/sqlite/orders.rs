//! SQLite in an order of the tasks (testing 8.10), where one thread runs the
//! program. A statement runs there, as a step of its task, and where it waits
//! for a lock that another connection of the program may have, the task gives
//! way. The end of a run wakes it. A lock may also belong to another
//! process, so it checks again on the machine's clock as well.
//!
//! Two waits are still the machine's: for a lock that no transaction of the
//! program explains, as another process's, and those of a connection whose
//! cache others share, which stays on the host's threads: SQLite holds the lock
//! of that cache while it waits, and a task that took the turn could wait for it
//! with the only thread there is.

use super::{PAUSES, Runs};
use crate::tasks::Wait;
use rusqlite::ffi;
use std::ffi::{CStr, c_char};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// A connection of SQLite whose statements run in place, for what SQLite says
/// of one without running anything on it.
#[derive(Clone, Copy, PartialEq)]
struct Handle(*mut ffi::sqlite3);

// SAFETY: only the thread that has the turn uses it, and only that one runs what
// is in `HERE`, so nothing changes the connection meanwhile. It leaves `HERE`,
// under its lock, before the connection closes or a thread that runs beside the
// turn uses it (`beside`).
unsafe impl Send for Handle {}

/// The connections whose statements run in place.
static HERE: Mutex<Vec<Handle>> = Mutex::new(Vec::new());

/// Who waits for a lock that one of them may have.
static WAITING: Mutex<Vec<Arc<Wait>>> = Mutex::new(Vec::new());

fn locked<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(|e| e.into_inner())
}

/// How long a run goes on waiting for a lock.
#[derive(Default)]
pub(super) struct Patience {
    /// When it has its limit, none once it came.
    until: Option<Instant>,
    /// How many of its waits were pauses of the machine's.
    pauses: usize,
}

impl Handle {
    /// The files of its databases, by the names that they have in it: an empty
    /// one for a database in memory. The temporary one, which is its own, is not
    /// among them.
    fn files(self) -> impl Iterator<Item = (*const c_char, &'static CStr)> {
        let name = move |at: i32| Some(unsafe { ffi::sqlite3_db_name(self.0, at) }).filter(|name| !name.is_null());
        let file = move |name: *const c_char| unsafe { ffi::sqlite3_db_filename(self.0, name) };
        let named = (0..).map_while(name).enumerate().filter(|&(at, _)| at != 1).map(|(_, name)| name);
        named.map(move |name| match file(name) {
            file if file.is_null() => (name, c""),
            // SAFETY: SQLite's own, which stays while the database is open, and
            // nothing opens nor closes one while these are looked at.
            file => (name, unsafe { CStr::from_ptr(file) }),
        })
    }

    /// Whether it is in a transaction, or in the middle of a read, of a file
    /// that `other` has open too.
    fn holds_one_of(self, other: Handle) -> bool {
        let in_one = |name| unsafe { ffi::sqlite3_txn_state(self.0, name) } > ffi::SQLITE_TXN_NONE;
        self.files().any(|(name, file)| !file.is_empty() && in_one(name) && other.files().any(|(_, its)| its == file))
    }

    /// Whether another connection may have its cache too. Of a database in
    /// memory that was attached SQLite does not say, so it may.
    fn shares(self) -> bool {
        self.files().enumerate().any(|(at, (_, file))| match file.is_empty() {
            true => at > 0,
            false => (0..)
                .map_while(|key| {
                    let key = unsafe { ffi::sqlite3_uri_key(file.as_ptr(), key) };
                    (!key.is_null()).then(|| unsafe { CStr::from_ptr(key) })
                })
                .any(|key| {
                    key == c"cache" && {
                        let value = unsafe { ffi::sqlite3_uri_parameter(file.as_ptr(), key.as_ptr()) };
                        !value.is_null() && unsafe { CStr::from_ptr(value) } == c"shared"
                    }
                }),
        })
    }
}

/// Whether this is an order of the tasks and `path` names no cache that others
/// may share, so that the connection is opened in place.
pub(super) fn opens_here(path: &str) -> bool {
    crate::tasks::deterministic()
        && !crate::tasks::current().is_null()
        && !beside()
        && !(path.starts_with("file:") && path.contains("cache"))
}

/// Has the statements of the connection of `runs`, just opened in place, run
/// there too.
pub(super) fn opened_here(db: *mut ffi::sqlite3, runs: &Runs) {
    if !Handle(db).shares() {
        locked(&HERE).push(Handle(db));
        runs.here.store(db, Ordering::Relaxed);
    }
}

/// Does `run` in place on the connection of `runs`, after which whoever waits
/// for a lock may have it. A connection that attached a cache that others share
/// runs on the host's threads from there on.
pub(super) fn runs<R>(runs: &Runs, run: impl FnOnce() -> R) -> R {
    crate::cycles::none_collecting("a statement of SQLite runs");
    let out = run();
    if Handle(runs.here.load(Ordering::Relaxed)).shares() {
        leaves(runs);
    }
    lets_go();
    out
}

/// Whether this thread runs beside the one that has the turn, as one of C's does
/// in its call's first stretch. Recording or replaying, one thread at a time runs
/// the program there too, and off the turn its wait would hold the others.
fn beside() -> bool {
    crate::tasks::is_beside() && !crate::replay::on()
}

/// Whether this thread has the turn. A connection used beside it, which the one
/// that has it may look at, runs on the host's threads from there on.
pub(super) fn has_the_turn(runs: &Runs) -> bool {
    let has = !beside();
    if !has {
        leaves(runs);
        lets_go();
    }
    has
}

/// The connection is about to close, or to run elsewhere.
pub(super) fn leaves(runs: &Runs) {
    let db = runs.here.swap(std::ptr::null_mut(), Ordering::Relaxed);
    if !db.is_null() {
        locked(&HERE).retain(|&here| here != Handle(db));
    }
}

/// Tells those who wait for a lock that one may be free.
pub(super) fn lets_go() {
    let waiting = std::mem::take(&mut *locked(&WAITING));
    waiting.into_iter().for_each(|wait| _ = Wait::fire(wait, 0));
}

/// `Runs::waits` of a statement that runs in place. Its limit is the machine's
/// time since the first of its `tries`, whatever it waited for since.
pub(super) fn waits(runs: &Runs, tries: usize, interruptible: bool) -> Option<bool> {
    let db = Handle(runs.here.load(Ordering::Relaxed));
    let (until, pauses) = {
        let mut patience = locked(&runs.patience_here);
        if tries == 0 {
            let whole = Duration::from_millis(runs.patience.load(Ordering::Relaxed));
            *patience = Patience { until: (!whole.is_zero()).then(|| Instant::now() + whole), pauses: 0 };
        }
        (patience.until, patience.pauses)
    };
    let Some(until) = until else { return Some(false) };
    // The text that runs attached such a cache, whose lock it may hold: nobody
    // else has the turn meanwhile.
    let shares = db.shares();
    // It waits before it looks, as a thread of C's may let go between the two.
    let wait = Wait::new();
    locked(&WAITING).push(wait.clone());
    if !shares && locked(&HERE).iter().any(|&other| other != db && other.holds_one_of(db)) {
        // A reader here can have the same file open as a writer in
        // another process. Nothing wakes us when that writer lets go.
        // Retry at SQLite's longest pause, keeping the original limit.
        let pause = Duration::from_millis(PAUSES[PAUSES.len() - 1]);
        let retry = until.min(Instant::now() + pause);
        let fired = crate::tasks::blocks_until(&wait, until, retry, interruptible);
        if fired != Some(true) {
            locked(&WAITING).retain(|each| !Arc::ptr_eq(each, &wait));
            fired?;
            // At the limit one last try remains, even if the worker
            // came back late from a shorter pause.
            if retry == until || Instant::now() >= until {
                locked(&runs.patience_here).until = None;
            }
        }
    } else {
        locked(&WAITING).retain(|each| !Arc::ptr_eq(each, &wait));
        wait.leave();
        let pause = runs.pause(pauses).min(until.saturating_duration_since(Instant::now()));
        if pause.is_zero() {
            return Some(false);
        }
        if interruptible && crate::tasks::stops() {
            return None;
        }
        locked(&runs.patience_here).pauses += 1;
        match shares {
            true => std::thread::sleep(pause),
            false => crate::io::host(true, || std::thread::sleep(pause)),
        }
    }
    // What it does next is a step of its own, of what is outside the program.
    crate::tasks::tondo_rt_outside();
    // A wake grants a retry, never the lock. A deadline that passed
    // during the last pause still comes before that retry.
    if interruptible && crate::tasks::stops() { None } else { Some(true) }
}
