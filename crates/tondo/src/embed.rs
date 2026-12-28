//! `std.embed` (standard library 14.27): files of the package that a program
//! keeps in its executable, read when it compiles. The checker reads them for
//! `embed.text`, `embed.bytes` and `embed.files`; the build's inputs,
//! `--watch` and `tondo graph` find them in the sources without compiling.

use crate::confined::Root;
use crate::deps::PackageFile;
use crate::lexer::{Kw, Tok, Token};
use crate::source::SourceMap;
use cap_std::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

/// What a call of `std.embed` reads.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Text,
    Bytes,
    Files,
}

impl Kind {
    pub fn of(name: &str) -> Option<Kind> {
        match name {
            "text" => Some(Kind::Text),
            "bytes" => Some(Kind::Bytes),
            "files" => Some(Kind::Files),
            _ => None,
        }
    }
}

/// What a call reads: a file's text or bytes, or the files under a
/// directory by their paths under it.
pub enum Read {
    Text(String),
    Bytes(Vec<u8>),
    Files(Vec<(String, Vec<u8>)>),
}

/// Reads what `embed.<kind>(written)` names from the file `source`, or says
/// why it cannot and what to write: below the package, never through a link
/// out of it.
pub fn read(source: &Path, written: &str, kind: Kind) -> Result<Read, String> {
    let target = resolve(source, written)?;
    let cannot = |file: &PackageFile, e: std::io::Error| format!("cannot read `{}`: {e}", shown(file));
    match kind {
        Kind::Files if !directory(&target) => Err(format!(
            "`{written}` is a file: `embed.bytes(\"{written}\")` or `embed.text(\"{written}\")` reads it, and `embed.files` a directory"
        )),
        Kind::Files => {
            let mut files = Vec::new();
            for (name, file) in walk(&target)? {
                let bytes = file.read().map_err(|e| cannot(&file, e))?;
                files.push((name, bytes));
            }
            Ok(Read::Files(files))
        }
        _ if directory(&target) => {
            Err(format!("`{written}` is a directory: `embed.files(\"{written}\")` reads the files in it"))
        }
        Kind::Bytes => target.read().map(Read::Bytes).map_err(|e| cannot(&target, e)),
        Kind::Text => {
            let bytes = target.read().map_err(|e| cannot(&target, e))?;
            String::from_utf8(bytes)
                .map(Read::Text)
                .map_err(|_| format!("`{written}` is not UTF-8 text: `embed.bytes(\"{written}\")` gives its bytes"))
        }
    }
}

/// The file or directory a path written in `source` names: relative to the
/// directory of `source`, with `/`, and inside its package, given by its
/// name below the package, with no link on the way, to be read below it.
pub fn resolve(source: &Path, written: &str) -> Result<PackageFile, String> {
    if written.is_empty() || written.starts_with('/') || written.contains('\\') {
        return Err(format!(
            "`{written}` is not a path relative to this file: write it from the file's directory with `/`, as `\"static/index.html\"`"
        ));
    }
    let (root, here) = package(source);
    let outside = || {
        format!(
            "`{written}` is outside the package in `{}`: a program embeds the files of its own package, and follows a link in it only when the link is relative and stays inside",
            root.display()
        )
    };
    // What is there, reached below the package: a link that leaves it, or
    // one by an absolute path, is not followed.
    match Root::open(&root).and_then(|below| below.resolve(&join(&here, written))) {
        Err(e) if crate::confined::left(&e) => return Err(outside()),
        Err(_) => return Err(missing(&root, &here, written)),
        Ok(_) => {}
    }
    // Its name below the package with no link on the way, which its reads,
    // the build's inputs and the templates that include it know it by.
    let found = root.join(&here).join(written).canonicalize().map_err(|_| missing(&root, &here, written))?;
    let name = found.strip_prefix(&root).map_err(|_| outside())?;
    let name = name.to_str().ok_or_else(|| format!("`{written}` leads to a name that is not UTF-8 text"))?;
    Ok(PackageFile { dir: root.clone(), name: name.to_string() })
}

