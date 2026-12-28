//! Compiler diagnostics (spec 22).

use crate::source::{SourceFile, SourceMap, Span};
use std::fmt::Write;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Clone, Debug)]
pub struct Diagnostic {
    pub severity: Severity,
    /// Stable code from spec 22.2; `None` for toolchain limitations.
    pub code: Option<&'static str>,
    pub message: String,
    pub span: Option<Span>,
    /// The repairs it suggests (22.4).
    pub fixes: Vec<Fix>,
    /// Other places it concerns, each with what it is there (22.3), as the
    /// declaration a duplicate repeats.
    pub related: Vec<(Span, String)>,
}

/// A repair: what replaces each span. `safe` when applying it is what the
/// program meant; otherwise someone has to decide.
#[derive(Clone, Debug, PartialEq)]
pub struct Fix {
    pub title: String,
    pub safe: bool,
    pub edits: Vec<(Span, String)>,
}

/// An argument of an annotation that what reads it before the program is
/// checked could not read.
pub struct Unread {
    pub span: Span,
    /// The constants it goes through.
    pub through: Vec<Span>,
    pub message: String,
}

#[derive(Default)]
pub struct Diagnostics {
    pub list: Vec<Diagnostic>,
    /// What `tell_unread` tells of.
    pub unread: Vec<Unread>,
    /// The warnings a `// tondo: allow` comment took out of the list (22.8).
    pub silenced: Vec<Diagnostic>,
    /// The codes of the profiles this check asked for.
    pub asked: Vec<&'static str>,
}

impl Diagnostics {
    pub fn error(&mut self, code: &'static str, span: Span, message: impl Into<String>) {
        self.list.push(Diagnostic {
            severity: Severity::Error,
            code: Some(code),
            message: message.into(),
            span: Some(span),
            fixes: Vec::new(),
            related: Vec::new(),
        });
    }

    /// Whether what reads the argument at `span` before the check could not.
    pub fn is_unread(&self, span: Span) -> bool {
        self.unread.iter().any(|unread| unread.span == span)
    }

    /// Tells (E1619) of the arguments that were not read, once the program is
    /// checked: of those with an error already, there or in a constant they
    /// name, that one says what is wrong.
    pub fn tell_unread(&mut self) {
        for Unread { span, through, message } in std::mem::take(&mut self.unread) {
            let places = || through.iter().chain([&span]);
            let told = self.list.iter().filter(|d| d.severity == Severity::Error).filter_map(|d| d.span);
            if !told.into_iter().any(|at| places().any(|place| at.start < place.end && place.start < at.end)) {
                self.error("E1619", span, message);
            }
        }
    }

    /// Points the diagnostic reported last to another place it concerns.
    pub fn related(&mut self, span: Span, message: impl Into<String>) {
        if let Some(last) = self.list.last_mut()
            && span != Span::default()
        {
            last.related.push((span, message.into()));
        }
    }

    /// Suggests a repair for the diagnostic reported last.
    pub fn fix(&mut self, title: impl Into<String>, safe: bool, edits: Vec<(Span, String)>) {
        if let Some(last) = self.list.last_mut() {
            last.fixes.push(Fix { title: title.into(), safe, edits });
        }
    }

    pub fn warning(&mut self, code: &'static str, span: Span, message: impl Into<String>) {
        self.list.push(Diagnostic {
            severity: Severity::Warning,
            code: Some(code),
            message: message.into(),
            span: Some(span),
            fixes: Vec::new(),
            related: Vec::new(),
        });
    }

    /// A diagnostic without a source location (spec 22.3 null location).
    pub fn error_without_span(&mut self, code: &'static str, message: impl Into<String>) {
        let message = message.into();
        self.list.push(Diagnostic {
            severity: Severity::Error,
            code: Some(code),
            message,
            span: None,
            fixes: Vec::new(),
            related: Vec::new(),
        });
    }

    /// A construct the specification defines but this compiler does not implement yet.
    pub fn unsupported(&mut self, span: Span, what: &str) {
        self.list.push(Diagnostic {
            severity: Severity::Error,
            code: None,
            message: format!("{what} is not implemented yet"),
            span: Some(span),
            fixes: Vec::new(),
            related: Vec::new(),
        });
    }

    /// Takes what sets a name apart in the checker's tables out of every text
    /// (`modules::shown`).
    pub fn unmark(&mut self) {
        let clean = |text: &mut String| *text = crate::modules::shown(text);
        for diagnostic in &mut self.list {
            clean(&mut diagnostic.message);
            diagnostic.related.iter_mut().for_each(|(_, text)| clean(text));
            for fix in &mut diagnostic.fixes {
                clean(&mut fix.title);
                fix.edits.iter_mut().for_each(|(_, text)| clean(text));
            }
        }
    }

