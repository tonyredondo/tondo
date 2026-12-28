//! A library's runtime (toolchain 7.7): it starts at the first call from C,
//! and `<name>_stop` ends it, after which the library can be unloaded and
//! nothing of the process points into its code. Until then the library
//! holds itself loaded, as a `dlclose` of it would leave its threads, its
//! handlers of signals and what it registered for the end of the process
//! pointing at nothing.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// Set from the first call until `<name>_stop`.
static STARTED: AtomicBool = AtomicBool::new(false);

/// Set while `<name>_stop` runs: a call that comes meanwhile waits for the
/// end, and starts the runtime again (`running`).
static STOPS: AtomicBool = AtomicBool::new(false);

/// What a start and an end do, one at a time: whether the compiled code
/// gave its tables, which stay, and the handle that holds the library
/// loaded while it runs.
static STATE: Mutex<State> = Mutex::new(State { tables: false, held: 0 });

struct State {
    tables: bool,
    held: usize,
}

/// Whether the runtime runs and no stop has begun. A call from C counts
/// itself (`FOREIGN_CALLS`) before it reads this, and a stop marks itself
/// before it waits for the calls counted, all sequentially consistent:
/// either the stop waits for the call, or the call sees the stop and waits
/// for its end (`start_library`). The mark is read first. A call that finds
/// it clear read it before the stop marked itself, and that stop waits for
/// it, or after a stop cleared it, which cleared `STARTED` before, so that
/// the call finds the runtime stopped. Read the other way, a call could
/// read `STARTED` before a stop ended and the mark after, and run on the
/// runtime that stop ended (testing/models/tests/library_stop.to).
pub(crate) fn running() -> bool {
    !STOPS.load(Ordering::SeqCst) && STARTED.load(Ordering::SeqCst)
}

/// Starts a library at the first call from C, and at the first after its
/// end, once a stop that runs ends: the runtime reads its settings and the
/// compiled code hands it its tables. What the library wrote and did not
/// deliver yet goes out when the process ends, or when the library ends.
pub(crate) fn start_library(start: crate::compiled::Start) {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if STARTED.load(Ordering::Acquire) {
        return;
    }
    if !state.tables {
        crate::LIBRARY.store(true, Ordering::Relaxed);
        crate::config::config();
        crate::regions::checked::start();
        #[cfg(tondo_staticlib)]
        crate::meta::start();
        crate::diagnostics::start();
        unsafe { start.call() };
        state.tables = true;
    } else {
        crate::diagnostics::start_again();
        crate::server::copy_again();
    }
    // Held since its last life, when that one left a handler.
    if state.held == 0 {
        state.held = hold_loaded();
    }
    extern "C" fn flush(_: *mut u8) {
        crate::flush_stdout();
    }
    crate::at_exit(flush);
    STARTED.store(true, Ordering::Release);
}

/// A handle of the library itself, which keeps it loaded, or 0.
fn hold_loaded() -> usize {
    let mut found: libc::Dl_info = unsafe { std::mem::zeroed() };
    let address = &STARTED as *const AtomicBool as *const libc::c_void;
    if unsafe { libc::dladdr(address, &mut found) } == 0 || found.dli_fname.is_null() {
        return 0;
    }
    unsafe { libc::dlopen(found.dli_fname, libc::RTLD_NOW | libc::RTLD_NOLOAD) as usize }
}

/// `<name>_stop`: ends the library's runtime. Its tasks stop at their next
/// wait and run their `defer`s, every thread it started ends, the handlers
/// of signals it installed give way to those there were, and what it left
/// for the end of the process runs now. A call in progress on another
/// thread finishes first. Nothing when it is not running, or when a task
/// of its own asks.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_library_stop() {
    if !crate::tasks::current().is_null() {
        return;
    }
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if !STARTED.load(Ordering::Acquire) {
        return;
    }
    STOPS.store(true, Ordering::SeqCst);
    crate::tasks::stop_runtime();
    crate::trace::give_back_handlers();
    crate::shared::flush();
    // What it registered for the end of the process runs now; glibc and
    // macOS then forget it, which musl does not need, as it never unloads.
    crate::run_at_exit();
    unsafe extern "C" {
        fn __cxa_finalize(image: *mut u8);
    }
    unsafe { __cxa_finalize(crate::image()) };
    // And what C registered under the image's own handle, as mimalloc's
    // handler of `fork`, which C's start files remove as the image goes,
    // and an image that Tondo linked has none of.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            static __dso_handle: u8;
        }
        unsafe { __cxa_finalize(&raw const __dso_handle as *mut u8) };
    }
    STARTED.store(false, Ordering::Release);
    STOPS.store(false, Ordering::SeqCst);
    // A handler that stays needs its code.
    let held = if crate::handlers::stays() { 0 } else { std::mem::take(&mut state.held) };
    drop(state);
    if held != 0 {
        unsafe { libc::dlclose(held as *mut libc::c_void) };
    }
}

