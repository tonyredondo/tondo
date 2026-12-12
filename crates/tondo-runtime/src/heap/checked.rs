//! The heap's check, `TONDO_HEAP_CHECK=1`: each block the program
//! allocates takes pages of its own from an area of address space set apart
//! as it starts, and no address is given twice. A block that is freed
//! becomes unreadable, its memory goes back to the system, and the stack
//! that freed it is kept, so that the first touch of it after, a count kept
//! or let go, a field read, a write of C, faults there; the report of the
//! fault says that the block was freed, and where (`trace::fault`). A
//! pattern written over a freed block and checked when it is given again
//! would find a write later, without its writer, and may pass for data.
//!
//! Nothing of it runs unless the variable is set: the allocator's tests of
//! the hooks it reads take its bit with the budget's (`meta::Counting`).

// The runtime's allocator, only in the library programs link, is what
// takes and gives its blocks.
#![cfg_attr(not(tondo_staticlib), allow(dead_code))]

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicPtr, AtomicU8, AtomicU64, AtomicUsize, Ordering};

/// The area, its end and where its next block goes; none while off.
static FROM: AtomicUsize = AtomicUsize::new(0);
static TO: AtomicUsize = AtomicUsize::new(0);
static NEXT: AtomicUsize = AtomicUsize::new(0);
static PAGE: AtomicUsize = AtomicUsize::new(4096);

/// What each page of the area says once its block is freed, 0 before: in
/// its top bits the stack that freed it (`Stacks`); in its low 32, for the
/// block's first page the block's size, and for the others `LATER` and how
/// many pages after the first it is.
static FREED: AtomicPtr<AtomicU64> = AtomicPtr::new(std::ptr::null_mut());
const LATER: u64 = 1 << 32;
const STACK_SHIFT: u32 = 40;
const LOW: u64 = u32::MAX as u64;

/// The blocks from the area alive, and how many may be: each is a page or
/// more of memory, and a mapping or two of the system's.
static ALIVE: AtomicUsize = AtomicUsize::new(0);
static BOUND: AtomicUsize = AtomicUsize::new(BLOCKS);
const BLOCKS: usize = 65_536;

/// The stacks that freed blocks, each kept once: what a page says of its
/// stack is its slot, one more, or `UNKEPT` when the table had no room.
const STACKS: usize = 16_384;
const UNKEPT: u64 = (1 << 24) - 1;
const FRAMES: usize = super::FRAMES;

struct Stack {
    /// The stack's hash; 0 while the slot is free, 1 while it is written.
    key: AtomicU64,
    frames: UnsafeCell<[usize; FRAMES]>,
}

unsafe impl Sync for Stack {}

static STACK_TABLE: AtomicPtr<Stack> = AtomicPtr::new(std::ptr::null_mut());

/// What was said on stderr, a bit for each thing, so that each is said once.
static SAID: AtomicU8 = AtomicU8::new(0);
const BOUNDED: u8 = 1;
const USED_UP: u8 = 2;
const REFUSED: u8 = 4;
const NOT_A_BOUND: u8 = 8;

/// Sets the area apart and takes the allocator's hook, when the program's
/// environment asks for the check.
pub(crate) fn start() {
    let config = crate::config::config();
    if !crate::config::on(&config.heap_check) {
        return;
    }
    if let Some(bound) = config.heap_check_blocks.as_deref() {
        match bound.parse::<usize>() {
            Ok(bound) if bound > 0 => BOUND.store(bound, Ordering::Relaxed),
            _ => say(
                NOT_A_BOUND,
                format_args!("TONDO_HEAP_CHECK_BLOCKS is {bound:?}, no number of blocks; the bound stays {BLOCKS}"),
            ),
        }
    }
    if reserve() {
        crate::diagnostics::hook(crate::diagnostics::CHECKED);
    }
}

