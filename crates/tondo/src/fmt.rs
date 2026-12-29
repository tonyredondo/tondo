//! The canonical formatter, `tondo-format-0.1` (21).
//!
//! The syntax tree becomes a document of text, line breaks, indentation and
//! groups; a group stays on one line when it fits in 100 columns. Literals
//! keep their spelling, parentheses stay where they were written, and
//! comments are placed back before or after the unit they belong to.

use crate::ast::*;
use crate::diag::Diagnostics;
use crate::source::{SourceFile, Span};
use crate::{lexer, parser};
use std::collections::HashMap;

const WIDTH: usize = 100;

/// A fragment of syntax that is no program, as a type or a pattern on its own
/// line: each of its items as the formatter writes it where it belongs.
pub fn format_syntax(file: &SourceFile) -> Option<String> {
    let items = parser::syntax_items(file)?;
    let mut text = String::new();
    for (at, (production, start)) in items.iter().enumerate().skip(1) {
        let end = items.get(at + 1).map_or(file.base + file.text.len() as u32, |(_, next)| *next);
        let item = file.slice(Span::new(*start, end));
        let (before, after) = match *production {
            "type_expr_line" => ("type Fragment = ", "\n"),
            "pattern_line" => ("match value {\n    ", " => {}\n}\n"),
            _ => ("", "\n"),
        };
        let mut sources = crate::source::SourceMap::default();
        let id = sources.add(std::path::Path::new(&file.name), format!("{before}{}{after}", item.trim_end()));
        let written = format(sources.file(id), &mut Diagnostics::default())?;
        let written = written.strip_prefix(before)?.strip_suffix(after)?;
        match *production {
            "pattern_line" => text.push_str(&written.replace("\n    ", "\n")),
            _ => text.push_str(written),
        }
        // A blank line between two items stays.
        text.push_str(if item.trim_end_matches([' ', '\t']).ends_with("\n\n") { "\n\n" } else { "\n" });
    }
    Some(format!("{}\n", text.trim_end()))
}

/// Formats a file, or reports its syntax errors in `diags`.
pub fn format(file: &SourceFile, diags: &mut Diagnostics) -> Option<String> {
    let (module, parens) = parser::parse_with_parens(file, diags);
    if diags.has_errors() {
        return None;
    }
    let (_, comments) = lexer::lex_with_comments(file, None, &mut Diagnostics::default());
    let taken = vec![false; comments.len()];
    let parens = parens.into_iter().collect();
    let mut formatter = Formatter { file, comments, taken, next: 0, floor: 0, ceiling: u32::MAX, parens };
    let doc = formatter.module(&module);
    let mut text = render(&doc);
    while text.ends_with("\n\n") {
        text.pop();
    }
    if !text.ends_with('\n') {
        text.push('\n');
    }
    Some(text)
}

// ---- documents ---------------------------------------------------------

enum Doc {
    Text(String),
    /// Always a line break.
    Hardline,
    /// A space on one line, a line break otherwise.
    Softline,
    /// Nothing on one line, a line break otherwise.
    Softzero,
    /// Forces every enclosing group onto several lines: a line comment.
    Break,
    Indent(Box<Doc>),
    Group(Box<Doc>),
    /// What to emit when the enclosing group is broken, or else on one line.
    IfBreak(Box<Doc>, Box<Doc>),
    Concat(Vec<Doc>),
}

fn text(s: impl Into<String>) -> Doc {
    Doc::Text(s.into())
}

fn concat(docs: Vec<Doc>) -> Doc {
    Doc::Concat(docs)
}

fn group(doc: Doc) -> Doc {
    Doc::Group(Box::new(doc))
}

fn indent(doc: Doc) -> Doc {
    Doc::Indent(Box::new(doc))
}

fn if_break(broken: Doc, flat: Doc) -> Doc {
    Doc::IfBreak(Box::new(broken), Box::new(flat))
}

/// Writes the document: groups are decided from the outside in, each
/// staying flat when its flat form fits from the current column.
fn render(doc: &Doc) -> String {
    let mut out = String::new();
    let mut column = 0;
    let mut pending: Option<usize> = Some(0);
    let mut stack: Vec<(usize, bool, &Doc)> = vec![(0, false, doc)];
    let write = |s: &str, out: &mut String, column: &mut usize, pending: &mut Option<usize>| {
        if s.is_empty() {
            return;
        }
        if let Some(spaces) = pending.take() {
            out.extend(std::iter::repeat_n(' ', spaces));
            *column = spaces;
        }
        out.push_str(s);
        *column = match s.rfind('\n') {
            Some(at) => s[at + 1..].chars().count(),
            None => *column + s.chars().count(),
        };
    };
    while let Some((level, flat, doc)) = stack.pop() {
        match doc {
            Doc::Text(s) => write(s, &mut out, &mut column, &mut pending),
            Doc::Softline if flat => write(" ", &mut out, &mut column, &mut pending),
            Doc::Softline | Doc::Softzero if flat => {}
            Doc::Hardline | Doc::Softline | Doc::Softzero => {
                out.push('\n');
                column = 0;
                pending = Some(level);
            }
            Doc::Break => {}
            Doc::Indent(inner) => stack.push((level + 4, flat, inner)),
            Doc::Group(inner) => {
                let start = pending.unwrap_or(column);
                stack.push((level, flat || fits(inner, start), inner));
            }
            Doc::IfBreak(broken, plain) => stack.push((level, flat, if flat { plain } else { broken })),
            Doc::Concat(docs) => stack.extend(docs.iter().rev().map(|d| (level, flat, d))),
        }
    }
    out
}

/// Whether `doc` fits on one line from `column`.
fn fits(doc: &Doc, column: usize) -> bool {
    let mut width = column;
    let mut stack = vec![doc];
    while let Some(doc) = stack.pop() {
        match doc {
            Doc::Text(s) if s.contains('\n') => return false,
            Doc::Text(s) => width += s.chars().count(),
            Doc::Hardline | Doc::Break => return false,
            Doc::Softline => width += 1,
            Doc::Softzero => {}
            Doc::Indent(inner) | Doc::Group(inner) => stack.push(inner),
            Doc::IfBreak(_, plain) => stack.push(plain),
            Doc::Concat(docs) => stack.extend(docs.iter().rev()),
        }
        if width > WIDTH {
            return false;
        }
    }
    true
}

// ---- the tree ----------------------------------------------------------

struct Formatter<'a> {
    file: &'a SourceFile,
    comments: Vec<Span>,
    /// The comments emitted, and the first one not emitted yet.
    taken: Vec<bool>,
    next: usize,
    /// Where the list or braces being written open: a comment before it is
    /// of what holds them, which may be written after, as a list inside an
    /// item is written before the item's own comments are.
    floor: u32,
    /// Where they close: a comment after it is of what follows.
    ceiling: u32,
    /// The span of each expression written in parentheses, which holds them,
    /// and that of what is in them.
    parens: HashMap<Span, Span>,
}

