//! Source files and spans.
//!
//! Every file occupies its own range of one global offset space, so a `Span`
//! is two `u32`s and still identifies its file.

use std::path::{Path, PathBuf};

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Span {
    pub start: u32,
    pub end: u32,
}

impl Span {
    pub fn new(start: u32, end: u32) -> Span {
        Span { start, end }
    }

    pub fn to(self, other: Span) -> Span {
        Span::new(self.start.min(other.start), self.end.max(other.end))
    }
}

pub struct SourceFile {
    pub name: String,
    pub path: PathBuf,
    /// The canonical logical path and module of the file (22.6).
    pub logical: String,
    pub module: String,
    pub text: String,
    pub base: u32,
    /// The project's own code, which coverage counts (testing 10.3): not
    /// its tests, dependencies or the standard library.
    pub own: bool,
    /// A dependency's code, which the search of `--fuzz` counts too
    /// (testing 10.6).
    pub dependency: bool,
    line_starts: Vec<u32>,
}

/// Where a file with no import has its first: past the `#!` line, what a script
/// declares in its header, the module's documentation, and the comment that
/// opens the file, if a blank line sets it apart from the code.
pub fn first_import(text: &str) -> usize {
    let (mut place, mut offset) = (0, 0);
    // Whether a blank line here goes before the import, and whether the
    // comment that opens the file was met.
    let (mut before, mut opened) = (false, false);
    for (index, line) in text.split_inclusive('\n').enumerate().take_while(|(_, line)| line.ends_with('\n')) {
        offset += line.len();
        let line = line.trim();
        let header = index == 0 && line.starts_with("#!")
            || line.starts_with("//!")
            || crate::deps::directive(line).is_some_and(|(word, _)| word != "allow");
        if header {
            (place, before) = (offset, true);
        } else if line.starts_with("//") {
            (before, opened) = (before || !opened, true);
        } else if !line.is_empty() {
            break;
        } else if before {
            (place, before) = (offset, false);
        }
    }
    place
}

impl SourceFile {
    /// Whether it imports the module `path`.
    pub fn imports(&self, path: &str) -> bool {
        self.text
            .lines()
            .any(|line| line.strip_prefix("import ").and_then(|w| w.split_whitespace().next()) == Some(path))
    }

    /// The name it gives the module `path`: its alias, or its last segment.
    pub fn imported_as(&self, path: &str) -> String {
        let alias = self.text.lines().find_map(|line| {
            let mut words = line.strip_prefix("import ")?.split_whitespace();
            (words.next()? == path).then(|| (words.next() == Some("as")).then(|| words.next()).flatten()).flatten()
        });
        alias.map(str::to_string).unwrap_or_else(|| path.rsplit('.').next().unwrap_or(path).to_string())
    }

    /// Where an import of `path` goes: among those it has, or where its first
    /// one goes.
    pub fn import_place(&self, path: &str) -> Span {
        let mut place = None;
        let mut offset = 0;
        for line in self.text.split_inclusive('\n') {
            if let Some(written) = line.strip_prefix("import ") {
                if written.trim() > path {
                    place = Some(offset);
                    break;
                }
                place = Some(offset + line.len());
            }
            offset += line.len();
        }
        let place = self.base + place.unwrap_or_else(|| first_import(&self.text)) as u32;
        Span::new(place, place)
    }

    /// `shown`, a type, a bound or a pattern with the names that the compiler
    /// shows, `models.User`, as this file writes it: by the name of its import
    /// here, and alone in its own module. With it, the modules it does not
    /// import. `module` gives the path of what a name starts with, if it is a
    /// module.
    pub fn writes(&self, shown: &str, module: impl Fn(&str) -> Option<String>) -> (String, Vec<String>) {
        let outside = |c: char| !(c.is_alphanumeric() || c == '_' || c == '.');
        let package = |path: &str| path.split('.').next().map(str::to_string);
        let mut lacking = Vec::new();
        let mut written = String::new();
        for piece in shown.split_inclusive(outside) {
            let name = piece.trim_end_matches(outside);
            let own = name.strip_prefix(crate::modules::OWN_PREFIX);
            // The longest start that is a module: `models.Shape.Dot` has a
            // variant after the type.
            let ends = name.rmatch_indices('.').map(|(at, _)| at).filter(|_| own.is_none());
            match ends.clone().find_map(|at| Some((module(&name[..at])?, &name[at + 1..]))) {
                Some((path, bare)) if path == self.module => written.push_str(bare),
                Some((path, bare)) => {
                    written.push_str(&format!("{}.{bare}", self.imported_as(&path)));
                    // A dependency is imported by the name its user gives it.
                    let named = package(&path) == package(&self.module) || package(&path).as_deref() == Some("std");
                    if named && !self.imports(&path) && !lacking.contains(&path) {
                        lacking.push(path);
                    }
                }
                None => written.push_str(own.unwrap_or(name)),
            }
            written.push_str(&piece[name.len()..]);
        }
        (written, lacking)
    }

    /// Whether it is the program's to change: not a dependency's, the
    /// standard library's or the compiler's own.
    pub fn editable(&self) -> bool {
        !self.dependency && !self.logical.starts_with('<')
    }

    /// Whether the compiler wrote it, as the code it derives.
    pub fn derived(&self) -> bool {
        self.logical.starts_with("<derived>/")
    }

