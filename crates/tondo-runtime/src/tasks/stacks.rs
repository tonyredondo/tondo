//! Stacks: switching from one to another, the stacks tasks run on, each with a
//! guard below it, and those kept for reuse (docs/refactor.md, phase 2).

use super::*;

/// Saves the callee-saved registers on the current stack, stores its pointer
/// in `*from`, and resumes the stack `to` saved the same way.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
pub(super) unsafe extern "C" fn switch(from: *mut *mut u8, to: *mut u8) {
    std::arch::naked_asm!(
        "push rbp",
        "push rbx",
        "push r12",
        "push r13",
        "push r14",
        "push r15",
        "mov [rdi], rsp",
        "mov rsp, rsi",
        "pop r15",
        "pop r14",
        "pop r13",
        "pop r12",
        "pop rbx",
        "pop rbp",
        "ret",
    )
}

#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
pub(super) unsafe extern "C" fn switch(from: *mut *mut u8, to: *mut u8) {
    std::arch::naked_asm!(
        "sub sp, sp, #176",
        "stp x19, x20, [sp, #0]",
        "stp x21, x22, [sp, #16]",
        "stp x23, x24, [sp, #32]",
        "stp x25, x26, [sp, #48]",
        "stp x27, x28, [sp, #64]",
        "stp x29, x30, [sp, #80]",
        "stp d8, d9, [sp, #96]",
        "stp d10, d11, [sp, #112]",
        "stp d12, d13, [sp, #128]",
        "stp d14, d15, [sp, #144]",
        "mov x9, sp",
        "str x9, [x0]",
        "mov sp, x1",
        "ldp x19, x20, [sp, #0]",
        "ldp x21, x22, [sp, #16]",
        "ldp x23, x24, [sp, #32]",
        "ldp x25, x26, [sp, #48]",
        "ldp x27, x28, [sp, #64]",
        "ldp x29, x30, [sp, #80]",
        "ldp d8, d9, [sp, #96]",
        "ldp d10, d11, [sp, #112]",
        "ldp d12, d13, [sp, #128]",
        "ldp d14, d15, [sp, #144]",
        "add sp, sp, #176",
        "ret",
    )
}

/// The stack pointer `switch` resumes to start a task in `trampoline`.
pub(super) unsafe fn initial_stack(top: *mut u8) -> *mut u8 {
    let top = (top as usize & !15) as *mut usize;
    unsafe {
        #[cfg(target_arch = "x86_64")]
        {
            // `ret` pops the trampoline's address and leaves the stack as a
            // call would: 8 bytes past a 16-byte boundary.
            let ret = top.sub(2);
            ret.write(trampoline as *const () as usize);
            let saved = ret.sub(6);
            for i in 0..6 {
                saved.add(i).write(0);
            }
            saved as *mut u8
        }
        #[cfg(target_arch = "aarch64")]
        {
            let saved = top.sub(22);
            for i in 0..22 {
                saved.add(i).write(0);
            }
            // x30, the link register, sits after x29 at offset 88.
            saved.add(11).write(trampoline as *const () as usize);
            saved as *mut u8
        }
    }
}

/// Whether the frame record at `record`, on a task's stack that ends at
/// `top`, is the stack's first: the trampoline's, which keeps the frame
/// pointer of 0 that `switch` gives it from `initial_stack`, as the
/// runtime's code keeps frame pointers (`crates/tondo/build.rs`). On x86-64
/// the trampoline's first instruction pushes it where `ret` took the
/// trampoline's address from; on arm64 its prologue keeps it beside the
/// address `switch` returned to, the trampoline's own, wherever its frame
/// puts the two: 96 bytes under the top on Linux and 16 on macOS, as it is
/// built now.
///
/// # Safety
///
/// The 16 bytes at `record` lie on the stack.
pub(crate) unsafe fn first_record(record: usize, top: usize) -> bool {
    let (frame, address) = unsafe { (*(record as *const usize), *((record + 8) as *const usize)) };
    let placed = match cfg!(target_arch = "x86_64") {
        true => record == (top & !15) - 16,
        false => address == trampoline as *const () as usize,
    };
    frame == 0 && placed
}

// ---------------------------------------------------------------------------
// Stacks
// ---------------------------------------------------------------------------

unsafe extern "C" {
    fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut u8;
    fn munmap(addr: *mut u8, len: usize) -> i32;
    fn mprotect(addr: *mut u8, len: usize, prot: i32) -> i32;
}