    pub fn has_errors(&self) -> bool {
        self.list.iter().any(|d| d.severity == Severity::Error)
    }

    /// Drops the warnings about the files `foreign` names: the standard
    /// library's and the dependencies', which their authors see.
    pub fn drop_warnings(&mut self, sources: &SourceMap, foreign: impl Fn(&SourceFile) -> bool) {
        self.list.retain(|d| {
            d.severity != Severity::Warning || d.span.is_none_or(|span| !foreign(sources.file_of(span.start)))
        });
    }

    /// Orders the diagnostics as 22.6 requires: by module, file, start and
    /// end, errors first, then code and message. Merges repeated ones. The
    /// warnings about the standard library and about what derives and
    /// generators wrote are not the program's.
    pub fn sort(&mut self, sources: &SourceMap) {
        // A test of the standard library looks at its own.
        let own = std::env::var_os("TONDO_STD_WARNINGS").is_some();
        self.drop_warnings(sources, |file| {
            file.logical.starts_with('<') && !(own && file.logical.starts_with("<std>"))
        });
        crate::lints::allow(sources, self);
        // What the program wrote wrong is wrong again in the code derived from
        // it, and is told where the program wrote it.
        let (derived, written): (Vec<_>, Vec<_>) = std::mem::take(&mut self.list)
            .into_iter()
            .partition(|d| d.span.is_some_and(|span| sources.file_of(span.start).derived()));
        let told = |d: &Diagnostic| written.iter().any(|w| (w.code, &w.message) == (d.code, &d.message));
        let own: Vec<_> = derived.into_iter().filter(|d| !told(d)).collect();
        self.list = written;
        self.list.extend(own);
        let key = |d: &Diagnostic| {
            let location = d.span.map(|span| {
                let file = sources.file_of(span.start);
                (file.module.clone(), file.logical.clone(), span.start, span.end)
            });
            (location, d.severity == Severity::Warning, d.code, d.message.clone())
        };
        self.list.sort_by_cached_key(key);
        self.list.dedup_by(|a, b| {
            let same = a.span == b.span && a.code == b.code && a.message == b.message;
            if same {
                for fix in a.fixes.drain(..) {
                    if !b.fixes.contains(&fix) {
                        b.fixes.push(fix);
                    }
                }
                for related in a.related.drain(..) {
                    if !b.related.contains(&related) {
                        b.related.push(related);
                    }
                }
            }
            same
        });
    }

    /// The diagnostics as a JSON array in the form of 22.3. `source_id`
    /// identifies the package or the single file.
    /// What was silenced, as `json` gives the diagnostics.
    pub fn silenced_json(&self, sources: &SourceMap, source_id: &str) -> serde_json::Value {
        let silenced = Diagnostics { list: self.silenced.clone(), ..Diagnostics::default() };
        silenced.json(sources, source_id)
    }

    /// The diagnostics as JSON values (22.3).
    pub fn json(&self, sources: &SourceMap, source_id: &str) -> serde_json::Value {
        serde_json::from_str(&self.render_json(sources, source_id)).expect("diagnostics as JSON")
    }

