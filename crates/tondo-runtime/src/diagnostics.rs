//! Diagnostics of a running program (toolchain 7.5): the runtime's counters
//! and the program's own (`std.diagnostics`), which `tondo ps` and `tondo
//! counters` read through a Unix socket in a directory only the user can
//! enter, `$TMPDIR/tondo-<uid>/<pid>`. A thread of its own serves it, so a
//! program whose workers are all busy or stuck still answers.

use super::Str;
use super::config::config;
use std::cell::Cell;
use std::fmt::Write as _;
use std::io::{Read, Write as _};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicPtr, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// The environment carries only the number of an inherited descriptor. The
/// capability itself never appears in the target's environment or arguments.
pub(crate) const CAPABILITY_FD_ENV: &str = "TONDO_DIAGNOSTICS_FD";

struct Capabilities {
    control: String,
    observe: String,
}

#[derive(Default)]
struct SuppliedCapabilities {
    control: Option<String>,
    observe: Option<String>,
}

/// Independent 256-bit capabilities for controlling a program and for its
/// read-only telemetry. Missing or malformed input becomes unguessable rather
/// than making either side of the socket unauthenticated.
fn capabilities() -> &'static Capabilities {
    static CAPABILITIES: OnceLock<Capabilities> = OnceLock::new();
    CAPABILITIES.get_or_init(|| {
        let supplied = config()
            .diagnostics_fd
            .as_deref()
            .and_then(capabilities_from)
            .unwrap_or_default();
        let control = supplied.control.unwrap_or_else(new_capability);
        let mut observe = supplied.observe.unwrap_or_else(new_capability);
        while observe == control {
            observe = new_capability();
        }
        Capabilities { control, observe }
    })
}

fn capabilities_from(number: &str) -> Option<SuppliedCapabilities> {
    let fd = number.parse::<libc::c_int>().ok().filter(|fd| *fd > 2)?;
    // Two named capabilities, their newlines, and one byte that rejects a
    // descriptor with anything more.
    let mut bytes = [0u8; 147];
    let first = unsafe { libc::pread(fd, bytes.as_mut_ptr().cast(), bytes.len(), 0) };
    let count = if first >= 0 {
        first as usize
    } else {
        let mut count = 0;
        while count < bytes.len() {
            let mut polled = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            if unsafe { libc::poll(&mut polled, 1, 0) } <= 0 || polled.revents == 0 {
                break;
            }
            let read = unsafe { libc::read(fd, bytes[count..].as_mut_ptr().cast(), bytes.len() - count) };
            if read == 0 {
                break;
            }
            if read < 0 {
                unsafe { libc::close(fd) };
                return None;
            }
            count += read as usize;
        }
        count
    };
    unsafe { libc::close(fd) };
    if count == bytes.len() {
        return None;
    }
    supplied_capabilities(std::str::from_utf8(&bytes[..count]).ok()?)
}

fn supplied_capabilities(text: &str) -> Option<SuppliedCapabilities> {
    let mut capabilities = SuppliedCapabilities::default();
    for line in text.lines() {
        let (kind, value) = line.split_once(' ')?;
        if !valid_capability(value) {
            return None;
        }
        let capability = match kind {
            "control" => &mut capabilities.control,
            "observe" => &mut capabilities.observe,
            _ => return None,
        };
        if capability.replace(value.to_string()).is_some() {
            return None;
        }
    }
    if capabilities.control.is_some() && capabilities.control == capabilities.observe {
        return None;
    }
    (capabilities.control.is_some() || capabilities.observe.is_some()).then_some(capabilities)
}

