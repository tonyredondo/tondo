//! Samples of what the program allocates, always taken, as Go takes them:
//! one allocation for about every 512 KiB, at random intervals so that no
//! size is favoured, kept with the stack that made it for as long as it
//! lives, and added to what that stack allocated in all. A dump shows
//! them: where the live memory was allocated; and a profile of memory
//! (toolchain 7.15) both. What regions make is sampled apart, at the same
//! rate: a sample lives until its region lets go of the chunk it is in.

pub(crate) mod checked;

use std::cell::{Cell, UnsafeCell};
use std::sync::atomic::{AtomicPtr, AtomicU8, AtomicU64, AtomicUsize, Ordering};

/// The mean number of bytes between two samples, which
/// `profile.startMemory(every:)` sets.
static RATE: AtomicU64 = AtomicU64::new(512 * 1024);

/// How many times the rate was set.
static RATES: AtomicU64 = AtomicU64::new(0);

/// The mean number of bytes between two samples.
pub(crate) fn rate() -> u64 {
    RATE.load(Ordering::Relaxed)
}

/// Sets the mean number of bytes between two samples, from each thread's
/// next allocation: the bytes it had left before its next sample, drawn at
/// the rate before, could outlast what it allocates.
pub(crate) fn set_rate(rate: u64) {
    RATE.store(rate, Ordering::Relaxed);
    RATES.fetch_add(1, Ordering::Relaxed);
}

thread_local! {
    /// Bytes this thread allocates before its next sample, 0 before its
    /// first allocation, on the heap and in regions, with the times the
    /// rate was set as it drew them; and the state of its random numbers.
    static UNTIL: Cell<(i64, u64)> = const { Cell::new((0, 0)) };
    static REGION_UNTIL: Cell<(i64, u64)> = const { Cell::new((0, 0)) };
    static SEED: Cell<u64> = const { Cell::new(0) };
}

/// The samples alive, in buckets of four by their address. An allocation
/// that finds its bucket full is not kept, and is counted.
const BUCKETS: usize = 4096;
const WAYS: usize = 4;
const EMPTY: usize = 0;
const BUSY: usize = 1;
const FRAMES: usize = 32;

struct Sample {
    size: UnsafeCell<usize>,
    frames: UnsafeCell<[usize; FRAMES]>,
}

unsafe impl Sync for Sample {}

/// How many samples each bucket holds, which a free reads first.
static OCCUPIED: [AtomicU8; BUCKETS] = [const { AtomicU8::new(0) }; BUCKETS];
static ADDRESSES: [AtomicUsize; BUCKETS * WAYS] = [const { AtomicUsize::new(EMPTY) }; BUCKETS * WAYS];
/// Each sample's size and stack: 4 MiB, made when the program is first
/// watched, which a program nobody watches does without.
static SAMPLES: AtomicPtr<Sample> = AtomicPtr::new(std::ptr::null_mut());
static DROPPED: AtomicU64 = AtomicU64::new(0);

/// What each stack that allocated a sample allocated in all, as the
/// allocations and bytes its samples stand for, `f64` bits; `key` is the
/// stack's hash, `0` for none yet and `1` while it is written. A stack that
/// finds no room is counted, not kept.
const STACKS: usize = 4096;

struct Allocated {
    key: AtomicU64,
    frames: UnsafeCell<[usize; FRAMES]>,
    objects: AtomicU64,
    bytes: AtomicU64,
}

unsafe impl Sync for Allocated {}

static ALLOCATED: AtomicPtr<Allocated> = AtomicPtr::new(std::ptr::null_mut());
static UNSTACKED: AtomicU64 = AtomicU64::new(0);
/// The same, of what regions made.
static REGION_ALLOCATED: AtomicPtr<Allocated> = AtomicPtr::new(std::ptr::null_mut());

/// The samples of regions alive, any of them in any slot: few, and looked
/// for only when a chunk that holds one goes.
const REGION_SAMPLES: usize = 1024;
static REGION_ADDRESSES: [AtomicUsize; REGION_SAMPLES] = [const { AtomicUsize::new(EMPTY) }; REGION_SAMPLES];
static REGION_SAMPLED: AtomicPtr<Sample> = AtomicPtr::new(std::ptr::null_mut());
static REGION_DROPPED: AtomicU64 = AtomicU64::new(0);

