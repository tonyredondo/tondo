//! `Archive.extract` (standard library 14.36): an archive's entries written
//! below one directory held open (`confined.rs`).
//!
//! Every entry is checked before any is written: a path that would
//! leave the directory, or that goes through a link of the archive,
//! whatever the case of its letters, stops the extraction, as a link to
//! an absolute target and a hard link to no file before it do. The last
//! entry of a path is the one written, and the zip's entry of the
//! directory itself, `./`, adds nothing. Modes keep their permissions,
//! without the setuid, setgid and sticky bits. Directories and files
//! are reached without following a link, even one that was there before
//! and stays inside, and a file replaces a link at its name rather than
//! write through it. The entries of one file, a tar's hard links, are
//! written once: the first of them is, and the others are made names of
//! it at once, however many there are and whatever became of the entry
//! they name. Links come last, each published once its target resolves
//! inside, pass after pass, as one may name another; one that would
//! leave, or that no pass resolves, stops it. Then every link published
//! is resolved again, as a later one may have replaced a link it went
//! through, and one that no longer stays inside is taken out, whatever
//! stopped the extraction. Last, each directory gets its mode, the
//! deepest first, after what it holds.

use super::{Done, done, failure, text};
use crate::confined::{self, Root, Unlinked};
use crate::native::{self, NativeObject};
use crate::{ArrayHeader, Str};
use cap_std::fs::{Dir, Permissions, PermissionsExt};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::Path;

/// What an entry of the archive is, as `Archive.extract` numbers it: a hard
/// link is a file, and `HardLink` one to no file before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    File,
    Directory,
    Link,
    HardLink,
}

/// An entry of the archive: its name as the archive spells it, what it is,
/// a link's target, its permissions, 0 when it has none, and the entry whose
/// file it is, itself but for a hard link's.
#[derive(Clone, Debug)]
pub(super) struct Entry {
    pub name: String,
    pub kind: Kind,
    pub target: String,
    pub mode: u32,
    pub file: usize,
}

/// Why an extraction stopped: what the archive holds, as the message says,
/// or the system's error at a path below the directory, `""` for itself.
#[derive(Debug)]
pub(super) enum Stop {
    Refused(String),
    Failed(String, std::io::Error),
}

/// An extraction under way: the directory, the entries and the path of
/// each below it, and what the plan writes of them, in the archive's order.
pub(super) struct Extraction {
    root: Root,
    entries: Vec<Entry>,
    paths: Vec<String>,
    files: Vec<usize>,
    /// The other names of a file of `files`.
    shared: HashMap<usize, Vec<usize>>,
    links: Vec<usize>,
    directories: Vec<usize>,
}

