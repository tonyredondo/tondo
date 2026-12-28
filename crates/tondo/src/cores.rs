//! A core the system wrote of a program, on Linux or macOS, read as a dump
//! (toolchain 7.5): the signal that ended it, and where each of its tasks and threads
//! was, by the trace table of the program's executable, and the values in
//! its frames, by the shape of each type the build keeps. A core is the
//! memory of a process with no runtime left to ask: what only the program's
//! code can show, as a closure, and counters, are not read.

use crate::roots::Roots;
use crate::text_layout;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

/// What starts the trace table in a program's data, as the runtime's
/// `trace::Table`.
pub const MAGIC: &[u8; 16] = b"TONDOTRACE1\n\0\0\0\0";

/// What a Mach-O file starts with, 64 bits, little-endian.
const MACH_O: [u8; 4] = [0xcf, 0xfa, 0xed, 0xfe];
const MACH_ARM64: u32 = 0x0100_000c;
const MACH_X86_64: u32 = 0x0100_0007;
const MACH_SEGMENT: u32 = 0x19;
const MACH_THREAD: u32 = 4;

type Commands = Vec<(u32, Vec<u8>)>;

/// The load commands of a Mach-O file, by a reader of it: each one's kind
/// and bytes, and its processor, by the number ELF gives it.
fn mach_commands(header: &[u8], read: impl Fn(u64, usize) -> Option<Vec<u8>>) -> Option<(u16, Commands)> {
    let machine = match u32_at(header, 4)? {
        MACH_ARM64 => 183,
        MACH_X86_64 => 62,
        _ => return None,
    };
    let (count, size) = (u32_at(header, 16)? as usize, u32_at(header, 20)? as usize);
    let bytes = read(32, size)?;
    let (mut at, mut commands) = (0, Vec::with_capacity(count));
    for _ in 0..count {
        let (kind, length) = (u32_at(&bytes, at)?, u32_at(&bytes, at + 4)? as usize);
        commands.push((kind, bytes.get(at..at + length)?.to_vec()));
        at += length;
    }
    Some((machine, commands))
}

/// A segment of a load command.
fn mach_segment(command: &[u8]) -> Option<Segment> {
    Some(Segment { address: u64_at(command, 24)?, offset: u64_at(command, 40)?, size: u64_at(command, 48)? })
}

/// The threads and memory of a core of macOS.
fn mach_core(header: &[u8], read: impl Fn(u64, usize) -> Option<Vec<u8>>) -> Option<(u16, Notes, Vec<Segment>)> {
    if u32_at(header, 12)? != 4 {
        return None;
    }
    let (machine, commands) = mach_commands(header, read)?;
    let (mut found, mut kept) = (Notes::default(), Vec::new());
    for (kind, command) in &commands {
        match *kind {
            MACH_SEGMENT => kept.extend(mach_segment(command)),
            MACH_THREAD => {
                // Threads have no number here, and tasks count from one.
                let id = 1_000_000 + found.threads.len() as u32;
                found.threads.extend(mach_thread(command, machine, id));
            }
            _ => {}
        }
    }
    Some((machine, found, kept))
}

/// The state of a thread, of those a command holds, as Mach-O says it.
fn mach_thread(command: &[u8], machine: u16, id: u32) -> Option<Thread> {
    let mut at = 8;
    while at + 8 <= command.len() {
        let (flavor, count) = (u32_at(command, at)?, u32_at(command, at + 4)? as usize);
        let state = command.get(at + 8..at + 8 + count * 4)?;
        at += 8 + count * 4;
        let word = |index: usize| u64_at(state, index * 8);
        let mut registers = [None; 32];
        match (machine, flavor) {
            (183, 6) => {
                (0..31).for_each(|number| registers[number] = word(number));
                return Some(Thread {
                    id,
                    pc: word(32)?,
                    sp: word(31)?,
                    fp: word(29)?,
                    link: word(30),
                    registers,
                    left: None,
                });
            }
            (62, 4) => {
                let order = [0, 3, 2, 1, 5, 4, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
                order.iter().enumerate().for_each(|(index, &number)| registers[number] = word(index));
                return Some(Thread {
                    id,
                    pc: word(16)?,
                    sp: word(7)?,
                    fp: word(6)?,
                    link: None,
                    registers,
                    left: None,
                });
            }
            _ => {}
        }
    }
    None
}

/// The processor and segments of an executable of macOS.
fn mach_program(bytes: &[u8]) -> Option<(u16, Vec<Segment>)> {
    if !bytes.starts_with(&MACH_O) {
        return None;
    }
    let read = |at: u64, length: usize| bytes.get(at as usize..at as usize + length).map(<[u8]>::to_vec);
    let (machine, commands) = mach_commands(bytes, read)?;
    let segments = commands.iter().filter(|(kind, _)| *kind == MACH_SEGMENT);
    Some((machine, segments.filter_map(|(_, command)| mach_segment(command)).collect()))
}

/// What starts a live task in memory, as the runtime's `tasks::Task`, and
/// where its stack pointer, number, state and whether it is the main task
/// are from there.
const TASK: u64 = u64::from_le_bytes(*b"TONDOTSK");
const TASK_FIELDS: usize = 40;
const PARKED: u8 = 2;

/// What starts the events in memory, as the runtime's `events::Text`: how
/// much it wrote, and that many bytes of a ring of `EVENTS`.
const EVENTS_MARK: &[u8; 16] = b"TONDOEVENTS1\n\0\0\0";
const EVENTS: usize = 1 << 16;

/// What starts the text of the bindings of a build without probes
/// (`codegen::dump_table`), in a string of the runtime: its length is two
/// words before, and what is shown of a string is at most `SHOWN` long.
pub const BINDINGS: &str = "TONDOBINDINGS1\n";
/// What starts the same text deflated, as a build writes it now: the mark,
/// then the rest of the text compressed, which only a dump reads.
pub const DEFLATED: &str = "TONDOBINDINGS3\n";
/// What an older build deflated it after, which did not say from where in the
/// code on a register is saved: one that reads only that would show the values
/// of this one wrong, and finds none.
const DEFLATED_2: &str = "TONDOBINDINGS2\n";

/// The text of a table of bindings, from its bytes: as it is, or inflated
/// after `DEFLATED`, or the mark before it.
pub fn table_text(bytes: &[u8]) -> String {
    match [DEFLATED, DEFLATED_2].iter().find_map(|mark| bytes.strip_prefix(mark.as_bytes())) {
        Some(deflated) => {
            use std::io::Read;
            let mut text = String::from(BINDINGS);
            let _ = flate2::read::DeflateDecoder::new(deflated).read_to_string(&mut text);
            text
        }
        None => String::from_utf8_lossy(bytes).into_owned(),
    }
}
const ARRAY_HEADER: u64 = 32;
/// Where a `MapObject` has its entries.
const MAP_ENTRIES: u64 = 24;
const SHOWN: u64 = 4096;

/// The longest stack a dump keeps.
const FRAMES: usize = 256;
const CALL: usize = 24;
const RECORD: usize = 24;

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
}

/// A segment of an ELF file: where it goes in memory, where it is in the
/// file and how much of it the file holds.
#[derive(Clone, Copy)]
struct Segment {
    address: u64,
    offset: u64,
    size: u64,
}

/// The segments of a type in the ELF header `header` starts with.
fn segments(header: &[u8], read: impl Fn(u64, usize) -> Option<Vec<u8>>, kind: u32) -> Option<Vec<Segment>> {
    let (at, size, count) = (u64_at(header, 0x20)?, u16_at(header, 0x36)? as u64, u16_at(header, 0x38)? as u64);
    let table = read(at, (size * count) as usize)?;
    let mut found = Vec::new();
    for entry in (0..count as usize).map(|index| index * size as usize) {
        if u32_at(&table, entry)? == kind {
            let (offset, address) = (u64_at(&table, entry + 8)?, u64_at(&table, entry + 16)?);
            found.push(Segment { address, offset, size: u64_at(&table, entry + 32)? });
        }
    }
    Some(found)
}

/// A thread as the core has it.
struct Thread {
    id: u32,
    pc: u64,
    sp: u64,
    fp: u64,
    /// Where a call on aarch64 leaves its return address.
    link: Option<u64>,
    /// Its registers, by their DWARF numbers.
    registers: [Option<u64>; 32],
    /// What the tables say of the runtime's code it is in.
    left: Option<Left>,
}

/// A file mapped into the process: its addresses, where they are in it,
/// and its path.
struct Mapped {
    start: u64,
    end: u64,
    offset: u64,
    path: String,
}

/// What the notes of a core say.
#[derive(Default)]
struct Notes {
    threads: Vec<Thread>,
    signal: u32,
    code: i32,
    address: u64,
    entry: u64,
    files: Vec<Mapped>,
    command: String,
}

