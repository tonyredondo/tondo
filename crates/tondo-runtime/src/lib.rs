//! Runtime linked into every native Tondo executable.
//!
//! The compiler's build script compiles this file with `rustc` as a staticlib
//! and embeds it; the generated code calls the `tondo_rt_*` symbols below.
//! That interface is private to the compiler and the runtime: nothing here is
//! a stable ABI.

#![allow(clippy::missing_safety_doc)]

use std::alloc::{Layout, alloc, dealloc, handle_alloc_error};
use std::io::Write;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering, fence};

mod arrays;
mod bench;
mod boxes;
mod builder;
mod cbor;
mod civil;
mod client;
mod clock;
mod codec;
mod compiled;
mod compress;
mod config;
mod confined;
mod console;
mod contexts;
mod counters;
mod cpu;
mod crypto;
mod cycles;
mod debugger;
mod descriptors;
mod diagnostics;
mod env;
mod events;
mod files;
mod fs;
mod functions;
mod fuzz;
mod grpc;
mod handlers;
mod heap;
mod http;
mod image;
mod indirect;
mod io;
mod json;
mod labels;
mod library;
mod limits;
mod live;
mod locales;
mod lockorder;
mod logpoints;
mod maps;
mod math;
mod memory;
mod meta;
mod msgpack;
mod native;
mod net;
mod numbers;
mod objects;
mod panics;
mod pipes;
mod poll;
mod pprof;
mod process;
mod profiling;
mod protobuf;
mod quiet;
mod race;
mod recorder;
mod references;
mod reflect;
mod regex;
mod regex_dialect;
mod regions;
mod replay;
mod server;
mod shared;
mod shown;
mod signals;
mod snapshot;
mod sqlite;
#[cfg(all(tondo_staticlib, target_os = "linux"))]
mod start;
mod strings;
mod symbols;
mod sync;
mod tasks;
mod terminal;
mod unwinding;
// The compiler reads templates with the same syntax, and uses the rest.
#[allow(dead_code)]
mod template_syntax;
mod templates;
mod testing;
mod text;
// The compiler reads it too, for the code it makes and the cores it reads.
#[allow(dead_code)]
mod text_layout;
mod time;
mod toml;
mod trace;
mod unloading;
pub(crate) use unloading::{running, start_library};
mod user_cache;
mod yaml;
mod zones;
pub(crate) use arrays::*;
pub(crate) use boxes::*;
pub(crate) use builder::*;
pub(crate) use compiled::{Release, Retain};
pub(crate) use console::*;
pub(crate) use functions::*;
pub(crate) use maps::*;
pub(crate) use panics::{
    PANIC_EXIT_CODE, out_of_bounds, panic_name, panic_with, raise, runtime_fault, tondo_rt_panic, valid_indices,
};
pub(crate) use references::*;
pub(crate) use strings::*;

/// How a native gives a `Result` to the compiled code: 0, with the value
/// stored where `store` puts it, or the code of the error, which says its
/// variant plus one.
pub(crate) fn status<T, E>(result: Result<T, E>, code: impl FnOnce(E) -> i64, store: impl FnOnce(T)) -> i64 {
    match result {
        Ok(value) => {
            store(value);
            0
        }
        Err(error) => code(error),
    }
}

std::thread_local! {
    /// The number the error of a failed call holds, `FsError.Host`'s
    /// system number or a `TooLarge`'s limit, which the compiled code reads
    /// right after the call, on the same thread.
    static ERROR_NUMBER: std::cell::Cell<i64> = const { std::cell::Cell::new(0) };
}

/// Notes the number the error of a failed call holds: never inlined, since
/// the call may have waited for the system and resumed on another thread,
/// whose number the compiled code reads.
#[inline(never)]
pub(crate) fn note_error_number(number: i64) {
    ERROR_NUMBER.set(number);
}

/// The number the error of this thread's last failed call holds.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_error_number() -> i64 {
    ERROR_NUMBER.get()
}

/// A bound of a call's `limits` that the data passed, with the bound: the
/// variant `TooLarge` of its module's error, whose `Display` says the rest
/// (standard library 7.4.1).
#[derive(Debug)]
pub(crate) struct TooLarge(pub(crate) usize);

