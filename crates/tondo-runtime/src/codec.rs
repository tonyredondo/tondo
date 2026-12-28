//! What `std.encoding`, `std.hash` and `std.random` do in the runtime
//! (standard library 14.20 to 14.22): Base64, hexadecimal and URL text,
//! SHA digests and HMAC, the system's entropy and the mixing function of
//! seeded generators.

use super::native::{self, NativeObject};
use super::{ArrayHeader, Str, str_bytes};
use crate::array_items;
use crate::regions::Region;
use crate::strings::{str_in, str_text};
use hmac::{HmacReset, KeyInit};
use sha2::digest::DynDigest;
use std::sync::Mutex;

fn text(s: &*const Str) -> &[u8] {
    unsafe { str_bytes(s) }
}

const STANDARD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Base64 of RFC 4648: the standard alphabet with `=` padding, or the URL
/// one without it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_base64_encode(data: *mut ArrayHeader, url: u8, region: *mut Region) -> *mut Str {
    str_in(region, &base64_encode(unsafe { array_items::<u8>(data) }, url != 0))
}

/// Base64 of RFC 4648, as `tondo_rt_base64_encode` writes it: three bytes
/// to four characters at a time, then the last one or two.
pub(crate) fn base64_encode(data: &[u8], url: bool) -> Vec<u8> {
    let (alphabet, pad) = if url { (URL, false) } else { (STANDARD, true) };
    let mut out = Vec::with_capacity(data.len().div_ceil(3) * 4);
    let (whole, rest) = data.as_chunks::<3>();
    for &[a, b, c] in whole {
        let n = u32::from(a) << 16 | u32::from(b) << 8 | u32::from(c);
        let at = |shift: u32| alphabet[(n >> shift & 63) as usize];
        out.extend_from_slice(&[at(18), at(12), at(6), at(0)]);
    }
    if !rest.is_empty() {
        let n = rest.iter().enumerate().fold(0u32, |n, (i, &b)| n | (u32::from(b) << (16 - 8 * i)));
        for i in 0..=rest.len() {
            out.push(alphabet[(n >> (18 - 6 * i) & 63) as usize]);
        }
        if pad {
            out.extend(std::iter::repeat_n(b'=', 3 - rest.len()));
        }
    }
    out
}

/// Each byte's value in an alphabet of Base64, or `INVALID`.
const fn values(alphabet: &[u8; 64]) -> [u8; 256] {
    let mut table = [INVALID; 256];
    let mut at = 0;
    while at < 64 {
        table[alphabet[at] as usize] = at as u8;
        at += 1;
    }
    table
}

const INVALID: u8 = 255;
const STANDARD_VALUES: [u8; 256] = values(STANDARD);
const URL_VALUES: [u8; 256] = values(URL);

/// The bytes of Base64 text, with or without its padding, or the offset
/// where it is wrong: its length when it ends in the middle of a byte.
pub(crate) fn base64_decode(input: &[u8], url: bool) -> Result<Vec<u8>, usize> {
    let values = if url { &URL_VALUES } else { &STANDARD_VALUES };
    let end = input.iter().rposition(|&c| c != b'=').map_or(0, |i| i + 1);
    if input.len() - end > 2 || (input.len() > end && !input.len().is_multiple_of(4)) {
        return Err(end);
    }
    let mut out = Vec::with_capacity(end / 4 * 3 + 2);
    let (mut n, mut count) = (0u32, 0);
    for (offset, &c) in input[..end].iter().enumerate() {
        let value = values[c as usize];
        if value == INVALID {
            return Err(offset);
        }
        n = n << 6 | u32::from(value);
        count += 1;
        if count == 4 {
            out.extend_from_slice(&n.to_be_bytes()[1..]);
            (n, count) = (0, 0);
        }
    }
    match count {
        0 => {}
        2 => out.push((n >> 4) as u8),
        3 => out.extend_from_slice(&((n >> 2) as u16).to_be_bytes()),
        _ => return Err(input.len()),
    }
    Ok(out)
}

