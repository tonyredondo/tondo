//! YAML for `std.yaml`: a safe subset of YAML 1.2 read with `saphyr` into
//! the events of `std.serialization`, each with the path, line and column
//! it comes from; and a writer that builds documents from those events.
//!
//! Plain scalars resolve with the core schema: `null`, `~` and nothing are
//! null, `true` and `false` booleans, and numbers integers or floats; any
//! other scalar, and every quoted one, is text, dates included. A value
//! with a tag of its own, as `!reference`, keeps it, and a scalar with one
//! is text; keys are text and unique, and an alias repeats its anchor's
//! value, up to a limit that stops documents that expand without end.

use crate::native::{self, NativeObject};
use crate::{Str, str_bytes};
use saphyr::{Mapping, Scalar, Yaml, YamlEmitter};
use saphyr_parser::{Event as Parsed, Parser, ScalarStyle};
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Mutex;

/// The events, as `std.yaml` reads them; `END` after a document.
const END: i64 = 0;
const NULL: i64 = 1;
const TRUE: i64 = 2;
const FALSE: i64 = 3;
const INT: i64 = 4;
const FLOAT: i64 = 5;
const TEXT: i64 = 6;
const NUMBER: i64 = 7;
const BEGIN_LIST: i64 = 8;
const END_LIST: i64 = 9;
const BEGIN_MAP: i64 = 10;
const END_MAP: i64 = 11;
const KEY: i64 = 12;
const ERROR: i64 = -1;

/// The most values a document may hold once its aliases are expanded.
const LIMIT: usize = 1_000_000;
/// The deepest `YamlLimits.maxNestingDepth` a task's stack holds, its
/// aliases expanded: half of its 8 MiB at the 3418 bytes a level that a
/// debug build took in the measure of 2026-11-22, more than a release
/// build's 2136, rounded down. A value's decoder recurses once a level, and
/// a line of `- - - …` used all of a task's stack. The parser's own bound
/// on flow style, `[[…]]`, is lower: a document nested past it in that
/// style fails with the parser's words, whatever the limits say.
const CEILING: usize = 1200;

/// How far the limits may raise it, in the words the sentences give.
const UP_TO: &str = "1200, and 255 in flow style";

/// Why a document nested past the parser's bound on flow style is refused.
const FLOW: &str = "the document nests deeper than 255 levels in flow style, `[[…]]`, the most the parser reads \
    whatever `YamlLimits.maxNestingDepth` says: write the deepest of it in block style, `- - …`";

#[derive(Clone)]
struct Event {
    code: i64,
    text: String,
    int: i64,
    float: f64,
    line: usize,
    column: usize,
    /// On the first event of a value, the tag of its own it has, as
    /// `!reference`.
    tag: String,
}

struct Reader {
    documents: Vec<Vec<Event>>,
    document: usize,
    /// The event just read in the document, counted from 1.
    read: usize,
    /// A failure: its message, path, line and column.
    error: Option<(String, String, usize, usize)>,
}

fn text(s: *const Str) -> String {
    String::from_utf8_lossy(unsafe { str_bytes(&s) }).into_owned()
}

fn reader(object: *mut NativeObject) -> Option<std::sync::MutexGuard<'static, Reader>> {
    native::get::<Mutex<Reader>>(object).map(|r| r.lock().unwrap_or_else(|e| e.into_inner()))
}

/// A collection being read, for the paths of its values.
enum Frame {
    List(usize),
    /// A map, whether its next node is a key, where its keys so far are
    /// among the events, whether it has a merge key `<<`, which has none,
    /// and which key the value being read is of; where the value of a merge
    /// key starts while it is read, and the entries merged into the map, by
    /// key.
    Map {
        key: bool,
        keys: Vec<usize>,
        merges: bool,
        current: usize,
        merge: Option<usize>,
        merged: Vec<(String, Vec<Event>)>,
    },
}

/// Turns the parser's events into those of `std.serialization`.
struct Builder {
    documents: Vec<Vec<Event>>,
    events: Vec<Event>,
    frames: Vec<Frame>,
    /// How deep lists and maps may nest: `YamlLimits.maxNestingDepth`.
    deepest: usize,
    /// The events of each anchored node, and the anchored collections still
    /// open: their anchor, first event and depth.
    anchors: HashMap<usize, Vec<Event>>,
    open: Vec<(usize, usize, usize)>,
}

type Failure = (String, String, usize, usize);

/// The key of a map's value being read when it is a merge key `<<`.
const MERGING: usize = usize::MAX - 1;

impl Builder {
    fn path(&self) -> String {
        let mut path = String::new();
        for frame in &self.frames {
            match frame {
                Frame::List(index) => path.push_str(&format!("[{index}]")),
                Frame::Map { keys, current, .. } => {
                    path.push('.');
                    path.push_str(match *current {
                        MERGING => "<<",
                        at => keys.get(at).map_or("", |&event| self.events[event].text.as_str()),
                    });
                }
            }
        }
        path
    }

    fn failure(&self, message: impl Into<String>, line: usize, column: usize) -> Failure {
        (message.into(), format!("${}", self.path()), line, column)
    }

    fn nests_too_deep(&self, line: usize, column: usize) -> Failure {
        let sentence = crate::limits::deeper_up_to("the document", self.deepest as u64, "yaml", "YamlLimits", UP_TO);
        self.failure(sentence, line, column)
    }

    /// Whether the next node of the innermost map is a key.
    fn at_key(&self) -> bool {
        matches!(self.frames.last(), Some(Frame::Map { key: true, .. }))
    }

