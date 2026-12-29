//! A provider or generator as it runs while compiling (27.7 of the
//! language): it reads its request and writes its response through files
//! the toolchain names, and stops at the budgets the toolchain sets. Steps
//! are counted, so a budget ends a run at the same point on every machine.

use super::config::config;
use super::{Str, str_bytes};
use std::alloc::{GlobalAlloc, Layout};
use std::io::Write;
#[cfg(tondo_staticlib)]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicI64, Ordering};

/// The exit status of a run that went over a budget.
pub const BUDGET_EXIT_CODE: i32 = 70;

/// Steps left; negative until the first step reads the budget.
static STEPS: AtomicI64 = AtomicI64::new(-1);

fn over(what: &str) -> ! {
    // What the end allocates is past the budget too, and would come here again.
    #[cfg(tondo_staticlib)]
    LIMIT.store(usize::MAX, Ordering::Relaxed);
    let _ = writeln!(std::io::stderr(), "tondo meta: the {what} budget is spent");
    super::tasks::pause_here(super::trace::frame_pointer());
    super::tasks::exits_alone();
    std::process::exit(BUDGET_EXIT_CODE)
}

/// One step: a call or a turn of a loop of a program built for `meta`.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_meta_step() {
    let mut left = STEPS.load(Ordering::Relaxed);
    if left < 0 {
        left = config().meta_steps.as_deref().and_then(|s| s.parse().ok()).unwrap_or(i64::MAX - 1);
    }
    if left == 0 {
        over("step");
    }
    STEPS.store(left - 1, Ordering::Relaxed);
}

/// The request the toolchain wrote.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_meta_request(region: *mut crate::regions::Region) -> *mut Str {
    let text = config().meta_request.as_ref().and_then(|p| std::fs::read(p).ok()).unwrap_or_default();
    crate::strings::str_in(region, &text)
}

/// Writes the response for the toolchain.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_meta_respond(text: *const Str) {
    if let Some(path) = &config().meta_response {
        let _ = std::fs::write(path, unsafe { str_bytes(&text) });
    }
}

/// The bytes a hexadecimal text writes, for a generator's inputs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_meta_bytes(
    hex: *const Str,
    region: *mut crate::regions::Region,
) -> *mut super::ArrayHeader {
    let hex = unsafe { str_bytes(&hex) };
    let bytes: Vec<u8> = hex
        .chunks(2)
        .filter_map(|pair| std::str::from_utf8(pair).ok().and_then(|p| u8::from_str_radix(p, 16).ok()))
        .collect();
    crate::arrays::byte_array_in(region, &bytes)
}

/// Counts the memory a `meta` program holds, up to the limit that
/// `TONDO_META_MEMORY` sets; any other program only pays a load. Memory
/// comes from mimalloc: each thread allocates from its own heap, and a
/// block freed on another goes back to it, without a lock, where the
/// system's allocator makes threads wait for each other's.
#[cfg(tondo_staticlib)]
pub struct Counting;

#[cfg(tondo_staticlib)]
use mimalloc::MiMalloc as Heap;

#[cfg(tondo_staticlib)]
unsafe extern "C" {
    fn mi_malloc(size: usize) -> *mut u8;
    fn mi_realloc(block: *mut u8, size: usize) -> *mut u8;
    fn mi_usable_size(block: *const u8) -> usize;
    fn mi_good_size(size: usize) -> usize;
}

/// Memory none of the hooks counts, for the chunks of regions: what a
/// region holds is counted by value, apart from the heap, and a chunk is
/// no allocation of the program's. And for a task's stack that finds no
/// room outside the heap.
pub(crate) unsafe fn uncounted_alloc(layout: Layout) -> *mut u8 {
    #[cfg(tondo_staticlib)]
    return unsafe { Heap.alloc(layout) };
    #[cfg(not(tondo_staticlib))]
    return unsafe { std::alloc::System.alloc(layout) };
}

