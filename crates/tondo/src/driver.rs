//! Compilation pipeline, native linking and the build cache.

use crate::diag::Diagnostics;
use crate::source::{SourceMap, Span};
use crate::target::Target;
use crate::{ast, check, codegen, deps, hir, lower, modules, mono, parser, project, stdlib};
use std::collections::hash_map::Entry;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::Ordering::Relaxed;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
// The archives the compiler carries, compressed; each is written to the
// cache the first time a program links.
const RUNTIME: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/libtondo_runtime.a.gz"));
/// The runtime's allocator as a library links it, in place of the runtime's
/// own: it reaches its thread-local variables through the loader. Empty where
/// the runtime's own does, or has none, as with musl and on macOS.
const ALLOCATOR: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/libtondo_allocator.a.gz"));
const RUNTIME_LINK_ARGS: &str = include_str!(concat!(env!("OUT_DIR"), "/runtime-link-args.txt"));
const RUNTIME_HASH: &str = include_str!(concat!(env!("OUT_DIR"), "/runtime-hash.txt"));
/// The runtime's source and the compiler's version, which a target's pack
/// must agree with.
const RUNTIME_IDENTITY: &str = include_str!(concat!(env!("OUT_DIR"), "/runtime-identity.txt"));
/// Rust's libunwind for musl targets, which the runtime needs there; empty
/// elsewhere.
const UNWIND: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/libunwind.a.gz"));
/// What a static executable links on Linux (`--static`): the runtime built
/// for musl, musl's C library, its unwinder and the start file that
/// relocates the executable; empty elsewhere.
const STATIC: [(&str, &[u8]); 4] = [
    ("libtondo_runtime-static", include_bytes!(concat!(env!("OUT_DIR"), "/libtondo_runtime-static.a.gz"))),
    ("libunwind-static", include_bytes!(concat!(env!("OUT_DIR"), "/libunwind-static.a.gz"))),
    ("libc-static", include_bytes!(concat!(env!("OUT_DIR"), "/libc-static.a.gz"))),
    ("rcrt1-static", include_bytes!(concat!(env!("OUT_DIR"), "/rcrt1-static.o.gz"))),
];

/// The archive `name` of the compiler, in the cache. Using it marks it,
/// so that another compiler, of another version, does not take it away
/// from a build that links with it.
fn carried(name: &str, compressed: &[u8]) -> Result<PathBuf, String> {
    let dir = cache_dir().join("runtime");
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let path = dir.join(format!("{name}-{RUNTIME_HASH}.a"));
    let now = std::time::SystemTime::now();
    let used = std::fs::File::open(&path).and_then(|file| file.set_modified(now));
    if used.is_err() {
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(compressed), &mut bytes)
            .map_err(|e| format!("the compiler's {name} is damaged: {e}"))?;
        write_atomic(&path, &bytes)?;
        forget_others(&dir, name, RUNTIME_HASH, now);
    }
    Ok(path)
}

/// Removes the archives `name` of other compilers that no build used in a
/// day: one that another version, as an editor's, still uses stays.
fn forget_others(dir: &Path, name: &str, own: &str, now: std::time::SystemTime) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let file = entry.file_name();
        let hash = file.to_str().and_then(|f| f.strip_prefix(name)?.strip_prefix('-')?.strip_suffix(".a"));
        let other = hash.is_some_and(|h| h.len() == 16 && h != own && h.bytes().all(|b| b.is_ascii_hexdigit()));
        let modified = entry.metadata().and_then(|m| m.modified()).ok();
        let unused = modified.is_some_and(|modified| now.duration_since(modified).unwrap_or_default() > DAY);
        if other && unused {
            let _ = std::fs::remove_file(entry.path());
            // With the index of its symbols the linker keeps beside it.
            let mut index = entry.path().into_os_string();
            index.push(".index");
            let _ = std::fs::remove_file(index);
        }
    }
}

/// The entry `key` of the builds of one program, as `run` and `test` keep
/// them, `owner` naming the program and how it is built: a new one lets go
/// of its older builds but the last, so that editing a program does not
/// fill the cache with every version of it. Each program's builds are in a
/// directory of their own, so that a new one reads only those: a suite that
/// builds hundreds of programs at once would otherwise read the whole cache
/// for each. One that is there is held (`hold`); who makes a new one holds it
/// with `make_entry`.
pub fn build_entry(kind: &str, owner: &[&[u8]], key: &str) -> PathBuf {
    let entry = cache_entry(kind, &format!("{}/{key}", fingerprint(owner)));
    if hold(&entry).is_err()
        && let Some(builds) = entry.parent()
    {
        forget_older(&cache_dir(), builds);
    }
    entry
}

/// Lets go of the builds of a program but the last, and but those in use.
fn forget_older(cache: &Path, builds: &Path) {
    const KEPT: usize = 1;
    let program = builds.file_name().and_then(|name| name.to_str()).unwrap_or_default();
    let mut older: Vec<(std::time::SystemTime, PathBuf)> = directories(builds)
        .filter(|(build, _)| named(&["run", program, build], true) == Named::Entry)
        .filter_map(|(_, path)| Some((std::fs::metadata(&path).and_then(|m| m.modified()).ok()?, path)))
        .collect();
    older.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
    for (_, path) in older.into_iter().skip(KEPT) {
        remove_unused(cache, &path);
    }
}

const DAY: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// The builds this process holds, by the directory of their program.
static HELD: std::sync::Mutex<std::collections::BTreeMap<PathBuf, std::fs::File>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// Holds the build at `entry`, if it is there, until this process ends, runs
/// another program in its place or holds another build of the same program.
fn hold(entry: &Path) -> std::io::Result<()> {
    let dir = locked(entry)?;
    let program = entry.parent().unwrap_or(entry).to_path_buf();
    HELD.lock().unwrap_or_else(|e| e.into_inner()).insert(program, dir);
    Ok(())
}

/// A lock on the directory of the build at `entry`, if it is there, which says to
/// every other build that this one is being written or looked at, so that none
/// removes it. It ends as the process gives itself to the program: the lock would
/// be a file open there that is not the program's.
fn locked(entry: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::MetadataExt;
    let which = |m: std::fs::Metadata| (m.dev(), m.ino());
    loop {
        let dir = open_directory(entry)?;
        // A file system with no locks holds none.
        let _ = dir.lock_shared();
        // Removed as this waited for the lock, it is gone, or another's.
        if dir.metadata().ok().map(which) == std::fs::metadata(entry).ok().map(which) {
            return Ok(dir);
        }
    }
}

/// Opens `dir` if it is a directory, and no link to one. Whatever else another user
/// puts at that name is refused at once: a pipe would wait for who writes in it.
fn open_directory(dir: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::File::options().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(dir)
}

/// How often a directory that another process took away before it was held is made
/// again: far more than that happens, and not for ever where none stays.
const MAKES: usize = 100;

/// Makes the directory of a new build, `entry`, and holds it (`hold`).
pub fn make_entry(entry: &Path) -> Result<(), String> {
    made(entry, |entry| std::fs::create_dir_all(entry), hold)
}

/// As `make_entry`, for as long as the lock it gives is kept.
pub fn make_entry_locked(entry: &Path) -> Result<std::fs::File, String> {
    made(entry, |entry| std::fs::create_dir_all(entry), locked)
}

fn made<T>(
    entry: &Path,
    make: impl Fn(&Path) -> std::io::Result<()>,
    held: fn(&Path) -> std::io::Result<T>,
) -> Result<T, String> {
    use std::io::ErrorKind::{AlreadyExists, InvalidInput, NotFound};
    let mut makes = 1..MAKES;
    loop {
        let made = make(entry).map_err(|e| ("create", e));
        match made.and_then(|()| held(entry).map_err(|e| ("open", e))) {
            Ok(held) => return Ok(held),
            // Another removed it before it was held, or its program's directory as this
            // one was made there: macOS says then that the argument is invalid, and
            // `create_dir_all` that it exists, where it was there and then was not.
            Err((_, e)) if matches!(e.kind(), NotFound | AlreadyExists | InvalidInput) && makes.next().is_some() => {
                // macOS may say it for as long as the removal goes on, which would take
                // all the tries.
                if e.kind() == InvalidInput {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }
            Err((what, e)) => {
                return Err(cache().err().unwrap_or_else(|| format!("cannot {what} {}: {e}", entry.display())));
            }
        }
    }
}

/// Where what leaves `cache` goes to be deleted.
pub const GONE: &str = ".gone";

/// Removes a build of `cache` that no process holds. It leaves its place whole,
/// as what is cut while it deletes would leave a part of one there; but where it
/// cannot, it is deleted in its place.
fn remove_unused(cache: &Path, entry: &Path) {
    use std::io::ErrorKind::{AlreadyExists, DirectoryNotEmpty, NotFound};
    let dir = std::fs::File::open(entry);
    if dir.as_ref().is_ok_and(|dir| matches!(dir.try_lock(), Err(std::fs::TryLockError::WouldBlock))) {
        return;
    }
    let gone = cache.join(GONE);
    // Not where a link or a file has that name.
    let _ = std::fs::create_dir(&gone);
    // The lock stays until it is gone: who takes it meanwhile finds that out.
    while is_directory(&gone) {
        let aside = gone.join(aside());
        match std::fs::rename(entry, &aside) {
            Ok(()) => _ = std::fs::remove_dir_all(&aside),
            // Left by another process of this one's number.
            Err(e) if matches!(e.kind(), AlreadyExists | DirectoryNotEmpty) => continue,
            Err(e) if e.kind() == NotFound => {}
            Err(_) => break,
        }
        return;
    }
    let _ = std::fs::remove_dir_all(entry);
}

/// Whether `path` is a directory, and not a link to one.
fn is_directory(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

/// The cache entry `key` of `kind` (`run`, `test`, `meta`, `revision` or
/// `compiler`), which holds what a build can make again: using it marks it,
/// and one that no one used goes in time (`tidy`).
pub fn cache_entry(kind: &str, key: &str) -> PathBuf {
    let entry = cache_dir().join(kind).join(key);
    if let Ok(file) = std::fs::File::open(&entry) {
        let _ = file.set_modified(std::time::SystemTime::now());
    }
    entry
}

/// What the builds of `run/`, `test/` and `meta/` may hold together:
/// `TONDO_CACHE_LIMIT`, as `40G`, `500M` or a number of bytes; 10 GB if it
/// does not say.
pub fn cache_limit() -> u64 {
    const GB: u64 = 1 << 30;
    let given = std::env::var("TONDO_CACHE_LIMIT").ok();
    let parsed = given.as_deref().map(str::trim).and_then(|text| {
        let (number, unit) = match text.char_indices().find(|(_, c)| !c.is_ascii_digit()) {
            Some((at, _)) => text.split_at(at),
            None => (text, ""),
        };
        let unit = match unit.trim().to_ascii_uppercase().trim_end_matches('B') {
            "" => 1,
            "K" => 1 << 10,
            "M" => 1 << 20,
            "G" => GB,
            "T" => 1 << 40,
            _ => return None,
        };
        number.parse::<u64>().ok()?.checked_mul(unit)
    });
    parsed.unwrap_or(10 * GB)
}

/// How long a cache that was tidied stays so.
const TIDY_EACH: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// The file of the cache that who tidies it locks, and that says how far that is.
pub const TIDIED: &str = ".tidied";

/// The free room of a disk under which a build waits for the cache to be tidied.
const LOW: u64 = 256 << 20;

/// Tidies the cache beside a build (`tidy`), until this is dropped: nothing waits
/// for it, and what is left, the next build goes on with. A build adds one entry
/// while this removes many. A command that finds its build in the cache does not
/// start it: it is over in less than this takes to begin. Only where the disk has
/// little room does the build wait, as it may need what this gives back.
pub struct Tidying(Option<std::sync::Arc<std::sync::atomic::AtomicBool>>);

impl Tidying {
    #[must_use]
    pub fn start() -> Tidying {
        use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
        static RUNS: AtomicBool = AtomicBool::new(false);
        let (cache, now) = (cache_dir(), std::time::SystemTime::now());
        if tidied(&cache, now, cache_limit()) || RUNS.swap(true, SeqCst) {
            return Tidying(None);
        }
        let over = std::sync::Arc::new(AtomicBool::new(false));
        let (stop, room) = (over.clone(), room(&cache));
        let started = std::thread::Builder::new().spawn(move || {
            let _ = tidy(&cache, now, cache_limit(), &|| stop.load(SeqCst));
            RUNS.store(false, SeqCst);
        });
        match started {
            Ok(thread) if room.is_some_and(|room| room < LOW) => _ = thread.join(),
            Ok(_) => {}
            Err(_) => RUNS.store(false, SeqCst),
        }
        Tidying(Some(over))
    }
}

impl Drop for Tidying {
    fn drop(&mut self) {
        if let Some(over) = &self.0 {
            over.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

/// The bytes that this user may still write in the disk of `dir`.
// Their types are each system's own.
#[allow(clippy::unnecessary_cast)]
fn room(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut said: libc::statvfs = unsafe { std::mem::zeroed() };
    (unsafe { libc::statvfs(path.as_ptr(), &mut said) } == 0).then(|| said.f_bavail as u64 * said.f_frsize as u64)
}

/// `TIDIED` in `cache`, a plain file and no other name of one, as a link there may
/// lead to a document; `made`, if it is not there or is anything else.
pub fn tidied_file(cache: &Path, made: bool) -> Option<std::fs::File> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let path = cache.join(TIDIED);
    let open = || {
        let mut options = std::fs::File::options();
        // A pipe there waits for no one.
        options.read(true).write(made).create(made).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        options.open(&path).ok().filter(|file| file.metadata().is_ok_and(|meta| meta.is_file() && meta.nlink() == 1))
    };
    open().or_else(|| {
        // The name is the cache's: what a link leads to stays.
        (made && std::fs::remove_file(&path).is_ok()).then(open).flatten()
    })
}

/// Whether `cache` was tidied to the end within `TIDY_EACH`, for `limit` or a lower one,
/// as its file says.
fn tidied(cache: &Path, now: std::time::SystemTime, limit: u64) -> bool {
    let said = tidied_file(cache, false).and_then(|file| said_of_late(&file, now));
    said.and_then(|said| to_remove(&said)).is_some_and(|list| list.names.is_empty() && list.limit <= limit)
}

/// What the file of the cache says, but if it was written `TIDY_EACH` ago, or is of as
/// long from now, as a clock that was wrong leaves it.
fn said_of_late(file: &std::fs::File, now: std::time::SystemTime) -> Option<String> {
    use std::io::{Read, Seek};
    let when = file.metadata().and_then(|meta| meta.modified()).ok()?;
    let late = now.duration_since(when).unwrap_or_else(|ahead| ahead.duration()) < TIDY_EACH;
    let (mut file, mut said) = (file, String::new());
    file.seek(std::io::SeekFrom::Start(0)).ok()?;
    (late && file.read_to_string(&mut said).is_ok()).then_some(said)
}

/// What goes from the cache once its entries were looked at (`look`): a line with
/// the limit and the time from which the builds are kept, and then the entries, one
/// a line, those that go first at the end.
struct Going {
    head: String,
    limit: u64,
    since: std::time::SystemTime,
    names: String,
}

impl Going {
    /// The last of the entries, taken from the list.
    fn take(&mut self) -> Option<String> {
        let last = self.names.lines().next_back()?.to_string();
        let left = self.names.strip_suffix('\n').unwrap_or(&self.names);
        let left = left.rfind('\n').map_or(0, |end| end + 1);
        self.names.truncate(left);
        Some(last)
    }
}

/// The list that `said`, what the file of the cache says, has.
fn to_remove(said: &str) -> Option<Going> {
    let (head, names) = said.split_once('\n')?;
    let (limit, since) = head.split_once(' ')?;
    Some(Going {
        head: format!("{head}\n"),
        limit: limit.parse().ok()?,
        since: std::time::UNIX_EPOCH + std::time::Duration::from_nanos(since.parse().ok()?),
        names: names.to_string(),
    })
}

/// Removes from `cache` the entries that no one used in 30 days, and the builds of
/// `run/`, `test/` and `meta/` that no one used for longest, while they hold more
/// than `limit` together. The dependencies fetched and the runtime do not count: a
/// build makes the rest again. One process at a time does it, at most each
/// `TIDY_EACH`. None where it did not reach the end, as with `stop`, which may come
/// at any moment, as the end of the process: what it had found is in the file, for
/// the next to go on from there. Where that cannot be written, as on a disk with no
/// room, it deletes all the same.
fn tidy(cache: &Path, now: std::time::SystemTime, limit: u64, stop: &dyn Fn() -> bool) -> Option<()> {
    let file = tidied_file(cache, true);
    // On a file system with no locks two may do it at once: each build goes once.
    if file.as_ref().is_some_and(|file| matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock))) {
        return None;
    }
    let done = if tidied(cache, now, limit) { None } else { tidy_locked(cache, file.as_ref(), now, limit, stop) };
    // Not only closed: a child that this process starts meanwhile has a copy of it, and
    // the lock with it, until it runs its program.
    if let Some(file) = file {
        let _ = file.unlock();
    }
    done
}

/// `tidy`, with the file of the cache, where it has one, locked.
fn tidy_locked(
    cache: &Path,
    file: Option<&std::fs::File>,
    now: std::time::SystemTime,
    limit: u64,
    stop: &dyn Fn() -> bool,
) -> Option<()> {
    use std::os::unix::fs::FileExt;
    // What another left there, or still deletes.
    for (_, left) in directories(&cache.join(GONE)).filter(|(name, _)| named(&[GONE, name], true) == Named::Entry) {
        if stop() {
            return None;
        }
        let _ = std::fs::remove_dir_all(left);
    }
    let said = file.and_then(|file| said_of_late(file, now));
    let mut going = match said.as_deref().and_then(to_remove).filter(|going| going.limit == limit) {
        Some(going) => going,
        None => {
            let entries = look(cache, file, said, now, stop)?;
            let since = kept_since(&entries, limit);
            let names = entries.iter().filter(|(used, _, name)| goes(name, *used, now, since));
            let names: String = names.map(|(_, _, name)| format!("{name}\n")).collect();
            let nanos = since.duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
            let head = format!("{limit} {nanos}\n");
            if let Some(file) = file {
                // Whole or nothing: without its first line, written last, it says
                // nothing.
                let written = file.set_len(0).and_then(|()| file.write_all_at(names.as_bytes(), head.len() as u64));
                if written.and_then(|()| file.write_all_at(head.as_bytes(), 0)).is_err() {
                    let _ = file.set_len(0);
                }
            }
            Going { head, limit, since, names }
        }
    };
    let written = |file: &std::fs::File| file.metadata().map_or(0, |meta| meta.len());
    loop {
        if !going.names.is_empty() && stop() {
            return None;
        }
        let Some(name) = going.take() else { break };
        // Not one used since; and an entry of the cache's, wherever the line comes
        // from: a line that is none is passed over.
        if let Some(entry) = entry_at(cache, &name)
            && last_used(&name, &entry, now).is_some_and(|used| goes(&name, used, now, going.since))
        {
            remove_unused(cache, &entry);
        }
        // Its program's directory, when it was the last: also where who took the build
        // was cut before this.
        if let [kind, program, _] = *name.split('/').collect::<Vec<_>>()
            && named(&[kind, program], true) == Named::Part
            && is_directory(&cache.join(kind))
        {
            let _ = std::fs::remove_dir(cache.join(kind).join(program));
        }
        let left = (going.head.len() + going.names.len()) as u64;
        if let Some(file) = file.filter(|file| written(file) > left) {
            let _ = file.set_len(left);
        }
    }
    // Also where nothing had to go, or where there was no room to say it before.
    let file = file?;
    file.write_all_at(going.head.as_bytes(), 0).ok()?;
    file.set_len(going.head.len() as u64).ok()?;
    file.set_modified(now).ok()
}

/// Whether the entry `name`, last used at `used`, goes: unused for 30 days or, of a
/// build, since before those that the limit keeps.
fn goes(name: &str, used: std::time::SystemTime, now: std::time::SystemTime, since: std::time::SystemTime) -> bool {
    now.duration_since(used).unwrap_or_default() > 30 * DAY || used < since && is_build(name)
}

/// The path of the entry of `cache` that `name` is, one of `KINDS`: none for a name
/// that the cache does not give, or for one with a link on its way.
fn entry_at(cache: &Path, name: &str) -> Option<PathBuf> {
    let names: Vec<&str> = name.split('/').collect();
    if named(&names, true) != Named::Entry || !KINDS.contains(names.first()?) {
        return None;
    }
    let mut path = cache.to_path_buf();
    names
        .iter()
        .all(|name| {
            path.push(name);
            is_directory(&path)
        })
        .then_some(path)
}

/// An entry of the cache: when it was last used, its bytes where it counts toward
/// the limit, and its path in the cache.
type Looked = (std::time::SystemTime, u64, String);

/// What the file of the cache says while the entries are looked at: this, and then a
/// line for each directory of a kind that was, with the last use and the bytes of
/// what it holds. A small program is built before all of a large cache is seen.
const LOOK: &str = "look\n";

/// The entries of `cache` that a build can make again, the last used first; it goes
/// on from what the file `said`.
fn look(
    cache: &Path,
    file: Option<&std::fs::File>,
    said: Option<String>,
    now: std::time::SystemTime,
    stop: &dyn Fn() -> bool,
) -> Option<Vec<Looked>> {
    use std::os::unix::fs::FileExt;
    let mut said = said.filter(|said| said.starts_with(LOOK)).unwrap_or_default();
    // Not a line cut short.
    said.truncate(said.rfind('\n').map_or(0, |end| end + 1));
    // The file while it can be written: with no room on the disk, the entries are
    // looked at all the same.
    let mut file = file.filter(|file| file.set_len(said.len() as u64).is_ok());
    let mut end = said.len() as u64;
    let mut write = |line: &str| {
        file = file.filter(|file| file.write_all_at(line.as_bytes(), end).is_ok());
        end += line.len() as u64;
    };
    if said.is_empty() {
        write(LOOK);
        said.push_str(LOOK);
    }
    let mut new = String::new();
    let seen: std::collections::HashSet<&str> = said.lines().filter_map(|line| line.split(' ').next()).collect();
    for kind in KINDS {
        for (name, path) in directories(&cache.join(kind)) {
            let what = named(&[kind, &name], true);
            let name = format!("{kind}/{name}");
            if what == Named::Other || seen.contains(name.as_str()) {
                continue;
            }
            if stop() {
                return None;
            }
            let mut line = name.clone();
            let mut add = |path: &Path, inside: &str| {
                if let Some(used) = last_used(&format!("{name}{inside}"), path, now) {
                    let nanos = used.duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
                    line.push_str(&format!(" {nanos}:{}:{inside}", if is_build(kind) { size(path) } else { 0 }));
                }
            };
            // Those of a program are a level down, in its directory, which goes once
            // it is empty; one that a build just made a place in stays.
            if what == Named::Part {
                for (build, path) in directories(&path) {
                    add(&path, &format!("/{build}"));
                }
                let _ = std::fs::remove_dir(&path);
            } else {
                add(&path, "");
            }
            line.push('\n');
            write(&line);
            new.push_str(&line);
        }
    }
    let mut entries: Vec<Looked> = Vec::new();
    for line in said.lines().chain(new.lines()) {
        let mut parts = line.split(' ');
        let of = parts.next().unwrap_or_default();
        entries.extend(parts.filter_map(|part| {
            let (used, rest) = part.split_once(':')?;
            let (bytes, name) = rest.split_once(':')?;
            let used = std::time::UNIX_EPOCH + std::time::Duration::from_nanos(used.parse().ok()?);
            Some((used, bytes.parse().ok()?, format!("{of}{name}")))
        }));
    }
    entries.sort_unstable_by(|a, b| b.cmp(a));
    Some(entries)
}

fn size(path: &Path) -> u64 {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => {
            std::fs::read_dir(path).into_iter().flatten().flatten().map(|e| size(&e.path())).sum()
        }
        Ok(meta) => meta.len(),
        Err(_) => 0,
    }
}

/// The last use of the oldest build that is kept while the builds of `entries`,
/// the last used first, hold `limit` at most: each that was used before goes.
fn kept_since(entries: &[Looked], limit: u64) -> std::time::SystemTime {
    let mut total = 0u64;
    for (used, bytes, _) in entries {
        total = total.saturating_add(*bytes);
        if total > limit {
            // It goes too, and those used at that very moment.
            return *used + std::time::Duration::from_nanos(1);
        }
    }
    std::time::UNIX_EPOCH
}

/// The directories of the cache whose entries go when no one uses them.
const KINDS: [&str; 5] = ["run", "test", "meta", "revision", "compiler"];

/// When the entry `name` of the cache, at `path`, was last used: one of the layout
/// before programs had a directory, `<program>-<key>`, which nothing looks up,
/// never. A time of 1970, as of an archive that keeps none, says nothing: its 30
/// days begin now.
fn last_used(name: &str, path: &Path, now: std::time::SystemTime) -> Option<std::time::SystemTime> {
    let names: Vec<&str> = name.split('/').collect();
    if named(&names, true) != Named::Entry {
        return None;
    }
    if matches!(*names, ["run" | "test", _]) {
        return Some(std::time::UNIX_EPOCH);
    }
    let used = std::fs::symlink_metadata(path).and_then(|meta| meta.modified()).ok()?;
    if used >= std::time::UNIX_EPOCH + DAY {
        return Some(used);
    }
    let _ = std::fs::File::open(path).and_then(|dir| dir.set_modified(now));
    Some(now)
}

/// Whether the entry `name`, or those of a kind of that name, count toward the limit.
fn is_build(name: &str) -> bool {
    matches!(name.split('/').next(), Some("run" | "test" | "meta"))
}

pub struct Analysis {
    pub sources: SourceMap,
    pub diags: Diagnostics,
    pub program: Option<hir::Program>,
    /// Who owns the diagnostics (22.3): the package or the single file.
    pub source_id: String,
    /// The native libraries the packages link (`[native] libraries`).
    pub libraries: Vec<String>,
    /// A provider or generator, built for the `meta` profile (27.7).
    pub meta: bool,
    /// What each `derive` expanded to, for `tondo expand`.
    pub expansions: Vec<crate::meta::Expansion>,
    /// For an editor: each declaration and each name that refers to one.
    pub index: Option<crate::index::Index>,
    /// Where the program comes from, which its executable keeps; none with
    /// `--no-source-links`.
    pub project: Option<crate::roots::Project>,
    /// The level of processor the root package's `[build] cpu` asks for,
    /// and where it says it.
    pub cpu: Option<(String, String)>,
    /// Whether the root package's `[build] logpoints` leaves a place at
    /// each line for a logpoint, as it does unless it says `false`.
    pub logpoints: bool,
    /// Whether the root package's `[build] lifetimes` lets a release build
    /// put values in regions, as it does unless it says `false`.
    pub regions: bool,
}

thread_local! {
    /// The text of the files an editor has open, which may not be saved.
    static OPEN: std::cell::RefCell<std::collections::HashMap<PathBuf, String>> = Default::default();
    /// Functions compiled though nothing calls them: a debugger's call.
    static ROOTS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    /// The target a build is for, when it is not this machine's
    /// (language 6.8).
    static TARGET: std::cell::Cell<Option<project::Target>> = const { std::cell::Cell::new(None) };
    /// The level of processor `--cpu` asks for (toolchain 7.8).
    static CPU: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    /// The level the build of this thread lowers its code for.
    static LEVEL: std::cell::RefCell<Option<crate::target::Cpu>> = const { std::cell::RefCell::new(None) };
    /// The level the root package's `[build] cpu` asks for, as the program
    /// of this thread is checked.
    static PROJECT_CPU: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Makes the builds of this thread for the level of processor `--cpu`
/// names.
pub fn set_cpu(name: &str) {
    CPU.with(|cpu| *cpu.borrow_mut() = Some(name.to_string()));
}

/// What `read` gives with `--cpu` asking for the level `name`, as when a
/// build for it is read again; the level asked before stays afterwards.
pub fn with_cpu<T>(name: &str, read: impl FnOnce() -> T) -> T {
    let before = CPU.with(|cpu| cpu.replace(Some(name.to_string())));
    let read = read();
    CPU.with(|cpu| *cpu.borrow_mut() = before);
    read
}

/// The level `--cpu` asked for, for a cache key: empty when none did.
pub fn asked_cpu() -> String {
    CPU.with(|cpu| cpu.borrow().clone().unwrap_or_default())
}

/// The level of processor a build of `analysis` is for (toolchain 7.8):
/// `--cpu`'s, or else its `[build] cpu`, or else `baseline`; the lowering
/// of this thread's builds takes it from here on.
pub fn cpu(analysis: &Analysis, target: Option<Target>) -> Result<crate::target::Cpu, String> {
    let foreign = target.filter(|target| !target.native()).map(Target::name);
    let arch = self::target().arch;
    let level = match (CPU.with(|cpu| cpu.borrow().clone()), &analysis.cpu) {
        (Some(name), _) => crate::target::Cpu::parse(&name, arch, foreign)?,
        (None, Some((name, place))) => {
            crate::target::Cpu::parse(name, arch, foreign).map_err(|e| format!("{place}: {e}"))?
        }
        (None, None) => crate::target::Cpu::parse("baseline", arch, None)?,
    };
    LEVEL.with(|cell| *cell.borrow_mut() = Some(level.clone()));
    Ok(level)
}

/// The level a check of this thread's program takes the build's to be
/// (toolchain 7.8), for what a function needs beyond it: `--cpu`'s, or else
/// the root package's `[build] cpu`, or else `baseline`, for the target
/// checked. A name that is no level is `baseline` here: the build says
/// what is wrong with it.
pub fn checked_level() -> crate::target::Cpu {
    let arch = target().arch;
    let name = CPU.with(|cpu| cpu.borrow().clone()).or_else(|| PROJECT_CPU.with(|cpu| cpu.borrow().clone()));
    name.and_then(|name| crate::target::Cpu::parse(&name, arch, None).ok()).unwrap_or_else(|| {
        crate::target::Cpu::parse("baseline", arch, None).expect("every architecture has a baseline")
    })
}

/// The level the code of this thread's build is lowered for: the last
/// `cpu` resolved, or `baseline`.
pub fn level() -> crate::target::Cpu {
    let set = LEVEL.with(|cell| cell.borrow().clone());
    set.unwrap_or_else(|| {
        crate::target::Cpu::parse("baseline", target().arch, None).expect("every architecture has a baseline")
    })
}

/// The target the builds of this thread are for: this machine's, or the
/// one `for_target` sets.
pub fn target() -> project::Target {
    TARGET.get().unwrap_or_else(project::Target::host)
}

/// The system the builds of this thread are for.
pub fn system() -> project::System {
    target().system
}

/// Makes the builds of this thread for `target`, as `--target` does.
pub fn set_target(target: project::Target) {
    TARGET.set(Some(target));
}

/// Runs `f` with functions added at the end of files, each its file, its name
/// and its text, in memory, as an editor's unsaved text, and compiled though
/// nothing calls them: a debugger's `call` adds its function so. A file that
/// cannot be read is as it is without them, for the build to say.
pub fn with_added<T>(added: &[(PathBuf, String, String)], f: impl FnOnce() -> T) -> T {
    let before = (OPEN.with(|o| o.borrow().clone()), ROOTS.with(|r| r.borrow().clone()));
    for (path, name, text) in added {
        let path = path.canonicalize().unwrap_or_else(|_| path.clone());
        OPEN.with(|o| match o.borrow_mut().entry(path) {
            Entry::Occupied(mut open) => open.get_mut().push_str(text),
            Entry::Vacant(place) => {
                if let Ok(read) = std::fs::read_to_string(place.key()) {
                    place.insert(read + text);
                }
            }
        });
        ROOTS.with(|r| r.borrow_mut().push(name.clone()));
    }
    let out = f();
    OPEN.with(|o| *o.borrow_mut() = before.0);
    ROOTS.with(|r| *r.borrow_mut() = before.1);
    out
}

/// Runs `f` with builds for `target`, as `tondo check` does for each.
pub fn for_target<T>(target: project::Target, f: impl FnOnce() -> T) -> T {
    let before = TARGET.replace(Some(target));
    let out = f();
    TARGET.set(before);
    out
}

/// Reads, parses and checks a program as an editor shows it: with the text
/// of the files it has open, and checked as far as it can be with errors,
/// to know what each name refers to. A test file is checked with its
/// project's test build.
pub fn analyze_for_editor(
    path: &Path,
    tests: bool,
    open: std::collections::HashMap<PathBuf, String>,
) -> Result<Analysis, String> {
    OPEN.with(|o| *o.borrow_mut() = open);
    let analysis = analyze_with(path, tests, false, true, Root::Checked);
    OPEN.with(|o| o.borrow_mut().clear());
    analysis
}

/// Checks a project for what its public declarations are to who uses them,
/// which its index then has, errors or not.
pub fn analyze_public(path: &Path) -> Result<Analysis, String> {
    analyze_with(path, false, false, true, Root::Public)
}

/// Reads, parses and checks a program: a project directory (toolchain 3)
/// or a single source file.
pub fn analyze(path: &Path) -> Result<Analysis, String> {
    analyze_with(path, false, false, false, Root::Program)
}

/// Reads, parses and checks a program or a package as `tondo check` does:
/// without asking for `main`, which only what runs needs. A package with
/// files of a system is checked for each system it runs on, and an error
/// of only one says which (language 6.8).
pub fn check(path: &Path) -> Result<Analysis, String> {
    let targets = checked_targets(path)?;
    let carried = Carried::here();
    // The other targets' analyses and the tests' run beside this machine's,
    // each on a thread of its own as this one is set, and are merged in the
    // same order as one after another (docs/speed.md, B5).
    std::thread::scope(|scope| {
        let others: Vec<_> = targets[1..]
            .iter()
            .map(|&(other, _)| {
                beside(scope, &carried, move || {
                    for_target(other, || analyze_with(path, false, false, false, Root::Checked))
                })
            })
            .collect();
        // The tests, for the first target too: a package may not run on
        // this machine's.
        let first = targets[0].0;
        let tests = path.is_dir().then(|| {
            beside(scope, &carried, move || for_target(first, || analyze_with(path, true, false, false, Root::Checked)))
        });
        let mut analysis = for_target(targets[0].0, || analyze_with(path, false, false, false, Root::Checked))?;
        let mut more = Vec::new();
        for (handle, (_, stands)) in others.into_iter().zip(&targets[1..]) {
            more.push((stands.as_slice(), joined(handle)?));
        }
        let more: Vec<(&[project::Target], &Analysis)> = more.iter().map(|(stands, a)| (*stands, a)).collect();
        merge_targets(&mut analysis, &more, &targets);
        // A project's tests too, once its code is right, as an editor shows
        // them: what they alone say, in their own files.
        if let Some(handle) = tests {
            let tests = joined(handle);
            if !analysis.diags.has_errors() {
                let tests = tests?;
                // And of the code, what only the tests show: a mark in it of a
                // step no model in them has (`W1020`).
                merge(&mut analysis, &tests, |diagnostic, file| {
                    file.logical.ends_with("_test.to")
                        || Path::new(&file.logical).starts_with("tests")
                        || diagnostic.code == Some("W1020")
                });
            }
        }
        // What fails on one system does not build.
        if analysis.diags.has_errors() {
            analysis.program = None;
        }
        Ok(analysis)
    })
}

/// What the builds of a thread are set to, given to another.
#[derive(Clone)]
struct Carried {
    open: std::collections::HashMap<PathBuf, String>,
    roots: Vec<String>,
    target: Option<project::Target>,
}

impl Carried {
    fn here() -> Carried {
        Carried {
            open: OPEN.with(|o| o.borrow().clone()),
            roots: ROOTS.with(|r| r.borrow().clone()),
            target: TARGET.get(),
        }
    }

    /// Runs `f` on this thread, a new one, set as the one it came from.
    fn set<T>(self, f: impl FnOnce() -> T) -> T {
        OPEN.with(|o| *o.borrow_mut() = self.open);
        ROOTS.with(|r| *r.borrow_mut() = self.roots);
        TARGET.set(self.target);
        f()
    }
}

/// Runs the analysis `f` on a thread of its own in `scope`, set as `carried`.
fn beside<'scope>(
    scope: &'scope std::thread::Scope<'scope, '_>,
    carried: &Carried,
    f: impl FnOnce() -> Result<Analysis, String> + Send + 'scope,
) -> std::thread::ScopedJoinHandle<'scope, Result<Analysis, String>> {
    let carried = carried.clone();
    std::thread::Builder::new()
        .stack_size(crate::parallel::stack())
        .spawn_scoped(scope, move || carried.set(f))
        .expect("a thread for an analysis")
}

