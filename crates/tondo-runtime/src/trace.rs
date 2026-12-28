//! Stack traces (language 15.7): compiled code and the runtime keep the
//! chain of frame pointers, and the program's table maps the return address
//! of each call to its function and source line. A task keeps the trace of
//! where it was spawned, and its spawner's, so a report shows how the
//! program got there across tasks and threads.
//!
//! Reading a trace allocates nothing, so a fault can report one from a
//! signal handler.

use std::fmt::Write;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, AtomicUsize, Ordering};

/// The table the compiler writes: one entry per function of the program,
/// whose `meta` offset in `blob` holds its name's length, its number of
/// calls, the name and, 4-aligned, the calls as `[return offset, line,
/// column, file, type, inlined]`; then its file, the length of its lines
/// and, 4-aligned, its lines: where each run of code of one line starts and
/// its line, as differences from the run before in LEB128, the line's
/// zigzag, line `0` being code of none; then the calls inlined into it, as
/// `[function, line, column, file, parent]`, which `inlined` and `parent`
/// point at in `blob`. At `files` in `blob`: the count of the names these
/// refer to, their files, the types the calls assign and the functions
/// inlined, and each one's length and text, 4-aligned. No name, inlined
/// call or parent is `u32::MAX`.
#[repr(C)]
pub struct Table {
    /// What finds the table in a file, for what reads a core (toolchain 7.5).
    magic: [u8; 16],
    functions: *const Function,
    count: u64,
    blob: *const u8,
    files: u64,
    /// Each `try_call`'s handler, as `[function, return address, handler]`
    /// offsets, in the order of the functions and their code.
    handlers: *const [u32; 3],
    handled: u64,
    /// The static objects a dump shows as constants: their count, then
    /// their addresses; or null.
    words: *const u64,
}

#[repr(C)]
struct Function {
    code: usize,
    size: u32,
    meta: u32,
}

static TABLE: AtomicPtr<Table> = AtomicPtr::new(std::ptr::null_mut());
/// The tables of a live build's patches, in the order they came.
const PATCHES: usize = 4096;
static PATCHED: [AtomicPtr<Table>; PATCHES] = [const { AtomicPtr::new(std::ptr::null_mut()) }; PATCHES];
static PATCHED_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Registers the program's table, before the program answers its tools.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_trace(table: *const Table) {
    TABLE.store(table as *mut Table, Ordering::Release);
}

/// The address of the static object a dump shows as the constant
/// `index` of the program's table.
pub(crate) fn dump_word(index: usize) -> Option<usize> {
    let table = unsafe { TABLE.load(Ordering::Acquire).as_ref() }?;
    if table.words.is_null() {
        return None;
    }
    let count = unsafe { *table.words } as usize;
    (index < count).then(|| unsafe { *table.words.add(index + 1) } as usize)
}

/// Registers a patch's table; false when there is no room for another.
pub(crate) fn add(table: *const Table) -> bool {
    let count = PATCHED_COUNT.load(Ordering::Acquire);
    if count == PATCHES {
        return false;
    }
    PATCHED[count].store(table as *mut Table, Ordering::Release);
    PATCHED_COUNT.store(count + 1, Ordering::Release);
    true
}

/// The program's table, then its patches'.
fn tables() -> impl Iterator<Item = (usize, &'static Table)> {
    let patched = PATCHED_COUNT.load(Ordering::Acquire);
    std::iter::once(&TABLE)
        .chain(&PATCHED[..patched])
        .enumerate()
        .filter_map(|(index, table)| unsafe { table.load(Ordering::Acquire).as_ref() }.map(|table| (index, table)))
}

/// A frame of compiled code: the function and the line it is at, and the
/// type the statement there assigns.
struct Frame {
    function: &'static str,
    file: &'static str,
    line: u32,
    column: u32,
    ty: Option<&'static str>,
}

fn entries(table: &Table) -> &'static [Function] {
    unsafe { std::slice::from_raw_parts(table.functions, table.count as usize) }
}

/// Whether a table's functions lie in its order, as the compiler writes
/// them into one section, which linkers keep.
fn ordered(slot: usize, table: &Table) -> bool {
    static ORDERED: [AtomicU8; PATCHES + 1] = [const { AtomicU8::new(0) }; PATCHES + 1];
    match ORDERED[slot].load(Ordering::Relaxed) {
        0 => {
            let ordered = entries(table).windows(2).all(|pair| pair[0].code < pair[1].code);
            ORDERED[slot].store(if ordered { 1 } else { 2 }, Ordering::Relaxed);
            ordered
        }
        state => state == 1,
    }
}

/// The function a return address is in, or an instruction's address, one past
/// it, as traces keep the place where the code stopped: its table, its start
/// and its entry. The address of a function's first instruction, as it is, is
/// in none, or in the function before.
fn find(address: usize) -> Option<(&'static Table, usize, usize)> {
    let inside = |f: &Function| f.code < address && address <= f.code + f.size as usize;
    tables().find_map(|(slot, table)| {
        let entries = entries(table);
        let index = if ordered(slot, table) {
            let at = entries.partition_point(|f| f.code < address).checked_sub(1)?;
            Some(at).filter(|&at| inside(&entries[at]))?
        } else {
            entries.iter().position(inside)?
        };
        Some((table, entries[index].code, index))
    })
}

/// Where the code that called through `address`, a return address, goes
/// when what it called unwinds from a panic (language 15.9): its
/// `try_call`'s handler.
pub(crate) fn handler(address: usize) -> Option<usize> {
    let (table, start, index) = find(address)?;
    let handlers = unsafe { std::slice::from_raw_parts(table.handlers, table.handled as usize) };
    let key = [index as u32, (address - start) as u32];
    let at = handlers.partition_point(|h| [h[0], h[1]] < key);
    handlers.get(at).filter(|h| [h[0], h[1]] == key).map(|h| start + h[2] as usize)
}

unsafe fn u32_at(blob: *const u8, offset: usize) -> u32 {
    unsafe { (blob.add(offset) as *const u32).read_unaligned() }
}

unsafe fn text_at(blob: *const u8, offset: usize, len: usize) -> &'static str {
    unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(blob.add(offset), len)) }
}

/// The 4-aligned end of `len` bytes from `offset`.
fn aligned(offset: usize, len: usize) -> usize {
    (offset + len + 3) & !3
}

/// The size of a call's entry in a table, and of an inlined call's.
const CALL: usize = 24;
const RECORD: usize = 24;

/// A function of a table: where its entry is in the blob, and its name.
#[derive(Clone, Copy)]
struct Of {
    table: &'static Table,
    meta: usize,
    function: &'static str,
}

impl Of {
    fn new(table: &'static Table, index: usize) -> Of {
        unsafe {
            let meta = (*table.functions.add(index)).meta as usize;
            let function = text_at(table.blob, meta + 8, u32_at(table.blob, meta) as usize);
            Of { table, meta, function }
        }
    }

    /// Where its calls are, and how many.
    fn calls(&self) -> (usize, usize) {
        let blob = self.table.blob;
        unsafe {
            let name_len = u32_at(blob, self.meta) as usize;
            (aligned(self.meta + 8, name_len), u32_at(blob, self.meta + 4) as usize)
        }
    }

    /// Where its lines are: their file, and where they start and end.
    fn lines(&self) -> (u32, usize, usize) {
        let (calls, count) = self.calls();
        let lines = calls + count * CALL;
        let blob = self.table.blob;
        unsafe { (u32_at(blob, lines), lines + 8, lines + 8 + u32_at(blob, lines + 4) as usize) }
    }

    /// Where the record of its inlined call `index` is.
    fn record(&self, index: u32) -> usize {
        let (_, _, end) = self.lines();
        aligned(end, 0) + index as usize * RECORD
    }

    /// The name of the function code is in: the one inlined there, or its own.
    fn name(&self, inlined: u32) -> &'static str {
        match inlined {
            u32::MAX => self.function,
            index => unsafe { named(self.table, u32_at(self.table.blob, self.record(index))) },
        }
    }
}

/// The calls code inlined at `record` was inlined at, from the innermost
/// out: the function each is in, and where the call is.
#[derive(Clone, Copy)]
pub(crate) struct Inlined {
    of: Option<Of>,
    record: u32,
}

impl Iterator for Inlined {
    type Item = (&'static str, &'static str, u32, u32);

    fn next(&mut self) -> Option<Self::Item> {
        let of = self.of.filter(|_| self.record != u32::MAX)?;
        let (blob, at) = (of.table.blob, of.record(self.record));
        unsafe {
            let parent = u32_at(blob, at + 16);
            let call =
                (of.name(parent), named(of.table, u32_at(blob, at + 12)), u32_at(blob, at + 4), u32_at(blob, at + 8));
            self.record = parent;
            Some(call)
        }
    }
}

/// The call a return address of compiled code returns from: its function,
/// and where its entry is in the table's blob. The call that a frame moved with
/// is of no place, and is none here.
fn call(address: usize) -> Option<(Of, usize)> {
    any_call(address).filter(|&(of, site)| unsafe { u32_at(of.table.blob, site + 12) } != u32::MAX)
}

/// Whether the frame that this returns to moved to new code, and only passes on
/// what that returns.
pub(crate) fn moved(address: usize) -> bool {
    any_call(address).is_some() && call(address).is_none()
}

/// The names of the functions that the code at a return address is of: the one
/// it is in and those inlined there. None for what the compiler writes to call one
/// by another convention, as a task's first call: it has a table for its handler
/// alone, and no name nor statement.
pub(crate) fn functions(address: usize) -> Vec<&'static str> {
    let own = find(address).map(|(table, _, index)| Of::new(table, index).function);
    let mut names: Vec<_> = own.into_iter().chain(frames(address).map(|frame| frame.function)).collect();
    names.retain(|name| !name.is_empty());
    names.sort_unstable();
    names.dedup();
    names
}

fn any_call(address: usize) -> Option<(Of, usize)> {
    let (table, start, index) = find(address)?;
    let of = Of::new(table, index);
    let (sites, calls) = of.calls();
    let offset = (address - start) as u32;
    let site = (0..calls).map(|k| sites + k * CALL).find(|&site| unsafe { u32_at(table.blob, site) } == offset)?;
    Some((of, site))
}

/// The frames of compiled code a return address stands for, innermost
/// first: the call's, in the function inlined there when one is, and one
/// for each call it was inlined at, out to the function the code is in.
fn frames(address: usize) -> impl Iterator<Item = Frame> {
    let found = call(address).map(|(of, site)| unsafe {
        let blob = of.table.blob;
        let (ty, inlined) = (u32_at(blob, site + 16), u32_at(blob, site + 20));
        let frame = Frame {
            function: of.name(inlined),
            file: named(of.table, u32_at(blob, site + 12)),
            line: u32_at(blob, site + 4),
            column: u32_at(blob, site + 8),
            ty: (ty != u32::MAX).then(|| named(of.table, ty)),
        };
        (frame, Inlined { of: Some(of), record: inlined })
    });
    let (first, outer) = match found {
        Some((frame, outer)) => (Some(frame), outer),
        None => (None, Inlined { of: None, record: u32::MAX }),
    };
    let outer = outer.map(|(function, file, line, column)| Frame { function, file, line, column, ty: None });
    first.into_iter().chain(outer)
}

