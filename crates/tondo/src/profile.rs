//! `tondo profile` (toolchain 7.15): where a program spends its processor
//! time, what it allocates and holds, or where its tasks are, in pprof's
//! format with the function and line of every frame; and `tondo profile
//! show`, which reads a profile: the functions and lines that take the
//! most, as text or JSON, or as a flame graph in one HTML file.

use crate::observe::{self, Names, Traced};
use crate::pprof::{Builder, Frame};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// What a profile measures.
#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Cpu,
    /// By the instructions each thread runs, which a busy machine does not
    /// move: Linux's.
    Instructions,
    Memory,
    Tasks,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Cpu => "cpu",
            Kind::Instructions => "instructions",
            Kind::Memory => "memory",
            Kind::Tasks => "tasks",
        }
    }

    /// Whether this system can take a profile of the kind: one by
    /// instructions only where Linux lets a program count them, which a
    /// container or `perf_event_paranoid` may not. `by_time` is the option
    /// that profiles by time instead.
    pub fn here(self, by_time: &str) -> Result<(), String> {
        if self != Kind::Instructions {
            return Ok(());
        }
        if !cfg!(target_os = "linux") {
            return Err(format!(
                "a profile by instructions counts them as Linux does: here, profile by time with {by_time}"
            ));
        }
        counts_instructions().map_err(|error| {
            let why = match error.raw_os_error() {
                Some(libc::EPERM | libc::EACCES) => "`perf_event_paranoid`, or a container, forbids it".to_string(),
                Some(libc::ENOENT | libc::ENODEV | libc::EOPNOTSUPP) => "the processor gives it no counter".to_string(),
                _ => error.to_string(),
            };
            format!("the system does not let a program count its instructions ({why}): profile by time with {by_time}")
        })
    }
}