/// A top-level unit in source order.
enum Unit<'m> {
    Item(&'m Item),
    Stmt(&'m Stmt),
}

impl Formatter<'_> {
    fn source(&self, span: Span) -> &str {
        self.file.slice(span)
    }

    /// Whether the source has an empty line between two offsets.
    fn blank_between(&self, start: u32, end: u32) -> bool {
        if start >= end {
            return false;
        }
        let lines: Vec<&str> = self.source(Span::new(start, end)).split('\n').collect();
        lines.len() > 2 && lines[1..lines.len() - 1].iter().any(|l| l.trim().is_empty())
    }

    /// The comments before `pos`, each on its own line, keeping one empty
    /// line where the source had any.
    fn leading(&mut self, pos: u32) -> Doc {
        self.comments_to(pos, true)
    }

    /// The comments that go above a unit already written: those before it, and
    /// those inside it that nothing in it took, whose empty lines are its own.
    fn above(&mut self, span: Span) -> Doc {
        concat(vec![self.leading(span.start), self.comments_to(span.end, false)])
    }

    fn comments_to(&mut self, pos: u32, empty_lines: bool) -> Doc {
        let mut docs = Vec::new();
        let mut index = self.next;
        while let Some(&comment) = self.comments.get(index) {
            if comment.end > pos {
                break;
            }
            index += 1;
            if self.taken[index - 1] || comment.start < self.floor {
                continue;
            }
            self.take(index - 1);
            let body = self.source(comment).to_string();
            let inline_block = body.starts_with("/*") && !body.contains('\n') && !self.ends_line(comment.end);
            if inline_block {
                docs.push(text(format!("{body} ")));
                continue;
            }
            docs.push(text(body));
            docs.push(Doc::Hardline);
            let following = self.first_comment_or(pos);
            if empty_lines && self.blank_between(comment.end, following) {
                docs.push(Doc::Hardline);
            }
        }
        concat(docs)
    }

    /// A unit, a statement, an item or an arm, with its comments: those before it,
    /// and those inside it that none of its lists and blocks took, as in the
    /// parentheses of an expression, above it; and the one after it on its line.
    fn unit(&mut self, span: Span, write: impl FnOnce(&mut Self) -> Doc) -> Doc {
        // First, as a block of the unit would take them.
        let before = self.leading(span.start);
        let doc = write(self);
        concat(vec![before, self.above(span), doc, self.trailing(span.end)])
    }

    /// Writes what is in braces at `span`, which takes the comments inside them
    /// alone: one above an argument is not of the closure in it.
    fn inside(&mut self, span: Span, write: impl FnOnce(&mut Self) -> Doc) -> Doc {
        let outer = (self.floor, self.ceiling);
        (self.floor, self.ceiling) = (outer.0.max(span.start), outer.1.min(span.end));
        let doc = write(self);
        (self.floor, self.ceiling) = outer;
        doc
    }

    /// The comments that start at `from` or after it and end by `to`. They are
    /// in the order of the source, and a file may have thousands: a search by
    /// place rather than a look at each.
    fn between(&self, from: u32, to: u32) -> &[Span] {
        let rest = &self.comments[self.comments.partition_point(|c| c.start < from)..];
        &rest[..rest.partition_point(|c| c.end <= to)]
    }

    /// Notes a comment as emitted.
    fn take(&mut self, index: usize) {
        self.taken[index] = true;
        while self.taken.get(self.next) == Some(&true) {
            self.next += 1;
        }
    }

    /// Where the `open` delimiter before `first` is, past whitespace, comments
    /// and a mode, which the span of what follows it leaves out; when it is not
    /// there, the bound there is.
    fn opening(&self, first: u32, open: char) -> u32 {
        let base = self.file.base;
        let mut at = first;
        loop {
            let before = &self.file.text[..(at - base) as usize];
            let mut trimmed = before.trim_end();
            for word in ["ref", "mut", "var", "priv", "..."] {
                trimmed = trimmed.strip_suffix(word).unwrap_or(trimmed).trim_end();
            }
            let end = base + trimmed.len() as u32;
            let ended = self.comments.partition_point(|c| c.end < end);
            if let Some(comment) = self.comments.get(ended).filter(|c| c.end == end) {
                at = comment.start;
                continue;
            }
            return if trimmed.ends_with(open) { end - open.len_utf8() as u32 } else { self.floor };
        }
    }

    /// Where the `close` delimiter after `last` is, past whitespace, a comma
    /// and comments; when it is not there, the bound there is.
    fn closing(&self, last: u32, close: char) -> u32 {
        let base = self.file.base;
        let mut at = last;
        loop {
            let rest = &self.file.text[(at - base) as usize..];
            let skipped = rest.len() - rest.trim_start_matches(|c: char| c.is_whitespace() || c == ',').len();
            at += skipped as u32;
            let started = self.comments.partition_point(|c| c.start < at);
            if let Some(comment) = self.comments.get(started).filter(|c| c.start == at) {
                at = comment.end;
                continue;
            }
            return if self.file.text[(at - base) as usize..].starts_with(close) { at } else { self.ceiling };
        }
    }

    /// Where the first `{` after `from` is, but in comments: that of a
    /// declaration, whose header has no other.
    fn brace(&self, from: u32) -> u32 {
        let after = |at: u32| self.comments.get(self.comments.partition_point(|c| c.end <= at));
        let within = |at: u32| after(at).is_some_and(|c| c.start <= at);
        let rest = self.file.text[(from - self.file.base) as usize..].match_indices('{');
        rest.map(|(at, _)| from + at as u32).find(|&at| !within(at)).unwrap_or(self.floor)
    }

    /// Bounds the comments a list or braces take to those between where
    /// they open and close; gives the bounds they replace.
    fn bound(&mut self, first: u32, open: char, last: u32, close: char) -> (u32, u32) {
        let floor = self.opening(first, open);
        let ceiling = self.closing(last, close);
        (std::mem::replace(&mut self.floor, floor), std::mem::replace(&mut self.ceiling, ceiling))
    }

    /// Whether only whitespace follows `offset` on its line.
    fn ends_line(&self, offset: u32) -> bool {
        let rest = &self.file.text[(offset - self.file.base) as usize..];
        rest.split('\n').next().is_none_or(|line| line.trim().is_empty())
    }

    /// Whether the source has only other comments and commas between two places.
    fn beside(&self, end: u32, to: u32) -> bool {
        let only = |from, to| self.source(Span::new(from, to)).trim_matches([' ', '\t', ',']).is_empty();
        let mut from = end;
        for comment in self.between(end, to) {
            if !only(from, comment.start) {
                return false;
            }
            from = comment.end;
        }
        only(from, to)
    }

    /// A comment on the same line after `end`, emitted after the unit; not one
    /// after another unit of the line.
    fn trailing(&mut self, end: u32) -> Doc {
        let after = self.next.max(self.comments.partition_point(|c| c.start < end));
        let pending = (after..self.comments.len()).find(|&i| !self.taken[i]);
        let Some(index) = pending else { return concat(Vec::new()) };
        let comment = self.comments[index];
        if comment.start >= self.ceiling
            || self.source(Span::new(end, comment.start)).contains('\n')
            || !self.beside(end, comment.start)
        {
            return concat(Vec::new());
        }
        self.take(index);
        let body = self.source(comment).to_string();
        if body.starts_with("//") {
            concat(vec![text(format!("  {body}")), Doc::Break])
        } else {
            text(format!(" {body}"))
        }
    }

    fn module(&mut self, module: &Module) -> Doc {
        let mut docs = Vec::new();
        if self.file.text.starts_with("#!") {
            let line = self.file.text.lines().next().unwrap_or_default().trim_end().to_string();
            docs.push(text(line));
            docs.push(Doc::Hardline);
            if !module.imports.is_empty() || !module.items.is_empty() || !module.statements.is_empty() {
                docs.push(Doc::Hardline);
            }
        }
        // A script's dependency lines, with the comments of their run, are
        // its header, where they are and as they are, and a blank line
        // follows them (21.4).
        let first = module
            .imports
            .iter()
            .map(|i| i.span.start)
            .chain(module.items.iter().map(|i| annotated_span(i).start))
            .chain(module.statements.iter().map(|s| s.span.start))
            .min()
            .unwrap_or(self.file.base + self.file.text.len() as u32);
        if let Some(end) = self.dependency_header(first) {
            let header = module.imports.first().map_or(end, |i| self.import_start(i).min(end));
            docs.push(self.leading(header));
            // An allowance can precede a dependency. Only the dependency
            // lines among the import's comments belong in the header.
            for i in self.next..self.comments.len() {
                let comment = self.comments[i];
                if comment.end > end {
                    break;
                }
                if matches!(crate::deps::directive(self.source(comment)), Some(("dependency", _))) {
                    self.take(i);
                    docs.push(text(self.source(comment).to_string()));
                    docs.push(Doc::Hardline);
                }
            }
            docs.push(Doc::Hardline);
        }
        if !module.imports.is_empty() {
            docs.push(self.imports(&module.imports));
            docs.push(Doc::Hardline);
        }
        let mut units: Vec<(Span, Unit)> = module
            .items
            .iter()
            .map(|i| (annotated_span(i), Unit::Item(i)))
            .chain(module.statements.iter().map(|s| (s.span, Unit::Stmt(s))))
            .collect();
        units.sort_by_key(|(span, _)| span.start);
        let mut previous: Option<(u32, bool)> = None;
        for (span, unit) in units {
            let declaration = matches!(unit, Unit::Item(_));
            if let Some((end, was_declaration)) = previous {
                docs.push(Doc::Hardline);
                if declaration || was_declaration || self.blank_between(end, self.first_comment_or(span.start)) {
                    docs.push(Doc::Hardline);
                }
            }
            docs.push(self.unit(span, |this| match unit {
                Unit::Item(item) => this.item(item),
                Unit::Stmt(stmt) => this.stmt(stmt),
            }));
            previous = Some((span.end, declaration));
        }
        let end = self.file.base + self.file.text.len() as u32;
        let rest = self.leading(end);
        if !matches!(&rest, Doc::Concat(d) if d.is_empty()) {
            if previous.is_some() {
                docs.push(Doc::Hardline);
                docs.push(Doc::Hardline);
            }
            docs.push(rest);
        }
        docs.push(Doc::Hardline);
        concat(docs)
    }

    /// The end of the run of comments before `first` that holds a script's
    /// last `// tondo: dependency` line (toolchain 2), if one does.
    fn dependency_header(&self, first: u32) -> Option<u32> {
        let header: Vec<Span> = self.comments.iter().copied().take_while(|c| c.end <= first).collect();
        let dependency = |c: &Span| matches!(crate::deps::directive(self.source(*c)), Some(("dependency", _)));
        let last = header.iter().rposition(dependency)?;
        let mut end = header[last].end;
        for comment in &header[last + 1..] {
            if self.blank_between(end, comment.start) {
                break;
            }
            end = comment.end;
        }
        Some(end)
    }

    /// The start of the first comment before `pos`, or `pos`.
    fn first_comment_or(&self, pos: u32) -> u32 {
        (self.next..self.comments.len())
            .find(|&i| !self.taken[i] && self.comments[i].start >= self.floor)
            .map_or(pos, |i| self.comments[i].start.min(pos))
    }

    /// The end of the last comment before `pos` that an empty line follows.
    fn last_section(&self, pos: u32) -> Option<u32> {
        let above: Vec<Span> = (self.next..self.comments.len())
            .filter(|&i| !self.taken[i])
            .map(|i| self.comments[i])
            .take_while(|c| c.end <= pos)
            .collect();
        let next = |i: usize| above.get(i + 1).map_or(pos, |c| c.start);
        (0..above.len()).rfind(|&i| self.blank_between(above[i].end, next(i))).map(|i| above[i].end)
    }

    /// An allowance belongs to the next line of code even across blank
    /// lines (22). The previous import has already taken its trailing comment.
    fn import_start(&self, import: &Import) -> u32 {
        self.comments[self.next..]
            .iter()
            .take_while(|c| c.end <= import.span.start)
            .find(|c| matches!(crate::deps::directive(self.source(**c)), Some(("allow", _))))
            .map_or(import.span.start, |c| c.start)
    }

    /// Imports in groups separated by empty lines, each sorted by path and
    /// alias, with their comments (21.4).
    fn imports(&mut self, imports: &[Import]) -> Doc {
        let mut groups: Vec<Vec<&Import>> = vec![Vec::new()];
        for (index, import) in imports.iter().enumerate() {
            if index > 0 && self.blank_between(imports[index - 1].span.end, import.span.start) {
                groups.push(Vec::new());
            }
            groups.last_mut().unwrap().push(import);
        }
        let mut docs = Vec::new();
        for (index, group) in groups.iter().enumerate() {
            if index > 0 {
                docs.push(Doc::Hardline);
                docs.push(Doc::Hardline);
            }
            // The comments above the group, with an empty line after them, are
            // of the section, or of the file; the others go with their import.
            let first = self.import_start(group[0]);
            if let Some(end) = self.last_section(first) {
                docs.push(self.leading(end));
                docs.push(Doc::Hardline);
            } else if index == 0 && self.next == 0 {
                // Even without a blank line, the opening comment is of the file.
                docs.push(self.leading(first));
            }
            let mut lines = Vec::new();
            for (position, import) in group.iter().enumerate() {
                let alias = import.alias.as_ref().map(|a| a.name.clone());
                let path = path_text(&import.path);
                let shown = alias.as_ref().map_or(String::new(), |a| format!(" as {a}"));
                // Only the first import in a group can have blank lines
                // inside its allowance. Keep them out of the sorted group.
                let start = if position == 0 { first } else { import.span.start };
                let line = self.unit(Span::new(start, import.span.end), |_| text(format!("import {path}{shown}")));
                lines.push(((path, alias), line));
            }
            lines.sort_by(|(a, _), (b, _)| a.cmp(b));
            for (position, (_, line)) in lines.into_iter().enumerate() {
                if position > 0 {
                    docs.push(Doc::Hardline);
                }
                docs.push(line);
            }
        }
        docs.push(Doc::Hardline);
        concat(docs)
    }

    // ---- declarations ----------------------------------------------------

    fn item(&mut self, item: &Item) -> Doc {
        match item {
            Item::Fn(f) => concat(vec![annotations(&f.annotations), self.uses(&f.uses, false), self.function(f)]),
            Item::Type(t) => {
                let keyword = match (t.context, t.annotation) {
                    (true, _) => "context",
                    (_, true) => "annotation",
                    _ => "type",
                };
                let head = concat(vec![
                    annotations(&t.annotations),
                    self.uses(&t.uses, false),
                    text(format!(
                        "{}{}{keyword} {}",
                        if t.public { "pub " } else { "" },
                        if t.foreign { "extern " } else { "" },
                        t.name.name
                    )),
                    self.generics(&t.generics),
                ]);
                match &t.body {
                    TypeBody::Opaque => head,
                    TypeBody::Newtype(inner) => concat(vec![head, text(" = "), self.ty(inner)]),
                    TypeBody::Record(fields) => {
                        let braces = Span::new(self.brace(t.name.span.end), t.span.end);
                        let fields = self.braced_lines(braces, fields, field_span, |this, f| this.field_decl(f));
                        concat(vec![head, text(" = "), fields])
                    }
                }
            }
            Item::Const(c) => {
                let owner = c.owner.as_ref().map_or(String::new(), |owner| format!("{}.", owner.name));
                let public = if c.public { "pub " } else { "" };
                let mut parts = vec![text(format!("{public}const {owner}{}", c.name.name))];
                if let Some(ty) = &c.ty {
                    parts.push(text(": "));
                    parts.push(self.ty(ty));
                }
                parts.push(text(" = "));
                parts.push(self.expr(&c.value));
                concat(parts)
            }
            Item::Alias(a) => concat(vec![
                text(format!("{}alias {} = ", if a.public { "pub " } else { "" }, a.name.name)),
                self.ty(&a.target),
            ]),
            Item::Enum(e) => {
                let head = concat(vec![
                    self.uses(&e.uses, false),
                    text(format!("{}enum {}", if e.public { "pub " } else { "" }, e.name.name)),
                    self.generics(&e.generics),
                    text(" "),
                ]);
                let span = |v: &VariantDecl| {
                    let end = match &v.payload {
                        VariantPayload::Unit => v.name.span.end,
                        VariantPayload::Tuple(types) => types.last().map_or(v.name.span.end, |t| t.span.end),
                        VariantPayload::Record(fields) => fields.last().map_or(v.name.span.end, |f| field_span(f).end),
                    };
                    Span::new(marked(&v.annotations, &v.uses, v.name.span.start), end)
                };
                let braces = Span::new(self.brace(e.name.span.end), e.span.end);
                concat(vec![head, self.braced_lines(braces, &e.variants, span, |this, v| this.variant(v))])
            }
            Item::Trait(t) => {
                let mut head = vec![
                    self.uses(&t.uses, false),
                    text(format!("{}trait {}", if t.public { "pub " } else { "" }, t.name.name)),
                    self.generics(&t.generics),
                ];
                for (index, required) in t.requires.iter().enumerate() {
                    head.push(text(if index == 0 { ": " } else { " + " }));
                    head.push(self.ty(required));
                }
                head.push(text(" "));
                let head = concat(head);
                concat(vec![head, self.members(&t.methods, Span::new(self.brace(t.name.span.end), t.span.end))])
            }
            Item::Impl(i) => {
                let head = concat(vec![
                    text("impl"),
                    self.generics(&i.generics),
                    text(" "),
                    self.ty(&i.trait_ref),
                    text(" for "),
                    self.ty(&i.target),
                    text(" "),
                ]);
                concat(vec![head, self.members(&i.methods, Span::new(self.brace(i.trait_ref.span.end), i.span.end))])
            }
            Item::Test(node) => self.test_node(node),
            Item::Derive(d) => {
                let mut parts = vec![text("derive"), self.generics(&d.generics), text(" ")];
                for (index, t) in d.traits.iter().enumerate() {
                    if index > 0 {
                        parts.push(text(" + "));
                    }
                    parts.push(self.ty(t));
                }
                parts.push(text(" for "));
                parts.push(self.ty(&d.target));
                concat(parts)
            }
        }
    }

    /// `test name { ... }`, or a suite: its setup, then each member after
    /// an empty line (testing 3.4).
    fn test_node(&mut self, node: &TestNode) -> Doc {
        let suite = match node {
            TestNode::Test(t) => return concat(vec![text(format!("test {} ", t.name.name)), self.block(&t.body)]),
            TestNode::Suite(s) => s,
        };
        let head = text(format!("suite {} ", suite.name.name));
        let has_comments = self.comments.get(self.next).is_some_and(|c| c.start < suite.span.end);
        if suite.setup.is_empty() && suite.members.is_empty() && !has_comments {
            return concat(vec![head, text("{}")]);
        }
        let mut body = Vec::new();
        let mut previous: Option<u32> = None;
        for stmt in &suite.setup {
            body.push(Doc::Hardline);
            if let Some(end) = previous
                && self.blank_between(end, self.first_comment_or(stmt.span.start))
            {
                body.push(Doc::Hardline);
            }
            body.push(self.unit(stmt.span, |this| this.stmt(stmt)));
            previous = Some(stmt.span.end);
        }
        for member in &suite.members {
            body.push(Doc::Hardline);
            if previous.is_some() {
                body.push(Doc::Hardline);
            }
            let span = member.span();
            body.push(self.unit(span, |this| this.test_node(member)));
            previous = Some(span.end);
        }
        body.push(self.leading_in_block(suite.span.end));
        concat(vec![head, text("{"), indent(concat(body)), Doc::Hardline, text("}")])
    }

    /// `{` with one unit per line, then `}`; never on one line.
    fn braced_lines<T>(
        &mut self,
        braces: Span,
        units: &[T],
        span: impl Fn(&T) -> Span,
        write: impl Fn(&mut Self, &T) -> Doc,
    ) -> Doc {
        self.braced(braces, units, span, write, false)
    }

    fn braced<T>(
        &mut self,
        braces: Span,
        units: &[T],
        span: impl Fn(&T) -> Span,
        write: impl Fn(&mut Self, &T) -> Doc,
        apart: bool,
    ) -> Doc {
        self.inside(braces, |this| {
            if units.is_empty() && this.first_comment_or(braces.end) == braces.end {
                return text("{}");
            }
            let mut body = Vec::new();
            for (index, unit) in units.iter().enumerate() {
                body.push(Doc::Hardline);
                if apart && index > 0 {
                    body.push(Doc::Hardline);
                }
                body.push(this.unit(span(unit), |this| write(this, unit)));
            }
            body.push(this.leading_in_block(braces.end));
            concat(vec![text("{"), indent(concat(body)), Doc::Hardline, text("}")])
        })
    }

    /// Comments before the closing brace at `end`, inside the block.
    fn leading_in_block(&mut self, end: u32) -> Doc {
        let rest = self.leading(end.saturating_sub(1));
        match rest {
            Doc::Concat(docs) if docs.is_empty() => concat(Vec::new()),
            rest => concat(vec![Doc::Hardline, strip_last_hardline(rest)]),
        }
    }

    /// Comments after the last item of the list whose bounds are set, as one
    /// commented out, inside it: they put each item on its line.
    fn leading_in_list(&mut self, close: char) -> Doc {
        let rest = self.file.text.get((self.ceiling.saturating_sub(self.file.base)) as usize..);
        if !rest.is_some_and(|rest| rest.starts_with(close)) {
            return concat(Vec::new());
        }
        self.leading_in_block(self.ceiling + close.len_utf8() as u32)
    }

    /// The methods of a trait or an implementation, one empty line apart.
    fn members(&mut self, methods: &[FnDecl], braces: Span) -> Doc {
        self.braced(braces, methods, |method| method.span, |this, method| this.function(method), true)
    }

    fn field_decl(&mut self, field: &FieldDecl) -> Doc {
        let private = if field.private { "priv " } else { "" };
        let mut parts = vec![
            annotations(&field.annotations),
            self.uses(&field.uses, false),
            text(format!("{private}{}: ", field.name.name)),
            self.ty(&field.ty),
        ];
        if let Some(default) = &field.default {
            parts.push(text(" = "));
            parts.push(self.expr(default));
        }
        concat(parts)
    }

    fn variant(&mut self, variant: &VariantDecl) -> Doc {
        let name = concat(vec![
            annotations(&variant.annotations),
            self.uses(&variant.uses, false),
            text(variant.name.name.clone()),
        ]);
        match &variant.payload {
            VariantPayload::Unit => name,
            VariantPayload::Tuple(types) => {
                let items = types.iter().map(|t| (t.span, self.ty(t))).collect();
                concat(vec![name, self.list("(", items, ")")])
            }
            VariantPayload::Record(fields) => {
                let fields = fields.iter().map(|f| (field_span(f), self.field_decl(f))).collect();
                concat(vec![name, text(" "), self.record_body(fields)])
            }
        }
    }

    fn generics(&mut self, generics: &[GenericParam]) -> Doc {
        if generics.is_empty() {
            return concat(Vec::new());
        }
        let items = generics
            .iter()
            .map(|g| {
                let end = g.bounds.last().map_or(g.name.span.end, |b| b.span.end);
                let doc = if g.bounds.is_empty() {
                    text(g.name.name.clone())
                } else {
                    concat(vec![text(format!("{}: ", g.name.name)), self.bounds(&g.bounds)])
                };
                (Span::new(g.name.span.start, end), doc)
            })
            .collect();
        self.list("[", items, "]")
    }

    fn bounds(&mut self, bounds: &[TypeExpr]) -> Doc {
        let mut docs = vec![self.ty(&bounds[0])];
        for bound in &bounds[1..] {
            docs.push(text(" +"));
            docs.push(indent(concat(vec![Doc::Softline, self.ty(bound)])));
        }
        group(concat(docs))
    }

    fn function(&mut self, f: &FnDecl) -> Doc {
        let mut head = vec![text(format!(
            "{}{}{}fn ",
            if f.public { "pub " } else { "" },
            if f.is_unsafe { "unsafe " } else { "" },
            if f.foreign.is_some() { "extern " } else { "" }
        ))];
        if let Some(owner) = &f.owner {
            head.push(text(owner.name.clone()));
            head.push(self.generics(&f.owner_generics));
            head.push(text("."));
        }
        head.push(text(f.name.name.clone()));
        head.push(self.generics(&f.generics));
        let mut params: Vec<(Span, Doc)> = f
            .params
            .iter()
            .map(|p| (Span::new(marked(&[], &p.uses, p.span.start), p.span.end), self.param(p)))
            .collect();
        if f.foreign.as_ref().is_some_and(|f| f.variadic) {
            let end = f.params.last().map_or(f.name.span, |p| p.span);
            params.push((Span::new(end.end, end.end), text("...")));
        }
        // The result is measured with the parameters, so that a signature
        // too long for a line puts them one per line before it breaks its
        // result at `!`.
        let result = match &f.result {
            Some(result) if !is_unit(result) => concat(vec![text(": "), self.result(result)]),
            _ => concat(Vec::new()),
        };
        head.push(self.list_then("(", params, ")", result));
        match &f.body {
            Some(body) => concat(vec![group(concat(head)), text(" "), self.block(body)]),
            None => group(concat(head)),
        }
    }

    fn param(&mut self, param: &Param) -> Doc {
        let Some(ty) = &param.ty else {
            return text(match param.mode {
                Mode::Mut => "mut self",
                Mode::Var => "var self",
                _ => "self",
            });
        };
        let mode = match param.mode {
            Mode::Value => String::new(),
            mode => format!("{} ", mode.keyword()),
        };
        let variadic = if param.variadic { "..." } else { "" };
        let mut parts =
            vec![self.uses(&param.uses, true), text(format!("{}: {mode}{variadic}", param.name.name)), self.ty(ty)];
        if let Some(default) = &param.default {
            parts.push(text(" = "));
            parts.push(self.expr(default));
        }
        concat(parts)
    }

    // ---- types -----------------------------------------------------------

    /// A function or closure result: `T`, `T ! E` or `!E`.
    fn result(&mut self, ty: &TypeExpr) -> Doc {
        self.ty(ty)
    }

    fn ty(&mut self, ty: &TypeExpr) -> Doc {
        match &ty.kind {
            TypeKind::Path { segments, args } => {
                let name = path_text(segments);
                match (name.as_str(), args.as_slice()) {
                    ("Option", [inner]) => self.optional(inner),
                    ("Result", [ok, err]) => self.result_of(Some(ok), err),
                    _ if args.is_empty() => text(name),
                    _ => {
                        let items = args.iter().map(|a| (a.span, self.ty(a))).collect();
                        concat(vec![text(name), self.list("[", items, "]")])
                    }
                }
            }
            TypeKind::Optional(inner) => self.optional(inner),
            TypeKind::Result { ok, err } => self.result_of(ok.as_deref(), err),
            TypeKind::Union(items) => {
                let mut docs = vec![self.ty(&items[0])];
                for item in &items[1..] {
                    docs.push(text(" |"));
                    docs.push(indent(concat(vec![Doc::Softline, self.ty(item)])));
                }
                group(concat(docs))
            }
            TypeKind::Tuple(items) => {
                let items = items.iter().map(|t| (t.span, self.ty(t))).collect();
                self.list("(", items, ")")
            }
            TypeKind::Opaque(bounds) => concat(vec![text("impl "), self.bounds(bounds)]),
            TypeKind::Fn { params, modes, variadic, result, is_unsafe, is_extern } => {
                let count = params.len();
                // C's `...` has a mode but no type.
                let c_variadic = modes.len() > params.len();
                let mut items: Vec<(Span, Doc)> = params
                    .iter()
                    .zip(modes)
                    .enumerate()
                    .map(|(index, (p, mode))| {
                        let mode = match mode {
                            Mode::Value => String::new(),
                            mode => format!("{} ", mode.keyword()),
                        };
                        let dots = if *variadic && !c_variadic && index + 1 == count { "..." } else { "" };
                        (p.span, concat(vec![text(format!("{mode}{dots}")), self.ty(p)]))
                    })
                    .collect();
                if c_variadic {
                    let end = params.last().map_or(ty.span.start, |p| p.span.end);
                    items.push((Span::new(end, end), text("...")));
                }
                let keyword = match (is_unsafe, is_extern) {
                    (true, _) => "unsafe fn",
                    (_, true) => "extern fn",
                    _ => "fn",
                };
                let mut docs = vec![text(keyword), self.list("(", items, ")")];
                if let Some(result) = result
                    && !is_unit(result)
                {
                    docs.push(text(": "));
                    docs.push(self.given(result));
                }
                concat(docs)
            }
            TypeKind::NotCopy => text("~Copy"),
        }
    }

    /// What a function's type or a closure gives, a union in parentheses:
    /// `fn(): Int | String` is one, and one of its types is a function.
    fn given(&mut self, result: &TypeExpr) -> Doc {
        let doc = self.ty(result);
        match result.kind {
            TypeKind::Union(_) => concat(vec![text("("), doc, text(")")]),
            _ => doc,
        }
    }

    /// `T?`, with parentheses around a type that would otherwise bind
    /// differently.
    fn optional(&mut self, inner: &TypeExpr) -> Doc {
        let doc = self.ty(inner);
        // `(T?)?`: `T??` is no type (9.7).
        let wrap = matches!(
            &inner.kind,
            TypeKind::Union(_) | TypeKind::Result { .. } | TypeKind::Fn { .. } | TypeKind::Optional(_)
        ) || matches!(&inner.kind, TypeKind::Path { segments, args } if path_text(segments) == "Result" && args.len() == 2);
        if wrap { concat(vec![text("("), doc, text(")?")]) } else { concat(vec![doc, text("?")]) }
    }

    /// `T ! E`, or `!E` when there is no success value.
    fn result_of(&mut self, ok: Option<&TypeExpr>, err: &TypeExpr) -> Doc {
        // A union, a result or a function type inside another result keeps
        // its parentheses: `(T ! E) ! F`.
        let nested = |t: &TypeExpr| {
            matches!(&t.kind, TypeKind::Union(_) | TypeKind::Result { .. } | TypeKind::Fn { .. })
                || matches!(&t.kind, TypeKind::Path { segments, args } if path_text(segments) == "Result" && args.len() == 2)
        };
        let err_doc = self.ty(err);
        let err_doc = if nested(err) { concat(vec![text("("), err_doc, text(")")]) } else { err_doc };
        match ok {
            Some(ok) if !is_unit(ok) => {
                let ok_doc = self.ty(ok);
                let ok_doc = if nested(ok) { concat(vec![text("("), ok_doc, text(")")]) } else { ok_doc };
                group(concat(vec![ok_doc, text(" !"), indent(concat(vec![Doc::Softline, err_doc]))]))
            }
            _ => concat(vec![text("!"), err_doc]),
        }
    }

    // ---- statements and blocks -------------------------------------------

    fn block(&mut self, block: &Block) -> Doc {
        self.inside(block.span, |this| this.block_lines(block, concat(Vec::new())))
    }

    /// A block's lines, after the comments `before` it that go in it.
    fn block_lines(&mut self, block: &Block, before: Doc) -> Doc {
        let mut units: Vec<(Span, Option<&Stmt>)> = block.stmts.iter().map(|s| (s.span, Some(s))).collect();
        if let Some(tail) = &block.tail {
            units.push((tail.span, None));
        }
        let end = block.span.end;
        let any = !matches!(&before, Doc::Concat(docs) if docs.is_empty());
        if units.is_empty() && !any && self.first_comment_or(end) == end {
            return text("{}");
        }
        let mut body = Vec::new();
        if any {
            body.extend([Doc::Hardline, strip_last_hardline(before)]);
        }
        let mut previous: Option<u32> = None;
        for (span, stmt) in units {
            body.push(Doc::Hardline);
            if let Some(end) = previous
                && self.blank_between(end, self.first_comment_or(span.start))
            {
                body.push(Doc::Hardline);
            }
            body.push(self.unit(span, |this| match stmt {
                Some(stmt) => this.stmt(stmt),
                None => this.expr(block.tail.as_ref().unwrap()),
            }));
            previous = Some(span.end);
        }
        body.push(self.leading_in_block(block.span.end));
        concat(vec![text("{"), indent(concat(body)), Doc::Hardline, text("}")])
    }

    /// `if ... else if ... else ...`: with an `else` and only a value in
    /// each branch, one group that stays on one line when it fits;
    /// otherwise blocks.
    fn if_chain(&mut self, expr: &Expr) -> Doc {
        // Each condition with where its `if` is.
        let mut branches: Vec<(Option<(u32, &Expr)>, &Block)> = Vec::new();
        let mut current = expr;
        let mut last_else = None;
        while let ExprKind::If { condition, then, otherwise } = &current.kind {
            branches.push((Some((current.span.start, condition)), then));
            match otherwise.as_deref() {
                Some(next @ Expr { kind: ExprKind::If { .. }, .. }) if !self.parenthesized(next) => current = next,
                Some(Expr { kind: ExprKind::Block(block), .. }) => {
                    branches.push((None, block));
                    break;
                }
                Some(other) => {
                    last_else = Some(other);
                    break;
                }
                None => break,
            }
        }
        // A comment between a branch and the `else` after it, as above an
        // `else` that starts a line, goes into the next branch's block; one in
        // a condition does not.
        let head =
            |(condition, block): &(Option<(u32, &Expr)>, &Block)| condition.map_or(block.span.start, |(at, _)| at);
        let apart = branches.windows(2).any(|pair| {
            let (from, to) = (pair[0].1.span.end, head(&pair[1]));
            !self.between(from, to).is_empty()
        });
        let simple = !apart
            && branches.last().is_some_and(|(c, _)| c.is_none())
            && branches.iter().all(|(_, b)| self.is_simple(b));
        let mut docs = Vec::new();
        let mut from = head(&branches[0]);
        for (index, branch) in branches.into_iter().enumerate() {
            let (to, (condition, block)) = (head(&branch), branch);
            if index > 0 {
                docs.push(text(" else "));
            }
            let between = self.inside(Span::new(from, to), |this| this.leading(to));
            if let Some((_, condition)) = condition {
                docs.push(text("if "));
                docs.push(self.expr(condition));
                docs.push(text(" "));
            }
            if simple {
                let value = self.expr(block.tail.as_ref().unwrap());
                docs.push(concat(vec![
                    text("{"),
                    indent(concat(vec![Doc::Softline, value])),
                    Doc::Softline,
                    text("}"),
                ]));
            } else {
                docs.push(self.inside(block.span, |this| this.block_lines(block, between)));
            }
            from = block.span.end;
        }
        if let Some(other) = last_else {
            docs.push(text(" else "));
            docs.push(self.expr(other));
        }
        if simple { group(concat(docs)) } else { concat(docs) }
    }

    /// What follows `??`: `return`, `fail`, `break` or `continue` alone in
    /// a block is written without its braces.
    fn fallback(&mut self, fallback: &Expr) -> Doc {
        match &fallback.kind {
            ExprKind::Block(Block { stmts, tail: None, .. })
                if !self.parenthesized(fallback)
                    && matches!(
                        stmts.as_slice(),
                        [Stmt {
                            kind: StmtKind::Return(_) | StmtKind::Fail(_) | StmtKind::Break | StmtKind::Continue,
                            ..
                        }]
                    )
                    && self.between(fallback.span.start, fallback.span.end).is_empty() =>
            {
                self.stmt(&stmts[0])
            }
            _ => self.expr(fallback),
        }
    }

    /// Whether a closure is written with an arrow (11.8, 21.3): one that was,
    /// and one without `unsafe`, types or result whose block holds one
    /// expression and no comments, which a block in braces would not be as
    /// an arrow's body.
    fn arrow(&self, closure: &Closure, span: Span) -> bool {
        if closure.arrow {
            return true;
        }
        let one = match (&closure.body.stmts[..], &closure.body.tail) {
            ([], Some(tail)) => !matches!(tail.kind, ExprKind::Block(_)) || self.parenthesized(tail),
            _ => false,
        };
        one && !closure.is_unsafe
            && closure.result.is_none()
            && closure.params.iter().all(|p| p.ty.is_none())
            && self.between(span.start, span.end).is_empty()
    }

    /// An operand that more of the expression follows: an arrow, whose body
    /// would take it, in parentheses.
    fn operand(&mut self, operand: &Expr) -> Doc {
        let doc = self.expr(operand);
        match &operand.kind {
            ExprKind::Closure(closure) if !self.parenthesized(operand) && self.arrow(closure, operand.span) => {
                concat(vec![text("("), doc, text(")")])
            }
            _ => doc,
        }
    }

    /// Whether a block holds only a value and no comments.
    fn is_simple(&self, block: &Block) -> bool {
        block.stmts.is_empty() && block.tail.is_some() && self.between(block.span.start, block.span.end).is_empty()
    }

    /// A block that produces a value: `{ value }` on one line when it holds
    /// only an expression without comments and fits; otherwise a block.
    fn value_block(&mut self, block: &Block) -> Doc {
        match &block.tail {
            Some(tail) if self.is_simple(block) => {
                let value = self.expr(tail);
                group(concat(vec![text("{"), indent(concat(vec![Doc::Softline, value])), Doc::Softline, text("}")]))
            }
            _ => self.block(block),
        }
    }

    fn stmt(&mut self, stmt: &Stmt) -> Doc {
        match &stmt.kind {
            StmtKind::Let { mutable, pattern, ty, value } => {
                let mut left = vec![text(if *mutable { "var " } else { "let " }), self.pattern(pattern)];
                if let Some(ty) = ty {
                    left.push(text(": "));
                    left.push(self.ty(ty));
                }
                match value {
                    Some(value) => self.assignment(concat(left), "=", value),
                    None => concat(left),
                }
            }
            StmtKind::Assign { target, op, value } => {
                let operator = match op {
                    Some(op) => format!("{}=", op.as_str()),
                    None => "=".into(),
                };
                let target = self.expr(target);
                self.assignment(target, &operator, value)
            }
            StmtKind::Discard(value) => self.assignment(text("_"), "=", value),
            StmtKind::With { path, fields } => {
                let fields = fields.iter().map(|f| self.field_init(f)).collect();
                concat(vec![text(format!("with {} ", path_text(path))), self.record_body(fields)])
            }
            StmtKind::Activate(captured) => concat(vec![text("with "), self.expr(captured)]),
            StmtKind::Return(None) => text("return"),
            StmtKind::Return(Some(value)) => concat(vec![text("return "), self.expr(value)]),
            StmtKind::Fail(value) => concat(vec![text("fail "), self.expr(value)]),
            StmtKind::Break => text("break"),
            StmtKind::Continue => text("continue"),
            StmtKind::For { header, body } => {
                let head = self.for_head(header);
                concat(vec![head, self.block(body)])
            }
            StmtKind::Defer(Defer::Call(call)) => concat(vec![text("defer "), self.expr(call)]),
            StmtKind::Defer(Defer::Block(block)) => concat(vec![text("defer "), self.block(block)]),
            StmtKind::Expr(value) => self.expr(value),
        }
    }

    /// `for header `, before the body of a `for`.
    fn for_head(&mut self, header: &ForHeader) -> Doc {
        match header {
            ForHeader::Infinite => text("for "),
            ForHeader::Condition(condition) => concat(vec![text("for "), self.expr(condition), text(" ")]),
            ForHeader::In { pattern, source } => {
                concat(vec![text("for "), self.pattern(pattern), text(" in "), self.expr(source), text(" ")])
            }
        }
    }

    /// `left op right`, breaking after the operator unless the right side
    /// opens its own brackets.
    fn assignment(&mut self, left: Doc, operator: &str, value: &Expr) -> Doc {
        let right = self.expr(value);
        if self.opens_brackets(value) {
            concat(vec![left, text(format!(" {operator} ")), right])
        } else {
            group(concat(vec![left, text(format!(" {operator}")), indent(concat(vec![Doc::Softline, right]))]))
        }
    }

    /// Whether an expression ends in brackets of its own that can hold its
    /// line breaks.
    fn opens_brackets(&self, expr: &Expr) -> bool {
        // A string or a command of several lines starts on the line of its
        // operator, also when methods follow it.
        let mut base = expr;
        while let ExprKind::Try(inner) | ExprKind::Field(inner, _) | ExprKind::Call { callee: inner, .. } = &base.kind {
            base = inner;
        }
        if let ExprKind::Str(_) | ExprKind::Command(_) = base.kind {
            return self.written(base).contains('\n');
        }
        !self.parenthesized(expr)
            && matches!(
                expr.kind,
                ExprKind::Record { .. }
                    | ExprKind::Array(_)
                    | ExprKind::Map(_)
                    | ExprKind::Set(_)
                    | ExprKind::Tuple(_)
                    | ExprKind::Call { .. }
                    | ExprKind::Block(_)
                    | ExprKind::If { .. }
                    | ExprKind::For(..)
                    | ExprKind::Match { .. }
                    | ExprKind::Select(_)
                    | ExprKind::Closure(_)
                    | ExprKind::With { .. }
            )
    }

    // ---- expressions -----------------------------------------------------

    fn parenthesized(&self, expr: &Expr) -> bool {
        !matches!(expr.kind, ExprKind::Tuple(_) | ExprKind::Unit) && self.parens.contains_key(&expr.span)
    }

    /// Where an expression is, without the parentheses around it.
    fn within(&self, expr: &Expr) -> Span {
        let mut span = expr.span;
        while let Some(inner) = self.parens.get(&span) {
            span = *inner;
        }
        span
    }

    /// An expression as the source has it, without the parentheses around it.
    fn written(&self, expr: &Expr) -> &str {
        self.source(self.within(expr))
    }

    fn expr(&mut self, expr: &Expr) -> Doc {
        let doc = self.expr_inner(expr);
        if self.parenthesized(expr) { concat(vec![text("("), doc, text(")")]) } else { doc }
    }

    fn expr_inner(&mut self, expr: &Expr) -> Doc {
        match &expr.kind {
            ExprKind::Int { .. }
            | ExprKind::Float { .. }
            | ExprKind::BigInt(_)
            | ExprKind::Char(_)
            | ExprKind::Str(_)
            // A command keeps its text as written.
            | ExprKind::Command(_) => text(self.written(expr).to_string()),
            ExprKind::Bool(value) => text(value.to_string()),
            ExprKind::Unit => text("()"),
            ExprKind::None => text("none"),
            ExprKind::Error => text(self.source(expr.span).to_string()),
            ExprKind::Path(segments) => text(path_text(segments)),
            ExprKind::Field(..) | ExprKind::TupleSlot(..) | ExprKind::Call { .. } | ExprKind::Try(_) => {
                self.chain(expr)
            }
            ExprKind::Index { base, index } => {
                concat(vec![self.postfix_base(base), text("["), self.expr(index), text("]")])
            }
            ExprKind::Entry { base, key, default } => concat(vec![
                self.postfix_base(base),
                text("["),
                self.expr(key),
                text(", default: "),
                self.expr(default),
                text("]"),
            ]),
            ExprKind::Slice { base, start, end, step } => {
                let mut docs = vec![self.postfix_base(base), text("[")];
                if let Some(start) = start {
                    docs.push(self.expr(start));
                }
                docs.push(text(":"));
                if let Some(end) = end {
                    docs.push(self.expr(end));
                }
                if let Some(step) = step {
                    docs.push(text(":"));
                    docs.push(self.expr(step));
                }
                docs.push(text("]"));
                concat(docs)
            }
            ExprKind::Generic { base, args } => {
                let items = args.iter().map(|a| (a.span, self.ty(a))).collect();
                concat(vec![self.postfix_base(base), self.list("[", items, "]")])
            }
            ExprKind::Record { path, type_args, fields } => {
                let mut docs = vec![text(path_text(path))];
                if !type_args.is_empty() {
                    let items = type_args.iter().map(|a| (a.span, self.ty(a))).collect();
                    docs.push(self.list("[", items, "]"));
                }
                docs.push(text(" "));
                let fields = fields.iter().map(|f| self.field_init(f)).collect();
                docs.push(self.record_body(fields));
                concat(docs)
            }
            ExprKind::With { base, updates } => {
                let fields = updates.iter().map(|f| self.field_init(f)).collect();
                concat(vec![self.postfix_base(base), text(" with "), self.record_body(fields)])
            }
            ExprKind::Unary(op, operand) => {
                let symbol = match op {
                    UnaryOp::Neg => "-",
                    UnaryOp::Not => "not ",
                    UnaryOp::BitNot => "~",
                };
                let inner = self.expr(operand);
                // `- -value` would lex as `--`.
                let fused = *op == UnaryOp::Neg
                    && matches!(operand.kind, ExprKind::Unary(UnaryOp::Neg, _))
                    && !self.parenthesized(operand);
                let wrap = fused || matches!(operand.kind, ExprKind::Binary(..)) && !self.parenthesized(operand);
                if wrap {
                    concat(vec![text(symbol), text("("), inner, text(")")])
                } else {
                    concat(vec![text(symbol), inner])
                }
            }
            ExprKind::Binary(op, ..) => {
                let level = level(*op);
                let mut operands = Vec::new();
                self.binary_chain(expr, level, true, &mut operands);
                let mut iter = operands.into_iter();
                let (_, first) = iter.next().unwrap();
                let mut docs = vec![first];
                for (op, operand) in iter {
                    let op = op.unwrap();
                    // A range is written tight, as in `0..count`.
                    if matches!(op, BinOp::Range | BinOp::RangeInclusive) {
                        docs.push(text(op.as_str()));
                        docs.push(operand);
                        continue;
                    }
                    docs.push(text(format!(" {}", op.as_str())));
                    docs.push(indent(concat(vec![Doc::Softline, operand])));
                }
                group(concat(docs))
            }
            // `base?.rest`: the rest is written from its hole, which is the
            // `?`.
            ExprKind::Navigate(base, rest) => concat(vec![self.postfix_base(base), text("?"), self.expr(rest)]),
            ExprKind::Hole => concat(Vec::new()),
            ExprKind::Coalesce(..) => {
                // `a ?? b ?? c` is one chain, which breaks after each `??`.
                let mut docs = Vec::new();
                let mut current = expr;
                while let ExprKind::Coalesce(value, fallback) = &current.kind {
                    let value = self.operand(value);
                    docs.push(if docs.is_empty() { value } else { indent(concat(vec![Doc::Softline, value])) });
                    docs.push(text(" ??"));
                    match &fallback.kind {
                        ExprKind::Coalesce(..) if !self.parenthesized(fallback) => current = fallback,
                        _ => {
                            let last = self.fallback(fallback);
                            docs.push(indent(concat(vec![Doc::Softline, last])));
                            break;
                        }
                    }
                }
                group(concat(docs))
            }
            ExprKind::If { .. } => self.if_chain(expr),
            ExprKind::Block(block) => self.value_block(block),
            ExprKind::Match { scrutinee, arms } => {
                let end = self.within(expr).end;
                let body = self.inside(Span::new(scrutinee.span.end, end), |this| {
                    let mut body = Vec::new();
                    for arm in arms {
                        body.push(Doc::Hardline);
                        body.push(this.unit(arm.span, |this| this.arm(arm)));
                    }
                    body.push(this.leading_in_block(end));
                    concat(body)
                });
                concat(vec![text("match "), self.expr(scrutinee), text(" {"), indent(body), Doc::Hardline, text("}")])
            }
            ExprKind::Select(arms) => {
                let span = self.within(expr);
                let body = self.inside(span, |this| {
                    let mut body = Vec::new();
                    for arm in arms {
                        body.push(Doc::Hardline);
                        body.push(this.unit(arm.span, |this| {
                            let left = match (&arm.pattern, &arm.operation) {
                                (Some(pattern), Some(operation)) => {
                                    vec![text("let "), this.pattern(pattern), text(" = "), this.expr(operation)]
                                }
                                (None, Some(operation)) => vec![this.expr(operation)],
                                _ => vec![text("else")],
                            };
                            this.arm_with(left, &arm.body)
                        }));
                    }
                    body.push(this.leading_in_block(span.end));
                    concat(body)
                });
                concat(vec![text("select {"), indent(body), Doc::Hardline, text("}")])
            }
            ExprKind::Tuple(items) => {
                let items: Vec<(Span, Doc)> = items.iter().map(|e| (e.span, self.expr(e))).collect();
                if items.len() == 1 {
                    let (_, item) = items.into_iter().next().unwrap();
                    return concat(vec![text("("), item, text(",)")]);
                }
                self.list("(", items, ")")
            }
            ExprKind::Array(items) => {
                let items = items.iter().map(|e| (e.span, self.expr(e))).collect();
                self.list("[", items, "]")
            }
            ExprKind::Set(items) => {
                let items = items.iter().map(|e| (e.span, self.expr(e))).collect();
                concat(vec![text("Set"), self.list("[", items, "]")])
            }
            ExprKind::Map(entries) => {
                if entries.is_empty() {
                    return text("[:]");
                }
                let items = entries
                    .iter()
                    .map(|(k, v)| (k.span.to(v.span), concat(vec![self.expr(k), text(": "), self.expr(v)])))
                    .collect();
                self.list("[", items, "]")
            }
            ExprKind::Closure(closure) if self.arrow(closure, expr.span) => {
                // `x => body`, its body laid out as an assignment's (21.3).
                let names: Vec<&str> = closure.params.iter().map(|p| p.name.name.as_str()).collect();
                let head = match names.as_slice() {
                    [one] => text(one.to_string()),
                    _ => text(format!("({})", names.join(", "))),
                };
                let body = closure.body.tail.as_deref().expect("an arrow has one expression");
                self.assignment(head, "=>", body)
            }
            ExprKind::Closure(closure) => {
                let params = closure
                    .params
                    .iter()
                    .map(|p| {
                        let end = p.ty.as_ref().map_or(p.name.span.end, |t| t.span.end);
                        let doc = match &p.ty {
                            None => text(p.name.name.clone()),
                            Some(ty) => {
                                let mode = match p.mode {
                                    Mode::Value => String::new(),
                                    mode => format!("{} ", mode.keyword()),
                                };
                                let dots = if p.variadic { "..." } else { "" };
                                concat(vec![text(format!("{}: {mode}{dots}", p.name.name)), self.ty(ty)])
                            }
                        };
                        (Span::new(p.name.span.start, end), doc)
                    })
                    .collect();
                let mut docs = vec![];
                if closure.is_unsafe {
                    docs.push(text("unsafe "));
                }
                docs.push(self.list("(", params, ")"));
                if let Some(result) = &closure.result
                    && !is_unit(result)
                {
                    docs.push(text(": "));
                    docs.push(self.given(result));
                }
                docs.push(text(" "));
                docs.push(self.value_block(&closure.body));
                concat(docs)
            }
            ExprKind::Construct(name, value) => concat(vec![text(format!("{name}(")), self.expr(value), text(")")]),
            ExprKind::Spawn(call, detached) => {
                concat(vec![text(if *detached { "spawn detached " } else { "spawn " }), self.expr(call)])
            }
            ExprKind::Unsafe(block) => concat(vec![text("unsafe "), self.value_block(block)]),
            ExprKind::Recover(block) => concat(vec![text("recover "), self.value_block(block)]),
            ExprKind::Within(limits, block) => {
                let mut parts = vec![text("within ")];
                for (index, limit) in limits.iter().enumerate() {
                    if index > 0 {
                        parts.push(text(", "));
                    }
                    parts.push(self.expr(limit));
                }
                parts.extend([text(" "), self.value_block(block)]);
                concat(parts)
            }
            ExprKind::For(header, body) => {
                let head = self.for_head(header);
                concat(vec![head, self.value_block(body)])
            }
            ExprKind::SyncLiteral(path, literal) => concat(vec![text(path_text(path)), self.expr(literal)]),
            // Code the compiler writes for a template, never in a file.
            ExprKind::Template(_) | ExprKind::TemplateWrite { .. } | ExprKind::TemplateInclude { .. } => {
                text(self.source(expr.span).to_string())
            }
        }
    }

    /// The operands of a run of left-associative operators of one
    /// precedence level, with the operator before each but the first.
    fn binary_chain(&mut self, expr: &Expr, chain: usize, top: bool, out: &mut Vec<(Option<BinOp>, Doc)>) {
        if let ExprKind::Binary(op, left, right) = &expr.kind
            && level(*op) == chain
            && (top || !self.parenthesized(expr))
        {
            self.binary_chain(left, chain, false, out);
            let right = if top { self.expr(right) } else { self.operand(right) };
            out.push((Some(*op), right));
            return;
        }
        let doc = self.operand(expr);
        out.push((None, doc));
    }

    /// The base of a postfix operation, parenthesized when it is an
    /// operation itself.
    fn postfix_base(&mut self, base: &Expr) -> Doc {
        let doc = self.expr(base);
        let needs = !self.parenthesized(base)
            && matches!(base.kind, ExprKind::Binary(..) | ExprKind::Unary(..) | ExprKind::Closure(_));
        if needs { concat(vec![text("("), doc, text(")")]) } else { doc }
    }

    /// A chain of field accesses, calls and `?`: one group that, when it
    /// breaks, puts each `.segment` on its own line.
    fn chain(&mut self, expr: &Expr) -> Doc {
        let mut links = Vec::new();
        let mut current = expr;
        let head = loop {
            match &current.kind {
                ExprKind::Field(base, _) | ExprKind::TupleSlot(base, _) | ExprKind::Try(base)
                    if !self.parenthesized(current) || std::ptr::eq(current, expr) =>
                {
                    links.push(current);
                    current = base;
                }
                ExprKind::Call { callee, .. } if !self.parenthesized(current) || std::ptr::eq(current, expr) => {
                    links.push(current);
                    current = callee;
                }
                _ => break current,
            }
        };
        links.reverse();
        let dots = links.iter().filter(|l| matches!(l.kind, ExprKind::Field(..) | ExprKind::TupleSlot(..))).count();
        // A path such as `repository.find` starts the chain at its last dot
        // when other segments follow.
        let (head_doc, path_tail) = match &head.kind {
            ExprKind::Path(segments) if segments.len() > 1 && dots > 0 && !self.parenthesized(head) => {
                let (last, rest) = segments.split_last().unwrap();
                (text(path_text(rest)), Some(last.name.clone()))
            }
            _ => (self.postfix_base(head), None),
        };
        let breakable = dots + usize::from(path_tail.is_some()) >= 2;
        let mut head_doc = head_doc;
        let mut tail = Vec::new();
        if let Some(name) = path_tail {
            tail.push(Doc::Softzero);
            tail.push(text(format!(".{name}")));
        }
        let mut after_try = false;
        for link in links {
            match &link.kind {
                ExprKind::Field(_, name) => {
                    tail.push(Doc::Softzero);
                    tail.push(text(format!(".{}", name.name)));
                }
                ExprKind::TupleSlot(_, slot) => {
                    tail.push(Doc::Softzero);
                    tail.push(text(format!(".{slot}")));
                }
                // `value? ?` would lex as `??`.
                ExprKind::Try(_) if after_try => {
                    let inner = std::mem::take(&mut tail);
                    head_doc = concat(vec![text("("), head_doc, concat(inner), text(")?")]);
                }
                ExprKind::Try(_) => tail.push(text("?")),
                ExprKind::Call { args, .. } => {
                    let items = args.iter().map(|a| (a.span, self.argument(a))).collect();
                    tail.push(self.list("(", items, ")"));
                }
                _ => unreachable!("chain links are postfix operations"),
            }
            after_try = matches!(link.kind, ExprKind::Try(_));
        }
        if !breakable {
            let tail: Vec<Doc> = tail.into_iter().filter(|d| !matches!(d, Doc::Softzero)).collect();
            return concat(std::iter::once(head_doc).chain(tail).collect());
        }
        group(concat(vec![head_doc, indent(concat(tail))]))
    }

    /// The program's annotations (27.13): each on its own line before a
    /// declaration, or `inline` before a parameter's name.
    fn uses(&mut self, uses: &[AnnotationUse], inline: bool) -> Doc {
        let mut parts = Vec::new();
        for annotation in uses {
            let path: Vec<&str> = annotation.path.iter().map(|segment| segment.name.as_str()).collect();
            parts.push(text(format!("@{}", path.join("."))));
            if !annotation.args.is_empty() {
                let items = annotation.args.iter().map(|a| (a.span, self.argument(a))).collect();
                parts.push(self.list("(", items, ")"));
            }
            parts.push(if inline { text(" ") } else { Doc::Hardline });
        }
        concat(parts)
    }

    fn argument(&mut self, arg: &Arg) -> Doc {
        let mut prefix = String::new();
        if let Some(name) = &arg.name {
            prefix.push_str(&format!("{}: ", name.name));
        }
        if arg.mode != Mode::Value {
            prefix.push_str(arg.mode.keyword());
            prefix.push(' ');
        }
        if arg.spread {
            prefix.push_str("...");
        }
        concat(vec![text(prefix), self.expr(&arg.value)])
    }

    fn field_init(&mut self, field: &FieldInit) -> (Span, Doc) {
        match &field.value {
            None => (field.name.span, text(field.name.name.clone())),
            Some(value) => {
                (field.name.span.to(value.span), self.assignment_like(text(format!("{}:", field.name.name)), value))
            }
        }
    }

    /// `name: value` inside a record.
    fn assignment_like(&mut self, left: Doc, value: &Expr) -> Doc {
        let right = self.expr(value);
        concat(vec![left, text(" "), right])
    }

    fn arm(&mut self, arm: &MatchArm) -> Doc {
        let mut left = vec![self.pattern(&arm.pattern)];
        if let Some(guard) = &arm.guard {
            left.push(text(" if "));
            left.push(self.expr(guard));
        }
        self.arm_with(left, &arm.body)
    }

    fn arm_with(&mut self, left: Vec<Doc>, body: &ArmBody) -> Doc {
        match body {
            ArmBody::Expr(body) if self.opens_brackets(body) => {
                concat(vec![concat(left), text(" => "), self.expr(body)])
            }
            ArmBody::Expr(body) => {
                let right = self.expr(body);
                group(concat(vec![concat(left), text(" =>"), indent(concat(vec![Doc::Softline, right]))]))
            }
            ArmBody::Statement(stmt) => concat(vec![concat(left), text(" => "), self.stmt(stmt)]),
        }
    }

    // ---- patterns ----------------------------------------------------------

    fn pattern(&mut self, pattern: &Pattern) -> Doc {
        match &pattern.kind {
            PatternKind::Wildcard => text("_"),
            // One line when it fits, and a break after each `|` when not.
            PatternKind::Or(alternatives) => {
                let mut docs = Vec::new();
                for (index, alternative) in alternatives.iter().enumerate() {
                    let doc = self.pattern(alternative);
                    if index == 0 {
                        docs.push(doc);
                    } else {
                        docs.push(text(" |"));
                        docs.push(indent(concat(vec![Doc::Softline, doc])));
                    }
                }
                group(concat(docs))
            }
            PatternKind::Binding(name) => text(name.name.clone()),
            PatternKind::Loan(mode, name) => text(format!("{} {}", mode.keyword(), name.name)),
            PatternKind::Literal(expr) => self.expr(expr),
            PatternKind::None => text("none"),
            PatternKind::Tuple(items) => {
                let items = items.iter().map(|p| (p.span, self.pattern(p))).collect();
                self.list("(", items, ")")
            }
            PatternKind::Constructor { path, args } => {
                let items = args.iter().map(|p| (p.span, self.pattern(p))).collect();
                concat(vec![text(path_text(path)), self.list("(", items, ")")])
            }
            PatternKind::Record { path, fields, rest } => {
                let mut items: Vec<(Span, Doc)> = fields
                    .iter()
                    .map(|f| match &f.pattern {
                        None => (f.name.span, text(f.name.name.clone())),
                        Some(Pattern { kind: PatternKind::Loan(mode, name), .. }) if name.name == f.name.name => {
                            (f.name.span, text(format!("{} {}", mode.keyword(), name.name)))
                        }
                        Some(pattern) => {
                            let doc = concat(vec![text(format!("{}: ", f.name.name)), self.pattern(pattern)]);
                            (f.name.span.to(pattern.span), doc)
                        }
                    })
                    .collect();
                if *rest {
                    let after = |f: &FieldPattern| f.pattern.as_ref().map_or(f.name.span, |p| p.span).end;
                    let open = || self.brace(path.last().map_or(pattern.span.start, |p| p.span.end)) + 1;
                    let dots = self.closing(fields.last().map_or_else(open, after), '.');
                    items.push((Span::new(dots, dots + 2), text("..")));
                }
                concat(vec![text(format!("{} ", path_text(path))), self.record_items(items, *rest)])
            }
            PatternKind::Path(path) => text(path_text(path)),
            PatternKind::Array { items, rest } => {
                let mut items: Vec<(Span, Doc)> = items.iter().map(|p| (p.span, self.pattern(p))).collect();
                if let Some(rest) = rest {
                    let dots = self.closing(items.last().map_or(pattern.span.start, |(span, _)| span.end), '.');
                    let end = rest.as_ref().map_or(dots + 2, |(_, name)| name.span.end);
                    let doc = match rest {
                        None => text(".."),
                        Some((Mode::Ref, name)) => text(format!("..ref {}", name.name)),
                        Some((_, name)) => text(format!("..{}", name.name)),
                    };
                    items.push((Span::new(dots, end), doc));
                }
                self.list("[", items, "]")
            }
            PatternKind::Member { ty, inner } => concat(vec![self.ty(ty), text("("), self.pattern(inner), text(")")]),
        }
    }

    // ---- lists -------------------------------------------------------------

    /// A delimited list (21.3): one line when it fits, otherwise one item
    /// per line with a trailing comma.
    fn list(&mut self, open: &str, items: Vec<(Span, Doc)>, close: &str) -> Doc {
        self.list_then(open, items, close, concat(Vec::new()))
    }

    /// A list and what follows it on its last line, which must fit there
    /// for the list to stay on one line.
    fn list_then(&mut self, open: &str, items: Vec<(Span, Doc)>, close: &str, then: Doc) -> Doc {
        if items.is_empty() {
            return concat(vec![text(format!("{open}{close}")), then]);
        }
        let count = items.len();
        let (first, last) = (items[0].0.start, items[count - 1].0.end);
        let delimiters = (open.chars().last().unwrap_or('('), close.chars().next().unwrap_or(')'));
        let outer = self.bound(first, delimiters.0, last, delimiters.1);
        let mut body = vec![Doc::Softzero];
        for (index, (span, doc)) in items.into_iter().enumerate() {
            body.push(self.above(span));
            body.push(doc);
            if index + 1 < count {
                body.push(text(","));
                body.push(self.trailing(span.end));
                body.push(Doc::Softline);
            } else {
                body.push(if_break(text(","), concat(Vec::new())));
                body.push(self.trailing(span.end));
            }
        }
        body.push(self.leading_in_list(delimiters.1));
        (self.floor, self.ceiling) = outer;
        group(concat(vec![text(open), indent(concat(body)), Doc::Softzero, text(close), then]))
    }

    /// `{ a, b }` on one line, or one field per line without commas.
    fn record_body(&mut self, items: Vec<(Span, Doc)>) -> Doc {
        self.record_items(items, false)
    }

    /// The same, for a pattern whose last item may be `..`: a line that begins
    /// with it goes on from the one before (5.2), which ends with a comma then.
    fn record_items(&mut self, items: Vec<(Span, Doc)>, rest: bool) -> Doc {
        if items.is_empty() {
            return text("{}");
        }
        let count = items.len();
        let outer = self.bound(items[0].0.start, '{', items[count - 1].0.end, '}');
        let mut body = vec![Doc::Softline];
        for (index, (span, doc)) in items.into_iter().enumerate() {
            body.push(self.above(span));
            body.push(doc);
            if index + 1 < count {
                let comma = rest && index + 2 == count;
                body.push(if comma { text(",") } else { if_break(concat(Vec::new()), text(",")) });
                body.push(self.trailing(span.end));
                body.push(Doc::Softline);
            } else {
                body.push(self.trailing(span.end));
            }
        }
        body.push(self.leading_in_list('}'));
        (self.floor, self.ceiling) = outer;
        group(concat(vec![text("{"), indent(concat(body)), Doc::Softline, text("}")]))
    }
}

