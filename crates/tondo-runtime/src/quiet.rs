//! Writes to a reader that may be gone and that the program does not end for:
//! the input of a process, a FIFO, and the errors, for what the runtime itself
//! says there.

use std::io::Result;

/// Does `write`, which writes to `fd` alone: with nobody to read it, it fails
/// with `BrokenPipe` and raises no `SIGPIPE`, which would end the program, as
/// Go's writes to any file but the standard output and error do. Linux has no
/// flag for that but a socket's, so the thread blocks the signal for the write
/// and takes back the one the write raised.
#[cfg(not(target_os = "macos"))]
pub(crate) fn quietly<T>(_fd: i32, write: impl FnOnce() -> Result<T>) -> Result<T> {
    unsafe {
        let mut only: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut only);
        libc::sigaddset(&mut only, libc::SIGPIPE);
        // One already pending is the program's, and stays.
        let mut pending: libc::sigset_t = std::mem::zeroed();
        libc::sigpending(&mut pending);
        let was_pending = libc::sigismember(&pending, libc::SIGPIPE) == 1;
        let mut before: libc::sigset_t = std::mem::zeroed();
        libc::pthread_sigmask(libc::SIG_BLOCK, &only, &mut before);
        let written = write();
        if !was_pending && written.as_ref().is_err_and(|error| error.kind() == std::io::ErrorKind::BrokenPipe) {
            let now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
            libc::sigtimedwait(&only, std::ptr::null_mut(), &now);
        }
        libc::pthread_sigmask(libc::SIG_SETMASK, &before, std::ptr::null_mut());
        written
    }
}

/// macOS sends the signal to the process, whose other threads would take it, and
/// lets what `fd` is of raise none: a pipe or a FIFO as a socket. That is put back
/// after the write, as other descriptors, and other processes, may share it: the
/// standard error does.
#[cfg(target_os = "macos")]
pub(crate) fn quietly<T>(fd: i32, write: impl FnOnce() -> Result<T>) -> Result<T> {
    let raises = unsafe { libc::fcntl(fd, libc::F_GETNOSIGPIPE) } == 0;
    if raises && unsafe { libc::fcntl(fd, libc::F_SETNOSIGPIPE, 1) } == -1 {
        return Err(std::io::Error::last_os_error());
    }
    let written = write();
    if raises {
        unsafe { libc::fcntl(fd, libc::F_SETNOSIGPIPE, 0) };
    }
    written
}