/// Whether this thread may count the instructions it runs, as the program
/// profiled by instructions counts its own.
#[cfg(target_os = "linux")]
fn counts_instructions() -> std::io::Result<()> {
    /// `perf_event_attr` as its first version lays it out: an event of the
    /// hardware (0), instructions (1), outside the kernel and the hypervisor.
    #[repr(C)]
    #[derive(Default)]
    struct Attr {
        kind: u32,
        size: u32,
        config: u64,
        fields: [u64; 4],
        wakeup_events: u32,
        bp_type: u32,
        config1: u64,
    }
    let mut attr = Attr { size: size_of::<Attr>() as u32, config: 1, ..Attr::default() };
    attr.fields[3] = 1 << 5 | 1 << 6;
    let file = unsafe { libc::syscall(libc::SYS_perf_event_open, &attr as *const Attr, 0, -1i32, -1i32, 8u64) };
    if file < 0 {
        return Err(std::io::Error::last_os_error());
    }
    unsafe { libc::close(file as i32) };
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn counts_instructions() -> std::io::Result<()> {
    Ok(())
}

/// The instructions a sample of a profile by instructions stands for, as
/// the runtime samples them.
const INSTRUCTIONS: i64 = 1_000_000;

/// The processor time a sample stands for, in nanoseconds.
const PERIOD: i64 = 1_000_000;

/// The functions of the allocator and of its samples, which a sample of
/// memory goes through before it reaches what asked for the memory.
const ALLOCATOR: [&str; 12] = [
    "tondo_runtime::diagnostics::allocated",
    "tondo_runtime::diagnostics::region_allocated",
    "tondo_runtime::heap::",
    "tondo_runtime::regions::",
    "tondo_rt_region_alloc",
    "<tondo_runtime::meta::Counting",
    "__rust_alloc",
    "__rust_realloc",
    "__rdl_",
    "alloc::alloc::",
    "<alloc::raw_vec",
    "alloc::raw_vec",
];

/// Profiles a program that runs, or one it starts, until it ends,
/// `duration` passes or Ctrl-C; writes the profile and says where.
pub fn profile(
    traced: Traced,
    kind: Kind,
    duration: Option<Duration>,
    output: Option<PathBuf>,
    as_json: bool,
) -> Result<(), String> {
    kind.here("--cpu")?;
    // Where the tasks are with no `--duration`: at once in a program that
    // runs; one this command starts has only `main` yet.
    let duration = match (kind, duration, &traced) {
        (Kind::Tasks, None, Traced::Running(_)) => Some(Duration::ZERO),
        (Kind::Tasks, None, Traced::Started(..)) => {
            return Err("a program that has just started has only `main`: give `--duration <seconds>` to say when \
                        its tasks are to be seen, as `tondo profile --tasks --duration 1 -- <program>`"
                .into());
        }
        _ => duration,
    };
    let ask = match kind {
        Kind::Cpu | Kind::Instructions => None,
        Kind::Memory => Some("memory"),
        Kind::Tasks => Some("dump"),
    };
    // How to see where a program that waits waits: its tasks.
    let waits = match &traced {
        Traced::Running(name) => format!("`tondo profile {name} --tasks`"),
        Traced::Started(..) => "`tondo profile --tasks --duration <seconds> -- <program>`".to_string(),
    };
    let recorded = observe::record(traced, duration, ask, kind == Kind::Memory, kind == Kind::Instructions, None)?;
    let what = if kind == Kind::Memory { "memory" } else { "tasks" };
    if recorded.left && recorded.asked.is_none() && ask.is_some() {
        return Err(format!("the program did not answer when it was asked for its {what}, so there is no profile"));
    }
    if let Some(why) = recorded.cut {
        match ask {
            None => observe::say(&format!("tondo: {CUT}: {why}, and what it did after that is missing\n")),
            Some(_) if recorded.asked.is_none() => {
                return Err(format!("{why}, and gave no answer about its {what}, so there is no profile"));
            }
            Some(_) => {}
        }
    }
    let mut frames = recorded.recording.frames.clone();
    if let Some(Value::Object(more)) = recorded.asked.as_ref().and_then(|a| a.get("frames")) {
        frames.extend(more.clone());
    }
    let program = recorded.info["program"].as_str().unwrap_or_default().to_string();
    let recording = &recorded.recording;
    let (mut builder, count) =
        build(kind, &program, &frames, &recording.labels, &recording.samples, recorded.asked.as_ref())?;
    builder.base(recorded.info["base"].as_u64().unwrap_or(0));
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let elapsed = recorded.started.elapsed();
    let bytes = builder.finish((now - elapsed).as_nanos() as i64, elapsed.as_nanos() as i64);
    let path = output.unwrap_or_else(|| {
        PathBuf::from(format!("{}-{}.{}.pprof", observe::program_name(&recorded.info), recorded.pid, kind.name()))
    });
    std::fs::write(&path, bytes).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    // Whether the program stood still for its tasks to be seen: one that
    // did not within its wait shows a task that ran where the system had
    // it then, as in a call of the system's library.
    let stopped = (kind == Kind::Tasks).then(|| recorded.asked.as_ref().and_then(|a| a["stopped"].as_bool())).flatten();
    // The processor time the samples of a CPU profile stand for, and why
    // one that took none took none.
    let processor = (kind == Kind::Cpu).then(|| weights(&recording.samples).iter().sum::<i64>());
    let empty = (count == 0 && matches!(kind, Kind::Cpu | Kind::Instructions)).then(|| match recorded.cut {
        Some(why) => format!("{why}, and none had come"),
        None => why_no_samples(recorded.sampled.as_ref(), recorded.exited, &waits),
    });
    if as_json {
        let mut fields = json!({
            "profile": path,
            "kind": kind.name(),
            "samples": count,
            "duration_ms": elapsed.as_millis() as u64,
            "lost": recorded.recording.lost,
            "ended": recorded.end,
        });
        if let Some(processor) = processor {
            fields["processor_ms"] = json!(processor / 1_000_000);
        }
        if let Some(empty) = &empty {
            fields["no_samples"] = json!(empty);
        }
        if let Some(stopped) = stopped {
            fields["stopped"] = json!(stopped);
        }
        crate::cli::print_json("profile", true, fields);
        return Ok(());
    }
    let what = match kind {
        Kind::Cpu if count == 0 => "0 samples".to_string(),
        Kind::Cpu => format!("{count} samples, {} of processor time", amount(processor.unwrap_or(0), "nanoseconds")),
        Kind::Instructions => format!("{count} samples of a million instructions"),
        Kind::Memory => format!("{count} samples of memory"),
        Kind::Tasks => format!("{count} tasks"),
    };
    let mut said = format!("{what}: {}; `tondo profile show {}` shows where", path.display(), path.display());
    if let Some(empty) = &empty {
        said.push_str(&format!("; no sample: {empty}"));
    }
    if let Some(end) = &recorded.end {
        said.push_str(&format!("; {end}"));
    }
    if stopped == Some(false) {
        said.push_str(&format!("; {NOT_STOPPED}"));
    }
    eprintln!("tondo: {said}");
    Ok(())
}

/// Processor time that a sampling every `PERIOD` may give no sample of: the
/// system looks at the process's time only at its ticks, of a thousandth to
/// a hundredth of a second, and only on a thread that runs then. The start
/// of a program that then waits takes a few milliseconds.
const UNSAMPLED: u64 = 10 * PERIOD as u64;

/// Why a profile of the processor took no sample, from what the program's
/// sampling said at its end and whether the program `exited`: first, a
/// program that took too little processor time while it was profiled to be
/// sampled, which waited, as a server with no load or a program that reads
/// its input, and whose tasks show where, or ended; only one that took more
/// and gave no sample says tondo's sampling failed it. `waits` is how to
/// profile its tasks.
fn why_no_samples(sampled: Option<&Value>, exited: bool, waits: &str) -> String {
    let count = |name: &str| sampled.and_then(|s| s[name].as_u64());
    let taken = count("taken_ns");
    if let Some(taken) = taken.filter(|&taken| taken < UNSAMPLED) {
        let taken = amount(taken as i64, "nanoseconds");
        return if exited {
            format!("the program took {taken} of processor time before it ended, too little to be sampled")
        } else {
            format!(
                "the program took {taken} of processor time while it was profiled, too little to be sampled: it \
                 waited; {waits} shows where"
            )
        };
    }
    match (count("rounds"), count("heard"), count("idle")) {
        (Some(0), _, _) if cfg!(target_os = "macos") => {
            "the runtime's sampling thread made no round while the program ran: this is tondo's, not the \
             program's; profile it again, and report it if it repeats"
                .into()
        }
        (_, Some(0), _) => format!(
            "no thread of the program heard the sampling signal while it took {} of processor time: this is \
             tondo's, not the program's; profile it again, and report it if it repeats",
            amount(taken.unwrap_or(0) as i64, "nanoseconds")
        ),
        (_, Some(heard), Some(idle)) if heard == idle => {
            format!("each time the sampling looked, no task of the program was running: it waited; {waits} shows where")
        }
        _ => "the program ended before its first millisecond of processor time".into(),
    }
}

/// How the word that a profile is cut begins, on the error output.
pub(crate) const CUT: &str = "this profile is cut short";

/// What a profile of the tasks says of a program that did not stand still
/// for it.
pub const NOT_STOPPED: &str =
    "the program did not stop within its wait: tasks that were running are shown where the system had them";

/// The processor time each sample of a CPU profile stands for, in
/// nanoseconds: what its thread took since that thread's sample before, as
/// the runtime read its clock (a sample's fifth value); a thread's first,
/// one whose clock did not move or a sample without it, `PERIOD`. A late
/// round of the sampler, or a sample lost, still counts the time that
/// passed.
pub(crate) fn weights(samples: &[observe::Sampled]) -> Vec<i64> {
    let mut before: HashMap<u64, u64> = HashMap::new();
    samples
        .iter()
        .map(|sample| {
            let Some(cpu) = sample.cpu else { return PERIOD };
            match before.insert(sample.thread, cpu) {
                Some(last) if cpu > last => (cpu - last) as i64,
                _ => PERIOD,
            }
        })
        .collect()
}

/// The profile of `kind` of what a program said: the samples of its
/// threads, or the answer it gave to what it was asked, `memory` or
/// `dump`, with the frames they name; and how many samples it has.
pub(crate) fn build(
    kind: Kind,
    program: &str,
    frames: &serde_json::Map<String, Value>,
    labels: &serde_json::Map<String, Value>,
    samples: &[observe::Sampled],
    asked: Option<&Value>,
) -> Result<(Builder, usize), String> {
    let names = Names::new(frames, program);
    let stack = |addresses: &Value| -> Vec<(u64, String, String, i64)> {
        addresses
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .flat_map(|address| {
                let frame = &frames[address];
                let number = u64::from_str_radix(address, 16).unwrap_or(0);
                let file = frame["file"].as_str().unwrap_or_default().to_string();
                let line = frame["line"].as_i64().unwrap_or(0);
                // The calls its code was inlined at, each a frame of its own.
                let inlined = frame["inlined"].as_array().into_iter().flatten().map(move |outer| {
                    let text = |key: &str| outer[key].as_str().unwrap_or_default().to_string();
                    (number, text("function"), text("file"), outer["line"].as_i64().unwrap_or(0))
                });
                std::iter::once((number, names.function(address), file, line)).chain(inlined)
            })
            .collect()
    };
    let add = |builder: &mut Builder, addresses: &Value, values: &[i64], labels: &[(&str, &str)]| {
        let mut frames = stack(addresses);
        // The allocator and its sampling are not where the memory was
        // asked for.
        if kind == Kind::Memory {
            let machinery = |name: &str| ALLOCATOR.iter().any(|prefix| name.starts_with(prefix));
            let asked = frames.iter().position(|(_, function, ..)| !machinery(function)).unwrap_or(0);
            frames.drain(..asked);
        }
        let frames: Vec<Frame> = frames
            .iter()
            .map(|(address, function, file, line)| Frame { address: *address, function, file, line: *line })
            .collect();
        builder.sample(&frames, values, labels);
    };
    match kind {
        Kind::Cpu | Kind::Instructions => {
            let (unit, period) = match kind {
                Kind::Cpu => (("cpu", "nanoseconds"), PERIOD),
                _ => (("instructions", "count"), INSTRUCTIONS),
            };
            let mut builder = Builder::new(program, &[("samples", "count"), unit], unit, period);
            let weights = match kind {
                Kind::Cpu => weights(samples),
                _ => vec![period; samples.len()],
            };
            for (sample, weight) in samples.iter().zip(weights) {
                let thread = sample.thread.to_string();
                // The thread, and the labels of the task that ran.
                let set = labels.get(&sample.labels.to_string()).and_then(Value::as_array).cloned().unwrap_or_default();
                let named: Vec<(String, String)> = set
                    .iter()
                    .filter_map(|pair| Some((pair[0].as_str()?.to_string(), pair[1].as_str()?.to_string())))
                    .collect();
                let mut tags: Vec<(&str, &str)> = vec![("thread", &thread)];
                tags.extend(named.iter().map(|(name, value)| (name.as_str(), value.as_str())));
                add(&mut builder, &sample.stack, &[1, weight], &tags);
            }
            Ok((builder, samples.len()))
        }
        Kind::Memory => {
            let memory = asked.map(|a| a["memory"].clone()).filter(|m| m.is_object()).ok_or(
                "the program said nothing of its memory: it ended before it was asked, or it does not sample it",
            )?;
            let rate = memory["rate"].as_f64().unwrap_or(512.0 * 1024.0);
            let types = [
                ("alloc_objects", "count"),
                ("alloc_space", "bytes"),
                ("inuse_objects", "count"),
                ("inuse_space", "bytes"),
                ("region_objects", "count"),
                ("region_space", "bytes"),
            ];
            let mut builder = Builder::new(program, &types, ("space", "bytes"), rate as i64);
            let samples = memory["samples"].as_array().cloned().unwrap_or_default();
            // What a test or a benchmark allocated has no memory alive.
            builder.default_type(if samples.is_empty() { "alloc_space" } else { "inuse_space" });
            for sample in &samples {
                let size = sample["size"].as_f64().unwrap_or(0.0);
                // A sample stands for 1 / (1 − e^(−size / rate)) allocations.
                let weight = 1.0 / (1.0 - (-size / rate).exp());
                let values = [0, 0, weight.round() as i64, (weight * size).round() as i64, 0, 0];
                add(&mut builder, &sample["stack"], &values, &[]);
            }
            // What each stack allocated, on the heap and in regions.
            let mut allocated = 0;
            for (name, at) in [("allocated", 0), ("region_allocated", 4)] {
                for entry in memory[name].as_array().cloned().unwrap_or_default() {
                    let (objects, bytes) =
                        (entry["objects"].as_f64().unwrap_or(0.0), entry["bytes"].as_f64().unwrap_or(0.0));
                    let mut values = [0; 6];
                    (values[at], values[at + 1]) = (objects.round() as i64, bytes.round() as i64);
                    add(&mut builder, &entry["stack"], &values, &[]);
                    allocated += 1;
                }
            }
            Ok((builder, samples.len() + allocated))
        }
        Kind::Tasks => {
            let dump = asked.filter(|d| d["tasks"].is_array()).ok_or(
                "the program ended before its tasks could be seen: give --duration to profile them while it runs",
            )?;
            let mut builder = Builder::new(program, &[("tasks", "count")], ("tasks", "count"), 1);
            let tasks = dump["tasks"].as_array().cloned().unwrap_or_default();
            for task in &tasks {
                let state = task["state"].as_str().unwrap_or_default().to_string();
                // A task ready that has not run yet has no stack: it is
                // where it was spawned, which its own chain says, so that a
                // backlog of tasks ready to run shows. One that runs and did
                // not stop has none either, and is not there.
                let unrun = state == "ready" && task["stack"].as_array().is_none_or(Vec::is_empty);
                let stack = if unrun { &task["spawned"] } else { &task["stack"] };
                add(&mut builder, stack, &[1], &[("state", &state)]);
            }
            Ok((builder, tasks.len()))
        }
    }
}

// ---------------------------------------------------------------------------
// Reading profiles
// ---------------------------------------------------------------------------

/// A frame as `show` reads it: its function, file and line.
pub type Located = (String, String, i64);

/// A sample as `show` reads it: its frames, its values and its labels.
pub type Sampled = (Vec<Located>, Vec<i64>, Vec<(String, String)>);

/// A profile as `show` reads it.
pub struct Profile {
    pub sample_types: Vec<(String, String)>,
    pub default_type: String,
    /// Each sample's frames, innermost first, as function, file and line,
    /// its values and its labels.
    pub samples: Vec<Sampled>,
    pub duration: i64,
    /// The program the profile is of, and where it was loaded.
    pub program: String,
    pub base: u64,
    /// Where each sample was, by its innermost frame, one past the
    /// instruction it stopped at as the frames after it name the call
    /// before them; and the function whose code that is, the one its
    /// inlined code is in.
    pub at: Vec<(u64, String)>,
}

/// Reads a profile in pprof's format, gzipped or not.
pub fn read(path: &Path) -> Result<Profile, String> {
    let raw = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let bytes = if raw.starts_with(&[0x1f, 0x8b]) {
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(&raw[..])
            .read_to_end(&mut out)
            .map_err(|e| format!("{} is not a gzipped profile: {e}", path.display()))?;
        out
    } else {
        raw
    };
    decode(&bytes).ok_or(format!("{} is not a profile in pprof's format", path.display()))
}

/// The fields of a protobuf message: each number with its integer, or its
/// bytes when it is length-delimited.
fn fields(mut bytes: &[u8]) -> Option<Vec<(u64, u64, &[u8])>> {
    let mut out = Vec::new();
    while !bytes.is_empty() {
        let key = varint(&mut bytes)?;
        let (field, wire) = (key >> 3, key & 7);
        match wire {
            0 => out.push((field, varint(&mut bytes)?, &[][..])),
            1 => {
                let (word, rest) = bytes.split_at_checked(8)?;
                out.push((field, u64::from_le_bytes(word.try_into().ok()?), &[][..]));
                bytes = rest;
            }
            2 => {
                let length = varint(&mut bytes)? as usize;
                let (data, rest) = bytes.split_at_checked(length)?;
                out.push((field, 0, data));
                bytes = rest;
            }
            5 => bytes = bytes.get(4..)?,
            _ => return None,
        }
    }
    Some(out)
}

fn varint(bytes: &mut &[u8]) -> Option<u64> {
    let (mut value, mut shift) = (0u64, 0);
    loop {
        let (&byte, rest) = bytes.split_first()?;
        *bytes = rest;
        value |= ((byte & 0x7f) as u64) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
        shift += 7;
    }
}

/// The integers of a repeated field, packed or not.
fn integers(value: u64, data: &[u8]) -> Vec<u64> {
    if data.is_empty() {
        return vec![value];
    }
    let mut bytes = data;
    let mut out = Vec::new();
    while let Some(value) = varint(&mut bytes) {
        out.push(value);
    }
    out
}

fn decode(bytes: &[u8]) -> Option<Profile> {
    let mut strings: Vec<String> = Vec::new();
    let mut types = Vec::new();
    let mut samples = Vec::new();
    let mut locations: HashMap<u64, Vec<(u64, i64)>> = HashMap::new();
    let mut addresses: HashMap<u64, u64> = HashMap::new();
    let mut functions: HashMap<u64, (u64, u64)> = HashMap::new();
    let (mut duration, mut default_type, mut program, mut base) = (0, 0, 0, 0);
    for (field, value, data) in fields(bytes)? {
        match field {
            1 => {
                let parts = fields(data)?;
                let get = |n| parts.iter().find(|(f, ..)| *f == n).map_or(0, |(_, v, _)| *v);
                types.push((get(1), get(2)));
            }
            2 => {
                let (mut ids, mut values, mut labels) = (Vec::new(), Vec::new(), Vec::new());
                for (field, value, data) in fields(data)? {
                    match field {
                        1 => ids.extend(integers(value, data)),
                        2 => values.extend(integers(value, data).into_iter().map(|v| v as i64)),
                        3 => {
                            let parts = fields(data)?;
                            let get = |n| parts.iter().find(|(f, ..)| *f == n).map_or(0, |(_, v, _)| *v);
                            labels.push((get(1), get(2)));
                        }
                        _ => {}
                    }
                }
                samples.push((ids, values, labels));
            }
            3 => {
                let parts = fields(data)?;
                let get = |n| parts.iter().find(|(f, ..)| *f == n).map_or(0, |(_, v, _)| *v);
                (base, program) = (get(2), get(5));
            }
            4 => {
                let (mut id, mut lines, mut address) = (0, Vec::new(), 0);
                for (field, value, data) in fields(data)? {
                    match field {
                        1 => id = value,
                        3 => address = value,
                        4 => {
                            let parts = fields(data)?;
                            let get = |n| parts.iter().find(|(f, ..)| *f == n).map_or(0, |(_, v, _)| *v);
                            lines.push((get(1), get(2) as i64));
                        }
                        _ => {}
                    }
                }
                locations.insert(id, lines);
                addresses.insert(id, address);
            }
            5 => {
                let parts = fields(data)?;
                let get = |n| parts.iter().find(|(f, ..)| *f == n).map_or(0, |(_, v, _)| *v);
                functions.insert(get(1), (get(2), get(4)));
            }
            6 => strings.push(String::from_utf8_lossy(data).into_owned()),
            10 => duration = value as i64,
            14 => default_type = value,
            _ => {}
        }
    }
    let text = |index: u64| strings.get(index as usize).cloned().unwrap_or_default();
    let sample_types: Vec<(String, String)> = types.iter().map(|&(t, u)| (text(t), text(u))).collect();
    // A frame's inlined calls are locations of the same address after it,
    // the last of them the function whose code it is.
    let at = samples
        .iter()
        .map(|(ids, ..)| {
            let address = |id: &u64| addresses.get(id).copied().unwrap_or(0);
            let Some(first) = ids.first() else { return (0, String::new()) };
            let last = ids.iter().take_while(|id| address(id) == address(first)).last().unwrap_or(first);
            let outer = locations.get(last).and_then(|lines| lines.last()).map_or(0, |&(function, _)| function);
            (address(first), text(functions.get(&outer).map_or(0, |f| f.0)))
        })
        .collect();
    let samples = samples
        .into_iter()
        .map(|(ids, values, labels)| {
            // A location may hold the lines of functions inlined into
            // another, the innermost first.
            let frames = ids
                .iter()
                .flat_map(|id| locations.get(id).cloned().unwrap_or_default())
                .map(|(function, line)| {
                    let (name, file) = functions.get(&function).copied().unwrap_or((0, 0));
                    (text(name), text(file), line)
                })
                .collect();
            let labels = labels.iter().map(|&(key, value)| (text(key), text(value))).collect();
            (frames, values, labels)
        })
        .collect();
    let default_type = match default_type {
        0 => sample_types.last().map(|(t, _)| t.clone()).unwrap_or_default(),
        index => text(index),
    };
    Some(Profile { sample_types, default_type, samples, duration, program: text(program), base, at })
}

/// What takes the most in a profile, by one of its sample types: the
/// total, each function's own (`flat`) and with what it calls (`cum`),
/// and each line's: its own being what the innermost line of the
/// program's code in a stack takes, with the runtime and the standard
/// library it calls, so that it points at the program.
pub struct Hot {
    pub kind: String,
    pub unit: String,
    pub total: i64,
    pub functions: Vec<(String, String, i64, i64)>,
    pub lines: Vec<(String, i64, String, i64, i64)>,
    /// The stacks, outermost first, with their values, for a flame graph.
    pub stacks: Vec<(Vec<String>, i64)>,
    /// What each value of each label took, the largest first; `thread`
    /// aside.
    pub labels: Vec<(String, String, i64)>,
}

pub fn hot(profile: &Profile, kind: Option<&str>) -> Result<Hot, String> {
    let wanted = kind.unwrap_or(&profile.default_type);
    let index = profile.sample_types.iter().position(|(t, _)| t == wanted).ok_or_else(|| {
        let known: Vec<&str> = profile.sample_types.iter().map(|(t, _)| t.as_str()).collect();
        format!("the profile has no `{wanted}`: it has {}", known.join(", "))
    })?;
    let unit = profile.sample_types[index].1.clone();
    let mut total = 0;
    let mut functions: HashMap<(String, String), (i64, i64)> = HashMap::new();
    let mut lines: HashMap<(String, i64), (String, i64, i64)> = HashMap::new();
    let mut stacks: HashMap<Vec<String>, i64> = HashMap::new();
    let mut labeled: HashMap<(String, String), i64> = HashMap::new();
    // Code of no line, as a prologue, has no file: it is in the file of
    // the function of its name, when one function of the profile has it.
    let mut homes: HashMap<&str, Option<&str>> = HashMap::new();
    for (function, file, _) in profile.samples.iter().flat_map(|(frames, ..)| frames).filter(|f| !f.1.is_empty()) {
        let home = homes.entry(function).or_insert(Some(file));
        if *home != Some(file.as_str()) {
            *home = None;
        }
    }
    let home = |function: &str, file: &str| match homes.get(function) {
        Some(Some(home)) if file.is_empty() => home.to_string(),
        _ => file.to_string(),
    };
    for (frames, values, labels) in &profile.samples {
        let value = values.get(index).copied().unwrap_or(0);
        if value == 0 {
            continue;
        }
        total += value;
        for (key, label) in labels.iter().filter(|(key, _)| key != "thread") {
            *labeled.entry((key.clone(), label.clone())).or_default() += value;
        }
        // A sample of no stack counts, where nothing places it.
        if frames.is_empty() {
            let unknown = "<unknown>".to_string();
            let entry = functions.entry((unknown.clone(), String::new())).or_default();
            entry.0 += value;
            entry.1 += value;
            *stacks.entry(vec![unknown]).or_default() += value;
            continue;
        }
        let mut seen_functions = std::collections::HashSet::new();
        let mut seen_lines = std::collections::HashSet::new();
        let located = |(_, file, line): &&(String, String, i64)| *line > 0 && !file.is_empty();
        let own = frames
            .iter()
            .position(|frame| located(&frame) && !frame.1.starts_with("<std>"))
            .or_else(|| frames.iter().position(|frame| located(&frame)));
        for (depth, (function, file, line)) in frames.iter().enumerate() {
            let flat = if depth == 0 { value } else { 0 };
            let key = (function.clone(), home(function, file));
            if seen_functions.insert(key.clone()) {
                let entry = functions.entry(key).or_default();
                entry.0 += flat;
                entry.1 += value;
            } else if depth == 0 {
                functions.entry(key).or_default().0 += flat;
            }
            if *line > 0 && !file.is_empty() && seen_lines.insert((file.clone(), *line)) {
                let entry = lines.entry((file.clone(), *line)).or_insert((function.clone(), 0, 0));
                entry.1 += if own == Some(depth) { value } else { 0 };
                entry.2 += value;
            }
        }
        let names: Vec<String> = frames.iter().rev().map(|(function, ..)| function.clone()).collect();
        *stacks.entry(names).or_default() += value;
    }
    let mut functions: Vec<(String, String, i64, i64)> =
        functions.into_iter().map(|((function, file), (flat, cum))| (function, file, flat, cum)).collect();
    functions.sort_by(|a, b| b.2.cmp(&a.2).then(b.3.cmp(&a.3)).then(a.0.cmp(&b.0)));
    let mut lines: Vec<(String, i64, String, i64, i64)> =
        lines.into_iter().map(|((file, line), (function, flat, cum))| (file, line, function, flat, cum)).collect();
    lines.sort_by(|a, b| b.3.cmp(&a.3).then(b.4.cmp(&a.4)).then(a.0.cmp(&b.0)).then(a.1.cmp(&b.1)));
    let mut stacks: Vec<(Vec<String>, i64)> = stacks.into_iter().collect();
    stacks.sort();
    let mut labels: Vec<(String, String, i64)> = labeled.into_iter().map(|((k, v), total)| (k, v, total)).collect();
    labels.sort_by(|a, b| a.0.cmp(&b.0).then(b.2.cmp(&a.2)).then(a.1.cmp(&b.1)));
    Ok(Hot { kind: wanted.to_string(), unit, total, functions, lines, stacks, labels })
}

/// A value in its unit, as people read it.
pub fn amount(value: i64, unit: &str) -> String {
    let value = value as f64;
    match unit {
        "nanoseconds" => match value {
            v if v >= 1e9 => format!("{:.2}s", v / 1e9),
            v if v >= 1e6 => format!("{:.0}ms", v / 1e6),
            v if v >= 1e3 => format!("{:.0}us", v / 1e3),
            v => format!("{v:.0}ns"),
        },
        "bytes" => match value {
            v if v >= 1024.0 * 1024.0 * 1024.0 => format!("{:.1}GiB", v / (1024.0 * 1024.0 * 1024.0)),
            v if v >= 1024.0 * 1024.0 => format!("{:.1}MiB", v / (1024.0 * 1024.0)),
            v if v >= 1024.0 => format!("{:.1}KiB", v / 1024.0),
            v => format!("{v:.0}B"),
        },
        // Millions, as a profile by instructions counts.
        "count" if value >= 1e9 => format!("{:.2}G", value / 1e9),
        "count" if value >= 1e6 => format!("{:.0}M", value / 1e6),
        _ => format!("{value:.0}"),
    }
}

/// What a release build made of each line of a profiled program, by file
/// and line, as `tondo optimizations` says it.
pub type Remarks = HashMap<(String, i64), Vec<crate::driver::Optimization>>;

/// The remarks of the lines of the program `profile` is of (toolchain
/// 7.15), read from its sources in `base` when they are those its build
/// had, with the build's level of processor; or why its lines get none.
pub fn remarks(profile: &Profile, base: &Path) -> Result<Remarks, String> {
    if profile.program.is_empty() {
        return Err("the profile does not say what program it is of".into());
    }
    let Ok(bytes) = std::fs::read(&profile.program) else {
        return Err(format!("its program, {}, is gone: profile it again to see them", profile.program));
    };
    let roots = crate::roots::Roots::text_in(&bytes).map(|text| crate::roots::Roots::parse(&text));
    let Some((roots, (mode, cpu))) = roots.and_then(|roots| Some((roots.clone(), roots.build?))) else {
        return Err("its program does not say what its sources were, as one built with --no-source-links".into());
    };
    if mode == "debug" {
        return Err("it is of a debug build, which the optimizer leaves as written: profile a release build".into());
    }
    // A build of the tests has their files, which a program's never has.
    let built = &roots.files;
    let tests = built.keys().any(|file| file.ends_with("_test.to") || file.starts_with("tests/"));
    // A program of one file names it as it was given, which its remarks
    // name as `path` is.
    let (path, single) = match built.keys().collect::<Vec<_>>()[..] {
        _ if base.join("tondo.toml").is_file() => (base.to_path_buf(), None),
        [file] if base.join(file).is_file() => (base.join(file), Some(file.clone())),
        // A project without `tondo.toml`: its `main.to`, beside its tests.
        _ if base.join("src/main.to").is_file() || base.join("main.to").is_file() => (base.to_path_buf(), None),
        _ if base == Path::new(".") => {
            return Err("its sources are not here: show it from its project's directory".into());
        }
        _ => return Err(format!("its sources are not in {}", base.display())),
    };
    let analysis = crate::driver::analyzed(&path, tests)?;
    if analysis.program.is_none() {
        return Err("its program does not compile as it is here".into());
    }
    let here = crate::roots::hashes(&analysis.sources);
    if let Some(file) = built.keys().chain(here.keys()).find(|file| built.get(*file) != here.get(*file)) {
        return Err(format!("{file} changed since its build: profile it again to see them"));
    }
    let found = crate::driver::with_cpu(&cpu, || crate::driver::optimizations(&analysis, None, None, None))?;
    let mut remarks = Remarks::new();
    for remark in found {
        let file = single.clone().unwrap_or_else(|| remark.file.clone());
        remarks.entry((file, remark.line as i64)).or_default().push(remark);
    }
    Ok(remarks)
}

/// The source of a line, when its file is here to read, from `base`.
fn source(base: &Path, file: &str, line: i64) -> Option<String> {
    let text = std::fs::read_to_string(base.join(file)).ok()?;
    text.lines().nth(line as usize - 1).map(|l| l.trim().to_string())
}

/// How many remarks a line of a profile shows before it says how many more
/// `tondo optimizations` gives.
const REMARKS: usize = 6;

/// The remarks of a line of a profile of `function`, as text, each on a
/// line of its own after `indent`.
pub fn remarks_text(remarks: &[crate::driver::Optimization], function: &str, indent: &str) -> String {
    let mut out = String::new();
    for remark in remarks.iter().take(REMARKS) {
        let functions = match remark.functions[..] == [function.to_string()] {
            true => String::new(),
            false => format!(" (in {})", remark.functions.join(", ")),
        };
        out.push_str(&format!("{indent}`{}` {}{functions}\n", remark.source, remark.text));
    }
    if remarks.len() > REMARKS {
        out.push_str(&format!("{indent}and {} more, as `tondo optimizations` says\n", remarks.len() - REMARKS));
    }
    out
}

/// What a profile says as data (`tondo-profile-show-0.1/1`): its sample
/// types, the total, the `top` functions and lines, with the source of
/// each line read from `base` and what a release build made of it, and
/// what each label took.
pub fn summary(
    path: &Path,
    profile: &Profile,
    hot: &Hot,
    top: usize,
    base: &Path,
    remarks: &Result<Remarks, String>,
) -> Value {
    let functions: Vec<Value> = hot
        .functions
        .iter()
        .take(top)
        .map(|(function, file, flat, cum)| json!({ "function": function, "file": file, "flat": flat, "cum": cum }))
        .collect();
    let lines: Vec<Value> = hot
        .lines
        .iter()
        .take(top)
        .map(|(file, line, function, flat, cum)| {
            let source = source(base, file, *line);
            let said = remarks.as_ref().ok().and_then(|remarks| remarks.get(&(file.clone(), *line)));
            let said: Vec<Value> = said.into_iter().flatten().map(crate::driver::Optimization::json).collect();
            json!({
                "file": file, "line": line, "function": function, "flat": flat, "cum": cum, "source": source,
                "remarks": said,
            })
        })
        .collect();
    let labels: Vec<Value> =
        hot.labels.iter().map(|(key, value, total)| json!({ "label": key, "value": value, "total": total })).collect();
    json!({
        "profile": path,
        "type": hot.kind,
        "unit": hot.unit,
        "types": profile.sample_types.iter().map(|(t, _)| t.clone()).collect::<Vec<_>>(),
        "total": hot.total,
        "duration_ms": profile.duration / 1_000_000,
        "functions": functions,
        "lines": lines,
        "no_remarks": remarks.as_ref().err(),
        "labels": labels,
    })
}

/// `tondo profile show`: the functions, or with `lines` the lines, that
/// take the most, `top` of them; as JSON; or a flame graph in `html`.
pub fn show(
    path: &Path,
    kind: Option<&str>,
    top: usize,
    lines: bool,
    html: Option<&Path>,
    as_json: bool,
) -> Result<(), String> {
    let profile = read(path)?;
    let hot = hot(&profile, kind)?;
    let percent = |value: i64| if hot.total == 0 { 0.0 } else { value as f64 * 100.0 / hot.total as f64 };
    if let Some(html) = html {
        let page = flame_page(&path.display().to_string(), &hot);
        std::fs::write(html, page).map_err(|e| format!("cannot write {}: {e}", html.display()))?;
    }
    // What the compiler made of each line, for the lines alone.
    let remarks = match as_json || lines {
        true => remarks(&profile, Path::new(".")),
        false => Ok(Remarks::new()),
    };
    if as_json {
        let mut fields = summary(path, &profile, &hot, top, Path::new("."), &remarks);
        fields["html"] = json!(html);
        crate::cli::print_json("profile-show", true, fields);
        return Ok(());
    }
    let over = match profile.duration {
        0 => String::new(),
        nanos => format!(" over {:.2}s", nanos as f64 / 1e9),
    };
    let mut out = format!("{} of {}, {} in all{over}\n", hot.kind, path.display(), amount(hot.total, &hot.unit));
    if lines {
        out.push_str(&format!("{:>9} {:>6} {:>9} {:>6}  line\n", "flat", "flat%", "cum", "cum%"));
        for (file, line, function, flat, cum) in hot.lines.iter().take(top) {
            let text = source(Path::new("."), file, *line).map_or(String::new(), |s| format!("  {s}"));
            out.push_str(&format!(
                "{:>9} {:>5.1}% {:>9} {:>5.1}%  {file}:{line} in {function}{text}\n",
                amount(*flat, &hot.unit),
                percent(*flat),
                amount(*cum, &hot.unit),
                percent(*cum),
            ));
            if let Some(said) = remarks.as_ref().ok().and_then(|remarks| remarks.get(&(file.clone(), *line))) {
                out.push_str(&remarks_text(said, function, &" ".repeat(37)));
            }
        }
        if let Err(why) = &remarks {
            out.push_str(&format!("what the compiler made of each line is not shown: {why}\n"));
        }
    } else {
        out.push_str(&format!("{:>9} {:>6} {:>9} {:>6}  function\n", "flat", "flat%", "cum", "cum%"));
        for (function, file, flat, cum) in hot.functions.iter().take(top) {
            let file = if file.is_empty() { String::new() } else { format!("  {file}") };
            out.push_str(&format!(
                "{:>9} {:>5.1}% {:>9} {:>5.1}%  {function}{file}\n",
                amount(*flat, &hot.unit),
                percent(*flat),
                amount(*cum, &hot.unit),
                percent(*cum),
            ));
        }
    }
    if !hot.labels.is_empty() {
        out.push_str("by label:\n");
        for (key, value, total) in &hot.labels {
            out.push_str(&format!("{:>9} {:>5.1}%  {key}={value}\n", amount(*total, &hot.unit), percent(*total)));
        }
    }
    if let Some(html) = html {
        out.push_str(&format!("the flame graph is in {}\n", html.display()));
    }
    print!("{out}");
    Ok(())
}

/// The instructions of a function of the profiled program, with what each
/// took as the innermost frame of the samples (toolchain 7.15): its
/// offset, its text, what it took, and the place of the program its
/// samples were at.
pub struct Annotated {
    pub function: String,
    pub unit: String,
    /// What the function took, and what the whole profile did.
    pub took: i64,
    pub total: i64,
    pub instructions: Vec<Instruction>,
}

/// An instruction's offset in its function, its text, what it took, and
/// the place of the program its samples were at.
pub type Instruction = (u64, String, i64, Option<(String, i64)>);

/// Where a sample of a function was, what it took, and its line.
type Hit = (u64, i64, Option<(String, i64)>);

/// The function of the profiled program `function` names, or the one whose
/// own code took the most, decoded from the program's file, each
/// instruction with what the samples that were there took. The file must
/// be the one that ran.
pub fn annotate(profile: &Profile, kind: Option<&str>, function: Option<&str>) -> Result<Annotated, String> {
    use object::{Object, ObjectSection, ObjectSegment, ObjectSymbol};
    let wanted = kind.unwrap_or(&profile.default_type);
    let index =
        profile.sample_types.iter().position(|(t, _)| t == wanted).ok_or(format!("the profile has no `{wanted}`"))?;
    let unit = profile.sample_types[index].1.clone();
    let value = |sample: &Sampled| sample.1.get(index).copied().unwrap_or(0);
    let total: i64 = profile.samples.iter().map(value).sum();
    // What each function's own code took.
    let mut own: HashMap<&str, i64> = HashMap::new();
    for (sample, (_, name)) in profile.samples.iter().zip(&profile.at) {
        *own.entry(name.as_str()).or_default() += value(sample);
    }
    let name = match function {
        Some(asked) if own.contains_key(asked) => asked.to_string(),
        Some(asked) => own
            .iter()
            .filter(|(name, _)| name.contains(asked))
            .max_by_key(|(_, took)| **took)
            .map(|(name, _)| name.to_string())
            .ok_or(format!("no sample of the profile is in a function named `{asked}`"))?,
        None => own
            .iter()
            .max_by_key(|(_, took)| **took)
            .map(|(name, _)| name.to_string())
            .ok_or("the profile has no samples")?,
    };
    if profile.program.is_empty() || profile.base == 0 {
        return Err("the profile does not say where its program was loaded: profile it again with this tondo".into());
    }
    let bytes = std::fs::read(&profile.program)
        .map_err(|e| format!("cannot read the program the profile is of, {}: {e}", profile.program))?;
    let file = object::File::parse(&*bytes).map_err(|e| format!("{} is not a program: {e}", profile.program))?;
    // Where the file's first byte is in its own addresses: the segment that
    // holds it, not one that starts there with nothing of the file, as
    // macOS's `__PAGEZERO`.
    let image = file.segments().find(|s| s.file_range().0 == 0 && s.file_range().1 > 0).map_or(0, |s| s.address());
    // The instruction a sample stopped at is one before what it keeps.
    let address = |at: u64| at.wrapping_sub(1).wrapping_sub(profile.base).wrapping_add(image);
    // Where each of the function's samples was, what it took, its line.
    let samples: Vec<Hit> = profile
        .samples
        .iter()
        .zip(&profile.at)
        .filter(|(_, (_, function))| *function == name)
        .map(|(sample, &(at, _))| {
            let line =
                sample.0.first().filter(|(_, file, _)| !file.is_empty()).map(|(_, file, line)| (file.clone(), *line));
            (address(at), value(sample), line)
        })
        .collect();
    let hottest = samples.iter().max_by_key(|s| s.1).map(|s| s.0).ok_or("no sample is in that function")?;
    // The symbol the hottest sample is in, and where the next one starts.
    let mut symbols: Vec<(u64, u64)> = file
        .symbols()
        .filter(|s| s.kind() == object::SymbolKind::Text && s.address() != 0)
        .map(|s| (s.address(), s.size()))
        .collect();
    symbols.sort();
    let at = symbols.partition_point(|&(start, _)| start <= hottest).checked_sub(1).ok_or(format!(
        "{} has no symbol where `{name}` is: was it stripped, or built again since?",
        profile.program
    ))?;
    let (start, size) = symbols[at];
    let end = match size {
        0 => symbols.get(at + 1).map_or(start, |next| next.0),
        size => start + size,
    };
    let section = file
        .sections()
        .find(|s| s.address() <= start && end <= s.address() + s.size())
        .ok_or(format!("{} has no code where `{name}` is", profile.program))?;
    let data = section.data().map_err(|e| e.to_string())?;
    let code = &data[(start - section.address()) as usize..(end - section.address()) as usize];
    let instructions = crate::disassembly::decode(code)
        .into_iter()
        .map(|(offset, _, text)| {
            let here = start + offset as u64;
            let took = samples.iter().filter(|s| s.0 == here).map(|s| s.1).sum();
            let line = samples.iter().find(|s| s.0 == here).and_then(|s| s.2.clone());
            (offset as u64, text, took, line)
        })
        .collect();
    let took = samples.iter().map(|s| s.1).sum();
    Ok(Annotated { function: name, unit, took, total, instructions })
}

impl Annotated {
    /// As `tondo profile show --asm` writes it: each instruction, what it
    /// took of the function, and the line its samples were at.
    pub fn text(&self) -> String {
        let share = |value: i64, of: i64| if of == 0 { 0.0 } else { value as f64 * 100.0 / of as f64 };
        let mut out = format!(
            "{}, {} of {} ({:.1}%), by instruction:\n",
            self.function,
            amount(self.took, &self.unit),
            amount(self.total, &self.unit),
            share(self.took, self.total)
        );
        for (offset, text, took, line) in &self.instructions {
            let took = match *took {
                0 => String::new(),
                took => format!("{:.1}%", share(took, self.took)),
            };
            let line = line.as_ref().map_or(String::new(), |(file, line)| format!("  {file}:{line}"));
            out.push_str(&format!("  {took:>6}  {offset:>5x}  {text}{line}\n"));
        }
        out
    }

    /// As data (toolchain 7.12).
    pub fn json(&self) -> Value {
        let instructions: Vec<Value> = self
            .instructions
            .iter()
            .map(|(offset, text, took, line)| {
                let (file, line) = line.clone().map_or((None, None), |(file, line)| (Some(file), Some(line)));
                json!({ "offset": offset, "instruction": text, "value": took, "file": file, "line": line })
            })
            .collect();
        json!({
            "function": self.function, "unit": self.unit, "value": self.took, "total": self.total,
            "instructions": instructions,
        })
    }
}

pub(crate) fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// A node of the tree of calls: its value and its children, by name.
#[derive(Default)]
struct Node {
    value: i64,
    children: Vec<(String, Node)>,
}

/// The boxes of a flame graph as they are drawn: the total, the unit, the
/// functions of Tondo code, how deep it got, and the boxes so far, each
/// level's height to fill in once the depth is known.
struct Drawing<'a> {
    total: i64,
    unit: &'a str,
    compiled: std::collections::HashSet<&'a str>,
    depth: usize,
    out: String,
}