    /// After a value: the map waits for a key, the list counts it. The
    /// value of a merge key becomes the entries the map merges.
    fn done(&mut self, line: usize, column: usize) -> Result<(), Failure> {
        let start = match self.frames.last_mut() {
            Some(Frame::List(index)) => {
                *index += 1;
                None
            }
            Some(Frame::Map { key, merge, .. }) => {
                *key = true;
                merge.take()
            }
            None => None,
        };
        let Some(start) = start else { return Ok(()) };
        let value = self.events.split_off(start);
        let Some(entries) = merged(&value) else {
            return Err(self.failure("a merge key `<<` takes a map, or a list of maps", line, column));
        };
        if let Some(Frame::Map { merged, .. }) = self.frames.last_mut() {
            for (key, events) in entries {
                if !merged.iter().any(|(k, _)| *k == key) {
                    merged.push((key, events));
                }
            }
        }
        Ok(())
    }

    fn push(&mut self, code: i64, line: usize, column: usize) -> Result<&mut Event, Failure> {
        if self.events.len() >= LIMIT {
            return Err(self.failure(format!("the document holds more than {LIMIT} values"), line, column));
        }
        self.events.push(Event { code, text: String::new(), int: 0, float: 0.0, line, column, tag: String::new() });
        Ok(self.events.last_mut().unwrap())
    }

    /// A key of the innermost map; a plain `<<` merges the maps its value
    /// gives, whose keys the map's own take over.
    fn key(&mut self, key: String, plain: bool, line: usize, column: usize) -> Result<(), Failure> {
        let start = self.events.len();
        let Some(Frame::Map { keys, merges, .. }) = self.frames.last() else {
            return Ok(());
        };
        if keys.iter().any(|&event| self.events[event].text == key) || (*merges && key == "<<") {
            return Err(self.failure("a key appears twice in this map", line, column));
        }
        let Some(Frame::Map { key: expecting, keys, merges, current, merge, .. }) = self.frames.last_mut() else {
            return Ok(());
        };
        *expecting = false;
        if plain && key == "<<" {
            (*merges, *current, *merge) = (true, MERGING, Some(start));
            return Ok(());
        }
        keys.push(start);
        *current = keys.len() - 1;
        self.push(KEY, line, column)?.text = key;
        Ok(())
    }

    fn event(&mut self, parsed: Parsed, line: usize, column: usize) -> Result<(), Failure> {
        match parsed {
            Parsed::DocumentStart(_) => {
                self.events.clear();
                self.anchors.clear();
            }
            Parsed::DocumentEnd => {
                let events = std::mem::take(&mut self.events);
                self.documents.push(events);
            }
            Parsed::Scalar(value, style, anchor, tag) => {
                if self.at_key() {
                    if tag.as_ref().is_some_and(|t| !t.is_yaml_core_schema() || t.suffix != "str") {
                        return Err(self.failure("a key is text", line, column));
                    }
                    return self.key(value.into_owned(), style == ScalarStyle::Plain, line, column);
                }
                let first = self.events.len();
                self.scalar(value, style, tag.as_deref(), line, column)?;
                if anchor > 0 {
                    self.anchors.insert(anchor, self.events[first..].to_vec());
                }
                self.done(line, column)?;
            }
            Parsed::Alias(anchor) => {
                if self.at_key() {
                    return Err(self.failure("a key is text, not an alias", line, column));
                }
                let Some(recorded) = self.anchors.get(&anchor).cloned() else {
                    return Err(self.failure(
                        "an alias refers to an anchor that is not complete before it",
                        line,
                        column,
                    ));
                };
                if self.events.len() + recorded.len() > LIMIT {
                    return Err(self.failure(
                        format!("its aliases expand the document beyond {LIMIT} values"),
                        line,
                        column,
                    ));
                }
                if self.frames.len() + nesting(&recorded) > self.deepest {
                    return Err(self.nests_too_deep(line, column));
                }
                self.events.extend(recorded);
                self.done(line, column)?;
            }
            Parsed::SequenceStart(anchor, tag) => self.open(false, anchor, tag, line, column)?,
            Parsed::MappingStart(anchor, tag) => self.open(true, anchor, tag, line, column)?,
            Parsed::SequenceEnd | Parsed::MappingEnd => {
                let closed = self.frames.pop();
                let map = matches!(closed, Some(Frame::Map { .. }));
                // The merged entries whose keys the map does not have.
                if let Some(Frame::Map { keys, merged, .. }) = closed {
                    let own = |key: &String| keys.iter().any(|&event| self.events[event].text == *key);
                    let taken: Vec<(String, Vec<Event>)> = merged.into_iter().filter(|(key, _)| !own(key)).collect();
                    for (key, value) in taken {
                        if self.events.len() + value.len() >= LIMIT {
                            return Err(self.failure(
                                format!("the document holds more than {LIMIT} values"),
                                line,
                                column,
                            ));
                        }
                        let mut named = value[0].clone();
                        (named.code, named.text) = (KEY, key.clone());
                        named.tag.clear();
                        self.events.push(named);
                        self.events.extend(value);
                    }
                }
                self.push(if map { END_MAP } else { END_LIST }, line, column)?;
                if let Some(&(anchor, first, depth)) = self.open.last()
                    && depth == self.frames.len()
                {
                    self.anchors.insert(anchor, self.events[first..].to_vec());
                    self.open.pop();
                }
                self.done(line, column)?;
            }
            _ => {}
        }
        Ok(())
    }

    /// A list or a map starts.
    fn open(
        &mut self,
        map: bool,
        anchor: usize,
        tag: Option<Cow<'_, saphyr_parser::Tag>>,
        line: usize,
        column: usize,
    ) -> Result<(), Failure> {
        if self.at_key() {
            return Err(self.failure("a key is text, not a list or a map", line, column));
        }
        if self.frames.len() >= self.deepest {
            return Err(self.nests_too_deep(line, column));
        }
        if let Some(tag) = &tag
            && tag.is_yaml_core_schema()
            && !matches!(tag.suffix.as_str(), "seq" | "map")
        {
            return Err(self.failure(format!("the tag `!!{}` is not a core tag", tag.suffix), line, column));
        }
        let first = self.events.len();
        self.push(if map { BEGIN_MAP } else { BEGIN_LIST }, line, column)?.tag = own(tag.as_deref());
        if anchor > 0 {
            self.open.push((anchor, first, self.frames.len()));
        }
        self.frames.push(if map {
            Frame::Map {
                key: true,
                keys: Vec::new(),
                merges: false,
                current: usize::MAX,
                merge: None,
                merged: Vec::new(),
            }
        } else {
            Frame::List(0)
        });
        Ok(())
    }