impl std::fmt::Display for TooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "larger than its limit of {} bytes", self.0)
    }
}

impl std::error::Error for TooLarge {}

/// The error of a read that passed `limit`.
pub(crate) fn too_large(limit: usize) -> std::io::Error {
    std::io::Error::other(TooLarge(limit))
}

/// The bound an error says the data passed, if it is one.
pub(crate) fn limit_passed(error: &std::io::Error) -> Option<usize> {
    error.get_ref().and_then(|inner| inner.downcast_ref::<TooLarge>()).map(|passed| passed.0)
}

// ---------------------------------------------------------------------------
// Process entry
// ---------------------------------------------------------------------------

#[cfg(tondo_staticlib)]
#[global_allocator]
static ALLOCATOR: meta::Counting = meta::Counting;

/// `count` values of `T` in memory of their own, zeroed, which the system
/// gives a page at a time as they are written; null if it has none.
pub(crate) fn zeroed<T>(count: usize) -> *mut T {
    let size = count * std::mem::size_of::<T>();
    let flags = libc::MAP_PRIVATE | libc::MAP_ANON;
    let memory = unsafe { libc::mmap(std::ptr::null_mut(), size, libc::PROT_READ | libc::PROT_WRITE, flags, -1, 0) };
    if memory == libc::MAP_FAILED { std::ptr::null_mut() } else { memory.cast() }
}

/// Set in a library, whose host has its own `main`.
static LIBRARY: AtomicBool = AtomicBool::new(false);

pub(crate) fn library() -> bool {
    LIBRARY.load(Ordering::Relaxed)
}

/// An address in this runtime's image, which names it to `__cxa_atexit`:
/// a library's end runs and forgets what it registered, which is its own.
pub(crate) fn image() -> *mut u8 {
    &LIBRARY as *const AtomicBool as *mut u8
}

/// What runs when the process ends, once: registered with the C library,
/// and kept here too, as a library's end runs it itself, where musl's
/// `__cxa_finalize` runs nothing.
struct AtExit {
    function: extern "C" fn(*mut u8),
    done: AtomicBool,
}

static AT_EXIT: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// Runs `function` when the process ends, or when a library ends before.
pub(crate) fn at_exit(function: extern "C" fn(*mut u8)) {
    // `atexit` is not a symbol of glibc's shared library.
    unsafe extern "C" {
        fn __cxa_atexit(function: extern "C" fn(*mut u8), argument: *mut u8, image: *mut u8) -> i32;
    }
    extern "C" fn once(entry: *mut u8) {
        let _outside = replay::Outside::as_it_ends();
        let entry = unsafe { &*(entry as *const AtExit) };
        if !entry.done.swap(true, Ordering::AcqRel) {
            (entry.function)(std::ptr::null_mut());
        }
    }
    let entry = Box::into_raw(Box::new(AtExit { function, done: AtomicBool::new(false) }));
    AT_EXIT.lock().unwrap_or_else(|e| e.into_inner()).push(entry as usize);
    unsafe { __cxa_atexit(once, entry as *mut u8, image()) };
}

/// At a library's end: what it registered for the end of the process runs
/// now, last first, and not again.
pub(crate) fn run_at_exit() {
    let entries = std::mem::take(&mut *AT_EXIT.lock().unwrap_or_else(|e| e.into_inner()));
    for &entry in entries.iter().rev() {
        let entry = unsafe { &*(entry as *const AtExit) };
        if !entry.done.swap(true, Ordering::AcqRel) {
            (entry.function)(std::ptr::null_mut());
        }
    }
}

/// Runs a program: the `main` the compiler generates for an executable
/// calls it with `tondo_main`, which runs the program's `main` and returns
/// the process exit status, and whether the program `exports` functions for
/// C to call. A library has neither.
#[cfg(tondo_staticlib)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_main(
    tondo_main: unsafe extern "C" fn() -> i32,
    argc: i32,
    argv: *const *const u8,
    exports: bool,
) -> i32 {
    descriptors::open_the_standard();
    unsafe { env::keep_arguments(argc, argv) };
    tasks::EXPORTS.store(exports, Ordering::Relaxed);
    config::config();
    process::children_are_waited_for();
    tasks::started_with();
    regions::checked::start();
    heap::checked::start();
    replay::start();
    meta::start();
    signals::watch();
    diagnostics::start();
    signals::start();
    debugger::start_stopped();
    replay::begin();
    let status = tasks::run_main(tondo_main);
    let status = end_main(status);
    tasks::reported_first();
    tasks::exits_alone();
    status
}

