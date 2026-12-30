//! The JSON tokenizer and emitter behind `std.json` (standard library
//! 14.10), which is written in Tondo on top of them. RFC 8259, strict: one
//! root value, no trailing data, no duplicate keys, bounded depth.

use super::io::{Sink, StreamObject, retain, run, tondo_rt_stream_release};
use super::sync::{TaskHeld, TaskLock};
use super::{LIVE_OBJECTS, OpenPieces, POSITIONED_FROM, Str, str_bytes, str_new, str_text};
use std::cell::UnsafeCell;
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::mem::ManuallyDrop;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The deepest `JsonLimits.maxNestingDepth` a task's stack holds: half of
/// its 8 MiB at the 1816 bytes a level that a debug build took in the
/// measure of 2026-11-22, more than a release build's 1312, rounded down.
const CEILING: usize = 2300;

/// Where an error is that nothing read gave, as a bound above its ceiling:
/// no path, line or column.
const NOWHERE: usize = usize::MAX;

/// Events, as `next()` returns them.
const END: i64 = 0;
const NULL: i64 = 1;
const TRUE: i64 = 2;
const FALSE: i64 = 3;
const NUMBER: i64 = 4;
const STRING: i64 = 5;
const BEGIN_ARRAY: i64 = 6;
const END_ARRAY: i64 = 7;
const BEGIN_OBJECT: i64 = 8;
const END_OBJECT: i64 = 9;
const KEY: i64 = 10;
/// A number that is an integer fitting `Int`, as `next_event` tells it.
const INTEGER: i64 = 11;
const ERROR: i64 = -1;

/// Where the reader is inside a container.
enum Frame {
    Array {
        index: usize,
        started: bool,
    },
    /// Where its keys start among the reader's, the current one last;
    /// past a few, also in a set, to find a repeated one; and a bit for
    /// each of them, which a key whose bit is not set cannot repeat.
    Object {
        first: usize,
        set: Option<HashSet<String>>,
        bits: u64,
        expect_key: bool,
        started: bool,
    },
}

/// How many keys an object has before the reader looks them up in a set.
const FEW_KEYS: usize = 16;

/// A stream of `std.io` the reader pulls its input from.
struct Source(*mut StreamObject);

unsafe impl Send for Source {}

impl Drop for Source {
    fn drop(&mut self) {
        if crate::race::on() {
            crate::tasks::stream_goes(self.0);
        }
        unsafe { tondo_rt_stream_release(self.0) }
    }
}

/// Bytes read from a stream per refill, and how much consumed input a
/// stream reader keeps before it lets it go.
const CHUNK: usize = 64 * 1024;

/// What a reader reads: the bytes a stream gave it, or the string of
/// Tondo it was given, which it holds and reads where it is. `at` and
/// `len` say where they are, so that reading a byte takes no branch.
struct Input {
    at: *const u8,
    len: usize,
    owned: Vec<u8>,
    held: *mut Str,
}

impl Input {
    fn owned(bytes: Vec<u8>) -> Input {
        let mut input = Input { at: std::ptr::null(), len: 0, owned: bytes, held: std::ptr::null_mut() };
        input.point();
        input
    }

    /// A string, held, not copied: one shared is never changed in place. A
    /// short one is copied, as its bytes are in its word, which the caller
    /// has.
    fn held(text: *mut Str) -> Input {
        if crate::strings::short(text) {
            return Input::owned(unsafe { str_bytes(&text) }.to_vec());
        }
        unsafe { super::tondo_rt_str_retain(text) };
        let bytes = unsafe { str_bytes(&text) };
        Input { at: bytes.as_ptr(), len: bytes.len(), owned: Vec::new(), held: text }
    }

    fn point(&mut self) {
        (self.at, self.len) = (self.owned.as_ptr(), self.owned.len());
    }

    /// The first `count` bytes of a stream, consumed.
    fn drop_first(&mut self, count: usize) {
        self.owned.drain(..count);
        self.point();
    }
}

impl std::ops::Deref for Input {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.at, self.len) }
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        if !self.held.is_null() {
            unsafe { super::tondo_rt_str_release(self.held) };
        }
    }
}

struct Reader {
    /// The input not let go yet; `offset` is where it starts in the whole.
    input: Input,
    offset: usize,
    position: usize,
    /// More input, read as parsing needs it, and whether it ended.
    source: Option<Source>,
    exhausted: bool,
    /// The lines that ended in input already let go, and the characters
    /// since the last of them, for line and column numbers.
    lines_before: usize,
    column_carry: usize,
    /// Where a value whose text is being kept started.
    pinned: Option<usize>,
    frames: Vec<Frame>,
    /// The text of the last string, key or number.
    text: String,
    /// The keys of the objects open, one after another, and where each
    /// ends: one buffer for them all rather than a string each.
    keys: String,
    key_ends: Vec<usize>,
    /// The last number, when it is an integer that fits `Int`.
    integer: Option<i64>,
    done: bool,
    root_seen: bool,
    error: Option<(String, usize)>,
    /// Whether a later key that repeats an earlier one is an error.
    duplicates: bool,
    /// How deep arrays and objects may nest: `JsonLimits.maxNestingDepth`.
    deepest: usize,
    /// Whether values may follow the first, as `go list -json` writes them.
    several: bool,
    /// The caller reads each top-level value in a single call.
    whole: bool,
    /// Where the value of the last event started.
    start: usize,
    /// The block the short texts it gives are pieces of: one allocation
    /// for a document's names and numbers rather than one each.
    pieces: Option<OpenPieces>,
}

/// What a reader says to each read after one that was cut.
const CUT: &str = "cannot read the stream: a cancel or a `within` cut an earlier read of this reader, which cannot \
    go on (open the stream again for a new one)";

/// The most room a block of texts takes: a text kept keeps its block.
const PIECES_ROOM: usize = 512;

#[repr(C)]
pub struct ReaderObject {
    rc: AtomicUsize,
    /// Held while the reader waits for its stream, as a token may end in what
    /// has not come yet.
    lock: TaskLock,
    /// Touched by whoever holds `lock`.
    reader: UnsafeCell<Reader>,
}

/// A reader while this holds its lock.
struct Reading<'a> {
    reader: &'a mut Reader,
    _held: TaskHeld<'a>,
}

impl std::ops::Deref for Reading<'_> {
    type Target = Reader;

    fn deref(&self) -> &Reader {
        self.reader
    }
}

impl std::ops::DerefMut for Reading<'_> {
    fn deref_mut(&mut self) -> &mut Reader {
        self.reader
    }
}

/// Readers and writers of documents let go on this thread, with the room
/// their buffers grew to, for the next: decoding or encoding a document
/// made one and its buffers each time, and grew them as it went.
// The boxes are what is kept: a program holds a reader by its box.
#[allow(clippy::vec_box)]
struct Spare {
    readers: Vec<Box<ReaderObject>>,
    writers: Vec<Box<WriterObject>>,
}

thread_local! {
    /// Made when the thread first keeps one; it goes as the thread ends
    /// (`keep_until_end`), not with a destructor of the thread-local's own.
    static SPARE: std::cell::Cell<*mut Spare> = const { std::cell::Cell::new(std::ptr::null_mut()) };
}

