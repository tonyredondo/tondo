//! `std.gzip` and `std.zstd` (standard library 14.29): gzip with flate2
//! and Zstandard with ruzstd, whole or as streams of `std.io` over other
//! streams. Data that is not of the format fails as `InvalidData`.

use super::ArrayHeader;
use super::io::{Host, Mode, Ready, StreamObject, attempt, retain, run, stream_over, through, tondo_rt_stream_release};
use super::native::{self, NativeObject};
use crate::array_items;
use flate2::Compression;
use flate2::read::MultiGzDecoder;
use flate2::write::GzEncoder;
use ruzstd::decoding::{BlockDecodingStrategy, FrameDecoder};
use ruzstd::encoding::CompressionLevel;
use std::io::{ErrorKind, Read, Write};

fn invalid(_: impl std::fmt::Debug) -> std::io::Error {
    ErrorKind::InvalidData.into()
}

fn level(level: i64) -> Compression {
    Compression::new(level.clamp(0, 9) as u32)
}

/// The data of a Zstandard frame, or of several one after another.
/// The frames of `data` one after another, up to a byte past `most`.
fn zstd_frames(mut data: &[u8], most: u64) -> std::io::Result<Vec<u8>> {
    if data.is_empty() {
        return Err(ErrorKind::InvalidData.into());
    }
    let mut out = Vec::new();
    while !data.is_empty() && out.len() as u64 <= most {
        let mut decoder = ruzstd::decoding::StreamingDecoder::new(&mut data).map_err(invalid)?;
        let room = most + 1 - out.len() as u64;
        (&mut decoder).take(room).read_to_end(&mut out).map_err(invalid)?;
    }
    Ok(out)
}

/// What a decompression in memory made: its data, none when the input is
/// not of its format, and whether it passed its bound, which is no data
/// either.
struct Unpacked {
    data: Option<Vec<u8>>,
    too_large: bool,
}

impl Unpacked {
    /// What a decompression that read up to a byte past `most` gives.
    fn of(read: std::io::Result<Vec<u8>>, most: u64) -> Unpacked {
        match read {
            Ok(out) if out.len() as u64 > most => Unpacked { data: None, too_large: true },
            Ok(out) => Unpacked { data: Some(out), too_large: false },
            Err(_) => Unpacked { data: None, too_large: false },
        }
    }
}

/// `gzip.compress`.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_gzip(
    data: *mut ArrayHeader,
    compression: i64,
    region: *mut crate::regions::Region,
) -> *mut ArrayHeader {
    let mut encoder = GzEncoder::new(Vec::new(), level(compression));
    let _ = encoder.write_all(unsafe { array_items::<u8>(data) });
    crate::arrays::byte_array_in(region, &encoder.finish().unwrap_or_default())
}

/// `zstd.compress`.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_zstd(data: *mut ArrayHeader, region: *mut crate::regions::Region) -> *mut ArrayHeader {
    crate::arrays::byte_array_in(
        region,
        &ruzstd::encoding::compress_to_vec(unsafe { array_items::<u8>(data) }, CompressionLevel::Fastest),
    )
}

/// `gzip.decompress` (`zstd` 0) or `zstd.decompress` (1): the data, or
/// nothing when it is not of the format or decompresses to more than
/// `most` bytes.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_unpack(
    data: *mut ArrayHeader,
    zstd: u8,
    most: i64,
    region: *mut crate::regions::Region,
) -> *mut NativeObject {
    let (data, most) = (unsafe { array_items::<u8>(data) }, most.max(0) as u64);
    let read = if zstd != 0 {
        zstd_frames(data, most)
    } else {
        let mut out = Vec::new();
        MultiGzDecoder::new(data).take(most.saturating_add(1)).read_to_end(&mut out).map(|_| out)
    };
    native::new_in(region, Unpacked::of(read, most))
}

/// The data deflated without a header, as zip keeps it.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_deflate(
    data: *mut ArrayHeader,
    compression: i64,
    region: *mut crate::regions::Region,
) -> *mut ArrayHeader {
    let mut encoder = flate2::write::DeflateEncoder::new(Vec::new(), level(compression));
    let _ = encoder.write_all(unsafe { array_items::<u8>(data) });
    crate::arrays::byte_array_in(region, &encoder.finish().unwrap_or_default())
}