impl Drawing<'_> {
    /// Each box an `svg` of its own, placed and sized in percents of the
    /// width, which clips its name to it.
    fn draw(&mut self, node: &Node, x: f64, level: usize) {
        let mut at = x;
        for (name, child) in &node.children {
            let w = child.value as f64 * 100.0 / self.total.max(1) as f64;
            if w >= 0.05 {
                self.depth = self.depth.max(level + 1);
                // Tondo's code warm, the runtime's and the system's grey.
                let hue = name.bytes().fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32)) % 40;
                let fill = match self.compiled.contains(name.as_str()) {
                    true => format!("hsl({},80%,62%)", 10 + hue),
                    false => format!("hsl(215,{}%,72%)", 8 + hue / 4),
                };
                self.out.push_str(&format!(
                    "<svg x=\"{at:.3}%\" y=\"{{Y{level}}}\" width=\"{w:.3}%\" height=\"17\"><title>{} — {} ({w:.1}%)</title><rect width=\"100%\" height=\"100%\" fill=\"{fill}\"/><text x=\"4\" y=\"12.5\">{}</text></svg>\n",
                    escape(name),
                    amount(child.value, self.unit),
                    escape(name),
                ));
                self.draw(child, at, level + 1);
            }
            at += w;
        }
    }
}