/// What the thread of an analysis gave, or its panic, passed on.
fn joined(handle: std::thread::ScopedJoinHandle<'_, Result<Analysis, String>>) -> Result<Analysis, String> {
    handle.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

/// The targets `tondo check` checks a project for: this machine's, first,
/// and the others the package runs on, each with those it stands for. A
/// package none of whose files, nor those of what it uses, names an
/// architecture is the same on both, and one with no file of a system the
/// same on each: then one of them is checked for all.
pub fn checked_targets(path: &Path) -> Result<Vec<(project::Target, Vec<project::Target>)>, String> {
    let here = target();
    if !path.is_dir() {
        // A file of some targets, as `watch_linux.to`, is checked for one of
        // them, this machine's or the nearest (language 6.8).
        let of = project::targets_of(path).unwrap_or_default();
        let nearest = of.into_iter().min_by_key(|t| (t.system != here.system, t.arch != here.arch)).unwrap_or(here);
        return Ok(vec![(nearest, vec![nearest])]);
    }
    let packages = deps::resolve(path, None)?;
    let runs = |t: &project::Target| {
        (packages[0].systems.is_empty() || packages[0].systems.contains(&t.system))
            && (packages[0].architectures.is_empty() || packages[0].architectures.contains(&t.arch))
    };
    let mut targets: Vec<project::Target> = project::Target::ALL.into_iter().filter(runs).collect();
    targets.sort_by_key(|t| (t.system != here.system, t.arch != here.arch));
    let (mut by_system, mut by_arch) = (false, false);
    for package in &packages {
        let (files, _) = package.sources(None)?;
        for file in &files {
            let (systems, archs) = project::suffixes(&file.path);
            by_system |= systems.is_some();
            by_arch |= archs.is_some();
            // A module of the standard library of some targets, as
            // `std.os.linux`, makes the targets differ too.
            let text = file.text().unwrap_or_default();
            let imported =
                text.lines().filter_map(|line| line.trim().strip_prefix("import std.")?.split_whitespace().next());
            if let Some((systems, archs)) =
                imported.filter_map(stdlib::targeted).reduce(|a, b| (a.0 || b.0, a.1 || b.1))
            {
                by_system |= systems;
                by_arch |= archs;
            }
        }
    }
    let mut kept: Vec<(project::Target, Vec<project::Target>)> = Vec::new();
    for &t in &targets {
        let same = |k: &project::Target| (!by_system || k.system == t.system) && (!by_arch || k.arch == t.arch);
        match kept.iter_mut().find(|(k, _)| same(k)) {
            Some((_, stands)) => stands.push(t),
            None => kept.push((t, vec![t])),
        }
    }
    if kept.is_empty() {
        kept.push((here, vec![here]));
    }
    Ok(kept)
}

/// Adds to an analysis the diagnostics of other targets' that it does not
/// have, with the files they are in, each saying where, of all the targets
/// checked: a system alone when all of its architectures have it, an
/// architecture alone when all of its systems do (language 6.8). Each
/// analysis comes with the targets it stands for.
pub fn merge_targets(
    into: &mut Analysis,
    others: &[(&[project::Target], &Analysis)],
    checked: &[(project::Target, Vec<project::Target>)],
) {
    // Each diagnostic once, with the targets that have it.
    let mut found: Vec<(crate::diag::Diagnostic, Vec<project::Target>)> = Vec::new();
    for (stands, from) in others {
        for diagnostic in moved(into, from, true, |_, _| true) {
            let same = |(d, _): &&mut (crate::diag::Diagnostic, Vec<project::Target>)| {
                d.code == diagnostic.code && d.message == diagnostic.message && d.span == diagnostic.span
            };
            match found.iter_mut().find(same) {
                Some((_, targets)) => targets.extend(stands.iter()),
                None => found.push((diagnostic, stands.to_vec())),
            }
        }
    }
    let checked: Vec<project::Target> = checked.iter().flat_map(|(_, stands)| stands.iter().copied()).collect();
    let mut added = Vec::new();
    for (mut diagnostic, targets) in found {
        let known = into
            .diags
            .list
            .iter()
            .any(|d| d.code == diagnostic.code && d.message == diagnostic.message && d.span == diagnostic.span);
        if !known {
            diagnostic.message = format!("on {}: {}", project::shown_targets(&targets, &checked), diagnostic.message);
            added.push(diagnostic);
        }
    }
    into.diags.list.extend(added);
    into.diags.sort(&into.sources);
}

/// Adds to an analysis the diagnostics of another that it does not have,
/// of the files `wanted` takes, with those files.
fn merge(
    into: &mut Analysis,
    from: &Analysis,
    wanted: impl Fn(&crate::diag::Diagnostic, &crate::source::SourceFile) -> bool,
) {
    let mut added = Vec::new();
    for diagnostic in moved(into, from, false, wanted) {
        let known = into
            .diags
            .list
            .iter()
            .any(|d| d.code == diagnostic.code && d.message == diagnostic.message && d.span == diagnostic.span);
        if !known {
            added.push(diagnostic);
        }
    }
    into.diags.list.extend(added);
    into.diags.sort(&into.sources);
}

/// The diagnostics of another analysis, of the files `wanted` takes, with
/// their spans moved into `into`, which gets the files it lacks; those
/// with no span when `spanless`, as another target's are.
fn moved(
    into: &mut Analysis,
    from: &Analysis,
    spanless: bool,
    wanted: impl Fn(&crate::diag::Diagnostic, &crate::source::SourceFile) -> bool,
) -> Vec<crate::diag::Diagnostic> {
    let mut moved = |span: Span| -> Span {
        let file = from.sources.file_of(span.start);
        let found = (0..into.sources.len()).find(|&i| {
            let other = into.sources.file(i);
            other.path == file.path && other.logical == file.logical
        });
        let index = found.unwrap_or_else(|| {
            let index = into.sources.add(&file.path, file.text.clone());
            into.sources.set_identity(index, file.logical.clone(), file.module.clone());
            if file.own {
                into.sources.set_own(index);
            }
            index
        });
        let base = into.sources.file(index).base;
        Span::new(span.start - file.base + base, span.end - file.base + base)
    };
    let taken = from.diags.list.iter().filter(|d| match d.span {
        Some(span) => wanted(d, from.sources.file_of(span.start)),
        None => spanless,
    });
    let mut out = Vec::new();
    for mut diagnostic in taken.cloned() {
        diagnostic.span = diagnostic.span.map(&mut moved);
        for fix in &mut diagnostic.fixes {
            for edit in &mut fix.edits {
                edit.0 = moved(edit.0);
            }
        }
        for related in &mut diagnostic.related {
            related.0 = moved(related.0);
        }
        out.push(diagnostic);
    }
    out
}

/// Reads, parses and checks a library for C (toolchain 7): without `main`,
/// it publishes `pub extern fn`s.
pub fn analyze_library(path: &Path) -> Result<Analysis, String> {
    let name = library_name(path)?;
    let mut analysis = analyze_with(path, false, false, false, Root::CLibrary)?;
    if let Some(program) = analysis.program.as_mut() {
        program.c_api.name = Some(name);
    }
    Ok(analysis)
}

/// A library's name: its package's, or its file's.
pub fn library_name(path: &Path) -> Result<String, String> {
    if path.is_dir() {
        return Ok(crate::deps::resolve(path, None)?[0].name.clone());
    }
    let stem = path.file_stem().ok_or_else(|| format!("cannot name a library after {}", path.display()))?;
    Ok(stem.to_string_lossy().into_owned())
}

/// The program at `path`, or, with `tests`, its tests as `tondo test`
/// builds them, as `tondo optimizations` and `tondo asm` read them, whose
/// code a library, which has no `main`, gives with `--tests`.
pub fn analyzed(path: &Path, tests: bool) -> Result<Analysis, String> {
    if tests {
        return analyze_tests(path, false);
    }
    let mut analysis = analyze(path)?;
    for missing in analysis.diags.list.iter_mut().filter(|d| d.code == Some("E1806")) {
        missing.message.push_str(
            "; for a project, `--tests`, or `tests` through MCP, reads the code its tests run, as a library's",
        );
    }
    Ok(analysis)
}

/// Reads, parses and checks the test build of a project (testing 5): its
/// sources, its unit test companions and its integration test roots. The
/// sources are checked first on their own, as a library for C or with no
/// need of `main` (testing 6.3), so tests cannot make code that is wrong
/// without them build.
pub fn analyze_tests(path: &Path, library: bool) -> Result<Analysis, String> {
    if !path.is_dir() {
        return Err(format!("{} is not a project: `tondo test` runs the tests of a project directory", path.display()));
    }
    let root = if library { Root::CLibrary } else { Root::Checked };
    let production = analyze_with(path, false, false, false, root)?;
    if production.diags.has_errors() {
        return Ok(production);
    }
    analyze_with(path, true, false, false, Root::Program)
}

/// Reads, parses and checks a provider for the `meta` profile (27.7).
pub fn analyze_meta(path: &Path) -> Result<Analysis, String> {
    analyze_with(path, false, true, false, Root::Program)
}

/// What the root module of an analysis is.
#[derive(Clone, Copy, PartialEq)]
enum Root {
    /// A program, which runs `main` or its script; or a test build, which
    /// runs its tests.
    Program,
    /// Sources checked without being run, which need no `main`: what
    /// `tondo check` and editors see, and what a test build tests.
    Checked,
    /// The same, for what its public declarations are to who uses them
    /// (`Index::public`).
    Public,
    /// A library for C (toolchain 7).
    CLibrary,
}

fn analyze_with(path: &Path, tests: bool, meta: bool, editor: bool, root: Root) -> Result<Analysis, String> {
    let public = root == Root::Public;
    let parsing = crate::times::part("parse");
    let mut expansions = Vec::new();
    let mut sources = SourceMap::default();
    let mut diags = Diagnostics::default();
    let mut source_id = format!("root:{}", path.file_name().unwrap_or_default().to_string_lossy());
    let mut libraries: Vec<String> = Vec::new();
    let mut elsewhere = Vec::new();
    let mut cpu = None;
    let mut logpoints = true;
    let mut regions = true;
    PROJECT_CPU.with(|project| *project.borrow_mut() = None);
    // The dependencies, whose warnings their authors see, not this program's.
    let mut dependencies: Vec<String> = Vec::new();
    // A file alone is a program of its name, at version 0.0.0.
    let mut built = ast::Built {
        name: path.file_stem().unwrap_or_default().to_string_lossy().into_owned(),
        version: "0.0.0".into(),
        dir: path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")).to_path_buf(),
        dependencies: Vec::new(),
    };
    let mut project = crate::roots::Project { dir: built.dir.clone(), ..Default::default() };
    // A script that declares dependencies is a package of its one file.
    let script = !path.is_dir();
    let module = if !script || deps::is_script_package(path) {
        let packages = deps::resolve(path, None)?;
        project.dir = packages[0].dir.clone();
        let target = target();
        for package in &packages {
            if !package.systems.is_empty() && !package.systems.contains(&target.system) {
                let named: Vec<&str> = package.systems.iter().map(|s| s.shown()).collect();
                return Err(format!(
                    "the package `{}` runs on {}, as `systems` in its tondo.toml says: it is not built for {}",
                    package.name,
                    named.join(" and "),
                    target.system.shown()
                ));
            }
            if !package.architectures.is_empty() && !package.architectures.contains(&target.arch) {
                let named: Vec<&str> = package.architectures.iter().map(|a| a.name()).collect();
                return Err(format!(
                    "the package `{}` runs on {}, as `architectures` in its tondo.toml says: it is not built for {}",
                    package.name,
                    named.join(" and "),
                    target.arch.name()
                ));
            }
        }
        project.dependencies = packages[1..]
            .iter()
            .filter(|p| !p.tests_only)
            .map(|p| (p.name.clone(), p.dir.clone(), p.origin.clone()))
            .collect();
        project.template = packages[0].source_url.clone();
        elsewhere = packages.iter().flat_map(|package| declared_elsewhere(package, target)).collect();
        dependencies = packages[1..].iter().map(|p| p.name.clone()).collect();
        // The program's own `[build]` decides, not a dependency's.
        cpu = packages[0].cpu.clone();
        logpoints = packages[0].logpoints;
        regions = packages[0].regions;
        PROJECT_CPU.with(|project| *project.borrow_mut() = cpu.as_ref().map(|(name, _)| name.clone()));
        built = ast::Built {
            name: packages[0].name.clone(),
            version: packages[0].version.clone(),
            dir: packages[0].dir.clone(),
            dependencies: packages[1..]
                .iter()
                .filter(|p| !p.tests_only)
                .map(|p| (modules::own_name(&p.name).to_string(), p.version.clone()))
                .collect(),
        };
        for library in packages.iter().flat_map(|p| &p.libraries) {
            if !libraries.contains(library) {
                libraries.push(library.clone());
            }
        }
        if !script {
            source_id = format!("pkg:{}", packages[0].name);
        }
        let mut modules: Vec<modules::ModuleSource> = Vec::new();
        let mut root = 0;
        for (package_index, package) in packages.iter().enumerate() {
            // The program's build leaves out what only its tests use.
            if package.tests_only && !tests {
                continue;
            }
            let (files, root_file) = package.sources(Some(target))?;
            // `.proto` files are modules of their own, whose source the
            // compiler writes from them, all together.
            let root_path = files.get(root_file).map(|f| f.path.clone());
            let (protos, files): (Vec<_>, Vec<_>) =
                files.into_iter().partition(|f| f.path.extension().is_some_and(|e| e == "proto"));
            let root_file = files.iter().position(|f| Some(&f.path) == root_path.as_ref()).unwrap_or(0);
            let first = sources.len();
            let parsed_files = parse_files(files.iter(), &mut sources, &mut diags)?;
            for (index, (file, parsed)) in files.iter().zip(parsed_files).enumerate() {
                // A dependency's files are shown under its package name.
                let relative = file.path.strip_prefix(&package.dir).unwrap_or(&file.path);
                let mut logical: Vec<String> =
                    relative.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
                if package_index > 0 {
                    logical.insert(0, package.name.clone());
                    if !package.tests_only {
                        sources.set_dependency(first + index);
                    }
                } else {
                    sources.set_own(first + index);
                }
                sources.set_identity(first + index, logical.join("/"), file.module.join("."));
                let Some(parsed) = parsed else { continue };
                let position = match modules.iter().position(|m| m.package == package_index && m.path == file.module) {
                    Some(position) => position,
                    None => {
                        let source = modules::ModuleSource {
                            path: file.module.clone(),
                            package: package_index,
                            files: Vec::new(),
                        };
                        modules.push(source);
                        modules.len() - 1
                    }
                };
                let is_root = package_index == 0 && index == root_file;
                if is_root {
                    root = position;
                }
                modules[position].files.push((parsed, is_root));
            }
            if !protos.is_empty() {
                let source_root =
                    if package.dir.join("src").is_dir() { package.dir.join("src") } else { package.dir.clone() };
                let mut read = Vec::new();
                for file in &protos {
                    let Some(id) = load(file, &mut sources, &mut diags)? else { continue };
                    let relative = file.path.strip_prefix(&package.dir).unwrap_or(&file.path);
                    sources.set_identity(id, relative.display().to_string(), file.module.join("."));
                    if package_index > 0 {
                        sources.set_dependency(id);
                    } else {
                        sources.set_own(id);
                    }
                    let from_root = file.path.strip_prefix(&source_root).unwrap_or(&file.path);
                    let relative =
                        from_root.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
                    read.push(crate::proto::ProtoSource { module: file.module.clone(), source: id, relative });
                }
                for (module, text) in crate::proto::translate(&read, &sources, &mut diags) {
                    let name = format!("{}.proto.to", module.join("."));
                    let id = sources.add(Path::new(&name), text);
                    sources.set_identity(id, format!("<proto>/{name}"), module.join("."));
                    let parsed = parser::parse_written(sources.file(id), &mut diags);
                    match modules.iter_mut().find(|m| m.package == package_index && m.path == module) {
                        Some(found) => found.files.push((parsed, false)),
                        None => modules.push(modules::ModuleSource {
                            path: module,
                            package: package_index,
                            files: vec![(parsed, false)],
                        }),
                    }
                }
            }
        }
        let tested = packages[0].name.clone();
        if tests {
            // Companions join the module of their directory; each root
            // under `tests/` is a module of a package that depends on the
            // tested one.
            let (companions, roots) = project::test_sources(&packages[0].dir, &tested, Some(target))?;
            let first = sources.len();
            let parsed_files = parse_files(companions.iter(), &mut sources, &mut diags)?;
            for (index, (file, parsed)) in companions.into_iter().zip(parsed_files).enumerate() {
                let relative = file.path.strip_prefix(&packages[0].dir).unwrap_or(&file.path);
                sources.set_identity(first + index, relative.display().to_string(), file.module.join("."));
                let Some(mut parsed) = parsed else { continue };
                parsed.class = ast::SourceClass::Unit;
                match modules.iter_mut().find(|m| m.package == 0 && m.path == file.module) {
                    Some(module) => module.files.push((parsed, false)),
                    None => modules.push(modules::ModuleSource {
                        path: file.module,
                        package: 0,
                        files: vec![(parsed, false)],
                    }),
                }
            }
            let package = packages.len();
            let first = sources.len();
            let parsed_files = parse_files(roots.iter(), &mut sources, &mut diags)?;
            for (index, (file, parsed)) in roots.into_iter().zip(parsed_files).enumerate() {
                let relative = file.path.strip_prefix(&packages[0].dir).unwrap_or(&file.path);
                sources.set_identity(first + index, relative.display().to_string(), file.module.join("."));
                let Some(mut parsed) = parsed else { continue };
                parsed.class = ast::SourceClass::Integration;
                let path = std::iter::once(format!("{tested}_tests")).chain(file.module).collect();
                modules.push(modules::ModuleSource { path, package, files: vec![(parsed, false)] });
            }
        }
        if diags.has_errors() && !editor {
            drop_dependency_warnings(&mut diags, &sources, &dependencies);
            diags.sort(&sources);
            let index = None;
            return Ok(Analysis {
                sources,
                diags,
                program: None,
                source_id,
                libraries,
                meta,
                expansions,
                index,
                project: Some(project.clone()),
                cpu: cpu.clone(),
                logpoints,
                regions,
            });
        }
        let mut providers: Vec<Vec<(String, deps::PackageFile)>> =
            packages.iter().map(|p| p.providers.clone()).collect();
        let generators: Vec<Vec<deps::Generator>> = packages.iter().map(|p| p.generators.clone()).collect();
        let mut packages: Vec<modules::PackageInfo> = packages
            .into_iter()
            .map(|p| modules::PackageInfo {
                name: p.name,
                dependencies: p.dependencies.into_iter().collect(),
                dev_dependencies: p.dev_dependencies.into_iter().collect(),
            })
            .collect();
        if tests {
            // The integration tests see the project and its dev-dependencies.
            let dependencies = [(tested.clone(), 0)].into_iter().collect();
            let dev_dependencies = packages[0].dev_dependencies.clone();
            packages.push(modules::PackageInfo { name: format!("{tested}_tests"), dependencies, dev_dependencies });
            providers.push(Vec::new());
        }
        drop(parsing);
        let expanding = crate::times::part("meta, derive and templates");
        expansions = crate::meta::generate(&mut modules, &packages, &generators, &mut sources, &mut diags);
        expansions.extend(crate::meta::expand(&mut modules, &packages, &providers, &mut sources, &mut diags));
        crate::derive::derive(&mut modules, &packages, public, &mut sources, &mut diags);
        crate::templates::compile(&mut modules, &mut sources, &mut diags);
        drop(expanding);
        let loading = crate::times::part("std");
        stdlib::add(&mut modules, &mut packages, &mut sources, &mut diags);
        // An interface's object, once the standard modules it may require
        // are there, as `ffi.Unknown`.
        crate::interfaces::derive(&mut modules, &packages, &mut sources, &mut diags);
        drop(loading);
        let _linking = crate::times::part("modules");
        let mut module = modules::link(modules, root, &packages, &mut diags);
        module.test_package = tests.then_some(tested);
        module
    } else {
        let module =
            match parse(&project::ProjectFile::direct(path.to_path_buf(), Vec::new()), &mut sources, &mut diags)? {
                Some(module) => module,
                None => {
                    let index = None;
                    return Ok(Analysis {
                        sources,
                        diags,
                        program: None,
                        source_id,
                        libraries,
                        meta,
                        expansions,
                        index,
                        project: Some(project.clone()),
                        cpu: cpu.clone(),
                        logpoints,
                        regions,
                    });
                }
            };
        drop(parsing);
        if stdlib::needed(&module) {
            // The file links with the standard modules it imports.
            let name = deps::named_after(path);
            let mut modules =
                vec![modules::ModuleSource { path: vec![name.clone()], package: 0, files: vec![(module, true)] }];
            let mut packages = vec![modules::PackageInfo {
                name,
                dependencies: Default::default(),
                dev_dependencies: Default::default(),
            }];
            let expanding = crate::times::part("meta, derive and templates");
            expansions = crate::meta::expand(&mut modules, &packages, &[], &mut sources, &mut diags);
            crate::derive::derive(&mut modules, &packages, public, &mut sources, &mut diags);
            crate::templates::compile(&mut modules, &mut sources, &mut diags);
            drop(expanding);
            let loading = crate::times::part("std");
            stdlib::add(&mut modules, &mut packages, &mut sources, &mut diags);
            crate::interfaces::derive(&mut modules, &packages, &mut sources, &mut diags);
            drop(loading);
            let _linking = crate::times::part("modules");
            modules::link(modules, 0, &packages, &mut diags)
        } else {
            module
        }
    };
    crate::lints::misplaced_dependencies(&sources, &mut diags, script.then_some(0));
    let mut module = module;
    module.elsewhere = elsewhere;
    module.built = Some(built);
    module.library |= root != Root::Program;
    module.c_library = root == Root::CLibrary;
    if editor {
        // After errors that stop a build, checking still finds what names
        // refer to; its own errors would only follow from them.
        let earlier = diags.has_errors();
        let mut checked = Diagnostics { unread: std::mem::take(&mut diags.unread), ..Default::default() };
        let found = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            check::check_indexed(&module, &sources, &mut checked, public)
        }))
        .ok();
        let (program, index) = match found {
            // The program checked, unmonomorphized: what an editor asks of
            // it, as its tests.
            Some((program, index)) => (program.filter(|_| !earlier), Some(index)),
            None => (None, None),
        };
        if !earlier {
            diags.list.append(&mut checked.list);
        }
        drop_dependency_warnings(&mut diags, &sources, &dependencies);
        diags.sort(&sources);
        let program = program.filter(|_| !diags.has_errors());
        return Ok(Analysis {
            sources,
            diags,
            program,
            source_id,
            libraries,
            meta,
            expansions,
            index,
            project: Some(project.clone()),
            cpu: cpu.clone(),
            logpoints,
            regions,
        });
    }
    let checking = crate::times::part("check");
    let program = if diags.has_errors() { None } else { check::check(&module, &sources, &mut diags, meta) };
    drop(checking);
    let _monomorphizing = crate::times::part("mono");
    // The debugger stops a debug build, and a logpoint shows the values of one
    // that leaves it a place.
    let views = root != Root::Checked && (DEBUG.load(Relaxed) || logpoints && !NO_LOGPOINTS.load(Relaxed));
    let program = program.and_then(|program| {
        // A test build has every function of the project that is not
        // generic, so that coverage counts those no test calls (testing
        // 10.3).
        let roots = ROOTS.with(|r| r.borrow().clone());
        let own = |f: &hir::Function| {
            let called = roots.iter().any(|root| f.name == *root || f.name.ends_with(&format!(".{root}")));
            called || tests && f.generics.is_empty() && f.span != Span::default() && sources.file_of(f.span.start).own
        };
        let roots: Vec<hir::FnId> = (0..program.functions.len())
            .map(|i| hir::FnId(i as u32))
            .filter(|&id| own(&program.functions[id.0 as usize]) && !program.unchecked.contains(&id))
            .collect();
        mono::monomorphize_with(program, &roots, views, &mut diags)
    });
    drop_dependency_warnings(&mut diags, &sources, &dependencies);
    diags.sort(&sources);
    // A comment of `tondo: allow` is read last, and may be wrong.
    let program = program.filter(|_| !diags.has_errors());
    Ok(Analysis {
        sources,
        diags,
        program,
        source_id,
        libraries,
        meta,
        expansions,
        index: None,
        project: Some(project.clone()),
        cpu: cpu.clone(),
        logpoints,
        regions,
    })
}

