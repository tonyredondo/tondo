//! The runner inside a test build (testing 7). `tondo test` starts the
//! executable as a worker with a plan, the tests to run in order; the
//! worker runs them one after another, entering and leaving their suites,
//! and reports each entry through frames on stderr. A panic, a skip or a
//! crash ends the worker, and `tondo test` starts another for the rest of
//! the plan.
//!
//! A frame is `\x1e<nonce> <sequence> <kind> <node> <length>\n` and then
//! `length` bytes. Each frame also writes `\x1e<nonce> <sequence>\n` to
//! stdout, so that `tondo test` gives each entry the output written before
//! it.

use crate::array_items;
use crate::config::config;
use crate::{ArrayHeader, MapObject, Str, str_bytes};
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A node of the tree, as the compiler lays it out.
#[repr(C)]
pub struct Node {
    parent: u64,
    suite: u64,
    id: *const Str,
}

/// A member a suite gives the runner: its node, and the glue that runs
/// its `fn()` value.
#[repr(C)]
pub struct Member {
    node: u64,
    glue: super::compiled::Run,
    object: *mut u8,
}

/// The code of `testing.skip`'s panic (see the compiler's `hir::SKIP`).
pub const SKIP: u32 = 2000;

struct Runner {
    ids: Vec<String>,
    parents: Vec<u32>,
    suites: Vec<bool>,
    /// The tests still to run.
    plan: VecDeque<u32>,
    /// How long a test's end waits at most for the tasks it left (`left`).
    cap: Duration,
    nonce: String,
    sequence: u64,
    /// The suites entered and the test that runs, innermost last.
    running: Vec<u32>,
    /// The error the entry that just ended returned.
    error: Option<String>,
    /// Where the last error left a test or a setup.
    location: Option<String>,
    /// The task whose skip was told, which ends the worker.
    skipped: Option<u64>,
    /// The panics that tasks of the entries that run ended with (`ended_in`).
    unheard: Vec<Arc<Unheard>>,
    /// How many panics had a number (`Unheard`).
    numbered: u64,
    /// Suites whose setup reached their members.
    reached: Vec<bool>,
    /// The tags of each entry.
    tags: HashMap<u32, HashMap<String, String>>,
    /// The names an entry attached and the snapshots it checked.
    attached: HashSet<(u32, String)>,
    checked: HashSet<(u32, String)>,
    /// The snapshot store, by test or suite and name, and whether this run
    /// updates it instead of checking against it.
    snapshots: HashMap<(String, String), String>,
    update: bool,
}

static RUNNER: Mutex<Option<Runner>> = Mutex::new(None);

/// Whether the process runs tests.
pub(crate) static ACTIVE: AtomicBool = AtomicBool::new(false);

fn with<R>(f: impl FnOnce(&mut Runner) -> R) -> Option<R> {
    RUNNER.lock().unwrap_or_else(|e| e.into_inner()).as_mut().map(f)
}

