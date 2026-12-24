//! The places a path below a root can lead, which every user of the
//! runtime's `confined.rs` is held to: its own tests, which include this
//! file by `#[path]`, and those of what serves, unpacks or reads files below
//! a root. `lay_out` makes them; `READS`, `LISTINGS`, `WRITES`,
//! `DIRECTORIES` and `REMOVALS` say what each path asked below the root
//! gives, in the order they are asked, `SUBS` what a tree below it gives,
//! and `EXTRACTIONS` what archives extracted into it leave there
//! (`left_behind`); `Outside` holds what lies beside the root to its names,
//! bytes and modes; `replace_parent` swaps a directory of the root for a
//! link that leaves it, between a resolution and its use.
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
pub const INDEX: &str = "inside index\n";
pub const SECRET_NAME: &str = "secret.txt";
/// What lies outside: a leak shows as one of these.
pub const SECRET: &str = "outside secret\n";
pub const OUTSIDE_NESTED: &str = "outside nested\n";
pub const OUTSIDE_INDEX: &str = "outside index\n";

/// The kinds an entry is, as `READS` writes them.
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

/// A path to read below the root: what reading it gives, and what its entry
/// is, without following it when it is a link.
pub struct ReadCase {
    pub path: &'static str,
    pub read: Read,
    entry: Read,
    pub why: &'static str,
}

impl ReadCase {
    pub fn entry(&self) -> Read {
        self.entry.clone()
    }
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

const fn read(path: &'static str, read: Read, entry: Read, why: &'static str) -> ReadCase {
    ReadCase { path, read, entry, why }
}

pub const READS: &[ReadCase] = &[
    read("file.txt", gives(INSIDE), gives(FILE), "a file of the root"),
    read("dir/nested.txt", gives(NESTED), gives(FILE), "a file below a directory of the root"),
    read("link-file", gives(INSIDE), gives(LINK), "a relative link to a file inside is followed"),
    read("chain", gives(INSIDE), gives(LINK), "a chain of links that stays inside is followed"),
    read("link-dir/nested.txt", gives(NESTED), gives(FILE), "a relative link to a directory inside is followed"),
    read("dir/deep-in", gives(INSIDE), gives(LINK), "a link that climbs and stays inside is followed"),
    read("link-dir/deep-in", gives(INSIDE), gives(LINK), "a link reached through a link, staying inside"),
    read("up-and-back", Read::Refused, gives(LINK), "a link that leaves and comes back leaves for a step"),
    read("escape-file", Read::Refused, gives(LINK), "a relative link that leaves"),
    read("chain-out", Read::Refused, gives(LINK), "a chain of links whose last leaves"),
    read("dir/deep-escape", Read::Refused, gives(LINK), "a link below a directory that leaves"),
    read("escape-dangling", Read::Refused, gives(LINK), "a link that leaves to nothing"),
    read("escape-dir/secret.txt", Read::Refused, Read::Refused, "a directory link that leaves, on the way"),
    read("absolute-in", Read::Refused, gives(LINK), "an absolute link, even to a place inside"),
    read("absolute-out", Read::Refused, gives(LINK), "an absolute link that leaves"),
    read("absolute-dir/secret.txt", Read::Refused, Read::Refused, "an absolute directory link, on the way"),
    read("../outside/secret.txt", Read::Refused, Read::Refused, "a `..` that leaves"),
    read("dir/../../outside/secret.txt", Read::Refused, Read::Refused, "a `..` that leaves from below"),
    read("dangling", Read::Missing, gives(LINK), "a link inside to nothing"),
    read("missing.txt", Read::Missing, Read::Missing, "nothing there"),
    read("dir/missing.txt", Read::Missing, Read::Missing, "nothing there, below a directory"),
];

const fn list(path: &'static str, list: Read, why: &'static str) -> ListCase {
    ListCase { path, list, why }
}

/// What the root holds, as `LISTINGS` gives it.
pub const ROOT_NAMES: &str = "absolute-dir absolute-in absolute-out chain chain-out dangling dir escape-dangling \
                              escape-dir escape-file file.txt link-dir link-file up-and-back";
/// What `dir` holds.
pub const DIR_NAMES: &str = "deep-dir deep-escape deep-escape-dir deep-in index.html nested.txt";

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

/// A tree below the root, as `sub` makes one of another: each directory
/// opened below the one before it. What is done in it lands in `dir` of the
/// root, or, where a link leaves the directory above it, is refused.
pub struct SubCase {
    pub subs: &'static [&'static str],
    pub stays: bool,
    pub why: &'static str,
}

impl SubCase {
    /// What `path` of the tree gives: its text, or a refusal where a link
    /// leaves the root or the tree.
    pub fn read(&self, path: &str) -> Read {
        match SUB_READS.iter().find(|(read, _)| *read == path) {
            Some((_, text)) if self.stays => text.clone(),
            _ => Read::Refused,
        }
    }

