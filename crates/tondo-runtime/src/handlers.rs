//! How the handlers of signals of several libraries of Tondo in one process
//! come out, in any order (toolchain 7.7). One that ends finds its own in
//! place, or under another library's, which keeps it as the one there was
//! before: by an entry that each publishes, it asks that library to keep the
//! one before its own instead. A handler of somebody else's over it may keep
//! it too, and nobody can tell: then it stays, with its library loaded, and
//! only passes each signal on.

use std::ffi::c_void;
use std::sync::TryLockError;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

/// The signals whose handler a library's end left in place, a bit each, and
/// the handler there was before each.
static LEFT: AtomicU32 = AtomicU32::new(0);
static BEFORE: [AtomicUsize; 32] = [const { AtomicUsize::new(0) }; 32];

/// Whether the last end left a handler, so that the library stays loaded.
pub(crate) fn stays() -> bool {
    LEFT.load(Ordering::SeqCst) != 0
}

/// Whether the last end left the handler of `signal`.
pub(crate) fn left(signal: i32) -> bool {
    LEFT.load(Ordering::SeqCst) & (1 << signal) != 0
}

/// Whether a library's handler of `signal`, which it `put` in this life or
/// which its last end left, serves again from where it is: in place, or under
/// another's, which over it would take out at its end. Not where nobody's is
/// in place any more.
pub(crate) fn serves_again(signal: i32, put: bool) -> bool {
    let left = LEFT.fetch_and(!(1 << signal), Ordering::SeqCst) & (1 << signal) != 0;
    (put || left) && ![libc::SIG_DFL, libc::SIG_IGN].contains(&in_place(signal))
}

/// Whether the handler `ours` of `signal`, which is not of faults, was left,
/// and so the signal was passed to the one before it.
pub(crate) unsafe fn passed(signal: i32, ours: usize, info: *mut libc::siginfo_t, context: *mut c_void) -> bool {
    if !left(signal) {
        return false;
    }
    match BEFORE[signal as usize].load(Ordering::SeqCst) {
        libc::SIG_IGN => {}
        // What the system does by itself; but not under another's, which
        // took the signal, and would have called nobody here.
        libc::SIG_DFL if in_place(signal) == ours => unsafe {
            libc::signal(signal, libc::SIG_DFL);
            libc::raise(signal);
        },
        libc::SIG_DFL => {}
        handler => unsafe { call(handler, signal, info, context) },
    }
    true
}

/// Calls the host's `handler`; one that takes the signal alone ignores the rest.
pub(crate) unsafe fn call(handler: usize, signal: i32, info: *mut libc::siginfo_t, context: *mut c_void) {
    let handler: extern "C" fn(i32, *mut libc::siginfo_t, *mut c_void) = unsafe { std::mem::transmute(handler) };
    handler(signal, info, context);
}

/// The address of the handler of `signal`.
pub(crate) fn in_place(signal: i32) -> usize {
    unsafe {
        let mut current: libc::sigaction = std::mem::zeroed();
        libc::sigaction(signal, std::ptr::null(), &mut current);
        current.sa_sigaction
    }
}

/// At a library's end: takes its handler `ours` of `signal` out, where
/// `before` was there before it. Whether it did; otherwise it only passes
/// signals on from now on.
pub(crate) fn leave(signal: i32, ours: usize, before: &libc::sigaction) -> bool {
    // Again while another library changes its own.
    for _ in 0..16 {
        let top = in_place(signal);
        let out = match top {
            // Nobody's is over it: the host took it out.
            libc::SIG_DFL | libc::SIG_IGN => true,
            _ if top == ours => unsafe { libc::sigaction(signal, before, std::ptr::null_mut()) == 0 },
            _ => match ask(top, signal, ours, before) {
                TAKEN => true,
                0 if in_place(signal) == top => break,
                _ => false,
            },
        };
        if out {
            LEFT.fetch_and(!(1 << signal), Ordering::SeqCst);
            return true;
        }
        std::thread::yield_now();
    }
    BEFORE[signal as usize].store(before.sa_sigaction, Ordering::SeqCst);
    LEFT.fetch_or(1 << signal, Ordering::SeqCst);
    false
}

/// The form of what `tondo_library_handlers` takes and answers: asked in one
/// it does not know, it answers 0, and changes nothing.
const VERSION: u32 = 1;
/// It keeps the handler that it wrote in `under`, not the one asked for.
const UNDER: i32 = 1;
/// It kept the one asked for, and keeps the one before it from now on.
const TAKEN: i32 = 2;
/// Its handlers change now.
const BUSY: i32 = 3;

/// The entry of the program of Tondo that loaded this library, or 0, as the
/// system finds it in no executable (`loaded_by_program`).
static PROGRAMS: AtomicUsize = AtomicUsize::new(0);

