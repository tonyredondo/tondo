//! `tondo api` (toolchain 7.2): the declarations of a module with their
//! documentation and without bodies, what a reader needs to call it. A
//! module of the standard library that the compiler implements has its
//! declarations written in `std/api`.

use crate::ast;
use crate::diag::Diagnostics;
use crate::driver::Analysis;
use crate::lexer::{Tok, Token};
use crate::source::{SourceMap, Span};
use std::cell::OnceCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// The declarations of the standard modules the compiler implements.
const INTRINSIC: &[(&str, &str)] = &[
    ("collections", include_str!("../std/api/collections.to")),
    ("console", include_str!("../std/api/console.to")),
    ("env", include_str!("../std/api/env.to")),
    ("fs", include_str!("../std/api/fs.to")),
    ("io", include_str!("../std/api/io.to")),
    ("path", include_str!("../std/api/path.to")),
    ("process", include_str!("../std/api/process.to")),
    ("simd", include_str!("../std/api/simd.to")),
    ("sync", include_str!("../std/api/sync.to")),
    ("testing", include_str!("../std/api/testing.to")),
    ("text", include_str!("../std/api/text.to")),
    ("time", include_str!("../std/api/time.to")),
];

/// The methods of the intrinsic types the compiler gives, after the
/// prelude's.
static BUILTINS: &str = include_str!("../std/api/builtins.to");

/// The files of the declarations of the standard modules the compiler
/// implements, and of the intrinsic types' methods, by name, as an editor
/// opens them: `console`, `builtins`.
pub fn intrinsic_files() -> impl Iterator<Item = (&'static str, &'static str)> {
    INTRINSIC.iter().copied().chain([("builtins", BUILTINS)])
}

/// The standard modules written in Tondo that only the toolchain uses;
/// the companions of a module, as `processes` of `process`, are shown as
/// part of it.
const HIDDEN: &[&str] = &["timetext", "rules", "formats", "shapes", "fuzz", "panics"];

/// Whether a standard module written in Tondo is not one a program imports.
/// The compiler's tables have its names whole, `std.shapes.Shape`: a program
/// knows of no such module, and may have a `shapes` of its own.
pub(crate) fn hidden(name: &str) -> bool {
    HIDDEN.contains(&name) || crate::stdlib::completed(name).is_some()
}

/// The methods `std/api/builtins.to` gives `owner`, such as `String`, and
/// the operations of the numbers (language 18.9), in the order declared.
/// The checker asks at every call of one, so the text is read once.
pub fn builtin_methods(owner: &str) -> &'static [&'static str] {
    static BY_OWNER: std::sync::OnceLock<std::collections::HashMap<&'static str, Vec<&'static str>>> =
        std::sync::OnceLock::new();
    let by_owner = BY_OWNER.get_or_init(|| {
        let mut by_owner: std::collections::HashMap<&'static str, Vec<&'static str>> = Default::default();
        for line in BUILTINS.lines().chain(crate::numbers::declarations().lines()) {
            let Some(rest) = line.strip_prefix("pub fn ") else { continue };
            // `Owner.name(` or `Owner[T].name[U](`.
            let Some(end) = rest.find(['[', '.', '(']) else { continue };
            let (owner, rest) = rest.split_at(end);
            let rest = match rest.strip_prefix('[') {
                Some(generic) => match generic.find(']') {
                    Some(close) => &generic[close + 1..],
                    None => continue,
                },
                None => rest,
            };
            let Some(rest) = rest.strip_prefix('.') else { continue };
            let Some(name_end) = rest.find(['(', '[']) else { continue };
            by_owner.entry(owner).or_default().push(&rest[..name_end]);
        }
        by_owner
    });
    by_owner.get(owner).map_or(&[], Vec::as_slice)
}

/// Whether a function's declaration takes `self`, as a method of a value
/// does: `fn Array.length(self): Int`, not `fn String.fromBytes(...)`.
pub fn takes_self(declaration: &str) -> bool {
    let Some(params) = parameters(declaration) else { return false };
    let first = params.trim_start();
    let first = first.strip_prefix("mut ").or_else(|| first.strip_prefix("var ")).unwrap_or(first);
    first.strip_prefix("self").is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
}

/// Code written over several lines, on one.
pub fn one_line(code: &str) -> String {
    let mut lines = code.lines();
    let mut joined = lines.next().unwrap_or_default().trim().to_string();
    for line in lines.map(str::trim).filter(|line| !line.is_empty()) {
        // A chain goes on where it was.
        if !line.starts_with('.') {
            joined.push(' ');
        }
        joined.push_str(line);
    }
    joined.replace("( ", "(").replace(", )", ")").replace(",)", ")")
}

