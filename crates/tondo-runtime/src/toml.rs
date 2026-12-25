//! TOML for `std.toml`: a document parsed with `toml_edit` and read as the
//! events of `std.serialization`, each with the path, line and column it
//! comes from; and a writer that builds a document from those events,
//! choosing tables, arrays of tables and inline tables as TOML needs.

use crate::native::{self, NativeObject};
use crate::{Str, str_text};
use std::sync::Mutex;
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, Value};

/// The events, as `std.toml` reads them; `ERROR` when the input is not
/// TOML.
const END: i64 = 0;
const TRUE: i64 = 2;
const FALSE: i64 = 3;
const INT: i64 = 4;
const FLOAT: i64 = 5;
const TEXT: i64 = 6;
const DATETIME: i64 = 7;
const BEGIN_LIST: i64 = 8;
const END_LIST: i64 = 9;
const BEGIN_MAP: i64 = 10;
const END_MAP: i64 = 11;
const KEY: i64 = 12;
const ERROR: i64 = -1;
/// The failure is a float's number out of its range.
const RANGE: i64 = -2;

/// What such a failure says, and the parser's own words for it.
const OUT_OF_RANGE: &str = "expected a number that fits `Float`, found one out of its range";
const OVERFLOWED: &str = "floating-point number overflowed";

struct Event {
    code: i64,
    text: String,
    int: i64,
    float: f64,
    /// Its byte in the input.
    at: usize,
}

struct Reader {
    source: String,
    events: Vec<Event>,
    /// The event just read, counted from 1.
    read: usize,
    /// A failure and the byte where it happened, and its path.
    error: Option<(String, usize, String)>,
}

fn reader(object: *mut NativeObject) -> Option<&'static Mutex<Reader>> {
    native::get::<Mutex<Reader>>(object)
}

/// The events of a document of `text`, or the failure to parse it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_toml_parse(
    source: *const Str,
    deepest: i64,
    region: *mut crate::regions::Region,
) -> *mut NativeObject {
    let (source, deepest) = (unsafe { str_text(&source) }, deepest.max(0) as usize);
    let mut events = Vec::new();
    let deeper = || crate::limits::deeper("the document", deepest as u64, "toml", "TomlLimits", Some(CEILING as u64));
    let mut error = None;
    if deepest > CEILING {
        let ceiling = crate::limits::above_parser("TomlLimits", deepest as u64, CEILING as u64);
        error = Some((ceiling, usize::MAX, String::new()));
    } else {
        match toml_edit::Document::parse(source) {
            Ok(document) => {
                table(document.as_table(), 0, &mut events);
                if let Some(at) = past(&events, deepest) {
                    error = Some((deeper(), at, "$".to_string()));
                    events.clear();
                }
            }
            Err(failure) => {
                let at = failure.span().map_or(0, |span| span.start);
                // Past the parser's own bound, which is the ceiling, the
                // document nests deeper than the limits too: they speak.
                let message = match failure.message().trim_end() {
                    said if said.contains("max recursion depth") => deeper(),
                    OVERFLOWED => OUT_OF_RANGE.to_string(),
                    said => said.to_string(),
                };
                error = Some((message, at, "$".to_string()));
            }
        }
    }
    native::new_in(region, Mutex::new(Reader { source: source.to_owned(), events, read: 0, error }))
}

/// The deepest `TomlLimits.maxNestingDepth`: the parser's own bound, 80
/// lists and tables inside the document's own, past which it stops by
/// itself; far under what a task's stack holds, about 1500 at the 2735
/// bytes a level that a debug build took in the measure of 2026-11-22.
const CEILING: usize = 80;