/// This thread's spare readers and writers, as many of each as its vector's
/// room, lent to `f`.
fn spare<R>(f: impl FnOnce(&mut Spare) -> R) -> R {
    let mut kept = SPARE.with(std::cell::Cell::get);
    if kept.is_null() {
        kept = first_spare();
    }
    // Nothing `f` does comes back here.
    f(unsafe { &mut *kept })
}

/// Makes this thread's spare readers and writers, with room for none under
/// the heap's check, which a stale use of one is to fault for; apart, as it
/// is once a thread.
#[cold]
#[inline(never)]
fn first_spare() -> *mut Spare {
    let room = if crate::heap::checked::on() { 0 } else { SPARES };
    let (readers, writers) = (Vec::with_capacity(room), Vec::with_capacity(room));
    let kept = Box::into_raw(Box::new(Spare { readers, writers }));
    SPARE.with(|cell| cell.set(kept));
    unsafe fn free(kept: *mut u8, own: bool) {
        let kept = kept as *mut Spare;
        if !own {
            let spare = unsafe { &mut *kept };
            spare.readers.clear();
            spare.writers.clear();
            return;
        }
        SPARE.with(|cell| {
            if cell.get() == kept {
                cell.set(std::ptr::null_mut());
            }
        });
        drop(unsafe { Box::from_raw(kept) });
    }
    crate::tasks::keep_until_end(free, kept as *mut u8);
    kept
}

/// How many of each a thread keeps, and the most room a kept buffer has.
const SPARES: usize = 4;
const KEPT_ROOM: usize = 64 * 1024;

impl Reader {
    fn new(input: Input, source: Option<Source>, duplicates: bool, deepest: usize) -> Reader {
        // Room for a usual document's text and keys from the start, rather
        // than a few allocations to grow into it.
        let buffers =
            (Vec::with_capacity(8), String::with_capacity(64), String::with_capacity(128), Vec::with_capacity(16));
        Reader::with(input, source, (duplicates, deepest), buffers)
    }

    /// A reader of `input`; one whose bound of nesting is more than a
    /// task's stack holds fails at its first event, saying so.
    fn with(
        input: Input,
        source: Option<Source>,
        (duplicates, deepest): (bool, usize),
        (frames, text, keys, key_ends): (Vec<Frame>, String, String, Vec<usize>),
    ) -> Reader {
        let error = (deepest > CEILING)
            .then(|| (crate::limits::above_ceiling("JsonLimits", deepest as u64, CEILING as u64), NOWHERE));
        Reader {
            input,
            offset: 0,
            position: 0,
            exhausted: source.is_none(),
            source,
            lines_before: 0,
            column_carry: 0,
            pinned: None,
            frames,
            text,
            keys,
            key_ends,
            integer: None,
            done: false,
            root_seen: false,
            error,
            duplicates,
            deepest,
            several: false,
            whole: false,
            start: 0,
            pieces: None,
        }
    }

    /// As `new`, in a reader let go before, whose buffers keep their room:
    /// of a text, `held`; of a stream, the bytes its last stream left room
    /// for.
    fn renew(&mut self, held: Option<*mut Str>, source: Option<Source>, duplicates: bool, deepest: usize) {
        let input = match held {
            Some(text) => Input::held(text),
            None => {
                let mut room = std::mem::take(&mut self.input.owned);
                room.clear();
                Input::owned(room)
            }
        };
        let (mut frames, mut text, mut keys, mut key_ends) = (
            std::mem::take(&mut self.frames),
            std::mem::take(&mut self.text),
            std::mem::take(&mut self.keys),
            std::mem::take(&mut self.key_ends),
        );
        frames.clear();
        text.clear();
        keys.clear();
        key_ends.clear();
        *self = Reader::with(input, source, (duplicates, deepest), (frames, text, keys, key_ends));
    }

    /// What a reader let go of keeps: its buffers, if they did not grow
    /// past what is worth keeping, and nothing it read.
    fn spare(&mut self) -> bool {
        self.input = Input::owned(std::mem::take(&mut self.input.owned));
        self.pieces = None;
        self.source = None;
        self.error = None;
        self.text.capacity() + self.keys.capacity() + self.input.owned.capacity() <= KEPT_ROOM
    }

    fn fail(&mut self, message: impl Into<String>) -> i64 {
        if self.error.is_none() {
            self.error = Some((message.into(), self.offset + self.position));
        }
        ERROR
    }