/// A chunk of a region grown to `size` bytes, moved if it must.
pub(crate) unsafe fn uncounted_realloc(block: *mut u8, layout: Layout, size: usize) -> *mut u8 {
    #[cfg(tondo_staticlib)]
    return unsafe { Heap.realloc(block, layout, size) };
    #[cfg(not(tondo_staticlib))]
    return unsafe { std::alloc::System.realloc(block, layout, size) };
}

pub(crate) unsafe fn uncounted_dealloc(block: *mut u8, layout: Layout) {
    #[cfg(tondo_staticlib)]
    unsafe {
        Heap.dealloc(block, layout)
    }
    #[cfg(not(tondo_staticlib))]
    unsafe {
        std::alloc::System.dealloc(block, layout)
    }
}

/// mimalloc's blocks are aligned to 8 bytes at least: what needs no more
/// takes its plain functions, which skip the work of the aligned ones.
#[cfg(tondo_staticlib)]
const PLAIN: usize = 8;

/// The bytes a block can hold, which may be more than were asked for: what
/// a string being built grows into before it moves. Exactly those asked
/// for while a budget counts the bytes of each block, and under the heap's
/// check, whose blocks are not mimalloc's. A watch counts the bytes the
/// blocks hold, so that a program watched, as a test is, grows its strings
/// as it does otherwise.
#[cfg(tondo_staticlib)]
pub(crate) fn usable(block: *const u8, asked: usize) -> usize {
    use super::diagnostics::{BUDGET, CHECKED, hooks};
    match hooks() & (BUDGET | CHECKED) {
        0 => unsafe { mi_usable_size(block) },
        _ => asked,
    }
}

#[cfg(not(tondo_staticlib))]
pub(crate) fn usable(_: *const u8, asked: usize) -> usize {
    asked
}

/// The bytes a block of `asked` would hold, as `usable` says of one made:
/// the room a region gives a text, so that it grows by the steps it would
/// on the heap and allocates as often. A region makes a text often, so
/// what mimalloc says of each size up to 4 KiB is kept, a word at a time,
/// as its size classes are: they do not change while a program runs. With
/// the heap's checks a block holds exactly what was asked for, as mimalloc
/// guards the bytes past it, and its `mi_good_size` counts those too.
#[cfg(tondo_staticlib)]
#[inline]
pub(crate) fn good(asked: usize) -> usize {
    if cfg!(feature = "heap-checks") {
        return asked;
    }
    match GOOD.get((asked + 7) >> 3).map(|known| known.load(Ordering::Relaxed)) {
        Some(known) if known != 0 => known as usize,
        _ => good_now(asked),
    }
}

#[cfg(tondo_staticlib)]
static GOOD: [std::sync::atomic::AtomicU32; 513] = [const { std::sync::atomic::AtomicU32::new(0) }; 513];

#[cfg(tondo_staticlib)]
#[cold]
fn good_now(asked: usize) -> usize {
    let word = (asked + 7) >> 3;
    match GOOD.get(word) {
        // Every size of a word has the class of the word's last byte.
        Some(known) => {
            let size = unsafe { mi_good_size(word << 3) };
            known.store(size as u32, Ordering::Relaxed);
            size
        }
        None => unsafe { mi_good_size(asked) },
    }
}

#[cfg(not(tondo_staticlib))]
pub(crate) fn good(asked: usize) -> usize {
    asked
}

#[cfg(tondo_staticlib)]
static LIMIT: AtomicUsize = AtomicUsize::new(usize::MAX);
#[cfg(tondo_staticlib)]
static HELD: AtomicUsize = AtomicUsize::new(0);

/// Reads the memory budget, before the program starts.
#[cfg(tondo_staticlib)]
pub fn start() {
    if let Some(limit) = config().meta_memory.as_deref().and_then(|s| s.parse().ok()) {
        LIMIT.store(limit, Ordering::Relaxed);
        super::diagnostics::hook_for(super::diagnostics::BUDGET, "TONDO_META_MEMORY is set", "");
    }
}