/// Tells the library of Tondo that this program just loaded where the
/// program's own entry is, by the library's, for the signal 0.
pub(crate) unsafe fn loaded_by_program(library: *mut c_void) {
    unsafe {
        let entry = libc::dlsym(library, c"tondo_library_handlers".as_ptr());
        if !entry.is_null() && !crate::library() {
            let own = tondo_library_handlers as *const () as usize;
            std::mem::transmute::<*mut c_void, Entry>(entry)(VERSION, 0, own, std::ptr::null(), std::ptr::null_mut());
        }
    }
}

type Entry = unsafe extern "C" fn(u32, i32, usize, *const libc::sigaction, *mut usize) -> i32;

/// Asks the libraries of Tondo from the one of the handler `top` down to keep
/// `before` where they keep `ours`: `TAKEN`, `BUSY`, or 0 when one of the
/// handlers is a stranger's.
fn ask(top: usize, signal: i32, ours: usize, before: &libc::sigaction) -> i32 {
    let mut over = top;
    // Handlers put twice could make a ring.
    for _ in 0..1024 {
        let mut under = 0;
        match unsafe { ask_one(over as *const c_void, signal, ours, before, &mut under) } {
            UNDER => over = under,
            answer => return answer,
        }
    }
    0
}

/// Asks the library that has the code at `over`, held loaded meanwhile. Its
/// file finds it, with `RTLD_LOCAL` too; but not one in another namespace
/// (`dlmopen`), nor the executable, unless it is the program of Tondo that
/// loaded this library: those are strangers.
unsafe fn ask_one(over: *const c_void, signal: i32, ours: usize, before: &libc::sigaction, under: &mut usize) -> i32 {
    let image = |address: *const c_void| unsafe {
        let mut found: libc::Dl_info = std::mem::zeroed();
        (libc::dladdr(address, &mut found) != 0 && !found.dli_fname.is_null()).then_some(found)
    };
    let Some(found) = image(over) else { return 0 };
    let same = |address| image(address).is_some_and(|image| image.dli_fbase == found.dli_fbase);
    let programs = PROGRAMS.load(Ordering::SeqCst) as *const c_void;
    *under = over as usize;
    unsafe {
        if !programs.is_null() && same(programs) {
            return std::mem::transmute::<*const c_void, Entry>(programs)(VERSION, signal, ours, before, under);
        }
        let handle = libc::dlopen(found.dli_fname, libc::RTLD_NOW | libc::RTLD_NOLOAD);
        if handle.is_null() {
            return 0;
        }
        let entry = libc::dlsym(handle, c"tondo_library_handlers".as_ptr());
        // `dlsym` finds that of a library it depends on too.
        let answer = match !entry.is_null() && same(entry) {
            true => std::mem::transmute::<*mut c_void, Entry>(entry)(VERSION, signal, ours, before, under),
            false => 0,
        };
        libc::dlclose(handle);
        answer
    }
}

/// What another library of Tondo calls as it ends: where this one's handler
/// of `signal` is right over `handler`, it is over `before` from now on.
/// It never waits. `under` has the handler that is asked about, which a
/// program looks at: it may have others over it. For the signal 0, `handler`
/// is the entry of the program that loaded this library.
///
/// # Safety
/// `before` is a handler of the signal, and `under` can be read and written.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_library_handlers(
    version: u32,
    signal: i32,
    handler: usize,
    before: *const libc::sigaction,
    under: *mut usize,
) -> i32 {
    if version != VERSION || !(0..32).contains(&signal) {
        return 0;
    }
    if signal == 0 {
        PROGRAMS.store(handler, Ordering::SeqCst);
        return TAKEN;
    }
    // A program's own never call the one before.
    if !crate::library() {
        let own = [crate::signals::caught as *const (), crate::trace::fault as _, crate::recorder::sample as _];
        return if own.contains(&(unsafe { *under } as *const ())) { TAKEN } else { 0 };
    }
    let change = |kept: &mut libc::sigaction| unsafe {
        if kept.sa_sigaction != handler {
            *under = kept.sa_sigaction;
            return UNDER;
        }
        // A handler that runs reads its address, with one load.
        kept.sa_mask = (*before).sa_mask;
        kept.sa_flags = (*before).sa_flags;
        AtomicUsize::from_ptr(&mut kept.sa_sigaction).store((*before).sa_sigaction, Ordering::SeqCst);
        BEFORE[signal as usize].store((*before).sa_sigaction, Ordering::SeqCst);
        TAKEN
    };
    let answer = match signal {
        libc::SIGPROF => crate::recorder::kept(change),
        _ if crate::trace::FAULTS.contains(&signal) => crate::trace::kept(signal, change),
        _ => crate::signals::kept(signal, change),
    };
    // With none kept, it ended since: the one that asks looks again.
    answer.unwrap_or(BUSY)
}

/// The lock of a library's handlers, or none while another thread has it.
pub(crate) fn unless_busy<T>(lock: &std::sync::Mutex<T>) -> Option<std::sync::MutexGuard<'_, T>> {
    match lock.try_lock() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}