/// Checks an example of documentation (21.6) as the root file of a
/// program: `source`, with the declarations of its fixture at its end
/// (`tail`), and the fixture's modules of `std` (by name, with their
/// source) in place of the standard ones. Without `main` or statements it
/// is checked as a library.
pub fn analyze_fence(
    logical: &str,
    source: &str,
    tail: &str,
    universe: &[(String, String)],
) -> (SourceMap, Diagnostics) {
    let mut sources = SourceMap::default();
    let mut diags = Diagnostics::default();
    let mut parse = |name: &str, logical: String, module: &str, text: &str| {
        let id = sources.add(Path::new(name), text.to_string());
        sources.set_identity(id, logical, module.to_string());
        parser::parse_file(sources.file(id), &mut diags)
    };
    let mut module = parse(logical, logical.to_string(), "doc", source);
    let fixture = parse("fixture.to", "<fixture>/fixture.to".into(), "doc", tail);
    let main = |item: &ast::Item| matches!(item, ast::Item::Fn(f) if f.name.name == "main" && f.owner.is_none());
    let library = module.statements.is_empty() && !module.items.iter().any(main);
    module.imports.extend(fixture.imports);
    module.items.extend(fixture.items);
    let stubs: Vec<ast::Module> = universe
        .iter()
        .map(|(name, text)| {
            parse(&format!("{name}.to"), format!("<fixture>/std.{name}.to"), &format!("std.{name}"), text)
        })
        .collect();
    let mut modules = vec![modules::ModuleSource { path: vec!["doc".into()], package: 0, files: vec![(module, true)] }];
    let mut packages = vec![modules::PackageInfo {
        name: "doc".into(),
        dependencies: Default::default(),
        dev_dependencies: Default::default(),
    }];
    crate::meta::expand(&mut modules, &packages, &[], &mut sources, &mut diags);
    crate::derive::derive(&mut modules, &packages, false, &mut sources, &mut diags);
    crate::templates::compile(&mut modules, &mut sources, &mut diags);
    let replaced: Vec<&str> = universe.iter().map(|(name, _)| name.as_str()).collect();
    stdlib::add_except(&mut modules, &mut packages, &mut sources, &mut diags, &replaced);
    for ((name, _), stub) in universe.iter().zip(stubs) {
        let path = vec!["std".to_string(), name.clone()];
        modules.push(modules::ModuleSource { path, package: packages.len() - 1, files: vec![(stub, false)] });
    }
    crate::interfaces::derive(&mut modules, &packages, &mut sources, &mut diags);
    let mut module = modules::link(modules, 0, &packages, &mut diags);
    module.library = library;
    if !diags.has_errors()
        && let Some(program) = check::check(&module, &sources, &mut diags, false)
    {
        mono::monomorphize(program, &mut diags);
    }
    diags.sort(&sources);
    (sources, diags)
}

fn drop_dependency_warnings(diags: &mut Diagnostics, sources: &SourceMap, dependencies: &[String]) {
    diags.drop_warnings(sources, |file| {
        let module = &file.module;
        dependencies.iter().any(|d| module == d || module.strip_prefix(d.as_str()).is_some_and(|r| r.starts_with('.')))
    });
}

/// Reads and parses one source file; `None` when it cannot be lexed.
/// What the files of a package that are not for `system` declare at their
/// top, for an error about a name only they have (language 6.8).
fn declared_elsewhere(package: &deps::Package, target: project::Target) -> Vec<ast::Elsewhere> {
    let Ok((files, _)) = package.sources(None) else { return Vec::new() };
    let mut found = Vec::new();
    for file in files {
        let Some(targets) = project::targets_of(&file.path).filter(|targets| !targets.contains(&target)) else {
            continue;
        };
        let (mut sources, mut diags) = (SourceMap::default(), Diagnostics::default());
        let Ok(Some(module)) = parse(&file, &mut sources, &mut diags) else { continue };
        let source = sources.file(0);
        let head = |span: Span, end: Option<Span>| {
            let end = end.map_or(span.end, |end| end.start);
            let text = source.slice(Span::new(span.start, end.max(span.start)));
            text.lines().next().unwrap_or_default().trim().trim_end_matches('{').trim_end().to_string()
        };
        let systems = project::shown_targets(&targets, &project::Target::ALL);
        let relative = file.path.strip_prefix(&package.dir).unwrap_or(&file.path);
        for item in &module.items {
            let (name, head) = match item {
                ast::Item::Fn(f) if f.owner.is_none() => (&f.name.name, head(f.span, f.body.as_ref().map(|b| b.span))),
                ast::Item::Const(c) if c.owner.is_none() => (&c.name.name, head(c.span, None)),
                ast::Item::Type(t) => (&t.name.name, head(t.span, None)),
                ast::Item::Enum(e) => (&e.name.name, head(e.span, None)),
                ast::Item::Alias(a) => (&a.name.name, head(a.span, None)),
                _ => continue,
            };
            found.push(ast::Elsewhere {
                module: file.module.join("."),
                name: name.clone(),
                file: relative.display().to_string(),
                systems: systems.clone(),
                head,
            });
        }
    }
    found
}

fn parse(
    file: &project::ProjectFile,
    sources: &mut SourceMap,
    diags: &mut Diagnostics,
) -> Result<Option<ast::Module>, String> {
    let parsed = parse_files(std::iter::once(file), sources, diags)?;
    Ok(parsed.into_iter().next().flatten())
}

/// Reads files into `sources`, one each, in order, and parses them on every
/// core: each one's module, or none when it is not valid UTF-8 or starts
/// with a byte order mark.
fn parse_files<'p>(
    files: impl Iterator<Item = &'p project::ProjectFile>,
    sources: &mut SourceMap,
    diags: &mut Diagnostics,
) -> Result<Vec<Option<ast::Module>>, String> {
    let mut loaded = Vec::new();
    for file in files {
        loaded.push(load(file, sources, diags)?);
    }
    let parsed = crate::parallel::map(&loaded, 1, |file| {
        let mut found = Diagnostics::default();
        file.map(|file| (parser::parse_file(sources.file(file), &mut found), found))
    });
    Ok(parsed
        .into_iter()
        .map(|parsed| {
            parsed.map(|(module, mut found)| {
                diags.list.append(&mut found.list);
                module
            })
        })
        .collect())
}

/// Reads a file into `sources`, or the text an editor has of it: the file,
/// unless it cannot be parsed, which `diags` says.
/// The Tondo a build makes of the `.proto` file at `path`, read with the
/// other `.proto` files of its package, which it may import: what `tondo
/// api` shows of the module it gives.
pub fn proto_tondo(path: &Path) -> Option<String> {
    let path = path.canonicalize().ok()?;
    let dir = path.ancestors().find(|dir| dir.join("tondo.toml").is_file())?;
    let package = deps::resolve(dir, None).ok()?.into_iter().next()?;
    let (files, _) = package.sources(Some(target())).ok()?;
    let protos: Vec<_> = files.iter().filter(|file| file.path.extension().is_some_and(|e| e == "proto")).collect();
    let module = protos.iter().find(|file| file.path.canonicalize().ok().as_deref() == Some(&path))?.module.clone();
    let source_root = if package.dir.join("src").is_dir() { package.dir.join("src") } else { package.dir.clone() };
    let (mut sources, mut diags) = (SourceMap::default(), Diagnostics::default());
    let mut read = Vec::new();
    for file in protos {
        let Ok(Some(id)) = load(file, &mut sources, &mut diags) else { continue };
        let relative = file.path.strip_prefix(&package.dir).unwrap_or(&file.path);
        sources.set_identity(id, relative.display().to_string(), file.module.join("."));
        let from_root = file.path.strip_prefix(&source_root).unwrap_or(&file.path);
        let relative = from_root.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
        read.push(crate::proto::ProtoSource { module: file.module.clone(), source: id, relative });
    }
    let made = crate::proto::translate(&read, &sources, &mut diags).into_iter().find(|(made, _)| *made == module);
    // The prelude's trait as a program writes it.
    made.map(|(_, text)| text.replace("impl __prelude.Display for ", "impl Display for "))
}

fn load(
    file: &project::ProjectFile,
    sources: &mut SourceMap,
    diags: &mut Diagnostics,
) -> Result<Option<usize>, String> {
    let path = &file.path;
    let open = OPEN.with(|o| {
        let open = o.borrow();
        if open.is_empty() {
            return None;
        }
        open.get(&path.canonicalize().unwrap_or_else(|_| path.to_path_buf())).cloned()
    });
    let bytes = match open {
        Some(text) => text.into_bytes(),
        None => file.bytes().map_err(|e| format!("cannot read {}: {e}", path.display()))?,
    };
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => {
            let offset = error.utf8_error().valid_up_to() as u32;
            let text = String::from_utf8_lossy(error.as_bytes()).into_owned();
            let file = sources.add(path, text);
            let base = sources.file(file).base;
            // The byte is a replacement character in the text that is shown.
            let end = base + offset + char::REPLACEMENT_CHARACTER.len_utf8() as u32;
            diags.error("E0001", Span::new(base + offset, end), "invalid UTF-8 in source file");
            return Ok(None);
        }
    };
    let has_bom = text.starts_with('\u{feff}');
    let file = sources.add(path, text);
    if has_bom {
        let base = sources.file(file).base;
        diags.error("E0001", Span::new(base, base + 3), "source files must not start with a byte order mark");
        return Ok(None);
    }
    Ok(Some(file))
}

/// A file a build reads: where it is, which is watched, and for a file a
/// package's manifest names, the package it is read below.
pub struct Input {
    pub path: PathBuf,
    origin: project::Origin,
}

impl Input {
    fn at(path: PathBuf) -> Input {
        Input { path, origin: project::Origin::Direct }
    }

    fn of(file: deps::PackageFile) -> Input {
        Input { path: file.path(), origin: project::Origin::Named(file) }
    }

    fn listed(file: project::ProjectFile) -> Self {
        Self { path: file.path, origin: file.origin }
    }

    /// Its bytes, as the build reads them: a package's file below the
    /// package, never through a link out of it.
    pub fn bytes(&self) -> std::io::Result<Vec<u8>> {
        self.origin.bytes(&self.path)
    }
}

/// The source files a build of `path` reads, for cache keys.
pub fn inputs(path: &Path) -> Result<Vec<Input>, String> {
    let mut inputs = sources(path)?;
    embedded(&mut inputs);
    Ok(inputs)
}

/// Adds the files the sources among `inputs` embed (standard library
/// 14.27), and those of the repository whose commit `env.build()` reports
/// (14.3.6).
fn embedded(inputs: &mut Vec<Input>) {
    let mut found = Vec::new();
    let mut reports = None;
    for input in inputs.iter().filter(|input| input.path.extension().is_some_and(|e| e == "to")) {
        if let Some(text) = input.bytes().ok().and_then(|bytes| String::from_utf8(bytes).ok()) {
            let embedded = crate::embed::inputs(&input.path, &text);
            found.extend(crate::templates::inputs(&input.path, &text, &embedded).into_iter().map(Input::of));
            found.extend(embedded.into_iter().map(Input::of));
            if text.contains("build()") {
                reports = input.path.parent().map(Path::to_path_buf);
            }
        }
    }
    if let Some(dir) = reports {
        found.extend(crate::built::inputs(&dir).into_iter().map(Input::at));
    }
    inputs.extend(found);
}

/// The files of a build but those its sources embed.
fn sources(path: &Path) -> Result<Vec<Input>, String> {
    if !path.is_dir() && !deps::is_script_package(path) {
        return Ok(vec![Input::at(path.to_path_buf())]);
    }
    let mut inputs = Vec::new();
    for package in deps::resolve(path, None)? {
        let (files, _) = package.sources(None)?;
        inputs.extend(files.into_iter().map(Input::listed));
        let manifest = package.dir.join("tondo.toml");
        if package.script.is_none() && manifest.is_file() {
            let root = crate::confined::Root::open(&package.dir)
                .map_err(|e| format!("cannot read {}: {e}", package.dir.display()))?;
            inputs.push(Input { path: manifest, origin: project::Origin::Listed(root.into(), "tondo.toml".into()) });
        }
        inputs.extend(package.providers.into_iter().map(|(_, file)| Input::of(file)));
        for generator in package.generators {
            inputs.push(Input::of(generator.program));
            inputs.extend(generator.inputs.into_iter().map(Input::of));
        }
    }
    Ok(inputs)
}

/// The files a test build of the project at `path` reads: those of its
/// build, its unit test companions and its integration test roots.
pub fn test_inputs(path: &Path) -> Result<Vec<Input>, String> {
    let mut inputs = sources(path)?;
    let (companions, roots) = project::test_sources(path, "", None)?;
    inputs.extend(companions.into_iter().chain(roots).map(Input::listed));
    embedded(&mut inputs);
    Ok(inputs)
}

/// Writes a library for C (toolchain 7.7) into `dir`: the shared library
/// `lib<name>.so` (`.dylib` on macOS) and the static `lib<name>.a`, each
/// with the program's object and the runtime, and `<name>.h`, which
/// declares what they publish. Gives how a C program links them.
pub fn library(analysis: &Analysis, object: &[u8], dir: &Path, name: &str) -> Result<String, String> {
    let program = analysis.program.as_ref().expect("library() requires a checked program");
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let (archive, shared) =
        (format!("lib{name}.a"), format!("lib{name}.{}", if cfg!(target_os = "macos") { "dylib" } else { "so" }));
    let path = carried("libtondo_runtime", RUNTIME)?;
    // With musl, the runtime's unwinder comes with the compiler.
    let mut runtime_args: Vec<String> = RUNTIME_LINK_ARGS.split_whitespace().map(String::from).collect();
    let mut archives = vec![path];
    // Before the runtime, whose own allocator is then not wanted.
    if !ALLOCATOR.is_empty() {
        archives.insert(0, carried("libtondo_allocator", ALLOCATOR)?);
    }
    if !UNWIND.is_empty() {
        runtime_args.retain(|a| a != "-lunwind");
        archives.push(carried("libunwind", UNWIND)?);
    }
    // The shared library, which publishes the functions alone.
    let mut exports: Vec<String> = program.c_api.functions.iter().map(|f| f.symbol.clone()).collect();
    exports.extend([format!("{name}_stop"), crate::header::STOP.to_string(), crate::header::HANDLERS.to_string()]);
    let product = crate::link::Product::Library { exports: &exports };
    crate::link::link(object, &archives, &runtime_args, &analysis.libraries, &dir.join(&shared), product)?;
    // The static one, whose host links what it needs.
    let mut contents = Vec::new();
    for path in &archives {
        contents.push(std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?);
    }
    let mut members = vec![(format!("{name}.o"), object)];
    for content in &contents {
        let parsed = object::read::archive::ArchiveFile::parse(&content[..]).map_err(|e| e.to_string())?;
        for member in parsed.members() {
            let member = member.map_err(|e| e.to_string())?;
            let data = member.data(&content[..]).map_err(|e| e.to_string())?;
            let member = String::from_utf8_lossy(member.name()).into_owned();
            // The runtime's own allocator, of the same name, stays out.
            if !ALLOCATOR.is_empty() && members.get(1).is_some_and(|(allocator, _)| *allocator == member) {
                continue;
            }
            members.push((member, data));
        }
    }
    write_atomic(&dir.join(&archive), &crate::link::archive(&members, cfg!(target_os = "macos")))?;
    let mut native: Vec<String> = Vec::new();
    for library in &analysis.libraries {
        native.push(match library.strip_prefix("static:") {
            Some(name) => format!("-l{name}"),
            None if library.contains('/') => library.clone(),
            None => format!("-l{library}"),
        });
    }
    let absolute = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let strip = if cfg!(target_os = "macos") { "-Wl,-dead_strip" } else { "-Wl,--gc-sections" };
    let system: Vec<&str> = native.iter().map(String::as_str).chain(runtime_args.iter().map(String::as_str)).collect();
    let linking = format!(
        "Link the shared library: cc app.c -L{0} -l{name} -Wl,-rpath,{1}\nor the static one: cc app.c {2} {strip} {3}",
        dir.display(),
        absolute.display(),
        dir.join(&archive).display(),
        system.join(" ")
    );
    write_atomic(&dir.join(format!("{name}.h")), crate::header::header(name, &program.c_api, &linking).as_bytes())?;
    Ok(linking)
}

/// Lowers a checked program to a native object file, for this machine or
/// a target; a debug build has what a debugger needs (toolchain 7.6) and
/// is not optimized.
pub fn object(analysis: &Analysis, debug: bool, target: Option<Target>) -> Result<Vec<u8>, String> {
    compile(analysis, debug, target, None)
}

/// The literals of the code the search of `--fuzz` counts: the texts
/// without interpolation and the integers, each once, which mutations take
/// values from (testing 10.6); the project's and its dependencies' first.
pub fn literals(analysis: &Analysis) -> (Vec<String>, Vec<i64>) {
    let (mut texts, mut ints) = (Vec::new(), Vec::new());
    let mut seen = (std::collections::HashSet::new(), std::collections::HashSet::new());
    let first = analysis.sources.files().filter(|f| f.own || f.dependency);
    for file in first.chain(analysis.sources.files().filter(|f| !f.own && !f.dependency && f.searched())) {
        for token in crate::lexer::lex(file, None, &mut Diagnostics::default()) {
            match token.tok {
                crate::lexer::Tok::Str(parts) => {
                    if let [crate::lexer::StrPart::Text(text)] = &parts[..]
                        && (1..=64).contains(&text.len())
                        && seen.0.insert(text.clone())
                    {
                        texts.push(text.clone());
                    }
                }
                crate::lexer::Tok::Int { value, .. }
                    if value > 1 && value <= i64::MAX as u128 && seen.1.insert(value as i64) =>
                {
                    ints.push(value as i64);
                }
                _ => {}
            }
        }
    }
    texts.truncate(4096);
    ints.truncate(4096);
    (texts, ints)
}

/// The object of a test build that counts what runs of the project's code
/// (testing 10.3), with what each of its counters counts; for the search
/// of `--fuzz`, of its dependencies' too, telling the runtime what that
/// code compares (10.6).
pub fn object_counting(
    analysis: &Analysis,
    debug: bool,
    target: Option<Target>,
    fuzz: bool,
) -> Result<(Vec<u8>, Vec<codegen::Counted>), String> {
    let program = analysis.program.as_ref().expect("object_counting() requires a checked program");
    debug_assert!(!(debug && program.viewless), "`set_debug` comes before the analysis of a debug build");
    let cpu = cpu(analysis, target)?;
    let bodies = lower::lower(program, false, debug, None);
    let mut counted = Vec::new();
    let triple = target.map(Target::triple);
    let options = codegen::Options {
        meta: analysis.meta,
        debug,
        target: triple,
        cpu: &cpu,
        live: None,
        roots: "",
        coverage: Some(&mut counted),
        fuzz,
        logpoints: logpoints(analysis),
    };
    let object = codegen::compile(program, &bodies, &analysis.sources, options)?;
    Ok((object, counted))
}

/// The object of a program, live (toolchain 7.10) when `live` says how.
pub fn compile(
    analysis: &Analysis,
    debug: bool,
    target: Option<Target>,
    live: Option<&mut crate::live::Build>,
) -> Result<Vec<u8>, String> {
    let program = analysis.program.as_ref().expect("object() requires a checked program");
    let debug = debug || live.is_some();
    debug_assert!(!(debug && program.viewless), "`set_debug` comes before the analysis of a debug build");
    let cpu = cpu(analysis, target)?;
    let lowering = crate::times::part("lower");
    let mut bodies = lower::lower(program, live.is_some(), debug, live.as_ref().map(|build| &build.catch_ups));
    drop(lowering);
    let triple = target.map(Target::triple);
    let (types, sources) = (&program.types, &analysis.sources);
    // A live build is checked here alone: it is never optimized.
    crate::verify::verify("lower", &bodies, types, sources, live.is_some());
    // And as a live build too, whose code few tests make.
    if cfg!(debug_assertions) && live.is_none() && crate::owns::looks::every_pass() {
        let bodies = lower::lower(program, true, true, None);
        crate::verify::verify("lower", &bodies, types, sources, true);
    }
    crate::mir_text::dump("lower", &bodies, types, sources);
    if !debug && !analysis.meta {
        let _passes = crate::times::part("MIR passes");
        optimize(&mut bodies, program, sources, regions(analysis));
    }
    let roots = analysis
        .project
        .as_ref()
        .map_or(String::new(), |p| crate::roots::table(p, &analysis.sources, debug, &cpu.name));
    let options = codegen::Options {
        meta: analysis.meta,
        debug,
        target: triple,
        cpu: &cpu,
        live,
        coverage: None,
        fuzz: false,
        roots: &roots,
        logpoints: logpoints(analysis),
    };
    codegen::compile(program, &bodies, &analysis.sources, options)
}

/// The files of the project or file at `path` as the git revision
/// `reference` has them, extracted once per commit into the cache: the
/// commit, and where `path` is in them (testing 10.4, toolchain 7.18).
pub fn revision(path: &Path, reference: &str) -> Result<(String, PathBuf), String> {
    use std::process::{Command, Stdio};
    let git = |dir: &Path, args: &[&str]| -> Option<String> {
        let output = Command::new("git").arg("-C").arg(dir).args(args).output().ok()?;
        output.status.success().then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
    };
    let given = path.canonicalize().map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let place = if given.is_file() { given.parent().unwrap_or(&given).to_path_buf() } else { given.clone() };
    let root = git(&place, &["rev-parse", "--show-toplevel"])
        .map(PathBuf::from)
        .ok_or(format!("a revision is one of a git repository's, and {} is in none", path.display()))?;
    let commit = git(&root, &["rev-parse", "--verify", "--quiet", &format!("{reference}^{{commit}}")])
        .filter(|c| !c.is_empty())
        .ok_or(format!("git knows no revision {reference}: give a branch, a tag or a commit, as `main`"))?;
    let within = given.strip_prefix(root.canonicalize().unwrap_or(root.clone())).unwrap_or(Path::new("")).to_path_buf();
    let tree = cache_entry("revision", &commit);
    if !tree.join(".complete").is_file() {
        let _tidying = Tidying::start();
        let _ = std::fs::remove_dir_all(&tree);
        std::fs::create_dir_all(&tree).map_err(|e| format!("cannot create {}: {e}", tree.display()))?;
        let mut archive = Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["archive", "--format=tar", &commit])
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot run git: {e}"))?;
        let stdout = archive.stdout.take().expect("piped");
        let extracted = Command::new("tar").arg("-x").arg("-C").arg(&tree).stdin(stdout).status();
        let archived = archive.wait().map_err(|e| e.to_string())?;
        if !archived.success() || !extracted.is_ok_and(|s| s.success()) {
            let _ = std::fs::remove_dir_all(&tree);
            return Err(format!("cannot extract {reference} from git"));
        }
        std::fs::write(tree.join(".complete"), &commit).map_err(|e| e.to_string())?;
    }
    let there = tree.join(&within);
    if !there.exists() {
        return Err(format!("{} is not in {reference}: give a revision that has it", path.display()));
    }
    Ok((commit, there))
}

/// What a release build of tondo reads in its repository, as git's
/// pathspecs from its root: its sources and the files they embed, its
/// dependencies and its toolchain, not its tests. A commit that changes
/// none of them builds its parent's `tondo`. The Nightly's scripts
/// compiler-identity.sh and series.sh name the same.
pub const TONDO_SOURCES: [&str; 7] = [
    "crates",
    "vendor",
    "conformance",
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
    ":(exclude)crates/tondo/tests",
];

/// A `tondo` to compare with (toolchain 7.19): an executable, as given, or
/// a revision of tondo's own repository, where `near` is, built once in
/// release and kept in the cache. What names it, its commit or its path,
/// and where it is.
pub fn compiler(reference: &str, near: &Path) -> Result<(String, PathBuf), String> {
    use std::process::{Command, Stdio};
    let given = Path::new(reference);
    if given.is_file() {
        let path = given.canonicalize().map_err(|e| format!("cannot read {reference}: {e}"))?;
        return Ok((path.display().to_string(), path));
    }
    let place = near.canonicalize().unwrap_or(near.to_path_buf());
    let place = if place.is_file() { place.parent().unwrap_or(&place).to_path_buf() } else { place };
    let toplevel = Command::new("git").arg("-C").arg(&place).args(["rev-parse", "--show-toplevel"]).output().ok();
    let root = toplevel
        .filter(|output| output.status.success())
        .map(|output| PathBuf::from(String::from_utf8_lossy(&output.stdout).trim()))
        .ok_or(format!(
            "{reference} is no tondo executable, nor a revision: {} is in no git repository",
            near.display()
        ))?;
    let (commit, tree) = revision(&root, reference)?;
    if !tree.join("crates/tondo/Cargo.toml").is_file() {
        return Err(format!(
            "{reference} is a revision of {}, which is not tondo's repository: give a tondo executable, or run this in tondo's",
            root.display()
        ));
    }
    let kept = cache_entry("compiler", &commit);
    let executable = kept.join("tondo");
    // Kept only with the record of the build that made it, and its bytes as
    // that build left them: an entry from before records, or another's,
    // builds again.
    if executable.is_file() {
        if kept_is(&kept, &commit) {
            return Ok((commit, executable));
        }
        eprintln!("tondo: the tondo kept for {reference} is not known to be its own build: building it again");
        std::fs::remove_dir_all(&kept).map_err(|e| format!("cannot remove {}: {e}", kept.display()))?;
    }
    eprintln!("tondo: building the tondo of {reference} ({}), once", &commit[..commit.len().min(12)]);
    // One target for every revision. Cargo builds a crate again when one of
    // its files is newer than its last build, and an archive gives each file
    // its commit's time: a revision older than the last one built would keep
    // that one's code. Its files are made newer than any build first, so the
    // workspace's crates build again; the runtime, kept by what makes it,
    // does not.
    touch_all(&tree).map_err(|e| format!("cannot touch the files of {reference}: {e}"))?;
    let target = cache_dir().join("compiler-target");
    // The revision the target last built, which cargo cannot have found
    // `tondo` already built for if it was another.
    let last = target.join("revision");
    let before = std::fs::read_to_string(&last).unwrap_or_default();
    let built = Command::new("cargo")
        .args(["build", "--release", "--locked", "--quiet", "--message-format=json-render-diagnostics", "-p", "tondo"])
        .current_dir(&tree)
        .env("CARGO_TARGET_DIR", &target)
        .env_remove("TONDO_RUNTIME_FAST")
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| format!("building the tondo of {reference} needs cargo, from https://rustup.rs: {e}"))?;
    if !built.status.success() {
        return Err(format!("the tondo of {reference} does not build: cargo says why above"));
    }
    if before.trim() != commit && fresh_tondo(&built.stdout) {
        return Err(format!(
            "cargo found the tondo of {reference} already built in {}, whose last build was of {}: that build is \
             not this revision's; remove the directory and ask again",
            target.display(),
            before.trim()
        ));
    }
    std::fs::write(&last, &commit).map_err(|e| format!("cannot write {}: {e}", last.display()))?;
    std::fs::create_dir_all(&kept).map_err(|e| format!("cannot create {}: {e}", kept.display()))?;
    let partial = kept.join(format!("tondo.{}", std::process::id()));
    std::fs::copy(target.join("release/tondo"), &partial).map_err(|e| format!("cannot keep the tondo built: {e}"))?;
    std::fs::rename(&partial, &executable).map_err(|e| format!("cannot keep the tondo built: {e}"))?;
    let bytes = std::fs::read(&executable).map_err(|e| format!("cannot read the tondo built: {e}"))?;
    let record = serde_json::json!({
        "revision": commit,
        "sha256": crate::hash::sha256_hex(&bytes),
        "built": true,
        "by": env!("CARGO_PKG_VERSION"),
    });
    std::fs::write(kept.join("built.json"), format!("{record}\n"))
        .map_err(|e| format!("cannot write the record of the tondo built: {e}"))?;
    Ok((commit, executable))
}

/// Whether the `tondo` kept in `kept` is the one the build of `commit` made:
/// its record names the revision and that cargo built it, and its bytes
/// are those the record's sha256 gives.
fn kept_is(kept: &Path, commit: &str) -> bool {
    let record = std::fs::read_to_string(kept.join("built.json")).ok();
    let Some(record) = record.and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok()) else {
        return false;
    };
    let Ok(bytes) = std::fs::read(kept.join("tondo")) else { return false };
    record["revision"] == commit && record["built"] == true && record["sha256"] == crate::hash::sha256_hex(&bytes)
}

/// The `tondo` a comparison runs and this one, each by its revision or path
/// and its executable's sha256, which the comparison says first. The same
/// executable on both sides compares nothing: two revisions that differ
/// outside crates/, vendor/ and Cargo.* build the same one, which `same`
/// lets through.
pub fn against_compiler(reference: &str, near: &Path, same: bool) -> Result<Compared, String> {
    let (revision, executable) = compiler(reference, near)?;
    let sha = |path: &Path| std::fs::read(path).map(|bytes| crate::hash::sha256_hex(&bytes));
    let theirs = sha(&executable).map_err(|e| format!("cannot read {}: {e}", executable.display()))?;
    let ours = std::env::current_exe().and_then(|path| sha(&path)).unwrap_or_default();
    eprintln!(
        "tondo: comparing with the tondo of {revision} (sha256 {}), this one being {}",
        &theirs[..theirs.len().min(16)],
        &ours[..ours.len().min(16)]
    );
    if theirs == ours && !same {
        return Err(format!(
            "the tondo of {reference} is this tondo, byte for byte (sha256 {}): two revisions that differ outside \
             crates/, vendor/ and Cargo.* build the same one, and a comparison of it with itself measures nothing; \
             --same compares them anyway",
            &theirs[..theirs.len().min(16)]
        ));
    }
    Ok(Compared { revision, executable, sha256: theirs, ours })
}

/// The other side of a comparison, from `against_compiler`.
pub struct Compared {
    pub revision: String,
    pub executable: PathBuf,
    pub sha256: String,
    /// This `tondo`'s sha256.
    pub ours: String,
}

impl Compared {
    /// Both sides, as a comparison's JSON keeps them.
    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({ "revision": self.revision, "sha256": self.sha256, "this_sha256": self.ours })
    }
}

/// Whether cargo's messages say it found the `tondo` executable built, and
/// did not build it again.
fn fresh_tondo(messages: &[u8]) -> bool {
    String::from_utf8_lossy(messages)
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .any(|message| {
            message["reason"] == "compiler-artifact"
                && message["target"]["name"] == "tondo"
                && message["target"]["kind"].as_array().is_some_and(|kinds| kinds.iter().any(|kind| kind == "bin"))
                && message["fresh"] == true
        })
}