/// Sets the area apart, with what each of its pages says once freed: as
/// large as the system lets, as it costs no memory until a block is in it.
/// Whether it could.
pub(super) fn reserve() -> bool {
    if FROM.load(Ordering::Acquire) != 0 {
        return true;
    }
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    let page = if page > 0 { page as usize } else { 4096 };
    let flags = libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_NORESERVE;
    let map = |size: usize, protection: i32| {
        let at = unsafe { libc::mmap(std::ptr::null_mut(), size, protection, flags, -1, 0) };
        (at != libc::MAP_FAILED).then_some(at as usize)
    };
    let stacks = crate::zeroed::<Stack>(STACKS);
    if stacks.is_null() {
        say(
            REFUSED,
            format_args!("the system gave no memory for the stacks that free blocks; the heap goes unchecked"),
        );
        return false;
    }
    // 4 TiB is a thousand million blocks of a page; the system may give
    // less, as an emulator's.
    for size in [1usize << 42, 1 << 40, 1 << 36, 1 << 32] {
        let Some(area) = map(size, libc::PROT_NONE) else { continue };
        let Some(freed) = map(size / page * 8, libc::PROT_READ | libc::PROT_WRITE) else {
            unsafe { libc::munmap(area as *mut libc::c_void, size) };
            continue;
        };
        // Out of a core dump, which would write all of it, through a pipe
        // as systemd's takes it, though nearly none of it was written.
        #[cfg(target_os = "linux")]
        unsafe {
            libc::madvise(freed as *mut libc::c_void, size / page * 8, libc::MADV_DONTDUMP)
        };
        STACK_TABLE.store(stacks, Ordering::Relaxed);
        FREED.store(freed as *mut AtomicU64, Ordering::Relaxed);
        PAGE.store(page, Ordering::Relaxed);
        NEXT.store(area, Ordering::Relaxed);
        TO.store(area + size, Ordering::Relaxed);
        FROM.store(area, Ordering::Release);
        return true;
    }
    say(USED_UP, format_args!("the system set no address space apart; the heap goes unchecked"));
    false
}

/// Whether the heap is checked: the runtime's lists of blocks to use again
/// then keep none.
pub(crate) fn on() -> bool {
    FROM.load(Ordering::Relaxed) != 0
}

/// Readable memory for a block of `size` bytes aligned to `align`, from
/// the area, or null: past the bound of blocks alive, once the area is used
/// up, or when the system refuses another mapping, each said once. Never
/// inlined, so that the allocator's call apart, which a budget takes too,
/// stays small.
#[inline(never)]
pub(crate) fn take(size: usize, align: usize) -> *mut u8 {
    let bound = BOUND.load(Ordering::Relaxed);
    if ALIVE.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |alive| (alive < bound).then_some(alive + 1)).is_err() {
        say(
            BOUNDED,
            format_args!(
                "the blocks alive reached its bound of {bound}; those past it go unchecked, more with TONDO_HEAP_CHECK_BLOCKS"
            ),
        );
        return std::ptr::null_mut();
    }
    let page = PAGE.load(Ordering::Relaxed);
    let bytes = size.max(1).next_multiple_of(page);
    let align = align.max(page);
    let to = TO.load(Ordering::Relaxed);
    let fits = |next: usize| next.next_multiple_of(align).checked_add(bytes).filter(|&end| end <= to);
    let Ok(next) = NEXT.fetch_update(Ordering::Relaxed, Ordering::Relaxed, fits) else {
        ALIVE.fetch_sub(1, Ordering::Relaxed);
        say(USED_UP, format_args!("its area is used up; blocks from now on go unchecked"));
        return std::ptr::null_mut();
    };
    let at = next.next_multiple_of(align);
    if unsafe { libc::mprotect(at as *mut libc::c_void, bytes, libc::PROT_READ | libc::PROT_WRITE) } != 0 {
        ALIVE.fetch_sub(1, Ordering::Relaxed);
        say(
            REFUSED,
            format_args!("the system refused a mapping, as past vm.max_map_count; the blocks it refuses go unchecked"),
        );
        return std::ptr::null_mut();
    }
    at as *mut u8
}

