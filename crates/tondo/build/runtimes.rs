//! What makes a runtime, besides its source, and where the runtimes built are
//! kept: `build.rs` keeps each by a key of what makes it, beside what cargo
//! builds in this tree and in the user's cache, where every other tree takes
//! it from. In a module of its own, which the tests of `tests/runtimes.rs`
//! compile too, as nothing tests a build script.

use std::ffi::{OsStr, OsString};
use std::fs::{File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime};

/// The variables of the environment that change what the runtime's build
/// makes: the C compilers and their flags, which the `cc` crate reads,
/// Rust's flags and cargo's profiles, and Apple's deployment target and SDK.
pub fn shapes(name: &str) -> bool {
    let prefixes = [
        "CC",
        "CFLAGS",
        "CXX",
        "AR",
        "TARGET_",
        "HOST_",
        "RUSTFLAGS",
        "LIBSQLITE3",
        "MACOSX_",
        "SDKROOT",
        "CARGO_BUILD_RUSTFLAGS",
        "CARGO_PROFILE_RELEASE_",
        "CARGO_TARGET_",
    ];
    // Where cargo builds is each tree's.
    !matches!(name, "CARGO_TARGET_DIR" | "CARGO_TARGET_TMPDIR")
        && prefixes.iter().any(|prefix| name.starts_with(prefix))
}

/// The files that configure cargo for a build in `dir`: those of the
/// directories above it, and that of cargo's home. They may give flags,
/// profiles, a linker and other sources of the dependencies.
pub fn configurations(dir: &Path, cargo_home: &Path) -> Vec<PathBuf> {
    let mut places: Vec<PathBuf> = dir.ancestors().map(|dir| dir.join(".cargo")).collect();
    if !places.iter().any(|place| place == cargo_home) {
        places.push(cargo_home.to_path_buf());
    }
    let files = places.iter().flat_map(|place| ["config.toml", "config"].map(|name| place.join(name)));
    files.filter(|path| path.is_file()).collect()
}

/// Cargo's home, whose path the runtime holds: a panic in a dependency says
/// the file it is in.
pub fn cargo_home() -> PathBuf {
    let home = || PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cargo");
    std::env::var_os("CARGO_HOME").map_or_else(home, PathBuf::from)
}

/// What tells a C compiler from another, given as the `cc` crate takes it, a
/// program with arguments perhaps: the version it says, and, of a script
/// that runs one, its text.
pub fn compiler(command: &str) -> Vec<u8> {
    let mut words = command.split_whitespace();
    let Some(program) = words.next() else { return Vec::new() };
    let said = Command::new(program).args(words).arg("--version").output();
    let mut told = said.map(|output| output.stdout).unwrap_or_default();
    let text = found(program).and_then(|path| std::fs::read(path).ok()).filter(|text| text.starts_with(b"#!"));
    told.extend(text.unwrap_or_default());
    told
}

/// The file of `program`: itself, or the first of that name on `PATH`.
pub fn found(program: impl AsRef<OsStr>) -> Option<PathBuf> {
    let program = Path::new(program.as_ref());
    if program.components().count() > 1 {
        return program.is_file().then(|| program.to_path_buf());
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|dir| dir.join(program)).find(|file| file.is_file())
}

/// What a kept runtime has: the archive; its allocator as a library links it,
/// `OWN` where the archive's own serves; and the native libraries it needs as
/// linker arguments. None is ever empty, as a disk that lost its power may
/// leave a file.
pub const LIBRARY: &str = "libtondo_runtime.a";
pub const ALLOCATOR: &str = "libtondo_allocator.a";
pub const LINK_ARGS: &str = "link-args.txt";
const PARTS: [&str; 3] = [LIBRARY, ALLOCATOR, LINK_ARGS];
/// An archive with nothing in it.
pub const OWN: &[u8] = b"!<arch>\n";