fn valid_capability(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn new_capability() -> String {
    use ring::rand::SecureRandom;
    let mut random = [0u8; 32];
    ring::rand::SystemRandom::new().fill(&mut random).expect("the system's entropy");
    random.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Authority {
    None,
    Observe,
    Control,
}

/// The authority named by a client's first line, when its capability is the
/// one supplied to this program.
pub(super) fn authority(line: &str) -> Option<Authority> {
    use ring::constant_time::verify_slices_are_equal;
    let (kind, given) = line.strip_prefix("authenticate ")?.split_once(' ')?;
    let (authority, expected) = match kind {
        "observe" => (Authority::Observe, capabilities().observe.as_str()),
        "control" => (Authority::Control, capabilities().control.as_str()),
        _ => return None,
    };
    verify_slices_are_equal(given.as_bytes(), expected.as_bytes()).ok().map(|()| authority)
}

/// Gives a followed child the session capability over a descriptor inherited
/// only across its `exec`. The returned end keeps that descriptor open until
/// the command has spawned.
pub(crate) fn authenticates(command: &mut std::process::Command) -> std::io::Result<std::os::unix::net::UnixStream> {
    use std::os::unix::process::CommandExt;
    let (mut writer, reader) = std::os::unix::net::UnixStream::pair()?;
    let capabilities = capabilities();
    writeln!(writer, "control {}", capabilities.control)?;
    writeln!(writer, "observe {}", capabilities.observe)?;
    drop(writer);
    let fd = reader.as_raw_fd();
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // Clear close-on-exec only in this child, so another thread cannot leak
    // the capability into a process it happens to spawn at the same time.
    unsafe {
        command.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command.env(CAPABILITY_FD_ENV, fd.to_string());
    Ok(reader)
}

mod dumps;
mod serving;
mod sockets;
mod tracing;
pub(crate) use dumps::*;
pub(crate) use serving::*;
use sockets::Socket;
pub(crate) use sockets::Tool;
use tracing::*;
pub(crate) use tracing::{program_base, untraced};

/// What allocations and the counts of objects do beyond their work, a bit
/// each in one word that their fast path reads once: keep to a budget of
/// memory (a `meta` program), count for the tools (a program that starts
/// with `TONDO_DIAGNOSTICS=1`, is traced, or leaves a dump at a crash),
/// count objects exactly (the leak check), count the allocations of a
/// benchmark, give each block pages of its own (the heap's check), or tell
/// apart the objects that have the same address one after another (the orders
/// of a test), or find no memory where a recorded run found none (its replay). A program nobody watches pays for nothing but that load.
static HOOKS: AtomicU8 = AtomicU8::new(if cfg!(tondo_staticlib) { 0 } else { EXACT });
#[cfg_attr(not(tondo_staticlib), allow(dead_code))]
pub(crate) const BUDGET: u8 = 1;
pub(crate) const WATCHED: u8 = 2;
const EXACT: u8 = 4;
/// Counts allocations for a benchmark (`testing.bench`).
pub(crate) const MEASURED: u8 = 8;
/// Counts each task's allocations, for `testing.allocations`.
pub(crate) const COUNTED: u8 = 16;
/// Gives each block pages of its own, unreadable once it is freed
/// (`TONDO_HEAP_CHECK`, `heap::checked`).
pub(crate) const CHECKED: u8 = 32;
/// Says which addresses were given back, for a run of `--schedules all`
/// (`tasks::address_gone`).
pub(crate) const ORDERED: u8 = 64;
/// Counts the allocations of a recorded run since each probe, and asks a
/// recording whether its run found no memory here (`replay::short_here`).
pub(crate) const SHORT: u8 = 128;

#[inline(always)]
pub(crate) fn hooks() -> u8 {
    HOOKS.load(Ordering::Relaxed)
}

/// Turns a hook on, before the program starts.
pub(crate) fn hook(bit: u8) {
    HOOKS.fetch_or(bit, Ordering::Relaxed);
}

/// Turns a hook off.
pub(crate) fn unhook(bit: u8) {
    HOOKS.fetch_and(!bit, Ordering::Relaxed);
}

/// Why each hook that is not a benchmark's own was turned on, and where
/// when a place of the program did, in the order they were: what they do
/// costs every allocation, so that `tondo test --bench` says them beside
/// its numbers.
static WHY: Mutex<Vec<(u8, String, String)>> = Mutex::new(Vec::new());

/// Turns a hook on for something other than a benchmark, saying why, and
/// where, or "" when no place of the program did.
pub(crate) fn hook_for(bit: u8, why: &str, at: &str) {
    hook(bit);
    let mut said = WHY.lock().unwrap_or_else(|e| e.into_inner());
    if !said.iter().any(|(b, w, a)| *b == bit && w == why && a == at) {
        said.push((bit, why.to_string(), at.to_string()));
    }
}

/// The hooks on besides a benchmark's own, by name, each with why and
/// where: one that nothing said is still named.
pub(crate) fn hooked_besides_bench() -> Vec<(&'static str, String, String)> {
    let on = hooks() & !(MEASURED | COUNTED);
    let said = WHY.lock().unwrap_or_else(|e| e.into_inner());
    let mut hooked: Vec<_> = said
        .iter()
        .filter(|(bit, ..)| on & bit != 0)
        .map(|(bit, why, at)| (hook_name(*bit), why.clone(), at.clone()))
        .collect();
    for bit in [BUDGET, WATCHED, EXACT].into_iter().filter(|&bit| on & bit != 0) {
        if !said.iter().any(|(b, ..)| *b == bit) {
            hooked.push((hook_name(bit), "the runtime turned it on without saying why".to_string(), String::new()));
        }
    }
    hooked
}

/// A hook as `tondo test --bench` names it.
fn hook_name(bit: u8) -> &'static str {
    match bit {
        BUDGET => "budget",
        WATCHED => "tools",
        _ => "leaks",
    }
}

#[inline]
pub(crate) fn enabled() -> bool {
    hooks() & WATCHED != 0
}

/// Where the program comes from, as the compiler wrote it.
static ROOTS: AtomicPtr<super::Str> = AtomicPtr::new(std::ptr::null_mut());

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_source_roots(text: *mut super::Str) {
    ROOTS.store(text, Ordering::Relaxed);
}

/// Where the program comes from, for the tools.
pub(crate) fn roots() -> String {
    match ROOTS.load(Ordering::Relaxed) {
        text if text.is_null() => String::new(),
        text => String::from_utf8_lossy(unsafe { super::str_bytes(&text) }).into_owned(),
    }
}

/// A request the program serves, as a dump shows it: its method, path,
/// when it came, and the task that answers it, when one does.
struct Flight {
    id: u64,
    method: String,
    path: String,
    since: Instant,
    task: u64,
    steps: Vec<Step>,
}

/// What a task of a request did, so many milliseconds after it came, and
/// from where.
struct Step {
    ms: u128,
    task: u64,
    did: Did,
    at: At,
}

/// How many callers of a step its timeline keeps, to find the program's code.
pub(crate) const FLIGHT_FRAMES: usize = 16;

/// Where a step was, innermost first, kept with no allocation of its own:
/// the timeline keeps each wait that lasts a millisecond or more, a busy
/// machine makes more of a request's waits last that long, and when each
/// such step allocated, a request allocated more the busier the machine.
pub(crate) enum At {
    /// The place of a spawn, which the program keeps (`trace::spawned`).
    Spawn(&'static [usize]),
    /// The first `FLIGHT_FRAMES` addresses of a stack, and how many it had.
    Here([usize; FLIGHT_FRAMES], usize),
}

impl At {
    pub(crate) const NOWHERE: At = At::Spawn(&[]);

    pub(crate) fn here(stack: impl Iterator<Item = usize>) -> At {
        let mut addresses = [0; FLIGHT_FRAMES];
        let mut count = 0;
        for (slot, address) in addresses.iter_mut().zip(stack) {
            *slot = address;
            count += 1;
        }
        At::Here(addresses, count)
    }

    fn addresses(&self) -> &[usize] {
        match self {
            At::Spawn(addresses) => addresses,
            At::Here(addresses, count) => &addresses[..*count],
        }
    }
}

/// What a request's timeline shows.
pub(crate) enum Did {
    /// It takes the request.
    Took,
    Spawned(u64),
    /// It waited so many milliseconds, for what is said.
    Waited(&'static str, u128),
    Ended,
    Panicked(String),
}

/// How many steps a request keeps, and how many answered requests stay.
const STEPS: usize = 64;
const SERVED: usize = 32;

/// The requests answered last, the oldest first, and how long each took.
static ANSWERED: Mutex<std::collections::VecDeque<(Flight, u128)>> = Mutex::new(std::collections::VecDeque::new());

/// A request in flight in words, by its number in a task. A thread that
/// stopped may hold the list, and then it does not say.
pub(crate) fn flight_text(flight: u64) -> Option<String> {
    let flights = FLIGHTS.try_lock().ok()?;
    flights.iter().find(|found| found.id + 1 == flight).map(Flight::text)
}

/// Adds to the timeline of a request in flight, by its number in a task.
pub(crate) fn step(flight: u64, task: u64, did: Did, at: At) {
    let mut flights = FLIGHTS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(flight) = flights.iter_mut().find(|found| found.id + 1 == flight)
        && flight.steps.len() < STEPS
    {
        flight.steps.push(Step { ms: flight.took(), task, did, at });
    }
}

impl Flight {
    /// How long it has taken, in milliseconds.
    fn took(&self) -> u128 {
        super::replay::clock().duration_since(self.since).as_millis()
    }

    fn text(&self) -> String {
        format!("{} {}", self.method, self.path)
    }
}

/// The requests in flight, in a program that dumps or is watched.
static FLIGHTS: Mutex<Vec<Flight>> = Mutex::new(Vec::new());

/// A request in `FLIGHTS`, until it ends.
pub(crate) struct Flown(u64);

impl Flown {
    /// In a program that shows them, a request that came.
    pub(crate) fn new(method: &str, path: &str) -> Option<Flown> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        enabled().then(|| {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let (method, path) = (method.to_string(), path.to_string());
            let flight = Flight { id, method, path, since: super::replay::clock(), task: 0, steps: Vec::new() };
            FLIGHTS.lock().unwrap_or_else(|e| e.into_inner()).push(flight);
            Flown(id)
        })
    }

    /// The task that takes it, which the events show it came to: hyper
    /// reads it where the workers poll a connection, at no task.
    pub(crate) fn taken(&self) {
        if !super::events::on() {
            return;
        }
        let flights = FLIGHTS.lock().unwrap_or_else(|e| e.into_inner());
        let text = flights.iter().find(|flight| flight.id == self.0).map(Flight::text);
        drop(flights);
        if let Some(text) = text {
            super::events::add(super::events::What::Request(text));
        }
    }

    /// `task` answers it.
    pub(crate) fn answered_by(&self, task: u64) {
        let mut flights = FLIGHTS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(flight) = flights.iter_mut().find(|flight| flight.id == self.0) {
            flight.task = task;
        }
        drop(flights);
        super::tasks::join_flight(self.0 + 1);
        step(self.0 + 1, task, Did::Took, At::NOWHERE);
    }
}

impl Drop for Flown {
    fn drop(&mut self) {
        let mut flights = FLIGHTS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(index) = flights.iter().position(|flight| flight.id == self.0) {
            let flight = flights.swap_remove(index);
            drop(flights);
            let took = flight.took();
            if super::events::on() {
                super::events::add(super::events::What::Answered(flight.text(), took as u64));
            }
            let mut answered = ANSWERED.lock().unwrap_or_else(|e| e.into_inner());
            if answered.len() == SERVED {
                answered.pop_front();
            }
            answered.push_back((flight, took));
        }
    }
}

/// The requests in flight: the number of each, what it is and how long it
/// has taken.
fn flights_now() -> Vec<(u64, String, std::time::Duration)> {
    let flights = FLIGHTS.lock().unwrap_or_else(|e| e.into_inner());
    flights.iter().map(|flight| (flight.id, flight.text(), flight.since.elapsed())).collect()
}

/// A request as JSON, with its timeline.
fn flight_json(flight: &Flight, ms: u128, frames: &mut Frames) -> String {
    let steps: Vec<String> = flight
        .steps
        .iter()
        .map(|step| {
            let detail = match &step.did {
                Did::Took => "\"what\":\"took\"".to_string(),
                Did::Spawned(other) => format!("\"what\":\"spawned\",\"other\":{other}"),
                Did::Waited(on, took) => format!("\"what\":\"waited\",\"on\":{},\"took_ms\":{took}", quoted(on)),
                Did::Ended => "\"what\":\"ended\"".to_string(),
                Did::Panicked(text) => format!("\"what\":\"panicked\",\"text\":{}", quoted(text)),
            };
            format!(
                "{{\"ms\":{},\"task\":{},{detail},\"at\":{}}}",
                step.ms,
                step.task,
                frames.list(step.at.addresses())
            )
        })
        .collect();
    format!(
        "{{\"id\":{},\"method\":{},\"path\":{},\"ms\":{ms},\"task\":{},\"steps\":[{}]}}",
        flight.id,
        quoted(&flight.method),
        quoted(&flight.path),
        flight.task,
        steps.join(",")
    )
}

/// The requests in flight and those answered last as JSON: a thread that
/// stopped may hold a list, and then a dump goes without it.
fn flights_json(frames: &mut Frames) -> String {
    let Ok(flights) = FLIGHTS.try_lock() else { return String::new() };
    let Ok(answered) = ANSWERED.try_lock() else { return String::new() };
    let now: Vec<String> = flights.iter().map(|f| flight_json(f, f.took(), frames)).collect();
    let served: Vec<String> = answered.iter().map(|(f, took)| flight_json(f, *took, frames)).collect();
    format!(",\"requests\":[{}],\"served\":[{}]", now.join(","), served.join(","))
}

/// A count of the runtime: a total that only grows, or a level.
pub(crate) struct Count(AtomicI64);

impl Count {
    pub(crate) const fn new() -> Count {
        Count(AtomicI64::new(0))
    }

    pub(crate) fn add(&self, amount: i64) {
        if enabled() {
            self.0.fetch_add(amount, Ordering::Relaxed);
        }
    }

    pub(crate) fn max(&self, value: i64) {
        if enabled() {
            self.0.fetch_max(value, Ordering::Relaxed);
        }
    }

    fn get(&self) -> i64 {
        self.0.load(Ordering::Relaxed)
    }
}

/// Counts itself in a level while it lives.
pub(crate) struct Open(&'static Count);

impl Open {
    pub(crate) fn new(count: &'static Count) -> Open {
        count.add(1);
        Open(count)
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        self.0.add(-1);
    }
}

pub(crate) static TASKS_SPAWNED: Count = Count::new();
/// Times a checkpoint gave its worker away to a task that waited for one.
pub(crate) static TASKS_YIELDS: Count = Count::new();
pub(crate) static WORKERS_REPLACED: Count = Count::new();
/// Workers started beside one held by a task while tasks waited.
pub(crate) static WORKERS_ADDED: Count = Count::new();
pub(crate) static COLLECTIONS: Count = Count::new();
pub(crate) static COLLECTED: Count = Count::new();
/// Microseconds the workers stood still for the collector, in all and at
/// most at once.
pub(crate) static COLLECTOR_PAUSED: Count = Count::new();
pub(crate) static COLLECTOR_LONGEST: Count = Count::new();
pub(crate) static NET_CONNECTIONS: Count = Count::new();
pub(crate) static NET_READ: Count = Count::new();
pub(crate) static NET_WRITTEN: Count = Count::new();
pub(crate) static HTTP_CLIENT_REQUESTS: Count = Count::new();
pub(crate) static HTTP_SERVER_REQUESTS: Count = Count::new();
pub(crate) static HTTP_SERVER_ACTIVE: Count = Count::new();
pub(crate) static GRPC_CLIENT_CALLS: Count = Count::new();
pub(crate) static GRPC_CLIENT_ACTIVE: Count = Count::new();
pub(crate) static GRPC_CLIENT_FAILED: Count = Count::new();
pub(crate) static GRPC_SERVER_CALLS: Count = Count::new();
pub(crate) static GRPC_SERVER_ACTIVE: Count = Count::new();
pub(crate) static GRPC_SERVER_FAILED: Count = Count::new();
pub(crate) static PROCESSES_STARTED: Count = Count::new();

// ---------------------------------------------------------------------------
// Memory and objects
// ---------------------------------------------------------------------------

/// What one thread allocated, freed and made of objects. Only its thread
/// adds to it, with no atomic operation, which on many cores would make a
/// program that allocates much slower; the tools read the sum of every
/// block. A block outlives its thread, and the next thread to start takes
/// over a runtime thread's.
#[repr(align(128))]
pub(crate) struct Block {
    allocated: AtomicU64,
    freed: AtomicU64,
    allocations: AtomicU64,
    objects: AtomicI64,
    /// The values regions made while the tools count.
    region_allocations: AtomicU64,
    /// The block made before this one.
    next: *const Block,
    /// The next spare block, while this one is.
    spare: AtomicPtr<Block>,
}

/// The last block made, from which every block can be reached.
static BLOCKS: AtomicPtr<Block> = AtomicPtr::new(std::ptr::null_mut());
/// Blocks whose threads ended, for the next ones, behind a lock that
/// allocates nothing: a thread takes one while it allocates, and a
/// `Mutex` may allocate when it is first locked, as on macOS.
static SPARE: AtomicPtr<Block> = AtomicPtr::new(std::ptr::null_mut());
static SPARE_LOCK: AtomicBool = AtomicBool::new(false);

fn with_spare<R>(f: impl FnOnce(&AtomicPtr<Block>) -> R) -> R {
    while SPARE_LOCK.swap(true, Ordering::Acquire) {
        std::hint::spin_loop();
    }
    let result = f(&SPARE);
    SPARE_LOCK.store(false, Ordering::Release);
    result
}
/// The block of a thread whose memory does not count: one that serves the
/// tools, so that looking at a program does not change what it shows.
const UNCOUNTED: *const Block = std::ptr::dangling::<Block>();

thread_local! {
    static BLOCK: Cell<*const Block> = const { Cell::new(std::ptr::null()) };
}

/// Whether the thread of `block` serves the tools, or the profile that
/// samples the program, rather than running the program (`serve_here`).
pub(crate) fn serves(block: &Cell<*const Block>) -> bool {
    block.get() == UNCOUNTED
}

/// Where this thread's block is, for `tasks::Here`.
pub(crate) fn block_here() -> *const Cell<*const Block> {
    BLOCK.with(std::ptr::from_ref)
}

fn block() -> Option<&'static Block> {
    let block = BLOCK.with(|cell| {
        if cell.get().is_null() {
            cell.set(new_block());
        }
        cell.get()
    });
    (block != UNCOUNTED).then(|| unsafe { &*block })
}

/// Gives this thread its block now, if the program is watched: before a
/// copy of the process is made, whose first allocation would otherwise make
/// it there and take the spare blocks' lock, or the system's allocator's,
/// which another thread may hold as the copy is made.
pub(crate) fn hold_block() {
    if enabled() {
        let _ = block();
    }
}

/// A spare block, or one from the system's allocator, which counts
/// nothing.
#[cold]
fn new_block() -> *const Block {
    let spare = with_spare(|head| {
        let block = head.load(Ordering::Relaxed);
        if let Some(taken) = unsafe { block.as_ref() } {
            head.store(taken.spare.load(Ordering::Relaxed), Ordering::Relaxed);
        }
        block
    });
    if !spare.is_null() {
        return spare;
    }
    let layout = std::alloc::Layout::new::<Block>();
    let block = unsafe { std::alloc::GlobalAlloc::alloc(&std::alloc::System, layout) } as *mut Block;
    if block.is_null() {
        return UNCOUNTED;
    }
    let mut head = BLOCKS.load(Ordering::Acquire);
    loop {
        let zero = || AtomicU64::new(0);
        let new = Block {
            allocated: zero(),
            freed: zero(),
            allocations: zero(),
            objects: AtomicI64::new(0),
            region_allocations: zero(),
            next: head,
            spare: AtomicPtr::new(std::ptr::null_mut()),
        };
        unsafe { block.write(new) };
        match BLOCKS.compare_exchange_weak(head, block, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return block,
            Err(now) => head = now,
        }
    }
}

/// The sum of a field over every block.
fn total(field: impl Fn(&Block) -> i64) -> i64 {
    let mut sum = 0;
    let mut block = BLOCKS.load(Ordering::Acquire) as *const Block;
    while let Some(next) = unsafe { block.as_ref() } {
        sum += field(next);
        block = next.next;
    }
    sum
}

fn bump(counter: &AtomicU64, by: u64) {
    counter.store(counter.load(Ordering::Relaxed).wrapping_add(by), Ordering::Relaxed);
}

/// Gives this thread's block to the next thread, as a runtime thread does
/// when it ends; what the thread does after that does not count, as for
/// the threads that serve the tools.
pub(crate) fn retire_here() {
    let block = BLOCK.with(|cell| cell.replace(UNCOUNTED));
    if let Some(retired) = unsafe { block.as_ref() }.filter(|_| block != UNCOUNTED) {
        with_spare(|head| {
            retired.spare.store(head.load(Ordering::Relaxed), Ordering::Relaxed);
            head.store(block as *mut Block, Ordering::Relaxed);
        });
    }
}

/// From now on this thread serves the tools (`retire_here`), which in a
/// library the profiler's handler reads by what is kept for it.
pub(crate) fn serve_here() {
    retire_here();
    if crate::library() {
        crate::tasks::kept();
    }
}

/// After an allocation of a program that is watched: `size` bytes asked
/// for, in a block that holds `held`, which may be more and is what
/// `freed` counts.
#[cold]
#[cfg_attr(not(tondo_staticlib), allow(dead_code))]
pub(crate) fn allocated(address: *mut u8, size: usize, held: usize) {
    if let Some(block) = block() {
        bump(&block.allocated, held as u64);
        bump(&block.allocations, 1);
        super::heap::allocated(address as usize, size);
        super::heap::track(address as usize, size);
    }
}

/// After a region made a value of `size` bytes at `address` while the
/// program is watched: whether a sample of it was taken.
#[cold]
pub(crate) fn region_allocated(address: usize, size: usize) -> bool {
    if let Some(block) = block() {
        bump(&block.region_allocations, 1);
    }
    super::heap::region_allocated(address, size)
}

/// Before a program that is watched frees a block that holds `held` bytes.
#[cold]
#[cfg_attr(not(tondo_staticlib), allow(dead_code))]
pub(crate) fn freed(address: *mut u8, held: usize) {
    super::heap::freed(address as usize);
    super::heap::untrack(address as usize);
    if let Some(block) = block() {
        bump(&block.freed, held as u64);
    }
}

/// Objects counted in one place: with `TONDO_RT_CHECK_LEAKS`, so that the
/// count at exit is exact, and in the runtime's own tests.
static OBJECTS: AtomicI64 = AtomicI64::new(0);

/// The heap objects of the program, strings and boxes, that are alive.
pub(crate) struct Objects;

impl Objects {
    #[inline(always)]
    pub(crate) fn made(&self) {
        if hooks() & (EXACT | WATCHED) != 0 {
            self.count(1);
        }
    }

    #[inline(always)]
    pub(crate) fn gone(&self) {
        if hooks() & (EXACT | WATCHED) != 0 {
            self.count(-1);
        }
    }

    /// The same for an object that `tasks::touch` names, whose memory, `size`
    /// bytes at `address`, another may have next: before it is freed, as
    /// another thread may get it at once.
    #[inline(always)]
    pub(crate) fn gone_at(&self, address: usize, size: usize) {
        if hooks() & (EXACT | WATCHED | ORDERED) != 0 {
            self.told_gone_at(address, size);
        }
    }

    #[cold]
    #[inline(never)]
    fn told_gone_at(&self, address: usize, size: usize) {
        if hooks() & ORDERED != 0 {
            super::tasks::address_gone(address, size);
        }
        self.gone();
    }

    #[cold]
    fn count(&self, by: i64) {
        if hooks() & EXACT != 0 {
            OBJECTS.fetch_add(by, Ordering::Relaxed);
        } else if let Some(block) = block() {
            block.objects.store(block.objects.load(Ordering::Relaxed) + by, Ordering::Relaxed);
        }
    }

    pub(crate) fn live(&self) -> usize {
        (OBJECTS.load(Ordering::Relaxed) + total(|b| b.objects.load(Ordering::Relaxed))).max(0) as usize
    }
}

// ---------------------------------------------------------------------------
// The program's counters
// ---------------------------------------------------------------------------

/// A counter or gauge of `std.diagnostics`, which lives as long as the
/// program.
struct Metric {
    name: String,
    gauge: bool,
    value: AtomicI64,
}

static METRICS: Mutex<Vec<&'static Metric>> = Mutex::new(Vec::new());

/// The counter (`kind` 0) or gauge (1) named `name`, the same one each
/// time; 0 when the name is the other kind's.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_metric(name: *const Str, kind: i64) -> i64 {
    let name = String::from_utf8_lossy(unsafe { super::str_bytes(&name) }).into_owned();
    let gauge = kind == 1;
    let mut metrics = METRICS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(metric) = metrics.iter().find(|m| m.name == name) {
        return if metric.gauge == gauge { *metric as *const Metric as i64 } else { 0 };
    }
    let metric: &'static Metric = Box::leak(Box::new(Metric { name, gauge, value: AtomicI64::new(0) }));
    metrics.push(metric);
    metric as *const Metric as i64
}

fn metric(id: i64) -> &'static Metric {
    unsafe { &*(id as *const Metric) }
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_metric_add(id: i64, amount: i64) {
    metric(id).value.fetch_add(amount, Ordering::Relaxed);
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_metric_set(id: i64, value: i64) {
    metric(id).value.store(value, Ordering::Relaxed);
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_metric_value(id: i64) -> i64 {
    metric(id).value.load(Ordering::Relaxed)
}

/// `diagnostics.metrics()`: each counter `tondo counters` shows, as
/// `name\tunit\tgauge\tvalue`, `gauge` 1 for a level. They are the process's,
/// with the runtime's own memory, threads and descriptors, which a replay has
/// others of: it gives those the run had.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_metrics(region: *mut crate::regions::Region) -> *mut crate::ArrayHeader {
    let kept = crate::replay::kept(|| {
        let lines: Vec<String> =
            sample(None).0.iter().map(|s| format!("{}\t{}\t{}\t{}", s.name, s.unit, s.gauge as u8, s.value)).collect();
        lines.join("\0").into_bytes()
    });
    let lines: Vec<String> = String::from_utf8_lossy(&kept).split('\0').map(str::to_string).collect();
    crate::arrays::string_array_in(region, &lines)
}

/// Counts for the tools from the start: the `main` of a program that reads
/// its metrics calls it before the program starts, with where it reads
/// them.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_metrics_watch(at: *const Str) {
    super::heap::prepare();
    let at = String::from_utf8_lossy(unsafe { super::str_bytes(&at) }).into_owned();
    hook_for(WATCHED, "the program reads its metrics (diagnostics.metrics)", &at);
}

/// `diagnostics.stack()`: the frames of compiled code of the running task,
/// innermost first, as `function\tfile\tline\tcolumn`, without those of
/// `std.diagnostics` itself.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_diagnostics_stack(region: *mut crate::regions::Region) -> *mut crate::ArrayHeader {
    let frames: Vec<String> = super::trace::here_compiled()
        .into_iter()
        .skip_while(|(_, file, ..)| *file == "<std>/diagnostics.to")
        .map(|(function, file, line, column)| format!("{function}\t{file}\t{line}\t{column}"))
        .collect();
    crate::arrays::string_array_in(region, &frames)
}

// ---------------------------------------------------------------------------
// Sampling
// ---------------------------------------------------------------------------

/// One counter as `tondo counters` reads it: a total that only grows
/// (`gauge` false), whose rate the tool shows, or a level.
struct Sample {
    name: String,
    gauge: bool,
    unit: &'static str,
    value: i64,
}

/// Every counter; and, with `until`, the locks that did not come by then, whose
/// counters are left out.
fn sample(until: Option<Instant>) -> (Vec<Sample>, Vec<&'static str>) {
    let (mut out, mut held) = (Vec::new(), Vec::new());
    let mut add = |name: &str, gauge: bool, unit: &'static str, value: i64| {
        out.push(Sample { name: name.into(), gauge, unit, value });
    };
    let allocated = total(|b| b.allocated.load(Ordering::Relaxed) as i64);
    let freed = total(|b| b.freed.load(Ordering::Relaxed) as i64);
    add("memory.held", true, "bytes", (allocated - freed).max(0));
    add("memory.allocated", false, "bytes", allocated);
    add("memory.allocations", false, "", total(|b| b.allocations.load(Ordering::Relaxed) as i64));
    add("memory.objects", true, "", super::LIVE_OBJECTS.live() as i64);
    add("memory.regions", true, "bytes", super::regions::held() as i64);
    match super::regions::shared_kept(until) {
        Some(kept) => add("memory.regions_kept", true, "bytes", kept as i64),
        None => held.push("that of the chunks the threads share for regions (FREE)"),
    }
    add("memory.region_allocations", false, "", total(|b| b.region_allocations.load(Ordering::Relaxed) as i64));
    add("collector.collections", false, "", COLLECTIONS.get());
    add("collector.freed", false, "", COLLECTED.get());
    add("collector.paused", false, "us", COLLECTOR_PAUSED.get());
    add("collector.longest", true, "us", COLLECTOR_LONGEST.get());
    let scheduler = super::tasks::scheduler();
    add("tasks.live", true, "", scheduler.live as i64);
    add("tasks.ready", true, "", scheduler.ready as i64);
    add("tasks.spawned", false, "", TASKS_SPAWNED.get());
    add("tasks.yields", false, "", TASKS_YIELDS.get());
    add("profile.samples", false, "", super::recorder::taken() as i64);
    add("workers.total", true, "", scheduler.workers as i64);
    // How many the program has: `TONDO_WORKERS`, or the processors; one
    // put beside a worker a task holds passes it while that lasts.
    add("workers.limit", true, "", crate::config::workers() as i64);
    add("workers.idle", true, "", scheduler.idle as i64);
    add("workers.polling", true, "", i64::from(scheduler.polling));
    add("workers.in_c", true, "", scheduler.in_c as i64);
    add("workers.replaced", false, "", WORKERS_REPLACED.get());
    add("workers.added", false, "", WORKERS_ADDED.get());
    add("workers.c_calls", false, "", scheduler.c_calls as i64);
    // The looks of the scheduler's checker, `TONDO_CHECK_SCHEDULER`.
    add("scheduler.checks", false, "", super::tasks::checks() as i64);
    add("timers.pending", true, "", scheduler.timers as i64);
    add("net.connections", false, "", NET_CONNECTIONS.get());
    add("net.read", false, "bytes", NET_READ.get());
    add("net.written", false, "bytes", NET_WRITTEN.get());
    add("http.client.requests", false, "", HTTP_CLIENT_REQUESTS.get());
    add("http.server.requests", false, "", HTTP_SERVER_REQUESTS.get());
    add("http.server.active", true, "", HTTP_SERVER_ACTIVE.get());
    add("grpc.client.calls", false, "", GRPC_CLIENT_CALLS.get());
    add("grpc.client.active", true, "", GRPC_CLIENT_ACTIVE.get());
    add("grpc.client.failed", false, "", GRPC_CLIENT_FAILED.get());
    add("grpc.server.calls", false, "", GRPC_SERVER_CALLS.get());
    add("grpc.server.active", true, "", GRPC_SERVER_ACTIVE.get());
    add("grpc.server.failed", false, "", GRPC_SERVER_FAILED.get());
    match socket_by(until).map(descriptors) {
        Some(open) => {
            add("sockets.tcp", true, "", open.tcp);
            add("sockets.listening", true, "", open.listening);
            add("sockets.udp", true, "", open.udp);
            add("sockets.unix", true, "", open.unix);
            add("descriptors.files", true, "", open.files);
            add("descriptors.pipes", true, "", open.pipes);
            add("descriptors.total", true, "", open.total);
        }
        None => held.push("that of the tools' socket (SOCKET)"),
    }
    match super::process::running(until) {
        Some(running) => add("processes.running", true, "", running as i64),
        None => held.push("that of the processes the program started (LIVE)"),
    }
    add("processes.started", false, "", PROCESSES_STARTED.get());
    add("os.cpu", false, "us", cpu_time());
    add("os.resident", true, "bytes", resident());
    add("os.threads", true, "", super::tasks::thread_ids().map_or(0, |threads| threads.len()) as i64);
    match super::tasks::lock_until(&METRICS, until) {
        Some(metrics) => metrics.iter().for_each(|metric| {
            add(&format!("program.{}", metric.name), metric.gauge, "", metric.value.load(Ordering::Relaxed));
        }),
        None => held.push("that of the program's own counters (METRICS)"),
    }
    (out, held)
}