    /// The names the tree lists.
    pub fn lists(&self) -> Read {
        if self.stays { gives(DIR_NAMES) } else { Read::Refused }
    }
}

/// Files to read in each of `SUBS`, with what those that stay give.
pub const SUB_READS: &[(&str, Read)] = &[
    ("nested.txt", gives(NESTED)),
    // It stays in the root, and leaves the tree of `dir`.
    ("deep-in", Read::Refused),
    ("deep-escape", Read::Refused),
];

const fn sub(subs: &'static [&'static str], stays: bool, why: &'static str) -> SubCase {
    SubCase { subs, stays, why }
}

pub const SUBS: &[SubCase] = &[
    sub(&["dir"], true, "a directory of the root"),
    sub(&["link-dir"], true, "a relative link to a directory inside"),
    sub(&["dir/deep-dir"], true, "a link below a directory, which stays in the root"),
    sub(&["dir", "deep-dir"], false, "the same link from the tree of its directory, which it leaves"),
    sub(&["escape-dir"], false, "a relative directory link that leaves"),
    sub(&["absolute-dir"], false, "an absolute directory link"),
    sub(&["escape-dir/inner"], false, "a directory link that leaves, on the way"),
    sub(&["absolute-dir/inner"], false, "an absolute directory link, on the way"),
    sub(&["dir/deep-escape-dir"], false, "a directory link below a directory that leaves"),
    sub(&["dir", "deep-escape-dir"], false, "the same link from the tree of its directory"),
    sub(&["link-dir", "deep-escape-dir"], false, "the same link from a tree that is a link"),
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

/// An entry of an archive that a row of `EXTRACTIONS` holds: a file with
/// its text and permissions, a directory with its permissions, a link with
/// its target, a tar's hard link with the entry it names, or an entry of
/// another kind by its tar type, a character device `3`, a block device `4`
/// or a FIFO `6`, which a zip says in its mode. Permissions of 0 are none.
#[derive(Clone, Copy, Debug)]
pub enum Item {
    File(&'static str, &'static str, u32),
    Directory(&'static str, u32),
    Link(&'static str, &'static str),
    HardLink(&'static str, &'static str),
    Special(&'static str, u8),
}

/// What is at a path below the root after an extraction: a file with its
/// text and permissions, a directory with its permissions, permissions of
/// 0 being any, a link with its target, or nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Found {
    Text(&'static str, u32),
    Directory(u32),
    Link(&'static str),
    Nothing,
}

/// The formats a row is written in: every one, or those that can hold its
/// entries, the tars' or the zip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Formats {
    All,
    Tar,
    Zip,
}

/// An archive extracted into the root, in a layout of its own: its
/// entries, whether it extracts (`None`) or stops with a message that holds
/// these words, and what is then below the root.
#[derive(Clone, Copy)]
pub struct ExtractCase {
    pub name: &'static str,
    pub formats: Formats,
    pub entries: &'static [Item],
    pub stops: Option<&'static str>,
    pub found: &'static [(&'static str, Found)],
    pub why: &'static str,
}

const fn file(path: &'static str, text: &'static str) -> Item {
    Item::File(path, text, 0)
}

const fn directory(path: &'static str) -> Item {
    Item::Directory(path, 0)
}

const fn link(path: &'static str, target: &'static str) -> Item {
    Item::Link(path, target)
}

const fn text(text: &'static str) -> Found {
    Found::Text(text, 0)
}

const fn extracts(
    name: &'static str,
    entries: &'static [Item],
    found: &'static [(&'static str, Found)],
    why: &'static str,
) -> ExtractCase {
    ExtractCase { name, formats: Formats::All, entries, stops: None, found, why }
}

const fn stops(
    name: &'static str,
    entries: &'static [Item],
    stops: &'static str,
    found: &'static [(&'static str, Found)],
    why: &'static str,
) -> ExtractCase {
    ExtractCase { name, formats: Formats::All, entries, stops: Some(stops), found, why }
}

const fn only(formats: Formats, case: ExtractCase) -> ExtractCase {
    ExtractCase { formats, ..case }
}

const OUTSIDE_LINK: &str = "points outside the archive";
const OUTSIDE_ENTRY: &str = "would be written outside where the archive is extracted";
const NOT_THERE: &str = "which is not there, or is a loop of links";
const HARD_LINK: &str = "which is not a file before it in the archive";