/// Gives every file under `dir` the time of now.
fn touch_all(dir: &Path) -> std::io::Result<()> {
    let now = std::time::SystemTime::now();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            touch_all(&entry.path())?;
        } else if kind.is_file() {
            std::fs::File::options().write(true).open(entry.path())?.set_modified(now)?;
        }
    }
    Ok(())
}

/// The MIR passes of a release build, in their order, each followed by
/// what `after` does.
fn optimize(bodies: &mut Vec<crate::mir::Body>, program: &crate::hir::Program, sources: &SourceMap, regions: bool) {
    let types = &program.types;
    crate::captured::captured(bodies, types);
    after("captured", bodies, types, sources);
    crate::inline::inline(bodies, types);
    lower::drop_dead_cancellations(bodies, types, &program.display, true);
    after("inline", bodies, types, sources);
    crate::elide::elide(bodies, types);
    after("elide", bodies, types, sources);
    crate::thread::thread(bodies, types);
    passed("thread", bodies, types, sources);
    // In most programs no text is only measured: a debug build checks the
    // MIR again only when the pass changed it.
    if crate::measured::measured(bodies, types) {
        crate::verify::verify("measured", bodies, types, sources, false);
    }
    crate::mir_text::dump("measured", bodies, types, sources);
    crate::takes::takes(bodies, types, program);
    passed("takes", bodies, types, sources);
    crate::lends::lends(bodies, types);
    passed("lends", bodies, types, sources);
    crate::moves::moves(bodies, types, sources);
    crate::takes::settle(bodies);
    passed("moves", bodies, types, sources);
    crate::takes::tell(bodies, sources);
    crate::split::split(bodies, types, sources);
    passed("split", bodies, types, sources);
    crate::reserve::reserve(bodies, types);
    passed("reserve", bodies, types, sources);
    crate::unroll::unroll(bodies, types);
    passed("unroll", bodies, types, sources);
    crate::prove::prove(bodies, types);
    lower::drop_dead_checks(bodies, types);
    // Again: the passes since took out the releases of what was given away,
    // whose wait the check after each was for, and told apart the ways to a
    // check, some of which come straight from another.
    lower::drop_dead_cancellations(bodies, types, &program.display, false);
    passed("prove", bodies, types, sources);
    crate::split::split(bodies, types, sources);
    crate::pairs::pairs(bodies, types);
    crate::elide::drop_dead_pure(bodies);
    passed("split again", bodies, types, sources);
    crate::stack::stack(bodies, types);
    passed("stack", bodies, types, sources);
    crate::hoist::hoist(bodies, types);
    passed("hoist", bodies, types, sources);
    if !regions {
        return;
    }
    // The regions that take what the program makes and lets go, and where
    // each place's values go, for `tondo optimizations`; while it is being
    // measured, `TONDO_REGIONS=<file>` writes a line for each place, the
    // standard library's too, and `<file>.calls` what each call does with
    // the result of its callee, to tell apart the calls of a function that
    // returns what it makes. The roots are what code outside the program's
    // calls: `main` and the exports.
    let roots: Vec<usize> = program
        .main
        .iter()
        .chain(program.exports.iter().map(|export| &export.function))
        .map(|id| id.0 as usize)
        .collect();
    let clones: Vec<(usize, usize)> =
        program.clones.iter().map(|(base, clone)| (base.0 as usize, clone.0 as usize)).collect();
    let main = program.main.map(|id| id.0 as usize);
    let (verdicts, takings) = crate::regions::regions(bodies, types, sources, &roots, main, &clones);
    after("regions", bodies, types, sources);
    if let Some(path) = std::env::var_os("TONDO_REGIONS") {
        let place = |span: crate::source::Span| {
            let (file, line, _) = sources.position(span.start);
            if span == crate::source::Span::default() { "-".to_string() } else { format!("{file}:{line}") }
        };
        let lines: String = verdicts
            .iter()
            .map(|verdict| {
                let region = match (verdict.region, verdict.by_call) {
                    (true, true) => "call",
                    (true, false) => "region",
                    (false, _) => "heap",
                };
                format!("{}\t{}\t{region}\t{}\n", verdict.function, place(verdict.span), verdict.text)
            })
            .collect();
        let calls: String = takings
            .iter()
            .map(|taking| format!("{}\t{}\t{}\t{}\n", taking.caller, taking.callee, place(taking.span), taking.taken))
            .collect();
        let mut calls_path = path.clone();
        calls_path.push(".calls");
        let _ = std::fs::write(path, lines);
        let _ = std::fs::write(calls_path, calls);
    }
}

/// After a pass from `thread` on, which decide branches, the blocks no
/// way reaches emptied (`mir::cut_off`), then `after`. Before it, `inline`
/// weighs a function by all of its code, which this leaves as it was.
fn passed(stage: &str, bodies: &mut [crate::mir::Body], types: &crate::types::Types, sources: &SourceMap) {
    crate::parallel::each_mut(bodies, crate::mir::cut_off);
    after(stage, bodies, types, sources);
}

/// After each pass: the MIR checked, in a debug build of `tondo`, and
/// written as `TONDO_DUMP_MIR` asks. A live build runs no pass.
fn after(stage: &str, bodies: &[crate::mir::Body], types: &crate::types::Types, sources: &SourceMap) {
    crate::verify::verify(stage, bodies, types, sources, false);
    crate::mir_text::dump(stage, bodies, types, sources);
}

/// What a pass of a release build did, or could not do, at a place in the
/// program's own code (toolchain 7.18).
#[derive(Clone)]
pub struct Optimization {
    pub file: String,
    pub line: usize,
    pub column: usize,
    /// The functions whose code it is in: its own, and those it is inlined
    /// into.
    pub functions: Vec<String>,
    /// `inlined` or `call`, `frame` or `heap`, `unchecked` or `checked`,
    /// `arithmetic`, `unrolled` or `looped`, `reserved` or `grown`, `lent`
    /// or `counted`.
    pub kind: &'static str,
    /// What was done, to read after `source`.
    pub text: String,
    /// The first line of the code it is about.
    pub source: String,
    /// Of a call that stays a call: how many places in the function called
    /// and what it calls make values on the heap, in regions of its own and
    /// in the region its caller gives.
    pub places: Option<[usize; 3]>,
}

/// The kinds of `Optimization`, a pass's done and its not done side by side.
pub const OPTIMIZATION_KINDS: &[&str] = &[
    "inlined",
    "call",
    "frame",
    "heap",
    "unchecked",
    "checked",
    "arithmetic",
    "unrolled",
    "looped",
    "reserved",
    "grown",
    "lent",
    "counted",
    "given",
    "retained",
    "hoisted",
    "reloaded",
    "region",
];

impl Optimization {
    /// The line `tondo optimizations` writes.
    pub fn line(&self) -> String {
        let (file, line, column) = (&self.file, self.line, self.column);
        format!("{file}:{line}:{column}: `{}` {} (in {})", self.source, self.text, self.functions.join(", "))
    }

    /// As data (toolchain 7.12).
    pub fn json(&self) -> serde_json::Value {
        let mut json = serde_json::json!({
            "file": self.file, "line": self.line, "column": self.column, "functions": self.functions,
            "kind": self.kind, "text": self.text, "source": self.source,
        });
        if let Some([heap, regions, caller]) = self.places {
            json["places"] = serde_json::json!({ "heap": heap, "regions": regions, "caller": caller });
        }
        json
    }
}

/// What the passes of a release build of a checked program did in its own
/// code, in the functions whose names hold `function` and of the `kind`
/// when they are given, in; with a function, what is said of a place
/// written inside it, too, wherever the code of that place went, as the
/// copy of a function that calls its closures; in
/// the order of the source, without generating the code. What is done in
/// one copy of a place, of a loop unrolled or code inlined twice, and not
/// in another, is told as not done when it is a call or the heap, and as
/// both when it is a check.
pub fn optimizations(
    analysis: &Analysis,
    function: Option<&str>,
    kind: Option<&str>,
    into: Option<&str>,
) -> Result<Vec<Optimization>, String> {
    if let Some(kind) = kind.filter(|kind| !OPTIMIZATION_KINDS.contains(kind)) {
        return Err(format!("no kind `{kind}`: {}", OPTIMIZATION_KINDS.join(", ")));
    }
    let program = analysis.program.as_ref().expect("optimizations() requires a checked program");
    let sources = &analysis.sources;
    crate::mir_text::ask_remarks(true);
    cpu(analysis, None)?;
    let mut bodies = lower::lower(program, false, false, None);
    let named = |body: &crate::mir::Body| function.is_none_or(|name| body.name.contains(name));
    // A function `--into` opens: its own code told at its own places, the
    // library's as the program's, and nothing else.
    // By its name as the line of a call gives it, `json.whole[Config]`, or
    // as the program writes it, `json.decode`, or its last part.
    let opened = |body: &crate::mir::Body| {
        let base = body.name.split('[').next().unwrap_or_default();
        into.is_some_and(|name| {
            let dotted = format!(".{name}");
            body.name == name || base == name || base.ends_with(&dotted) || body.name.ends_with(&dotted)
        })
    };
    // Where each function asked for is written, from its name to its last
    // statement, known before inlining mixes other functions' code in.
    let written: Vec<crate::source::Span> = match function {
        Some(_) => bodies
            .iter()
            .filter(|body| named(body))
            .map(|body| {
                let end = body.starts.iter().map(|(_, _, span)| span.end).fold(body.span.end, u32::max);
                crate::source::Span::new(body.span.start, end)
            })
            .collect(),
        None => Vec::new(),
    };
    if !analysis.meta {
        optimize(&mut bodies, program, sources, regions(analysis));
    }
    crate::mir_text::ask_remarks(false);
    if let Some(name) = into.filter(|_| !bodies.iter().any(|body| opened(body) && body.copy_of.is_none())) {
        return Err(format!(
            "no function `{name}` in a release build of the code: `--into` takes a function it calls, by its name as \
             the line of the call gives it, as `json.whole[Config]`, or as the program writes it, as `json.decode`"
        ));
    }
    let mut found = Vec::new();
    let inside = |span: crate::source::Span| written.iter().any(|w| w.start <= span.start && span.end <= w.end);
    for body in &bodies {
        if into.is_some() && (!opened(body) || body.copy_of.is_some()) {
            continue;
        }
        // What a loop unrolled or code inlined twice does in one copy of
        // a place and not in another: a call or the heap is told as such,
        // and a check one copy drops and another keeps as both.
        let worse = |kind: &str| match kind {
            "inlined" => "call",
            "frame" => "heap",
            "checked" => "unchecked",
            "unrolled" => "looped",
            "reserved" => "grown",
            "lent" => "counted",
            "given" => "retained",
            "hoisted" => "reloaded",
            _ => "",
        };
        let told: std::collections::HashSet<_> =
            body.remarks.iter().map(|r| (r.kind, r.span.start, r.span.end)).collect();
        let kept = |remark: &crate::mir::Remark| told.contains(&("checked", remark.span.start, remark.span.end));
        for remark in &body.remarks {
            if told.contains(&(worse(remark.kind), remark.span.start, remark.span.end))
                || kind.is_some_and(|kind| kind != remark.kind)
            {
                continue;
            }
            // Where it is said: at its own place in the program's code; one
            // in the standard library's code copied into the program's, at
            // the program's call that brought it, as of that function, when
            // it costs.
            let library = |span: crate::source::Span| {
                let file = sources.file_of(span.start);
                file.dependency || file.logical.starts_with("<std>/")
            };
            // A place's code on its first line, cut short.
            let clipped = |span: crate::source::Span| {
                let code = sources.slice(span).lines().next().unwrap_or("").trim().to_string();
                match code.chars().count() > 50 {
                    true => format!("{}…", code.chars().take(49).collect::<String>()),
                    false => code,
                }
            };
            let sites: Vec<(crate::source::Span, Option<String>)> = match library(remark.span) {
                false => vec![(remark.span, None)],
                true if into.is_some() => vec![(remark.span, None)],
                // Where a region puts what the library makes: what reaches
                // the program, or all of it when the kind is asked for.
                true if remark.kind == "region" && !remark.given && kind != Some("region") => Vec::new(),
                true if matches!(remark.kind, "checked" | "heap" | "call" | "counted" | "grown" | "region") => {
                    // The copy it is of, when its pass knows it; else every
                    // copy of its place.
                    let copies = match remark.scope {
                        Some(scope) => called_for(body, scope, &library).into_iter().collect(),
                        None => copied_into(body, remark.span, &library),
                    };
                    copies
                        .into_iter()
                        .map(|(call, function)| (call, Some(format!("in `{function}`, `{}` ", clipped(remark.span)))))
                        .collect()
                }
                true => Vec::new(),
            };
            for (site, of) in sites {
                if into.is_none() && !named(body) && !inside(site) {
                    continue;
                }
                let (name, line, column) = sources.position(site.start);
                let first = sources.slice(site).lines().next().unwrap_or("").trim();
                let source = match first.chars().count() > 60 {
                    true => format!("{}…", first.chars().take(59).collect::<String>()),
                    false => first.to_string(),
                };
                let mut text = match remark.kind == "unchecked" && kept(remark) {
                    true => format!("{}, in one copy of the code; another keeps the check", remark.text),
                    false => remark.text.clone(),
                };
                // The code that keeps it, as the program writes it: for the
                // standard library's code, the call that brought it, of the
                // copy it is in when its scope is known.
                let by =
                    remark.by.filter(|(by, _)| *by != crate::source::Span::default()).and_then(|(by, scope)| {
                        match (library(by), scope) {
                            (false, _) => Some(by),
                            (true, Some(scope)) => called_for(body, scope, &library).map(|(call, _)| call),
                            (true, None) => copied_into(body, by, &library).first().map(|(call, _)| *call),
                        }
                    });
                // The call the remark is told at names no code that keeps
                // the value: what keeps it is the library's, in that call.
                if let Some(by) = by.filter(|by| *by != site) {
                    let (_, line, column) = sources.position(by.start);
                    text = format!("{text}: `{}` at {line}:{column}", clipped(by));
                }
                if let Some(of) = of {
                    text = format!("{of}{text}");
                }
                found.push(Optimization {
                    file: name,
                    line,
                    column,
                    functions: vec![body.name.clone()],
                    kind: remark.kind,
                    text,
                    source,
                    places: remark.places,
                });
            }
        }
    }
    let key = |o: &Optimization| (o.file.clone(), o.line, o.column, o.kind, o.text.clone());
    found.sort_by(|a, b| key(a).cmp(&key(b)).then_with(|| a.functions.cmp(&b.functions)));
    let mut grouped: Vec<Optimization> = Vec::new();
    for o in found {
        match grouped.last_mut() {
            Some(last) if key(last) == key(&o) => {
                if !last.functions.contains(&o.functions[0]) {
                    last.functions.extend(o.functions);
                }
            }
            _ => grouped.push(o),
        }
    }
    Ok(grouped)
}

/// The call of the program's code that the inlined scope `scope` is a copy
/// for, through the copies of the library's code it is in, with the
/// function of the innermost copy.
fn called_for(
    body: &crate::mir::Body,
    scope: u32,
    library: &impl Fn(crate::source::Span) -> bool,
) -> Option<(crate::source::Span, String)> {
    let (mut scope, mut function) = (Some(scope), None);
    while let Some(at) = scope {
        let inlined = body.inlined.get(at as usize)?;
        function.get_or_insert_with(|| inlined.name.clone());
        if !library(inlined.call) {
            return Some((inlined.call, function.unwrap_or_default()));
        }
        scope = inlined.parent;
    }
    None
}

/// The program's calls whose inlined code holds a statement at `span`, of
/// the standard library or a dependency, each with the function inlined
/// there that the statement is of.
fn copied_into(
    body: &crate::mir::Body,
    span: crate::source::Span,
    library: &impl Fn(crate::source::Span) -> bool,
) -> Vec<(crate::source::Span, String)> {
    let mut sites = Vec::new();
    for (index, block) in body.blocks.iter().enumerate() {
        let here = block
            .stmts
            .iter()
            .any(|statement| matches!(statement, crate::mir::Statement::Assign(_, _, at) if *at == span));
        if !here {
            continue;
        }
        let (mut scope, mut function) = (body.scopes.get(index).copied().flatten(), None);
        while let Some(at) = scope {
            let inlined = &body.inlined[at as usize];
            function.get_or_insert_with(|| inlined.name.clone());
            if !library(inlined.call) {
                sites.push((inlined.call, function.clone().unwrap_or_default()));
                break;
            }
            scope = inlined.parent;
        }
    }
    sites.sort_by_key(|(call, name)| (call.start, call.end, name.clone()));
    sites.dedup();
    sites
}

/// What a release build made of the code at `path` as the git revision
/// `reference` has it, and of the code as it is: what only the revision
/// has, and what only the code has. A place is known by its file, code,
/// kind, text and functions rather than its line, which a change moves.
pub fn optimizations_against(
    path: &Path,
    reference: &str,
    function: Option<&str>,
    kind: Option<&str>,
    tests: bool,
) -> Result<(String, Vec<Optimization>, Vec<Optimization>), String> {
    let now = side(analyzed(path, tests)?, "the code as it is does not compile")?;
    let now = optimizations(&now, function, kind, None)?;
    let (commit, dir) = revision(path, reference)?;
    let then = side(analyzed(&dir, tests)?, &revision_refused(reference))
        .map_err(|why| as_given(&why, &commit, &dir, path))?;
    // A file on its own is named as given, the revision's in the cache.
    let (cached, given) = (dir.display().to_string(), path.display().to_string());
    let mut then = optimizations(&then, function, kind, None)?;
    for optimization in &mut then {
        if let Some(rest) = optimization.file.strip_prefix(&cached) {
            optimization.file = format!("{given}{rest}");
        }
    }
    let (gone, new) = optimization_changes(then, now);
    Ok((commit, gone, new))
}

/// What a release build made that it no longer makes, and what it makes
/// that it did not, of the same places.
fn optimization_changes(then: Vec<Optimization>, now: Vec<Optimization>) -> (Vec<Optimization>, Vec<Optimization>) {
    let key = |o: &Optimization| (o.file.clone(), o.source.clone(), o.kind, o.text.clone(), o.functions.clone());
    let only = |these: Vec<Optimization>, others: &[Optimization]| {
        let mut left: std::collections::HashMap<_, usize> = std::collections::HashMap::new();
        others.iter().for_each(|o| *left.entry(key(o)).or_default() += 1);
        these
            .into_iter()
            .filter(|o| match left.get_mut(&key(o)) {
                Some(count) if *count > 0 => {
                    *count -= 1;
                    false
                }
                _ => true,
            })
            .collect::<Vec<_>>()
    };
    let gone = only(then.clone(), &now);
    let new = only(now, &then);
    (gone, new)
}

/// What a comparison of two compilers says of code this one refuses.
const NOT_WITH_THIS: &str = "the code does not compile with this tondo";

/// One side of a comparison, which must compile: `refused` says which side
/// it is when it does not, and its diagnostics why.
fn side(analysis: Analysis, refused: &str) -> Result<Analysis, String> {
    match analysis.program.is_some() {
        true => Ok(analysis),
        false => Err(nothing_to_compare(refused, &analysis.diags.render(&analysis.sources))),
    }
}

fn revision_refused(reference: &str) -> String {
    format!("the code of {reference} does not compile")
}

/// What is said of the code of the revision `commit`, whose files are in the
/// cache at `dir`, with the names the files at `path` have; those beside the
/// project, as a package it depends on, with the names they have here.
fn as_given(said: &str, commit: &str, dir: &Path, path: &Path) -> String {
    let within = |path: &Path| match path.display().to_string().trim_end_matches('/') {
        "" | "." => String::new(),
        path => format!("{path}/"),
    };
    let said = match path.is_dir() {
        true => said.replace(&within(dir), &within(path)),
        false => said.replace(&dir.display().to_string(), &path.display().to_string()),
    };
    // Where the repository is, in the cache and here.
    let tree = dir.ancestors().find(|at| at.ends_with(commit)).unwrap_or(dir);
    let below = dir.strip_prefix(tree).map_or(0, |rest| rest.components().count());
    let (Ok(given), Ok(here)) = (path.canonicalize(), std::env::current_dir()) else { return said };
    let root = given.ancestors().nth(below).unwrap_or(&given);
    // From the working directory, or whole when it is outside, as any place.
    let said = match here.strip_prefix(root) {
        Ok(rest) => said.replace(&within(&tree.join(rest)), ""),
        Err(_) => said,
    };
    said.replace(&within(tree), &within(root.strip_prefix(&here).unwrap_or(root)))
}

fn nothing_to_compare(refused: &str, said: &str) -> String {
    format!("{refused}, so there is nothing to compare:\n{said}").trim_end().to_string()
}

/// Whether the tests of the code at `path` compile, before another `tondo`
/// is asked to measure them.
pub fn tests_compile(path: &Path, library: bool) -> Result<(), String> {
    side(analyze_tests(path, library)?, NOT_WITH_THIS).map(|_| ())
}

/// Why the tests of the code at `path`, those of a library for C when
/// `library`, do not compile with the `tondo` at `compiler`, or None when
/// that is not what stopped it.
pub fn tests_refused(path: &Path, library: bool, compiler: &Path) -> Option<String> {
    let asked = [("check", "--library"), ("optimizations", "--tests")];
    asked[if library { 0 } else { 1 }..].iter().find_map(|(command, flag)| {
        let mut asking = std::process::Command::new(compiler);
        asking.arg(command).arg(path).arg(flag);
        told(asking, compiler).err().filter(|why| why.starts_with("the code does not compile"))
    })
}

/// The `tondo` at `compiler`, asked with `command` for what it makes of the
/// code at `path`, as this command was asked: for the same level of processor,
/// and without logpoints or regions where this one has none.
fn asked_alike(compiler: &Path, command: &str, path: &Path, tests: bool) -> std::process::Command {
    let mut asked = std::process::Command::new(compiler);
    asked.arg(command).arg(path);
    let level = asked_cpu();
    if !level.is_empty() {
        asked.args(["--cpu", &level]);
    }
    let off = |flag: &std::sync::atomic::AtomicBool| flag.load(std::sync::atomic::Ordering::Relaxed);
    for (flag, given) in
        [("--tests", tests), ("--no-logpoints", off(&NO_LOGPOINTS)), ("--no-lifetimes", off(&NO_LIFETIMES))]
    {
        if given {
            asked.arg(flag);
        }
    }
    asked
}

/// What the `tondo` at `compiler` answers to `command`, an `asm` or an
/// `optimizations`, with `--json`. When the code does not compile with it,
/// its diagnostics are asked for again as it shows them to people.
fn told(mut command: std::process::Command, compiler: &Path) -> Result<serde_json::Value, String> {
    let run = |command: &mut std::process::Command| {
        command.output().map_err(|e| format!("cannot run {}: {e}", compiler.display()))
    };
    let mut shown = std::process::Command::new(compiler);
    shown.args(command.get_args());
    let ran = run(command.arg("--json"))?;
    let told: serde_json::Value = serde_json::from_slice(&ran.stdout).map_err(|_| {
        format!("{} said nothing of the code: {}", compiler.display(), String::from_utf8_lossy(&ran.stderr).trim())
    })?;
    if told["ok"] == true {
        return Ok(told);
    }
    if told["diagnostics"].is_array() {
        let refused = format!("the code does not compile with the tondo at {}", compiler.display());
        return Err(nothing_to_compare(&refused, &String::from_utf8_lossy(&run(&mut shown)?.stderr)));
    }
    let why = told["message"].as_str().unwrap_or("it does not say why");
    Err(format!("{} could not build the code: {why}", compiler.display()))
}

/// What another `tondo` makes of the code and this one does not, and the
/// other way round (toolchain 7.18): it says what it made with `--json`.
pub fn optimizations_compiler(
    path: &Path,
    compiler: &Path,
    function: Option<&str>,
    kind: Option<&str>,
    tests: bool,
) -> Result<(Vec<Optimization>, Vec<Optimization>), String> {
    let now = optimizations(&side(analyzed(path, tests)?, NOT_WITH_THIS)?, function, kind, None)?;
    let mut command = asked_alike(compiler, "optimizations", path, tests);
    function.map(|name| command.args(["--function", name]));
    kind.map(|kind| command.args(["--kind", kind]));
    let told = told(command, compiler)?;
    let text = |value: &serde_json::Value| value.as_str().unwrap_or_default().to_string();
    let then = told["optimizations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|o| {
            let kind = OPTIMIZATION_KINDS.iter().find(|k| **k == o["kind"].as_str().unwrap_or_default())?;
            Some(Optimization {
                file: text(&o["file"]),
                line: o["line"].as_u64().unwrap_or(0) as usize,
                column: o["column"].as_u64().unwrap_or(0) as usize,
                functions: o["functions"].as_array().into_iter().flatten().map(text).collect(),
                kind,
                text: text(&o["text"]),
                source: text(&o["source"]),
                places: o["places"].as_object().map(|places| {
                    ["heap", "regions", "caller"]
                        .map(|key| places.get(key).and_then(|n| n.as_u64()).unwrap_or(0) as usize)
                }),
            })
        })
        .collect();
    Ok(optimization_changes(then, now))
}

/// What changed against a revision, as `tondo optimizations --against`
/// writes it: what only the revision has, then what only the code has.
pub fn changed_text(reference: &str, commit: &str, gone: &[Optimization], new: &[Optimization]) -> String {
    if gone.is_empty() && new.is_empty() {
        return format!("a release build makes of the code what it made of {reference}\n");
    }
    let short = match commit.len() {
        0 => String::new(),
        _ => format!(" ({})", &commit[..commit.len().min(12)]),
    };
    let mut text = String::new();
    if !gone.is_empty() {
        text.push_str(&format!("only in {reference}{short}:\n"));
        gone.iter().for_each(|o| text.push_str(&format!("  {}\n", o.line())));
    }
    if !new.is_empty() {
        text.push_str("only now:\n");
        new.iter().for_each(|o| text.push_str(&format!("  {}\n", o.line())));
    }
    text
}

/// The machine code of the runtime's functions named `function` (toolchain
/// 7.19), as this `tondo` links it into programs: by the name, demangled,
/// or by a part of the names of a few. What each calls or reads is named
/// by its relocation, so that a diff compares what it calls.
pub fn runtime_assembly(function: &str) -> Result<Vec<Assembly>, String> {
    runtime_assembly_of(Some(function))
}

/// The machine code of all the runtime's own functions, its `tondo_rt_`
/// entries and the crate's functions they did not inline, as `asm
/// --runtime --all` lists them; not those of the crates it uses.
pub fn runtime_assembly_own() -> Result<Vec<Assembly>, String> {
    runtime_assembly_of(None)
}

/// The uses of a thread-local's address after a call that may switch the
/// task, in the runtime this `tondo` links into programs (toolchain 7.19).
pub fn runtime_thread_locals() -> Result<crate::thread_locals::Report, String> {
    crate::thread_locals::check(&runtime_archive()?)
}

/// The archive of the runtime this `tondo` links into programs.
pub(crate) fn runtime_archive() -> Result<Vec<u8>, String> {
    let path = carried("libtondo_runtime", RUNTIME)?;
    std::fs::read(&path).map_err(|e| format!("cannot read the runtime: {e}"))
}

/// The machine code of the runtime's functions named `function`, or of
/// all its own with none.
fn runtime_assembly_of(function: Option<&str>) -> Result<Vec<Assembly>, String> {
    runtime_assembly_in(&carried("libtondo_runtime", RUNTIME)?, function)
}

/// The machine code of the functions named `function`, or of all the
/// runtime's own, in the runtime's archive at `path`.
fn runtime_assembly_in(path: &Path, function: Option<&str>) -> Result<Vec<Assembly>, String> {
    use object::{Object, ObjectSection, ObjectSymbol};
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read the runtime: {e}"))?;
    let archive = object::read::archive::ArchiveFile::parse(&*bytes).map_err(|e| format!("the runtime: {e}"))?;
    let mut found: Vec<Assembly> = Vec::new();
    let mut named: Vec<String> = Vec::new();
    for member in archive.members().flatten() {
        let Ok(data) = member.data(&*bytes) else { continue };
        let Ok(file) = object::File::parse(data) else { continue };
        // Mach-O starts every name with `_`, and gives a function no size:
        // it ends where the next symbol of its section starts.
        let macho = file.format() == object::BinaryFormat::MachO;
        let plain =
            |raw: &'_ str| -> String { if macho { raw.strip_prefix('_').unwrap_or(raw) } else { raw }.to_string() };
        let name = |raw: &str| format!("{:#}", rustc_demangle::demangle(&plain(raw)));
        let mut starts: Vec<(usize, u64)> = file
            .symbols()
            .filter(|symbol| !symbol.is_undefined())
            .filter_map(|symbol| Some((symbol.section_index()?.0, symbol.address())))
            .collect();
        starts.sort_unstable();
        for symbol in file.symbols() {
            if symbol.kind() != object::SymbolKind::Text || symbol.is_undefined() {
                continue;
            }
            let Ok(raw) = symbol.name() else { continue };
            let shown = name(raw);
            match function {
                None if !(shown.starts_with("tondo_rt_") || shown.starts_with("tondo_runtime::")) => continue,
                None => {}
                Some(function) => {
                    let exact = shown == function || plain(raw) == function;
                    if !exact && !shown.contains(function) {
                        continue;
                    }
                    if exact {
                        (found, named) = (Vec::new(), vec![shown.clone()]);
                    } else if named.len() == 1 && (named[0] == function) {
                        continue;
                    } else {
                        named.push(shown.clone());
                    }
                }
            }
            let Some(section) = symbol.section_index().and_then(|index| file.section_by_index(index).ok()) else {
                continue;
            };
            let Ok(code) = section.data() else { continue };
            let size = match symbol.size() {
                0 => {
                    let at = (section.index().0, symbol.address());
                    let next = starts.iter().find(|&&other| other.0 == at.0 && other.1 > at.1).map(|other| other.1);
                    next.unwrap_or(section.address() + section.size()).saturating_sub(symbol.address())
                }
                size => size,
            };
            if size == 0 {
                continue;
            }
            let start = (symbol.address() - section.address()) as usize;
            let Some(code) = code.get(start..start + size as usize) else { continue };
            // What each place of it calls or reads, by the relocations.
            let targets: Vec<(usize, String)> = section
                .relocations()
                .filter(|(at, _)| (start..start + code.len()).contains(&(*at as usize)))
                .filter_map(|(at, relocation)| match relocation.target() {
                    object::RelocationTarget::Symbol(index) => {
                        let target = file.symbol_by_index(index).ok()?;
                        Some((at as usize - start, name(target.name().ok()?)))
                    }
                    _ => None,
                })
                .collect();
            let instructions = crate::disassembly::decode(code)
                .into_iter()
                .map(|(offset, length, text)| Instruction {
                    offset,
                    bytes: code[offset..offset + length].iter().map(|b| format!("{b:02x}")).collect(),
                    text,
                    target: targets
                        .iter()
                        .find(|(at, _)| (offset..offset + length).contains(at))
                        .map(|(_, name)| name.clone()),
                    at: None,
                })
                .collect();
            found.push(Assembly {
                function: shown,
                size: code.len(),
                constants: 0,
                instructions,
                lines: Vec::new(),
                ir: None,
                rules: Vec::new(),
                origin: Origin::Own,
            });
        }
    }
    let Some(function) = function else { return Ok(found) };
    match found.len() {
        0 => Err(format!("the runtime has no function named `{function}`")),
        1..=8 => Ok(found),
        many => Err(format!(
            "{many} functions of the runtime hold `{function}` in their names: name one, as `{}`",
            named.iter().take(5).cloned().collect::<Vec<_>>().join("`, `")
        )),
    }
}

