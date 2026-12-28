//! `tondo test --profile` (testing 10.5): a worker samples where it is
//! while each test runs, or while each benchmark measures, or counts what
//! it allocates then, and writes it beside what the other workers write,
//! which `tondo test` turns into a profile of each test or benchmark.

use super::diagnostics::{Frames, Labels};
use super::recorder::Sample;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// What the tests are profiled for, and where it goes:
/// `TONDO_TEST_PROFILE` is `cpu:<dir>`, `instructions:<dir>` or
/// `memory:<dir>`.
struct Settings {
    memory: bool,
    instructions: bool,
    dir: PathBuf,
}

fn settings() -> Option<&'static Settings> {
    static SETTINGS: std::sync::OnceLock<Option<Settings>> = std::sync::OnceLock::new();
    SETTINGS
        .get_or_init(|| {
            let value = super::config::config().test_profile.as_deref()?;
            let (kind, dir) = value.split_once(':')?;
            Some(Settings { memory: kind == "memory", instructions: kind == "instructions", dir: PathBuf::from(dir) })
        })
        .as_ref()
}

/// Whether the tests are profiled.
pub(crate) fn on() -> bool {
    settings().is_some()
}

static COLLECTING: AtomicBool = AtomicBool::new(false);
/// The samples of what is profiled now.
static SAMPLES: Mutex<Vec<Sample>> = Mutex::new(Vec::new());
/// What each stack had allocated when collecting began, and what it
/// allocated while collecting, on the heap and in regions.
type Allocations = HashMap<Vec<usize>, (f64, f64)>;
static BEFORE: Mutex<Option<[Allocations; 2]>> = Mutex::new(None);
static ALLOCATED: Mutex<Option<[Allocations; 2]>> = Mutex::new(None);
static WRITTEN: AtomicU64 = AtomicU64::new(0);

/// Readies the worker: samples its threads, emptied into what is
/// collected every 50 ms, or counts what it allocates.
pub(crate) fn start() {
    let Some(settings) = settings() else { return };
    if settings.memory {
        super::heap::prepare();
        super::diagnostics::hook_for(super::diagnostics::WATCHED, "a profile of memory was asked for", "");
        return;
    }
    if settings.instructions {
        super::recorder::INSTRUCTIONS_EVERY.store(super::recorder::INSTRUCTIONS_PERIOD, Ordering::Relaxed);
    }
    super::recorder::sample_threads();
    keep_draining();
}

/// Takes the samples of the ring to what collects them: a test's profile,
/// a profile `std.profile` makes, or none.
fn drain() {
    let (taken, _) = super::recorder::take_samples();
    if let Some((samples, ..)) = SESSION.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        samples.extend(taken.iter().copied());
    }
    if COLLECTING.load(Ordering::Acquire) {
        SAMPLES.lock().unwrap_or_else(|e| e.into_inner()).extend(taken);
    }
}

/// Collects from now on, anew.
pub(crate) fn resume() {
    let Some(settings) = settings() else { return };
    if settings.memory {
        let _own = super::heap::Unsampled::here();
        *ALLOCATED.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *BEFORE.lock().unwrap_or_else(|e| e.into_inner()) = Some([allocations(false), allocations(true)]);
    } else {
        COLLECTING.store(false, Ordering::Release);
        drain();
        SAMPLES.lock().unwrap_or_else(|e| e.into_inner()).clear();
        COLLECTING.store(true, Ordering::Release);
    }
}

/// Stops collecting, keeping what was collected until it is written.
pub(crate) fn pause() {
    let Some(settings) = settings() else { return };
    if settings.memory {
        let _own = super::heap::Unsampled::here();
        let Some(before) = BEFORE.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
        let mut allocated = ALLOCATED.lock().unwrap_or_else(|e| e.into_inner());
        let allocated = allocated.get_or_insert_default();
        for (regions, (allocated, before)) in allocated.iter_mut().zip(&before).enumerate() {
            for (stack, (objects, bytes)) in allocations(regions == 1) {
                let (was_objects, was_bytes) = before.get(&stack).copied().unwrap_or_default();
                if objects > was_objects {
                    let entry = allocated.entry(stack).or_default();
                    entry.0 += objects - was_objects;
                    entry.1 += bytes - was_bytes;
                }
            }
        }
    } else {
        drain();
        COLLECTING.store(false, Ordering::Release);
    }
}

fn allocations(regions: bool) -> Allocations {
    super::heap::allocations(regions).0.into_iter().map(|(objects, bytes, stack)| (stack, (objects, bytes))).collect()
}