/// A flame graph of the stacks in one HTML page without scripts: each
/// function a box as wide as its share, above what called it; its title
/// says how much. Its colors are the editor's in VS Code, or light or
/// dark as the system's.
pub fn flame_page(title: &str, hot: &Hot) -> String {
    let mut root = Node::default();
    for (stack, value) in &hot.stacks {
        root.value += value;
        let mut node = &mut root;
        for name in stack {
            let at = match node.children.iter().position(|(n, _)| n == name) {
                Some(at) => at,
                None => {
                    node.children.push((name.clone(), Node::default()));
                    node.children.len() - 1
                }
            };
            node = &mut node.children[at].1;
            node.value += value;
        }
    }
    let row = 18.0;
    let compiled = hot.functions.iter().filter(|(_, file, ..)| !file.is_empty()).map(|(f, ..)| f.as_str()).collect();
    let mut drawing = Drawing { total: root.value, unit: &hot.unit, compiled, depth: 0, out: String::new() };
    drawing.draw(&root, 0.0, 0);
    let (depth, mut boxes) = (drawing.depth, drawing.out);
    // Callers at the bottom, as flame graphs are read.
    let height = depth as f64 * row;
    for level in 0..depth {
        let y = height - (level + 1) as f64 * row;
        boxes = boxes.replace(&format!("{{Y{level}}}"), &format!("{y:.1}"));
    }
    let percent = |value: i64| if hot.total == 0 { 0.0 } else { value as f64 * 100.0 / hot.total as f64 };
    let mut rows = String::new();
    for (function, file, flat, cum) in hot.functions.iter().take(30) {
        rows.push_str(&format!(
            "<tr><td class=\"n\">{}</td><td class=\"n\">{:.1}%</td><td class=\"n\">{}</td><td class=\"n\">{:.1}%</td><td><code>{}</code> <span class=\"muted\">{}</span></td></tr>\n",
            amount(*flat, &hot.unit), percent(*flat), amount(*cum, &hot.unit), percent(*cum), escape(function), escape(file)
        ));
    }
    let name = title.rsplit(['/', '\\']).next().unwrap_or(title);
    format!(
        "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><title>{name}</title><style>\
:root{{--fg:#1f2328;--bg:#fff;--muted:#59636e;--line:#d0d7de;--code:#eff1f3}}\
@media (prefers-color-scheme:dark){{:root{{--fg:#e6edf3;--bg:#0d1117;--muted:#9198a1;--line:#3d444d;--code:#262c36}}}}\
body{{font:13px/1.5 var(--vscode-font-family,system-ui,sans-serif);margin:1.5rem;color:var(--vscode-foreground,var(--fg));background:var(--vscode-editor-background,var(--bg))}}\
h1{{font-size:1.25rem;margin:0}}h2{{font-size:1rem;margin:1.5rem 0 .5rem}}\
.muted{{color:var(--vscode-descriptionForeground,var(--muted))}}.path{{font-size:12px;word-break:break-all;margin:.1rem 0 1rem}}\
svg{{display:block;width:100%}}svg rect{{stroke:var(--vscode-editor-background,var(--bg));stroke-width:1}}\
svg text{{font:11px var(--vscode-editor-font-family,ui-monospace,monospace);fill:#1b1b1b;pointer-events:none}}\
table{{border-collapse:collapse}}th{{text-align:left;font-weight:600}}\
td,th{{padding:.2rem .6rem;border-bottom:1px solid var(--vscode-panel-border,var(--line))}}td.n{{text-align:right;font-variant-numeric:tabular-nums;white-space:nowrap}}\
code{{font-family:var(--vscode-editor-font-family,ui-monospace,monospace);background:var(--vscode-textCodeBlock-background,var(--code));padding:0 .3em;border-radius:3px}}\
</style></head><body>\n<h1>{} profile, {} in all</h1>\n<p class=\"muted path\">{title}</p>\n\
<p class=\"muted\">Each box is a function, as wide as its share, above what called it; hover it for how much. Tondo's code is warm, the runtime's and the system's grey.</p>\n\
<svg height=\"{height:.0}\" role=\"img\">\n{boxes}</svg>\n<h2>Functions</h2>\n<table><tr><th>flat</th><th>flat%</th><th>cum</th><th>cum%</th><th>function</th></tr>\n{rows}</table>\n</body></html>\n",
        escape(&hot.kind),
        amount(hot.total, &hot.unit),
        name = escape(name),
        title = escape(title),
    )
}