impl Extraction {
    /// The plan of `entries` below `into`, which is made, checked before
    /// anything is written, with the directories made: what `file` and
    /// `finish` go on with.
    pub(super) fn start(into: &str, mut entries: Vec<Entry>) -> Result<Extraction, Stop> {
        let mut paths = Vec::with_capacity(entries.len());
        for entry in &mut entries {
            // Without the setuid, setgid and sticky bits.
            entry.mode &= 0o777;
            match below(&entry.name) {
                Some(path) => paths.push(path),
                None => {
                    return Err(refused(format!(
                        "the entry `{}` would be written outside where the archive is extracted",
                        entry.name
                    )));
                }
            }
        }
        if let Some(entry) = entries.iter().find(|entry| entry.kind == Kind::HardLink) {
            return Err(refused(format!(
                "the entry `{}` is a hard link to `{}`, which is not a file before it in the archive",
                entry.name, entry.target
            )));
        }
        // A later entry of a path replaces an earlier one, as in a tar.
        let last: HashMap<&str, usize> = paths.iter().enumerate().map(|(index, path)| (path.as_str(), index)).collect();
        let written: Vec<usize> = (0..entries.len()).filter(|&index| last[paths[index].as_str()] == index).collect();
        // The links, by their paths without case, as a system that ignores
        // it, as macOS's, finds them.
        let linked: HashMap<String, &str> = written
            .iter()
            .filter(|&&index| entries[index].kind == Kind::Link)
            .map(|&index| (paths[index].to_lowercase(), paths[index].as_str()))
            .collect();
        let (mut files, mut links, mut directories) = (Vec::new(), Vec::new(), Vec::new());
        // The entry that writes each file, and those that name it after.
        let (mut writes, mut shared) = (HashMap::new(), HashMap::<usize, Vec<usize>>::new());
        for index in written {
            let (entry, path) = (&entries[index], paths[index].as_str());
            if path == "." {
                // The zip's entry of the directory itself.
                if entry.kind == Kind::Directory {
                    continue;
                }
                return Err(refused(format!(
                    "the entry `{}` would replace the directory the archive is extracted to",
                    entry.name
                )));
            }
            let steps = path.match_indices('/').map(|(at, _)| path[..at].to_lowercase());
            if let Some(link) = steps.filter_map(|step| linked.get(&step)).next() {
                return Err(through(entry, link));
            }
            match entry.kind {
                Kind::File => match *writes.entry(entry.file).or_insert(index) {
                    first if first == index => files.push(index),
                    first => shared.entry(first).or_default().push(index),
                },
                Kind::Directory => directories.push(index),
                Kind::Link if entry.target.is_empty() => {
                    return Err(refused(format!("the link `{}` has no target", entry.name)));
                }
                Kind::Link => {
                    if entry.target.starts_with('/') || below(&pointed(path, &entry.target)).is_none() {
                        return Err(outside(entry));
                    }
                    links.push(index);
                }
                Kind::HardLink => unreachable!("a hard link stops the extraction above"),
            }
        }
        // `into` is the program's: made, and opened as it names it.
        let root = std::fs::create_dir_all(into)
            .and_then(|_| Root::open(into))
            .map_err(|error| Stop::Failed(String::new(), error))?;
        let extraction = Extraction { root, entries, paths, files, shared, links, directories };
        for &index in &extraction.directories {
            extraction.reach(index, &extraction.paths[index])?;
        }
        Ok(extraction)
    }

    /// The indices of the files to write, in the archive's order.
    pub(super) fn files(&self) -> &[usize] {
        &self.files
    }

    /// Writes the file of entry `index`, one of `files`, with `data`, and
    /// gives it its other names.
    pub(super) fn file(&self, index: usize, data: &[u8]) -> Result<(), Stop> {
        if self.files.binary_search(&index).is_err() {
            return Err(refused(format!("the entry {index} is not a file the extraction writes")));
        }
        let (directory, name) = self.parent(index)?;
        let permissions = match self.entries[index].mode {
            // Without permissions of its own, those of a file it replaces.
            0 => directory.symlink_metadata(name).ok().filter(|found| found.is_file()).map(|found| found.permissions()),
            mode => Some(Permissions::from_mode(mode)),
        };
        confined::write_beside(&directory, name, data, permissions).map_err(|error| self.failed(index, error))?;
        for &other in self.shared.get(&index).into_iter().flatten() {
            let (beside, link) = self.parent(other)?;
            publish(&beside, link, |temporary| directory.hard_link(name, &beside, temporary))
                .map_err(|error| self.failed(other, error))?;
        }
        Ok(())
    }

    /// Publishes the links, takes out those that no longer stay inside and
    /// gives the directories their modes, the deepest first.
    pub(super) fn finish(&self) -> Result<(), Stop> {
        let mut published = Vec::new();
        let linked = self.link(&mut published);
        // A link published leads elsewhere when a later one replaced a link
        // it goes through, as `a -> d/..` before `d -> .`: one that no
        // longer resolves inside is taken out, whatever stopped it.
        let mut taken = None;
        for &index in &published {
            if self.root.resolve(&self.paths[index]).is_err() {
                let (directory, name) = self.parent(index)?;
                directory.remove_file(name).map_err(|error| self.failed(index, error))?;
                taken.get_or_insert(index);
            }
        }
        linked?;
        if let Some(index) = taken {
            return Err(refused(format!(
                "the link `{}` would lead outside after the links that follow it, and was taken out",
                self.entries[index].name
            )));
        }
        let mut directories = self.directories.clone();
        directories.sort_by_key(|&index| std::cmp::Reverse(self.paths[index].matches('/').count()));
        for index in directories {
            let mode = self.entries[index].mode;
            if mode != 0 {
                // The directory the walk reached, itself: its handle may
                // be one that only names it, which `fchmod` refuses.
                let directory = self.reach(index, &self.paths[index])?;
                directory
                    .set_permissions(".", Permissions::from_mode(mode))
                    .map_err(|error| self.failed(index, error))?;
            }
        }
        Ok(())
    }