/// Writes what was collected of the test `node`, or of its benchmark
/// `bench`, and forgets it.
pub(crate) fn write(node: u32, bench: Option<&str>) {
    let Some(settings) = settings() else { return };
    pause();
    let mut frames = Frames::default();
    let bench = bench.map_or("null".to_string(), super::diagnostics::quoted);
    let base = super::diagnostics::program_base();
    let mut out = format!("{{\"node\":{node},\"bench\":{bench},\"base\":{base},");
    if settings.memory {
        let [allocated, in_regions] = ALLOCATED.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
        let _ = write!(out, "\"kind\":\"memory\",\"rate\":{}", super::heap::rate());
        for (name, allocated) in [("allocated", allocated), ("region_allocated", in_regions)] {
            let _ = write!(out, ",\"{name}\":[");
            for (index, (stack, (objects, bytes))) in allocated.iter().enumerate() {
                let comma = if index == 0 { "" } else { "," };
                let _ = write!(
                    out,
                    "{comma}{{\"objects\":{objects:.1},\"bytes\":{bytes:.0},\"stack\":{}}}",
                    frames.list(stack)
                );
            }
            out.push(']');
        }
    } else {
        let samples = std::mem::take(&mut *SAMPLES.lock().unwrap_or_else(|e| e.into_inner()));
        let kind = if settings.instructions { "instructions" } else { "cpu" };
        let _ = write!(out, "\"kind\":\"{kind}\",\"samples\":[");
        let mut labels = Labels::default();
        for (index, (at, thread, stack, set, cpu)) in samples.iter().enumerate() {
            let comma = if index == 0 { "" } else { "," };
            let frames = frames.list(stack.frames());
            let _ = write!(out, "{comma}[{at},{thread},{frames},{},{cpu}]", labels.number(*set));
        }
        let _ = write!(out, "],\"labels\":{{{}}}", labels.json);
    }
    let _ = write!(out, ",\"frames\":{{{}}}}}", frames.json);
    let number = WRITTEN.fetch_add(1, Ordering::Relaxed);
    let path = settings.dir.join(format!("{}-{number}.json", std::process::id()));
    let _ = std::fs::write(path, out);
}

// ---------------------------------------------------------------------------
// std.profile: profiles a program makes of itself
// ---------------------------------------------------------------------------

/// The samples of `profile.startCpu`, while it runs, when it or its last
/// period began, and the nanoseconds of processor time between samples.
static SESSION: Mutex<Option<(Vec<Sample>, std::time::Instant, i64)>> = Mutex::new(None);
/// The thread that empties the ring of samples into what collects them,
/// once started, until a library's end.
static DRAINING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Empties the ring of samples every 50 ms, from now on.
fn keep_draining() {
    if DRAINING.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let _ = super::tasks::try_spawn_thread(Some(128 * 1024), || {
        super::diagnostics::serve_here();
        while !super::tasks::stopping() {
            std::thread::sleep(std::time::Duration::from_millis(50));
            // No copy of a recorded run is taken meanwhile.
            let _working = super::debugger::Working::enter();
            super::recorder::sample_new_threads();
            drain();
        }
    });
}

/// After a library's end, the next profile starts draining again.
pub(crate) fn restart() {
    DRAINING.store(false, std::sync::atomic::Ordering::SeqCst);
}

/// A profile `std.profile` made: in pprof's format, as folded stacks, and
/// what it was made of, which `since` subtracts.
struct Made {
    pprof: Vec<u8>,
    folded: String,
    kept: Kept,
}

#[derive(Clone, Default)]
struct Kept {
    /// `cpu`, `memory`, `tasks`, `blocking` or `contention`.
    name: String,
    kinds: Vec<(String, String)>,
    period: (String, String, i64),
    default: Option<String>,
    samples: Samples,
    /// Which values add up from when sampling began, as allocations and
    /// waits do, and not what is alive now.
    cumulative: Vec<bool>,
    /// When it ends, in nanoseconds since 1970, and how long it covers.
    end: i64,
    duration: i64,
}

/// A stack, the thread it was on, if the profile tells them apart, and its
/// labels.
type Place<'a> = (&'a [usize], Option<u32>, &'a [(String, String)]);

/// The samples of a profile, each a place and its values, in a few blocks
/// of the heap however many they are: they stay with the profile, and the
/// heap's check, which bounds the blocks alive, is the program's.
#[derive(Clone, Default)]
struct Samples {
    /// The stacks and the values, each after those of the sample before.
    addresses: Vec<usize>,
    values: Vec<i64>,
    /// The sets of labels, which samples name by their index.
    labels: Vec<Vec<(String, String)>>,
    /// Where the stack and the values of each end, its thread and its labels.
    each: Vec<(usize, usize, Option<u32>, usize)>,
}

