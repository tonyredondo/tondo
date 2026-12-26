//! Boxes (docs/refactor.md, phase 5): the indirection the compiler inserts where
//! a recursive type contains itself.

use super::*;

/// Header of a box: the indirection the compiler inserts where a recursive
/// type contains itself. The value follows the header.
#[repr(C)]
pub struct BoxHeader {
    rc: AtomicUsize,
    size: usize,
}

pub(crate) const BOX_HEADER: usize = std::mem::size_of::<BoxHeader>();

pub(crate) fn box_layout(size: usize) -> Layout {
    Layout::from_size_align(BOX_HEADER + size, 8).expect("box too large")
}

/// Allocates a box with refcount 1; the caller initializes the value.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_box_new(size: usize) -> *mut BoxHeader {
    let layout = box_layout(size);
    unsafe {
        let ptr = alloc(layout) as *mut BoxHeader;
        if ptr.is_null() {
            handle_alloc_error(layout);
        }
        ptr.write(BoxHeader { rc: AtomicUsize::new(1), size });
        LIVE_OBJECTS.made();
        ptr
    }
}

/// A box of `size` bytes in the region, whose count says so.
pub(crate) unsafe fn box_in(region: *mut super::regions::Region, size: usize) -> *mut BoxHeader {
    unsafe {
        let ptr = super::regions::tondo_rt_region_alloc(region, BOX_HEADER + size) as *mut BoxHeader;
        ptr.write(BoxHeader { rc: AtomicUsize::new(super::regions::LAST_IN_REGION), size });
        ptr
    }
}

pub(crate) fn box_value(b: *mut BoxHeader) -> *mut u8 {
    unsafe { (b as *mut u8).add(BOX_HEADER) }
}

/// Whether the box of the value at `value` has one holder.
pub(crate) unsafe fn alone(value: usize) -> bool {
    super::regions::only(unsafe { &(*((value - BOX_HEADER) as *const BoxHeader)).rc })
}

/// The value of a box, for the cycle collector.
pub(crate) fn box_payload(b: *mut u8) -> *mut u8 {
    box_value(b as *mut BoxHeader)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_box_retain(b: *mut BoxHeader) {
    if !b.is_null() {
        unsafe { (*b).rc.fetch_add(1, Ordering::Relaxed) };
    }
}

/// Releases a box; the last release releases the value's contents and frees it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_box_release(b: *mut BoxHeader, release: Option<Release>) {
    if b.is_null() {
        return;
    }
    match dropped(unsafe { &(*b).rc }) {
        1 => {
            fence(Ordering::Acquire);
            if let Some(release) = release {
                unsafe { release.call(box_value(b)) };
            }
            unsafe { free(b) }
        }
        0 => runtime_fault("box released after it was freed"),
        _ => {}
    }
}

/// Releases the box `b` as a release in a loop does: gives it back when its
/// value is to be let go of, which the caller does, and none when references
/// are left. `held`, the box that the caller took this one from, or none, is
/// freed: its value was let go of but for this box.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_box_next(held: *mut BoxHeader, b: *mut BoxHeader) -> *mut BoxHeader {
    if !held.is_null() {
        unsafe { free(held) };
    }
    match dropped(unsafe { &(*b).rc }) {
        1 => {
            fence(Ordering::Acquire);
            b
        }
        0 => runtime_fault("box released after it was freed"),
        _ => std::ptr::null_mut(),
    }
}

/// Frees the last box of a release in a loop, whose value was let go of.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_box_free(held: *mut BoxHeader) {
    unsafe { free(held) }
}

/// Frees a box whose value was let go of.
unsafe fn free(b: *mut BoxHeader) {
    LIVE_OBJECTS.gone();
    unsafe { dealloc(b as *mut u8, box_layout((*b).size)) }
}

/// Makes the box stored in `slot` unique before a write through it: a shared
/// box is replaced by a copy whose counted contents are retained.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_box_unique(
    slot: *mut *mut BoxHeader,
    retain: Option<Retain>,
    release: Option<Release>,
) {
    unsafe {
        let old = *slot;
        if super::regions::only(&(*old).rc) {
            return;
        }
        let size = (*old).size;
        let new = tondo_rt_box_new(size);
        std::ptr::copy_nonoverlapping(box_value(old), box_value(new), size);
        if let Some(retain) = retain {
            retain(box_value(new));
        }
        tondo_rt_box_release(old, release);
        *slot = new;
    }
}
