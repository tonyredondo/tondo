//! Standard library modules written in Tondo, which the compiler carries
//! and links into a program that imports them, as any other module of a
//! package named `std` (standard library 12.1).

use crate::diag::Diagnostics;
use crate::modules::{ModuleSource, PackageInfo};
use crate::source::SourceMap;
use crate::{ast, parser};
use std::path::Path;

/// A file of the standard library, by its path in `std/` without `.to`.
macro_rules! file {
    ($path:literal) => {
        ($path, include_str!(concat!("../std/", $path, ".to")))
    };
}

/// Each module, by its path after `std`, and its files, by their path in
/// `std/` and their source: one file of its name, or the files of its
/// directory, which form one module as a package's do (language 6.1), the
/// one of its name first, with what the module is for.
static SOURCES: &[(&str, &[(&str, &str)])] = &[
    ("serialization", &[file!("serialization")]),
    ("json", &[file!("json")]),
    ("toml", &[file!("toml")]),
    ("yaml", &[file!("yaml")]),
    ("messagepack", &[file!("messagepack")]),
    ("cbor", &[file!("cbor")]),
    (
        "protobuf",
        &[
            file!("protobuf/protobuf"),
            file!("protobuf/wire"),
            file!("protobuf/wellknown"),
            file!("protobuf/reflection"),
            file!("protobuf/json"),
        ],
    ),
    (
        "grpc",
        &[
            file!("grpc/grpc"),
            file!("grpc/server"),
            file!("grpc/connect"),
            file!("grpc/client"),
            file!("grpc/health"),
            file!("grpc/reflection"),
        ],
    ),
    ("net", &[file!("net")]),
    ("ffi", &[file!("ffi")]),
    ("regex", &[file!("regex")]),
    ("reflect", &[file!("reflect")]),
    ("prelude", &[file!("prelude")]),
    ("panics", &[file!("panics")]),
    ("math", &[file!("math"), file!("math/tensor")]),
    ("meta", &[file!("meta")]),
    ("debug", &[file!("debug")]),
    ("encoding", &[file!("encoding")]),
    ("hash", &[file!("hash")]),
    ("crypto", &[file!("crypto")]),
    ("random", &[file!("random")]),
    ("format", &[file!("format")]),
    ("uuid", &[file!("uuid")]),
    ("cpu", &[file!("cpu")]),
    ("plugin", &[file!("plugin")]),
    ("cpu.x64", &[file!("cpu/x64/instructions_x64")]),
    ("cpu.arm64", &[file!("cpu/arm64/instructions_arm64")]),
    ("os", &[file!("os")]),
    (
        "os.linux",
        &[file!("os/linux/syscall_linux"), file!("os/linux/calls_linux_x64"), file!("os/linux/calls_linux_arm64")],
    ),
    (
        "os.macos",
        &[file!("os/macos/about_macos"), file!("os/macos/calls_macos_x64"), file!("os/macos/calls_macos_arm64")],
    ),
    (
        "os.unix",
        &[
            file!("os/unix/calls_unix"),
            file!("os/unix/shared_linux_x64"),
            file!("os/unix/shared_linux_arm64"),
            file!("os/unix/shared_macos_x64"),
            file!("os/unix/shared_macos_arm64"),
        ],
    ),
    ("datetime", &[file!("datetime")]),
    ("csv", &[file!("csv")]),
    ("log", &[file!("log")]),
    (
        "http",
        &[
            file!("http/http"),
            file!("http/client"),
            file!("http/websockets"),
            file!("http/requests"),
            file!("http/replies"),
            file!("http/cookies"),
            file!("http/app"),
            file!("http/openapi"),
            file!("http/server"),
        ],
    ),
    ("executor", &[file!("executor")]),
    ("diagnostics", &[file!("diagnostics")]),
    ("profile", &[file!("profile")]),
    ("embed", &[file!("embed")]),
    ("url", &[file!("url")]),
    ("zoned", &[file!("zoned")]),
    ("timetext", &[file!("timetext")]),
    ("files", &[file!("files")]),
    ("streams", &[file!("streams")]),
    ("paths", &[file!("paths")]),
    ("texts", &[file!("texts")]),
    ("environment", &[file!("environment")]),
    ("tasks", &[file!("tasks")]),
    ("processes", &[file!("processes")]),
    ("pacing", &[file!("pacing")]),
    ("rules", &[file!("rules")]),
    ("validate", &[file!("validate")]),
    ("archive", &[file!("archive")]),
    (
        "sql",
        &[
            file!("sql/sql"),
            file!("sql/databases"),
            file!("sql/rows"),
            file!("sql/transactions"),
            file!("sql/sqlite"),
            file!("sql/wire"),
            file!("sql/postgres"),
            file!("sql/mysql"),
        ],
    ),
    ("image", &[file!("image")]),
    ("acme", &[file!("acme")]),
    ("graphql", &[file!("graphql")]),
    ("gzip", &[file!("gzip")]),
    ("zstd", &[file!("zstd")]),
    ("xml", &[file!("xml")]),
    ("template", &[file!("template")]),
    ("formats", &[file!("formats")]),
    ("shapes", &[file!("shapes")]),
    ("cli", &[file!("cli"), file!("figlet")]),
    ("mcp", &[file!("mcp")]),
    ("model", &[file!("model")]),
    ("fuzz", &[file!("fuzz")]),
];