/// What `tondo_rt_main` does once the program's tasks ended, and the status
/// it gives. Never inlined, so that the thread-locals it reads have their
/// addresses taken here, after the calls that run the tasks (toolchain
/// 7.19): this thread runs no task and stays the same one, which the
/// machine code does not show.
#[cfg(tondo_staticlib)]
#[inline(never)]
fn end_main(mut status: i32) -> i32 {
    replay::same_keys();
    if let Some(status) = tasks::ending() {
        tasks::leave(status, tasks::Leaves::Ended);
    }
    // A terminal still taken, as by a task main did not wait for.
    terminal::give_back();
    // Memory the shared collections retired, kept while readers might see it.
    shared::flush();
    if let Some(failure) = finish_stdout()
        && status == 0
    {
        status = failure;
    }
    if let Some(left) = panics::check_leaks() {
        let _ = writeln!(std::io::stderr(), "tondo runtime: {left}");
        return panics::LEAK_EXIT_CODE;
    }
    status
}

/// For a unit test of what is the process's, as the I/O pool, the threads
/// the system gives or a library's end: runs the test `path` alone in a
/// process of its own, killed if it has not ended within two minutes, so
/// that a test that would wait for good fails instead. True in that
/// process, where the test goes on; out of it, false, after `check` read
/// how the process ended and what it wrote on its standard output and
/// error. The process is marked with the test's path, which only that test
/// takes for its own, so that a mark inherited from elsewhere runs no
/// test in place; its standard input is at its end; and a test that ends
/// its process with a fault writes no dump into the user's cache, and
/// leaves no core.
#[cfg(test)]
pub(crate) fn alone_in_process(path: &str, check: impl FnOnce(std::process::ExitStatus, &str, &str)) -> bool {
    alone_reading(path, Some(&[]), check)
}

/// `alone_in_process` with a standard input that gives `bytes`, fewer than
/// a pipe holds, and then its end.
#[cfg(test)]
pub(crate) fn alone_with_input(
    path: &str,
    bytes: &[u8],
    check: impl FnOnce(std::process::ExitStatus, &str, &str),
) -> bool {
    alone_reading(path, Some(bytes), check)
}

/// `alone_in_process` with a standard input that sends nothing and never
/// ends, a pipe this process holds open until that one ended.
#[cfg(test)]
pub(crate) fn alone_with_silent_input(path: &str, check: impl FnOnce(std::process::ExitStatus, &str, &str)) -> bool {
    alone_reading(path, None, check)
}

/// The process of `alone_in_process`, whose standard input gives `input`
/// and then its end, or nothing without end.
#[cfg(test)]
fn alone_reading(path: &str, input: Option<&[u8]>, check: impl FnOnce(std::process::ExitStatus, &str, &str)) -> bool {
    use std::io::{Read, Write};
    use std::process::Stdio;
    if std::env::var_os("TONDO_TEST_ALONE").is_some_and(|alone| alone == path) {
        // A test that ends its process on purpose leaves no core, which a
        // system that keeps them takes seconds and room to keep. Linux
        // notes the crash under a limit of 0 still; a process that cannot
        // be dumped it does not.
        let none = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_CORE, &none) }, 0, "the limit of cores was not set");
        #[cfg(any(target_os = "linux", target_os = "android"))]
        assert_eq!(unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0) }, 0, "the process stayed one to dump");
        return true;
    }
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", path, "--test-threads", "1", "--nocapture"])
        .env("TONDO_TEST_ALONE", path)
        .env("TONDO_DUMP", "off")
        .stdin(if input.is_some_and(<[u8]>::is_empty) { Stdio::null() } else { Stdio::piped() })
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    fn reading(mut pipe: impl Read + Send + 'static) -> std::thread::JoinHandle<String> {
        std::thread::spawn(move || {
            let mut text = Vec::new();
            let _ = pipe.read_to_end(&mut text);
            String::from_utf8_lossy(&text).into_owned()
        })
    }
    let (out, err) = (reading(child.stdout.take().unwrap()), reading(child.stderr.take().unwrap()));
    let mut stdin = child.stdin.take();
    if let Some(bytes) = input
        && let Some(mut given) = stdin.take()
    {
        given.write_all(bytes).unwrap();
    }
    let _silent = stdin;
    // A thread of its own waits for the process, as `common::ended` does;
    // the bound only ends a hang.
    let pid = child.id();
    let (ended, status) = std::sync::mpsc::channel();
    std::thread::spawn(move || ended.send(child.wait()));
    let status = match status.recv_timeout(std::time::Duration::from_secs(120)) {
        Ok(status) => Some(status.unwrap()),
        Err(_) => {
            unsafe { libc::kill(pid as i32, libc::SIGKILL) };
            None
        }
    };
    let (out, err) = (out.join().unwrap(), err.join().unwrap());
    let Some(status) = status else {
        panic!("the test {path} in its own process did not end within 120 s:\n{out}\n{err}");
    };
    check(status, &out, &err);
    false
}

