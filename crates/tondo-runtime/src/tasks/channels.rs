//! Channels and `select`: a channel's buffer and the tasks that wait to send
//! and to receive on it, its senders, and a `select` over channels, joins,
//! groups and timers (docs/refactor.md, phase 2).

use super::*;

/// A task waiting on a channel: the value it sends, or where the value it
/// receives goes, and how the wait ended. It lives where the task waits,
/// on its stack, and is linked into the channel's queue there.
#[derive(Clone, Copy)]
pub(super) struct Waiter {
    pub(super) wait: *const Wait,
    pub(super) index: usize,
    pub(super) value: *mut u8,
    pub(super) state: u8,
    /// Whether it is in a queue, and its neighbours there.
    queued: bool,
    before: *mut Waiter,
    after: *mut Waiter,
}

impl Waiter {
    pub(super) fn new(wait: *const Wait, index: usize, value: *mut u8) -> Waiter {
        let null = std::ptr::null_mut();
        Waiter { wait, index, value, state: 0, queued: false, before: null, after: null }
    }
}

/// The tasks waiting on one side of a channel, first to last, linked
/// through their waiters, so that waiting takes no room of the channel's.
/// With the channel locked.
pub(super) struct Queue {
    first: *mut Waiter,
    last: *mut Waiter,
}

impl Queue {
    pub(super) const fn new() -> Queue {
        Queue { first: std::ptr::null_mut(), last: std::ptr::null_mut() }
    }

    pub(super) unsafe fn push(&mut self, waiter: *mut Waiter) {
        unsafe {
            (*waiter).queued = true;
            (*waiter).before = self.last;
            (*waiter).after = std::ptr::null_mut();
            match self.last.is_null() {
                true => self.first = waiter,
                false => (*self.last).after = waiter,
            }
        }
        self.last = waiter;
    }

    pub(super) unsafe fn pop(&mut self) -> Option<*mut Waiter> {
        let first = self.first;
        if first.is_null() {
            return None;
        }
        unsafe { self.remove(first) };
        Some(first)
    }

    /// Takes the waiter out, if it is still in the queue.
    pub(super) unsafe fn remove(&mut self, waiter: *mut Waiter) {
        unsafe {
            if !(*waiter).queued {
                return;
            }
            let (before, after) = ((*waiter).before, (*waiter).after);
            match before.is_null() {
                true => self.first = after,
                false => (*before).after = after,
            }
            match after.is_null() {
                true => self.last = before,
                false => (*after).before = before,
            }
            (*waiter).queued = false;
        }
    }
}

pub(super) const MOVED: u8 = 1;
pub(super) const CLOSED: u8 = 2;
/// A send ended because no receiver was left to take its value.
pub(super) const DISCARDED: u8 = 3;

/// Whether a channel that discards drops what is sent now: no `Receiver`
/// is left, only its sender's hold. With the channel locked.
pub(super) fn discarding(c: &ChannelObject) -> bool {
    c.discard && c.rc.load(Ordering::Acquire) <= c.senders
}

/// A channel (11.13). `rc` counts the `Receiver` handles and its sender's
/// hold; `senders` is 1 while the sender has references, and the channel
/// closes when it reaches zero. A receiver only waits while the buffer is
/// empty, and a sender only while it is full.
#[repr(C)]
pub struct ChannelObject {
    pub(super) rc: AtomicUsize,
    pub(super) lock: AtomicBool,
    pub(super) closed: bool,
    pub(super) senders: usize,
    /// `discardWhenAbandoned`: once no `Receiver` is left, sends drop their
    /// values at once.
    pub(super) discard: bool,
    /// `usize::MAX` when unbounded; 0 for a rendezvous.
    pub(super) capacity: usize,
    pub(super) size: usize,
    pub(super) align: usize,
    pub(super) release: Option<Release>,
    /// Visits a value for the cycle collector, when it may refer back to
    /// the channel, which is then registered with it.
    pub(super) visit: Option<Visit>,
    /// The buffered values' bytes, `count` values of `size` bytes each,
    /// and the room after the channel that it may hold them in.
    pub(super) buffer: Ring,
    pub(super) count: usize,
    inline: usize,
    pub(super) receiving: Queue,
    pub(super) sending: Queue,
    /// Its `Sender`, which every `copy()` is another reference to: the
    /// channel closes when the last of them goes, as it would when the last
    /// of many senders went, and copying makes nothing.
    pub(super) sender: SenderObject,
}

/// The `Sender` of a channel, inside it.
#[repr(C)]
pub struct SenderObject {
    pub(super) rc: AtomicUsize,
    pub(super) channel: *mut ChannelObject,
}

/// The most room a bounded channel takes for its values when it is made.
const PREALLOCATED: usize = 64 * 1024;

/// The values a channel holds, first to last, as bytes in a ring: in the
/// channel's own allocation when it is bounded and they fit there, as they
/// then always do, or on the heap, where the ring grows as it needs. It has
/// room for a whole number of them, so each is in one piece. With the
/// channel locked.
pub(crate) struct Ring {
    data: *mut u8,
    room: usize,
    start: usize,
    len: usize,
    /// Whether `data` is the ring's to free, rather than the channel's.
    owned: bool,
}

unsafe impl Send for Ring {}

impl Ring {
    pub(crate) const fn new() -> Ring {
        Ring { data: std::ptr::null_mut(), room: 0, start: 0, len: 0, owned: false }
    }