/// Why there is no `written` next to a file in the directory `here` of the
/// package at `root`: the deepest directory of the path there is below the
/// package, and what it has.
fn missing(root: &Path, here: &str, written: &str) -> String {
    let below = Root::open(root);
    let is_directory = |name: &str| below.as_ref().is_ok_and(|below| below.resolve(name).is_ok_and(|m| m.is_dir()));
    let mut there = here.to_string();
    for part in written.split('/') {
        let next = join(&there, part);
        if !is_directory(&next) {
            break;
        }
        there = next;
    }
    let mut names: Vec<String> = below
        .as_ref()
        .ok()
        .and_then(|below| below.names(&there).ok())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|name| {
            let name = name.into_string().ok()?;
            let slash = if is_directory(&join(&there, &name)) { "/" } else { "" };
            (!name.starts_with('.')).then(|| format!("`{name}{slash}`"))
        })
        .collect();
    names.sort();
    let has = match names.len() {
        0 => "nothing".to_string(),
        1..=12 => names.join(", "),
        n => format!("{} and {} more", names[..12].join(", "), n - 12),
    };
    // Shown as the package names it, through the directories just found
    // below it.
    let place = root.join(&there).canonicalize().ok().and_then(|place| {
        let place = place.strip_prefix(root).ok()?.to_str()?.to_string();
        Some(PackageFile { dir: root.to_path_buf(), name: place })
    });
    let place = place.map_or_else(|| there.clone(), |place| shown(&place));
    format!("there is no `{written}` next to this file: `{place}` has {has}")
}

/// `name` below the directory named `dir`, both relative to a package.
fn join(dir: &str, name: &str) -> String {
    match dir {
        "" => name.to_string(),
        dir => format!("{dir}/{name}"),
    }
}

/// Whether `file` is a directory, following the links in it while they
/// stay in its package.
fn directory(file: &PackageFile) -> bool {
    Root::open(&file.dir).and_then(|root| root.resolve(&file.name)).is_ok_and(|m| m.is_dir())
}

/// The directory of the package a source file is in, the nearest one up
/// with `tondo.toml` or `src/main.to`, or the file's own; and the file's
/// directory below it, empty when it is the same.
fn package(source: &Path) -> (PathBuf, String) {
    let source = source.canonicalize().unwrap_or_else(|_| source.to_path_buf());
    let ancestors = || source.ancestors().skip(1);
    let root = ancestors()
        .find(|dir| dir.join("tondo.toml").is_file())
        .or_else(|| ancestors().find(|dir| dir.join("src").join("main.to").is_file()))
        .or_else(|| source.parent())
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let here = source.parent().and_then(|dir| dir.strip_prefix(&root).ok()?.to_str().map(str::to_string));
    // A file that is not there, as one an editor has not saved, is named
    // as given: its package's directory, by the name a file there leads to.
    let root = root.canonicalize().unwrap_or(root);
    (root, here.unwrap_or_default())
}

/// A file as the package names it: relative to its directory, or the
/// directory's own name for the directory itself.
fn shown(file: &PackageFile) -> String {
    match file.name.as_str() {
        "" => file.dir.file_name().map_or_else(|| ".".to_string(), |name| name.to_string_lossy().into_owned()),
        name => name.to_string(),
    }
}