/// Where a name begins with the annotations before it.
fn marked(annotations: &[Annotation], uses: &[AnnotationUse], name: u32) -> u32 {
    annotations.iter().map(|a| a.span.start).chain(uses.iter().map(|u| u.span.start)).fold(name, u32::min)
}

/// An item from its annotations on.
fn annotated_span(item: &Item) -> Span {
    let span = item_span(item);
    let start = match item {
        Item::Fn(f) => marked(&f.annotations, &f.uses, span.start),
        Item::Type(t) => marked(&t.annotations, &t.uses, span.start),
        Item::Enum(e) => marked(&[], &e.uses, span.start),
        Item::Trait(t) => marked(&[], &t.uses, span.start),
        _ => span.start,
    };
    Span::new(start, span.end)
}

/// A field from its annotations to its default.
fn field_span(field: &FieldDecl) -> Span {
    let end = field.default.as_ref().map_or(field.ty.span.end, |d| d.span.end);
    Span::new(marked(&field.annotations, &field.uses, field.name.span.start), end)
}

fn strip_last_hardline(doc: Doc) -> Doc {
    match doc {
        Doc::Concat(mut docs) => {
            while matches!(docs.last(), Some(Doc::Hardline)) {
                docs.pop();
            }
            // One that had code after it on its line, and has none now.
            if let Some(Doc::Text(comment)) = docs.last_mut()
                && comment.starts_with("/*")
            {
                comment.truncate(comment.trim_end().len());
            }
            Doc::Concat(docs)
        }
        doc => doc,
    }
}