/// A function declaration from the `(` of its parameters on: what follows
/// its name and type parameters.
pub fn parameters(declaration: &str) -> Option<&str> {
    let mut depth = 0;
    for (at, c) in declaration.char_indices() {
        match c {
            '[' => depth += 1,
            ']' => depth -= 1,
            '(' if depth == 0 => return Some(&declaration[at + 1..]),
            _ => {}
        }
    }
    None
}

/// The declaration and documentation of a method the runtime implements,
/// as `tondo api` shows them: `pub fn Array.length(self): Int`.
pub fn builtin_doc(owner: &str, name: &str) -> Option<(String, String)> {
    let wanted = |line: &str| {
        line.strip_prefix("pub fn ").and_then(|rest| rest.strip_prefix(owner)).is_some_and(|rest| {
            let rest = rest.strip_prefix('[').map_or(rest, |g| g.find(']').map_or(g, |end| &g[end + 1..]));
            rest.strip_prefix('.')
                .is_some_and(|rest| rest.starts_with(name) && rest[name.len()..].starts_with(['(', '[']))
        })
    };
    declaration(BUILTINS, wanted).or_else(|| declaration(crate::numbers::declarations(), wanted))
}

/// The function `name` of a standard module, as `tondo api` shows it:
/// `pub fn println(text: String)` of `std.console`, and its documentation.
pub fn function_doc(module: &str, name: &str) -> Option<(String, String)> {
    let text = standard(module)?;
    declaration(&text, |line| {
        line.strip_prefix("pub fn ")
            .is_some_and(|rest| rest.starts_with(name) && rest[name.len()..].starts_with(['(', '[']))
    })
}

/// The first line of `text` that `wanted` accepts, and the `///` lines
/// above it.
fn declaration(text: &str, wanted: impl Fn(&str) -> bool) -> Option<(String, String)> {
    let lines: Vec<&str> = text.lines().collect();
    let found = lines.iter().position(|line| wanted(line))?;
    let docs: Vec<&str> = lines[..found]
        .iter()
        .rev()
        .take_while(|line| line.starts_with("///"))
        .map(|line| line.trim_start_matches("///").trim_start())
        .collect();
    let docs: Vec<&str> = docs.into_iter().rev().collect();
    Some((lines[found].to_string(), docs.join("\n")))
}

/// The names of the standard modules, as `std.name`, and `prelude`.
pub fn standard_modules() -> Vec<String> {
    let mut names: Vec<String> = INTRINSIC.iter().map(|(n, _)| format!("std.{n}")).collect();
    for name in crate::stdlib::names() {
        if name == "prelude" {
            names.push("prelude".into());
        } else if !hidden(name) {
            names.push(format!("std.{name}"));
        }
    }
    names.sort();
    names
}

/// Whether the library has a module `std.<name>` that a program may import.
pub fn of_library(name: &str) -> bool {
    INTRINSIC.iter().any(|(n, _)| *n == name) || crate::stdlib::names().any(|n| n == name && !hidden(n))
}

/// What a standard module is for, from the comment at its top: `the
/// filesystem. Operations wait without blocking a worker.`
pub fn summary(module: &str) -> Option<String> {
    let name = module.strip_prefix("std.")?;
    let source = match INTRINSIC.iter().find(|(n, _)| *n == name) {
        Some((_, text)) => std::borrow::Cow::Borrowed(*text),
        None => crate::stdlib::text(name).filter(|_| !hidden(name))?,
    };
    let lines: Vec<&str> = source.lines().map_while(|line| line.strip_prefix("// ")).collect();
    let mut text = lines.join(" ");
    // Where the specification has it is for its readers.
    while let Some(start) = text.find(" (standard library ") {
        let Some(end) = text[start..].find(')') else { break };
        text.replace_range(start..start + end + 1, "");
    }
    let text = text.strip_prefix(module)?.strip_prefix(": ")?;
    Some(text.to_string())
}

/// The example at the head of a standard module: a program, the `tondo`
/// block of the comment it starts with.
pub fn example(module: &str) -> Option<String> {
    let name = module.strip_prefix("std.")?;
    let source = match INTRINSIC.iter().find(|(n, _)| *n == name) {
        Some((_, text)) => std::borrow::Cow::Borrowed(*text),
        None => crate::stdlib::text(name).filter(|_| !hidden(name))?,
    };
    let header: Vec<&str> =
        source.lines().map_while(|line| line.strip_prefix("//").map(|l| l.strip_prefix(' ').unwrap_or(l))).collect();
    let start = header.iter().position(|line| line.trim() == "```tondo")? + 1;
    let end = start + header[start..].iter().position(|line| line.trim() == "```")?;
    Some(header[start..end].iter().map(|line| format!("{line}\n")).collect())
}

