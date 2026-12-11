//! Every call the runtime makes through a pointer to its own code that may
//! switch the task out of its thread (decision 397): a stream's host, which
//! may be the program's reader or writer; a turn of the HTTP runtime's
//! futures; what the epoch of the shared values lets go of; and the work a
//! debugger has a held task do, which shows the program's values. Each
//! goes through a function here, never inlined, which the thread-local
//! check takes for one that may switch, as it does `compiled`'s: an address
//! of a thread-local kept across one is one it finds. A function whose
//! address the runtime takes and that may switch is one the check refuses,
//! unless its `ALLOWED_TAKEN` names how it is called.

use crate::io::Host;
use crate::tasks::Turned;

#[inline(never)]
pub(crate) fn read(host: &mut dyn Host, buffer: &mut [u8]) -> std::io::Result<usize> {
    host.read(buffer)
}

#[inline(never)]
pub(crate) fn write(host: &mut dyn Host, data: &[u8]) -> std::io::Result<()> {
    host.write(data)
}

#[inline(never)]
pub(crate) fn flush(host: &mut dyn Host) -> std::io::Result<()> {
    host.flush()
}

#[inline(never)]
pub(crate) fn finish(host: &mut dyn Host) -> std::io::Result<()> {
    host.finish()
}

#[inline(never)]
pub(crate) fn turn(turned: std::sync::Arc<dyn Turned>) {
    turned.turn()
}

/// Runs boxed work: what an epoch lets go of, or what a debugger asks of a
/// held task.
#[inline(never)]
pub(crate) fn run<F: FnOnce() + ?Sized>(work: Box<F>) {
    work()
}

/// A binding's text, as a debugger's expression reads it.
#[inline(never)]
pub(crate) fn read_binding(read: &dyn Fn(&str) -> Result<String, String>, name: &str) -> Result<String, String> {
    read(name)
}

/// A value's text, which a debugger shows.
#[inline(never)]
pub(crate) fn text(text: &mut dyn FnMut() -> String) -> String {
    text()
}

/// The text of a value at a path, which a debugger shows.
#[inline(never)]
pub(crate) fn value(value: &mut dyn FnMut(&str) -> Option<String>, path: &str) -> Option<String> {
    value(path)
}

/// Lets go of a native object's value, which may hold the program's.
#[inline(never)]
pub(crate) unsafe fn drop_native(
    drop: unsafe fn(*mut crate::native::NativeObject, bool),
    object: *mut crate::native::NativeObject,
    free: bool,
) {
    unsafe { drop(object, free) }
}