impl Runner {
    fn frame(&mut self, kind: &str, node: u32, payload: &[u8]) {
        // Not out of Tondo code, as the runner's lock is held: `tondo test`
        // reads all the while.
        let _turn = crate::console::delivered();
        self.sequence += 1;
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "\x1e{} {}", self.nonce, self.sequence);
        let _ = out.flush();
        let mut frame = format!("\x1e{} {} {kind} {node} {}\n", self.nonce, self.sequence, payload.len()).into_bytes();
        frame.extend_from_slice(payload);
        let _ = std::io::stderr().lock().write_all(&frame);
    }

    /// `node` fails with a panic whose report is `text`: one frame, which the
    /// debuggers show as it comes. Of one with a `number`, `tondo test` takes back
    /// what it had of it.
    fn panicked(&mut self, node: u32, number: Option<u64>, data: Option<&str>, text: &str) {
        let number = number.map_or(String::new(), |number| number.to_string());
        let payload = format!("{number}\0{}\0{text}", data.unwrap_or_default());
        self.frame("panic", node, payload.as_bytes());
    }

    /// The entry of `panic` fails with it, unless somebody had it.
    fn fails_with(&mut self, panic: &Unheard) {
        if let Some(node) = self.entry_of(panic)
            && !panic.heard.swap(true, Ordering::SeqCst)
        {
            panic.told.store(true, Ordering::SeqCst);
            self.panicked(node, Some(panic.number), panic.data.as_deref(), &panic.text);
        }
    }

    /// Once a skip ended the test: `tondo test` has `panic` from here, and fails the
    /// test with it however the process ends, unless it hears what became of it.
    fn holds(&mut self, panic: &Unheard) {
        if let Some(node) = self.entry_of(panic) {
            let payload = format!("{}\0{}\0{}", panic.number, panic.data.as_deref().unwrap_or_default(), panic.text);
            self.frame("held", node, payload.as_bytes());
        }
    }

    /// The entry that fails with `panic`: the one that ran as it came, or once that
    /// one ended the suite around it, whose task has it. None for one of a test that
    /// is over, which is nothing to the next.
    fn entry_of(&self, panic: &Unheard) -> Option<u32> {
        self.running.iter().rev().copied().find(|&entry| self.within(panic.node, entry))
    }

    /// Whether `node` is `ancestor` or inside it.
    fn within(&self, mut node: u32, ancestor: u32) -> bool {
        loop {
            if node == ancestor {
                return true;
            }
            if node == 0 {
                return false;
            }
            node = self.parents[node as usize];
        }
    }

    /// The entry whose code runs, or the root.
    fn current(&self) -> u32 {
        self.running.last().copied().unwrap_or(0)
    }
}

/// Called before the tests run, with the tree.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_test_start(table: *const Node, count: usize) {
    let nodes = unsafe { std::slice::from_raw_parts(table, count) };
    let parents: Vec<u32> = nodes.iter().map(|n| n.parent as u32).collect();
    let suites: Vec<bool> = nodes.iter().map(|n| n.suite != 0).collect();
    // The plan, or every test when the executable runs on its own.
    let text = config().test_plan.as_ref().map(|path| std::fs::read_to_string(path).unwrap_or_default());
    let plan = match &text {
        Some(text) => {
            text.split_whitespace().filter_map(|n| n.parse().ok()).filter(|&n: &u32| (n as usize) < count).collect()
        }
        None => (1..count as u32).filter(|&n| !suites[n as usize]).collect(),
    };
    // The plan of `tondo test` says how long a test may take.
    let timeout = text.iter().flat_map(|text| text.split_whitespace()).find_map(|word| word.strip_prefix("timeout="));
    let timeout = timeout.and_then(|limit| limit.parse().ok()).map(Duration::from_millis);
    let nonce = config().test_nonce.clone().unwrap_or_else(|| "tondo".into());
    let ids = nodes.iter().map(|n| String::from_utf8_lossy(unsafe { str_bytes(&n.id) }).into_owned()).collect();
    let snapshots = config().test_snapshots.as_ref().map(|p| read_store(p)).unwrap_or_default();
    let runner = Runner {
        ids,
        attached: HashSet::new(),
        checked: HashSet::new(),
        snapshots,
        update: config().test_update.is_some(),
        reached: vec![false; count],
        parents,
        suites,
        plan,
        cap: timeout.map_or(LONGEST, |limit| (limit / 6).min(LONGEST)),
        nonce,
        sequence: 0,
        running: Vec::new(),
        error: None,
        location: None,
        skipped: None,
        unheard: Vec::new(),
        numbered: 0,
        tags: HashMap::new(),
    };
    *RUNNER.lock().unwrap_or_else(|e| e.into_inner()) = Some(runner);
    ACTIVE.store(true, Ordering::Relaxed);
    crate::profiling::start();
}

