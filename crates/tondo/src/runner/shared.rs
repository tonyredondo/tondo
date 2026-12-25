//! What the runner and the process of a test give each other in memory, under
//! `--schedules all` (testing 8.10): the choices of an order, and what the
//! run did. Nothing in it waits for a disk, and what the run said is there
//! however its process ends.

use std::fs::File;
use std::io::Result;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, MetadataExt};

/// Memory that the processes the runner starts meanwhile inherit, by its
/// descriptor.
pub(super) struct Shared(File);

impl Shared {
    fn holding(text: &str) -> Result<Self> {
        let file = memory()?;
        file.write_all_at(text.as_bytes(), 0)?;
        Ok(Self(file))
    }

    /// How the variables of the process name it: its descriptor, and which
    /// file that is, as a program that the test starts has the variable too,
    /// and another file there.
    fn name(&self) -> Result<String> {
        let file = self.0.metadata()?;
        Ok(format!("fd:{}:{}:{}", self.0.as_raw_fd(), file.dev(), file.ino()))
    }

    /// The whole lines in it: a process killed in the middle of one leaves a
    /// part. None when no process took it.
    fn lines(&self) -> Option<String> {
        let mut bytes = vec![0; self.0.metadata().ok()?.len() as usize];
        self.0.read_exact_at(&mut bytes, 0).ok()?;
        if bytes.is_empty() {
            return None;
        }
        bytes.truncate(bytes.iter().position(|&byte| byte == 0).unwrap_or(bytes.len()));
        bytes.truncate(bytes.iter().rposition(|&byte| byte == b'\n').map_or(0, |at| at + 1));
        String::from_utf8(bytes).ok()
    }
}

/// A file of no directory that a child inherits: in memory, or where the
/// system has none so, a temporary one, which is written there later.
fn memory() -> Result<File> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::FromRawFd;
        let descriptor = unsafe { libc::memfd_create(c"tondo-order".as_ptr(), 0) };
        if descriptor >= 0 {
            return Ok(unsafe { File::from_raw_fd(descriptor) });
        }
    }
    let path = std::env::temp_dir().join(format!("tondo-orders-{}", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let file = File::options().read(true).write(true).create_new(true).open(&path)?;
    std::fs::remove_file(&path)?;
    match unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFD, 0) } {
        -1 => Err(std::io::Error::last_os_error()),
        _ => Ok(file),
    }
}

/// An order for the process of a test to run: its choices, and what it says
/// it did.
pub(super) struct Ordered {
    choices: Shared,
    did: Shared,
}

impl Ordered {
    pub(super) fn new(choices: &str) -> Result<Self> {
        Ok(Self { choices: Shared::holding(choices)?, did: Shared::holding("")? })
    }

    /// The variables that give it to the process.
    pub(super) fn environment(&self) -> Result<[(&'static str, String); 2]> {
        Ok([("TONDO_RT_ORDER", self.choices.name()?), ("TONDO_RT_ORDER_OUT", self.did.name()?)])
    }

    /// What the run did, a line for each thing; none when the process did not
    /// come to run it.
    pub(super) fn did(&self) -> Option<String> {
        self.did.lines()
    }
}

#[cfg(test)]
mod tests {
    use super::Shared;

    /// What a process killed as it wrote leaves: a line cut, or the end of
    /// one written before its middle.
    #[test]
    fn only_whole_lines_are_read() {
        let read = |text: &str| Shared::holding(text).unwrap().lines();
        assert_eq!(read(""), None);
        assert_eq!(read("\0\0"), Some(String::new()));
        assert_eq!(read("s 1\nt 2\n\0\0"), Some("s 1\nt 2\n".into()));
        assert_eq!(read("s 1\nt 2"), Some("s 1\n".into()));
        assert_eq!(read("s 1\nt \0\0 2\n\0"), Some("s 1\n".into()));
    }
}