/// An instruction of a function a release build made (toolchain 7.19):
/// where it is in the function, its bytes and text, what it calls or
/// reads when a relocation names it, and the place of the program its
/// statement is at.
pub struct Instruction {
    pub offset: usize,
    pub bytes: String,
    pub text: String,
    pub target: Option<String>,
    pub at: Option<(String, usize)>,
}

/// The machine code a release build makes of a function, by instruction,
/// with what the passes said of its lines, and its IR before and after
/// Cranelift optimizes it when asked.
pub struct Assembly {
    pub function: String,
    pub size: usize,
    /// The bytes of constants after its instructions, which they read.
    pub constants: usize,
    pub instructions: Vec<Instruction>,
    /// The code of each line its instructions are at, and what `tondo
    /// optimizations` tells of it.
    pub lines: Vec<((String, usize), String, Vec<String>)>,
    pub ir: Option<(String, String)>,
    /// The ISLE rules Cranelift applied to it, with `--rules`: the term,
    /// where the rule is, how many times, and whether it is Tondo's.
    pub rules: Vec<(String, String, u64, bool)>,
    pub origin: Origin,
}

/// Whose code a function of `tondo asm` is (toolchain 7.19).
#[derive(Clone, Debug, PartialEq)]
pub enum Origin {
    /// The program's own, or the runtime's.
    Own,
    /// An instance of the standard library or of a dependency, of the
    /// module named.
    Library(String),
    /// Glue the compiler made for a type, named by it.
    Glue,
}

/// The machine code a release build of a checked program makes of the
/// functions named `function`, or, when none is, of those whose names hold
/// it, glue too; or with no `function`, of every function of the program's
/// own code, and with `reached` of the instances of the standard library
/// and of the dependencies it reaches and of its glue; without linking it,
/// and with their IR when `ir` asks.
pub fn assembly(analysis: &Analysis, function: Option<&str>, ir: bool, reached: bool) -> Result<Vec<Assembly>, String> {
    assembly_with(analysis, function, ir, false, reached)
}

/// As `assembly`, with the ISLE rules Cranelift applied to each function
/// when `rules` asks, in a `tondo` built with its feature `rules`.
pub fn assembly_with(
    analysis: &Analysis,
    function: Option<&str>,
    ir: bool,
    rules: bool,
    reached: bool,
) -> Result<Vec<Assembly>, String> {
    if rules && !cfg!(feature = "rules") {
        return Err("this tondo does not log the rules Cranelift applies: build one that does with `cargo build --release -p tondo --features rules`".into());
    }
    let program = analysis.program.as_ref().expect("assembly() requires a checked program");
    let sources = &analysis.sources;
    let own = |body: &crate::mir::Body| {
        let file = sources.file_of(body.span.start);
        body.span != crate::source::Span::default() && !file.dependency && !file.logical.starts_with("<std>/")
    };
    cpu(analysis, None)?;
    let bodies = lower::lower(program, false, false, None);
    let library = |body: &crate::mir::Body| body.span != crate::source::Span::default() && !own(body);
    let exact = function.is_some_and(|name| bodies.iter().any(|body| body.name == name));
    let (mut names, glue): (std::collections::HashSet<String>, Option<String>) = match function {
        Some(name) if exact => (std::iter::once(name.to_string()).collect(), None),
        Some(name) => (
            bodies.iter().filter(|body| body.name.contains(name)).map(|body| body.name.clone()).collect(),
            Some(name.to_string()),
        ),
        None => (
            bodies.iter().filter(|body| own(body) || reached && library(body)).map(|body| body.name.clone()).collect(),
            reached.then(String::new),
        ),
    };
    names.retain(|name| !name.is_empty());
    let origins: std::collections::HashMap<&str, Origin> = bodies
        .iter()
        .filter(|body| library(body))
        .map(|body| (body.name.as_str(), Origin::Library(sources.file_of(body.span.start).module.clone())))
        .collect();
    crate::codegen::keep_code(Some(crate::codegen::Asked { names, glue, ir, rules }));
    let built = compile(analysis, false, None, None);
    crate::codegen::keep_code(None);
    built?;
    let mut kept = crate::codegen::kept_code();
    // A glue named whole is that one alone, as a function is, with each
    // version a build makes of it for a wider level.
    if let Some(name) = function.filter(|name| kept.iter().any(|kept| kept.name == *name)) {
        kept.retain(|kept| kept.name.trim_end_matches(" (x86-64-v3)") == name);
    }
    if kept.is_empty() {
        let named = function.map_or("of the program's own".to_string(), |name| format!("named `{name}`"));
        return Err(format!(
            "a release build has no code of a function {named}: no function holds that name, or every call of it is inlined, which `tondo optimizations` tells"
        ));
    }
    kept.sort_by(|a, b| a.name.cmp(&b.name));
    let sources = &analysis.sources;
    let told = optimizations(analysis, None, None, None)?;
    let mut assemblies = Vec::new();
    for kept in kept {
        let place = |start: u32| {
            let (file, line, _) = sources.position(start);
            (file, line)
        };
        let at = |offset: usize| {
            let run = kept.lines.partition_point(|&(start, _)| start as usize <= offset).checked_sub(1)?;
            kept.lines[run].1.map(place)
        };
        let code = &kept.bytes[..kept.code_end.min(kept.bytes.len())];
        let instructions: Vec<Instruction> = crate::disassembly::decode(code)
            .into_iter()
            .map(|(offset, length, text)| Instruction {
                offset,
                bytes: kept.bytes[offset..offset + length].iter().map(|b| format!("{b:02x}")).collect(),
                text,
                target: kept
                    .targets
                    .iter()
                    .find(|(at, _)| (offset..offset + length).contains(&(*at as usize)))
                    .map(|(_, name)| name.clone()),
                at: at(offset),
            })
            .collect();
        let mut lines: Vec<((String, usize), String, Vec<String>)> = Vec::new();
        for start in kept.lines.iter().filter_map(|&(_, start)| start) {
            let (file, line) = place(start);
            if lines.iter().any(|(at, ..)| *at == (file.clone(), line)) {
                continue;
            }
            let code = sources.file_of(start).line_text(line).trim().to_string();
            let remarks = told
                .iter()
                .filter(|o| o.file == file && o.line == line && o.functions.contains(&kept.name))
                .map(|o| format!("`{}` {}", o.source, o.text))
                .collect();
            lines.push(((file, line), code, remarks));
        }
        // What a turn of each loop runs, first at the loop's line, which
        // the unrolling pass told of.
        let of_kind = |kinds: &[&str]| -> Vec<(String, usize)> {
            let told = told.iter().filter(|o| kinds.contains(&o.kind) && o.functions.contains(&kept.name));
            told.map(|o| (o.file.clone(), o.line)).collect()
        };
        let (loops, unrolled) = (of_kind(&["unrolled", "looped"]), of_kind(&["unrolled"]));
        let mut turned = turns(&kept.blocks, &instructions, &loops);
        // A loop that runs four turns at a time has the code of four, in as
        // many versions as the passes made of it, and one for the last
        // turns: the smallest, whose fewest instructions the code of four
        // has twice at least.
        turned.sort_by_key(|(at, turn)| (at.clone(), std::cmp::Reverse(turn.1)));
        let least = |at: &(String, usize)| turned.iter().filter(|(other, _)| other == at).map(|(_, t)| t.0).min();
        let mut said = Vec::new();
        for (at, turn) in &turned {
            let several = turned.iter().filter(|(other, _)| other == at).count() > 1;
            let what = match (unrolled.contains(at), several) {
                (false, _) => "a turn of the loop runs",
                (true, false) => "a turn of its code runs",
                (true, true) if least(at).is_some_and(|least| turn.0 >= 2 * least) => "four turns at once run",
                (true, true) => "a turn of the last ones, one at a time, runs",
            };
            said.push((at.clone(), turn_text(what, *turn)));
        }
        for (at, turn) in said.into_iter().rev() {
            if let Some((.., remarks)) = lines.iter_mut().find(|(place, ..)| *place == at) {
                remarks.insert(0, turn);
            }
        }
        let constants = kept.bytes.len() - code.len();
        let (function, size, ir, rules) = (kept.name, kept.bytes.len(), kept.ir, kept.rules);
        let origin = match kept.glue {
            true => Origin::Glue,
            false => origins.get(function.trim_end_matches(" (x86-64-v3)")).cloned().unwrap_or(Origin::Own),
        };
        assemblies.push(Assembly { function, size, constants, instructions, lines, ir, rules, origin });
    }
    Ok(assemblies)
}

/// What a turn of each innermost loop of a function's machine code runs
/// on its common path, the blocks that are not cold, as a check's panic or
/// an array's growing are, from its head back to it (toolchain 7.19): at
/// the place of its head, the fewest and the most instructions, and of
/// them the most checks, branches to a cold block, and calls. The place is
/// the line of `loops`, those of loops in the source, that the loop's code
/// or the code beside it is of, as a loop that runs four turns at a time
/// tests its range after; or else the first line of the program's own code
/// in it, which a loop over an iterator of the standard library starts
/// with; or else its head's.
fn turns(
    blocks: &(Vec<u32>, Vec<(u32, u32)>, Option<u32>),
    instructions: &[Instruction],
    loops: &[(String, usize)],
) -> Vec<((String, usize), Turn)> {
    let (starts, edges, cold) = blocks;
    let mut starts = starts.clone();
    starts.sort_unstable();
    starts.dedup();
    let n = starts.len();
    let mut successors = vec![Vec::new(); n];
    for &(from, to) in edges {
        let (Ok(from), Ok(to)) = (starts.binary_search(&from), starts.binary_search(&to)) else { continue };
        if !successors[from].contains(&to) {
            successors[from].push(to);
        }
    }
    let hot = |block: usize| cold.is_none_or(|cold| starts[block] < cold);
    // Each block's instructions, its calls, the places they are of, and
    // its last.
    let (mut count, mut calls, mut places, mut last) = (vec![0; n], vec![0; n], vec![Vec::new(); n], vec![None; n]);
    for instruction in instructions {
        let Some(block) = starts.partition_point(|&start| start as usize <= instruction.offset).checked_sub(1) else {
            continue;
        };
        count[block] += 1;
        let text = instruction.text.as_str();
        if text.starts_with("call") || text.starts_with("bl ") || text.starts_with("blr ") {
            calls[block] += 1;
        }
        if let Some(at) = instruction.at.as_ref().filter(|at| !places[block].contains(*at)) {
            places[block].push(at.clone());
        }
        last[block] = Some(instruction);
    }
    // A block said to go to itself does so when its last instruction jumps
    // to its start: an empty block between, which the code has not, leaves
    // the edge otherwise.
    for (block, successors) in successors.iter_mut().enumerate() {
        if last[block].and_then(branch_target) != Some(starts[block] as usize) {
            successors.retain(|&to| to != block);
        }
    }
    let checks: Vec<usize> = (0..n).map(|block| successors[block].iter().filter(|&&to| !hot(to)).count()).collect();
    // The edges back to a block still on a walk from the entry, which are
    // the loops' in the code a structured program makes.
    let (mut state, mut back, mut walk) = (vec![0u8; n], Vec::new(), vec![(0, 0)]);
    if n > 0 {
        state[0] = 1;
    }
    while let Some(top) = walk.len().checked_sub(1).filter(|_| n > 0) {
        let (block, next) = walk[top];
        match successors[block].get(next) {
            Some(&to) => {
                walk[top].1 += 1;
                match state[to] {
                    0 => {
                        state[to] = 1;
                        walk.push((to, 0));
                    }
                    1 => back.push((block, to)),
                    _ => {}
                }
            }
            None => {
                state[block] = 2;
                walk.pop();
            }
        }
    }
    let mut predecessors = vec![Vec::new(); n];
    for (from, to) in successors.iter().enumerate() {
        for &to in to {
            predecessors[to].push(from);
        }
    }
    // Each loop by its head: the blocks that reach one that goes back to it
    // without passing it.
    let mut found_loops: std::collections::BTreeMap<usize, Vec<bool>> = Default::default();
    for &(latch, head) in &back {
        let body = found_loops.entry(head).or_insert_with(|| (0..n).map(|block| block == head).collect());
        let mut work = vec![latch];
        while let Some(block) = work.pop() {
            if !body[block] {
                body[block] = true;
                work.extend(&predecessors[block]);
            }
        }
    }
    let heads: Vec<usize> = found_loops.keys().copied().collect();
    let mut found = Vec::new();
    for (&head, body) in &found_loops {
        if !hot(head) || heads.iter().any(|&other| other != head && body[other]) {
            continue;
        }
        let beside = (0..n).filter(|&block| {
            !body[block] && (predecessors[head].contains(&block) || predecessors[block].iter().any(|&from| body[from]))
        });
        let mut near = (0..n).filter(|&block| body[block]).chain(beside).flat_map(|block| &places[block]);
        let own = (0..n).filter(|&block| body[block]).flat_map(|block| &places[block]);
        let own = own.filter(|(file, _)| !file.starts_with("<std>/"));
        let first = own.clone().next().map(|(file, _)| file);
        let own = own.filter(|(file, _)| Some(file) == first).min_by_key(|(_, line)| *line);
        let Some(at) = near.find(|at| loops.contains(*at)).or(own).or(places[head].first()).cloned() else { continue };
        let inside = |block: usize| block != head && body[block] && hot(block);
        // The blocks from the head, each after those that go to it.
        let (mut order, mut seen, mut walk) = (Vec::new(), vec![false; n], vec![(head, 0)]);
        seen[head] = true;
        while let Some(top) = walk.len().checked_sub(1) {
            let (block, next) = walk[top];
            match successors[block].get(next) {
                Some(&to) => {
                    walk[top].1 += 1;
                    if inside(to) && !seen[to] {
                        seen[to] = true;
                        walk.push((to, 0));
                    }
                }
                None => {
                    order.push(block);
                    walk.pop();
                }
            }
        }
        order.reverse();
        // The fewest and the most instructions to each block, and the most
        // checks and calls.
        let mut ways: Vec<Option<Turn>> = vec![None; n];
        ways[head] = Some((count[head], count[head], checks[head], calls[head]));
        let join = |a: Turn, b: Turn| (a.0.min(b.0), a.1.max(b.1), a.2.max(b.2), a.3.max(b.3));
        for &block in &order {
            let Some((least, most, checked, called)) = ways[block] else { continue };
            for &to in successors[block].iter().filter(|&&to| inside(to)) {
                let way = (least + count[to], most + count[to], checked + checks[to], called + calls[to]);
                ways[to] = Some(ways[to].map_or(way, |known| join(known, way)));
            }
        }
        let latches = (0..n).filter(|&block| body[block] && hot(block) && successors[block].contains(&head));
        if let Some(turn) = latches.filter_map(|block| ways[block]).reduce(join) {
            found.push((at, turn));
        }
    }
    found
}

/// What a turn of a loop runs: the fewest and the most instructions, and
/// the most checks and calls among them.
type Turn = (usize, usize, usize, usize);

/// Where a jump goes, from the distance its text gives: from the next
/// instruction on x86-64, from itself on AArch64.
fn branch_target(instruction: &Instruction) -> Option<usize> {
    let (_, distance) = instruction.text.rsplit_once('$')?;
    let negative = distance.starts_with('-');
    let digits = distance.get(1..)?.trim_start_matches("0x");
    let digits = &digits[..digits.find(|c: char| !c.is_ascii_hexdigit()).unwrap_or(digits.len())];
    let distance = i64::from_str_radix(digits, 16).ok()?;
    let from = match cfg!(target_arch = "x86_64") {
        true => instruction.offset + instruction.bytes.len() / 2,
        false => instruction.offset,
    };
    usize::try_from(from as i64 + if negative { -distance } else { distance }).ok()
}

/// What `what`, a turn of a loop and its verb, runs, as `turns` counted it: the fewest
/// and the most instructions, and the most checks and calls among them.
fn turn_text(what: &str, (least, most, checked, called): Turn) -> String {
    let some = |count: usize, what: &str| match (count, least == most) {
        (0, _) => format!("no {what}"),
        (1, true) => format!("1 {what}"),
        (count, true) => format!("{count} {what}s"),
        (count, false) => format!("at most {count} {what}{}", if count == 1 { "" } else { "s" }),
    };
    let instructions = match least == most {
        true => format!("{most} instructions on its common path"),
        false => format!("{least} to {most} instructions on its common path, by the way it branches"),
    };
    let (checks, calls) = (some(checked, "check"), some(called, "call"));
    format!("{what} {instructions}: {checks} and {calls}")
}

/// A function whose code changed, and the lines of its diff.
pub type Changed = (String, Vec<String>);

/// What changed in the machine code of the functions named `function`
/// since the git revision `reference`, function by function, as the lines
/// of a diff: ` ` the same, `-` only in the revision, `+` only now. The
/// distance of a jump is left out, which code before it moves.
pub fn assembly_against(
    path: &Path,
    reference: &str,
    function: Option<&str>,
    tests: bool,
) -> Result<(String, Comparison), String> {
    let now = compiled_assembly(path, function, "the code as it is does not compile", tests)?;
    let (commit, dir) = revision(path, reference)?;
    let then = compiled_assembly(&dir, function, &revision_refused(reference), tests)
        .map_err(|why| as_given(&why, &commit, &dir, path))?;
    Ok((commit, compared(&then, &now, function.is_none(), None)))
}

/// The machine code of the functions named, or of all the program's own
/// and all it reaches, of the code at `path`, one side of a comparison.
fn compiled_assembly(path: &Path, function: Option<&str>, refused: &str, tests: bool) -> Result<Vec<Assembly>, String> {
    assembly(&side(analyzed(path, tests)?, refused)?, function, false, function.is_none())
}

/// What changed in machine code from one build to another (toolchain
/// 7.19): the program's own functions, or all a name names, each with its
/// diff; and with `--all`, apart, the instances of the standard library and
/// the dependencies and the glue the program reaches.
pub struct Comparison {
    pub changes: Vec<Changed>,
    pub same: usize,
    /// The instances and the glue whose code changed, with whose they are.
    pub reached: Vec<(Changed, Origin)>,
    /// How many instances, and how many pieces of glue, are the same.
    pub reached_same: (usize, usize),
    /// How many functions the other build did not list: one of a `tondo`
    /// from before `--reached`, which compares only the program's.
    pub unlisted: Option<usize>,
    /// Whether it compared every function, rather than those named.
    pub all: bool,
}

impl Comparison {
    /// As `tondo asm --json` gives it: `changes` and `same` as ever, and
    /// what the program reaches apart, in `reached`, `reached_same` and
    /// `unlisted`.
    pub fn json(&self) -> serde_json::Value {
        let reached: Vec<serde_json::Value> = self
            .reached
            .iter()
            .map(|((name, lines), origin)| {
                let (origin, module) = match origin {
                    Origin::Library(module) => ("library", Some(module)),
                    _ => ("glue", None),
                };
                serde_json::json!({ "function": name, "origin": origin, "module": module, "diff": lines })
            })
            .collect();
        let changes: Vec<serde_json::Value> =
            self.changes.iter().map(|(name, lines)| serde_json::json!({ "function": name, "diff": lines })).collect();
        serde_json::json!({
            "changes": changes, "same": self.same, "reached": reached,
            "reached_same": { "library": self.reached_same.0, "glue": self.reached_same.1 },
            "unlisted": self.unlisted,
        })
    }
}

/// `then` and `now` compared as `Comparison` tells, with `unlisted` the
/// functions here an older `tondo` did not list.
fn compared(then: &[Assembly], now: &[Assembly], all: bool, unlisted: Option<usize>) -> Comparison {
    if !all {
        let (changes, same) = assembly_changes(then, now);
        return Comparison { changes, same, reached: Vec::new(), reached_same: (0, 0), unlisted, all };
    }
    let own = |a: &&Assembly| a.origin == Origin::Own;
    let (then_own, then_reached): (Vec<&Assembly>, Vec<&Assembly>) = then.iter().partition(own);
    let (now_own, now_reached): (Vec<&Assembly>, Vec<&Assembly>) = now.iter().partition(own);
    let (changes, same) = changes_of(&then_own, &now_own);
    let (reached, reached_same) = match unlisted {
        Some(_) => (Vec::new(), (0, 0)),
        None => {
            let (glue_then, library_then): (Vec<&Assembly>, Vec<&Assembly>) =
                then_reached.iter().partition(|a| a.origin == Origin::Glue);
            let (glue_now, library_now): (Vec<&Assembly>, Vec<&Assembly>) =
                now_reached.iter().partition(|a| a.origin == Origin::Glue);
            let (library, library_same) = changes_of(&library_then, &library_now);
            let (glue, glue_same) = changes_of(&glue_then, &glue_now);
            let origin_of = |name: &str| {
                let name = base_name(name);
                library_now.iter().chain(&library_then).find(|a| a.function == name).map(|a| a.origin.clone())
            };
            let mut reached: Vec<(Changed, Origin)> = library
                .into_iter()
                .map(|change| {
                    let origin = origin_of(&change.0).unwrap_or(Origin::Library(String::new()));
                    (change, origin)
                })
                .collect();
            reached.extend(glue.into_iter().map(|change| (change, Origin::Glue)));
            (reached, (library_same, glue_same))
        }
    };
    Comparison { changes, same, reached, reached_same, unlisted, all }
}

/// What changed in the machine code of the code at `path` from what the
/// `tondo` at `compiler` makes of it to what this one does, function by
/// function as `assembly_against` tells it, and how many are the same.
pub fn assembly_compiler(
    path: &Path,
    compiler: &Path,
    function: Option<&str>,
    tests: bool,
) -> Result<Comparison, String> {
    let now = compiled_assembly(path, function, NOT_WITH_THIS, tests)?;
    let (then, unlisted) = other_assembly(path, compiler, function, tests, &now)?;
    Ok(compared(&then, &now, function.is_none(), unlisted))
}

/// The machine code the `tondo` at `compiler` makes of the functions
/// named, or of all the program's own and all it reaches; and from one
/// before `--reached`, which lists only the program's, how many of `now`
/// it did not list.
fn other_assembly(
    path: &Path,
    compiler: &Path,
    function: Option<&str>,
    tests: bool,
    now: &[Assembly],
) -> Result<(Vec<Assembly>, Option<usize>), String> {
    let ask = |reached: bool| {
        let mut command = asked_alike(compiler, "asm", path, tests);
        match function {
            Some(name) => command.arg(name),
            None => command.arg("--all"),
        };
        if reached {
            command.arg("--reached");
        }
        told_assembly(command, compiler)
    };
    if function.is_some() {
        return Ok((ask(false)?, None));
    }
    match ask(true) {
        Ok(then) => Ok((then, None)),
        Err(why) if why.contains("--reached") => {
            let unlisted = now.iter().filter(|a| a.origin != Origin::Own).count();
            Ok((ask(false)?, Some(unlisted)))
        }
        Err(why) => Err(why),
    }
}

/// A function whose machine code another `tondo` makes otherwise: its
/// name, its instructions there and here, and whether it is the runtime's.
#[derive(Clone, Debug, PartialEq)]
pub struct ChangedCode {
    pub function: String,
    pub before: usize,
    pub after: usize,
    pub runtime: bool,
}

/// For each test of the code at `path`, by its name, the functions it
/// reaches whose machine code the `tondo` at `compiler` makes otherwise:
/// the program's, as its code calls them or makes closures of them, and
/// the runtime's entries it calls. What `test --bench --compiler` names
/// beside a row whose instructions moved.
pub fn changed_by_test(path: &Path, compiler: &Path) -> Result<Vec<(String, Vec<ChangedCode>)>, String> {
    let now = compiled_assembly(path, None, NOT_WITH_THIS, true)?;
    let (then, unlisted) = other_assembly(path, compiler, None, true, &now)?;
    // What an older tondo did not list is not compared.
    let compared: Vec<&Assembly> = now.iter().filter(|a| unlisted.is_none() || a.origin == Origin::Own).collect();
    let (program, _) = changes_of(&then.iter().collect::<Vec<_>>(), &compared);
    let (runtime, _) = runtime_assembly_compiler(compiler, None)?;
    let changed_code = |(name, lines): &Changed, runtime: bool| ChangedCode {
        function: name.clone(),
        before: lines.iter().filter(|line| !line.starts_with('+')).count(),
        after: lines.iter().filter(|line| !line.starts_with('-')).count(),
        runtime,
    };
    // Of the copies of a function, which share its name, the one that
    // changed most, as calls name them all alike.
    let mut changed: std::collections::HashMap<&str, ChangedCode> = std::collections::HashMap::new();
    let all = program.iter().map(|change| (change, false)).chain(runtime.iter().map(|change| (change, true)));
    for (change, runtime) in all {
        let name = base_name(&change.0);
        let code = ChangedCode { function: name.to_string(), ..changed_code(change, runtime) };
        let moved = |code: &ChangedCode| code.after.abs_diff(code.before);
        if changed.get(name).is_none_or(|kept| moved(&code) > moved(kept)) {
            changed.insert(name, code);
        }
    }
    let mut calls: std::collections::HashMap<&str, Vec<&str>> = std::collections::HashMap::new();
    for assembly in &now {
        let called = calls.entry(assembly.function.as_str()).or_default();
        called.extend(assembly.instructions.iter().filter_map(|i| i.target.as_deref()));
        // A closure is made where the function that holds it runs.
        if let Some(holder) = assembly.function.strip_prefix("closure in ") {
            calls.entry(holder).or_default().push(assembly.function.as_str());
        }
    }
    let mut tests: Vec<(String, Vec<ChangedCode>)> = Vec::new();
    for test in now.iter().filter_map(|a| a.function.strip_prefix("test ")) {
        let start = format!("test {test}");
        let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
        let mut pending: Vec<&str> = vec![calls.get_key_value(start.as_str()).map_or("", |(k, _)| *k)];
        let mut found: Vec<ChangedCode> = Vec::new();
        while let Some(function) = pending.pop() {
            if function.is_empty() || !seen.insert(function) {
                continue;
            }
            if let Some(change) = changed.get(function) {
                found.push(change.clone());
            }
            pending.extend(calls.get(function).into_iter().flatten());
        }
        found.sort_by_key(|change| std::cmp::Reverse(change.after.abs_diff(change.before)));
        if !found.is_empty() && !tests.iter().any(|(name, _)| name == test) {
            tests.push((test.to_string(), found));
        }
    }
    Ok(tests)
}

/// What changed in the machine code of the runtime's functions named
/// `function`, or of all its own with none, from the runtime of the
/// `tondo` at `compiler` to this one's.
pub fn runtime_assembly_compiler(compiler: &Path, function: Option<&str>) -> Result<(Vec<Changed>, usize), String> {
    let now = runtime_assembly_of(function)?;
    let then = match function {
        Some(function) => {
            let mut command = std::process::Command::new(compiler);
            command.args(["asm", "--runtime", function]);
            told_assembly(command, compiler)?
        }
        None => match runtime_archive_of(compiler)? {
            Some(archive) => runtime_assembly_in(&archive, None)?,
            // The same runtime, made of the same sources.
            None => return Ok((Vec::new(), now.len())),
        },
    };
    Ok(assembly_changes(&then, &now))
}