#[cfg(test)]
mod tests {
    /// A program that took too little processor time to be sampled waited,
    /// or ended; only one that took more and was never signalled is
    /// tondo's.
    #[test]
    fn says_why_a_cpu_profile_has_no_sample() {
        let sampled = |taken: u64| serde_json::json!({"rounds": 1, "heard": 0, "idle": 0, "taken_ns": taken});
        let why = |taken, exited| why_no_samples(Some(&sampled(taken)), exited, "`tasks`");
        assert_eq!(
            why(2_700_000, false),
            "the program took 3ms of processor time while it was profiled, too little to be sampled: it waited; \
             `tasks` shows where"
        );
        assert_eq!(
            why(400_000, true),
            "the program took 400us of processor time before it ended, too little to be sampled"
        );
        assert!(
            why(50_000_000, false).starts_with("no thread of the program heard the sampling signal while it took 50ms")
        );
    }

    /// A sample with its thread's clock weighs what its thread took since
    /// that thread's sample before; one without, as a profile taken before
    /// the clock was kept, weighs a millisecond, so that its numbers do not
    /// change; and a thread's first sample weighs a millisecond too.
    #[test]
    fn weighs_samples_by_their_threads_clock_or_a_millisecond() {
        let with = [json!([0, 1, [], 0, 5_000_000]), json!([1, 2, [], 0, 9_000_000]), json!([2, 1, [], 0, 13_000_000])];
        let weights = |samples: &[Value]| {
            let mut taken = observe::Samples::default();
            samples.iter().for_each(|sample| taken.add(&mut sample.clone()));
            weights(&taken)
        };
        assert_eq!(weights(&with), [PERIOD, PERIOD, 8_000_000]);
        let without = [json!([0, 1, [], 0]), json!([1, 1, [], 0]), json!([2, 2, [], 0])];
        assert_eq!(weights(&without), [PERIOD, PERIOD, PERIOD]);
    }