    fn skip_space(&mut self) {
        while let Some(b' ' | b'\t' | b'\n' | b'\r') = self.peek() {
            self.position += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        if self.position >= self.input.len() {
            self.ensure(1);
        }
        self.input.get(self.position).copied()
    }

    /// Reads from the source until `count` bytes follow the position, or
    /// it ends; whether they do.
    fn ensure(&mut self, count: usize) -> bool {
        while self.input.len() < self.position + count && !self.exhausted {
            let Some(source) = &self.source else {
                self.exhausted = true;
                break;
            };
            let owned = &mut self.input.owned;
            crate::io::shares(source.0);
            // A body of a known length says where it ends without another
            // read, and the texts of a short document take a short block.
            let read = if crate::tasks::refused_midway() {
                Err(std::io::ErrorKind::Interrupted.into())
            } else {
                run(source.0, |s| s.read_into(owned, CHUNK).map(|more| more && !s.ended()))
            };
            self.input.point();
            match read {
                Ok(true) => {}
                Ok(false) => self.exhausted = true,
                Err(error) => {
                    self.exhausted = true;
                    // `Io` in the library, by how it begins.
                    self.fail(match error.kind() {
                        // It may have stopped inside a token, whose start is lost.
                        std::io::ErrorKind::Interrupted => CUT.into(),
                        _ => format!("cannot read the stream: {error}"),
                    });
                }
            }
        }
        self.input.len() >= self.position + count
    }

    /// Lets consumed input go, keeping what a kept value still needs.
    fn compact(&mut self) {
        if self.source.is_none() || self.position < CHUNK {
            return;
        }
        let keep = self.pinned.map_or(self.position, |p| (p - self.offset).min(self.position));
        let dropped = &self.input[..keep];
        match dropped.iter().rposition(|&b| b == b'\n') {
            Some(last) => {
                self.lines_before += dropped.iter().filter(|&&b| b == b'\n').count();
                self.column_carry = String::from_utf8_lossy(&dropped[last + 1..]).chars().count();
            }
            None => self.column_carry += String::from_utf8_lossy(dropped).chars().count(),
        }
        self.input.drop_first(keep);
        self.offset += keep;
        self.position -= keep;
    }

    /// The key `at` of the objects open.
    fn key(&self, at: usize) -> &str {
        let start = if at == 0 { 0 } else { self.key_ends[at - 1] };
        &self.keys[start..self.key_ends[at]]
    }

    /// The JSON path of the value at the current position.
    fn path(&self) -> String {
        let mut path = String::from("$");
        // An object's keys end where those of the next object open start.
        let firsts: Vec<usize> = self
            .frames
            .iter()
            .filter_map(|frame| match frame {
                Frame::Object { first, .. } => Some(*first),
                _ => None,
            })
            .collect();
        let mut object = 0;
        for frame in &self.frames {
            match frame {
                Frame::Array { index, started: true } => write!(path, "[{}]", index.saturating_sub(1)).unwrap(),
                Frame::Object { first, .. } => {
                    let end = firsts.get(object + 1).copied().unwrap_or(self.key_ends.len());
                    object += 1;
                    if end == *first {
                        continue;
                    }
                    let key = self.key(end - 1);
                    if !key.is_empty() && key.chars().all(|c| c.is_alphanumeric() || c == '_') {
                        write!(path, ".{key}").unwrap()
                    } else {
                        write!(path, "[{key:?}]").unwrap()
                    }
                }
                _ => {}
            }
        }
        path
    }

    /// The line and column of an offset in the whole input.
    fn line_column(&self, offset: usize) -> (usize, usize) {
        let before = &self.input[..offset.saturating_sub(self.offset).min(self.input.len())];
        let line = self.lines_before + before.iter().filter(|&&b| b == b'\n').count() + 1;
        let column = match before.iter().rposition(|&b| b == b'\n') {
            Some(last) => String::from_utf8_lossy(&before[last + 1..]).chars().count() + 1,
            None => self.column_carry + String::from_utf8_lossy(before).chars().count() + 1,
        };
        (line, column)
    }

    fn next(&mut self) -> i64 {
        if self.error.is_some() {
            return ERROR;
        }
        if self.done {
            return END;
        }
        self.compact();
        self.skip_space();
        // Several values may be none.
        if self.several && !self.root_seen && self.peek().is_none() {
            self.done = true;
            return END;
        }
        // Close containers, and separate and key their members.
        let (array, expect_key, started) = match self.frames.last() {
            Some(Frame::Array { started, .. }) => (true, false, *started),
            Some(Frame::Object { expect_key, started, .. }) => (false, *expect_key, *started),
            None if self.root_seen => {
                if self.peek().is_some() {
                    if self.several {
                        return self.value();
                    }
                    return self.fail("unexpected data after the value");
                }
                self.done = true;
                return END;
            }
            None => {
                self.root_seen = true;
                return self.value();
            }
        };
        if array || expect_key {
            let close = if array { b']' } else { b'}' };
            if self.peek() == Some(close) {
                self.position += 1;
                if let Some(Frame::Object { first, .. }) = self.frames.pop() {
                    self.keys.truncate(if first == 0 { 0 } else { self.key_ends[first - 1] });
                    self.key_ends.truncate(first);
                }
                return self.after_value(if array { END_ARRAY } else { END_OBJECT });
            }
            if started {
                if self.peek() != Some(b',') {
                    return self.fail(if array { "expected `,` or `]`" } else { "expected `,` or `}`" });
                }
                self.position += 1;
                self.skip_space();
            }
        }
        if array {
            if let Some(Frame::Array { index, started }) = self.frames.last_mut() {
                *started = true;
                *index += 1;
            }
        } else if expect_key {
            if self.peek() != Some(b'"') {
                return self.fail("expected a key in quotes");
            }
            if let Err(message) = self.string() {
                return self.fail(message);
            }
            self.skip_space();
            if self.peek() != Some(b':') {
                return self.fail("expected `:` after a key");
            }
            self.position += 1;
            let Some(&Frame::Object { first, bits, .. }) = self.frames.last() else {
                unreachable!("an object is open")
            };
            let bit =
                1u64 << (self.text.bytes().fold(self.text.len() as u32, |h, b| h.wrapping_mul(31) ^ b as u32) % 64);
            if let Some(Frame::Object { bits, .. }) = self.frames.last_mut() {
                *bits |= bit;
            }
            let repeated = if self.duplicates || bits & bit == 0 && self.key_ends.len() - first < FEW_KEYS {
                false
            } else if self.key_ends.len() - first < FEW_KEYS {
                (first..self.key_ends.len()).any(|at| self.key(at) == self.text)
            } else {
                let mut set = match self.frames.last_mut() {
                    Some(Frame::Object { set, .. }) => set.take(),
                    _ => None,
                }
                .unwrap_or_else(|| (first..self.key_ends.len()).map(|at| self.key(at).to_string()).collect());
                let repeated = !set.insert(self.text.clone());
                if let Some(Frame::Object { set: kept, .. }) = self.frames.last_mut() {
                    *kept = Some(set);
                }
                repeated
            };
            self.keys.push_str(&self.text);
            self.key_ends.push(self.keys.len());
            if let Some(Frame::Object { expect_key, started, .. }) = self.frames.last_mut() {
                *started = true;
                *expect_key = false;
            }
            if repeated {
                // The path that goes with it ends in the key.
                return self.fail("duplicate key");
            }
            return KEY;
        }
        self.value()
    }

    /// Records that a member value ended.
    fn after_value(&mut self, event: i64) -> i64 {
        if let Some(Frame::Object { expect_key, .. }) = self.frames.last_mut() {
            *expect_key = true;
        }
        event
    }

    fn value(&mut self) -> i64 {
        self.skip_space();
        self.start = self.offset + self.position;
        let Some(byte) = self.peek() else {
            return self.fail("unexpected end of input");
        };
        match byte {
            b'{' | b'[' => {
                if self.frames.len() >= self.deepest {
                    let (deepest, ceiling) = (self.deepest as u64, Some(CEILING as u64));
                    return self.fail(crate::limits::deeper("the document", deepest, "json", "JsonLimits", ceiling));
                }
                self.position += 1;
                if byte == b'{' {
                    let frame = Frame::Object {
                        first: self.key_ends.len(),
                        set: None,
                        bits: 0,
                        expect_key: true,
                        started: false,
                    };
                    self.frames.push(frame);
                    BEGIN_OBJECT
                } else {
                    self.frames.push(Frame::Array { index: 0, started: false });
                    BEGIN_ARRAY
                }
            }
            b'"' => match self.string() {
                Ok(()) => self.after_value(STRING),
                Err(message) => self.fail(message),
            },
            b't' | b'f' | b'n' => {
                let (word, event) = match byte {
                    b't' => ("true", TRUE),
                    b'f' => ("false", FALSE),
                    _ => ("null", NULL),
                };
                if self.ensure(word.len()) && self.input[self.position..].starts_with(word.as_bytes()) {
                    self.position += word.len();
                    self.after_value(event)
                } else {
                    self.fail("unexpected character")
                }
            }
            b'-' | b'0'..=b'9' => match self.number() {
                Ok(()) => {
                    let integral = !self.text.contains(['.', 'e', 'E']);
                    self.integer = if integral { self.text.parse().ok() } else { None };
                    self.after_value(NUMBER)
                }
                Err(message) => self.fail(message),
            },
            _ => self.fail("unexpected character"),
        }
    }

    /// A number, into `text`.
    fn number(&mut self) -> Result<(), &'static str> {
        let start = self.position;
        let digits = |r: &mut Reader| {
            let begin = r.position;
            while let Some(b'0'..=b'9') = r.peek() {
                r.position += 1;
            }
            r.position - begin
        };
        if self.peek() == Some(b'-') {
            self.position += 1;
        }
        match self.peek() {
            Some(b'0') => self.position += 1,
            Some(b'1'..=b'9') => {
                digits(self);
            }
            _ => return Err("invalid number"),
        }
        if self.peek() == Some(b'.') {
            self.position += 1;
            if digits(self) == 0 {
                return Err("invalid number: digits must follow `.`");
            }
        }
        if let Some(b'e' | b'E') = self.peek() {
            self.position += 1;
            if let Some(b'+' | b'-') = self.peek() {
                self.position += 1;
            }
            if digits(self) == 0 {
                return Err("invalid number: digits must follow the exponent");
            }
        }
        self.text.clear();
        self.text.push_str(std::str::from_utf8(&self.input[start..self.position]).unwrap_or_default());
        Ok(())
    }