/// The data that `deflate` deflated, or nothing when it is not or inflates
/// to more than `most` bytes.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_inflate(
    data: *mut ArrayHeader,
    most: i64,
    region: *mut crate::regions::Region,
) -> *mut NativeObject {
    let (data, most) = (unsafe { array_items::<u8>(data) }, most.max(0) as u64);
    let mut out = Vec::new();
    let read = flate2::read::DeflateDecoder::new(data).take(most.saturating_add(1)).read_to_end(&mut out).map(|_| out);
    native::new_in(region, Unpacked::of(read, most))
}

/// The CRC-32 of the data, as zip and gzip check it.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_crc32(data: *mut ArrayHeader) -> i64 {
    let mut crc = flate2::Crc::new();
    crc.update(unsafe { array_items::<u8>(data) });
    crc.sum() as i64
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_unpacked(
    unpacked: *mut NativeObject,
    region: *mut crate::regions::Region,
) -> *mut ArrayHeader {
    crate::arrays::byte_array_in(
        region,
        native::get::<Unpacked>(unpacked).and_then(|u| u.data.as_ref()).map_or(&[][..], |d| &d[..]),
    )
}

#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_unpack_failed(unpacked: *mut NativeObject) -> u8 {
    native::get::<Unpacked>(unpacked).is_none_or(|u| u.data.is_none()) as u8
}

/// Whether a decompression passed its bound.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_unpack_too_large(unpacked: *mut NativeObject) -> u8 {
    native::get::<Unpacked>(unpacked).is_some_and(|u| u.too_large) as u8
}

// ---------------------------------------------------------------------------
// Streams
// ---------------------------------------------------------------------------

/// A stream of `std.io` another one writes to or reads from, which it lets
/// go when it closes.
struct Inner(*mut StreamObject);

unsafe impl Send for Inner {}

impl Drop for Inner {
    fn drop(&mut self) {
        unsafe { tondo_rt_stream_release(self.0) }
    }
}

impl Inner {
    fn write(&self, data: Vec<u8>) -> std::io::Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        through(self.0, move |s| s.write(&data))
    }

    fn flush(&self) -> std::io::Result<()> {
        through(self.0, |s| s.flush())
    }
}

/// Reads an inner stream, keeping its errors apart from the format's. Over a
/// stream that waits without a thread it fails with `WouldBlock` where that
/// one would wait, and keeps what to wait for.
struct Source {
    inner: Inner,
    failed: Option<std::io::Error>,
    /// Whether `inner` waits without a thread.
    ready: bool,
    blocked: Option<Ready>,
    /// What was decompressed of it since others last had a turn (`TURN`), what
    /// the decoder has not given yet too, and `TAKEN` for each byte read.
    made: usize,
}

/// How much a reader that waits without a thread decompresses before it
/// lets others have the worker: a read of all there is is one operation,
/// and a few kilobytes that came already may make it of any size.
const TURN: usize = 1 << 20;

/// What a byte read counts for in a turn. Data may make nothing for as long as
/// it comes: three bytes are a whole block of zstd, and twenty a whole member
/// of gzip, and either takes as long as some hundreds of bytes that come out.
const TAKEN: usize = 16;

impl Source {
    fn new(from: *mut StreamObject) -> Source {
        let ready = super::io::waits_without_a_thread(from);
        Source { inner: Inner(retain(from)), failed: None, ready, blocked: None, made: 0 }
    }

    /// Whether others are to have a turn before more is decompressed.
    fn due(&self) -> bool {
        self.ready && self.made >= TURN
    }

    /// Fails as where the source would wait, for others to have their turn.
    fn turn(&mut self) -> std::io::Error {
        self.blocked = Some(Ready::Turn(false));
        self.failed = Some(ErrorKind::WouldBlock.into());
        ErrorKind::WouldBlock.into()
    }

    /// Up to `max` bytes, or none at the end.
    fn more(&mut self, max: usize) -> std::io::Result<Option<Vec<u8>>> {
        // What failed before says nothing of this read: gzip's decoder reads as
        // it is made, and keeps to itself that it would have waited.
        self.failed = None;
        if self.due() {
            return Err(self.turn());
        }
        let read = if self.ready {
            let (read, blocked) = attempt(self.inner.0, |s| s.read(max));
            self.blocked = blocked;
            read
        } else {
            run(self.inner.0, move |s| s.read(max))
        };
        match read {
            Ok(data) => {
                self.made += data.as_ref().map_or(0, Vec::len) * TAKEN;
                Ok(data)
            }
            Err(error) => {
                let kind = error.kind();
                self.failed = Some(error);
                Err(kind.into())
            }
        }
    }
}

