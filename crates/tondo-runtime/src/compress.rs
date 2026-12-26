//! `std.gzip` and `std.zstd` (standard library 14.29): gzip with flate2
//! and Zstandard with ruzstd, whole or as streams of `std.io` over other
//! streams. Data that is not of the format fails as `InvalidData`.

use super::ArrayHeader;
use super::io::{Host, StreamObject, retain, run, stream_over, tondo_rt_stream_release};
use super::native::{self, NativeObject};
use crate::array_items;
use flate2::Compression;
use flate2::read::MultiGzDecoder;
use flate2::write::GzEncoder;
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
        run(self.0, move |s| s.write(&data))
    }

    fn flush(&self) -> std::io::Result<()> {
        run(self.0, |s| s.flush())
    }
}

/// Reads an inner stream, keeping its errors apart from the format's.
struct Source {
    inner: Inner,
    failed: Option<std::io::Error>,
}

impl Read for Source {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let max = buffer.len();
        match run(self.inner.0, move |s| s.read(max)) {
            Ok(Some(data)) => {
                buffer[..data.len()].copy_from_slice(&data);
                Ok(data.len())
            }
            Ok(None) => Ok(0),
            Err(error) => {
                let kind = error.kind();
                self.failed = Some(error);
                Err(kind.into())
            }
        }
    }
}

/// The stream's own error, or the format's as `InvalidData`.
fn reading(failed: &mut Option<std::io::Error>, result: std::io::Result<usize>) -> std::io::Result<usize> {
    match (result, failed.take()) {
        (Ok(count), _) => Ok(count),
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
    /// The frame being read, or the source between frames, and whether a
    /// frame came.
    Zstd(Option<ZstdFrames>, bool),
}

enum ZstdFrames {
    Reading(Box<ruzstd::decoding::StreamingDecoder<Ahead, ruzstd::decoding::FrameDecoder>>),
    Between(Ahead),
}

/// A source that can tell whether more comes before reading it.
struct Ahead {
    source: Source,
    peeked: Option<u8>,
}

impl Ahead {
    fn more(&mut self) -> std::io::Result<bool> {
        if self.peeked.is_some() {
            return Ok(true);
        }
        let mut byte = [0u8];
        let count = self.source.read(&mut byte)?;
        self.peeked = (count == 1).then_some(byte[0]);
        Ok(count == 1)
    }
}

impl Read for Ahead {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        if let Some(byte) = self.peeked.take() {
            buffer[0] = byte;
            return Ok(1);
        }
        self.source.read(buffer)
    }
}

impl Host for Unpacking {
    fn over(&self, things: &mut Vec<usize>) {
        let source = match self {
            Unpacking::Unread(source) => source.as_ref(),
            Unpacking::Gzip(decoder) => Some(decoder.get_ref()),
            Unpacking::Zstd(Some(ZstdFrames::Reading(decoder)), _) => Some(&decoder.get_ref().source),
            Unpacking::Zstd(Some(ZstdFrames::Between(ahead)), _) => Some(&ahead.source),
            Unpacking::Zstd(None, _) => None,
        };
        things.extend(source.map(|source| super::io::things(source.inner.0)).unwrap_or_default());
    }

    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if let Unpacking::Unread(source) = self
            && let Some(source) = source.take()
        {
            *self = Unpacking::Gzip(Box::new(MultiGzDecoder::new(source)));
        }
        match self {
            Unpacking::Unread(_) => Ok(0),
            Unpacking::Gzip(decoder) => {
                let read = decoder.read(buffer);
                reading(&mut decoder.get_mut().failed, read)
            }
            Unpacking::Zstd(frames, any) => loop {
                match frames.take() {
                    None => return Ok(0),
                    Some(ZstdFrames::Between(mut ahead)) => {
                        let more = ahead.more();
                        let more = reading(&mut ahead.source.failed, more.map(usize::from))?;
                        match (more, *any) {
                            (0, true) => return Ok(0),
                            (0, false) => return Err(ErrorKind::InvalidData.into()),
                            _ => *any = true,
                        }
                        match ruzstd::decoding::StreamingDecoder::new(ahead) {
                            Ok(decoder) => *frames = Some(ZstdFrames::Reading(Box::new(decoder))),
                            Err(_) => return Err(ErrorKind::InvalidData.into()),
                        }
                    }
                    Some(ZstdFrames::Reading(mut decoder)) => {
                        let read = decoder.read(buffer);
                        let read = reading(&mut decoder.get_mut().source.failed, read)?;
                        *frames = Some(if read == 0 {
                            ZstdFrames::Between(decoder.into_inner())
                        } else {
                            ZstdFrames::Reading(decoder)
                        });
                        if read > 0 {
                            return Ok(read);
                        }
                    }
                }
            },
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
    stream_over(Box::new(Packing { inner: Inner(retain(to)), packer: Some(packer) }), &[to])
}

/// `gzip.reader` (`zstd` 0) or `zstd.reader` (1).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_unpack_reader(from: *mut StreamObject, zstd: u8) -> *mut StreamObject {
    let source = Source { inner: Inner(retain(from)), failed: None };
    let host = match zstd {
        0 => Unpacking::Unread(Some(source)),
        _ => Unpacking::Zstd(Some(ZstdFrames::Between(Ahead { source, peeked: None })), false),
    };
    stream_over(Box::new(host), &[from])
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
}
