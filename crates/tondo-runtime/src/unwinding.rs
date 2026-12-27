//! Walks callee-saved registers through the runtime's own frames for a
//! dump (toolchain 7.5), from the unwind tables of the executable, ELF's
//! `.eh_frame` or Mach-O's `__unwind_info`: a task that waits is deep in
//! the runtime, whose frames hold what the program's code had in its
//! registers. Only frames with a frame pointer: others are not on the walk,
//! and a fault inside one, as the allocator's, steps out of it (`out_of`).

#![cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]

use std::sync::atomic::{AtomicUsize, Ordering};

/// The registers of a frame, by their DWARF numbers.
pub(crate) type Registers = [Option<usize>; 32];
/// What a task left as it switched out: its registers, and where it goes on.
pub(crate) type Switched = (Registers, usize);

#[cfg(target_arch = "x86_64")]
const FRAME_REGISTER: u64 = 6;
#[cfg(target_arch = "aarch64")]
const FRAME_REGISTER: u64 = 29;
/// Where the stack ends, and where the code returns to.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const STACK_AND_RETURN: (usize, usize) = (7, 16);
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const STACK_AND_RETURN: (usize, usize) = (31, 30);

/// The registers of the caller of the frame at `address`, whose frame
/// pointer is `fp`, given its own: those it saved come back from its
/// frame. Nothing is known without its tables.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn restored(address: usize, fp: usize, registers: &Registers, bounds: (usize, usize)) -> Registers {
    let (mut out, none) = (*registers, [None; 32]);
    let Some(rules) = rules_at(address - 1) else { return none };
    if rules.frame_register != FRAME_REGISTER || rules.frame_there == Some(true) {
        return none;
    }
    let frame = (fp as i64).wrapping_add(rules.frame_offset);
    for (register, rule) in rules.saved.iter().enumerate() {
        // The outermost frame's pointer is 0, and what it gives is no place.
        let at = match *rule {
            None => continue,
            Some(Saved::InFrame(offset)) => frame.wrapping_add(offset) as usize,
            Some(Saved::By(FRAME_REGISTER, offset)) => (fp as i64).wrapping_add(offset) as usize,
            Some(Saved::By(..)) => return none,
            Some(Saved::Nowhere) => {
                out[register] = None;
                continue;
            }
        };
        let inside = at >= bounds.0 && at.checked_add(8).is_some_and(|end| end <= bounds.1);
        out[register] = inside.then(|| unsafe { (at as *const usize).read_unaligned() });
    }
    out
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn restored(_: usize, _: usize, _: &Registers, _: (usize, usize)) -> Registers {
    [None; 32]
}