/// The notes in `bytes`, for a machine of ELF number `machine`.
fn notes(bytes: &[u8], machine: u16, found: &mut Notes) -> Option<()> {
    let mut at = 0;
    while at + 12 <= bytes.len() {
        let (name, size, kind) = (u32_at(bytes, at)? as usize, u32_at(bytes, at + 4)? as usize, u32_at(bytes, at + 8)?);
        let start = at + 12 + name.next_multiple_of(4);
        let note = bytes.get(start..start + size)?;
        at = start + size.next_multiple_of(4);
        match kind {
            1 => {
                let register = |index: usize| u64_at(note, 112 + index * 8);
                let id = u32_at(note, 32)?;
                // Not all that write cores say the signal elsewhere.
                if found.threads.is_empty() {
                    found.signal = u16_at(note, 12)? as u32;
                }
                let mut registers = [None; 32];
                if machine == 62 {
                    let order = [10, 12, 11, 5, 13, 14, 4, 9, 8, 7, 6, 3, 2, 1, 0];
                    let numbers = [0, 1, 2, 3, 4, 5, 6, 8, 9, 10, 11, 12, 13, 14, 15];
                    numbers.iter().zip(order).for_each(|(&number, index)| registers[number] = register(index));
                } else {
                    (0..31).for_each(|number| registers[number] = register(number));
                }
                found.threads.push(match machine {
                    62 => Thread {
                        id,
                        pc: register(16)?,
                        sp: register(19)?,
                        fp: register(4)?,
                        link: None,
                        registers,
                        left: None,
                    },
                    _ => Thread {
                        id,
                        pc: register(32)?,
                        sp: register(31)?,
                        fp: register(29)?,
                        link: register(30),
                        registers,
                        left: None,
                    },
                });
            }
            3 => {
                let text = note.get(56..136)?;
                let end = text.iter().position(|&b| b == 0).unwrap_or(text.len());
                found.command = String::from_utf8_lossy(&text[..end]).trim().to_string();
            }
            6 => {
                let pairs = note.as_chunks::<16>().0.iter();
                let pairs = pairs.filter_map(|pair| Some((u64_at(pair, 0)?, u64_at(pair, 8)?)));
                found.entry = pairs.into_iter().find(|&(key, _)| key == 9).map_or(0, |(_, value)| value);
            }
            0x4649_4c45 => {
                let (count, page) = (u64_at(note, 0)? as usize, u64_at(note, 8)?);
                let mut names = note.get(16 + count * 24..)?.split(|&b| b == 0);
                for entry in (0..count).map(|index| 16 + index * 24) {
                    found.files.push(Mapped {
                        start: u64_at(note, entry)?,
                        end: u64_at(note, entry + 8)?,
                        offset: u64_at(note, entry + 16)? * page,
                        path: String::from_utf8_lossy(names.next()?).into_owned(),
                    });
                }
            }
            0x5349_4749 => {
                found.signal = u32_at(note, 0)?;
                found.code = u32_at(note, 8)? as i32;
                found.address = u64_at(note, 16)?;
            }
            _ => {}
        }
    }
    Some(())
}

/// The memory of the process: what the core kept, and what it did not
/// because it is in the executable, placed `bias` from where the file says.
struct Memory<'a> {
    core: &'a std::fs::File,
    kept: Vec<Segment>,
    program: &'a [u8],
    loads: Vec<Segment>,
    bias: u64,
}

impl<'a> Memory<'a> {
    /// Reads from `at` into `into` as far as one segment goes: how far.
    fn piece(&self, at: u64, into: &mut [u8]) -> Option<usize> {
        if let Some(kept) = self.kept.iter().find(|s| s.address <= at && at < s.address + s.size) {
            let length = into.len().min((kept.address + kept.size - at) as usize);
            self.core.read_exact_at(&mut into[..length], kept.offset + at - kept.address).ok()?;
            return Some(length);
        }
        let file = self.in_program(at.wrapping_sub(self.bias))?;
        let length = into.len().min(file.len());
        into[..length].copy_from_slice(&file[..length]);
        Some(length)
    }

    fn read(&self, mut at: u64, length: usize) -> Option<Vec<u8>> {
        let mut bytes = vec![0; length];
        let mut done = 0;
        while done < length {
            let got = self.piece(at, &mut bytes[done..])?;
            done += got;
            at += got as u64;
        }
        Some(bytes)
    }

    fn word(&self, at: u64) -> Option<u64> {
        u64_at(&self.read(at, 8)?, 0)
    }

    /// What the executable has from a linked address to the end of its
    /// segment.
    fn in_program(&self, at: u64) -> Option<&'a [u8]> {
        let load = self.loads.iter().find(|s| s.address <= at && at < s.address + s.size)?;
        self.program.get((load.offset + at - load.address) as usize..(load.offset + load.size) as usize)
    }
}

/// The trace table of the program, as `trace` reads it in the runtime.
struct Code<'a> {
    /// Each function: its code and size, where its entry is, and its number.
    functions: Vec<(u64, u32, u32, usize)>,
    blob: &'a [u8],
    files: usize,
    /// Where the static objects a dump shows as constants are named.
    words: Option<u64>,
}

impl<'a> Code<'a> {
    fn of(memory: &Memory<'a>) -> Option<Code<'a>> {
        let found = memory.program.windows(MAGIC.len()).position(|window| window == MAGIC)? as u64;
        let load = memory.loads.iter().find(|s| s.offset <= found && found < s.offset + s.size)?;
        let table = memory.read(load.address + found - load.offset + memory.bias, 64)?;
        let (entries, count) = (u64_at(&table, 16)?, u64_at(&table, 24)? as usize);
        let (blob, files) = (u64_at(&table, 32)?, u64_at(&table, 40)? as usize);
        let entries = memory.read(entries, count.min(memory.program.len()) * 16)?;
        let mut functions = Vec::with_capacity(count);
        for (index, entry) in entries.as_chunks::<16>().0.iter().enumerate() {
            functions.push((u64_at(entry, 0)?, u32_at(entry, 8)?, u32_at(entry, 12)?, index));
        }
        functions.sort();
        // An older build's table ends before: it names no such constant,
        // so what follows it is never read as one.
        let words = memory.word(load.address + found - load.offset + memory.bias + 64).filter(|&words| words != 0);
        Some(Code { functions, blob: memory.in_program(blob.wrapping_sub(memory.bias))?, files, words })
    }

    /// The function whose code holds the byte before `address`.
    fn function(&self, address: u64) -> Option<(u64, usize)> {
        let at = self.functions.partition_point(|f| f.0 < address).checked_sub(1)?;
        let (code, size, meta, _) = self.functions[at];
        (address <= code.wrapping_add(size as u64)).then_some((code, meta as usize))
    }

    /// Where the code at `pc` returns to when its frame is still its caller's:
    /// at a function's first instruction, which takes the frame. Only a
    /// processor whose call leaves that address in `link` stops there.
    fn entered(&self, pc: u64, link: Option<u64>) -> Option<u64> {
        let (start, _) = self.function(pc.wrapping_add(1))?;
        link.filter(|&link| start == pc && link != 0)
    }

    fn text(&self, at: usize, length: usize) -> Option<String> {
        Some(String::from_utf8_lossy(self.blob.get(at..at + length)?).into_owned())
    }

    fn named(&self, index: u32) -> Option<String> {
        let mut at = self.files + 4;
        for _ in 0..index {
            at = (at + 4 + u32_at(self.blob, at)? as usize + 3) & !3;
        }
        self.text(at + 4, u32_at(self.blob, at)? as usize)
    }

    /// Where a function's calls are, and how many.
    fn calls(&self, meta: usize) -> Option<(usize, usize)> {
        let name = u32_at(self.blob, meta)? as usize;
        Some(((meta + 8 + name + 3) & !3, u32_at(self.blob, meta + 4)? as usize))
    }

    /// Where a function's lines are: their file, start and end.
    fn lines(&self, meta: usize) -> Option<(u32, usize, usize)> {
        let (calls, count) = self.calls(meta)?;
        let lines = calls + count * CALL;
        Some((u32_at(self.blob, lines)?, lines + 8, lines + 8 + u32_at(self.blob, lines + 4)? as usize))
    }

    fn record(&self, meta: usize, index: u32) -> Option<usize> {
        let (_, _, end) = self.lines(meta)?;
        Some(((end + 3) & !3) + index as usize * RECORD)
    }

    /// The name of the function inlined as `record`, or the function's.
    fn name(&self, meta: usize, record: u32) -> Option<String> {
        match record {
            u32::MAX => self.text(meta + 8, u32_at(self.blob, meta)? as usize),
            index => self.named(u32_at(self.blob, self.record(meta, index)?)?),
        }
    }

    /// Whether `address` is where a call of compiled code returns to.
    fn call(&self, address: u64) -> Option<usize> {
        let (start, meta) = self.function(address)?;
        let (sites, calls) = self.calls(meta)?;
        let offset = (address - start) as u32;
        (0..calls).map(|k| sites + k * CALL).find(|&site| u32_at(self.blob, site) == Some(offset))
    }

    /// The line of `pc`, and the inlined call it is in.
    fn line(&self, pc: u64) -> Option<(u32, u32, u32)> {
        let (start, meta) = self.function(pc + 1)?;
        let (file, mut cursor, end) = self.lines(meta)?;
        let mut number = || {
            let (mut value, mut shift) = (0u64, 0);
            while cursor < end {
                let byte = self.blob[cursor];
                cursor += 1;
                value |= ((byte & 0x7f) as u64) << shift;
                shift += 7;
                if byte & 0x80 == 0 {
                    break;
                }
            }
            (value, cursor < end)
        };
        let (mut at, mut line, mut found, offset) = (0u64, 0i64, (0i64, 0u64), pc - start);
        loop {
            let (step, _) = number();
            at += step;
            let (zigzag, _) = number();
            line += (zigzag >> 1) as i64 ^ -((zigzag & 1) as i64);
            let (inlined, more) = number();
            if at > offset {
                break;
            }
            found = (line, inlined);
            if !more {
                break;
            }
        }
        let record = (found.1 as u32).wrapping_sub(1);
        let file = match record {
            u32::MAX => file,
            index => u32_at(self.blob, self.record(meta, index)? + 20)?,
        };
        (found.0 > 0 && file != u32::MAX).then_some((file, found.0 as u32, record))
    }

    /// The number of a function, where its code starts.
    fn number(&self, start: u64) -> Option<usize> {
        let at = self.functions.binary_search_by_key(&start, |f| f.0).ok()?;
        Some(self.functions[at].3)
    }

    /// The frames code stands for, from the innermost out: each with its
    /// inlined call, `u32::MAX` for the function's own, and its place.
    fn scopes(&self, address: u64, exact: bool) -> Option<Vec<(u32, String)>> {
        let (_, meta) = self.function(if exact { address.wrapping_add(1) } else { address })?;
        let site = if exact { None } else { self.call(address) };
        let (file, line, record) = match site {
            Some(site) => (u32_at(self.blob, site + 12)?, u32_at(self.blob, site + 4)?, u32_at(self.blob, site + 20)?),
            None => self.line(if exact { address } else { address - 1 })?,
        };
        let mut scopes = vec![(record, format!("{}:{line} in {}", self.named(file)?, self.name(meta, record)?))];
        let mut outer = record;
        while outer != u32::MAX {
            let at = self.record(meta, outer)?;
            let parent = u32_at(self.blob, at + 16)?;
            let (file, line) = (self.named(u32_at(self.blob, at + 12)?)?, u32_at(self.blob, at + 4)?);
            scopes.push((parent, format!("{file}:{line} in {}", self.name(meta, parent)?)));
            outer = parent;
        }
        Some(scopes)
    }

    /// A frame as a dump has it: at `address`, the next instruction to run
    /// when `exact` and otherwise where a call returns to.
    fn frame(&self, address: u64, exact: bool) -> Option<Value> {
        let (_, meta) = self.function(if exact { address.wrapping_add(1) } else { address })?;
        let site = if exact { None } else { self.call(address) };
        let (file, line, record) = match site {
            Some(site) => (u32_at(self.blob, site + 12)?, u32_at(self.blob, site + 4)?, u32_at(self.blob, site + 20)?),
            None => self.line(if exact { address } else { address - 1 })?,
        };
        let mut inlined = Vec::new();
        let mut outer = record;
        while outer != u32::MAX {
            let at = self.record(meta, outer)?;
            let parent = u32_at(self.blob, at + 16)?;
            inlined.push(json!({
                "function": self.name(meta, parent)?,
                "file": self.named(u32_at(self.blob, at + 12)?)?,
                "line": u32_at(self.blob, at + 4)?,
            }));
            outer = parent;
        }
        Some(
            json!({ "function": self.name(meta, record)?, "file": self.named(file)?, "line": line, "inlined": inlined }),
        )
    }
}

/// Where a binding is over a run of code.
#[derive(Clone, Copy)]
enum Located {
    Frame(i64),
    Register(usize),
}

/// What the table of a build without probes says of a binding.
struct Bound {
    name: String,
    ty: String,
    slot: Option<i64>,
    pointer: bool,
    /// A constant the code keeps nowhere.
    constant: Option<Constant>,
    ranges: Vec<(u32, u32, Located)>,
    scope: u32,
    from: u32,
    shape: Option<usize>,
}

/// A constant's bits, or its number among the static objects the trace
/// table names.
#[derive(Clone, Copy)]
enum Constant {
    Word(u64),
    Data(u64),
}

/// What it says of a function: the registers it saved, and where, and its
/// bindings.
#[derive(Default)]
struct Bindings {
    saved: Vec<(usize, i64, u32)>,
    bound: Vec<Bound>,
    records: Vec<Record>,
}

/// A record the code keeps as a local for each field, shown whole from the
/// bindings named after its fields: its name, type, scope, each field with
/// whether it is `@secret`, and how many bindings come before it.
struct Record {
    name: String,
    ty: String,
    scope: u32,
    fields: Vec<(String, bool)>,
    at: usize,
}

impl Record {
    /// Whether a binding is a field of it, or of a record inside it.
    fn holds(&self, name: &str) -> bool {
        name.len() > self.name.len() && name.starts_with(&self.name) && name.as_bytes()[self.name.len()] == b'.'
    }

