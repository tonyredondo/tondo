//! The sockets of the tools: the one a program listens on, and one for each tool that came.

use std::io::{Error, ErrorKind, Read, Result, Write};
use std::mem::ManuallyDrop;
use std::os::fd::{AsFd, AsRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::Arc;

/// A socket for the tools. The program may close its number, as a daemon closes all that it
/// did not open, and then has it for a file of its own: each use first looks at what is
/// there, and its end closes nothing of the program's.
pub(crate) struct Socket<S: AsRawFd> {
    socket: ManuallyDrop<S>,
    is: Option<(libc::dev_t, libc::ino_t)>,
}

/// What the system has at `number`.
fn which(number: RawFd) -> Option<(libc::dev_t, libc::ino_t)> {
    let mut found: libc::stat = unsafe { std::mem::zeroed() };
    (unsafe { libc::fstat(number, &mut found) } == 0).then_some((found.st_dev, found.st_ino))
}

impl<S: AsFd + AsRawFd + From<OwnedFd>> Socket<S> {
    /// Never at 0, 1 or 2, which a daemon closes too and opens again.
    pub(super) fn new(socket: S) -> Result<Socket<S>> {
        let socket = match socket.as_raw_fd() {
            0..=2 => S::from(socket.as_fd().try_clone_to_owned()?),
            _ => socket,
        };
        // macOS numbers a socket as it is first looked at, from 0 as it starts, and once more
        // one that has 0: a second look gives the number that stays.
        let is = which(socket.as_raw_fd()).and(which(socket.as_raw_fd()));
        Ok(Socket { socket: ManuallyDrop::new(socket), is })
    }
}

impl<S: AsRawFd> Socket<S> {
    /// The socket, unless its number is another's by now.
    pub(super) fn get(&self) -> Result<&S> {
        match which(self.socket.as_raw_fd()) {
            is if is.is_some() && is == self.is => Ok(&self.socket),
            _ => Err(Error::new(ErrorKind::NotConnected, "the program closed the socket")),
        }
    }
}

impl<S: AsRawFd> AsRawFd for Socket<S> {
    fn as_raw_fd(&self) -> RawFd {
        self.socket.as_raw_fd()
    }
}

impl<S: AsRawFd> Drop for Socket<S> {
    fn drop(&mut self) {
        if self.get().is_ok() {
            unsafe { ManuallyDrop::drop(&mut self.socket) };
        }
    }
}

/// The connection of a tool, which whoever tells it something keeps too.
#[derive(Clone)]
pub(crate) struct Tool(Arc<Socket<UnixStream>>);

impl Tool {
    pub(crate) fn new(stream: UnixStream) -> Result<Tool> {
        Ok(Tool(Arc::new(Socket::new(stream)?)))
    }

    pub(crate) fn is(&self, other: &Tool) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// Whether its number is its own yet.
    pub(super) fn is_there(&self) -> bool {
        self.0.get().is_ok()
    }

    /// Whether a write waits for the tool to have room for it.
    pub(super) fn waits(&self, waits: bool) {
        let _ = self.0.get().and_then(|stream| stream.set_nonblocking(!waits));
    }

    /// Ends the connection, whoever keeps it.
    pub(super) fn end(&self) {
        let _ = self.0.get().and_then(|stream| stream.shutdown(std::net::Shutdown::Both));
    }
}

impl AsRawFd for Tool {
    fn as_raw_fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }
}

impl Read for Tool {
    fn read(&mut self, buffer: &mut [u8]) -> Result<usize> {
        self.0.get()?.read(buffer)
    }
}

impl Write for Tool {
    fn write(&mut self, bytes: &[u8]) -> Result<usize> {
        self.0.get()?.write(bytes)
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}