impl Samples {
    /// A set of labels, for `push` to name.
    fn labelled(&mut self, labels: Vec<(String, String)>) -> usize {
        self.labels.push(labels);
        self.labels.len() - 1
    }

    fn push(&mut self, stack: &[usize], values: &[i64], thread: Option<u32>, labels: usize) {
        self.addresses.extend_from_slice(stack);
        self.values.extend_from_slice(values);
        self.each.push((self.addresses.len(), self.values.len(), thread, labels));
    }

    fn iter(&self) -> impl Iterator<Item = (Place<'_>, &[i64])> {
        let mut from = (0, 0);
        self.each.iter().map(move |&(addresses, values, thread, labels)| {
            let stack = &self.addresses[from.0..addresses];
            let values = &self.values[std::mem::replace(&mut from, (addresses, values)).1..values];
            ((stack, thread, &self.labels[labels][..]), values)
        })
    }

    /// One sample for each place, its values those of its samples added up.
    fn totals(mut self) -> Samples {
        for labels in &mut self.labels {
            labels.sort();
        }
        let mut summed = Samples { labels: self.labels.clone(), ..Samples::default() };
        let mut at: HashMap<Place, usize> = HashMap::new();
        for ((place, values), each) in self.iter().zip(&self.each) {
            let next = summed.values.len();
            let from = *at.entry(place).or_insert(next);
            if from == next {
                summed.push(place.0, values, place.1, each.3);
                continue;
            }
            for (total, value) in summed.values[from..].iter_mut().zip(values) {
                *total += value;
            }
        }
        summed
    }
}

/// The function, file and line of an address: the program's from its
/// table, with those of the calls its code was inlined at after it, others
/// from the symbols of the executable or of the library that holds them.
fn named(address: usize) -> Vec<(String, String, i64)> {
    if let Some(described) = super::trace::describe(address) {
        let (file, line) = described.at.map_or(("", 0), |(file, line)| (file, line as i64));
        let outer = described.inlined.map(|(function, file, line, _)| (function.into(), file.into(), line as i64));
        return std::iter::once((described.function.to_string(), file.to_string(), line)).chain(outer).collect();
    }
    // A return address names the call before it.
    let call = address.saturating_sub(1);
    if let Some(name) = super::symbols::name(call) {
        return vec![(demangled(name), String::new(), 0)];
    }
    let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
    if unsafe { libc::dladdr(call as *const libc::c_void, &mut info) } != 0 && !info.dli_sname.is_null() {
        let symbol = unsafe { std::ffi::CStr::from_ptr(info.dli_sname) }.to_string_lossy();
        return vec![(demangled(&symbol), String::new(), 0)];
    }
    vec![(format!("{address:#x}"), String::new(), 0)]
}

/// A symbol of Rust's manglings as Rust writes the path, without its hash
/// or the parameters of its generics; others as they are.
pub(crate) fn demangled(symbol: &str) -> String {
    if let Some(rest) = symbol.strip_prefix("_R").or_else(|| symbol.strip_prefix("__R")) {
        return modern(rest.as_bytes());
    }
    let Some(mut rest) = symbol.strip_prefix("_ZN").or_else(|| symbol.strip_prefix("__ZN")) else {
        return symbol.to_string();
    };
    let mut parts = Vec::new();
    while let Some(digits) = rest.find(|c: char| !c.is_ascii_digit()).filter(|&at| at > 0) {
        let Ok(length) = rest[..digits].parse::<usize>() else { break };
        let Some(part) = rest.get(digits..digits + length) else { break };
        parts.push(part);
        rest = &rest[digits + length..];
    }
    if parts.last().is_some_and(|last| last.len() == 17 && last.starts_with('h')) {
        parts.pop();
    }
    let path = parts.join("::");
    let replaced = [("$LT$", "<"), ("$GT$", ">"), ("$u20$", " "), ("$C$", ","), ("$RF$", "&"), ("..", "::")];
    replaced.iter().fold(path, |path, (from, to)| path.replace(from, to))
}