    /// Its text from its fields', as its type shows it; none when the code
    /// holds none of them there.
    fn composed(&self, records: &[&Record], value: &mut dyn FnMut(&str) -> Option<String>) -> Option<String> {
        let mut any = false;
        let mut parts = Vec::new();
        for (field, secret) in &self.fields {
            let path = format!("{}.{field}", self.name);
            let text = match (secret, value(&path)) {
                (true, _) => Some("<secret>".to_string()),
                (false, Some(text)) => Some(text),
                (false, None) => records.iter().find(|r| r.name == path).and_then(|r| r.composed(records, value)),
            };
            any |= text.is_some() && !secret;
            parts.push((field, text.unwrap_or_else(|| "<gone>".to_string())));
        }
        if !any {
            return None;
        }
        if self.fields.iter().all(|(field, _)| field.bytes().all(|b| b.is_ascii_digit())) {
            let items: Vec<&str> = parts.iter().map(|(_, text)| text.as_str()).collect();
            return Some(format!("({})", items.join(", ")));
        }
        let fields: Vec<String> = parts.iter().map(|(field, text)| format!("{field}: {text}")).collect();
        Some(format!("{} {{ {} }}", self.ty, fields.join(", ")))
    }
}

/// The bindings of each function, by its number, from the text a build
/// without probes keeps, and how values show (`codegen::shape`).
fn bindings(program: &[u8]) -> (HashMap<usize, Bindings>, Vec<String>) {
    let (mut functions, mut shapes): (HashMap<usize, Bindings>, Vec<String>) = Default::default();
    let found = [DEFLATED, DEFLATED_2, BINDINGS].iter().find_map(|mark| {
        let mark = mark.as_bytes();
        program.windows(mark.len()).position(|window| window == mark)
    });
    let Some(start) = found else { return (functions, shapes) };
    let length = start.checked_sub(16).and_then(|at| u64_at(program, at)).unwrap_or(0) as usize;
    let Some(text) = program.get(start..start + length) else { return (functions, shapes) };
    let (text, mut current) = (table_text(text), 0);
    for line in text.lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        let function = functions.entry(current).or_default();
        match fields[..] {
            ["F", index] => current = index.parse().unwrap_or(0),
            ["Y", shape] => shapes.push(shape.to_string()),
            // An older build does not say from where in its code on.
            ["C", register, at, ref from @ ..] => {
                let from = from.first().and_then(|from| from.parse().ok()).unwrap_or(0);
                function.saved.extend(register.parse().ok().zip(at.parse().ok()).map(|(r, at)| (r, at, from)));
            }
            ["B", name, ty, kind, value, _, scope, from, shape] => {
                let constant = match kind {
                    "k" => value.parse().ok().map(Constant::Word),
                    "d" => value.parse().ok().map(Constant::Data),
                    _ => None,
                };
                let value: i64 = value.parse().unwrap_or(0);
                function.bound.push(Bound {
                    name: name.to_string(),
                    ty: ty.to_string(),
                    slot: (kind == "s").then_some(value),
                    pointer: kind == "v" && value == 1,
                    constant,
                    ranges: Vec::new(),
                    scope: scope.parse().unwrap_or(u32::MAX),
                    from: from.parse().unwrap_or(0),
                    shape: shape.parse().ok(),
                });
            }
            ["G", name, ty, scope, fields] => function.records.push(Record {
                name: name.to_string(),
                ty: ty.to_string(),
                scope: scope.parse().unwrap_or(u32::MAX),
                at: function.bound.len(),
                fields: fields
                    .split(',')
                    .filter(|field| !field.is_empty())
                    .map(|field| (field.trim_end_matches('!').to_string(), field.ends_with('!')))
                    .collect(),
            }),
            ["R", start, end, kind, at] => {
                let place = match kind {
                    "f" => at.parse().ok().map(Located::Frame),
                    "r" => at.parse().ok().map(Located::Register),
                    _ => None,
                };
                if let (Ok(start), Ok(end), Some(place), Some(bound)) =
                    (start.parse(), end.parse(), place, function.bound.last_mut())
                {
                    bound.ranges.push((start, end, place));
                }
            }
            _ => {}
        }
    }
    (functions, shapes)
}

/// A number or a string, from its word.
fn decoded(ty: &str, word: u64, memory: &Memory) -> Option<String> {
    Some(match ty {
        "Int" | "Int64" => (word as i64).to_string(),
        "Int32" => (word as i32).to_string(),
        "Int16" => (word as i16).to_string(),
        "Int8" => (word as i8).to_string(),
        "UInt" | "UInt64" => word.to_string(),
        "UInt32" => (word as u32).to_string(),
        "UInt16" => (word as u16).to_string(),
        "UInt8" | "Byte" => (word as u8).to_string(),
        "Bool" => (word as u8 != 0).to_string(),
        "Float" | "Float64" => format!("{:?}", f64::from_bits(word)),
        "Float32" => format!("{:?}", f32::from_bits(word as u32)),
        "Char" => format!("{:?}", char::from_u32(word as u32)?),
        // A text, as the runtime lays it out: a short one in its word, or
        // the address of its header.
        "String" if text_layout::is_short(word as usize) => {
            let bytes = text_layout::short_bytes_of(word as usize);
            serde_json::to_string(&String::from_utf8_lossy(&bytes)).ok()?
        }
        "String" => {
            let length = memory.word(word.checked_add(text_layout::LENGTH as u64)?)?;
            let bytes = memory.read(word.checked_add(text_layout::BYTES as u64)?, length.min(SHOWN) as usize)?;
            serde_json::to_string(&String::from_utf8_lossy(&bytes)).ok()?
        }
        _ => return None,
    })
}

/// Where a value is: in a word of its own, as a register has it, or at an
/// address.
#[derive(Clone, Copy)]
enum Place {
    Word(u64),
    At(u64),
}

impl Place {
    fn word(self, memory: &Memory) -> Option<u64> {
        match self {
            Place::Word(word) => Some(word),
            Place::At(at) => memory.word(at),
        }
    }
}

impl Bound {
    /// Where the binding is in the frame at `fp`, at `offset` of its code.
    fn value(
        &self,
        fp: u64,
        offset: u32,
        registers: &[Option<u64>; 32],
        memory: &Memory,
        code: &Code,
    ) -> Option<Place> {
        if let Some(slot) = self.slot {
            return Some(Place::At(fp.wrapping_add_signed(slot)));
        }
        match self.constant {
            Some(Constant::Word(bits)) => return Some(Place::Word(bits)),
            Some(Constant::Data(index)) => {
                let words = code.words.filter(|&words| index < memory.word(words).unwrap_or(0))?;
                return Some(Place::Word(memory.word(words + 8 + index * 8)?));
            }
            None => {}
        }
        let &(.., place) = self.ranges.iter().find(|&&(start, end, _)| start <= offset && offset < end)?;
        Some(match (place, self.pointer) {
            (Located::Frame(at), false) => Place::At(fp.wrapping_add_signed(16 + at)),
            (Located::Frame(at), true) => Place::At(memory.word(fp.wrapping_add_signed(16 + at))?),
            (Located::Register(number), false) => Place::Word((*registers.get(number)?)?),
            (Located::Register(number), true) => Place::At((*registers.get(number)?)?),
        })
    }
}

/// The pointer and length of the room of a map at `at`, its pointer then
/// its length (`Room` of the runtime's maps).
fn room_at(memory: &Memory, at: u64) -> Option<(u64, u64)> {
    Some((memory.word(at)?, memory.word(at.checked_add(8)?)?))
}

/// What is shown of an array, and how deep a value goes.
const ELEMENTS: u64 = 32;
const DEPTH: usize = 8;