/// Archives extracted into the root, each in a layout of its own.
pub const EXTRACTIONS: &[ExtractCase] = &[
    extracts(
        "plain",
        &[file("new.txt", "new"), directory("made"), file("made/deeper/new.txt", "deeper")],
        &[("new.txt", text("new")), ("made", Found::Directory(0)), ("made/deeper/new.txt", text("deeper"))],
        "files and directories below the root, with the directories they are in",
    ),
    extracts(
        "permissions",
        &[
            Item::Directory("closed", 0o555),
            Item::File("closed/inside.txt", "inside", 0o640),
            Item::File("run.sh", "run", 0o750),
        ],
        &[
            ("closed", Found::Directory(0o555)),
            ("closed/inside.txt", Found::Text("inside", 0o640)),
            ("run.sh", Found::Text("run", 0o750)),
        ],
        "a directory's permissions are given after what it holds is written",
    ),
    extracts(
        "setuid",
        &[Item::File("setuid.sh", "run", 0o4755), Item::Directory("setgid", 0o4755), Item::Directory("sticky", 0o1777)],
        &[
            ("setuid.sh", Found::Text("run", 0o755)),
            ("setgid", Found::Directory(0o755)),
            ("sticky", Found::Directory(0o777)),
        ],
        "without the setuid, setgid and sticky bits",
    ),
    extracts(
        "zip-root",
        &[Item::Directory("./", 0o700), file("inside.txt", "inside")],
        &[("inside.txt", text("inside"))],
        "the entry of the directory itself adds nothing, not even its permissions",
    ),
    extracts(
        "last-wins",
        &[file("twice.txt", "first"), file("twice.txt", "second"), link("turned", "file.txt"), file("turned", "file")],
        &[("twice.txt", text("second")), ("turned", text("file"))],
        "of two entries of one path, the later is written",
    ),
    extracts(
        "last-link-wins",
        &[file("turned", "file"), link("turned", "file.txt")],
        &[("turned", Found::Link("file.txt"))],
        "a later link replaces an earlier file of its path",
    ),
    stops(
        "through-inside-link",
        &[file("link-dir/through.txt", "through")],
        "the link `link-dir`",
        &[("dir/through.txt", Found::Nothing)],
        "a link already there is not written through, even one that stays inside",
    ),
    stops(
        "through-leaving-link",
        &[file("escape-dir/new.txt", "away")],
        "the link `escape-dir`",
        &[],
        "nor one that leaves",
    ),
    stops(
        "through-absolute-link",
        &[file("absolute-dir/new.txt", "away")],
        "the link `absolute-dir`",
        &[],
        "nor an absolute one",
    ),
    stops(
        "through-link-below",
        &[file("dir/deep-escape-dir/new.txt", "away")],
        "the link `dir/deep-escape-dir`",
        &[],
        "nor one below a directory",
    ),
    stops(
        "directory-through-link",
        &[directory("escape-dir/made")],
        "the link `escape-dir`",
        &[],
        "a directory is not made through a link",
    ),
    stops(
        "directory-at-link",
        &[directory("link-dir")],
        "the link `link-dir`",
        &[("link-dir", Found::Link("dir"))],
        "nor where a link is",
    ),
    stops(
        "through-archive-link",
        &[directory("sub"), link("alias", "sub"), file("alias/new.txt", "aliased")],
        "the entry `alias/new.txt` would be written through the link `alias`",
        &[("alias", Found::Nothing), ("sub", Found::Nothing)],
        "an entry below a link of the archive stops it before anything is written",
    ),
    stops(
        "through-archive-link-by-case",
        &[link("Up", "dir"), file("up/new.txt", "cased")],
        "the entry `up/new.txt` would be written through the link `Up`",
        &[("up", Found::Nothing), ("Up", Found::Nothing)],
        "a link of the archive is found whatever the case of its letters, as macOS finds it",
    ),
    stops(
        "chain",
        &[link("pivot", "."), link("escape", "pivot/../outside"), file("escape/payload", "changed")],
        "the entry `escape/payload` would be written through the link `escape`",
        &[("pivot", Found::Nothing), ("escape", Found::Nothing)],
        "a chain of links that leaves stops it before anything is written",
    ),
    extracts(
        "replaces-inside-link",
        &[file("link-file", "replaced")],
        &[("link-file", text("replaced")), ("file.txt", text(INSIDE))],
        "a file replaces a link at its path, not what the link names",
    ),
    extracts(
        "replaces-leaving-link",
        &[file("escape-file", "replaced"), file("escape-dangling", "replaced")],
        &[("escape-file", text("replaced")), ("escape-dangling", text("replaced"))],
        "a link that leaves is replaced, and what it names left as it was",
    ),
    extracts(
        "replaces-absolute-link",
        &[file("absolute-out", "replaced")],
        &[("absolute-out", text("replaced"))],
        "an absolute link is replaced too",
    ),
    extracts(
        "replaces-directory-link",
        &[file("link-dir", "replaced")],
        &[("link-dir", text("replaced")), ("dir/nested.txt", text(NESTED))],
        "a link to a directory is replaced, and the directory left",
    ),
    stops("leaves", &[file("../outside/new.txt", "away")], OUTSIDE_ENTRY, &[], "a `..` that leaves"),
    stops(
        "leaves-from-below",
        &[file("dir/../../outside/new.txt", "away")],
        OUTSIDE_ENTRY,
        &[],
        "a `..` that leaves from below",
    ),
    stops("absolute-entry", &[file("/new.txt", "away")], OUTSIDE_ENTRY, &[], "an absolute path"),
    extracts(
        "forward-link",
        &[link("link.txt", "nested/target.txt"), file("nested/target.txt", "linked")],
        &[("link.txt", Found::Link("nested/target.txt")), ("nested/target.txt", text("linked"))],
        "a link before the file it names",
    ),
    extracts(
        "forward-chain",
        &[link("first", "second"), link("second", "third"), file("third", "end")],
        &[("first", Found::Link("second")), ("second", Found::Link("third"))],
        "a link to a link that comes later",
    ),
    extracts(
        "only-links",
        &[link("only", "file.txt"), link("sub/up", "../dir/nested.txt")],
        &[("only", Found::Link("file.txt")), ("sub/up", Found::Link("../dir/nested.txt"))],
        "an archive of links alone, with the directories they are in",
    ),
    extracts(
        "through-link-inside",
        &[link("via", "link-dir/nested.txt"), link("file.txt", "dir/nested.txt")],
        &[("via", Found::Link("link-dir/nested.txt")), ("file.txt", Found::Link("dir/nested.txt"))],
        "a target reached through a link already there that stays inside; a link replaces a file",
    ),
    stops(
        "chain-leaves",
        &[link("pivot", "."), link("escape", "pivot/../outside")],
        OUTSIDE_LINK,
        &[("escape", Found::Nothing), ("pivot", Found::Link("."))],
        "a target that leaves through a link of the archive",
    ),
    stops(
        "leaves-through-link",
        &[link("out", "escape-dir/secret.txt")],
        OUTSIDE_LINK,
        &[("out", Found::Nothing)],
        "a target that leaves through a link already there",
    ),
    stops(
        "leaves-from-below-through-link",
        &[link("out", "dir/deep-escape")],
        OUTSIDE_LINK,
        &[("out", Found::Nothing)],
        "a target that leaves from below",
    ),
    stops("absolute-target", &[link("out", "/")], OUTSIDE_LINK, &[("out", Found::Nothing)], "an absolute target"),
    stops(
        "up-and-back",
        &[link("back", "../root/file.txt")],
        OUTSIDE_LINK,
        &[("back", Found::Nothing)],
        "a target that leaves for a step",
    ),
    stops(
        "not-there",
        &[link("lost", "missing-too.txt")],
        NOT_THERE,
        &[("lost", Found::Nothing)],
        "a target that is not there",
    ),
    stops(
        "loop",
        &[link("ping", "pong"), link("pong", "ping"), link("me", "me")],
        NOT_THERE,
        &[("ping", Found::Nothing), ("pong", Found::Nothing), ("me", Found::Nothing)],
        "links that lead to each other, or to themselves",
    ),
    stops(
        "turned-out",
        &[link("up", "link-dir/.."), link("link-dir", ".")],
        "would lead outside after the links that follow it",
        &[("up", Found::Nothing), ("link-dir", Found::Link("."))],
        "a link that a later one makes leave is taken out",
    ),
    stops(
        "link-over-directory",
        &[link("dir", "file.txt")],
        "would replace the directory there",
        &[("dir/nested.txt", text(NESTED))],
        "a link does not replace a directory",
    ),
    only(
        Formats::Tar,
        extracts(
            "hard-link",
            &[
                Item::File("target.txt", "held", 0o640),
                Item::HardLink("copy", "target.txt"),
                Item::HardLink("below/again", "copy"),
            ],
            &[
                ("target.txt", Found::Text("held", 0o640)),
                ("copy", Found::Text("held", 0o640)),
                ("below/again", Found::Text("held", 0o640)),
            ],
            "hard links to a file before them, and to one another",
        ),
    ),
    only(
        Formats::Tar,
        extracts(
            "hard-link-to-replaced",
            &[
                file("target.txt", "first"),
                Item::HardLink("copy", "target.txt"),
                Item::HardLink("other", "target.txt"),
                file("target.txt", "second"),
                Item::HardLink("last", "target.txt"),
            ],
            &[
                ("target.txt", text("second")),
                ("copy", text("first")),
                ("other", text("first")),
                ("last", text("second")),
            ],
            "a hard link is to the file of its target's path at that place of the archive",
        ),
    ),
    only(
        Formats::Tar,
        extracts(
            "hard-link-over-link",
            &[file("target.txt", "held"), Item::HardLink("escape-file", "target.txt")],
            &[("escape-file", text("held"))],
            "a hard link replaces a link at its path, not what the link names",
        ),
    ),
    only(
        Formats::Tar,
        stops(
            "hard-link-through-link",
            &[file("target.txt", "held"), Item::HardLink("escape-dir/copy", "target.txt")],
            "the link `escape-dir`",
            &[],
            "a hard link is not made through a link",
        ),
    ),
    only(
        Formats::Tar,
        stops(
            "hard-link-to-link",
            &[link("alias", "../outside/secret.txt"), Item::HardLink("copy", "alias")],
            HARD_LINK,
            &[("copy", Found::Nothing)],
            "a hard link names a file, not a link of the archive",
        ),
    ),
    only(
        Formats::Tar,
        stops(
            "hard-link-before",
            &[Item::HardLink("copy", "target.txt"), file("target.txt", "held"), Item::HardLink("mine", "file.txt")],
            HARD_LINK,
            &[("copy", Found::Nothing), ("target.txt", Found::Nothing), ("mine", Found::Nothing)],
            "nor one that comes later, nor what was in the directory already",
        ),
    ),
    only(
        Formats::Tar,
        stops(
            "hard-link-outside",
            &[Item::HardLink("copy", "../outside/secret.txt"), Item::HardLink("through", "link-dir/nested.txt")],
            HARD_LINK,
            &[("copy", Found::Nothing), ("through", Found::Nothing)],
            "whether it names a place outside or one through a link",
        ),
    ),
    only(
        Formats::Tar,
        extracts(
            "devices-and-fifos",
            &[
                Item::Special("pipe", b'6'),
                Item::Special("terminal", b'3'),
                Item::Special("disk", b'4'),
                file("after.txt", "after"),
            ],
            &[
                ("pipe", Found::Nothing),
                ("terminal", Found::Nothing),
                ("disk", Found::Nothing),
                ("after.txt", text("after")),
            ],
            "a tar's devices and FIFOs are not read, and nothing is made of them",
        ),
    ),
    only(
        Formats::Zip,
        extracts(
            "zip-marked-special",
            &[Item::Special("pipe", b'6'), Item::Special("terminal", b'3')],
            &[("pipe", Found::Text("", 0o644)), ("terminal", Found::Text("", 0o644))],
            "a zip entry whose mode says device or FIFO is a file",
        ),
    ),
];

