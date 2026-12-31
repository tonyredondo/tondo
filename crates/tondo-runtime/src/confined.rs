//! Paths that stay inside a directory: how a path that comes from outside
//! the program, as a request's or a name an archive or a dump gives, is
//! opened below a directory the program chose. The directory is held open
//! and the system resolves each path from that handle, so that neither a
//! link nor a parent replaced between two operations takes one out of it. A
//! check of a path's spelling followed by an open of its name cannot promise
//! that: what the check saw is not what the open finds.
//!
//! A relative link whose resolution stays inside is followed. An absolute
//! link, even one that names a place inside, and one whose resolution leaves
//! the directory, even for a step, fail as `PermissionDenied`, as a `..`
//! that leaves it does; `Root::unlinked`, which reaches the directories an
//! archive writes in, follows none. `crates/tondo/tests/common/confinement.rs`
//! is the table of places every user of this file is held to.

use cap_fs_ext::DirExt as _;
use cap_std::fs::{Dir, Metadata, OpenOptions, OpenOptionsExt, Permissions, PermissionsExt};
use std::borrow::Borrow;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

/// A directory that the paths given to it stay inside.
pub struct Root {
    dir: Dir,
}

impl Root {
    /// The directory at `path`, which the program names: links on that path
    /// are followed, as the program chose it.
    pub fn open(path: impl AsRef<Path>) -> io::Result<Root> {
        Dir::open_ambient_dir(path, cap_std::ambient_authority()).map(|dir| Root { dir })
    }

    /// The directory at `relative` as a root of its own, reached from this
    /// one: what is below it leaves neither.
    pub fn sub(&self, relative: &str) -> io::Result<Root> {
        self.dir.open_dir(at(relative)).map(|dir| Root { dir })
    }

    /// The regular file at `relative`, open to read.
    pub fn open_regular(&self, relative: &str) -> io::Result<std::fs::File> {
        self.open_file(relative, OpenOptions::new().read(true))
    }

    /// The regular file at `relative`, open to read without following a
    /// link at its final name. Links in the directories before it remain
    /// confined to this root.
    pub fn open_regular_nofollow(&self, relative: impl AsRef<Path>) -> io::Result<std::fs::File> {
        self.open_file_at(relative.as_ref(), OpenOptions::new().read(true), libc::O_NOFOLLOW)
    }

    /// The regular file at `relative`, opened as `options` say: a directory
    /// is `IsADirectory`, and another kind of entry, as a pipe or a device,
    /// `InvalidInput`, found without waiting for a writer or a reader.
    pub fn open_file(&self, relative: &str, options: &OpenOptions) -> io::Result<std::fs::File> {
        self.open_file_at(at(relative), options, 0)
    }