impl Read for Source {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let data = self.more(buffer.len())?.unwrap_or_default();
        buffer[..data.len()].copy_from_slice(&data);
        Ok(data.len())
    }
}

/// The stream's own error, or the format's as `InvalidData`.
fn reading(source: &mut Source, result: std::io::Result<usize>) -> std::io::Result<usize> {
    match (result, source.failed.take()) {
        (Ok(count), _) => {
            // What was read is given, whatever the source said after it.
            source.blocked = None;
            Ok(count)
        }
        (Err(_), Some(error)) => Err(error),
        (Err(_), None) => Err(ErrorKind::InvalidData.into()),
    }
}

/// What a writer has not compressed yet, for Zstandard, which compresses a
/// frame at a time: one per mebibyte, flush or close.
const FRAME: usize = 1 << 20;

enum Packer {
    Gzip(Box<GzEncoder<Vec<u8>>>),
    Zstd { pending: Vec<u8>, frames: bool },
}

/// A writer that compresses into another.
struct Packing {
    inner: Inner,
    packer: Option<Packer>,
}

impl Packing {
    /// Compresses what is pending, and the end of the format when `last`.
    fn pack(&mut self, last: bool) -> std::io::Result<()> {
        let out = match self.packer.as_mut() {
            None => return Ok(()),
            Some(Packer::Gzip(encoder)) => {
                if last {
                    encoder.try_finish()?;
                } else {
                    encoder.flush()?;
                }
                std::mem::take(encoder.get_mut())
            }
            Some(Packer::Zstd { pending, frames }) => {
                if pending.is_empty() && (*frames || !last) {
                    Vec::new()
                } else {
                    *frames = true;
                    ruzstd::encoding::compress_to_vec(&std::mem::take(pending)[..], CompressionLevel::Fastest)
                }
            }
        };
        if last {
            self.packer = None;
        }
        self.inner.write(out)
    }
}

impl Host for Packing {
    fn outside(&self) -> bool {
        super::io::outside(self.inner.0)
    }

    fn over(&self, things: &mut Vec<usize>) {
        things.extend(super::io::things(self.inner.0));
    }

    /// Its last bytes, written as it closes.
    fn closing_may_wait(&self) -> bool {
        self.packer.is_some()
    }

    fn write(&mut self, data: &[u8]) -> std::io::Result<()> {
        match self.packer.as_mut() {
            None => Err(ErrorKind::NotConnected.into()),
            Some(Packer::Gzip(encoder)) => {
                encoder.write_all(data)?;
                let out = std::mem::take(encoder.get_mut());
                self.inner.write(out)
            }
            Some(Packer::Zstd { pending, .. }) => {
                pending.extend_from_slice(data);
                if pending.len() >= FRAME { self.pack(false) } else { Ok(()) }
            }
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.pack(false)?;
        self.inner.flush()
    }

    fn finish(&mut self) -> std::io::Result<()> {
        self.pack(true)?;
        self.inner.flush()
    }
}

/// A reader that decompresses another.
enum Unpacking {
    /// gzip that nobody read yet: its decoder reads the header as it is
    /// made, which would wait for the source where the reader is made.
    Unread(Option<Source>),
    Gzip(Box<MultiGzDecoder<Source>>),
    Zstd(Box<Frames>),
}

/// The frames of Zstandard of a source. The decoder cannot stop in the
/// middle of a block, so each header and each block is gathered whole
/// before it has it, and what came of one that is not whole stays here
/// while the reader waits for the rest.
struct Frames {
    source: Source,
    decoder: FrameDecoder,
    /// What came of the header or the block to be decoded next: a block at
    /// most, as no more is asked of the source.
    gathered: Vec<u8>,
    /// Within a frame, whether a checksum ends it.
    frame: Option<bool>,
    /// Whether a frame came.
    any: bool,
}

/// What a frame begins with.
const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];

/// The most that a block holds, as the format bounds it.
const ZSTD_BLOCK: usize = 128 * 1024;