    fn with_room(room: usize, size: usize) -> Ring {
        let mut ring = Ring::new();
        ring.grow(room, size);
        ring
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// Where the byte `offset` bytes after the first is, for an offset
    /// within the room: a subtraction, where `%` would divide.
    fn at(&self, offset: usize) -> usize {
        let at = self.start + offset;
        if at >= self.room { at - self.room } else { at }
    }

    /// Where the value `offset` bytes after the first is.
    fn place(&self, offset: usize) -> *mut u8 {
        unsafe { self.data.add(self.at(offset)) }
    }

    /// The byte `offset` bytes after the first.
    pub(crate) fn byte(&self, offset: usize) -> u8 {
        unsafe { *self.data.add(self.at(offset)) }
    }

    /// Copies the value of `size` bytes that is `offset` bytes after the first
    /// to `out`.
    pub(crate) fn read(&self, offset: usize, out: *mut u8, size: usize) {
        if size == 0 {
            return;
        }
        unsafe { copy(self.place(offset), out, size) };
    }

    /// Adds the `size` bytes at `value` after the last.
    pub(crate) fn push(&mut self, value: *const u8, size: usize) {
        if size == 0 {
            return;
        }
        if self.len + size > self.room {
            self.grow(self.len + size, size);
        }
        unsafe { copy(value, self.place(self.len), size) };
        self.len += size;
    }

    /// Moves the first `size` bytes to `out`.
    pub(crate) fn pop(&mut self, out: *mut u8, size: usize) {
        if size == 0 {
            return;
        }
        self.read(0, out, size);
        self.skip(size);
    }

    /// Takes the first `size` bytes out, which stay where they are.
    fn skip(&mut self, size: usize) {
        self.len -= size;
        self.start = if self.len == 0 { 0 } else { self.at(size) };
    }

    /// Moves the values, of `size` bytes, to a ring of its own with room for
    /// `needed` bytes.
    fn grow(&mut self, needed: usize, size: usize) {
        let room = needed.max(self.room * 2).max(64).next_multiple_of(size);
        let layout = std::alloc::Layout::array::<u8>(room).unwrap();
        let data = unsafe { std::alloc::alloc(layout) };
        if data.is_null() {
            std::alloc::handle_alloc_error(layout);
        }
        self.unrolled(data);
        self.free();
        (self.data, self.room, self.start, self.owned) = (data, room, 0, true);
    }

    /// Copies its bytes to `out`, first to last.
    fn unrolled(&self, out: *mut u8) {
        let first = self.len.min(self.room - self.start);
        unsafe {
            copy(self.data.add(self.start), out, first);
            copy(self.data, out.add(first), self.len - first);
        }
    }

    fn free(&mut self) {
        if self.owned {
            unsafe { std::alloc::dealloc(self.data, std::alloc::Layout::array::<u8>(self.room).unwrap()) };
        }
    }
}

/// Copies `size` bytes: a value of 8, as most are, in one load and one
/// store rather than a call.
#[inline(always)]
unsafe fn copy(from: *const u8, to: *mut u8, size: usize) {
    unsafe {
        match size {
            8 => to.cast::<u64>().write_unaligned(from.cast::<u64>().read_unaligned()),
            _ => std::ptr::copy_nonoverlapping(from, to, size),
        }
    }
}

impl Drop for Ring {
    fn drop(&mut self) {
        self.free();
    }
}

/// A channel's allocation with `inline` bytes of room for its values after
/// it, and where they start.
fn channel_layout(inline: usize) -> (std::alloc::Layout, usize) {
    std::alloc::Layout::new::<ChannelObject>().extend(std::alloc::Layout::array::<u8>(inline).unwrap()).unwrap()
}

/// `channel[T](capacity)` without its sender: the `Receiver`. A negative
/// capacity panics with `P0001`, and gives none where a `recover` stops it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_channel_new(
    capacity: i64,
    bounded: u8,
    size: usize,
    align: usize,
    release: Option<Release>,
    visit: Option<Visit>,
    location: *const Str,
    discard: u8,
) -> *mut ChannelObject {
    if bounded != 0 && capacity < 0 {
        crate::raise(
            1,
            &format!("a channel cannot hold {capacity} values: its capacity must not be negative"),
            location,
        );
        return std::ptr::null_mut();
    }
    LIVE_OBJECTS.made();
    // Room for what it may hold, as it fills: growing by doubling took seven
    // allocations to fill one of 64. In its own allocation, or, past a
    // limit, from that much on as it needs.
    let wanted = (capacity as usize).saturating_mul(size);
    let inline = if bounded != 0 && wanted <= PREALLOCATED { wanted } else { 0 };
    let (layout, offset) = channel_layout(inline);
    let channel = unsafe { std::alloc::alloc(layout) } as *mut ChannelObject;
    if channel.is_null() {
        std::alloc::handle_alloc_error(layout);
    }
    let buffer = if inline > 0 {
        Ring { data: unsafe { (channel as *mut u8).add(offset) }, room: inline, ..Ring::new() }
    } else if bounded != 0 && wanted > 0 {
        Ring::with_room(PREALLOCATED / size * size, size)
    } else {
        Ring::new()
    };
    unsafe {
        channel.write(ChannelObject {
            rc: AtomicUsize::new(1),
            lock: AtomicBool::new(false),
            closed: false,
            senders: 0,
            discard: discard != 0,
            capacity: if bounded != 0 { capacity as usize } else { usize::MAX },
            size,
            align: align.max(1),
            release,
            visit,
            buffer,
            count: 0,
            inline,
            receiving: Queue::new(),
            sending: Queue::new(),
            sender: SenderObject { rc: AtomicUsize::new(0), channel },
        })
    };
    if visit.is_some() {
        cycles::remember(channel as *const u8, Kind::Channel);
    }
    channel
}

/// Visits the buffered values for the cycle collector, where they are: compiled code
/// reads a value wherever it lies, and expects no alignment of it.
pub(crate) unsafe fn visit_channel(visitor: &mut Visitor, channel: *mut u8) {
    let c = unsafe { &*(channel as *const ChannelObject) };
    for index in 0..c.count {
        unsafe { visitor.visit(c.visit, c.buffer.place(index * c.size)) };
    }
}

/// The channel a sender sends to, for the cycle collector.
pub(crate) unsafe fn visit_sender(visitor: &mut Visitor, sender: *mut u8) {
    let channel = unsafe { (*(sender as *const SenderObject)).channel };
    visitor.edge(channel as *const u8, Kind::Channel, 0, 0);
}

/// Lets go of the values that a channel holds and no task has any more, where they
/// are.
pub(crate) unsafe fn clear_channel(channel: *mut u8) {
    let c = unsafe { &mut *(channel as *mut ChannelObject) };
    let (Some(release), true) = (c.release, c.size > 0) else { return };
    while c.count > 0 {
        let value = c.buffer.place(0);
        c.buffer.skip(c.size);
        c.count -= 1;
        unsafe { release.call(value) };
    }
}

/// The `Sender` of a channel just made, which `channel` returns; none of the
/// one that a panic did not make.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_sender_new(channel: *mut ChannelObject) -> *mut SenderObject {
    if channel.is_null() {
        return std::ptr::null_mut();
    }
    unsafe {
        let c = &mut *channel;
        // No other task has the channel yet.
        lock_unseen(&c.lock);
        c.senders = 1;
        unlock(&c.lock);
        c.rc.fetch_add(1, Ordering::Relaxed);
        c.sender.rc.store(1, Ordering::Relaxed);
        &raw mut c.sender
    }
}