/// The frame of compiled code a return address belongs to: the innermost
/// of its frames.
fn resolve(address: usize) -> Option<Frame> {
    frames(address).next()
}

/// A number in LEB128 at `cursor`, which it moves past it.
unsafe fn leb128(blob: *const u8, cursor: &mut usize, end: usize) -> u64 {
    let (mut value, mut shift) = (0u64, 0);
    while *cursor < end {
        let byte = unsafe { *blob.add(*cursor) };
        *cursor += 1;
        value |= ((byte & 0x7f) as u64) << shift;
        shift += 7;
        if byte & 0x80 == 0 {
            break;
        }
    }
    value
}

/// The name a table's files list has at `index`.
unsafe fn named(table: &Table, index: u32) -> &'static str {
    let blob = table.blob;
    let mut cursor = table.files as usize + 4;
    for _ in 0..index {
        cursor = aligned(cursor + 4, unsafe { u32_at(blob, cursor) } as usize);
    }
    unsafe { text_at(blob, cursor + 4, u32_at(blob, cursor) as usize) }
}

/// The file and line of the statement whose code holds `pc`, and the call
/// it was inlined at, when it was.
fn located(pc: usize) -> Option<(&'static str, u32, &'static str, Inlined)> {
    line_at(pc, false)
}

/// `located`, which with `entry` gives a function's first line for the code
/// before it, where the function takes its frame.
fn line_at(pc: usize, entry: bool) -> Option<(&'static str, u32, &'static str, Inlined)> {
    let (table, start, index) = find(pc + 1)?;
    let of = Of::new(table, index);
    let (file, mut cursor, end) = of.lines();
    let offset = (pc - start) as u64;
    let (mut at, mut line, mut found) = (0u64, 0i64, (0i64, 0u64));
    unsafe {
        while cursor < end {
            at += leb128(table.blob, &mut cursor, end);
            let zigzag = leb128(table.blob, &mut cursor, end);
            line += (zigzag >> 1) as i64 ^ -((zigzag & 1) as i64);
            let inlined = leb128(table.blob, &mut cursor, end);
            if at > offset && !(entry && found.0 == 0) {
                break;
            }
            found = (line, inlined);
        }
        let (line, inlined) = found;
        let record = (inlined as u32).wrapping_sub(1);
        let file = match record {
            u32::MAX => file,
            record => u32_at(table.blob, of.record(record) + 20),
        };
        (line > 0 && file != u32::MAX)
            .then(|| (named(table, file), line as u32, of.name(record), Inlined { of: Some(of), record }))
    }
}

/// The frames code stands for, as `frames`: from the innermost out, each
/// with its inlined call, `u32::MAX` for the function's own, and its place.
pub(crate) fn scopes_at(address: usize) -> Vec<(u32, String)> {
    let (first, mut outer) = match call(address) {
        Some((of, site)) => unsafe {
            let blob = of.table.blob;
            let record = u32_at(blob, site + 20);
            let (file, line) = (named(of.table, u32_at(blob, site + 12)), u32_at(blob, site + 4));
            ((record, format!("{file}:{line} in {}", of.name(record))), Inlined { of: Some(of), record })
        },
        None => match located(address.saturating_sub(1)) {
            Some((file, line, function, inlined)) => {
                ((inlined.record, format!("{file}:{line} in {function}")), inlined)
            }
            None => return Vec::new(),
        },
    };
    let mut out = vec![first];
    while let Some((function, file, line, _)) = outer.next() {
        out.push((outer.record, format!("{file}:{line} in {function}")));
    }
    out
}

/// The number of the function a return address is in, and where it starts.
pub(crate) fn function_at(address: usize) -> Option<(usize, usize)> {
    find(address).map(|(_, start, index)| (index, start))
}

/// The function a return address is in: the number of its code, as `image`
/// gives it, and its own number there.
pub(crate) fn numbered_at(address: usize) -> Option<(usize, usize)> {
    Some((image(address)?, function_at(address)?.0))
}

/// How many patches came, which is the number of the last one's code.
pub(crate) fn patches() -> usize {
    PATCHED_COUNT.load(Ordering::Acquire)
}

/// Where the program's function numbered `index` starts.
pub(crate) fn function_start(index: usize) -> Option<usize> {
    tables().next().and_then(|(_, table)| entries(table).get(index).map(|function| function.code))
}

/// The code of a function: its name, where it starts and ends, and where
/// each of its lines starts.
pub(crate) struct Code {
    pub(crate) function: &'static str,
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) lines: Vec<(usize, &'static str, u32)>,
}

/// The code of the function `address` is in.
pub(crate) fn code_at(address: usize) -> Option<Code> {
    let (table, start, index) = find(address + 1)?;
    let of = Of::new(table, index);
    let (file, mut cursor, end) = of.lines();
    let (mut at, mut line, mut lines) = (0u64, 0i64, Vec::new());
    unsafe {
        while cursor < end {
            at += leb128(table.blob, &mut cursor, end);
            let zigzag = leb128(table.blob, &mut cursor, end);
            line += (zigzag >> 1) as i64 ^ -((zigzag & 1) as i64);
            let record = (leb128(table.blob, &mut cursor, end) as u32).wrapping_sub(1);
            let file = match record {
                u32::MAX => file,
                record => u32_at(table.blob, of.record(record) + 20),
            };
            if line > 0 && file != u32::MAX {
                lines.push((start + at as usize, named(table, file), line as u32));
            }
        }
    }
    Some(Code { function: of.function, start, end: start + entries(table)[index].size as usize, lines })
}

/// Where `line` of `function` starts, as a stop at it is there.
pub(crate) fn line_start(function: &str, line: u32) -> Option<usize> {
    let starts = tables().flat_map(|(_, table)| {
        let of = move |index: usize| Of::new(table, index);
        entries(table).iter().enumerate().filter(move |(index, _)| of(*index).function == function).map(|(_, f)| f.code)
    });
    starts.filter_map(code_at).find_map(|code| code.lines.iter().find(|l| l.2 == line).map(|l| l.0))
}

/// Where a walk of the stack from `fp` should start to reach compiled code:
/// at `fp`, unless no frame of compiled code follows it, because code
/// without frame pointers in between, as Rust's standard library, used the
/// register for its own values. Then the stack above the frames the chain
/// reaches is searched for the first return to a call of compiled code
/// whose chain of frame records holds from there to the stack's end: a few
/// kilobytes above, where the runtime's own calls end.
pub(crate) fn through(fp: usize, bounds: (usize, usize)) -> usize {
    searched(fp, bounds, |address| resolve(address).is_some())
}

/// `through`, with what tells a return to compiled code. A word that looks
/// like one may be left from a call that returned, where a frame of the
/// library now keeps what it has not written yet: its record is taken only
/// where its chain holds, as `holds` says.
fn searched(fp: usize, bounds: (usize, usize), compiled: impl Fn(usize) -> bool) -> usize {
    if walk(fp, bounds).any(&compiled) {
        return fp;
    }
    let start = past_own(fp, bounds).max(bounds.0 + 8).next_multiple_of(8);
    let found = (start..bounds.1.saturating_sub(8)).step_by(8).take(1024).find(|&slot| {
        let word = unsafe { *(slot as *const usize) };
        compiled(word) && holds(slot - 8, bounds, &compiled)
    });
    found.map_or(fp, |slot| slot - 8)
}

/// Where the frames that the chain from `fp` reaches end, each returning
/// into code and linking to the next past it, up to the trampoline's
/// record, the first of a task's stack, which returns into none
/// (`tasks::first_record`). A word left inside them may link to them, as
/// they are where a call was; the caller of compiled code is above them,
/// and above the trampoline's record nothing is but the registers its
/// frame keeps on arm64 Linux: the search ends at the top.
fn past_own(fp: usize, (bottom, top): (usize, usize)) -> usize {
    let (mut at, mut end) = (fp, fp);
    while at >= bottom && at.is_multiple_of(8) && at.checked_add(16).is_some_and(|after| after <= top) {
        let (next, address) = unsafe { (*(at as *const usize), *((at + 8) as *const usize)) };
        if next == 0 && unsafe { crate::tasks::first_record(at, top) } {
            return top;
        }
        if !super::unwinding::in_code(address) {
            break;
        }
        end = at + 16;
        if next <= at {
            break;
        }
        at = next;
    }
    end
}

/// Whether the chain of frame records from `record` holds to the stack's
/// end: each returns into code, compiled code's or that of an object the
/// program loaded (`unwinding::in_code`), and links to the next past it
/// within the stack, up to one whose frame pointer is 0. There the frames
/// that start a thread return into code, and the trampoline's record, the
/// first of a task's stack, into none (`tasks::first_record`): on x86-64
/// nothing wrote one beside it, and on arm64 its address is the
/// trampoline's own, which follows no call. A word left from a call that
/// returned links to a frame that has gone, or to none, sooner or later.
fn holds(record: usize, (_, top): (usize, usize), compiled: impl Fn(usize) -> bool) -> bool {
    let mut at = record;
    loop {
        let (next, address) = unsafe { (*(at as *const usize), *((at + 8) as *const usize)) };
        if next == 0 && unsafe { crate::tasks::first_record(at, top) } {
            return true;
        }
        if address != 0 && !compiled(address) && !super::unwinding::in_code(address) {
            return false;
        }
        if next == 0 {
            return address != 0;
        }
        let within = next > at && next.is_multiple_of(8) && next.checked_add(16).is_some_and(|end| end <= top);
        if address == 0 || !within {
            return false;
        }
        at = next;
    }
}

/// Whether the instruction at `pc` is compiled code's.
pub(crate) fn compiled(pc: usize) -> bool {
    find(pc + 1).is_some()
}