/// The path of a symbol of Rust's v0 mangling: its identifiers, each its
/// length and its text, past the disambiguators (`s…_`) and the
/// references back (`B…_`).
fn modern(bytes: &[u8]) -> String {
    let mut parts = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'1'..=b'9' => {
                let digits = bytes[at..].iter().take_while(|b| b.is_ascii_digit()).count();
                let length: usize =
                    std::str::from_utf8(&bytes[at..at + digits]).ok().and_then(|d| d.parse().ok()).unwrap_or(0);
                at += digits;
                if bytes.get(at) == Some(&b'_') {
                    at += 1;
                }
                let Some(name) = bytes.get(at..at + length) else { break };
                parts.push(String::from_utf8_lossy(name).into_owned());
                at += length;
            }
            b's' | b'B' => {
                let end = bytes[at + 1..].iter().position(|b| !b.is_ascii_alphanumeric()).map(|p| at + 1 + p);
                match end.filter(|&end| bytes[end] == b'_') {
                    Some(end) => at = end + 1,
                    None => at += 1,
                }
            }
            _ => at += 1,
        }
    }
    parts.join("::")
}

/// A profile of `kind`s from samples, of whose values those `cumulative`
/// says add up from when sampling began, that took
/// `duration` nanoseconds until now.
fn made(
    name: &str,
    kinds: &[(&str, &str)],
    period: (&str, &str, i64),
    default: Option<&str>,
    samples: Samples,
    cumulative: &[bool],
    duration: i64,
) -> Made {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    made_from(Kept {
        name: name.to_string(),
        kinds: kinds.iter().map(|(k, u)| (k.to_string(), u.to_string())).collect(),
        period: (period.0.to_string(), period.1.to_string(), period.2),
        default: default.map(str::to_string),
        samples,
        cumulative: cumulative.to_vec(),
        end: now.as_nanos() as i64,
        duration,
    })
}

fn made_from(kept: Kept) -> Made {
    let program = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
    let kinds: Vec<(&str, &str)> = kept.kinds.iter().map(|(k, u)| (k.as_str(), u.as_str())).collect();
    let mut builder =
        super::pprof::Builder::new(&program, &kinds, (kept.period.0.as_str(), kept.period.1.as_str()), kept.period.2);
    builder.base(super::diagnostics::program_base() as u64);
    if let Some(default) = &kept.default {
        builder.default_type(default);
    }
    let mut names: HashMap<usize, Vec<(String, String, i64)>> = HashMap::new();
    let mut folded: HashMap<String, i64> = HashMap::new();
    for ((stack, thread, labels), values) in kept.samples.iter() {
        for &address in stack {
            names.entry(address).or_insert_with(|| named(address));
        }
        let frames: Vec<super::pprof::Frame> = stack
            .iter()
            .flat_map(|address| {
                names[address].iter().map(|(function, file, line)| super::pprof::Frame {
                    address: *address as u64,
                    function,
                    file,
                    line: *line,
                })
            })
            .collect();
        let thread = thread.map(|thread| thread.to_string());
        let tags: Vec<(&str, &str)> = (thread.iter().map(|thread| ("thread", thread.as_str())))
            .chain(labels.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .collect();
        builder.sample(&frames, values, &tags);
        let line: Vec<&str> =
            stack.iter().rev().flat_map(|address| names[address].iter().rev().map(|named| named.0.as_str())).collect();
        // As the tools say it, of a sample that nothing places.
        let line = if line.is_empty() { "<unknown>".to_string() } else { line.join(";") };
        *folded.entry(line).or_default() += values.last().copied().unwrap_or(0);
    }
    let pprof = builder.finish(kept.end - kept.duration, kept.duration);
    let mut lines: Vec<(String, i64)> = folded.into_iter().collect();
    lines.sort();
    let folded = lines.iter().map(|(stack, count)| format!("{stack} {count}\n")).collect();
    let (pprof, folded) = kept_made(pprof, folded);
    Made { pprof, folded, kept }
}

/// What a profile holds, which a recorded run keeps and its replay gives
/// back: its samples come from where the run's code, allocations and
/// threads were, which a replay has elsewhere, and from what the recording
/// itself allocated. The replay makes its own first, as the recorded run
/// did, so that the hash maps and calls after it are the same.
fn kept_made(pprof: Vec<u8>, folded: String) -> (Vec<u8>, String) {
    if !super::replay::on() {
        return (pprof, folded);
    }
    let bytes = super::replay::kept(|| [&(pprof.len() as u64).to_le_bytes()[..], &pprof, folded.as_bytes()].concat());
    let (length, rest) = bytes.split_first_chunk::<8>().unwrap_or((&[0; 8], &[]));
    let (pprof, folded) = rest.split_at(rest.len().min(u64::from_le_bytes(*length) as usize));
    (pprof.to_vec(), String::from_utf8_lossy(folded).into_owned())
}

/// `Profile.since`: what `later` sampled after `earlier`, of the same kind:
/// its values that add up less those of `earlier`, by stack and labels, and
/// its others as they are, over the time between their ends.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_profile_since(
    later: *mut super::native::NativeObject,
    earlier: *mut super::native::NativeObject,
) -> *mut super::native::NativeObject {
    let _own = super::heap::Unsampled::here();
    let later = super::native::get::<Made>(later).map(|made| made.kept.clone()).unwrap_or_default();
    let earlier = super::native::get::<Made>(earlier).map(|made| made.kept.clone()).unwrap_or_default();
    let (added, before) = (later.samples.totals(), earlier.samples.totals());
    let before: HashMap<Place, &[i64]> = before.iter().collect();
    let mut samples = Samples { labels: added.labels.clone(), ..Samples::default() };
    let mut values = Vec::new();
    for ((place, now), each) in added.iter().zip(&added.each) {
        values.clear();
        values.extend_from_slice(now);
        if let Some(old) = before.get(&place) {
            for ((value, old), &adds) in values.iter_mut().zip(*old).zip(&later.cumulative) {
                if adds {
                    *value = (*value - old).max(0);
                }
            }
        }
        if values.iter().any(|&value| value != 0) {
            samples.push(place.0, &values, place.1, each.3);
        }
    }
    let duration = (later.end - earlier.end).max(0);
    super::native::new(made_from(Kept { samples, duration, ..later }))
}