/// The size of a frame's header, by its fifth byte, the descriptor.
fn header_size(descriptor: u8) -> usize {
    let whole = descriptor >> 5 & 1;
    let window = usize::from(1 - whole);
    let dictionary = [0, 1, 2, 4][usize::from(descriptor & 3)];
    let content = [usize::from(whole), 2, 4, 8][usize::from(descriptor >> 6)];
    5 + window + dictionary + content
}

/// The size of a block with its header, whose three bytes `header` begins
/// with, and that of the frame's checksum after the last one, when it is
/// `checked`; and how much the block may make. Of one that the format
/// refuses, the size of the header, for the decoder to refuse it.
fn block_size(header: &[u8], checked: bool) -> (usize, usize) {
    let header = u32::from_le_bytes([header[0], header[1], header[2], 0]);
    let (last, kind, size) = (header & 1 == 1, header >> 1 & 3, (header >> 3) as usize);
    let (body, made) = match kind {
        _ if kind == 3 || size > ZSTD_BLOCK => (0, 0),
        0 => (size, size),
        // One byte, `size` times.
        1 => (1, size),
        _ => (size, ZSTD_BLOCK),
    };
    (3 + body + if last && checked { 4 } else { 0 }, made)
}

impl Frames {
    /// Gathers `size` bytes; false when the source ends with none.
    fn gather(&mut self, size: usize) -> std::io::Result<bool> {
        while self.gathered.len() < size {
            match self.source.more(size - self.gathered.len())? {
                Some(data) => self.gathered.extend_from_slice(&data),
                None if self.gathered.is_empty() => return Ok(false),
                None => return Err(ErrorKind::UnexpectedEof.into()),
            }
        }
        Ok(true)
    }

    /// Begins the next frame; false at the end, after one at least.
    fn begin(&mut self) -> std::io::Result<bool> {
        if !self.gather(ZSTD_MAGIC.len())? {
            return if self.any { Ok(false) } else { Err(ErrorKind::InvalidData.into()) };
        }
        if self.gathered[..ZSTD_MAGIC.len()] != ZSTD_MAGIC {
            return Err(ErrorKind::InvalidData.into());
        }
        self.gather(ZSTD_MAGIC.len() + 1)?;
        let descriptor = self.gathered[ZSTD_MAGIC.len()];
        self.gather(header_size(descriptor))?;
        self.decoder.init(&self.gathered[..]).map_err(invalid)?;
        self.gathered.clear();
        self.frame = Some(descriptor >> 2 & 1 == 1);
        self.any = true;
        Ok(true)
    }

    /// Decodes the next block of a frame, whose data the decoder keeps.
    fn block(&mut self, checked: bool) -> std::io::Result<()> {
        if !self.gather(3)? {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        let (size, made) = block_size(&self.gathered, checked);
        self.gather(size)?;
        self.decoder.decode_blocks(&self.gathered[..], BlockDecodingStrategy::UptoBlocks(1)).map_err(invalid)?;
        self.gathered.clear();
        self.source.made += made;
        Ok(())
    }

    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        loop {
            let Some(checked) = self.frame else {
                if !self.begin()? {
                    return Ok(0);
                }
                continue;
            };
            // The decoder keeps a window of up to 128 MiB before it gives any.
            while !self.decoder.is_finished() && self.decoder.can_collect() < buffer.len() {
                if self.source.due() {
                    if self.decoder.can_collect() > 0 {
                        break;
                    }
                    return Err(self.source.turn());
                }
                match self.block(checked) {
                    // What there is, rather than wait for more.
                    Err(error) if error.kind() == ErrorKind::WouldBlock && self.decoder.can_collect() > 0 => {
                        self.source.failed = None;
                        break;
                    }
                    block => block?,
                }
            }
            let count = self.decoder.read(buffer)?;
            if count > 0 {
                return Ok(count);
            }
            self.frame = None;
        }
    }
}

impl Unpacking {
    /// Its source, but while its decoder is made.
    fn source(&mut self) -> Option<&mut Source> {
        match self {
            Unpacking::Unread(source) => source.as_mut(),
            Unpacking::Gzip(decoder) => Some(decoder.get_mut()),
            Unpacking::Zstd(frames) => Some(&mut frames.source),
        }
    }

    fn inner(&self) -> Option<*mut StreamObject> {
        let source = match self {
            Unpacking::Unread(source) => source.as_ref()?,
            Unpacking::Gzip(decoder) => decoder.get_ref(),
            Unpacking::Zstd(frames) => &frames.source,
        };
        Some(source.inner.0)
    }
}