/// Makes the samples' tables, before any sample is taken, and finds the
/// code of the program's objects, which a search of their stacks reads.
pub(crate) fn prepare() {
    super::unwinding::find_code();
    // `TONDO_HEAP_RATE`: bytes between two samples, for a closer count.
    let asked = super::config::config().heap_rate.as_deref().and_then(|rate| rate.parse::<u64>().ok());
    if let Some(rate) = asked.filter(|&rate| rate > 0) {
        set_rate(rate);
    }
    if SAMPLES.load(Ordering::Acquire).is_null() {
        SAMPLES.store(super::zeroed(BUCKETS * WAYS), Ordering::Release);
    }
    for table in [&ALLOCATED, &REGION_ALLOCATED] {
        if table.load(Ordering::Acquire).is_null() {
            table.store(super::zeroed(STACKS), Ordering::Release);
        }
    }
    if REGION_SAMPLED.load(Ordering::Acquire).is_null() {
        REGION_SAMPLED.store(super::zeroed(REGION_SAMPLES), Ordering::Release);
    }
}

/// Adds a sample of `size` bytes to what its stack allocated: as the
/// allocations and bytes it stands for, `1 / (1 − e^(−size / RATE))` of
/// them.
fn allocated_by(table: &AtomicPtr<Allocated>, frames: &[usize; FRAMES], size: usize) {
    let table = table.load(Ordering::Acquire);
    if table.is_null() {
        return;
    }
    let table = unsafe { std::slice::from_raw_parts(table, STACKS) };
    let weight = 1.0 / (1.0 - (-(size as f64) / rate() as f64).exp());
    let hash = frames.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &f| (h ^ f as u64).wrapping_mul(0x100_0000_01b3)) | 2;
    let add = |cell: &AtomicU64, amount: f64| {
        let mut old = cell.load(Ordering::Relaxed);
        while let Err(now) = cell.compare_exchange_weak(
            old,
            (f64::from_bits(old) + amount).to_bits(),
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            old = now;
        }
    };
    let start = hash as usize % STACKS;
    for probe in 0..16 {
        let slot = &table[(start + probe) % STACKS];
        let key = slot.key.load(Ordering::Acquire);
        if key == hash
            || key == 0 && slot.key.compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed).is_ok() && {
                unsafe { *slot.frames.get() = *frames };
                slot.key.store(hash, Ordering::Release);
                true
            }
        {
            add(&slot.objects, weight);
            add(&slot.bytes, weight * size as f64);
            return;
        }
    }
    UNSTACKED.fetch_add(1, Ordering::Relaxed);
}

/// What each stack allocated since the samples began, on the heap or, with
/// `regions`, in regions: the allocations and bytes, and the stack,
/// innermost first; and how many stacks found no room.
pub(crate) fn allocations(regions: bool) -> (Vec<(f64, f64, Vec<usize>)>, u64) {
    let table = if regions { &REGION_ALLOCATED } else { &ALLOCATED }.load(Ordering::Acquire);
    if table.is_null() {
        return (Vec::new(), 0);
    }
    let table = unsafe { std::slice::from_raw_parts(table, STACKS) };
    let out = table
        .iter()
        .filter(|slot| slot.key.load(Ordering::Acquire) > 1)
        .map(|slot| {
            let frames = unsafe { *slot.frames.get() };
            let (objects, bytes) = (slot.objects.load(Ordering::Relaxed), slot.bytes.load(Ordering::Relaxed));
            (f64::from_bits(objects), f64::from_bits(bytes), frames.into_iter().take_while(|&f| f != 0).collect())
        })
        .collect();
    (out, UNSTACKED.load(Ordering::Relaxed))
}

fn samples() -> &'static [Sample] {
    let table = SAMPLES.load(Ordering::Acquire);
    match table.is_null() {
        true => &[],
        false => unsafe { std::slice::from_raw_parts(table, BUCKETS * WAYS) },
    }
}

fn bucket(address: usize) -> usize {
    ((address >> 4).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 52) % BUCKETS
}

/// After an allocation of a thread that counts: takes a sample now and
/// then.
#[inline]
pub(crate) fn allocated(address: usize, size: usize) {
    if due(&UNTIL, size) {
        take(address, size);
    }
}

/// After a region made a value of a thread that counts: takes a sample now
/// and then, which the region's chunk keeps; whether it took one.
pub(crate) fn region_allocated(address: usize, size: usize) -> bool {
    due(&REGION_UNTIL, size) && take_in_region(address, size)
}

