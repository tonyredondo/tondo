//! The places a path below a root can lead, which every user of the
//! runtime's `confined.rs` is held to: its own tests, which include this
//! file by `#[path]`, and those of what unpacks or reads files below a
//! root. `lay_out` makes them; `READS`, `LISTINGS`, `WRITES`, `DIRECTORIES`
//! and `REMOVALS` say what each path asked below the root gives, in the
//! order they are asked; `Outside` holds what lies beside the
//! root to its names, bytes and modes; `replace_parent` swaps a directory of
//! the root for a link that leaves it, between a resolution and its use.
//! `reaching` finds the lines of a source that reach the disk by a path
//! rather than through a root, which a test holds to a list with reasons.
//!
//! A relative link whose resolution stays inside is followed. An absolute
//! link, even to a place inside, and one whose resolution leaves the root,
//! even for a step, are refused, as a `..` that leaves is.

#![allow(dead_code)]

use std::borrow::Cow;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

pub const INSIDE: &str = "inside file\n";
pub const NESTED: &str = "inside nested\n";
pub const SECRET_NAME: &str = "secret.txt";
/// What lies outside: a leak shows as one of these.
pub const SECRET: &str = "outside secret\n";
pub const OUTSIDE_NESTED: &str = "outside nested\n";

/// The kinds an entry is, as `Outside` writes them.
pub const FILE: &str = "file";
pub const DIRECTORY: &str = "directory";
pub const LINK: &str = "link";

/// A root and what lies beside it.
pub struct Layout {
    pub root: PathBuf,
    pub outside: PathBuf,
}

/// What asking for a path gives: its text, a refusal because it leads out
/// of the root, or nothing there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Read {
    Gives(Cow<'static, str>),
    Refused,
    Missing,
}

/// A path to read below the root, and what reading it gives.
pub struct ReadCase {
    pub path: &'static str,
    pub read: Read,
    pub why: &'static str,
}

/// A directory to list below the root: its names, sorted and joined by
/// spaces, or why there are none.
pub struct ListCase {
    pub path: &'static str,
    list: Read,
    pub why: &'static str,
}

impl ListCase {
    pub fn lists(&self) -> Read {
        self.list.clone()
    }
}