/// A test build's counters, with coverage (testing 10.3).
static COUNTERS: std::sync::atomic::AtomicPtr<u64> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
static COUNTED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Called before the tests run in a build with coverage: under `tondo
/// test`, which names a directory in `TONDO_TEST_COVERAGE`, the worker
/// writes its counters there as it ends, as a file of its own of words in
/// little-endian order.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_coverage_start(counters: *mut u64, count: usize) {
    // The search of `tondo test --fuzz` reads them too.
    COUNTERS.store(counters, Ordering::SeqCst);
    COUNTED.store(count, Ordering::SeqCst);
    if config().test_coverage.is_none() {
        return;
    }
    extern "C" fn written(_: *mut u8) {
        let _outside = crate::replay::Outside::as_it_ends();
        let (counters, count) = (COUNTERS.load(Ordering::SeqCst), COUNTED.load(Ordering::SeqCst));
        let Some(dir) = &config().test_coverage else { return };
        let counts = unsafe { std::slice::from_raw_parts(counters, count) };
        let bytes: Vec<u8> = counts.iter().flat_map(|count| count.to_le_bytes()).collect();
        let _ = std::fs::write(std::path::Path::new(&dir).join(std::process::id().to_string()), bytes);
    }
    // `atexit` is not a symbol of glibc's shared library.
    unsafe extern "C" {
        fn __cxa_atexit(function: extern "C" fn(*mut u8), argument: *mut u8, object: *mut u8) -> i32;
    }
    unsafe { __cxa_atexit(written, std::ptr::null_mut(), std::ptr::null_mut()) };
}

/// The counters of a build that counts what runs, for the fuzzer to read
/// and clear; none in another build.
pub(crate) fn counters() -> &'static mut [u64] {
    let (counters, count) = (COUNTERS.load(Ordering::SeqCst), COUNTED.load(Ordering::SeqCst));
    if counters.is_null() {
        return &mut [];
    }
    unsafe { std::slice::from_raw_parts_mut(counters, count) }
}

/// Runs the members of a suite, or of the root, that the plan holds
/// next, until the next test of the plan is not inside them.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_test_members(members: *const Member, count: usize) {
    let members = unsafe { std::slice::from_raw_parts(members, count) };
    // The suite whose setup just ended: its members begin.
    let suite = with(|r| {
        let suite = members.first().map_or(0, |m| r.parents[m.node as usize]);
        if suite != 0 {
            r.reached[suite as usize] = true;
            r.frame("members", suite, b"");
        }
        suite
    });
    let Some(suite) = suite else { return };
    // A worker asked to stop starts nothing more.
    while !crate::tasks::cancelled() {
        let next = with(|r| {
            let next = *r.plan.front()?;
            let member = members.iter().position(|m| r.within(next, m.node as u32))?;
            let node = members[member].node as u32;
            if !r.suites[node as usize] {
                r.plan.pop_front();
            }
            // Those of a suite around it are not over.
            let mut unheard = std::mem::take(&mut r.unheard);
            unheard.retain(|panic| r.entry_of(panic).is_some());
            r.unheard = unheard;
            r.running.push(node);
            r.error = None;
            r.location = None;
            r.reached[node as usize] = false;
            r.frame("start", node, b"");
            Some((member, node))
        });
        let Some(Some((member, node))) = next else { break };
        let test = !with(|r| r.suites[node as usize]).unwrap_or(true);
        let state = test.then(State::save);
        crate::tasks::REACHED_OUTSIDE.store(false, Ordering::Relaxed);
        // A test is profiled while it runs, a benchmark while it measures.
        let profiled = test && crate::profiling::on() && !crate::bench::measures();
        if profiled {
            crate::profiling::resume();
        }
        let member = &members[member];
        unsafe { member.glue.call(member.object) };
        if profiled {
            crate::profiling::write(node, None);
        }
        // A panic in another task cancelled this one: its cleanups run as
        // it returns, and the worker ends.
        if crate::tasks::cancelled() {
            return;
        }
        let leaked = state.map(State::restore).unwrap_or_default();
        let dirty = !leaked.is_empty();
        with(|r| {
            // What reached outside the program, which another order of it
            // would change again.
            if test && crate::tasks::REACHED_OUTSIDE.load(Ordering::Relaxed) {
                r.frame("outside", node, b"");
            }
            r.running.pop();
            // Tasks the test left running fail it, unless it failed already.
            if dirty && r.error.is_none() {
                let count = match leaked.len() {
                    1 => "1 task".to_string(),
                    n => format!("{n} tasks"),
                };
                let message = format!(
                    "the test left {count} running; wait for it, cancel it, or close what it waits on{}",
                    leaked.join("\n")
                );
                r.error = Some(format!("\0{message}\0"));
            }
            let failed = r.error.take().or_else(|| {
                (r.suites[node as usize] && !r.reached[node as usize])
                    .then(|| "\0the setup ended before its members\0".to_string())
            });
            match failed {
                Some(error) => {
                    // A suite that fails in its setup blocks its tests.
                    if r.suites[node as usize] {
                        let blocked: Vec<u32> = r.plan.iter().copied().filter(|&t| r.within(t, node)).collect();
                        r.plan.retain(|t| !blocked.contains(t));
                    }
                    r.frame("error", node, error.as_bytes());
                }
                None => r.frame("end", node, b""),
            }
        });
        // A test that left tasks running ends this worker, and leaves them as
        // `process.exit` does; another runs the rest of the plan.
        if dirty {
            crate::tasks::leave(0, crate::tasks::Leaves::AsTheyAre);
        }
    }
    if suite != 0 {
        with(|r| r.frame("teardown", suite, b""));
    }
}