/// Whether the bytes until the next sample are spent, counting `size`.
#[inline]
fn due(until: &'static std::thread::LocalKey<Cell<(i64, u64)>>, size: usize) -> bool {
    let rates = RATES.load(Ordering::Relaxed);
    until.with(|until| {
        let (mut left, drawn) = until.get();
        if left == 0 || drawn != rates {
            left = interval();
        }
        left -= size as i64;
        until.set((if left > 0 { left } else { interval() }, rates));
        left <= 0
    })
}

/// While it lives, nothing this thread allocates on the heap is sampled: what
/// a profile takes to be made is not the program's. The work it covers stays
/// on the thread.
pub(crate) struct Unsampled((i64, u64));

impl Unsampled {
    pub(crate) fn here() -> Unsampled {
        // No sample is due before so many bytes.
        Unsampled(until_is((i64::MAX, RATES.load(Ordering::Relaxed))))
    }
}

impl Drop for Unsampled {
    fn drop(&mut self) {
        until_is(self.0);
    }
}

/// Sets when this thread's next sample is due, and gives when it was.
#[inline(never)]
fn until_is(until: (i64, u64)) -> (i64, u64) {
    UNTIL.replace(until)
}

/// Before memory goes back: a sample of it is no longer alive.
#[inline]
pub(crate) fn freed(address: usize) {
    let bucket = bucket(address);
    if OCCUPIED[bucket].load(Ordering::Relaxed) != 0 {
        forget(bucket, address);
    }
}

/// Bytes until the next sample: exponential, with `RATE` as the mean.
fn interval() -> i64 {
    SEED.with(|seed| {
        let mut x = seed.get();
        if x == 0 {
            let _outside = super::replay::Outside::enter();
            x = (seed as *const Cell<u64> as u64 ^ super::recorder::now()) | 1;
        }
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        seed.set(x);
        let uniform = ((x >> 11) as f64 + 1.0) / (1u64 << 53) as f64;
        (-uniform.ln() * rate() as f64).max(1.0) as i64
    })
}

/// The stack that allocates, innermost first.
fn stack() -> [usize; FRAMES] {
    let mut frames = [0; FRAMES];
    let bounds = super::tasks::allocating_stack_bounds().unwrap_or((0, 0));
    let fp = super::trace::frame_pointer();
    // Outside a task, as where the host's futures are polled, no compiled
    // code is above to search the stack for.
    let fp = if super::tasks::current().is_null() { fp } else { super::trace::through(fp, bounds) };
    let walk = super::trace::own(fp, bounds);
    for (slot, frame) in frames.iter_mut().zip(walk) {
        *slot = frame;
    }
    frames
}

#[cold]
fn take(address: usize, size: usize) {
    let frames = stack();
    allocated_by(&ALLOCATED, &frames, size);
    let bucket = bucket(address);
    let samples = samples();
    for slot in (bucket * WAYS..(bucket + 1) * WAYS).filter(|&slot| slot < samples.len()) {
        if ADDRESSES[slot].compare_exchange(EMPTY, BUSY, Ordering::Acquire, Ordering::Relaxed).is_ok() {
            unsafe {
                *samples[slot].size.get() = size;
                *samples[slot].frames.get() = frames;
            }
            ADDRESSES[slot].store(address, Ordering::Release);
            OCCUPIED[bucket].fetch_add(1, Ordering::Relaxed);
            return;
        }
    }
    DROPPED.fetch_add(1, Ordering::Relaxed);
}

#[cold]
fn forget(bucket: usize, address: usize) {
    // A read first: a compare-and-swap that fails still takes the line
    // from every other core, and most frees of a bucket's addresses are
    // not its samples.
    for slot in &ADDRESSES[bucket * WAYS..(bucket + 1) * WAYS] {
        if slot.load(Ordering::Relaxed) == address
            && slot.compare_exchange(address, EMPTY, Ordering::AcqRel, Ordering::Relaxed).is_ok()
        {
            OCCUPIED[bucket].fetch_sub(1, Ordering::Relaxed);
            return;
        }
    }
}