/// The process's open descriptors by what they are.
#[derive(Default)]
struct Descriptors {
    total: i64,
    files: i64,
    pipes: i64,
    tcp: i64,
    listening: i64,
    udp: i64,
    unix: i64,
}

/// Those of the process but for the diagnostics' own, whose socket is `ours`.
fn descriptors(ours: Option<PathBuf>) -> Descriptors {
    let mut open = Descriptors::default();
    let Ok(numbers) = numbered(c"/dev/fd") else { return open };
    let ours = ours.as_ref().map(|path| path.as_os_str().as_encoded_bytes());
    // The listing's own descriptor is closed by now, and `fstat` skips it.
    for fd in numbers {
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut stat) } != 0 {
            continue;
        }
        open.total += 1;
        match stat.st_mode & libc::S_IFMT {
            libc::S_IFREG => open.files += 1,
            libc::S_IFIFO => open.pipes += 1,
            libc::S_IFSOCK => {
                let option = |name: libc::c_int| {
                    let (mut value, mut size): (libc::c_int, libc::socklen_t) = (0, 4);
                    unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, name, (&raw mut value).cast(), &mut size) };
                    value
                };
                let mut address: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
                let mut size = std::mem::size_of::<libc::sockaddr_storage>() as libc::socklen_t;
                unsafe { libc::getsockname(fd, (&raw mut address).cast(), &mut size) };
                // Those of the diagnostics themselves, whose address is
                // their socket's path, do not count.
                let path = unsafe { &*(&raw const address).cast::<libc::sockaddr_un>() }.sun_path;
                let path: Vec<u8> = path.iter().take_while(|&&c| c != 0).map(|c| c.to_ne_bytes()[0]).collect();
                match () {
                    _ if address.ss_family as i32 == libc::AF_UNIX && ours == Some(&path[..]) => open.total -= 1,
                    _ if address.ss_family as i32 == libc::AF_UNIX => open.unix += 1,
                    _ if option(libc::SO_TYPE) == libc::SOCK_DGRAM => open.udp += 1,
                    _ if listening(fd) => open.listening += 1,
                    _ => open.tcp += 1,
                }
            }
            _ => {}
        }
    }
    open
}