    use super::*;

    #[test]
    fn reads_what_it_writes() {
        let mut builder =
            Builder::new("app", &[("samples", "count"), ("cpu", "nanoseconds")], ("cpu", "nanoseconds"), PERIOD);
        let frame = |address, function, line| Frame { address, function, file: "src/main.to", line };
        builder.sample(&[frame(0x10, "parse", 4), frame(0x20, "main", 9)], &[1, PERIOD], &[("thread", "1")]);
        builder.sample(&[frame(0x10, "parse", 4), frame(0x20, "main", 9)], &[1, PERIOD], &[]);
        builder.sample(&[frame(0x30, "main", 10)], &[1, PERIOD], &[]);
        let path = std::env::temp_dir().join(format!("tondo-profile-test-{}.pprof", std::process::id()));
        std::fs::write(&path, builder.finish(0, 3 * PERIOD)).unwrap();
        let read = read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(read.default_type, "cpu");
        let hot = hot(&read, None).unwrap();
        assert_eq!(hot.total, 3 * PERIOD);
        let functions: Vec<(&str, i64, i64)> =
            hot.functions.iter().map(|(f, _, flat, cum)| (f.as_str(), *flat, *cum)).collect();
        assert_eq!(functions, [("parse", 2 * PERIOD, 2 * PERIOD), ("main", PERIOD, 3 * PERIOD)]);
        let lines: Vec<(i64, i64, i64)> =
            hot.lines.iter().map(|(_, line, _, flat, cum)| (*line, *flat, *cum)).collect();
        assert_eq!(lines, [(4, 2 * PERIOD, 2 * PERIOD), (10, PERIOD, PERIOD), (9, 0, 2 * PERIOD)]);
        assert_eq!(amount(2 * PERIOD, "nanoseconds"), "2ms");
        let page = flame_page("cpu", &hot);
        assert!(page.contains("<title>parse — 2ms (66.7%)</title>") && !page.contains("<script"), "{page}");
    }