/// `sender.copy()`: another reference to the channel's sender.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_sender_copy(sender: *mut SenderObject) -> *mut SenderObject {
    unsafe { (*sender).rc.fetch_add(1, Ordering::Relaxed) };
    sender
}

/// The first waiter of `queue` whose wait it can still claim, removed,
/// with its claim; waiters another operation claimed first are dropped.
pub(super) unsafe fn claim_first(queue: &mut Queue) -> Option<(*mut Waiter, Claim)> {
    while let Some(waiter) = unsafe { queue.pop() } {
        if let Some(claim) = unsafe { (*(*waiter).wait).claim((*waiter).index) } {
            return Some((waiter, claim));
        }
    }
    None
}

/// Ends the waits of a channel that just closed; returns the claims to
/// deliver.
pub(super) unsafe fn close_waits(c: &mut ChannelObject) -> Vec<Claim> {
    c.closed = true;
    let mut woken = Vec::new();
    while let Some(waiter) = unsafe { c.receiving.pop().or_else(|| c.sending.pop()) } {
        unsafe {
            if let Some(claim) = (*(*waiter).wait).claim((*waiter).index) {
                (*waiter).state = CLOSED;
                woken.push(claim);
            }
        }
    }
    woken
}

pub(super) const CLOSED_MESSAGE: &str = "cannot send on this channel: it was closed";

/// Moves the value at `value` into the channel if it can without waiting,
/// with the channel locked: `Some(claim)` with a receiver's to deliver, or
/// `None` when it must wait.
pub(super) unsafe fn try_send(c: &mut ChannelObject, value: *mut u8) -> Option<Option<Claim>> {
    unsafe {
        if let Some((receiver, claim)) = claim_first(&mut c.receiving) {
            std::ptr::copy_nonoverlapping(value, (*receiver).value, c.size);
            (*receiver).state = MOVED;
            tools::handed(current_id(), (*claim.task()).id);
            return Some(Some(claim));
        }
        if c.count < c.capacity {
            tools::sent(c as *const ChannelObject as usize, c.count, current_id());
            c.buffer.push(value, c.size);
            c.count += 1;
            return Some(None);
        }
        None
    }
}

/// Takes the next value into `out` if it can without waiting, with the
/// channel locked: `Some((found, task))`, where `found` is false once the
/// channel is closed and empty and `claim` a sender's to deliver.
pub(super) unsafe fn try_receive(c: &mut ChannelObject, out: *mut u8) -> Option<(bool, Option<Claim>)> {
    unsafe {
        if c.count > 0 {
            let channel = c as *const ChannelObject as usize;
            tools::taken(channel, c.count, current_id());
            c.buffer.pop(out, c.size);
            c.count -= 1;
            // A sender waiting for room moves its value in.
            let woken = claim_first(&mut c.sending).map(|(sender, claim)| {
                tools::sent(channel, c.count, (*claim.task()).id);
                c.buffer.push((*sender).value, c.size);
                c.count += 1;
                (*sender).state = MOVED;
                claim
            });
            return Some((true, woken));
        }
        // A rendezvous: take the value from a waiting sender.
        if let Some((sender, claim)) = claim_first(&mut c.sending) {
            std::ptr::copy_nonoverlapping((*sender).value, out, c.size);
            (*sender).state = MOVED;
            tools::handed((*claim.task()).id, current_id());
            return Some((true, Some(claim)));
        }
        if c.closed {
            return Some((false, None));
        }
        None
    }
}

/// `sender.send(value)`: moves the value at `value` into the channel,
/// waiting while it is full; panics with `P0012` if it is closed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_channel_send(sender: *mut SenderObject, value: *mut u8, location: *const Str) {
    unsafe {
        let c = &mut *(*sender).channel;
        tools::channel_used(SENDING, c as *const ChannelObject as usize);
        if stops() {
            drop_unsent(c, value);
            crate::panics::start_noted();
            return;
        }
        lock_alone(&c.lock);
        if c.closed {
            unlock(&c.lock);
            // The panic first, so that what the value holds is dropped by it:
            // a task is cancelled and a process ended, not waited for.
            crate::raise(12, CLOSED_MESSAGE, location);
            drop_unsent(c, value);
            return;
        }
        if discarding(c) {
            unlock(&c.lock);
            drop_unsent(c, value);
            return;
        }
        if let Some(woken) = try_send(c, value) {
            unlock(&c.lock);
            deliver_all(woken);
            return;
        }
        let wait = Wait::new();
        let mut waiter = Waiter::new(Arc::as_ptr(&wait), 0, value);
        c.sending.push(&mut waiter);
        unlock(&c.lock);
        let channel = c as *const ChannelObject as usize;
        if blocked_in(SENDING, channel, || wait.block_on_task()) == CANCELLED {
            lock(&c.lock);
            c.sending.remove(&mut waiter);
            unlock(&c.lock);
            drop_unsent(c, value);
            crate::panics::start_noted();
            return;
        }
        match std::ptr::read_volatile(&waiter.state) {
            CLOSED => {
                crate::raise(12, CLOSED_MESSAGE, location);
                drop_unsent(c, value);
            }
            DISCARDED => drop_unsent(c, value),
            _ => {}
        }
    }
}