/// The numbers a directory of the kernel's holds, as `/dev/fd` the open
/// descriptors. A dump at a fault reads them, and `read_dir` would go
/// through `opendir`, which allocates with C's malloc, whose lock the
/// fault may hold (`crate::trace::fault`): on Linux `getdents64` reads
/// them, and on macOS such a fault leaves them out.
pub(crate) fn numbered(path: &std::ffi::CStr) -> std::io::Result<Vec<i32>> {
    #[cfg(target_os = "linux")]
    {
        let fd = unsafe { libc::open(path.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let (mut numbers, mut buffer) = (Vec::new(), [0u8; 4096]);
        loop {
            let read = unsafe { libc::syscall(libc::SYS_getdents64, fd, buffer.as_mut_ptr(), buffer.len()) };
            if read < 0 {
                let error = std::io::Error::last_os_error();
                unsafe { libc::close(fd) };
                return Err(error);
            }
            if read == 0 {
                break;
            }
            // Each entry: its inode, offset, length, type, then its name.
            let mut at = 0;
            while at < read as usize {
                let length = u16::from_ne_bytes([buffer[at + 16], buffer[at + 17]]) as usize;
                let name = &buffer[at + 19..at + length];
                let name = &name[..name.iter().position(|&b| b == 0).unwrap_or(name.len())];
                if let Some(number) = std::str::from_utf8(name).ok().and_then(|name| name.parse().ok()) {
                    numbers.push(number);
                }
                at += length;
            }
        }
        unsafe { libc::close(fd) };
        Ok(numbers)
    }
    #[cfg(not(target_os = "linux"))]
    {
        use std::os::unix::ffi::OsStrExt;
        if values_left_out().is_some() {
            return Err(std::io::ErrorKind::Unsupported.into());
        }
        let entries = std::fs::read_dir(std::ffi::OsStr::from_bytes(path.to_bytes()))?;
        Ok(entries.flatten().filter_map(|e| e.file_name().to_str()?.parse().ok()).collect())
    }
}

/// Whether a stream socket listens for connections.
#[cfg(target_os = "linux")]
fn listening(fd: i32) -> bool {
    let (mut value, mut size): (libc::c_int, libc::socklen_t) = (0, 4);
    unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_ACCEPTCONN, (&raw mut value).cast(), &mut size) };
    value != 0
}