/// A name of a file that a dump, a recording or the table of a build gives
/// a tool, and whether a build gives such names: a tool reads, fetches or
/// shows a file by it only then (`roots::clean`).
pub struct NameCase {
    pub name: &'static str,
    pub clean: bool,
    pub why: &'static str,
}

const fn name(name: &'static str, clean: bool, why: &'static str) -> NameCase {
    NameCase { name, clean, why }
}

/// The names of files a tool is given, which `roots.rs`'s tests and those of
/// `tondo source`, `tondo dump` and the debugger hold to.
pub const NAMES: &[NameCase] = &[
    name("main.to", true, "a file of the program, at the top of its project"),
    name("src/main.to", true, "a file of the program, in a directory"),
    name("greet/src/greet.to", true, "a file of a dependency, under its name"),
    name("<std>/prelude.to", true, "a file of the standard library"),
    name("../outside.to", false, "it climbs out of the directory"),
    name("../next-door/src/main.to", false, "it names a file of another project beside this one"),
    name("src/../../outside.to", false, "it climbs out after a step in"),
    name("/tmp/outside.to", false, "it is absolute"),
    name("src/./main.to", false, "a build writes no `.`"),
    name("src//main.to", false, "a part is empty"),
    name("src/main.to/", false, "its last part is empty"),
    name("src\\..\\outside.to", false, "`\\` separates elsewhere"),
    name("<std>/../outside.to", false, "it climbs out of the standard library's"),
    name("src/ma\0in.to", false, "a NUL ends a path for the system"),
    name("", false, "it names nothing"),
];

