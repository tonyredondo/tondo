//! The shared collections of `std.sync` (standard library 14.4.4.2), built
//! for little contention: a hash map whose reads take no lock and whose
//! writes lock one stripe of it, a lock-free queue in segments, a lock-free
//! stack, and an array locked by stripes of slots.
//!
//! Memory a concurrent reader may still see is retired through epochs: an
//! operation pins the current epoch while it reads, and what a writer
//! removes is freed once every thread pinned at that point has moved on.
//! That is done in batches, but for values whose end another part of the
//! program sees, as a channel's end that closes: the operation that took
//! one out lets go of it before it returns, once the readers that may
//! still see it are done, which takes as long as their reads.

use super::cycles::{self, Kind, Taken, Visit, Visitor};
use super::{
    ArrayHeader, EqualGlue, LIVE_OBJECTS, MapGlue, MapObject, Release, Retain, element, tondo_rt_array_new,
    tondo_rt_array_release, tondo_rt_map_entry, tondo_rt_map_insert, tondo_rt_map_len, tondo_rt_map_new,
    tondo_rt_map_release,
};
use std::alloc::{Layout, alloc, dealloc};
use std::cell::Cell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicPtr, AtomicU8, AtomicUsize, Ordering, fence};

// ---------------------------------------------------------------------------
// Epochs
// ---------------------------------------------------------------------------

/// A thread that may pin epochs: its pinned epoch, and what it retired.
struct Participant {
    /// `epoch << 1 | 1` while pinned, 0 otherwise.
    state: AtomicUsize,
    /// What it retired, each with the last epoch that a reader of it may pin.
    garbage: Mutex<Vec<(usize, Garbage)>>,
    /// What to let go of as soon as no reader can see it.
    prompt: Mutex<Vec<Garbage>>,
    /// The participant registered before it; none is ever removed.
    next: *const Participant,
}

/// What a writer removed: work to run, in a box, or a node of a stack, as a
/// box for each would cost a `pop` an allocation.
enum Garbage {
    Work(Box<dyn FnOnce()>),
    StackNode(*mut StackNode),
}

// The lists of garbage grow with each removal of a map too, and move as they do:
// a node says itself how it is let go of, so that an entry is no larger.
const _: () = assert!(std::mem::size_of::<Garbage>() == std::mem::size_of::<Box<dyn FnOnce()>>());

impl Garbage {
    #[inline(always)]
    fn free(self) {
        match self {
            Garbage::Work(work) => crate::indirect::run(work),
            Garbage::StackNode(node) => unsafe { free_stack_node(node) },
        }
    }
}

// Garbage is freed by whichever thread collects it: it frees memory, and
// lets go of values that the program shares between threads.
unsafe impl Send for Garbage {}

static EPOCH: AtomicUsize = AtomicUsize::new(0);
/// The participant registered last, which leads to the others.
static PARTICIPANTS: AtomicPtr<Participant> = AtomicPtr::new(std::ptr::null_mut());

fn participants() -> impl Iterator<Item = &'static Participant> {
    let mut next = PARTICIPANTS.load(Ordering::Acquire) as *const Participant;
    std::iter::from_fn(move || {
        let participant = unsafe { next.as_ref()? };
        next = participant.next;
        Some(participant)
    })
}

/// The bit of `DEPTH` that says the outermost pin has something to let go
/// of at once when it ends.
const PROMPT: usize = 1 << (usize::BITS - 1);

thread_local! {
    static LOCAL: &'static Participant = {
        let participant = Box::leak(Box::new(Participant {
            state: AtomicUsize::new(0),
            garbage: Mutex::new(Vec::new()),
            prompt: Mutex::new(Vec::new()),
            next: std::ptr::null(),
        }));
        let mut head = PARTICIPANTS.load(Ordering::Relaxed);
        loop {
            participant.next = head;
            match PARTICIPANTS.compare_exchange_weak(head, participant, Ordering::Release, Ordering::Relaxed) {
                Ok(_) => break &*participant,
                Err(now) => head = now,
            }
        }
    };
    static DEPTH: Cell<usize> = const { Cell::new(0) };
    /// The spin locks of shared values this thread holds, counted for
    /// `none_pinned` where the runtime checks itself.
    #[cfg(any(debug_assertions, feature = "heap-checks"))]
    static SPINNING: Cell<usize> = const { Cell::new(0) };
}

/// Where a thread could wait: an operation of a shared value never waits
/// while pinned or holding one of their spin locks, as the epoch cannot
/// move past a pinned thread, and a task that went on on another thread
/// would end its pin, or let go of the lock, on the thread it left. A
/// runtime fault in debug builds and with the heap's checks; nothing in a
/// release.
#[inline(always)]
pub(crate) fn none_pinned(at: &str) {
    #[cfg(any(debug_assertions, feature = "heap-checks"))]
    {
        let (pins, locks) = (DEPTH.with(|d| d.get() & !PROMPT), SPINNING.with(|s| s.get()));
        if pins != 0 || locks != 0 {
            crate::runtime_fault(&format!(
                "{at} while an operation of a shared value holds {pins} pins of an epoch and {locks} spin locks: \
                 such an operation never waits"
            ));
        }
    }
    let _ = at;
}

/// Keeps the current epoch pinned: nothing retired from now on is freed
/// before it is dropped. An operation never waits while pinned.
struct Pin {
    participant: &'static Participant,
}

/// This thread's participant, and its depth of pins before this one, one
/// more from now. Never inlined, as `unpinned_here`: the end of a pin lets
/// go of what was retired, which may run the program's code, and an
/// operation that pins again after it may go on on another thread, whose
/// participant and depth are its own.
#[inline(never)]
fn pinned_here() -> (&'static Participant, usize) {
    (LOCAL.with(|p| *p), DEPTH.with(|d| d.replace(d.get() + 1)))
}

/// This thread's depth of pins, one less from now.
#[inline(never)]
fn unpinned_here() -> usize {
    DEPTH.with(|d| {
        d.set(d.get() - 1);
        d.get()
    })
}

fn pin() -> Pin {
    let (participant, depth) = pinned_here();
    if depth == 0 {
        participant.state.store(EPOCH.load(Ordering::Relaxed) << 1 | 1, Ordering::Relaxed);
        fence(Ordering::SeqCst);
    }
    Pin { participant }
}

impl Pin {
    /// Frees `garbage` once no thread can still see it.
    ///
    /// A reader may still find `garbage` once the epoch has moved by one, so it
    /// is marked with the next. The tail of a queue names a segment already
    /// retired until the push that linked the one after it, pinned meanwhile,
    /// moves it. And the processor may read the epoch before the others see the
    /// write that took `garbage` out: on arm64 any write, on x86-64 a plain one,
    /// as the map's. A fence here would end the second and not the first.
    ///
    /// No reader pins a later one: what is read is at least the epoch at the
    /// fence of the thread's outermost pin, which the epoch passes by one at most
    /// while that pin lasts. For the tail that pin is the push's: the pop reads
    /// the epoch once it saw the link, which was made under it. The epoch that the
    /// thread holds would not do, as `pin` may have stopped before it stored what
    /// it read, and the epoch gone on. Two models hold this:
    /// testing/models/tests/epoch.to and queue_tail.to.
    #[inline(always)]
    fn retire(&self, garbage: Garbage) {
        let epoch = EPOCH.load(Ordering::Relaxed) + 1;
        self.participant.garbage.lock().unwrap_or_else(|e| e.into_inner()).push((epoch, garbage));
    }

    /// The same for what goes once in many operations, apart from their code,
    /// which would keep fewer values in registers for it.
    #[cold]
    #[inline(never)]
    fn retire_seldom(&self, garbage: Garbage) {
        self.retire(garbage);
    }

    /// Frees `garbage` once no thread can still see it, before the operation
    /// that pinned returns, with `prompt`; otherwise as `retire` does.
    #[inline(always)]
    fn retire_now(&self, prompt: bool, garbage: Garbage) {
        if prompt { self.retire_prompt(garbage) } else { self.retire(garbage) }
    }

