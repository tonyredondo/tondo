//! What the runner and the process of a test give each other in memory, under
//! `--schedules all` (testing 8.10): the choices of an order, and what the
//! run did. Nothing in it waits for a disk, and what the run said is there
//! however its process ends.

use std::fs::{File, Metadata};
use std::io::Result;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};

/// Memory that another process opens by its path. No process inherits it: the
/// command of an `--exec` may close what it does, and the programs that the
/// test starts are not to have it.
struct Shared {
    file: File,
    path: PathBuf,
}

/// Which file it is, as another may have its path later.
fn identity(found: &Metadata) -> String {
    format!("{}:{}", found.dev(), found.ino())
}

impl Shared {
    fn holding(text: &str) -> Result<Self> {
        let shared = memory()?;
        shared.file.write_all_at(text.as_bytes(), 0)?;
        Ok(shared)
    }

    /// How the variables of the process name it.
    fn name(&self) -> Result<String> {
        Ok(format!("{}:{}", identity(&self.file.metadata()?), self.path.display()))
    }

    /// The whole lines in it: a process killed in the middle of one leaves a
    /// part. None when no process took it.
    fn lines(&self) -> Option<String> {
        let mut bytes = vec![0; self.file.metadata().ok()?.len() as usize];
        self.file.read_exact_at(&mut bytes, 0).ok()?;
        if bytes.is_empty() {
            return None;
        }
        bytes.truncate(bytes.iter().position(|&byte| byte == 0).unwrap_or(bytes.len()));
        bytes.truncate(bytes.iter().rposition(|&byte| byte == b'\n').map_or(0, |at| at + 1));
        String::from_utf8(bytes).ok()
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        // The other goes with its descriptor.
        if !self.path.starts_with("/proc") {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// A file in memory, or where the system has none so, a temporary one, which
/// is written there later.
fn memory() -> Result<Shared> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::{AsRawFd, FromRawFd};
        let descriptor = unsafe { libc::memfd_create(c"tondo-order".as_ptr(), libc::MFD_CLOEXEC) };
        if descriptor >= 0 {
            let file = unsafe { File::from_raw_fd(descriptor) };
            let path = PathBuf::from(format!("/proc/{}/fd/{}", std::process::id(), file.as_raw_fd()));
            if path.exists() {
                return Ok(Shared { file, path });
            }
        }
    }
    static MADE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let made = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // Whole, as the test starts in its package's directory.
    let path = std::path::absolute(std::env::temp_dir())?.join(format!("tondo-order-{}-{made}", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let mut options = File::options();
    std::os::unix::fs::OpenOptionsExt::mode(options.read(true).write(true).create_new(true), 0o600);
    Ok(Shared { file: options.open(&path)?, path })
}

/// An order for the process of a test to run: its choices, and what it says
/// it did.
pub(super) struct Ordered {
    choices: Shared,
    did: Shared,
    executable: String,
}

impl Ordered {
    /// For the process of `executable`, and not for one that starts it.
    pub(super) fn new(choices: &str, executable: &Path) -> Result<Self> {
        let executable = identity(&executable.metadata()?);
        Ok(Self { choices: Shared::holding(choices)?, did: Shared::holding("")?, executable })
    }

    /// The variables that give it to the process.
    pub(super) fn environment(&self) -> Result<[(&'static str, String); 2]> {
        let did = format!("{}:{}", self.executable, self.did.name()?);
        Ok([("TONDO_RT_ORDER", format!("in:{}", self.choices.name()?)), ("TONDO_RT_ORDER_OUT", did)])
    }

    /// What the run did, a line for each thing; none when no process of the
    /// test took the order, and what ran is not known.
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