/// Where Base64 text is wrong, or `-1`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_base64_check(input: *const Str, url: u8) -> i64 {
    base64_decode(text(&input), url != 0).err().map_or(-1, |offset| offset as i64)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_base64_decode(
    input: *const Str,
    url: u8,
    region: *mut crate::regions::Region,
) -> *mut ArrayHeader {
    crate::arrays::byte_array_in(region, &base64_decode(text(&input), url != 0).unwrap_or_default())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_hex_encode(data: *mut ArrayHeader, region: *mut Region) -> *mut Str {
    let out: String = unsafe { array_items::<u8>(data) }.iter().map(|b| format!("{b:02x}")).collect();
    str_in(region, out.as_bytes())
}

fn hex_decode(input: &[u8]) -> Result<Vec<u8>, usize> {
    let digit = |offset: usize| (input[offset] as char).to_digit(16).ok_or(offset);
    let mut out = Vec::with_capacity(input.len() / 2);
    for offset in (0..input.len()).step_by(2) {
        let high = digit(offset)?;
        if offset + 1 == input.len() {
            return Err(input.len());
        }
        out.push((high << 4 | digit(offset + 1)?) as u8);
    }
    Ok(out)
}

/// Where hexadecimal text is wrong, or `-1`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_hex_check(input: *const Str) -> i64 {
    hex_decode(text(&input)).err().map_or(-1, |offset| offset as i64)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_hex_decode(
    input: *const Str,
    region: *mut crate::regions::Region,
) -> *mut ArrayHeader {
    crate::arrays::byte_array_in(region, &hex_decode(text(&input)).unwrap_or_default())
}

/// Percent-encodes the UTF-8 of a text, except the unreserved characters of
/// `encoding.htmlEscape`: `&`, `<`, `>`, `"` and `'` as references, which
/// HTML's content and quoted attributes take.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_html_escape(input: *const Str, region: *mut Region) -> *mut Str {
    let mut out = Vec::new();
    for &b in text(&input) {
        match b {
            b'&' => out.extend_from_slice(b"&amp;"),
            b'<' => out.extend_from_slice(b"&lt;"),
            b'>' => out.extend_from_slice(b"&gt;"),
            b'"' => out.extend_from_slice(b"&#34;"),
            b'\'' => out.extend_from_slice(b"&#39;"),
            b => out.push(b),
        }
    }
    str_in(region, &out)
}

/// `encoding.htmlUnescape`: HTML5's named and numeric references read; what
/// is not one stays as it is.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_html_unescape(input: *const Str, region: *mut Region) -> *mut Str {
    let input = String::from_utf8_lossy(text(&input));
    str_in(region, html_escape::decode_html_entities(&input).as_bytes())
}

/// RFC 3986: letters, digits, `-`, `.`, `_` and `~`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_url_encode(input: *const Str, region: *mut Region) -> *mut Str {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let bytes = text(&input);
    let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~');
    let Some(first) = bytes.iter().position(|&b| !plain(b)) else {
        return str_in(region, bytes);
    };
    let mut out = Vec::with_capacity(bytes.len() + 8);
    out.extend_from_slice(&bytes[..first]);
    for &b in &bytes[first..] {
        if plain(b) {
            out.push(b);
        } else {
            out.extend_from_slice(&[b'%', HEX[(b >> 4) as usize], HEX[(b & 0x0f) as usize]]);
        }
    }
    str_in(region, &out)
}

fn url_decode(input: &[u8]) -> Result<Vec<u8>, usize> {
    let mut out = Vec::with_capacity(input.len());
    let mut offset = 0;
    while offset < input.len() {
        if input[offset] == b'%' {
            let pair = input.get(offset + 1..offset + 3).ok_or(input.len())?;
            let value = std::str::from_utf8(pair).ok().and_then(|p| u8::from_str_radix(p, 16).ok()).ok_or(offset)?;
            out.push(value);
            offset += 3;
        } else {
            out.push(input[offset]);
            offset += 1;
        }
    }
    Ok(out)
}

/// Where percent-encoded text is wrong, `-2` when what it encodes is not
/// UTF-8, or `-1`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_url_check(input: *const Str) -> i64 {
    // Without a `%`, it is its own bytes, which a text has as UTF-8.
    if !text(&input).contains(&b'%') {
        return -1;
    }
    match url_decode(text(&input)) {
        Ok(decoded) if simdutf8::basic::from_utf8(&decoded).is_ok() => -1,
        Ok(_) => -2,
        Err(offset) => offset as i64,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_url_decode(input: *const Str, region: *mut Region) -> *mut Str {
    // Without a `%`, its bytes again, with no vector between.
    if !text(&input).contains(&b'%') {
        return str_in(region, text(&input));
    }
    str_in(region, &url_decode(text(&input)).unwrap_or_default())
}

/// A hasher of `kind`: MD5, SHA-1, SHA-256, SHA-384 or SHA-512 as it is 5,
/// 1, 256, 384 or 512; with a `key`, its HMAC.
fn hasher(kind: i64, key: Option<&[u8]>) -> Box<dyn DynDigest + Send> {
    fn mac<M: DynDigest + KeyInit + Send + 'static>(key: &[u8]) -> Box<dyn DynDigest + Send> {
        Box::new(<M as KeyInit>::new_from_slice(key).expect("HMAC takes a key of any length"))
    }
    match (kind, key) {
        (5, None) => Box::new(md5::Md5::default()),
        (1, None) => Box::new(sha1::Sha1::default()),
        (256, None) => Box::new(sha2::Sha256::default()),
        (384, None) => Box::new(sha2::Sha384::default()),
        (512, None) => Box::new(sha2::Sha512::default()),
        (5, Some(key)) => mac::<HmacReset<md5::Md5>>(key),
        (1, Some(key)) => mac::<HmacReset<sha1::Sha1>>(key),
        (256, Some(key)) => mac::<HmacReset<sha2::Sha256>>(key),
        (384, Some(key)) => mac::<HmacReset<sha2::Sha384>>(key),
        (_, None) => Box::new(sha2::Sha512::default()),
        (_, Some(key)) => mac::<HmacReset<sha2::Sha512>>(key),
    }
}