    /// Publishes each link whose target resolves inside, pass after pass,
    /// until all are or a pass publishes none; `published` says which were.
    /// A link that waits on others goes through each of them once it
    /// resolves, so the passes are as many as the longest chain, which the
    /// system's bound on the links of one resolution caps: past it, the
    /// resolution fails as a loop.
    fn link(&self, published: &mut Vec<usize>) -> Result<(), Stop> {
        let mut waiting = self.links.clone();
        while !waiting.is_empty() {
            let mut still = Vec::new();
            for &index in &waiting {
                let entry = &self.entries[index];
                let (directory, name) = self.parent(index)?;
                // Where the link would lead, from its directory, through the
                // links that stay inside.
                match self.root.resolve(&pointed(&self.paths[index], &entry.target)) {
                    Ok(_) => {}
                    Err(error)
                        if matches!(error.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) =>
                    {
                        still.push(index);
                        continue;
                    }
                    Err(error) if confined::left(&error) => return Err(outside(entry)),
                    Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
                        return Err(refused(format!(
                            "the link `{}` points to `{}`, a loop of links",
                            entry.name, entry.target
                        )));
                    }
                    Err(error) => return Err(self.failed(index, error)),
                }
                if directory.symlink_metadata(name).is_ok_and(|found| found.is_dir()) {
                    return Err(refused(format!("the link `{}` would replace the directory there", entry.name)));
                }
                publish(&directory, name, |temporary| directory.symlink(&entry.target, temporary))
                    .map_err(|error| self.failed(index, error))?;
                published.push(index);
            }
            if still.len() == waiting.len() {
                let entry = &self.entries[still[0]];
                return Err(refused(format!(
                    "the link `{}` points to `{}`, which is not there, or is a loop of links",
                    entry.name, entry.target
                )));
            }
            waiting = still;
        }
        Ok(())
    }

    /// The directory that entry `index` goes in, and its name there.
    fn parent(&self, index: usize) -> Result<(Dir, &OsStr), Stop> {
        let path = Path::new(&self.paths[index]);
        let name = path.file_name().unwrap_or(path.as_os_str());
        let parent = path.parent().and_then(Path::to_str).unwrap_or("");
        Ok((self.reach(index, parent)?, name))
    }

    /// The directory at `path`, made when missing, for entry `index`: a step
    /// that is a link stops the extraction.
    fn reach(&self, index: usize, path: &str) -> Result<Dir, Stop> {
        match self.root.unlinked(path) {
            Ok(directory) => Ok(directory),
            Err(Unlinked::Link(link)) => Err(through(&self.entries[index], &link)),
            Err(Unlinked::Failed(error)) => Err(Stop::Failed(path.to_string(), error)),
        }
    }

    fn failed(&self, index: usize, error: std::io::Error) -> Stop {
        Stop::Failed(self.paths[index].clone(), error)
    }
}

/// The path of an entry below the directory, cleaned, or `None` when it
/// would leave it.
fn below(name: &str) -> Option<String> {
    let path = super::clean(name);
    let leaves = name.starts_with('/') || path == ".." || path.starts_with("../");
    (!leaves).then_some(path)
}

/// The path below the directory of what a link at `path` to `target`
/// names, as the system reads it: `target` from the link's directory.
fn pointed(path: &str, target: &str) -> String {
    match path.rsplit_once('/') {
        Some((directory, _)) => format!("{directory}/{target}"),
        None => target.to_string(),
    }
}