/// `std.internal.channel`'s `offer` (`wait` 1) and `tryOffer`: sends the
/// value, waiting for room only when `wait` is set, and gives 0 when sent,
/// 1 when the channel is full and it did not wait, 2 once the channel is
/// closed, or the task that would wait cancelled: `tryOffer` answers in a
/// cancelled task too. A value not sent is released.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_channel_offer(sender: *mut SenderObject, value: *mut u8, wait: u8) -> i64 {
    const SENT: i64 = 0;
    const FULL: i64 = 1;
    const SHUT: i64 = 2;
    unsafe {
        let c = &mut *(*sender).channel;
        if wait != 0 && stops() {
            drop_unsent(c, value);
            crate::panics::start_noted();
            return SHUT;
        }
        lock_alone(&c.lock);
        if c.closed {
            unlock(&c.lock);
            drop_unsent(c, value);
            return SHUT;
        }
        if discarding(c) {
            unlock(&c.lock);
            drop_unsent(c, value);
            return SENT;
        }
        if let Some(woken) = try_send(c, value) {
            unlock(&c.lock);
            deliver_all(woken);
            return SENT;
        }
        if wait == 0 {
            unlock(&c.lock);
            drop_unsent(c, value);
            return FULL;
        }
        let blocked = Wait::new();
        let mut waiter = Waiter::new(Arc::as_ptr(&blocked), 0, value);
        c.sending.push(&mut waiter);
        unlock(&c.lock);
        if blocked_in(SENDING, c as *const ChannelObject as usize, || blocked.block_on_task()) == CANCELLED {
            lock(&c.lock);
            c.sending.remove(&mut waiter);
            unlock(&c.lock);
            drop_unsent(c, value);
            crate::panics::start_noted();
            return SHUT;
        }
        match std::ptr::read_volatile(&waiter.state) {
            CLOSED => {
                drop_unsent(c, value);
                SHUT
            }
            DISCARDED => {
                drop_unsent(c, value);
                SENT
            }
            _ => SENT,
        }
    }
}

/// The channel a sender sends to.
pub(crate) unsafe fn channel_of(sender: *mut SenderObject) -> *mut ChannelObject {
    unsafe { (*sender).channel }
}

/// Whether no `Receiver` of a sender's channel is left to take its values.
pub(crate) unsafe fn unheard(sender: *mut SenderObject) -> bool {
    unsafe {
        let c = &*(*sender).channel;
        c.rc.load(Ordering::Acquire) <= c.senders
    }
}

/// Sends a value without waiting, from outside any task, as a signal is
/// (`signals`): not when the channel is closed or full, or when the last
/// value it holds is the same, which this one joins.
pub(crate) unsafe fn offer_new(sender: *mut SenderObject, value: *mut u8) {
    unsafe {
        let c = &mut *(*sender).channel;
        lock(&c.lock);
        let size = c.size;
        let last = c.buffer.len().wrapping_sub(size);
        let same = c.count > 0 && (0..size).all(|at| c.buffer.byte(last + at) == *value.add(at));
        let woken = if c.closed || same { None } else { try_send(c, value) };
        unlock(&c.lock);
        deliver_all(woken.flatten());
    }
}

/// Sends a value without waiting, from outside any task, in place of the
/// one the channel holds and no receiver took yet: a channel of one value
/// of plain data then gives the latest, as `terminal`'s sizes.
pub(crate) unsafe fn offer_latest(sender: *mut SenderObject, value: *mut u8) {
    unsafe {
        let c = &mut *(*sender).channel;
        lock(&c.lock);
        if c.count > 0 && c.release.is_none() {
            let mut older = vec![0u8; c.size];
            c.buffer.pop(older.as_mut_ptr(), c.size);
            c.count -= 1;
        }
        let woken = if c.closed { None } else { try_send(c, value) };
        unlock(&c.lock);
        deliver_all(woken.flatten());
    }
}

/// Takes out the values of plain data that a channel holds.
pub(crate) unsafe fn empty(sender: *mut SenderObject) {
    unsafe {
        let c = &mut *(*sender).channel;
        lock(&c.lock);
        let mut value = vec![0u8; c.size];
        while c.count > 0 {
            c.buffer.pop(value.as_mut_ptr(), c.size);
            c.count -= 1;
        }
        unlock(&c.lock);
    }
}

/// A value a cancelled task did not send: it was the channel's to release.
pub(super) unsafe fn drop_unsent(c: &ChannelObject, value: *mut u8) {
    if let Some(release) = c.release {
        unsafe { release.call(value) };
    }
}

/// The same in a `select`, whose objects are locked: for when they no longer are.
fn unsent(c: &ChannelObject, value: *mut u8) -> Gave {
    c.release.map_or(Gave::Value, |release| Gave::Unsent(release, value))
}

/// `receiver.receive()`: moves the next value into `out` and returns 1, or
/// returns 0 once the channel is closed and empty, or if the task is
/// cancelled (in a `defer`, only when it would wait).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_channel_receive(channel: *mut ChannelObject, out: *mut u8) -> u8 {
    unsafe {
        tools::channel_used(RECEIVING, channel as usize);
        let c = &mut *channel;
        if stops() {
            crate::panics::start_noted();
            return 0;
        }
        lock_alone(&c.lock);
        if let Some((found, woken)) = try_receive(c, out) {
            unlock(&c.lock);
            deliver_all(woken);
            return found as u8;
        }
        let wait = Wait::new();
        let mut waiter = Waiter::new(Arc::as_ptr(&wait), 0, out);
        c.receiving.push(&mut waiter);
        unlock(&c.lock);
        let _held = holds_clock(|| crate::signals::brings(channel));
        if blocked_in(RECEIVING, channel as usize, || wait.block_on_task()) == CANCELLED {
            lock(&c.lock);
            c.receiving.remove(&mut waiter);
            unlock(&c.lock);
            crate::panics::start_noted();
            return 0;
        }
        (std::ptr::read_volatile(&waiter.state) == MOVED) as u8
    }
}

/// `receiver.receive(timeout: delay)`: like `receive`, but gives 0 if
/// nothing arrives within `nanos`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_channel_receive_timeout(channel: *mut ChannelObject, out: *mut u8, nanos: i64) -> u8 {
    let mut cases = [
        Case { kind: RECEIVE, found: 0, handle: channel as *mut u8, value: out, nanos: 0 },
        Case { kind: SLEEP, found: 0, handle: std::ptr::null_mut(), value: std::ptr::null_mut(), nanos },
    ];
    let won = unsafe { select_within(&mut cases) };
    (won == 0 && cases[0].found != 0) as u8
}

/// `sender.close()`: later sends panic, and receivers get what is buffered
/// and then `none`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_channel_close(sender: *mut SenderObject) {
    unsafe {
        let c = &mut *(*sender).channel;
        lock_alone(&c.lock);
        let woken = if c.closed { Vec::new() } else { close_waits(c) };
        unlock(&c.lock);
        deliver_all(woken);
    }
}