    fn hex4(&mut self) -> Result<u32, &'static str> {
        self.ensure(4);
        let digits = self.input.get(self.position..self.position + 4).ok_or("invalid escape")?;
        let text = std::str::from_utf8(digits).map_err(|_| "invalid escape")?;
        let value = u32::from_str_radix(text, 16).map_err(|_| "invalid escape")?;
        self.position += 4;
        Ok(value)
    }

    /// A string, into `text`, reusing its buffer.
    fn string(&mut self) -> Result<(), &'static str> {
        let mut out = std::mem::take(&mut self.text).into_bytes();
        out.clear();
        let read = self.string_into(&mut out);
        // Text read from a string is UTF-8 already: a run of it ends at an
        // ASCII byte, and an escape adds a whole character.
        let valid = read.and_then(|()| match self.source {
            None => Ok(()),
            Some(_) => simdutf8::basic::from_utf8(&out).map(|_| ()).map_err(|_| "invalid UTF-8 in string"),
        });
        if valid.is_err() {
            out.clear();
        }
        // Valid UTF-8, or empty.
        self.text = unsafe { String::from_utf8_unchecked(out) };
        valid
    }

    fn string_into(&mut self, out: &mut Vec<u8>) -> Result<(), &'static str> {
        self.position += 1;
        loop {
            // The bytes that need nothing done, at once.
            let rest = &self.input[self.position.min(self.input.len())..];
            let run = rest.iter().position(|&b| b == b'"' || b == b'\\' || b < 0x20).unwrap_or(rest.len());
            out.extend_from_slice(&rest[..run]);
            self.position += run;
            let Some(byte) = self.peek() else { return Err("unterminated string") };
            self.position += 1;
            match byte {
                b'"' => return Ok(()),
                b'\\' => {
                    let Some(escape) = self.peek() else { return Err("unterminated string") };
                    self.position += 1;
                    let c = match escape {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => {
                            let first = self.hex4()?;
                            let code = if (0xD800..0xDC00).contains(&first) {
                                if !(self.ensure(2) && self.input[self.position..].starts_with(b"\\u")) {
                                    return Err("unpaired surrogate in escape");
                                }
                                self.position += 2;
                                let second = self.hex4()?;
                                if !(0xDC00..0xE000).contains(&second) {
                                    return Err("unpaired surrogate in escape");
                                }
                                0x10000 + ((first - 0xD800) << 10) + (second - 0xDC00)
                            } else if (0xDC00..0xE000).contains(&first) {
                                return Err("unpaired surrogate in escape");
                            } else {
                                first
                            };
                            char::from_u32(code).ok_or("invalid escape")?
                        }
                        _ => return Err("invalid escape"),
                    };
                    let mut buffer = [0; 4];
                    out.extend_from_slice(c.encode_utf8(&mut buffer).as_bytes());
                }
                0..0x20 => return Err("control character in string"),
                _ => out.push(byte),
            }
        }
    }

    /// Whether what the program asks of the reader stops its task. It is a read
    /// when the reader is over a stream, and stops a cancelled task though the
    /// bytes had come (11.15); over a text nothing is to stop it. Only the
    /// reader knows the two apart, so it answers here as a read whose wait was
    /// cut does: with an error, at which the library stops the task.
    #[inline]
    fn stops(&self) -> bool {
        if self.source.is_none() {
            return false;
        }
        // Check the exact time before each top-level value of a stream.
        // Checking the end of a single document still belongs to that read.
        if self.whole && self.root_seen && (!self.several || !self.frames.is_empty()) {
            crate::tasks::refused_midway()
        } else {
            crate::tasks::refused_if_told()
        }
    }

    /// The same, asked for a piece of a value that a decoder reads. What it had read is
    /// lost with it, so inside one the reader does not go on: who reads next would have
    /// the rest of that value for a whole one.
    #[inline]
    fn stops_midway(&mut self) -> bool {
        self.stops() && self.stopped_midway()
    }

    #[cold]
    #[inline(never)]
    fn stopped_midway(&mut self) -> bool {
        if !self.frames.is_empty() {
            self.exhausted = true;
            self.fail(CUT);
        }
        true
    }

    /// Skips the rest of the value whose first event was `event`.
    fn skip(&mut self, event: i64) -> i64 {
        if event != BEGIN_ARRAY && event != BEGIN_OBJECT {
            return 0;
        }
        let depth = self.frames.len();
        loop {
            match self.next() {
                ERROR => return ERROR,
                END => return self.fail("unexpected end of input"),
                END_ARRAY | END_OBJECT if self.frames.len() < depth => return 0,
                _ => {}
            }
        }
    }
}

/// The reader, once no other task uses it: none if the task was cancelled as
/// it waited for one that reads its stream, and unwinds.
#[inline]
fn reader<'a>(object: *mut ReaderObject) -> Option<Reading<'a>> {
    let object = unsafe { &*object };
    let _held = object.lock.lock()?;
    Some(Reading { reader: unsafe { &mut *object.reader.get() }, _held })
}

/// `jsonnative.reader(text, duplicates, deepest)`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_json_reader(text: *const Str, duplicates: u8, deepest: i64) -> *mut ReaderObject {
    made(Some(text as *mut Str), None, duplicates != 0, deepest.max(0) as usize)
}

/// `jsonnative.streamReader(stream, duplicates)`: reads the stream as the
/// document needs it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_json_stream_reader(
    stream: *mut StreamObject,
    duplicates: u8,
    deepest: i64,
) -> *mut ReaderObject {
    made(None, Some(Source(retain(stream))), duplicates != 0, deepest.max(0) as usize)
}

/// A reader of a text or a stream, one of this thread's spares if it has one.
fn made(held: Option<*mut Str>, source: Option<Source>, duplicates: bool, deepest: usize) -> *mut ReaderObject {
    if let Some(mut spare) = spare(|spare| spare.readers.pop()) {
        spare.reader.get_mut().renew(held, source, duplicates, deepest);
        *spare.rc.get_mut() = 1;
        LIVE_OBJECTS.made();
        return Box::into_raw(spare);
    }
    let input = held.map_or_else(|| Input::owned(Vec::new()), Input::held);
    reader_object(Reader::new(input, source, duplicates, deepest))
}

/// One call reads each value whole. With `several`, more values may follow.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_json_whole(object: *mut ReaderObject, several: u8) {
    if let Some(mut reader) = reader(object) {
        reader.whole = true;
        reader.several = several != 0;
    }
}

fn reader_object(reader: Reader) -> *mut ReaderObject {
    LIVE_OBJECTS.made();
    Box::into_raw(Box::new(ReaderObject {
        rc: AtomicUsize::new(1),
        lock: TaskLock::new(),
        reader: UnsafeCell::new(reader),
    }))
}

/// The next event for the program's own code (`Reader.next`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_json_next(object: *mut ReaderObject) -> i64 {
    let Some(mut reader) = reader(object) else { return ERROR };
    if reader.stops() {
        return ERROR;
    }
    reader.next()
}