#[cfg(tondo_staticlib)]
impl Counting {
    /// A block for `layout`, held against the budget and watched. Memory
    /// runs short only after a collection of garbage cycles found none to
    /// free (language 16.7); the collector itself may go past the budget
    /// while it frees.
    #[inline(always)]
    unsafe fn take(&self, layout: Layout, hooks: u8) -> *mut u8 {
        use super::diagnostics::{BUDGET, CHECKED, SHORT, WATCHED};
        if hooks & (BUDGET | CHECKED | SHORT) != 0 {
            if hooks & SHORT != 0 && short(layout.size()) {
                return std::ptr::null_mut();
            }
            let block = self.held_take(layout, hooks);
            if !block.is_null() {
                return block;
            }
        }
        let get = || unsafe { if layout.align() <= PLAIN { mi_malloc(layout.size()) } else { Heap.alloc(layout) } };
        let mut block = get();
        if block.is_null() {
            block = again(layout.size(), get);
        }
        if hooks & WATCHED != 0 && !block.is_null() {
            super::diagnostics::allocated(block, layout.size(), unsafe { mi_usable_size(block) });
        }
        block
    }

    /// What `take` does first while a budget counts or under the heap's
    /// check, apart, one call where the budget's was: the block is counted
    /// against the budget, and is the check's while it has room, or none,
    /// for mimalloc's. A budget alone keeps nothing across its call.
    #[cold]
    #[inline(never)]
    fn held_take(&self, layout: Layout, hooks: u8) -> *mut u8 {
        use super::diagnostics::CHECKED;
        if hooks & CHECKED == 0 {
            budget(layout.size());
            return std::ptr::null_mut();
        }
        Self::checked_take(layout, hooks)
    }

    /// `held_take` under the heap's check.
    #[cold]
    #[inline(never)]
    fn checked_take(layout: Layout, hooks: u8) -> *mut u8 {
        use super::diagnostics::{BUDGET, WATCHED};
        if hooks & BUDGET != 0 {
            budget(layout.size());
        }
        let block = super::heap::checked::take(layout.size(), layout.align());
        if !block.is_null() && hooks & WATCHED != 0 {
            super::diagnostics::allocated(block, layout.size(), layout.size());
        }
        block
    }

    /// `dealloc` while a watch counts memory or under the heap's check,
    /// apart, so that the usual way inlines no more than it did before the
    /// check: the block goes back to the check when it is the check's, and
    /// to mimalloc otherwise, seen by the watch.
    #[cold]
    #[inline(never)]
    unsafe fn watched_dealloc(&self, ptr: *mut u8, layout: Layout, hooks: u8) {
        use super::diagnostics::{CHECKED, WATCHED};
        if hooks & CHECKED != 0 && super::heap::checked::owns(ptr) {
            if hooks & WATCHED != 0 {
                super::diagnostics::freed(ptr, layout.size());
            }
            super::heap::checked::give(ptr, layout.size());
            return;
        }
        if hooks & WATCHED != 0 {
            super::diagnostics::freed(ptr, unsafe { mi_usable_size(ptr) });
        }
        unsafe { Heap.dealloc(ptr, layout) }
    }
}

/// Counts a block that is new, or that grew, for a benchmark and for
/// `testing.allocations`.
#[cfg(tondo_staticlib)]
#[inline(always)]
fn counted(hooks: u8, size: usize) {
    use super::diagnostics::{COUNTED, MEASURED};
    if hooks & MEASURED != 0 {
        super::bench::allocated(size);
    }
    if hooks & COUNTED != 0 {
        super::tasks::count_allocation();
    }
}