/// `isClosed()` of a `Sender` (`sender` is 1) or a `Receiver`; with
/// `sender` 2, `isAbandoned()`: whether no `Receiver` of a sender's channel
/// is left.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_channel_closed(handle: *mut u8, sender: u8) -> u8 {
    unsafe {
        let c = if sender != 0 { &*(*(handle as *mut SenderObject)).channel } else { &*(handle as *mut ChannelObject) };
        if sender == 2 {
            reads(c.receivers());
            lock_unseen(&c.lock);
        } else {
            lock_alone(&c.lock);
        }
        let closed = if sender == 2 { c.rc.load(Ordering::Acquire) <= c.senders } else { c.closed };
        unlock(&c.lock);
        closed as u8
    }
}

/// Releases a `Sender`; the channel closes when its last one goes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_sender_release(sender: *mut SenderObject) {
    if sender.is_null() {
        return;
    }
    unsafe {
        if (*sender).rc.fetch_sub(1, Ordering::Release) != 1 {
            return;
        }
        std::sync::atomic::fence(Ordering::Acquire);
        let channel = (*sender).channel;
        let c = &mut *channel;
        lock_alone(&c.lock);
        c.senders = 0;
        let woken = if !c.closed { close_waits(c) } else { Vec::new() };
        let left = c.count != 0;
        unlock(&c.lock);
        deliver_all(woken);
        // The last to go lets go of the values left, to which no sender adds.
        if left && c.release.is_some() && crate::race::on() {
            receiver_goes(channel);
        }
        tondo_rt_receiver_release(channel);
    }
}

impl ChannelObject {
    /// What the orders of a test know its receivers by, apart from what it
    /// holds, but where a send asks for them too.
    fn receivers(&self) -> usize {
        match self.discard {
            true => &raw const self.lock as usize,
            false => self as *const ChannelObject as usize,
        }
    }
}

/// For the orders of a test, before a reference to `channel` goes: one of its
/// receivers, or its senders'. Only the last receiver's is seen, by
/// `isAbandoned()`, and the last of all, which lets go of the values left.
#[cold]
#[inline(never)]
pub(super) fn receiver_goes(channel: *mut ChannelObject) {
    apart();
    let c = unsafe { &*channel };
    let left = c.rc.load(Ordering::Relaxed);
    if left == 1 || c.senders != 0 && left <= c.senders + 1 { touch(c.receivers()) } else { reads_here(c.receivers()) }
}

/// Gives up a reference to a channel that discards: whether it was the last.
/// Where it was the last `Receiver`, the senders waiting for room drop their
/// values, and so do later ones. The count goes down with the channel locked,
/// for the last reference too: whoever gave up one before has let go of the
/// lock by then, after which it touches nothing of the channel (`unlock`), and
/// the last may free it.
unsafe fn last_of_discarding(channel: *mut ChannelObject) -> bool {
    unsafe {
        let c = &mut *channel;
        match c.rc.load(Ordering::Relaxed) {
            // Nobody is left to come before or after, for the orders of a test.
            1 => lock_unseen(&c.lock),
            _ => lock_alone(&c.lock),
        }
        let last = c.rc.fetch_sub(1, Ordering::Release) == 1;
        let mut woken = Vec::new();
        if !last && discarding(c) {
            while let Some((waiter, claim)) = claim_first(&mut c.sending) {
                (*waiter).state = DISCARDED;
                woken.push(claim);
            }
        }
        unlock(&c.lock);
        // Of the waits of the tasks it wakes, and nothing of the channel.
        deliver_all(woken);
        last
    }
}

/// Releases a `Receiver`, or a sender's hold on its channel; the last one
/// frees the channel and the values still buffered.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_receiver_release(channel: *mut ChannelObject) {
    if channel.is_null() {
        return;
    }
    unsafe {
        // Read while this reference holds the channel, which may be gone after it.
        let last = match (*channel).discard {
            true => last_of_discarding(channel),
            false => (*channel).rc.fetch_sub(1, Ordering::Release) == 1,
        };
        if !last {
            return;
        }
        std::sync::atomic::fence(Ordering::Acquire);
        if (*channel).visit.is_some() {
            cycles::forget(channel as *const u8);
        }
        crate::live::forget_object(channel as usize);
        clear_channel(channel.cast());
        let c = &mut *channel;
        let layout = channel_layout(c.inline).0;
        LIVE_OBJECTS.gone_at(channel as usize, layout.size());
        std::ptr::drop_in_place(channel);
        std::alloc::dealloc(channel as *mut u8, layout);
    }
}

// ---------------------------------------------------------------------------
// select
// ---------------------------------------------------------------------------

pub(super) const RECEIVE: u8 = 0;
pub(super) const SEND: u8 = 1;
pub(super) const WAIT: u8 = 2;
pub(super) const NEXT: u8 = 3;
pub(super) const SLEEP: u8 = 4;

/// One operation of a `select` (11.14), as compiled code lays it out:
/// `handle` is the receiver's channel, the sender, the join or the group;
/// `value` the value sent, or where a received value or a result goes;
/// `found` tells whether `receive` or `next` produced one.
#[repr(C)]
pub struct Case {
    pub(super) kind: u8,
    pub(super) found: u8,
    pub(super) handle: *mut u8,
    pub(super) value: *mut u8,
    pub(super) nanos: i64,
}

impl Case {
    /// The lock of the object the operation waits on.
    unsafe fn lock(&self) -> Option<*const AtomicBool> {
        unsafe {
            match self.kind {
                RECEIVE => Some(&raw const (*(self.handle as *mut ChannelObject)).lock),
                SEND => Some(&raw const (*(*(self.handle as *mut SenderObject)).channel).lock),
                WAIT => Some(&raw const (*(self.handle as *mut JoinObject)).lock),
                NEXT => Some(&raw const (*(self.handle as *mut GroupObject)).lock),
                _ => None,
            }
        }
    }
}

/// A small generator for the random choice among ready operations; the
/// seed's, while exploring orders.
pub(super) fn random(bound: usize) -> usize {
    if let Some(seed) = exploring().filter(|_| !orders::runs_alone()) {
        return scripted(bound, None).unwrap_or_else(|| (seeded(seed) % bound as u64) as usize);
    }
    static STATE: AtomicUsize = AtomicUsize::new(0x9e37_79b9_7f4a_7c15);
    let mut x = STATE.load(Ordering::Relaxed);
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    STATE.store(x, Ordering::Relaxed);
    x % bound
}

/// A wait of `cases[0]` for as long as the timer `cases[1]` says: what is
/// ready already goes first, as a timeout of nothing is ready too.
pub(super) unsafe fn select_within(cases: &mut [Case; 2]) -> i64 {
    match unsafe { select(&mut cases[..1], false, std::ptr::null()) } {
        -1 => unsafe { select(cases, true, std::ptr::null()) },
        won => won,
    }
}