/// Where writing a path below the root lands, from the root, or that it is
/// refused.
#[derive(Debug)]
pub enum Write {
    Lands(&'static str),
    Refused,
}

pub struct WriteCase {
    pub path: &'static str,
    pub write: Write,
    pub why: &'static str,
}

/// A path to remove below the root, with what it holds when `recursive`:
/// whether the entry itself is gone after, or the removal refused.
pub struct RemoveCase {
    pub path: &'static str,
    pub recursive: bool,
    pub gone: bool,
    pub why: &'static str,
}

const fn gives(text: &'static str) -> Read {
    Read::Gives(Cow::Borrowed(text))
}

const fn read(path: &'static str, read: Read, why: &'static str) -> ReadCase {
    ReadCase { path, read, why }
}

pub const READS: &[ReadCase] = &[
    read("file.txt", gives(INSIDE), "a file of the root"),
    read("dir/nested.txt", gives(NESTED), "a file below a directory of the root"),
    read("link-file", gives(INSIDE), "a relative link to a file inside is followed"),
    read("chain", gives(INSIDE), "a chain of links that stays inside is followed"),
    read("link-dir/nested.txt", gives(NESTED), "a relative link to a directory inside is followed"),
    read("dir/deep-in", gives(INSIDE), "a link that climbs and stays inside is followed"),
    read("link-dir/deep-in", gives(INSIDE), "a link reached through a link, staying inside"),
    read("up-and-back", Read::Refused, "a link that leaves and comes back leaves for a step"),
    read("escape-file", Read::Refused, "a relative link that leaves"),
    read("chain-out", Read::Refused, "a chain of links whose last leaves"),
    read("dir/deep-escape", Read::Refused, "a link below a directory that leaves"),
    read("escape-dangling", Read::Refused, "a link that leaves to nothing"),
    read("escape-dir/secret.txt", Read::Refused, "a directory link that leaves, on the way"),
    read("absolute-in", Read::Refused, "an absolute link, even to a place inside"),
    read("absolute-out", Read::Refused, "an absolute link that leaves"),
    read("absolute-dir/secret.txt", Read::Refused, "an absolute directory link, on the way"),
    read("../outside/secret.txt", Read::Refused, "a `..` that leaves"),
    read("dir/../../outside/secret.txt", Read::Refused, "a `..` that leaves from below"),
    read("dangling", Read::Missing, "a link inside to nothing"),
    read("missing.txt", Read::Missing, "nothing there"),
    read("dir/missing.txt", Read::Missing, "nothing there, below a directory"),
];

const fn list(path: &'static str, list: Read, why: &'static str) -> ListCase {
    ListCase { path, list, why }
}

/// What the root holds, as `LISTINGS` gives it.
pub const ROOT_NAMES: &str = "absolute-dir absolute-in absolute-out chain chain-out dangling dir escape-dangling \
                              escape-dir escape-file file.txt link-dir link-file up-and-back";
/// What `dir` holds.
pub const DIR_NAMES: &str = "deep-escape deep-escape-dir deep-in nested.txt";

pub const LISTINGS: &[ListCase] = &[
    list("", gives(ROOT_NAMES), "the root"),
    list("dir", gives(DIR_NAMES), "a directory of the root"),
    list("link-dir", gives(DIR_NAMES), "a relative link to a directory inside"),
    list("escape-dir", Read::Refused, "a relative directory link that leaves"),
    list("absolute-dir", Read::Refused, "an absolute directory link"),
    list("dir/deep-escape-dir", Read::Refused, "a directory link below a directory that leaves"),
    list("missing", Read::Missing, "nothing there"),
    list("dangling", Read::Missing, "a link inside to nothing"),
];

const fn write(path: &'static str, write: Write, why: &'static str) -> WriteCase {
    WriteCase { path, write, why }
}

pub const WRITES: &[WriteCase] = &[
    write("new.txt", Write::Lands("new.txt"), "a new file of the root"),
    write("dir/new.txt", Write::Lands("dir/new.txt"), "a new file below a directory"),
    write("made/deeper/new.txt", Write::Lands("made/deeper/new.txt"), "a new file below new directories"),
    write("link-dir/through.txt", Write::Lands("dir/through.txt"), "through a relative directory link inside"),
    write("link-file", Write::Lands("file.txt"), "a relative link to a file inside is written through"),
    write("escape-file", Write::Refused, "a relative link that leaves"),
    write("escape-dangling", Write::Refused, "a link that leaves to nothing creates nothing"),
    write("absolute-out", Write::Refused, "an absolute link"),
    write("absolute-in", Write::Refused, "an absolute link, even to a file inside"),
    write("escape-dir/new.txt", Write::Refused, "below a directory link that leaves"),
    write("absolute-dir/new.txt", Write::Refused, "below an absolute directory link"),
    write("dir/deep-escape-dir/new.txt", Write::Refused, "below a directory link that leaves from below"),
    write("../outside/new.txt", Write::Refused, "a `..` that leaves"),
    write("dir/../../outside/new.txt", Write::Refused, "a `..` that leaves from below"),
];

/// Directories to make below the root, with those they are in: where each
/// lands, as a directory, or that it is refused.
pub const DIRECTORIES: &[WriteCase] = &[
    write("made", Write::Lands("made"), "a new directory of the root"),
    write("dir/made", Write::Lands("dir/made"), "a new directory below a directory"),
    write("made/deeper/still", Write::Lands("made/deeper/still"), "with the new directories it is in"),
    write("link-dir/made-through", Write::Lands("dir/made-through"), "below a relative directory link inside"),
    write("escape-dir/made", Write::Refused, "below a directory link that leaves"),
    write("absolute-dir/made", Write::Refused, "below an absolute directory link"),
    write("dir/deep-escape-dir/made", Write::Refused, "below a directory link that leaves from below"),
    write("escape-dangling", Write::Refused, "a link that leaves to nothing makes nothing"),
    write("../outside/made", Write::Refused, "a `..` that leaves"),
];

const fn remove(path: &'static str, recursive: bool, gone: bool, why: &'static str) -> RemoveCase {
    RemoveCase { path, recursive, gone, why }
}

/// Removals below the root, in this order, the last of `dir` itself.
pub const REMOVALS: &[RemoveCase] = &[
    remove("escape-dir/secret.txt", false, false, "below a directory link that leaves"),
    remove("absolute-dir/secret.txt", false, false, "below an absolute directory link"),
    remove("dir/deep-escape-dir/nested.txt", false, false, "below a directory link that leaves from below"),
    remove("../outside/secret.txt", false, false, "a `..` that leaves"),
    remove("escape-file", false, true, "a link is removed itself, not what it names"),
    remove("absolute-dir", true, true, "a link to a directory is removed itself, not what it holds"),
    remove("escape-dir", true, true, "a link to a directory is removed itself, not what it holds"),
    remove("dir", true, true, "a directory is removed with its links, not what they name"),
];

/// Makes the root and what lies beside it in `base`, which is made.
pub fn lay_out(base: &Path) -> Layout {
    let (root, outside) = (base.join("root"), base.join("outside"));
    std::fs::create_dir_all(root.join("dir")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let write = |path: PathBuf, text: &str, mode: u32| {
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    write(root.join("file.txt"), INSIDE, 0o644);
    write(root.join("dir/nested.txt"), NESTED, 0o644);
    // The same names outside, so that a path led there would find a file.
    write(outside.join(SECRET_NAME), SECRET, 0o640);
    write(outside.join("nested.txt"), OUTSIDE_NESTED, 0o600);
    let link = |target: &Path, name: &str| symlink(target, root.join(name)).unwrap();
    link(Path::new("file.txt"), "link-file");
    link(Path::new("dir"), "link-dir");
    link(Path::new("link-file"), "chain");
    link(Path::new("../file.txt"), "dir/deep-in");
    link(Path::new("../../outside/secret.txt"), "dir/deep-escape");
    link(Path::new("../../outside"), "dir/deep-escape-dir");
    link(Path::new("../root/file.txt"), "up-and-back");
    link(Path::new("../outside/secret.txt"), "escape-file");
    link(Path::new("../outside/created.txt"), "escape-dangling");
    link(Path::new("../outside"), "escape-dir");
    link(Path::new("escape-file"), "chain-out");
    link(&root.join("file.txt"), "absolute-in");
    link(&outside.join(SECRET_NAME), "absolute-out");
    link(&outside, "absolute-dir");
    link(Path::new("missing.txt"), "dangling");
    Layout { root, outside }
}

/// Replaces `dir` of the root by a link that leaves it, to a directory with
/// the same names as `dir`'s: what was resolved before still holds `dir`,
/// now `dir-before`, and what resolves the path after must not follow it.
pub fn replace_parent(layout: &Layout) {
    std::fs::rename(layout.root.join("dir"), layout.root.join("dir-before")).unwrap();
    symlink("../outside", layout.root.join("dir")).unwrap();
}

/// What lies outside the root, each entry with its kind, its bytes or its
/// link's target, and its mode: two of them differ when something below the
/// root reached it.
#[derive(Debug, PartialEq, Eq)]
pub struct Outside(Vec<(PathBuf, String, Vec<u8>, u32)>);

impl Outside {
    pub fn take(layout: &Layout) -> Outside {
        let mut entries = Vec::new();
        visit(&layout.outside, Path::new(""), &mut entries);
        Outside(entries)
    }
}

fn visit(top: &Path, relative: &Path, out: &mut Vec<(PathBuf, String, Vec<u8>, u32)>) {
    let mut names: Vec<_> =
        std::fs::read_dir(top.join(relative)).unwrap().map(|entry| entry.unwrap().file_name()).collect();
    names.sort();
    for name in names {
        let path = relative.join(&name);
        let found = std::fs::symlink_metadata(top.join(&path)).unwrap();
        let mode = found.permissions().mode();
        if found.is_dir() {
            out.push((path.clone(), DIRECTORY.into(), Vec::new(), mode));
            visit(top, &path, out);
        } else if found.is_symlink() {
            let target = std::fs::read_link(top.join(&path)).unwrap();
            out.push((path, LINK.into(), target.into_os_string().into_encoded_bytes(), mode));
        } else {
            out.push((path.clone(), FILE.into(), std::fs::read(top.join(&path)).unwrap(), mode));
        }
    }
}

/// Whether no file below `directory` is a write's temporary one,
/// `.{name}.tondo-{process}-{count}`.
pub fn no_temporary_files(directory: &Path) -> bool {
    std::fs::read_dir(directory).unwrap().all(|entry| {
        let entry = entry.unwrap();
        let name = entry.file_name().into_string().unwrap();
        let kind = entry.file_type().unwrap();
        !(name.starts_with('.') && name.contains(".tondo-")) && (!kind.is_dir() || no_temporary_files(&entry.path()))
    })
}

/// The lines of `source`, Rust or Tondo, that reach the disk by a path
/// rather than through a directory held open, as `reaches` says of a line:
/// each as the function it is in and its line's number. Comments are not
/// read, nor the name a line declares, which is no call.
pub fn reaching(source: &str, reaches: impl Fn(&str) -> bool) -> Vec<(String, usize)> {
    let mut function = String::new();
    let mut found = Vec::new();
    for (index, line) in source.lines().enumerate() {
        let mut code = line.trim_start();
        if code.starts_with("//") {
            continue;
        }
        if let Some((name, rest)) = declared(code) {
            function = name;
            code = rest;
        }
        if reaches(code) {
            found.push((function.clone(), index + 1));
        }
    }
    found
}

/// Whether a line of Rust reaches the disk by a path: a function of
/// `std::fs` or `tokio::fs`, a `File` opened or created by its path, std's
/// `OpenOptions`, a path's `canonicalize()`, `exists()`, `read_dir()`,
/// `read_link()`, `symlink_metadata()` or `try_exists()`, or an import of
/// `std::fs` or `tokio::fs`, which would hide such a call's name. A path's
/// `metadata()`, `is_file()` and `is_dir()` have the names of an open
/// file's and a metadata's, which do not, and are not told apart.
pub fn rust_reaches(code: &str) -> bool {
    called(code, "std::fs::", |rest| {
        rest.starts_with(|c: char| c.is_ascii_lowercase())
            || rest.starts_with("File::")
            || rest.starts_with("OpenOptions")
    }) || ["tokio::fs", "use std::fs", "File::open(", "File::create("].iter().any(|name| called(code, name, |_| true))
        || [".canonicalize()", ".exists()", ".read_dir()", ".read_link()", ".symlink_metadata()", ".try_exists()"]
            .iter()
            .any(|method| code.contains(method))
}

/// Whether `code` holds `name`, not as the end of a longer name, followed by
/// what `then` accepts.
fn called(code: &str, name: &str, then: impl Fn(&str) -> bool) -> bool {
    code.match_indices(name).any(|(at, _)| {
        !code[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_') && then(&code[at + name.len()..])
    })
}

/// The function a line of Rust or Tondo declares, `name` of `fn name(` and
/// `Archive.extract` of Tondo's `fn Archive.extract(`, and the rest of the
/// line.
fn declared(code: &str) -> Option<(String, &str)> {
    let at = code.find("fn ")?;
    if at > 0 && !code[..at].ends_with(' ') {
        return None;
    }
    let rest = &code[at + 3..];
    let name: String = rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '.').collect();
    let after = &rest[name.len()..];
    (!name.is_empty() && after.starts_with(['(', '<', '['])).then_some((name, after))
}