/// The modules the compiler implements whose rest is written in Tondo,
/// and the modules that have it: their `pub` functions and types are the
/// module's own. An import of the module brings them all.
pub(crate) const COMPANIONS: &[(&str, &[&str])] = &[
    ("time", &["datetime", "zoned"]),
    ("fs", &["files"]),
    ("path", &["paths"]),
    ("io", &["streams"]),
    ("text", &["texts"]),
    ("env", &["environment"]),
    ("process", &["processes"]),
    ("sync", &["pacing"]),
];

/// The module a companion completes: `time` for `datetime`.
pub(crate) fn completed(companion: &str) -> Option<&'static str> {
    COMPANIONS.iter().find(|(_, c)| c.contains(&companion)).map(|(module, _)| *module)
}

/// The companions of a module the compiler implements.
pub(crate) fn companions(module: &str) -> &'static [&'static str] {
    COMPANIONS.iter().find(|(m, _)| *m == module).map_or(&[], |(_, c)| c)
}

/// Each file of the standard library, by its path in `std/` without
/// `.to`, and its source.
pub fn sources() -> impl Iterator<Item = (&'static str, &'static str)> {
    SOURCES.iter().flat_map(|(_, files)| files.iter().copied())
}

/// The files of a standard module written in Tondo.
pub fn files(name: &str) -> Option<&'static [(&'static str, &'static str)]> {
    SOURCES.iter().find(|(n, _)| *n == name).map(|(_, files)| *files)
}

/// The files of a standard module that a build for the target of this
/// thread has: those of a system or an architecture are of theirs alone
/// (language 6.8), as `std.os.linux`'s.
fn built_files(name: &str) -> impl Iterator<Item = &'static (&'static str, &'static str)> {
    let target = crate::driver::target();
    let belongs =
        move |(path, _): &&(&str, &str)| crate::project::belongs(Path::new(&format!("{path}.to")), Some(target));
    files(name).unwrap_or_default().iter().filter(belongs)
}

/// Whether the files of a standard module, as `os.linux`, are of some
/// systems and of some architectures (language 6.8).
pub(crate) fn targeted(name: &str) -> Option<(bool, bool)> {
    let files = files(name)?;
    let suffixes = files.iter().map(|(path, _)| crate::project::suffixes(Path::new(&format!("{path}.to"))));
    let (systems, archs) = suffixes.fold((false, false), |(s, a), (sy, ar)| (s || sy.is_some(), a || ar.is_some()));
    (systems || archs).then_some((systems, archs))
}

/// For a standard module of none of the build's files, of another system
/// or architecture: the systems it is for, or else its architectures; the
/// suffix of a file of the first; and the key of `[package]` that limits a
/// package to it.
pub(crate) fn elsewhere(path: &[&str]) -> Option<(String, &'static str, &'static str)> {
    let ["std", rest @ ..] = path else { return None };
    let name = SOURCES.iter().find(|(n, _)| n.split('.').eq(rest.iter().copied()))?.0;
    if built_files(name).next().is_some() {
        return None;
    }
    let (mut systems, mut archs): (Vec<crate::project::System>, Vec<crate::project::Arch>) = (Vec::new(), Vec::new());
    for (file, _) in files(name).unwrap_or_default() {
        let (of_systems, of_archs) = crate::project::suffixes(Path::new(&format!("{file}.to")));
        for &system in of_systems.unwrap_or_default() {
            if !systems.contains(&system) {
                systems.push(system);
            }
        }
        for &arch in of_archs.unwrap_or_default() {
            if !archs.contains(&arch) {
                archs.push(arch);
            }
        }
    }
    if systems.is_empty() {
        let shown: Vec<&str> = archs.iter().map(|a| a.name()).collect();
        return Some((shown.join(" and "), archs.first()?.name(), "architectures"));
    }
    let shown: Vec<&str> = systems.iter().map(|s| s.shown()).collect();
    Some((shown.join(" and "), systems.first()?.name(), "systems"))
}