/// What a trace shows for an address of compiled code: the function, and
/// where the function calls another, the file and line and the type the
/// statement there assigns; and the calls the code was inlined at.
pub(crate) struct Described {
    pub function: &'static str,
    pub at: Option<(&'static str, u32)>,
    pub ty: Option<&'static str>,
    pub inlined: Inlined,
}

/// Where a return address of compiled code is: the function, and the file,
/// line and column of the call.
pub(crate) fn position(address: usize) -> Option<(&'static str, &'static str, u32, u32)> {
    resolve(address).map(|frame| (frame.function, frame.file, frame.line, frame.column))
}

pub(crate) fn describe(address: usize) -> Option<Described> {
    if let Some((of, site)) = call(address) {
        let mut frames = frames(address);
        let frame = frames.next()?;
        let inlined = Inlined { of: Some(of), record: unsafe { u32_at(of.table.blob, site + 20) } };
        return Some(Described { function: frame.function, at: Some((frame.file, frame.line)), ty: frame.ty, inlined });
    }
    // The instruction before a return address is the call: one that ends a
    // function returns to the first byte of the next.
    if let Some((file, line, function, inlined)) = located(address.saturating_sub(1)) {
        return Some(Described { function, at: Some((file, line)), ty: None, inlined });
    }
    let (table, _, index) = find(address)?;
    let function = Of::new(table, index).function;
    Some(Described { function, at: None, ty: None, inlined: Inlined { of: None, record: u32::MAX } })
}

/// Which code a return address is in: the program's, 0, or that of its patch
/// of this number, counted from 1 as they came.
pub(crate) fn image(address: usize) -> Option<usize> {
    let (of, ..) = find(address)?;
    tables().find(|(_, table)| std::ptr::eq(*table, of)).map(|(image, _)| image)
}

/// The frame pointer of the function this inlines into.
#[inline(always)]
pub(crate) fn frame_pointer() -> usize {
    let fp: usize;
    unsafe {
        #[cfg(target_arch = "x86_64")]
        std::arch::asm!("mov {}, rbp", out(reg) fp, options(nomem, nostack, preserves_flags));
        #[cfg(target_arch = "aarch64")]
        std::arch::asm!("mov {}, x29", out(reg) fp, options(nomem, nostack, preserves_flags));
    }
    fp
}

/// The return addresses on a stack from the frame `fp` on, innermost
/// first. Each frame record holds the caller's frame pointer and the return
/// address; frame pointers grow towards the top of the stack, and anything
/// else ends the walk.
#[derive(Clone)]
pub(crate) struct Walk {
    fp: usize,
    bottom: usize,
    top: usize,
}

pub(crate) fn walk(fp: usize, (bottom, top): (usize, usize)) -> Walk {
    Walk { fp, bottom, top }
}

/// A frame of a task's stack (`callers`).
pub(crate) struct Caller {
    /// Its frame pointer.
    pub fp: usize,
    /// The return address into it.
    pub address: usize,
    /// Whether it is known by its call of C and not by the frames below it,
    /// which say nothing of its registers.
    pub apart: bool,
}

/// The callers on a stack from the frame `fp` on, innermost first, through
/// the functions of C that called the program back: C built without frame
/// pointers ends a walk, or takes it past the function that called C. `calls`
/// are the calls of C made on that stack, innermost first: the frame of the
/// code that made each, and where in it.
pub(crate) fn callers<C: Iterator<Item = (usize, usize)> + Clone>(
    fp: usize,
    bounds: (usize, usize),
    calls: C,
) -> Callers<impl Iterator<Item = (usize, usize)> + Clone> {
    let mut calls = calls.filter(move |&(frame, _)| frame > fp);
    let call = calls.next().unwrap_or(NO_CALL);
    Callers { walk: walk(fp, bounds), calls, call, last: (0, 0) }
}

/// What `Callers` has for the next call of C when there is none: a frame
/// above all.
const NO_CALL: (usize, usize) = (usize::MAX, 0);

#[derive(Clone)]
pub(crate) struct Callers<C> {
    walk: Walk,
    /// The next call of C, and those after it.
    call: (usize, usize),
    calls: C,
    /// The frame it gave last, and the address in it.
    last: (usize, usize),
}

impl<C: Iterator<Item = (usize, usize)>> Iterator for Callers<C> {
    type Item = Caller;

    #[inline]
    fn next(&mut self) -> Option<Caller> {
        let address = self.walk.next();
        // One comparison for a frame past the call's and for one of 0, where
        // the chain breaks.
        match address.filter(|_| self.walk.fp.wrapping_sub(1) < self.call.0) {
            Some(address) => {
                self.last = (self.walk.fp, address);
                Some(Caller { fp: self.walk.fp, address, apart: false })
            }
            None => self.past(address),
        }
    }
}

impl<C: Iterator<Item = (usize, usize)>> Callers<C> {
    /// Where the chain ends, or passes the next call of C: goes on at that
    /// call.
    #[cold]
    fn past(&mut self, address: Option<usize>) -> Option<Caller> {
        if self.call == NO_CALL {
            return address.map(|address| Caller { fp: self.walk.fp, address, apart: false });
        }
        let (frame, from) = std::mem::replace(&mut self.call, self.calls.next().unwrap_or(NO_CALL));
        self.walk.fp = frame;
        // C with frame pointers returns into the function that called it.
        let function = |address| function_at(address).map(|(function, _)| function);
        if self.last.0 == frame && function(self.last.1) == function(from) {
            return self.next();
        }
        self.last = (frame, from);
        Some(Caller { fp: frame, address: from, apart: true })
    }
}

/// `callers` on the running task's own stack.
pub(crate) fn own_callers(fp: usize, bounds: (usize, usize)) -> Callers<impl Iterator<Item = (usize, usize)> + Clone> {
    callers(fp, bounds, crate::tasks::own_calls(bounds))
}

/// The return addresses of the running task's own stack from the frame `fp`
/// on, innermost first.
pub(crate) fn own(fp: usize, bounds: (usize, usize)) -> impl Iterator<Item = usize> + Clone {
    own_callers(fp, bounds).map(|caller| caller.address)
}

/// Whether a frame's record is at `fp`, or a number that a library's code left in the
/// register: a frame's leads to the program's code or the runtime's, through those of
/// the library.
#[cfg(target_os = "linux")]
fn framed(fp: usize, bounds: (usize, usize)) -> bool {
    walk(fp, bounds).take(16).any(|back| function_at(back).is_some() || super::unwinding::in_own_code(back))
}

#[cfg(not(target_os = "linux"))]
fn framed(_: usize, _: (usize, usize)) -> bool {
    true
}

/// The call of C that the running task is inside at `pc`, as a signal finds
/// it: the frame of the code that made it, and where in it. The runtime's own
/// code, which a function that C called back may have called, is in none. The
/// thread itself says so (`Runner::IN_C`), and not the frames on the stack: a
/// register of C's that is no frame pointer may lead to those that the calls
/// before this one left there.
pub(crate) fn in_c(pc: usize) -> Option<(usize, usize)> {
    crate::tasks::c_frame().filter(|_| !compiled(pc))
}

/// The return addresses of the running task's stack where a signal stopped
/// it, at `pc` with the frame pointer `fp`: in C, which may keep no frame
/// pointers, from where the program called it.
pub(crate) fn interrupted(pc: usize, fp: usize, bounds: (usize, usize)) -> impl Iterator<Item = usize> + Clone {
    outside_c(in_c(pc), fp, bounds, crate::tasks::own_calls(bounds))
}

fn outside_c(
    called: Option<(usize, usize)>,
    fp: usize,
    bounds: (usize, usize),
    calls: impl Iterator<Item = (usize, usize)> + Clone,
) -> impl Iterator<Item = usize> + Clone {
    let (fp, from) = called.map_or((fp, None), |(called, from)| (called, Some(from)));
    from.into_iter().chain(callers(fp, bounds, calls).map(|caller| caller.address))
}

/// The same for the handler of the signal, on the thread of `here`.
pub(crate) fn interrupted_at(
    here: Option<&crate::tasks::Here>,
    pc: usize,
    fp: usize,
) -> impl Iterator<Item = usize> + Clone {
    let called = here.and_then(|here| here.c_frame()).filter(|_| !compiled(pc));
    let bounds = here.and_then(|here| here.stack_bounds()).unwrap_or((0, 0));
    outside_c(called, fp, bounds, crate::tasks::Here::own_calls(here, bounds))
}

impl Iterator for Walk {
    type Item = usize;