pub(super) const PROT_NONE: i32 = 0;
pub(super) const PROT_READ_WRITE: i32 = 3;
#[cfg(target_os = "linux")]
pub(super) const MAP_FLAGS: i32 = 0x02 | 0x20 | 0x4000; // PRIVATE | ANONYMOUS | NORESERVE
#[cfg(not(target_os = "linux"))]
pub(super) const MAP_FLAGS: i32 = 0x02 | 0x1000; // PRIVATE | ANON
/// Covers the largest page size of the supported targets.
pub(crate) const GUARD: usize = 64 * 1024;
#[cfg_attr(not(tondo_staticlib), allow(dead_code))]
pub(crate) const MAIN_STACK: usize = 64 * 1024 * 1024;
pub(super) const TASK_STACK: usize = 8 * 1024 * 1024;

/// A stack mapped on demand, with an inaccessible guard region below it so
/// that an overflow faults instead of corrupting memory. With no addresses left
/// to map, it is a block of the heap, which keeps those it has when what was in
/// them is freed.
pub(super) struct Stack {
    pub(super) base: *mut u8,
    pub(super) size: usize,
    of_heap: bool,
}

impl Stack {
    pub(super) fn new(size: usize) -> Stack {
        let stack = std::cell::Cell::new(None);
        crate::meta::room(size, || {
            let made = Stack::guarded(size);
            let base = made.as_ref().map_or(std::ptr::null_mut(), |made| made.base);
            stack.set(made);
            base
        });
        stack.into_inner().unwrap_or_else(|| runtime_fault("cannot map a task stack"))
    }

    /// A stack with its guard, or none: a guard takes maps of its own, which the
    /// system may have no more of, and with none an overflow would write over
    /// whatever lies below.
    fn guarded(size: usize) -> Option<Stack> {
        unsafe {
            let guards = |base| mprotect(base, GUARD, PROT_NONE) == 0;
            let base = mmap(std::ptr::null_mut(), size, PROT_READ_WRITE, MAP_FLAGS, -1, 0);
            if base as isize != -1 {
                if !guards(base) {
                    munmap(base, size);
                    return None;
                }
                // A task uses a few pages of its stack: a huge page for the top
                // would hold 2 MiB.
                #[cfg(target_os = "linux")]
                libc::madvise(base.cast(), size, libc::MADV_NOHUGEPAGE);
                return Some(Stack { base, size, of_heap: false });
            }
            // As the heap has it, huge pages and all.
            let base = crate::meta::uncounted_alloc(Stack::block(size));
            if base.is_null() {
                return None;
            }
            if !guards(base) {
                crate::meta::uncounted_dealloc(base, Stack::block(size));
                return None;
            }
            Some(Stack { base, size, of_heap: true })
        }
    }

    /// The block of the heap that a stack of `size` takes: its guard is of whole pages.
    fn block(size: usize) -> std::alloc::Layout {
        std::alloc::Layout::from_size_align(size, GUARD).expect("a stack's size")
    }

    pub(super) fn top(&self) -> *mut u8 {
        unsafe { self.base.add(self.size) }
    }
}

impl Drop for Stack {
    fn drop(&mut self) {
        unsafe {
            if !self.of_heap {
                munmap(self.base, self.size);
            // With its guard still there the heap could not use it, and it is left.
            } else if mprotect(self.base, GUARD, PROT_READ_WRITE) == 0 {
                crate::meta::uncounted_dealloc(self.base, Stack::block(self.size));
            }
        }
    }
}

unsafe impl Send for Stack {}

/// Task stacks kept for reuse: mapping and unmapping one per task costs
/// more than the task itself. Each thread keeps a few, and trades them
/// with the shared ones a batch at a time, since a task often ends on
/// another thread than the one that started it.
pub(super) static SPARE_STACKS: Mutex<Vec<Stack>> = Mutex::new(Vec::new());
pub(super) const SPARE_LIMIT: usize = 256;
pub(super) const BATCH: usize = 16;

/// This worker's spare stacks, made when it first keeps one. They are not a
/// field that drops with the thread, which would make every read of `Worker`
/// check whether the thread ends: what the runtime keeps for the thread
/// gives them back then (`Kept`).
pub(super) fn own_stacks() -> &'static mut Vec<Stack> {
    let mut stacks = worker(|w| w.stacks.get());
    if stacks.is_null() {
        stacks = Box::into_raw(Box::new(Vec::new()));
        kept().stacks.set(stacks);
        worker(|w| w.stacks.set(stacks));
    }
    // Neither caller is entered again while it holds them.
    unsafe { &mut *stacks }
}