fn path_text(segments: &[Ident]) -> String {
    segments.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(".")
}

fn is_unit(ty: &TypeExpr) -> bool {
    matches!(&ty.kind, TypeKind::Path { segments, args } if args.is_empty() && path_text(segments) == "Unit")
}

/// The precedence level of a binary operator, as the parser reads it.
fn level(op: BinOp) -> usize {
    match op {
        BinOp::Or => 0,
        BinOp::And => 1,
        BinOp::Eq | BinOp::Ne => 2,
        BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge | BinOp::In => 3,
        BinOp::Range | BinOp::RangeInclusive => 4,
        BinOp::BitOr => 5,
        BinOp::BitXor => 6,
        BinOp::BitAnd => 7,
        BinOp::Shl | BinOp::Shr => 8,
        BinOp::Add | BinOp::Sub => 9,
        BinOp::Mul | BinOp::Div | BinOp::Rem => 10,
    }
}

/// Annotations, each on its own line before what they annotate.
fn annotations(annotations: &[Annotation]) -> Doc {
    let mut parts = Vec::new();
    for annotation in annotations {
        let argument = match &annotation.argument {
            None => String::new(),
            Some(AnnotationArg::Text(text)) => format!("({})", crate::lexer::literal(text)),
            Some(AnnotationArg::Int(value)) => format!("({value})"),
        };
        parts.push(text(format!("@{}{argument}", annotation.name.name)));
        parts.push(Doc::Hardline);
    }
    concat(parts)
}