    fn next(&mut self) -> Option<usize> {
        let fp = self.fp;
        // A frame of code built without frame pointers, as a library's, may
        // leave any number where the next one goes: near the top of memory,
        // adding to it wraps.
        if fp < self.bottom || fp.checked_add(16).is_none_or(|end| end > self.top) || !fp.is_multiple_of(8) {
            return None;
        }
        let (next, address) = unsafe { (*(fp as *const usize), *((fp + 8) as *const usize)) };
        self.fp = if next > fp { next } else { 0 };
        // The trampoline's record, a task's first, returns into no call: on
        // arm64 it holds the trampoline's own address, whose byte before is
        // another function's.
        if next == 0 && unsafe { crate::tasks::first_record(fp, self.top) } {
            return None;
        }
        (address != 0).then_some(address)
    }
}

/// The return addresses of the running task's stack from here.
pub(crate) fn here_frames() -> Vec<usize> {
    here().collect()
}

/// The frames of compiled code of the running task from here, innermost
/// first, with their inlined calls: function, file, line and column.
pub(crate) fn here_compiled() -> Vec<(&'static str, &'static str, u32, u32)> {
    here()
        .flat_map(frames)
        .filter(|f| !spawn_body(f.function))
        .map(|f| (f.function, f.file, f.line, f.column))
        .collect()
}

/// The running task's stack from here: from the function this inlines
/// into, which it does whatever the compiler would choose.
#[inline(always)]
fn here() -> impl Iterator<Item = usize> + Clone {
    let fp = frame_pointer();
    own(fp, crate::tasks::stack_bounds().unwrap_or((0, 0)))
}

/// Where a task was started: the trace of its spawn and its spawner's
/// origin, or a thread of C that called back. Always behind an `Arc`.
#[allow(clippy::large_enum_variant)]
pub(crate) enum Origin {
    Spawned { addresses: [usize; SPAWN_DEPTH], count: usize, parent: Option<&'static Origin>, depth: usize },
    Foreign,
}

impl Origin {
    /// The return addresses of the spawn, innermost first.
    pub(crate) fn frames(&self) -> &[usize] {
        match self {
            Origin::Spawned { addresses, count, .. } => &addresses[..*count],
            Origin::Foreign => &[],
        }
    }
}

/// The frames a spawn keeps, in the origin itself: one allocation a spawn.
const SPAWN_DEPTH: usize = 30;

/// The origins a chain keeps: a pipeline of tasks that each spawn the next
/// would otherwise hold all of them.
const ORIGINS: usize = 16;

/// Where every callback that a thread of C makes comes from.
pub(crate) static FOREIGN: Origin = Origin::Foreign;

/// The origins kept, by their frames, depth and parent.
type Kept = std::collections::HashMap<([usize; SPAWN_DEPTH], usize, usize, usize), &'static Origin>;

/// The origin of a task the running one spawns from here. An origin is
/// kept for the life of the program, one for each place a task spawns from
/// and origin of that task, of which a program has few: a task holds its
/// own without a count, which every task spawned from one place would
/// change, on whatever core it ends.
#[inline(always)]
pub(crate) fn spawned(parent: Option<&'static Origin>) -> &'static Origin {
    let mut addresses = [0; SPAWN_DEPTH];
    let (fp, bounds) = (frame_pointer(), crate::tasks::stack_bounds().unwrap_or((0, 0)));
    // Each spawn pays for this walk, and almost none is under a call of C.
    let count = match crate::tasks::under_c() {
        false => fill(&mut addresses, walk(fp, bounds)),
        true => spawned_under_c(&mut addresses, fp, bounds),
    };
    let depth = match parent {
        Some(Origin::Spawned { depth, .. }) => depth + 1,
        _ => 1,
    };
    let parent = parent.filter(|_| depth < ORIGINS);
    // A loop spawns from the same places many times, from several when its
    // turns run four at a time: the last few origins serve them all,
    // without a look at the others.
    thread_local! {
        static LAST: std::cell::Cell<[Option<&'static Origin>; RECENT]> = const { std::cell::Cell::new([None; RECENT]) };
    }
    let same = |origin: &Origin| {
        matches!(origin, Origin::Spawned { addresses: a, count: c, parent: p, depth: d }
        if a[..*c] == addresses[..count] && p.map(std::ptr::from_ref) == parent.map(std::ptr::from_ref) && *d == depth)
    };
    let mut recent = LAST.get();
    if let Some(found) = recent.iter().flatten().find(|origin| same(origin)) {
        return found;
    }
    static KEPT: Mutex<Option<Kept>> = Mutex::new(None);
    let key = (addresses, count, depth, parent.map_or(0, |p| std::ptr::from_ref(p) as usize));
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    let origin = *kept
        .get_or_insert_with(Default::default)
        .entry(key)
        .or_insert_with(|| Box::leak(Box::new(Origin::Spawned { addresses, count, parent, depth })));
    recent.rotate_right(1);
    recent[0] = Some(origin);
    LAST.set(recent);
    origin
}

#[cold]
#[inline(never)]
fn spawned_under_c(addresses: &mut [usize; SPAWN_DEPTH], fp: usize, bounds: (usize, usize)) -> usize {
    fill(addresses, own(fp, bounds))
}

/// The first addresses of a walk, and how many there are.
#[inline(always)]
fn fill(addresses: &mut [usize; SPAWN_DEPTH], walk: impl Iterator<Item = usize>) -> usize {
    let mut count = 0;
    for (slot, address) in addresses.iter_mut().zip(walk) {
        *slot = address;
        count += 1;
    }
    count
}

/// The origins each thread keeps at hand.
const RECENT: usize = 8;

/// The runs of the same frame of compiled code in a stack, innermost
/// first, as in a recursion: each frame and how many times it repeats.
fn runs(frames: impl Iterator<Item = Frame>) -> impl Iterator<Item = (Frame, usize)> {
    // The body of `spawn call()` only makes the call, and a trace shows the
    // spawn as the task's origin instead.
    let mut frames = frames.filter(|f| !spawn_body(f.function)).peekable();
    // A test's trace ends at the test, or the suite whose setup it is in,
    // without the suites and the runner around it.
    let mut ended = false;
    std::iter::from_fn(move || {
        if ended {
            return None;
        }
        let frame = frames.next()?;
        ended = frame.function.starts_with("test ") || frame.function.starts_with("suite ");
        let mut times = 1;
        // The same as the trace shows it, whatever type its call assigns.
        let shown = |f: &Frame| (f.function, f.file, f.line, f.column);
        while frames.next_if(|next| shown(next) == shown(&frame)).is_some() {
            times += 1;
        }
        Some((frame, times))
    })
}

/// Whether a function is the body of a `spawn`, which the compiler names
/// `spawn` and the function it calls.
fn spawn_body(function: &str) -> bool {
    function == "spawn" || function.starts_with("spawn ")
}

/// The lines a long trace shows from its start and from its end.
const HEAD: usize = 40;
const TAIL: usize = 20;

/// Writes the lines of a trace under `title`, each on a new line, if it
/// has frames of compiled code; a long one without its middle.
fn write_lines<I: Iterator<Item = Frame>>(out: &mut dyn Write, title: &str, frames: impl Fn() -> I) {
    let (lines, width) = runs(frames()).fold((0, 0), |(n, w), (f, _)| (n + 1, w.max(f.function.len())));
    if lines == 0 {
        return;
    }
    let _ = write!(out, "\n{title}:");
    let mut hidden = 0;
    for (index, (frame, times)) in runs(frames()).enumerate() {
        if lines > HEAD + TAIL && (HEAD..lines - TAIL).contains(&index) {
            hidden += times;
            if index == lines - TAIL - 1 {
                let _ = write!(out, "\n  ... {hidden} more frames");
            }
            continue;
        }
        let _ = write!(out, "\n  {:width$}  {}:{}", frame.function, frame.file, frame.line);
        if frame.column > 0 {
            let _ = write!(out, ":{}", frame.column);
        }
        if times > 1 {
            let _ = write!(out, "  ({times} times)");
        }
    }
}

/// Writes a stack under `title`, and where its task was started.
pub(crate) fn write_stack<I: Iterator<Item = usize>>(
    out: &mut dyn Write,
    title: &str,
    addresses: impl Fn() -> I,
    origin: Option<&Origin>,
) {
    write_lines(out, title, || addresses().flat_map(frames));
    write_origins(out, origin);
}

/// Where a task was started, and the tasks that started it.
fn write_origins(out: &mut dyn Write, mut origin: Option<&Origin>) {
    while let Some(found) = origin {
        match found {
            Origin::Spawned { addresses, count, parent, depth } => {
                write_lines(out, "in a task spawned at", || addresses[..*count].iter().copied().flat_map(frames));
                if parent.is_none() && *depth >= ORIGINS {
                    let _ = write!(out, "\n(and {ORIGINS} or more tasks before it)");
                }
                origin = *parent;
            }
            Origin::Foreign => {
                let _ = write!(out, "\nin a callback that a thread of C made");
                origin = None;
            }
        }
    }
}

/// Where the program's own code is in the running task's stack: the first
/// frame outside the standard library, which a panic inside it points at.
pub(crate) fn caller() -> Option<String> {
    place(here().flat_map(frames))
}

/// `caller`, in the stack of a task found where it was.
pub(crate) fn place_of(stack: &[usize]) -> Option<String> {
    place(found(stack))
}

fn place(mut frames: impl Iterator<Item = Frame>) -> Option<String> {
    let Frame { file, line, column, .. } = frames.find(|frame| !frame.file.starts_with("<std>/"))?;
    let column = if column > 0 { format!(":{column}") } else { String::new() };
    Some(format!("{file}:{line}{column}"))
}

/// The trace of the running task from here, and where it was started, as
/// the lines that follow a report.
pub(crate) fn report() -> String {
    let walk = here();
    stack(walk, crate::tasks::origin(), "stack")
}

/// The frames of the running task from here and of the tasks that
/// started it, as the JSON array of a panic's `stack` (toolchain 7.5): each
/// with its function, its place, `task`, 0 here and one more for each task
/// further back, and how many `times` it repeats in a row.
pub(crate) fn report_json() -> String {
    let mut out = String::new();
    write_frames_json(&mut out, here().flat_map(frames), crate::tasks::origin());
    out
}

/// A text as a JSON string, without allocating, as a signal handler may.
pub(crate) fn write_quoted(out: &mut dyn Write, text: &str) {
    let _ = out.write_char('"');
    for c in text.chars() {
        let _ = match c {
            '"' => out.write_str("\\\""),
            '\\' => out.write_str("\\\\"),
            '\n' => out.write_str("\\n"),
            '\t' => out.write_str("\\t"),
            '\r' => out.write_str("\\r"),
            c if (c as u32) < 0x20 => write!(out, "\\u{:04x}", c as u32),
            c => out.write_char(c),
        };
    }
    let _ = out.write_char('"');
}

/// The frames of a stack and of the tasks that started it, as a JSON array
/// (see `report_json`), without allocating.
fn write_frames_json(out: &mut dyn Write, stack: impl Iterator<Item = Frame>, origin: Option<&Origin>) {
    let mut first = true;
    let mut push = |out: &mut dyn Write, task: usize, stack: &mut dyn Iterator<Item = Frame>| {
        for (frame, times) in runs(stack) {
            let _ = out.write_str(if first { "{\"function\":" } else { ",{\"function\":" });
            first = false;
            write_quoted(out, frame.function);
            let _ = write!(out, ",\"source\":{{\"column\":{},\"file\":", frame.column.max(1));
            write_quoted(out, frame.file);
            let _ = write!(out, ",\"line\":{}}},\"task\":{task},\"times\":{times}}}", frame.line);
        }
    };
    let _ = out.write_char('[');
    let mut stack = stack;
    push(out, 0, &mut stack);
    let mut origin = origin;
    let mut task = 1;
    while let Some(Origin::Spawned { addresses, count, parent, .. }) = origin {
        push(out, task, &mut addresses[..*count].iter().copied().flat_map(frames));
        task += 1;
        origin = *parent;
    }
    let _ = out.write_char(']');
}

/// The frames of code that was stopped at any instruction, whose place has a
/// line and no column, innermost first.
fn stopped(place: Option<(&'static str, u32, &'static str, Inlined)>) -> impl Iterator<Item = Frame> {
    let (frame, outer) = match place {
        Some((file, line, function, outer)) => (Some(Frame { function, file, line, column: 0, ty: None }), outer),
        None => (None, Inlined { of: None, record: u32::MAX }),
    };
    let outer = outer.map(|(function, file, line, column)| Frame { function, file, line, column, ty: None });
    frame.into_iter().chain(outer)
}

/// The frames of a stack whose first address may be where a signal found its
/// task, at any instruction, and not only at a call.
fn found(stack: &[usize]) -> impl Iterator<Item = Frame> {
    let at = stack.first().filter(|&&first| call(first).is_none()).and_then(|first| located(first - 1));
    let called = &stack[usize::from(at.is_some())..];
    stopped(at).chain(called.iter().copied().flat_map(frames))
}

/// The stack of a task found where it was (`found`), under `title`, and the
/// origins of the task.
pub(crate) fn running(stack: &[usize], origin: Option<&Origin>, title: &str) -> String {
    let mut out = String::new();
    write_lines(&mut out, title, || found(stack));
    write_origins(&mut out, origin);
    out
}

/// A stack and the origins of its task, under `title`.
pub(crate) fn stack(walk: impl Iterator<Item = usize> + Clone, origin: Option<&Origin>, title: &str) -> String {
    let mut out = String::new();
    write_stack(&mut out, title, || walk.clone(), origin);
    out
}

// ---------------------------------------------------------------------------
// Faults
// ---------------------------------------------------------------------------

/// What reports a fault writes to: standard error, through a buffer on the
/// stack, since a signal handler cannot allocate.
struct Stderr {
    buffer: [u8; 512],
    len: usize,
}

impl Stderr {
    fn flush(&mut self) {
        write_all(2, &self.buffer[..self.len]);
        self.len = 0;
    }
}

/// Writes to a file descriptor, as a signal handler may.
pub(crate) fn write_all(fd: i32, bytes: &[u8]) -> usize {
    let mut written = 0;
    while written < bytes.len() {
        match unsafe { libc::write(fd, bytes[written..].as_ptr().cast(), bytes.len() - written) } {
            n @ 1.. => written += n as usize,
            -1 if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted => {}
            _ => break,
        }
    }
    written
}

impl Write for Stderr {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        for &byte in text.as_bytes() {
            if self.len == self.buffer.len() {
                self.flush();
            }
            self.buffer[self.len] = byte;
            self.len += 1;
        }
        Ok(())
    }
}

/// The stack a thread reports a fault on: its own stack may be the one
/// that is full. As large as that of the thread that answers the tools, as the
/// copy that shows a dump's values, with the program's views, runs on it. Only
/// what is touched of it is memory.
const SIGNAL_STACK: usize = 1024 * 1024;

/// The signal stacks of a program's threads that ended, for those that
/// start: mapping and unmapping one took longer than a call that a new
/// thread of C makes. A library keeps none, which would stay mapped after
/// it unloads.
static SPARE_SIGNAL_STACKS: Mutex<Vec<usize>> = Mutex::new(Vec::new());
const SPARE_SIGNAL_LIMIT: usize = 64;

/// The profiler's signal no longer comes to this thread.
pub(crate) fn block_profiler() {
    unsafe {
        let mut profiler: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut profiler);
        libc::sigaddset(&mut profiler, libc::SIGPROF);
        libc::pthread_sigmask(libc::SIG_BLOCK, &profiler, std::ptr::null_mut());
    }
}

/// Frees a thread's signal stack, as it ends or as a library ends.
pub(crate) fn free_signal_stack(stack: *mut libc::c_void) {
    if stack.is_null() {
        return;
    }
    // The thread ends, or the process, whose `exit` on macOS drops it
    // before a trace stops: the profiler's signal, which goes on coming
    // meanwhile, must not come for a stack that is gone.
    block_profiler();
    unsafe {
        let mut current: libc::stack_t = std::mem::zeroed();
        libc::sigaltstack(std::ptr::null(), &mut current);
        if current.ss_sp != stack {
            return;
        }
        let disabled = libc::stack_t { ss_sp: std::ptr::null_mut(), ss_flags: libc::SS_DISABLE, ss_size: 0 };
        // A stack the kernel may still deliver a signal on stays.
        if libc::sigaltstack(&disabled, std::ptr::null_mut()) == 0 {
            if !crate::library() {
                let mut spare = SPARE_SIGNAL_STACKS.lock().unwrap_or_else(|e| e.into_inner());
                if spare.len() < SPARE_SIGNAL_LIMIT {
                    spare.push(stack as usize);
                    return;
                }
            }
            libc::munmap(stack, SIGNAL_STACK);
        }
    }
}

/// What the report of a fault in a region that ended adds: the release
/// build put a value in a region that it outlived, which is the compiler's
/// fault, not the program's.
const ENDED_REGION: &str =
    ", in the memory of a region that ended: the compiler put a value in a region it outlives, a bug of tondo's";

/// What a fault in a block the heap's check freed says of it, after how far
/// into the block it is and the block's size.
const FREED_BLOCK: &str = " that was freed: a bug of tondo's, or of C code the program calls";

/// What a fault is: memory touched that should not be, an abort, an illegal
/// instruction, an arithmetic fault, and a trap, which C code and the
/// system's allocator reach to end a program on purpose (`brk`, `int3`).
pub(crate) const FAULTS: [i32; 6] =
    [libc::SIGSEGV, libc::SIGBUS, libc::SIGABRT, libc::SIGILL, libc::SIGFPE, libc::SIGTRAP];

/// The handlers there were before, which in a library get the faults that
/// are not its own: written under `INSTALLING`, while `INSTALLED` is not set
/// or as another library ends (`handlers`), and read by the handler.
struct Previous(std::cell::UnsafeCell<[libc::sigaction; 6]>);

unsafe impl Sync for Previous {}

static PREVIOUS: Previous = Previous(std::cell::UnsafeCell::new(unsafe { std::mem::zeroed() }));
static INSTALLED: AtomicBool = AtomicBool::new(false);
static INSTALLING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Prepares the running thread, which runs tasks, to report a fault of the
/// program: a task's stack that overflows, memory C touched that it should
/// not, an abort, an illegal instruction or an arithmetic fault, as C may
/// make. The first call installs the handler. A thread of C that calls a
/// library keeps the signal stack it has.
pub(crate) fn guard_thread(runtime: bool, kept: &crate::tasks::Kept) {
    if !INSTALLED.load(Ordering::Acquire) {
        let _installing = INSTALLING.lock().unwrap_or_else(|e| e.into_inner());
        if !INSTALLED.load(Ordering::Acquire) {
            // The handler reads the format of reports, which reading the
            // environment there could not.
            crate::panics::json_reports();
            unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = fault as *const () as usize;
                action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
                libc::sigemptyset(&mut action.sa_mask);
                let previous = &mut *PREVIOUS.0.get();
                for (signal, previous) in FAULTS.into_iter().zip(previous) {
                    if !crate::handlers::serves_again(signal, false) {
                        libc::sigaction(signal, &action, previous);
                    }
                }
            }
            INSTALLED.store(true, Ordering::Release);
        }
    }
    if kept.guarded.get() {
        return;
    }
    kept.guarded.set(true);
    unsafe {
        if !runtime {
            let mut current: libc::stack_t = std::mem::zeroed();
            libc::sigaltstack(std::ptr::null(), &mut current);
            if current.ss_flags & libc::SS_DISABLE == 0 {
                return;
            }
        }
        let spare = SPARE_SIGNAL_STACKS.lock().unwrap_or_else(|e| e.into_inner()).pop();
        let stack = match spare {
            Some(stack) => stack as *mut libc::c_void,
            None => {
                let flags = libc::MAP_PRIVATE | libc::MAP_ANON;
                let stack =
                    libc::mmap(std::ptr::null_mut(), SIGNAL_STACK, libc::PROT_READ | libc::PROT_WRITE, flags, -1, 0);
                if stack == libc::MAP_FAILED {
                    return;
                }
                // Those of two threads side by side would hold a huge page's 2 MiB.
                #[cfg(target_os = "linux")]
                libc::madvise(stack, SIGNAL_STACK, libc::MADV_NOHUGEPAGE);
                stack
            }
        };
        let alternate = libc::stack_t { ss_sp: stack, ss_flags: 0, ss_size: SIGNAL_STACK };
        libc::sigaltstack(&alternate, std::ptr::null_mut());
        kept.signal.set(stack);
    }
}

/// At a library's end: the handlers there were before come back
/// (`handlers::leave`).
pub(crate) fn give_back_handlers() {
    let _installing = INSTALLING.lock().unwrap_or_else(|e| e.into_inner());
    if !INSTALLED.load(Ordering::Acquire) {
        return;
    }
    unsafe {
        let previous = &*PREVIOUS.0.get();
        for (signal, previous) in FAULTS.into_iter().zip(previous) {
            crate::handlers::leave(signal, fault as *const () as usize, previous);
        }
    }
    INSTALLED.store(false, Ordering::Release);
    // A fault that came before goes on in the library's code: it ends
    // before the library may be unloaded.
    crate::signals::handlers_out();
}

/// Runs `change` on the handler there was before that of `signal`, if it is
/// installed and no other thread changes them.
pub(crate) fn kept(signal: i32, change: impl FnOnce(&mut libc::sigaction) -> i32) -> Option<i32> {
    let _installing = crate::handlers::unless_busy(&INSTALLING)?;
    let index = FAULTS.iter().position(|&s| s == signal)?;
    // Also after an end that left it.
    (INSTALLED.load(Ordering::Acquire) || crate::handlers::left(signal))
        .then(|| change(unsafe { &mut (&mut *PREVIOUS.0.get())[index] }))
}

/// Hands a fault to the handler there was before, as if it had come to it:
/// with none, or with one that is ignored, which the system does not ignore
/// of an instruction, it ends the process.
unsafe fn forward(signal: i32, info: *mut libc::siginfo_t, context: *mut libc::c_void) {
    let Some(index) = FAULTS.iter().position(|&s| s == signal) else { return };
    if !INSTALLED.load(Ordering::Acquire) && !crate::handlers::left(signal) {
        return;
    }
    unsafe {
        let previous = AtomicUsize::from_ptr(&raw mut (*PREVIOUS.0.get())[index].sa_sigaction);
        match previous.load(Ordering::SeqCst) {
            libc::SIG_IGN if comes_once(signal, info) => {}
            // The instruction faults again, or the signal comes again, and
            // ends the process as it would have.
            libc::SIG_DFL | libc::SIG_IGN => {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = libc::SIG_DFL;
                libc::sigaction(signal, &action, std::ptr::null_mut());
                if comes_once(signal, info) {
                    libc::raise(signal);
                }
            }
            handler => crate::handlers::call(handler, signal, info, context),
        }
    }
}

/// The fault's address, and the instruction, frame pointer and return
/// address of the code that faulted: the link register, or the top of the
/// stack, which holds one when a call was being made.
/// The integer registers at a fault, by the number a compiler gives them.
unsafe fn fault_registers(context: *const libc::c_void) -> [usize; 32] {
    let mut registers = [0; 32];
    unsafe {
        let context = context as *const libc::ucontext_t;
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            let state = &(*context).uc_mcontext.gregs;
            let names = [
                libc::REG_RAX,
                libc::REG_RCX,
                libc::REG_RDX,
                libc::REG_RBX,
                libc::REG_RSP,
                libc::REG_RBP,
                libc::REG_RSI,
                libc::REG_RDI,
                libc::REG_R8,
                libc::REG_R9,
                libc::REG_R10,
                libc::REG_R11,
                libc::REG_R12,
                libc::REG_R13,
                libc::REG_R14,
                libc::REG_R15,
            ];
            for (slot, name) in registers.iter_mut().zip(names) {
                *slot = state[name as usize] as usize;
            }
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            for (slot, value) in registers.iter_mut().zip((*context).uc_mcontext.regs) {
                *slot = value as usize;
            }
            registers[31] = (*context).uc_mcontext.sp as usize;
        }
        #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
        {
            let state = &(*(*context).uc_mcontext).__ss;
            let values = [
                state.__rax,
                state.__rcx,
                state.__rdx,
                state.__rbx,
                state.__rsp,
                state.__rbp,
                state.__rsi,
                state.__rdi,
                state.__r8,
                state.__r9,
                state.__r10,
                state.__r11,
                state.__r12,
                state.__r13,
                state.__r14,
                state.__r15,
            ];
            for (slot, value) in registers.iter_mut().zip(values) {
                *slot = value as usize;
            }
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        for (slot, value) in registers.iter_mut().zip((*(*context).uc_mcontext).__ss.__x) {
            *slot = value as usize;
        }
    }
    registers
}

pub(crate) unsafe fn faulted(
    #[cfg_attr(target_arch = "aarch64", allow(unused_variables))] here: Option<&crate::tasks::Here>,
    info: *const libc::siginfo_t,
    context: *const libc::c_void,
) -> (usize, usize, usize, usize) {
    unsafe {
        let context = context as *const libc::ucontext_t;
        #[cfg(target_os = "linux")]
        let address = (*info).si_addr() as usize;
        #[cfg(not(target_os = "linux"))]
        let address = (*info).si_addr as usize;
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        let (pc, fp, link) = {
            let registers = &(*context).uc_mcontext.gregs;
            let link = top_word(here, registers[libc::REG_RSP as usize] as usize, address);
            (registers[libc::REG_RIP as usize] as usize, registers[libc::REG_RBP as usize] as usize, link)
        };
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let (pc, fp, link) = {
            let state = &(*context).uc_mcontext;
            (state.pc as usize, state.regs[29] as usize, state.regs[30] as usize)
        };
        #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
        let (pc, fp, link) = {
            let state = &(*(*context).uc_mcontext).__ss;
            (state.__rip as usize, state.__rbp as usize, top_word(here, state.__rsp as usize, address))
        };
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let (pc, fp, link) = {
            let state = &(*(*context).uc_mcontext).__ss;
            (state.__pc as usize, state.__fp as usize, state.__lr as usize)
        };
        (address, pc, fp, link)
    }
}

/// The word at the top of the stack, or 0 when the stack pointer may be
/// past the stack's end, in its guard: a function's frame can take it
/// there before anything is written, and reading there would fault again
/// inside the handler.
#[cfg(target_arch = "x86_64")]
unsafe fn top_word(here: Option<&crate::tasks::Here>, sp: usize, address: usize) -> usize {
    let readable = match here.and_then(|here| here.stack_bounds()) {
        Some((bottom, top)) => (bottom..top.saturating_sub(8)).contains(&sp),
        None => sp != 0 && sp.abs_diff(address) >= crate::tasks::GUARD,
    };
    if readable { unsafe { *(sp as *const usize) } } else { 0 }
}

/// The thread that reports a fault now, by its `pthread_self`, or 0; and
/// the signal of that fault.
static REPORTING: AtomicUsize = AtomicUsize::new(0);
static REPORTED: AtomicUsize = AtomicUsize::new(0);

/// How long the report of a fault may take before the watchdog ends the
/// process: the copy that reads the values has seconds of its own.
const WATCH: u32 = 30;

/// SIGALRM's handler before the watchdog took it, given back after.
struct Alarm(std::cell::UnsafeCell<libc::sigaction>);

unsafe impl Sync for Alarm {}

static ALARM: Alarm = Alarm(std::cell::UnsafeCell::new(unsafe { std::mem::zeroed() }));

/// Ends the process by the fault's own signal, at its default action, so
/// that its status is the one tools read; only calls a signal handler may
/// make.
unsafe fn end_by(signal: i32) -> ! {
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = libc::SIG_DFL;
        libc::sigaction(signal, &action, std::ptr::null_mut());
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, signal);
        libc::pthread_sigmask(libc::SIG_UNBLOCK, &set, std::ptr::null_mut());
        libc::raise(signal);
        libc::_exit(128 + signal)
    }
}