/// The source of a file of the standard library, by its path in `std/`
/// without `.to`.
pub fn file(path: &str) -> Option<&'static str> {
    sources().find(|(p, _)| *p == path).map(|(_, text)| text)
}

/// The names of the standard modules written in Tondo.
pub fn names() -> impl Iterator<Item = &'static str> {
    SOURCES.iter().map(|(name, _)| *name)
}

/// The files of a standard module that its API shows: those a build for
/// the target of this thread has, or of a module of another system, as
/// `std.os.macos` on Linux, those of that system on this architecture, or
/// of a module of another architecture, as `std.cpu.arm64` on x64, those of
/// the first target of it.
fn shown_files(name: &str) -> Vec<&'static str> {
    let files = files(name).unwrap_or_default();
    let of = |target| -> Vec<&'static str> {
        let belongs = |path: &str| crate::project::belongs(Path::new(&format!("{path}.to")), Some(target));
        files.iter().filter(|(path, _)| belongs(path)).map(|(_, text)| *text).collect()
    };
    let here = crate::driver::target();
    let elsewhere = crate::project::Target::ALL.into_iter().filter(|target| target.arch == here.arch);
    let anywhere = crate::project::Target::ALL;
    std::iter::once(here).chain(elsewhere).chain(anywhere).map(of).find(|found| !found.is_empty()).unwrap_or_default()
}

/// The source of a standard module written in Tondo, its files one after
/// another, but those `tondo bind` writes, which `bound_text` gives.
pub fn text(name: &str) -> Option<std::borrow::Cow<'static, str>> {
    files(name)?;
    let written: Vec<&str> = shown_files(name).into_iter().filter(|text| !crate::bind::written(text)).collect();
    match written[..] {
        [text] => Some(std::borrow::Cow::Borrowed(text)),
        _ => Some(written.join("\n").into()),
    }
}

/// The files of a standard module that `tondo bind` writes, the
/// declarations of C's headers, as `std.os.linux`'s, one after another.
pub fn bound_text(name: &str) -> Option<String> {
    let bound: Vec<&str> = shown_files(name).into_iter().filter(|text| crate::bind::written(text)).collect();
    (!bound.is_empty()).then(|| bound.join("\n"))
}

/// The module written in Tondo an import brings.
pub(crate) fn source(path: &[ast::Ident]) -> Option<&'static str> {
    match path {
        [std, name] if std.name == "std" => source_named(&name.name),
        // A module inside another, as `std.os.linux`.
        [std, rest @ ..] if std.name == "std" && rest.len() > 1 => {
            source_named(&rest.iter().map(|part| part.name.as_str()).collect::<Vec<_>>().join("."))
        }
        _ => None,
    }
}

/// The module written in Tondo that `import std.<name>` brings: `std.testing`
/// brings the loop of `testing.fuzz`, and with it `std.json`, which
/// `testing.snapshot` encodes values with; and a module the compiler
/// implements, its parts in Tondo.
fn source_named(name: &str) -> Option<&'static str> {
    let name = match name {
        "testing" => "fuzz",
        name => companions(name).first().copied().unwrap_or(name),
    };
    SOURCES.iter().find(|(n, _)| *n == name).map(|(name, _)| *name)
}