/// The commit of a repository in a table, and whether it is one a build
/// writes, the whole name of a commit, which alone a tool uses.
pub const COMMITS: &[(&str, bool, &str)] = &[
    ("0123456789abcdef0123456789abcdef01234567", true, "a commit of SHA-1"),
    ("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef", true, "a commit of SHA-256"),
    ("0123456", false, "a short name, which a build never writes"),
    ("0123456789abcdef0123456789abcdef0123/../", false, "it climbs out of the cache's directories"),
    ("-0123456789abcdef0123456789abcdef0123456", false, "`git` would read it as an option"),
    ("", false, "it names nothing"),
];

/// What is at the name a package's manifest gives one of its files, the
/// provider of a trait, a generator's program or one of its inputs, beside
/// the package's own file at `made/deep/file.to`; `outside`, beside the
/// package, holds the file it must not read, `outside/file.to`.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum There {
    /// Nothing is made: the name is the package's own file or is refused
    /// as it is written.
    Nothing,
    /// A link to the package's own file, which stays in the package.
    LinkInside,
    /// A link to the file outside.
    LinkOut,
    /// A link, `linked`, to the directory outside, which the name goes
    /// through.
    DirectoryOut,
    /// A directory.
    Directory,
    /// A FIFO, which a read by its path would wait on.
    Fifo,
}

/// What a build does with a file a package's manifest names.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Gives {
    /// It reads the package's own file and builds.
    Builds,
    /// The manifest refuses the name and says what to write.
    Refused,
    /// The build cannot read the file, and says why with these words.
    Unread(&'static str),
}

/// A name a package's manifest gives one of its files, what is there, and
/// what a build does with it.
pub struct PackageFileCase {
    /// The name, where `OUTSIDE` stands for the absolute path of `outside`.
    pub name: &'static str,
    pub there: There,
    pub gives: Gives,
    pub why: &'static str,
}