    fn open_file_at(&self, relative: &Path, options: &OpenOptions, flags: i32) -> io::Result<std::fs::File> {
        let mut options = options.clone();
        // A pipe would wait for the other end, and a terminal could become
        // the process's own; on a regular file, `O_NONBLOCK` does nothing.
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY | flags);
        let file = self.dir.open_with(relative, &options)?.into_std();
        let kind = file.metadata()?.file_type();
        if kind.is_dir() {
            return Err(io::ErrorKind::IsADirectory.into());
        }
        if !kind.is_file() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "it is not a regular file"));
        }
        Ok(file)
    }

    /// The bytes of the file at `relative`.
    pub fn read(&self, relative: &str) -> io::Result<Vec<u8>> {
        self.dir.read(at(relative))
    }

    /// What the entry at `relative` is, without following it when it is a
    /// link: the links on the way to it are followed.
    pub fn entry(&self, relative: impl AsRef<Path>) -> io::Result<Metadata> {
        self.dir.symlink_metadata(at_path(relative.as_ref()))
    }

    /// Whether there is a file or a directory at `relative`, following links.
    pub fn exists(&self, relative: &str) -> bool {
        self.dir.exists(at(relative))
    }

    /// The names of what the directory at `relative` holds, in no order.
    pub fn names(&self, relative: impl AsRef<Path>) -> io::Result<Vec<OsString>> {
        let mut names = Vec::new();
        for entry in self.dir.read_dir(at_path(relative.as_ref()))? {
            names.push(entry?.file_name());
        }
        Ok(names)
    }

    /// Makes the directory at `relative` and those it is in. A link in the
    /// way that leaves is `PermissionDenied`, not a directory that exists.
    pub fn create_directories(&self, relative: &str) -> io::Result<()> {
        match self.dir.create_dir_all(at(relative)) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => match self.dir.metadata(at(relative)) {
                Err(left) if left.kind() == io::ErrorKind::PermissionDenied => Err(left),
                _ => Err(error),
            },
            made => made,
        }
    }

    /// Writes the file at `relative` through a temporary file beside it
    /// (`Beside`), so that a reader sees it whole or not at all: the file a
    /// link names, when it is a link, keeping the permissions of the one it
    /// replaces.
    pub fn write_atomically(&self, relative: &str, data: &[u8]) -> io::Result<()> {
        let (mut file, beside) = self.beside(relative)?;
        io::Write::write_all(&mut file, data)?;
        beside.place(file).map_err(|(error, _)| error)
    }

    /// Writes the regular file at `relative` atomically, without following
    /// a link at its final name; one found there before the write is refused.
    /// The directories before it are reached through this root, and so
    /// cannot lead outside it.
    pub fn write_atomically_nofollow(&self, relative: impl AsRef<Path>, data: &[u8]) -> io::Result<()> {
        let relative = relative.as_ref();
        let name = relative.file_name().ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        let parent = match relative.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => self.dir.open_dir(parent)?,
            _ => self.dir.try_clone()?,
        };
        let permissions = match parent.symlink_metadata(name) {
            Ok(found) if found.file_type().is_symlink() => {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "it is a link"));
            }
            Ok(found) if !found.is_file() => {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "it is not a regular file"));
            }
            Ok(found) => Some(found.permissions()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        write_beside(&parent, name, data, permissions)
    }

    /// A temporary file to write what the file at `relative` is to have, as
    /// `write_atomically` does, for who has its bytes a piece at a time.
    pub fn beside(&self, relative: &str) -> io::Result<(std::fs::File, Beside<Dir>)> {
        let real = settled(at(relative), |path| self.dir.canonicalize(path), |path| self.dir.read_link(path))?;
        let name = real.file_name().ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        let parent = match real.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => self.dir.open_dir(parent)?,
            _ => self.dir.try_clone()?,
        };
        let permissions = parent.metadata(name).ok().map(|found| found.permissions());
        Beside::new(parent, name, permissions)
    }

    /// The directory at `relative`, each step of it made when missing and
    /// reached from the root without following a link: a step that is one,
    /// even a link that stays inside, is `Unlinked::Link`, so that what is
    /// written there lands where its path says.
    pub fn unlinked(&self, relative: &str) -> Result<Dir, Unlinked> {
        let mut directory = self.dir.try_clone().map_err(Unlinked::Failed)?;
        let mut walked = String::new();
        for step in at(relative).components() {
            let name = match step {
                Component::CurDir => continue,
                Component::Normal(name) => name,
                _ => return Err(Unlinked::Failed(io::ErrorKind::InvalidInput.into())),
            };
            if !walked.is_empty() {
                walked.push('/');
            }
            walked.push_str(&name.to_string_lossy());
            if let Err(error) = directory.create_dir(name)
                && error.kind() != io::ErrorKind::AlreadyExists
            {
                return Err(Unlinked::Failed(error));
            }
            directory = match directory.open_dir_nofollow(name) {
                Ok(next) => next,
                Err(error) => {
                    let linked = directory.symlink_metadata(name).is_ok_and(|found| found.file_type().is_symlink());
                    return Err(if linked { Unlinked::Link(walked) } else { Unlinked::Failed(error) });
                }
            };
        }
        Ok(directory)
    }

    /// What is at `relative`, each link on the way and at its end followed
    /// while it stays inside.
    pub fn resolve(&self, relative: &str) -> io::Result<Metadata> {
        self.dir.metadata(at(relative))
    }

    /// Removes the file, the link or the empty directory at `relative`;
    /// with `recursive`, a directory and what it holds, without following
    /// the links below it.
    pub fn remove(&self, relative: &str, recursive: bool) -> io::Result<()> {
        let path = at(relative);
        match self.dir.symlink_metadata(path)?.is_dir() {
            true if recursive => self.dir.remove_dir_all(path),
            true => self.dir.remove_dir(path),
            false => self.dir.remove_file(path),
        }
    }
}

/// Why `Root::unlinked` did not reach a directory: the step of the path,
/// below the root, that is a link, or the system's error.
pub enum Unlinked {
    Link(String),
    Failed(io::Error),
}