    /// A task that has not run yet, which has no stack, is where it was
    /// spawned, so that a backlog of tasks ready to run shows.
    #[test]
    fn a_task_not_run_yet_is_where_it_was_spawned() {
        let frames: serde_json::Map<String, Value> = serde_json::from_value(json!({
            "10": { "function": "main", "file": "src/main.to", "line": 5 },
            "20": { "function": "main", "file": "src/main.to", "line": 3 },
        }))
        .unwrap();
        let dump = json!({ "tasks": [
            { "state": "waits", "stack": ["10"], "spawned": [] },
            { "state": "ready", "stack": [], "spawned": ["20"] },
            { "state": "runs", "stack": [], "spawned": ["20"] },
        ] });
        let (builder, count) = build(Kind::Tasks, "app", &frames, &serde_json::Map::new(), &[], Some(&dump)).unwrap();
        assert_eq!(count, 3);
        let path = std::env::temp_dir().join(format!("tondo-tasks-test-{}.pprof", std::process::id()));
        std::fs::write(&path, builder.finish(0, 0)).unwrap();
        let read = read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let hot = hot(&read, None).unwrap();
        let mut lines: Vec<(i64, i64)> = hot.lines.iter().map(|(_, line, _, flat, _)| (*line, *flat)).collect();
        lines.sort_unstable();
        assert_eq!(lines, [(3, 1), (5, 1)]);
    }