/// The key of POSIX threads that Rust's std makes in each copy of a library, at the first
/// thread it starts or gives a handle of, for what a thread drops as it ends: std never
/// deletes it, and a process has 1024. Only glibc unloads a library with thread-local
/// variables, so elsewhere a process has the one.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub(crate) mod std_key {
    use super::{AtomicBool, Ordering};
    use std::sync::atomic::AtomicU32;

    /// The key and one more, or 0.
    static KEY: AtomicU32 = AtomicU32::new(0);
    static LOOKED: AtomicBool = AtomicBool::new(false);
    /// `PTHREAD_KEYS_MAX`.
    const KEYS: usize = 1024;

    /// Finds it, on the first thread that a library's runtime starts: the one that comes to
    /// hold 1 as std gives the thread its handle. One that held it before is another's, as
    /// that of a tool in the process that marks each new thread, or of its own std; and where
    /// not one alone is new, none is taken, as a key left is better than another's deleted.
    /// What other threads do meanwhile does not show here: each has values of its own.
    pub(crate) fn find() {
        if !crate::library() || LOOKED.swap(true, Ordering::Relaxed) {
            return;
        }
        let holds = |key: usize| unsafe { libc::pthread_getspecific(key as u32) } as usize == 1;
        let before: [bool; KEYS] = std::array::from_fn(holds);
        drop(std::thread::current());
        let mut new = (0..KEYS).filter(|&key| holds(key) && !before[key]);
        if let (Some(key), None) = (new.next(), new.next()) {
            KEY.store(key as u32 + 1, Ordering::Release);
        }
    }

    /// Deletes it as the copy goes (`unloaded`), and not at the stop, as std would go on
    /// using it in the next life of the copy.
    #[cfg(tondo_staticlib)]
    pub(super) fn delete() {
        if let Some(key) = KEY.load(Ordering::Acquire).checked_sub(1) {
            unsafe { libc::pthread_key_delete(key) };
        }
    }
}

/// The system unloads the library: a copy whose runtime has ended gives all the memory of
/// its heap back, and std's key, as nobody has them any more, nor would find them. At the
/// end of the process it does not, stopped or not: threads of the host's that called it may
/// still run then, and end, or call it, with the heap in use. Other systems unload no
/// library that has thread-local variables.
#[cfg(all(any(tondo_staticlib, test), target_os = "linux", target_env = "gnu"))]
mod unloaded {
    use std::ffi::{CStr, c_int, c_void};

    /// `mi_option_destroy_on_exit`, in `mimalloc.h`.
    const DESTROY_ON_EXIT: c_int = 22;

    /// It runs before mimalloc's own, which has a priority and so comes last.
    #[cfg(tondo_staticlib)]
    #[used]
    #[unsafe(link_section = ".fini_array")]
    static GOES: extern "C" fn() = goes;

    #[cfg(tondo_staticlib)]
    extern "C" fn goes() {
        unsafe extern "C" {
            fn mi_option_set_enabled(option: c_int, on: bool);
        }
        if crate::library() && !super::STARTED.load(std::sync::atomic::Ordering::SeqCst) && by_dlclose() {
            super::std_key::delete();
            unsafe { mi_option_set_enabled(DESTROY_ON_EXIT, true) };
        }
    }

    /// Whether a destructor that runs on this thread does so for a `dlclose`, and not for
    /// the end of the process: which of `dlclose` and `exit` called it, as glibc has no
    /// other word for it. Where the stack says neither, the memory stays.
    fn by_dlclose() -> bool {
        unsafe extern "C" {
            fn _Unwind_Backtrace(each: extern "C" fn(*mut c_void, *mut bool) -> c_int, found: *mut bool) -> c_int;
            fn _Unwind_GetIP(context: *mut c_void) -> usize;
        }
        extern "C" fn each(context: *mut c_void, found: *mut bool) -> c_int {
            const GOES_ON: c_int = 0;
            const STOPS: c_int = 5;
            let mut at: libc::Dl_info = unsafe { std::mem::zeroed() };
            // Of the call, not of what follows it, which another function may be.
            let call = unsafe { _Unwind_GetIP(context) }.wrapping_sub(1) as *const c_void;
            if unsafe { libc::dladdr(call, &mut at) } == 0 || at.dli_sname.is_null() {
                return GOES_ON;
            }
            let name = unsafe { CStr::from_ptr(at.dli_sname) };
            unsafe { *found = name == c"dlclose" };
            if name == c"dlclose" || name == c"exit" { STOPS } else { GOES_ON }
        }
        let mut found = false;
        unsafe { _Unwind_Backtrace(each, &mut found) };
        found
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn the_option_is_mimallocs() {
            let header = include_str!("../../../vendor/libmimalloc-sys/c_src/mimalloc/v3/include/mimalloc.h");
            let options = header.split("typedef enum mi_option_e {").nth(1).unwrap();
            let mut names = options.lines().map(str::trim).filter(|line| line.starts_with("mi_option_"));
            let at = names.position(|line| line.starts_with("mi_option_destroy_on_exit,"));
            assert_eq!(at, Some(super::DESTROY_ON_EXIT as usize));
            assert!(!super::by_dlclose());
        }
    }
}
