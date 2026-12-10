//! A text's layout, as the runtime makes it and as the code generator, the
//! reader of cores (`cores.rs`) and, through the runtime, the debugger and
//! the dumps read it. The compiler reads this file too, by `#[path]`: a
//! change to a text's layout is made here, where every reader sees it.
//!
//! A text is a word. With its sign set it is a short text: one to
//! `SHORT_MAX` bytes in its low bytes, the first lowest, and its length at
//! `SHORT_LENGTH_AT`. Otherwise it is the address of a header of three
//! words, its count of references, its length in bytes and its room, with
//! its bytes after it. The count says which text it is: `IMMORTAL` for a
//! literal, a text the runtime keeps, one made in a frame, with room for
//! `FRAMED_ROOM` bytes, and one put in place before a loop, a short text's
//! word as its bytes; from one, below `MARKS`, for one of the heap; with
//! `REGION` for one of a region; with `PIECE`, its sign, for a piece of a
//! block of the heap, and `PIECE_IN_REGION` for one of a region's room of
//! pieces.

/// Where a text's header keeps its count, its length and its room, and
/// where its bytes start, after the header.
pub const COUNT: usize = 0;
pub const LENGTH: usize = 8;
pub const ROOM: usize = 16;
pub const BYTES: usize = 24;

/// The count of a text that nothing frees and nothing changes in place.
pub const IMMORTAL: usize = usize::MAX;
/// The lowest mark of a count: below it, a count is the references to a
/// value of the heap.
pub const MARKS: usize = 1 << 60;
/// The mark of the count of a value of a region, a text or another.
pub const REGION: usize = 1 << 61;
/// The count of the last reference to a value of a region.
pub const LAST_IN_REGION: usize = REGION | 1;
/// The count of a piece of a room of pieces of a region.
pub const PIECE_IN_REGION: usize = LAST_IN_REGION | MARKS;
/// The mark of the count of a piece of a block of the heap, its sign, beside
/// how far before the piece the block starts.
pub const PIECE: usize = 1 << 63;

/// The mark of a short text, its sign, which no address a program is given
/// has; the most bytes it holds; where its length is, in the top byte with
/// the mark; and its bytes, the rest of the word.
pub const SHORT: usize = 1 << 63;
pub const SHORT_MAX: usize = 7;
pub const SHORT_LENGTH_AT: u32 = 56;
pub const SHORT_LENGTH: usize = 0x7f;
pub const SHORT_BYTES: usize = (1 << SHORT_LENGTH_AT) - 1;

/// The bytes a frame keeps for a text made there, after its header.
pub const FRAMED_ROOM: usize = 56;

/// Whether a text's word is a short text.
#[inline(always)]
pub const fn is_short(word: usize) -> bool {
    (word as isize) < 0
}

/// The length of a short text, from its word.
#[inline(always)]
pub const fn short_length(word: usize) -> usize {
    word >> SHORT_LENGTH_AT & SHORT_LENGTH
}

/// The word of a short text of these bytes, one to `SHORT_MAX` of them.
pub fn short_word(bytes: &[u8]) -> Option<usize> {
    if bytes.is_empty() || bytes.len() > SHORT_MAX {
        return None;
    }
    let low = bytes.iter().enumerate().fold(0, |word, (at, &byte)| word | (byte as usize) << (8 * at));
    Some(SHORT | bytes.len() << SHORT_LENGTH_AT | low)
}

/// The bytes of a short text, from its word.
pub fn short_bytes_of(word: usize) -> Vec<u8> {
    word.to_le_bytes()[..short_length(word).min(SHORT_MAX)].to_vec()
}

// A short text's bytes are read where its word is, the lowest first; its
// marks are those of a word of 64 bits.
const _: () = assert!(cfg!(target_endian = "little") && usize::BITS == 64);