/// The kind of a profile, as `cpu` or `memory`, for `since` to check.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_profile_kind(
    profile: *mut super::native::NativeObject,
    region: *mut crate::regions::Region,
) -> *mut crate::Str {
    let kind = super::native::get::<Made>(profile).map_or("", |made| made.kept.name.as_str());
    crate::strings::str_in(region, kind.as_bytes())
}

/// `profile.startCpu(every:)`: false when a profile of the processor time
/// is being made already. A trace or the tests' profiles that sample
/// already keep their interval.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_profile_cpu_start(every: i64) -> u8 {
    let _own = super::heap::Unsampled::here();
    let mut session = SESSION.lock().unwrap_or_else(|e| e.into_inner());
    if session.is_some() {
        return 0;
    }
    if !super::recorder::on() && !on() {
        let micros = (every / 1000).clamp(1000, 1_000_000);
        super::recorder::CPU_EVERY.store(micros, Ordering::Relaxed);
    }
    let period = super::recorder::CPU_EVERY.load(Ordering::Relaxed) * 1000;
    *session = Some((Vec::new(), std::time::Instant::now(), period));
    drop(session);
    // A replay takes none: it gives back the profiles its recording kept.
    if !super::replay::replaying() {
        let _outside = super::replay::Outside::enter();
        let _ = super::recorder::take_samples();
        super::recorder::sample_threads();
        keep_draining();
    }
    1
}

/// `CpuProfile.stop()`: what was sampled since `startCpu`, or since its
/// last period.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_profile_cpu_stop() -> *mut super::native::NativeObject {
    let _own = super::heap::Unsampled::here();
    drain();
    let Some((samples, started, period)) = SESSION.lock().unwrap_or_else(|e| e.into_inner()).take() else {
        return super::native::new(made("cpu", &[], ("cpu", "nanoseconds", 0), None, Samples::default(), &[], 0));
    };
    // A trace or the tests' profiles go on sampling.
    if !super::recorder::on() && !on() {
        super::recorder::stop_sampling();
    }
    cpu_profile(&samples, started, period)
}

/// `CpuProfile.period()`: what was sampled since `startCpu` or the last
/// period, as sampling goes on.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_profile_cpu_period() -> *mut super::native::NativeObject {
    let _own = super::heap::Unsampled::here();
    drain();
    let mut session = SESSION.lock().unwrap_or_else(|e| e.into_inner());
    let Some((samples, started, period)) = session.as_mut() else {
        return super::native::new(made("cpu", &[], ("cpu", "nanoseconds", 0), None, Samples::default(), &[], 0));
    };
    let (taken, began, period) = (std::mem::take(samples), *started, *period);
    *started = std::time::Instant::now();
    drop(session);
    cpu_profile(&taken, began, period)
}

/// A profile of the processor time from its samples, each standing for
/// `period` nanoseconds.
fn cpu_profile(samples: &[Sample], started: std::time::Instant, period: i64) -> *mut super::native::NativeObject {
    let clocks: Vec<(u32, u64)> = samples.iter().map(|&(_, thread, _, _, cpu)| (thread, cpu)).collect();
    let weights = super::recorder::weights(&clocks, period);
    let mut weighed = Samples::default();
    let mut sets: HashMap<u32, usize> = HashMap::new();
    for ((_, thread, stack, set, _), weight) in samples.iter().zip(weights) {
        let labels =
            *sets.entry(*set).or_insert_with(|| weighed.labelled(super::labels::get(*set).unwrap_or_default()));
        weighed.push(stack.frames(), &[1, weight], Some(*thread), labels);
    }
    let took = started.elapsed().as_nanos() as i64;
    let kinds = [("samples", "count"), ("cpu", "nanoseconds")];
    super::native::new(made("cpu", &kinds, ("cpu", "nanoseconds", period), None, weighed, &[false, false], took))
}

