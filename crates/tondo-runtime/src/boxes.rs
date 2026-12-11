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
            LIVE_OBJECTS.gone();
            unsafe { dealloc(b as *mut u8, box_layout((*b).size)) }
        }
        0 => runtime_fault("box released after it was freed"),
        _ => {}
    }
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