/// Makes `entry` of the runtime in `library`, whole or not at all: written
/// aside, on the disk, and then named. One that is there already stays, if it
/// is whole. `bring` copies the archive or links it.
fn place(
    entry: &Path,
    library: &Path,
    allocator: &[u8],
    link_args: &str,
    bring: fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let name = entry.file_name().unwrap_or_default().to_string_lossy();
    let aside = entry.with_file_name(format!(".{name}.{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&aside);
    let written = std::fs::create_dir_all(&aside)
        .and_then(|()| bring(library, &aside.join(LIBRARY)))
        .and_then(|()| std::fs::write(aside.join(ALLOCATOR), allocator))
        .and_then(|()| std::fs::write(aside.join(LINK_ARGS), link_args))
        .and_then(|()| PARTS.iter().try_for_each(|part| File::open(aside.join(part))?.sync_all()))
        .and_then(|()| {
            if !whole(entry) {
                let _ = std::fs::remove_dir_all(entry);
            }
            std::fs::rename(&aside, entry).or_else(|e| if whole(entry) { Ok(()) } else { Err(e) })
        });
    let _ = std::fs::remove_dir_all(&aside);
    written
}

/// The same file under another name, or a copy on another disk.
fn link(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::hard_link(from, to).or_else(|_| copy(from, to))
}

fn copy(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::copy(from, to).map(drop)
}

/// Whether `entry` has a runtime, whole.
pub fn whole(entry: &Path) -> bool {
    PARTS.iter().all(|part| std::fs::metadata(entry.join(part)).is_ok_and(|file| file.is_file() && file.len() > 0))
}

/// Keeps in `entry` what cargo has just built at `library`, which its next
/// build writes over, with its allocator for libraries.
pub fn keep(entry: &Path, library: &Path, allocator: &[u8], link_args: &str) -> io::Result<()> {
    place(entry, library, allocator, link_args, copy)?;
    only(entry);
    Ok(())
}

/// Lets go of what an earlier key of the same target and way left beside
/// `entry`, in this tree.
fn only(entry: &Path) {
    let name = entry.file_name().unwrap_or_default().to_string_lossy();
    let same = &name[..name.rfind('.').map_or(0, |at| at + 1)];
    for other in std::fs::read_dir(entry.parent().unwrap()).into_iter().flatten().flatten() {
        let other_name = other.file_name().to_string_lossy().into_owned();
        if other_name.starts_with(same) && other_name != name {
            let _ = std::fs::remove_dir_all(other.path());
        }
    }
}

/// The runtimes every tree of this user shares, a directory for each key, in
/// `runtime-builds` of the cache that `tondo clean` empties. Whatever fails
/// here, as in a home that cannot be written, only makes a tree build its own.
pub struct Shared(PathBuf);

/// How many of the shared runtimes stay, and how long one that no build takes.
const KEPT: usize = 40;
const UNUSED: Duration = Duration::from_secs(14 * 24 * 60 * 60);

/// Where they are, in the user's cache as `tondo` finds it: by a variable that
/// gives a whole path.
pub fn users(said: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let set = |name| said(name).map(PathBuf::from).filter(|path| path.is_absolute());
    let cache = set("XDG_CACHE_HOME").or_else(|| set("HOME").map(|home| home.join(".cache")))?;
    Some(cache.join("tondo/runtime-builds"))
}

impl Shared {
    pub fn of_user() -> Option<Shared> {
        Shared::at(&users(|name| std::env::var_os(name))?)
    }

    pub fn at(dir: &Path) -> Option<Shared> {
        std::fs::create_dir_all(dir).ok()?;
        Some(Shared(dir.to_path_buf()))
    }

    /// Holds the runtime `name` for one build at a time: another that wants
    /// the same waits here and then takes it. Not for longer than `patience`,
    /// as the build that holds it may be stopped: then both build it.
    pub fn lock(&self, name: &str, patience: Duration) -> Option<File> {
        let path = self.0.join(format!(".{name}.lock"));
        let file = File::options().create(true).truncate(false).write(true).open(path).ok()?;
        let since = Instant::now();
        while let Err(held) = file.try_lock() {
            // A disk without locks says so at once.
            if matches!(held, TryLockError::Error(_)) || since.elapsed() >= patience {
                return None;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = file.set_modified(SystemTime::now());
        Some(file)
    }

    /// Makes `own` of the shared runtime of its name, if there is one, whole.
    pub fn take(&self, own: &Path) -> bool {
        let entry = self.0.join(own.file_name().unwrap_or_default());
        if !whole(&entry) {
            return false;
        }
        let Ok(link_args) = std::fs::read_to_string(entry.join(LINK_ARGS)) else { return false };
        let Ok(allocator) = std::fs::read(entry.join(ALLOCATOR)) else { return false };
        if place(own, &entry.join(LIBRARY), &allocator, &link_args, link).is_err() {
            return false;
        }
        only(own);
        // It was used now: the least used go first.
        let _ = File::open(&entry).and_then(|dir| dir.set_modified(SystemTime::now()));
        true
    }

    /// Shares `own`, just built, unless it holds one of `paths`, those of its
    /// tree: it is not what another tree would build.
    pub fn leave(&self, own: &Path, paths: &[&Path]) {
        let Ok(bytes) = std::fs::read(own.join(LIBRARY)) else { return };
        let Ok(allocator) = std::fs::read(own.join(ALLOCATOR)) else { return };
        let Ok(link_args) = std::fs::read_to_string(own.join(LINK_ARGS)) else { return };
        let holds = |path: &&Path| {
            let path = path.as_os_str().as_encoded_bytes();
            let named = |bytes: &[u8]| bytes.windows(path.len()).any(|part| part[0] == path[0] && part == path);
            named(&bytes) || named(&allocator)
        };
        if paths.iter().any(holds) {
            return;
        }
        let entry = self.0.join(own.file_name().unwrap_or_default());
        let _ = place(&entry, &own.join(LIBRARY), &allocator, &link_args, link);
        self.prune();
    }

    /// Lets go of the runtimes past the bounds, and of what a build that was
    /// ended left aside.
    fn prune(&self) {
        let now = SystemTime::now();
        let mut entries: Vec<(Duration, PathBuf)> = std::fs::read_dir(&self.0)
            .into_iter()
            .flatten()
            .flatten()
            // Nothing that another put there.
            .filter(|entry| entry.file_name().to_string_lossy().contains("runtime"))
            .filter_map(|entry| {
                let used = entry.metadata().and_then(|meta| meta.modified()).ok()?;
                Some((now.duration_since(used).unwrap_or_default(), entry.path()))
            })
            .collect();
        entries.sort();
        let mut kept = 0;
        for (unused, path) in entries {
            let aside = path.file_name().is_some_and(|name| name.to_string_lossy().starts_with('.'));
            kept += usize::from(!aside);
            if unused > UNUSED || (!aside && kept > KEPT) {
                let _ = if path.is_dir() { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
            }
        }
    }
}