/// The next event as `next`, but `INTEGER` for a number that is an
/// integer fitting `Int`, whose value `integer` gives without its text.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_json_next_event(object: *mut ReaderObject) -> i64 {
    let Some(mut reader) = reader(object) else { return ERROR };
    if reader.stops_midway() {
        return ERROR;
    }
    match reader.next() {
        NUMBER if reader.integer.is_some() => INTEGER,
        event => event,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_json_integer(object: *mut ReaderObject) -> i64 {
    reader(object).and_then(|reader| reader.integer).unwrap_or(0)
}

/// The text of the last string, key or number: a short one a piece of the
/// reader's block, as large as the input left, up to `PIECES_ROOM`; one that
/// follows a full block, of a document that makes more texts than that,
/// three times as large. In a region, one of it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_json_text(
    object: *mut ReaderObject,
    region: *mut crate::regions::Region,
) -> *mut Str {
    let Some(mut reader) = reader(object) else { return crate::strings::str_in(region, b"") };
    let r = &mut *reader;
    let len = r.text.len();
    if !region.is_null() {
        return crate::strings::str_in(region, r.text.as_bytes());
    }
    if len <= crate::strings::SHORT_MAX || len >= POSITIONED_FROM {
        return str_new(r.text.as_bytes());
    }
    if !r.pieces.as_ref().is_some_and(|pieces| pieces.fits(len)) {
        let left = if r.exhausted { r.input.len() - r.position } else { PIECES_ROOM };
        let room = OpenPieces::room(len) + if r.pieces.is_some() { 3 * left } else { left };
        r.pieces = Some(OpenPieces::new(room.min(PIECES_ROOM).max(OpenPieces::room(len))));
    }
    r.pieces.as_mut().map_or_else(|| str_new(r.text.as_bytes()), |pieces| pieces.push(r.text.as_bytes()))
}

/// Skips the rest of a value whose first event was `event`; 0 or -1. A value
/// of one event has no rest to read.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_json_skip(object: *mut ReaderObject, event: i64) -> i64 {
    let Some(mut reader) = reader(object) else { return ERROR };
    if matches!(event, BEGIN_ARRAY | BEGIN_OBJECT) && reader.stops_midway() {
        return ERROR;
    }
    reader.skip(event)
}

/// What `field` gives at the end of an object, and for a member none of
/// the names is when unknown fields are rejected.
const FIELDS_END: i64 = -2;
const UNKNOWN: i64 = -3;

/// `reader.field(names, reject)`: the next member of an object, read up to
/// its value, as a derived decoder numbers its fields: the index of its key
/// among `names`, compared in place, with no string made for it. A member
/// none of them is skipped whole and gives the number of names, or, when
/// `reject`, fails after its value's first token, as `unknownField` does.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_json_field(
    object: *mut ReaderObject,
    names: *mut crate::ArrayHeader,
    reject: u8,
) -> i64 {
    let Some(mut r) = reader(object) else { return ERROR };
    if r.stops_midway() {
        return ERROR;
    }
    match r.next() {
        KEY => {}
        END_OBJECT => return FIELDS_END,
        ERROR => return ERROR,
        _ => return r.fail("expected a key"),
    }
    let count = unsafe { (*names).len };
    for index in 0..count {
        let name = unsafe { str_bytes(&*(crate::element(names, 8, index) as *const *const Str)) };
        if name == r.text.as_bytes() {
            return index as i64;
        }
    }
    let key = (reject != 0).then(|| r.text.clone());
    let first = r.next();
    if first == ERROR {
        return ERROR;
    }
    if let Some(key) = key {
        r.fail(format!("unknown field `{key}`"));
        return UNKNOWN;
    }
    match r.skip(first) {
        ERROR => ERROR,
        _ => count as i64,
    }
}

/// The text of the value whose first event was `event`, skipping the rest
/// of it; empty after a failure.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_json_raw(
    object: *mut ReaderObject,
    event: i64,
    region: *mut crate::regions::Region,
) -> *mut Str {
    let Some(mut r) = reader(object) else { return crate::strings::str_in(region, b"") };
    if matches!(event, BEGIN_ARRAY | BEGIN_OBJECT) && r.stops_midway() {
        return crate::strings::str_in(region, b"");
    }
    let begin = r.start;
    r.pinned = Some(begin);
    let skipped = r.skip(event);
    r.pinned = None;
    if skipped < 0 {
        return crate::strings::str_in(region, b"");
    }
    let text = r.input[begin - r.offset..r.position].to_vec();
    crate::strings::str_in(region, &text)
}

/// Records a failure the caller found at the current position.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_json_fail(object: *mut ReaderObject, message: *const Str) {
    let message = String::from_utf8_lossy(unsafe { str_bytes(&message) }).into_owned();
    if let Some(mut reader) = reader(object) {
        reader.fail(message);
    }
}

/// The failure, if any: its message; or the path, line and column of the
/// current position (`which` 0, 1, 2, 3).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_json_where(
    object: *mut ReaderObject,
    which: i64,
    region: *mut crate::regions::Region,
) -> *mut Str {
    let Some(r) = reader(object) else { return crate::strings::str_in(region, b"") };
    let offset = r.error.as_ref().map_or(r.offset + r.position, |(_, at)| *at);
    let (line, column) = if offset == NOWHERE { (0, 0) } else { r.line_column(offset) };
    let text = match which {
        0 => r.error.as_ref().map_or(String::new(), |(message, _)| message.clone()),
        1 if offset == NOWHERE => String::new(),
        1 => r.path(),
        2 => line.to_string(),
        _ => column.to_string(),
    };
    crate::strings::str_in(region, text.as_bytes())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_json_reader_release(object: *mut ReaderObject) {
    if object.is_null() {
        return;
    }
    unsafe {
        if (*object).rc.fetch_sub(1, Ordering::Release) != 1 {
            return;
        }
        std::sync::atomic::fence(Ordering::Acquire);
        LIVE_OBJECTS.gone_at(object as usize, std::mem::size_of::<ReaderObject>());
        let mut object = Box::from_raw(object);
        if object.reader.get_mut().spare() {
            spare(|spare| {
                if spare.readers.len() < spare.readers.capacity() {
                    spare.readers.push(object);
                }
            });
        }
    }
}

// ---------------------------------------------------------------------------
// Writer
// ---------------------------------------------------------------------------

mod canonical;

/// RFC 8785 sorts names by UTF-16 code unit. The same index catches
/// repeated names as soon as the writer receives the second key.
#[derive(Default, Eq, PartialEq)]
struct Key(String);

impl Ord for Key {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.encode_utf16().cmp(other.0.encode_utf16())
    }
}