/// What a `select` keeps for each of its cases, as the objects to lock and
/// the order to try them in: on the stack for the few cases a `select`
/// has, on the heap past `FEW`, so that it allocates nothing to wait.
struct Few<T: Copy> {
    inline: [T; FEW],
    len: usize,
    heap: Vec<T>,
}

const FEW: usize = 8;

impl<T: Copy> Few<T> {
    fn new(filler: T, items: impl Iterator<Item = T>) -> Few<T> {
        let mut few = Few { inline: [filler; FEW], len: 0, heap: Vec::new() };
        for item in items {
            if few.heap.is_empty() && few.len < FEW {
                few.inline[few.len] = item;
            } else {
                if few.heap.is_empty() {
                    few.heap.extend_from_slice(&few.inline[..few.len]);
                }
                few.heap.push(item);
            }
            few.len += 1;
        }
        few
    }
}

impl<T: Copy + PartialEq> Few<T> {
    /// Moves the first of each run of equal items to the front: how many
    /// there are.
    fn partition_dedup_len(&mut self) -> usize {
        let items = &mut **self;
        let mut kept = 0;
        for at in 0..items.len() {
            if kept == 0 || items[at] != items[kept - 1] {
                items[kept] = items[at];
                kept += 1;
            }
        }
        kept
    }
}

impl<T: Copy> std::ops::Deref for Few<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        if self.heap.is_empty() { &self.inline[..self.len] } else { &self.heap }
    }
}

impl<T: Copy> std::ops::DerefMut for Few<T> {
    fn deref_mut(&mut self) -> &mut [T] {
        if self.heap.is_empty() { &mut self.inline[..self.len] } else { &mut self.heap }
    }
}

/// `select` over `count` operations at `cases`: completes the first that
/// is ready, chosen at random among those ready, and returns its index;
/// with `blocking` 0 (an `else` arm) returns -1 when none is, and -2 when
/// the task is cancelled.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_select(cases: *mut Case, count: usize, blocking: u8, location: *const Str) -> i64 {
    let cases = unsafe { std::slice::from_raw_parts_mut(cases, count) };
    unsafe { select(cases, blocking != 0, location) }
}

pub(super) unsafe fn select(cases: &mut [Case], blocking: bool, location: *const Str) -> i64 {
    if stops() {
        crate::panics::start_noted();
        return -2;
    }
    apart();
    unsafe {
        let mut order = Few::new(0, 0..cases.len());
        for i in (1..order.len()).rev() {
            order.swap(i, random(i + 1));
        }
        // Most often a value waits in one of the channels it receives from:
        // the first in its order that has one is taken with that channel
        // alone locked, and the senders of the others do not wait for it. A
        // channel locked meanwhile, or a case of another kind, leaves the
        // rest to the way below, as does a run that explores orders or that a
        // tool watches, whose steps are told there. What else asks for
        // attention is no reason for it, as another task that is cancelled:
        // that this one goes on `stops` has said, and a value that is there is
        // taken in either way.
        let explores = super::attended() && exploring().is_some();
        if !explores && !crate::race::on() && !crate::replay::on() {
            for &index in order.iter() {
                let case = &mut cases[index];
                if case.kind != RECEIVE {
                    break;
                }
                let channel = case.handle as *mut ChannelObject;
                if (*channel).lock.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
                    continue;
                }
                let taken = try_receive(&mut *channel, case.value);
                unlock(&(*channel).lock);
                if let Some((found, woken)) = taken {
                    case.found = found as u8;
                    deliver_all(woken);
                    return index as i64;
                }
            }
        }
        // Every object is locked, once and in address order, from checking
        // readiness until the task is registered everywhere.
        let mut locks = Few::new(std::ptr::null(), cases.iter().filter_map(|c| c.lock()));
        locks.sort_unstable();
        let unique = locks.partition_dedup_len();
        let locks = &locks[..unique];
        let lock_all = |locks: &[*const AtomicBool]| locks.iter().for_each(|l| lock(&**l));
        let unlock_all = |locks: &[*const AtomicBool]| locks.iter().for_each(|l| unlock(&**l));
        lock_all(locks);
        // A task's panic that a case meets goes on once the objects are
        // unlocked, and the code unwinds (language 15.9). A value that nobody is
        // left to receive is let go of then too.
        let mut gave = Gave::Value;
        for &index in order.iter() {
            let case = &mut cases[index];
            // A panic that a `recover` stops ends the `select` as a
            // cancellation would, and the code unwinds (language 15.9).
            if case.kind == SEND && (*(*(case.handle as *mut SenderObject)).channel).closed {
                unlock_all(locks);
                crate::raise(12, CLOSED_MESSAGE, location);
                return -2;
            }
            if let Some(woken) = try_case(case, &mut gave) {
                unlock_all(locks);
                deliver_all(woken);
                gave.go_on();
                return index as i64;
            }
        }
        if !blocking {
            unlock_all(locks);
            return -1;
        }
        let wait = Wait::new();
        let filler = Waiter::new(Arc::as_ptr(&wait), 0, std::ptr::null_mut());
        let mut waiters = Few::new(
            filler,
            cases.iter().enumerate().map(|(index, case)| Waiter::new(Arc::as_ptr(&wait), index, case.value)),
        );
        // The arms whose time ends by the deadline have a timer (`time_to_deadline`).
        let mut left = None;
        let mut timed = false;
        for (index, case) in cases.iter().enumerate() {
            let waiter: *mut Waiter = &mut waiters[index];
            match case.kind {
                RECEIVE => (*(case.handle as *mut ChannelObject)).receiving.push(waiter),
                SEND => (*(*(case.handle as *mut SenderObject)).channel).sending.push(waiter),
                WAIT => (*(case.handle as *mut JoinObject)).waiters.push((Arc::as_ptr(&wait), index)),
                NEXT => (*(case.handle as *mut GroupObject)).waiter = Some((Arc::as_ptr(&wait), index)),
                _ => {
                    let delay = Duration::from_nanos(case.nanos as u64);
                    timed |=
                        delay <= *left.get_or_insert_with(time_to_deadline) && add_timer(delay, wait.clone(), index);
                }
            }
        }
        unlock_all(locks);
        let brings = |case: &Case| case.kind == RECEIVE && crate::signals::brings(case.handle as *mut ChannelObject);
        let held = holds_clock(|| cases.iter().any(brings));
        let won = blocked_in(SELECT, counted(cases), || wait.block_on_task());
        drop(held);
        // Leave every queue the wait is still in.
        lock_all(locks);
        for (index, case) in cases.iter().enumerate() {
            let waiter: *mut Waiter = &mut waiters[index];
            match case.kind {
                RECEIVE => (*(case.handle as *mut ChannelObject)).receiving.remove(waiter),
                SEND => (*(*(case.handle as *mut SenderObject)).channel).sending.remove(waiter),
                WAIT => (*(case.handle as *mut JoinObject)).waiters.remove(Arc::as_ptr(&wait)),
                NEXT => {
                    let group = &mut *(case.handle as *mut GroupObject);
                    if group.waiter.is_some_and(|(w, _)| w == Arc::as_ptr(&wait)) {
                        group.waiter = None;
                    }
                }
                _ => {}
            }
        }
        let set = |case: &Case| {
            timed && case.kind == SLEEP && left.is_some_and(|left| Duration::from_nanos(case.nanos as u64) <= left)
        };
        let sleeps = cases.iter().enumerate().filter(|&(i, c)| i != won && set(c)).count();
        if won == CANCELLED {
            unlock_all(locks);
            timers_ended(sleeps);
            // What a wait with a timeout gives is the task's, or none.
            crate::panics::start_noted();
            return -2;
        }
        // The operation that won is complete but for what this task does.
        let case = &mut cases[won];
        match case.kind {
            RECEIVE => case.found = (waiters[won].state == MOVED) as u8,
            SEND if waiters[won].state == CLOSED => {
                unlock_all(locks);
                timers_ended(sleeps);
                crate::raise(12, CLOSED_MESSAGE, location);
                return -2;
            }
            SEND if waiters[won].state == DISCARDED => {
                gave = unsent(&*(*(case.handle as *mut SenderObject)).channel, case.value)
            }
            WAIT => gave = take(case.handle as *mut JoinObject, case.value),
            NEXT => {
                let group = &mut *(case.handle as *mut GroupObject);
                case.found = group_try_next(group, case.value, &mut gave).unwrap_or(false) as u8;
            }
            _ => {}
        }
        unlock_all(locks);
        if sleeps > 0 {
            timers_ended(sleeps);
        }
        gave.go_on();
        won as i64
    }
}