    #[inline(never)]
    fn retire_prompt(&self, garbage: Garbage) {
        self.participant.prompt.lock().unwrap_or_else(|e| e.into_inner()).push(garbage);
        DEPTH.with(|d| d.set(d.get() | PROMPT));
    }
}

impl Drop for Pin {
    #[inline(always)]
    fn drop(&mut self) {
        let depth = unpinned_here();
        if depth == 0 {
            self.participant.state.store(0, Ordering::Release);
            collect(self.participant, false);
        } else {
            let_go(self.participant);
        }
    }
}

/// Ends the outermost pin that has something to let go of at once, and
/// lets go of it, waiting for the epoch to move past it: the threads that
/// pinned an earlier one are reading, and an operation never waits while
/// pinned. An operation that what it lets go of runs lets go of its own
/// before it returns. An inner pin does nothing.
#[cold]
#[inline(never)]
fn let_go(participant: &'static Participant) {
    if DEPTH.with(|d| d.get()) != PROMPT {
        return;
    }
    DEPTH.with(|d| d.set(0));
    participant.state.store(0, Ordering::Release);
    // With no thread pinned, none is reading what was taken out, and one
    // that pins from now on finds it unlinked; else the epoch moves past it.
    // What a reader took a reference to before it unpinned comes first.
    fence(Ordering::SeqCst);
    if participants().any(|other| other.state.load(Ordering::Acquire) & 1 == 1) {
        // Read after the fence, so after all see what was taken out: one that
        // still reads it pinned this epoch at the latest.
        let due = EPOCH.load(Ordering::Relaxed) + 2;
        let mut spins = 0;
        while EPOCH.load(Ordering::Acquire) < due {
            try_advance();
            if EPOCH.load(Ordering::Acquire) < due {
                backoff(&mut spins);
            }
        }
    }
    // Only what is there now is due: letting go of a task's handle may wait
    // for it, and this task go on in another thread, while this one retires
    // more. Most often it is one value, taken without giving up the room.
    let mut prompt = participant.prompt.lock().unwrap_or_else(|e| e.into_inner());
    if prompt.len() == 1 {
        let garbage = prompt.pop();
        drop(prompt);
        garbage.into_iter().for_each(Garbage::free);
    } else {
        let all = std::mem::take(&mut *prompt);
        drop(prompt);
        all.into_iter().for_each(Garbage::free);
    }
    collect(participant, false);
}

/// Advances the epoch when every pinned thread has seen the current one.
fn try_advance() {
    let global = EPOCH.load(Ordering::Relaxed);
    fence(Ordering::SeqCst);
    for participant in participants() {
        let state = participant.state.load(Ordering::Relaxed);
        if state & 1 == 1 && state >> 1 != global {
            return;
        }
    }
    let _ = EPOCH.compare_exchange(global, global + 1, Ordering::Release, Ordering::Relaxed);
}

/// Frees what a participant retired that no reader can be on, once the epoch
/// is two past its mark, or all of it with `everything`.
fn collect(participant: &'static Participant, everything: bool) {
    let ready = {
        let mut garbage = participant.garbage.lock().unwrap_or_else(|e| e.into_inner());
        if !everything && garbage.len() < 64 {
            return;
        }
        try_advance();
        let global = EPOCH.load(Ordering::Acquire);
        // Only its own thread retires here, so the epochs are in order: with none
        // that goes yet, as most often in a batch's first looks, nothing is copied.
        let ready = garbage.partition_point(|(epoch, _)| everything || epoch + 2 <= global);
        if ready == 0 {
            return;
        }
        let keep = garbage.split_off(ready);
        std::mem::replace(&mut *garbage, keep)
    };
    for (_, garbage) in ready {
        garbage.free();
    }
}