/// A temporary file beside the one it is to be, `.{name}.tondo-{process}-{count}`,
/// which `place` gives the name. One dropped before that is removed.
pub struct Beside<D: Borrow<Dir>> {
    directory: D,
    name: OsString,
    /// None once it has the name.
    temporary: Option<OsString>,
}

impl<D: Borrow<Dir>> Beside<D> {
    /// The file for `name` in `directory`, given `permissions` before its
    /// first byte.
    pub fn new(directory: D, name: &OsStr, permissions: Option<Permissions>) -> io::Result<(std::fs::File, Self)> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        // Never open to more than the file replaced, not even while empty.
        if let Some(permissions) = &permissions {
            options.mode(permissions.mode() & 0o777);
        }
        loop {
            let temporary = temporary_name(name);
            match directory.borrow().open_with(&temporary, &options) {
                Ok(file) => {
                    let beside = Beside { directory, name: name.to_os_string(), temporary: Some(temporary) };
                    if let Some(permissions) = permissions {
                        file.set_permissions(permissions)?;
                    }
                    return Ok((file.into_std(), beside));
                }
                // One that a process of the same number left as it died, as
                // the first of a container always is: the next count.
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
    }

    /// Gives `file`, which `new` made and is now whole, its name, replacing
    /// what is there, a link too, rather than write through it. When the
    /// system refuses the name, the file is still there, until what it gives
    /// is dropped, for `again` to read.
    pub fn place(mut self, file: std::fs::File) -> Result<(), (io::Error, Self)> {
        // Closed before it takes the name: inotify tells a close under the
        // name the file has then, as one more change of it.
        drop(file);
        if let Some(temporary) = &self.temporary {
            let directory = self.directory.borrow();
            if let Err(error) = directory.rename(temporary, directory, &self.name) {
                return Err((error, self));
            }
        }
        self.temporary = None;
        Ok(())
    }

    /// The file, open to read what was written in it, whatever its
    /// permissions, which it no longer needs.
    pub fn again(&self) -> io::Result<std::fs::File> {
        let temporary = self.temporary.as_ref().ok_or(io::ErrorKind::NotFound)?;
        let directory = self.directory.borrow();
        directory.set_permissions(temporary, Permissions::from_mode(0o600))?;
        directory.open(temporary).map(cap_std::fs::File::into_std)
    }
}

impl<D: Borrow<Dir>> Drop for Beside<D> {
    fn drop(&mut self) {
        if let Some(temporary) = self.temporary.take() {
            let _ = self.directory.borrow().remove_file(temporary);
        }
    }
}

/// Writes `name` in `directory` through a temporary file beside it
/// (`Beside`), given `permissions` before its first byte.
pub fn write_beside(directory: &Dir, name: &OsStr, data: &[u8], permissions: Option<Permissions>) -> io::Result<()> {
    let (mut file, beside) = Beside::new(directory, name, permissions)?;
    io::Write::write_all(&mut file, data)?;
    beside.place(file).map_err(|(error, _)| error)
}

/// The path of the file that a write to `path` lands in: that of the file
/// there, with its links followed, and where there is none, `path`, or what
/// a link there to nothing names, which the file may be made as, unless it
/// names a directory by how it ends (`names_file`).
/// `canonicalize` and `read_link` are those of what `path` is below.
pub fn settled(
    path: &Path,
    canonicalize: impl Fn(&Path) -> io::Result<PathBuf>,
    read_link: impl Fn(&Path) -> io::Result<PathBuf>,
) -> io::Result<PathBuf> {
    let (mut path, mut named) = (path.to_path_buf(), Ok(()));
    // As many links as the system follows on one path.
    for _ in 0..40 {
        match canonicalize(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            found => return found,
        }
        match read_link(&path) {
            // From the directory that the link is in.
            Ok(target) => {
                named = names_file(&target);
                path = path.parent().unwrap_or(Path::new("")).join(target);
            }
            Err(error) if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::InvalidInput) => {
                return named.map(|()| path);
            }
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::from_raw_os_error(libc::ELOOP))
}

/// Refuses a path that names a directory by how it ends, `a/`, `a/.` or
/// `a/..`, as the system does when it makes a file: `Path` reads the first
/// two as `a`.
pub fn names_file(path: &Path) -> io::Result<()> {
    match path.as_os_str().as_bytes().rsplit(|&byte| byte == b'/').next() {
        Some(b"" | b"." | b"..") if !path.as_os_str().is_empty() => Err(io::ErrorKind::IsADirectory.into()),
        _ => Ok(()),
    }
}

/// Whether a failure of a `Root` is a path that would leave it, which the
/// system's own refusals, as a file the process may not open, are not:
/// those carry the system's error number, and this one none.
pub fn left(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::PermissionDenied && error.raw_os_error().is_none()
}

/// The name of the file a write of `name` goes through before its rename,
/// `.{name}.tondo-{process}-{count}`, never given twice in a process: as
/// much of `name`, up to a whole character, as leaves it no longer than the
/// 255 bytes a system takes.
pub fn temporary_name(name: &OsStr) -> OsString {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let after = format!(".tondo-{}-{}", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed));
    let (name, room) = (name.as_bytes(), 254 - after.len());
    let end = match name.len() > room {
        // A character's bytes after its first start with 0b10.
        true => (0..=room).rev().find(|&end| name[end] & 0xc0 != 0x80).unwrap_or(0),
        false => name.len(),
    };
    let mut temporary = OsString::from(".");
    temporary.push(OsStr::from_bytes(&name[..end]));
    temporary.push(after);
    temporary
}