/// How many of the operations of a `select` are of each kind, a byte for
/// each kind, for a tool to say what the task waits for: the operations are
/// on its stack, where another thread cannot read them.
fn counted(cases: &[Case]) -> usize {
    cases.iter().fold(0, |counts, case| match counts >> (case.kind * 8) & 0xff {
        0xff => counts,
        _ => counts + (1 << (case.kind * 8)),
    })
}

/// What a task in a `select` waits for, in words, from what `counted` gave:
/// also a wait with a timeout, which is one of two operations.
pub(crate) fn awaited(counts: usize) -> String {
    let kinds = [
        (RECEIVE, "a value of a channel", "a value of one of", "channels"),
        (SEND, "room in a channel", "room in one of", "channels"),
        (WAIT, "a task to end", "the end of one of", "tasks"),
        (NEXT, "the next task of a group", "the next task of one of", "groups"),
        (SLEEP, "a time", "the first of", "times"),
    ];
    let parts: Vec<String> = kinds
        .iter()
        .filter_map(|(kind, one, some, of)| match counts >> (kind * 8) & 0xff {
            0 => None,
            1 => Some(one.to_string()),
            count => Some(format!("{some} {count} {of}")),
        })
        .collect();
    parts.join(" or ")
}

/// Completes one operation of a `select` if it is ready, with its object
/// locked; returns a claim to deliver, if any, and gives in `gave` what is
/// left for when the objects are unlocked: the panic of a task it waited for,
/// or a value to let go of.
pub(super) unsafe fn try_case(case: &mut Case, gave: &mut Gave) -> Option<Option<Claim>> {
    unsafe {
        match case.kind {
            RECEIVE => {
                let c = &mut *(case.handle as *mut ChannelObject);
                let (found, woken) = try_receive(c, case.value)?;
                case.found = found as u8;
                Some(woken)
            }
            SEND => {
                let c = &mut *(*(case.handle as *mut SenderObject)).channel;
                if discarding(c) {
                    *gave = unsent(c, case.value);
                    return Some(None);
                }
                try_send(c, case.value)
            }
            WAIT => {
                let join = case.handle as *mut JoinObject;
                if !(*join).done {
                    return None;
                }
                *gave = take(join, case.value);
                Some(None)
            }
            NEXT => {
                let group = &mut *(case.handle as *mut GroupObject);
                case.found = group_try_next(group, case.value, gave)? as u8;
                Some(None)
            }
            _ => (case.nanos <= 0).then_some(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Few, Queue, Ring, Waiter, lock_unseen, unlock};
    use std::sync::atomic::Ordering;

    /// A reference to a channel that discards goes with the channel locked, the last
    /// one too, which frees it: a release that has the lock, as this test does here,
    /// is in the channel still, and none meets one that was freed.
    #[test]
    fn the_last_reference_waits_for_the_release_before_it() {
        let new = || unsafe { super::tondo_rt_channel_new(1, 1, 8, 8, None, None, std::ptr::null(), 1) };
        // Whether the release of a reference to `channel` ends while its lock is held.
        let ends_beside_another = |channel: usize| {
            let lock = unsafe { &raw const (*(channel as *mut super::ChannelObject)).lock };
            lock_unseen(unsafe { &*lock });
            let (says, ended) = std::sync::mpsc::channel();
            let release = std::thread::spawn(move || {
                unsafe { super::tondo_rt_receiver_release(channel as *mut super::ChannelObject) };
                says.send(()).unwrap();
            });
            // Time is what is under test: that nothing happens meanwhile.
            let early = ended.recv_timeout(std::time::Duration::from_millis(300)).is_ok();
            let count =
                (!early).then(|| unsafe { (*(channel as *mut super::ChannelObject)).rc.load(Ordering::SeqCst) });
            // One that ended may have freed the channel, with its lock.
            if !early {
                unlock(unsafe { &*lock });
            }
            release.join().unwrap();
            (early, count)
        };
        let channel = new() as usize;
        unsafe { super::tondo_rt_sender_new(channel as *mut super::ChannelObject) };
        assert_eq!(ends_beside_another(channel), (false, Some(2)), "one that is not the last");
        assert_eq!(ends_beside_another(channel), (false, Some(1)), "the last");
    }

    /// A ring in room of another's keeps its values in order as they go around it,
    /// and moves them to room of its own when it grows past it, as its first is in the
    /// middle; each value is in one piece all the while, also of a size
    /// that no power of two is a multiple of; values of no bytes take none.
    #[test]
    fn a_ring_keeps_its_values_in_order() {
        type Value = [u32; 6];
        fn push(ring: &mut Ring, next: &mut u32) {
            ring.push([*next; 6].as_ptr().cast(), 24);
            *next += 1;
        }
        fn pop(ring: &mut Ring, first: &mut u32) {
            let mut out: Value = [0; 6];
            ring.pop(out.as_mut_ptr().cast(), 24);
            assert_eq!(out, [*first; 6]);
            *first += 1;
        }
        fn whole(ring: &Ring, values: std::ops::Range<u32>) {
            assert_eq!(ring.len(), values.len() * 24);
            for (n, value) in values.enumerate() {
                assert_eq!(unsafe { *(ring.place(n * 24) as *const Value) }, [value; 6]);
            }
        }
        let (mut next, mut first) = (0u32, 0u32);
        let mut room = [0u32; 12];
        let mut ring = Ring { data: room.as_mut_ptr().cast(), room: 48, ..Ring::new() };
        push(&mut ring, &mut next);
        for _ in 0..7 {
            push(&mut ring, &mut next);
            whole(&ring, first..next);
            pop(&mut ring, &mut first);
        }
        ring.push([].as_ptr(), 0);
        assert!(!ring.owned && ring.start != 0);
        for _ in 0..4 {
            push(&mut ring, &mut next);
        }
        assert!(ring.owned);
        for _ in 0..9 {
            push(&mut ring, &mut next);
            whole(&ring, first..next);
            pop(&mut ring, &mut first);
        }
        assert_eq!(ring.byte(24) as u32, first + 1);
        while ring.len() > 0 {
            pop(&mut ring, &mut first);
        }
        // The first room of a ring of its own, which was of 64 bytes, and the next ones.
        let mut ring = Ring::new();
        for _ in 0..9 {
            push(&mut ring, &mut next);
            push(&mut ring, &mut next);
            pop(&mut ring, &mut first);
            whole(&ring, first..next);
        }
    }

    /// The waiters of a queue leave it first to last, and one taken out
    /// anywhere, or twice, leaves the others linked as they were.
    #[test]
    fn a_queue_keeps_its_order_as_waiters_leave() {
        let mut waiters: Vec<Waiter> =
            (0..5).map(|index| Waiter::new(std::ptr::null(), index, std::ptr::null_mut())).collect();
        let at: Vec<*mut Waiter> = waiters.iter_mut().map(|w| w as *mut Waiter).collect();
        let mut queue = Queue::new();
        let drained = |queue: &mut Queue| {
            let mut out = Vec::new();
            while let Some(waiter) = unsafe { queue.pop() } {
                out.push(unsafe { (*waiter).index });
            }
            out
        };
        unsafe {
            at.iter().for_each(|&w| queue.push(w));
            // The middle, the first and the last; then one already out.
            queue.remove(at[2]);
            queue.remove(at[0]);
            queue.remove(at[4]);
            queue.remove(at[2]);
            assert_eq!(drained(&mut queue), [1, 3]);
            // Empty, it takes waiters again, also those that left it.
            queue.remove(at[1]);
            [at[4], at[0], at[2]].iter().for_each(|&w| queue.push(w));
            assert_eq!(queue.pop().map(|w| (*w).index), Some(4));
            queue.push(at[3]);
            queue.remove(at[3]);
            assert_eq!(drained(&mut queue), [0, 2]);
            assert!(queue.first.is_null() && queue.last.is_null());
        }
    }

    /// A value that waits is taken with its channel alone locked also while
    /// something asks for attention, as another task that is cancelled does: the
    /// other channel, locked here as by a sender in the middle of a send, is not
    /// waited for. In a process of its own, as what asks is one count for all.
    #[test]
    fn a_waiting_value_is_taken_alone_while_another_task_is_asked() {
        use super::*;
        const PATH: &str = "tasks::channels::tests::a_waiting_value_is_taken_alone_while_another_task_is_asked";
        if !crate::alone_in_process(PATH, |ended, out, errors| assert!(ended.success(), "{out}{errors}")) {
            return;
        }
        let taken = || unsafe {
            let made = || tondo_rt_channel_new(1, 1, 1, 1, None, None, std::ptr::null(), 0);
            let (ready, locked) = (made(), made());
            let (mut sent, mut first, mut second) = (7u8, 0u8, 0u8);
            assert!(try_send(&mut *ready, &mut sent).is_some());
            assert!(!(*locked).lock.swap(true, Ordering::Acquire));
            let case = |channel: *mut ChannelObject, value: &mut u8| Case {
                kind: RECEIVE,
                found: 0,
                handle: channel as *mut u8,
                value,
                nanos: 0,
            };
            let mut cases = [case(locked, &mut first), case(ready, &mut second)];
            let won = select(&mut cases, true, std::ptr::null());
            (won, cases[1].found, second)
        };
        crate::tasks::attend(true);
        let (told, tells) = std::sync::mpsc::channel();
        // Both orders of the two come within these turns.
        std::thread::spawn(move || (0..64).for_each(|_| told.send(taken()).unwrap()));
        for _ in 0..64 {
            let taken = tells.recv_timeout(Duration::from_secs(60)).expect("it waited for the other channel's lock");
            assert_eq!(taken, (1, 1, 7));
        }
    }

    /// A `select` locks each of its objects once: two cases on one channel
    /// lock it once, and every other channel still is locked.
    #[test]
    fn a_select_locks_each_object_once() {
        for (items, unique) in
            [(vec![3, 1, 3, 2, 1, 3], vec![1, 2, 3]), ((0..12).chain(0..12).collect(), (0..12).collect())]
        {
            let mut few = Few::new(0, items.into_iter());
            few.sort_unstable();
            let kept = few.partition_dedup_len();
            assert_eq!(&few[..kept], unique.as_slice());
        }
    }
}