    /// The code the search of `--fuzz` counts (testing 10.6): the project's,
    /// its dependencies' and the standard library's, but for the loop of
    /// `testing.fuzz` itself.
    pub fn searched(&self) -> bool {
        self.own || self.dependency || (self.logical.starts_with("<std>/") && self.logical != "<std>/fuzz.to")
    }

    /// Zero-based byte offset, line and column (in scalars) of a global
    /// offset within the file.
    pub fn position(&self, offset: u32) -> (u32, usize, usize) {
        let (line, column) = self.line_col(offset);
        (offset - self.base, line - 1, column - 1)
    }

    /// One-based line and column (in characters) of a global offset.
    pub fn line_col(&self, offset: u32) -> (usize, usize) {
        let local = (offset - self.base) as usize;
        let line = self.line_starts.partition_point(|&start| start as usize <= local) - 1;
        let line_start = self.line_starts[line] as usize;
        let column = self.text[line_start..local.min(self.text.len())].chars().count();
        (line + 1, column + 1)
    }

    pub fn line_text(&self, line: usize) -> &str {
        let start = self.line_starts[line - 1] as usize;
        let end = self.line_starts.get(line).map_or(self.text.len(), |&end| end as usize);
        self.text[start..end].trim_end_matches(['\n', '\r'])
    }

    pub fn slice(&self, span: Span) -> &str {
        &self.text[(span.start - self.base) as usize..(span.end - self.base) as usize]
    }
}

#[derive(Default)]
pub struct SourceMap {
    files: Vec<SourceFile>,
}

impl SourceMap {
    pub fn add(&mut self, path: &Path, text: String) -> usize {
        let base = self.files.last().map_or(0, |f| f.base + f.text.len() as u32 + 1);
        let mut line_starts = vec![0];
        line_starts.extend(text.match_indices('\n').map(|(i, _)| i as u32 + 1));
        let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into());
        let module = path.file_stem().map_or_else(String::new, |s| s.to_string_lossy().into());
        let logical = name.clone();
        let (own, dependency) = (false, false);
        let path = path.to_owned();
        self.files.push(SourceFile { name, path, logical, module, text, base, own, dependency, line_starts });
        self.files.len() - 1
    }

    /// Sets where a file belongs within its package.
    pub fn set_identity(&mut self, index: usize, logical: String, module: String) {
        self.files[index].logical = logical;
        self.files[index].module = module;
    }

    /// Marks a file as the project's own code.
    pub fn set_own(&mut self, index: usize) {
        self.files[index].own = true;
    }

    /// Every file.
    pub fn files(&self) -> impl Iterator<Item = &SourceFile> {
        self.files.iter()
    }

    /// Marks a file as a dependency's code.
    pub fn set_dependency(&mut self, index: usize) {
        self.files[index].dependency = true;
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    pub fn file(&self, index: usize) -> &SourceFile {
        &self.files[index]
    }

    pub fn file_of(&self, offset: u32) -> &SourceFile {
        let index = self.files.partition_point(|f| f.base <= offset) - 1;
        &self.files[index]
    }

    /// `file:line:column` of the start of a span: the file's path in its
    /// package, or as given for a file on its own.
    pub fn location(&self, span: Span) -> String {
        let (file, line, column) = self.position(span.start);
        format!("{file}:{line}:{column}")
    }

    /// The file, as locations name it, the line and the column of an offset.
    pub fn position(&self, offset: u32) -> (String, usize, usize) {
        let file = self.file_of(offset);
        let (line, column) = file.line_col(offset);
        let name = if file.logical != file.name { file.logical.clone() } else { file.path.display().to_string() };
        (name, line, column)
    }

    pub fn slice(&self, span: Span) -> &str {
        self.file_of(span.start).slice(span)
    }

    /// The text before an offset, from the line the declaration it is in
    /// starts at: the last that does not start with a space or a closing brace.
    pub fn up_to_function_start(&self, offset: u32) -> &str {
        let file = self.file_of(offset);
        let text = &file.text[..(offset - file.base) as usize];
        let mut starts = text
            .match_indices('\n')
            .map(|(at, _)| at + 1)
            .filter(|&at| text[at..].chars().next().is_some_and(|c| !c.is_whitespace() && c != '}'));
        &text[starts.next_back().unwrap_or(0)..]
    }

    /// The text from an offset to where the declaration it is in ends: the
    /// next line that starts with a closing brace.
    pub fn to_function_end(&self, offset: u32) -> &str {
        let file = self.file_of(offset);
        let text = &file.text[(offset - file.base) as usize..];
        text.find("\n}").map_or(text, |end| &text[..end])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_first_import_goes_past_what_heads_the_file() {
        // Each with `|` where the import goes.
        for marked in [
            "|fn main() {}\n",
            "#!/usr/bin/env tondo\n|console.println(1)\n",
            "#!/usr/bin/env tondo\n\n|// About the call.\nconsole.println(1)\n",
            "#!/usr/bin/env tondo\n\n// What it does.\n// And how.\n\n|// About the call.\n\nconsole.println(1)\n",
            "#!/usr/bin/env tondo\n// tondo: dependency a = { path = \"a\" }\n|console.println(1)\n",
            "// A licence.\n\n// tondo: dependency a = { path = \"a\" }\n\n|console.println(1)\n",
            "|// tondo: allow W1018\nfn main() {}\n",
            "|/// What it does.\nfn main() {}\n",
            "//! What the module does.\n|fn main() {}\n",
            "|#!/usr/bin/env tondo",
        ] {
            let place = marked.find('|').unwrap();
            assert_eq!(first_import(&marked.replace('|', "")), place, "{marked}");
        }
    }
}