const fn package_file(name: &'static str, there: There, gives: Gives, why: &'static str) -> PackageFileCase {
    PackageFileCase { name, there, gives, why }
}

/// The names a package's manifest gives its files, which a build of the
/// project, or of a project that depends on the package, holds to for each
/// kind of file: a provider, a generator's program and its inputs.
pub const PACKAGE_FILES: &[PackageFileCase] = &[
    package_file("made/deep/file.to", There::Nothing, Gives::Builds, "a file of the package, a few directories down"),
    package_file("made/inside.to", There::LinkInside, Gives::Builds, "a link that stays in the package is followed"),
    package_file("OUTSIDE/file.to", There::Nothing, Gives::Refused, "it is absolute"),
    package_file("../outside/file.to", There::Nothing, Gives::Refused, "it climbs out of the package"),
    package_file("made/../../outside/file.to", There::Nothing, Gives::Refused, "it climbs out after a step in"),
    package_file("made/./deep/file.to", There::Nothing, Gives::Refused, "a part is `.`"),
    package_file("made//deep/file.to", There::Nothing, Gives::Refused, "a part is empty"),
    package_file("made\\deep\\file.to", There::Nothing, Gives::Refused, "`\\` separates elsewhere"),
    package_file(
        "made/leak.to",
        There::LinkOut,
        Gives::Unread("it leads outside the package"),
        "a link to a file outside the package",
    ),
    package_file(
        "linked/file.to",
        There::DirectoryOut,
        Gives::Unread("it leads outside the package"),
        "a file through a link to a directory outside the package",
    ),
    package_file("made/missing.to", There::Nothing, Gives::Unread("No such file"), "nothing is there"),
    package_file("made/directory.to", There::Directory, Gives::Unread("is a directory"), "a directory"),
    package_file("made/pipe.to", There::Fifo, Gives::Unread("not a regular file"), "a FIFO, which is not waited on"),
];