impl Host for Unpacking {
    fn outside(&self) -> bool {
        self.inner().is_some_and(super::io::outside)
    }

    fn over(&self, things: &mut Vec<usize>) {
        things.extend(self.inner().map(super::io::things).unwrap_or_default());
    }

    fn blocked(&mut self) -> Option<Ready> {
        let source = self.source()?;
        let blocked = source.blocked.take();
        if matches!(blocked, Some(Ready::Turn(_))) {
            source.made = 0;
        }
        blocked
    }

    fn in_runtime(&self) -> bool {
        self.inner().is_some_and(super::io::in_runtime)
    }

    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if let Unpacking::Unread(source) = self
            && let Some(source) = source.take()
        {
            *self = Unpacking::Gzip(Box::new(MultiGzDecoder::new(source)));
        }
        if let Some(source) = self.source()
            && source.due()
        {
            return Err(source.turn());
        }
        let read = match self {
            Unpacking::Unread(_) => return Ok(0),
            Unpacking::Gzip(decoder) => {
                let read = decoder.read(buffer);
                decoder.get_mut().made += read.as_ref().map_or(0, |&count| count);
                read
            }
            Unpacking::Zstd(frames) => frames.read(buffer),
        };
        match self.source() {
            Some(source) => reading(source, read),
            None => read,
        }
    }
}

/// `gzip.writer` (`zstd` 0, with its level) or `zstd.writer` (1).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_pack_writer(to: *mut StreamObject, zstd: u8, compression: i64) -> *mut StreamObject {
    let packer = match zstd {
        0 => Packer::Gzip(Box::new(GzEncoder::new(Vec::new(), level(compression)))),
        _ => Packer::Zstd { pending: Vec::new(), frames: false },
    };
    stream_over(Box::new(Packing { inner: Inner(retain(to)), packer: Some(packer) }), &[to], Mode::Long)
}