/// What `tondo api` shows above a standard module's declarations: what it
/// is for and its example, as a comment.
fn heading(module: &str) -> String {
    let Some(summary) = summary(module) else { return String::new() };
    let mut out = String::new();
    let mut line = String::from("//");
    for word in format!("{module}: {summary}").split_whitespace() {
        if line.len() + 1 + word.len() > 76 && line != "//" {
            out.push_str(&line);
            out.push('\n');
            line = String::from("//");
        }
        line.push(' ');
        line.push_str(word);
    }
    out.push_str(&line);
    out.push('\n');
    if let Some(example) = example(module) {
        out.push_str("//\n// ```tondo\n");
        for line in example.lines() {
            out.push_str(format!("// {line}").trim_end());
            out.push('\n');
        }
        out.push_str("// ```\n");
    }
    out.push('\n');
    out
}

/// One declaration of a module's API, `name`, with what belongs to it: a
/// type's methods and implementations, or a function or a method by its
/// name, as `Client`, `Client.get` or `encode`.
pub fn declared(api: &str, name: &str) -> Option<String> {
    let method = format!("{name}.");
    let implemented = format!(" for {name}");
    let shown: Vec<String> = declarations(api)
        .into_iter()
        .filter(|d| {
            let declared = d["name"].as_str().unwrap_or_default();
            let generic = declared.split('[').next().unwrap_or(declared);
            declared == name
                || generic == name
                || declared.starts_with(&method)
                || (matches!(d["kind"].as_str(), Some("impl" | "derive"))
                    && (declared.ends_with(&implemented) || declared.contains(&format!("{implemented}["))))
        })
        .map(|d| {
            let doc = d["doc"].as_str().unwrap_or_default();
            let doc: String = doc.lines().map(|line| format!("/// {line}").trim_end().to_string() + "\n").collect();
            format!("{doc}{}\n", d["declaration"].as_str().unwrap_or_default())
        })
        .collect();
    (!shown.is_empty()).then(|| shown.join("\n"))
}

/// A declaration found by `search`: its module, its name, its declaration
/// and the first sentence of its documentation.
pub struct Found {
    pub module: String,
    pub name: String,
    pub declaration: String,
    pub about: String,
}

/// The declarations of the modules given, as their APIs, whose names or
/// documentation hold every word of `query`, those named so first: what
/// `tondo api --search` shows.
///
/// When few have them all, as a search in the words of another language
/// may find, those that have the most follow, from `partial` on: the words
/// of the job, not of its name, find `String.words` for "split into words".
pub fn search<'a>(query: &str, modules: impl IntoIterator<Item = (String, &'a str)>) -> Searched {
    // The words that say what is sought, not "for", "all" or "into".
    const LITTLE: [&str; 16] =
        ["a", "an", "the", "of", "to", "in", "into", "for", "all", "with", "and", "or", "on", "by", "from", "each"];
    let mut words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    if words.iter().any(|w| !LITTLE.contains(&w.as_str())) {
        words.retain(|w| !LITTLE.contains(&w.as_str()));
    }
    // A word as it is, or without its ending: "tasks" finds "task".
    let stems: Vec<&str> = words
        .iter()
        .map(|w| {
            let stem = ["ing", "es", "ed", "s"].iter().find_map(|end| w.strip_suffix(end)).unwrap_or(w);
            if stem.len() >= 3 { stem } else { w.as_str() }
        })
        .collect();
    let mut found: Vec<((u8, usize), Found)> = Vec::new();
    for (module, api) in modules {
        for declared in declarations(api) {
            if declared["kind"] == "impl" {
                continue;
            }
            let name = declared["name"].as_str().unwrap_or_default().to_string();
            let doc = declared["doc"].as_str().unwrap_or_default();
            let (named, documented) = (name.to_lowercase(), doc.to_lowercase());
            let held = stems.iter().filter(|w| named.contains(*w) || documented.contains(*w)).count();
            let rank = if words.iter().all(|w| named == *w || named.ends_with(&format!(".{w}"))) {
                0
            } else if words.iter().all(|w| named.contains(w.as_str())) {
                1
            } else if held == words.len() {
                2
            } else if held > 0 {
                // A partial match, the more words the earlier, those named
                // with one of them first.
                3
            } else {
                continue;
            };
            let named_by = stems.iter().filter(|w| named.contains(*w)).count();
            // Those whose names hold more of the words first.
            let order = match rank {
                2 => words.len() - named_by,
                3 => words.len() * 2 - held * 2 - usize::from(named_by > 0),
                _ => 0,
            };
            let declaration = declared["declaration"].as_str().unwrap_or_default();
            let declaration = declaration.split(" {\n").next().unwrap_or(declaration);
            let declaration = declaration.lines().map(str::trim).collect::<Vec<_>>().join(" ");
            let declaration = declaration.replace("( ", "(").replace(", )", ")").replace("[ ", "[").replace(", ]", "]");
            let about = doc.replace('\n', " ");
            let about = match about.find(". ") {
                Some(end) => about[..=end].to_string(),
                None => about,
            };
            let found_here = Found { module: module.clone(), name, declaration: declaration.to_string(), about };
            found.push(((rank, order), found_here));
        }
    }
    found.sort_by(|a, b| (a.0, &a.1.module, &a.1.name).cmp(&(b.0, &b.1.module, &b.1.name)));
    let whole = found.iter().take_while(|((rank, _), _)| *rank < 3).count();
    found.truncate(if whole < FEW { whole.max(SOME) } else { whole });
    let partial = (whole < found.len()).then_some(whole);
    Searched { found: found.into_iter().map(|(_, found)| found).collect(), partial }
}