impl PartialOrd for Key {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// A value kept until the entire canonical document is valid.
enum Tree {
    Leaf(String),
    Array(Vec<Tree>),
    Object(BTreeMap<Key, Tree>),
}

enum WriteError {
    Io(String),
    Range(&'static str),
    Syntax(String),
}

/// A container being written: whether it is an object, whether it has
/// members yet, and whether a key was just written.
struct Open {
    object: bool,
    members: bool,
    keyed: bool,
}

/// How far the document being written is.
#[derive(Clone, Copy, PartialEq)]
enum Document {
    Unwritten,
    /// It has its value, or its start.
    Begun,
    /// Its stream took it whole: another may follow, or none.
    Delivered,
    /// As `Delivered`, and it ended in a number or a word, which what follows
    /// would go on.
    DeliveredBare,
}

struct Writer {
    out: String,
    pretty: bool,
    canonical: bool,
    /// `htmlSafe`: `<`, `>`, `&`, U+2028 and U+2029 escaped, so the output
    /// can go inside an HTML page's script.
    html: bool,
    /// The containers open.
    open: Vec<Open>,
    document: Document,
    /// Canonical output: the containers being built, and finished roots.
    stack: Vec<(Tree, Option<Key>)>,
    root: Option<Tree>,
    pending_key: Option<Key>,
    /// The first failure to write a value, or to pass one to the sink.
    failed: Option<WriteError>,
}

#[repr(C)]
pub struct WriterObject {
    rc: AtomicUsize,
    writer: Mutex<Writer>,
    /// The stream output goes to as it grows, with no lock held.
    sink: Option<Sink>,
}

impl WriterObject {
    fn locked(&self) -> std::sync::MutexGuard<'_, Writer> {
        self.writer.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Passes the output to the sink once enough gathers, or `all` of it.
    #[cold]
    #[inline(never)]
    fn deliver(&self, all: bool) {
        let Some(sink) = &self.sink else { return };
        let take = || {
            let mut writer = self.locked();
            if writer.out.is_empty() || (!all && writer.out.len() < CHUNK) {
                return None;
            }
            let piece = std::mem::take(&mut writer.out).into_bytes();
            writer.failed.is_none().then_some(piece)
        };
        sink.pass(take, |message| self.failed(message));
    }

    /// Flushes the sink, unless something failed before.
    fn flush(&self) {
        let failed = self.locked().failed.is_some();
        if let Some(sink) = &self.sink
            && !failed
            && let Err(message) = sink.flush()
        {
            self.failed(message);
        }
    }

    fn failed(&self, message: String) {
        self.locked().failed.get_or_insert(WriteError::Io(message));
    }
}

/// The bytes `quote` looks at: control characters, `"` and `\`, and with
/// `html` the first bytes of what it escapes for a page.
const ESCAPED: [[bool; 256]; 2] = {
    let mut table = [[false; 256]; 2];
    let mut byte = 0;
    while byte < 0x20 {
        table[0][byte] = true;
        table[1][byte] = true;
        byte += 1;
    }
    let mut each = 0;
    while each < 2 {
        table[each][b'"' as usize] = true;
        table[each][b'\\' as usize] = true;
        each += 1;
    }
    table[1][b'<' as usize] = true;
    table[1][b'>' as usize] = true;
    table[1][b'&' as usize] = true;
    table[1][0xe2] = true;
    table
};

/// A text as a JSON string; with `html`, also safe inside an HTML page.
fn quote(out: &mut String, text: &str, html: bool) {
    out.push('"');
    // The runs that need no escape go in whole.
    let mut run = 0;
    let bytes = text.as_bytes();
    let escaped = &ESCAPED[html as usize];
    let mut at = 0;
    while at < bytes.len() {
        let byte = bytes[at];
        if !escaped[byte as usize] {
            at += 1;
            continue;
        }
        let (escape, length) = match byte {
            b'"' => ("\\\"", 1),
            b'\\' => ("\\\\", 1),
            b'\n' => ("\\n", 1),
            b'\r' => ("\\r", 1),
            b'\t' => ("\\t", 1),
            0x08 => ("\\b", 1),
            0x0c => ("\\f", 1),
            0x00..=0x1f => ("", 1),
            b'<' if html => ("\\u003c", 1),
            b'>' if html => ("\\u003e", 1),
            b'&' if html => ("\\u0026", 1),
            // U+2028 and U+2029, which end a line of JavaScript.
            0xe2 if html && bytes.get(at + 1) == Some(&0x80) && matches!(bytes.get(at + 2), Some(0xa8 | 0xa9)) => {
                (if bytes[at + 2] == 0xa8 { "\\u2028" } else { "\\u2029" }, 3)
            }
            _ => {
                at += 1;
                continue;
            }
        };
        out.push_str(&text[run..at]);
        if escape.is_empty() {
            write!(out, "\\u{byte:04x}").unwrap();
        } else {
            out.push_str(escape);
        }
        at += length;
        run = at;
    }
    out.push_str(&text[run..]);
    out.push('"');
}

/// Ordinary JSON uses the shortest round trip and `null` for a non-finite float.
fn float_text(value: f64) -> String {
    if !value.is_finite() {
        return "null".into();
    }
    if value == 0.0 {
        return "0".into();
    }
    let magnitude = value.abs();
    if (1e-7..1e21).contains(&magnitude) {
        let text = format!("{value}");
        text.strip_suffix(".0").map(String::from).unwrap_or(text)
    } else {
        let text = format!("{value:e}");
        let (mantissa, exponent) = text.split_once('e').unwrap();
        let sign = if exponent.starts_with('-') { "" } else { "+" };
        format!("{mantissa}e{sign}{exponent}")
    }
}

impl Writer {
    /// What goes before a value, when one may go here.
    #[inline]
    fn before_value(&mut self) {
        match self.open.last_mut() {
            Some(open) if open.keyed => open.keyed = false,
            Some(open) if !open.object => self.before_member(),
            Some(_) => self.syntax("write a JSON object key before its value"),
            None if self.document == Document::Begun => self.syntax("write only one top-level JSON value"),
            None => {
                self.after_a_document();
                self.document = Document::Begun;
            }
        }
    }

    /// Parts two documents that would read as one, as `1` and `2`.
    fn after_a_document(&mut self) {
        if self.document == Document::DeliveredBare {
            self.out.push(' ');
        }
    }

    fn before_member(&mut self) {
        let indent = self.open.len();
        if let Some(open) = self.open.last_mut() {
            if open.members {
                self.out.push(',');
            }
            open.members = true;
            if self.pretty {
                self.out.push('\n');
                self.out.push_str(&"  ".repeat(indent));
            }
        }
    }

    /// A scalar, already as JSON text.
    fn leaf(&mut self, text: String) {
        if self.canonical {
            self.add(Tree::Leaf(text));
            return;
        }
        self.leaf_text(&text);
    }

    /// A leaf written as it is, without a copy of its text.
    fn leaf_text(&mut self, text: &str) {
        if self.canonical {
            return self.add(Tree::Leaf(text.to_string()));
        }
        self.before_value();
        self.out.push_str(text);
    }

    #[cold]
    fn syntax(&mut self, message: &'static str) {
        self.failed.get_or_insert_with(|| WriteError::Syntax(message.into()));
    }

    fn accepts_value(&mut self) -> bool {
        if self.failed.is_some() {
            return false;
        }
        match self.stack.last() {
            None if self.root.is_some() => self.syntax("write only one top-level JSON value"),
            Some((Tree::Object(_), _)) if self.pending_key.is_none() => {
                self.syntax("write a JSON object key before its value");
            }
            _ => return true,
        }
        false
    }

    fn canonical_number(&mut self, text: Result<String, &'static str>) {
        match text {
            Ok(number) => self.leaf(number),
            Err(message) if self.accepts_value() => self.failed = Some(WriteError::Range(message)),
            Err(_) => {}
        }
    }