/// `gzip.reader` (`zstd` 0) or `zstd.reader` (1). It waits as `from` does:
/// without a thread, or on one of the pool, as what reads a disk.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_unpack_reader(from: *mut StreamObject, zstd: u8) -> *mut StreamObject {
    let source = Source::new(from);
    let mode = if source.ready { Mode::Ready } else { Mode::Long };
    let host = match zstd {
        0 => Unpacking::Unread(Some(source)),
        _ => Unpacking::Zstd(Box::new(Frames {
            source,
            decoder: FrameDecoder::new(),
            gathered: Vec::new(),
            frame: None,
            any: false,
        })),
    };
    stream_over(Box::new(host), &[from], mode)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What miniz_oxide, flate2's backend before zlib-rs, wrote at level 6
    /// for `SMALL` eight times: gzip that programs and their peers kept.
    const WRITTEN_BEFORE: &str = "1f8b08000000000000ffedcac711c0201004c15436002525831ce6f02e7a2842e0cd736adabf0c267c27c7612929dc94f107a91d28320bdfb7d86bc145cf366ae129dc00c6c1ecd968010000";

    const SMALL: &str = "the quick brown fox jumps over the lazy dog, ";

    fn bytes(hex: &str) -> Vec<u8> {
        (0..hex.len()).step_by(2).map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap()).collect()
    }

    /// gzip that the backend before wrote reads as it did, and what this one
    /// writes, of text that repeats and bytes that do not, at levels 1, 6 and
    /// 9, inflates with another inflater, miniz_oxide's, to the same bytes,
    /// with the checksum and the size gzip ends with.
    #[test]
    fn gzip_reads_what_the_backend_before_wrote_and_writes_what_another_reads() {
        let mut read = Vec::new();
        MultiGzDecoder::new(&bytes(WRITTEN_BEFORE)[..]).read_to_end(&mut read).unwrap();
        assert_eq!(read, SMALL.repeat(8).as_bytes());
        let mut seed = 42u64;
        let mut data = SMALL.repeat(2000).into_bytes();
        data.extend((0..65_536).map(|_| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 56) as u8
        }));
        for compression in [1, 6, 9] {
            let mut encoder = GzEncoder::new(Vec::new(), level(compression));
            encoder.write_all(&data).unwrap();
            let written = encoder.finish().unwrap();
            // A member: a header of ten bytes, the deflated data, its CRC-32
            // and its size.
            let (deflated, end) = written[10..].split_at(written.len() - 18);
            assert_eq!(miniz_oxide::inflate::decompress_to_vec(deflated).unwrap(), data, "level {compression}");
            let mut crc = flate2::Crc::new();
            crc.update(&data);
            assert_eq!(end[..4], crc.sum().to_le_bytes());
            assert_eq!(end[4..], (data.len() as u32).to_le_bytes());
        }
    }

    /// A source that never blocks its reader: it gives `piece` bytes at a
    /// time and, when it `halts`, would block before each piece.
    struct Drips {
        data: Vec<u8>,
        at: usize,
        piece: usize,
        halts: bool,
        halted: bool,
        in_runtime: bool,
    }

    impl Host for Drips {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            if self.halts && !self.halted {
                self.halted = true;
                return Err(ErrorKind::WouldBlock.into());
            }
            self.halted = false;
            let count = self.piece.min(buffer.len()).min(self.data.len() - self.at);
            buffer[..count].copy_from_slice(&self.data[self.at..self.at + count]);
            self.at += count;
            Ok(count)
        }

        fn blocked(&mut self) -> Option<Ready> {
            self.halted.then(|| Ready::Other(Box::pin(std::future::ready(()))))
        }

        fn in_runtime(&self) -> bool {
            self.in_runtime
        }
    }

    fn dripping(data: &[u8], piece: usize, halts: bool, in_runtime: bool) -> *mut StreamObject {
        let host = Drips { data: data.to_vec(), at: 0, piece, halts, halted: false, in_runtime };
        super::super::io::stream(Box::new(host), Mode::Ready, false)
    }

    /// A reader through gzip or zstd over `from`, which goes with it.
    fn over(from: *mut StreamObject, zstd: u8) -> *mut StreamObject {
        let reader = unsafe { tondo_rt_unpack_reader(from, zstd) };
        unsafe { tondo_rt_stream_release(from) };
        reader
    }

    /// All that a reader gives, tried again after each time that it would
    /// block, with how many of those gave a turn to others.
    fn all(reader: *mut StreamObject) -> (std::io::Result<Vec<u8>>, usize) {
        let mut turns = 0;
        loop {
            let (read, blocked) = attempt(reader, |s| s.read_rest());
            match blocked {
                Some(Ready::Turn(_)) => turns += 1,
                Some(_) => {}
                None => {
                    unsafe { tondo_rt_stream_release(reader) };
                    return (read, turns);
                }
            }
        }
    }

    /// `hello` as the `zstd` tool writes it, with its checksum and without.
    const CHECKED: &str = "28b52ffd045829000068656c6c6fa36d9f88";
    const UNCHECKED: &str = "28b52ffd005829000068656c6c6f";

    /// What comes a byte at a time, with a wait before each, reads as what
    /// comes whole, a last block whose checksum is still to come too: decoded
    /// without it, that block came twice. Cut anywhere, it fails, and never
    /// gives part of it as all.
    #[test]
    fn what_comes_in_pieces_is_read_once_and_whole() {
        let gzip = |data: &[u8]| {
            let mut encoder = GzEncoder::new(Vec::new(), level(6));
            encoder.write_all(data).unwrap();
            encoder.finish().unwrap()
        };
        let two = |one: Vec<u8>, other: Vec<u8>| [one, other].concat();
        for (zstd, first, data, text) in [
            (1, usize::MAX, bytes(CHECKED), "hello"),
            (1, usize::MAX, bytes(UNCHECKED), "hello"),
            (1, bytes(CHECKED).len(), two(bytes(CHECKED), bytes(UNCHECKED)), "hellohello"),
            (0, usize::MAX, gzip(b"hello"), "hello"),
            (0, gzip(b"hello").len(), two(gzip(b"hello"), gzip(b"hello")), "hellohello"),
        ] {
            for halts in [false, true] {
                let (read, _) = all(over(dripping(&data, 1, halts, false), zstd));
                assert_eq!(String::from_utf8(read.unwrap()).unwrap(), text, "zstd {zstd}, halts {halts}");
            }
            for cut in 0..data.len() {
                let (read, _) = all(over(dripping(&data[..cut], 1, true, false), zstd));
                // The end of the first of two is an end.
                let expected = if cut == first { Ok(b"hello".to_vec()) } else { Err(ErrorKind::InvalidData) };
                assert_eq!(read.map_err(|error| error.kind()), expected, "{cut} bytes of zstd {zstd}");
            }
        }
    }

    /// A read of all there is gives others a turn each time that it made
    /// `TURN` bytes, however few came: here some kilobytes, whole. So does a
    /// read of one byte that has a whole window made before it, and one of data
    /// that makes nothing, which may come for ever. A reader whose
    /// source needs the runtime of HTTP says so, through another too.
    #[test]
    fn a_read_that_grows_gives_others_their_turns() {
        let zeros = vec![0; 8 * TURN];
        let mut encoder = GzEncoder::new(Vec::new(), level(9));
        encoder.write_all(&zeros).unwrap();
        let packed =
            [encoder.finish().unwrap(), ruzstd::encoding::compress_to_vec(&zeros[..], CompressionLevel::Fastest)];
        for (zstd, packed) in packed.iter().enumerate() {
            assert!(packed.len() < 16 * 1024, "{} bytes", packed.len());
            let (read, turns) = all(over(dripping(packed, usize::MAX, false, false), zstd as u8));
            assert_eq!(read.unwrap().len(), zeros.len());
            assert!((6..=8).contains(&turns), "{turns} turns for zstd {zstd}");
        }
        // A window of 8 MiB, and 80 blocks of 128 KiB that repeat a byte.
        let mut wide = [&ZSTD_MAGIC[..], &[0, 13 << 3]].concat();
        for n in 1..=80 {
            let header = (ZSTD_BLOCK as u32) << 3 | 1 << 1 | u32::from(n == 80);
            wide.extend([&header.to_le_bytes()[..3], &[0]].concat());
        }
        let reader = over(dripping(&wide, usize::MAX, false, false), 1);
        let mut turns = 0;
        while let (_, Some(blocked)) = attempt(reader, |s| s.read(1)) {
            assert!(matches!(blocked, Ready::Turn(_)));
            turns += 1;
        }
        assert_eq!(turns, 8);
        let (rest, _) = all(reader);
        assert_eq!(rest.unwrap().len(), 80 * ZSTD_BLOCK - 1);
        // What makes nothing: blocks, frames and members, all empty.
        let block = |last| [last, 0, 0];
        let frame = [&ZSTD_MAGIC[..], &[0, 7 << 3], &block(1)].concat();
        let member = GzEncoder::new(Vec::new(), level(6)).finish().unwrap();
        for (zstd, begins, one, ends) in [
            (1, &frame[..6], &block(0)[..], &block(1)[..]),
            (1, &[][..], &frame[..], &[][..]),
            (0, &[][..], &member[..], &[][..]),
        ] {
            let data = [begins, &one.repeat(4 * TURN / TAKEN / one.len() + 1), ends].concat();
            let (read, turns) = all(over(dripping(&data, usize::MAX, false, false), zstd));
            assert_eq!(read.unwrap().len(), 0, "{one:?}");
            assert!((3..=4).contains(&turns), "{turns} turns for {one:?}");
        }
        for needs in [false, true] {
            let reader = over(over(dripping(&packed[0], usize::MAX, false, needs), 0), 1);
            assert_eq!(super::super::io::in_runtime(reader), needs);
            unsafe { tondo_rt_stream_release(reader) };
        }
    }

    /// A block of zstd makes 128 KiB at most, as the format bounds it. One of
    /// a few bytes that makes more is refused, as it may be of any size.
    #[test]
    fn a_block_past_the_bound_of_its_format_is_refused() {
        // Sixteen bytes, and a block of one match of 65,539 bytes and `more`.
        let frame = |more: u16| {
            let mut data = [&ZSTD_MAGIC[..], &[0, 7 << 3], &[16 << 3, 0, 0], &[b'a'; 16]].concat();
            data.extend([9 << 3 | 2 << 1 | 1, 0, 0, 0, 1, 0x54, 0, 0, 52]);
            data.extend(more.to_le_bytes());
            data.push(1);
            data
        };
        for (more, made) in [(65_533, Ok(16 + ZSTD_BLOCK)), (65_534, Err(ErrorKind::InvalidData))] {
            let (read, _) = all(over(dripping(&frame(more), usize::MAX, false, false), 1));
            assert_eq!(read.map(|data| data.len()).map_err(|error| error.kind()), made);
            let whole = zstd_frames(&frame(more), u64::MAX - 1);
            assert_eq!(whole.map(|data| data.len()).map_err(|error| error.kind()), made);
        }
    }
}