/// What a test may change in the process that the next one should not
/// see: the working directory, the environment and the tasks alive.
struct State {
    directory: Option<std::path::PathBuf>,
    environment: Vec<(OsString, OsString)>,
    tasks: std::collections::HashSet<usize>,
}

impl State {
    fn save() -> State {
        State {
            directory: std::env::current_dir().ok(),
            environment: std::env::vars_os().collect(),
            tasks: crate::tasks::alive(),
        }
    }

    /// Restores the directory and the environment; the tasks the test
    /// started that are still alive, each where it waits and was started.
    /// Never inlined: the map of the environment reads a thread-local of
    /// Rust's, its keys, whose address the loop of tests, which sleeps
    /// here, would take once, for the thread its task left.
    #[inline(never)]
    fn restore(self) -> Vec<String> {
        if let Some(directory) = &self.directory {
            let _ = std::env::set_current_dir(directory);
        }
        let saved: HashMap<OsString, OsString> = self.environment.into_iter().collect();
        for (name, value) in std::env::vars_os() {
            match saved.get(&name) {
                // SAFETY: between tests no Tondo code of the test runs; the
                // runtime's other threads do not read the environment.
                Some(old) if *old != value => unsafe { std::env::set_var(&name, old) },
                Some(_) => {}
                None => unsafe { std::env::remove_var(&name) },
            }
        }
        for (name, value) in &saved {
            if std::env::var_os(name).is_none() {
                unsafe { std::env::set_var(name, value) };
            }
        }
        left(&self.tasks)
    }
}

/// The tasks the test left. One that ended is freed just after, and one
/// woken by the test's end is about to end, whenever the machine runs
/// it: a task that can run is waited for, and one that waits for it too.
/// What is left once the others stand still stays there. In an order of the
/// tasks that is given, that order may be the test's own at every turn, so the
/// others go first.
fn left(before: &HashSet<usize>) -> Vec<String> {
    let mut ends = None;
    loop {
        if crate::tasks::alive().iter().all(|task| before.contains(task)) {
            return Vec::new();
        }
        if let Some((soon, cap)) = ends
            && (crate::tasks::stand_still(soon) || crate::tasks::clock_now() >= cap)
        {
            return crate::tasks::leaked(before);
        }
        crate::tasks::others_first();
        // The test's task sleeps, not its thread: a task it woke may
        // wait to run there next.
        let _held = crate::tasks::test_poll_clock();
        crate::tasks::tondo_rt_sleep(1_000_000);
        ends.get_or_insert_with(|| {
            let now = crate::tasks::clock_now();
            (now + SOON, now + with(|runner| runner.cap).unwrap_or(LONGEST))
        });
    }
}

/// A timer due this soon after a test's end is waited for. It is time the
/// program asked for, so one due later is a wait that stays.
const SOON: Duration = Duration::from_millis(100);