/// Fewer matches of every word than this, and those of some follow, up
/// to `SOME` in all.
const FEW: usize = 10;
const SOME: usize = 15;

/// What a search found: those with every word, then from `partial` on
/// those with some.
pub struct Searched {
    pub found: Vec<Found>,
    pub partial: Option<usize>,
}

/// The API of a standard module: `std.http`, `std.fs` or `prelude`, with
/// the declarations of C that `tondo bind` writes for one, as
/// `std.os.linux`'s, which `shown` leaves out.
pub fn standard(name: &str) -> Option<String> {
    let shown = shown(name)?;
    let Some(bound) = name.strip_prefix("std.").and_then(crate::stdlib::bound_text) else { return Some(shown) };
    // Without the comment at its top, which says how it was written.
    let rendered = render(&bound, false);
    let declarations = rendered.lines().skip_while(|line| line.is_empty() || line.starts_with("// "));
    Some(format!("{}\n\n{}\n", shown.trim_end(), declarations.collect::<Vec<_>>().join("\n").trim_end()))
}

/// What `tondo api` shows of a standard module: its API, but the
/// declarations of C that `tondo bind` writes for it, thousands of names
/// that differ by target, which `tondo api <module>.<name>` and `tondo api
/// --search` find.
pub fn shown(name: &str) -> Option<String> {
    if name == "prelude" {
        let source = crate::stdlib::text("prelude")?;
        // `Panic` is the prelude's, from a module of the toolchain: its
        // type, its method and its `Display`, in place of the alias.
        let panics = render(&crate::stdlib::text("panics")?, false);
        let panic: Vec<&str> = panics
            .trim_end()
            .split("\n\n")
            .filter(|part| {
                part.lines().any(|line| {
                    ["pub type Panic ", "pub fn Panic.", "impl Display for Panic"].iter().any(|p| line.starts_with(p))
                })
            })
            .collect();
        let prelude: Vec<String> = render(&source, false)
            .trim_end()
            .split("\n\n")
            .map(|part| match part.lines().any(|line| line.starts_with("pub alias Panic ")) {
                true => panic.join("\n\n"),
                false => part.to_string(),
            })
            .collect();
        let numbers = crate::numbers::declarations();
        return Some(format!("{}\n\n{BUILTINS}\n{numbers}", prelude.join("\n\n")));
    }
    let name = name.strip_prefix("std.")?;
    if let Some((_, text)) = INTRINSIC.iter().find(|(n, _)| *n == name) {
        // With the declarations of its parts written in Tondo.
        let mut text = text.to_string();
        for companion in crate::stdlib::companions(name) {
            let source = crate::stdlib::text(companion)?.replace(&format!("__{name}."), "");
            let rendered = render(&source, false);
            // Without the comment at its top, which says what the part is.
            let lines: Vec<&str> = rendered
                .lines()
                .skip_while(|line| line.is_empty() || (line.starts_with("//") && !line.starts_with("///")))
                .collect();
            let declarations = lines.join("\n");
            let declarations = declarations.trim_end();
            if !declarations.is_empty() {
                text = format!("{}\n\n{declarations}\n", text.trim_end());
            }
        }
        return Some(text);
    }
    let source = crate::stdlib::text(name).filter(|_| !hidden(name))?;
    Some(format!("{}{}", heading(&format!("std.{name}")), render(&source, false)))
}

/// Said when a program with errors shows its API.
pub const PARTIAL: &str = "the program has errors, which `tondo check` shows, so what its functions need of `Send` and `Share` without saying it is not all here";

/// The files of a project, or one of their own, as `tondo api` shows them:
/// what a function's body needs of its type parameters is part of its
/// signature (language 16.13), so it is written there as if the source did.
pub struct Files {
    root: PathBuf,
    /// The text of each file that needs something written, once one is asked
    /// for, and whether all of the program could be checked.
    bounded: OnceCell<(HashMap<PathBuf, String>, bool)>,
}