/// Where the events first nest more than `deepest` lists and tables inside
/// the document's own table, if they do.
fn past(events: &[Event], deepest: usize) -> Option<usize> {
    let mut depth = 0usize;
    for event in events {
        match event.code {
            BEGIN_LIST | BEGIN_MAP => {
                depth += 1;
                // The document's own table is not one of them.
                if depth > deepest + 1 {
                    return Some(event.at);
                }
            }
            END_LIST | END_MAP => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    None
}

fn push(events: &mut Vec<Event>, code: i64, at: usize) -> &mut Event {
    events.push(Event { code, text: String::new(), int: 0, float: 0.0, at });
    events.last_mut().unwrap()
}

/// A table's events: its start, each key and value, its end.
fn table(table: &Table, at: usize, events: &mut Vec<Event>) {
    let at = table.span().map_or(at, |span| span.start);
    push(events, BEGIN_MAP, at);
    for (key, item) in table.iter() {
        let start = item.span().map_or(at, |span| span.start);
        push(events, KEY, start).text = key.to_string();
        self::item(item, start, events);
    }
    push(events, END_MAP, at);
}

fn item(item: &Item, at: usize, events: &mut Vec<Event>) {
    match item {
        Item::None => {}
        Item::Value(value) => self::value(value, at, events),
        Item::Table(inner) => table(inner, at, events),
        Item::ArrayOfTables(tables) => {
            push(events, BEGIN_LIST, at);
            for inner in tables.iter() {
                table(inner, at, events);
            }
            push(events, END_LIST, at);
        }
    }
}

fn value(value: &Value, at: usize, events: &mut Vec<Event>) {
    let at = value.span().map_or(at, |span| span.start);
    match value {
        Value::String(text) => push(events, TEXT, at).text = text.value().clone(),
        Value::Integer(int) => push(events, INT, at).int = *int.value(),
        Value::Float(float) => push(events, FLOAT, at).float = *float.value(),
        Value::Boolean(flag) => {
            push(events, if *flag.value() { TRUE } else { FALSE }, at);
        }
        Value::Datetime(datetime) => push(events, DATETIME, at).text = datetime.value().to_string(),
        Value::Array(items) => {
            push(events, BEGIN_LIST, at);
            for item in items.iter() {
                self::value(item, at, events);
            }
            push(events, END_LIST, at);
        }
        Value::InlineTable(inline) => {
            push(events, BEGIN_MAP, at);
            for (key, item) in inline.iter() {
                let start = item.span().map_or(at, |span| span.start);
                push(events, KEY, start).text = key.to_string();
                self::value(item, start, events);
            }
            push(events, END_MAP, at);
        }
    }
}

/// The next event's code, `END` after the document, or `ERROR` or `RANGE`.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_toml_next(object: *mut NativeObject) -> i64 {
    let Some(reader) = reader(object) else { return ERROR };
    let mut reader = reader.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((message, ..)) = &reader.error {
        return if message == OUT_OF_RANGE { RANGE } else { ERROR };
    }
    if reader.read == reader.events.len() {
        return END;
    }
    reader.read += 1;
    reader.events[reader.read - 1].code
}

fn current<T>(object: *mut NativeObject, part: impl Fn(&Event) -> T, empty: T) -> T {
    let Some(reader) = reader(object) else { return empty };
    let reader = reader.lock().unwrap_or_else(|e| e.into_inner());
    match reader.read.checked_sub(1).and_then(|index| reader.events.get(index)) {
        Some(event) => part(event),
        None => empty,
    }
}

/// The text of the event just read: a string, a key or a date-time.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_toml_text(object: *mut NativeObject, region: *mut crate::regions::Region) -> *mut Str {
    let Some(reader) = reader(object) else { return crate::strings::str_in(region, b"") };
    let reader = reader.lock().unwrap_or_else(|e| e.into_inner());
    let event = reader.read.checked_sub(1).and_then(|index| reader.events.get(index));
    crate::strings::str_in(region, event.map_or(&b""[..], |event| event.text.as_bytes()))
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_toml_int(object: *mut NativeObject) -> i64 {
    current(object, |event| event.int, 0)
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_toml_float(object: *mut NativeObject) -> f64 {
    current(object, |event| event.float, 0.0)
}

/// Skips the rest of a value that started with `code`; 0, or `ERROR`.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_toml_skip(object: *mut NativeObject, code: i64) -> i64 {
    if code != BEGIN_LIST && code != BEGIN_MAP {
        return 0;
    }
    let Some(reader) = reader(object) else { return ERROR };
    let mut reader = reader.lock().unwrap_or_else(|e| e.into_inner());
    let mut depth = 1;
    while depth > 0 && reader.read < reader.events.len() {
        match reader.events[reader.read].code {
            BEGIN_LIST | BEGIN_MAP => depth += 1,
            END_LIST | END_MAP => depth -= 1,
            _ => {}
        }
        reader.read += 1;
    }
    if depth == 0 { 0 } else { ERROR }
}

/// A failure at the event just read.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_toml_fail(object: *mut NativeObject, message: *const Str) {
    let Some(reader) = reader(object) else { return };
    fail(&mut reader.lock().unwrap_or_else(|e| e.into_inner()), unsafe { str_text(&message) }.to_owned());
}