pub(crate) fn item_span(item: &Item) -> Span {
    match item {
        Item::Const(c) => c.span,
        Item::Fn(f) => f.span,
        Item::Type(t) => t.span,
        Item::Alias(a) => a.span,
        Item::Enum(e) => e.span,
        Item::Trait(t) => t.span,
        Item::Impl(i) => i.span,
        Item::Test(node) => node.span(),
        Item::Derive(d) => d.span,
    }
}

#[cfg(test)]
mod tests {
    use crate::diag::Diagnostics;
    use crate::source::SourceMap;
    use std::path::Path;

    fn format(source: &str) -> String {
        let mut sources = SourceMap::default();
        let file = sources.add(Path::new("test.to"), source.to_string());
        let mut diags = Diagnostics::default();
        super::format(sources.file(file), &mut diags).unwrap_or_else(|| panic!("{}", diags.render(&sources)))
    }

    /// A closure whose block holds one expression is written with an arrow
    /// (11.8, 21.3); one with types, `unsafe`, a statement, a comment or a
    /// block as its value keeps its block, and an arrow stays one.
    #[test]
    fn arrows() {
        let pairs = [
            ("let a=xs.map((x){x*2})\n", "let a = xs.map(x => x * 2)\n"),
            ("let c=(p,q){p+q}\nlet d=(){42}\n", "let c = (p, q) => p + q\nlet d = () => 42\n"),
            ("let e=(m){(n){m+n}}\n", "let e = m => n => m + n\n"),
            ("let p=xs.map((x)=>x+1)\n", "let p = xs.map(x => x + 1)\n"),
            ("let h=(x:Int):Int{x*3}\n", "let h = (x: Int): Int { x * 3 }\n"),
            ("let i=unsafe (x:Int){x}\n", "let i = unsafe (x: Int) { x }\n"),
            ("let j=xs.map((x){{x}})\n", "let j = xs.map((x) { { x } })\n"),
            ("let g=f((x){let y=x\ny})\n", "let g = f(\n    (x) {\n        let y = x\n        y\n    },\n)\n"),
            ("let f=f((x){\n// twice\nx*2})\n", "let f = f(\n    (x) {\n        // twice\n        x * 2\n    },\n)\n"),
            // An arrow's `for` gives its values: it is never written back as a block.
            ("let k=rows.map(row=>for v in row{v*10})\n", "let k = rows.map(row => for v in row { v * 10 })\n"),
            // Its body takes all that follows it, so more of the expression puts it in parentheses.
            (
                "let m=(x){x}??other\nlet l=(maybe??(x){x})(3)\n",
                "let m = (x => x) ?? other\nlet l = (maybe ?? x => x)(3)\n",
            ),
            (
                "let o=items.map((item){item.first + item.second + item.third + item.fourth + item.fifth + item.sixth + item.seventh})\n",
                "let o = items.map(\n    item =>\n        item.first + item.second + item.third + item.fourth + item.fifth + item.sixth + item.seventh,\n)\n",
            ),
        ];
        for (input, output) in pairs {
            assert_eq!(format(input), output, "{input}");
            assert_eq!(format(output), output, "{output}");
        }
    }