#[cfg(tondo_staticlib)]
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let hooks = super::diagnostics::hooks();
        let block = unsafe { self.take(layout, hooks) };
        if !block.is_null() {
            counted(hooks, layout.size());
        }
        block
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        use super::diagnostics::{BUDGET, CHECKED, WATCHED, hooks};
        let hooks = hooks();
        if hooks & BUDGET != 0 {
            HELD.fetch_sub(layout.size(), Ordering::Relaxed);
        }
        if hooks & (WATCHED | CHECKED) != 0 {
            return unsafe { self.watched_dealloc(ptr, layout, hooks) };
        }
        unsafe { Heap.dealloc(ptr, layout) }
    }

    /// The system's, which grows and shrinks a block in place when it can.
    /// A benchmark and `testing.allocations` count a block that grows as an
    /// allocation.
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        use super::diagnostics::{BUDGET, CHECKED, SHORT, WATCHED, hooks};
        let hooks = hooks();
        if hooks & (BUDGET | WATCHED | CHECKED | SHORT) != 0 {
            return unsafe { self.held_realloc(ptr, layout, new_size, hooks) };
        }
        unsafe { self.plain_realloc(ptr, layout, new_size, hooks) }
    }
}

#[cfg(tondo_staticlib)]
impl Counting {
    /// `realloc` with nobody to tell but a benchmark.
    #[inline(always)]
    unsafe fn plain_realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize, hooks: u8) -> *mut u8 {
        let get = || unsafe {
            if layout.align() <= PLAIN { mi_realloc(ptr, new_size) } else { Heap.realloc(ptr, layout, new_size) }
        };
        let mut block = get();
        if block.is_null() {
            block = again(new_size, get);
        }
        if !block.is_null() && new_size > layout.size() {
            counted(hooks, new_size);
        }
        block
    }

    /// `realloc` while a budget or a watch counts memory, or under the
    /// heap's check. A budget sees a block freed and another allocated, and
    /// so does the check, whose blocks never move nor grow in place. A watch
    /// sees the block freed and the one the system gives allocated, which
    /// may be the same, so that a program watched, as a test is, keeps the
    /// blocks it keeps otherwise.
    #[cold]
    #[inline(never)]
    unsafe fn held_realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize, hooks: u8) -> *mut u8 {
        use super::diagnostics::{BUDGET, CHECKED, SHORT, WATCHED};
        if hooks & SHORT != 0 && short(new_size) {
            return std::ptr::null_mut();
        }
        if hooks & (BUDGET | WATCHED | CHECKED) == 0 {
            return unsafe { self.plain_realloc(ptr, layout, new_size, hooks) };
        }
        if hooks & (BUDGET | CHECKED) != 0 {
            // Asked above.
            let hooks = hooks & !SHORT;
            let block = unsafe { self.take(Layout::from_size_align_unchecked(new_size, layout.align()), hooks) };
            if !block.is_null() {
                unsafe {
                    std::ptr::copy_nonoverlapping(ptr, block, layout.size().min(new_size));
                    self.dealloc(ptr, layout);
                }
                if new_size > layout.size() {
                    counted(hooks, new_size);
                }
            }
            return block;
        }
        // Before the block may go back, where another thread may take it.
        let held = unsafe { mi_usable_size(ptr) };
        super::diagnostics::freed(ptr, held);
        let get = || unsafe {
            if layout.align() <= PLAIN { mi_realloc(ptr, new_size) } else { Heap.realloc(ptr, layout, new_size) }
        };
        let mut block = get();
        if block.is_null() {
            block = again(new_size, get);
        }
        match block.is_null() {
            true => super::diagnostics::allocated(ptr, layout.size(), held),
            false => {
                super::diagnostics::allocated(block, new_size, unsafe { mi_usable_size(block) });
                if new_size > layout.size() {
                    counted(hooks, new_size);
                }
            }
        }
        block
    }
}

/// What `get` gives for a block of `size` that it had no memory for, once the garbage
/// was collected: none if it is short still. A recorded run keeps what came
/// of it.
#[cfg(tondo_staticlib)]
#[cold]
#[inline(never)]
fn again(size: usize, get: impl Fn() -> *mut u8) -> *mut u8 {
    let collected = super::cycles::collect_for_memory();
    let block = if collected { get() } else { std::ptr::null_mut() };
    super::replay::ran_short(size, collected, !block.is_null());
    block
}