/// A failure at the event just read, which `where` says.
fn fail(reader: &mut Reader, message: String) {
    let (at, path) = match reader.read.checked_sub(1) {
        Some(index) if index < reader.events.len() => {
            (reader.events[index].at, crate::msgpack::path_of(&reader.events, |e| e.code, |e| &e.text, index, false))
        }
        _ => (0, "$".to_string()),
    };
    reader.error = Some((message, at, path));
}

/// `field(names, reject)`: the next member of a table read up to its value,
/// as MessagePack's reader gives it, with its key compared in place.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_toml_field(
    object: *mut NativeObject,
    names: *mut crate::ArrayHeader,
    reject: u8,
) -> i64 {
    let Some(reader) = reader(object) else { return ERROR };
    let mut reader = reader.lock().unwrap_or_else(|e| e.into_inner());
    if reader.error.is_some() {
        return ERROR;
    }
    let names = unsafe { crate::array_items::<*const Str>(names) };
    let reader = &mut *reader;
    let (found, failed) =
        crate::msgpack::next_field(&reader.events, &mut reader.read, |e| e.code, |e| &e.text, names, reject != 0);
    if let Some(message) = failed {
        fail(reader, message);
    }
    found
}

/// Where the failure is: its message (0), path (1), line (2) or column (3).
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_toml_where(
    object: *mut NativeObject,
    part: i64,
    region: *mut crate::regions::Region,
) -> *mut Str {
    let Some(reader) = reader(object) else { return crate::strings::str_in(region, b"") };
    let reader = reader.lock().unwrap_or_else(|e| e.into_inner());
    let Some((message, at, path)) = &reader.error else { return crate::strings::str_in(region, b"") };
    let before = &reader.source[..(*at).min(reader.source.len())];
    // A refusal before anything was read has no place.
    let nowhere = *at == usize::MAX;
    let line = if nowhere { 0 } else { before.matches('\n').count() + 1 };
    let column = if nowhere { 0 } else { before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1 };
    let shown = match part {
        0 => message.clone(),
        1 => path.clone(),
        2 => line.to_string(),
        _ => column.to_string(),
    };
    crate::strings::str_in(region, shown.as_bytes())
}

// ---------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------

/// A value being built: a table and the key of its next member, or the
/// items of an array.
enum Frame {
    Table(Table, Option<String>),
    Array(Vec<Built>),
}

/// A finished value, before its place decides how TOML writes it.
enum Built {
    Value(Value),
    Table(Table),
    Tables(ArrayOfTables),
}

#[derive(Default)]
struct Writer {
    stack: Vec<Frame>,
    root: Option<Table>,
    /// The first value that could not be written, and where.
    error: Option<(String, String)>,
}

fn writer(object: *mut NativeObject) -> Option<std::sync::MutexGuard<'static, Writer>> {
    native::get::<Mutex<Writer>>(object).map(|w| w.lock().unwrap_or_else(|e| e.into_inner()))
}

impl Writer {
    fn fail(&mut self, message: String) {
        let place = self.place();
        self.error.get_or_insert((message, place));
    }

    /// Where the value being written goes, as `server.ports[2]`.
    fn place(&self) -> String {
        let mut path = String::from("$");
        for frame in &self.stack {
            match frame {
                Frame::Table(_, Some(key)) => path.push_str(&format!(".{key}")),
                Frame::Array(items) => path.push_str(&format!("[{}]", items.len())),
                Frame::Table(_, None) => {}
            }
        }
        path
    }

    /// Puts a finished value in the table or array being built.
    fn add(&mut self, built: Built) {
        match self.stack.last_mut() {
            None => match built {
                Built::Table(table) if self.root.is_none() => self.root = Some(table),
                Built::Table(_) => self.fail("a TOML document holds one table".into()),
                _ => self.fail("a TOML document is a table, so it cannot be another value".into()),
            },
            Some(Frame::Table(table, key)) => {
                let Some(key) = key.take() else {
                    return self.fail("a member of a table has no key".into());
                };
                let item = match built {
                    Built::Value(value) => Item::Value(value),
                    Built::Table(inner) => Item::Table(inner),
                    Built::Tables(tables) => Item::ArrayOfTables(tables),
                };
                table.insert(&key, item);
            }
            Some(Frame::Array(items)) => items.push(built),
        }
    }
}