    /// A list that ends in dots is one that parses when it takes several
    /// lines too: only a record's pattern has no comma between its lines, and
    /// one that begins with `..` goes on from the line before.
    #[test]
    fn lists_that_end_in_dots() {
        let long = "a_name_that_is_rather_long, another_name_that_is_long, one_more_of_these_names, the_last_of_them";
        let fields = "a_name_that_is_rather_long: 1, another_name_that_is_long: ref other, one_more_of_these_names";
        let types = "a_name_that_is_rather_long: Int32, another_name_that_is_long: Int32, one_more: Int32";
        let sources = [
            format!(
                "match v {{\n    Shape {{ {fields}, .. }} => 1\n    Shape {{ {long}, // the rest\n    .. }} => 2\n}}\n"
            ),
            format!("let Shape {{ {long}, .. }} = v\nfor Shape {{ {long}, .. }} in vs {{}}\n"),
            format!(
                "match v {{\n    [{long}, ..] => 1\n    [{long}, ..rest] => 2\n    [{long}, ..ref rest] => 3\n}}\n"
            ),
            format!("match v {{\n    Kind.Shape(Shape {{ {long}, .. }}, [{long}, ..]) => 1\n}}\n"),
            format!("f({long}, ...rest)\n"),
            format!("fn f({types}, the_last_of_them: ...Int) {{}}\n"),
            format!("extern fn f({types}, the_last_of_them: Int32, ...): Int32\n"),
            format!("type F = extern fn({}...): Int32\n", "Int32, ".repeat(12)),
        ];
        for source in sources {
            // What does not parse, `format` refuses.
            let once = format(&source);
            assert!(once.lines().count() > source.lines().count() + 2, "in several lines: {once}");
            assert_eq!(format(&once), once, "{source}");
        }
        assert_eq!(
            format(&format!("let Shape {{ {long}, .. }} = v\nlet Shape {{ a, .. }} = v\n")),
            "let Shape {\n    a_name_that_is_rather_long\n    another_name_that_is_long\n    one_more_of_these_names\n    the_last_of_them,\n    ..\n} =\n    v\nlet Shape { a, .. } = v\n"
        );
    }

