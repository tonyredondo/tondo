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
    use super::{AtomicBool, Ordering, STARTED};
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

    /// Deletes it as the copy goes, and not at the stop, as std would go on using it in the
    /// next life of the copy.
    #[cfg_attr(tondo_staticlib, used, unsafe(link_section = ".fini_array"))]
    #[cfg_attr(not(tondo_staticlib), allow(dead_code))]
    static GOES: extern "C" fn() = goes;

    extern "C" fn goes() {
        if let Some(key) = KEY.load(Ordering::Acquire).checked_sub(1)
            && !STARTED.load(Ordering::SeqCst)
        {
            unsafe { libc::pthread_key_delete(key) };
        }
    }
}