/// Frees everything retired; the program has ended.
#[cfg_attr(not(tondo_staticlib), allow(dead_code))]
pub fn flush() {
    for participant in participants() {
        let prompt = std::mem::take(&mut *participant.prompt.lock().unwrap_or_else(|e| e.into_inner()));
        for garbage in prompt {
            garbage.free();
        }
        collect(participant, true);
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Keeps what it holds on its own cache line.
#[repr(align(64))]
struct Padded<T>(T);

impl<T> std::ops::Deref for Padded<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

/// Waits a little longer each time, then yields the thread.
fn backoff(spins: &mut u32) {
    if *spins < 7 {
        for _ in 0..1 << *spins {
            std::hint::spin_loop();
        }
        *spins += 1;
    } else {
        std::thread::yield_now();
    }
}

fn acquire(flag: &AtomicBool) {
    let mut spins = 0;
    while flag.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
        while flag.load(Ordering::Relaxed) {
            backoff(&mut spins);
        }
    }
    #[cfg(any(debug_assertions, feature = "heap-checks"))]
    SPINNING.with(|s| s.set(s.get() + 1));
}

fn release(flag: &AtomicBool) {
    flag.store(false, Ordering::Release);
    #[cfg(any(debug_assertions, feature = "heap-checks"))]
    SPINNING.with(|s| s.set(s.get() - 1));
}

/// Copies a value of `size` bytes and takes a reference for the copy.
unsafe fn copy_retained(from: *const u8, to: *mut u8, size: usize, retain: Option<Retain>) {
    unsafe {
        std::ptr::copy_nonoverlapping(from, to, size);
        if let Some(retain) = retain {
            retain(to);
        }
    }
}

/// An index from the start, or from the end when negative; `None` outside.
fn position(index: i64, length: usize) -> Option<usize> {
    let index = if index < 0 { length as i64 + index } else { index };
    (0..length as i64).contains(&index).then_some(index as usize)
}

/// A scratch buffer of `size` bytes aligned for any value.
fn scratch(size: usize) -> Vec<u64> {
    vec![0; size.div_ceil(8).max(1)]
}

/// The number of stripes of locks: several per worker, which are what
/// contend.
fn stripe_count() -> usize {
    let cores = crate::config::workers();
    (cores * 4).next_power_of_two().clamp(8, 256)
}

// ---------------------------------------------------------------------------
// Map and set
// ---------------------------------------------------------------------------

/// `sync.Map` and `sync.Set` (a map whose values have no size). Readers walk
/// the buckets without locks; a writer locks the stripe of its bucket.
/// Growing locks every stripe and copies the nodes into a new table.
#[repr(C)]
pub struct SharedMap {
    rc: AtomicUsize,
    table: AtomicPtr<Table>,
    stripes: Box<[Padded<Stripe>]>,
    entry_size: usize,
    value_offset: usize,
    glue: *const MapGlue,
}

/// A lock, and the number of entries in the buckets it guards.
struct Stripe {
    lock: AtomicBool,
    count: AtomicIsize,
}

struct Table {
    buckets: Box<[AtomicPtr<Node>]>,
}

/// An entry: the key, then the value at `value_offset`, after this header.
/// Nodes never change once linked; replacing a value links a new node.
#[repr(C)]
struct Node {
    next: AtomicPtr<Node>,
    hash: u64,
}

const NODE_HEADER: usize = 16;

impl SharedMap {
    fn glue(&self) -> &MapGlue {
        unsafe { &*self.glue }
    }

    fn value_size(&self) -> usize {
        self.entry_size - self.value_offset
    }

    fn node_layout(&self) -> Layout {
        Layout::from_size_align(NODE_HEADER + self.entry_size, 16).unwrap()
    }

    /// A node holding the key and value at those addresses, which move in.
    unsafe fn node(&self, hash: u64, key: *const u8, value: *const u8) -> *mut Node {
        unsafe {
            let node = alloc(self.node_layout()) as *mut Node;
            node.write(Node { next: AtomicPtr::new(std::ptr::null_mut()), hash });
            std::ptr::copy_nonoverlapping(key, key_of(node), self.value_offset);
            std::ptr::copy_nonoverlapping(value, key_of(node).add(self.value_offset), self.value_size());
            node
        }
    }

    unsafe fn value_of(&self, node: *mut Node) -> *mut u8 {
        unsafe { key_of(node).add(self.value_offset) }
    }

    /// Frees a node unlinked from the table; `owned` when it still holds
    /// its key and value.
    fn retire_node(&self, pin: &Pin, node: *mut Node) {
        let (glue, layout, offset) = (self.glue, self.node_layout(), self.value_offset);
        let work = move || unsafe { free_node(node, glue, layout, offset, true) };
        pin.retire_now(self.glue().prompt != 0, Garbage::Work(Box::new(work)));
    }

    /// The stripe of a bucket.
    fn stripe(&self, bucket: usize) -> &Stripe {
        &self.stripes[bucket % self.stripes.len()]
    }

    /// Locks the stripe of the bucket for `hash`; returns the table, which
    /// cannot grow while the lock is held, and the bucket.
    unsafe fn lock_bucket(&self, hash: u64) -> (&Table, usize) {
        loop {
            let table = self.table.load(Ordering::Acquire);
            let length = unsafe { &*table }.buckets.len();
            let bucket = hash as usize & (length - 1);
            acquire(&self.stripe(bucket).lock);
            if self.table.load(Ordering::Acquire) == table {
                return (unsafe { &*table }, bucket);
            }
            release(&self.stripe(bucket).lock);
        }
    }

    /// The node holding `key` in a bucket, and the link that points to it.
    unsafe fn find(
        &self,
        table: &Table,
        bucket: usize,
        hash: u64,
        key: *const u8,
    ) -> Option<(*const AtomicPtr<Node>, *mut Node)> {
        let mut link: *const AtomicPtr<Node> = &table.buckets[bucket];
        loop {
            let node = unsafe { (*link).load(Ordering::Acquire) };
            if node.is_null() {
                return None;
            }
            unsafe {
                if (*node).hash == hash && (self.glue().key_eq)(key_of(node), key) != 0 {
                    return Some((link, node));
                }
                link = &(*node).next;
            }
        }
    }

    /// Links a new node at the head of its bucket; returns whether the
    /// table should grow.
    unsafe fn link(&self, table: &Table, bucket: usize, node: *mut Node) -> bool {
        unsafe {
            (*node).next.store(table.buckets[bucket].load(Ordering::Relaxed), Ordering::Relaxed);
            table.buckets[bucket].store(node, Ordering::Release);
        }
        let stripe = self.stripe(bucket);
        let count = stripe.count.fetch_add(1, Ordering::Relaxed) + 1;
        let budget = (table.buckets.len() / self.stripes.len()).max(1) * 2;
        count as usize > budget
    }

    /// Doubles the table, unless another writer already replaced `seen`.
    unsafe fn grow(&self, seen: *mut Table) {
        for stripe in self.stripes.iter() {
            acquire(&stripe.lock);
        }
        if self.table.load(Ordering::Acquire) == seen {
            let old = unsafe { &*seen };
            let length = old.buckets.len() * 2;
            let buckets: Box<[AtomicPtr<Node>]> = (0..length).map(|_| AtomicPtr::new(std::ptr::null_mut())).collect();
            for bucket in old.buckets.iter() {
                let mut node = bucket.load(Ordering::Acquire);
                while !node.is_null() {
                    unsafe {
                        // The copy takes over the key and value.
                        let copy = self.node((*node).hash, key_of(node), self.value_of(node));
                        let slot = &buckets[(*node).hash as usize & (length - 1)];
                        (*copy).next.store(slot.load(Ordering::Relaxed), Ordering::Relaxed);
                        slot.store(copy, Ordering::Relaxed);
                        node = (*node).next.load(Ordering::Acquire);
                    }
                }
            }
            self.table.store(Box::into_raw(Box::new(Table { buckets })), Ordering::Release);
            let (glue, layout, offset) = (self.glue, self.node_layout(), self.value_offset);
            let seen = seen as usize;
            let work = move || unsafe { free_table(seen as *mut Table, glue, layout, offset, false) };
            pin().retire_seldom(Garbage::Work(Box::new(work)));
        }
        for stripe in self.stripes.iter() {
            release(&stripe.lock);
        }
    }
}

unsafe fn key_of(node: *mut Node) -> *mut u8 {
    unsafe { (node as *mut u8).add(NODE_HEADER) }
}

unsafe fn free_node(node: *mut Node, glue: *const MapGlue, layout: Layout, offset: usize, owned: bool) {
    unsafe {
        if owned {
            if let Some(release) = (*glue).key_release {
                release.call(key_of(node));
            }
            if let Some(release) = (*glue).value_release {
                release.call(key_of(node).add(offset));
            }
        }
        dealloc(node as *mut u8, layout);
    }
}

unsafe fn free_table(table: *mut Table, glue: *const MapGlue, layout: Layout, offset: usize, owned: bool) {
    unsafe {
        let table = Box::from_raw(table);
        for bucket in table.buckets.iter() {
            let mut node = bucket.load(Ordering::Relaxed);
            while !node.is_null() {
                let next = (*node).next.load(Ordering::Relaxed);
                free_node(node, glue, layout, offset, owned);
                node = next;
            }
        }
    }
}

/// `sync.Map(entries)` or `sync.Set(keys)`, from a value map or set that
/// it takes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_shared_map_from(
    source: *mut MapObject,
    entry_size: usize,
    value_offset: usize,
    glue: *const MapGlue,
) -> *mut SharedMap {
    let stripes: Box<[Padded<Stripe>]> = (0..stripe_count())
        .map(|_| Padded(Stripe { lock: AtomicBool::new(false), count: AtomicIsize::new(0) }))
        .collect();
    let buckets = (0..stripes.len() * 2).map(|_| AtomicPtr::new(std::ptr::null_mut())).collect();
    LIVE_OBJECTS.made();
    let map = Box::into_raw(Box::new(SharedMap {
        rc: AtomicUsize::new(1),
        table: AtomicPtr::new(Box::into_raw(Box::new(Table { buckets }))),
        stripes,
        entry_size,
        value_offset,
        glue,
    }));
    unsafe {
        let (key, value, old) = (scratch(entry_size), scratch(entry_size), scratch(entry_size));
        let (key, value, old) = (key.as_ptr() as *mut u8, value.as_ptr() as *mut u8, old.as_ptr() as *mut u8);
        let value_size = entry_size - value_offset;
        for index in 0..tondo_rt_map_len(source) {
            let entry = tondo_rt_map_entry(source, index);
            copy_retained(entry, key, value_offset, (*glue).key_retain);
            copy_retained(entry.add(value_offset), value, value_size, (*glue).value_retain);
            tondo_rt_shared_map_insert(map, key, value, old, 0);
        }
        tondo_rt_map_release(source, glue);
        if (*glue).key_visit.is_some() || (*glue).value_visit.is_some() {
            cycles::remember(map as *const u8, Kind::SharedMap);
        }
    }
    map
}

/// Visits the keys and values for the cycle collector.
pub(crate) unsafe fn visit_map(visitor: &mut Visitor, map: *mut u8) {
    unsafe {
        let m = &*(map as *const SharedMap);
        let (key, value) = (m.glue().key_visit, m.glue().value_visit);
        for bucket in (&*m.table.load(Ordering::Acquire)).buckets.iter() {
            let mut node = bucket.load(Ordering::Acquire);
            while !node.is_null() {
                visitor.visit(key, key_of(node));
                visitor.visit(value, m.value_of(node));
                node = (*node).next.load(Ordering::Acquire);
            }
        }
    }
}

/// Takes the entries out of a garbage map.
pub(crate) unsafe fn clear_map(map: *mut u8) -> Option<Taken> {
    let m = unsafe { &*(map as *const SharedMap) };
    let length = unsafe { &*m.table.load(Ordering::Acquire) }.buckets.len();
    let buckets = (0..length).map(|_| AtomicPtr::new(std::ptr::null_mut())).collect();
    let old = m.table.swap(Box::into_raw(Box::new(Table { buckets })), Ordering::AcqRel) as usize;
    for stripe in m.stripes.iter() {
        stripe.count.store(0, Ordering::Relaxed);
    }
    let (glue, layout, offset) = (m.glue, m.node_layout(), m.value_offset);
    Some(Box::new(move || unsafe { free_table(old as *mut Table, glue, layout, offset, true) }))
}