    /// The pairs of 21.7.
    #[test]
    fn corpus() {
        let pairs = [
            ("fn add( a:Int,b:Int):Int {a+b}\n", "fn add(a: Int, b: Int): Int {\n    a + b\n}\n"),
            ("let values=[\n1,\n2\n]\n", "let values = [1, 2]\n"),
            ("import zeta\nimport alpha as a\nfn main(){}\n", "import alpha as a\nimport zeta\n\nfn main() {}\n"),
            ("let values=[1, // first\n2]\n", "let values = [\n    1,  // first\n    2,\n]\n"),
            // A list inside an item leaves the item's comments where they are.
            (
                "type T={a:Int\n/// The b.\nb:Array[String]}\n",
                "type T = {\n    a: Int\n    /// The b.\n    b: Array[String]\n}\n",
            ),
            (
                "f([1], // after one\n// before two\n[2])\n",
                "f(\n    [1],  // after one\n    // before two\n    [2],\n)\n",
            ),
            ("type Loader=fn():Result[Option[Int],IoError]\n", "type Loader = fn(): Int? ! IoError\n"),
            (
                "fn make():impl Iterator[Int]+Send{build()}\n",
                "fn make(): impl Iterator[Int] + Send {\n    build()\n}\n",
            ),
            ("let inverse=- -value\nlet nested=value? ?\n", "let inverse = -(-value)\nlet nested = (value?)?\n"),
            ("type Nested=(T!E)!F\n", "type Nested = (T ! E) ! F\n"),
            ("type Twice=(Int?)?\n", "type Twice = (Int?)?\n"),
            (
                "enum E {\n/// One.\nPair(Int, Int)\n/// Two.\nPlain\n}\n",
                "enum E {\n    /// One.\n    Pair(Int, Int)\n    /// Two.\n    Plain\n}\n",
            ),
            (
                "let double=(n:Int):Int{n*2}\nlet larger=if a>b{a}else{b}\n",
                "let double = (n: Int): Int { n * 2 }\nlet larger = if a > b { a } else { b }\n",
            ),
            // A comment that no list takes is above what holds it, and not of what follows.
            ("let a=(/// one\n3)\n/// Two.\nfn f(){}\n", "/// one\nlet a = (3)\n\n/// Two.\nfn f() {}\n"),
            (
                "type R={a:Int=(3/* a */)\nb:Int=(x // b\n)\nc:Int}\n",
                "type R = {\n    /* a */ a: Int = (3)\n    // b\n    b: Int = (x)\n    c: Int\n}\n",
            ),
            ("fn g(){\nlet a=(4/* c */)}\n", "fn g() {\n    /* c */ let a = (4)\n}\n"),
            ("fn g(){\nlet a=4\n/* c */}\n", "fn g() {\n    let a = 4\n    /* c */\n}\n"),
            ("let a=b+// one\nc // two\nlet d=e\n", "// one\nlet a = b + c  // two\nlet d = e\n"),
            // A literal keeps its parentheses as any other expression, and no more.
            (
                "let a=(3)\nlet b=(('c'))\nlet c=[(2.5),(\"t{(d)}\")]\nlet d=($(ls))\nlet e=-(1).max((2))\n",
                "let a = (3)\nlet b = ('c')\nlet c = [(2.5), (\"t{(d)}\")]\nlet d = ($(ls))\nlet e = -(1).max((2))\n",
            ),
            ("let a=(\n// why\n7)\nlet b=1\n", "// why\nlet a = (7)\nlet b = 1\n"),
            // The empty lines after one are not those in what it is above.
            (
                "let a=[\n// one\nmatch c{1=>2\n\n// two\n\n_=>3},\n// three\n\n4]\n",
                "let a = [\n    // one\n    match c {\n        1 => 2\n        // two\n\n        _ => 3\n    },\n    // three\n\n    4,\n]\n",
            ),
            // One beside an element is not of those before it on the line.
            (
                "let a=[b,c,(d // e\n)]\nlet f=[g/* h */,i // j\n]\n",
                "let a = [\n    b,\n    c,\n    // e\n    (d),\n]\nlet f = [\n    g, /* h */\n    i,  // j\n]\n",
            ),
            // One above an argument is not of the block in it.
            (
                "let a=[\n// one\nb(1,(v:Int):Int{v}),\n// two\nif c{1}else{2},\n// three\nmatch c{\n// four\n1=>2\n_=>3}]\n",
                "let a = [\n    // one\n    b(1, (v: Int): Int { v }),\n    // two\n    if c { 1 } else { 2 },\n    // three\n    match c {\n        // four\n        1 => 2\n        _ => 3\n    },\n]\n",
            ),
            (
                "let a=if (b/* c */){1}else{2}\nlet d=match (b// e\n){1=>2\n_=>3}\n",
                "/* c */ let a = if (b) { 1 } else { 2 }\n// e\nlet d = match (b) {\n    1 => 2\n    _ => 3\n}\n",
            ),
            // One after the last element stays in its list, as an element commented out.
            ("let a=[\n1,\n// 2,\n// 3,\n]\n", "let a = [\n    1,\n    // 2,\n    // 3,\n]\n"),
            (
                "f(a,b:2 // c\n// d: 3\n)\nlet m=[\"a\":1\n/* \"b\": 2 */]\n",
                "f(\n    a,\n    b: 2,  // c\n    // d: 3\n)\nlet m = [\n    \"a\": 1,\n    /* \"b\": 2 */\n]\n",
            ),
            (
                "/// Adds.\nfn f(\na:Int,\n/// b: Int,\n):Int{a}\nlet u=U{a:1\n// b: 2\n}\n",
                "/// Adds.\nfn f(\n    a: Int,\n    /// b: Int,\n): Int {\n    a\n}\n\nlet u = U {\n    a: 1\n    // b: 2\n}\n",
            ),
            (
                "let U{a,\n// b\n../* c */}=u\nlet [d,..// e\n]=u\n",
                "let U {\n    a,\n    // b\n    .. /* c */\n} =\n    u\nlet [\n    d,\n    ..,  // e\n] =\n    u\n",
            ),
            ("impl A for B{\n// none\n}\n", "impl A for B {\n    // none\n}\n"),
            // One in the header of a declaration is not of its first member, nor of the next variant.
            (
                "impl A for/* a */B{\nfn f(self){}}\nenum E{\nC/* c */(Int)\nD}\n",
                "/* a */ impl A for B {\n    fn f(self) {}\n}\n\nenum E {\n    /* c */ C(Int)\n    D\n}\n",
            ),
            (
                "fn f(a:// one\nfn(var Int):Int ! // two\nString){}\n",
                "fn f(\n    // one\n    // two\n    a: fn(var Int): Int ! String,\n) {}\n",
            ),
            // The comments of an import go with it when it is sorted; those of a section stay.
            (
                "import c // three\n// One.\n// tondo: allow W1001: kept\nimport a\nimport b // two\n",
                "// One.\n// tondo: allow W1001: kept\nimport a\nimport b  // two\nimport c  // three\n",
            ),
            (
                "// The file.\n\n// B.\nimport b\nimport a\n\n// More.\n\nimport d // d\nimport c\n/// F.\nfn f(){}\n",
                "// The file.\n\nimport a\n// B.\nimport b\n\n// More.\n\nimport c\nimport d  // d\n\n/// F.\nfn f() {}\n",
            ),
            // The comment that opens the file stays there, right above an import too, but for what this is allowed.
            (
                "#!/usr/bin/env tondo\n// The file,\n// told.\nimport b\nimport a // a\n",
                "#!/usr/bin/env tondo\n\n// The file,\n// told.\nimport a  // a\nimport b\n",
            ),
            (
                "// The file.\n// tondo: allow W1001: kept\n// More.\nimport b\nimport a\n",
                "// The file.\nimport a\n// tondo: allow W1001: kept\n// More.\nimport b\n",
            ),
            (
                "import d // tondo: allow W1001: kept\n// Section.\n\n// tondo: allow W1001: next\n\n// B.\nimport b\nimport a\n",
                "import d  // tondo: allow W1001: kept\n\n// Section.\n\nimport a\n// tondo: allow W1001: next\n// B.\nimport b\n",
            ),
            ("import d\n\n// C.\nimport c\nimport b\n", "import d\n\nimport b\n// C.\nimport c\n"),
            // A comment above an `else` goes into the branch that follows.
            (
                "let sign=if n>0{\"positive\"}\n// Below zero.\nelse{\"zero\"}\n",
                "let sign = if n > 0 {\n    \"positive\"\n} else {\n    // Below zero.\n    \"zero\"\n}\n",
            ),
            // One in a condition does not, and one that fits stays on its line.
            ("let a=if b{1}else if /* c */d{2}else{3}\n", "/* c */ let a = if b { 1 } else if d { 2 } else { 3 }\n"),
            (
                "fn g(){\nif a{f()}\n// two\nelse if (b// three\n){g()}}\n",
                "fn g() {\n    // three\n    if a {\n        f()\n    } else if (b) {\n        // two\n        g()\n    }\n}\n",
            ),
            (
                "@symbol( \"printf\" ) pub extern fn print(format:CString,...):CInt\n",
                "@symbol(\"printf\")\npub extern fn print(format: CString, ...): CInt\n",
            ),
            (
                "@packed @align(8) extern type Header={@count(4) name:Byte\nnext:Pointer[Header]?}\nextern type Handle\n",
                "@packed\n@align(8)\nextern type Header = {\n    @count(4)\n    name: Byte\n    next: Pointer[Header]?\n}\n\nextern type Handle\n",
            ),
            ("type Made=(fn():Int)|String\n", "type Made = fn(): Int | String\n"),
            ("type Made=fn():(Int|String)\n", "type Made = fn(): (Int | String)\n"),
            ("let f=(x:Int):(Int|String){x}\n", "let f = (x: Int): (Int | String) { x }\n"),
            ("type Compare=extern fn(Int,Int,...):Int\n", "type Compare = extern fn(Int, Int, ...): Int\n"),
            // A signature too long for a line breaks its parameters, not its
            // result at `!`.
            (
                "pub fn createTemporaryDirectory(directory: String? = none, pattern: String = \"\"): String ! __fs.FsError {}\n",
                "pub fn createTemporaryDirectory(\n    directory: String? = none,\n    pattern: String = \"\",\n): String ! __fs.FsError {}\n",
            ),
            // A text keeps its braces twice, where the language reads it and
            // where the program does.
            (
                "type T={\n@name(\"in {{progress}}\")\na:Int\n@help(\"a {{b}}\") b:Int=f(\"{{c}}\")\n}\n@path(\"/{{id}}\")\nfn g(){}\n",
                "type T = {\n    @name(\"in {{progress}}\")\n    a: Int\n    @help(\"a {{b}}\")\n    b: Int = f(\"{{c}}\")\n}\n\n@path(\"/{{id}}\")\nfn g() {}\n",
            ),
            ("pub const  Limit:Int=1<<4\nconst Name=\"x\"\n", "pub const Limit: Int = 1 << 4\n\nconst Name = \"x\"\n"),
            // The annotations of a trait stay, below its comment.
            (
                "/// What greets.\n@plugin.Contract pub trait Greeter{fn greet(self):String}\n",
                "/// What greets.\n@plugin.Contract\npub trait Greeter {\n    fn greet(self): String\n}\n",
            ),
            // A comment stays by the argument of an annotation that it is of; one
            // between annotations goes above them.
            (
                "// above\n@http.Get(\n\"/a\", // why\n)\n// between\n@Two(\n// first\n1, b: 2,\n// last\n)\nfn a(\nx: Int, // of x\n) {\n// in it\n}\n",
                "// above\n// between\n@http.Get(\n    \"/a\",  // why\n)\n@Two(\n    // first\n    1,\n    b: 2,\n    // last\n)\nfn a(\n    x: Int,  // of x\n) {\n    // in it\n}\n",
            ),
            (
                "@Two(a: 1, // one\n) type T = {}\n\n@Two(1, /* one */ 2) enum E { A }\n@Two(1 // two\n) trait Q {}\n",
                "@Two(\n    a: 1,  // one\n)\ntype T = {}\n\n@Two(1, /* one */ 2)\nenum E {\n    A\n}\n\n@Two(\n    1,  // two\n)\ntrait Q {}\n",
            ),
        ];
        for (input, output) in pairs {
            assert_eq!(format(input), output, "formatting {input:?}");
            assert_eq!(format(output), output, "formatting it again");
        }
    }