/// The longest a test's end waits for tasks that run or that wait for the
/// host, which a sixth of `--timeout` shortens: it only bounds a hang, and
/// leaves most of the test's time, whose end would report no task left.
const LONGEST: Duration = Duration::from_secs(10);

/// The error a test or a setup returned, as `main` reports it: its type,
/// its description and where it left, separated by NUL.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_test_error(description: *const Str, error_type: *const Str) {
    let text = String::from_utf8_lossy(unsafe { str_bytes(&description) }).into_owned();
    let error_type = String::from_utf8_lossy(unsafe { str_bytes(&error_type) }).into_owned();
    with(|r| {
        let location = r.location.take().unwrap_or_default();
        r.error = Some(format!("{error_type}\0{text}\0{location}"));
    });
}

/// Where an error leaves a test or a setup: its `fail` or its `?`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_test_where(location: *const Str) {
    let text = String::from_utf8_lossy(unsafe { str_bytes(&location) }).into_owned();
    with(|r| r.location = Some(text));
}

/// `testing.log(message)`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_test_log(message: *const Str) {
    let bytes = unsafe { str_bytes(&message) };
    with(|r| {
        let node = r.current();
        r.frame("log", node, bytes)
    });
}

/// `testing.tags(values)`: all of them or, when a key already has another
/// value, none and the panic `P2002` for the smallest such key.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_test_tags(map: *mut MapObject) {
    let pairs = pairs(map);
    let conflict = with(|r| {
        let node = r.current();
        let tags = r.tags.entry(node).or_default();
        let conflict = pairs.iter().filter(|(k, v)| tags.get(k).is_some_and(|old| old != v)).map(|(k, _)| k).min();
        if let Some(key) = conflict {
            return Some(key.clone());
        }
        let mut added = Vec::new();
        for (key, value) in &pairs {
            if tags.insert(key.clone(), value.clone()).is_none() {
                added.push((key.clone(), value.clone()));
            }
        }
        for (key, value) in added {
            r.frame("tag", node, format!("{key}\0{value}").as_bytes());
        }
        None
    });
    if let Some(Some(key)) = conflict {
        let message = crate::str_new(format!("`{key}` already has another value").as_bytes());
        let location = crate::str_new(b"testing.tags");
        unsafe { crate::tondo_rt_panic(2002, message, location) };
    }
}

/// The snapshot entries `tondo test` gives the worker: records of three
/// lengths on a line, then the identity, name and value they measure.
fn read_store(path: &std::ffi::OsStr) -> HashMap<(String, String), String> {
    let bytes = std::fs::read(path).unwrap_or_default();
    let mut entries = HashMap::new();
    let mut rest = &bytes[..];
    while let Some(end) = rest.iter().position(|&b| b == b'\n') {
        let lengths: Vec<usize> =
            String::from_utf8_lossy(&rest[..end]).split(' ').filter_map(|n| n.parse().ok()).collect();
        let [id, name, value] = lengths[..] else { break };
        let body = &rest[end + 1..];
        if body.len() < id + name + value {
            break;
        }
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        entries.insert((text(&body[..id]), text(&body[id..id + name])), text(&body[id + name..id + name + value]));
        rest = &body[id + name + value..];
    }
    entries
}

/// Why a name cannot name an artifact or a snapshot (testing 9.7).
fn invalid_name(name: &str) -> Option<String> {
    if name.is_empty() || name.contains(['/', '\\']) || name.chars().any(char::is_control) {
        return Some(format!("{name:?} is not a name: it is empty, or has `/`, `\\` or a control character"));
    }
    None
}

/// A media type: `token/token`, without parameters.
fn valid_media(media: &str) -> bool {
    let token =
        |t: &str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$&'*+-.^_`|~".contains(&b));
    media.split_once('/').is_some_and(|(a, b)| token(a) && token(b))
}

fn text(s: *const Str) -> String {
    unsafe { crate::str_text(&s) }.to_owned()
}