    fn add(&mut self, tree: Tree) {
        if !self.accepts_value() {
            return;
        }
        match self.stack.last_mut() {
            Some((Tree::Array(items), _)) => items.push(tree),
            Some((Tree::Object(members), _)) => {
                members.insert(self.pending_key.take().expect("checked the key"), tree);
            }
            _ => self.root = Some(tree),
        }
    }

    fn begin(&mut self, object: bool) {
        if self.canonical {
            if !self.accepts_value() {
                return;
            }
            let key = self.pending_key.take();
            let tree = if object { Tree::Object(BTreeMap::new()) } else { Tree::Array(Vec::new()) };
            self.stack.push((tree, key));
            return;
        }
        self.before_value();
        self.out.push(if object { '{' } else { '[' });
        self.open.push(Open { object, members: false, keyed: false });
    }

    fn end(&mut self, object: bool) {
        if self.canonical {
            let Some((tree, key)) = self.stack.pop() else {
                return self.syntax("start a JSON object or array before closing it");
            };
            if matches!(tree, Tree::Object(_)) != object {
                return self.syntax("close the JSON container with its matching end");
            }
            if self.pending_key.is_some() {
                return self.syntax("write a value after the JSON object key");
            }
            self.pending_key = key;
            self.add(tree);
            return;
        }
        let Some(open) = self.open.pop() else {
            return self.syntax("start a JSON object or array before closing it");
        };
        if open.object != object {
            return self.syntax("close the JSON container with its matching end");
        }
        if open.keyed {
            return self.syntax("write a value after the JSON object key");
        }
        if open.members && self.pretty {
            self.out.push('\n');
            self.out.push_str(&"  ".repeat(self.open.len()));
        }
        self.out.push(if object { '}' } else { ']' });
    }

    fn key(&mut self, name: &str) {
        if self.canonical {
            let Some((Tree::Object(members), _)) = self.stack.last() else {
                return self.syntax("write a JSON key only inside an object");
            };
            if self.pending_key.is_some() {
                return self.syntax("write a value before the next JSON object key");
            }
            let key = Key(name.into());
            if members.contains_key(&key) {
                self.failed.get_or_insert_with(|| {
                    WriteError::Syntax(format!("duplicate JSON key `{name}`. Write each name only once"))
                });
            }
            self.pending_key = Some(key);
            return;
        }
        match self.open.last_mut() {
            Some(open) if open.object && !open.keyed => open.keyed = true,
            Some(open) if open.object => {
                return self.syntax("write a value before the next JSON object key");
            }
            _ => return self.syntax("write a JSON key only inside an object"),
        }
        self.before_member();
        quote(&mut self.out, name, self.html);
        self.out.push_str(if self.pretty { ": " } else { ":" });
    }

    /// Ends what is written so far, which goes to a stream when `streamed`.
    /// The document must be `whole`, as a canonical one always is; one that
    /// may go on stays here without a stream to take its start.
    fn finish(&mut self, whole: bool, streamed: bool) {
        let missing = match self.canonical {
            true => self.root.is_none() || !self.stack.is_empty(),
            false => whole && (self.document == Document::Unwritten || !self.open.is_empty()),
        };
        if missing {
            self.syntax("write one complete JSON value before finishing");
        }
        if !whole && !streamed {
            return;
        }
        if let Some(root) = self.root.take()
            && self.failed.is_none()
        {
            fn emit(tree: &Tree, out: &mut String) {
                match tree {
                    Tree::Leaf(text) => out.push_str(text),
                    Tree::Array(items) => {
                        out.push('[');
                        for (index, item) in items.iter().enumerate() {
                            if index > 0 {
                                out.push(',');
                            }
                            emit(item, out);
                        }
                        out.push(']');
                    }
                    Tree::Object(members) => {
                        out.push('{');
                        for (index, (key, value)) in members.iter().enumerate() {
                            if index > 0 {
                                out.push(',');
                            }
                            quote(out, &key.0, false);
                            out.push(':');
                            emit(value, out);
                        }
                        out.push('}');
                    }
                }
            }
            self.after_a_document();
            emit(&root, &mut self.out);
            self.document = Document::Begun;
        }
        if self.open.is_empty() && self.document == Document::Begun {
            // With nothing here, its end went out as it was written.
            let bare = self.out.as_bytes().last().is_none_or(u8::is_ascii_alphanumeric);
            self.document = match streamed {
                false => Document::Unwritten,
                true if bare => Document::DeliveredBare,
                true => Document::Delivered,
            };
        }
    }
}

/// The writer, after the previous operation, which may have grown the
/// output enough to pass it to a sink, once the lock is let go.
struct Guard<'a>(ManuallyDrop<std::sync::MutexGuard<'a, Writer>>, &'a WriterObject);

impl std::ops::Deref for Guard<'_> {
    type Target = Writer;
    fn deref(&self) -> &Writer {
        &self.0
    }
}

impl std::ops::DerefMut for Guard<'_> {
    fn deref_mut(&mut self) -> &mut Writer {
        &mut self.0
    }
}

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        let full = self.0.out.len() >= CHUNK && self.1.sink.is_some();
        unsafe { ManuallyDrop::drop(&mut self.0) };
        if full {
            self.1.deliver(false);
        }
    }
}

fn writer<'a>(object: *mut WriterObject) -> Guard<'a> {
    let object = unsafe { &*object };
    Guard(ManuallyDrop::new(object.locked()), object)
}

fn writer_object(pretty: u8, canonical: u8, html: u8, sink: Option<Sink>) -> *mut WriterObject {
    LIVE_OBJECTS.made();
    let writer = Writer {
        // Room for a small document, which then never grows.
        out: String::with_capacity(128),
        pretty: pretty != 0 && canonical == 0,
        canonical: canonical != 0,
        // Canonical output has one way to write each text.
        html: html != 0 && canonical == 0,
        open: Vec::new(),
        document: Document::Unwritten,
        stack: Vec::new(),
        root: None,
        pending_key: None,
        failed: None,
    };
    Box::into_raw(Box::new(WriterObject { rc: AtomicUsize::new(1), writer: Mutex::new(writer), sink }))
}

/// `jsonnative.writer(pretty, canonical, htmlSafe)`
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_json_writer(pretty: u8, canonical: u8, html: u8) -> *mut WriterObject {
    if let Some(mut spare) = spare(|spare| spare.writers.pop()) {
        let writer = spare.writer.get_mut().unwrap_or_else(|e| e.into_inner());
        writer.pretty = pretty != 0 && canonical == 0;
        writer.canonical = canonical != 0;
        writer.html = html != 0 && canonical == 0;
        *spare.rc.get_mut() = 1;
        LIVE_OBJECTS.made();
        return Box::into_raw(spare);
    }
    writer_object(pretty, canonical, html, None)
}

/// `jsonnative.streamWriter(stream, pretty, canonical, htmlSafe)`: passes
/// the output to the stream as it grows.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_json_stream_writer(
    stream: *mut StreamObject,
    pretty: u8,
    canonical: u8,
    html: u8,
) -> *mut WriterObject {
    writer_object(pretty, canonical, html, Some(Sink::new(stream)))
}