    pub fn render_json(&self, sources: &SourceMap, source_id: &str) -> String {
        let mut items = Vec::new();
        for d in &self.list {
            let severity = match d.severity {
                Severity::Error => "error",
                Severity::Warning => "warning",
            };
            let code = d.code.unwrap_or("E0000");
            let (module, file, range, id_parts) = match d.span {
                Some(span) => {
                    let file = sources.file_of(span.start);
                    let (start, line, column) = file.position(span.start);
                    let (end, end_line, end_column) = file.position(span.end.max(span.start));
                    let range = format!(
                        "{{\"start\":{{\"byte\":{start},\"line\":{line},\"column\":{column}}},\"end\":{{\"byte\":{end},\"line\":{end_line},\"column\":{end_column}}}}}"
                    );
                    let parts = [file.module.clone(), file.logical.clone(), start.to_string(), end.to_string()];
                    (json_string(&file.module), json_string(&file.logical), range, parts)
                }
                None => ("null".into(), "null".into(), "null".into(), Default::default()),
            };
            // Each edit names its own file, like a location (22.4).
            let fixes: Vec<String> = d
                .fixes
                .iter()
                .map(|fix| {
                    let edits: Vec<String> = fix
                        .edits
                        .iter()
                        .map(|(span, replacement)| {
                            let file = sources.file_of(span.start);
                            let (start, line, column) = file.position(span.start);
                            let (end, end_line, end_column) = file.position(span.end.max(span.start));
                            format!(
                                "{{\"source_id\":{},\"module\":{},\"file\":{},\"range\":{{\"start\":{{\"byte\":{start},\"line\":{line},\"column\":{column}}},\"end\":{{\"byte\":{end},\"line\":{end_line},\"column\":{end_column}}}}},\"replacement\":{}}}",
                                json_string(source_id),
                                json_string(&file.module),
                                json_string(&file.logical),
                                json_string(replacement)
                            )
                        })
                        .collect();
                    let applicability = if fix.safe { "safe" } else { "requires-decision" };
                    format!(
                        "{{\"title\":{},\"applicability\":\"{applicability}\",\"edits\":[{}]}}",
                        json_string(&fix.title),
                        edits.join(",")
                    )
                })
                .collect();
            let related: Vec<String> = d
                .related
                .iter()
                .map(|(span, message)| {
                    let file = sources.file_of(span.start);
                    let (start, line, column) = file.position(span.start);
                    let (end, end_line, end_column) = file.position(span.end.max(span.start));
                    format!(
                        "{{\"message\":{},\"source_id\":{},\"module\":{},\"file\":{},\"range\":{{\"start\":{{\"byte\":{start},\"line\":{line},\"column\":{column}}},\"end\":{{\"byte\":{end},\"line\":{end_line},\"column\":{end_column}}}}}}}",
                        json_string(message),
                        json_string(source_id),
                        json_string(&file.module),
                        json_string(&file.logical)
                    )
                })
                .collect();
            let [module_part, file_part, start, end] = &id_parts;
            let hashed = format!("0.1\n{source_id}\n{module_part}\n{file_part}\n{code}\n{start}\n{end}\n");
            let id = crate::hash::sha256_hex(hashed.as_bytes());
            items.push(format!(
                "{{\"id\":\"diag:{id}\",\"severity\":\"{severity}\",\"code\":\"{code}\",\"message\":{},\"source_id\":{},\"module\":{module},\"file\":{file},\"range\":{range},\"expected\":null,\"actual\":null,\"related\":[{}],\"fixes\":[{}]}}",
                json_string(&d.message),
                json_string(source_id),
                related.join(","),
                fixes.join(",")
            ));
        }
        format!("[{}]\n", items.join(","))
    }

    /// The diagnostics as people read them, each file named from the current
    /// directory when it lies under it, however the command was given it.
    pub fn render(&self, sources: &SourceMap) -> String {
        let mut out = String::new();
        let here = Here::now();
        for d in &self.list {
            let severity = match d.severity {
                Severity::Error => "error",
                Severity::Warning => "warning",
            };
            match d.code {
                Some(code) => writeln!(out, "{severity}[{code}]: {}", d.message).unwrap(),
                None => writeln!(out, "{severity}: {}", d.message).unwrap(),
            }
            if let Some(span) = d.span {
                render_snippet(&mut out, sources, span, &here);
            }
            for (span, message) in &d.related {
                let file = sources.file_of(span.start);
                let (line, column) = file.line_col(span.start);
                writeln!(out, "note: {message}\n --> {}:{line}:{column}", here.shown(&file.path)).unwrap();
            }
        }
        out
    }
}

/// The current directory, as the process has it and as its real path: a
/// project's files may be named from either.
struct Here(Vec<std::path::PathBuf>);

impl Here {
    fn now() -> Here {
        let given = std::env::current_dir().ok();
        let real = given.as_ref().and_then(|dir| dir.canonicalize().ok());
        Here(given.into_iter().chain(real).collect())
    }

    /// A file relative to the current directory when it lies under it, and
    /// as it was named otherwise.
    fn shown(&self, path: &std::path::Path) -> String {
        let inside = self.0.iter().find_map(|dir| path.strip_prefix(dir).ok());
        inside.filter(|inside| !inside.as_os_str().is_empty()).unwrap_or(path).display().to_string()
    }
}

fn render_snippet(out: &mut String, sources: &SourceMap, span: Span, here: &Here) {
    let file = sources.file_of(span.start);
    let (line, column) = file.line_col(span.start);
    let (end_line, end_column) = file.line_col(span.end.max(span.start));
    let text = file.line_text(line);
    let gutter = line.to_string().len();
    writeln!(out, "{:gutter$}--> {}:{line}:{column}", "", here.shown(&file.path)).unwrap();
    writeln!(out, "{:gutter$} |", "").unwrap();
    writeln!(out, "{line} | {text}").unwrap();
    let width = if end_line == line { end_column.saturating_sub(column).max(1) } else { 1 };
    let indent: String = text.chars().take(column - 1).map(|c| if c == '\t' { '\t' } else { ' ' }).collect();
    writeln!(out, "{:gutter$} | {indent}{}", "", "^".repeat(width)).unwrap();
}

fn json_string(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c if (c as u32) < 0x20 => write!(out, "\\u{:04x}", c as u32).unwrap(),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
