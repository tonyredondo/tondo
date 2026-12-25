//! What a live build's reload needs of the tasks (toolchain 7.10): a wait that
//! ends so that its statement starts again, whether every task is still, and the
//! values of channels converted to a type that changed shape (docs/refactor.md,
//! phase 2).

use super::*;

/// Ends the wait of the task `id` so that the statement it waits in starts
/// again: a live build's reload (toolchain 7.10). False without the task
/// or when its wait cannot end so, as one for a file.
pub(crate) fn wait_again(id: u64) -> bool {
    // While the set of tasks is locked none of them is freed, and once its
    // wait is claimed the task stays in it until the claim is delivered.
    let woken = {
        let all = tasks();
        let Some(&task) = all.iter().find(|&&t| unsafe { (*(t as *mut Task)).id } == id) else { return false };
        unsafe {
            let t = &mut *(task as *mut Task);
            // The task leaves its wait only after taking this lock, so it
            // sees the flag; a wait that ended first leaves no flag behind.
            lock_unseen(&t.waiting_lock);
            // A spawn waiting for a place already took its body.
            // Its statement cannot start again with those captures. A process
            // whose wait ends is ended with it.
            let woken = if t.waiting.is_null() || matches!(t.blocked_kind.load(Ordering::Acquire), PLACE | HOST) {
                None
            } else {
                (*t.waiting).claim(CANCELLED)
            };
            if woken.is_some() && !t.again.swap(true, Ordering::SeqCst) {
                attend(true);
            }
            unlock(&t.waiting_lock);
            woken
        }
    };
    woken.map(Claim::deliver).is_some()
}

/// Whether no task runs Tondo code or is ready to: each waits, is in a call
/// of C, or has ended.
pub(crate) fn settled() -> bool {
    let callers: Vec<&InC> = CALLERS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let ready: std::collections::BTreeSet<usize> =
        queue().runnable.iter().copied().chain(waiting_next()).chain(waiting_local()).map(|t| t as usize).collect();
    let in_c = |task: *mut Task| matches!(bounds_of(task), Ok(Some(bounds)) if callers.iter().any(|c| c.calls_on(bounds).next().is_some()));
    tasks().iter().all(|&t| unsafe {
        let task = &*(t as *mut Task);
        task.finished || !ready.contains(&t) && (task.state.load(Ordering::Acquire) == PARKED || in_c(t as *mut Task))
    })
}

/// A channel's values converted to another type, in a new buffer, which
/// `channel_commit` puts in: none when one does not convert, with those made
/// so far released by `release`.
pub(crate) unsafe fn channel_convert(
    channel: usize,
    convert: &mut dyn FnMut(*const u8, *mut u8) -> bool,
    size: usize,
    align: usize,
    release: Option<Release>,
) -> Option<Ring> {
    let c = unsafe { &mut *(channel as *mut ChannelObject) };
    lock(&c.lock);
    let (old, new) = (
        std::alloc::Layout::from_size_align(c.size.max(1), c.align).unwrap(),
        std::alloc::Layout::from_size_align(size.max(1), align).unwrap(),
    );
    let (from, to) = unsafe { (std::alloc::alloc(old), std::alloc::alloc(new)) };
    let mut out = Ring::new();
    let mut made = 0;
    let mut fine = true;
    for index in 0..c.count {
        c.buffer.read(index * c.size, from, c.size);
        if !convert(from, to) {
            fine = false;
            break;
        }
        out.push(to, size);
        made += 1;
    }
    unlock(&c.lock);
    if !fine {
        for index in 0..made {
            out.read(index * size, to, size);
            if let Some(release) = release {
                unsafe { release.call(to) };
            }
        }
    }
    unsafe {
        std::alloc::dealloc(from, old);
        std::alloc::dealloc(to, new);
    }
    fine.then_some(out)
}

/// Values taken out of a channel, their size and alignment, and what
/// releases them.
pub(crate) struct Queued {
    values: Ring,
    size: usize,
    align: usize,
    release: Option<Release>,
}

impl Queued {
    pub(crate) unsafe fn let_go(self) {
        let Some(release) = self.release.filter(|_| self.size > 0) else { return };
        let layout = std::alloc::Layout::from_size_align(self.size, self.align).unwrap();
        let value = unsafe { std::alloc::alloc(layout) };
        for index in 0..self.values.len() / self.size {
            self.values.read(index * self.size, value, self.size);
            unsafe { release.call(value) };
        }
        unsafe { std::alloc::dealloc(value, layout) };
    }
}

/// Puts in a channel's values converted, of another type: what releases and
/// visits them goes with them. The old values are the caller's to let go of,
/// with what released theirs.
pub(crate) unsafe fn channel_commit(
    channel: usize,
    buffer: Ring,
    size: usize,
    align: usize,
    release: Option<Release>,
    visit: Option<crate::cycles::Visit>,
) -> Queued {
    let c = unsafe { &mut *(channel as *mut ChannelObject) };
    lock(&c.lock);
    let old = std::mem::replace(&mut c.buffer, buffer);
    let (old_size, old_align, old_release) = (c.size, c.align, c.release);
    let remembered = c.visit.is_some();
    (c.size, c.align, c.release, c.visit) = (size, align, release, visit);
    unlock(&c.lock);
    match (remembered, visit.is_some()) {
        (false, true) => cycles::remember(channel as *const u8, cycles::Kind::Channel),
        (true, false) => cycles::forget(channel as *const u8),
        _ => {}
    }
    Queued { values: old, size: old_size, align: old_align, release: old_release }
}