/// Whether the block at `block` is the area's.
pub(crate) fn owns(block: *const u8) -> bool {
    let from = FROM.load(Ordering::Relaxed);
    from != 0 && (from..NEXT.load(Ordering::Relaxed)).contains(&(block as usize))
}

/// Frees a block of the area of `size` bytes: its pages say the stack that
/// freed it, and become unreadable, their memory given back to the system.
/// A block freed before is read, which faults and says where.
pub(crate) fn give(block: *mut u8, size: usize) {
    let (from, page) = (FROM.load(Ordering::Relaxed), PAGE.load(Ordering::Relaxed));
    let first = (block as usize - from) / page;
    let table = FREED.load(Ordering::Relaxed);
    if unsafe { (*table.add(first)).load(Ordering::Acquire) } != 0 {
        // Unless the system refused to make it unreadable: then it is
        // freed already, and stays so.
        unsafe { std::ptr::read_volatile(block) };
        return;
    }
    let stack = keep(&super::stack()) << STACK_SHIFT;
    let pages = size.max(1).div_ceil(page);
    for later in 0..pages {
        let low = if later == 0 { (size as u64).min(LOW) } else { LATER | (later as u64).min(LOW) };
        unsafe { (*table.add(first + later)).store(stack | low, Ordering::Release) };
    }
    let flags = libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_NORESERVE | libc::MAP_FIXED;
    let gone = unsafe { libc::mmap(block.cast(), pages * page, libc::PROT_NONE, flags, -1, 0) };
    if gone == libc::MAP_FAILED {
        say(
            REFUSED,
            format_args!("the system refused a mapping, as past vm.max_map_count; freed blocks may stay readable"),
        );
    }
    ALIVE.fetch_sub(1, Ordering::Relaxed);
}

/// A block freed that `address` is in: how far into it, its size, and the
/// stack that freed it, innermost first, if it was kept. Read without a
/// lock or an allocation, by the handler of a fault.
pub(crate) struct Freed {
    pub offset: usize,
    pub size: usize,
    pub frames: Option<[usize; FRAMES]>,
}

pub(crate) fn freed_at(address: usize) -> Option<Freed> {
    if !owns(address as *const u8) {
        return None;
    }
    let (from, page) = (FROM.load(Ordering::Relaxed), PAGE.load(Ordering::Relaxed));
    let table = FREED.load(Ordering::Relaxed);
    let index = (address - from) / page;
    let says = unsafe { (*table.add(index)).load(Ordering::Acquire) };
    if says == 0 {
        return None;
    }
    let first = if says & LATER != 0 { index - (says & LOW) as usize } else { index };
    let size = (unsafe { (*table.add(first)).load(Ordering::Acquire) } & LOW) as usize;
    let offset = address - (from + first * page);
    Some(Freed { offset, size, frames: frames_of(says >> STACK_SHIFT) })
}

/// The slot of `frames` in the table of stacks, one more, kept there if it
/// was not; or `UNKEPT`.
fn keep(frames: &[usize; FRAMES]) -> u64 {
    let table = STACK_TABLE.load(Ordering::Relaxed);
    if table.is_null() {
        return UNKEPT;
    }
    let table = unsafe { std::slice::from_raw_parts(table, STACKS) };
    let hash = frames.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &f| (h ^ f as u64).wrapping_mul(0x100_0000_01b3)) | 2;
    let start = hash as usize % STACKS;
    for probe in 0..16 {
        let at = (start + probe) % STACKS;
        let slot = &table[at];
        let key = slot.key.load(Ordering::Acquire);
        let ours = key == hash
            || key == 0 && slot.key.compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed).is_ok() && {
                unsafe { *slot.frames.get() = *frames };
                slot.key.store(hash, Ordering::Release);
                true
            };
        if ours {
            return at as u64 + 1;
        }
    }
    UNKEPT
}