/// The entries of a `Map[String, String]`, in order.
fn pairs(map: *mut MapObject) -> Vec<(String, String)> {
    if map.is_null() {
        return Vec::new();
    }
    let map = unsafe { &*map };
    (0..map.len())
        .map(|index| {
            let entry = unsafe { map.entries.as_ptr().add(index * map.entry_size) };
            let key = unsafe { *(entry as *const *const Str) };
            let value = unsafe { *(entry.add(map.value_offset) as *const *const Str) };
            (text(key), text(value))
        })
        .collect()
}

/// The elements of an `Array[String]`.
pub(crate) fn strings(array: *mut ArrayHeader) -> Vec<String> {
    if array.is_null() {
        return Vec::new();
    }
    (0..unsafe { (*array).len }).map(|i| text(unsafe { *(crate::element(array, 8, i) as *const *const Str) })).collect()
}

fn fail(code: u32, message: String, location: *const Str) -> ! {
    let message = crate::str_new(message.as_bytes());
    unsafe { crate::tondo_rt_panic(code, message, location) }
}

/// `testing.attach(name, mediaType, data)` (testing 9.7): `tondo test`
/// stores the bytes; a bad or repeated name is the panic `P2006`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_test_attach(
    name: *const Str,
    media: *const Str,
    data: *mut ArrayHeader,
    location: *const Str,
) {
    let (name, media) = (text(name), text(media));
    if let Some(why) = invalid_name(&name) {
        fail(2006, why, location);
    }
    if !valid_media(&media) {
        fail(2006, format!("{media:?} is not a media type such as \"application/json\""), location);
    }
    let bytes = unsafe { array_items::<u8>(data) }.to_vec();
    let repeated = with(|r| {
        let node = r.current();
        if !r.attached.insert((node, name.clone())) {
            return true;
        }
        let mut payload = format!("{name}\0{media}\0").into_bytes();
        payload.extend_from_slice(&bytes);
        r.frame("attach", node, &payload);
        false
    });
    if repeated == Some(true) {
        fail(2006, format!("an artifact named {name:?} is already attached here"), location);
    }
}

/// `testing.snapshot(name, value, ignore:, matches:, replace:)` (testing
/// 9.7): the value is a `String`, or its JSON when `json`; compares it with
/// the store, or records it when updating. A missing or different value,
/// or one that does not have the form `matches` asks for, is the panic
/// `P2007`; a bad or repeated name, or a bad path or pattern, `P2008`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_test_snapshot(
    name: *const Str,
    value: *const Str,
    json: u8,
    ignore: *mut ArrayHeader,
    matches: *mut MapObject,
    replace: *mut MapObject,
    location: *const Str,
) {
    let name = text(name);
    if let Some(why) = invalid_name(&name) {
        fail(2008, why, location);
    }
    let actual =
        match crate::snapshot::render(text(value), json != 0, &strings(ignore), &pairs(matches), &pairs(replace)) {
            Ok(actual) => actual,
            Err(crate::snapshot::Refused::Mismatch(why)) => {
                fail(2007, format!("in the snapshot {name:?}, {why}"), location)
            }
            Err(crate::snapshot::Refused::Invalid(why)) => {
                fail(2008, format!("in the snapshot {name:?}, {why}"), location)
            }
        };
    let outcome = with(|r| {
        let node = r.current();
        if !r.checked.insert((node, name.clone())) {
            return Err(format!("the snapshot {name:?} is already checked here"));
        }
        let expected = r.snapshots.get(&(r.ids[node as usize].clone(), name.clone()));
        let status = match (expected, r.update) {
            (Some(expected), _) if *expected == actual => "matched",
            (None, false) => "missing",
            (Some(_), false) => "mismatched",
            (None, true) => "created",
            (Some(_), true) => "updated",
        };
        r.frame("snapshot", node, format!("{status}\0{name}\0{actual}").as_bytes());
        Ok(status)
    });
    match outcome {
        Some(Err(why)) => fail(2008, why, location),
        Some(Ok("missing")) => {
            fail(2007, format!("there is no snapshot {name:?}; `tondo test --update-snapshots` records it"), location)
        }
        Some(Ok("mismatched")) => fail(
            2007,
            format!("the snapshot {name:?} differs; `tondo test --update-snapshots` records the new value"),
            location,
        ),
        _ => {}
    }
}