/// The report of a fault is whole, and what is left is output of the program
/// that nobody reads.
static TOLD: AtomicBool = AtomicBool::new(false);

/// The watchdog's: the report took too long, as when a lock no rule
/// foresaw is held, or the reader of the program's output did.
extern "C" fn unfinished(_: i32) {
    let line: &[u8] = match TOLD.load(Ordering::Relaxed) {
        true => b"tondo runtime: nobody read the rest of the program's output in 30 s\n",
        false => b"tondo runtime: the crash report did not finish in 30 s\n",
    };
    unsafe {
        libc::write(2, line.as_ptr().cast(), line.len());
        end_by(REPORTED.load(Ordering::Relaxed) as i32);
    }
}

/// Gives the report of a fault `more` time, from now, while there is one.
pub(crate) fn watch_longer(more: std::time::Duration) {
    if REPORTING.load(Ordering::Relaxed) != 0 {
        unsafe { libc::alarm(WATCH + more.as_secs() as u32) };
    }
}

/// Whether the signal may have been sent, by `kill`, `raise` or `sigqueue`,
/// or by the system of its own accord, as when it finds a page of memory
/// broken that nothing reads yet, and not come of an instruction. macOS says
/// the same of both, whatever the signal: every one may have been there.
unsafe fn sent(info: *const libc::siginfo_t) -> bool {
    #[cfg(target_os = "linux")]
    if unsafe { ((*info).si_signo, (*info).si_code) } == (libc::SIGBUS, libc::BUS_MCEERR_AO) {
        return true;
    }
    cfg!(target_os = "macos") || unsafe { (*info).si_code } <= 0
}