/// A value inside an array: tables inline.
fn inline(built: Built) -> Value {
    match built {
        Built::Value(value) => value,
        Built::Table(table) => Value::InlineTable(table.into_inline_table()),
        Built::Tables(tables) => {
            Value::Array(tables.into_iter().map(|t| Value::InlineTable(t.into_inline_table())).collect())
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_toml_writer(region: *mut crate::regions::Region) -> *mut NativeObject {
    native::new_in(region, Mutex::new(Writer::default()))
}

fn scalar(object: *mut NativeObject, value: Value) {
    if let Some(mut writer) = writer(object) {
        writer.add(Built::Value(value));
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_toml_write_null(object: *mut NativeObject) {
    if let Some(mut writer) = writer(object) {
        writer.fail("TOML has no null to write this `none`".into());
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_toml_write_bool(object: *mut NativeObject, value: u8) {
    scalar(object, Value::from(value != 0));
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_toml_write_int(object: *mut NativeObject, value: i64) {
    scalar(object, Value::from(value));
}

/// A number its digits write: TOML's integers have 64 bits with a sign,
/// and one past them cannot be written.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_toml_write_number(object: *mut NativeObject, digits: *const Str) {
    let text = unsafe { str_text(&digits) };
    match (text.parse::<i64>(), crate::numbers::integer_digits(text)) {
        (Ok(value), _) => scalar(object, Value::from(value)),
        (Err(_), Some(_)) => {
            if let Some(mut writer) = writer(object) {
                writer.fail("an integer does not fit in TOML, whose integers have 64 bits with a sign".into());
            }
        }
        (Err(_), None) => scalar(object, Value::from(crate::text::parse_float(text).unwrap_or(0.0))),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_toml_write_float(object: *mut NativeObject, value: f64) {
    scalar(object, Value::from(value));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_toml_write_text(object: *mut NativeObject, value: *const Str) {
    scalar(object, Value::from(unsafe { str_text(&value) }));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_toml_write_datetime(object: *mut NativeObject, value: *const Str) {
    let written = unsafe { str_text(&value) };
    match written.parse::<toml_edit::Datetime>() {
        Ok(datetime) => scalar(object, Value::from(datetime)),
        Err(_) => {
            if let Some(mut writer) = writer(object) {
                writer.fail("a text given as a date or a time is not one of TOML's".into());
            }
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_toml_write_key(object: *mut NativeObject, key: *const Str) {
    if let Some(mut writer) = writer(object)
        && let Some(Frame::Table(_, pending)) = writer.stack.last_mut()
    {
        *pending = Some(unsafe { str_text(&key) }.to_owned());
    }
}

/// Opens a table (`map`) or an array.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_toml_write_open(object: *mut NativeObject, map: u8) {
    let Some(mut writer) = writer(object) else { return };
    if writer.stack.is_empty() && map == 0 {
        writer.fail("a TOML document is a table, so it cannot be an array".into());
    }
    let frame = if map != 0 { Frame::Table(Table::new(), None) } else { Frame::Array(Vec::new()) };
    writer.stack.push(frame);
}

/// Closes the table or array opened last: an array of tables only becomes
/// `[[name]]` sections when all its items are tables.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_toml_write_close(object: *mut NativeObject) {
    let Some(mut writer) = writer(object) else { return };
    let built = match writer.stack.pop() {
        Some(Frame::Table(table, _)) => Built::Table(table),
        Some(Frame::Array(items)) => {
            let tables = !items.is_empty() && items.iter().all(|item| matches!(item, Built::Table(_)));
            if tables {
                let mut array = ArrayOfTables::new();
                for item in items {
                    if let Built::Table(table) = item {
                        array.push(table);
                    }
                }
                Built::Tables(array)
            } else {
                Built::Value(Value::Array(items.into_iter().map(inline).collect()))
            }
        }
        None => return,
    };
    writer.add(built);
}

/// The document written, or empty after a failure.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_toml_finish(object: *mut NativeObject, region: *mut crate::regions::Region) -> *mut Str {
    let Some(mut writer) = writer(object) else { return crate::strings::str_in(region, b"") };
    if writer.error.is_some() {
        return crate::strings::str_in(region, b"");
    }
    let mut document = DocumentMut::new();
    *document.as_table_mut() = writer.root.take().unwrap_or_default();
    crate::strings::str_in(region, document.to_string().as_bytes())
}

/// Why the first value could not be written (0) and where (1), or empty.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_toml_failure(
    object: *mut NativeObject,
    part: i64,
    region: *mut crate::regions::Region,
) -> *mut Str {
    let failure = writer(object).and_then(|w| w.error.clone()).unwrap_or_default();
    crate::strings::str_in(region, if part == 0 { failure.0 } else { failure.1 }.as_bytes())
}