/// A part of a value, as `offset:shape`, `*` when it is behind a pointer, at
/// `base`; `x` is a secret.
fn part(written: &str, base: u64, shapes: &[String], memory: &Memory, depth: usize) -> String {
    if written == "x" {
        return "<secret>".to_string();
    }
    let parsed = written.split_once(':').and_then(|(offset, shape)| {
        let (boxed, shape) = (shape.starts_with('*'), shape.trim_start_matches('*'));
        Some((base.checked_add(offset.parse().ok()?)?, boxed, shape.parse::<usize>().ok()?))
    });
    let shown = parsed.and_then(|(at, boxed, shape)| {
        let at = if boxed { memory.word(at)? } else { at };
        shown(shape, Place::At(at), shapes, memory, depth + 1)
    });
    shown.unwrap_or_else(|| "?".to_string())
}

/// A value as `Show` writes it, from its shape.
fn shown(id: usize, value: Place, shapes: &[String], memory: &Memory, depth: usize) -> Option<String> {
    if depth > DEPTH {
        return Some("...".to_string());
    }
    let mut words = shapes.get(id)?.split(' ');
    Some(match words.next()? {
        "s" => {
            let ty = words.next()?;
            decoded(ty, value.word(memory)?, memory)?
        }
        "x" => "<secret>".to_string(),
        "u" => "()".to_string(),
        "a" => {
            let (size, element): (u64, usize) = (words.next()?.parse().ok()?, words.next()?.parse().ok()?);
            let array = value.word(memory)?;
            let (length, head) = (memory.word(array.checked_add(8)?)?, memory.word(array.checked_add(24)?)?);
            let items: Vec<String> = (0..length.min(ELEMENTS))
                .map(|index| {
                    let at = array + ARRAY_HEADER + (head + index) * size;
                    shown(element, Place::At(at), shapes, memory, depth + 1).unwrap_or_else(|| "?".to_string())
                })
                .collect();
            let more = if length > ELEMENTS { ", ..." } else { "" };
            format!("[{}{more}]", items.join(", "))
        }
        "m" => {
            let key: usize = words.next()?.parse().ok()?;
            let entry: Option<usize> = words.next().and_then(|shape| shape.parse().ok());
            let map = value.word(memory)?;
            let (size, offset) = (memory.word(map.checked_add(8)?)?, memory.word(map.checked_add(16)?)?);
            let (pointer, bytes) = room_at(memory, map.checked_add(MAP_ENTRIES)?)?;
            let length = bytes.checked_div(size).unwrap_or(0);
            let pairs: Vec<String> = (0..length.min(ELEMENTS))
                .map(|index| {
                    let at = pointer + index * size;
                    let mut pair = shown(key, Place::At(at), shapes, memory, depth + 1);
                    if let (Some(entry), Some(written)) = (entry, pair.as_mut()) {
                        let value = shown(entry, Place::At(at + offset), shapes, memory, depth + 1);
                        written.push_str(&format!(": {}", value.as_deref().unwrap_or("?")));
                    }
                    pair.unwrap_or_else(|| "?".to_string())
                })
                .collect();
            let more = if length > ELEMENTS { ", ..." } else { "" };
            match (entry, pairs.is_empty()) {
                (Some(_), true) => "[:]".to_string(),
                (Some(_), false) => format!("[{}{more}]", pairs.join(", ")),
                (None, _) => format!("Set[{}{more}]", pairs.join(", ")),
            }
        }
        "n" => {
            let inner: usize = words.next()?.parse().ok()?;
            match value.word(memory)? {
                0 => "none".to_string(),
                word => format!("some({})", shown(inner, Place::Word(word), shapes, memory, depth + 1)?),
            }
        }
        "t" => {
            let Place::At(at) = value else { return None };
            let parts: Vec<String> = words.map(|written| part(written, at, shapes, memory, depth)).collect();
            format!("({})", parts.join(", "))
        }
        "r" => {
            let Place::At(at) = value else { return None };
            let name = words.next()?;
            let fields = words.filter_map(|field| field.split_once('='));
            let fields: Vec<String> = fields
                .map(|(field, written)| format!("{field}: {}", part(written, at, shapes, memory, depth)))
                .collect();
            format!("{name} {{ {} }}", fields.join(", "))
        }
        "v" => {
            let Place::At(at) = value else { return None };
            let size: usize = words.next()?.parse().ok()?;
            let bytes = memory.read(at, size)?;
            let tag = bytes.iter().rev().fold(0usize, |tag, &byte| tag << 8 | byte as usize);
            let (name, parts) = words.nth(tag)?.split_once('=')?;
            match parts.is_empty() {
                true => name.to_string(),
                false => {
                    let parts: Vec<String> =
                        parts.split(',').map(|written| part(written, at, shapes, memory, depth)).collect();
                    format!("{name}({})", parts.join(", "))
                }
            }
        }
        _ => return None,
    })
}

/// Where a stack starts: the frame and code of what stands innermost, the
/// next instruction when `exact` and otherwise where it goes on, its caller's
/// frame and code where the chain from `fp` lacks them (`caller`), and the
/// registers known there.
struct Start {
    fp: u64,
    pc: Option<u64>,
    caller: Option<(u64, u64)>,
    exact: bool,
    registers: [Option<u64>; 32],
}

impl Start {
    fn of(thread: &Thread, memory: &Memory, code: &Code) -> Start {
        if let Some(Left { returns, fp, registers }) = &thread.left {
            return Start { fp: *fp, pc: returns.last().copied(), caller: None, exact: false, registers: *registers };
        }
        let caller = caller(thread, memory, code);
        Start { fp: thread.fp, pc: Some(thread.pc), caller, exact: true, registers: thread.registers }
    }
}

/// The frame tables of the executable, which say what a frame of the
/// runtime saved, and where.
struct Unwinder<'a> {
    frames: gimli::EhFrame<gimli::EndianSlice<'a, gimli::LittleEndian>>,
    bases: gimli::BaseAddresses,
    bias: u64,
    /// The number of the frame pointer in those tables.
    frame_register: u16,
}

impl<'a> Unwinder<'a> {
    fn of(program: &'a [u8], bias: u64, frame_register: u16) -> Option<Unwinder<'a>> {
        use cranelift_object::object::{Object, ObjectSection};
        let file = cranelift_object::object::File::parse(program).ok()?;
        let section = file.section_by_name(".eh_frame")?;
        let frames = gimli::EhFrame::new(section.data().ok()?, gimli::LittleEndian);
        let bases = gimli::BaseAddresses::default().set_eh_frame(section.address());
        Some(Unwinder { frames, bases, bias, frame_register })
    }

    /// The registers of the caller of a frame at `fp` of code that goes on
    /// at `address`, where it saved them.
    fn restored(&self, address: u64, fp: u64, registers: &mut [Option<u64>; 32], memory: &Memory) -> Option<()> {
        use gimli::UnwindSection;
        let mut context = gimli::UnwindContext::new();
        let at = address.wrapping_sub(self.bias).wrapping_sub(1);
        let entry = self.frames.fde_for_address(&self.bases, at, gimli::EhFrame::cie_from_offset).ok()?;
        let row = entry.unwind_info_for_address(&self.frames, &self.bases, &mut context, at).ok()?;
        // Frames keep their pointer, and the table says how far it is from
        // where what is saved counts from: on aarch64 not a fixed distance.
        // From anything else this frame says nothing certain.
        let gimli::CfaRule::RegisterAndOffset { register, offset } = row.cfa() else { return None };
        if register.0 != self.frame_register {
            return None;
        }
        registers[self.frame_register as usize] = Some(fp);
        *registers = self.saved(row, entry.cie().encoding(), fp.wrapping_add_signed(*offset), registers, memory);
        Some(())
    }

    /// The registers of the caller of a frame, given its own: those that its row says
    /// it saved, from where. Nothing is known of one it says in a way not read here.
    fn saved(
        &self,
        row: &gimli::UnwindTableRow<usize>,
        encoding: gimli::Encoding,
        frame: u64,
        registers: &[Option<u64>; 32],
        memory: &Memory,
    ) -> [Option<u64>; 32] {
        let mut saved = *registers;
        for (register, rule) in row.registers() {
            let Some(slot) = saved.get_mut(register.0 as usize) else { continue };
            let at = match rule {
                gimli::RegisterRule::SameValue => continue,
                gimli::RegisterRule::Offset(offset) => Some(frame.wrapping_add_signed(*offset)),
                gimli::RegisterRule::Expression(said) => self.said(said, encoding, Some(frame), registers, memory),
                _ => None,
            };
            *slot = at.and_then(|at| memory.word(at));
        }
        saved
    }

    /// The address that an expression of the tables says, as those of C that realigns
    /// its stack do. For a register saved in a `frame`, one it goes by is in that frame:
    /// at the end of a function it may be the caller's again.
    fn said(
        &self,
        expression: &gimli::UnwindExpression<usize>,
        encoding: gimli::Encoding,
        frame: Option<u64>,
        registers: &[Option<u64>; 32],
        memory: &Memory,
    ) -> Option<u64> {
        let mut evaluation = expression.get(&self.frames).ok()?.evaluation(encoding);
        evaluation.set_max_iterations(64);
        if let Some(frame) = frame {
            evaluation.set_initial_value(frame);
        }
        let mut next = evaluation.evaluate().ok()?;
        loop {
            next = match next {
                gimli::EvaluationResult::RequiresRegister { register, .. } => {
                    let held = (*registers.get(register.0 as usize)?)?;
                    let stack = registers[if self.frame_register == 6 { 7 } else { 31 }].unwrap_or(0);
                    if frame.is_some_and(|frame| !(stack..frame).contains(&held)) {
                        return None;
                    }
                    evaluation.resume_with_register(gimli::Value::Generic(held)).ok()?
                }
                gimli::EvaluationResult::RequiresMemory { address, size: 8, .. } => {
                    evaluation.resume_with_memory(gimli::Value::Generic(memory.word(address)?)).ok()?
                }
                gimli::EvaluationResult::Complete => break,
                _ => return None,
            };
        }
        match evaluation.as_result() {
            [gimli::Piece { location: gimli::Location::Address { address }, .. }] => Some(*address),
            _ => None,
        }
    }

    /// The way out of the runtime's code a thread is in, up to the program's, by
    /// the tables, as a frame may keep no pointer: the allocator's do not. None
    /// where they do not say, as in a library's code.
    fn out_of(&self, thread: &Thread, code: &Code, memory: &Memory, callee: &[usize]) -> Option<Left> {
        use gimli::UnwindSection;
        if code.function(thread.pc.wrapping_add(1)).is_some() {
            return None;
        }
        let stack = if self.frame_register == 6 { 7 } else { 31 };
        let mut registers = thread.registers;
        registers[stack] = Some(thread.sp);
        let (mut at, mut returns) = (thread.pc, Vec::new());
        let mut context = gimli::UnwindContext::new();
        while returns.len() < 64 {
            let (place, common) = (at.wrapping_sub(self.bias), gimli::EhFrame::cie_from_offset);
            let entry = self.frames.fde_for_address(&self.bases, place, common).ok()?;
            let row = entry.unwind_info_for_address(&self.frames, &self.bases, &mut context, place).ok()?;
            let encoding = entry.cie().encoding();
            let frame = match row.cfa() {
                gimli::CfaRule::RegisterAndOffset { register, offset } => {
                    (*registers.get(register.0 as usize)?)?.wrapping_add_signed(*offset)
                }
                gimli::CfaRule::Expression(said) => self.said(said, encoding, None, &registers, memory)?,
            };
            // Each is further out than the one before, or the tables are not right.
            if registers[stack].is_some_and(|last| frame < last || !returns.is_empty() && frame == last) {
                return None;
            }
            let saved = self.saved(row, encoding, frame, &registers, memory);
            let back = saved[entry.cie().return_address_register().0 as usize]?;
            let pointer = saved[self.frame_register as usize];
            registers = [None; 32];
            callee.iter().for_each(|&register| registers[register] = saved[register]);
            returns.push(back);
            if code.function(back).is_some() {
                return Some(Left { returns, fp: pointer?, registers });
            }
            (registers[self.frame_register as usize], registers[stack]) = (pointer, Some(frame));
            at = back.checked_sub(1)?;
        }
        None
    }
}

/// How a thread leaves the runtime's code it is in: where each frame goes on, the
/// last in the program's code, whose frame pointer and registers these are.
struct Left {
    returns: Vec<u64>,
    fp: u64,
    registers: [Option<u64>; 32],
}

/// What reading values takes.
struct Reading<'a> {
    tables: HashMap<usize, Bindings>,
    shapes: Vec<String>,
    unwinder: Option<Unwinder<'a>>,
    callee: &'static [usize],
}