/// The runtime's archive the `tondo` at `compiler` links, which it puts in
/// the cache beside this one's as it reads a function of it: any `tondo`
/// with `asm --runtime` tells the archive so, by the one it used last.
/// None when it is this one's.
fn runtime_archive_of(compiler: &Path) -> Result<Option<PathBuf>, String> {
    let ran = std::process::Command::new(compiler)
        .args(["asm", "--runtime", "tondo_rt_array_push", "--json"])
        .output()
        .map_err(|e| format!("cannot run {}: {e}", compiler.display()))?;
    if !ran.status.success() {
        return Err(format!(
            "{} reads no runtime: {}",
            compiler.display(),
            String::from_utf8_lossy(&ran.stderr).trim()
        ));
    }
    let dir = cache_dir().join("runtime");
    let archives = std::fs::read_dir(&dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    let newest = archives
        .flatten()
        .filter(|entry| {
            entry.file_name().to_str().is_some_and(|f| f.starts_with("libtondo_runtime-") && f.ends_with(".a"))
        })
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .max_by_key(|(modified, _)| *modified)
        .map(|(_, path)| path)
        .ok_or(format!("{} left no runtime in {}", compiler.display(), dir.display()))?;
    let own = newest.file_name().and_then(|f| f.to_str()).is_some_and(|f| f.contains(RUNTIME_HASH));
    Ok((!own).then_some(newest))
}

/// The machine code another `tondo` says it makes, with `asm --json`.
fn told_assembly(command: std::process::Command, compiler: &Path) -> Result<Vec<Assembly>, String> {
    let told = told(command, compiler)?;
    Ok(told["functions"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|function| Assembly {
            function: function["function"].as_str().unwrap_or_default().to_string(),
            size: function["size"].as_u64().unwrap_or(0) as usize,
            constants: function["constants"].as_u64().unwrap_or(0) as usize,
            instructions: function["instructions"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|i| Instruction {
                    offset: i["offset"].as_u64().unwrap_or(0) as usize,
                    bytes: i["bytes"].as_str().unwrap_or_default().to_string(),
                    text: i["instruction"].as_str().unwrap_or_default().to_string(),
                    target: i["target"].as_str().map(str::to_string),
                    at: None,
                })
                .collect(),
            lines: Vec::new(),
            ir: None,
            rules: Vec::new(),
            origin: match (function["origin"].as_str(), function["module"].as_str()) {
                (Some("library"), module) => Origin::Library(module.unwrap_or_default().to_string()),
                (Some("glue"), _) => Origin::Glue,
                _ => Origin::Own,
            },
        })
        .collect())
}

/// The functions whose code differs from `then` to `now`, with their diffs,
/// and how many are the same.
fn assembly_changes(then: &[Assembly], now: &[Assembly]) -> (Vec<Changed>, usize) {
    changes_of(&then.iter().collect::<Vec<_>>(), &now.iter().collect::<Vec<_>>())
}

/// As `assembly_changes`, of some of the functions. Copies of a function
/// the passes made, which share its name, pair in their order, and are
/// told apart as `name (2 of 3)`.
fn changes_of(then: &[&Assembly], now: &[&Assembly]) -> (Vec<Changed>, usize) {
    let listing = |assembly: Option<&&Assembly>| -> Vec<String> {
        assembly.map_or(Vec::new(), |assembly| assembly.instructions.iter().map(normalized).collect())
    };
    let copies = |side: &[&Assembly], name: &str| side.iter().filter(|a| a.function == name).count();
    let mut names: Vec<&String> = now.iter().chain(then).map(|a| &a.function).collect();
    names.sort();
    names.dedup();
    let mut all = 0;
    let mut changes: Vec<Changed> = Vec::new();
    for name in names {
        let many = copies(then, name).max(copies(now, name));
        all += many;
        for copy in 0..many {
            let before = listing(then.iter().filter(|a| &a.function == name).nth(copy));
            let after = listing(now.iter().filter(|a| &a.function == name).nth(copy));
            let lines = line_diff(&before, &after);
            if lines.iter().any(|line| !line.starts_with(' ')) {
                let shown = if many > 1 { format!("{name} ({} of {many})", copy + 1) } else { name.clone() };
                changes.push((shown, lines));
            }
        }
    }
    let same = all - changes.len();
    (changes, same)
}

/// An instruction as a diff compares it: a jump without its distance, a
/// call by what it calls, and glue by what it does, as a `tondo` from
/// before glue had names numbered it in the order it was made.
fn normalized(instruction: &Instruction) -> String {
    let mnemonic = instruction.text.split_whitespace().next().unwrap_or("");
    let jumps = mnemonic.starts_with('j')
        || mnemonic.starts_with("b.")
        || matches!(mnemonic, "b" | "bl" | "cbz" | "cbnz" | "tbz" | "tbnz" | "call");
    match (&instruction.target, jumps) {
        (Some(target), _) if glue_kind(target).is_some() => {
            format!("{mnemonic} glue {}", glue_kind(target).unwrap_or_default())
        }
        (Some(target), _) => format!("{mnemonic} {target}"),
        (None, true) => mnemonic.to_string(),
        (None, false) => instruction.text.clone(),
    }
}

/// What a piece of glue does, by its name, `release of `T`` as
/// `codegen::glue::shown` gives it or the symbol `tondo_glue_release_32`.
fn glue_kind(name: &str) -> Option<&'static str> {
    const KINDS: &[(&str, &str)] = &[
        ("retain of `", "retain"),
        ("release of `", "release"),
        ("cold retain of `", "retaincold"),
        ("cold release of `", "releasecold"),
        ("equality of `", "equal"),
        ("display of `", "display"),
        ("hash of `", "hash"),
        ("test run of `", "test"),
        ("cycle visit of `", "visit"),
        ("debugger view of `", "show"),
        ("raw debugger view of `", "showraw"),
        ("debugger view of a secret", "secret"),
    ];
    if let Some(rest) = name.strip_prefix("tondo_glue_") {
        let kind = rest.rsplit_once('_').map_or(rest, |(kind, _)| kind);
        let kind = if kind == "displayfrom" { "display" } else { kind };
        return KINDS.iter().map(|&(_, kind)| kind).find(|&known| known == kind);
    }
    KINDS.iter().find(|(start, _)| name.starts_with(start)).map(|&(_, kind)| kind)
}

/// The lines of a diff of two listings: what they start and end with
/// alike, and between, their longest common part.
fn line_diff(before: &[String], after: &[String]) -> Vec<String> {
    let start = before.iter().zip(after).take_while(|(a, b)| a == b).count();
    let (before_rest, after_rest) = (&before[start..], &after[start..]);
    let end = before_rest.iter().rev().zip(after_rest.iter().rev()).take_while(|(a, b)| a == b).count();
    let mut lines: Vec<String> = before[..start].iter().map(|l| format!(" {l}")).collect();
    lines.extend(common_diff(&before_rest[..before_rest.len() - end], &after_rest[..after_rest.len() - end]));
    lines.extend(before_rest[before_rest.len() - end..].iter().map(|l| format!(" {l}")));
    lines
}

/// The lines of a diff by the longest common part, or, for parts too long
/// to compare so, all of the one taken out and all of the other put in.
fn common_diff(before: &[String], after: &[String]) -> Vec<String> {
    let (n, m) = (before.len(), after.len());
    if n.saturating_mul(m) > 10_000_000 {
        let mut lines: Vec<String> = before.iter().map(|l| format!("-{l}")).collect();
        lines.extend(after.iter().map(|l| format!("+{l}")));
        return lines;
    }
    let mut common = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            common[i][j] =
                if before[i] == after[j] { common[i + 1][j + 1] + 1 } else { common[i + 1][j].max(common[i][j + 1]) };
        }
    }
    let (mut i, mut j, mut lines) = (0, 0, Vec::new());
    while i < n || j < m {
        if i < n && j < m && before[i] == after[j] {
            lines.push(format!(" {}", before[i]));
            (i, j) = (i + 1, j + 1);
        } else if j < m && (i == n || common[i][j + 1] >= common[i + 1][j]) {
            lines.push(format!("+{}", after[j]));
            j += 1;
        } else {
            lines.push(format!("-{}", before[i]));
            i += 1;
        }
    }
    lines
}

/// What `tondo asm --against` and `--compiler` write: each function that
/// changed since `from`, its diff with a few lines around each change, and
/// how many are the same.
pub fn assembly_changes_text(from: &str, changes: &[Changed], same: usize) -> String {
    if changes.is_empty() {
        return format!("a release build makes the same code as {from}, in {same} functions\n");
    }
    let mut out = diffs_text(from, changes);
    let changed = match changes.len() {
        1 => "1 function changed".to_string(),
        n => format!("{n} functions changed"),
    };
    out.push_str(&format!("{changed}, {same} the same\n"));
    out
}

/// What `tondo asm --against` and `--compiler` write of a comparison: with
/// functions named, as `assembly_changes_text`; with `--all`, the diffs of
/// the program's functions, then the instances of the standard library and
/// the dependencies that changed, by module, then the glue, each with its
/// instructions before and after, and last how many of each changed and
/// how many did not.
pub fn comparison_text(from: &str, comparison: &Comparison) -> String {
    let Comparison { changes, same, reached, reached_same: (library_same, glue_same), unlisted, all } = comparison;
    if !all {
        return assembly_changes_text(from, changes, *same);
    }
    let count = |n: usize, one: &str, many: &str| match n {
        1 => format!("1 {one}"),
        n => format!("{n} {many}"),
    };
    let library: Vec<&(Changed, Origin)> = reached.iter().filter(|(_, origin)| *origin != Origin::Glue).collect();
    let glue: Vec<&(Changed, Origin)> = reached.iter().filter(|(_, origin)| *origin == Origin::Glue).collect();
    if changes.is_empty() && reached.is_empty() && unlisted.is_none() {
        return format!(
            "a release build makes the same code as {from}: in {} of the program, {} of the standard library and \
             the dependencies and {}\n",
            count(*same, "function", "functions"),
            count(*library_same, "instance", "instances"),
            count(*glue_same, "piece of glue", "pieces of glue"),
        );
    }
    let mut out = diffs_text(from, changes);
    let sizes = |(name, lines): &Changed| {
        let before = lines.iter().filter(|line| !line.starts_with('+')).count();
        let after = lines.iter().filter(|line| !line.starts_with('-')).count();
        format!("    {name}: {before} → {after} instructions\n")
    };
    if !library.is_empty() {
        out.push_str(&format!("the standard library and the dependencies, against {from}:\n"));
        let modules =
            library.iter().map(|(_, origin)| origin_module(origin)).collect::<std::collections::BTreeSet<_>>();
        for module in modules {
            let of: Vec<&&(Changed, Origin)> =
                library.iter().filter(|(_, origin)| *origin == Origin::Library(module.to_string())).collect();
            out.push_str(&format!("  {module}: {} changed\n", count(of.len(), "instance", "instances")));
            for (change, _) in of {
                out.push_str(&sizes(change));
            }
        }
    }
    if !glue.is_empty() {
        out.push_str(&format!("glue, against {from}:\n"));
        for (change, _) in &glue {
            out.push_str(&sizes(change));
        }
    }
    let program = match changes.len() {
        0 => format!("program: no function changed, {same} the same"),
        n => format!("program: {} changed, {same} the same", count(n, "function", "functions")),
    };
    let rest = match unlisted {
        Some(unlisted) => format!(
            "; {} of the standard library, the dependencies and the glue not compared: {from} lists only the \
             program's own functions",
            count(*unlisted, "other function", "other functions")
        ),
        None => {
            let modules =
                library.iter().map(|(_, origin)| origin_module(origin)).collect::<std::collections::BTreeSet<_>>();
            let modules = modules.len();
            let library = match library.len() {
                0 => format!("no instance changed, {library_same} the same"),
                n => format!(
                    "{} changed in {}, {library_same} the same",
                    count(n, "instance", "instances"),
                    count(modules, "module", "modules")
                ),
            };
            let glue = match glue.len() {
                0 => format!("no piece changed, {glue_same} the same"),
                n => format!("{} changed, {glue_same} the same", count(n, "piece", "pieces")),
            };
            format!("; the standard library and the dependencies: {library}; glue: {glue}")
        }
    };
    out.push_str(&format!("{program}{rest}\n"));
    out
}

/// A function's name without the copy `changes_of` tells it as, `(2 of 3)`.
fn base_name(name: &str) -> &str {
    match name.rsplit_once(" (") {
        Some((base, copy)) if copy.ends_with(')') && copy.contains(" of ") => base,
        _ => name,
    }
}

/// The module an instance is of, by its origin.
fn origin_module(origin: &Origin) -> &str {
    match origin {
        Origin::Library(module) => module,
        _ => "",
    }
}

/// Each function that changed since `from`, its diff with a few lines
/// around each change.
fn diffs_text(from: &str, changes: &[Changed]) -> String {
    let mut out = String::new();
    for (name, lines) in changes {
        out.push_str(&format!("{name}, against {from}:\n"));
        let near =
            |at: usize| lines[at.saturating_sub(3)..(at + 4).min(lines.len())].iter().any(|l| !l.starts_with(' '));
        let mut skipped = false;
        for (at, line) in lines.iter().enumerate() {
            if near(at) {
                out.push_str(&format!("  {line}\n"));
                skipped = false;
            } else if !skipped {
                out.push_str("  ...\n");
                skipped = true;
            }
        }
    }
    out
}

impl Assembly {
    /// As `tondo asm` writes it: each line of the program the code is at,
    /// with what the passes said of it, then its instructions.
    pub fn text(&self) -> String {
        let constants = match self.constants {
            0 => String::new(),
            n => format!(", {n} of them constants"),
        };
        let mut out = format!("{} ({} bytes{constants})\n", self.function, self.size);
        let mut line = None;
        for instruction in &self.instructions {
            if instruction.at.is_some() && instruction.at != line {
                line = instruction.at.clone();
                let (file, number) = instruction.at.clone().unwrap_or_default();
                let found = self.lines.iter().find(|(at, ..)| *at == (file.clone(), number));
                let code = found.map_or("", |(_, code, _)| code.as_str());
                out.push_str(&format!("{file}:{number}  {code}\n"));
                for remark in found.map_or(&[][..], |(.., remarks)| remarks.as_slice()) {
                    out.push_str(&format!("        ; {remark}\n"));
                }
            }
            let target = instruction.target.as_ref().map_or(String::new(), |name| format!("  ; {name}"));
            out.push_str(&format!("  {:>5x}  {}{target}\n", instruction.offset, instruction.text));
        }
        if let Some((before, after)) = &self.ir {
            out.push_str(&format!("\nIR before Cranelift optimizes it:\n{before}\nIR after:\n{after}"));
        }
        if !self.rules.is_empty() {
            out.push_str("\nISLE rules Cranelift applied, the most first:\n");
            for (term, place, count, tondo) in &self.rules {
                let own = if *tondo { "  Tondo" } else { "" };
                out.push_str(&format!("  {count:>6}  {place}  {term}{own}\n"));
            }
        }
        out
    }

    /// As data (toolchain 7.12).
    pub fn json(&self) -> serde_json::Value {
        let instructions: Vec<serde_json::Value> = self
            .instructions
            .iter()
            .map(|i| {
                let (file, line) = i.at.clone().map_or((None, None), |(file, line)| (Some(file), Some(line)));
                serde_json::json!({
                    "offset": i.offset, "bytes": i.bytes, "instruction": i.text, "target": i.target,
                    "file": file, "line": line,
                })
            })
            .collect();
        let lines: Vec<serde_json::Value> = self
            .lines
            .iter()
            .map(|((file, line), code, remarks)| {
                serde_json::json!({ "file": file, "line": line, "source": code, "optimizations": remarks })
            })
            .collect();
        let (origin, module) = match &self.origin {
            Origin::Own => ("program", None),
            Origin::Library(module) => ("library", Some(module)),
            Origin::Glue => ("glue", None),
        };
        serde_json::json!({
            "function": self.function, "origin": origin, "module": module,
            "size": self.size, "constants": self.constants,
            "instructions": instructions, "lines": lines,
            "ir_before": self.ir.as_ref().map(|ir| &ir.0), "ir_after": self.ir.as_ref().map(|ir| &ir.1),
            "rules": self.rules.iter().map(|(term, place, count, tondo)| {
                serde_json::json!({ "term": term, "rule": place, "count": count, "tondo": tondo })
            }).collect::<Vec<_>>(),
        })
    }
}

/// Whether this tondo can build for `target`: its own machine's, or one
/// whose pack it finds; asked before compiling, which the error saves.
pub fn ready(target: Option<Target>) -> Result<(), String> {
    match target.filter(|t| !t.native()) {
        Some(target) => target.pack(RUNTIME_IDENTITY.trim()).map(|_| ()),
        None => Ok(()),
    }
}

/// Writes the pack of this machine's target in `dir` (toolchain 7.8): what
/// a `tondo` elsewhere links a static executable for it with. Gives the
/// directory it wrote.
pub fn pack(dir: &Path) -> Result<PathBuf, String> {
    let target = Target::machine().filter(|_| !STATIC[2].1.is_empty());
    let Some(target) = target else {
        return Err("a pack holds the static runtime of a Linux target, which this tondo does not have".into());
    };
    let out = dir.join(target.name());
    std::fs::create_dir_all(&out).map_err(|e| format!("cannot create {}: {e}", out.display()))?;
    for ((name, bytes), file) in STATIC.iter().zip(crate::target::PACK) {
        let path = carried(name, bytes)?;
        std::fs::copy(&path, out.join(file)).map_err(|e| format!("cannot write {}: {e}", out.join(file).display()))?;
    }
    write_atomic(&out.join("identity"), RUNTIME_IDENTITY.as_bytes())?;
    Ok(out)
}

/// The user's cache: `tondo` in what `XDG_CACHE_HOME` says, or `~/.cache`; or, where
/// neither gives a whole path, a directory of the user's alone in the temporary one.
/// A variable that gives no whole path says nothing, as XDG has it: taken as it
/// is, the cache would be the directory `tondo` of wherever the command runs,
/// as a project of that name, and what is old in it would go.
pub fn cache_dir() -> PathBuf {
    cache().unwrap_or_else(|why| {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| eprintln!("tondo: {why}"));
        PathBuf::from(NOWHERE)
    })
}

/// Where nothing can be, and nobody can make it.
const NOWHERE: &str = "/dev/null/tondo";

/// The directory where this process has its files for a while, once it had one.
static WORK: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// Where this process has a file or a directory of its own for a while, by a `name`
/// that no two of its uses at once share. It is in a directory that this process made
/// for itself: in the temporary one another user may guess a name, and have there
/// first a link, which a write follows, or a directory, whose files `tondo` would run.
/// It goes with `Temporaries`. Where it cannot be made it is said, and what is written
/// there fails.
pub fn temporary(name: &str) -> PathBuf {
    let mut work = WORK.lock().unwrap_or_else(|e| e.into_inner());
    let place = std::path::absolute(std::env::temp_dir()).unwrap_or_else(|_| "/tmp".into());
    if let Err(why) = keep_work(&mut work, &place) {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| eprintln!("tondo: {why}; set TMPDIR to a directory that it can write"));
    }
    work.as_deref().unwrap_or(Path::new(NOWHERE)).join(name)
}

/// Makes the directory that `work` is, in `place`, unless it is there and this user's
/// alone: a server runs for days, and what cleans the temporary directory may take it.
fn keep_work(work: &mut Option<PathBuf>, place: &Path) -> Result<(), String> {
    let there = work.as_deref().filter(|dir| crate::user_cache::alone(dir));
    if let Some(dir) = there.and_then(|dir| open_directory(dir).ok()) {
        // Each use counts for its age, by which it goes where there are no locks; and
        // where its time cannot be set, it is there all the same.
        let _ = dir.set_modified(std::time::SystemTime::now());
    } else {
        *work = None;
        *work = Some(make_work(place)?);
    }
    Ok(())
}

/// What the name of each such directory begins with, before a hash of chance.
const WORK_NAME: &str = "tondo-work-";

/// The file in each that says it is one: where anyone may rename what is in the
/// temporary directory, another of the user's may be given such a name.
const WORK_MARK: &str = ".tondo-work";

/// Takes away `left`, a directory by the name of one for a while, if it is this user's
/// and no process holds it, as one that was killed leaves its own.
fn take_work(left: &Path) {
    let Some(dir) = open_directory(left).ok().filter(|_| crate::user_cache::alone(left)) else { return };
    let old = || dir.metadata().and_then(|m| m.modified()).is_ok_and(|m| m.elapsed().is_ok_and(|age| age > DAY));
    let gone = match dir.try_lock() {
        Ok(()) => true,
        Err(std::fs::TryLockError::WouldBlock) => false,
        // A file system with no locks: by its age.
        Err(_) => old(),
    };
    if gone && left.join(WORK_MARK).is_file() {
        remove_work(left);
    } else if gone && old() {
        // With no mark, only one that is empty, as one killed before it made it; and not
        // a new one, whose process is about to hold it.
        let _ = std::fs::remove_dir(left);
    }
}

/// Removes a directory for a while, and the mark once the rest is gone: who is killed
/// before that leaves one that the next takes.
fn remove_work(dir: &Path) {
    let mut rest = std::fs::read_dir(dir).into_iter().flatten().flatten().filter(|e| e.file_name() != WORK_MARK);
    let gone = rest.all(|entry| {
        let directory = entry.file_type().is_ok_and(|kind| kind.is_dir());
        let removed =
            if directory { std::fs::remove_dir_all(entry.path()) } else { std::fs::remove_file(entry.path()) };
        removed.map_or_else(|e| e.kind() == std::io::ErrorKind::NotFound, |()| true)
    });
    if gone {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Makes one in `place`, which only its user may open, and holds it (`hold`), after
/// those that no process holds are gone. Where `place` is not there, it is made too,
/// for its user alone.
fn make_work(place: &Path) -> Result<PathBuf, String> {
    use std::hash::BuildHasher;
    use std::io::ErrorKind::{AlreadyExists, NotFound};
    use std::os::unix::fs::DirBuilderExt;
    let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(place);
    let work = |name: &str| like(name, &format!("{WORK_NAME}{{hash}}"));
    directories(place).filter(|(name, _)| work(name)).for_each(|(_, left)| take_work(&left));
    for _ in 0..MAKES {
        let chance = std::hash::RandomState::new().hash_one(std::process::id());
        let dir = place.join(format!("{WORK_NAME}{chance:016x}"));
        match crate::user_cache::make(&dir) {
            Err(e) if e.kind() == AlreadyExists => continue,
            made => made.map_err(|e| format!("{} cannot be made ({e})", dir.display()))?,
        }
        if !crate::user_cache::alone(&dir) {
            // Gone, as what cleans the temporary directory may take it, it is made again.
            if std::fs::symlink_metadata(&dir).is_err_and(|e| e.kind() == NotFound) {
                continue;
            }
            let _ = std::fs::remove_dir(&dir);
            return Err(format!("the disk of {} does not keep a directory to its user", place.display()));
        }
        match hold(&dir) {
            Err(e) if e.kind() == NotFound => {}
            Err(e) => return Err(format!("cannot open {}: {e}", dir.display())),
            Ok(()) => {
                let _ = std::fs::write(dir.join(WORK_MARK), "");
                return Ok(dir);
            }
        }
    }
    Err(format!("no directory made in {} stays there", place.display()))
}

/// Whoever has it takes away what `temporary` gave when it ends, however it does.
pub struct Temporaries;

impl Drop for Temporaries {
    fn drop(&mut self) {
        if let Some(dir) = WORK.lock().unwrap_or_else(|e| e.into_inner()).take() {
            remove_work(&dir);
        }
    }
}

/// As `cache_dir`, or why there is none.
pub fn cache() -> Result<PathBuf, String> {
    let said = |name| std::env::var_os(name);
    let place = crate::user_cache::Place::of(said("XDG_CACHE_HOME"), said("HOME"), std::env::temp_dir());
    place.cache().map_err(|why| format!("{why}; set XDG_CACHE_HOME or HOME"))
}

/// What a path of the cache is, by its names.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Named {
    /// A directory with entries.
    Part,
    /// What goes whole.
    Entry,
    /// Not the cache's, but of who put it there.
    Other,
}

/// The directories of the cache that hold entries. What each word in braces is,
/// `like` says.
const PARTS: [&str; 3] = [
    GONE,
    "{run|test|meta|revision|compiler|runtime|runtime-builds|deps|git|dumps|live|plugins|sources|series}",
    "{run|test}/{hash}",
];

/// The directories that the cache makes and that go whole, with those of older
/// versions and those being written.
const DIRECTORIES: [&str; 16] = [
    ".gone/{n}-{n}",
    "compiler-target",
    "std-{n}.{n}.{n}-dev",
    "{run|test}/{hash}/{hash}",
    // Before each program had a directory.
    "{run|test}/{hash}-{hash}",
    "meta/{hash}",
    "{revision|compiler}/{commit}",
    "git/{hash}",
    "git/{hash}.partial{n}",
    "deps/git-{commit}",
    "deps/sha256-{sha256}",
    "deps/.partial-{n}",
    "runtime-builds/{target}.{way}.{hash}",
    "runtime-builds/.{target}.{way}.{hash}.{n}",
    "sources/{sha256}",
    "series/measuring-{n}",
];

/// The files that it makes, as `DIRECTORIES`.
const FILES: [&str; 25] = [
    TIDIED,
    ".bounded",
    "{run|test|meta|revision|compiler}/.swept",
    "compiler-baseline-{n}.json",
    "runtime/{archive}-{hash}.a{|.index}",
    "runtime/{archive}-{hash}.{|a.}tmp{n}",
    "runtime/{archive}-{hash}.{|a.}tmp{n}-{n}",
    "runtime/object-{n}.o",
    "runtime/object-{n}-{n}.o",
    "runtime-builds/.{target}.{way}.{hash}.lock",
    "dumps/{any}-{n}.dump.json",
    "live/{hash}.json",
    "live/{hash}.{n}.writing",
    "live/{hash}-{n}.json",
    "live/{hash}-{n}-{n}.{json|lock}",
    "live/{hash}-{n}-{n}.{n}.writing",
    "live/runtime-{hash}-{linked}.txt",
    "live/runtime-{hash}-{linked}.tmp{n}",
    "live/runtime-{hash}-{linked}.tmp{n}-{n}",
    "live/patch-{n}.bin",
    "live/patch-{n}-{n}.bin",
    "plugins/tondo_{gdb|lldb}.py",
    "series/{sha256}.json",
    "series/{sha256}.tmp{n}-{n}",
    "series/whole-{n}.json",
];

/// Whether `name` is as `shape` says, whole: its text, but for what is in braces,
/// one of several texts or a word that says what goes there.
fn like(name: &str, shape: &str) -> bool {
    let Some((before, rest)) = shape.split_once('{') else { return name == shape };
    let (word, shape) = rest.split_once('}').expect("a shape closes its braces");
    let Some(name) = name.strip_prefix(before) else { return false };
    let hexadecimal = |digits: usize| {
        let all = |hash: &str| hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        name.split_at_checked(digits).is_some_and(|(hash, rest)| all(hash) && like(rest, shape))
    };
    let one_of =
        |texts: &str| texts.split('|').any(|text| name.strip_prefix(text).is_some_and(|rest| like(rest, shape)));
    match word {
        "hash" => hexadecimal(16),
        "commit" => hexadecimal(40) || hexadecimal(64),
        "sha256" => hexadecimal(64),
        "n" => {
            let rest = name.trim_start_matches(|c: char| c.is_ascii_digit());
            rest.len() < name.len() && like(rest, shape)
        }
        "any" => name.char_indices().skip(1).any(|(at, _)| like(&name[at..], shape)),
        "archive" => one_of(
            "libtondo_runtime|libtondo_runtime-static|libtondo_allocator|libunwind|libunwind-static|libc-static|\
             rcrt1-static",
        ),
        "linked" => one_of("dynamic|static|x86_64-linux|aarch64-linux"),
        // As `build.rs` names the target and how the runtime is built.
        "target" => one_of(
            "x86_64-unknown-linux-gnu|x86_64-unknown-linux-musl|x86_64-apple-darwin|aarch64-unknown-linux-gnu|\
             aarch64-unknown-linux-musl|aarch64-apple-darwin",
        ),
        "way" => one_of("runtime|runtime-fast|runtime-coverage|runtime-heap-checks|runtime-heap-checks-fast"),
        texts => one_of(texts),
    }
}

/// What `path` is, given as its names from the cache's directory, and whether it
/// is a directory, which a link to one is not. Nothing goes from there, by its
/// age, for its room or with `tondo clean`, but what has a whole name that the
/// cache gives, here or in an older version, and is what the cache makes of that
/// name: the directory may be shared, or be the user's own by a mistake in
/// `XDG_CACHE_HOME`. What writes in the cache under another name has it above.
pub fn named(path: &[&str], directory: bool) -> Named {
    let path = path.join("/");
    let one_of = |shapes: &[&str]| shapes.iter().any(|shape| like(&path, shape));
    match directory {
        true if one_of(&PARTS) => Named::Part,
        true if one_of(&DIRECTORIES) => Named::Entry,
        false if one_of(&FILES) => Named::Entry,
        _ => Named::Other,
    }
}

/// The directories in `dir`, by their names, and no link to one; none where `dir`
/// is a link itself.
fn directories(dir: &Path) -> impl Iterator<Item = (String, PathBuf)> {
    let there = std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir());
    let entries = there.then(|| std::fs::read_dir(dir)).into_iter().flatten().flatten().flatten();
    let own = entries.filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()));
    own.filter_map(|entry| Some((entry.file_name().into_string().ok()?, entry.path())))
}

/// FNV-1a over the given parts, as hex. Identifies cache entries only.
pub fn fingerprint(parts: &[&[u8]]) -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for part in parts {
        for &byte in part.iter().chain(&[0xff]) {
            hash = (hash ^ byte as u64).wrapping_mul(0x100_0000_01b3);
        }
    }
    format!("{hash:016x}")
}

/// Identity of this compiler build, for cache keys.
/// Whether the environment asks for what only a compilation writes, the
/// MIR of `TONDO_DUMP_MIR` or the regions' verdicts of `TONDO_REGIONS`: a
/// kept build is then built again, so that what was asked for is written.
pub fn asks_what_compiling_writes() -> bool {
    ["TONDO_DUMP_MIR", "TONDO_REGIONS"].iter().any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
}

pub fn compiler_identity() -> String {
    let exe = std::env::current_exe().ok().and_then(|p| std::fs::metadata(p).ok());
    let stamp = exe.map(|m| format!("{}:{:?}", m.len(), m.modified().ok())).unwrap_or_default();
    let layout = layout_seed().map(|seed| format!(":layout {seed}")).unwrap_or_default();
    let sites = if NO_LOGPOINTS.load(std::sync::atomic::Ordering::Relaxed) { ":no logpoint sites" } else { "" };
    let regions = if NO_LIFETIMES.load(std::sync::atomic::Ordering::Relaxed) { ":no regions" } else { "" };
    let counted = if counting_regions() { ":counted regions" } else { "" };
    let cuts = if counting_cuts() { ":counted cuts" } else { "" };
    format!("{VERSION}:{}:{stamp}{layout}{sites}{regions}{counted}{cuts}", RUNTIME_HASH)
}