/// What `map` gives for the `size` bytes of a task's stack, or none: where there is no
/// room, once the garbage was collected, as for a block of the program's.
pub(crate) fn room(size: usize, map: impl Fn() -> *mut u8) -> *mut u8 {
    #[cfg(tondo_staticlib)]
    {
        use super::diagnostics::{SHORT, hooks};
        if hooks() & SHORT != 0 && short(size) {
            return std::ptr::null_mut();
        }
        let room = map();
        if room.is_null() { again(size, map) } else { room }
    }
    #[cfg(not(tondo_staticlib))]
    {
        let _ = size;
        map()
    }
}

/// In a replay, whether this allocation of `size` has no block, as in the recorded run.
/// Where that one had it after a collection, there is one here too, though
/// memory is not short: what the program let go of went there.
#[cfg(tondo_staticlib)]
#[cold]
#[inline(never)]
fn short(size: usize) -> bool {
    let Some((collected, came)) = super::replay::short_here(size) else { return false };
    if collected && !super::cycles::collect_for_memory() {
        super::debugger::stop_for_good(
            "the replay ends here: the recorded run collected its garbage, and no collection ends here".into(),
        );
    }
    !came
}

/// Counts an allocation of a `meta` program against its budget; one that
/// goes past it ends the program, unless a collection makes room. Inside
/// `held_take`, the call apart where the allocator called this.
#[cfg(tondo_staticlib)]
#[inline(always)]
fn budget(size: usize) {
    let limit = LIMIT.load(Ordering::Relaxed);
    if HELD.fetch_add(size, Ordering::Relaxed) + size > limit
        && !super::cycles::collecting_here()
        && !(super::cycles::collect_for_memory() && HELD.load(Ordering::Relaxed) <= limit)
    {
        over("memory");
    }
}

/// The allocator of the runtime's own tests, which counts what one thread asks of it,
/// or refuses it.
#[cfg(all(test, not(tondo_staticlib)))]
pub(crate) mod asked {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Asked;

    #[global_allocator]
    static ALLOCATOR: Asked = Asked;
    /// The thread (`this_thread`), and how many blocks it took, moved or gave back.
    static THREAD: AtomicUsize = AtomicUsize::new(0);
    static TIMES: AtomicUsize = AtomicUsize::new(0);
    static REFUSED: AtomicUsize = AtomicUsize::new(0);

    fn is_this(thread: &AtomicUsize) -> bool {
        let thread = thread.load(Ordering::Relaxed);
        thread != 0 && thread == crate::tasks::this_thread()
    }

    fn asks() {
        if is_this(&THREAD) {
            TIMES.fetch_add(1, Ordering::Relaxed);
        }
    }

    unsafe impl GlobalAlloc for Asked {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            asks();
            if is_this(&REFUSED) { std::ptr::null_mut() } else { unsafe { System.alloc(layout) } }
        }
        unsafe fn realloc(&self, block: *mut u8, layout: Layout, size: usize) -> *mut u8 {
            asks();
            if is_this(&REFUSED) { std::ptr::null_mut() } else { unsafe { System.realloc(block, layout, size) } }
        }
        unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
            asks();
            unsafe { System.dealloc(block, layout) }
        }
    }

    /// How many times this thread asked for memory, or gave some back, as `work` ran:
    /// of one thread at a time.
    pub(crate) fn by(work: impl FnOnce()) -> usize {
        TIMES.store(0, Ordering::Relaxed);
        THREAD.store(crate::tasks::this_thread(), Ordering::SeqCst);
        work();
        THREAD.store(0, Ordering::SeqCst);
        TIMES.load(Ordering::Relaxed)
    }

    /// There is memory again for the thread that has none.
    pub(crate) fn gives_again() {
        REFUSED.store(0, Ordering::SeqCst);
    }

    /// Runs `work` with no memory for this thread: of one thread at a time.
    pub(crate) fn with_none<T>(work: impl FnOnce() -> T) -> T {
        REFUSED.store(crate::tasks::this_thread(), Ordering::SeqCst);
        let done = work();
        REFUSED.store(0, Ordering::SeqCst);
        done
    }
}