impl Files {
    pub fn of(root: &Path) -> Files {
        Files { root: root.to_path_buf(), bounded: OnceCell::new() }
    }

    /// The text of the file at `path`.
    pub fn text(&self, path: &Path) -> Result<String, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        // Only a function with type parameters has anything to find.
        let generic =
            |line: &str| line.split_once("fn ").is_some_and(|(_, f)| f.split('(').next().unwrap().contains('['));
        if !text.lines().any(generic) {
            return Ok(text);
        }
        let (bounded, _) = self.bounded.get_or_init(|| self.check());
        let shown = path.canonicalize().ok().and_then(|path| bounded.get(&path).cloned());
        Ok(shown.unwrap_or(text))
    }

    /// Whether what the bodies need could be found: a program with errors
    /// is not checked whole.
    pub fn whole(&self) -> bool {
        self.bounded.get().is_none_or(|(_, whole)| *whole)
    }

    fn check(&self) -> (HashMap<PathBuf, String>, bool) {
        let Ok(root) = self.root.canonicalize() else { return Default::default() };
        // A file of a project is checked with it; another, on its own.
        let project = if root.is_file() { crate::lsp::root_of(&root).0 } else { root.clone() };
        let holds = |analysis: &Analysis| root.is_dir() || analysis.sources.files().any(|file| same(&file.path, &root));
        let analyzed = |path: &Path| crate::driver::analyze_for_editor(path, false, HashMap::new()).ok();
        let Some(analysis) = analyzed(&project).filter(holds).or_else(|| analyzed(&root)) else {
            return Default::default();
        };
        let Some(index) = &analysis.index else { return Default::default() };
        let bounded = analysis.sources.files().filter_map(|file| {
            let span = Span::new(file.base, file.base + file.text.len() as u32);
            let text = index.bounded(file, span);
            (text != file.text).then(|| Some((file.path.canonicalize().ok()?, text))).flatten()
        });
        (bounded.collect(), !analysis.diags.has_errors())
    }
}

fn same(path: &Path, canonical: &Path) -> bool {
    path.canonicalize().is_ok_and(|path| path == canonical)
}

/// The declarations of a module's source: the public ones, or every one
/// with `private`. A module's imports under another name read as the
/// module's own name: `io.Reader`, not `__io.Reader`.
pub fn render(source: &str, private: bool) -> String {
    let shown: Vec<String> = render_each(source, private).into_iter().map(|shown| shown.text).collect();
    if shown.is_empty() { String::new() } else { shown.join("\n\n") + "\n" }
}

/// A declaration as `render` shows it, which of the file's it is, and what
/// `tondo api --diff` compares of its text.
pub struct Shown {
    pub text: String,
    pub item: usize,
    pub contract: Contract,
}

/// A declaration without its comments and with no regard to its lines: the
/// tokens of what it asks of who uses it, where `MAY` stands for what one may
/// leave out, and the values it has there. The tokens name no more than the
/// text does: they are compared only where `crate::apimodel` has nothing.
#[derive(PartialEq)]
pub struct Contract {
    tokens: Vec<String>,
    pub values: Vec<Vec<String>>,
}

/// What stands in a contract for a default, for the body of a trait's method
/// and for the default that each private field of a record has: who uses the
/// declaration may leave out the argument, the field or the method.
const MAY: &str = "may leave out";

impl Contract {
    /// Whether who uses `old` may not compile with this one: it is another,
    /// but for what one may leave out now and could not before.
    pub fn breaks(&self, old: &Contract) -> bool {
        let mut old = old.tokens.iter().peekable();
        for token in &self.tokens {
            if old.next_if_eq(&token).is_none() && token != MAY {
                return true;
            }
        }
        old.next().is_some()
    }

    fn extend(&mut self, other: Contract) {
        self.tokens.extend(other.tokens);
        self.values.extend(other.values);
    }
}