/// The digest of `data` (`hasher`), or with `keyed` its HMAC with `key`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_hash_digest(
    kind: i64,
    key: *mut ArrayHeader,
    data: *mut ArrayHeader,
    keyed: u8,
    region: *mut crate::regions::Region,
) -> *mut ArrayHeader {
    let key = unsafe { array_items::<u8>(key) };
    let mut hasher = hasher(kind, (keyed != 0).then_some(key));
    hasher.update(unsafe { array_items::<u8>(data) });
    crate::arrays::byte_array_in(region, &hasher.finalize_reset())
}

/// A hasher that takes its data in parts (`hasher`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_hasher(
    kind: i64,
    key: *mut ArrayHeader,
    keyed: u8,
    region: *mut crate::regions::Region,
) -> *mut NativeObject {
    let key = unsafe { array_items::<u8>(key) };
    native::new_in(region, Mutex::new(hasher(kind, (keyed != 0).then_some(key))))
}

/// Gives a hasher the next part of its data.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_hasher_update(object: *mut NativeObject, data: *mut ArrayHeader) {
    if let Some(hasher) = native::get::<Mutex<Box<dyn DynDigest + Send>>>(object) {
        hasher.lock().unwrap_or_else(|e| e.into_inner()).update(unsafe { array_items::<u8>(data) });
    }
}

/// The digest of the data a hasher has had so far; it can take more.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_hasher_finish(
    object: *mut NativeObject,
    region: *mut crate::regions::Region,
) -> *mut ArrayHeader {
    let Some(hasher) = native::get::<Mutex<Box<dyn DynDigest + Send>>>(object) else {
        return crate::arrays::byte_array_in(region, &[]);
    };
    let digest = hasher.lock().unwrap_or_else(|e| e.into_inner()).box_clone().finalize_reset();
    crate::arrays::byte_array_in(region, &digest)
}

/// `count` bytes from the system's source of entropy.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_entropy(count: i64, region: *mut crate::regions::Region) -> *mut ArrayHeader {
    crate::arrays::byte_array_in(region, &entropy(count.max(0) as usize))
}

/// `count` bytes from the system's source of entropy.
pub(crate) fn entropy(count: usize) -> Vec<u8> {
    use std::io::Read;
    let mut out = vec![0u8; count];
    let read = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut out));
    if read.is_err() {
        super::runtime_fault("the system has no source of entropy at /dev/urandom");
    }
    out
}

/// A counter that its copies share, from 0: where a union's members read
/// a value's events again (standard library 14.6).
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_counter() -> *mut NativeObject {
    native::new(std::sync::atomic::AtomicI64::new(0))
}

/// The counter's value, which it then passes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_counter_next(object: *mut NativeObject) -> i64 {
    native::get::<std::sync::atomic::AtomicI64>(object)
        .map_or(0, |counter| counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
}

/// Milliseconds since the Unix epoch, for UUIDv7.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_unix_millis() -> i64 {
    super::time::tondo_rt_time_unix().div_euclid(1_000_000)
}

/// The `counter`-th value of the SplitMix64 sequence that starts at `seed`.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_random_mix(seed: i64, counter: i64) -> i64 {
    let mut z = (seed as u64).wrapping_add((counter as u64).wrapping_add(1).wrapping_mul(0x9E37_79B9_7F4A_7C15));
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    (z ^ (z >> 31)) as i64
}