/// Whether a file is one a write goes through, as `temporary_name` names
/// them, which watches do not report.
pub fn temporary(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else { return false };
    let Some((_, rest)) = name.strip_prefix('.').and_then(|name| name.rsplit_once(".tondo-")) else { return false };
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    rest.split_once('-').is_some_and(|(process, count)| digits(process) && digits(count))
}

/// The path of `relative`, `.` for the root itself.
fn at(relative: &str) -> &Path {
    Path::new(if relative.is_empty() { "." } else { relative })
}

fn at_path(relative: &Path) -> &Path {
    if relative.as_os_str().is_empty() { Path::new(".") } else { relative }
}

#[cfg(test)]
#[path = "../../tondo/tests/common/confinement.rs"]
pub(crate) mod confinement;

#[cfg(test)]
mod tests {
    use super::Root;
    use super::confinement::{self, Layout, Outside, Read, Write};
    use cap_std::fs::OpenOptions;
    use std::io::{ErrorKind, Read as _};

    /// The temporary file of a name is no longer than the 255 bytes a system
    /// takes, however long the name, which it cuts between two characters;
    /// the watches still know it for one.
    #[test]
    fn a_temporary_name_fits_and_is_known() {
        for name in ["short.txt".to_string(), "n".repeat(255), "名".repeat(85), format!("a{}", "名".repeat(84))] {
            let temporary = super::temporary_name(name.as_ref());
            let text = temporary.to_str().unwrap_or_else(|| panic!("{temporary:?} cuts a character"));
            assert!(text.len() <= 255, "{} bytes: {text}", text.len());
            assert!(super::temporary(temporary.as_ref()), "{text}");
            let kept = text[1..].rsplit_once(".tondo-").unwrap().0;
            assert!(name.starts_with(kept) && kept.len() >= name.len().min(220), "{text}");
        }
    }