/// `profile.startMemory(every:)`: samples what the program allocates from
/// now on, one allocation for about each `every` bytes.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_profile_memory_start(every: i64) {
    super::heap::set_rate(every.max(1) as u64);
    super::heap::prepare();
    let _own = super::heap::Unsampled::here();
    // Where the program asked, past the frames of the standard library.
    let frames = super::trace::here_compiled();
    let at = frames.iter().find(|(_, file, ..)| !file.starts_with("<std>/"));
    let at = at.map_or(String::new(), |(function, file, line, column)| format!("{file}:{line}:{column} in {function}"));
    super::diagnostics::hook_for(
        super::diagnostics::WATCHED,
        "the program samples its memory (profile.startMemory)",
        &at,
    );
}

/// Whether what the program allocates is sampled.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_profile_memory_sampled() -> u8 {
    (super::diagnostics::hooks() & super::diagnostics::WATCHED != 0) as u8
}

/// `profile.memory()`: the memory alive and what each stack allocated, from
/// the samples.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_profile_memory() -> *mut super::native::NativeObject {
    let _own = super::heap::Unsampled::here();
    let rate = super::heap::rate() as f64;
    // Of one moment, before a name is looked up, which may read them all.
    let (alive, allocated) = (super::heap::alive(false).0, [false, true].map(|r| super::heap::allocations(r).0));
    let [allocated, in_regions] = allocated;
    let mut weighed = Samples::default();
    let none = weighed.labelled(Vec::new());
    // The allocator is not where the memory was asked for.
    let mut push = |stack: &[usize], values: [f64; 6]| {
        let asked = stack.iter().position(|&a| !allocator(&named(a)[0].0)).unwrap_or(0);
        weighed.push(&stack[asked..], &values.map(|value| value.round() as i64), None, none);
    };
    for (size, stack) in alive {
        let weight = 1.0 / (1.0 - (-(size as f64) / rate).exp());
        push(&stack, [0.0, 0.0, weight, weight * size as f64, 0.0, 0.0]);
    }
    for (objects, bytes, stack) in allocated {
        push(&stack, [objects, bytes, 0.0, 0.0, 0.0, 0.0]);
    }
    for (objects, bytes, stack) in in_regions {
        push(&stack, [0.0, 0.0, 0.0, 0.0, objects, bytes]);
    }
    let kinds = [
        ("alloc_objects", "count"),
        ("alloc_space", "bytes"),
        ("inuse_objects", "count"),
        ("inuse_space", "bytes"),
        ("region_objects", "count"),
        ("region_space", "bytes"),
    ];
    let cumulative = [true, true, false, false, true, true];
    super::native::new(made(
        "memory",
        &kinds,
        ("space", "bytes", rate as i64),
        Some("inuse_space"),
        weighed,
        &cumulative,
        0,
    ))
}

/// Whether a function is the allocator's or its sampling's.
fn allocator(name: &str) -> bool {
    [
        "tondo_runtime::diagnostics::allocated",
        "tondo_runtime::diagnostics::region_allocated",
        "tondo_runtime::heap::",
        "tondo_runtime::regions::",
        "tondo_rt_region_alloc",
        "tondo_runtime::meta::Counting",
        "<tondo_runtime::meta::Counting",
        "__rust_alloc",
        "__rust_realloc",
        "__rdl_",
        "alloc::alloc::",
        "<alloc::raw_vec",
        "alloc::raw_vec",
    ]
    .iter()
    .any(|prefix| name.starts_with(prefix))
}

/// Where a profile of the tasks shows one: where it is, or where it was
/// spawned for one ready that has not run yet, which has no stack, so that
/// a backlog of tasks ready to run shows. One that runs where the world did
/// not stop may have none either, and counts at no place.
fn shown_at(shot: &super::tasks::Shot) -> Vec<usize> {
    match shot.state == "ready" && shot.stack.is_empty() {
        true => shot.spawned.clone(),
        false => shot.stack.clone(),
    }
}