#[cold]
fn take_in_region(address: usize, size: usize) -> bool {
    let frames = stack();
    allocated_by(&REGION_ALLOCATED, &frames, size);
    let samples = REGION_SAMPLED.load(Ordering::Acquire);
    if samples.is_null() {
        return false;
    }
    let samples = unsafe { std::slice::from_raw_parts(samples, REGION_SAMPLES) };
    for (slot, sample) in REGION_ADDRESSES.iter().zip(samples) {
        if slot.compare_exchange(EMPTY, BUSY, Ordering::Acquire, Ordering::Relaxed).is_ok() {
            unsafe {
                *sample.size.get() = size;
                *sample.frames.get() = frames;
            }
            slot.store(address, Ordering::Release);
            return true;
        }
    }
    REGION_DROPPED.fetch_add(1, Ordering::Relaxed);
    false
}

/// A chunk of a region at `start`, of `bytes`, goes or is emptied: the
/// samples in it are no longer alive.
#[cold]
pub(crate) fn region_freed(start: usize, bytes: usize) {
    for slot in &REGION_ADDRESSES {
        let address = slot.load(Ordering::Relaxed);
        if address > BUSY && (start..start + bytes).contains(&address) {
            let _ = slot.compare_exchange(address, EMPTY, Ordering::AcqRel, Ordering::Relaxed);
        }
    }
}

/// The samples alive now, on the heap or, with `regions`, in regions:
/// each its size and the stack that allocated it, innermost first; and how
/// many were not kept.
pub(crate) fn alive(regions: bool) -> (Vec<(usize, Vec<usize>)>, u64) {
    if regions {
        let samples = REGION_SAMPLED.load(Ordering::Acquire);
        if samples.is_null() {
            return (Vec::new(), 0);
        }
        let samples = unsafe { std::slice::from_raw_parts(samples, REGION_SAMPLES) };
        return (living(&REGION_ADDRESSES, samples), REGION_DROPPED.load(Ordering::Relaxed));
    }
    (living(&ADDRESSES, samples()), DROPPED.load(Ordering::Relaxed))
}