/// What a file of the standard library imports of it: the path after
/// `import std.` of each of its lines that starts so, before its first
/// declaration, as the parser reads them, which debug builds check.
fn imported(text: &'static str) -> impl Iterator<Item = &'static str> {
    text.lines()
        .take_while(|line| line.trim().is_empty() || line.starts_with("//") || line.starts_with("import "))
        .filter_map(|line| line.strip_prefix("import std.")?.split_whitespace().next())
}

/// The standard modules that import `std.reflect` only to implement it for
/// their own types, as their errors: they do not ask it of the program's.
const OWN_REFLECTION: &[&str] = &[
    "acme",
    "archive",
    "crypto",
    "csv",
    "datetime",
    "encoding",
    "environment",
    "executor",
    "ffi",
    "files",
    "format",
    "gzip",
    "http",
    "image",
    "json",
    "math",
    "meta",
    "net",
    "os",
    "pacing",
    "processes",
    "regex",
    "serialization",
    "streams",
    "texts",
    "toml",
    "url",
    "uuid",
    "xml",
    "yaml",
    "zstd",
];

/// Whether the standard module `name` is `target` or imports it, directly
/// or through another standard module.
pub(crate) fn brings(name: &str, target: &str) -> bool {
    let mut pending = vec![name];
    let mut seen: Vec<&str> = Vec::new();
    while let Some(next) = pending.pop() {
        if next == target {
            return true;
        }
        if seen.contains(&next) {
            continue;
        }
        seen.push(next);
        let Some(files) = files(next) else { continue };
        for line in files.iter().flat_map(|(_, text)| text.lines()) {
            let Some(path) = line.strip_prefix("import std.") else { continue };
            let module = path.split([' ', '.']).next().unwrap_or_default();
            if module == "reflect" && OWN_REFLECTION.contains(&next) {
                continue;
            }
            pending.push(SOURCES.iter().find(|(n, _)| *n == module).map_or(module, |(n, _)| n));
        }
    }
    false
}

/// Whether a program links with standard modules written in Tondo: always,
/// for the prelude, which has the methods of the intrinsic types.
pub fn needed(_module: &ast::Module) -> bool {
    true
}

/// Adds the standard modules written in Tondo that the program imports,
/// directly or through one another, as the modules of a package `std`.
pub fn add(
    modules: &mut Vec<ModuleSource>,
    packages: &mut Vec<PackageInfo>,
    sources: &mut SourceMap,
    diags: &mut Diagnostics,
) {
    add_except(modules, packages, sources, diags, &[]);
}

/// Like `add`, without the modules `replaced` names, which the caller adds.
pub fn add_except(
    modules: &mut Vec<ModuleSource>,
    packages: &mut Vec<PackageInfo>,
    sources: &mut SourceMap,
    diags: &mut Diagnostics,
    replaced: &[&str],
) {
    let package = packages.len();
    let first = modules.len();
    let mut pending: Vec<&str> = vec!["prelude"];
    let want = |name: &'static str, pending: &mut Vec<&str>| {
        // A module replaced comes without its parts in Tondo.
        if completed(name).is_some_and(|module| replaced.contains(&module)) {
            return;
        }
        let others = completed(name).map_or(&[][..], companions);
        for name in std::iter::once(name).chain(others.iter().copied()) {
            if !pending.contains(&name) && !replaced.contains(&name) {
                pending.push(name);
            }
        }
    };
    for module in modules.iter() {
        for (file, _) in &module.files {
            for import in &file.imports {
                if let Some(name) = source(&import.path) {
                    want(name, &mut pending);
                }
            }
        }
    }
    packages.push(PackageInfo {
        name: "std".into(),
        dependencies: Default::default(),
        dev_dependencies: Default::default(),
    });
    // What each wanted module imports is wanted after it, in the order of
    // its files and their lines, known from `imported` without parsing: the
    // order rounds of parsing gave, and then one round parses all of them
    // on every core (docs/speed.md, B4).
    let mut at = 0;
    while at < pending.len() {
        let name = pending[at];
        at += 1;
        for (_, text) in built_files(name) {
            for line in imported(text) {
                if let Some(name) = source_named(line) {
                    want(name, &mut pending);
                }
            }
        }
    }
    // Each file with its own identity, `<std>/http/server.to`.
    let files: Vec<(&str, &str, &str, usize)> = pending
        .iter()
        .flat_map(|name| built_files(name).map(move |file| (*name, file)))
        .map(|(name, (path, text))| {
            let file = sources.add(Path::new(&format!("{path}.to")), text.to_string());
            sources.set_identity(file, format!("<std>/{path}.to"), format!("std.{name}"));
            (name, *path, *text, file)
        })
        .collect();
    let parsed = crate::parallel::map(&files, 1, |&(_, _, _, file)| {
        let mut found = Diagnostics::default();
        (parser::parse_file(sources.file(file), &mut found), found)
    });
    let mut parts: Vec<(&str, Vec<(ast::Module, bool)>)> = pending.iter().map(|name| (*name, Vec::new())).collect();
    for ((name, path, text, _), (parsed, mut found)) in files.into_iter().zip(parsed) {
        diags.list.append(&mut found.list);
        // The lines read for its imports are those the parser found.
        if cfg!(debug_assertions) {
            let found: Vec<String> = parsed
                .imports
                .iter()
                .filter(|import| import.path.first().is_some_and(|first| first.name == "std"))
                .map(|import| import.path[1..].iter().map(|part| part.name.as_str()).collect::<Vec<_>>().join("."))
                .collect();
            assert_eq!(found, imported(text).collect::<Vec<_>>(), "the imports of <std>/{path}.to");
        }
        if let Some((_, part)) = parts.iter_mut().find(|(n, _)| *n == name) {
            part.push((parsed, false));
        }
    }
    for (name, files) in parts {
        // None of its files is of this build's target: it is not there.
        if files.is_empty() {
            continue;
        }
        let path = std::iter::once("std").chain(name.split('.')).map(String::from).collect();
        modules.push(ModuleSource { path, package, files });
    }
    // Their enums of plain variants show their names, as the program's do.
    crate::derive::derive_display(&mut modules[first..], sources, diags);
}