/// The first failure to write a stream writer's stream, or empty.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_json_writer_error(
    object: *mut WriterObject,
    region: *mut crate::regions::Region,
) -> *mut Str {
    let writer = writer(object);
    let message = match &writer.failed {
        None => "",
        Some(WriteError::Io(message) | WriteError::Syntax(message)) => message.as_str(),
        Some(WriteError::Range(message)) => message,
    };
    crate::strings::str_in(region, message.as_bytes())
}

/// The kind used by Writer.finish and Writer.flush in std.json.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_json_writer_error_kind(object: *mut WriterObject) -> i64 {
    match writer(object).failed {
        Some(WriteError::Range(_)) => 1,
        Some(WriteError::Syntax(_)) => 2,
        _ => 0,
    }
}

/// Writes a scalar: 0 null, 1 true, 2 false.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_json_write_word(object: *mut WriterObject, word: i64) {
    let text = ["null", "true", "false"][word as usize];
    writer(object).leaf_text(text);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_json_write_int(object: *mut WriterObject, value: i64) {
    let mut digits = [0u8; 20];
    let mut w = writer(object);
    if w.canonical {
        return w.canonical_number(canonical::integer(value));
    }
    w.leaf_text(decimal(value, &mut digits));
}

/// The decimal digits of an integer, written from the end of `buffer`.
fn decimal(value: i64, buffer: &mut [u8; 20]) -> &str {
    let mut magnitude = value.unsigned_abs();
    let mut at = buffer.len();
    loop {
        at -= 1;
        buffer[at] = b'0' + (magnitude % 10) as u8;
        magnitude /= 10;
        if magnitude == 0 {
            break;
        }
    }
    if value < 0 {
        at -= 1;
        buffer[at] = b'-';
    }
    // Digits and a sign, which are ASCII.
    unsafe { std::str::from_utf8_unchecked(&buffer[at..]) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_json_write_float(object: *mut WriterObject, value: f64) {
    let mut w = writer(object);
    // A float of the usual size is written from the stack, without a
    // string of its own for each.
    if w.canonical {
        return w.canonical_number(canonical::float(value));
    }
    if (1e-7..1e21).contains(&value.abs()) {
        let mut text = Short { bytes: [0; 32], length: 0 };
        if write!(text, "{value}").is_ok() {
            return w.leaf_text(text.as_str());
        }
    }
    w.leaf(float_text(value));
}

/// Up to 32 bytes of text on the stack, which `write!` fills.
struct Short {
    bytes: [u8; 32],
    length: usize,
}

impl Short {
    fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes[..self.length]).unwrap_or("0")
    }
}

impl std::fmt::Write for Short {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        let end = self.length + text.len();
        self.bytes.get_mut(self.length..end).ok_or(std::fmt::Error)?.copy_from_slice(text.as_bytes());
        self.length = end;
        Ok(())
    }
}

/// A number already validated as JSON text; canonical output rewrites it as
/// a double, as RFC 8785 requires.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_json_write_number(object: *mut WriterObject, text: *const Str) {
    let text = unsafe { str_text(&text) };
    let mut w = writer(object);
    if w.canonical { w.canonical_number(canonical::number(text)) } else { w.leaf_text(text) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_json_write_string(object: *mut WriterObject, text: *const Str) {
    let text = unsafe { str_text(&text) };
    let mut w = writer(object);
    if w.canonical {
        let mut quoted = String::new();
        quote(&mut quoted, text, false);
        return w.leaf(quoted);
    }
    // Quoted straight into the output.
    w.before_value();
    let html = w.html;
    quote(&mut w.out, text, html);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_json_write_key(object: *mut WriterObject, text: *const Str) {
    writer(object).key(unsafe { str_text(&text) });
}

/// Opens (`begin` 1) or closes an object (`object` 1) or an array.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_json_write_bracket(object: *mut WriterObject, begin: u8, is_object: u8) {
    let mut w = writer(object);
    if begin != 0 { w.begin(is_object != 0) } else { w.end(is_object != 0) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_json_finish(
    object: *mut WriterObject,
    whole: u8,
    region: *mut crate::regions::Region,
) -> *mut Str {
    let object = unsafe { &*object };
    let mut writer = object.locked();
    writer.finish(whole != 0, object.sink.is_some());
    if object.sink.is_some() {
        drop(writer);
        object.deliver(true);
        object.flush();
    } else if whole != 0 {
        let text = crate::strings::str_in(region, writer.out.as_bytes());
        // The writer keeps its room, empty, as a writer let go may serve again.
        writer.out.clear();
        return text;
    }
    crate::strings::str_in(region, b"")
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_json_writer_release(object: *mut WriterObject) {
    if object.is_null() {
        return;
    }
    unsafe {
        if (*object).rc.fetch_sub(1, Ordering::Release) != 1 {
            return;
        }
        std::sync::atomic::fence(Ordering::Acquire);
        LIVE_OBJECTS.gone_at(object as usize, std::mem::size_of::<WriterObject>());
        let mut object = Box::from_raw(object);
        let to_stream = object.sink.is_some();
        let writer = object.writer.get_mut().unwrap_or_else(|e| e.into_inner());
        // Kept with its buffers' room, as one made: nothing it wrote, and
        // no stream.
        if !to_stream && writer.out.capacity() <= KEPT_ROOM {
            writer.out.clear();
            writer.open.clear();
            writer.document = Document::Unwritten;
            writer.stack.clear();
            (writer.root, writer.pending_key, writer.failed) = (None, None, None);
            spare(|spare| {
                if spare.writers.len() < spare.writers.capacity() {
                    spare.writers.push(object);
                }
            });
        }
    }
}

/// A JSON text validated before: as it is, or as its canonical form.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_json_write_raw(object: *mut WriterObject, text: *const Str) {
    let mut w = writer(object);
    if !w.canonical {
        return w.leaf_text(unsafe { str_text(&text) });
    }
    // Replayed event by event, so that keys sort and numbers normalize.
    let mut r = Reader::new(Input::held(text as *mut Str), None, true, CEILING);
    loop {
        match r.next() {
            NULL => w.leaf("null".into()),
            TRUE => w.leaf("true".into()),
            FALSE => w.leaf("false".into()),
            NUMBER => w.canonical_number(canonical::number(&r.text)),
            STRING => {
                let mut quoted = String::new();
                quote(&mut quoted, &r.text, w.html);
                w.leaf(quoted)
            }
            BEGIN_ARRAY => w.begin(false),
            END_ARRAY => w.end(false),
            BEGIN_OBJECT => w.begin(true),
            END_OBJECT => w.end(true),
            KEY => w.key(&r.text),
            END => break,
            _ => {
                w.syntax("write one complete JSON value as raw JSON");
                break;
            }
        }
    }
}

/// `jsonnative.isInt(text)`: whether a JSON number is an `Int`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_json_is_int(text: *const Str) -> u8 {
    unsafe { str_text(&text) }.parse::<i64>().is_ok() as u8
}

/// `jsonnative.parseInt(text)`, of a number `isInt` accepts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_json_parse_int(text: *const Str) -> i64 {
    unsafe { str_text(&text) }.parse().unwrap_or(0)
}

/// `jsonnative.parseFloat(text)`: the nearest `Float`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_json_parse_float(text: *const Str) -> f64 {
    unsafe { str_text(&text) }.parse().unwrap_or(f64::NAN)
}