/// Whether a process ended as a fault of the runtime ends it, by `abort`,
/// rather than by a panic of the test or an exit.
#[cfg(test)]
pub(crate) fn aborted(status: std::process::ExitStatus) -> bool {
    use std::os::unix::process::ExitStatusExt;
    status.signal() == Some(libc::SIGABRT)
}

/// `alone_in_process` of a test that passes there and, with `said`, says
/// that on its standard error.
#[cfg(test)]
pub(crate) fn passes_alone(path: &str, said: Option<&str>) -> bool {
    alone_in_process(path, |status, out, err| {
        assert!(
            status.success() && out.contains("1 passed"),
            "the test {path} in its own process failed:\n{out}\n{err}"
        );
        if let Some(said) = said {
            assert!(err.contains(said), "the test {path} did not say {said:?}:\n{err}");
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_compare_by_scalar_order_and_free_at_zero() {
        // Longer than a short text, which counts nothing.
        let a = str_new("abcdefgh".as_bytes());
        let b = str_new("abdefghi".as_bytes());
        unsafe {
            assert_eq!(tondo_rt_str_cmp(a, b), -1);
            assert_eq!(tondo_rt_str_eq(a, a), 1);
            tondo_rt_str_retain(a);
            tondo_rt_str_release(a);
            assert_eq!((*a).rc.load(Ordering::Relaxed), 1);
            tondo_rt_str_release(a);
            tondo_rt_str_release(b);
        }
    }

    /// A short text, in its word, is the text its bytes are in a block:
    /// equal, in the same order and with the same hash, counting nothing.
    #[test]
    fn short_texts_are_the_texts_of_their_bytes() {
        static LONG: strings::Kept<3> = strings::Kept::new(b"abc");
        let (short, long) = (str_new(b"abc"), LONG.get());
        assert!(strings::short(short) && !strings::short(long));
        unsafe {
            assert_eq!(str_bytes(&short), b"abc");
            assert_eq!(tondo_rt_str_eq(short, long), 1);
            assert_eq!(tondo_rt_str_cmp(short, long), 0);
            assert_eq!(tondo_rt_str_cmp(short, str_new(b"abd")), -1);
            assert_eq!(maps::tondo_rt_str_hash(short), maps::tondo_rt_str_hash(long));
            tondo_rt_str_retain(short);
            tondo_rt_str_release(short);
            tondo_rt_str_release(short);
        }
        assert_eq!(str_new(b"abc"), short);
        assert!(!strings::short(str_new(b"abcdefgh")));
    }

    #[test]
    fn builder_formats_scalars() {
        let mut builder = Builder::new(2);
        let b = &mut builder as *mut Builder;
        let s = str_new("x=".as_bytes());
        unsafe {
            tondo_rt_sb_str(b, s);
            tondo_rt_sb_i64(b, -42);
            tondo_rt_sb_i64(b, i64::MIN);
            tondo_rt_sb_u64(b, 1_000_000);
            tondo_rt_sb_bool(b, 1);
            let out = tondo_rt_sb_finish(b);
            assert_eq!(str_bytes(&out), b"x=-42-92233720368547758081000000true");
            tondo_rt_str_release(out);
            tondo_rt_str_release(s);
        }
    }
}