pub fn render_each(source: &str, private: bool) -> Vec<Shown> {
    let mut sources = SourceMap::default();
    let original = sources.add(Path::new("api.to"), source.to_string());
    let text = crate::fmt::format(sources.file(original), &mut Diagnostics::default()).unwrap_or(source.to_string());
    let id = sources.add(Path::new("api.to"), text.clone());
    let file = sources.file(id);
    let mut diags = Diagnostics::default();
    let module = crate::parser::parse_file(file, &mut diags);
    let (tokens, comments) = crate::lexer::lex_with_comments(file, None, &mut Diagnostics::default());
    let base = file.base;
    let slice = |span: Span| text[(span.start - base) as usize..(span.end - base) as usize].to_string();
    // The documentation between two offsets: `///` lines, as written.
    let docs = |from: u32, to: u32, indent: &str| -> String {
        comments
            .iter()
            .filter(|c| c.start >= from && c.end <= to)
            .map(|c| slice(*c))
            .filter(|c| c.starts_with("///"))
            .map(|c| format!("{indent}{}\n", c.trim_end()))
            .collect()
    };
    let header = |f: &ast::FnDecl| match &f.body {
        Some(body) => text[(f.span.start - base) as usize..(body.span.start - base) as usize].trim_end().to_string(),
        None => slice(f.span),
    };
    // Up to the `{` that opens a body.
    let opening = |span: Span| {
        let start = (span.start - base) as usize;
        let open = text[start..].find('{').map_or(start, |o| start + o);
        (text[start..open].trim_end().to_string(), open as u32 + base)
    };
    let aliases: Vec<(&str, &str)> = module
        .imports
        .iter()
        .filter_map(|import| Some((import.alias.as_ref()?.name.as_str(), import)))
        .filter_map(|(alias, import)| Some((alias, import.path.last()?.name.as_str(), import)))
        .filter(|(alias, name, import)| alias != name && !import.path.iter().any(|p| p.name == "internal"))
        .map(|(alias, name, _)| (alias, name))
        .collect();
    // The tokens of a part of the text, but for the comma that ends a list
    // written in several lines.
    let words = |span: Span| -> Vec<String> {
        let end = tokens.partition_point(|token| token.span.start < span.end);
        let within: Vec<&Token> = tokens[tokens.partition_point(|token| token.span.start < span.start)..end]
            .iter()
            .filter(|token| token.tok != Tok::Newline)
            .collect();
        let next = |at: usize| within.get(at + 1).map(|token| &token.tok);
        let closes = |at: usize| matches!(next(at), Some(Tok::RParen | Tok::RBracket | Tok::RBrace));
        let kept = within.iter().enumerate().filter(|(at, token)| token.tok != Tok::Comma || !closes(*at));
        kept.map(|(at, token)| {
            let word = slice(token.span);
            let alias = aliases.iter().find(|(alias, _)| *alias == word && next(at) == Some(&Tok::Dot));
            alias.map_or(word, |(_, name)| name.to_string())
        })
        .collect()
    };
    // The contract of a part of the text, with the values between a type and
    // the end of what follows its `=`.
    let contracted = |span: Span, values: &[Span]| {
        let mut found = Contract { tokens: Vec::new(), values: Vec::new() };
        let mut from = span.start;
        for value in values {
            found.tokens.extend(words(Span { start: from, end: value.start }));
            found.tokens.push(MAY.into());
            found.values.push(words(*value));
            from = value.end;
        }
        found.tokens.extend(words(Span { start: from, end: span.end }));
        found
    };
    let value = |ty: &ast::TypeExpr, value: &ast::Expr| Span { start: ty.span.end, end: value.span.end };
    let of_field = |field: &ast::FieldDecl| field.default.as_ref().map(|default| value(&field.ty, default));
    let of_params = |f: &ast::FnDecl| -> Vec<Span> {
        f.params.iter().filter_map(|param| Some(value(param.ty.as_ref()?, param.default.as_ref()?))).collect()
    };
    let head =
        |f: &ast::FnDecl| Span { start: f.span.start, end: f.body.as_ref().map_or(f.span.end, |b| b.span.start) };
    // An implementation for a type the module keeps to itself is its own too.
    let hidden: Vec<&str> = module
        .items
        .iter()
        .filter_map(|item| match item {
            ast::Item::Type(t) if !t.public => Some(t.name.name.as_str()),
            ast::Item::Enum(e) if !e.public => Some(e.name.name.as_str()),
            _ => None,
        })
        .collect();
    let mut out: Vec<Shown> = Vec::new();
    let mut previous = base;
    for (index, item) in module.items.iter().enumerate() {
        let (public, span) = match item {
            ast::Item::Fn(f) => (f.public, f.span),
            ast::Item::Type(t) => (t.public, t.span),
            ast::Item::Enum(e) => (e.public, e.span),
            ast::Item::Trait(t) => (t.public, t.span),
            ast::Item::Alias(a) => (a.public, a.span),
            ast::Item::Const(c) => (c.public, c.span),
            ast::Item::Impl(i) => {
                let own = matches!(&i.target.kind, ast::TypeKind::Path { segments, .. } if segments.len() == 1 && hidden.contains(&segments[0].name.as_str()));
                (!own, i.span)
            }
            ast::Item::Derive(d) => (true, d.span),
            ast::Item::Test(t) => (false, t.span()),
        };
        let documented = docs(previous, span.start, "");
        previous = span.end;
        if (!public && !private) || matches!(item, ast::Item::Test(_)) {
            continue;
        }
        let (declaration, contract) = match item {
            ast::Item::Fn(f) => (header(f), contracted(head(f), &of_params(f))),
            ast::Item::Type(t) => match &t.body {
                ast::TypeBody::Record(fields) if !private && fields.iter().any(|f| f.private) => {
                    let (head, open) = opening(t.span);
                    let mut contract = contracted(Span { start: t.span.start, end: open + 1 }, &[]);
                    let mut lines = vec![format!("{head} {{")];
                    let mut from = open;
                    for field in fields {
                        let value = of_field(field);
                        let end = value.map_or(field.ty.span.end, |value| value.end);
                        if !field.private {
                            let annotated =
                                field.annotations.iter().map(|a| a.span).chain(field.uses.iter().map(|u| u.span));
                            let start = annotated.map(|span| span.start).fold(field.name.span.start, u32::min);
                            let span = Span { start, end };
                            lines.push(format!("{}    {}", docs(from, field.name.span.start, "    "), slice(span)));
                            contract.extend(contracted(span, &Vec::from_iter(value)));
                        }
                        from = end;
                    }
                    // Another module may write the record as a literal while
                    // every field that it cannot name has a value.
                    let mut hidden = Contract { tokens: vec!["priv".into()], values: Vec::new() };
                    if fields.iter().all(|f| !f.private || f.default.is_some()) {
                        lines.push("    // private fields, each with a default".into());
                        hidden.tokens.push(MAY.into());
                    } else {
                        lines.push("    // private fields".into());
                    }
                    contract.extend(hidden);
                    lines.push("}".into());
                    (lines.join("\n"), contract)
                }
                ast::TypeBody::Record(fields) => {
                    (slice(t.span), contracted(t.span, &fields.iter().filter_map(of_field).collect::<Vec<_>>()))
                }
                _ => (slice(t.span), contracted(t.span, &[])),
            },
            ast::Item::Trait(t) => {
                let (head_text, open) = opening(t.span);
                let mut contract = contracted(Span { start: t.span.start, end: open + 1 }, &[]);
                let mut from = open;
                let mut methods = Vec::new();
                for method in &t.methods {
                    let docs = docs(from, method.span.start, "    ");
                    // An `impl` may leave out a method that has a body.
                    let body = if method.body.is_some() { " { ... }" } else { "" };
                    methods.push(format!("{docs}    {}{body}", header(method)));
                    contract.extend(contracted(head(method), &of_params(method)));
                    contract.tokens.extend(method.body.as_ref().map(|_| MAY.to_string()));
                    from = method.span.end;
                }
                (format!("{head_text} {{\n{}\n}}", methods.join("\n\n")), contract)
            }
            ast::Item::Impl(i) => {
                let (head, open) = opening(i.span);
                (head, contracted(Span { start: i.span.start, end: open }, &[]))
            }
            // A public constant says its type, so its value is no part of
            // what compiles.
            ast::Item::Const(c) => {
                (slice(span), contracted(span, &Vec::from_iter(c.ty.as_ref().map(|ty| value(ty, &c.value)))))
            }
            _ => (slice(span), contracted(span, &[])),
        };
        let mut text = format!("{documented}{declaration}");
        for (alias, name) in &aliases {
            text = renamed(&text, alias, name);
        }
        out.push(Shown { text, item: index, contract });
    }
    out
}