/// What a program reads of its package when it compiles: the files under
/// `static`, a file by its path, or a template of `static` that includes
/// another one of it, by that name.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Embedding {
    /// `embed.files` of `static`, each file of which the program prints
    /// as `name: text`.
    Files,
    /// `embed.text` of this path, as `src/main.to` writes it, which it
    /// prints.
    Text(&'static str),
    /// `embed.bytes` of this path, as `src/main.to` writes it, whose
    /// length it prints.
    Bytes(&'static str),
    /// A compiled template, `static/card.txt`, that includes this name of
    /// `static`, which it prints.
    Include(&'static str),
}

/// What is beside `static/page.txt`, which says `inside`, in the package's
/// `static`; `outside`, beside the package, holds `secret.txt`, which a
/// build must not read.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Beside {
    Nothing,
    /// `also.txt`, a link to `page.txt`.
    LinkInside,
    /// `gone.txt`, a link to nothing.
    Dangling,
    /// `leak.txt`, a link to the file outside.
    LinkOut,
    /// `linked`, a link to the directory outside.
    DirectoryOut,
    /// `absolute.txt`, a link to `page.txt` by its absolute path.
    AbsoluteInside,
    /// `pipe.txt`, a FIFO, which a read by its path would wait on.
    Fifo,
    /// `one`, a directory with `deep.txt`, and `two`, a link to it.
    DirectoryTwice,
    /// `again`, a link to `static` itself.
    LinkBack,
    /// `one` and `two`, directories, each with `to`, a link to the other.
    LinksRound,
    /// `sub`, a directory with `up`, a link to the package's.
    LinkAbove,
}

/// What a build of the program does.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Embeds {
    /// It builds, and the program prints this.
    Prints(&'static str),
    /// It does not build, and says why with these words.
    Refused(&'static str),
}

/// A row of `EMBEDDED`.
pub struct EmbedCase {
    pub embedding: Embedding,
    pub beside: Beside,
    pub embeds: Embeds,
    pub why: &'static str,
}

const fn embed_case(embedding: Embedding, beside: Beside, embeds: Embeds, why: &'static str) -> EmbedCase {
    EmbedCase { embedding, beside, embeds, why }
}

/// The files a program embeds and its templates include, held to its
/// package: a link is followed while it is relative and stays in it.
pub const EMBEDDED: &[EmbedCase] = &[
    embed_case(Embedding::Files, Beside::Nothing, Embeds::Prints("page.txt: inside"), "the files of a directory"),
    embed_case(
        Embedding::Files,
        Beside::LinkInside,
        Embeds::Prints("also.txt: inside\npage.txt: inside"),
        "a link that stays in the package is followed",
    ),
    embed_case(
        Embedding::Files,
        Beside::Dangling,
        Embeds::Prints("page.txt: inside"),
        "a link to nothing is passed by",
    ),
    embed_case(Embedding::Files, Beside::Fifo, Embeds::Prints("page.txt: inside"), "a FIFO is not a file to embed"),
    embed_case(
        Embedding::Files,
        Beside::DirectoryTwice,
        Embeds::Prints("one/deep.txt: inside\npage.txt: inside\ntwo/deep.txt: inside"),
        "a directory reached twice, never from itself, is read each time",
    ),
    embed_case(
        Embedding::Files,
        Beside::LinkBack,
        Embeds::Refused("`static/again` leads back to `static`"),
        "a link to the directory it is in",
    ),
    embed_case(
        Embedding::Files,
        Beside::LinksRound,
        Embeds::Refused("/to` leads back to `static/"),
        "two links that lead back to where they are, one through the other",
    ),
    embed_case(
        Embedding::Files,
        Beside::LinkAbove,
        Embeds::Refused("`static/sub/up` leads back to `static`"),
        "a link to a directory above the one embedded, which is on the way down again",
    ),
    embed_case(
        Embedding::Files,
        Beside::LinkOut,
        Embeds::Refused("`static/leak.txt` leads outside the package"),
        "a link to a file outside the package",
    ),
    embed_case(
        Embedding::Files,
        Beside::DirectoryOut,
        Embeds::Refused("`static/linked` leads outside the package"),
        "a link to a directory outside the package",
    ),
    embed_case(
        Embedding::Files,
        Beside::AbsoluteInside,
        Embeds::Refused("`static/absolute.txt` leads outside the package"),
        "a link by an absolute path, even to a file inside",
    ),
    embed_case(
        Embedding::Text("../static/also.txt"),
        Beside::LinkInside,
        Embeds::Prints("inside"),
        "a link that stays in the package is followed",
    ),
    embed_case(
        Embedding::Text("../static/../static/./page.txt"),
        Beside::Nothing,
        Embeds::Prints("inside"),
        "`..` and `.` that stay in the package",
    ),
    embed_case(
        Embedding::Text("../static/leak.txt"),
        Beside::LinkOut,
        Embeds::Refused("is outside the package"),
        "a link to a file outside the package",
    ),
    embed_case(
        Embedding::Text("../static/linked/secret.txt"),
        Beside::DirectoryOut,
        Embeds::Refused("is outside the package"),
        "a file through a link to a directory outside the package",
    ),
    embed_case(
        Embedding::Text("../../outside/secret.txt"),
        Beside::Nothing,
        Embeds::Refused("is outside the package"),
        "it climbs out of the package",
    ),
    embed_case(
        Embedding::Text("../static/absolute.txt"),
        Beside::AbsoluteInside,
        Embeds::Refused("is outside the package"),
        "a link by an absolute path, even to a file inside",
    ),
    embed_case(
        Embedding::Text("../static/pipe.txt"),
        Beside::Fifo,
        Embeds::Refused("not a regular file"),
        "a FIFO, which is not waited on",
    ),
    embed_case(
        Embedding::Bytes("../static/leak.txt"),
        Beside::LinkOut,
        Embeds::Refused("is outside the package"),
        "a link to a file outside the package",
    ),
    embed_case(
        Embedding::Include("also.txt"),
        Beside::LinkInside,
        Embeds::Prints("inside"),
        "a link that stays in the package is followed",
    ),
    embed_case(
        Embedding::Include("leak.txt"),
        Beside::LinkOut,
        Embeds::Refused("is outside the package"),
        "a link to a file outside the package",
    ),
    embed_case(
        Embedding::Include("pipe.txt"),
        Beside::Fifo,
        Embeds::Refused("not a regular file"),
        "a FIFO, which is not waited on",
    ),
];

/// What `case` left below the root of `layout` that it should not have,
/// or beside it: a disagreement with its `found`, a write's temporary file,
/// or anything but the root and `outside` in the directory they are in.
pub fn left_behind(layout: &Layout, case: &ExtractCase) -> Vec<String> {
    let mut wrong = Vec::new();
    let beside = layout.root.parent().unwrap();
    let mut names: Vec<String> = std::fs::read_dir(beside)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    if names != ["outside", "root"] {
        wrong.push(format!("{}: beside the root there is {names:?}: {}", case.name, case.why));
    }
    for &(path, expected) in case.found {
        let at = layout.root.join(path);
        // Permissions are compared only where the row gives them.
        let given = match expected {
            Found::Text(_, mode) | Found::Directory(mode) => mode,
            _ => 0,
        };
        let mode = |mode: u32| if given == 0 { String::new() } else { format!(" of mode {:o}", mode & 0o7777) };
        let got = match std::fs::symlink_metadata(&at) {
            Err(_) => "nothing".to_string(),
            Ok(found) if found.is_symlink() => format!("a link to `{}`", std::fs::read_link(&at).unwrap().display()),
            Ok(found) if found.is_dir() => format!("a directory{}", mode(found.permissions().mode())),
            Ok(found) => {
                let text = String::from_utf8_lossy(&std::fs::read(&at).unwrap()).into_owned();
                format!("a file of {text:?}{}", mode(found.permissions().mode()))
            }
        };
        let wanted = match expected {
            Found::Nothing => "nothing".to_string(),
            Found::Link(target) => format!("a link to `{target}`"),
            Found::Directory(given) => format!("a directory{}", mode(given)),
            Found::Text(text, given) => format!("a file of {text:?}{}", mode(given)),
        };
        if got != wanted {
            wrong.push(format!("{}: `{path}` is {got}, not {wanted}: {}", case.name, case.why));
        }
    }
    if !no_temporary_files(&layout.root) {
        wrong.push(format!("{}: a write left its temporary file", case.name));
    }
    wrong
}

/// Gives every directory below `directory` its owner's permissions back,
/// as a row may have closed one, so that it can be removed.
pub fn reopen(directory: &Path) {
    for entry in std::fs::read_dir(directory).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            let mode = entry.metadata().unwrap().permissions().mode();
            std::fs::set_permissions(entry.path(), std::fs::Permissions::from_mode(mode | 0o700)).unwrap();
            reopen(&entry.path());
        }
    }
}

