//! Paths that stay inside a directory: how a path that comes from outside
//! the program, as a name an archive or a dump gives, is opened below a
//! directory the program chose. The directory is held open and the system resolves each
//! path from that handle, so that neither a link nor a parent replaced
//! between two operations takes one out of it. A check of a path's spelling
//! followed by an open of its name cannot promise that: what the check saw
//! is not what the open finds.
//!
//! A relative link whose resolution stays inside is followed. An absolute
//! link, even one that names a place inside, and one whose resolution leaves
//! the directory, even for a step, fail as `PermissionDenied`, as a `..`
//! that leaves it does. `crates/tondo/tests/common/confinement.rs` is the
//! table of places every user of this file is held to.

use cap_std::fs::{Dir, OpenOptions, OpenOptionsExt};
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::Path;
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

    /// The directory at `relative`, as a root of its own: what is below it
    /// stays below it, and it stays the directory it was when a parent is
    /// replaced after.
    pub fn narrow(&self, relative: &str) -> io::Result<Root> {
        self.dir.open_dir(at(relative)).map(|dir| Root { dir })
    }

    /// The regular file at `relative`, open to read.
    pub fn open_regular(&self, relative: &str) -> io::Result<std::fs::File> {
        self.open_file(relative, OpenOptions::new().read(true))
    }

    /// The regular file at `relative`, opened as `options` say: a directory
    /// is `IsADirectory`, and another kind of entry, as a pipe or a device,
    /// `InvalidInput`, found without waiting for a writer or a reader.
    pub fn open_file(&self, relative: &str, options: &OpenOptions) -> io::Result<std::fs::File> {
        let mut options = options.clone();
        // A pipe would wait for the other end, and a terminal could become
        // the process's own; on a regular file, `O_NONBLOCK` does nothing.
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY);
        let file = self.dir.open_with(at(relative), &options)?.into_std();
        let kind = file.metadata()?.file_type();
        if kind.is_dir() {
            return Err(io::ErrorKind::IsADirectory.into());
        }
        if !kind.is_file() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "it is not a regular file"));
        }
        Ok(file)
    }

    /// The names of what the directory at `relative` holds, in no order.
    pub fn names(&self, relative: &str) -> io::Result<Vec<OsString>> {
        let mut names = Vec::new();
        for entry in self.dir.read_dir(at(relative))? {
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

    /// Writes the file at `relative` through a temporary file beside it,
    /// `.{name}.tondo-{process}-{count}`, and a rename, so that a reader sees
    /// it whole or not at all: the file a link names, when it is a link,
    /// keeping the permissions of the one it replaces.
    pub fn write_atomically(&self, relative: &str, data: &[u8]) -> io::Result<()> {
        let real = match self.dir.canonicalize(at(relative)) {
            Ok(real) => real,
            Err(error) if error.kind() == io::ErrorKind::NotFound => at(relative).to_path_buf(),
            Err(error) => return Err(error),
        };
        let name = real.file_name().ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        let parent = match real.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => self.dir.open_dir(parent)?,
            _ => self.dir.try_clone()?,
        };
        let permissions = parent.metadata(name).ok().map(|found| found.permissions());
        let temporary = temporary_name(name);
        let written = (|| {
            let mut file = parent.open_with(&temporary, OpenOptions::new().write(true).create_new(true))?;
            if let Some(permissions) = permissions {
                file.set_permissions(permissions)?;
            }
            io::Write::write_all(&mut file, data)?;
            io::Write::flush(&mut file)?;
            parent.rename(&temporary, &parent, name)
        })();
        if written.is_err() {
            let _ = parent.remove_file(&temporary);
        }
        written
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

/// The name of the file a write of `name` goes through before its rename,
/// `.{name}.tondo-{process}-{count}`, never given twice in a process.
pub fn temporary_name(name: &OsStr) -> OsString {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let mut temporary = OsString::from(".");
    temporary.push(name);
    temporary.push(format!(".tondo-{}-{}", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed)));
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

#[cfg(test)]
#[path = "../../tondo/tests/common/confinement.rs"]
mod confinement;

#[cfg(test)]
mod tests {
    use super::Root;
    use super::confinement::{self, Layout, Outside, Read, Write};
    use cap_std::fs::OpenOptions;
    use std::io::{ErrorKind, Read as _};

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
            let narrowed = root.narrow(case.path).and_then(|inner| inner.names("")).map(sorted);
            seen.check("narrowing to", case.path, outcome(narrowed), case.lists(), case.why);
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
        let removed = |path: &str, recursive: bool| outcome(root.remove(path, recursive).map(|()| String::new()));
        let mut seen = Disagreements::default();
        let through = "a removal below a link that leaves";
        seen.check(
            "removing",
            "escape-dir/secret.txt",
            removed("escape-dir/secret.txt", false),
            Read::Refused,
            through,
        );
        let below = "a removal below a link that leaves, from below";
        seen.check(
            "removing",
            "dir/deep-escape-dir/nested.txt",
            removed("dir/deep-escape-dir/nested.txt", false),
            Read::Refused,
            below,
        );
        for link in ["absolute-dir", "escape-dir", "escape-file"] {
            let why = "a link is removed itself, not what it names";
            seen.check("removing", link, removed(link, true), Read::Gives("".into()), why);
        }
        let why = "a directory is removed with its links, not what they name";
        seen.check("removing", "dir", removed("dir", true), Read::Gives("".into()), why);
        seen.none();
        for gone in ["absolute-dir", "escape-dir", "escape-file", "dir"] {
            assert!(std::fs::symlink_metadata(layout.root.join(gone)).is_err(), "`{gone}` was not removed");
        }
        assert_eq!(Outside::take(&layout), before);
    }

    #[test]
    fn a_parent_replaced_after_its_resolution_leads_nowhere_outside() {
        let layout = laid_out("replaced");
        let before = Outside::take(&layout);
        let root = Root::open(&layout.root).unwrap();
        let resolved = root.narrow("dir").unwrap();
        confinement::replace_parent(&layout);
        let mut seen = Disagreements::default();
        let held = outcome(text(resolved.open_regular("nested.txt")));
        let why = "a narrowed root keeps the directory it resolved";
        seen.check(
            "opening, below what was resolved,",
            "nested.txt",
            held,
            Read::Gives(confinement::NESTED.into()),
            why,
        );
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
}