/// The stack a page says freed it.
fn frames_of(stack: u64) -> Option<[usize; FRAMES]> {
    let table = STACK_TABLE.load(Ordering::Relaxed);
    if stack == UNKEPT || stack == 0 || table.is_null() {
        return None;
    }
    let slot = unsafe { &*table.add(stack as usize - 1) };
    (slot.key.load(Ordering::Acquire) > 1).then(|| unsafe { *slot.frames.get() })
}

/// Says `what` on stderr, once for each `bit`, without allocating, as the
/// allocator calls it.
fn say(bit: u8, what: std::fmt::Arguments) {
    if SAID.fetch_or(bit, Ordering::Relaxed) & bit != 0 {
        return;
    }
    let mut line = [0u8; 256];
    let mut out = std::io::Cursor::new(&mut line[..]);
    let _ = std::io::Write::write_fmt(&mut out, format_args!("tondo: TONDO_HEAP_CHECK: {what}\n"));
    let length = out.position() as usize;
    unsafe { libc::write(2, line.as_ptr().cast(), length) };
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A block of the area is readable while alive; once freed it faults
    /// where it is read, and its pages say its size, how far in the read
    /// was and the stack that freed it. In a child, as the area is the
    /// process's.
    #[test]
    fn a_freed_block_faults_and_says_who_freed_it() {
        unsafe {
            match libc::fork() {
                // Never -1 to `waitpid` below, which would reap another
                // test's child.
                -1 => panic!("no child was made: {}", std::io::Error::last_os_error()),
                0 => {
                    // A child that faults on purpose leaves no core, nor
                    // the note of a crash that Linux makes under a limit of 0.
                    libc::setrlimit(libc::RLIMIT_CORE, &libc::rlimit { rlim_cur: 0, rlim_max: 0 });
                    #[cfg(any(target_os = "linux", target_os = "android"))]
                    libc::prctl(libc::PR_SET_DUMPABLE, 0);
                    if !reserve() {
                        libc::_exit(2);
                    }
                    let page = PAGE.load(Ordering::Relaxed);
                    let block = take(page + 40, 8) as *mut u64;
                    if block.is_null() || !owns(block.cast()) || freed_at(block as usize).is_some() {
                        libc::_exit(3);
                    }
                    block.add(page / 8 + 1).write(7);
                    give(block.cast(), page + 40);
                    let freed = freed_at(block as usize + page + 8);
                    if !freed.is_some_and(|f| f.offset == page + 8 && f.size == page + 40 && f.frames.is_some()) {
                        libc::_exit(4);
                    }
                    if ALIVE.load(Ordering::Relaxed) != 0 {
                        libc::_exit(5);
                    }
                    std::ptr::read_volatile(block.add(1));
                    libc::_exit(0)
                }
                child => {
                    let mut status = 0;
                    assert_eq!(libc::waitpid(child, &mut status, 0), child);
                    assert!(libc::WIFSIGNALED(status), "the child ended with {status:#x}, not by a fault");
                    assert!(matches!(libc::WTERMSIG(status), libc::SIGSEGV | libc::SIGBUS));
                }
            }
        }
    }

    /// Past the bound of blocks alive, a block comes from the heap, and one
    /// freed makes room for the next.
    #[test]
    fn the_blocks_alive_are_bounded() {
        unsafe {
            match libc::fork() {
                -1 => panic!("no child was made: {}", std::io::Error::last_os_error()),
                0 => {
                    if !reserve() {
                        libc::_exit(2);
                    }
                    BOUND.store(2, Ordering::Relaxed);
                    let (a, b) = (take(16, 8), take(16, 8));
                    if a.is_null() || b.is_null() || !take(16, 8).is_null() {
                        libc::_exit(3);
                    }
                    give(a, 16);
                    libc::_exit(if take(16, 8).is_null() { 4 } else { 0 })
                }
                child => {
                    let mut status = 0;
                    assert_eq!(libc::waitpid(child, &mut status, 0), child);
                    assert!(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0, "status {status:#x}");
                }
            }
        }
    }
}