/// `profile.tasks()`: where each task is now.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_profile_tasks() -> *mut super::native::NativeObject {
    let _own = super::heap::Unsampled::here();
    let here: Vec<usize> = {
        let bounds = super::tasks::stack_bounds().unwrap_or((0, 0));
        super::trace::own(super::trace::frame_pointer(), bounds).collect()
    };
    // This thread stands still too while the others stop.
    let paused = super::tasks::pause_here(super::trace::frame_pointer());
    let shots = super::cycles::without_collections(|| {
        let _still = super::tasks::hold_still(std::time::Duration::from_millis(100));
        super::tasks::snapshot(Some(here), super::tasks::Others::Asked)
    });
    if paused {
        super::tasks::go_on_here();
    }
    let mut weighed = Samples::default();
    let mut states: HashMap<&str, usize> = HashMap::new();
    for shot in shots {
        let labels = *(states.entry(shot.state))
            .or_insert_with(|| weighed.labelled(vec![("state".to_string(), shot.state.to_string())]));
        weighed.push(&shown_at(&shot), &[1], None, labels);
    }
    super::native::new(made("tasks", &[("tasks", "count")], ("tasks", "count", 1), None, weighed, &[false], 0))
}

// ---------------------------------------------------------------------------
// Waits
// ---------------------------------------------------------------------------

/// Whether `profile.startContention` asked for its samples; the profile of
/// blocking listens to the scheduler (`tasks::tools::BLOCKING`).
static CONTENTION: AtomicBool = AtomicBool::new(false);
/// The waits sampled, by stack: how many they stand for, and their time in
/// nanoseconds.
type Waits = HashMap<Vec<usize>, (f64, f64)>;
/// Those of blocking, then those of contention; none until started.
static WAITED: [Mutex<Option<Waits>>; 2] = [Mutex::new(None), Mutex::new(None)];
/// The nanoseconds waited that one sample stands for, on average, of
/// blocking and of contention, as `f64` bits.
static WAIT_RATES: [AtomicU64; 2] = [AtomicU64::new(100_000f64.to_bits()), AtomicU64::new(100_000f64.to_bits())];

/// A wait for another task that ended, sampled from where it waited.
pub(crate) fn blocked(since: Option<std::time::Instant>) {
    if let Some(since) = since {
        waited(0, since.elapsed());
    }
}

/// A lock let go that others waited for `delay`, sampled from where it was
/// let go.
pub(crate) fn contended(delay: std::time::Duration) {
    if CONTENTION.load(Ordering::Relaxed) {
        waited(1, delay);
    }
}

/// Takes a wait of `delay` as a sample with the chance `delay / rate`,
/// and a longer one always, as the waits a sample stands for: its stack
/// from the compiled code that waited.
fn waited(kind: usize, delay: std::time::Duration) {
    let nanos = delay.as_nanos() as f64;
    let chance = (nanos / f64::from_bits(WAIT_RATES[kind].load(Ordering::Relaxed))).min(1.0);
    if chance < 1.0 && chance_roll() >= chance {
        return;
    }
    let _own = super::heap::Unsampled::here();
    let mut stack = super::trace::here_frames();
    let compiled = stack.iter().position(|&a| super::trace::compiled(a)).unwrap_or(0);
    stack.drain(..compiled);
    let mut table = WAITED[kind].lock().unwrap_or_else(|e| e.into_inner());
    let entry = table.get_or_insert_with(HashMap::new).entry(stack).or_insert((0.0, 0.0));
    entry.0 += 1.0 / chance;
    entry.1 += nanos / chance;
}

/// A number from 0 to 1, from a generator of the thread.
fn chance_roll() -> f64 {
    thread_local!(static STATE: std::cell::Cell<u64> = const { std::cell::Cell::new(0x9e37_79b9_7f4a_7c15) });
    STATE.with(|state| {
        let mut x = state.get();
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        state.set(x);
        (x >> 11) as f64 / (1u64 << 53) as f64
    })
}

/// `profile.startBlocking(every:)` (0) and `profile.startContention(every:)`
/// (1): one sample for each `every` nanoseconds waited, on average.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_profile_waits_start(kind: i64, every: i64) {
    let _own = super::heap::Unsampled::here();
    WAIT_RATES[kind.clamp(0, 1) as usize].store((every.max(1) as f64).to_bits(), Ordering::Relaxed);
    WAITED[kind.clamp(0, 1) as usize].lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new);
    match kind {
        0 => super::tasks::tools::listen(super::tasks::tools::BLOCKING, true),
        _ => CONTENTION.store(true, Ordering::Relaxed),
    }
}