/// The suite or test whose code runs, or the root.
pub(crate) fn current() -> u32 {
    with(|r| r.current()).unwrap_or(0)
}

/// The identity of a node.
pub(crate) fn id(node: u32) -> String {
    with(|r| r.ids[node as usize].clone()).unwrap_or_default()
}

/// Tells `tondo test` something of the entry that runs.
pub(crate) fn report(kind: &str, payload: &[u8]) {
    with(|r| {
        let node = r.current();
        r.frame(kind, node, payload)
    });
}

/// Reports what a virtual clock did once its closure ends: where it got,
/// and how many times it moved by itself, by `advance` and settled.
pub(crate) fn virtual_time(now: u64, automatic: u64, explicit: u64, settles: u64) {
    with(|r| {
        let node = r.current();
        r.frame("virtual", node, format!("{now} {automatic} {explicit} {settles}").as_bytes());
    });
}

fn data_of(panic: &crate::panics::Panic) -> Option<String> {
    (!panic.data.is_empty()).then(|| panic.data_json())
}

/// Reports a panic that ends the worker, `text`, with its data as JSON when it has
/// any (testing 15.3); whether the process runs tests. One that the test failed with
/// already, as `unheard` says, is not told again.
pub(crate) fn terminal(text: &str, panic: Option<&crate::panics::Panic>, unheard: Option<&Unheard>) -> bool {
    crate::fuzz::interrupted();
    let data = panic.and_then(data_of);
    with(|r| {
        // It ends the program in the entry that runs, whichever it came in.
        let node = r.current();
        if let Some(unheard) = unheard {
            unheard.heard.store(true, Ordering::SeqCst);
            if unheard.told.swap(true, Ordering::SeqCst) {
                return;
            }
        }
        r.panicked(node, unheard.map(|unheard| unheard.number), data.as_deref(), text);
    })
    .is_some()
}

/// Reports the skip of `task`, which ends the worker. Of several, that of the
/// task that started first gives the reason (testing 7.4), and the test's own
/// started before any of its: `tondo test` takes the last one told. It counts once the
/// cleanups are over (`cleaned`), and `tondo test` has every panic that nobody had yet
/// from the first on.
pub(crate) fn skips(task: u64, text: &str) {
    crate::fuzz::interrupted();
    with(|r| {
        let first = r.skipped.is_none();
        if r.skipped.is_none_or(|first| task < first) {
            r.skipped = Some(task);
            let node = r.current();
            r.frame("skip", node, text.as_bytes());
        }
        if first {
            forget_gone(&mut r.unheard);
            r.unheard.retain(|panic| !panic.heard.load(Ordering::SeqCst));
            let unheard = r.unheard.clone();
            unheard.iter().for_each(|panic| r.holds(panic));
        }
    });
}

/// A panic that a task of a test ended with, for a skip to hide none (testing
/// 7.4): the frames that would hear of it may never return, or be cancelled.
/// Its record and the copies of it share this. From the skip on `tondo test` has it too,
/// by its number, and hears here what becomes of it; what it hears nothing of is what the
/// test failed with, so an end of the process owes it no word.
pub(crate) struct Unheard {
    number: u64,
    node: u32,
    text: String,
    data: Option<String>,
    /// A `recover` stopped it, or it was told.
    heard: AtomicBool,
    /// The test failed with it.
    told: AtomicBool,
}

impl Unheard {
    /// Somebody has it.
    pub(crate) fn heard(&self) {
        with(|r| self.gone(r));
    }

    fn gone(&self, r: &mut Runner) {
        if !self.heard.swap(true, Ordering::SeqCst) && r.skipped.is_some() {
            r.frame("had", r.current(), self.number.to_string().as_bytes());
        }
    }