/// The numbers and strings of the frames of a task: as `dump` has them,
/// but for what only the program's code can show.
fn values(task: u64, start: Start, memory: &Memory, code: &Code, reading: &Reading) -> Vec<Value> {
    let Start { fp, pc, caller, exact, mut registers } = start;
    let callers = caller.into_iter().chain(chain(fp, memory)).map(|(fp, back)| (fp, back, false));
    let frames = pc.map(|pc| (fp, pc, exact)).into_iter().chain(callers).take(FRAMES);
    let (mut found, mut at) = (Vec::new(), 0);
    for (fp, address, exact) in frames {
        let place = code.function(if exact { address.wrapping_add(1) } else { address });
        let Some((start, _)) = place else {
            // A frame of the runtime says where it saved what it used.
            let restored = reading.unwinder.as_ref().and_then(|u| u.restored(address, fp, &mut registers, memory));
            if restored.is_none() {
                registers = [None; 32];
            }
            continue;
        };
        let offset = (if exact { address } else { address - 1 }).wrapping_sub(start) as u32;
        let table = code.number(start).and_then(|number| reading.tables.get(&number));
        for (record, place) in code.scopes(address, exact).unwrap_or_default() {
            if place.contains(" in spawn") {
                continue;
            }
            let line = place.split(" in ").next().and_then(|at| at.rsplit(':').next());
            let line: u32 = line.and_then(|line| line.parse().ok()).unwrap_or(u32::MAX);
            let bound: Vec<(usize, &Bound)> = table
                .iter()
                .flat_map(|t| t.bound.iter().enumerate())
                .filter(|(_, b)| b.scope == record && b.from <= line)
                .collect();
            let value = |bound: &Bound| {
                let found_at = bound.value(fp, offset, &registers, memory, code);
                found_at.zip(bound.shape).and_then(|(at, shape)| shown(shape, at, &reading.shapes, memory, 0))
            };
            // A record kept as fields is shown whole, where its binding
            // was, its fields not on their own.
            let records: Vec<&Record> = table.iter().flat_map(|t| &t.records).filter(|r| r.scope == record).collect();
            let held = |name: &str| records.iter().any(|r| r.holds(name));
            let mut shown_here: Vec<(usize, bool, String, String, String)> = Vec::new();
            for &(index, bound) in bound.iter().filter(|(_, b)| !held(&b.name)) {
                if let Some(value) = value(bound) {
                    shown_here.push((index, true, bound.name.clone(), bound.ty.clone(), value));
                }
            }
            for top in records.iter().filter(|r| !held(&r.name)) {
                let mut field = |path: &str| bound.iter().find(|(_, b)| b.name == path).and_then(|(_, b)| value(b));
                if let Some(text) = top.composed(&records, &mut field) {
                    shown_here.push((top.at, false, top.name.clone(), top.ty.clone(), text));
                }
            }
            shown_here.sort_by_key(|&(index, binding, ..)| (index, binding));
            for (_, _, name, ty, value) in shown_here {
                found.push(json!({
                    "task": task, "frame": at, "at": place, "name": name, "type": ty, "value": value, "parts": [],
                }));
            }
            at += 1;
        }
        let mut caller = [None; 32];
        reading.callee.iter().for_each(|&register| caller[register] = registers[register]);
        // One not saved yet, as where the stack ended, has the caller's.
        for &(register, saved, _) in table.iter().flat_map(|t| &t.saved).filter(|&&(.., from)| from <= offset) {
            if let Some(slot) = caller.get_mut(register) {
                *slot = memory.word(fp.wrapping_add_signed(16 + saved));
            }
        }
        registers = caller;
    }
    found
}

/// The chain of frame pointers that compiled code and the runtime keep, from the
/// frame at `fp` out: each caller's frame, and where it goes on.
fn chain(mut fp: u64, memory: &Memory) -> Vec<(u64, u64)> {
    let mut callers = Vec::new();
    while callers.len() < FRAMES && fp != 0 {
        let (Some(next), Some(back)) = (memory.word(fp), memory.word(fp.wrapping_add(8))) else { break };
        if back == 0 || next == fp {
            break;
        }
        callers.push((next, back));
        fp = next;
    }
    callers
}

/// The caller of what a thread is in where the chain from its frame pointer lacks
/// it, as code that took no frame does not put it there: its frame, and where it
/// goes on. C may not keep the chain: what called it is then the first return
/// address of compiled code above the stack pointer. The frame pointer is still
/// that one's where C did not use the register, as where it points further out on
/// this stack to a frame that the program returns to; otherwise its frame is 0,
/// where nothing is.
fn caller(thread: &Thread, memory: &Memory, code: &Code) -> Option<(u64, u64)> {
    if code.function(thread.pc.wrapping_add(1)).is_some() {
        return code.entered(thread.pc, thread.link).map(|back| (thread.fp, back));
    }
    let end = thread.fp.min(thread.sp.saturating_add(0x10000));
    let above = (thread.sp..end).step_by(8).filter_map(|at| memory.word(at));
    let known = thread.link.into_iter().chain(above).find(|&word| code.call(word).is_some())?;
    let chain = chain(thread.fp, memory);
    if chain.iter().find(|&&(_, back)| code.function(back).is_some()).is_some_and(|&(_, back)| back == known) {
        return None;
    }
    let program = |back: u64| memory.in_program(back.wrapping_sub(memory.bias)).is_some();
    let its = thread.sp <= thread.fp && chain.first().is_some_and(|&(_, back)| program(back));
    Some((if its { thread.fp } else { 0 }, known))
}

/// The addresses of a thread's stack, from the innermost out.
fn stack(thread: &Thread, memory: &Memory, code: &Code) -> Vec<u64> {
    let mut stack = vec![thread.pc];
    let fp = match &thread.left {
        Some(left) => {
            stack.extend(&left.returns);
            left.fp
        }
        None => {
            stack.extend(caller(thread, memory, code).map(|(_, back)| back));
            thread.fp
        }
    };
    stack.extend(chain(fp, memory).into_iter().map(|(_, back)| back));
    stack.truncate(FRAMES);
    stack
}

/// A task or a thread as the dump has it.
struct Row {
    id: u64,
    main: bool,
    state: &'static str,
    stack: Vec<u64>,
    stopped: bool,
    wait: Option<Value>,
    cancelled: bool,
}

/// A task in memory: its saved stack pointer, number and state, whether it
/// is the main task or cancelled, and what it is blocked on.
struct Task {
    sp: u64,
    id: u64,
    state: u8,
    main: bool,
    cancelled: bool,
    blocked: (u8, u64),
}

impl Task {
    /// What it waits for, as a dump says it.
    fn wait(&self) -> Option<Value> {
        let what = match self.blocked.0 {
            1 => "a std.sync lock",
            2 => "a value of a channel",
            3 => "room in a channel",
            4 => "a task to end",
            5 => "a place of a tasks.limit",
            6 => "the first of several things",
            7 => "the tasks of a group to end",
            8 => "the next task of a group to end",
            9 => "a permit of a semaphore",
            10 => "a barrier",
            11 => "a std.sync value to change",
            12 => "a context's initial value",
            _ => return None,
        };
        Some(json!({ "for": what, "on": [], "object": format!("{:#x}", self.blocked.1), "ms": 0 }))
    }
}

/// The events of a program that kept them, from the oldest, each a line of
/// JSON: the ring at `at`, whose first line may be cut.
fn events_at(memory: &Memory, at: u64) -> Vec<Value> {
    let Some(written) = memory.word(at + 16) else { return Vec::new() };
    let Some(ring) = memory.read(at + 24, EVENTS) else { return Vec::new() };
    let start = written as usize % EVENTS;
    let text: Vec<u8> = match written as usize > EVENTS {
        true => [&ring[start..], &ring[..start]].concat(),
        false => ring[..written as usize].to_vec(),
    };
    let lines = text.split(|&byte| byte == b'\n');
    lines.filter_map(|line| serde_json::from_slice(line).ok()).collect()
}