/// `alias.` as `name.` where `alias` is a whole word.
fn renamed(text: &str, alias: &str, name: &str) -> String {
    let pattern = format!("{alias}.");
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(&pattern) {
        let whole = rest[..at].chars().next_back().is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
        out.push_str(&rest[..at]);
        out.push_str(if whole { name } else { alias });
        out.push('.');
        rest = &rest[at + pattern.len()..];
    }
    out.push_str(rest);
    out
}

/// The declarations of what `render` shows, as `tondo api --json` gives
/// them: each one's kind, name, text and documentation.
pub fn declarations(text: &str) -> Vec<serde_json::Value> {
    // Blocks end at a blank line outside braces, those of the code: one in
    // a text or in a comment opens nothing.
    let mut sources = SourceMap::default();
    let id = sources.add(Path::new("api.to"), text.to_string());
    let file = sources.file(id);
    let mut braces = crate::lexer::lex(file, None, &mut Diagnostics::default()).into_iter().filter_map(|token| {
        let depth = match token.tok {
            Tok::LBrace => 1,
            Tok::RBrace => -1,
            _ => return None,
        };
        Some(((token.span.start - file.base) as usize, depth))
    });
    let mut braces = braces.by_ref().peekable();
    let mut blocks: Vec<Vec<&str>> = vec![Vec::new()];
    let (mut depth, mut end) = (0i32, 0);
    for line in text.split_inclusive('\n') {
        end += line.len();
        let line = line.trim_end_matches(['\n', '\r']);
        if line.trim().is_empty() && depth == 0 {
            blocks.push(Vec::new());
            continue;
        }
        while let Some((_, change)) = braces.next_if(|(at, _)| *at < end) {
            depth += change;
        }
        blocks.last_mut().unwrap().push(line);
    }
    let mut found = Vec::new();
    for block in blocks {
        let doc: Vec<&str> = block
            .iter()
            .take_while(|line| line.starts_with("///"))
            .map(|line| line.trim_start_matches("///").strip_prefix(' ').unwrap_or(&line[3..]))
            .collect();
        let code = block[doc.len()..].join("\n");
        // A comment alone, as a module's header, declares nothing.
        let Some(first) = code.lines().next().filter(|line| !line.starts_with("//")) else { continue };
        let mut head = first.trim_end_matches(" {");
        for word in ["pub ", "unsafe ", "extern "] {
            head = head.strip_prefix(word).unwrap_or(head);
        }
        let kind = head.split(|c: char| !c.is_ascii_alphabetic()).next().unwrap_or(head);
        let rest = &head[kind.len()..];
        let name = match kind {
            "impl" | "derive" => skip_brackets(rest).trim().to_string(),
            "fn" => without_brackets(rest.trim().split('(').next().unwrap_or(rest)),
            _ => rest.trim().split(['[', ':', '=', ' ']).next().unwrap_or(rest).to_string(),
        };
        found.push(serde_json::json!({ "kind": kind, "name": name, "declaration": code, "doc": doc.join("\n") }));
    }
    found
}