    /// A scalar value, resolved by its tag or, plain, by the core schema.
    fn scalar(
        &mut self,
        value: Cow<'_, str>,
        style: ScalarStyle,
        tag: Option<&saphyr_parser::Tag>,
        line: usize,
        column: usize,
    ) -> Result<(), Failure> {
        let kind = match tag {
            // The tag decides what the text means, not the schema.
            Some(tag) if !tag.is_yaml_core_schema() => {
                self.push(TEXT, line, column)?.text = value.into_owned();
                self.events.last_mut().unwrap().tag = own(Some(tag));
                return Ok(());
            }
            Some(tag) => tag.suffix.as_str(),
            None if style != ScalarStyle::Plain => "str",
            None => "",
        };
        let null = matches!(&*value, "null" | "Null" | "NULL" | "~" | "");
        let truth = match &*value {
            "true" | "True" | "TRUE" => Some(true),
            "false" | "False" | "FALSE" => Some(false),
            _ => None,
        };
        match kind {
            "str" => self.push(TEXT, line, column)?.text = value.into_owned(),
            "null" | "" if null => {
                self.push(NULL, line, column)?;
            }
            "bool" | "" if truth.is_some() => {
                self.push(if truth == Some(true) { TRUE } else { FALSE }, line, column)?;
            }
            "int" | "float" | "" if is_number(&value) => {
                if let Some(int) = integer(&value) {
                    self.push(INT, line, column)?.int = int;
                } else if is_integer(&value) {
                    // Too large for an `Int`: kept as written.
                    self.push(NUMBER, line, column)?.text = digits_of(&value);
                } else {
                    match value.parse().unwrap_or(0.0) {
                        // Too large for a `Float`: kept as written too, for
                        // the type it is read as to refuse.
                        float if f64::is_infinite(float) => {
                            self.push(NUMBER, line, column)?.text = digits_of(&value);
                        }
                        float => self.push(FLOAT, line, column)?.float = float,
                    }
                }
            }
            "float" | ""
                if matches!(
                    value.trim_start_matches(['+', '-']),
                    ".inf" | ".Inf" | ".INF" | ".nan" | ".NaN" | ".NAN"
                ) =>
            {
                return Err(self.failure("a number is not finite", line, column));
            }
            "" => self.push(TEXT, line, column)?.text = value.into_owned(),
            _ => return Err(self.failure(format!("a value tagged `!!{kind}` is not one"), line, column)),
        }
        Ok(())
    }
}