/// Makes the link `name` in `directory`, as `make` does under a temporary
/// name, which is renamed over it: a file or a link there gives way, a
/// directory does not.
fn publish(directory: &Dir, name: &OsStr, make: impl Fn(&OsStr) -> std::io::Result<()>) -> std::io::Result<()> {
    let mut temporary = confined::temporary_name(name);
    while let Err(error) = make(&temporary) {
        // One that a process of the same number left as it died.
        if error.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(error);
        }
        temporary = confined::temporary_name(name);
    }
    let renamed = directory.rename(&temporary, directory, name);
    // It is still there when the rename failed, and when `name` was already
    // that file, as on a disk that ignores case: such a rename does nothing.
    let _ = directory.remove_file(&temporary);
    renamed
}

fn refused(message: String) -> Stop {
    Stop::Refused(message)
}

fn through(entry: &Entry, link: &str) -> Stop {
    refused(format!("the entry `{}` would be written through the link `{link}`", entry.name))
}

fn outside(entry: &Entry) -> Stop {
    refused(format!("the link `{}` points outside the archive, to `{}`", entry.name, entry.target))
}

/// What a step gives the program: nothing, or why it stopped, as its
/// message or as the path and the code of its `FsError`.
fn outcome(result: Result<Done, Stop>) -> Result<Done, i64> {
    Ok(match result {
        Ok(done) => done,
        Err(Stop::Refused(message)) => Done { texts: vec![message], ..Done::default() },
        Err(Stop::Failed(path, error)) => Done { failure: failure(&error), texts: vec![path], ..Done::default() },
    })
}

/// `Archive.extract`'s plan of the entries below `into`, and its
/// directories: the extraction, with the indices of the files to write.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_files_extract_start(
    into: *const Str,
    names: *mut ArrayHeader,
    kinds: *mut ArrayHeader,
    targets: *mut ArrayHeader,
    modes: *mut ArrayHeader,
    files: *mut ArrayHeader,
) -> *mut NativeObject {
    let into = text(&into).to_string();
    let (names, targets) = (crate::http::strings(names), crate::http::strings(targets));
    let (kinds, modes) = unsafe { (crate::array_items::<i64>(kinds), crate::array_items::<i64>(modes)) };
    let files = unsafe { crate::array_items::<i64>(files) };
    let entries: Vec<Entry> = names
        .into_iter()
        .zip(targets)
        .zip(kinds.iter().zip(modes).zip(files))
        .map(|((name, target), ((&kind, &mode), &file))| Entry {
            name,
            kind: match kind {
                1 => Kind::Directory,
                2 => Kind::Link,
                3 => Kind::HardLink,
                _ => Kind::File,
            },
            target,
            mode: (mode & 0o7777) as u32,
            file: file as usize,
        })
        .collect();
    done(move || {
        outcome(Extraction::start(&into, entries).map(|extraction| Done {
            numbers: extraction.files().iter().map(|&index| index as i64).collect(),
            extraction: Some(Box::new(extraction)),
            ..Done::default()
        }))
    })
}

/// Runs `job` on the extraction that `started` began, on a host thread.
fn extracting(
    started: *mut NativeObject,
    job: impl FnOnce(&Extraction) -> Result<(), Stop> + Send,
) -> *mut NativeObject {
    match native::get::<Done>(started).and_then(|started| started.extraction.as_deref()) {
        Some(extraction) => done(move || outcome(job(extraction).map(|()| Done::default()))),
        None => native::new(Done {
            failure: failure(&std::io::ErrorKind::InvalidInput.into()),
            texts: vec![String::new()],
            ..Done::default()
        }),
    }
}

/// Writes the file of entry `index` with `data`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_files_extract_file(
    started: *mut NativeObject,
    index: i64,
    data: *mut ArrayHeader,
) -> *mut NativeObject {
    let data = unsafe { crate::array_items::<u8>(data) };
    extracting(started, move |extraction| extraction.file(index as usize, data))
}

/// Publishes the links and gives the directories their modes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_files_extract_finish(started: *mut NativeObject) -> *mut NativeObject {
    extracting(started, |extraction| extraction.finish())
}