/// `count` bytes from the values of the sequence from the `counter`-th on,
/// eight from each, in little-endian order.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_random_bytes(
    seed: i64,
    counter: i64,
    count: i64,
    region: *mut crate::regions::Region,
) -> *mut ArrayHeader {
    let count = count.max(0) as usize;
    let out: Vec<u8> = (0..count.div_ceil(8) as i64)
        .flat_map(|i| tondo_rt_random_mix(seed, counter + i).to_le_bytes())
        .take(count)
        .collect();
    crate::arrays::byte_array_in(region, &out)
}

/// Gives each character of the fields of one CSV record (RFC 4180) that may span
/// lines, and `None` where a field ends; or where it is wrong: `Err(None)` while a
/// quoted field has not ended, or the scalar index of a character out of place.
fn csv_record(record: &str, separator: char, mut give: impl FnMut(Option<char>)) -> Result<(), Option<usize>> {
    // Inside quotes; after a closing quote; at the start of a field.
    let (mut quoted, mut closed, mut start) = (false, false, true);
    let mut chars = record.chars().enumerate().peekable();
    while let Some((index, c)) = chars.next() {
        if quoted {
            if c != '"' {
                give(Some(c));
            } else if chars.next_if(|&(_, next)| next == '"').is_some() {
                give(Some('"'));
            } else {
                (quoted, closed) = (false, true);
            }
        } else if c == separator {
            give(None);
            (closed, start) = (false, true);
        } else if c == '"' && start {
            (quoted, start) = (true, false);
        } else if closed || c == '"' {
            return Err(Some(index));
        } else {
            give(Some(c));
            start = false;
        }
    }
    if quoted {
        return Err(None);
    }
    give(None);
    Ok(())
}