/// How deep the lists and maps of a value's events nest.
fn nesting(events: &[Event]) -> usize {
    let (mut depth, mut deepest) = (0usize, 0);
    for event in events {
        match event.code {
            BEGIN_MAP | BEGIN_LIST => {
                depth += 1;
                deepest = deepest.max(depth);
            }
            END_MAP | END_LIST => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    deepest
}

/// The entries a merge key's value gives: those of its map, or of each map
/// of its list, the first map's taking over. `None` for another value.
fn merged(value: &[Event]) -> Option<Vec<(String, Vec<Event>)>> {
    let maps: Vec<&[Event]> = match value.first()?.code {
        BEGIN_MAP => vec![value],
        BEGIN_LIST => {
            let mut maps = Vec::new();
            let mut depth = 0;
            let mut start = 0;
            for (index, event) in value.iter().enumerate().skip(1) {
                match event.code {
                    BEGIN_MAP | BEGIN_LIST => {
                        if depth == 0 {
                            start = index;
                        }
                        depth += 1;
                    }
                    END_MAP | END_LIST if depth > 0 => {
                        depth -= 1;
                        if depth == 0 {
                            maps.push(&value[start..=index]);
                        }
                    }
                    END_LIST => {}
                    _ if depth == 0 => return None,
                    _ => {}
                }
            }
            maps
        }
        _ => return None,
    };
    let mut entries: Vec<(String, Vec<Event>)> = Vec::new();
    for one in maps {
        if one.first()?.code != BEGIN_MAP {
            return None;
        }
        let mut index = 1;
        while index < one.len() - 1 {
            let key = &one[index];
            let start = index + 1;
            let mut end = start;
            let mut depth = 0;
            loop {
                match one[end].code {
                    BEGIN_MAP | BEGIN_LIST => depth += 1,
                    END_MAP | END_LIST => depth -= 1,
                    _ => {}
                }
                end += 1;
                if depth == 0 {
                    break;
                }
            }
            if !entries.iter().any(|(k, _)| *k == key.text) {
                entries.push((key.text.clone(), one[start..end].to_vec()));
            }
            index = end;
        }
    }
    Some(entries)
}

/// A tag of a value's own as it is written, `!reference`, or `!<...>` for a
/// whole URI; empty for none, a core tag and `!`, which only says text.
fn own(tag: Option<&saphyr_parser::Tag>) -> String {
    match tag {
        Some(tag) if tag.is_yaml_core_schema() => String::new(),
        Some(tag) if tag.handle.is_empty() && tag.suffix == "!" => String::new(),
        Some(tag) if tag.handle == "!" => format!("!{}", tag.suffix),
        Some(tag) => format!("!<{}{}>", tag.handle, tag.suffix),
        None => String::new(),
    }
}

fn is_integer(text: &str) -> bool {
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

/// An integer of the core schema: decimal, `0o` octal or `0x` hexadecimal.
fn integer(text: &str) -> Option<i64> {
    if let Some(octal) = text.strip_prefix("0o") {
        return i64::from_str_radix(octal, 8).ok();
    }
    if let Some(hex) = text.strip_prefix("0x") {
        return i64::from_str_radix(hex, 16).ok();
    }
    if is_integer(text) { text.parse().ok() } else { None }
}

/// A number of the core schema.
fn is_number(text: &str) -> bool {
    if integer(text).is_some() || is_integer(text) {
        return true;
    }
    let body = text.strip_prefix(['+', '-']).unwrap_or(text);
    let (mantissa, exponent) = match body.find(['e', 'E']) {
        Some(at) => (&body[..at], Some(&body[at + 1..])),
        None => (body, None),
    };
    let exponent_ok = exponent.is_none_or(is_integer);
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    exponent_ok && digits(whole) && digits(fraction) && !(whole.is_empty() && fraction.is_empty())
}

/// A decimal number of the core schema as JSON writes it, which a
/// `json.Number` holds: `+.5e400` is `0.5e400`, and `007.` is `7`.
fn digits_of(number: &str) -> String {
    let (sign, body) = match number.strip_prefix('-') {
        Some(body) => ("-", body),
        None => ("", number.strip_prefix('+').unwrap_or(number)),
    };
    let (mantissa, exponent) = body.split_at(body.find(['e', 'E']).unwrap_or(body.len()));
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let whole = match whole.trim_start_matches('0') {
        "" => "0",
        whole => whole,
    };
    let point = if fraction.is_empty() { "" } else { "." };
    format!("{sign}{whole}{point}{fraction}{exponent}")
}

/// The documents of `text` as events, or the first failure.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_yaml_parse(
    source: *const Str,
    deepest: i64,
    region: *mut crate::regions::Region,
) -> *mut NativeObject {
    let deepest = deepest.max(0) as usize;
    let (documents, error) = match deepest > CEILING {
        true => {
            let mut ceiling = crate::limits::above_ceiling("YamlLimits", deepest as u64, CEILING as u64);
            ceiling.push_str(", and 255 in flow style");
            (Vec::new(), Some((ceiling, String::new(), 0, 0)))
        }
        false => documents(&text(source), deepest),
    };
    let reader = Reader { documents, document: 0, read: 0, error };
    native::new_in(region, Mutex::new(reader))
}

/// The events of each document of `source`, as far as it reads, and the
/// failure that stopped it.
fn documents(source: &str, deepest: usize) -> (Vec<Vec<Event>>, Option<Failure>) {
    let mut builder = Builder {
        documents: Vec::new(),
        events: Vec::new(),
        frames: Vec::new(),
        deepest,
        anchors: HashMap::new(),
        open: Vec::new(),
    };
    let mut error = None;
    for result in Parser::new_from_str(source) {
        let outcome = match result {
            Ok((parsed, span)) => builder.event(parsed, span.start.line(), span.start.col() + 1),
            Err(failure) => {
                let at = failure.marker();
                // The parser's own bound on flow style, which no limits raise.
                let message = match failure.info() {
                    "recursion limit exceeded" => FLOW.to_string(),
                    info => info.to_string(),
                };
                Err((message, format!("${}", builder.path()), at.line(), at.col() + 1))
            }
        };
        if let Err(failure) = outcome {
            error = Some(failure);
            break;
        }
    }
    (builder.documents, error)
}

/// How many documents the text holds.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_yaml_documents(object: *mut NativeObject) -> i64 {
    reader(object).map_or(0, |r| r.documents.len() as i64)
}

/// Moves to the next document; false after the last.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_yaml_next_document(object: *mut NativeObject) -> u8 {
    let Some(mut reader) = reader(object) else { return 0 };
    if reader.document + 1 >= reader.documents.len() {
        return 0;
    }
    reader.document += 1;
    reader.read = 0;
    1
}

/// The next event's code, `END` after the document, or `ERROR`.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_yaml_next(object: *mut NativeObject) -> i64 {
    let Some(mut reader) = reader(object) else { return ERROR };
    if reader.error.is_some() {
        return ERROR;
    }
    let document = reader.document;
    let Some(count) = reader.documents.get(document).map(Vec::len) else { return END };
    if reader.read == count {
        return END;
    }
    reader.read += 1;
    reader.documents[document][reader.read - 1].code
}

fn current<T>(object: *mut NativeObject, part: impl Fn(&Event) -> T, empty: T) -> T {
    let Some(reader) = reader(object) else { return empty };
    let event = reader.documents.get(reader.document).and_then(|d| reader.read.checked_sub(1).and_then(|i| d.get(i)));
    event.map_or(empty, part)
}

/// The text of the event just read: a string, a key or a number as written.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_yaml_text(object: *mut NativeObject, region: *mut crate::regions::Region) -> *mut Str {
    let made = current(object, |event| crate::strings::str_in(region, event.text.as_bytes()), std::ptr::null_mut());
    if made.is_null() { crate::strings::str_in(region, b"") } else { made }
}