#[cfg(test)]
mod tests {
    use super::{Entry, Extraction, Kind, Stop};
    use crate::confined::confinement::{self, ExtractCase, Item, Outside};
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    /// The entries that `std.archive` gives of `case`.
    fn entries(case: &ExtractCase) -> Vec<Entry> {
        let mut entries: Vec<Entry> = Vec::new();
        for (file, item) in case.entries.iter().enumerate() {
            let entry = |name: &str, kind, target: &str, mode| Entry {
                name: name.into(),
                kind,
                target: target.into(),
                mode,
                file,
            };
            entries.push(match *item {
                Item::File(name, _, mode) => entry(name, Kind::File, "", mode),
                Item::Directory(name, mode) => entry(name, Kind::Directory, "", mode),
                Item::Link(name, target) => entry(name, Kind::Link, target, 0),
                Item::HardLink(name, target) => {
                    match entries.iter().rfind(|entry| entry.name == target && entry.kind != Kind::HardLink) {
                        Some(named) if named.kind == Kind::File => Entry { name: name.into(), ..named.clone() },
                        _ => entry(name, Kind::HardLink, target, 0),
                    }
                }
                Item::Special(..) => unreachable!("the reader leaves them out"),
            });
        }
        entries
    }

    /// Extracts `case` into `into` as `Archive.extract` does: the plan,
    /// each file, then the links and the modes.
    fn extract(into: &Path, case: &ExtractCase) -> Result<(), Stop> {
        let entries = entries(case);
        let extraction = Extraction::start(into.to_str().unwrap(), entries.clone())?;
        for &index in extraction.files() {
            let Item::File(_, text, _) = case.entries[entries[index].file] else { panic!("entry {index} is no file") };
            extraction.file(index, text.as_bytes())?;
        }
        extraction.finish()
    }

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode()
    }

    #[test]
    fn archives_extract_inside_the_root() {
        let base = std::env::temp_dir().join(format!("tondo-extract-{}", std::process::id()));
        if base.exists() {
            confinement::reopen(&base);
            std::fs::remove_dir_all(&base).unwrap();
        }
        let mut wrong = Vec::new();
        // Entries of other kinds, devices and FIFOs, are the reader's: what
        // it gives of them is held where real archives are read.
        let given = |case: &&ExtractCase| !case.entries.iter().any(|item| matches!(item, Item::Special(..)));
        for case in confinement::EXTRACTIONS.iter().filter(given) {
            let layout = confinement::lay_out(&base.join(case.name));
            let (before, root) = (Outside::take(&layout), mode(&layout.root));
            let said = match extract(&layout.root, case) {
                Ok(()) => None,
                Err(Stop::Refused(message)) => Some(message),
                Err(Stop::Failed(path, error)) => Some(format!("{path}: {error}")),
            };
            let right = match (&said, case.stops) {
                (None, None) => true,
                (Some(said), Some(words)) => said.contains(words),
                _ => false,
            };
            if !right {
                wrong.push(format!("{}: gave {said:?}, not a stop with {:?}: {}", case.name, case.stops, case.why));
            }
            wrong.extend(confinement::left_behind(&layout, case));
            if Outside::take(&layout) != before {
                wrong.push(format!("{}: what lies outside the root changed", case.name));
            }
            if mode(&layout.root) != root {
                wrong.push(format!("{}: the root's mode changed", case.name));
            }
            confinement::reopen(&layout.root);
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// A file or a link named as the directory itself is refused, as a zip
    /// may name one; a tar's reader leaves such an entry out.
    #[test]
    fn an_entry_that_would_replace_the_directory_is_refused() {
        let base = std::env::temp_dir().join(format!("tondo-extract-itself-{}", std::process::id()));
        for kind in [Kind::File, Kind::Link] {
            let entry = Entry { name: ".".into(), kind, target: "file.txt".into(), mode: 0, file: 0 };
            match Extraction::start(base.to_str().unwrap(), vec![entry]) {
                Err(Stop::Refused(message)) => assert!(message.contains("would replace the directory"), "{message}"),
                Err(Stop::Failed(path, error)) => panic!("{path}: {error}"),
                Ok(_) => panic!("a {kind:?} named `.` was planned"),
            }
        }
    }
}