/// The tasks alive in the memory a core kept, each found by its mark: the
/// runtime's lists would need the layout of what holds them. And where the
/// events are.
fn tasks(memory: &Memory) -> (Vec<Task>, Option<u64>) {
    const CHUNK: usize = 1 << 22;
    let mut found = Vec::new();
    let mut events = None;
    let events_mark = u64::from_le_bytes(EVENTS_MARK[..8].try_into().expect("eight bytes"));
    for segment in &memory.kept {
        let mut bytes = vec![0; CHUNK.min(segment.size as usize)];
        let mut done = 0;
        while done < segment.size {
            let length = bytes.len().min((segment.size - done) as usize);
            if memory.core.read_exact_at(&mut bytes[..length], segment.offset + done).is_err() {
                break;
            }
            for (index, word) in bytes[..length].as_chunks::<8>().0.iter().enumerate() {
                let word = u64::from_le_bytes(*word);
                if word != TASK && word != events_mark {
                    continue;
                }
                let place = segment.address + done + index as u64 * 8;
                if word == events_mark {
                    if memory.read(place, 16).is_some_and(|mark| mark == EVENTS_MARK) {
                        events = Some(place);
                    }
                    continue;
                }
                let Some(fields) = memory.read(place, TASK_FIELDS) else { continue };
                let (sp, id) = (u64_at(&fields, 8).unwrap_or(0), u64_at(&fields, 16).unwrap_or(0));
                if id != 0 && id < 1 << 48 {
                    let blocked = (fields[27], u64_at(&fields, 32).unwrap_or(0));
                    found.push(Task {
                        sp,
                        id,
                        state: fields[24],
                        main: fields[25] != 0,
                        cancelled: fields[26] != 0,
                        blocked,
                    });
                }
            }
            done += length as u64;
        }
    }
    found.sort_by_key(|task| task.id);
    (found, events)
}

fn signal_name(signal: u32) -> String {
    let name = match signal {
        0 => return "taken from a program that ran".to_string(),
        3 => "SIGQUIT",
        4 => "SIGILL",
        5 => "SIGTRAP",
        6 => "SIGABRT",
        7 => "SIGBUS",
        8 => "SIGFPE",
        11 => "SIGSEGV",
        31 => "SIGSYS",
        _ => return format!("signal {signal}"),
    };
    format!("{name} (signal {signal})")
}

/// The core at `path` as a dump, its executable where the core says unless
/// `executable` says otherwise.
pub fn read(path: &Path, executable: Option<&Path>) -> Result<Value, String> {
    let shown = path.display();
    let not_core = || format!("{shown} is not a core of a 64-bit program of Linux or macOS");
    let file = std::fs::File::open(path).map_err(|e| format!("cannot read {shown}: {e}"))?;
    let mut header = [0; 64];
    file.read_exact_at(&mut header, 0).map_err(|_| not_core())?;
    if header.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        return Err(format!("{shown} is compressed: `zstd -d` or `coredumpctl dump -o <file>` writes it whole"));
    }
    let from_core = |at: u64, length: usize| {
        let mut bytes = vec![0; length];
        file.read_exact_at(&mut bytes, at).ok().map(|()| bytes)
    };
    let macho = header.starts_with(&MACH_O);
    let (machine, mut found, mut kept) = match macho {
        true => mach_core(&header, from_core).ok_or_else(not_core)?,
        false => {
            let machine = u16_at(&header, 0x12).unwrap_or(0);
            let elf = header.starts_with(b"\x7fELF\x02\x01") && u16_at(&header, 0x10) == Some(4);
            if !elf || ![62, 183].contains(&machine) {
                return Err(not_core());
            }
            let mut found = Notes::default();
            for note in segments(&header, from_core, 4).ok_or_else(not_core)? {
                let bytes =
                    from_core(note.offset, note.size as usize).ok_or_else(|| format!("{shown} is cut short"))?;
                notes(&bytes, machine, &mut found).ok_or_else(not_core)?;
            }
            (machine, found, segments(&header, from_core, 1).ok_or_else(not_core)?)
        }
    };
    kept.retain(|segment| segment.size > 0);
    if found.threads.is_empty() {
        return Err(format!("{shown} has no threads"));
    }

    let mapped = found.files.iter().find(|file| file.start <= found.entry && found.entry < file.end);
    let program = match (executable, mapped) {
        (Some(path), _) => path.to_path_buf(),
        (None, Some(mapped)) => PathBuf::from(&mapped.path),
        (None, None) => return Err(format!("{shown} does not say its program: name it with `--executable <file>`")),
    };
    let bytes = std::fs::read(&program).map_err(|e| {
        format!("cannot read the program of this core, {}: {e}; name it with `--executable <file>`", program.display())
    })?;
    let from_program = |at: u64, length: usize| bytes.get(at as usize..at as usize + length).map(<[u8]>::to_vec);
    let wrong = || format!("{} is not a program for this core", program.display());
    // Where the program is, and where the core kept its first page, so that
    // a build that is not this one shows.
    let (loads, bias, first) = match macho {
        true => {
            let (cpu, loads) = mach_program(&bytes).ok_or_else(wrong)?;
            // Not `__PAGEZERO`, which is at no offset either and holds nothing.
            let linked = loads.iter().find(|load| load.offset == 0 && load.size > 0).ok_or_else(wrong)?.address;
            let executable_header = |segment: &&Segment| {
                let start = from_core(segment.offset, 16);
                start.is_some_and(|start| start.starts_with(&MACH_O) && u32_at(&start, 12) == Some(2))
            };
            let base = kept.iter().find(executable_header).filter(|_| cpu == machine).ok_or_else(wrong)?;
            (loads, base.address.wrapping_sub(linked), Some(base.address))
        }
        false => {
            let same = bytes.starts_with(b"\x7fELF\x02\x01") && u16_at(&bytes, 0x12) == Some(machine);
            let loads = same.then(|| segments(&bytes, from_program, 1)).flatten().ok_or_else(wrong)?;
            let entry = u64_at(&bytes, 0x18).ok_or_else(wrong)?;
            let own = mapped.map(|mapped| mapped.path.as_str());
            let first = found.files.iter().find(|file| file.offset == 0 && Some(file.path.as_str()) == own);
            (loads, found.entry.wrapping_sub(entry), first.map(|first| first.start))
        }
    };
    let memory = Memory { core: &file, kept, program: &bytes, loads, bias };
    if let Some(kept) = first.and_then(|first| memory.kept.iter().find(|s| s.address == first)) {
        let length = kept.size.min(4096) as usize;
        if from_core(kept.offset, length).as_deref() != bytes.get(..length) {
            let name = program.display();
            return Err(format!("{name} is not the build this core is of: give that one with `--executable <file>`"));
        }
    }
    let code = Code::of(&memory).ok_or_else(|| {
        format!("{} is not a Tondo program of this version, or the core is cut short", program.display())
    })?;

    // Each task: on a thread when its stack is the one the thread is on,
    // where the thread says; otherwise where it saved its registers.
    let same_stack = |first: u64, second: u64| {
        let holds = |segment: &&Segment, at: u64| segment.address <= at && at < segment.address + segment.size;
        memory.kept.iter().find(|segment| holds(segment, first)).is_some_and(|segment| holds(&segment, second))
    };
    let saved = if machine == 62 { 5 * 8 } else { 10 * 8 };
    let callee: &'static [usize] =
        if machine == 62 { &[3, 12, 13, 14, 15] } else { &[19, 20, 21, 22, 23, 24, 25, 26, 27, 28] };
    let (tables, shapes) = bindings(&bytes);
    let frame_register = if machine == 62 { 6 } else { 29 };
    let reading = Reading { tables, shapes, unwinder: Unwinder::of(&bytes, bias, frame_register), callee };
    for thread in &mut found.threads {
        thread.left = reading.unwinder.as_ref().and_then(|unwinder| unwinder.out_of(thread, &code, &memory, callee));
    }
    let of_thread =
        |task: u64, thread: &Thread| values(task, Start::of(thread, &memory, &code), &memory, &code, &reading);
    // What `switch` left on a task's stack: what it saved, in the order of
    // the registers it says, and where the task goes on.
    let switched = |sp: u64| {
        let mut registers = [None; 32];
        let order: &[usize] = if machine == 62 { &[15, 14, 13, 12, 3] } else { callee };
        for (slot, &register) in order.iter().enumerate() {
            registers[register] = memory.word(sp.wrapping_add(slot as u64 * 8));
        }
        (registers, memory.word(sp.wrapping_add(saved + 8)))
    };
    let mut bound = Vec::new();
    let mut rows: Vec<Row> = Vec::new();
    let threads: Vec<(&Thread, Vec<u64>)> =
        found.threads.iter().map(|thread| (thread, stack(thread, &memory, &code))).collect();
    let mut placed = vec![false; threads.len()];
    let (found_tasks, events) = tasks(&memory);
    for task in found_tasks {
        let thread = threads.iter().position(|(thread, _)| same_stack(task.sp, thread.sp));
        match thread.filter(|_| task.state != PARKED) {
            Some(index) => {
                placed[index] = true;
                bound.extend(of_thread(task.id, threads[index].0));
                rows.push(Row {
                    id: task.id,
                    main: task.main,
                    state: "runs",
                    stack: threads[index].1.clone(),
                    stopped: index == 0,
                    wait: None,
                    cancelled: task.cancelled,
                });
            }
            None => {
                let fp = memory.word(task.sp.wrapping_add(saved)).unwrap_or(0);
                let stack = chain(fp, &memory).into_iter().map(|(_, back)| back).collect();
                let (registers, pc) = switched(task.sp);
                let start = Start { fp, pc, caller: None, exact: false, registers };
                bound.extend(values(task.id, start, &memory, &code, &reading));
                let state = if task.state == PARKED { "waits" } else { "ready" };
                rows.push(Row {
                    id: task.id,
                    main: task.main,
                    state,
                    stack,
                    stopped: false,
                    wait: task.wait(),
                    cancelled: task.cancelled,
                });
            }
        }
    }
    // A thread with no task, as one in the runtime or in C, shows when it
    // has the program's code, or is what the signal stopped.
    for (index, (thread, stack)) in threads.iter().enumerate() {
        let compiled = stack.iter().any(|&address| code.function(address.wrapping_add(1)).is_some());
        if !placed[index] && (index == 0 || compiled) {
            bound.extend(of_thread(thread.id as u64, thread));
            rows.push(Row {
                id: thread.id as u64,
                main: false,
                state: "runs",
                stack: stack.clone(),
                stopped: index == 0,
                wait: None,
                cancelled: false,
            });
        }
    }
    rows.sort_by_key(|row| !row.stopped);

    let mut frames = Map::new();
    let image = program.display().to_string();
    let own = mapped.map_or("", |mapped| mapped.path.as_str());
    let mut tasks = Vec::new();
    for Row { id, main, state, stack: addresses, stopped, wait, cancelled } in rows {
        for (at, &address) in addresses.iter().enumerate() {
            let frame = code.frame(address, stopped && at == 0).unwrap_or_else(|| {
                match found.files.iter().find(|file| file.start <= address && address < file.end) {
                    Some(file) if file.path != own => {
                        json!({ "image": file.path, "offset": address - file.start + file.offset })
                    }
                    _ => json!({ "image": image, "offset": address.wrapping_sub(bias) }),
                }
            });
            frames.insert(format!("{address:x}"), frame);
        }
        let stack: Vec<String> = addresses.iter().map(|address| format!("{address:x}")).collect();
        let mut task = json!({
            "id": id, "main": main, "state": state,
            "cancelled": cancelled, "stack": stack, "spawned": [],
        });
        if let Some(wait) = wait {
            task["wait"] = wait;
        }
        tasks.push(task);
    }
    let signal = signal_name(found.signal);
    let place = if found.code > 0 { format!(" at address {:#x}", found.address) } else { String::new() };
    let time = std::fs::metadata(path).and_then(|data| data.modified()).ok();
    let time = time.and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |time| time.as_millis());
    let arguments: Vec<&str> = found.command.split_whitespace().skip(1).collect();
    // A request with no answer after it was in flight.
    let mut events = events.map_or(Vec::new(), |at| events_at(&memory, at));
    let now = time as u64;
    let mut flying: Vec<Value> = Vec::new();
    for event in &mut events {
        let at = event["time_ms"].as_u64().unwrap_or(now);
        event["ago_ms"] = json!(now.saturating_sub(at));
        match event["what"].as_str() {
            Some("request") => {
                let (method, path) = event["text"].as_str().and_then(|t| t.split_once(' ')).unwrap_or(("", ""));
                let ms = now.saturating_sub(at);
                flying.push(json!({ "method": method, "path": path, "task": event["task"], "ms": ms }));
            }
            Some("answered") => {
                let text = event["text"].as_str().unwrap_or_default();
                let same = |request: &Value| {
                    format!("{} {}", request["method"].as_str().unwrap_or(""), request["path"].as_str().unwrap_or(""))
                        == text
                };
                if let Some(at) = flying.iter().position(same) {
                    flying.remove(at);
                }
            }
            _ => {}
        }
    }
    let unread = "`tondo` does not look for them in a system core";
    Ok(json!({
        "dump": 1,
        "reason": "fault",
        "message": format!("{signal}{place}, from a system core, which says where tasks were and what they held"),
        "info": { "pid": found.threads[0].id, "program": image, "arguments": arguments, "uptime_ms": 0 },
        "time_ms": time,
        "stopped": true,
        "counters": [],
        "tasks": tasks,
        "locks_missing": unread,
        "contexts_missing": unread,
        "heap": { "rate": 0, "dropped": 0, "samples": [] },
        "requests": flying,
        "events": events,
        "sources": Roots::text_in(&bytes).unwrap_or_default(),
        "lock_order": [],
        "values": bound,
        "frames": frames,
    }))
}