/// `-1` for a whole record, `-2` while a quoted field has not ended, or the
/// scalar index of a character out of place.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_csv_check(record: *const Str, separator: u32) -> i64 {
    let separator = char::from_u32(separator).unwrap_or(',');
    match csv_record(unsafe { str_text(&record) }, separator, |_| {}) {
        Ok(()) => -1,
        Err(None) => -2,
        Err(Some(index)) => index as i64,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_csv_fields(
    record: *const Str,
    separator: u32,
    region: *mut crate::regions::Region,
) -> *mut ArrayHeader {
    let separator = char::from_u32(separator).unwrap_or(',');
    let (mut fields, mut field) = (Vec::new(), String::new());
    // A record that `tondo_rt_csv_check` found whole.
    let _ = csv_record(unsafe { str_text(&record) }, separator, |c| match c {
        Some(c) => field.push(c),
        None => fields.push(std::mem::take(&mut field)),
    });
    crate::arrays::string_array_in(region, &fields)
}

// ---------------------------------------------------------------------------
// Paths of keys and indices, for `find` in `std.json`, `std.toml` and
// `std.yaml`
// ---------------------------------------------------------------------------

/// A step of a path.
pub(crate) enum Step {
    Key(String),
    Index(usize),
}

/// The steps of a path as `jobs[".setup"].script[0]`: keys after `.`, or
/// in `["..."]` with `\` before a `"` or a `\` they hold, and indices in
/// `[...]`; none for `""`, and `None` for text that is not a path.
pub(crate) fn path_steps(path: &str) -> Option<Vec<Step>> {
    let mut steps = Vec::new();
    let mut rest = path;
    while !rest.is_empty() {
        if let Some(inner) = rest.strip_prefix('[') {
            if let Some(quoted) = inner.strip_prefix('"') {
                let mut key = String::new();
                let mut chars = quoted.char_indices();
                let end = loop {
                    match chars.next()? {
                        (at, '"') => break at,
                        (_, '\\') => key.push(chars.next()?.1),
                        (_, c) => key.push(c),
                    }
                };
                steps.push(Step::Key(key));
                rest = quoted[end + 1..].strip_prefix(']')?;
            } else {
                let end = inner.find(']')?;
                if end == 0 || !inner[..end].bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                steps.push(Step::Index(inner[..end].parse().ok()?));
                rest = &inner[end + 1..];
            }
        } else {
            let end = rest.find(['.', '[']).unwrap_or(rest.len());
            if end == 0 || rest[..end].contains([']', '"']) {
                return None;
            }
            steps.push(Step::Key(rest[..end].to_string()));
            rest = &rest[end..];
        }
        if let Some(after) = rest.strip_prefix('.') {
            if after.is_empty() || after.starts_with(['.', '[']) {
                return None;
            }
            rest = after;
        }
    }
    Some(steps)
}

/// The path of `key` in the value at `parent`: after a `.`, or quoted when
/// it is empty or holds what a path is written with.
pub(crate) fn path_key(parent: &str, key: &str) -> String {
    if key.is_empty() || key.contains(['.', '[', ']', '"']) {
        format!("{parent}[\"{}\"]", key.replace('\\', "\\\\").replace('"', "\\\""))
    } else if parent.is_empty() {
        key.to_string()
    } else {
        format!("{parent}.{key}")
    }
}

/// The steps of a path: `.key` for a key, `[n` for an index; one `!` when
/// it is not a path.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_path_steps(
    path: *const Str,
    region: *mut crate::regions::Region,
) -> *mut ArrayHeader {
    let path = String::from_utf8_lossy(text(&path));
    let steps: Vec<String> = match path_steps(&path) {
        Some(steps) => steps
            .into_iter()
            .map(|step| match step {
                Step::Key(key) => format!(".{key}"),
                Step::Index(index) => format!("[{index}"),
            })
            .collect(),
        None => vec!["!".to_string()],
    };
    crate::arrays::string_array_in(region, &steps)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_path_key(
    parent: *const Str,
    key: *const Str,
    region: *mut crate::regions::Region,
) -> *mut Str {
    let (parent, key) = (String::from_utf8_lossy(text(&parent)), String::from_utf8_lossy(text(&key)));
    crate::strings::str_in(region, path_key(&parent, &key).as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Base64 as it was written before its tables, held as the reference.
    fn encoded_before(data: &[u8], url: bool) -> Vec<u8> {
        let (alphabet, pad) = if url { (URL, false) } else { (STANDARD, true) };
        let mut out = Vec::new();
        for chunk in data.chunks(3) {
            let n = chunk.iter().enumerate().fold(0u32, |n, (i, &b)| n | (u32::from(b) << (16 - 8 * i)));
            for i in 0..=chunk.len() {
                out.push(alphabet[(n >> (18 - 6 * i) & 63) as usize]);
            }
            if pad {
                out.extend(std::iter::repeat_n(b'=', 3 - chunk.len()));
            }
        }
        out
    }

    fn decoded_before(input: &[u8], url: bool) -> Result<Vec<u8>, usize> {
        let alphabet = if url { URL } else { STANDARD };
        let end = input.iter().rposition(|&c| c != b'=').map_or(0, |i| i + 1);
        if input.len() - end > 2 || (input.len() > end && !input.len().is_multiple_of(4)) {
            return Err(end);
        }
        let mut out = Vec::new();
        let (mut n, mut count) = (0u32, 0);
        for (offset, &c) in input[..end].iter().enumerate() {
            let value = alphabet.iter().position(|&a| a == c).ok_or(offset)?;
            n = n << 6 | value as u32;
            count += 1;
            if count == 4 {
                out.extend_from_slice(&n.to_be_bytes()[1..]);
                (n, count) = (0, 0);
            }
        }
        match count {
            0 => {}
            2 => out.push((n >> 4) as u8),
            3 => out.extend_from_slice(&((n >> 2) as u16).to_be_bytes()),
            _ => return Err(input.len()),
        }
        Ok(out)
    }

    /// Both alphabets write what they wrote, of every length up to 200 and
    /// every byte, and read back what they wrote.
    #[test]
    fn base64_writes_and_reads_as_before() {
        let mut seed = 42u64;
        let data: Vec<u8> = (0..200)
            .map(|_| {
                seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                (seed >> 56) as u8
            })
            .chain(0..=255)
            .collect();
        for url in [false, true] {
            for end in 0..data.len() {
                let encoded = base64_encode(&data[..end], url);
                assert_eq!(encoded, encoded_before(&data[..end], url), "{end} bytes, url {url}");
                assert_eq!(base64_decode(&encoded, url), Ok(data[..end].to_vec()));
            }
        }
    }

    /// Every text of up to five characters among letters of both alphabets,
    /// the padding and bytes of neither reads as it read: the same bytes, or
    /// the same offset where it is wrong.
    #[test]
    fn base64_reads_every_short_text_as_before() {
        let letters = b"Az09+/-_= \x80";
        let mut text = Vec::new();
        fn each(text: &mut Vec<u8>, letters: &[u8], left: usize, check: &mut dyn FnMut(&[u8])) {
            check(text);
            if left == 0 {
                return;
            }
            for &letter in letters {
                text.push(letter);
                each(text, letters, left - 1, check);
                text.pop();
            }
        }
        let mut check = |text: &[u8]| {
            for url in [false, true] {
                assert_eq!(base64_decode(text, url), decoded_before(text, url), "{text:?}, url {url}");
            }
        };
        each(&mut text, letters, 5, &mut check);
    }
}