/// The frame pointer of the code that called what a fault stopped at `pc`, and
/// the registers a call keeps, as `callee_saved` says, as they are there: through
/// frames with no frame pointer too. Each address it returns to on the way goes
/// in `returns`, up to one that is `compiled`, and how many. None where the
/// tables do not say, as in a library's code, and on macOS, whose own say nothing
/// of a function's first instructions. It allocates nothing, as the fault may be
/// the allocator's.
#[cfg(target_os = "linux")]
pub(crate) fn out_of(
    pc: usize,
    stopped: &[usize; 32],
    bounds: (usize, usize),
    callee_saved: &[usize],
    returns: &mut [usize],
    compiled: impl Fn(usize) -> bool,
) -> Option<(usize, usize, Registers)> {
    let (stack, link) = STACK_AND_RETURN;
    let mut registers = stopped.map(Some);
    // The tables number the first eight of x86-64 in an order of their own.
    if cfg!(target_arch = "x86_64") {
        for (slot, number) in registers.iter_mut().zip([0, 2, 1, 3, 6, 7, 5, 4]) {
            *slot = Some(stopped[number]);
        }
    }
    let mut at = pc;
    for (index, slot) in returns.iter_mut().enumerate() {
        let rules = rules_at(at)?;
        let kept_at = |at: usize| {
            let inside = at >= bounds.0 && at.checked_add(8).is_some_and(|end| end <= bounds.1);
            inside.then(|| unsafe { (at as *const usize).read_unaligned() })
        };
        let by = |register: u64, offset: i64| {
            Some((*registers.get(register as usize)?)?.wrapping_add_signed(offset as isize))
        };
        let mut frame = by(rules.frame_register, rules.frame_offset)?;
        if rules.frame_there == Some(true) {
            frame = kept_at(frame)?;
        }
        // Each is further out than the one before, or the tables are not right.
        if frame > bounds.1 || registers[stack].is_some_and(|last| frame < last || index > 0 && frame == last) {
            return None;
        }
        let saved = |register: usize| match rules.saved[register] {
            Some(Saved::InFrame(offset)) => kept_at(frame.wrapping_add_signed(offset as isize)),
            // What a register of this frame holds is in the frame. At the end of a
            // function it may be the caller's again while the tables still go by it.
            Some(Saved::By(register, offset)) => {
                let base = by(register, 0).filter(|&base| Some(base) >= registers[stack] && base < frame)?;
                kept_at(base.wrapping_add_signed(offset as isize))
            }
            Some(Saved::Nowhere) => None,
            None => registers[register],
        };
        let back = saved(link)?;
        let mut kept = [None; 32];
        for &register in callee_saved {
            kept[register] = saved(register);
        }
        let pointer = saved(FRAME_REGISTER as usize);
        *slot = back;
        if compiled(back) {
            return Some((index + 1, pointer?, kept));
        }
        (kept[FRAME_REGISTER as usize], kept[stack]) = (pointer, Some(frame));
        (registers, at) = (kept, back.checked_sub(1)?);
    }
    None
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn out_of(
    _: usize,
    _: &[usize; 32],
    _: (usize, usize),
    _: &[usize],
    _: &mut [usize],
    _: impl Fn(usize) -> bool,
) -> Option<(usize, usize, Registers)> {
    None
}

/// What the tables say of a place in the code: its canonical frame
/// address, as a register and an offset, and where each saved register is. Where
/// an expression says the frame, whether it is what is `there` in memory.
#[derive(Clone, Copy)]
struct Rules {
    frame_register: u64,
    frame_offset: i64,
    frame_there: Option<bool>,
    saved: [Option<Saved>; 32],
}

/// Where a saved register is: at an offset from the frame's address, or from
/// what another register holds in the same frame; or nowhere, as it was not kept.
#[derive(Clone, Copy)]
enum Saved {
    InFrame(i64),
    By(u64, i64),
    Nowhere,
}

/// Reads the tables, from an address up to the end of what is mapped with them:
/// None past it, as a fault may have come of memory gone wrong, the tables' too.
struct Reader {
    at: usize,
    end: usize,
}

impl Reader {
    /// One at `address`, in what the program mapped to be read.
    #[cfg(target_os = "linux")]
    fn at(address: usize) -> Option<Reader> {
        let (headers, base) = own_headers();
        let mut mapped = headers.iter().filter(|h| h.p_type == libc::PT_LOAD && h.p_flags & libc::PF_R != 0);
        let end = mapped.find_map(|h| {
            let start = base.wrapping_add(h.p_vaddr as usize);
            let end = start.wrapping_add(h.p_filesz as usize);
            (start..end).contains(&address).then_some(end)
        })?;
        Some(Reader { at: address, end })
    }

    fn read<T: Copy>(&mut self) -> Option<T> {
        let next = self.at.checked_add(size_of::<T>()).filter(|&next| next <= self.end)?;
        let value = unsafe { (self.at as *const T).read_unaligned() };
        self.at = next;
        Some(value)
    }

    /// What is left of it up to `size` bytes from here on, which it goes past.
    fn part(&mut self, size: usize) -> Option<Reader> {
        let end = self.at.checked_add(size).filter(|&end| end <= self.end)?;
        let part = Reader { at: self.at, end };
        self.at = end;
        Some(part)
    }

    /// The bits of a number in LEB128, how many it wrote, and its last byte.
    fn number(&mut self) -> Option<(u64, u32, u8)> {
        let (mut value, mut shift) = (0u64, 0);
        loop {
            let byte: u8 = self.read()?;
            value |= u64::from(byte & 0x7f).checked_shl(shift)?;
            shift += 7;
            if byte & 0x80 == 0 {
                return Some((value, shift, byte));
            }
        }
    }

    fn unsigned(&mut self) -> Option<u64> {
        self.number().map(|(value, ..)| value)
    }

    fn signed(&mut self) -> Option<i64> {
        let (value, shift, last) = self.number()?;
        let sign = if shift < 64 && last & 0x40 != 0 { -1 << shift } else { 0 };
        Some(value as i64 | sign)
    }

    /// The expressions that compilers write for a function that realigns its stack,
    /// as C with vectors does: a register and an offset, and whether what they say
    /// is what memory holds there. None for any other.
    fn expression(&mut self) -> Option<(u64, i64, bool)> {
        let size = self.unsigned()? as usize;
        let mut said = self.part(size)?;
        let register @ 0x70..=0x8f = said.read::<u8>()? else { return None };
        let offset = said.signed()?;
        let there = said.at < said.end;
        if there && (said.read::<u8>()? != 0x06 || said.at < said.end) {
            return None;
        }
        Some((u64::from(register - 0x70), offset, there))
    }

    /// A pointer as `encoding` writes it, or a size without the base.
    fn pointer(&mut self, encoding: u8) -> Option<usize> {
        let place = self.at;
        let value = match encoding & 0x0f {
            0x00 | 0x04 | 0x0c => self.read::<u64>()? as usize,
            0x01 => self.unsigned()? as usize,
            0x03 => self.read::<u32>()? as usize,
            0x09 => self.signed()? as usize,
            0x0b => self.read::<i32>()? as isize as usize,
            _ => return None,
        };
        Some(if encoding & 0x70 == 0x10 { place.wrapping_add(value) } else { value })
    }
}

/// The program's own headers, as the kernel gave them, and where it was
/// loaded.
#[cfg(target_os = "linux")]
fn own_headers() -> (&'static [libc::Elf64_Phdr], usize) {
    let headers = unsafe { libc::getauxval(libc::AT_PHDR) } as usize;
    let count = unsafe { libc::getauxval(libc::AT_PHNUM) } as usize;
    let headers = unsafe { std::slice::from_raw_parts(headers as *const libc::Elf64_Phdr, count) };
    // Where the headers are in the program as it was linked: where one
    // says, or after the file's own header, in the segment that maps the
    // file's start. GNU ld writes no such header in an executable that is
    // not position-independent, as Rust's for musl on arm64 is, whose
    // segments are at their own addresses, 0x400000 on.
    let own = headers.iter().find(|h| h.p_type == libc::PT_PHDR).map(|h| h.p_vaddr as usize).or_else(|| {
        let first = headers.iter().find(|h| h.p_type == libc::PT_LOAD && h.p_offset == 0)?;
        Some(first.p_vaddr as usize + size_of::<libc::Elf64_Ehdr>())
    });
    (headers, headers.as_ptr() as usize - own.unwrap_or(size_of::<libc::Elf64_Ehdr>()))
}

/// Whether `address` is where a call in the executable's own code returns to, or
/// could be: known with no look at the loader's list (`in_code`).
#[cfg(target_os = "linux")]
pub(crate) fn in_own_code(address: usize) -> bool {
    let (headers, base) = own_headers();
    let mut code = headers.iter().filter(|h| h.p_type == libc::PT_LOAD && h.p_flags & libc::PF_X != 0);
    code.any(|h| {
        let start = base.wrapping_add(h.p_vaddr as usize);
        let inside = (start..start.wrapping_add(h.p_memsz as usize)).contains(&address);
        inside && (h.p_flags & libc::PF_R == 0 || after_a_call(address, start))
    })
}

/// The index of the unwind tables: with no bytes where they were taken out.
#[cfg(target_os = "linux")]
fn index() -> Option<Reader> {
    let (headers, base) = own_headers();
    let segment = headers.iter().find(|h| h.p_type == libc::PT_GNU_EH_FRAME)?;
    Reader::at(base.wrapping_add(segment.p_vaddr as usize))?.part(segment.p_memsz as usize)
}

/// The code of every object the program had loaded when `find_code`
/// looked, executable and libraries: where each part starts and ends, and
/// 1 where it can be read too.
static CODE: [[AtomicUsize; 3]; 256] = [const { [const { AtomicUsize::new(0) }; 3] }; 256];
/// How many parts of `CODE` hold code; none until `find_code` looked.
static CODES: AtomicUsize = AtomicUsize::new(0);
/// Looked once: a caller while another looks waits for it.
static FOUND: std::sync::Once = std::sync::Once::new();

/// Whether `address` is in the code of an object the program had loaded
/// when `find_code` looked: never looked up here, as an allocation or a
/// dump's copy may come here while the loader's lock is held, by another
/// thread or, in a copy, by none, for good.
pub(crate) fn in_code(address: usize) -> bool {
    let count = CODES.load(Ordering::Acquire);
    CODE[..count].iter().any(|[start, end, readable]| {
        let (start, end) = (start.load(Ordering::Relaxed), end.load(Ordering::Relaxed));
        let readable = readable.load(Ordering::Relaxed) == 1;
        (start..end).contains(&address) && (!readable || after_a_call(address, start))
    })
}

/// Whether `address`, in a part of code from `start` that can be read,
/// follows a call, as a return does. Only on Linux for arm64, where GNU ld
/// keeps read-only data in the segment that runs, as Debian's libraries
/// have it: most words that point there follow no call, though about 1 in
/// 64 does, whose byte before it is a `bl`'s first, 0x94 to 0x97. A part
/// that runs and cannot be read, as `--execute-only` links it, is taken
/// whole, as before (`in_code`). On x86-64 the linkers keep data apart, GNU
/// ld's `-z separate-code`, lld and tondo's own, and macOS's sections hold
/// only code: there every address in code is taken.
pub(crate) fn after_a_call(address: usize, start: usize) -> bool {
    !cfg!(all(target_os = "linux", target_arch = "aarch64")) || follows_a_call(address, start)
}

/// Whether the instruction of arm64 before `address`, in code from `start`,
/// is a call: a `bl`, a `blr`, or one that authenticates its target first,
/// `blraa`, `blrab`, `blraaz` or `blrabz`.
fn follows_a_call(address: usize, start: usize) -> bool {
    if !address.is_multiple_of(4) || address < start + 4 {
        return false;
    }
    let call = unsafe { ((address - 4) as *const u32).read() };
    call & 0xfc00_0000 == 0x9400_0000
        || call & 0xffff_fc1f == 0xd63f_0000
        || call & 0xffff_f81f == 0xd63f_081f
        || call & 0xffff_f800 == 0xd73f_0800
}

/// Keeps a part of code at `count`, if there is room.
fn keep(count: &mut usize, start: usize, end: usize, readable: bool) {
    if let Some([at, to, read]) = CODE.get(*count) {
        at.store(start, Ordering::Relaxed);
        to.store(end, Ordering::Relaxed);
        read.store(readable as usize, Ordering::Relaxed);
        *count += 1;
    }
}

/// Looks for the code of every object in the loader's list, once, in the
/// program's own course: before what samples its allocations or tracks its
/// objects, and so before a dump of a program that is watched or of a
/// debug build makes its copy. Each object's segments that run. A call
/// while another looks returns when it has: what it starts next, as a
/// profile, searches stacks with the code found. The one that looks takes
/// no lock but the loader's, and calls nothing that comes here.
///
/// A static build, with glibc or musl, loads no library: its code is its
/// own and the vDSO's, from the headers the kernel gave it. glibc's
/// `dl_iterate_phdr` there calls `__tls_get_addr`, which a static build for
/// arm64 lacks: a call to 0.
///
/// An object loaded after it looked, as an `ffi.Library` opened later, is
/// not code to `in_code`: a chain through its frames does not hold
/// (`trace::holds`), so the search of the stack takes a record above them
/// whose chain holds, or none and walks from the frame pointer. It may
/// lose the frames below them, and never takes a stray.
#[cfg(target_os = "linux")]
pub(crate) fn find_code() {
    unsafe extern "C" fn object(info: *mut libc::dl_phdr_info, _: libc::size_t, count: *mut libc::c_void) -> i32 {
        let (info, count) = unsafe { (&*info, &mut *count.cast::<usize>()) };
        if !info.dlpi_phdr.is_null() {
            let headers = unsafe { std::slice::from_raw_parts(info.dlpi_phdr, info.dlpi_phnum as usize) };
            keep_segments(count, headers, info.dlpi_addr as usize);
        }
        0
    }
    FOUND.call_once(|| {
        let mut count = 0usize;
        let (headers, base) = own_headers();
        if headers.iter().any(|h| h.p_type == libc::PT_INTERP) {
            unsafe { libc::dl_iterate_phdr(Some(object), (&raw mut count).cast()) };
        } else {
            keep_segments(&mut count, headers, base);
            let vdso = unsafe { libc::getauxval(libc::AT_SYSINFO_EHDR) } as usize;
            if vdso != 0 {
                let file = unsafe { &*(vdso as *const libc::Elf64_Ehdr) };
                let at = (vdso + file.e_phoff as usize) as *const libc::Elf64_Phdr;
                let headers = unsafe { std::slice::from_raw_parts(at, file.e_phnum as usize) };
                // Its first segment starts the file.
                let first = headers.iter().find(|h| h.p_type == libc::PT_LOAD).map_or(0, |h| h.p_vaddr as usize);
                keep_segments(&mut count, headers, vdso.wrapping_sub(first));
            }
        }
        CODES.store(count, Ordering::Release);
    });
}

/// Keeps the segments that run of an object loaded at `base`.
#[cfg(target_os = "linux")]
fn keep_segments(count: &mut usize, headers: &[libc::Elf64_Phdr], base: usize) {
    for h in headers.iter().filter(|h| h.p_type == libc::PT_LOAD && h.p_flags & libc::PF_X != 0) {
        let start = base.wrapping_add(h.p_vaddr as usize);
        keep(count, start, start + h.p_memsz as usize, h.p_flags & libc::PF_R != 0);
    }
}

/// As on Linux: each image's section of code.
#[cfg(target_os = "macos")]
pub(crate) fn find_code() {
    unsafe extern "C" {
        fn _dyld_image_count() -> u32;
        fn _dyld_get_image_header(index: u32) -> *const u8;
        fn getsectiondata(header: *const u8, segment: *const i8, section: *const i8, size: *mut u64) -> *const u8;
    }
    FOUND.call_once(|| {
        let mut count = 0usize;
        for index in 0..unsafe { _dyld_image_count() } {
            let header = unsafe { _dyld_get_image_header(index) };
            let mut size = 0;
            let at = match header.is_null() {
                true => std::ptr::null(),
                false => unsafe { getsectiondata(header, c"__TEXT".as_ptr(), c"__text".as_ptr(), &mut size) },
            };
            if !at.is_null() {
                keep(&mut count, at as usize, at as usize + size as usize, true);
            }
        }
        CODES.store(count, Ordering::Release);
    });
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn find_code() {}

/// The description of the code at `pc`: where it starts and its record.
#[cfg(target_os = "linux")]
fn described(pc: usize) -> Option<usize> {
    let mut reader = index()?;
    let index = reader.at;
    let [version, frame_encoding, count_encoding, table_encoding]: [u8; 4] = reader.read()?;
    // What linkers write: a sorted table of 32-bit offsets from the index.
    if version != 1 || table_encoding != 0x3b {
        return None;
    }
    reader.pointer(frame_encoding)?;
    let count = reader.pointer(count_encoding)?;
    let entries = reader.part(count.checked_mul(8)?)?.at as *const [i32; 2];
    if !entries.is_aligned() {
        return None;
    }
    let table = unsafe { std::slice::from_raw_parts(entries, count) };
    let target = i32::try_from(pc as i64 - index as i64).ok()?;
    let found = table.partition_point(|entry| entry[0] <= target).checked_sub(1)?;
    Some(index.wrapping_add_signed(table[found][1] as isize))
}

#[cfg(target_os = "linux")]
fn rules_at(pc: usize) -> Option<Rules> {
    let record = described(pc)?;
    recorded(Reader::at(record)?, Reader::at, pc)
}

/// What the image's compact tables say of the code at `pc`: the usual
/// frames of arm64 and x86-64 they say themselves, and the others they
/// leave to a record of `__eh_frame`.
#[cfg(target_os = "macos")]
fn rules_at(pc: usize) -> Option<Rules> {
    unsafe extern "C" {
        // The start of the image the runtime is in, executable or library.
        static __dso_handle: u8;
        fn getsectiondata(header: *const u8, segment: *const i8, section: *const i8, size: *mut u64) -> *const u8;
    }
    let header = &raw const __dso_handle;
    let section = |name: &std::ffi::CStr| {
        let mut size = 0;
        let at = unsafe { getsectiondata(header, c"__TEXT".as_ptr(), name.as_ptr(), &mut size) };
        (!at.is_null()).then_some((at as usize, at as usize + size as usize))
    };
    let encoding = compact(section(c"__unwind_info")?, u32::try_from(pc.checked_sub(header as usize)?).ok()?)?;
    let mut rules = Rules { frame_register: FRAME_REGISTER, frame_offset: 16, frame_there: None, saved: [None; 32] };
    rules.saved[FRAME_REGISTER as usize] = Some(Saved::InFrame(-16));
    match (cfg!(target_arch = "aarch64"), encoding & 0x0f00_0000) {
        // Pairs from x19 and x20 on, as it says, below the frame's record.
        (true, 0x0400_0000) => {
            let mut at = -24;
            for pair in (0..5).filter(|pair| encoding & (1 << pair) != 0) {
                for register in [19 + 2 * pair, 20 + 2 * pair] {
                    rules.saved[register] = Some(Saved::InFrame(at));
                    at -= 8;
                }
            }
        }
        // Up to five, from where it says on, each as three bits say.
        (false, 0x0100_0000) => {
            let mut at = -16 - 8 * i64::from((encoding >> 16) & 0xff);
            for slot in 0..5 {
                let register = [None, Some(3), Some(12), Some(13), Some(14), Some(15), Some(6)];
                if let Some(&Some(register)) = register.get((encoding >> (3 * slot) & 7) as usize) {
                    rules.saved[register] = Some(Saved::InFrame(at));
                }
                at += 8;
            }
        }
        (true, 0x0300_0000) | (false, 0x0400_0000) => {
            let (start, end) = section(c"__eh_frame")?;
            let reader = |at| (start..end).contains(&at).then_some(Reader { at, end });
            return recorded(reader(start + (encoding & 0x00ff_ffff) as usize)?, reader, pc);
        }
        _ => return None,
    }
    Some(rules)
}

/// The compact encoding of the function at `offset` in the image, from
/// its `__unwind_info`: an index of pages, each regular or compressed.
#[cfg(target_os = "macos")]
fn compact((info, end): (usize, usize), offset: u32) -> Option<u32> {
    let word = |at: usize| Reader { at, end }.read::<u32>();
    let half = |at: usize| Reader { at, end }.read::<u16>().map(usize::from);
    if word(info)? != 1 {
        return None;
    }
    let (common, common_count) = (info + word(info + 4)? as usize, word(info + 8)?);
    let (index, count) = (info + word(info + 20)? as usize, word(info + 24)? as usize);
    if count > (end - info) / 12 {
        return None;
    }
    // The last of `count` entries of `size` bytes from `first` on that starts at or
    // before the code, as `start` says of one.
    let last = |first: usize, size: usize, count: usize, start: &dyn Fn(usize) -> Option<u32>| {
        let mut entries = (0..count).rev().map(|i| first + size * i);
        entries.find(|&entry| start(entry).is_some_and(|start| start <= offset))
    };
    // The index's last entry only says where the code ends.
    let entry = last(index, 12, count.checked_sub(1)?, &word)?;
    let page = match word(entry + 4)? as usize {
        0 => return None,
        page => info + page,
    };
    let (entries, entry_count) = (page + half(page + 4)?, half(page + 6)?);
    match word(page)? {
        2 => word(last(entries, 8, entry_count, &word)? + 4),
        3 => {
            let start = word(entry)?;
            let from = |entry: usize| start.checked_add(word(entry)? & 0x00ff_ffff);
            let which = word(last(entries, 4, entry_count, &from)?)? >> 24;
            match which < common_count {
                true => word(common + 4 * which as usize),
                false => word(page + half(page + 8)? + 4 * (which - common_count) as usize),
            }
        }
        _ => None,
    }
}

/// The rules for the code at `pc` of the record of `.eh_frame` that `reader` is at,
/// with `reader_at` for the one that all of a kind share.
fn recorded(mut reader: Reader, reader_at: impl Fn(usize) -> Option<Reader>, pc: usize) -> Option<Rules> {
    let length = reader.read::<u32>()? as usize;
    let mut reader = reader.part(length)?;
    let common = reader.at.checked_sub(reader.read::<u32>()? as usize)?;
    let mut shared = reader_at(common)?;
    let length = shared.read::<u32>()? as usize;
    let mut shared = shared.part(length)?;
    let _id: u32 = shared.read()?;
    let _version: u8 = shared.read()?;
    let written = shared.at;
    while shared.read::<u8>()? != 0 {}
    let augmentation = unsafe { std::slice::from_raw_parts(written as *const u8, shared.at - 1 - written) };
    let code_factor = shared.unsigned()? as usize;
    let data_factor = shared.signed()?;
    let _return_register = shared.unsigned()?;
    let mut encoding = 0;
    if augmentation.first() == Some(&b'z') {
        let size = shared.unsigned()? as usize;
        let mut said = shared.part(size)?;
        for letter in &augmentation[1..] {
            match letter {
                b'R' => encoding = said.read::<u8>()?,
                b'L' => _ = said.read::<u8>()?,
                b'P' => {
                    let personality = said.read::<u8>()?;
                    said.pointer(personality)?;
                }
                _ => {}
            }
        }
    }
    let start = reader.pointer(encoding)?;
    let range = reader.pointer(encoding & 0x0f)?;
    if pc.checked_sub(start)? >= range {
        return None;
    }
    if augmentation.first() == Some(&b'z') {
        let size = reader.unsigned()? as usize;
        reader.part(size)?;
    }
    let mut rules = Rules { frame_register: u64::MAX, frame_offset: 0, frame_there: None, saved: [None; 32] };
    let mut place = start;
    run(shared, code_factor, data_factor, usize::MAX, &mut place, &mut rules, None)?;
    let initial = rules;
    place = start;
    run(reader, code_factor, data_factor, pc, &mut place, &mut rules, Some(&initial))?;
    Some(rules)
}

/// Runs the instructions of a record up to `pc`.
fn run(
    mut reader: Reader,
    code_factor: usize,
    data_factor: i64,
    pc: usize,
    place: &mut usize,
    rules: &mut Rules,
    initial: Option<&Rules>,
) -> Option<()> {
    // Compilers remember one, around a function's early end.
    let (mut remembered, mut deep) = ([*rules; 4], 0);
    let set = |rules: &mut Rules, register: u64, value: Option<Saved>| {
        if let Some(rule) = rules.saved.get_mut(register as usize) {
            *rule = value;
        }
    };
    while reader.at < reader.end {
        let instruction: u8 = reader.read()?;
        let (high, low) = (instruction >> 6, u64::from(instruction & 0x3f));
        let advance = match (high, instruction) {
            (1, _) => low as usize,
            (2, _) => {
                let offset = (reader.unsigned()? as i64).wrapping_mul(data_factor);
                set(rules, low, Some(Saved::InFrame(offset)));
                0
            }
            (3, _) => {
                set(rules, low, initial.and_then(|rules| *rules.saved.get(low as usize)?));
                0
            }
            (_, 0x00) => 0,
            (_, 0x02) => usize::from(reader.read::<u8>()?),
            (_, 0x03) => usize::from(reader.read::<u16>()?),
            (_, 0x04) => reader.read::<u32>()? as usize,
            (_, 0x05) => {
                let register = reader.unsigned()?;
                let offset = (reader.unsigned()? as i64).wrapping_mul(data_factor);
                set(rules, register, Some(Saved::InFrame(offset)));
                0
            }
            (_, 0x06) => {
                let register = reader.unsigned()?;
                set(rules, register, initial.and_then(|rules| *rules.saved.get(register as usize)?));
                0
            }
            // Not kept, and as it was.
            (_, 0x07 | 0x08) => {
                let register = reader.unsigned()?;
                set(rules, register, (instruction == 0x07).then_some(Saved::Nowhere));
                0
            }
            (_, 0x0a) => {
                *remembered.get_mut(deep)? = *rules;
                deep += 1;
                0
            }
            (_, 0x0b) => {
                deep = deep.checked_sub(1)?;
                *rules = remembered[deep];
                0
            }
            (_, 0x0c) => {
                rules.frame_register = reader.unsigned()?;
                rules.frame_offset = reader.unsigned()? as i64;
                rules.frame_there = None;
                0
            }
            // A register or an offset alone, where any expression said the frame.
            (_, 0x0d | 0x0e) if rules.frame_there.is_some() => return None,
            (_, 0x0d) => {
                rules.frame_register = reader.unsigned()?;
                0
            }
            (_, 0x0e) => {
                rules.frame_offset = reader.unsigned()? as i64;
                0
            }
            (_, 0x0f) => {
                let there;
                (rules.frame_register, rules.frame_offset, there) = reader.expression()?;
                rules.frame_there = Some(there);
                0
            }
            (_, 0x10) => {
                let register = reader.unsigned()?;
                let (by, offset, false) = reader.expression()? else { return None };
                set(rules, register, Some(Saved::By(by, offset)));
                0
            }
            (_, 0x2e) => {
                reader.unsigned()?;
                0
            }
            // What the runtime's code does not need, as other expressions: the
            // whole record says nothing then, rather than something wrong.
            _ => return None,
        };
        if advance != 0 {
            *place = place.wrapping_add(advance.wrapping_mul(code_factor));
            if *place > pc {
                return Some(());
            }
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    /// The code kept is where the program was loaded: it holds the
    /// program's entry, as the kernel says where it is, and this module's
    /// code, whether the program is position-independent or not. And it is
    /// there when `find_code` returns, to callers at once too, which wait
    /// for the one that looks.
    #[test]
    #[cfg(target_os = "linux")]
    fn the_program_s_own_code_is_kept_where_it_was_loaded() {
        let kept = |address: usize| {
            let count = super::CODES.load(std::sync::atomic::Ordering::Acquire);
            super::CODE[..count].iter().any(|[start, end, _]| {
                (start.load(std::sync::atomic::Ordering::Relaxed)..end.load(std::sync::atomic::Ordering::Relaxed))
                    .contains(&address)
            })
        };
        let entry = unsafe { libc::getauxval(libc::AT_ENTRY) } as usize;
        let own = super::find_code as fn() as usize;
        let ready = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    ready.wait();
                    super::find_code();
                    assert!(kept(entry), "the entry {entry:#x}");
                    assert!(kept(own), "find_code at {own:#x}");
                });
            }
        });
    }

    // As gcc starts and ends such a function, one that it calls, and one that says it
    // does not keep a register, then that it returns nowhere.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    std::arch::global_asm!(
        ".pushsection .text.tondo_test_realigns,\"ax\",@progbits",
        ".globl tondo_test_realigns",
        ".hidden tondo_test_realigns",
        "tondo_test_realigns:",
        ".cfi_startproc",
        "lea r10, [rsp + 8]",
        ".cfi_def_cfa 10, 0",
        "and rsp, -32",
        "push qword ptr [r10 - 8]",
        "push rbp",
        "mov rbp, rsp",
        ".cfi_escape 0x10, 6, 2, 0x76, 0", // rbp, at what rbp holds
        "push r15",
        ".cfi_escape 0x10, 15, 2, 0x76, 0x78", // r15, 8 before
        "push r10",
        ".cfi_escape 0x0f, 3, 0x76, 0x70, 0x06", // the frame, what is there 16 before
        "push rbx",
        ".cfi_escape 0x10, 3, 2, 0x76, 0x68", // rbx, 24 before
        "sub rsp, 0xe0",
        "call tondo_test_called",
        "lea rsp, [rbp - 24]",
        "pop rbx",
        "pop r10",
        ".cfi_def_cfa 10, 0",
        "pop r15",
        "pop rbp",
        "lea rsp, [r10 - 8]",
        ".cfi_def_cfa 7, 8",
        "ret",
        ".cfi_endproc",
        ".globl tondo_test_called",
        ".hidden tondo_test_called",
        "tondo_test_called:",
        ".cfi_startproc",
        "ret",
        ".cfi_endproc",
        ".globl tondo_test_forgets",
        ".hidden tondo_test_forgets",
        "tondo_test_forgets:",
        ".cfi_startproc",
        ".cfi_undefined 3", // rbx
        "nop",
        ".cfi_undefined 16", // where it returns to
        "ret",
        ".cfi_endproc",
        ".popsection",
    );

    /// C compiled for a processor with vectors, as by a compiler that a system sets
    /// to take one for granted, realigns the stack of a function that spills them:
    /// it leaves where the caller's was in a register, then in its frame, and its
    /// tables say so with expressions. A fault is stepped out of at each instruction
    /// that starts and ends such a function, mimalloc's as gcc writes it, and from one
    /// it called. Not at the last two, where the tables still go by the frame pointer
    /// and it is the caller's again: nothing is said there, rather than a frame less.
    #[test]
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    fn a_fault_steps_out_of_a_function_that_realigns_its_stack() {
        unsafe extern "C" {
            fn tondo_test_realigns();
            fn tondo_test_called();
            fn tondo_test_forgets();
        }
        // As a fault gives them; the tables number the first three so too.
        const RBX: usize = 3;
        const R10: usize = 10;
        const R15: usize = 15;
        const STACK: usize = 4;
        const FRAME: usize = 5;
        const CALLER: usize = 0xca11e4;
        struct Stopped {
            registers: [usize; 32],
            stack: [usize; 128],
        }
        impl Stopped {
            fn place(&mut self, address: usize) -> &mut usize {
                let first = self.stack.as_ptr() as usize;
                &mut self.stack[(address - first) / 8]
            }
            fn push(&mut self, value: usize) {
                self.registers[STACK] -= 8;
                *self.place(self.registers[STACK]) = value;
            }
            fn pop(&mut self, register: usize) {
                self.registers[register] = *self.place(self.registers[STACK]);
                self.registers[STACK] += 8;
            }
        }
        let mut stopped = Stopped { registers: [0; 32], stack: [0x5a5a; 128] };
        let start = stopped.stack.as_ptr() as usize;
        let bounds = (start, start + size_of_val(&stopped.stack));
        // Before the call, at a multiple of 16 that is none of 32.
        stopped.registers[STACK] = ((bounds.1 - 128) & !31) + 16;
        for (register, value) in [(RBX, 0xb), (FRAME, bounds.1 - 64), (R15, 0xf)] {
            stopped.registers[register] = value;
        }
        let called = stopped.registers;
        stopped.push(CALLER);
        // How long each instruction is, and what it does.
        type Step = (usize, fn(&mut Stopped));
        let steps: [Step; 10] = [
            (5, |s| s.registers[R10] = s.registers[STACK] + 8),
            (4, |s| s.registers[STACK] &= !31),
            (4, |s| {
                let back = *s.place(s.registers[R10] - 8);
                s.push(back)
            }),
            (1, |s| s.push(s.registers[FRAME])),
            (3, |s| s.registers[FRAME] = s.registers[STACK]),
            (2, |s| s.push(s.registers[R15])),
            (2, |s| s.push(s.registers[R10])),
            (1, |s| s.push(s.registers[RBX])),
            (7, |s| s.registers[STACK] -= 0xe0),
            (5, |s| {
                s.push(tondo_test_realigns as *const () as usize + 34);
                for register in [RBX, R10, R15] {
                    s.registers[register] = 1;
                }
            }),
        ];
        let out = |stopped: &Stopped, pc: usize| {
            let mut returns = [0; 4];
            let kept = [RBX, R15];
            let compiled = |back| back == CALLER;
            let (count, frame, registers) =
                super::out_of(pc, &stopped.registers, bounds, &kept, &mut returns, compiled)?;
            Some((returns[count - 1], count, frame, registers[RBX], registers[R15]))
        };
        let expected = |count, rbx, r15| Some((CALLER, count, called[FRAME], Some(rbx), Some(r15)));
        // What a function says it did not keep is not known, though a register holds it.
        let forgets = tondo_test_forgets as *const () as usize;
        assert_eq!(out(&stopped, forgets), Some((CALLER, 1, called[FRAME], None, Some(0xf))), "with no rbx");
        assert_eq!(out(&stopped, forgets + 1), None, "with nowhere to return to");
        let mut pc = tondo_test_realigns as *const () as usize;
        for (length, step) in steps {
            let at = pc - tondo_test_realigns as *const () as usize;
            assert_eq!(out(&stopped, pc), expected(1, 0xb, 0xf), "at {at}");
            step(&mut stopped);
            pc += length;
        }
        assert_eq!(pc, tondo_test_realigns as *const () as usize + 34);
        // What it called may use `r10`, as it does here, and says nothing of it.
        assert_eq!(out(&stopped, tondo_test_called as *const () as usize), expected(2, 0xb, 0xf), "from its call");
        // What the tables lead to is read only in the stack, whatever the registers
        // and the stack hold.
        let called = tondo_test_called as *const () as usize;
        let frame = stopped.registers[FRAME];
        for elsewhere in [0, 8, bounds.0 - 8, bounds.1 - 4, bounds.1, usize::MAX - 8] {
            stopped.registers[FRAME] = elsewhere;
            assert_eq!(out(&stopped, called), None, "with a frame pointer of {elsewhere:#x}");
            stopped.registers[FRAME] = frame;
            let kept = std::mem::replace(stopped.place(frame - 16), elsewhere);
            assert_eq!(out(&stopped, called), None, "with a frame kept at {elsewhere:#x}");
            *stopped.place(frame - 16) = kept;
        }
        assert_eq!(out(&stopped, called), expected(2, 0xb, 0xf), "as it was");
        // And once it returned, up to the end.
        stopped.registers[STACK] += 8;
        let steps: [Step; 7] = [
            (4, |s| s.registers[STACK] = s.registers[FRAME] - 24),
            (1, |s| s.pop(RBX)),
            (2, |s| s.pop(R10)),
            (2, |s| s.pop(R15)),
            (1, |s| s.pop(FRAME)),
            (4, |s| s.registers[STACK] = s.registers[R10] - 8),
            (1, |_| ()),
        ];
        for (index, (length, step)) in steps.into_iter().enumerate() {
            let known = if index < 5 { expected(1, 0xb, 0xf) } else { None };
            assert_eq!(out(&stopped, pc), known, "at {}", pc - tondo_test_realigns as *const () as usize);
            step(&mut stopped);
            pc += length;
        }
        assert_eq!(pc, called, "the end of the function");
        // The caller's may be any number: below the stack pointer it is no frame either.
        stopped.registers[FRAME] = stopped.registers[STACK] - 64;
        assert_eq!(out(&stopped, pc - 1), None, "with a frame pointer below the stack");
    }

    /// An expression says what the reader knows, whole, or nothing.
    #[test]
    fn an_expression_of_the_tables_is_a_register_and_an_offset_or_none() {
        let read = |bytes: &[u8]| {
            let at = bytes.as_ptr() as usize;
            super::Reader { at, end: at + bytes.len() }.expression()
        };
        assert_eq!(read(&[2, 0x76, 0x78]), Some((6, -8, false)));
        assert_eq!(read(&[3, 0x77, 0xc8, 0x01]), Some((7, 200, false)));
        assert_eq!(read(&[3, 0x76, 0x58, 0x06]), Some((6, -40, true)));
        for wrong in [
            &[][..],
            &[0],
            &[1, 0x76],                                  // no offset
            &[2, 0x76],                                  // ends before it says
            &[2, 0x76, 0x80],                            // an offset with no end
            &[2, 0x90, 0x00],                            // another operation
            &[3, 0x76, 0x58, 0x22],                      // and after a register
            &[4, 0x76, 0x58, 0x06, 0x06],                // more than one
            &[0xff, 0xff, 0xff, 0xff, 0x7f, 0x76, 0x58], // longer than what there is
        ] {
            assert_eq!(read(wrong), None, "{wrong:x?}");
        }
    }

    /// Where an expression says the frame, a register or an offset alone changes
    /// nothing that is known: the record says nothing then. Both together do.
    #[test]
    fn a_frame_said_by_an_expression_changes_whole_or_not_at_all() {
        let run = |said: &[u8], then: &[u8]| {
            let bytes = [&[0x0f], said, then].concat();
            let at = bytes.as_ptr() as usize;
            let reader = super::Reader { at, end: at + bytes.len() };
            let mut rules = super::Rules { frame_register: 7, frame_offset: 8, frame_there: None, saved: [None; 32] };
            super::run(reader, 1, -8, usize::MAX, &mut 0, &mut rules, None)?;
            Some((rules.frame_register, rules.frame_offset, rules.frame_there))
        };
        // What is there 16 before what rbp holds, and 16 before it.
        for (said, there) in [(&[3, 0x76, 0x70, 0x06][..], true), (&[2, 0x76, 0x70], false)] {
            assert_eq!(run(said, &[]), Some((6, -16, Some(there))));
            assert_eq!(run(said, &[0x0d, 7]), None, "a register");
            assert_eq!(run(said, &[0x0e, 16]), None, "an offset");
            assert_eq!(run(said, &[0x0c, 7, 16]), Some((7, 16, None)), "both");
            assert_eq!(run(said, &[0x0c, 7, 16, 0x0e, 8]), Some((7, 8, None)), "and then an offset");
        }
    }

    /// A return on arm64 follows a call: a `bl`, a `blr`, or one that
    /// authenticates its target. Not the start of a part of code, as
    /// nothing in the part comes before it, nor an address within an
    /// instruction, nor one past an instruction that calls nothing.
    #[test]
    fn a_return_on_arm64_follows_a_call() {
        #[repr(align(4))]
        struct Instructions([u32; 8]);
        static PART: Instructions = Instructions([
            0x9400_0010, // bl .+0x40
            0x97ff_fff0, // bl .-0x40
            0xd63f_0020, // blr x1
            0xd73f_0822, // blraa x1, x2
            0xd73f_0c22, // blrab x1, x2
            0xd63f_083f, // blraaz x1
            0xd63f_0c3f, // blrabz x1
            0xd503_201f, // nop
        ]);
        let start = PART.0.as_ptr() as usize;
        let past = |index: usize| super::follows_a_call(start + 4 * (index + 1), start);
        assert!((0..7).all(past), "the return of each call");
        assert!(!past(7), "past a nop");
        assert!(!super::follows_a_call(start, start), "the part's start");
        assert!(!super::follows_a_call(start + 6, start), "within an instruction");
    }
}