/// macOS does not answer `SO_ACCEPTCONN`: a stream socket with no peer
/// listens, or is about to connect.
#[cfg(not(target_os = "linux"))]
fn listening(fd: i32) -> bool {
    let mut address: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let mut size = std::mem::size_of::<libc::sockaddr_storage>() as libc::socklen_t;
    unsafe { libc::getpeername(fd, (&raw mut address).cast(), &mut size) != 0 }
}

/// The processor time the process used, in microseconds.
fn cpu_time() -> i64 {
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
    // macOS's microseconds are an `i32`.
    #[allow(clippy::unnecessary_cast)]
    let micros = |t: libc::timeval| t.tv_sec as i64 * 1_000_000 + t.tv_usec as i64;
    micros(usage.ru_utime) + micros(usage.ru_stime)
}

/// The memory of the process that is in RAM, in bytes.
#[cfg(target_os = "linux")]
fn resident() -> i64 {
    let statm = std::fs::read_to_string("/proc/self/statm").unwrap_or_default();
    let pages: i64 = statm.split_whitespace().nth(1).and_then(|p| p.parse().ok()).unwrap_or(0);
    pages * unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as i64
}

#[cfg(target_os = "macos")]
fn resident() -> i64 {
    let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
    let read = unsafe { libc::proc_pidinfo(libc::getpid(), libc::PROC_PIDTASKINFO, 0, (&raw mut info).cast(), size) };
    if read == size { info.pti_resident_size as i64 } else { 0 }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn resident() -> i64 {
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lowest_limit_of_a_cgroup_and_its_parents_counts() {
        let root = std::env::temp_dir().join(format!("tondo-cgroup-{}", std::process::id()));
        let inside = root.join("kubepods/pod1");
        std::fs::create_dir_all(&inside).unwrap();
        std::fs::write(root.join("memory.max"), "max\n").unwrap();
        std::fs::write(root.join("kubepods/memory.max"), "1000\n").unwrap();
        std::fs::write(inside.join("memory.max"), "5000\n").unwrap();
        assert_eq!(cgroup_limit("0::/kubepods/pod1\n", &root), Some(1000));
        // Without a limit anywhere, and in version 1.
        assert_eq!(cgroup_limit("0::/\n", &root), None);
        std::fs::create_dir_all(root.join("memory/app")).unwrap();
        std::fs::write(root.join("memory/app/memory.limit_in_bytes"), "2000\n").unwrap();
        assert_eq!(cgroup_limit("4:cpu:/x\n5:memory:/app\n", &root), Some(2000));
        let _ = std::fs::remove_dir_all(&root);
    }
}