    /// Code of no line, as a function's prologue, counts as its function's.
    #[test]
    fn code_of_no_line_is_its_functions() {
        let mut builder =
            Builder::new("app", &[("samples", "count"), ("cpu", "nanoseconds")], ("cpu", "nanoseconds"), PERIOD);
        let main = || Frame { address: 0x20, function: "main", file: "src/main.to", line: 9 };
        builder.sample(
            &[Frame { address: 0x10, function: "fib", file: "src/main.to", line: 4 }, main()],
            &[1, PERIOD],
            &[],
        );
        builder.sample(&[Frame { address: 0x30, function: "fib", file: "", line: 0 }, main()], &[1, PERIOD], &[]);
        let path = std::env::temp_dir().join(format!("tondo-profile-prologue-{}.pprof", std::process::id()));
        std::fs::write(&path, builder.finish(0, 2 * PERIOD)).unwrap();
        let read = read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let functions: Vec<(String, String, i64)> =
            hot(&read, None).unwrap().functions.into_iter().map(|(f, file, flat, _)| (f, file, flat)).collect();
        assert_eq!(functions[0], ("fib".to_string(), "src/main.to".to_string(), 2 * PERIOD));
        assert_eq!(functions.len(), 2);
    }

    /// A sample of no stack, as one of a thread whose stack the sampler
    /// did not know, counts in the total, as `<unknown>`: a profile adds up
    /// to what was measured.
    #[test]
    fn a_sample_of_no_stack_counts_as_unknown() {
        let mut builder =
            Builder::new("app", &[("alloc_objects", "count"), ("alloc_space", "bytes")], ("space", "bytes"), 1);
        builder.sample(&[Frame { address: 0x10, function: "main", file: "src/main.to", line: 4 }], &[1, 32], &[]);
        builder.sample(&[], &[1, 16], &[]);
        let path = std::env::temp_dir().join(format!("tondo-profile-unknown-{}.pprof", std::process::id()));
        std::fs::write(&path, builder.finish(0, 0)).unwrap();
        let read = read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let hot = hot(&read, Some("alloc_space")).unwrap();
        assert_eq!(hot.total, 48);
        let functions: Vec<(&str, i64, i64)> =
            hot.functions.iter().map(|(f, _, flat, cum)| (f.as_str(), *flat, *cum)).collect();
        assert_eq!(functions, [("main", 32, 32), ("<unknown>", 16, 16)]);
        assert_eq!(hot.stacks, [(vec!["<unknown>".to_string()], 16), (vec!["main".to_string()], 32)]);
    }
}