    /// It comes behind another, and nobody knows yet whether that one is read: `line`
    /// says it as suppressed. After a skip `tondo test` shows the line, and takes it
    /// back if the test fails with the panic in the end; before one it is all that is
    /// told of it. Whether `tondo test` has the line.
    pub(crate) fn suppressed(&self, line: &str) -> bool {
        with(|r| {
            let node = r.entry_of(self).filter(|_| r.skipped.is_some() && !self.heard.load(Ordering::SeqCst));
            match node {
                Some(node) => r.frame("suppressed", node, format!("{}\0{line}", self.number).as_bytes()),
                None => self.heard.store(true, Ordering::SeqCst),
            }
            node.is_some()
        })
        .unwrap_or(false)
    }

    /// It is dropped and nobody had it. To write it as suppressed is enough, unless a
    /// skip ended the test, which then fails with it. Whether the test failed with it,
    /// now or before.
    pub(crate) fn dropped(&self) -> bool {
        with(|r| {
            if r.skipped.is_some() {
                r.fails_with(self);
            }
            self.gone(r);
        });
        self.told.load(Ordering::SeqCst)
    }
}

/// Lets go of the panics that are nowhere any more: a `recover` had them, or
/// they were told as suppressed.
fn forget_gone(unheard: &mut Vec<Arc<Unheard>>) {
    unheard.retain(|panic| Arc::strong_count(panic) > 1);
}

/// Room for one more, from those gone first: a test whose tasks end so by the
/// thousand, each recovered, keeps none of them.
fn makes_room(unheard: &mut Vec<Arc<Unheard>>) {
    if unheard.len() == unheard.capacity() {
        forget_gone(unheard);
        unheard.reserve(unheard.len() + 8);
    }
}

/// A task ended with `panic`, whose report is `text`: what its record keeps
/// of it, in a process that runs tests.
pub(crate) fn ended_in(panic: &crate::panics::Panic, text: impl FnOnce() -> String) -> Option<Arc<Unheard>> {
    if !ACTIVE.load(Ordering::Relaxed) {
        return None;
    }
    let (text, data) = (text(), data_of(panic));
    with(|r| {
        r.numbered += 1;
        let (number, node) = (r.numbered, r.current());
        let unheard = Arc::new(Unheard { number, node, text, data, heard: false.into(), told: false.into() });
        match r.skipped {
            None => makes_room(&mut r.unheard),
            Some(_) => r.holds(&unheard),
        }
        r.unheard.push(unheard.clone());
        unheard
    })
}

/// The time of the cleanups is over, which confirms a skip (testing 7.4). The panics
/// that nobody heard of prevail over it: `tondo test` has them, and those that read what
/// a test says as it comes, as the debuggers, hear here that it failed with them.
pub(crate) fn cleaned() {
    with(|r| {
        if r.skipped.is_none() {
            return;
        }
        let left = std::mem::take(&mut r.unheard);
        left.iter().for_each(|panic| r.fails_with(panic));
        let node = r.current();
        r.frame("cleaned", node, b"");
    });
}

/// Whether `model.mark` records, which compiled code knows without asking:
/// in a build of tests it does, elsewhere it is not even called.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_model_recording() -> u8 {
    1
}

/// What a model came to, as JSON, for `tondo test` to show and report.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_model_report(json: *const crate::Str) {
    report("model", unsafe { crate::str_bytes(&json) });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The panics that a test's tasks ended with are kept while somebody may
    /// have them, and not after: 200,000 recovered in one test took 93 MB.
    #[test]
    fn the_panics_of_a_test_go_once_they_are_nowhere() {
        let (mut unheard, mut held) = (Vec::new(), Vec::new());
        for n in 0..10_000 {
            makes_room(&mut unheard);
            let panic = Arc::new(Unheard {
                number: 0,
                node: 0,
                text: n.to_string(),
                data: None,
                heard: false.into(),
                told: false.into(),
            });
            unheard.push(panic.clone());
            if n % 1_000 == 0 {
                held.push(panic);
            }
        }
        assert!(unheard.capacity() < 100, "room for {} panics is kept", unheard.capacity());
        assert!(held.iter().all(|panic| unheard.iter().any(|other| Arc::ptr_eq(panic, other))), "one held is gone");
    }
}