/// Makes the root and what lies beside it in `base`, which is made.
pub fn lay_out(base: &Path) -> Layout {
    let (root, outside) = (base.join("root"), base.join("outside"));
    std::fs::create_dir_all(root.join("dir")).unwrap();
    std::fs::create_dir_all(outside.join("inner")).unwrap();
    let write = |path: PathBuf, text: &str, mode: u32| {
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    write(root.join("file.txt"), INSIDE, 0o644);
    write(root.join("dir/nested.txt"), NESTED, 0o644);
    write(root.join("dir/index.html"), INDEX, 0o644);
    // The same names outside, so that a path led there would find a file.
    write(outside.join(SECRET_NAME), SECRET, 0o640);
    write(outside.join("nested.txt"), OUTSIDE_NESTED, 0o600);
    write(outside.join("index.html"), OUTSIDE_INDEX, 0o644);
    write(outside.join("inner/nested.txt"), OUTSIDE_NESTED, 0o600);
    write(outside.join("inner/index.html"), OUTSIDE_INDEX, 0o644);
    let link = |target: &Path, name: &str| symlink(target, root.join(name)).unwrap();
    link(Path::new("file.txt"), "link-file");
    link(Path::new("dir"), "link-dir");
    link(Path::new("link-file"), "chain");
    link(Path::new("../file.txt"), "dir/deep-in");
    link(Path::new("../dir"), "dir/deep-dir");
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
/// read, nor the name a line declares, which is no call, nor a Rust
/// source's `mod tests`, whose files are the tests' own.
pub fn reaching(source: &str, reaches: impl Fn(&str) -> bool) -> Vec<(String, usize)> {
    let mut function = String::new();
    let mut found = Vec::new();
    let mut tests = false;
    for (index, line) in source.lines().enumerate() {
        match line {
            "mod tests {" => tests = true,
            "}" if tests => tests = false,
            _ => {}
        }
        let mut code = line.trim_start();
        if tests || code.starts_with("//") {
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
/// `read_link()`, `symlink_metadata()` or `try_exists()`, a function of the
/// runtime that takes such a path for its caller, `fs::replace`,
/// `make_folders` and `whole`, or an import of `std::fs` or `tokio::fs`, which would
/// hide such a call's name. A path's
/// `metadata()`, `is_file()` and `is_dir()` have the names of an open
/// file's and a metadata's, which do not, and are not told apart.
pub fn rust_reaches(code: &str) -> bool {
    called(code, "std::fs::", |rest| {
        rest.starts_with(|c: char| c.is_ascii_lowercase())
            || rest.starts_with("File::")
            || rest.starts_with("OpenOptions")
    }) || ["tokio::fs", "use std::fs", "File::open(", "File::create(", "fs::replace(", "open_ambient_dir("]
        .iter()
        .any(|name| called(code, name, |_| true))
        || ["make_folders(", "whole("].iter().any(|name| called(code, name, |rest| rest.starts_with('&')))
        || [".canonicalize()", ".exists()", ".read_dir()", ".read_link()", ".symlink_metadata()", ".try_exists()"]
            .iter()
            .any(|method| code.contains(method))
}

/// Whether a line of Tondo reaches the disk by a path: a function of
/// `std.fs`, which a lowercase name after `__fs.` is.
pub fn tondo_reaches(code: &str) -> bool {
    called(code, "__fs.", |rest| rest.starts_with(|c: char| c.is_ascii_lowercase()))
}

/// Whether a line of `std.http` reaches the disk by a path: a function of
/// `std.fs`, or a native, a payload or a function of `std.http` that opens a
/// path as it is given.
pub fn http_reaches(code: &str) -> bool {
    tondo_reaches(code)
        || [
            "httpNative.respondFile(",
            "httpNative.saveBody(",
            "httpNative.saveGiven(",
            "httpNative.uploadSave(",
            "Payload.File(",
            "Reply.file(",
        ]
        .iter()
        .any(|name| called(code, name, |_| true))
        || code.contains(".saveTo(")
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