/// A thread's spare stacks, as it ends, to the shared ones.
pub(super) fn give_back_stacks(stacks: *mut Vec<Stack>) {
    if stacks.is_null() {
        return;
    }
    let stacks = unsafe { Box::from_raw(stacks) };
    let mut spare = SPARE_STACKS.lock().unwrap_or_else(|e| e.into_inner());
    let room = SPARE_LIMIT.saturating_sub(spare.len());
    spare.extend(stacks.into_iter().take(room));
}

pub(super) fn task_stack() -> Stack {
    let own = own_stacks();
    if own.is_empty() {
        let mut spare = SPARE_STACKS.lock().unwrap_or_else(|e| e.into_inner());
        let at = spare.len().saturating_sub(BATCH);
        own.extend(spare.drain(at..));
    }
    own.pop().unwrap_or_else(|| Stack::new(TASK_STACK))
}

pub(super) fn recycle(stack: Stack) {
    if stack.size != TASK_STACK {
        return;
    }
    let own = own_stacks();
    own.push(stack);
    if own.len() > 2 * BATCH {
        let mut spare = SPARE_STACKS.lock().unwrap_or_else(|e| e.into_inner());
        let room = SPARE_LIMIT.saturating_sub(spare.len()).min(BATCH);
        let at = own.len() - BATCH;
        spare.extend(own.drain(at..).take(room));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A thread keeps two batches of spare stacks, and with one more gives
    /// a batch to those every thread shares.
    #[test]
    fn a_thread_keeps_two_batches_of_stacks_and_shares_the_rest() {
        // A thread of its own, whose stacks no other test takes.
        std::thread::spawn(|| {
            let shared = || SPARE_STACKS.lock().unwrap_or_else(|e| e.into_inner()).len();
            let before = shared();
            for _ in 0..2 * BATCH {
                recycle(Stack::new(TASK_STACK));
            }
            assert_eq!((own_stacks().len(), shared()), (2 * BATCH, before));
            recycle(Stack::new(TASK_STACK));
            assert_eq!((own_stacks().len(), shared()), (BATCH + 1, before + BATCH));
        })
        .join()
        .unwrap();
    }

    /// With no more maps for its guard a stack is none, rather than one whose overflow
    /// writes over what lies below: it was given without.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_stack_whose_guard_finds_no_map_is_none() {
        let path = "tasks::stacks::tests::a_stack_whose_guard_finds_no_map_is_none";
        if !crate::alone_in_process(path, |status, out, err| assert!(status.success(), "{out}\n{err}")) {
            return;
        }
        let most: usize = std::fs::read_to_string("/proc/sys/vm/max_map_count").unwrap().trim().parse().unwrap();
        // Some systems have it near 2^31, which no memory holds.
        if most > 2_000_000 {
            eprintln!("skipped: this system lets a process have {most} maps, too many to use up");
            return;
        }
        unsafe {
            // Each page that differs from those beside it is a map more, and leaves
            // one more between it and the next.
            let page = libc::sysconf(libc::_SC_PAGESIZE) as usize;
            let size = (most + 2) * page;
            let pages = mmap(std::ptr::null_mut(), size, PROT_NONE, MAP_FLAGS, -1, 0);
            assert!(pages as isize != -1);
            let used =
                (0..most).step_by(2).take_while(|&n| mprotect(pages.add((n + 1) * page), page, PROT_READ_WRITE) == 0);
            let used = used.count();
            let stack = Stack::guarded(TASK_STACK);
            munmap(pages, size);
            assert!(used < most / 2, "every map was there: {used} of {most}");
            assert!(stack.is_none(), "a stack with no guard");
            assert!(Stack::guarded(TASK_STACK).is_some(), "no stack with maps to have");
        }
    }

    /// A thread that the sampler does not watch looks up no stack of its
    /// own, as a turn of the host's futures would ask it to: glibc reads
    /// the main thread's from `/proc/self/maps`, in some 35 µs a turn.
    #[test]
    fn a_thread_looks_its_stack_up_only_while_sampled() {
        assert!(!crate::diagnostics::enabled(), "no test of the runtime watches");
        let found = std::thread::spawn(|| {
            super::super::find_thread_stack();
            super::super::thread_stack()
        })
        .join()
        .unwrap();
        assert_eq!(found, None);
    }
}