    /// A script's dependency lines stay at its top, as and where they are
    /// written, with a blank line after them, when its imports are sorted
    /// (21.4).
    #[test]
    fn dependency_header() {
        let lines = "// tondo: dependency zeta = { path = \"../zeta\" }\n//   tondo: dependency http={ git = \"https://github.com/acme/http\",tag=\"v1\" }";
        let source = format!(
            "#!/usr/bin/env tondo\n{lines}\nimport std.console\nimport http.client\n\nconsole.println(\"x\")\n"
        );
        let formatted = format!(
            "#!/usr/bin/env tondo\n\n{lines}\n\nimport http.client\nimport std.console\n\nconsole.println(\"x\")\n"
        );
        assert_eq!(format(&source), formatted);
        assert_eq!(format(&formatted), formatted);

        let allow = "// tondo: allow W1001: kept";
        let expected = formatted.replace("import std.console", &format!("{allow}\nimport std.console"));
        for header in [format!("{lines}\n{allow}"), format!("{allow}\n{lines}")] {
            assert_eq!(format(&source.replace(lines, &header)), expected);
        }
        assert_eq!(format(&expected), expected);
    }

    /// A list stays flat when it ends at column 99 or 100, and breaks at 101.
    #[test]
    fn width() {
        for (end, flat) in [(99, true), (100, true), (101, false)] {
            // `let values = [` is 14 columns and `]` one more.
            let item = "x".repeat(end - 15);
            let source = format!("let values = [{item}]\n");
            let expected = if flat { source.clone() } else { format!("let values = [\n    {item},\n]\n") };
            assert_eq!(format(&source), expected, "a list ending at column {end}");
        }
    }

    /// The standard modules written in Tondo are formatted.
    #[test]
    fn standard_modules() {
        for (path, source) in crate::stdlib::sources() {
            assert_eq!(format(source), source, "std/{path}.to is not formatted: run `tondo fmt` on it");
        }
    }

    /// Formatting the test programs twice changes nothing the second time,
    /// and the first keeps every annotation.
    #[test]
    fn idempotent() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/cases");
        let mut paths = Vec::new();
        let mut dirs = vec![root];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|e| e == "to") {
                    paths.push(path);
                }
            }
        }
        for path in paths {
            let source = std::fs::read_to_string(&path).unwrap();
            let mut sources = SourceMap::default();
            let file = sources.add(&path, source);
            let Some(once) = super::format(sources.file(file), &mut Diagnostics::default()) else { continue };
            assert_eq!(format(&once), once, "{} is not formatted the same twice", path.display());
            // And it keeps every annotation.
            let formatted = sources.add(&path, once);
            let annotations = |file| {
                let tokens = crate::lexer::lex(sources.file(file), None, &mut Diagnostics::default());
                tokens.iter().filter(|token| token.tok == crate::lexer::Tok::At).count()
            };
            assert_eq!(annotations(formatted), annotations(file), "formatting {} drops an annotation", path.display());
        }
    }
}