/// Whether the waits of `kind` are sampled.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_profile_waits_sampled(kind: i64) -> u8 {
    WAITED[kind.clamp(0, 1) as usize].lock().unwrap_or_else(|e| e.into_inner()).is_some() as u8
}

/// `profile.blocking()` (0) and `profile.contention()` (1): how many waits
/// and how long, from each stack.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_profile_waits(kind: i64) -> *mut super::native::NativeObject {
    let _own = super::heap::Unsampled::here();
    let table = WAITED[kind.clamp(0, 1) as usize].lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default();
    let mut weighed = Samples::default();
    let none = weighed.labelled(Vec::new());
    for (stack, (count, nanos)) in table {
        weighed.push(&stack, &[count.round() as i64, nanos.round() as i64], None, none);
    }
    let kinds = [("contentions", "count"), ("delay", "nanoseconds")];
    let name = if kind == 0 { "blocking" } else { "contention" };
    super::native::new(made(name, &kinds, ("contentions", "count", 1), Some("delay"), weighed, &[true, true], 0))
}

/// `Profile.pprof()`.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_profile_pprof(
    profile: *mut super::native::NativeObject,
    region: *mut crate::regions::Region,
) -> *mut crate::ArrayHeader {
    let bytes = super::native::get::<Made>(profile).map_or(&[][..], |made| &made.pprof[..]);
    crate::arrays::byte_array_in(region, bytes)
}

/// `Profile.folded()`.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_profile_folded(
    profile: *mut super::native::NativeObject,
    region: *mut crate::regions::Region,
) -> *mut crate::Str {
    let text = super::native::get::<Made>(profile).map_or("", |made| made.folded.as_str());
    crate::strings::str_in(region, text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A task ready that has not run yet is shown where it was spawned; one
    /// with a stack where it is, and one that runs with none nowhere.
    #[test]
    fn a_task_not_run_yet_is_where_it_was_spawned() {
        let shot = |state: &'static str, stack: Vec<usize>| super::super::tasks::Shot {
            id: 1,
            main: false,
            native: false,
            state,
            runner: 0,
            stack,
            unseen: None,
            spawned: vec![0x20],
            locks: Vec::new(),
            cancelled: false,
            cleans: false,
            request: None,
            still: true,
            wait: None,
            woken: None,
            wakes: Vec::new(),
        };
        assert_eq!(shown_at(&shot("ready", Vec::new())), [0x20]);
        assert_eq!(shown_at(&shot("ready", vec![0x10])), [0x10]);
        assert_eq!(shown_at(&shot("waits", vec![0x10])), [0x10]);
        assert!(shown_at(&shot("runs", Vec::new())).is_empty());
    }

    /// The samples of a place add up, whichever order its labels come in;
    /// another thread, stack or label is another place.
    #[test]
    fn samples_add_up_by_place() {
        let named = |names: [&str; 2]| names.map(|name| (name.to_string(), "1".to_string())).to_vec();
        let mut samples = Samples::default();
        let (ab, ba, none) =
            (samples.labelled(named(["a", "b"])), samples.labelled(named(["b", "a"])), samples.labelled(Vec::new()));
        samples.push(&[1, 2], &[1, 10], Some(1), ab);
        samples.push(&[1, 2], &[1, 20], Some(1), ba);
        samples.push(&[1, 2], &[1, 30], Some(2), ab);
        samples.push(&[1], &[1, 40], Some(1), ab);
        samples.push(&[], &[1, 50], None, none);
        samples.push(&[1, 2], &[1, 60], Some(1), ab);
        let summed = samples.totals();
        let found: Vec<_> =
            summed.iter().map(|((stack, thread, labels), v)| (stack, thread, labels.len(), v)).collect();
        assert_eq!(
            found,
            [
                (&[1, 2][..], Some(1), 2, &[3, 90][..]),
                (&[1, 2], Some(2), 2, &[1, 30]),
                (&[1], Some(1), 2, &[1, 40]),
                (&[], None, 0, &[1, 50]),
            ]
        );
    }

    #[test]
    fn demangles_rust_symbols() {
        assert_eq!(
            demangled("_RNvNtCsx03MogZlnX_13tondo_runtime5tasks10trampoline"),
            "tondo_runtime::tasks::trampoline"
        );
        assert_eq!(
            demangled("_RNvMs_NtCsx03MogZlnX_13tondo_runtime4metaNtB4_8Counting5alloc"),
            "tondo_runtime::meta::Counting::alloc"
        );
        assert_eq!(demangled("_ZN4core3ptr13drop_in_place17h0123456789abcdefE"), "core::ptr::drop_in_place");
        assert_eq!(demangled("tondo_main"), "tondo_main");
    }
}