/// `tondo dump core`: writes a core as a dump, which every other command
/// then reads.
pub fn convert(core: &Path, executable: Option<&Path>, output: Option<&Path>) -> Result<PathBuf, String> {
    let name = core.to_string_lossy();
    let pid = name.parse::<u32>().ok().filter(|_| !core.exists());
    // A core that comes from elsewhere stays only until it is read: the
    // dump is a thousandth of its size.
    let taken = match (pid, name.as_ref()) {
        (Some(pid), _) => Some(from_coredumpctl(pid, output)?),
        (None, "-") => Some(from_pipe(output)?),
        _ => None,
    };
    let file = taken.as_deref().unwrap_or(core);
    let dump = read(file, executable);
    if let Some(taken) = &taken {
        let _ = std::fs::remove_file(taken);
    }
    let dump = dump?;
    let output = output.map_or_else(|| PathBuf::from(format!("{}.dump.json", name)), Path::to_path_buf);
    let text = serde_json::to_string(&dump).map_err(|e| e.to_string())?;
    std::fs::write(&output, text).map_err(|e| format!("cannot write {}: {e}", output.display()))?;
    Ok(output)
}

/// Where a core goes for a moment: beside the dump, as there may be no room
/// for it in a temporary directory.
fn beside(output: Option<&Path>) -> PathBuf {
    let name = format!("tondo-core-{}", std::process::id());
    match output.and_then(Path::parent).filter(|dir| !dir.as_os_str().is_empty()) {
        Some(dir) => dir.join(name),
        None => PathBuf::from(name),
    }
}

/// The core of process `pid`, out of what systemd keeps.
fn from_coredumpctl(pid: u32, output: Option<&Path>) -> Result<PathBuf, String> {
    let file = beside(output);
    let ran = std::process::Command::new("coredumpctl")
        .args(["dump", &pid.to_string(), "-o"])
        .arg(&file)
        .output()
        .map_err(|e| format!("cannot run coredumpctl: {e}: give the core as a file"))?;
    if !ran.status.success() {
        let _ = std::fs::remove_file(&file);
        return Err(format!("coredumpctl has no core of {pid}: {}", String::from_utf8_lossy(&ran.stderr).trim()));
    }
    Ok(file)
}