/// `get` (with `out`) or `contains` (without): 1 when the key is present,
/// with a copy of its value in `out`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_shared_map_get(map: *mut SharedMap, key: *const u8, out: *mut u8) -> u8 {
    super::tasks::shared_used(map as usize);
    unsafe {
        let m = &*map;
        let hash = (m.glue().hash)(key);
        let _pin = pin();
        let table = &*m.table.load(Ordering::Acquire);
        let bucket = hash as usize & (table.buckets.len() - 1);
        match m.find(table, bucket, hash, key) {
            Some((_, node)) => {
                if !out.is_null() {
                    copy_retained(m.value_of(node), out, m.value_size(), m.glue().value_retain);
                }
                1
            }
            None => 0,
        }
    }
}

/// `insert`: the key and value move in. Returns 1 when the key was present:
/// a map moves the replaced value to `old`; a set (`keep`) keeps its
/// element and releases the new key.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_shared_map_insert(
    map: *mut SharedMap,
    key: *const u8,
    value: *const u8,
    old: *mut u8,
    keep: u8,
) -> u8 {
    super::tasks::shared_used(map as usize);
    unsafe {
        let m = &*map;
        let hash = (m.glue().hash)(key);
        let pin = pin();
        let (table, bucket) = m.lock_bucket(hash);
        let mut unused = false;
        let present = match m.find(table, bucket, hash, key) {
            Some(_) if keep != 0 => {
                unused = true;
                true
            }
            Some((link, found)) => {
                // Readers may still copy the old value: the old node keeps its
                // reference until it is freed, and the caller gets its own.
                copy_retained(m.value_of(found), old, m.value_size(), m.glue().value_retain);
                let fresh = m.node(hash, key, value);
                (*fresh).next.store((*found).next.load(Ordering::Relaxed), Ordering::Relaxed);
                (*link).store(fresh, Ordering::Release);
                m.retire_node(&pin, found);
                true
            }
            None => {
                let grow = m.link(table, bucket, m.node(hash, key, value));
                release(&m.stripe(bucket).lock);
                if grow {
                    m.grow(table as *const Table as *mut Table);
                }
                return 0;
            }
        };
        release(&m.stripe(bucket).lock);
        // Letting go of a value runs its code, which may wait: never while
        // pinned or holding the stripe.
        drop(pin);
        if unused && let Some(release) = m.glue().key_release {
            release.call(key as *mut u8);
        }
        present as u8
    }
}

/// `remove`: 1 when the key was present, with its value moved to `out`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_shared_map_remove(map: *mut SharedMap, key: *const u8, out: *mut u8) -> u8 {
    super::tasks::shared_used(map as usize);
    unsafe {
        let m = &*map;
        let hash = (m.glue().hash)(key);
        let pin = pin();
        let (table, bucket) = m.lock_bucket(hash);
        let found = m.find(table, bucket, hash, key);
        if let Some((link, node)) = found {
            (*link).store((*node).next.load(Ordering::Relaxed), Ordering::Release);
            m.stripe(bucket).count.fetch_sub(1, Ordering::Relaxed);
            if !out.is_null() {
                copy_retained(m.value_of(node), out, m.value_size(), m.glue().value_retain);
            }
            m.retire_node(&pin, node);
        }
        release(&m.stripe(bucket).lock);
        found.is_some() as u8
    }
}

/// `compareExchange`: compares the value of the key, or its absence when
/// `expected` is null, and when it matches stores `desired`, which moves
/// in, or removes the key when it is null. The value seen is copied to
/// `out`. Returns bit 0 when it exchanged, and bit 1 when a value was seen.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_shared_map_exchange(
    map: *mut SharedMap,
    key: *const u8,
    expected: *const u8,
    desired: *const u8,
    out: *mut u8,
    value_eq: EqualGlue,
) -> u8 {
    super::tasks::shared_used(map as usize);
    unsafe {
        let m = &*map;
        let glue = m.glue();
        let hash = (glue.hash)(key);
        let pin = pin();
        let (table, bucket) = m.lock_bucket(hash);
        let found = m.find(table, bucket, hash, key);
        let matches = match (found, expected.is_null()) {
            (None, true) => true,
            (Some((_, node)), false) => value_eq(m.value_of(node), expected) != 0,
            _ => false,
        };
        let mut code = 0;
        if let Some((_, node)) = found {
            copy_retained(m.value_of(node), out, m.value_size(), glue.value_retain);
            code |= 2;
        }
        let mut grow = false;
        if matches {
            code |= 1;
            match (found, desired.is_null()) {
                (Some((link, node)), true) => {
                    (*link).store((*node).next.load(Ordering::Relaxed), Ordering::Release);
                    m.stripe(bucket).count.fetch_sub(1, Ordering::Relaxed);
                    m.retire_node(&pin, node);
                }
                (Some((link, node)), false) => {
                    let key_copy = scratch(m.value_offset);
                    copy_retained(key_of(node), key_copy.as_ptr() as *mut u8, m.value_offset, glue.key_retain);
                    let fresh = m.node(hash, key_copy.as_ptr() as *const u8, desired);
                    (*fresh).next.store((*node).next.load(Ordering::Relaxed), Ordering::Relaxed);
                    (*link).store(fresh, Ordering::Release);
                    m.retire_node(&pin, node);
                }
                (None, false) => {
                    let key_copy = scratch(m.value_offset);
                    copy_retained(key, key_copy.as_ptr() as *mut u8, m.value_offset, glue.key_retain);
                    grow = m.link(table, bucket, m.node(hash, key_copy.as_ptr() as *const u8, desired));
                }
                (None, true) => {}
            }
        }
        release(&m.stripe(bucket).lock);
        if grow {
            m.grow(table as *const Table as *mut Table);
        }
        // `desired`, when it does not move in, is let go of after the pin,
        // as `insert` lets go of its key.
        drop(pin);
        if !matches
            && !desired.is_null()
            && let Some(release) = glue.value_release
        {
            release.call(desired as *mut u8);
        }
        code
    }
}

/// The sum of the stripes' counts, taken without locks: exact unless
/// writers run at the same time.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_shared_map_length(map: *mut SharedMap) -> i64 {
    super::tasks::shared_used(map as usize);
    let total: isize = unsafe { (*map).stripes.iter().map(|s| s.count.load(Ordering::Relaxed)).sum() };
    total.max(0) as i64
}