/// The files under the directory `top`, by their paths under it with `/`,
/// in order, but those whose name, or a directory's on the way, starts with
/// `.`: a link is followed when it is relative and stays in the package,
/// and one that does not is an error, as is one that leads back to a
/// directory it is in, whose files would have no end.
fn walk(top: &PackageFile) -> Result<Vec<(String, PackageFile)>, String> {
    /// `way` is each directory from the top to `at`, by its device and its
    /// number, with its name.
    fn visit(
        root: &Root,
        top: &PackageFile,
        at: &str,
        prefix: &str,
        way: &mut Vec<((u64, u64), String)>,
        out: &mut Vec<(String, PackageFile)>,
    ) -> Result<(), String> {
        let Ok(names) = root.names(at) else { return Ok(()) };
        for name in names {
            let Ok(name) = name.into_string() else { continue };
            if name.starts_with('.') {
                continue;
            }
            let path = join(at, &name);
            match root.resolve(&path) {
                Ok(entry) if entry.is_dir() => {
                    let id = (entry.dev(), entry.ino());
                    if let Some((_, back)) = way.iter().find(|(on_the_way, _)| *on_the_way == id) {
                        // The link may lead above it, and this be on the way
                        // down again.
                        let linked = |path: &&str| root.entry(path).is_ok_and(|entry| entry.is_symlink());
                        let on_the_way = way.iter().rev().map(|(_, at)| at.as_str());
                        let link = std::iter::once(path.as_str()).chain(on_the_way).find(linked).unwrap_or(&path);
                        return Err(format!(
                            "`{link}` leads back to `{back}`, a directory it is in, so its files would have no end: take the link out of `{}`",
                            shown(top)
                        ));
                    }
                    way.push((id, path.clone()));
                    visit(root, top, &path, &format!("{prefix}{name}/"), way, out)?;
                    way.pop();
                }
                Ok(entry) if entry.is_file() => {
                    out.push((format!("{prefix}{name}"), PackageFile { dir: top.dir.clone(), name: path }))
                }
                Err(e) if crate::confined::left(&e) => {
                    return Err(format!(
                        "`{path}` leads outside the package, and a program embeds the files of its own package and follows a link in it only when the link is relative and stays inside: copy what it names into the package, or take the link out of `{}`",
                        shown(top)
                    ));
                }
                _ => {}
            }
        }
        Ok(())
    }
    let root = Root::open(&top.dir).map_err(|e| format!("cannot read `{}`: {e}", shown(top)))?;
    let first = root.resolve(&top.name).map_err(|e| format!("cannot read `{}`: {e}", shown(top)))?;
    let mut way = vec![((first.dev(), first.ino()), shown(top))];
    let mut out = Vec::new();
    visit(&root, top, &top.name, "", &mut way, &mut out)?;
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

/// The calls of `std.embed` in a source file whose path is a literal: what
/// each reads, its path as written and its line, from one.
pub fn calls(path: &Path, text: &str) -> Vec<(Kind, String, usize)> {
    // Most files embed nothing, and this reads every file of a build.
    if !text.contains("embed") {
        return Vec::new();
    }
    let mut sources = SourceMap::default();
    let file = sources.add(path, text.to_string());
    let file = sources.file(file);
    let all = crate::lexer::lex_within(file);
    // The names the file imports `std.embed` under.
    let mut aliases = Vec::new();
    for (at, _) in all[0].iter().enumerate().filter(|(_, one)| one.tok == Tok::Kw(Kw::Import)) {
        let ident = |at: usize| match all[0].get(at).map(|token| &token.tok) {
            Some(Tok::Ident(name)) => Some(name.as_str()),
            _ => None,
        };
        if ident(at + 1) == Some("std") && ident(at + 3) == Some("embed") {
            let renamed = all[0].get(at + 4).is_some_and(|token| token.tok == Tok::Kw(Kw::As));
            aliases.extend(if renamed { ident(at + 5) } else { Some("embed") });
        }
    }
    let mut found = Vec::new();
    for tokens in &all {
        for (at, window) in tokens.windows(4).enumerate() {
            let [Tok::Ident(module), Tok::Dot, Tok::Ident(name), Tok::LParen] = [0, 1, 2, 3].map(|n| &window[n].tok)
            else {
                continue;
            };
            let Some(kind) = Kind::of(name).filter(|_| aliases.contains(&module.as_str())) else { continue };
            // The path may have its parameter's name and be in parentheses.
            let value = crate::lexer::past_name(tokens, at + 4);
            let path = tokens[value..].iter().find(|token| token.tok != Tok::LParen);
            if let Some(Token { tok: Tok::Str(parts), span }) = path
                && let Some(written) = crate::lexer::whole_text(parts)
            {
                found.push((span.start, kind, written));
            }
        }
    }
    // As they are written, those within a text among the others.
    found.sort_by_key(|&(at, ..)| at);
    found.into_iter().map(|(at, kind, written)| (kind, written, file.line_col(at).0)).collect()
}

/// The files a source file embeds, that a build reads: each it names, and
/// those under each directory it names, by their names below the package.
pub fn inputs(path: &Path, text: &str) -> Vec<PackageFile> {
    let mut out = Vec::new();
    for (_, written, _) in calls(path, text) {
        match resolve(path, &written) {
            Ok(found) if directory(&found) => {
                out.extend(walk(&found).unwrap_or_default().into_iter().map(|(_, file)| file))
            }
            Ok(found) => out.push(found),
            Err(_) => {}
        }
    }
    out
}