/// Whether no instruction brings the signal back when its handler returns:
/// that of an abort, that of a trap past which `int3` leaves the program, and
/// one that was sent.
unsafe fn comes_once(signal: i32, info: *const libc::siginfo_t) -> bool {
    signal == libc::SIGABRT || signal == libc::SIGTRAP || unsafe { sent(info) }
}

/// Whether a signal that came to a library is its host's: one that comes
/// outside the library's tasks and code, and, wherever it comes, one that was
/// sent, as `kill` picks any thread of the process. Not that of an abort,
/// which is sent too, by the code that aborts; nor on macOS, which does not
/// tell a signal sent from a fault.
unsafe fn hosts(here: Option<&crate::tasks::Here>, signal: i32, info: *const libc::siginfo_t, pc: usize) -> bool {
    let no_task = || here.is_none_or(|here| here.current().is_null());
    let outside = || no_task() && !compiled(pc);
    let was_sent = !cfg!(target_os = "macos") && signal != libc::SIGABRT && unsafe { sent(info) };
    crate::library() && (was_sent || outside())
}

/// Reports a fault with the trace of the code that made it, and ends the
/// process as the signal does: the handler goes back to the default one,
/// and the instruction faults again, or the signal comes again.
///
/// The thread may hold any lock when it faults: one of libc's, as the
/// dynamic linker's while `exit` runs destructors or the arena's while
/// `free` checks a block; one of the allocator's; or the runtime's. Nothing
/// on the way out waits for one without a deadline: no `fork`, which takes
/// libc's (`crate::debugger::copy` makes the copies), nothing that
/// allocates with C's malloc, and what may meet a held lock, reading the
/// values and the directory of the dumps, runs in a copy that ends at its
/// deadline (`crate::diagnostics::crash_dump`). For a lock nobody foresaw,
/// a watchdog ends the process by the fault's signal after `WATCH`
/// seconds. A fault inside this report ends it at once, by the first's.
pub(crate) extern "C" fn fault(signal: i32, info: *mut libc::siginfo_t, context: *mut libc::c_void) {
    // Counted while it runs the library's code, for a library's end, which
    // gives the handlers back and then waits until none runs.
    let handling = crate::signals::Handling::begin();
    // What it says and writes is the fault's, which a replay says too.
    let _outside = crate::replay::Outside::enter();
    unsafe {
        let here = crate::tasks::Here::interrupted();
        let (address, pc, fp, link) = faulted(here.as_ref(), info, context);
        // Uncounted before the host's handler runs, which may not return.
        if hosts(here.as_ref(), signal, info, pc) {
            drop(handling);
            forward(signal, info, context);
            return;
        }
        // One report at a time: a fault in this thread's own report ends
        // the process at once, and another thread's waits for the first,
        // which ends the process too.
        let me = libc::pthread_self() as usize;
        loop {
            match REPORTING.compare_exchange(0, me, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => break,
                Err(other) if other == me => {
                    let line = b"tondo runtime: the report of a fault faulted in its turn\n";
                    libc::write(2, line.as_ptr().cast(), line.len());
                    let first = REPORTED.load(Ordering::Relaxed) as i32;
                    end_by(if first == 0 { signal } else { first });
                }
                Err(_) => {
                    let pause = libc::timespec { tv_sec: 0, tv_nsec: 10_000_000 };
                    libc::nanosleep(&pause, std::ptr::null_mut());
                }
            }
        }
        REPORTED.store(signal as usize, Ordering::Relaxed);
        // In a debug build each object that the report makes would walk the
        // stack that faulted, which may have hundreds of thousands of frames.
        let _quiet = crate::heap::Quiet::enter();
        let mut watchdog: libc::sigaction = std::mem::zeroed();
        watchdog.sa_sigaction = unfinished as *const () as usize;
        watchdog.sa_flags = libc::SA_ONSTACK;
        libc::sigemptyset(&mut watchdog.sa_mask);
        libc::sigaction(libc::SIGALRM, &watchdog, ALARM.0.get());
        // This thread may be the only one to take it, and macOS's `abort`
        // blocks every signal but its own.
        let mut alarm: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut alarm);
        libc::sigaddset(&mut alarm, libc::SIGALRM);
        libc::pthread_sigmask(libc::SIG_UNBLOCK, &alarm, std::ptr::null_mut());
        libc::alarm(WATCH);
        #[cfg(test)]
        tests::in_report();
        // On macOS the copy that reads the values is made by `fork`, which
        // takes the locks of C's allocator that a fault outside the
        // program's own code may hold.
        if cfg!(target_os = "macos") && !compiled(pc) {
            crate::diagnostics::leave_values_out();
        }
        // Under `tondo test --fuzz`, the input that faulted.
        crate::fuzz::faulted();
        // The output the program wrote so far comes first, but for what
        // would hold the report back until somebody reads it. Only for that
        // is the output held until the end, as another task may print and would
        // go first.
        let waits = crate::console::errors_come_after();
        let turn = if waits { crate::console::turn_at_crash() } else { crate::console::free_turn() };
        let write = if waits { write_all } else { crate::console::write_asking };
        let left = turn.as_ref().is_none_or(|turn| crate::console::deliver_at_crash(turn, write)) && !waits;
        let turn = turn.filter(|_| left);
        let mut out = Stderr { buffer: [0; 512], len: 0 };
        let task = crate::tasks::current();
        let bounds = crate::tasks::stack_bounds().unwrap_or((0, 0));
        let called = in_c(pc);
        let in_c = called.is_some();
        let json = crate::panics::json_reports();
        let overflow = (bounds.0.saturating_sub(crate::tasks::GUARD)..bounds.0).contains(&address);
        let touched = matches!(signal, libc::SIGSEGV | libc::SIGBUS);
        // Under `TONDO_CHECK_LIFETIMES`, in a chunk of a region that ended.
        let ended_region = touched && crate::regions::checked::ended_at(address);
        // Under `TONDO_HEAP_CHECK`, in a block that was freed.
        let freed = if touched { crate::heap::checked::freed_at(address) } else { None };
        let freed_frames = || freed.as_ref().and_then(|f| f.frames).into_iter().flatten().take_while(|&f| f != 0);
        if json {
            let _ = out.write_str("{\"code\":null,\"data\":null,\"error_type\":null,\"format\":\"tondo-panic-0.1/1\",");
            if let Some(freed) = &freed {
                let _ = write!(out, "\"freed\":{{\"offset\":{},\"size\":{},\"stack\":", freed.offset, freed.size);
                write_frames_json(&mut out, freed_frames().flat_map(frames), None);
                let _ = out.write_str("},");
            }
            let _ = out.write_str("\"kind\":\"fault\",\"message\":\"");
        }
        if overflow {
            // A thread of C's may have less than one MiB.
            let size = bounds.1 - bounds.0;
            let (size, unit) = match (size + crate::tasks::GUARD) >> 20 {
                0 => (size >> 10, "KiB"),
                whole => (whole, "MiB"),
            };
            let whose = if !task.is_null() && crate::tasks::is_main(task) { "the main task" } else { "a task" };
            let _ = match json {
                true => write!(out, "{whose} used all of its {size} {unit} stack"),
                false => write!(out, "fatal: stack overflow: {whose} used all of its {size} {unit} stack"),
            };
        } else {
            let (name, what) = match signal {
                libc::SIGABRT => ("SIGABRT", "the program aborted"),
                libc::SIGILL => ("SIGILL", "illegal instruction at"),
                libc::SIGFPE => ("SIGFPE", "arithmetic fault at"),
                libc::SIGBUS => ("SIGBUS", "invalid memory access at"),
                libc::SIGTRAP => ("SIGTRAP", "the program reached a trap at"),
                _ => ("SIGSEGV", "invalid memory access at"),
            };
            if !json {
                let _ = write!(out, "fatal: {name}: ");
            }
            let _ = match signal {
                libc::SIGABRT => write!(out, "{what}"),
                libc::SIGILL | libc::SIGFPE | libc::SIGTRAP => write!(out, "{what} {pc:#x}"),
                _ => write!(out, "{what} {address:#x}"),
            };
            if in_c {
                let _ = write!(out, ", inside a function of C");
            }
            if signal == libc::SIGTRAP {
                let _ = write!(
                    out,
                    ", which C code and the system's allocator use to end a program on purpose, as on a block freed twice or at `__builtin_trap`"
                );
            }
            if ended_region {
                let _ = write!(out, "{ENDED_REGION}");
            }
            if let Some(freed) = &freed {
                let _ = write!(out, ", {} bytes into a block of {} bytes{FREED_BLOCK}", freed.offset, freed.size);
            }
        }
        if json {
            let name = match signal {
                _ if overflow => "stack-overflow",
                libc::SIGABRT => "SIGABRT",
                libc::SIGILL => "SIGILL",
                libc::SIGFPE => "SIGFPE",
                libc::SIGBUS => "SIGBUS",
                libc::SIGTRAP => "SIGTRAP",
                _ => "SIGSEGV",
            };
            let _ = write!(out, "\",\"name\":\"{name}\",\"recovered\":false,\"source\":null,\"stack\":");
        }
        // A fault inside C starts the trace where the program called it;
        // one in compiled code, at the call it may have been making.
        let (fp, link) = called.unwrap_or((fp, link));
        // One in the runtime's own, which has code with no frame pointer, as the
        // allocator's C, starts where the tables of its frames lead.
        let (mut returns, stopped_at) = ([0; 64], fault_registers(context));
        let saved = crate::debugger::CALLEE_SAVED;
        let stepped = (!in_c && !compiled(pc))
            .then(|| {
                crate::unwinding::out_of(pc, &stopped_at, bounds, saved, &mut returns, |back| {
                    function_at(back).is_some()
                })
            })
            .flatten();
        let (returns, fp, registers) = match stepped {
            Some((count, fp, registers)) => (&returns[..count], fp, registers),
            None => (&[][..], fp, stopped_at.map(|value| compiled(pc).then_some(value))),
        };
        // Where no table goes on, the pointer is that of a frame only if one is there:
        // the walk starts at none it guessed, and the report says so. macOS's code
        // always keeps it.
        let lost = cfg!(target_os = "linux") && !in_c && !compiled(pc) && stepped.is_none();
        let fp = if lost && !framed(fp, bounds) { 0 } else { fp };
        let walk = own(fp, bounds);
        // Compiled code has its caller in its frame, but at the first instruction,
        // which takes the frame and where the stack may end: the walk starts at the
        // caller's then, and what called that is the same call in a recursion.
        let unwalked = match function_at(pc + 1) {
            Some((_, start)) => start == pc,
            None => returns.is_empty() && walk.clone().next() != Some(link),
        };
        let first = (unwalked && resolve(link).is_some()).then_some(link);
        // The function that touched it, unless a call it was making says so,
        // or the stack ended in a recursion of it.
        let within = |address| function_at(address).map(|(function, _)| function);
        let told = in_c || first.is_some() || overflow && walk.clone().next().and_then(within) == within(pc + 1);
        // A call that cannot panic is in no table of calls: its line is its code's.
        let at = || {
            stopped(match returns.last() {
                Some(&back) if resolve(back).is_none() => located(back - 1),
                None if !told => line_at(pc, true),
                _ => None,
            })
        };
        let calls = || returns.iter().copied().chain(first).chain(walk.clone()).flat_map(frames);
        let origin = if task.is_null() { None } else { crate::tasks::origin_of(task) };
        match json {
            true => {
                write_frames_json(&mut out, at().chain(calls()), origin);
                let _ = out.write_char('}');
            }
            false => {
                write_lines(&mut out, "stack", || at().chain(calls()));
                write_origins(&mut out, origin);
                write_stack(&mut out, "freed at", freed_frames, None);
            }
        }
        let _ = writeln!(out);
        out.flush();
        // A dump at a fault is as good as the memory it reads.
        let message = match signal {
            libc::SIGABRT => "SIGABRT: the program aborted".to_string(),
            libc::SIGILL => format!("SIGILL: illegal instruction at {pc:#x}"),
            libc::SIGTRAP => format!("SIGTRAP: the program reached a trap at {pc:#x}, an end on purpose"),
            libc::SIGFPE => format!("SIGFPE: arithmetic fault at {pc:#x}"),
            libc::SIGBUS => format!("SIGBUS: invalid memory access at {address:#x}"),
            _ => format!("SIGSEGV: invalid memory access at {address:#x}"),
        };
        let message = if ended_region { message + ENDED_REGION } else { message };
        let message = match &freed {
            Some(freed) => {
                format!("{message}, {} bytes into a block of {} bytes{FREED_BLOCK}", freed.offset, freed.size)
            }
            None => message,
        };
        // Where it stopped is kept one past it, as return addresses are.
        let frames: Vec<usize> =
            std::iter::once(pc + 1).chain(returns.iter().copied()).chain(first).chain(walk).collect();
        crate::diagnostics::fault_registers(&registers);
        // The program's code that it stopped, or that was making a call.
        let stopped_in = match returns {
            [.., back] => back - 1,
            [] if in_c => link,
            [] => pc,
        };
        crate::diagnostics::faulted_at(stopped_in, fp, bounds);
        crate::diagnostics::faulted_from(first.filter(|_| !in_c));
        crate::diagnostics::crash_dump("fault", &message, frames.clone(), false);
        if let Some(why) = crate::diagnostics::values_left_out() {
            let line = format!("tondo runtime: the dump has no values of the bindings: {why}\n");
            crate::console::tell_at_crash(line.as_bytes());
        }
        // A fault of the runtime has no line of the program to show, nor
        // has a block the runtime freed. Last, as this reads the executable,
        // and memory may be what broke.
        // The program's functions by their names, the others' as Rust or C
        // writes them.
        let named = |address: usize| match describe(address) {
            Some(code) => Some(code.function.to_string()),
            None => crate::symbols::name(address.saturating_sub(1)).map(crate::profiling::demangled),
        };
        if !compiled(pc) {
            let names = |frames: &[usize]| -> Vec<String> {
                frames.iter().take(8).filter_map(|&address| named(address)).collect()
            };
            let line = match lost {
                true => {
                    let stopped = named(pc + 1).unwrap_or_else(|| format!("code with no name at {pc:#x}"));
                    let known = match names(&frames[1..]) {
                        known if known.is_empty() => String::new(),
                        known => format!("; the calls known before it: {}", known.join(" < ")),
                    };
                    format!("tondo runtime: the fault is in {stopped}, and no table says what called it{known}\n")
                }
                false => format!("tondo runtime: the fault is in {}\n", names(&frames).join(" < ")),
            };
            crate::console::tell_at_crash(line.as_bytes());
        }
        if freed.is_some() {
            // From the code that freed the block, past the allocator's own.
            let allocator = ["tondo_runtime::heap::checked::", "tondo_runtime::meta::", "__rust_", "__rdl_", "alloc::"];
            let names: Vec<String> = freed_frames()
                .filter_map(named)
                .skip_while(|name| allocator.iter().any(|own| name.starts_with(own)))
                .take(8)
                .collect();
            let line = match names.is_empty() {
                true => "tondo runtime: the stack that freed the block is not known\n".to_string(),
                false => format!("tondo runtime: the block was freed in {}\n", names.join(" < ")),
            };
            crate::console::tell_at_crash(line.as_bytes());
        }
        crate::debugger::crashed();
        if left {
            TOLD.store(true, Ordering::Relaxed);
            libc::alarm(WATCH);
            // After what another thread is writing, if one was.
            if let Some(turn) = turn.or_else(crate::console::turn_at_crash) {
                crate::console::deliver_at_crash(&turn, write_all);
            }
        }
        // A recorded run ends here, its recording as it was.
        crate::replay::ending();
        libc::alarm(0);
        libc::sigaction(libc::SIGALRM, ALARM.0.get(), std::ptr::null_mut());
        REPORTING.store(0, Ordering::Release);
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = libc::SIG_DFL;
        libc::sigaction(signal, &action, std::ptr::null_mut());
        // What no instruction brings back is raised once more, and ends the
        // process as the handler returns. But not the first process of a
        // container, which the system spares every signal at its default
        // action: that one ends with the status a shell gives of the signal.
        if comes_once(signal, info) {
            libc::raise(signal);
            if libc::getpid() == 1 {
                libc::_exit(128 + signal);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU8, Ordering};

    /// What a test makes the report of a fault do once it begins: fault
    /// in its turn (1), or never finish (2).
    static IN_REPORT: AtomicU8 = AtomicU8::new(0);

    pub(super) fn in_report() {
        match IN_REPORT.load(Ordering::Relaxed) {
            1 => unsafe { std::ptr::null_mut::<u8>().write_volatile(1) },
            2 => unsafe {
                libc::alarm(1);
                loop {
                    libc::pause();
                }
            },
            _ => {}
        }
    }

    /// In a child, what `faults` does, reported with the report doing `what`:
    /// the signal that ended the child and what it wrote to its error output.
    /// An abort, as a fault of the signal being handled, which the handler
    /// blocks, is one the system ends the process for at once.
    fn reported(what: u8, faults: impl FnOnce()) -> (i32, String) {
        unsafe {
            let mut ends = [0; 2];
            assert_eq!(libc::pipe(ends.as_mut_ptr()), 0);
            match libc::fork() {
                // Never a child's pid of -1 to `kill` below, which would end
                // every process of the user.
                -1 => panic!("no child was made: {}", std::io::Error::last_os_error()),
                0 => {
                    // A child that faults on purpose leaves no core, nor
                    // the note of a crash that Linux makes under a limit of 0.
                    libc::setrlimit(libc::RLIMIT_CORE, &libc::rlimit { rlim_cur: 0, rlim_max: 0 });
                    #[cfg(any(target_os = "linux", target_os = "android"))]
                    libc::prctl(libc::PR_SET_DUMPABLE, 0);
                    libc::dup2(ends[1], 2);
                    libc::close(ends[0]);
                    IN_REPORT.store(what, Ordering::Relaxed);
                    let mut action: libc::sigaction = std::mem::zeroed();
                    action.sa_sigaction = super::fault as *const () as usize;
                    action.sa_flags = libc::SA_SIGINFO;
                    libc::sigemptyset(&mut action.sa_mask);
                    for signal in [libc::SIGSEGV, libc::SIGABRT, libc::SIGBUS] {
                        libc::sigaction(signal, &action, std::ptr::null_mut());
                    }
                    faults();
                    libc::_exit(0)
                }
                pid => {
                    libc::close(ends[1]);
                    let (mut said, mut part) = (Vec::new(), [0u8; 512]);
                    // A child that never ends is ended, and the test fails.
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
                    let mut ready = libc::pollfd { fd: ends[0], events: libc::POLLIN, revents: 0 };
                    loop {
                        let left = deadline.saturating_duration_since(std::time::Instant::now()).as_millis() as i32;
                        if libc::poll(&mut ready, 1, left) <= 0 {
                            libc::kill(pid, libc::SIGKILL);
                            break;
                        }
                        let read = libc::read(ends[0], part.as_mut_ptr().cast(), part.len());
                        if read <= 0 {
                            break;
                        }
                        said.extend_from_slice(&part[..read as usize]);
                    }
                    libc::close(ends[0]);
                    let mut status = 0;
                    libc::waitpid(pid, &mut status, 0);
                    let signal = if libc::WIFSIGNALED(status) { libc::WTERMSIG(status) } else { -1 };
                    (signal, String::from_utf8_lossy(&said).into_owned())
                }
            }
        }
    }

    /// A fault inside the report of another, as an allocation the report
    /// makes in a heap the first fault broke, ends the process at once by
    /// the first fault's signal, where the second report waited for a lock
    /// the first held.
    #[test]
    fn a_fault_inside_the_report_ends_it_by_the_first() {
        let (signal, said) = reported(1, || std::process::abort());
        assert_eq!(signal, libc::SIGABRT, "{said}");
        assert!(said.contains("tondo runtime: the report of a fault faulted in its turn"), "{said}");
    }

    /// A report that never finishes, as one that waits for a lock no rule
    /// foresaw, is ended by the watchdog, by the fault's own signal.
    #[test]
    fn a_report_that_never_finishes_ends_by_its_fault() {
        let (signal, said) = reported(2, || std::process::abort());
        assert_eq!(signal, libc::SIGABRT, "{said}");
        assert!(said.contains("tondo runtime: the crash report did not finish in 30 s"), "{said}");
    }

    /// The system tells of a page of memory that broke before anything reads
    /// it: no instruction brings that signal back, and it ends the process as
    /// any other, though its code is a fault's and not that of one sent.
    #[test]
    #[cfg(target_os = "linux")]
    fn memory_found_broken_ends_the_process() {
        // qemu takes a SIGBUS with the code of a fault for one of its own,
        // whoever sent it, and ends there: the program never has it.
        if crate::tasks::emulated() {
            eprintln!("not run: an emulator does not give the program this signal");
            return;
        }
        // Its report is a whole one, which may wait for a lock that another
        // test's thread holds as the child is made.
        const PATH: &str = "trace::tests::memory_found_broken_ends_the_process";
        if !crate::alone_in_process(PATH, |ended, out, errors| assert!(ended.success(), "{out}{errors}")) {
            return;
        }
        let (signal, said) = reported(0, || unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            info.si_signo = libc::SIGBUS;
            info.si_code = libc::BUS_MCEERR_AO;
            // A process may send itself any code.
            assert_eq!(libc::syscall(libc::SYS_rt_sigqueueinfo, libc::getpid(), libc::SIGBUS, &info), 0);
        });
        assert_eq!(signal, libc::SIGBUS, "{said}");
        assert!(said.contains("fatal: SIGBUS"), "{said}");
    }

    /// A frame pointer near the top of memory, as one a library's frame
    /// leaves, ends the walk without a read, which would fault.
    #[test]
    fn a_walk_stops_at_a_frame_pointer_that_wraps() {
        let stack = [0usize; 8];
        let bounds = (stack.as_ptr() as usize, stack.as_ptr() as usize + std::mem::size_of_val(&stack));
        assert_eq!(super::walk(usize::MAX - 7, bounds).next(), None);
        assert_eq!(super::walk(usize::MAX - 15, bounds).next(), None);
    }

    /// A walk ends at the trampoline's record, the first of a task's stack,
    /// without the address beside it: on arm64 the trampoline's own, which
    /// is no return.
    #[test]
    fn a_walk_ends_at_the_trampolines_record() {
        #[repr(align(16))]
        struct Stack([usize; 16]);
        let mut stack = Stack([0; 16]);
        let base = stack.0.as_mut_ptr();
        let at = |index: usize| base as usize + 8 * index;
        let record = |index: usize, caller: usize, address: usize| unsafe {
            base.add(index).write(caller);
            base.add(index + 1).write(address);
        };
        let trampoline = crate::tasks::trampoline as *const () as usize;
        record(0, at(4), 0x1000);
        record(4, at(14), 0x1010);
        record(14, 0, trampoline);
        let walked: Vec<usize> = super::walk(at(0), (at(0), at(16))).collect();
        assert_eq!(walked, [0x1000, 0x1010]);
        // Another record whose frame pointer is 0 ends the walk with its
        // address, as a thread's first does.
        record(4, 0, 0x1010);
        let walked: Vec<usize> = super::walk(at(0), (at(0), at(16))).collect();
        assert_eq!(walked, [0x1000, 0x1010]);
    }

    /// Callers go on at each call of C made on the stack, where the frames of
    /// C end the chain, take it past the function that called C, or hold any
    /// number; and give one frame once where C keeps frame pointers.
    #[test]
    fn callers_go_on_at_each_call_of_c() {
        #[repr(align(16))]
        struct Stack([usize; 40]);
        let mut stack = Stack([0; 40]);
        let base = stack.0.as_mut_ptr();
        let at = |index: usize| base as usize + 8 * index;
        let record = |index: usize, caller: usize, address: usize| unsafe {
            base.add(index).write(caller);
            base.add(index + 1).write(address);
        };
        // The function whose frame is at 10 called C, which called back the
        // one at 4, from which it starts; and the one at 30, the one at 20.
        let calls = [(at(10), 0x2000), (at(30), 0x4000)];
        let found = |calls: &[(usize, usize)]| -> Vec<(usize, usize, bool)> {
            let callers = super::callers(at(4), (at(0), at(40)), calls.iter().copied());
            callers.map(|caller| (caller.fp.saturating_sub(at(0)) / 8, caller.address, caller.apart)).collect()
        };
        record(10, at(20), 0x3000);
        record(30, at(36), 0x5000);
        record(36, 3, 0x6000);
        // C that uses the register for a value, 1 and one past the stack.
        for value in [1, at(80)] {
            record(4, value, 0x1000);
            record(20, value, 0x1000);
            let through = [(10, 0x2000, true), (20, 0x3000, false), (30, 0x4000, true), (36, 0x5000, false)];
            assert_eq!(found(&calls)[..4], through);
        }
        // C that leaves it to its caller's caller, or on a record of its own
        // whose chain ends.
        record(4, at(20), 0x1000);
        record(20, at(36), 0x1000);
        assert_eq!(found(&calls)[..3], [(10, 0x2000, true), (20, 0x3000, false), (30, 0x4000, true)]);
        record(4, at(6), 0x1000);
        record(6, 0, 0);
        assert_eq!(found(&calls)[..3], [(6, 0x1000, false), (10, 0x2000, true), (20, 0x3000, false)]);
        // C with frame pointers, whose return is into the function that called
        // it: the one frame, once.
        record(4, at(10), 0x2008);
        record(20, at(30), 0x4008);
        let once = [(10, 0x2008, false), (20, 0x3000, false), (30, 0x4008, false), (36, 0x5000, false)];
        assert_eq!(found(&calls)[..4], once);
        // A call made below where it starts is over for it.
        assert_eq!(found(&[(at(2), 0x7000), calls[0], calls[1]])[..4], once);
    }

    /// Where the chain of frame pointers breaks, a search of the stack
    /// above the frames it reaches takes the first return to compiled code
    /// whose chain of records holds to the stack's end. It passes over the
    /// records that calls which returned left: one whose chain goes on to a
    /// word into the statics, or into the stack, as a caller's place now
    /// holds other values, or to a pair of 0 that is not the stack's first
    /// record, or to a frame pointer below it. And over one left inside the
    /// frames the chain from where it starts reaches, which would link to
    /// them, where no compiled code calls the runtime.
    ///
    /// The word into the statics is read-only data, which GNU ld on arm64
    /// keeps in the segment that runs.
    #[test]
    fn a_search_of_the_stack_takes_only_a_record_whose_chain_holds() {
        #[repr(align(8))]
        struct Words([u32; 4]);
        static WORDS: Words = Words([0; 4]);
        let compiled = |address: usize| (0x1000..0x1100).contains(&address);
        crate::heap::prepare();
        // A return into a function: past a call in its code on arm64,
        // where only such an address is one; past its start elsewhere.
        let into = |function: usize| match cfg!(all(target_os = "linux", target_arch = "aarch64")) {
            true => (function + 4..function + 1024)
                .step_by(4)
                .find(|&at| crate::unwinding::after_a_call(at, function))
                .expect("a call"),
            false => function + 4,
        };
        let runtime = into(crate::unwinding::find_code as fn() as usize);
        let library = into(libc::printf as unsafe extern "C" fn(*const libc::c_char, ...) -> libc::c_int as usize);
        let data = &WORDS.0[2] as *const u32 as usize;
        let trampoline = crate::tasks::trampoline as *const () as usize;
        #[repr(align(16))]
        struct Stack([usize; 80]);
        let mut stack = Stack([0; 80]);
        let base = stack.0.as_mut_ptr();
        let at = |index: usize| base as usize + 8 * index;
        // A frame record at `index`: the caller's frame pointer, and the
        // return into the caller.
        let record = |index: usize, caller: usize, address: usize| unsafe {
            base.add(index).write(caller);
            base.add(index + 1).write(address);
        };
        let search = || super::searched(at(0), (at(0), at(80)), compiled);
        // The trampoline's record: 16 bytes under the top, and 96 on arm64
        // Linux, where its frame keeps registers above it
        // (`tasks::first_record`).
        let first = match cfg!(all(target_os = "linux", target_arch = "aarch64")) {
            true => 80 - 12,
            false => 80 - 2,
        };
        // The runtime's frames from where the search starts, up to the
        // library's, which used the register for its own values.
        record(0, at(4), runtime);
        record(4, 3, runtime);
        // Left by calls that returned.
        record(6, at(32), 0x1000);
        record(32, 0, data);
        record(8, at(34), 0x1010);
        record(34, at(36), at(50));
        record(10, at(36), 0x1020);
        record(36, at(38), runtime);
        record(38, at(44), data);
        record(12, at(42), 0x1030);
        record(42, 0, 0);
        record(14, at(46), 0x1040);
        record(46, 5, runtime);
        // The call to the library: its caller, a closure that a native of the
        // runtime called, the native's caller and its own, C's, and the
        // trampoline's record, the stack's first: its frame pointer is 0,
        // and beside it, at the top on x86-64, nothing wrote a return; on
        // arm64 it holds the trampoline's own address.
        record(20, at(24), 0x1050);
        record(24, at(28), runtime);
        record(28, at(48), 0x1060);
        record(48, at(first), library);
        record(first, 0, if cfg!(target_arch = "x86_64") { 0 } else { trampoline });
        assert_eq!(search(), at(20));
        // A chain cut short holds nowhere: the walk stays where it was.
        record(48, 9, library);
        assert_eq!(search(), at(0));
        // The runtime's frames reach the trampoline: a record left among
        // them, which links to them, is no call of compiled code's.
        record(4, at(first), runtime);
        record(2, at(4), 0x1070);
        assert_eq!(search(), at(0));
        // And one left between them and the trampoline's, whose chain holds
        // through a closure's frame to the trampoline: the runtime's frames
        // end at the trampoline's record, whatever it returns into, and
        // nothing above it is a call.
        record(first - 12, at(first - 6), 0x1080);
        record(first - 6, at(first), runtime);
        assert_eq!(search(), at(0));
        // Nor is a word above it that looks like a record whose chain
        // holds, where the trampoline's frame keeps registers on arm64
        // Linux: what is above the trampoline's record is not searched.
        if first + 4 <= 80 {
            record(first + 2, 0, 0x1090);
            assert_eq!(search(), at(0));
        }
    }
}