/// `snapshot()`: a value map or set with the entries of one instant, taken
/// with every stripe locked.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_shared_map_snapshot(map: *mut SharedMap) -> *mut MapObject {
    super::tasks::shared_used(map as usize);
    unsafe {
        let m = &*map;
        let glue = m.glue();
        for stripe in m.stripes.iter() {
            acquire(&stripe.lock);
        }
        let mut result = tondo_rt_map_new(m.entry_size, m.value_offset);
        let (key, value, old) = (scratch(m.entry_size), scratch(m.entry_size), scratch(m.entry_size));
        let (key, value, old) = (key.as_ptr() as *mut u8, value.as_ptr() as *mut u8, old.as_ptr() as *mut u8);
        let table = &*m.table.load(Ordering::Acquire);
        for bucket in table.buckets.iter() {
            let mut node = bucket.load(Ordering::Acquire);
            while !node.is_null() {
                copy_retained(key_of(node), key, m.value_offset, glue.key_retain);
                copy_retained(m.value_of(node), value, m.value_size(), glue.value_retain);
                tondo_rt_map_insert(&mut result, key, value, old, m.glue, std::ptr::null_mut());
                node = (*node).next.load(Ordering::Acquire);
            }
        }
        for stripe in m.stripes.iter() {
            release(&stripe.lock);
        }
        result
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_shared_map_release(map: *mut SharedMap) {
    if map.is_null() {
        return;
    }
    unsafe {
        if (*map).rc.fetch_sub(1, Ordering::Release) != 1 {
            return;
        }
        fence(Ordering::Acquire);
        if (*(*map).glue).key_visit.is_some() || (*(*map).glue).value_visit.is_some() {
            cycles::forget(map as *const u8);
        }
        let m = Box::from_raw(map);
        free_table(m.table.load(Ordering::Relaxed), m.glue, m.node_layout(), m.value_offset, true);
        LIVE_OBJECTS.gone_at(map as usize, std::mem::size_of::<SharedMap>());
    }
}

// ---------------------------------------------------------------------------
// Queue
// ---------------------------------------------------------------------------

/// `sync.Queue`: a lock-free FIFO of segments. A producer reserves a
/// position with one atomic increment and fills it; a consumer takes the
/// position at the head once it is filled. A slot keeps a reference to its
/// value until its segment is freed, so observers may copy values that
/// consumers took meanwhile.
#[repr(C)]
pub struct SharedQueue {
    rc: AtomicUsize,
    head: Padded<AtomicPtr<Segment>>,
    tail: Padded<AtomicPtr<Segment>>,
    size: usize,
    retain: Option<Retain>,
    release: Option<Release>,
    visit: Option<Visit>,
    /// Whether a value taken out is let go of at once (`MapGlue::prompt`).
    prompt: bool,
}

struct Segment {
    head: Padded<AtomicUsize>,
    /// The next position to reserve; it may run past the capacity.
    tail: Padded<AtomicUsize>,
    next: AtomicPtr<Segment>,
    capacity: usize,
    /// The position of the first slot in the whole queue.
    base: usize,
    /// Each slot: a flag, then the value at offset 8. The flag is 1 once
    /// the value is in, and 2 when it was taken out and let go of apart.
    slots: *mut u8,
    slot_size: usize,
}

const FIRST_SEGMENT: usize = 32;
const LARGEST_SEGMENT: usize = 1024;

impl Segment {
    fn new(capacity: usize, base: usize, size: usize) -> *mut Segment {
        let slot_size = 8 + size.div_ceil(8) * 8;
        let slots = unsafe { alloc(Layout::from_size_align(slot_size * capacity, 8).unwrap()) };
        for index in 0..capacity {
            unsafe { (slots.add(index * slot_size) as *mut AtomicU8).write(AtomicU8::new(0)) };
        }
        Box::into_raw(Box::new(Segment {
            head: Padded(AtomicUsize::new(0)),
            tail: Padded(AtomicUsize::new(0)),
            next: AtomicPtr::new(std::ptr::null_mut()),
            capacity,
            base,
            slots,
            slot_size,
        }))
    }

    fn filled(&self, index: usize) -> &AtomicU8 {
        unsafe { &*(self.slots.add(index * self.slot_size) as *const AtomicU8) }
    }

    fn value(&self, index: usize) -> *mut u8 {
        unsafe { self.slots.add(index * self.slot_size + 8) }
    }

    /// Waits for the producer that reserved a slot to fill it.
    fn wait_filled(&self, index: usize) {
        let mut spins = 0;
        while self.filled(index).load(Ordering::Acquire) == 0 {
            backoff(&mut spins);
        }
    }

    /// The positions reserved in it: those below its tail and capacity.
    fn reserved(&self) -> usize {
        self.tail.load(Ordering::Acquire).min(self.capacity)
    }
}

/// Frees a segment and the values its filled slots hold.
unsafe fn free_segment(segment: *mut Segment, release: Option<Release>) {
    unsafe {
        if let Some(release) = release {
            let s = &*segment;
            for index in 0..s.capacity {
                if s.filled(index).load(Ordering::Relaxed) == 1 {
                    release.call(s.value(index));
                }
            }
        }
        free_empty_segment(segment);
    }
}

/// Frees a segment whose values are gone, or that never held one: no
/// release runs, so a push that frees the one it made needlessly waits for
/// nothing while pinned.
unsafe fn free_empty_segment(segment: *mut Segment) {
    unsafe {
        let s = Box::from_raw(segment);
        dealloc(s.slots, Layout::from_size_align(s.slot_size * s.capacity, 8).unwrap());
    }
}

impl SharedQueue {
    fn push(&self, value: *const u8) {
        let _pin = pin();
        loop {
            let segment = unsafe { &*self.tail.load(Ordering::Acquire) };
            let position = segment.tail.fetch_add(1, Ordering::AcqRel);
            if position < segment.capacity {
                unsafe { std::ptr::copy_nonoverlapping(value, segment.value(position), self.size) };
                segment.filled(position).store(1, Ordering::Release);
                return;
            }
            // Full: move on to the next segment, adding it if needed.
            let mut next = segment.next.load(Ordering::Acquire);
            if next.is_null() {
                let capacity = (segment.capacity * 2).min(LARGEST_SEGMENT);
                let fresh = Segment::new(capacity, segment.base + segment.capacity, self.size);
                next = match segment.next.compare_exchange(
                    std::ptr::null_mut(),
                    fresh,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => fresh,
                    Err(existing) => {
                        unsafe { free_empty_segment(fresh) };
                        existing
                    }
                };
            }
            let _ = self.tail.compare_exchange(
                segment as *const Segment as *mut Segment,
                next,
                Ordering::AcqRel,
                Ordering::Relaxed,
            );
        }
    }

    /// The head and tail positions of one instant, with their segments.
    fn bounds(&self) -> (*mut Segment, usize, usize) {
        loop {
            let head = self.head.load(Ordering::Acquire);
            let tail = self.tail.load(Ordering::Acquire);
            let (first, last) = unsafe { (&*head, &*tail) };
            let start = first.base + first.head.load(Ordering::Acquire).min(first.capacity);
            let end = last.base + last.reserved();
            if self.head.load(Ordering::Acquire) == head && self.tail.load(Ordering::Acquire) == tail {
                return (head, start, end.max(start));
            }
        }
    }

    /// The segment and slot of a position at or after `segment`'s.
    fn locate(mut segment: *mut Segment, position: usize) -> (&'static Segment, usize) {
        loop {
            let s = unsafe { &*segment };
            if position < s.base + s.capacity {
                return (s, position - s.base);
            }
            segment = s.next.load(Ordering::Acquire);
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_shared_queue_from(
    source: *mut ArrayHeader,
    size: usize,
    retain: Option<Retain>,
    release: Option<Release>,
    visit: Option<Visit>,
    prompt: usize,
) -> *mut SharedQueue {
    let segment = Segment::new(FIRST_SEGMENT, 0, size);
    LIVE_OBJECTS.made();
    let queue = Box::into_raw(Box::new(SharedQueue {
        rc: AtomicUsize::new(1),
        head: Padded(AtomicPtr::new(segment)),
        tail: Padded(AtomicPtr::new(segment)),
        size,
        retain,
        release,
        visit,
        prompt: prompt != 0,
    }));
    if visit.is_some() {
        cycles::remember(queue as *const u8, Kind::SharedQueue);
    }
    unsafe {
        let value = scratch(size);
        for index in 0..(*source).len {
            copy_retained(element(source, size, index), value.as_ptr() as *mut u8, size, retain);
            (*queue).push(value.as_ptr() as *const u8);
        }
        tondo_rt_array_release(source, size, release);
    }
    queue
}

/// `push`: the value moves in.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_shared_queue_push(queue: *mut SharedQueue, value: *const u8) {
    super::tasks::shared_used(queue as usize);
    unsafe { (*queue).push(value) }
}

/// `popFront`: 1 with the value at the head copied to `out`, or 0 when the
/// queue is empty.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_shared_queue_pop(queue: *mut SharedQueue, out: *mut u8) -> u8 {
    super::tasks::shared_used(queue as usize);
    unsafe {
        let q = &*queue;
        let pin = pin();
        loop {
            let pointer = q.head.load(Ordering::Acquire);
            let segment = &*pointer;
            let position = segment.head.load(Ordering::Acquire);
            if position >= segment.capacity {
                let next = segment.next.load(Ordering::Acquire);
                if next.is_null() {
                    return 0;
                }
                if q.head.compare_exchange(pointer, next, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
                    let release = q.release;
                    let pointer = pointer as usize;
                    pin.retire_seldom(Garbage::Work(Box::new(move || free_segment(pointer as *mut Segment, release))));
                }
                continue;
            }
            if position >= segment.tail.load(Ordering::Acquire) {
                return 0;
            }
            segment.wait_filled(position);
            if segment.head.compare_exchange(position, position + 1, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
                copy_retained(segment.value(position), out, q.size, q.retain);
                if q.prompt
                    && let Some(release) = q.release
                {
                    // The slot's reference goes once no reader can copy it,
                    // from a copy, as the segment may be freed before.
                    segment.filled(position).store(2, Ordering::Relaxed);
                    if q.size <= 32 {
                        let mut value = [0u64; 4];
                        std::ptr::copy_nonoverlapping(segment.value(position), value.as_mut_ptr() as *mut u8, q.size);
                        let work = move || release.call(value.as_mut_ptr() as *mut u8);
                        pin.retire_now(true, Garbage::Work(Box::new(work)));
                    } else {
                        let mut value = scratch(q.size);
                        std::ptr::copy_nonoverlapping(segment.value(position), value.as_mut_ptr() as *mut u8, q.size);
                        let work = move || release.call(value.as_mut_ptr() as *mut u8);
                        pin.retire_now(true, Garbage::Work(Box::new(work)));
                    }
                }
                return 1;
            }
        }
    }
}

/// `get(index)`: a copy of the value at that position from the head, or
/// from the tail when negative.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_shared_queue_get(queue: *mut SharedQueue, index: i64, out: *mut u8) -> u8 {
    super::tasks::shared_used(queue as usize);
    unsafe {
        let q = &*queue;
        let _pin = pin();
        let (head, start, end) = q.bounds();
        let Some(offset) = position(index, end - start) else { return 0 };
        let (segment, slot) = SharedQueue::locate(head, start + offset);
        segment.wait_filled(slot);
        copy_retained(segment.value(slot), out, q.size, q.retain);
        1
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_shared_queue_length(queue: *mut SharedQueue) -> i64 {
    super::tasks::shared_used(queue as usize);
    let _pin = pin();
    let (_, start, end) = unsafe { (*queue).bounds() };
    (end - start) as i64
}

/// `snapshot()`: the values from the head to the tail of one instant.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_shared_queue_snapshot(queue: *mut SharedQueue) -> *mut ArrayHeader {
    super::tasks::shared_used(queue as usize);
    unsafe {
        let q = &*queue;
        let _pin = pin();
        let (head, start, end) = q.bounds();
        let array = tondo_rt_array_new(q.size, end - start);
        let mut segment = head;
        for position in start..end {
            let (s, slot) = SharedQueue::locate(segment, position);
            segment = s as *const Segment as *mut Segment;
            s.wait_filled(slot);
            copy_retained(s.value(slot), element(array, q.size, position - start), q.size, q.retain);
        }
        array
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_shared_queue_release(queue: *mut SharedQueue) {
    if queue.is_null() {
        return;
    }
    unsafe {
        if (*queue).rc.fetch_sub(1, Ordering::Release) != 1 {
            return;
        }
        fence(Ordering::Acquire);
        if (*queue).visit.is_some() {
            cycles::forget(queue as *const u8);
        }
        let q = Box::from_raw(queue);
        let mut segment = q.head.load(Ordering::Relaxed);
        while !segment.is_null() {
            let next = (*segment).next.load(Ordering::Relaxed);
            free_segment(segment, q.release);
            segment = next;
        }
        LIVE_OBJECTS.gone_at(queue as usize, std::mem::size_of::<SharedQueue>());
    }
}

/// Visits the values the segments hold for the cycle collector.
pub(crate) unsafe fn visit_queue(visitor: &mut Visitor, queue: *mut u8) {
    unsafe {
        let q = &*(queue as *const SharedQueue);
        let mut segment = q.head.load(Ordering::Acquire);
        while !segment.is_null() {
            let s = &*segment;
            for index in 0..s.capacity {
                if s.filled(index).load(Ordering::Acquire) == 1 {
                    visitor.visit(q.visit, s.value(index));
                }
            }
            segment = s.next.load(Ordering::Acquire);
        }
    }
}

/// Takes the segments out of a garbage queue.
pub(crate) unsafe fn clear_queue(queue: *mut u8) -> Option<Taken> {
    let q = unsafe { &*(queue as *const SharedQueue) };
    let head = q.head.swap(std::ptr::null_mut(), Ordering::AcqRel) as usize;
    q.tail.store(std::ptr::null_mut(), Ordering::Release);
    let release = q.release;
    Some(Box::new(move || unsafe {
        let mut segment = head as *mut Segment;
        while !segment.is_null() {
            let next = (*segment).next.load(Ordering::Relaxed);
            free_segment(segment, release);
            segment = next;
        }
    }))
}

// ---------------------------------------------------------------------------
// Stack
// ---------------------------------------------------------------------------

/// `sync.Stack`: a lock-free (Treiber) stack. Each node records the depth
/// of the stack it tops, which gives the length, and keeps its value until
/// it is freed, so observers may copy values that `pop` took meanwhile.
#[repr(C)]
pub struct SharedStack {
    rc: AtomicUsize,
    top: Padded<AtomicPtr<StackNode>>,
    size: usize,
    retain: Option<Retain>,
    release: Option<Release>,
    visit: Option<Visit>,
    /// Whether a value taken out is let go of at once (`MapGlue::prompt`).
    prompt: bool,
}

#[repr(C)]
struct StackNode {
    next: *mut StackNode,
    depth: usize,
    /// How its value, of `size` bytes, is let go of.
    release: Option<Release>,
    size: usize,
}

const STACK_HEADER: usize = std::mem::size_of::<StackNode>();
// The value after it is aligned as the block is.
const _: () = assert!(STACK_HEADER.is_multiple_of(16));

impl SharedStack {
    fn push(&self, value: *const u8) {
        let _pin = pin();
        unsafe {
            let node = alloc(stack_layout(self.size)) as *mut StackNode;
            std::ptr::copy_nonoverlapping(value, stack_value(node), self.size);
            let mut spins = 0;
            loop {
                let top = self.top.load(Ordering::Acquire);
                let depth = if top.is_null() { 1 } else { (*top).depth + 1 };
                node.write(StackNode { next: top, depth, release: self.release, size: self.size });
                if self.top.compare_exchange_weak(top, node, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
                    return;
                }
                backoff(&mut spins);
            }
        }
    }

    /// The nodes from the top, read at one instant.
    fn nodes(&self) -> Vec<*mut StackNode> {
        let mut nodes = Vec::new();
        let mut node = self.top.load(Ordering::Acquire);
        while !node.is_null() {
            nodes.push(node);
            node = unsafe { (*node).next };
        }
        nodes
    }
}

/// The room of a node whose value takes `size` bytes.
fn stack_layout(size: usize) -> Layout {
    Layout::from_size_align(STACK_HEADER + size, 16).unwrap()
}

unsafe fn stack_value(node: *mut StackNode) -> *mut u8 {
    unsafe { (node as *mut u8).add(STACK_HEADER) }
}

/// Lets go of a node's value and frees it, once nobody can see it. Never
/// inlined, as the garbage of a map and of a queue would pay for its frame.
#[inline(never)]
unsafe fn free_stack_node(node: *mut StackNode) {
    unsafe {
        let StackNode { release, size, .. } = node.read();
        if let Some(release) = release {
            release.call(stack_value(node));
        }
        dealloc(node as *mut u8, stack_layout(size));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_shared_stack_from(
    source: *mut ArrayHeader,
    size: usize,
    retain: Option<Retain>,
    release: Option<Release>,
    visit: Option<Visit>,
    prompt: usize,
) -> *mut SharedStack {
    LIVE_OBJECTS.made();
    let stack = Box::into_raw(Box::new(SharedStack {
        rc: AtomicUsize::new(1),
        top: Padded(AtomicPtr::new(std::ptr::null_mut())),
        size,
        retain,
        release,
        visit,
        prompt: prompt != 0,
    }));
    if visit.is_some() {
        cycles::remember(stack as *const u8, Kind::SharedStack);
    }
    unsafe {
        let value = scratch(size);
        for index in 0..(*source).len {
            copy_retained(element(source, size, index), value.as_ptr() as *mut u8, size, retain);
            (*stack).push(value.as_ptr() as *const u8);
        }
        tondo_rt_array_release(source, size, release);
    }
    stack
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_shared_stack_push(stack: *mut SharedStack, value: *const u8) {
    super::tasks::shared_used(stack as usize);
    unsafe { (*stack).push(value) }
}

/// `pop`: 1 with the top value copied to `out`, or 0 when empty.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_shared_stack_pop(stack: *mut SharedStack, out: *mut u8) -> u8 {
    super::tasks::shared_used(stack as usize);
    unsafe {
        let s = &*stack;
        let pin = pin();
        let mut spins = 0;
        loop {
            let top = s.top.load(Ordering::Acquire);
            if top.is_null() {
                return 0;
            }
            if s.top.compare_exchange_weak(top, (*top).next, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
                copy_retained(stack_value(top), out, s.size, s.retain);
                pin.retire_now(s.prompt, Garbage::StackNode(top));
                return 1;
            }
            backoff(&mut spins);
        }
    }
}

/// `get(index)`: from the base, or from the top when negative.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_shared_stack_get(stack: *mut SharedStack, index: i64, out: *mut u8) -> u8 {
    super::tasks::shared_used(stack as usize);
    unsafe {
        let s = &*stack;
        let _pin = pin();
        let top = s.top.load(Ordering::Acquire);
        let depth = if top.is_null() { 0 } else { (*top).depth };
        let Some(index) = position(index, depth) else { return 0 };
        let mut node = top;
        for _ in 0..depth - 1 - index {
            node = (*node).next;
        }
        copy_retained(stack_value(node), out, s.size, s.retain);
        1
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_shared_stack_length(stack: *mut SharedStack) -> i64 {
    super::tasks::shared_used(stack as usize);
    let _pin = pin();
    let top = unsafe { (*stack).top.load(Ordering::Acquire) };
    if top.is_null() { 0 } else { unsafe { (*top).depth as i64 } }
}

/// `snapshot()`: the values from the base to the top of one instant.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_shared_stack_snapshot(stack: *mut SharedStack) -> *mut ArrayHeader {
    super::tasks::shared_used(stack as usize);
    unsafe {
        let s = &*stack;
        let _pin = pin();
        let nodes = s.nodes();
        let array = tondo_rt_array_new(s.size, nodes.len());
        for (index, &node) in nodes.iter().rev().enumerate() {
            copy_retained(stack_value(node), element(array, s.size, index), s.size, s.retain);
        }
        array
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_shared_stack_release(stack: *mut SharedStack) {
    if stack.is_null() {
        return;
    }
    unsafe {
        if (*stack).rc.fetch_sub(1, Ordering::Release) != 1 {
            return;
        }
        fence(Ordering::Acquire);
        if (*stack).visit.is_some() {
            cycles::forget(stack as *const u8);
        }
        let s = Box::from_raw(stack);
        for node in s.nodes() {
            free_stack_node(node);
        }
        LIVE_OBJECTS.gone_at(stack as usize, std::mem::size_of::<SharedStack>());
    }
}

/// Visits the values for the cycle collector.
pub(crate) unsafe fn visit_stack(visitor: &mut Visitor, stack: *mut u8) {
    let s = unsafe { &*(stack as *const SharedStack) };
    for node in s.nodes() {
        unsafe { visitor.visit(s.visit, stack_value(node)) };
    }
}

/// Takes the nodes out of a garbage stack.
pub(crate) unsafe fn clear_stack(stack: *mut u8) -> Option<Taken> {
    let s = unsafe { &*(stack as *const SharedStack) };
    let nodes: Vec<usize> = s.nodes().into_iter().map(|node| node as usize).collect();
    s.top.store(std::ptr::null_mut(), Ordering::Release);
    Some(Box::new(move || {
        for node in nodes {
            unsafe { free_stack_node(node as *mut StackNode) };
        }
    }))
}

// ---------------------------------------------------------------------------
// Array
// ---------------------------------------------------------------------------

/// `sync.Array`: fixed slots, each guarded by the lock of its stripe, so
/// operations on different slots seldom meet.
#[repr(C)]
pub struct SharedArray {
    rc: AtomicUsize,
    length: usize,
    size: usize,
    retain: Option<Retain>,
    release: Option<Release>,
    stripes: Box<[Padded<AtomicBool>]>,
    values: *mut u8,
    visit: Option<Visit>,
}

impl SharedArray {
    fn slot(&self, index: usize) -> *mut u8 {
        unsafe { self.values.add(index * self.size) }
    }

    fn lock(&self, index: usize) -> &AtomicBool {
        &self.stripes[index % self.stripes.len()]
    }

    fn layout(&self) -> Layout {
        Layout::from_size_align((self.size * self.length).max(1), 8).unwrap()
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_shared_array_from(
    source: *mut ArrayHeader,
    size: usize,
    retain: Option<Retain>,
    release: Option<Release>,
    visit: Option<Visit>,
) -> *mut SharedArray {
    unsafe {
        let length = (*source).len;
        let stripes = (0..stripe_count()).map(|_| Padded(AtomicBool::new(false))).collect();
        let values = alloc(Layout::from_size_align((size * length).max(1), 8).unwrap());
        for index in 0..length {
            copy_retained(element(source, size, index), values.add(index * size), size, retain);
        }
        tondo_rt_array_release(source, size, release);
        LIVE_OBJECTS.made();
        let array = Box::into_raw(Box::new(SharedArray {
            rc: AtomicUsize::new(1),
            length,
            size,
            retain,
            release,
            stripes,
            values,
            visit,
        }));
        if visit.is_some() {
            cycles::remember(array as *const u8, Kind::SharedArray);
        }
        array
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_shared_array_get(array: *mut SharedArray, index: i64, out: *mut u8) -> u8 {
    super::tasks::shared_used(array as usize);
    unsafe {
        let a = &*array;
        let Some(index) = position(index, a.length) else { return 0 };
        acquire(a.lock(index));
        copy_retained(a.slot(index), out, a.size, a.retain);
        release(a.lock(index));
        1
    }
}

/// `set`: the value moves in and the replaced one moves to `old`; 0, with
/// the value released, outside the array.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_shared_array_set(
    array: *mut SharedArray,
    index: i64,
    value: *const u8,
    old: *mut u8,
) -> u8 {
    super::tasks::shared_used(array as usize);
    unsafe {
        let a = &*array;
        let Some(index) = position(index, a.length) else {
            if let Some(release) = a.release {
                release.call(value as *mut u8);
            }
            return 0;
        };
        acquire(a.lock(index));
        std::ptr::copy_nonoverlapping(a.slot(index), old, a.size);
        std::ptr::copy_nonoverlapping(value, a.slot(index), a.size);
        release(a.lock(index));
        1
    }
}

/// `compareExchange`: 0 outside the array; 1 when the slot held `expected`
/// and now holds `desired`, which moves in; 2 otherwise. The value seen is
/// copied to `out`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_shared_array_exchange(
    array: *mut SharedArray,
    index: i64,
    expected: *const u8,
    desired: *const u8,
    out: *mut u8,
    equal: EqualGlue,
) -> u8 {
    super::tasks::shared_used(array as usize);
    unsafe {
        let a = &*array;
        let drop_desired = || {
            if let Some(release) = a.release {
                release.call(desired as *mut u8);
            }
        };
        let Some(index) = position(index, a.length) else {
            drop_desired();
            return 0;
        };
        acquire(a.lock(index));
        let code = if equal(a.slot(index), expected) != 0 {
            std::ptr::copy_nonoverlapping(a.slot(index), out, a.size);
            std::ptr::copy_nonoverlapping(desired, a.slot(index), a.size);
            1
        } else {
            copy_retained(a.slot(index), out, a.size, a.retain);
            2
        };
        release(a.lock(index));
        // Letting go of a value runs its code, which may wait: never while
        // holding the slot's lock, as the map's `compareExchange`.
        if code == 2 {
            drop_desired();
        }
        code
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_shared_array_length(array: *mut SharedArray) -> i64 {
    super::tasks::shared_used(array as usize);
    unsafe { (*array).length as i64 }
}

/// `snapshot()`: the values of one instant, taken with every stripe locked.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_shared_array_snapshot(array: *mut SharedArray) -> *mut ArrayHeader {
    super::tasks::shared_used(array as usize);
    unsafe {
        let a = &*array;
        for lock in a.stripes.iter() {
            acquire(lock);
        }
        let result = tondo_rt_array_new(a.size, a.length);
        for index in 0..a.length {
            copy_retained(a.slot(index), element(result, a.size, index), a.size, a.retain);
        }
        for lock in a.stripes.iter() {
            release(lock);
        }
        result
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_shared_array_release(array: *mut SharedArray) {
    if array.is_null() {
        return;
    }
    unsafe {
        if (*array).rc.fetch_sub(1, Ordering::Release) != 1 {
            return;
        }
        fence(Ordering::Acquire);
        if (*array).visit.is_some() {
            cycles::forget(array as *const u8);
        }
        let a = Box::from_raw(array);
        if let Some(release) = a.release {
            for index in 0..a.length {
                release.call(a.slot(index));
            }
        }
        dealloc(a.values, a.layout());
        LIVE_OBJECTS.gone_at(array as usize, std::mem::size_of::<SharedArray>());
    }
}

/// Visits the values for the cycle collector.
pub(crate) unsafe fn visit_array(visitor: &mut Visitor, array: *mut u8) {
    let a = unsafe { &*(array as *const SharedArray) };
    for index in 0..a.length {
        unsafe { visitor.visit(a.visit, a.slot(index)) };
    }
}

/// Takes the values out of a garbage array.
pub(crate) unsafe fn clear_array(array: *mut u8) -> Option<Taken> {
    let a = unsafe { &mut *(array as *mut SharedArray) };
    let release = a.release.take()?;
    let (size, length) = (a.size, a.length);
    let mut values = vec![0u64; (size * length).div_ceil(8).max(1)];
    unsafe { std::ptr::copy_nonoverlapping(a.values, values.as_mut_ptr() as *mut u8, size * length) };
    Some(Box::new(move || {
        for index in 0..length {
            unsafe { release.call((values.as_mut_ptr() as *mut u8).add(index * size)) };
        }
    }))
}

#[cfg(all(test, any(debug_assertions, feature = "heap-checks")))]
mod tests {
    use super::*;

    /// A thread that pins the epoch, which it gives, until the end is called.
    fn pinned() -> (usize, impl FnOnce()) {
        let (tell, told) = std::sync::mpsc::channel();
        let (end, ended) = std::sync::mpsc::channel::<()>();
        let thread = std::thread::spawn(move || {
            let pin = pin();
            tell.send(pin.participant.state.load(Ordering::Relaxed) >> 1).unwrap();
            let _ = ended.recv();
        });
        (told.recv().unwrap(), move || {
            drop(end);
            thread.join().unwrap();
        })
    }

    /// A push links the next segment of a queue and then moves the tail. A pop
    /// between the two retires the full one, which the tail names still: it
    /// stays for one that pins the next epoch and finds it there.
    #[test]
    fn a_retired_segment_that_the_tail_names_stays_for_its_reader() {
        static GONE: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "C" fn gone(_: *mut u8) {
            GONE.fetch_add(1, Ordering::Relaxed);
        }
        let reach = |epoch: usize| {
            while EPOCH.load(Ordering::Relaxed) < epoch {
                try_advance();
                std::thread::yield_now();
            }
        };
        // More than a batch, so that what may go does.
        let collects = || (0..65).for_each(|_| pin().retire(Garbage::Work(Box::new(|| {}))));
        let full = Segment::new(FIRST_SEGMENT, 0, 8);
        let mut queue = SharedQueue {
            rc: AtomicUsize::new(1),
            head: Padded(AtomicPtr::new(full)),
            tail: Padded(AtomicPtr::new(full)),
            size: 8,
            retain: None,
            release: Some(unsafe { std::mem::transmute::<unsafe extern "C" fn(*mut u8), Release>(gone) }),
            visit: None,
            prompt: false,
        };
        let mut value = 0u64;
        let at = &raw mut value as *mut u8;
        (0..FIRST_SEGMENT).for_each(|_| queue.push(at));

        let (epoch, push_ends) = pinned();
        let next = Segment::new(FIRST_SEGMENT, FIRST_SEGMENT, 8);
        unsafe { (*full).next.store(next, Ordering::Release) };
        while unsafe { tondo_rt_shared_queue_pop(&mut queue, at) } == 1 {}
        assert_eq!(queue.head.0.load(Ordering::Relaxed), next);

        reach(epoch + 1);
        let (epoch, reader_ends) = pinned();
        assert_eq!(queue.tail.0.load(Ordering::Relaxed), full);
        queue.tail.0.store(next, Ordering::Release);
        push_ends();
        reach(epoch + 1);
        collects();
        assert_eq!(GONE.load(Ordering::Relaxed), 0, "the segment went under its reader");

        reader_ends();
        reach(epoch + 3);
        collects();
        assert_eq!(GONE.load(Ordering::Relaxed), FIRST_SEGMENT);
        unsafe { free_empty_segment(next) };
    }

    /// A wait while an operation of a shared value is pinned, or holds one
    /// of their spin locks, is a runtime fault where the runtime checks
    /// itself, and so is the program's code run there, whether it then
    /// waits or not. Each faults, so each runs in a process of its own.
    #[test]
    fn a_wait_or_the_programs_code_inside_a_shared_operation_is_a_runtime_fault() {
        let Some(holding) = std::env::var_os("TONDO_SHARED_WAITS_HOLDING") else {
            for (holding, said) in [
                ("pin", "a task parks while an operation of a shared value holds 1 pins of an epoch and 0 spin locks"),
                ("lock", "a task parks while an operation of a shared value holds 0 pins of an epoch and 1 spin locks"),
                (
                    "code",
                    "the program's code runs while an operation of a shared value holds 0 pins of an epoch and 1 spin \
                     locks",
                ),
            ] {
                let output = std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "shared::tests::a_wait_or_the_programs_code_inside_a_shared_operation_is_a_runtime_fault",
                    ])
                    .args(["--test-threads", "1", "--nocapture"])
                    .env("TONDO_SHARED_WAITS_HOLDING", holding)
                    .env("TONDO_DUMP", "off")
                    .output()
                    .unwrap();
                let stderr = String::from_utf8_lossy(&output.stderr);
                assert!(!output.status.success(), "holding a {holding} went on: {stderr}");
                assert!(stderr.contains(&format!("tondo runtime fault: {said}")), "{stderr}");
            }
            return;
        };
        // A child that faults on purpose leaves no core, nor the note of a
        // crash that Linux makes under a limit of 0.
        unsafe { libc::setrlimit(libc::RLIMIT_CORE, &libc::rlimit { rlim_cur: 0, rlim_max: 0 }) };
        #[cfg(any(target_os = "linux", target_os = "android"))]
        unsafe {
            libc::prctl(libc::PR_SET_DUMPABLE, 0)
        };
        unsafe extern "C" fn nothing(_: *mut u8) {}
        let lock = std::sync::atomic::AtomicBool::new(false);
        let _pin = (holding == "pin").then(super::pin);
        if holding != "pin" {
            super::acquire(&lock);
        }
        if holding == "code" {
            unsafe { crate::compiled::Run::new(nothing).call(std::ptr::null_mut()) };
        } else {
            crate::tasks::Wait::new().block_fully();
        }
        unreachable!("it went on");
    }
}
