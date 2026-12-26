//! Every call the runtime makes into code that runs the program's: such
//! code may wait, and its task go on on another thread (decision 393).
//! Each goes through a function of this module, never inlined, which
//! `tondo asm --runtime --thread-locals` counts as one that may switch the
//! task, so that no address of a thread-local the caller took outlives it
//! unseen; the types of these pointers are called only here. Retaining,
//! hashing, comparing and visiting a value run code the compiler made that
//! counts or reads and never waits, and are called directly.

/// The program's code never runs inside an operation of a shared value,
/// which holds a pin of an epoch or a spin lock and never waits: each entry
/// here says so in debug builds and with the heap's checks, whether the
/// code then waits or not.
#[inline(always)]
fn entered() {
    crate::shared::none_pinned("the program's code runs");
}

/// Retains the counted contents of a value in place.
pub type Retain = unsafe extern "C" fn(*mut u8);

/// Releases the counted contents of a value in place, as the compiler
/// makes it for each type, or as the runtime does for its own: letting go
/// of the last reference to a join, a stream or a group waits.
#[repr(transparent)]
#[derive(Clone, Copy)]
pub struct Release(unsafe extern "C" fn(*mut u8));

impl Release {
    #[inline(never)]
    pub unsafe fn call(self, value: *mut u8) {
        entered();
        unsafe { (self.0)(value) }
    }

    /// Releases `count` values `stride` bytes apart from `first`, the
    /// elements of an array, in one call of this module.
    #[inline(never)]
    pub unsafe fn each(self, first: *mut u8, count: usize, stride: usize) {
        entered();
        for n in 0..count {
            unsafe { (self.0)(first.add(n * stride)) }
        }
    }

    /// Whether it is `release`, one of the runtime's.
    pub fn is(self, release: unsafe extern "C" fn(*mut u8)) -> bool {
        std::ptr::fn_addr_eq(self.0, release)
    }
}

/// Runs the program's code on what it is given: a cleanup with its
/// captures, a test with its value, a function C calls with its frame.
#[repr(transparent)]
#[derive(Clone, Copy)]
pub struct Run(unsafe extern "C" fn(*mut u8));

impl Run {
    /// Code of the runtime's own run the way the program's is.
    pub const fn new(run: unsafe extern "C" fn(*mut u8)) -> Run {
        Run(run)
    }

    pub fn address(self) -> usize {
        self.0 as usize
    }

    #[inline(never)]
    pub unsafe fn call(self, given: *mut u8) {
        entered();
        unsafe { (self.0)(given) }
    }
}

/// Starts a library: the compiled code hands the runtime its tables.
#[repr(transparent)]
#[derive(Clone, Copy)]
pub struct Start(unsafe extern "C" fn());

impl Start {
    #[inline(never)]
    pub unsafe fn call(self) {
        entered();
        unsafe { (self.0)() }
    }
}

/// Writes a value as text into a builder, as its `Display` does.
#[repr(transparent)]
#[derive(Clone, Copy)]
pub struct Show(unsafe extern "C" fn(*mut super::Builder, *const u8));

impl Show {
    #[inline(never)]
    pub unsafe fn call(self, builder: *mut super::Builder, value: *const u8) {
        entered();
        unsafe { (self.0)(builder, value) }
    }

    /// Writes `count` values `stride` bytes apart from `first`, the
    /// elements of an array, with `separator` between them, in one call of
    /// this module.
    #[inline(never)]
    pub unsafe fn each(
        self,
        builder: *mut super::Builder,
        first: *const u8,
        count: usize,
        stride: usize,
        separator: &[u8],
    ) {
        entered();
        for n in 0..count {
            unsafe {
                if n > 0 {
                    (*builder).extend(separator);
                }
                (self.0)(builder, first.add(n * stride))
            }
        }
    }
}

/// Writes a value as the tools show it, whatever its `Display` says.
#[repr(transparent)]
#[derive(Clone, Copy)]
pub struct View(unsafe extern "C" fn(*mut super::debugger::Viewed, *const u8));

impl View {
    #[inline(never)]
    pub unsafe fn call(self, viewed: *mut super::debugger::Viewed, value: *const u8) {
        entered();
        unsafe { (self.0)(viewed, value) }
    }
}

/// A value as a new text, as its `Display` writes it.
#[repr(transparent)]
#[derive(Clone, Copy)]
pub struct Shown(unsafe extern "C" fn(*const u8) -> *mut super::Str);

impl Shown {
    #[inline(never)]
    pub unsafe fn call(self, value: *const u8) -> *mut super::Str {
        entered();
        unsafe { (self.0)(value) }
    }
}

/// Makes the first value of a context from its captures.
#[repr(transparent)]
#[derive(Clone, Copy)]
pub struct Make(unsafe extern "C" fn(*const u8) -> *mut super::RefHeader);