/// The tag of its own the value just read has, or empty.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_yaml_tag(object: *mut NativeObject, region: *mut crate::regions::Region) -> *mut Str {
    let made = current(object, |event| crate::strings::str_in(region, event.tag.as_bytes()), std::ptr::null_mut());
    if made.is_null() { crate::strings::str_in(region, b"") } else { made }
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_yaml_int(object: *mut NativeObject) -> i64 {
    current(object, |event| event.int, 0)
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_yaml_float(object: *mut NativeObject) -> f64 {
    current(object, |event| event.float, 0.0)
}

/// Skips the rest of a value that started with `code`; 0, or `ERROR`.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_yaml_skip(object: *mut NativeObject, code: i64) -> i64 {
    if code != BEGIN_LIST && code != BEGIN_MAP {
        return 0;
    }
    let Some(mut reader) = reader(object) else { return ERROR };
    let document = reader.document;
    let count = reader.documents.get(document).map_or(0, Vec::len);
    let mut depth = 1;
    while depth > 0 && reader.read < count {
        match reader.documents[document][reader.read].code {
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
pub unsafe extern "C" fn tondo_rt_yaml_fail(object: *mut NativeObject, message: *const Str) {
    let message = text(message);
    let Some(mut reader) = reader(object) else { return };
    fail(&mut reader, message);
}

/// A failure at the event just read, which `where` says: its path, found
/// from the events before it, as only a failure asks.
fn fail(reader: &mut Reader, message: String) {
    let at = reader.documents.get(reader.document).zip(reader.read.checked_sub(1)).and_then(|(events, index)| {
        let event = events.get(index)?;
        Some((crate::msgpack::path_of(events, |e| e.code, |e| &e.text, index, false), event.line, event.column))
    });
    let (path, line, column) = at.unwrap_or(("$".into(), 0, 0));
    reader.error = Some((message, path, line, column));
}

/// `field(names, reject)`: the next member of a map read up to its value,
/// as MessagePack's reader gives it, with its key compared in place.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_yaml_field(
    object: *mut NativeObject,
    names: *mut crate::ArrayHeader,
    reject: u8,
) -> i64 {
    let Some(mut reader) = reader(object) else { return ERROR };
    if reader.error.is_some() {
        return ERROR;
    }
    let names = unsafe { crate::array_items::<*const Str>(names) };
    let reader = &mut *reader;
    let events = reader.documents.get(reader.document).map_or(&[][..], Vec::as_slice);
    let (found, failed) =
        crate::msgpack::next_field(events, &mut reader.read, |e| e.code, |e| &e.text, names, reject != 0);
    if let Some(message) = failed {
        fail(reader, message);
    }
    found
}

/// Where the failure is: its message (0), path (1), line (2) or column (3).
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_yaml_where(
    object: *mut NativeObject,
    part: i64,
    region: *mut crate::regions::Region,
) -> *mut Str {
    let Some(reader) = reader(object) else { return crate::strings::str_in(region, b"") };
    let Some((message, path, line, column)) = &reader.error else { return crate::strings::str_in(region, b"") };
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

/// A collection being built: a map and the key of its next member, or the
/// items of a list.
enum Building {
    Map(Mapping<'static>, Option<String>),
    List(Vec<Yaml<'static>>),
}

/// The collections being built, each with its tag, the tag of the next
/// value, and the tags written on collections, after which the emitter
/// leaves a space at the end of the line.
#[derive(Default)]
struct Writer {
    stack: Vec<(Building, Option<String>)>,
    tag: Option<String>,
    collections: Vec<String>,
    documents: Vec<Yaml<'static>>,
    /// A text that a literal block would not give back was written, so
    /// every text goes in quotes.
    quoted: bool,
}

/// Whether the literal block the emitter writes a text of several lines in
/// loses some of it: a carriage return, the breaks at its end past the
/// first, or a text of nothing but breaks.
fn literal_loses(text: &str) -> bool {
    text.contains('\n') && (text.contains('\r') || text.ends_with("\n\n") || text.trim_matches('\n').is_empty())
}

fn writer(object: *mut NativeObject) -> Option<std::sync::MutexGuard<'static, Writer>> {
    native::get::<Mutex<Writer>>(object).map(|w| w.lock().unwrap_or_else(|e| e.into_inner()))
}

impl Writer {
    fn add(&mut self, value: Yaml<'static>) {
        let value = tagged(self.tag.take(), value);
        match self.stack.last_mut().map(|(building, _)| building) {
            None => self.documents.push(value),
            Some(Building::Map(map, key)) => {
                let key = key.take().unwrap_or_default();
                map.insert(Yaml::Value(Scalar::String(Cow::Owned(key))), value);
            }
            Some(Building::List(items)) => items.push(value),
        }
    }
}

/// The value with its tag: `!name`, or `!<uri>`.
fn tagged(tag: Option<String>, value: Yaml<'static>) -> Yaml<'static> {
    let Some(tag) = tag else { return value };
    let (handle, suffix) = match tag.strip_prefix('!') {
        Some(rest) if !rest.starts_with('<') => ("!".to_string(), rest.to_string()),
        Some(rest) => (String::new(), rest.to_string()),
        None => ("!".to_string(), tag),
    };
    Yaml::Tagged(Cow::Owned(saphyr_parser::Tag { handle, suffix }), Box::new(value))
}

fn scalar(object: *mut NativeObject, value: Scalar<'static>) {
    if let Some(mut writer) = writer(object) {
        writer.add(Yaml::Value(value));
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_yaml_writer(region: *mut crate::regions::Region) -> *mut NativeObject {
    native::new_in(region, Mutex::new(Writer::default()))
}

/// `null`, which reads better than the emitter's `~`.
fn null() -> Yaml<'static> {
    Yaml::Representation(Cow::Borrowed("null"), ScalarStyle::Plain, None)
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_yaml_write_null(object: *mut NativeObject) {
    if let Some(mut writer) = writer(object) {
        writer.add(null());
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_yaml_write_bool(object: *mut NativeObject, value: u8) {
    scalar(object, Scalar::Boolean(value != 0));
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_yaml_write_int(object: *mut NativeObject, value: i64) {
    scalar(object, Scalar::Integer(value));
}

/// A number its digits write: an integer past `Int` as its digits, plain,
/// which YAML reads as the integer they are.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_yaml_write_number(object: *mut NativeObject, digits: *const Str) {
    let text = String::from_utf8_lossy(unsafe { crate::str_bytes(&digits) }).into_owned();
    match (text.parse::<i64>(), crate::numbers::integer_digits(&text)) {
        (Ok(value), _) => scalar(object, Scalar::Integer(value)),
        (Err(_), Some(_)) => {
            if let Some(mut writer) = writer(object) {
                writer.add(Yaml::Representation(text.into(), ScalarStyle::Plain, None));
            }
        }
        (Err(_), None) => tondo_rt_yaml_write_float(object, crate::text::parse_float(&text).unwrap_or(0.0)),
    }
}

/// A float; `null` when it is not finite, which the safe subset does not
/// read.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_yaml_write_float(object: *mut NativeObject, value: f64) {
    if value.is_finite() {
        scalar(object, Scalar::FloatingPoint(value.into()));
    } else if let Some(mut writer) = writer(object) {
        writer.add(null());
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_yaml_write_text(object: *mut NativeObject, value: *const Str) {
    let value = text(value);
    if literal_loses(&value)
        && let Some(mut writer) = writer(object)
    {
        writer.quoted = true;
    }
    scalar(object, Scalar::String(Cow::Owned(value)));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_yaml_write_key(object: *mut NativeObject, key: *const Str) {
    if let Some(mut writer) = writer(object)
        && let Some((Building::Map(_, pending), _)) = writer.stack.last_mut()
    {
        *pending = Some(text(key));
    }
}

/// The tag of the next value.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_yaml_write_tag(object: *mut NativeObject, tag: *const Str) {
    if let Some(mut writer) = writer(object) {
        writer.tag = Some(text(tag));
    }
}

/// Opens a map (`map`) or a list.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_yaml_write_open(object: *mut NativeObject, map: u8) {
    if let Some(mut writer) = writer(object) {
        let building = if map != 0 { Building::Map(Mapping::new(), None) } else { Building::List(Vec::new()) };
        let tag = writer.tag.take();
        writer.stack.push((building, tag));
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_yaml_write_close(object: *mut NativeObject) {
    let Some(mut writer) = writer(object) else { return };
    let (value, tag) = match writer.stack.pop() {
        Some((Building::Map(map, _), tag)) => (Yaml::Mapping(map), tag),
        Some((Building::List(items), tag)) => (Yaml::Sequence(items), tag),
        None => return,
    };
    if let Some(tag) = &tag {
        writer.collections.push(tag.clone());
    }
    writer.add(tagged(tag, value));
}

/// The documents written, each after `---` when there are several.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_yaml_finish(object: *mut NativeObject, region: *mut crate::regions::Region) -> *mut Str {
    let Some(writer) = writer(object) else { return crate::strings::str_in(region, b"") };
    let several = writer.documents.len() > 1;
    let mut out = String::new();
    for document in &writer.documents {
        let mut text = String::new();
        let mut emitter = YamlEmitter::new(&mut text);
        emitter.multiline_strings(!writer.quoted);
        if emitter.dump(document).is_err() {
            continue;
        }
        // A tag before a collection's first line ends its line with a space.
        if !writer.collections.is_empty() {
            text = text
                .split('\n')
                .map(|line| match line.strip_suffix(' ') {
                    Some(kept) if writer.collections.iter().any(|tag| kept.ends_with(tag.as_str())) => kept,
                    _ => line,
                })
                .collect::<Vec<_>>()
                .join("\n");
        }
        // The emitter starts every document with `---`, which one alone
        // does not need.
        match text.strip_prefix("---") {
            Some(rest) if !several => out.push_str(rest.trim_start_matches([' ', '\n'])),
            _ => out.push_str(&text),
        }
        out.push('\n');
    }
    crate::strings::str_in(region, out.as_bytes())
}

// ---------------------------------------------------------------------------
// The outline of a document, for `yaml.Document`
// ---------------------------------------------------------------------------

/// A node of a document, as `yaml.Document` finds and changes it in its
/// text, with offsets in characters.
struct Outlined {
    /// As `jobs.build.steps[0]`; empty for the root.
    path: String,
    /// 0 a scalar or an alias, 1 a map, 2 a list; 3 and 4 a map and a list
    /// written in flow style, `{...}` and `[...]`.
    kind: i64,
    start: usize,
    end: usize,
    line: usize,
    column: usize,
    /// Right after the `:` of its key; none for a list's item and the root.
    after_key: Option<usize>,
    /// The column its key, or its item's `-`, starts at.
    indent: usize,
    /// How it is written: plain, `'...'`, `"..."`, `|`, `>`, a block map or
    /// list, a flow one, or an alias, from 0.
    style: i64,
    /// Its tag and its anchor as written, or empty.
    tag: String,
    anchor: String,
}

/// The nodes of the first document of a text, or why it is not one.
struct Outline {
    nodes: Vec<Outlined>,
    error: String,
}

/// A collection being outlined: its node, and its key or its count.
enum Opened {
    Map { node: usize, key: Option<(String, usize, usize)> },
    List { node: usize, count: usize },
}

/// Where the tag and the anchor before a node at `start` start, as in
/// `- !point &a [1, 2]`: its item's `-` is before them, and a value set in
/// place of a tagged node replaces its tag.
fn properties_start(source: &str, mut start: usize) -> usize {
    loop {
        let before = source[..start].trim_end();
        let word = before.rfind(char::is_whitespace).map_or(0, |at| at + 1);
        if !before[word..].starts_with(['!', '&']) {
            return start;
        }
        start = word;
    }
}

/// The tag and the anchor's name in what is written before a node.
fn properties(written: &str) -> (String, String) {
    let (mut tag, mut anchor) = (String::new(), String::new());
    for word in written.split_whitespace() {
        match word.strip_prefix('&') {
            Some(name) => anchor = name.to_string(),
            None if word.starts_with('!') => tag = word.to_string(),
            None => {}
        }
    }
    (tag, anchor)
}

fn outline(source: &str) -> Result<Vec<Outlined>, String> {
    let bytes = source.as_bytes();
    let mut nodes: Vec<Outlined> = Vec::new();
    let mut open: Vec<Opened> = Vec::new();
    // The path, `after_key` and indent of the node that comes next.
    let place = |open: &Vec<Opened>, nodes: &Vec<Outlined>, start: usize| -> (String, Option<usize>, usize) {
        match open.last() {
            Some(Opened::Map { node, key: Some((key, after, indent)) }) => {
                let parent = &nodes[*node].path;
                let path = crate::codec::path_key(parent, key);
                (path, Some(*after), *indent)
            }
            Some(Opened::List { node, count }) => {
                // The `-` before a block item, or the item for a flow one.
                let mut dash = start;
                while dash > 0 && bytes[dash - 1] == b' ' {
                    dash -= 1;
                }
                let dash = if dash > 0 && bytes[dash - 1] == b'-' { dash - 1 } else { start };
                let line_start = source[..dash].rfind('\n').map_or(0, |i| i + 1);
                (format!("{}[{count}]", nodes[*node].path), None, dash - line_start)
            }
            _ => (String::new(), None, 0),
        }
    };
    let mut documents = 0;
    for result in Parser::new_from_str(source) {
        let (event, span) =
            result.map_err(|failure| format!("{} at line {}", failure.info(), failure.marker().line()))?;
        let (start, end) = (span.start.index(), span.end.index());
        match event {
            Parsed::DocumentStart(_) => {
                documents += 1;
                if documents > 1 {
                    break;
                }
            }
            Parsed::Scalar(text, ..) if matches!(open.last(), Some(Opened::Map { key: None, .. })) => {
                // A key: where its `:` ends, and its column.
                let mut colon = end;
                while colon < bytes.len() && matches!(bytes[colon], b' ' | b'\t') {
                    colon += 1;
                }
                let after = if colon < bytes.len() && bytes[colon] == b':' { colon + 1 } else { end };
                let line_start = source[..start].rfind('\n').map_or(0, |i| i + 1);
                if let Some(Opened::Map { key, .. }) = open.last_mut() {
                    *key = Some((text.into_owned(), after, start - line_start));
                }
            }
            Parsed::Scalar(..) | Parsed::Alias(_) => {
                // A block scalar starts at its `|` or `>` and ends with its
                // last line, not the line breaks after it.
                let block = matches!(event, Parsed::Scalar(_, ScalarStyle::Literal | ScalarStyle::Folded, ..));
                let tagged = matches!(event, Parsed::Scalar(_, _, _, Some(_)));
                let (start, end) = if block {
                    let indicator = source[..start].rfind(['|', '>']).unwrap_or(start);
                    let last = source[indicator..end].trim_end_matches(['\n', '\r', ' ', '\t']).len();
                    (indicator, indicator + last)
                } else {
                    (start, end)
                };
                let style = match event {
                    Parsed::Scalar(_, ScalarStyle::Plain, ..) => 0,
                    Parsed::Scalar(_, ScalarStyle::SingleQuoted, ..) => 1,
                    Parsed::Scalar(_, ScalarStyle::DoubleQuoted, ..) => 2,
                    Parsed::Scalar(_, ScalarStyle::Literal, ..) => 3,
                    Parsed::Scalar(_, ScalarStyle::Folded, ..) => 4,
                    _ => 7,
                };
                let first = properties_start(source, start);
                let (path, after_key, indent) = place(&open, &nodes, first);
                let (line, column) = (span.start.line(), span.start.col() + 1);
                let (tag, anchor) = properties(&source[first..start]);
                let start = if tagged { first } else { start };
                let outlined =
                    Outlined { path, kind: 0, start, end, line, column, after_key, indent, style, tag, anchor };
                nodes.push(outlined);
                finished(&mut open, &mut nodes, end);
            }
            Parsed::MappingStart(..) | Parsed::SequenceStart(..) => {
                let map = matches!(event, Parsed::MappingStart(..));
                let flow = bytes.get(start).is_some_and(|b| matches!(b, b'{' | b'['));
                let kind = match (map, flow) {
                    (true, false) => 1,
                    (false, false) => 2,
                    (true, true) => 3,
                    (false, true) => 4,
                };
                let first = properties_start(source, start);
                let (path, after_key, indent) = place(&open, &nodes, first);
                let (line, column) = (span.start.line(), span.start.col() + 1);
                let tagged = matches!(event, Parsed::MappingStart(_, Some(_)) | Parsed::SequenceStart(_, Some(_)));
                let (tag, anchor) = properties(&source[first..start]);
                let start = if tagged { first } else { start };
                let style = if flow { 6 } else { 5 };
                nodes.push(Outlined {
                    path,
                    kind,
                    start,
                    end: start,
                    line,
                    column,
                    after_key,
                    indent,
                    style,
                    tag,
                    anchor,
                });
                let node = nodes.len() - 1;
                open.push(if map { Opened::Map { node, key: None } } else { Opened::List { node, count: 0 } });
            }
            Parsed::MappingEnd | Parsed::SequenceEnd => {
                let Some(Opened::Map { node, .. } | Opened::List { node, .. }) = open.pop() else { continue };
                // A flow collection ends with its bracket, before what the
                // parser reads past it; a block one with its last value.
                if nodes[node].kind >= 3 {
                    let bracket = if nodes[node].kind == 3 { '}' } else { ']' };
                    let closed = source[start..].find(bracket).map_or(end, |at| start + at + 1);
                    nodes[node].end = nodes[node].end.max(closed);
                }
                let last = nodes[node].end;
                finished(&mut open, &mut nodes, last);
            }
            _ => {}
        }
    }
    // Offsets in characters, as `String.slice` counts them.
    let mut wanted: Vec<usize> = nodes.iter().flat_map(|n| [n.start, n.end, n.after_key.unwrap_or(0)]).collect();
    wanted.sort_unstable();
    wanted.dedup();
    let mut counted = HashMap::new();
    let (mut characters, mut next) = (0, 0);
    for (byte, _) in source.char_indices().chain(std::iter::once((source.len(), ' '))) {
        while next < wanted.len() && wanted[next] <= byte {
            counted.insert(wanted[next], characters);
            next += 1;
        }
        characters += 1;
    }
    for node in &mut nodes {
        node.start = counted[&node.start];
        node.end = counted[&node.end];
        node.after_key = node.after_key.map(|after| counted[&after]);
    }
    Ok(nodes)
}

/// After a value: its collection's end reaches it, and the collection
/// waits for its next key or counts the item.
fn finished(open: &mut [Opened], nodes: &mut [Outlined], end: usize) {
    for opened in open.iter() {
        let (Opened::Map { node, .. } | Opened::List { node, .. }) = opened;
        nodes[*node].end = nodes[*node].end.max(end);
    }
    match open.last_mut() {
        Some(Opened::Map { key, .. }) => *key = None,
        Some(Opened::List { count, .. }) => *count += 1,
        None => {}
    }
}

/// The outline of the first document of `source`, or its failure.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_yaml_outline(
    source: *const Str,
    region: *mut crate::regions::Region,
) -> *mut NativeObject {
    let source = text(source);
    let outlined = match outline(&source) {
        Ok(nodes) => Outline { nodes, error: String::new() },
        Err(error) => Outline { nodes: Vec::new(), error },
    };
    native::new_in(region, outlined)
}

/// Each node's path, in order.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_yaml_outline_paths(
    object: *mut NativeObject,
    region: *mut crate::regions::Region,
) -> *mut crate::ArrayHeader {
    let paths: Vec<String> =
        native::get::<Outline>(object).map_or(Vec::new(), |o| o.nodes.iter().map(|n| n.path.clone()).collect());
    crate::arrays::string_array_in(region, &paths)
}

/// Eight numbers a node: its kind, start, end, line, column, the end of its
/// key's `:` or -1, its indent and its style.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_yaml_outline_numbers(
    object: *mut NativeObject,
    region: *mut crate::regions::Region,
) -> *mut crate::ArrayHeader {
    let numbers: Vec<i64> = native::get::<Outline>(object).map_or(Vec::new(), |o| {
        o.nodes
            .iter()
            .flat_map(|n| {
                let after = n.after_key.map_or(-1, |a| a as i64);
                [n.kind, n.start as i64, n.end as i64, n.line as i64, n.column as i64, after, n.indent as i64, n.style]
            })
            .collect()
    });
    crate::arrays::int_array_in(region, &numbers)
}

/// Two texts a node: its tag and its anchor, or empty.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_yaml_outline_properties(
    object: *mut NativeObject,
    region: *mut crate::regions::Region,
) -> *mut crate::ArrayHeader {
    let texts: Vec<String> = native::get::<Outline>(object)
        .map_or(Vec::new(), |o| o.nodes.iter().flat_map(|n| [n.tag.clone(), n.anchor.clone()]).collect());
    crate::arrays::string_array_in(region, &texts)
}

/// Why the text is not a document, or empty.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_yaml_outline_error(
    object: *mut NativeObject,
    region: *mut crate::regions::Region,
) -> *mut Str {
    let error = native::get::<Outline>(object).map_or(String::new(), |o| o.error.clone());
    crate::strings::str_in(region, error.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The path of each event is where the events before it place it,
    /// anchors, aliases and merges included: as the builder wrote it into
    /// each event, before it found it only for a failure, which these were.
    #[test]
    fn each_path_is_where_the_events_place_it() {
        let expected: [(&str, &[&str]); 3] = [
            (
                "base: &b {x: 1, y: [2, 3]}\ncopy: *b\nlist: [*b]\n",
                &[
                    "$",
                    "$.base",
                    "$.base",
                    "$.base.x",
                    "$.base.x",
                    "$.base.y",
                    "$.base.y",
                    "$.base.y[0]",
                    "$.base.y[1]",
                    "$.base.y",
                    "$.base",
                    "$.copy",
                    "$.copy",
                    "$.copy.x",
                    "$.copy.x",
                    "$.copy.y",
                    "$.copy.y",
                    "$.copy.y[0]",
                    "$.copy.y[1]",
                    "$.copy.y",
                    "$.copy",
                    "$.list",
                    "$.list",
                    "$.list[0]",
                    "$.list[0].x",
                    "$.list[0].x",
                    "$.list[0].y",
                    "$.list[0].y",
                    "$.list[0].y[0]",
                    "$.list[0].y[1]",
                    "$.list[0].y",
                    "$.list[0]",
                    "$.list",
                    "$",
                ],
            ),
            (
                "one: &o {a: 1}\ntwo: &t {b: 2, c: [1]}\nboth:\n  <<: [*o, *t]\n  d: 5\n",
                &[
                    "$",
                    "$.one",
                    "$.one",
                    "$.one.a",
                    "$.one.a",
                    "$.one",
                    "$.two",
                    "$.two",
                    "$.two.b",
                    "$.two.b",
                    "$.two.c",
                    "$.two.c",
                    "$.two.c[0]",
                    "$.two.c",
                    "$.two",
                    "$.both",
                    "$.both",
                    "$.both.d",
                    "$.both.d",
                    "$.both.a",
                    "$.both.a",
                    "$.both.b",
                    "$.both.b",
                    "$.both.c",
                    "$.both.c",
                    "$.both.c[0]",
                    "$.both.c",
                    "$.both",
                    "$",
                ],
            ),
            (
                "- [1, {a: [x]}]\n- {b: 2}\n",
                &[
                    "$",
                    "$[0]",
                    "$[0][0]",
                    "$[0][1]",
                    "$[0][1].a",
                    "$[0][1].a",
                    "$[0][1].a[0]",
                    "$[0][1].a",
                    "$[0][1]",
                    "$[0]",
                    "$[1]",
                    "$[1].b",
                    "$[1].b",
                    "$[1]",
                    "$",
                ],
            ),
        ];
        for (source, paths) in expected {
            let (documents, _) = documents(source, 128);
            let events = &documents[0];
            let found: Vec<String> =
                (0..events.len()).map(|i| crate::msgpack::path_of(events, |e| e.code, |e| &e.text, i, false)).collect();
            assert_eq!(found, paths, "{source:?}");
        }
    }
}