    /// The table's places, in a directory of the test's own.
    fn laid_out(test: &str) -> Layout {
        let base = std::env::temp_dir().join(format!("tondo-confined-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        confinement::lay_out(&base)
    }

    fn text(file: std::io::Result<std::fs::File>) -> std::io::Result<String> {
        let mut text = String::new();
        file?.read_to_string(&mut text)?;
        Ok(text)
    }

    /// What an operation gave, as the table writes it.
    fn outcome(result: std::io::Result<String>) -> Read {
        match result {
            Ok(text) => Read::Gives(text.into()),
            Err(error) if error.kind() == ErrorKind::PermissionDenied => Read::Refused,
            Err(error) if error.kind() == ErrorKind::NotFound => Read::Missing,
            Err(error) => Read::Gives(format!("the error {error}").into()),
        }
    }

    /// Every row that gave what the table does not say, so that a run shows
    /// them all.
    #[derive(Default)]
    struct Disagreements(Vec<String>);

    impl Disagreements {
        fn check(&mut self, what: &str, path: &str, got: Read, expected: Read, why: &str) {
            if got != expected {
                self.0.push(format!("{what} `{path}` gave {got:?}, not {expected:?}: {why}"));
            }
        }

        fn none(self) {
            assert!(self.0.is_empty(), "{}", self.0.join("\n"));
        }
    }

    #[test]
    fn reads_stay_inside_the_root() {
        let layout = laid_out("reads");
        let before = Outside::take(&layout);
        let root = Root::open(&layout.root).unwrap();
        let mut seen = Disagreements::default();
        for case in confinement::READS {
            let (path, why) = (case.path, case.why);
            seen.check("opening", path, outcome(text(root.open_regular(path))), case.read.clone(), why);
            let read = root.read(path).map(|bytes| String::from_utf8(bytes).unwrap());
            seen.check("reading", path, outcome(read), case.read.clone(), why);
            let exists = Read::Gives(root.exists(path).to_string().into());
            let expected = Read::Gives(matches!(case.read, Read::Gives(_)).to_string().into());
            seen.check("whether there is", path, exists, expected, why);
            let entry = root.entry(path).map(|found| kind(&found).to_string());
            seen.check("the entry", path, outcome(entry), case.entry(), why);
        }
        let absolute = layout.outside.join(confinement::SECRET_NAME);
        let asked = outcome(text(root.open_regular(absolute.to_str().unwrap())));
        seen.check("opening", "an absolute path", asked, Read::Refused, "it is not below the root");
        seen.none();
        assert_eq!(Outside::take(&layout), before);
    }

    #[test]
    fn listings_stay_inside_the_root() {
        let layout = laid_out("listings");
        let before = Outside::take(&layout);
        let root = Root::open(&layout.root).unwrap();
        let sorted = |names: Vec<std::ffi::OsString>| {
            let mut names: Vec<String> = names.into_iter().map(|name| name.into_string().unwrap()).collect();
            names.sort();
            names.join(" ")
        };
        let mut seen = Disagreements::default();
        for case in confinement::LISTINGS {
            let listed = root.names(case.path).map(sorted);
            seen.check("listing", case.path, outcome(listed), case.lists(), case.why);
        }
        seen.none();
        assert_eq!(Outside::take(&layout), before);
    }

    #[test]
    fn writes_stay_inside_the_root() {
        let layout = laid_out("writes");
        let before = Outside::take(&layout);
        let root = Root::open(&layout.root).unwrap();
        let mut seen = Disagreements::default();
        for case in confinement::WRITES {
            let parent = std::path::Path::new(case.path).parent().and_then(|parent| parent.to_str()).unwrap_or("");
            let made = root.create_directories(parent).and_then(|()| root.write_atomically(case.path, b"written\n"));
            seen.check("writing", case.path, landed(&layout, case, made), expected(case, "written\n"), case.why);
            let opened = root.create_directories(parent).and_then(|()| {
                let mut file = root.open_file(case.path, OpenOptions::new().write(true).create(true).truncate(true))?;
                std::io::Write::write_all(&mut file, b"opened\n")
            });
            seen.check(
                "opening to write",
                case.path,
                landed(&layout, case, opened),
                expected(case, "opened\n"),
                case.why,
            );
        }
        seen.none();
        assert_eq!(Outside::take(&layout), before);
        assert!(confinement::no_temporary_files(&layout.root), "a write left its temporary file");
    }

    #[test]
    fn nofollow_control_files_refuse_links_and_write_regular_files() {
        let layout = laid_out("nofollow-control-files");
        let target = layout.outside.join("control.txt");
        let name = layout.root.join("control.txt");
        std::fs::write(&target, "outside\n").unwrap();
        std::os::unix::fs::symlink(&target, &name).unwrap();
        let before = Outside::take(&layout);
        let root = Root::open(&layout.root).unwrap();
        assert!(root.open_regular_nofollow("control.txt").is_err());
        assert!(root.write_atomically_nofollow("control.txt", b"changed\n").is_err());
        assert_eq!(Outside::take(&layout), before);

        std::fs::remove_file(&name).unwrap();
        root.write_atomically_nofollow("control.txt", b"inside\n").unwrap();
        assert_eq!(std::fs::read_to_string(name).unwrap(), "inside\n");
        assert!(confinement::no_temporary_files(&layout.root), "a write left its temporary file");
    }

    #[test]
    fn a_temporary_file_that_a_process_left_stops_no_write() {
        let layout = laid_out("left");
        let root = Root::open(&layout.root).unwrap();
        // The names that this process's next writes would use, as another
        // of its number left them.
        let next = super::temporary_name("new.txt".as_ref()).into_string().unwrap();
        let (stem, count) = next.rsplit_once('-').unwrap();
        let count: usize = count.parse().unwrap();
        let left: Vec<_> = (count + 1..count + 50).map(|n| layout.root.join(format!("{stem}-{n}"))).collect();
        for path in &left {
            std::fs::write(path, "left").unwrap();
        }
        root.write_atomically("new.txt", b"written\n").unwrap();
        assert_eq!(std::fs::read_to_string(layout.root.join("new.txt")).unwrap(), "written\n");
        for path in &left {
            assert_eq!(std::fs::read_to_string(path).unwrap(), "left");
        }
    }

    /// What a write gave: the text of the place the table says it lands in,
    /// or its error.
    fn landed(layout: &Layout, case: &confinement::WriteCase, result: std::io::Result<()>) -> Read {
        let place = match case.write {
            Write::Lands(place) => place,
            Write::Refused => case.path,
        };
        outcome(result.map(|()| std::fs::read_to_string(layout.root.join(place)).unwrap_or_default()))
    }

    fn expected(case: &confinement::WriteCase, text: &'static str) -> Read {
        match case.write {
            Write::Lands(_) => Read::Gives(text.into()),
            Write::Refused => Read::Refused,
        }
    }

    #[test]
    fn removals_stay_inside_the_root() {
        let layout = laid_out("removals");
        let before = Outside::take(&layout);
        let root = Root::open(&layout.root).unwrap();
        let mut seen = Disagreements::default();
        for case in confinement::REMOVALS {
            let removed = outcome(root.remove(case.path, case.recursive).map(|()| String::new()));
            let expected = if case.gone { Read::Gives("".into()) } else { Read::Refused };
            seen.check("removing", case.path, removed, expected, case.why);
            let there = std::fs::symlink_metadata(layout.root.join(case.path)).is_ok();
            if case.gone && there {
                seen.check("finding after removing", case.path, Read::Gives("".into()), Read::Missing, case.why);
            }
        }
        seen.none();
        assert_eq!(Outside::take(&layout), before);
    }

    #[test]
    fn directories_made_stay_inside_the_root() {
        let layout = laid_out("directories");
        let before = Outside::take(&layout);
        let root = Root::open(&layout.root).unwrap();
        let mut seen = Disagreements::default();
        for case in confinement::DIRECTORIES {
            let made = outcome(root.create_directories(case.path).map(|()| String::new()));
            let expected = match case.write {
                confinement::Write::Lands(place) => match layout.root.join(place).is_dir() {
                    true => Read::Gives("".into()),
                    false => Read::Missing,
                },
                confinement::Write::Refused => Read::Refused,
            };
            seen.check("making", case.path, made, expected, case.why);
        }
        seen.none();
        assert_eq!(Outside::take(&layout), before);
    }

    /// The root of the last of `subs`, each below the one before it.
    fn reached(root: &Root, subs: &[&str]) -> std::io::Result<Root> {
        let (last, above) = subs.split_last().expect("a tree has a directory");
        match above {
            [] => root.sub(last),
            above => reached(root, above)?.sub(last),
        }
    }

    #[test]
    fn roots_below_the_root_stay_inside_both() {
        let layout = laid_out("subs");
        let before = Outside::take(&layout);
        let root = Root::open(&layout.root).unwrap();
        let mut seen = Disagreements::default();
        for case in confinement::SUBS {
            let what = case.subs.join(" then ");
            for (path, _) in confinement::SUB_READS {
                let read = reached(&root, case.subs).and_then(|sub| sub.open_regular(path));
                seen.check(&format!("opening `{path}` from"), &what, outcome(text(read)), case.read(path), case.why);
            }
        }
        seen.none();
        assert_eq!(Outside::take(&layout), before);
    }

    #[test]
    fn a_parent_replaced_after_its_resolution_leads_nowhere_outside() {
        let layout = laid_out("replaced");
        let before = Outside::take(&layout);
        let root = Root::open(&layout.root).unwrap();
        confinement::replace_parent(&layout);
        let mut seen = Disagreements::default();
        let why = "the path resolved again meets the link that leaves";
        seen.check("opening", "dir/nested.txt", outcome(text(root.open_regular("dir/nested.txt"))), Read::Refused, why);
        seen.check("listing", "dir", outcome(root.names("dir").map(|_| String::new())), Read::Refused, why);
        let made = outcome(root.create_directories("dir").map(|()| String::new()));
        seen.check("making", "dir", made, Read::Refused, why);
        let written = outcome(root.write_atomically("dir/new.txt", b"x").map(|()| String::new()));
        seen.check("writing", "dir/new.txt", written, Read::Refused, why);
        seen.none();
        assert_eq!(Outside::take(&layout), before);
    }

    fn kind(found: &cap_std::fs::Metadata) -> &'static str {
        if found.is_symlink() {
            confinement::LINK
        } else if found.is_dir() {
            confinement::DIRECTORY
        } else {
            confinement::FILE
        }
    }
}