impl Make {
    #[inline(never)]
    pub unsafe fn call(self, captures: *const u8) -> *mut super::RefHeader {
        entered();
        unsafe { (self.0)(captures) }
    }
}

/// Registers the contexts of a patch's code.
#[repr(transparent)]
#[derive(Clone, Copy)]
pub struct Register(unsafe extern "C" fn());

impl Register {
    #[inline(never)]
    pub unsafe fn call(self) {
        entered();
        unsafe { (self.0)() }
    }
}

/// Runs a program's `main` from its code's address, and gives its status.
#[inline(never)]
pub unsafe fn main(code: usize) -> i32 {
    entered();
    let main: unsafe extern "C" fn() -> i32 = unsafe { std::mem::transmute(code) };
    unsafe { main() }
}

/// Runs a task's body from its code's address on its captures, and writes
/// its result of `kind` to `out`, which holds `size` bytes.
#[inline(never)]
pub unsafe fn body(kind: super::tasks::ResultKind, code: usize, captures: *mut u8, out: *mut u8, size: usize) {
    entered();
    use super::tasks::ResultKind;
    unsafe {
        match kind {
            ResultKind::Nothing => {
                let f: unsafe extern "C" fn(*mut u8) = std::mem::transmute(code);
                f(captures);
            }
            ResultKind::Integer => {
                let f: unsafe extern "C" fn(*mut u8) -> u64 = std::mem::transmute(code);
                let value = f(captures).to_le_bytes();
                std::ptr::copy_nonoverlapping(value.as_ptr(), out, size.min(8));
            }
            ResultKind::Integer128 => {
                let f: unsafe extern "C" fn(*mut u8) -> u128 = std::mem::transmute(code);
                (out as *mut u128).write_unaligned(f(captures));
            }
            ResultKind::Float64 => {
                let f: unsafe extern "C" fn(*mut u8) -> f64 = std::mem::transmute(code);
                (out as *mut f64).write_unaligned(f(captures));
            }
            ResultKind::Float32 => {
                let f: unsafe extern "C" fn(*mut u8) -> f32 = std::mem::transmute(code);
                (out as *mut f32).write_unaligned(f(captures));
            }
            ResultKind::Memory => {
                let f: unsafe extern "C" fn(*mut u8, *mut u8) = std::mem::transmute(code);
                f(out, captures);
            }
            ResultKind::Vector128 => vector128(code, captures, out),
            ResultKind::Vector256 => vector256(code, captures, out),
        }
    }
}

/// A task's body whose result is a vector of 128 bits, which comes back in
/// the first vector register, as C's vectors do.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn vector128(code: usize, captures: *mut u8, out: *mut u8) {
    use std::arch::x86_64::__m128i;
    unsafe {
        let f: unsafe extern "C" fn(*mut u8) -> __m128i = std::mem::transmute(code);
        (out as *mut __m128i).write_unaligned(f(captures));
    }
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn vector128(code: usize, captures: *mut u8, out: *mut u8) {
    use std::arch::aarch64::uint8x16_t;
    unsafe {
        let f: unsafe extern "C" fn(*mut u8) -> uint8x16_t = std::mem::transmute(code);
        (out as *mut uint8x16_t).write_unaligned(f(captures));
    }
}

/// A task's body whose result is a vector of 256 bits, one register only
/// on an x64 with AVX2, where the compiler makes such code.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx")]
#[inline(never)]
unsafe fn vector256(code: usize, captures: *mut u8, out: *mut u8) {
    use std::arch::x86_64::__m256i;
    unsafe {
        let f: unsafe extern "C" fn(*mut u8) -> __m256i = std::mem::transmute(code);
        (out as *mut __m256i).write_unaligned(f(captures));
    }
}

#[cfg(not(target_arch = "x86_64"))]
unsafe fn vector256(_: usize, _: *mut u8, _: *mut u8) {
    unreachable!("a vector of 256 bits is one register only on x64")
}

/// Whether a condition the debugger compiled holds, from its code's
/// address and the addresses of the bindings it reads.
#[inline(never)]
pub unsafe fn condition(code: u64, addresses: u64) -> bool {
    entered();
    let condition: extern "C" fn(u64, u64) -> u8 = unsafe { std::mem::transmute(code as usize) };
    condition(addresses, 0) != 0
}

/// The text of an expression the debugger or a live build compiled, from
/// its code's address and the addresses of the bindings it reads.
#[inline(never)]
pub unsafe fn evaluate(code: u64, addresses: u64) -> *mut super::Str {
    entered();
    let evaluate: extern "C" fn(u64, u64) -> *mut super::Str = unsafe { std::mem::transmute(code as usize) };
    evaluate(addresses, 0)
}