/// A function's name without its type parameters: `Option.map` for
/// `Option[T].map[U]`.
fn without_brackets(text: &str) -> String {
    let mut depth = 0;
    text.chars()
        .filter(|&c| {
            match c {
                '[' => depth += 1,
                ']' => depth -= 1,
                _ => return depth == 0,
            }
            false
        })
        .collect()
}

/// The text after a leading `[...]`, as the parameters of a generic `impl`.
fn skip_brackets(text: &str) -> &str {
    if !text.starts_with('[') {
        return text;
    }
    let mut depth = 0;
    for (index, c) in text.char_indices() {
        match c {
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    return &text[index + 1..];
                }
            }
            _ => {}
        }
    }
    text
}

/// A public declaration of a standard module other than the prelude: its
/// name, its module, its kind and the first line of its declaration.
pub struct Declared {
    pub name: String,
    pub module: String,
    pub kind: String,
    pub head: String,
}

/// What the standard modules declare that a program names once it imports
/// them, gathered once: not C's, of `tondo bind`, which a program asks of
/// its module by name.
pub fn standard_declarations() -> &'static [Declared] {
    static FOUND: std::sync::OnceLock<Vec<Declared>> = std::sync::OnceLock::new();
    FOUND.get_or_init(|| {
        let mut found = Vec::new();
        for module in standard_modules().into_iter().filter(|m| m != "prelude") {
            let Some(text) = shown(&module) else { continue };
            for declaration in declarations(&text) {
                let kind = declaration["kind"].as_str().unwrap_or_default();
                let name = declaration["name"].as_str().unwrap_or_default();
                let named =
                    matches!(kind, "fn" | "type" | "enum" | "trait" | "alias" | "const" | "context" | "annotation");
                if !named || name.is_empty() || name.contains('.') {
                    continue;
                }
                let head = declaration["declaration"].as_str().unwrap_or_default().lines().next().unwrap_or_default();
                found.push(Declared {
                    name: name.to_string(),
                    module: module.clone(),
                    kind: kind.to_string(),
                    head: head.trim_end_matches(" {").to_string(),
                });
            }
        }
        found
    })
}

/// The standard modules that declare `name`: `std.uuid` for `Uuid`.
pub fn declaring(name: &str) -> Vec<String> {
    standard_declarations().iter().filter(|d| d.name == name).map(|d| d.module.clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every public declaration of the standard library says what it does,
    /// which `tondo api` and an editor's completion show; but C's, which
    /// `tondo bind` writes.
    #[test]
    fn every_standard_declaration_is_documented() {
        let mut missing = Vec::new();
        for module in standard_modules() {
            let text = shown(&module).expect("a standard module");
            for declared in declarations(&text) {
                let kind = declared["kind"].as_str().unwrap_or_default();
                let documented = !declared["doc"].as_str().unwrap_or_default().is_empty();
                if matches!(kind, "fn" | "type" | "enum" | "trait" | "const" | "alias") && !documented {
                    missing.push(format!("{module}: {}", declared["name"]));
                }
            }
        }
        assert!(missing.is_empty(), "write a `///` line above each of these:\n{}", missing.join("\n"));
    }
}