/// The core on standard input, as the kernel gives it to `core_pattern`.
fn from_pipe(output: Option<&Path>) -> Result<PathBuf, String> {
    let file = beside(output);
    let mut written = std::fs::File::create(&file).map_err(|e| format!("cannot write {}: {e}", file.display()))?;
    std::io::copy(&mut std::io::stdin(), &mut written).map_err(|e| format!("cannot read the core: {e}"))?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A core that is only the memory `kept`.
    fn stored(test: &str, kept: &[u8]) -> std::fs::File {
        let file = std::env::temp_dir().join(format!("tondo-cores-{test}-{}", std::process::id()));
        std::fs::write(&file, kept).unwrap();
        let core = std::fs::File::open(&file).unwrap();
        std::fs::remove_file(&file).unwrap();
        core
    }

    /// `down(1)` called C, which may take no frame, as `strlen`, or one, or call C
    /// that does, or use the frame pointer for something else. The stack has the
    /// caller of C once, and the values are numbered by it: none is of another call.
    #[test]
    fn a_core_has_the_caller_of_c_that_keeps_no_frame() {
        // `down`, of 256 bytes, with the line 5 from its start: it calls itself up to
        // 0x20 and C up to 0x40.
        let call = |to: u32| [to, 5, 0, 0, 0, u32::MAX].map(u32::to_le_bytes).concat();
        let mut blob = [&4u32.to_le_bytes()[..], &2u32.to_le_bytes(), b"down", &call(0x20), &call(0x40)].concat();
        blob.extend([&[0; 4][..], &3u32.to_le_bytes(), &[0, 10, 0, 0]].concat());
        let files = blob.len();
        blob.extend([&1u32.to_le_bytes()[..], &7u32.to_le_bytes(), b"deep.to\0"].concat());
        let code = Code { functions: vec![(0x1000, 256, 0, 0)], blob: &blob, files, words: None };
        // The frames of `down(1)` to `down(4)`, each with its `n` 16 bytes below.
        let mut stack = vec![0u8; 0x140];
        let put = |stack: &mut [u8], words: &[(usize, u64)]| {
            words.iter().for_each(|&(at, word)| stack[at - 0x7f00..][..8].copy_from_slice(&word.to_le_bytes()));
        };
        for (n, frame) in (1u64..).zip([0x7f40usize, 0x7f80, 0x7fc0, 0x8000]) {
            let (next, back) = if n < 4 { (frame as u64 + 0x40, 0x1020) } else { (0, 0) };
            put(&mut stack, &[(frame, next), (frame + 8, back), (frame - 16, n)]);
        }
        let n = Bound {
            name: "n".to_string(),
            ty: "Int".to_string(),
            slot: None,
            pointer: false,
            constant: None,
            ranges: vec![(0, 256, Located::Frame(-32))],
            scope: u32::MAX,
            from: 0,
            shape: Some(0),
        };
        let tables = HashMap::from([(0, Bindings { saved: Vec::new(), bound: vec![n], records: Vec::new() })]);
        let reading = Reading { tables, shapes: vec!["s Int".to_string()], unwinder: None, callee: &[19] };
        let (called, all) = ([0x5000, 0x1040, 0x1020, 0x1020, 0x1020], &["1", "2", "3", "4"][..]);
        for (what, words, fp, returns, shown) in [
            ("no frame", &[(0x7f10, 0x1040)][..], 0x7f40, &called[..], all),
            ("a frame", &[(0x7f18, 0x7f40), (0x7f20, 0x1040)], 0x7f18, &called, all),
            (
                "C that calls C",
                &[(0x7f10, 0x7f20), (0x7f18, 0x5100), (0x7f20, 0x7f40), (0x7f28, 0x1040)],
                0x7f10,
                &[0x5000, 0x5100, 0x1040, 0x1020, 0x1020, 0x1020],
                all,
            ),
            ("another use", &[(0x7f10, 0x1040)], 0x9000, &called[..2], &[]),
        ] {
            let mut stack = stack.clone();
            put(&mut stack, words);
            let core = stored("c", &stack);
            let kept = vec![Segment { address: 0x7f00, offset: 0, size: 0x140 }];
            let loads = vec![Segment { address: 0x1000, offset: 0, size: 0x100 }];
            let memory = Memory { core: &core, kept, program: &[0; 0x100], loads, bias: 0 };
            let thread = Thread { id: 1, pc: 0x5000, sp: 0x7f10, fp, link: None, registers: [None; 32], left: None };
            assert_eq!(super::stack(&thread, &memory, &code), returns, "{what}");
            let found = values(1, Start::of(&thread, &memory, &code), &memory, &code, &reading);
            let found: Vec<(u64, &str)> =
                found.iter().map(|v| (v["frame"].as_u64().unwrap(), v["value"].as_str().unwrap())).collect();
            assert_eq!(found, (0..).zip(shown.iter().copied()).collect::<Vec<_>>(), "{what}");
        }
    }

    /// A stack that ends in a recursion as `down(1)` takes its frame: at its first
    /// instruction, where only the link says what called it and the frame is that
    /// caller's, and where it saves the caller's register; or in the allocator, which
    /// `down(1)` called and whose frame only the tables tell. Each frame shows its own.
    #[test]
    fn a_core_has_the_caller_of_the_last_call() {
        // `down`, of 256 bytes, with the line 5 from its start and no calls.
        let mut blob =
            [&4u32.to_le_bytes()[..], &[0; 4], b"down", &[0; 4], &3u32.to_le_bytes(), &[0, 10, 0, 0]].concat();
        let files = blob.len();
        blob.extend([&1u32.to_le_bytes()[..], &7u32.to_le_bytes(), b"deep.to\0"].concat());
        let code = Code { functions: vec![(0x1000, 256, 0, 0)], blob: &blob, files, words: None };
        // The frames of `down(1)` to `down(4)`, each a pointer to the next one and
        // where it returns to. 16 bytes below is the `n` of its caller, but for the
        // last call's, which holds what was there.
        let (mut stack, at) = (vec![0u8; 0x140], |frame: u64| (frame - 0x7f00) as usize);
        for (n, frame) in (1u64..).zip([0x7f40u64, 0x7f80, 0x7fc0, 0x8000]) {
            let (next, back) = if n < 4 { (frame + 0x40, 0x1020u64) } else { (0, 0) };
            stack[at(frame)..][..8].copy_from_slice(&next.to_le_bytes());
            stack[at(frame) + 8..][..8].copy_from_slice(&back.to_le_bytes());
            stack[at(frame) - 16..][..8].copy_from_slice(&if n == 1 { 99 } else { n + 1 }.to_le_bytes());
        }
        // The allocator's, below that of `down(1)`: the register, the pointer and where
        // it returns to.
        for (address, value) in [(0x7f18, 1u64), (0x7f20, 0x7f40), (0x7f28, 0x1020)] {
            stack[at(address)..][..8].copy_from_slice(&value.to_le_bytes());
        }
        let core = stored("last", &stack);
        // What `down(1)` saved, once it had.
        stack[at(0x7f30)] = 2;
        let later = stored("last", &stack);
        let memory = |core| {
            let kept = vec![Segment { address: 0x7f00, offset: 0, size: 0x140 }];
            Memory { core, kept, program: &[], loads: Vec::new(), bias: 0 }
        };
        // Its `n` is in a register from the end of the entry on, and what that held
        // is saved from the ninth byte on.
        let n = Bound {
            name: "n".to_string(),
            ty: "Int".to_string(),
            slot: None,
            pointer: false,
            constant: None,
            ranges: vec![(16, 256, Located::Register(19))],
            scope: u32::MAX,
            from: 0,
            shape: Some(0),
        };
        let down = Bindings { saved: vec![(19, -32, 8)], bound: vec![n], records: Vec::new() };
        let tables = HashMap::from([(0, down)]);
        // The allocator's code is from 0x2000 on: at its ninth byte its frame is 32
        // bytes above the stack pointer, with registers 19, 29 and 30 saved in it.
        let common = [&16u32.to_le_bytes()[..], &[0; 4], &[1, 0, 4, 0x78, 30, 0x0c, 31, 0, 0, 0, 0, 0]].concat();
        let range = [0x2000u64.to_le_bytes(), 0x100u64.to_le_bytes()].concat();
        let steps = [0x42, 0x0e, 32, 0x93, 3, 0x9d, 2, 0x9e, 1, 0, 0, 0];
        let table = [&common[..], &32u32.to_le_bytes(), &24u32.to_le_bytes(), &range, &steps, &[0; 4]].concat();
        let unwinder = Unwinder {
            frames: gimli::EhFrame::new(&table, gimli::LittleEndian),
            bases: gimli::BaseAddresses::default().set_eh_frame(0),
            bias: 0,
            frame_register: 29,
        };
        let reading = Reading { tables, shapes: vec!["s Int".to_string()], unwinder: Some(unwinder), callee: &[19] };
        let returns = [0x1020; 4];
        for (pc, fp, held, core, calls, first) in
            [(0x1000, 0x7f80, 2, &core, 3, 1), (0x1004, 0x7f40, 2, &core, 3, 1), (0x2008, 0xbad, 77, &later, 4, 0)]
        {
            let mut registers = [None; 32];
            registers[19] = Some(held);
            let memory = memory(core);
            let mut thread = Thread { id: 1, pc, sp: 0x7f10, fp, link: Some(0x1020), registers, left: None };
            thread.left = reading.unwinder.as_ref().unwrap().out_of(&thread, &code, &memory, reading.callee);
            assert_eq!(super::stack(&thread, &memory, &code), [&[pc], &returns[..calls]].concat());
            let shown = values(1, Start::of(&thread, &memory, &code), &memory, &code, &reading);
            let shown: Vec<(u64, &str)> =
                shown.iter().map(|v| (v["frame"].as_u64().unwrap(), v["value"].as_str().unwrap())).collect();
            assert_eq!(shown, [(0, "1"), (1, "2"), (2, "3"), (3, "4")][first..], "{pc:x}");
        }
    }

    /// C compiled for a processor with vectors realigns the stack where it spills them,
    /// and the tables say its frame and its registers with expressions: a thread that
    /// stopped in it leaves it with its caller's. Where its frame pointer is its
    /// caller's again, and where a register is said by what is not read, nothing is
    /// known, rather than what it holds itself.
    #[test]
    fn a_core_steps_out_of_a_function_that_realigns_its_stack() {
        let code = Code { functions: vec![(0x1000, 256, 0, 0)], blob: &[], files: 0, words: None };
        // The frame is at 0x7fd0; its pointer, at 0x7fa0, goes to the caller's, with
        // r15, where the frame is and rbx below. Before the frame, where it returns to.
        let mut stack = vec![0u8; 0x100];
        for (address, value) in
            [(0x7fc8, 0x1020u64), (0x7fa8, 0x1020), (0x7fa0, 0x7ff0), (0x7f98, 0xf), (0x7f90, 0x7fd0), (0x7f88, 0xb)]
        {
            stack[address - 0x7f00..][..8].copy_from_slice(&value.to_le_bytes());
        }
        let core = stored("realigned", &stack);
        let kept = vec![Segment { address: 0x7f00, offset: 0, size: 0x100 }];
        let memory = Memory { core: &core, kept, program: &[], loads: Vec::new(), bias: 0 };
        // As gcc writes them, for the code from 0x2000 on.
        let common = [&16u32.to_le_bytes()[..], &[0; 4], &[1, 0, 1, 0x78, 16, 0x0c, 7, 8, 0x90, 1, 0, 0]].concat();
        let steps = [
            &[0x45, 0x0c, 10, 0][..],           // 5: the frame is what r10 holds
            &[0x4c, 0x10, 6, 2, 0x76, 0],       // 17: rbp, at what rbp holds
            &[0x42, 0x10, 15, 2, 0x76, 0x78],   // 19: r15, 8 before
            &[0x42, 0x0f, 3, 0x76, 0x70, 0x06], // 21: the frame, what is there 16 before
            &[0x41, 0x10, 3, 2, 0x76, 0x68],    // 22: rbx, 24 before
            &[0x50, 0x0c, 7, 8],                // 38: the frame by rsp again, to return
            &[0x42, 0x0c, 6, 48],               // 40: the frame by rbp
            &[0x16, 3, 2, 0x76, 0x68, 0, 0, 0], // and rbx as an address itself
        ]
        .concat();
        let range = [0x2000u64.to_le_bytes(), 0x100u64.to_le_bytes()].concat();
        let length = (4 + range.len() + steps.len()) as u32;
        assert_eq!(length % 4, 0);
        let table = [&common[..], &length.to_le_bytes(), &24u32.to_le_bytes(), &range, &steps, &[0; 4]].concat();
        let unwinder = Unwinder {
            frames: gimli::EhFrame::new(&table, gimli::LittleEndian),
            bases: gimli::BaseAddresses::default().set_eh_frame(0),
            bias: 0,
            frame_register: 6,
        };
        let out = |pc: u64, sp: u64, fp: u64| {
            let mut registers = [Some(1); 32];
            registers[6] = Some(fp);
            let thread = Thread { id: 1, pc, sp, fp, link: None, registers, left: None };
            let left = unwinder.out_of(&thread, &code, &memory, &[3, 15])?;
            Some((left.returns, left.fp, left.registers[3], left.registers[15]))
        };
        let caller = |rbx| Some((vec![0x1020], 0x7ff0, rbx, Some(0xf)));
        assert_eq!(out(0x2016, 0x7f10, 0x7fa0), caller(Some(0xb)), "in the function");
        assert_eq!(out(0x2016, 0x7f10, 0x9000), None, "with a frame pointer to nowhere");
        assert_eq!(out(0x2026, 0x7fc8, 0x7ff0), None, "as it returns");
        assert_eq!(out(0x2026, 0x7fc8, 0x7fa0), None, "as it returns, with any other");
        assert_eq!(out(0x2028, 0x7f10, 0x7fa0), caller(None), "with a register said as a value");
        // And from a frame that goes on in it.
        let mut registers = [None; 32];
        unwinder.restored(0x2029, 0x7fa0, &mut registers, &memory).unwrap();
        assert_eq!((registers[3], registers[15]), (None, Some(0xf)));
    }
}