/// Whether `--no-logpoints` asked for builds without a place at the start of
/// each line for a logpoint (toolchain 7.5).
static NO_LOGPOINTS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Makes this command's builds leave no place for a logpoint, as
/// `--no-logpoints` asks.
pub fn set_no_logpoints() {
    NO_LOGPOINTS.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Whether what this command analyzes is for a debug build.
static DEBUG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Says whether what is analyzed from here on is for a debug build, which has
/// the views of `debug.View` whatever its logpoints.
pub fn set_debug(debug: bool) {
    DEBUG.store(debug, Relaxed);
}

/// Whether a build without probes of `analysis` leaves a place at the start
/// of each line for a logpoint, which costs the instructions of a `nop` each
/// time the line runs: unless `--no-logpoints` or the project's `[build]
/// logpoints = false` say otherwise, which a function that does little but
/// call, as a recursive one, runs a few percent faster for, and `tondo
/// logpoint` finds no place in.
pub fn logpoints(analysis: &Analysis) -> bool {
    analysis.logpoints && !NO_LOGPOINTS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether `--no-lifetimes` asked for release builds that put nothing in a
/// region.
static NO_LIFETIMES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Makes this command's release builds put nothing in a region, as
/// `--no-lifetimes` asks.
pub fn set_no_lifetimes() {
    NO_LIFETIMES.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Whether builds count the regions each call sets up, for a benchmark's
/// row: a call of the runtime where a function starts, which a build that
/// measures must not pay, so that only the build that counts has it.
static COUNT_REGIONS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Makes this command's builds count the regions their functions set up,
/// or stop.
pub fn set_count_regions(on: bool) {
    COUNT_REGIONS.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Whether builds of tests are for `--bench` alone, which tries no orders of
/// their tasks: what a build of tests tells the runtime for them, of what
/// tasks share, is work that a build that measures must not do.
static MEASURED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Makes this command's builds of tests those that `--bench` measures.
pub fn set_measured() {
    MEASURED.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Whether this command's builds of tests are those that `--bench` measures.
pub fn measured() -> bool {
    MEASURED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether `--no-lifetimes` put nothing in a region.
pub fn regions_off() -> bool {
    NO_LIFETIMES.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether builds count the regions their functions set up.
pub fn counting_regions() -> bool {
    COUNT_REGIONS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether the build that counts regions counts what cuts make too, as
/// `TONDO_CUTS=<file>` in the environment of `tondo test --bench` asks:
/// after each slice, `between`, trim and split, `lines` and `words`, a
/// call of the runtime counts the texts it made by their length and where
/// they went, and each benchmark's counts of a run are written to the file.
pub fn counting_cuts() -> bool {
    counting_regions() && std::env::var_os(CUTS).is_some()
}

/// The file a build that counts cuts writes them to (`counting_cuts`).
pub const CUTS: &str = "TONDO_CUTS";

/// What a build that counts cuts counts after (`counting_cuts`), in the
/// order of the runtime's counts (`tondo_rt_cut`): those that make a text,
/// then those that make an array of pieces.
#[derive(Clone, Copy)]
pub enum Cut {
    Slice,
    Between,
    Trim,
    Split,
    Lines,
    Words,
}

impl Cut {
    /// Each cut's name in the file of `TONDO_CUTS`, in order.
    pub const NAMES: [&str; 6] = ["slice", "between", "trim", "split", "lines", "words"];
    /// The counts of each cut: the texts of seven bytes or fewer, or kept
    /// for good; those longer in a region, and their bytes; those longer on
    /// the heap, and their bytes.
    pub const COUNTS: usize = 5;
}

/// Whether a release build of `analysis` puts in regions what the program
/// makes and lets go: unless `--no-lifetimes` or the project's `[build]
/// lifetimes = false` say otherwise, to go on with a program while a wrong
/// result regions gave is mended, or to compare a program with and without.
pub fn regions(analysis: &Analysis) -> bool {
    analysis.regions && !NO_LIFETIMES.load(std::sync::atomic::Ordering::Relaxed)
}

/// `TONDO_LAYOUT_SEED`: the order a build lays the program's functions out
/// in, other than the one they are compiled in, to tell how much of a
/// benchmark's time is where its code happens to lie. A build with none
/// keeps the order it always has.
pub fn layout_seed() -> Option<u64> {
    static SEED: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    if let Some(seed) = *LAYOUT.lock().unwrap_or_else(|e| e.into_inner()) {
        return seed;
    }
    *SEED.get_or_init(|| std::env::var("TONDO_LAYOUT_SEED").ok()?.trim().parse().ok())
}

/// The layout the next builds use instead of `TONDO_LAYOUT_SEED`'s, as
/// `tondo test --layouts` builds the tests in several (testing 10.4).
static LAYOUT: std::sync::Mutex<Option<Option<u64>>> = std::sync::Mutex::new(None);

/// Builds in the layout of `seed`, `Some(None)` the usual one, from now
/// on; `None`, as `TONDO_LAYOUT_SEED` says again.
pub fn set_layout_seed(seed: Option<Option<u64>>) {
    *LAYOUT.lock().unwrap_or_else(|e| e.into_inner()) = seed;
}

/// Writes `bytes` to `path` atomically.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let temporary = path.with_extension(format!("tmp{}", aside()));
    std::fs::write(&temporary, bytes).map_err(|e| format!("cannot write {}: {e}", temporary.display()))?;
    std::fs::rename(&temporary, path).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// What tells a file a build writes aside, to rename it into place, from
/// another build's: of another process, or of this one, as `tondo check`
/// analyzes on several threads at once.
pub fn aside() -> String {
    static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    format!("{}-{}", std::process::id(), COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
}

/// What the linker receives for a library entry (see
/// `deps::library_entry`): `-lname`; the archive of `static:name` in the
/// system's library paths; a static archive; or a shared library with the
/// run-time search path set to its directory, so the executable finds it.
fn link_arguments(linker: &str, library: &str) -> Result<Vec<String>, String> {
    if let Some(name) = library.strip_prefix("static:") {
        let archive = format!("lib{name}.a");
        let found = Command::new(linker).arg(format!("-print-file-name={archive}")).output();
        let path = found.ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
        if path.is_empty() || path == archive || !Path::new(&path).is_file() {
            return Err(format!(
                "no static library {archive} in the system's library paths; give its file instead, as \"vendor/{archive}\""
            ));
        }
        return Ok(vec![path]);
    }
    let path = Path::new(library);
    let shared = library.ends_with(".so") || library.ends_with(".dylib") || library.contains(".so.");
    if shared {
        if !path.is_file() {
            return Err(format!("the library {library} does not exist"));
        }
        let dir = path.parent().unwrap_or(Path::new("."));
        // `-Wl` splits on commas; keep the project's directory an opaque
        // argument instead of letting its name become more linker options.
        return Ok(vec![
            library.to_string(),
            "-Xlinker".into(),
            "-rpath".into(),
            "-Xlinker".into(),
            dir.display().to_string(),
        ]);
    }
    if library.contains('/') || library.ends_with(".a") {
        if !path.is_file() {
            return Err(format!("the library {library} does not exist"));
        }
        return Ok(vec![library.to_string()]);
    }
    Ok(vec![format!("-l{library}")])
}

/// How an executable links: `strip` leaves out its symbol table,
/// `statically` links the C library into it, a `target` makes it for
/// another machine, statically, and a debug build's runs can be recorded
/// (toolchain 7.6).
/// Whether an object calls the runtime's loading of shared libraries.
fn loads_libraries(object: &[u8]) -> bool {
    use object::{Object, ObjectSymbol};
    let Ok(file) = object::File::parse(object) else { return false };
    file.symbols().filter(|symbol| symbol.is_undefined()).any(|symbol| {
        let name = symbol.name().unwrap_or_default();
        let name = name.strip_prefix('_').filter(|_| file.format() == object::BinaryFormat::MachO).unwrap_or(name);
        matches!(name, "tondo_rt_library_open" | "tondo_rt_library_program")
    })
}

#[derive(Clone, Copy, Default)]
pub struct Linking {
    pub strip: bool,
    pub statically: bool,
    pub target: Option<Target>,
    pub debug: bool,
}

/// Links an object file with the embedded runtime and the native
/// libraries (`-lname` or files) into an executable.
/// Whether this is a `tondo` for musl on a system without it, as an old one
/// with glibc takes: what it builds then carries its C library.
fn no_system_libc() -> bool {
    cfg!(target_env = "musl") && !Path::new(crate::link::host_interpreter()).exists()
}

/// The runtime's functions in the archive a build links, as a live build
/// lists them for its patches; read once for each runtime.
pub fn runtime_functions(statically: bool, target: Option<Target>) -> Result<Vec<String>, String> {
    let (archive, kind) = match target.filter(|t| !t.native()) {
        Some(target) => (target.pack(RUNTIME_IDENTITY.trim())?.remove(0), target.name()),
        None if statically || target.is_some() || no_system_libc() => (carried(STATIC[0].0, STATIC[0].1)?, "static"),
        None => (carried("libtondo_runtime", RUNTIME)?, "dynamic"),
    };
    let listed = cache_dir().join("live").join(format!("runtime-{RUNTIME_HASH}-{kind}.txt"));
    if let Ok(text) = std::fs::read_to_string(&listed) {
        return Ok(text.lines().map(String::from).collect());
    }
    use object::{Object, ObjectSymbol};
    let bytes = std::fs::read(&archive).map_err(|e| format!("cannot read {}: {e}", archive.display()))?;
    let parsed = object::read::archive::ArchiveFile::parse(&bytes[..]).map_err(|e| e.to_string())?;
    let mut names = Vec::new();
    for member in parsed.members() {
        let member = member.map_err(|e| e.to_string())?;
        let Ok(file) = object::File::parse(member.data(&bytes[..]).map_err(|e| e.to_string())?) else { continue };
        for symbol in file.symbols() {
            let name = symbol.name().unwrap_or_default();
            let name = name.strip_prefix('_').filter(|_| file.format() == object::BinaryFormat::MachO).unwrap_or(name);
            if symbol.is_global()
                && symbol.is_definition()
                && symbol.kind() == object::SymbolKind::Text
                && let Some(rest) = name.strip_prefix("tondo_rt_")
            {
                names.push(format!("tondo_rt_{rest}"));
            }
        }
    }
    names.sort();
    names.dedup();
    let _ = std::fs::create_dir_all(listed.parent().expect("a directory"));
    let _ = write_atomic(&listed, names.join("\n").as_bytes());
    Ok(names)
}

pub fn link(object: &[u8], output: &Path, libraries: &[String], linking: Linking) -> Result<(), String> {
    let _linking = crate::times::part("link");
    // A static executable loads no library (standard library 19.3): the
    // object calls the runtime's loading when the program reaches it.
    if (linking.statically || linking.target.is_some()) && loads_libraries(object) {
        return Err(match linking.target {
            Some(target) => format!(
                "a static executable loads no library, and a build with --target {} is static: this program loads libraries with `ffi.Library`; build it on the machine it runs on, without --target",
                target.name()
            ),
            None => "a static executable loads no library: this program loads libraries with `ffi.Library`; build it without --static".into(),
        });
    }
    if let Some(target) = linking.target.filter(|t| !t.native()) {
        let archives = target.pack(RUNTIME_IDENTITY.trim())?;
        let product = crate::link::Product::Executable {
            strip: linking.strip,
            statically: true,
            target: Some(target),
            recordable: linking.debug,
        };
        return crate::link::link(object, &archives, &[], libraries, output, product);
    }
    if linking.statically || linking.target.is_some() || no_system_libc() {
        if STATIC[2].1.is_empty() {
            let why = if cfg!(target_os = "linux") {
                "this tondo was built without Rust's musl target, which a static executable needs"
            } else {
                "a static executable is for Linux: this system has no static C library; build without --static"
            };
            return Err(why.into());
        }
        let archives = STATIC.iter().map(|(name, bytes)| carried(name, bytes)).collect::<Result<Vec<_>, _>>()?;
        let product = crate::link::Product::Executable {
            strip: linking.strip,
            statically: true,
            target: None,
            recordable: linking.debug,
        };
        return crate::link::link(object, &archives, &[], libraries, output, product);
    }
    let runtime = carried("libtondo_runtime", RUNTIME)?;
    let mut runtime_args: Vec<String> = RUNTIME_LINK_ARGS.split_whitespace().map(String::from).collect();
    if !UNWIND.is_empty() {
        let unwind = carried("libunwind", UNWIND)?;
        for arg in &mut runtime_args {
            if arg == "-lunwind" {
                *arg = unwind.display().to_string();
            }
        }
    }
    // `TONDO_CC` links with the system's C compiler instead.
    let Ok(linker) = std::env::var("TONDO_CC") else {
        let mut archives = vec![runtime];
        let unwind = runtime_args.iter().position(|a| a.ends_with(".a")).map(|i| runtime_args.remove(i));
        archives.extend(unwind.map(PathBuf::from));
        let product = crate::link::Product::Executable {
            strip: linking.strip,
            statically: false,
            target: None,
            recordable: linking.debug,
        };
        return crate::link::link(object, &archives, &runtime_args, libraries, output, product);
    };
    let dir = cache_dir().join("runtime");
    let object_path = dir.join(format!("object-{}.o", aside()));
    std::fs::write(&object_path, object).map_err(|e| format!("cannot write {}: {e}", object_path.display()))?;
    let mut native = Vec::new();
    for library in libraries {
        native.extend(link_arguments(&linker, library)?);
    }
    let result = Command::new(&linker)
        .arg("-o")
        .arg(output)
        .arg(&object_path)
        .args(native)
        .arg(&runtime)
        .args(&runtime_args)
        // Unused runtime code and the standard library's debug info would
        // otherwise make up most of every executable.
        .args(if cfg!(target_os = "macos") {
            ["-Wl,-dead_strip", "-Wl,-S"]
        } else {
            ["-Wl,--gc-sections", "-Wl,--strip-debug"]
        })
        .args(linking.strip.then_some(if cfg!(target_os = "macos") { "-Wl,-x" } else { "-Wl,--strip-all" }))
        .output();
    let _ = std::fs::remove_file(&object_path);
    match result {
        Ok(out) if out.status.success() => Ok(()),
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            // A C function no linked library defines.
            let mut missing: Vec<&str> = stderr
                .lines()
                .filter_map(|line| line.split("undefined reference to `").nth(1)?.split('\'').next())
                .collect();
            missing.dedup();
            if missing.is_empty() {
                return Err(format!("linking failed:\n{stderr}"));
            }
            Err(crate::link::undefined_functions(&missing))
        }
        Err(e) => {
            Err(format!("cannot run the linker `{linker}`: {e}; install it, or unset TONDO_CC to link without one"))
        }
    }
}

#[cfg(test)]
mod tests {
    use object::{Object, ObjectSection, ObjectSymbol};
    use std::collections::BTreeSet;
    use std::io::Read;
    use std::time::{Duration, SystemTime};

    /// A shared library's directory stays one argument to the linker, even
    /// when its name resembles more options in a compiler driver's `-Wl` list.
    #[test]
    fn a_shared_library_path_is_one_linker_argument() {
        let dir = super::temporary("tondo-link,-plugin,other");
        std::fs::create_dir(&dir).unwrap();
        let library = dir.join("libnative.so");
        std::fs::write(&library, []).unwrap();
        let library = library.display().to_string();
        assert_eq!(
            super::link_arguments("cc", &library).unwrap(),
            [library, "-Xlinker".into(), "-rpath".into(), "-Xlinker".into(), dir.display().to_string(),]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn package_inputs_stay_below_the_directory_that_listed_them() {
        let base = std::env::temp_dir().join(format!("tondo-package-inputs-{}", std::process::id()));
        std::fs::create_dir(&base).unwrap();
        let package = base.join("project");
        let files = ["src/main.to", "src/main_test.to", "tests/check.to", "tondo.toml"];
        let make = |marker: &str| {
            std::fs::create_dir_all(package.join("src")).unwrap();
            std::fs::create_dir(package.join("tests")).unwrap();
            for name in files {
                std::fs::write(package.join(name), marker).unwrap();
            }
        };
        make("");
        let inputs = super::test_inputs(&package).unwrap();
        assert_eq!(inputs.len(), files.len());
        std::fs::rename(&package, base.join("original")).unwrap();
        make("replacement");
        let read: Vec<_> = inputs.iter().map(|input| input.bytes().unwrap()).collect();
        std::fs::remove_dir_all(&base).unwrap();
        assert!(read.iter().all(Vec::is_empty), "{read:?}");
    }

    /// The names an archive's member defines for others, and whether its code
    /// has thread-local variables of the initial-exec model.
    fn defined(member: &[u8]) -> (BTreeSet<String>, bool) {
        let file = object::File::parse(member).unwrap();
        let names = file.symbols().filter(|symbol| symbol.is_global() && !symbol.is_undefined());
        let fixed = file.sections().flat_map(|section| section.relocations()).any(|(_, relocation)| {
            let object::RelocationFlags::Elf { r_type } = relocation.flags() else { return false };
            match file.architecture() {
                object::Architecture::X86_64 => r_type == object::elf::R_X86_64_GOTTPOFF,
                _ => r_type == object::elf::R_AARCH64_TLSIE_ADR_GOTTPREL_PAGE21,
            }
        });
        (names.map(|symbol| symbol.name().unwrap().to_string()).collect(), fixed)
    }

    /// With glibc a library links another build of the runtime's allocator,
    /// which `library` puts in the place of the member of its name. The two
    /// define the same, so that neither is left behind by an update of
    /// mimalloc, and differ in how they reach their thread-local variables.
    #[test]
    fn a_library_links_the_runtimes_allocator_built_for_it() {
        if !cfg!(all(target_os = "linux", target_env = "gnu")) {
            return assert!(super::ALLOCATOR.is_empty());
        }
        let members = |compressed: &[u8], wanted: Option<&str>| {
            let mut bytes = Vec::new();
            flate2::read::GzDecoder::new(compressed).read_to_end(&mut bytes).unwrap();
            let archive = object::read::archive::ArchiveFile::parse(&*bytes).unwrap();
            let named = archive.members().map(|member| {
                let member = member.unwrap();
                (String::from_utf8_lossy(member.name()).into_owned(), member.data(&*bytes).unwrap().to_vec())
            });
            named.filter(|(name, _)| wanted.is_none_or(|wanted| name == wanted)).collect::<Vec<_>>()
        };
        let library = members(super::ALLOCATOR, None);
        assert_eq!(library.len(), 1);
        let program = members(super::RUNTIME, Some(&library[0].0));
        assert_eq!(program.len(), 1, "the runtime has one {}", library[0].0);
        let ((of_library, library_fixed), (of_program, program_fixed)) =
            (defined(&library[0].1), defined(&program[0].1));
        assert!(of_library.contains("mi_malloc"));
        assert_eq!(of_library, of_program);
        assert!(!library_fixed && program_fixed, "only the program's takes room the loader has little of");
    }

    /// A program that calls a recorded function without its wrapper would not link.
    #[test]
    fn the_runtime_has_the_wrapper_of_each_recorded_function() {
        let mut bytes = Vec::new();
        flate2::read::GzDecoder::new(super::RUNTIME).read_to_end(&mut bytes).unwrap();
        let archive = object::read::archive::ArchiveFile::parse(&*bytes).unwrap();
        let symbols = archive.symbols().unwrap().expect("the runtime's archive has an index");
        let defined: BTreeSet<Vec<u8>> = symbols.map(|symbol| symbol.unwrap().name().to_vec()).collect();
        let prefix = if cfg!(target_os = "macos") { "_" } else { "" };
        let wrapper = |name: &&&str| defined.contains(format!("{prefix}tondo_rr_{name}").as_bytes());
        let missing: Vec<_> = crate::link::recorded().iter().filter(|name| !wrapper(name)).collect();
        assert!(missing.is_empty(), "no wrapper in replay/calls.rs of {missing:?}");
    }

    /// A revision's tree, as an archive gives it, has every file at its
    /// commit's time; touched, every one of them is newer than a build made
    /// before, so cargo builds its crates again.
    #[test]
    fn a_revisions_files_are_made_newer_than_any_build() {
        let tree = std::env::temp_dir().join(format!("tondo-touch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tree);
        std::fs::create_dir_all(tree.join("crates/tondo/src")).unwrap();
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        for file in ["Cargo.toml", "crates/tondo/src/main.rs", "crates/tondo/src/driver.rs"] {
            std::fs::write(tree.join(file), "").unwrap();
            std::fs::File::options().write(true).open(tree.join(file)).unwrap().set_modified(old).unwrap();
        }
        let built = SystemTime::now() - Duration::from_secs(1);
        super::touch_all(&tree).unwrap();
        for file in ["Cargo.toml", "crates/tondo/src/main.rs", "crates/tondo/src/driver.rs"] {
            assert!(std::fs::metadata(tree.join(file)).unwrap().modified().unwrap() > built, "{file}");
        }
        let _ = std::fs::remove_dir_all(&tree);
    }

    /// A kept compiler counts as its revision's only with the record of the
    /// build that made it, naming that revision, and the bytes the record's
    /// sha256 gives.
    #[test]
    fn a_kept_compiler_is_trusted_by_its_record() {
        let kept = std::env::temp_dir().join(format!("tondo-kept-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&kept);
        std::fs::create_dir_all(&kept).unwrap();
        std::fs::write(kept.join("tondo"), b"an executable").unwrap();
        let sha = crate::hash::sha256_hex(b"an executable");
        let record = |revision: &str, sha256: &str, built: bool| {
            let record = serde_json::json!({ "revision": revision, "sha256": sha256, "built": built });
            std::fs::write(kept.join("built.json"), record.to_string()).unwrap();
        };
        assert!(!super::kept_is(&kept, "abc"), "no record");
        record("abc", &sha, true);
        assert!(super::kept_is(&kept, "abc"));
        assert!(!super::kept_is(&kept, "def"), "another revision's");
        record("abc", &sha, false);
        assert!(!super::kept_is(&kept, "abc"), "found, not built");
        record("abc", &sha, true);
        std::fs::write(kept.join("tondo"), b"other bytes").unwrap();
        assert!(!super::kept_is(&kept, "abc"), "other bytes");
        let _ = std::fs::remove_dir_all(&kept);
    }

    /// Cargo's own words on whether it built `tondo` or found it built.
    #[test]
    fn cargo_finding_tondo_built_is_told() {
        let artifact = |name: &str, kind: &str, fresh: bool| {
            format!(
                "{{\"reason\":\"compiler-artifact\",\"target\":{{\"name\":\"{name}\",\"kind\":[\"{kind}\"]}},\"fresh\":{fresh}}}\n"
            )
        };
        let built = artifact("tondo", "bin", false) + &artifact("tondo_runtime", "lib", true);
        assert!(!super::fresh_tondo(built.as_bytes()));
        let found = artifact("tondo", "lib", false) + &artifact("tondo", "bin", true);
        assert!(super::fresh_tondo(found.as_bytes()));
        assert!(!super::fresh_tondo(b"{\"reason\":\"build-finished\",\"success\":true}\n"));
    }

    /// Two long listings alike show no change, and one instruction changed
    /// in the middle of them shows as that one alone.
    #[test]
    fn diffs_long_listings_by_what_changed() {
        let listing: Vec<String> = (0..12_000).map(|i| format!("add rax, {i}")).collect();
        let changed =
            |lines: &[String]| lines.iter().filter(|line| !line.starts_with(' ')).cloned().collect::<Vec<_>>();
        assert!(changed(&super::line_diff(&listing, &listing)).is_empty());
        let mut other = listing.clone();
        other[6_000] = "sub rax, 1".to_string();
        let diff = super::line_diff(&listing, &other);
        assert_eq!(changed(&diff), ["+sub rax, 1", "-add rax, 6000"]);
        assert_eq!(diff.len(), 12_001);
    }

    /// A name that the cache gives an entry, `n` telling it from others.
    fn hash(n: u32) -> String {
        format!("{n:016x}")
    }

    /// A cache with these entries, each unused for its days and with a file of 1,000
    /// bytes.
    fn cache_of(name: &str, now: SystemTime, entries: &[(&str, u64)]) -> std::path::PathBuf {
        let cache = std::env::temp_dir().join(format!("tondo-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&cache);
        std::fs::create_dir_all(&cache).unwrap();
        for (name, days) in entries {
            std::fs::create_dir_all(cache.join(name)).unwrap();
            std::fs::write(cache.join(name).join("built"), [0u8; 1000]).unwrap();
            used(&cache.join(name), now, *days);
        }
        cache
    }

    fn used(path: &std::path::Path, now: SystemTime, days: u64) {
        let file = std::fs::File::open(path).unwrap();
        file.set_modified(now - Duration::from_secs(days * 24 * 60 * 60)).unwrap();
    }

    /// The path in the cache of the build `build` of the program `program`.
    fn build(kind: &str, program: u32, build: u32) -> String {
        format!("{kind}/{}/{}", hash(program), hash(build))
    }

    const NO_LIMIT: u64 = u64::MAX;
    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    /// What no one used in 30 days goes, of every kind, with the directories left
    /// empty and the entries of the layout before programs had one; and what has no
    /// name of the cache's stays. Once an hour at most.
    #[test]
    fn tidies_what_no_one_used_in_30_days() {
        let now = SystemTime::now();
        let old = [
            build("run", 1, 1),
            build("test", 2, 1),
            format!("run/{}-{}", hash(3), hash(4)),
            format!("meta/{}", hash(1)),
            format!("revision/{COMMIT}"),
            format!("compiler/{COMMIT}"),
        ];
        let kept = [build("run", 1, 2), format!("meta/{}", hash(2))];
        let others = [
            "run/suite/old".to_string(),
            "run/a-b".to_string(),
            format!("run/{}/old", hash(1)),
            "meta/notes".to_string(),
            "revision/r1".to_string(),
            format!("deps/git-{COMMIT}"),
        ];
        let mut entries: Vec<(&str, u64)> = old.iter().chain(&others).map(|name| (name.as_str(), 31)).collect();
        entries.extend(kept.iter().map(|name| (name.as_str(), 29)));
        let cache = cache_of("tidy", now, &entries);
        assert_eq!(super::tidy(&cache, now, NO_LIMIT, &|| false), Some(()));
        assert!(old.iter().all(|name| !cache.join(name).exists()) && !cache.join("test").join(hash(2)).exists());
        assert!(kept.iter().chain(&others).all(|name| cache.join(name).exists()));
        let again = cache.join(&kept[1]);
        used(&again, now, 40);
        let tidied = std::fs::File::options().write(true).open(cache.join(super::TIDIED)).unwrap();
        // Not again within the hour, by a clock a little behind the file's too.
        for at in [now - super::TIDY_EACH / 2, now + super::TIDY_EACH / 2] {
            tidied.set_modified(at).unwrap();
            assert_eq!(super::tidy(&cache, now, NO_LIMIT, &|| false), None);
            assert!(again.exists());
        }
        // Later, and where the file is of a time still far ahead.
        for at in [now - super::TIDY_EACH, now + 9 * super::DAY] {
            tidied.set_modified(at).unwrap();
            std::fs::create_dir_all(&again).unwrap();
            used(&again, now, 40);
            assert_eq!(super::tidy(&cache, now, NO_LIMIT, &|| false), Some(()));
            assert!(!again.exists());
        }
        std::fs::remove_dir_all(&cache).unwrap();
    }

    /// A directory for a while is this user's alone and held: what a process that is gone
    /// left goes, and neither what another holds nor what is not `tondo`'s.
    #[test]
    fn a_directory_for_a_while_goes_with_its_process() {
        use std::os::unix::fs::PermissionsExt;
        let place = std::env::temp_dir().join(format!("tondo-works-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&place);
        std::fs::create_dir_all(&place).unwrap();
        let [left, held, open, empty] = [1, 2, 3, 4].map(|n| place.join(format!("tondo-work-{}", hash(n))));
        let others = [place.join("tondo-work-notes"), place.join(format!("my-tondo-work-{}", hash(1)))];
        for dir in [&left, &held, &open].into_iter().chain(&others) {
            crate::user_cache::make(dir).unwrap();
            std::fs::write(dir.join("file"), "").unwrap();
            std::fs::write(dir.join(super::WORK_MARK), "").unwrap();
        }
        // Empty, one that is old is of a process killed before it held it, and a new one of
        // a process that is about to.
        let new = place.join(format!("tondo-work-{}", hash(7)));
        crate::user_cache::make(&new).unwrap();
        crate::user_cache::make(&empty).unwrap();
        std::fs::File::open(&empty).unwrap().set_modified(SystemTime::now() - 2 * super::DAY).unwrap();
        // One of the user's own that another gave such a name.
        let renamed = place.join(format!("tondo-work-{}", hash(5)));
        crate::user_cache::make(&renamed).unwrap();
        std::fs::write(renamed.join("file"), "").unwrap();
        std::os::unix::fs::symlink(&others[0], place.join(format!("tondo-work-{}", hash(6)))).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
        let lock = std::fs::File::open(&held).unwrap();
        lock.lock_shared().unwrap();
        let made = super::make_work(&place).unwrap();
        assert!(crate::user_cache::alone(&made) && std::fs::read_dir(&made).unwrap().count() == 1);
        assert!(!left.exists() && !empty.exists() && held.join("file").exists() && open.join("file").exists());
        assert!(renamed.join("file").exists() && new.exists());
        assert!(others.iter().all(|dir| dir.join("file").exists()));
        // Its own is held, and another process's look leaves it.
        let next = super::make_work(&place).unwrap();
        assert!(next != made && held.exists());
        // A place that is not there is made, for the user alone.
        std::fs::remove_dir_all(&place).unwrap();
        assert!(super::make_work(&place.join("deep")).is_ok() && crate::user_cache::alone(&place));
        std::fs::write(place.join("plain"), "").unwrap();
        assert!(super::make_work(&place.join("plain")).unwrap_err().contains("cannot be made"));
        std::fs::remove_dir_all(&place).unwrap();
    }

    /// Many that make one at once each have it: what looks for those that are left takes
    /// none that another has just made.
    #[test]
    fn directories_for_a_while_are_made_at_once() {
        let place = std::env::temp_dir().join(format!("tondo-works-at-once-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&place);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| (0..300).for_each(|_| _ = super::make_work(&place).unwrap()));
            }
        });
        std::fs::remove_dir_all(&place).unwrap();
    }

    /// What cleans the temporary directory may take one that is new: it is made again.
    #[test]
    fn a_directory_for_a_while_that_goes_as_it_is_made_is_made_again() {
        let place = std::env::temp_dir().join(format!("tondo-works-cleaned-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&place);
        // Fewer for each than its tries, as each try that fails takes one.
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
        let (over, left) = (AtomicBool::new(false), AtomicUsize::new(0));
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !over.load(SeqCst) {
                    for (_, new) in super::directories(&place) {
                        if left.load(SeqCst) > 0 && std::fs::remove_dir(new).is_ok() {
                            left.fetch_sub(1, SeqCst);
                        }
                    }
                }
            });
            let made = (0..3_000).try_for_each(|_| {
                left.store(super::MAKES / 2, SeqCst);
                super::make_work(&place).map(|dir| _ = std::fs::remove_dir_all(dir))
            });
            over.store(true, SeqCst);
            made.unwrap();
        });
        let _ = std::fs::remove_dir_all(&place);
    }

    /// The directory of a build is made though another process takes away that of its
    /// program, as empty, meanwhile; and where it cannot be, that is said.
    #[test]
    fn a_build_is_made_while_its_programs_directory_goes() {
        let program = std::env::temp_dir().join(format!("tondo-entries-at-once-{}", std::process::id()));
        // Fewer for each build than its tries, as each try that fails takes one.
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
        let (over, left) = (AtomicBool::new(false), AtomicUsize::new(0));
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !over.load(SeqCst) {
                    if left.load(SeqCst) > 0 && std::fs::remove_dir(&program).is_ok() {
                        left.fetch_sub(1, SeqCst);
                    }
                }
            });
            let made = (0..3_000).try_for_each(|_| {
                left.store(super::MAKES / 2, SeqCst);
                super::make_entry(&program.join("build"))?;
                std::fs::remove_dir(program.join("build")).map_err(|e| e.to_string())
            });
            over.store(true, SeqCst);
            made.unwrap();
        });
        let _ = std::fs::remove_dir(&program);
        // A link that leads nowhere is never a directory.
        std::os::unix::fs::symlink(program.join("nowhere/none"), &program).unwrap();
        let refused = super::make_entry(&program.join("build"));
        std::fs::remove_file(&program).unwrap();
        assert!(refused.is_err());
    }

    /// Whatever a system says as the directory of a program goes while a build is made in
    /// it, the build is made again; and what it says each time is told in the end.
    #[test]
    fn a_build_is_made_again_whatever_is_said_of_one_that_went() {
        use std::io::ErrorKind::{AlreadyExists, InvalidInput, NotFound, PermissionDenied};
        let program = std::env::temp_dir().join(format!("tondo-entries-again-{}", std::process::id()));
        let entry = program.join("build");
        let tries = std::cell::Cell::new(0);
        let made = |fails: usize, why: std::io::ErrorKind| {
            tries.set(0);
            let make = |entry: &std::path::Path| {
                tries.set(tries.get() + 1);
                if tries.get() <= fails { Err(why.into()) } else { std::fs::create_dir_all(entry) }
            };
            super::made(&entry, make, super::hold)
        };
        for why in [NotFound, AlreadyExists, InvalidInput] {
            assert_eq!((made(1, why), tries.get()), (Ok(()), 2));
            assert!(entry.is_dir());
            std::fs::remove_dir(&entry).unwrap();
            let said = made(usize::MAX, why).unwrap_err();
            assert!(said.ends_with(&std::io::Error::from(why).to_string()), "{said}");
            assert_eq!(tries.get(), super::MAKES);
        }
        assert!(made(1, PermissionDenied).is_err() && tries.get() == 1);
        std::fs::remove_dir_all(&program).unwrap();
    }

    /// A pass that finds a program's directory empty, as a build is about to make its own
    /// there, takes it; the build makes both again, and goes on.
    #[test]
    fn a_build_is_made_though_a_pass_takes_its_programs_directory() {
        let now = SystemTime::now();
        let cache = cache_of("filled", now, &[]);
        let entry = cache.join(build("run", 1, 1));
        let program = entry.parent().unwrap();
        let turns = std::cell::Cell::new(0);
        // As `create_dir_all`, with a whole pass between its two directories.
        let make = |entry: &std::path::Path| {
            std::fs::create_dir_all(program)?;
            turns.set(turns.get() + 1);
            if turns.get() == 1 {
                assert_eq!(super::tidy(&cache, now, NO_LIMIT, &|| false), Some(()));
                assert!(!program.exists());
            }
            std::fs::create_dir(entry)
        };
        let held = super::made(&entry, make, super::locked).unwrap();
        assert!(turns.get() == 2 && entry.is_dir());
        drop(held);
        std::fs::remove_dir_all(&cache).unwrap();
    }

    /// What another user puts at the name of one meanwhile keeps nobody waiting.
    #[test]
    fn a_pipe_in_the_place_of_a_directory_is_passed_over() {
        let pipe = std::env::temp_dir().join(format!("tondo-work-pipe-{}", std::process::id()));
        let path = std::ffi::CString::new(pipe.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        let (done, waited) = std::sync::mpsc::channel();
        let there = pipe.clone();
        std::thread::spawn(move || {
            super::take_work(&there);
            done.send(super::hold(&there).is_err())
        });
        let refused = waited.recv_timeout(Duration::from_secs(60));
        std::fs::remove_file(&pipe).unwrap();
        assert_eq!(refused, Ok(true));
    }

    /// A process that runs for long makes another where its own went, or where what has
    /// its name is not its user's alone; and what it uses is not old.
    #[test]
    fn a_directory_for_a_while_that_went_is_made_again() {
        use std::os::unix::fs::PermissionsExt;
        let place = std::env::temp_dir().join(format!("tondo-works-again-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&place);
        let mut work = None;
        let mut keep = || {
            super::keep_work(&mut work, &place).unwrap();
            work.clone().unwrap()
        };
        let first = keep();
        std::fs::File::open(&first).unwrap().set_modified(SystemTime::now() - 2 * super::DAY).unwrap();
        assert_eq!(keep(), first);
        assert!(first.metadata().unwrap().modified().unwrap().elapsed().unwrap_or_default() < super::DAY);
        std::fs::remove_dir_all(&first).unwrap();
        let second = keep();
        assert!(second != first && crate::user_cache::alone(&second));
        std::fs::set_permissions(&second, std::fs::Permissions::from_mode(0o777)).unwrap();
        let third = keep();
        assert!(third != second && crate::user_cache::alone(&third));
        // While something of it is there, it says what it is, and the next takes it.
        let shut = third.join("shut");
        std::fs::create_dir(&shut).unwrap();
        std::fs::write(shut.join("file"), "").unwrap();
        std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o500)).unwrap();
        super::remove_work(&third);
        assert!(!third.exists() || third.join(super::WORK_MARK).exists());
        if shut.exists() {
            std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        super::remove_work(&third);
        assert!(!third.exists());
        std::fs::remove_dir_all(&place).unwrap();
    }

    /// Every file `tondo` has for a while goes through `temporary`: in the temporary
    /// directory another user may have its name first. What asks for that directory
    /// besides is named here, with why.
    #[test]
    fn no_name_in_the_temporary_directory_can_be_guessed() {
        let allowed = [
            // `temporary` itself, and the cache, both in a directory of the user's alone.
            ("driver.rs", 2),
            // What a replay is given, and no file.
            ("debug.rs", 1),
            // The tools' sockets, whose directory is checked, and what says where it is.
            ("observe.rs", 1),
            // A file that is made new or not at all.
            ("runner/shared.rs", 1),
        ];
        let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut found = std::collections::BTreeMap::new();
        let mut paths = vec![source.clone()];
        while let Some(path) = paths.pop() {
            if path.is_dir() {
                paths.extend(std::fs::read_dir(path).unwrap().map(|entry| entry.unwrap().path()));
            } else if path.extension().is_some_and(|e| e == "rs") {
                let text = std::fs::read_to_string(&path).unwrap();
                let uses = text.split("#[cfg(test)]\nmod ").next().unwrap().matches("temp_dir()").count();
                if uses > 0 {
                    found.insert(path.strip_prefix(&source).unwrap().to_str().unwrap().to_string(), uses);
                }
            }
        }
        let allowed = allowed.map(|(file, uses)| (file.to_string(), uses)).into_iter().collect();
        assert_eq!(found, allowed, "write in what `driver::temporary` gives");
    }

    /// A directory of 1970, as an archive with no times leaves, says nothing of when
    /// it was used: the builds of a program are asked about one by one, and the 30
    /// days of one begin when it is seen.
    #[test]
    fn a_time_of_1970_is_not_known() {
        let now = SystemTime::now();
        let [held, unknown, old] = [1, 2, 3].map(|n| build("run", 1, n));
        let cache = cache_of("epoch", now, &[(&held, 0), (&unknown, 0), (&old, 31)]);
        let lock = super::make_entry_locked(&cache.join(&held)).unwrap();
        for dir in [cache.join("run").join(hash(1)), cache.join(&unknown), cache.join(&held)] {
            std::fs::File::open(dir).unwrap().set_modified(SystemTime::UNIX_EPOCH).unwrap();
        }
        assert_eq!(super::tidy(&cache, now, NO_LIMIT, &|| false), Some(()));
        assert!(cache.join(&held).join("built").exists() && cache.join(&unknown).join("built").exists());
        assert!(!cache.join(&old).exists());
        let seen = std::fs::metadata(cache.join(&unknown)).unwrap().modified().unwrap();
        assert!(seen > now - Duration::from_secs(60));
        // Past the limit, what is not held goes, and what is held does not.
        used(&cache.join(super::TIDIED), now, 2);
        assert_eq!(super::tidy(&cache, now, 0, &|| false), Some(()));
        assert!(cache.join(&held).join("built").exists() && !cache.join(&unknown).exists());
        drop(lock);
        std::fs::remove_dir_all(&cache).unwrap();
    }

    /// Where `.gone` cannot be a directory of the cache's, or the file cannot be
    /// written, what has to go does all the same.
    #[test]
    fn tidies_where_its_own_files_cannot_be() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let now = SystemTime::now();
        let old = build("run", 1, 1);
        let outside = cache_of("own-outside", now, &[("kept", 0)]);
        let document = outside.join("document");
        std::fs::write(&document, "precious").unwrap();
        type Spoil<'a> = (&'a str, &'a dyn Fn(&std::path::Path));
        let spoils: [Spoil; 8] = [
            ("gone-file", &|cache| std::fs::write(cache.join(super::GONE), "").unwrap()),
            ("gone-link", &|cache| symlink(&outside, cache.join(super::GONE)).unwrap()),
            ("gone-shut", &|cache| {
                std::fs::create_dir(cache.join(super::GONE)).unwrap();
                std::fs::set_permissions(cache.join(super::GONE), std::fs::Permissions::from_mode(0o500)).unwrap();
            }),
            ("tidied-link", &|cache| symlink(&document, cache.join(super::TIDIED)).unwrap()),
            ("tidied-name", &|cache| std::fs::hard_link(&document, cache.join(super::TIDIED)).unwrap()),
            ("tidied-dir", &|cache| std::fs::create_dir(cache.join(super::TIDIED)).unwrap()),
            ("tidied-pipe", &|cache| {
                let path = std::ffi::CString::new(cache.join(super::TIDIED).to_str().unwrap()).unwrap();
                assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
            }),
            // As with no room on the disk: the directory takes no new file.
            ("tidied-shut", &|cache| {
                std::fs::create_dir(cache.join(super::GONE)).unwrap();
                std::fs::set_permissions(cache, std::fs::Permissions::from_mode(0o500)).unwrap();
            }),
        ];
        for (name, spoil) in spoils {
            let cache = cache_of(name, now, &[(&old, 31)]);
            spoil(&cache);
            assert!(!super::tidied(&cache, now, NO_LIMIT), "{name}");
            super::tidy(&cache, now, NO_LIMIT, &|| false);
            assert!(!cache.join(&old).exists(), "{name}");
            // What is not a file of its own is taken away for one that is.
            let made = ["tidied-link", "tidied-name", "tidied-pipe"].contains(&name);
            assert!(!made || super::tidied(&cache, now, NO_LIMIT), "{name}");
            assert_eq!(std::fs::read_to_string(&document).unwrap(), "precious", "{name}");
            assert!(outside.join("kept/built").exists(), "{name}");
            for shut in [cache.clone(), cache.join(super::GONE)].iter().filter(|dir| super::is_directory(dir)) {
                std::fs::set_permissions(shut, std::fs::Permissions::from_mode(0o700)).unwrap();
            }
            std::fs::remove_dir_all(&cache).unwrap();
        }
        std::fs::remove_dir_all(&outside).unwrap();
    }

    /// A list says what goes, but by names of the cache's alone and never through a
    /// link; a line that is none is passed over, and one cut short is whole.
    #[test]
    fn a_list_takes_nothing_that_is_not_the_caches() {
        use std::os::unix::fs::symlink;
        let now = SystemTime::now();
        let [first, last] = [1, 2].map(|n| build("run", n, 1));
        let outside = cache_of("list-outside", now, &[(&hash(5), 90), ("keep", 90)]);
        let out = outside.display();
        let (name, through) = (outside.file_name().unwrap().to_str().unwrap(), format!("run/{}/{}", hash(9), hash(5)));
        for (lines, rest) in [
            (vec![through.clone(), "run/link/keep".to_string()], ""),
            (vec![format!("run/../../{name}/keep"), format!("/{out}/keep"), format!("{out}/keep")], ""),
            (
                ["run", "run/", "", "deps/x", "runtime", "a\0b", "run//", "run/\r"].map(str::to_string).to_vec(),
                "\n\n\n",
            ),
            (vec![format!("run/{}", hash(1)), format!("run/{}/", hash(1))], ""),
        ] {
            let cache = cache_of("list", now, &[(&first, 40), (&last, 40)]);
            symlink(&outside, cache.join("run").join(hash(9))).unwrap();
            symlink(&outside, cache.join("run/link")).unwrap();
            let nanos = now.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos();
            // With no end of line after the last.
            let said = format!("0 {nanos}\n{first}\n{}\n{rest}{last}", lines.join("\n"));
            std::fs::write(cache.join(super::TIDIED), said).unwrap();
            assert_eq!(super::tidy(&cache, now, 0, &|| false), Some(()), "{lines:?}");
            assert!(!cache.join(&first).exists() && !cache.join(&last).exists(), "{lines:?}");
            assert!(outside.join("keep/built").exists() && outside.join(hash(5)).join("built").exists(), "{lines:?}");
            assert_eq!(std::fs::read_to_string(cache.join(super::TIDIED)).unwrap(), format!("0 {nanos}\n"));
            std::fs::remove_dir_all(&cache).unwrap();
        }
        // What is no list at all is looked at anew.
        let huge = format!("{0} {0}\n{first}\n", "9".repeat(30));
        let look = format!("look\nrun/x 1:1:/../../../{name}/keep\n../{name} 1:1:/keep\nrun/..");
        // Cut before it said when it was used.
        let cut = format!("look\nrun/{}", hash(1));
        for said in [huge.as_bytes(), look.as_bytes(), cut.as_bytes(), b"\xff\xfe\n", b"0", b"\n", b""] {
            let cache = cache_of("list", now, &[(&first, 40), (&last, 40)]);
            std::fs::write(cache.join(super::TIDIED), said).unwrap();
            assert_eq!(super::tidy(&cache, now, 0, &|| false), Some(()));
            assert!(!cache.join(&first).exists() && !cache.join(&last).exists() && outside.join("keep/built").exists());
            std::fs::remove_dir_all(&cache).unwrap();
        }
        std::fs::remove_dir_all(&outside).unwrap();
    }

    /// Each part of the cache is in `named`, by the sources that write there,
    /// with the names of what they write, and std.acme's directory is not.
    #[test]
    fn the_cache_knows_the_names_it_gives() {
        use super::{Named, named};
        let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        let mut dirs = vec![source.clone()];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() { dirs.push(path) } else { files.push(path) }
            }
        }
        // What is written right after one of these is a name in the cache's
        // directory, up to the end of the text or its first value.
        let writers = ["cache_dir().join(", "cache_entry(", "build_entry(", " cache(", "cache.join("];
        let mut parts = std::collections::BTreeSet::new();
        for file in files.iter().filter(|file| file.extension().is_some_and(|e| e == "rs")) {
            let text = std::fs::read_to_string(file).unwrap();
            let text = text.split("#[cfg(test)]\nmod ").next().unwrap();
            for writer in writers {
                for (at, _) in text.match_indices(writer) {
                    let given = text[at + writer.len()..].trim_start().trim_start_matches("format!(");
                    let Some(given) = given.strip_prefix('"') else { continue };
                    parts.insert(given.split(['"', '{']).next().unwrap().to_string());
                }
            }
        }
        assert!(parts.len() > 12 && parts.contains("run") && parts.contains("std-"), "{parts:?}");
        for part in &parts {
            let whole = match part.as_str() {
                "std-" => "std-0.1.0-dev",
                "compiler-baseline-" => "compiler-baseline-12.json",
                whole => whole,
            };
            let known = [true, false].iter().any(|directory| named(&[whole], *directory) != Named::Other);
            assert!(known, "`{part}` is written in the cache, and `named` does not know it");
        }
        let (h, commit) = (hash(7), "0123456789abcdef0123456789abcdef01234567");
        let sha = format!("{commit}{}", &commit[..24]);
        let directories = [
            "compiler-target".to_string(),
            ".gone/12-0".into(),
            "std-0.1.0-dev".into(),
            format!("run/{h}/{h}"),
            format!("test/{h}-{h}"),
            format!("meta/{h}"),
            format!("revision/{commit}"),
            format!("compiler/{commit}"),
            format!("git/{h}"),
            format!("git/{h}.partial12"),
            format!("deps/git-{commit}"),
            format!("deps/sha256-{sha}"),
            "deps/.partial-12".into(),
            format!("runtime-builds/x86_64-unknown-linux-gnu.runtime-fast.{h}"),
            format!("runtime-builds/.aarch64-apple-darwin.runtime.{h}.12"),
            format!("sources/{sha}"),
            "series/measuring-12".into(),
        ];
        let files = [
            super::TIDIED.to_string(),
            ".bounded".into(),
            "meta/.swept".into(),
            "compiler-baseline-12.json".into(),
            format!("runtime/libtondo_runtime-{h}.a"),
            format!("runtime/libtondo_runtime-static-{h}.a.index"),
            format!("runtime/libtondo_allocator-{h}.tmp12-0"),
            format!("runtime/libunwind-{h}.a.tmp12-0"),
            format!("runtime/libtondo_runtime-{h}.tmp12"),
            format!("runtime/rcrt1-static-{h}.a"),
            "runtime/object-12-0.o".into(),
            "runtime/object-12.o".into(),
            format!("runtime-builds/.x86_64-unknown-linux-musl.runtime-heap-checks.{h}.lock"),
            "dumps/my-program-12.dump.json".into(),
            "dumps/año 2-12.dump.json".into(),
            format!("live/{h}.json"),
            format!("live/{h}-12-13.json"),
            format!("live/{h}-12-13.lock"),
            format!("live/{h}-12-13.14.writing"),
            format!("live/runtime-{h}-dynamic.txt"),
            format!("live/runtime-{h}-aarch64-linux.tmp12-0"),
            "live/patch-12-13.bin".into(),
            "live/patch-12.bin".into(),
            "plugins/tondo_gdb.py".into(),
            format!("series/{sha}.json"),
            format!("series/{sha}.tmp12-0"),
            "series/whole-12.json".into(),
        ];
        let what = |path: &str, directory: bool| named(&path.split('/').collect::<Vec<_>>(), directory);
        for (paths, directory) in [(&directories[..], true), (&files, false)] {
            for path in paths {
                assert_eq!(what(path, directory), Named::Entry, "{path}");
                // Nor the other kind of that name, nor a name that goes on or
                // begins before.
                let place = path.rsplit_once('/').map_or(String::new(), |(place, _)| format!("{place}/"));
                let name = &path[place.len()..];
                let near = [format!("{path}-notes"), format!("{path}2x"), format!("{place}my-{name}")];
                for path in near.iter().filter(|_| place != "dumps/") {
                    assert_eq!(what(path, directory), Named::Other, "{path}");
                }
                assert_eq!(what(path, !directory), Named::Other, "{path}");
            }
        }
        // Each shape is of one of them.
        for (shapes, paths) in [(&super::DIRECTORIES[..], &directories[..]), (&super::FILES, &files)] {
            for shape in shapes {
                let seldom = [
                    format!("live/{h}-12.json"),
                    format!("live/{h}.12.writing"),
                    format!("live/runtime-{h}-static.tmp12"),
                ];
                let mut all = paths.iter().chain(&seldom);
                assert!(all.any(|path| super::like(path, shape)), "{shape}");
            }
        }
        assert!(["run", super::GONE].iter().all(|part| what(part, true) == Named::Part));
        assert_eq!(what(&format!("run/{h}"), true), Named::Part);
        // A link, or a file, of the name of a part.
        assert!(["run", super::GONE].iter().all(|part| what(part, false) == Named::Other));
        let upper = h.replace('0', "A");
        let others = [
            "acme".to_string(),
            "src".into(),
            "std-notes".into(),
            "std-2020-headers".into(),
            "std-1.2.3".into(),
            format!("series/{sha}.tmp12"),
            "compiler-baseline-2024-report".into(),
            ".gone/notes".into(),
            "run/suite".into(),
            format!("run/{h}-notes"),
            format!("run/{h}/drafts"),
            format!("run/{h}/main"),
            format!("run/suite/{h}"),
            format!("meta/{upper}"),
            format!("meta/{}", &h[1..]),
            "compiler/src".into(),
            "deps/git-main".into(),
            "deps/.partial-1st".into(),
            "dumps/notes.dump.json".into(),
            "dumps/-12.dump.json".into(),
            "runtime/libtondo_runtime.a".into(),
            "runtime/object-3d-models".into(),
            format!("runtime/libc-{h}-notes"),
            "runtime-builds/my-runtime-notes".into(),
            format!("live/{h}"),
            format!("live/{h}-album"),
            "live/patch-2024 trip".into(),
            "series/whole-2024-data".into(),
        ];
        for path in &others {
            for directory in [true, false] {
                assert_eq!(what(path, directory), Named::Other, "{path}");
            }
        }
    }

    /// A new build of a program lets go of the older ones but the last, and
    /// of none that a process still writes or runs.
    #[test]
    fn keeps_the_builds_in_use() {
        use std::os::unix::fs::PermissionsExt;
        let cache = std::env::temp_dir().join(format!("tondo-held-{}", std::process::id()));
        let program = cache.join("run").join(hash(0));
        let [held, old, last] = [1, 2, 3].map(hash);
        let now = SystemTime::now();
        super::make_entry(&program.join(&held)).unwrap();
        for (name, days) in [(&held, 3), (&old, 2), (&last, 1)] {
            std::fs::create_dir_all(program.join(name)).unwrap();
            let file = std::fs::File::open(program.join(name)).unwrap();
            file.set_modified(now - Duration::from_secs(days * 24 * 60 * 60)).unwrap();
        }
        let left = || [&held, &old, &last].map(|name| program.join(name).exists());
        super::forget_older(&cache, &program);
        assert_eq!(left(), [true, false, true]);
        // Another held in its place, it goes as any other.
        assert!(super::hold(&program.join(&last)).is_ok() && super::hold(&program.join(&old)).is_err());
        // Not at the first look for sure: a child that another test starts has a
        // copy of what this process has open, the lock too, until it runs its
        // program. The cap only bounds a build that never goes.
        let asked = std::time::Instant::now();
        while left() != [false, false, true] && asked.elapsed() < Duration::from_secs(60) {
            super::forget_older(&cache, &program);
            // Time is what is under test: until that child runs its program.
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(left(), [false, false, true]);
        // One that it cannot open is said, but to root, who opens any.
        let shut = |mode| std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(program.join(&last), shut(0o300)).unwrap();
        let made = super::make_entry(&program.join(&last));
        std::fs::set_permissions(program.join(&last), shut(0o700)).unwrap();
        assert_eq!(made.is_ok(), unsafe { libc::geteuid() } == 0, "{made:?}");
        std::fs::remove_dir_all(&cache).unwrap();
    }

    /// Over the limit, the builds no one used for longest go first, those
    /// of every kind together, once an hour; the limit is read in bytes or
    /// with a unit.
    #[test]
    fn bounds_the_builds_by_size() {
        let now = SystemTime::now();
        let names = [build("run", 1, 1), build("run", 1, 2), build("test", 2, 1), format!("meta/{}", hash(1))];
        let days = [3, 0, 2, 1];
        let entries: Vec<(&str, u64)> = names.iter().map(String::as_str).zip(days).collect();
        let cache = cache_of("bound", now, &entries);
        assert_eq!(super::tidy(&cache, now, 2500, &|| false), Some(()));
        assert_eq!(names.each_ref().map(|name| cache.join(name).exists()), [false, true, false, true]);
        assert!(!cache.join("test").join(hash(2)).exists());
        // Within the hour only a lower limit has it looked at again.
        for (limit, done) in [(2500, None), (9000, None), (1500, Some(())), (1500, None), (2500, None)] {
            assert_eq!(super::tidy(&cache, now, limit, &|| false), done, "{limit}");
        }
        assert_eq!(names.each_ref().map(|name| cache.join(name).exists()), [false, true, false, false]);
        std::fs::remove_dir_all(&cache).unwrap();
        for (given, bytes) in [("40G", 40u64 << 30), ("500M", 500 << 20), ("2048", 2048), ("1 gb", 1 << 30)] {
            unsafe { std::env::set_var("TONDO_CACHE_LIMIT", given) };
            assert_eq!(super::cache_limit(), bytes, "{given}");
        }
        unsafe { std::env::set_var("TONDO_CACHE_LIMIT", "lots") };
        assert_eq!(super::cache_limit(), 10 << 30);
        unsafe { std::env::remove_var("TONDO_CACHE_LIMIT") };
    }

    /// Cut at any of its steps, the cache is not said to be tidied, and what comes
    /// next goes on, in the look at what there is as in what goes.
    #[test]
    fn a_tidying_cut_short_goes_on() {
        let now = SystemTime::now();
        let names: Vec<String> = (0..20).map(|n| build("run", n, 1)).collect();
        let builds: Vec<(&str, u64)> = names.iter().zip(1..).map(|(name, days)| (name.as_str(), days)).collect();
        let cache = cache_of("cut", now, &builds);
        let left = || names.iter().filter(|name| cache.join(name).exists()).count();
        let step = |steps: usize, limit| {
            let asked = std::cell::Cell::new(0);
            let done = super::tidy(&cache, now, limit, &|| asked.replace(asked.get() + 1) >= steps);
            (done, asked.get())
        };
        assert_eq!(step(5, 3500), (None, 6));
        assert_eq!(left(), 20);
        // The rest of the look at them, and the first five of those that go.
        assert_eq!(step(15 + 5, 3500), (None, 15 + 6));
        let after = left();
        assert_eq!(after, 15);
        // One at a time from there, the oldest first.
        for less in 1..=after - 3 {
            assert_eq!(step(1, 3500).0.is_some(), less == after - 3);
            assert_eq!(left(), after - less);
            assert!(names[..after - less].iter().all(|name| cache.join(name).exists()));
        }
        // Cut once it had taken a build, and not its program's directory. One used since
        // the list was made stays.
        std::fs::remove_dir_all(cache.join(&names[2])).unwrap();
        std::fs::File::open(cache.join(&names[0])).unwrap().set_modified(now + Duration::from_secs(1)).unwrap();
        let nanos = now.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos();
        std::fs::write(cache.join(super::TIDIED), format!("0 {nanos}\n{}\n{}\n", names[0], names[2])).unwrap();
        assert_eq!(step(9, 0).0, Some(()));
        assert!(!cache.join("run").join(hash(2)).exists() && left() == 2);
        // A list made for another limit says nothing of this one.
        std::fs::write(cache.join(super::TIDIED), format!("3500 0\n{}\n", names[0])).unwrap();
        assert_eq!(step(9, 0).0, Some(()));
        assert_eq!(left(), 0);
        std::fs::remove_dir_all(&cache).unwrap();
    }

    /// Nothing is done beside another that tidies, nor to a build in use; what one
    /// that ended left halfway goes, and never what a link there leads to.
    #[test]
    fn a_tidying_minds_the_others() {
        let now = SystemTime::now();
        let [used, old, provider] = [build("run", 1, 1), build("run", 2, 1), format!("meta/{}", hash(1))];
        let cache = cache_of("others", now, &[(&used, 9), (&provider, 9), (&old, 9), (".gone/7-0", 0)]);
        let outside = cache_of("others-outside", now, &[("kept", 0)]);
        std::os::unix::fs::symlink(&outside, cache.join(".gone/link")).unwrap();
        let other = std::fs::File::create(cache.join(super::TIDIED)).unwrap();
        other.lock().unwrap();
        assert_eq!(super::tidy(&cache, now, 0, &|| false), None);
        assert!(cache.join(&old).exists() && cache.join(".gone/7-0").exists());
        // Not only closed: a child that another test starts may have a copy.
        other.unlock().unwrap();
        let held = [&used, &provider].map(|name| super::make_entry_locked(&cache.join(name)).unwrap());
        assert_eq!(super::tidy(&cache, now, 0, &|| false), Some(()));
        assert!(!cache.join("run").join(hash(2)).exists() && cache.join(&used).join("built").exists());
        assert!(cache.join(&provider).join("built").exists());
        // Of what is there, only the link, which is not the cache's.
        let gone: Vec<_> = std::fs::read_dir(cache.join(".gone")).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert!(gone == ["link"] && outside.join("kept/built").exists(), "{gone:?}");
        drop(held);
        std::fs::remove_dir_all(&cache).unwrap();
        std::fs::remove_dir_all(&outside).unwrap();
    }

    /// A child that this process starts as it tidies has a copy of the lock until it runs
    /// its program: the next look does not wait for that.
    #[test]
    fn a_child_keeps_no_lock_of_a_tidying() {
        let now = SystemTime::now();
        let cache = cache_of("forked", now, &[(&build("run", 1, 1), 9)]);
        let child = std::cell::Cell::new(None);
        // Asked with the lock taken. The child only waits, as another thread may have held
        // anything else as it began; and not for ever, should nobody end it.
        let starts = || {
            if child.get().is_none() {
                match unsafe { libc::fork() } {
                    0 => unsafe {
                        libc::alarm(600);
                        libc::pause();
                        libc::_exit(0)
                    },
                    pid => child.set(Some(pid)),
                }
            }
            false
        };
        let looks = [super::tidy(&cache, now, NO_LIMIT, &starts), super::tidy(&cache, now, 0, &|| false)];
        let child = child.get().filter(|&pid| pid > 0).expect("a child");
        unsafe {
            libc::kill(child, libc::SIGKILL);
            libc::waitpid(child, std::ptr::null_mut(), 0);
        }
        assert_eq!(looks, [Some(()); 2]);
        std::fs::remove_dir_all(&cache).unwrap();
    }

    /// Threads that write the same file at once, as two analyses extracting
    /// the runtime, each write it whole.
    #[test]
    fn threads_write_one_file_at_once() {
        let dir = std::env::temp_dir().join(format!("tondo-aside-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("shared.a");
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    for _ in 0..200 {
                        super::write_atomic(&path, &[7; 4096]).unwrap();
                    }
                });
            }
        });
        assert_eq!(std::fs::read(&path).unwrap(), [7; 4096]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A runtime of another compiler that a build used today stays, as one
    /// of the editor's while the terminal's builds; an unused one goes.
    #[test]
    fn keeps_the_runtimes_other_compilers_use() {
        let dir = std::env::temp_dir().join(format!("tondo-runtimes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let now = SystemTime::now();
        let runtime = |hash: &str| dir.join(format!("libtondo_runtime-{hash}.a"));
        for (hash, hours) in [("00000000000000aa", 2), ("00000000000000bb", 30), ("00000000000000cc", 30)] {
            std::fs::write(runtime(hash), b"").unwrap();
            let file = std::fs::File::open(runtime(hash)).unwrap();
            file.set_modified(now - Duration::from_secs(hours * 60 * 60)).unwrap();
        }
        super::forget_others(&dir, "libtondo_runtime", "00000000000000cc", now);
        assert!(runtime("00000000000000aa").exists(), "used two hours ago");
        assert!(!runtime("00000000000000bb").exists(), "unused for a day");
        assert!(runtime("00000000000000cc").exists(), "its own");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