/// The samples of `addresses` that are alive.
fn living(addresses: &[AtomicUsize], samples: &[Sample]) -> Vec<(usize, Vec<usize>)> {
    let mut out = Vec::new();
    for (slot, sample) in addresses.iter().zip(samples) {
        let before = slot.load(Ordering::Acquire);
        if before == EMPTY || before == BUSY {
            continue;
        }
        let (size, frames) = unsafe { (*sample.size.get(), *sample.frames.get()) };
        std::sync::atomic::fence(Ordering::Acquire);
        if slot.load(Ordering::Relaxed) == before {
            out.push((size, frames.into_iter().take_while(|&f| f != 0).collect()));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Every object, in a debug build
// ---------------------------------------------------------------------------

/// In a debug build that is watched, every live allocation the program's
/// code made, by address: its size and the call of compiled code that
/// made it, whose type the table of traces names. A dump finds who holds
/// each one from them.
static OBJECTS_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
const SHARDS: usize = 16;
/// The objects of a shard, by address: their size and where they were made.
type Shard = std::collections::BTreeMap<usize, (usize, usize)>;
static OBJECTS: [std::sync::Mutex<Shard>; SHARDS] = [const { std::sync::Mutex::new(Shard::new()) }; SHARDS];

thread_local! {
    /// Inside the registry, whose own allocations do not count.
    static TRACKING: Cell<bool> = const { Cell::new(false) };
    /// The debugger's work at a probe, whose allocations are not objects of
    /// the program, and would each cost a walk of the stack.
    static QUIET: Cell<bool> = const { Cell::new(false) };
}

/// While it lives, what this thread allocates is the debugger's.
pub(crate) struct Quiet(bool);

// Neither is inlined, so that each takes the address of `QUIET` on the thread
// its task is on: a dump goes quiet before and after it runs the program's
// code, which may switch the task to another (toolchain 7.19).
impl Quiet {
    #[inline(never)]
    pub(crate) fn enter() -> Quiet {
        Quiet(QUIET.replace(true))
    }
}

impl Drop for Quiet {
    #[inline(never)]
    fn drop(&mut self) {
        QUIET.set(self.0);
    }
}

/// A debug build tracks every object from now on.
pub(crate) fn track_objects() {
    super::unwinding::find_code();
    OBJECTS_ON.store(true, Ordering::Relaxed);
}

/// Whether this is a debug build, which tracks every object.
pub(crate) fn tracks_objects() -> bool {
    OBJECTS_ON.load(Ordering::Relaxed)
}

fn shard(address: usize) -> std::sync::MutexGuard<'static, Shard> {
    OBJECTS[(address >> 4) % SHARDS].lock().unwrap_or_else(|e| e.into_inner())
}

/// The shards of the objects, held across a fork so that the copy has them
/// free (`tasks::fork_copy`, a dump's copy); otherwise the address of the
/// one another thread kept past `waiting`. In an array, as an allocation
/// while a shard is held could want to track itself in it.
pub(crate) fn objects_held(
    waiting: super::tasks::Waiting,
) -> Result<[std::sync::MutexGuard<'static, Shard>; SHARDS], usize> {
    // On some systems, as macOS, a `Mutex` makes its lock the first time it
    // is taken, which allocates: each shard is taken alone first, as an
    // allocation while another is held would track itself in it, and wait
    // for it forever.
    for shard in &OBJECTS {
        drop(shard.try_lock());
    }
    let mut held: [Option<std::sync::MutexGuard<'static, Shard>>; SHARDS] = [const { None }; SHARDS];
    for (slot, shard) in held.iter_mut().zip(&OBJECTS) {
        *slot = Some(super::tasks::held_within(shard, waiting).ok_or(shard as *const _ as usize)?);
    }
    Ok(held.map(|guard| guard.expect("every shard is held")))
}

/// Whether nobody holds a shard of the objects.
#[cfg(test)]
pub(crate) fn objects_free() -> bool {
    OBJECTS.iter().all(|shard| shard.try_lock().is_ok())
}

/// Which shard of the objects the lock at `address` is, if one is.
pub(crate) fn objects_shard_at(address: usize) -> Option<usize> {
    OBJECTS.iter().position(|shard| {
        let start = shard as *const _ as usize;
        (start..start + std::mem::size_of_val(shard)).contains(&address)
    })
}

pub(crate) fn track(address: usize, size: usize) {
    if !OBJECTS_ON.load(Ordering::Relaxed) || QUIET.get() || TRACKING.with(|t| t.replace(true)) {
        return;
    }
    let bounds = super::tasks::stack_bounds().unwrap_or((0, 0));
    let fp = super::trace::through(super::trace::frame_pointer(), bounds);
    let site = super::trace::own(fp, bounds).find(|&a| super::trace::describe(a).is_some_and(|d| d.at.is_some()));
    if let Some(site) = site {
        shard(address).insert(address, (size, site));
    }
    TRACKING.with(|t| t.set(false));
}

pub(crate) fn untrack(address: usize) {
    if !OBJECTS_ON.load(Ordering::Relaxed) || TRACKING.with(|t| t.replace(true)) {
        return;
    }
    shard(address).remove(&address);
    TRACKING.with(|t| t.set(false));
}

/// What a dump knows of every object: its address, size and the call that
/// made it, with the first bytes of a string; which objects each points
/// to; and which ones the tasks' stacks point to. Pointers are found by
/// reading every word, so a number that equals an address counts too.
pub(crate) struct Objects {
    pub list: Vec<(usize, usize, usize, Option<String>)>,
    pub edges: Vec<(usize, usize)>,
    pub roots: Vec<(u64, usize)>,
}

/// Leaves the text of strings out of what a dump says of its objects: a
/// string does not know that it is `@secret`.
pub(crate) fn hide_texts() {
    TEXTS_HIDDEN.store(true, Ordering::Relaxed);
}

static TEXTS_HIDDEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn objects() -> Option<Objects> {
    if !OBJECTS_ON.load(Ordering::Relaxed) {
        return None;
    }
    TRACKING.with(|t| t.set(true));
    let found = read(listed());
    TRACKING.with(|t| t.set(false));
    Some(found)
}

/// Every object by address, with its size and where it was made.
fn listed() -> Vec<(usize, (usize, usize))> {
    let mut all: Vec<(usize, (usize, usize))> = Vec::new();
    for shard in &OBJECTS {
        all.extend(shard.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(&a, &v)| (a, v)));
    }
    all.sort_unstable_by_key(|&(address, _)| address);
    all
}

/// What the objects of `all` hold. A stopped world stops the tasks and not the
/// threads of the host, and one of those frees what a task made for it, as the
/// job of a file it opens: each is read with its shard held, which a free takes
/// before the memory goes back (`untrack`), and one freed since it was listed
/// is said with nothing in it.
fn read(all: Vec<(usize, (usize, usize))>) -> Objects {
    let index = |word: usize| all.binary_search_by_key(&word, |&(a, _)| a).ok();
    let mut edges = Vec::new();
    let mut list = Vec::with_capacity(all.len());
    let shown = !TEXTS_HIDDEN.load(Ordering::Relaxed) && super::diagnostics::values_shown();
    for (from, &(address, (size, site))) in all.iter().enumerate() {
        let is_string = super::trace::describe(site).and_then(|d| d.ty) == Some("String");
        let shard = shard(address);
        if shard.get(&address) != Some(&(size, site)) {
            list.push((address, size, site, None));
            continue;
        }
        for offset in (0..size / 8).map(|w| w * 8) {
            let word = unsafe { *((address + offset) as *const usize) };
            if let Some(to) = index(word).filter(|&to| to != from) {
                edges.push((from, to));
            }
        }
        // A string's header is its count, length and room, then its bytes.
        let text = (is_string && shown).then(|| {
            let header = super::HEADER;
            let length = unsafe { *((address + 8) as *const usize) }.min(size.saturating_sub(header)).min(200);
            let bytes = unsafe { std::slice::from_raw_parts((address + header) as *const u8, length) };
            String::from_utf8_lossy(bytes).into_owned()
        });
        drop(shard);
        list.push((address, size, site, text));
    }
    let mut roots = Vec::new();
    for (task, low, high) in super::tasks::stacks() {
        for slot in (low.next_multiple_of(8)..high.saturating_sub(8)).step_by(8) {
            let word = unsafe { *(slot as *const usize) };
            if let Some(to) = index(word) {
                roots.push((task, to));
            }
        }
    }
    roots.sort_unstable();
    roots.dedup();
    Objects { list, edges, roots }
}

#[cfg(test)]
mod tests {
    /// An object that a thread of the host frees once a dump listed it, and
    /// before the dump reads it, is said with nothing in it: its memory may be
    /// gone. One that is there says what it points to.
    #[test]
    fn an_object_freed_since_it_was_listed_is_not_read() {
        unsafe {
            let page = libc::sysconf(libc::_SC_PAGESIZE) as usize;
            let (prot, flags) = (libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANON);
            let pages = libc::mmap(std::ptr::null_mut(), 2 * page, prot, flags, -1, 0);
            assert_ne!(pages, libc::MAP_FAILED);
            let (gone, stays) = (pages as usize, pages as usize + page);
            (gone as *mut usize).write(stays);
            (stays as *mut usize).write(gone);
            for object in [gone, stays] {
                super::shard(object).insert(object, (56, 0));
            }
            let mut all = super::listed();
            all.retain(|&(address, _)| address == gone || address == stays);
            assert_eq!(all.len(), 2);
            super::shard(gone).remove(&gone);
            assert_eq!(libc::mprotect(pages, page, libc::PROT_NONE), 0);
            let read = super::read(all);
            super::shard(stays).remove(&stays);
            assert_eq!(read.list, [(gone, 56, 0, None), (stays, 56, 0, None)]);
            assert_eq!(read.edges, [(1, 0)]);
            libc::munmap(pages, 2 * page);
        }
    }

    /// A shard of the objects is found, and named, by the address of its
    /// lock, as a copy that waits for it tells.
    #[test]
    fn a_shard_of_the_objects_is_named_by_its_lock() {
        // Its first place and its last: a lock's word may lie anywhere in it.
        let start = &super::OBJECTS[5] as *const _ as usize;
        for at in [start, start + std::mem::size_of_val(&super::OBJECTS[5]) - 1] {
            assert_eq!(super::objects_shard_at(at), Some(5), "{at:#x}");
            assert_eq!(
                crate::tasks::lock_named(at).as_deref(),
                Some("shard 5 of the objects a debug build follows (OBJECTS)"),
                "{at:#x}"
            );
        }
        assert_eq!(super::objects_shard_at(0x10), None);
    }

    /// A rate set while a thread waits for its next sample, as
    /// `profile.startMemory(every:)` sets it in a program the tools watch
    /// from its start, holds from that thread's next allocation.
    #[test]
    fn a_rate_set_holds_from_the_next_allocation() {
        std::thread::spawn(|| {
            let before = super::rate();
            super::set_rate(1 << 50);
            let first = super::due(&super::UNTIL, 1);
            super::set_rate(1);
            let then = super::due(&super::UNTIL, 64);
            super::set_rate(before);
            assert!(!first);
            assert!(then, "the bytes drawn at the rate before still had to be spent");
        })
        .join()
        .unwrap();
    }
}
