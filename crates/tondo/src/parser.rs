//! Recursive-descent parser (spec 23).

use crate::ast::*;
use crate::diag::Diagnostics;
use crate::lexer::{self, Kw, StrPart, Tok, Token};
use crate::source::{SourceFile, Span};

pub fn parse_file(file: &SourceFile, diags: &mut Diagnostics) -> Module {
    parse_with_parens(file, diags).0
}

/// A file the compiler wrote, as derived code: its functions and methods
/// are marked `written`.
pub fn parse_written(file: &SourceFile, diags: &mut Diagnostics) -> Module {
    let mut module = parse_file(file, diags);
    for item in &mut module.items {
        match item {
            Item::Fn(f) => f.written = true,
            Item::Impl(i) => i.methods.iter_mut().for_each(|f| f.written = true),
            _ => {}
        }
    }
    module
}

/// The module and each expression written in parentheses, which the
/// formatter keeps: its span, which holds them, and that of what is in them.
pub fn parse_with_parens(file: &SourceFile, diags: &mut Diagnostics) -> (Module, Vec<(Span, Span)>) {
    let before = diags.list.len();
    let tokens = lexer::lex(file, None, diags);
    let mut parser =
        Parser { file, tokens, pos: 0, diags, recovering: false, no_brace: false, no_arrow: false, parens: Vec::new() };
    let mut module = parser.module();
    module.malformed = parser.diags.list[before..].iter().any(|d| d.severity == crate::diag::Severity::Error);
    (module, parser.parens)
}

/// The expression written in `span` of a file, as an action of a template
/// holds one (standard library 14.31); `None` once it has said why it does
/// not read.
pub fn parse_expression(file: &SourceFile, span: Span, diags: &mut Diagnostics) -> Option<Expr> {
    let tokens = lexer::lex(file, Some(span), diags);
    let mut parser =
        Parser { file, tokens, pos: 0, diags, recovering: false, no_brace: false, no_arrow: false, parens: Vec::new() };
    parser.skip_newlines();
    let expr = parser.expression().ok()?;
    parser.skip_newlines();
    match parser.at(&Tok::Eof) {
        true => Some(expr),
        false => parser.expected("the end of the expression").ok(),
    }
}

/// The pattern written in `span` of a file, as a template's `for` binds.
pub fn parse_pattern(file: &SourceFile, span: Span, diags: &mut Diagnostics) -> Option<Pattern> {
    let tokens = lexer::lex(file, Some(span), diags);
    let mut parser =
        Parser { file, tokens, pos: 0, diags, recovering: false, no_brace: false, no_arrow: false, parens: Vec::new() };
    parser.skip_newlines();
    let pattern = parser.pattern().ok()?;
    parser.skip_newlines();
    match parser.at(&Tok::Eof) {
        true => Some(pattern),
        false => parser.expected("the end of the pattern").ok(),
    }
}

/// The productions an example of syntax is made of (21.6): a whole
/// module, a sequence of declarations, signatures, statements, types and
/// patterns after the imports they use, or a lone block; `None` when it is
/// none of them.
pub fn syntax_productions(file: &SourceFile) -> Option<Vec<&'static str>> {
    syntax_items(file).map(|items| items.into_iter().map(|(production, _)| production).collect())
}

/// The productions of a fragment of syntax with where each starts, the first
/// of them, which names the whole, at the start of the file.
pub(crate) fn syntax_items(file: &SourceFile) -> Option<Vec<(&'static str, u32)>> {
    let mut diags = Diagnostics::default();
    let module = parse_file(file, &mut diags);
    let bodies = |item: &Item| !matches!(item, Item::Fn(f) if f.body.is_none() && f.foreign.is_none());
    if !diags.has_errors() && module.statements.is_empty() && module.items.iter().all(bodies) {
        return Some(vec![("module_program", file.base)]);
    }
    let mut lexed = Diagnostics::default();
    let tokens = lexer::lex(file, None, &mut lexed);
    if lexed.has_errors() {
        return None;
    }
    // Where an item that starts at `pos` ends, if it is one of `production`
    // and ends a line.
    let attempt = |pos: usize, production: &str| -> Option<usize> {
        let mut scratch = Diagnostics::default();
        let tokens = tokens.clone();
        let mut parser = Parser {
            file,
            tokens,
            pos,
            diags: &mut scratch,
            recovering: false,
            no_brace: false,
            no_arrow: false,
            parens: Vec::new(),
        };
        let parsed = match production {
            "top_decl" | "function_signature" if parser.at_declaration() => match parser.declaration() {
                Ok(Some(Item::Fn(f))) => {
                    (f.body.is_none() && f.foreign.is_none()) == (production == "function_signature")
                }
                Ok(Some(_)) => production == "top_decl",
                _ => false,
            },
            "import_decl" if parser.at_kw(Kw::Import) => parser.import().is_ok(),
            "statement" => parser.statement().is_ok(),
            "type_expr_line" => parser.type_expr().is_ok(),
            "pattern_line" => parser.pattern().is_ok(),
            _ => false,
        };
        let end = parser.pos;
        let ended = end > pos
            && (parser.tokens[end - 1].tok == Tok::Newline || matches!(parser.tok(), Tok::Newline | Tok::Eof));
        (parsed && ended && !scratch.has_errors()).then_some(end)
    };
    let mut productions = vec![("syntax_sequence", file.base)];
    let mut pos = 0;
    // The imports its items use come first.
    loop {
        while tokens[pos].tok == Tok::Newline {
            pos += 1;
        }
        let Some(end) = attempt(pos, "import_decl") else { break };
        pos = end;
    }
    loop {
        while tokens[pos].tok == Tok::Newline {
            pos += 1;
        }
        if tokens[pos].tok == Tok::Eof {
            return Some(productions);
        }
        let items = ["top_decl", "function_signature", "statement", "type_expr_line", "pattern_line"];
        let Some((end, item)) = items.iter().find_map(|item| attempt(pos, item).map(|end| (end, *item))) else { break };
        productions.push((item, tokens[pos].span.start));
        pos = end;
    }
    // A block on its own.
    let mut scratch = Diagnostics::default();
    let mut parser = Parser {
        file,
        tokens,
        pos: 0,
        diags: &mut scratch,
        recovering: false,
        no_brace: false,
        no_arrow: false,
        parens: Vec::new(),
    };
    parser.skip_newlines();
    let block = parser.block().is_ok();
    parser.skip_newlines();
    let ended = parser.at(&Tok::Eof);
    (block && ended && !scratch.has_errors()).then(|| vec![("standalone_block", file.base)])
}

struct Parser<'a> {
    file: &'a SourceFile,
    tokens: Vec<Token>,
    pos: usize,
    diags: &'a mut Diagnostics,
    /// Suppresses cascading syntax errors until the next statement boundary.
    recovering: bool,
    /// Inside an `if`/`for` header, where `{` starts the control block.
    no_brace: bool,
    /// In a `match` arm's guard or a `select` arm's operation, outside any
    /// delimiters, where `=>` ends the arm's head: an arrow there goes in
    /// parentheses (11.8).
    no_arrow: bool,
    /// Expressions written in parentheses.
    parens: Vec<(Span, Span)>,
}

type PResult<T> = Result<T, ()>;

/// Which fields of a record body have a value after `=`: none, a context's
/// all (11.16), an annotation's those a use may leave out (27.13).
#[derive(Copy, Clone, PartialEq)]
enum Defaults {
    Never,
    Always,
    Optional,
}

/// `ok`, `err` and `some` construct `Result`/`Option` only when followed by
/// `(`; elsewhere they are ordinary names (spec 5.5).
pub const CONTEXTUAL_CONSTRUCTORS: [&str; 3] = ["ok", "err", "some"];

/// What a `try` block says: there is none.
const TRY_BLOCK: &str = "there is no `try`: a function that can fail returns `T ! E`, `?` passes a failure on and `match` handles it; a chain of options is `?.`, a fallback `??`; `recover { ... }` stops a panic";

/// What an `else` with no `if` before it says.
const ELSE_WITHOUT_IF: &str = "`else` follows the block of an `if`: `if condition { ... } else { ... }`";

/// The shared collections of `std.sync`, whose qualified names take a
/// literal: `sync.Queue[a, b]` (5.11).
const SYNC_COLLECTIONS: [&str; 5] = ["Array", "Map", "Set", "Stack", "Queue"];

/// Whether the word at `at` is one of the language there, as `recover {`,
/// `context Name =` (11.16), `annotation Name =` (27.13) and
/// `within limit {` or `within deadline, limit {` (11.17) are, with the
/// limits and `{` on one line; elsewhere they are names, as in `within(...)`.
pub(crate) fn keyword_at(tokens: &[Token], at: usize) -> bool {
    let nth = |offset: usize| &tokens[(at + offset).min(tokens.len() - 1)].tok;
    match nth(0) {
        Tok::Ident(word) if word == "recover" => nth(1) == &Tok::LBrace,
        Tok::Ident(word) if word == "context" || word == "annotation" => {
            matches!(nth(1), Tok::Ident(_)) && nth(2) == &Tok::Eq
        }
        Tok::Ident(word) if word == "within" => {
            let mut depth = 0usize;
            for offset in 1.. {
                match nth(offset) {
                    Tok::LParen | Tok::LBracket => depth += 1,
                    Tok::RParen | Tok::RBracket if depth > 0 => depth -= 1,
                    // Closing what it was not in: a name among arguments.
                    Tok::RParen | Tok::RBracket => return false,
                    Tok::LBrace if depth == 0 => return offset > 1,
                    Tok::Eof => return false,
                    // `within deadline, limit {`: a comma between two.
                    Tok::Comma if depth == 0 && offset > 1 => {}
                    Tok::Newline | Tok::RBrace | Tok::Eq | Tok::Comma | Tok::FatArrow if depth == 0 => return false,
                    _ => {}
                }
            }
            false
        }
        _ => false,
    }
}

/// The parameters of a closure read as patterns, each with the parameter that
/// it would be, and its result.
type PatternHeader = (Vec<(Pattern, ClosureParam)>, Option<TypeExpr>);

/// An error told of patterns among parameters: where it is in the list, what to
/// write instead, and whether every parameter is a value.
struct Told {
    at: usize,
    instead: String,
    values: bool,
}

/// Whether a pattern takes a value apart, rather than name it; `f(x)`, a call
/// in parentheses, reads as one of a constructor.
fn takes_apart(pattern: &Pattern) -> bool {
    match &pattern.kind {
        PatternKind::Tuple(_) | PatternKind::Record { .. } | PatternKind::Array { .. } | PatternKind::Member { .. } => {
            true
        }
        PatternKind::Constructor { path, .. } => path.last().is_some_and(|name| {
            CONTEXTUAL_CONSTRUCTORS.contains(&name.name.as_str()) || name.name.starts_with(char::is_uppercase)
        }),
        _ => false,
    }
}

/// Whether a pattern leaves values out whatever the types are.
fn may_fail(pattern: &Pattern) -> bool {
    match &pattern.kind {
        PatternKind::Wildcard | PatternKind::Binding(_) | PatternKind::Loan(..) => false,
        PatternKind::Tuple(items) => items.iter().any(may_fail),
        PatternKind::Record { fields, .. } => fields.iter().filter_map(|f| f.pattern.as_ref()).any(may_fail),
        // `Meters(n)` may be of a newtype.
        PatternKind::Constructor { path, args } => {
            CONTEXTUAL_CONSTRUCTORS.contains(&path[0].name.as_str()) || args.iter().any(may_fail)
        }
        _ => true,
    }
}

/// Whether a pattern takes every value whatever the types are: names and
/// tuples of them, which a `let` takes too.
fn never_fails(pattern: &Pattern) -> bool {
    match &pattern.kind {
        PatternKind::Wildcard | PatternKind::Binding(_) => true,
        PatternKind::Tuple(items) => items.iter().all(never_fails),
        _ => false,
    }
}

impl Parser<'_> {
    /// Parses inside delimiters, where `{` starts a block or a closure and
    /// `=>` an arrow, whatever header or arm is around them.
    fn delimited<T>(&mut self, parse: impl FnOnce(&mut Self) -> T) -> T {
        let no_brace = std::mem::replace(&mut self.no_brace, false);
        let no_arrow = std::mem::replace(&mut self.no_arrow, false);
        let result = parse(self);
        (self.no_brace, self.no_arrow) = (no_brace, no_arrow);
        result
    }

    // ---- token helpers ----------------------------------------------------

    fn tok(&self) -> &Tok {
        &self.tokens[self.pos].tok
    }

    fn nth(&self, n: usize) -> &Tok {
        &self.tokens[(self.pos + n).min(self.tokens.len() - 1)].tok
    }

    fn span(&self) -> Span {
        self.tokens[self.pos].span
    }

    fn prev_span(&self) -> Span {
        self.tokens[self.pos.saturating_sub(1)].span
    }

    /// Moves past the current token, and gives its span.
    fn bump(&mut self) -> Span {
        let span = self.tokens[self.pos].span;
        if self.pos < self.tokens.len() - 1 {
            self.pos += 1;
        }
        span
    }

    /// Moves past the current token, and gives it.
    fn bump_token(&mut self) -> Token {
        let token = self.tokens[self.pos].clone();
        self.bump();
        token
    }

    fn at(&self, tok: &Tok) -> bool {
        self.tok() == tok
    }

    fn at_kw(&self, kw: Kw) -> bool {
        *self.tok() == Tok::Kw(kw)
    }

    fn eat(&mut self, tok: &Tok) -> bool {
        let found = self.at(tok);
        if found {
            self.bump();
        }
        found
    }

    fn eat_kw(&mut self, kw: Kw) -> bool {
        self.eat(&Tok::Kw(kw))
    }

    fn skip_newlines(&mut self) {
        while self.at(&Tok::Newline) {
            self.bump();
        }
    }

    fn error<T>(&mut self, message: impl Into<String>) -> PResult<T> {
        if !self.recovering {
            let span = self.span();
            self.diags.error("E0004", span, message);
            self.recovering = true;
        }
        Err(())
    }

    fn expected<T>(&mut self, what: &str) -> PResult<T> {
        let found = self.tok().describe();
        let reported = !self.recovering;
        let result = match self.foreign_hint(what) {
            Some(hint) => self.error(format!("expected {what}, found {found}: {hint}")),
            None => self.error(format!("expected {what}, found {found}")),
        };
        if reported && let Some(fix) = self.foreign_fix() {
            self.diags.fix(fix.title, fix.safe, fix.edits);
        }
        result
    }

    /// The repair of another language's syntax that `foreign_hint`
    /// explains, when it is a matter of a word or two; safe when the word is
    /// all that differs.
    fn foreign_fix(&self) -> Option<crate::diag::Fix> {
        let fix = |title: &str, safe, edits| crate::diag::Fix { title: title.to_string(), safe, edits };
        let previous = (self.pos > 0).then(|| &self.tokens[self.pos - 1]);
        if let (Tok::Minus, Tok::Gt) = (self.tok(), self.nth(1)) {
            let span = self.span().to(self.tokens[self.pos + 1].span);
            return Some(fix("write `:` before the result type", true, vec![(span, ":".into())]));
        }
        let previous = previous?;
        let Tok::Ident(word) = &previous.tok else { return None };
        let (title, safe, replacement) = match word.as_str() {
            "while" => ("write `for`", true, "for"),
            "def" | "func" | "function" | "fun" | "proc" => ("write `fn`", false, "fn"),
            "elif" | "elsif" => ("write `else if`", false, "else if"),
            _ => return None,
        };
        Some(fix(title, safe, vec![(previous.span, replacement.into())]))
    }

    /// The token `n` places back, or the end before the first.
    fn back(&self, n: usize) -> &Tok {
        self.pos.checked_sub(n).map_or(&Tok::Eof, |at| &self.tokens[at].tok)
    }

    /// The first token of the line the parser is on.
    fn line_start(&self) -> &Tok {
        let start = self.tokens[..self.pos].iter().rposition(|t| matches!(t.tok, Tok::Newline)).map_or(0, |at| at + 1);
        &self.tokens[start].tok
    }

    /// What Tondo writes for the syntax of another language whose shape
    /// spans the line: Go's, C#'s, Python's or TypeScript's, when the
    /// tokens around the one the parser stumbled on show it.
    fn foreign_shape(&self, what: &str) -> Option<String> {
        let (previous, here, next) = (self.back(1), self.tok(), self.nth(1));
        fn word(tok: &Tok) -> Option<&str> {
            match tok {
                Tok::Ident(word) => Some(word.as_str()),
                _ => None,
            }
        }
        let starts = self.line_start();
        // `for (const x of xs)`, `for (String x : xs)`, `foreach (var x in xs)`
        let at = self.tokens[..self.pos].iter().rposition(|t| matches!(t.tok, Tok::Newline)).map_or(0, |at| at + 1);
        let token = |n: usize| self.tokens.get(at + n).map_or(&Tok::Eof, |t| &t.tok);
        // A declaration in the parentheses, not a pattern of Tondo's.
        let declares = matches!(token(2), Tok::Kw(Kw::Const | Kw::Let | Kw::Var))
            || matches!((token(2), token(3)), (Tok::Ident(_), Tok::Ident(_)));
        if matches!(token(1), Tok::LParen)
            && declares
            && (matches!(starts, Tok::Kw(Kw::For)) || word(starts) == Some("foreach"))
        {
            return Some("a loop over values is `for x in xs { ... }`, without parentheses".into());
        }
        // `when (x) { 1 -> "a" }`, `switch (x) {`
        if matches!(word(starts), Some("when" | "switch")) && matches!(token(1), Tok::LParen) {
            return Some("use `match value { pattern => result }`, one arm per line".into());
        }
        // `template <typename T>`
        if word(starts) == Some("template") {
            return Some(
                "a function's type parameters follow its name in brackets: `fn first[T](values: Array[T]): T`".into(),
            );
        }
        // `xs.map { it * 2 }`, read as a record's fields after the name
        let open = self.tokens[..self.pos].iter().rposition(|t| matches!(t.tok, Tok::LBrace | Tok::Newline));
        if let Some(open) = open.filter(|&open| open >= 2 && matches!(self.tokens[open].tok, Tok::LBrace))
            && what == "`,` or a new line"
            && matches!(&self.tokens[open - 1].tok, Tok::Ident(name) if name.starts_with(|c: char| c.is_lowercase()))
            && matches!(self.tokens[open - 2].tok, Tok::Dot)
        {
            return Some(
                "a closure is passed in the call's parentheses, its parameters named: `xs.map(x => x * 2)`".into(),
            );
        }
        let hint = match (previous, here, next) {
            // `std::vector<int>`, `std::cout << x`
            (Tok::Ident(std), Tok::Colon, Tok::Colon) if std == "std" => match word(self.nth(2)) {
                Some("vector" | "list" | "deque" | "array") => "an array is `[1, 2]`, of type `Array[Int]`".into(),
                Some("map" | "unordered_map") => "a map is `[\"a\": 1]`, of type `Map[String, Int]`".into(),
                Some("set" | "unordered_set") => "a set is `Set[1, 2]`, of type `Set[Int]`".into(),
                Some("string") => "a text is `String`, and `\"total {x}\"` interpolates".into(),
                Some("cout" | "cerr" | "endl" | "printf" | "println") => {
                    "`console.println(\"total {x}\")` writes a line, after `import std.console`".into()
                }
                _ => "Tondo's library is in modules imported at the top, as `import std.console`, and used as `console.println(...)`".into(),
            },
            // `p->name`, not a result type nor a closure's parameter
            (Tok::Ident(_), Tok::Minus, Tok::Gt)
                if matches!(self.nth(2), Tok::Ident(_))
                    && !matches!(self.back(2), Tok::LBrace | Tok::Comma)
                    && !matches!(starts, Tok::Kw(Kw::Fn))
                    && !word(starts).is_some_and(|w| matches!(w, "func" | "fun" | "def" | "function")) =>
            {
                "a field is read with `.`, as `p.name`: there are no pointers".into()
            }
            // `x -> x * 2` and `(a, b) -> a + b` as an argument: Java's and
            // Kotlin's closures, where `p->name` holds no blank
            (Tok::Minus, Tok::Gt, _)
                if matches!(self.back(2), Tok::RParen)
                    || matches!(self.back(2), Tok::Ident(_))
                        && matches!(self.back(3), Tok::LParen | Tok::Comma | Tok::LBrace)
                        && self.tokens[self.pos - 2].span.end < self.tokens[self.pos - 1].span.start =>
            {
                "a closure is `x => x * 2`, or `(x: Int): Int { x * 2 }` with types or statements".into()
            }
            // `p->name`, read as `p - >`
            (Tok::Minus, Tok::Gt, Tok::Ident(_)) if matches!(self.back(2), Tok::Ident(_)) => {
                "a field is read with `.`, as `p.name`: there are no pointers".into()
            }
            // `0..<3`
            (Tok::DotDot, Tok::Lt, _) => "a range is `0..3`, without its end, or `0..=3` with it".into(),
            // `x ?: 0`
            (Tok::Question, Tok::Colon, _) => "`value ?? fallback` gives the fallback where the value has none".into(),
            // `mapOf("a" to 1)`
            (_, Tok::Ident(to), _) if to == "to" => "a map's entry is `key: value`, as in `[\"a\": 1]`".into(),
            // `fn f() throws -> Int`
            (Tok::RParen, Tok::Ident(throws), _) if throws == "throws" => {
                "a function that can fail returns `T ! E`, as `fn f(): Int ! ParseError`, and a call passes its failure on with `?`".into()
            }
            // `line: const Line&`
            (_, Tok::Kw(Kw::Const), _) if what == "type" => {
                "a parameter's type is the value's, as `line: Line`: there are no `const` types or references".into()
            }
            // `[String: Int]`
            (_, Tok::LBracket, _) if what == "type" && {
                let close = self.tokens[self.pos..].iter().position(|t| matches!(t.tok, Tok::RBracket));
                close.is_some_and(|close| self.tokens[self.pos..self.pos + close].iter().any(|t| matches!(t.tok, Tok::Colon)))
            } =>
            {
                "a map's type is `Map[String, Int]`".into()
            }
            // `enum class Kind { Food, Drink }`
            (Tok::Ident(class), Tok::Ident(name), _)
                if matches!(class.as_str(), "class" | "struct") && matches!(self.back(2), Tok::Kw(Kw::Enum)) =>
            {
                format!("an enum is `enum {name} {{ ... }}`, a variant on each line, as `Food` and `Drink(Int)`")
            }
            // `data class Line(val name: String)`
            (Tok::Ident(kind), Tok::Ident(class), Tok::Ident(name))
                if matches!(class.as_str(), "class" | "object")
                    && matches!(kind.as_str(), "data" | "sealed" | "open" | "abstract" | "inner" | "value") =>
            {
                format!("a record is `type {name} = {{ field: Type }}`, its methods declared apart")
            }
            // `x := 5`
            (Tok::Ident(name), Tok::Colon, Tok::Eq) => {
                format!("a new binding is `let {name} = value`, or `var {name} = value` for one that changes")
            }
            // `String::from("x")`
            (Tok::Ident(_), Tok::Colon, Tok::Colon) => {
                "Tondo writes `.` where Rust writes `::`: `Type.function(...)`, `module.name`".into()
            }
            // `var y int = 3`
            (Tok::Ident(name), Tok::Ident(ty), _) if matches!(self.back(2), Tok::Kw(Kw::Var | Kw::Let)) => {
                format!("a binding's type follows its name and `:`, as `var {name}: {} = value`", type_named(ty))
            }
            // `type Account struct {`
            (Tok::Ident(name), Tok::Ident(kind), _) if what == "`=`" => match kind.as_str() {
                "struct" | "class" | "record" => {
                    format!("a record is `type {name} = {{ field: Type }}`, its methods declared apart")
                }
                "interface" | "trait" | "protocol" => {
                    format!("an interface is a trait: `trait {name} {{ fn method(self): Type }}`")
                }
                _ => return None,
            },
            // `string s = "a"`, `int total(...) {`, but not `go f()`
            (Tok::Ident(ty), Tok::Ident(name), Tok::Eq | Tok::LParen)
                if matches!(self.back(2), Tok::Newline | Tok::LBrace | Tok::Eof) && foreign_word(ty, here).is_none() =>
            {
                match next {
                    Tok::Eq => format!(
                        "a binding is `let {name}: {} = value`, its type after its name, or `var` for one that changes",
                        type_named(ty)
                    ),
                    _ => format!(
                        "a function is `fn {name}(value: Type): {} {{ ... }}`, its result after its parameters",
                        type_named(ty)
                    ),
                }
            }
            // `func(x int) int { ... }` as a value: Go's closure
            (Tok::Ident(param), Tok::Ident(ty), _)
                if matches!(self.back(2), Tok::LParen)
                    && word(self.back(3)).is_some_and(|w| matches!(w, "func" | "function"))
                    && !matches!(self.back(4), Tok::Newline | Tok::Eof) =>
            {
                let result = match (self.nth(1), self.nth(2)) {
                    (Tok::RParen, Tok::Ident(result)) => type_named(result),
                    _ => "Result".into(),
                };
                format!(
                    "a closure is `{param} => ...`, or `({param}: {}): {result} {{ ... }}` with types or statements",
                    type_named(ty)
                )
            }
            // `func (a Account) total()`
            (Tok::Ident(_), Tok::Ident(ty), _)
                if matches!(self.back(2), Tok::LParen)
                    && word(self.back(3)).is_some_and(|w| matches!(w, "func" | "def" | "fun" | "function")) =>
            {
                let method = match (self.nth(1), self.nth(2)) {
                    (Tok::RParen, Tok::Ident(method)) => method.as_str(),
                    _ => "name",
                };
                format!("a method is declared on its type, `fn {ty}.{method}(self): Result`, its receiver `self`")
            }
            // `[]int{1, 2}`, `map[string]int{}`
            (Tok::RBracket, Tok::Ident(_), _) => {
                let open = self.tokens[..self.pos].iter().rposition(|t| matches!(t.tok, Tok::LBracket))?;
                match open.checked_sub(1).map(|at| &self.tokens[at].tok) {
                    _ if open + 2 == self.pos => "an array is `[1, 2]`, of type `Array[Int]`".into(),
                    Some(Tok::Ident(map)) if map == "map" => {
                        "a map is `[:]`, or `[\"a\": 1]` with an entry, of type `Map[String, Int]`".into()
                    }
                    _ => return None,
                }
            }
            // `{"a": 1}`, `{ name: "a" }`
            (Tok::Str(_) | Tok::Ident(_), Tok::Colon, _) if matches!(self.back(2), Tok::LBrace) => {
                "a map is in brackets, `[\"a\": 1]`, and a record is written with its type, `Line { name: \"a\" }`"
                    .into()
            }
            // `if x > 0:`
            (_, Tok::Colon, _) if what == "`{`" => {
                "a block is in braces, not after `:`: `if x > 0 { ... } else { ... }`".into()
            }
            // `[x * 2 for x in xs]`
            (_, Tok::Kw(Kw::For), _) if what == "`]`" => {
                "an array of results is `xs.map(x => x * 2)`, with `filter(x => ...)` for an `if`".into()
            }
            // `1 if c else 2`, `c ? 1 : 2`
            (_, Tok::Kw(Kw::If), _) | (Tok::Question, Tok::Ident(_) | Tok::Int { .. } | Tok::Str(_), _)
                if what == "end of line" =>
            {
                "a value that depends on a condition is `if condition { a } else { b }`".into()
            }
            // `x is None`, `x is Int`
            (_, Tok::Ident(is), _) if is == "is" => {
                "`x == none` asks whether an optional has no value, and `match` which case a value is".into()
            }
            // `2 not in a`
            (_, Tok::Kw(Kw::Not), Tok::Kw(Kw::In)) => "`not values.contains(x)` asks whether it is not there".into(),
            // `with open("f") as f`
            (_, Tok::Kw(Kw::As), _) if matches!(starts, Tok::Kw(Kw::With)) => {
                "`with` gives a context a value; what is opened is closed with `defer`, as `defer file.close()` after opening it"
                    .into()
            }
            // `n: Int { get; set; }`
            (_, Tok::LBrace, Tok::Ident(access)) if matches!(access.as_str(), "get" | "set" | "init") => {
                "a field needs no `get` or `set`: `n: Int` is read, and written where its record is a `var`".into()
            }
            // `println!(...)`, `vec![...]`, `s!`
            (Tok::Ident(name), Tok::Bang, after) => match (name.as_str(), after) {
                ("println" | "print" | "eprintln" | "eprint", _) => {
                    "Tondo has no macros: `console.println(\"total {x}\")` writes a line, after `import std.console`"
                        .into()
                }
                ("format", _) => "Tondo has no macros: a string interpolates, `\"total {x}\"`".into(),
                ("vec", _) => "Tondo has no macros: an array is `[1, 2]`".into(),
                ("assert" | "assert_eq" | "assert_ne", _) => "`assert(actual == expected)` checks a condition".into(),
                (_, Tok::LParen | Tok::LBracket | Tok::LBrace) => "Tondo has no macros: call a function".into(),
                _ => {
                    "`value ?? fallback` gives a value where it has none, and `value.expect(\"why\")` panics with why"
                        .into()
                }
            },
            // `&String`, `f(&a)`
            (_, Tok::Amp, _) if what == "type" || what == "expression" => {
                "there are no references: a value is passed as it is, `f(a)`, a parameter's type is the value's, \
`s: String`, and a function gives back what it changes"
                    .into()
            }
            // `pub(crate)`
            (_, Tok::Kw(Kw::Pub), Tok::LParen) => {
                "`pub` makes a declaration public; one its package alone sees goes in a module under `internal`".into()
            }
            // `fn f(*args)`, `2 ** 3`
            (Tok::LParen | Tok::Comma, Tok::Star, _) if what == "identifier" => {
                "several values are one parameter of type `Array[T]`, and a parameter has a default as `name: Type = value`"
                    .into()
            }
            (Tok::Star, Tok::Star, _) => "a power is `base.pow(exponent)`, as `2.pow(3)`".into(),
            // `import "fmt"`, `import { f } from "./x"`
            (Tok::Kw(Kw::Import), Tok::Str(_) | Tok::LBrace, _) => {
                "an import names a module without quotes, as `import std.console`, and its names are used as `console.println`; `tondo api --list` names the standard modules".into()
            }
            // `const x = 5` in a function
            (_, Tok::Kw(Kw::Const), Tok::Ident(name)) if what == "expression" => {
                format!("a binding is `let {name} = value`; `const` declares a constant outside functions")
            }
            // `for _, a := range items`, `for (String x : xs)`, `for k, v in d.items()`
            _ if matches!(starts, Tok::Kw(Kw::For))
                && matches!(here, Tok::Comma | Tok::Colon | Tok::LBrace | Tok::Ident(_))
                && !self.tokens[at..self.pos].iter().any(|t| matches!(t.tok, Tok::Kw(Kw::In))) =>
            {
                "a loop over values is `for x in xs { ... }`, without parentheses, and over pairs `for (index, x) in xs.enumerate()` or `for (key, value) in map`".into()
            }
            // `return 1, nil`
            (_, Tok::Comma, _) if matches!(starts, Tok::Kw(Kw::Return)) => {
                "a function gives one value: `(a, b)` is a pair, and Go's `value, err` is a result `T ! E`, the value or `fail error`".into()
            }
            // `v, ok := m["a"]`
            (_, Tok::Comma, _) if what == "end of line" && matches!(starts, Tok::Ident(_)) => {
                "a `let` takes a tuple apart, `let (a, b) = pair`; a map's entry is `map.get(key)`, a `T?`, or `map[key] ?? fallback`".into()
            }
            // `foreach (var x in xs) {`, `lock (x) {`
            _ if word(starts) == Some("lock") => {
                "what tasks change goes in a `sync.Mutex`: `counter.update((value) { value += 1 })`".into()
            }
            // `xs.map { it * 2 }`, `let s = when (x) {`
            (Tok::Ident(_) | Tok::RParen, Tok::LBrace, _) if what == "end of line" => {
                let called = match previous {
                    Tok::RParen => {
                        let mut depth = 0usize;
                        let open = self.tokens[..self.pos - 1].iter().rposition(|t| match t.tok {
                            Tok::RParen => {
                                depth += 1;
                                false
                            }
                            Tok::LParen if depth == 0 => true,
                            Tok::LParen => {
                                depth -= 1;
                                false
                            }
                            _ => false,
                        });
                        open.and_then(|open| open.checked_sub(1)).and_then(|at| word(&self.tokens[at].tok))
                    }
                    _ => None,
                };
                match called {
                    Some("when" | "switch") => "use `match value { pattern => result }`, one arm per line".into(),
                    _ => "a closure is passed in the call's parentheses, its parameters named: `xs.map(x => x * 2)`"
                        .into(),
                }
            }
            _ => return None,
        };
        Some(hint)
    }

    /// What Tondo writes for the syntax of another language that the
    /// parser just stumbled on, judging by the tokens around it.
    fn foreign_hint(&self, what: &str) -> Option<String> {
        if let Some(hint) = self.foreign_shape(what) {
            return Some(hint);
        }
        let previous = if self.pos > 0 { &self.tokens[self.pos - 1].tok } else { &Tok::Eof };
        let hint = match (previous, self.tok(), self.nth(1)) {
            (_, Tok::Minus, Tok::Gt) => {
                "a result type follows `:`, as in `fn name(value: Int): Int` and the function type `fn(Int): Int`"
            }
            (_, Tok::Kw(Kw::As), _) => {
                "`as` only renames an import; a conversion is a call, as in `Int(value)` or `Float(value)`"
            }
            (Tok::Ident(_), Tok::Lt, Tok::Char(_)) => {
                "Tondo has no lifetimes: values are passed as they are, and type parameters go in brackets, `fn first[T](values: Array[T]): T`"
            }
            (Tok::Ident(_), Tok::Lt, _) => {
                "type parameters and arguments go in brackets, as in `Array[Int]` and `fn first[T](values: Array[T]): T`"
            }
            (Tok::Ident(_) | Tok::RParen, Tok::FatArrow, _) | (_, Tok::Pipe, _) => {
                "a closure is `x => x * 2`, or `(x: Int): Int { x * 2 }` with types or statements"
            }
            // `fn(x) { x * 2 }` where a value goes
            (_, Tok::Kw(Kw::Fn), Tok::LParen) if what == "expression" => {
                "a closure is written without `fn`: `x => x * 2`, or `(x: Int): Int { x * 2 }` with types or statements"
            }
            (Tok::EqEq, Tok::Eq, _) | (Tok::NotEq, Tok::Eq, _) => "`==` and `!=` compare values; Tondo has no `===`",
            (_, Tok::LBracket, _) if what == "type" => "an array type is `Array[Int]`; a C array of four is `Int[4]`",
            (Tok::Ident(word), _, _) => return foreign_word(word, self.tok()),
            _ => return None,
        };
        Some(hint.to_string())
    }

    fn expect(&mut self, tok: Tok) -> PResult<Span> {
        if self.at(&tok) {
            return Ok(self.bump());
        }
        let what = tok.describe();
        self.expected(&what)
    }

    fn ident(&mut self) -> PResult<Ident> {
        match self.tok().clone() {
            Tok::Ident(name) => Ok(Ident { name, span: self.bump() }),
            Tok::Kw(kw) => self.error(format!("`{}` is a reserved keyword and cannot be used as a name", kw.as_str())),
            _ => self.expected("identifier"),
        }
    }

    /// Skips to the end of the current statement or declaration.
    fn recover(&mut self) {
        let mut depth = 0usize;
        loop {
            match self.tok() {
                Tok::Eof => break,
                Tok::LBrace | Tok::LParen | Tok::LBracket => depth += 1,
                // `}` may close the enclosing block; stray `)`/`]` are skipped.
                Tok::RBrace if depth == 0 => break,
                Tok::RParen | Tok::RBracket if depth == 0 => {}
                Tok::RBrace | Tok::RParen | Tok::RBracket => depth -= 1,
                Tok::Newline if depth == 0 => break,
                _ => {}
            }
            self.bump();
        }
        self.recovering = false;
    }

    fn end_of_statement(&mut self) -> PResult<()> {
        match self.tok() {
            Tok::Newline => {
                self.bump();
                Ok(())
            }
            Tok::RBrace | Tok::Eof => Ok(()),
            Tok::Kw(Kw::Else) => self.error(ELSE_WITHOUT_IF.to_string()),
            _ => self.expected("end of line"),
        }
    }

    // ---- module ----------------------------------------------------------

    fn module(&mut self) -> Module {
        let text = &self.file.text;
        let bound = crate::bind::written(text);
        let shebang = text.starts_with("#!").then(|| {
            let end = text.find('\n').unwrap_or(text.len()) as u32;
            Span::new(self.file.base, self.file.base + end)
        });
        let mut module = Module { bound, shebang, ..Module::default() };
        let mut seen_other = false;
        loop {
            self.skip_newlines();
            if self.at(&Tok::Eof) {
                break;
            }
            let result = if self.at_kw(Kw::Import) {
                let start = self.span();
                let import = self.import();
                if seen_other {
                    self.diags.error("E1007", start, "imports must precede every other declaration and statement");
                }
                import.map(|i| module.imports.push(i))
            } else {
                seen_other = true;
                if self.at_declaration() {
                    self.declaration().map(|item| module.items.extend(item))
                } else {
                    self.statement().map(|s| module.statements.push(s))
                }
            };
            if result.is_err() {
                self.recover();
            }
            if self.at(&Tok::RBrace) {
                let found = self.tok().describe();
                self.diags.error("E0004", self.span(), format!("unexpected {found}"));
                self.bump();
            }
        }
        module
    }

    fn import(&mut self) -> PResult<Import> {
        let start = self.bump();
        let mut path = vec![self.ident()?];
        while self.eat(&Tok::Dot) {
            path.push(self.ident()?);
        }
        let alias = if self.eat_kw(Kw::As) { Some(self.ident()?) } else { None };
        let span = start.to(self.prev_span());
        self.end_of_statement()?;
        let (base, text) = (self.file.base, &self.file.text);
        let end = (span.end - base) as usize;
        let line_end = text[end..].find('\n').map_or(text.len(), |at| end + at + 1);
        let line = Span::new(span.start, base + line_end as u32);
        Ok(Import { path, alias, span, line })
    }

    fn at_declaration(&self) -> bool {
        let offset = usize::from(self.at_kw(Kw::Pub));
        let tok = self.nth(offset);
        if matches!(tok, Tok::At | Tok::Kw(Kw::Extern)) || self.at_context(offset) || self.at_annotation(offset) {
            return true;
        }
        matches!(
            tok,
            Tok::Kw(
                Kw::Fn
                    | Kw::Const
                    | Kw::Type
                    | Kw::Alias
                    | Kw::Enum
                    | Kw::Trait
                    | Kw::Impl
                    | Kw::Derive
                    | Kw::Test
                    | Kw::Suite
            )
        ) || (matches!(tok, Tok::Kw(Kw::Unsafe)) && matches!(self.nth(offset + 1), Tok::Kw(Kw::Fn)))
    }

    /// Whether `annotation Name =` starts at `offset`: an annotation the
    /// program declares (27.13).
    fn at_annotation(&self, offset: usize) -> bool {
        matches!(self.nth(offset), Tok::Ident(word) if word == "annotation")
            && keyword_at(&self.tokens, self.pos + offset)
    }

    /// Whether `context Name =` starts at `offset`: a context (11.16).
    fn at_context(&self, offset: usize) -> bool {
        matches!(self.nth(offset), Tok::Ident(word) if word == "context") && keyword_at(&self.tokens, self.pos + offset)
    }

    fn declaration(&mut self) -> PResult<Option<Item>> {
        let (annotations, uses) = self.annotations()?;
        // The declaration starts after its annotations, as tools show it.
        let start = self.span();
        let annotated = !annotations.is_empty() || !uses.is_empty();
        if annotated
            && !matches!(
                self.tok(),
                Tok::Kw(Kw::Pub | Kw::Extern | Kw::Fn | Kw::Type | Kw::Enum | Kw::Trait | Kw::Unsafe)
            )
        {
            return self.expected("a declaration after the annotation");
        }
        let public = self.eat_kw(Kw::Pub);
        let item = match self.tok() {
            Tok::Kw(Kw::Extern) if self.nth(1) == &Tok::Kw(Kw::Fn) => {
                self.bump();
                Item::Fn(self.function(public, start, true)?)
            }
            Tok::Kw(Kw::Extern) if self.nth(1) == &Tok::Kw(Kw::Type) => {
                self.bump();
                let mut t = self.type_declaration(public, start)?;
                t.foreign = true;
                Item::Type(t)
            }
            Tok::Kw(Kw::Extern) => return self.expected("`fn` or `type` after `extern`"),
            _ if annotated => {
                return self
                    .declaration_after(public, start)
                    .map(|item| item.map(|item| self.annotate(item, annotations, uses)));
            }
            _ => return self.declaration_after(public, start),
        };
        Ok(Some(self.annotate(item, annotations, uses)))
    }

    /// Gives a declaration the annotations written before it; `@symbol`
    /// names the C function an `extern fn` calls.
    fn annotate(&mut self, mut item: Item, annotations: Vec<Annotation>, uses: Vec<AnnotationUse>) -> Item {
        match &mut item {
            Item::Fn(f) => {
                if let Some(foreign) = &mut f.foreign
                    && let Some(AnnotationArg::Text(symbol)) =
                        annotations.iter().find(|a| a.name.name == "symbol").and_then(|a| a.argument.clone())
                {
                    foreign.symbol = symbol;
                }
                f.annotations = annotations;
                f.uses = uses;
            }
            Item::Type(t) => {
                t.annotations = annotations;
                t.uses = uses;
            }
            Item::Enum(e) => {
                self.misplaced(&annotations, "an enum");
                e.uses = uses;
            }
            Item::Trait(t) => {
                self.misplaced(&annotations, "a trait");
                t.uses = uses;
            }
            // Nothing reads an annotation there: say so rather than drop it.
            _ => {
                for span in annotations.iter().map(|a| a.span).chain(uses.iter().map(|u| u.span)) {
                    let message = "an annotation goes before a type, an enum, a variant, a field, a trait, a function or a parameter, and nothing reads one here: remove it";
                    self.diags.error("E1619", span, message);
                }
            }
        }
        item
    }

    /// The language's annotations where none goes: on an enum, a variant or
    /// a parameter (27.13).
    fn misplaced(&mut self, annotations: &[Annotation], what: &str) {
        for annotation in annotations {
            let message = format!(
                "the language's annotation `@{}` does not go on {what}; an annotation of the program has the capital of its type, as `@module.Name(...)`",
                annotation.name.name
            );
            self.diags.error("E1619", annotation.span, message);
        }
    }

    /// `@name`, `@name("text")` or `@name(16)`, the language's, and
    /// `@Name(...)` or `@module.Name(...)`, the program's (27.13), each on its
    /// own line or before what it annotates.
    fn annotations(&mut self) -> PResult<(Vec<Annotation>, Vec<AnnotationUse>)> {
        let (mut annotations, mut uses) = (Vec::new(), Vec::new());
        while self.at(&Tok::At) {
            let start = self.bump();
            let name = self.ident()?;
            // A capital, or a module before the name: the program's.
            if name.name.starts_with(char::is_uppercase) || self.at(&Tok::Dot) {
                let mut path = vec![name];
                while self.eat(&Tok::Dot) {
                    path.push(self.ident()?);
                }
                let args = if self.eat(&Tok::LParen) { self.call_arguments()? } else { Vec::new() };
                uses.push(AnnotationUse { path, args, span: start.to(self.prev_span()) });
                self.skip_newlines();
                continue;
            }
            let argument = if self.eat(&Tok::LParen) {
                let argument = match self.tok().clone() {
                    // A plain string, without interpolation.
                    Tok::Str(parts) => parts
                        .iter()
                        .map(|p| match p {
                            crate::lexer::StrPart::Text(text) => Some(text.as_str()),
                            crate::lexer::StrPart::Expr(..) => None,
                        })
                        .collect::<Option<String>>()
                        .map(AnnotationArg::Text),
                    Tok::Int { value, suffix: None } => u64::try_from(value).ok().map(AnnotationArg::Int),
                    _ => None,
                };
                let Some(argument) = argument else {
                    return self.expected("a string without interpolation or an integer");
                };
                self.bump();
                self.expect(Tok::RParen)?;
                Some(argument)
            } else {
                None
            };
            annotations.push(Annotation { name, argument, span: start.to(self.prev_span()) });
            self.skip_newlines();
        }
        Ok((annotations, uses))
    }

    fn declaration_after(&mut self, public: bool, start: Span) -> PResult<Option<Item>> {
        match self.tok() {
            Tok::Kw(Kw::Fn) => Ok(Some(Item::Fn(self.function(public, start, false)?))),
            Tok::Kw(Kw::Unsafe) if self.nth(1) == &Tok::Kw(Kw::Fn) => {
                self.bump();
                let mut f = self.function(public, start, false)?;
                f.is_unsafe = true;
                Ok(Some(Item::Fn(f)))
            }
            Tok::Kw(Kw::Type) => Ok(Some(Item::Type(self.type_declaration(public, start)?))),
            // `context` and `annotation` are words of the language only here
            // (11.16, 27.13).
            Tok::Ident(_) if self.at_context(0) || self.at_annotation(0) => {
                let context = self.at_context(0);
                self.bump();
                let name = self.ident()?;
                self.expect(Tok::Eq)?;
                let defaults = if context { Defaults::Always } else { Defaults::Optional };
                let body = TypeBody::Record(self.record_body(defaults)?);
                let span = start.to(self.prev_span());
                self.end_of_statement()?;
                let (annotations, generics) = (Vec::new(), Vec::new());
                Ok(Some(Item::Type(TypeDecl {
                    public,
                    foreign: false,
                    context,
                    annotation: !context,
                    annotations,
                    uses: Vec::new(),
                    name,
                    generics,
                    body,
                    span,
                    module: 0,
                    unreflected: Vec::new(),
                })))
            }
            Tok::Kw(Kw::Const) => {
                self.bump();
                let first = self.ident()?;
                // `const HResult.Ok`: a constant of a type.
                let (owner, name) = match self.eat(&Tok::Dot) {
                    true => {
                        let (mut owner, mut name) = (first, self.ident()?);
                        while self.eat(&Tok::Dot) {
                            let joined = format!("{}.{}", owner.name, name.name);
                            owner = Ident { name: joined, span: owner.span.to(name.span) };
                            name = self.ident()?;
                        }
                        (Some(owner), name)
                    }
                    false => (None, first),
                };
                let ty = if self.eat(&Tok::Colon) { Some(self.type_expr()?) } else { None };
                self.expect(Tok::Eq)?;
                let value = self.expression()?;
                let span = start.to(self.prev_span());
                self.end_of_statement()?;
                Ok(Some(Item::Const(ConstDecl { public, owner, name, ty, value, span, module: 0 })))
            }
            Tok::Kw(Kw::Enum) => Ok(Some(Item::Enum(self.enum_declaration(public, start)?))),
            Tok::Kw(Kw::Trait) => Ok(Some(Item::Trait(self.trait_declaration(public, start)?))),
            Tok::Kw(Kw::Impl) => Ok(Some(Item::Impl(self.impl_declaration(start)?))),
            Tok::Kw(Kw::Derive) => {
                if public {
                    self.diags.error("E0004", start, "a `derive` is never `pub`: remove `pub`");
                }
                self.bump();
                let generics = self.generic_params()?;
                let mut traits = vec![self.type_expr()?];
                while self.eat(&Tok::Plus) {
                    traits.push(self.type_expr()?);
                }
                self.expect(Tok::Kw(Kw::For))?;
                let target = self.type_expr()?;
                let span = start.to(self.prev_span());
                self.end_of_statement()?;
                Ok(Some(Item::Derive(DeriveDecl { generics, traits, target, span })))
            }
            Tok::Kw(Kw::Test | Kw::Suite) => {
                if public {
                    let keyword = self.tok().describe();
                    self.diags.error("E0004", start, format!("a {keyword} is never `pub`: remove `pub`"));
                }
                let node = self.test_node()?;
                self.end_of_statement()?;
                Ok(Some(Item::Test(node)))
            }
            Tok::Kw(Kw::Alias) => {
                self.bump();
                let name = self.ident()?;
                self.no_generics()?;
                self.expect(Tok::Eq)?;
                let target = self.type_expr()?;
                let span = start.to(target.span);
                self.end_of_statement()?;
                Ok(Some(Item::Alias(AliasDecl { public, name, target, span, module: 0 })))
            }
            Tok::Kw(kw) => {
                let what = format!("`{}` declarations", kw.as_str());
                self.diags.unsupported(start, &what);
                Err(())
            }
            _ => self.expected("declaration"),
        }
    }

    /// `test name { ... }` or `suite name { setup members }` (testing 3.1).
    fn test_node(&mut self) -> PResult<TestNode> {
        let start = self.span();
        let suite = self.at_kw(Kw::Suite);
        self.bump();
        let name = self.ident()?;
        if !suite {
            let body = self.block()?;
            let span = start.to(body.span);
            return Ok(TestNode::Test(TestDecl { name, span, body, module: 0, class: SourceClass::Production }));
        }
        self.expect(Tok::LBrace)?;
        let (mut setup, mut members) = (Vec::new(), Vec::new());
        loop {
            self.skip_newlines();
            if self.at(&Tok::RBrace) || self.at(&Tok::Eof) {
                break;
            }
            let before = self.pos;
            let result = if self.at_kw(Kw::Test) || self.at_kw(Kw::Suite) {
                self.test_node().and_then(|node| {
                    members.push(node);
                    self.end_of_statement()
                })
            } else if !members.is_empty() {
                let message = "after its first `test` or `suite`, a suite holds only tests and suites: \
                     move this statement before them";
                self.diags.error("E0004", self.span(), message);
                Err(())
            } else {
                self.statement_or_tail().map(|stmt| {
                    setup.push(stmt.unwrap_or_else(|expr| Stmt { span: expr.span, kind: StmtKind::Expr(expr) }))
                })
            };
            if result.is_err() {
                self.recover();
                if self.pos == before && !self.at(&Tok::RBrace) {
                    self.bump();
                }
            }
        }
        let end = self.expect(Tok::RBrace)?;
        let span = start.to(end);
        Ok(TestNode::Suite(SuiteDecl { name, setup, members, span, module: 0, class: SourceClass::Production }))
    }

    fn no_generics(&mut self) -> PResult<()> {
        if self.at(&Tok::LBracket) {
            self.diags.unsupported(self.span(), "generic declarations");
            return Err(());
        }
        Ok(())
    }

    /// `[T, U: Bound + Bound]` after a declared name (12.1), or nothing.
    fn generic_params(&mut self) -> PResult<Vec<GenericParam>> {
        let mut params = Vec::new();
        if !self.eat(&Tok::LBracket) {
            return Ok(params);
        }
        loop {
            self.skip_newlines();
            if self.at(&Tok::RBracket) {
                break;
            }
            let name = self.ident()?;
            let mut bounds = Vec::new();
            if self.eat(&Tok::Colon) {
                bounds.push(self.bound(false)?);
                while self.eat(&Tok::Plus) {
                    bounds.push(self.bound(false)?);
                }
            }
            params.push(GenericParam { name, bounds });
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        self.skip_newlines();
        self.expect(Tok::RBracket)?;
        Ok(params)
    }

    fn type_declaration(&mut self, public: bool, start: Span) -> PResult<TypeDecl> {
        let foreign = self.prev_is_extern();
        self.bump();
        let name = self.ident()?;
        let generics = self.generic_params()?;
        if self.at(&Tok::LBrace) {
            return self
                .error(format!("expected `=`, found `{{`: a record is `type {} = {{ field: Type }}`", name.name));
        }
        // `extern type Name` declares an opaque C type.
        let body = if foreign && !self.at(&Tok::Eq) {
            TypeBody::Opaque
        } else {
            self.expect(Tok::Eq)?;
            if self.at(&Tok::LBrace) {
                // A field may have a default, which a literal may leave out;
                // not one of C, whose memory is all its fields.
                TypeBody::Record(self.record_body(if foreign { Defaults::Never } else { Defaults::Optional })?)
            } else {
                TypeBody::Newtype(self.type_expr()?)
            }
        };
        let span = start.to(self.prev_span());
        self.end_of_statement()?;
        let (annotations, uses) = (Vec::new(), Vec::new());
        Ok(TypeDecl {
            public,
            foreign: false,
            context: false,
            annotation: false,
            annotations,
            uses,
            name,
            generics,
            body,
            span,
            module: 0,
            unreflected: Vec::new(),
        })
    }

    /// Whether the token before the current one is `extern`.
    fn prev_is_extern(&self) -> bool {
        self.pos > 0 && self.tokens[self.pos - 1].tok == Tok::Kw(Kw::Extern)
    }

    fn enum_declaration(&mut self, public: bool, start: Span) -> PResult<EnumDecl> {
        self.bump();
        let name = self.ident()?;
        let generics = self.generic_params()?;
        self.expect(Tok::LBrace)?;
        let mut variants = Vec::new();
        loop {
            self.skip_newlines();
            if self.eat(&Tok::RBrace) {
                break;
            }
            let (mut annotations, uses) = self.annotations()?;
            // `@name("text")` names a variant outside the program, as a
            // field's does.
            let (named, other): (Vec<Annotation>, Vec<Annotation>) =
                annotations.drain(..).partition(|a| a.name.name == "name");
            self.misplaced(&other, "a variant");
            for annotation in &named {
                if !matches!(annotation.argument, Some(AnnotationArg::Text(_))) {
                    let message = "`@name` takes the name the variant has outside: `@name(\"in_progress\")`";
                    self.diags.error("E1102", annotation.span, message);
                }
            }
            let name = self.ident()?;
            let payload = match self.tok() {
                Tok::LParen => {
                    self.bump();
                    let mut items = Vec::new();
                    while !self.at(&Tok::RParen) {
                        items.push(self.type_expr()?);
                        if !self.eat(&Tok::Comma) {
                            break;
                        }
                    }
                    self.expect(Tok::RParen)?;
                    VariantPayload::Tuple(items)
                }
                Tok::LBrace => VariantPayload::Record(self.record_body(Defaults::Never)?),
                _ => VariantPayload::Unit,
            };
            variants.push(VariantDecl { annotations: named, uses, name, payload });
            self.field_separator()?;
        }
        let span = start.to(self.prev_span());
        self.end_of_statement()?;
        Ok(EnumDecl { public, uses: Vec::new(), name, generics, variants, span, module: 0, unreflected: Vec::new() })
    }

    /// `{ [priv] name: Type, ... }` separated by commas or newlines; with
    /// `defaults`, each `= value`: always a context's (11.16), as a record's
    /// or an annotation's may.
    fn record_body(&mut self, defaults: Defaults) -> PResult<Vec<FieldDecl>> {
        self.expect(Tok::LBrace)?;
        let mut fields = Vec::new();
        loop {
            self.skip_newlines();
            if self.eat(&Tok::RBrace) {
                return Ok(fields);
            }
            let (annotations, uses) = self.annotations()?;
            // `priv` is a modifier only when another field name follows (23.10).
            let private = self.at_kw(Kw::Priv) && self.nth(1) != &Tok::Colon;
            if private {
                self.bump();
            }
            let name = self.field_name()?;
            self.expect(Tok::Colon)?;
            let ty = self.type_expr()?;
            let default = match defaults {
                Defaults::Always => {
                    self.expect(Tok::Eq)?;
                    Some(self.expression()?)
                }
                Defaults::Optional if self.eat(&Tok::Eq) => Some(self.expression()?),
                _ => None,
            };
            fields.push(FieldDecl { private, name, ty, annotations, uses, default });
            self.field_separator()?;
        }
    }

    /// A field name may be a keyword (5.4).
    fn field_name(&mut self) -> PResult<Ident> {
        match self.tok().clone() {
            Tok::Ident(name) => Ok(Ident { name, span: self.bump() }),
            Tok::Kw(kw) => Ok(Ident { name: kw.as_str().into(), span: self.bump() }),
            _ => self.expected("field name"),
        }
    }

    /// `,` and/or newlines between fields; nothing is needed before `}`.
    fn field_separator(&mut self) -> PResult<()> {
        let comma = self.eat(&Tok::Comma);
        let newline = self.at(&Tok::Newline);
        self.skip_newlines();
        if comma || newline || self.at(&Tok::RBrace) { Ok(()) } else { self.expected("`,` or a new line") }
    }

    fn field_inits(&mut self) -> PResult<Vec<FieldInit>> {
        self.delimited(|this| this.field_inits_inner())
    }

    fn field_inits_inner(&mut self) -> PResult<Vec<FieldInit>> {
        self.expect(Tok::LBrace)?;
        let mut fields = Vec::new();
        loop {
            self.skip_newlines();
            if self.eat(&Tok::RBrace) {
                return Ok(fields);
            }
            let name = self.field_name()?;
            let value = if self.eat(&Tok::Colon) { Some(self.expression()?) } else { None };
            fields.push(FieldInit { name, value });
            self.field_separator()?;
        }
    }

    /// A function or method; with `foreign`, an `extern fn`, whose
    /// parameters may end with C's `...`.
    fn function(&mut self, public: bool, start: Span, foreign: bool) -> PResult<FnDecl> {
        self.expect(Tok::Kw(Kw::Fn))?;
        let first = self.ident()?;
        let first_generics = self.generic_params()?;
        let (owner, owner_generics, name, generics) = if self.eat(&Tok::Dot) {
            let mut owner = first;
            let mut name = self.ident()?;
            // `fn models.User.greet`: a type of another module.
            while self.eat(&Tok::Dot) {
                owner = Ident { name: format!("{}.{}", owner.name, name.name), span: owner.span.to(name.span) };
                name = self.ident()?;
            }
            (Some(owner), first_generics, name, self.generic_params()?)
        } else {
            (None, Vec::new(), first, first_generics)
        };
        self.expect(Tok::LParen)?;
        let (mut params, mut apart) = (Vec::new(), Vec::new());
        loop {
            self.skip_newlines();
            if self.at(&Tok::RParen) {
                break;
            }
            params.push(self.parameter(params.is_empty(), &mut apart)?);
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        self.skip_newlines();
        self.expect(Tok::RParen)?;
        let dots = params.last().filter(|p| p.name.name == "...").map(|p| p.span);
        if dots.is_some() {
            params.pop();
        }
        let misplaced = params.iter().find(|p| p.name.name == "...").map(|p| p.span);
        if let Some(span) = misplaced.or(dots.filter(|_| !foreign)) {
            let message = if foreign && misplaced.is_some() {
                "C's `...` must be the last parameter"
            } else {
                "C's `...` only ends the parameters of an `extern fn`; a Tondo variadic parameter is `name: ...T`"
            };
            self.diags.error("E0004", span, message);
        }
        let variadic = dots.is_some();
        let result = if self.eat(&Tok::Colon) { Some(self.function_result()?) } else { None };
        // A required method of a trait ends at its signature.
        let told = (!apart.is_empty()).then(|| self.pattern_parameters(&params, &apart));
        let mut body = if self.at(&Tok::LBrace) { Some(self.block()?) } else { None };
        if let (Some(told), Some(body)) = (told, &mut body) {
            self.take_apart(told, apart, body, None);
        }
        let span = start.to(self.prev_span());
        self.end_of_statement()?;
        Ok(FnDecl {
            public,
            is_unsafe: false,
            foreign: foreign.then(|| Foreign { symbol: name.name.clone(), variadic }),
            annotations: Vec::new(),
            uses: Vec::new(),
            owner,
            owner_generics,
            name,
            generics,
            params,
            result,
            body,
            span,
            module: 0,
            written: false,
        })
    }

    /// The error of a function with patterns, `apart`, where the names of its
    /// parameters go (14.6), before its body, if it has one: without it, as in
    /// a trait or an `extern fn`, nothing takes the value apart.
    fn pattern_parameters(&mut self, params: &[Param], apart: &[(Pattern, Ident)]) -> Told {
        let written = params.iter().map(|param| {
            let rest = self.file.slice(Span::new(param.name.span.end, param.span.end));
            match apart.iter().any(|(pattern, _)| pattern.span == param.name.span) {
                true => format!("{}{rest}", param.name.name),
                false => self.file.slice(param.span).to_string(),
            }
        });
        let written: Vec<String> = written.collect();
        let named = |param: &&Param| apart.iter().any(|(pattern, _)| pattern.span == param.name.span);
        if self.at(&Tok::LBrace) && !params.iter().filter(named).any(|param| param.variadic) {
            let values = params.iter().filter(named).all(|param| param.mode == Mode::Value);
            return self.told_apart("function", &written.join(", "), apart, values);
        }
        let (first, name) = &apart[0];
        let named = params.iter().position(|param| param.name.span == name.span).map_or("", |at| &written[at]);
        let shown = self.file.slice(first.span);
        let message =
            format!("a function's parameters are names, and `{shown}` is a pattern: name the value, as `{named}`");
        self.diags.error("E0004", first.span, message);
        Told { at: self.diags.list.len() - 1, instead: String::new(), values: false }
    }

    /// One bound of a list: a type, or `~Copy`. In an opaque result each
    /// bound is a path, since a `!` that follows belongs to the function.
    fn bound(&mut self, opaque: bool) -> PResult<TypeExpr> {
        let start = self.span();
        if !self.eat(&Tok::Tilde) {
            return if opaque { self.primary_type() } else { self.type_expr() };
        }
        let name = self.ident()?;
        if name.name != "Copy" {
            self.diags.error("E0004", name.span, "only `Copy` can be relaxed with `~`: write `~Copy`");
        }
        Ok(TypeExpr { kind: TypeKind::NotCopy, span: start.to(name.span) })
    }

    /// A function's result: a type, or `impl A + B` with an optional
    /// `! E` channel (12.8), which no other position accepts.
    fn function_result(&mut self) -> PResult<TypeExpr> {
        let start = self.span();
        if !self.eat_kw(Kw::Impl) {
            return self.type_expr();
        }
        // Each bound is a path; the `!` that may follow belongs to the function.
        let mut bounds = vec![self.bound(true)?];
        while self.eat(&Tok::Plus) {
            bounds.push(self.bound(true)?);
        }
        let opaque = TypeExpr { kind: TypeKind::Opaque(bounds), span: start.to(self.prev_span()) };
        if !self.eat(&Tok::Bang) {
            return Ok(opaque);
        }
        let err = self.error_type()?;
        Ok(TypeExpr {
            span: start.to(err.span),
            kind: TypeKind::Result { ok: Some(Box::new(opaque)), err: Box::new(err) },
        })
    }

    fn trait_declaration(&mut self, public: bool, start: Span) -> PResult<TraitDecl> {
        self.bump();
        let name = self.ident()?;
        let generics = self.generic_params()?;
        let mut requires = Vec::new();
        if self.eat(&Tok::Colon) {
            let no_brace = std::mem::replace(&mut self.no_brace, true);
            requires.push(self.type_expr());
            while self.eat(&Tok::Plus) {
                requires.push(self.type_expr());
            }
            self.no_brace = no_brace;
        }
        let requires = requires.into_iter().collect::<PResult<Vec<_>>>()?;
        let methods = self.method_block()?;
        let span = start.to(self.prev_span());
        self.end_of_statement()?;
        Ok(TraitDecl { public, name, generics, requires, methods, uses: Vec::new(), span, module: 0 })
    }

    fn impl_declaration(&mut self, start: Span) -> PResult<ImplDecl> {
        self.bump();
        let generics = self.generic_params()?;
        let trait_ref = self.type_expr()?;
        if self.at(&Tok::LBrace) {
            return self.error(
                "expected `for`, found `{`: `impl Trait for Type { ... }` implements a trait; a type's own methods are declared apart, as `fn Type.method(self): Result { ... }`",
            );
        }
        self.expect(Tok::Kw(Kw::For))?;
        let no_brace = std::mem::replace(&mut self.no_brace, true);
        let target = self.type_expr();
        self.no_brace = no_brace;
        let target = target?;
        let methods = self.method_block()?;
        let span = start.to(self.prev_span());
        self.end_of_statement()?;
        Ok(ImplDecl { generics, trait_ref, target, methods, span, module: 0 })
    }

    /// `{ fn ... }` of a trait or implementation.
    fn method_block(&mut self) -> PResult<Vec<FnDecl>> {
        self.expect(Tok::LBrace)?;
        let mut methods = Vec::new();
        loop {
            self.skip_newlines();
            if self.eat(&Tok::RBrace) {
                return Ok(methods);
            }
            let start = self.span();
            let is_unsafe = self.at_kw(Kw::Unsafe) && self.nth(1) == &Tok::Kw(Kw::Fn);
            if is_unsafe {
                self.bump();
            }
            if !self.at_kw(Kw::Fn) {
                return self.expected("`fn`");
            }
            let mut method = self.function(false, start, false)?;
            method.is_unsafe = is_unsafe;
            methods.push(method);
        }
    }

    // ---- types -----------------------------------------------------------

    fn type_expr(&mut self) -> PResult<TypeExpr> {
        let first = self.result_type()?;
        if !self.at(&Tok::Pipe) {
            return Ok(first);
        }
        let mut members = vec![first];
        while self.eat(&Tok::Pipe) {
            members.push(self.result_type()?);
        }
        let span = members[0].span.to(self.prev_span());
        Ok(TypeExpr { kind: TypeKind::Union(members), span })
    }

    fn result_type(&mut self) -> PResult<TypeExpr> {
        let start = self.span();
        if self.eat(&Tok::Bang) {
            let err = self.error_type()?;
            return Ok(TypeExpr { span: start.to(err.span), kind: TypeKind::Result { ok: None, err: Box::new(err) } });
        }
        let ok = self.optional_type()?;
        if !self.eat(&Tok::Bang) {
            return Ok(ok);
        }
        let err = self.error_type()?;
        Ok(TypeExpr {
            span: ok.span.to(err.span),
            kind: TypeKind::Result { ok: Some(Box::new(ok)), err: Box::new(err) },
        })
    }

    fn error_type(&mut self) -> PResult<TypeExpr> {
        if self.at(&Tok::LParen) {
            let start = self.bump();
            let inner = self.type_expr()?;
            self.expect(Tok::RParen)?;
            return Ok(TypeExpr { kind: inner.kind, span: start.to(self.prev_span()) });
        }
        self.optional_type()
    }

    fn optional_type(&mut self) -> PResult<TypeExpr> {
        let inner = self.primary_type()?;
        if self.at(&Tok::Coalesce) {
            return self.error("an option of an option is written `(T?)?`");
        }
        if self.eat(&Tok::Question) {
            let mut ty = TypeExpr { span: inner.span.to(self.prev_span()), kind: TypeKind::Optional(Box::new(inner)) };
            // `T??`, which the lexer reported, read as `(T?)?`.
            if self.at(&Tok::Question) && self.span().start == ty.span.end {
                self.bump();
                ty = TypeExpr { span: ty.span.to(self.prev_span()), kind: TypeKind::Optional(Box::new(ty)) };
            }
            return Ok(ty);
        }
        Ok(inner)
    }

    fn primary_type(&mut self) -> PResult<TypeExpr> {
        let start = self.span();
        match self.tok() {
            Tok::Ident(_) => {
                let mut segments = vec![self.ident()?];
                while self.eat(&Tok::Dot) {
                    segments.push(self.ident()?);
                }
                let mut args = Vec::new();
                if self.eat(&Tok::LBracket) {
                    while !self.at(&Tok::RBracket) {
                        args.push(self.type_expr()?);
                        if !self.eat(&Tok::Comma) {
                            break;
                        }
                    }
                    self.expect(Tok::RBracket)?;
                }
                Ok(TypeExpr { kind: TypeKind::Path { segments, args }, span: start.to(self.prev_span()) })
            }
            Tok::LParen => {
                self.bump();
                let first = self.type_expr()?;
                if self.eat(&Tok::RParen) {
                    return Ok(TypeExpr { kind: first.kind, span: start.to(self.prev_span()) });
                }
                let mut items = vec![first];
                while self.eat(&Tok::Comma) && !self.at(&Tok::RParen) {
                    items.push(self.type_expr()?);
                }
                self.expect(Tok::RParen)?;
                Ok(TypeExpr { kind: TypeKind::Tuple(items), span: start.to(self.prev_span()) })
            }
            Tok::Kw(Kw::Fn) => {
                self.bump();
                self.expect(Tok::LParen)?;
                let (mut params, mut modes, mut variadic) = (Vec::new(), Vec::new(), false);
                loop {
                    self.skip_newlines();
                    if self.at(&Tok::RParen) {
                        break;
                    }
                    modes.push(self.mode());
                    variadic = self.eat(&Tok::Ellipsis);
                    // C's `...`, last in an `extern fn(...)` type, has a
                    // mode but no type.
                    if variadic {
                        let save = self.pos;
                        self.eat(&Tok::Comma);
                        self.skip_newlines();
                        if self.at(&Tok::RParen) {
                            break;
                        }
                        self.pos = save;
                    }
                    params.push(self.type_expr()?);
                    if !self.eat(&Tok::Comma) {
                        break;
                    }
                }
                self.skip_newlines();
                self.expect(Tok::RParen)?;
                let result = if self.eat(&Tok::Colon) { Some(Box::new(self.result_type()?)) } else { None };
                Ok(TypeExpr {
                    kind: TypeKind::Fn { params, modes, variadic, result, is_unsafe: false, is_extern: false },
                    span: start.to(self.prev_span()),
                })
            }
            Tok::Kw(Kw::Unsafe | Kw::Extern) if self.nth(1) == &Tok::Kw(Kw::Fn) => {
                let keyword = self.bump_token().tok;
                // A `?` after it belongs to the whole function type.
                let mut ty = self.primary_type()?;
                if let TypeKind::Fn { is_unsafe, is_extern, .. } = &mut ty.kind {
                    *is_unsafe = keyword == Tok::Kw(Kw::Unsafe);
                    *is_extern = keyword == Tok::Kw(Kw::Extern);
                }
                ty.span = start.to(ty.span);
                Ok(ty)
            }
            _ => self.expected("type"),
        }
    }

    // ---- statements ------------------------------------------------------

    fn block(&mut self) -> PResult<Block> {
        self.delimited(|this| this.block_inner())
    }

    fn block_inner(&mut self) -> PResult<Block> {
        let start = self.expect(Tok::LBrace)?;
        let mut stmts = Vec::new();
        let mut tail = None;
        loop {
            self.skip_newlines();
            if self.at(&Tok::RBrace) || self.at(&Tok::Eof) {
                break;
            }
            let before = self.pos;
            match self.statement_or_tail() {
                Ok(Ok(stmt)) => stmts.push(stmt),
                Ok(Err(expr)) => {
                    tail = Some(Box::new(expr));
                    break;
                }
                Err(()) => {
                    self.recover();
                    if self.pos == before && !self.at(&Tok::RBrace) {
                        self.bump();
                    }
                }
            }
        }
        let end = self.expect(Tok::RBrace)?;
        Ok(Block { stmts, tail, span: start.to(end) })
    }

    /// Parses a statement, or the expression that ends a block (`Err(expr)`).
    fn statement_or_tail(&mut self) -> PResult<Result<Stmt, Expr>> {
        if self.at_kw(Kw::Test) || self.at_kw(Kw::Suite) {
            let keyword = self.tok().describe();
            let message = format!("a {keyword} is declared at the top level of a test file or inside a `suite`");
            self.diags.error("E0004", self.span(), message);
            return Err(());
        }
        if self.starts_statement() {
            return self.statement().map(Ok);
        }
        let expr = self.expression()?;
        let save = self.pos;
        self.skip_newlines();
        if self.at(&Tok::RBrace) {
            return Ok(Err(expr));
        }
        self.pos = save;
        self.finish_expression_statement(expr).map(Ok)
    }

    fn starts_statement(&self) -> bool {
        matches!(
            self.tok(),
            Tok::Kw(Kw::Let | Kw::Var | Kw::Return | Kw::Fail | Kw::Break | Kw::Continue | Kw::For | Kw::Defer)
        ) || matches!(self.tok(), Tok::Ident(name) if name == "_")
            || self.at_kw(Kw::With) && matches!(self.nth(1), Tok::Ident(_))
            || self.foreign_block().is_some()
    }

    /// A block that another language opens with a word, and what Tondo
    /// writes instead.
    fn foreign_block(&self) -> Option<&'static str> {
        let Tok::Ident(word) = self.tok() else { return None };
        if self.nth(1) != &Tok::LBrace {
            return None;
        }
        match word.as_str() {
            "loop" => Some("a loop until `break` is `for { ... }`"),
            "try" => Some(TRY_BLOCK),
            // Swift's `do { ... } catch { ... }` is a `try`.
            "do" if self.caught() => Some(TRY_BLOCK),
            "do" => Some("a loop that runs at least once is `for { ... }` with `if done { break }` at its end"),
            _ => None,
        }
    }

    /// Whether the block opened by the next token is followed by `catch`.
    fn caught(&self) -> bool {
        let mut depth = 0usize;
        for (at, token) in self.tokens[self.pos + 1..].iter().enumerate() {
            match token.tok {
                Tok::LBrace => depth += 1,
                Tok::RBrace if depth == 1 => {
                    let after = self.tokens.get(self.pos + 1 + at + 1).map(|t| &t.tok);
                    return matches!(after, Some(Tok::Ident(word)) if word == "catch");
                }
                Tok::RBrace => depth -= 1,
                Tok::Eof => return false,
                _ => {}
            }
        }
        false
    }

    fn statement(&mut self) -> PResult<Stmt> {
        let start = self.span();
        let kind = match self.tok().clone() {
            Tok::Kw(kw @ (Kw::Let | Kw::Var)) => {
                self.bump();
                if kw == Kw::Let && self.at_kw(Kw::Mut) && matches!(self.nth(1), Tok::Ident(_)) {
                    return self.error("`let mut` declares nothing in Tondo: a variable is `var name = value`");
                }
                let pattern = self.pattern()?;
                let ty = if self.eat(&Tok::Colon) { Some(self.type_expr()?) } else { None };
                let value = if self.eat(&Tok::Eq) { Some(self.expression()?) } else { None };
                StmtKind::Let { mutable: kw == Kw::Var, pattern, ty, value }
            }
            Tok::Kw(Kw::Return | Kw::Fail | Kw::Break | Kw::Continue) => self.transfer()?,
            Tok::Kw(Kw::For) => self.for_statement()?,
            // `with Context { ... }` changes a context; `value with { ... }`
            // is an expression that starts with the value (11.16).
            // `with saved` gives back the contexts a `Contexts` captured.
            Tok::Kw(Kw::With) if matches!(self.nth(1), Tok::Ident(_)) => {
                self.bump();
                // A path and `{`: a context's fields.
                let mut ahead = 1;
                while self.nth(ahead) == &Tok::Dot && matches!(self.nth(ahead + 1), Tok::Ident(_)) {
                    ahead += 2;
                }
                if self.nth(ahead) == &Tok::LBrace {
                    let mut path = vec![self.ident()?];
                    while self.eat(&Tok::Dot) {
                        path.push(self.ident()?);
                    }
                    let fields = self.field_inits()?;
                    StmtKind::With { path, fields }
                } else {
                    StmtKind::Activate(self.expression()?)
                }
            }
            Tok::Kw(Kw::Defer) => {
                self.bump();
                if self.at(&Tok::LBrace) {
                    StmtKind::Defer(Defer::Block(self.block()?))
                } else {
                    StmtKind::Defer(Defer::Call(self.expression()?))
                }
            }
            Tok::Ident(name) if name == "_" && self.nth(1) == &Tok::Eq => {
                self.bump();
                self.bump();
                StmtKind::Discard(self.expression()?)
            }
            Tok::Ident(_) if self.foreign_block().is_some() => {
                let message = self.foreign_block().unwrap_or_default();
                return self.error(message);
            }
            _ => {
                let expr = self.expression()?;
                return self.finish_expression_statement(expr);
            }
        };
        let span = start.to(self.prev_span());
        self.end_of_statement()?;
        Ok(Stmt { kind, span })
    }

    /// `=` (as `Some(None)`) or a compound assignment's operator.
    fn assignment_op(&self) -> Option<Option<BinOp>> {
        match self.tok() {
            Tok::Eq => Some(None),
            Tok::PlusEq => Some(Some(BinOp::Add)),
            Tok::MinusEq => Some(Some(BinOp::Sub)),
            Tok::StarEq => Some(Some(BinOp::Mul)),
            Tok::SlashEq => Some(Some(BinOp::Div)),
            Tok::PercentEq => Some(Some(BinOp::Rem)),
            Tok::AmpEq => Some(Some(BinOp::BitAnd)),
            Tok::PipeEq => Some(Some(BinOp::BitOr)),
            Tok::CaretEq => Some(Some(BinOp::BitXor)),
            Tok::ShlEq => Some(Some(BinOp::Shl)),
            Tok::ShrEq => Some(Some(BinOp::Shr)),
            _ => None,
        }
    }

    fn finish_expression_statement(&mut self, expr: Expr) -> PResult<Stmt> {
        let op = self.assignment_op();
        let start = expr.span;
        let kind = match op {
            Some(op) => {
                self.bump();
                let value = self.expression()?;
                StmtKind::Assign { target: expr, op, value }
            }
            None => StmtKind::Expr(expr),
        };
        let span = start.to(self.prev_span());
        self.end_of_statement()?;
        Ok(Stmt { kind, span })
    }

    /// Whether the `for` header has an `in` at its top level, which makes it
    /// an iteration (23.16).
    fn header_has_in(&self) -> bool {
        let mut depth = 0usize;
        for (offset, token) in self.tokens[self.pos..].iter().enumerate() {
            match token.tok {
                Tok::Kw(Kw::In) if depth == 0 => return true,
                // A record pattern, as in `for Point { x, y } in points`,
                // unless the brace opens the body.
                Tok::LBrace if depth == 0 => return self.record_pattern_before_in(self.pos + offset),
                Tok::LParen | Tok::LBracket | Tok::LBrace => depth += 1,
                Tok::RParen | Tok::RBracket | Tok::RBrace => depth = depth.saturating_sub(1),
                Tok::Eof | Tok::Newline if depth == 0 => return false,
                _ => {}
            }
        }
        false
    }

    /// Whether the braces opening at `open` close right before `in`.
    fn record_pattern_before_in(&self, open: usize) -> bool {
        let mut depth = 0usize;
        for (offset, token) in self.tokens[open..].iter().enumerate() {
            match token.tok {
                Tok::LParen | Tok::LBracket | Tok::LBrace => depth += 1,
                Tok::RParen | Tok::RBracket | Tok::RBrace => {
                    depth -= 1;
                    if depth == 0 {
                        return matches!(self.tokens.get(open + offset + 1), Some(t) if t.tok == Tok::Kw(Kw::In));
                    }
                }
                Tok::Eof => return false,
                _ => {}
            }
        }
        false
    }

    fn for_statement(&mut self) -> PResult<StmtKind> {
        let (header, body) = self.for_parts()?;
        Ok(StmtKind::For { header, body })
    }

    /// `for header { body }`, a statement or a value (13.3).
    fn for_parts(&mut self) -> PResult<(ForHeader, Block)> {
        self.bump();
        if self.at(&Tok::LParen) && matches!(self.nth(1), Tok::Ident(_)) && matches!(self.nth(2), Tok::Eq) {
            return self
                .error("Tondo has no C-style `for`: count with a range, `for i in 0..count { ... }`".to_string());
        }
        if self.at(&Tok::LBrace) {
            return Ok((ForHeader::Infinite, self.block()?));
        }
        let in_header = self.header_has_in();
        let no_brace = std::mem::replace(&mut self.no_brace, true);
        let header = if in_header {
            let pattern = self.pattern()?;
            self.expect(Tok::Kw(Kw::In))?;
            self.expression().map(|source| ForHeader::In { pattern, source })
        } else {
            self.expression().map(ForHeader::Condition)
        };
        self.no_brace = no_brace;
        let header = header?;
        if let ForHeader::In { source, .. } | ForHeader::Condition(source) = &header {
            self.record_in_header(source)?;
        }
        Ok((header, self.block()?))
    }

    /// A record literal cannot follow a header expression directly, since
    /// its `{` would open the body (23.27); suggests the parentheses.
    fn record_in_header(&mut self, header: &Expr) -> PResult<()> {
        let path = matches!(header.kind, ExprKind::Path(_) | ExprKind::Generic { .. });
        if path && self.at(&Tok::LBrace) && matches!(self.nth(1), Tok::Ident(_)) && self.nth(2) == &Tok::Colon {
            return self.error("a record literal in a header needs parentheses: `(Type { field: value })`");
        }
        Ok(())
    }

    // ---- expressions -----------------------------------------------------

    fn expression(&mut self) -> PResult<Expr> {
        match self.tok() {
            Tok::Kw(Kw::If) => self.if_expression(),
            Tok::Kw(Kw::Match) => self.match_expression(),
            Tok::Kw(Kw::Select) => self.select_expression(),
            _ => {
                let mut expr = self.binary(0)?;
                while self.eat_kw(Kw::With) {
                    let updates = self.field_inits()?;
                    let span = expr.span.to(self.prev_span());
                    expr = Expr { kind: ExprKind::With { base: Box::new(expr), updates }, span };
                }
                // `??`, the lowest level, associates to the right (17.11).
                if self.eat(&Tok::Coalesce) {
                    let fallback = self.fallback()?;
                    let span = expr.span.to(fallback.span);
                    expr = Expr { kind: ExprKind::Coalesce(Box::new(expr), Box::new(fallback)), span };
                }
                Ok(expr)
            }
        }
    }

    fn match_expression(&mut self) -> PResult<Expr> {
        let start = self.bump();
        let no_brace = std::mem::replace(&mut self.no_brace, true);
        let scrutinee = self.expression();
        self.no_brace = no_brace;
        let scrutinee = scrutinee?;
        self.record_in_header(&scrutinee)?;
        let scrutinee = Box::new(scrutinee);
        let arms = self.delimited(|this| this.match_arms())?;
        Ok(Expr { kind: ExprKind::Match { scrutinee, arms }, span: start.to(self.prev_span()) })
    }

    fn match_arms(&mut self) -> PResult<Vec<MatchArm>> {
        self.expect(Tok::LBrace)?;
        let mut arms = Vec::new();
        loop {
            self.skip_newlines();
            if self.eat(&Tok::RBrace) {
                return Ok(arms);
            }
            if self.at(&Tok::Eof) {
                return self.expected("`}`");
            }
            match self.match_arm() {
                Ok(arm) => arms.push(arm),
                // Recover at the next arm.
                Err(()) => self.recover(),
            }
        }
    }

    fn match_arm(&mut self) -> PResult<MatchArm> {
        let first = self.pattern()?;
        // `A | B =>`: the alternatives of one arm.
        let pattern = if self.at(&Tok::Pipe) {
            let mut alternatives = vec![first];
            while self.eat(&Tok::Pipe) {
                alternatives.push(self.pattern()?);
            }
            let span = alternatives[0].span.to(alternatives[alternatives.len() - 1].span);
            Pattern { kind: PatternKind::Or(alternatives), span }
        } else {
            first
        };
        let guard = if self.eat_kw(Kw::If) { Some(self.arm_head(|this| this.expression())?) } else { None };
        if guard.is_some() && self.arrow_ahead() {
            return self.error("an arrow in a guard goes in parentheses, as `if ready(x => x > 0) =>`");
        }
        self.expect(Tok::FatArrow)?;
        let body = self.arm_body()?;
        Ok(MatchArm { span: pattern.span.to(self.prev_span()), pattern, guard, body })
    }

    /// `select { arms }` (11.14).
    fn select_expression(&mut self) -> PResult<Expr> {
        let start = self.bump();
        let arms = self.delimited(|this| this.select_arms())?;
        Ok(Expr { kind: ExprKind::Select(arms), span: start.to(self.prev_span()) })
    }

    fn select_arms(&mut self) -> PResult<Vec<SelectArm>> {
        self.expect(Tok::LBrace)?;
        let mut arms = Vec::new();
        loop {
            self.skip_newlines();
            if self.eat(&Tok::RBrace) {
                return Ok(arms);
            }
            if self.at(&Tok::Eof) {
                return self.expected("`}`");
            }
            match self.select_arm() {
                Ok(arm) => arms.push(arm),
                Err(()) => self.recover(),
            }
        }
    }

    fn select_arm(&mut self) -> PResult<SelectArm> {
        let start = self.span();
        let (pattern, operation) = if self.eat_kw(Kw::Else) {
            (None, None)
        } else if self.eat_kw(Kw::Let) {
            let pattern = self.pattern()?;
            self.expect(Tok::Eq)?;
            (Some(pattern), Some(self.arm_head(|this| this.expression())?))
        } else {
            (None, Some(self.arm_head(|this| this.expression())?))
        };
        if operation.is_some() && self.arrow_ahead() {
            return self.error("an arrow in a select's operation goes in parentheses, as `ready(x => x > 0) =>`");
        }
        self.expect(Tok::FatArrow)?;
        let body = self.arm_body()?;
        Ok(SelectArm { pattern, operation, body, span: start.to(self.prev_span()) })
    }

    /// What follows `=>` in a `match` or `select` arm, up to its end.
    fn arm_body(&mut self) -> PResult<ArmBody> {
        let start = self.span();
        let statement =
            |kind: StmtKind, this: &Self| ArmBody::Statement(Box::new(Stmt { kind, span: start.to(this.prev_span()) }));
        let body = match self.tok() {
            Tok::Kw(Kw::Return | Kw::Fail | Kw::Break | Kw::Continue) => {
                let kind = self.transfer()?;
                statement(kind, self)
            }
            Tok::Ident(name) if name == "_" && self.nth(1) == &Tok::Eq => {
                self.bump();
                self.bump();
                let kind = StmtKind::Discard(self.expression()?);
                statement(kind, self)
            }
            Tok::Kw(kw @ (Kw::Let | Kw::Var | Kw::Defer)) => {
                return self.error(format!("`{}` in a match arm needs a block: `=> {{ ... }}`", kw.as_str()));
            }
            _ => {
                let expr = self.expression()?;
                match self.assignment_op() {
                    Some(op) => {
                        self.bump();
                        let value = self.expression()?;
                        statement(StmtKind::Assign { target: expr, op, value }, self)
                    }
                    None => ArmBody::Expr(expr),
                }
            }
        };
        // An arm ends at a new line or a comma (23.17).
        if !self.eat(&Tok::Comma) && !self.at(&Tok::Newline) && !self.at(&Tok::RBrace) {
            return self.expected("a new line after the arm");
        }
        Ok(body)
    }

    /// What follows `??`: an expression, or `return`, `fail`, `break` or
    /// `continue`, kept as a block that holds only that.
    fn fallback(&mut self) -> PResult<Expr> {
        if !matches!(self.tok(), Tok::Kw(Kw::Return | Kw::Fail | Kw::Break | Kw::Continue)) {
            if matches!(self.tok(), Tok::Newline | Tok::RParen | Tok::RBrace | Tok::Eof | Tok::Comma) {
                return self.error(
                    "`??` needs what to give when there is no value, as `value ?? fallback`; to propagate twice, write `(value?)?`",
                );
            }
            return self.expression();
        }
        let start = self.span();
        let kind = self.transfer()?;
        let span = start.to(self.prev_span());
        let stmts = vec![Stmt { kind, span }];
        Ok(Expr { kind: ExprKind::Block(Block { stmts, tail: None, span }), span })
    }

    /// `return`, `fail`, `break` or `continue` (shared by statements and arms).
    fn transfer(&mut self) -> PResult<StmtKind> {
        Ok(match self.bump_token().tok {
            Tok::Kw(Kw::Return) => {
                let value = if matches!(self.tok(), Tok::Newline | Tok::RBrace | Tok::Eof | Tok::Comma) {
                    None
                } else {
                    Some(self.expression()?)
                };
                StmtKind::Return(value)
            }
            Tok::Kw(Kw::Fail) => StmtKind::Fail(self.expression()?),
            Tok::Kw(Kw::Break) => StmtKind::Break,
            _ => StmtKind::Continue,
        })
    }

    // ---- patterns --------------------------------------------------------

    fn pattern(&mut self) -> PResult<Pattern> {
        let start = self.span();
        let kind = match self.tok().clone() {
            Tok::Ident(name) if name == "_" => {
                self.bump();
                PatternKind::Wildcard
            }
            Tok::Kw(Kw::None) => {
                self.bump();
                PatternKind::None
            }
            Tok::Kw(Kw::True | Kw::False) | Tok::Int { .. } | Tok::Float { .. } | Tok::Char(_) => {
                PatternKind::Literal(self.primary()?)
            }
            Tok::Str(parts) => {
                if parts.iter().any(|p| matches!(p, StrPart::Expr(..))) {
                    return self.error("an interpolated string is not a pattern");
                }
                PatternKind::Literal(self.primary()?)
            }
            Tok::Minus if matches!(self.nth(1), Tok::Int { .. } | Tok::Float { .. }) => {
                PatternKind::Literal(self.unary()?)
            }
            Tok::LParen => {
                self.bump();
                if self.eat(&Tok::RParen) {
                    PatternKind::Literal(Expr { kind: ExprKind::Unit, span: start.to(self.prev_span()) })
                } else {
                    let first = self.pattern()?;
                    if self.eat(&Tok::RParen) {
                        return Ok(Pattern { kind: first.kind, span: start.to(self.prev_span()) });
                    }
                    let mut items = vec![first];
                    while self.eat(&Tok::Comma) && !self.at(&Tok::RParen) {
                        items.push(self.pattern()?);
                    }
                    self.expect(Tok::RParen)?;
                    PatternKind::Tuple(items)
                }
            }
            Tok::Ident(_) => {
                let mut path = vec![self.ident()?];
                while self.eat(&Tok::Dot) {
                    path.push(self.ident()?);
                }
                match self.tok() {
                    Tok::LBracket => {
                        // `Type[Args](pattern)` tests a union member (9.6).
                        self.bump();
                        let mut args = vec![self.type_expr()?];
                        while self.eat(&Tok::Comma) && !self.at(&Tok::RBracket) {
                            args.push(self.type_expr()?);
                        }
                        self.expect(Tok::RBracket)?;
                        let ty = TypeExpr {
                            kind: TypeKind::Path { segments: path, args },
                            span: start.to(self.prev_span()),
                        };
                        self.expect(Tok::LParen)?;
                        let inner = self.pattern()?;
                        self.expect(Tok::RParen)?;
                        PatternKind::Member { ty, inner: Box::new(inner) }
                    }
                    Tok::LParen => {
                        self.bump();
                        let mut args = Vec::new();
                        while !self.at(&Tok::RParen) {
                            args.push(self.pattern()?);
                            if !self.eat(&Tok::Comma) {
                                break;
                            }
                        }
                        self.expect(Tok::RParen)?;
                        PatternKind::Constructor { path, args }
                    }
                    Tok::LBrace => {
                        let (fields, rest) = self.field_patterns()?;
                        PatternKind::Record { path, fields, rest }
                    }
                    _ if path.len() == 1 => PatternKind::Binding(path.pop().unwrap()),
                    _ => PatternKind::Path(path),
                }
            }
            Tok::LBracket => {
                self.bump();
                let mut items = Vec::new();
                let mut rest = None;
                while !self.at(&Tok::RBracket) {
                    if self.eat(&Tok::DotDot) {
                        if items.is_empty() {
                            return self.error(
                                "`..` needs at least one pattern before it; `[..rest]` is just `rest` and `[..]` is `_`",
                            );
                        }
                        let mode = if self.eat_kw(Kw::Ref) { Mode::Ref } else { Mode::Value };
                        rest = Some(match self.tok() {
                            Tok::Ident(_) => Some((mode, self.ident()?)),
                            _ if mode == Mode::Ref => return self.expected("a name after `..ref`"),
                            _ => None,
                        });
                        self.eat(&Tok::Comma);
                        break;
                    }
                    items.push(self.pattern()?);
                    if !self.eat(&Tok::Comma) {
                        break;
                    }
                }
                if !self.at(&Tok::RBracket) && rest.is_some() {
                    return self.error("`..` must be the last item of an array pattern");
                }
                self.expect(Tok::RBracket)?;
                PatternKind::Array { items, rest }
            }
            Tok::Kw(Kw::Ref | Kw::Mut | Kw::Var) => {
                let mode = self.mode();
                if matches!(self.tok(), Tok::Ident(name) if name == "_") {
                    let message = format!("`{} _` borrows nothing; `_` alone ignores the part", mode.keyword());
                    self.diags.error("E1202", start.to(self.span()), message);
                }
                PatternKind::Loan(mode, self.ident()?)
            }
            Tok::Kw(kw) => {
                return self
                    .error(format!("`{}` is a keyword and cannot name a binding: choose another name", kw.as_str()));
            }
            Tok::DotDot => {
                return self.error(
                    "`..` skips the rest of a record's fields or of an array's items; for the values of a variant or a tuple, write `_` for each, as `Circle(_)`",
                );
            }
            _ => return self.expected("pattern"),
        };
        Ok(Pattern { kind, span: start.to(self.prev_span()) })
    }

    fn field_patterns(&mut self) -> PResult<(Vec<FieldPattern>, bool)> {
        self.expect(Tok::LBrace)?;
        let mut fields = Vec::new();
        let mut rest = false;
        loop {
            self.skip_newlines();
            if self.eat(&Tok::RBrace) {
                return Ok((fields, rest));
            }
            if self.eat(&Tok::DotDot) {
                rest = true;
            } else if matches!(self.tok(), Tok::Kw(Kw::Ref | Kw::Mut | Kw::Var)) {
                // `ref field` abbreviates `field: ref field`.
                let start = self.span();
                let mode = self.mode();
                let name = self.field_name()?;
                let kind = PatternKind::Loan(mode, name.clone());
                let pattern = Pattern { kind, span: start.to(name.span) };
                fields.push(FieldPattern { name, pattern: Some(pattern) });
            } else {
                let name = self.field_name()?;
                let pattern = if self.eat(&Tok::Colon) { Some(self.pattern()?) } else { None };
                fields.push(FieldPattern { name, pattern });
            }
            self.field_separator()?;
        }
    }

    fn if_expression(&mut self) -> PResult<Expr> {
        let start = self.bump();
        let no_brace = std::mem::replace(&mut self.no_brace, true);
        let condition = self.expression();
        self.no_brace = no_brace;
        let condition = condition?;
        self.record_in_header(&condition)?;
        let condition = Box::new(condition);
        let then = self.block()?;
        let otherwise = if self.eat_kw(Kw::Else) {
            if self.at_kw(Kw::If) {
                Some(Box::new(self.if_expression()?))
            } else {
                let block = self.block()?;
                Some(Box::new(Expr { span: block.span, kind: ExprKind::Block(block) }))
            }
        } else {
            None
        };
        let span = start.to(self.prev_span());
        Ok(Expr { kind: ExprKind::If { condition, then, otherwise }, span })
    }

    /// Precedence climbing over levels 3–13 of spec 17.11 (lowest first):
    /// the operators of `level` and above, each level's left-associative,
    /// and those of levels 2 to 4 not chained.
    fn binary(&mut self, level: usize) -> PResult<Expr> {
        let mut left = self.unary()?;
        let mut last = None;
        while let Some((op, at)) = self.binary_op().filter(|&(_, at)| at >= level) {
            if matches!(at, 2..=4) && last == Some(at) {
                let span = self.span();
                self.diags.error(
                    "E0005",
                    span,
                    format!("`{}` cannot be chained; combine comparisons with `and`", op.as_str()),
                );
                return Err(());
            }
            self.bump();
            let right = self.binary(at + 1)?;
            let span = left.span.to(right.span);
            left = Expr { kind: ExprKind::Binary(op, Box::new(left), Box::new(right)), span };
            last = Some(at);
        }
        Ok(left)
    }

    /// The binary operator at the current token, and its level.
    fn binary_op(&self) -> Option<(BinOp, usize)> {
        Some(match self.tok() {
            Tok::Kw(Kw::Or) => (BinOp::Or, 0),
            Tok::Kw(Kw::And) => (BinOp::And, 1),
            Tok::EqEq => (BinOp::Eq, 2),
            Tok::NotEq => (BinOp::Ne, 2),
            Tok::Lt => (BinOp::Lt, 3),
            Tok::Le => (BinOp::Le, 3),
            Tok::Gt => (BinOp::Gt, 3),
            Tok::Ge => (BinOp::Ge, 3),
            Tok::Kw(Kw::In) => (BinOp::In, 3),
            Tok::DotDot => (BinOp::Range, 4),
            Tok::DotDotEq => (BinOp::RangeInclusive, 4),
            Tok::Pipe => (BinOp::BitOr, 5),
            Tok::Caret => (BinOp::BitXor, 6),
            Tok::Amp => (BinOp::BitAnd, 7),
            Tok::Shl => (BinOp::Shl, 8),
            Tok::Shr => (BinOp::Shr, 8),
            Tok::Plus => (BinOp::Add, 9),
            Tok::Minus => (BinOp::Sub, 9),
            Tok::Star => (BinOp::Mul, 10),
            Tok::Slash => (BinOp::Div, 10),
            Tok::Percent => (BinOp::Rem, 10),
            _ => return None,
        })
    }

    fn unary(&mut self) -> PResult<Expr> {
        let op = match self.tok() {
            Tok::Minus => UnaryOp::Neg,
            Tok::Kw(Kw::Not) => UnaryOp::Not,
            Tok::Tilde => UnaryOp::BitNot,
            Tok::Kw(Kw::Spawn) => {
                let start = self.bump();
                // `detached` is a word of `spawn` only: `spawn detached(x)`
                // still spawns a function of that name.
                let detached = matches!(self.tok(), Tok::Ident(word) if word == "detached")
                    && !matches!(self.nth(1), Tok::LParen | Tok::Dot);
                if detached {
                    self.bump();
                }
                let call = self.postfix()?;
                if let ExprKind::Try(_) = call.kind {
                    if detached {
                        return self.error("`spawn detached` gives no result: remove the `?`");
                    }
                    return self.error("`spawn` returns a `Join`, not a result: write `?` after `wait()`, as in `(spawn fetch(url)).wait()?`");
                }
                let span = start.to(call.span);
                return Ok(Expr { kind: ExprKind::Spawn(Box::new(call), detached), span });
            }
            _ => return self.postfix(),
        };
        let start = self.bump();
        let operand = self.unary()?;
        let span = start.to(operand.span);
        Ok(Expr { kind: ExprKind::Unary(op, Box::new(operand)), span })
    }

    fn postfix(&mut self) -> PResult<Expr> {
        let expr = self.primary()?;
        self.postfix_from(expr, false)
    }

    /// The postfix operations after `expr`. A `?` followed by `.` starts a
    /// `Navigate` whose rest, from a `Hole`, runs to a `?` that is not
    /// followed by `.`, which then applies to the whole (17.2); `inside`
    /// says this is such a rest.
    fn postfix_from(&mut self, mut expr: Expr, inside: bool) -> PResult<Expr> {
        loop {
            match self.tok() {
                Tok::Question if self.nth(1) == &Tok::Dot => {
                    let at = self.bump();
                    let hole = Expr { kind: ExprKind::Hole, span: at };
                    let rest = self.postfix_from(hole, true)?;
                    let span = expr.span.to(rest.span);
                    expr = Expr { kind: ExprKind::Navigate(Box::new(expr), Box::new(rest)), span };
                }
                Tok::Question if inside => return Ok(expr),
                Tok::LParen => {
                    self.bump();
                    let args = self.call_arguments()?;
                    let span = expr.span.to(self.prev_span());
                    expr = Expr { kind: ExprKind::Call { callee: Box::new(expr), args }, span };
                }
                Tok::Dot => {
                    self.bump();
                    let field = match self.tok().clone() {
                        Tok::Ident(name) => Ident { name, span: self.bump() },
                        Tok::Kw(kw) => Ident { name: kw.as_str().into(), span: self.bump() },
                        Tok::Int { value, suffix: None } => {
                            let span = expr.span.to(self.bump());
                            expr = Expr { kind: ExprKind::TupleSlot(Box::new(expr), value as u32), span };
                            continue;
                        }
                        // `pair.0.1` lexes `0.1` as one number.
                        Tok::Float { text, suffix: None }
                            if text.split('.').all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())) =>
                        {
                            let span = expr.span.to(self.bump());
                            for slot in text.split('.') {
                                expr = Expr {
                                    kind: ExprKind::TupleSlot(Box::new(expr), slot.parse().unwrap_or(u32::MAX)),
                                    span,
                                };
                            }
                            continue;
                        }
                        _ => return self.expected("field or method name"),
                    };
                    let span = expr.span.to(field.span);
                    expr = match expr.kind {
                        ExprKind::Path(mut segments) => {
                            segments.push(field);
                            Expr { kind: ExprKind::Path(segments), span }
                        }
                        kind => Expr { kind: ExprKind::Field(Box::new(Expr { kind, span: expr.span }), field), span },
                    };
                }
                Tok::Question => {
                    self.bump();
                    let span = expr.span.to(self.prev_span());
                    expr = Expr { kind: ExprKind::Try(Box::new(expr)), span };
                }
                Tok::LBracket
                    if matches!(&expr.kind, ExprKind::Path(path)
                        if path.len() == 2 && SYNC_COLLECTIONS.contains(&path[1].name.as_str())) =>
                {
                    // `sync.Map[String, Int]()` builds an empty one.
                    if let Some(args) = self.try_generic_arguments() {
                        let span = expr.span.to(self.prev_span());
                        expr = Expr { kind: ExprKind::Generic { base: Box::new(expr), args }, span };
                        continue;
                    }
                    // `sync.Map["one": 1]`: a literal of a shared collection.
                    let ExprKind::Path(path) = expr.kind else { unreachable!() };
                    let literal = self.bracket_literal()?;
                    let span = expr.span.to(self.prev_span());
                    expr = Expr { kind: ExprKind::SyncLiteral(path, Box::new(literal)), span };
                }
                Tok::LBracket if matches!(&expr.kind, ExprKind::Path(path) if path.len() == 1 && path[0].name == "Set") =>
                {
                    // `Set[Int]()` builds an empty one.
                    if let Some(args) = self.try_generic_arguments() {
                        let span = expr.span.to(self.prev_span());
                        expr = Expr { kind: ExprKind::Generic { base: Box::new(expr), args }, span };
                        continue;
                    }
                    // `Set[...]` in expression position is a set literal (23.24).
                    let ExprKind::Array(items) = self.bracket_literal()?.kind else {
                        return self.error("a set literal lists values: `Set[a, b]`");
                    };
                    let span = expr.span.to(self.prev_span());
                    expr = Expr { kind: ExprKind::Set(items), span };
                }
                Tok::LBracket => {
                    // Type arguments follow a path, or a method of any value:
                    // `call().cast[Byte]()`, `response.json[User]()`.
                    if matches!(expr.kind, ExprKind::Path(_) | ExprKind::Field(..))
                        && let Some(args) = self.try_generic_arguments()
                    {
                        let span = expr.span.to(self.prev_span());
                        expr = Expr { kind: ExprKind::Generic { base: Box::new(expr), args }, span };
                        continue;
                    }
                    expr = self.index_or_slice(expr)?;
                }
                Tok::LBrace if !self.no_brace && matches!(expr.kind, ExprKind::Path(_)) => {
                    let ExprKind::Path(path) = expr.kind else { unreachable!() };
                    let fields = self.field_inits()?;
                    let span = expr.span.to(self.prev_span());
                    expr = Expr { kind: ExprKind::Record { path, type_args: Vec::new(), fields }, span };
                }
                Tok::LBrace
                    if !self.no_brace
                        && matches!(&expr.kind, ExprKind::Generic { base, .. } if matches!(base.kind, ExprKind::Path(_))) =>
                {
                    let ExprKind::Generic { base, args } = expr.kind else { unreachable!() };
                    let ExprKind::Path(path) = base.kind else { unreachable!() };
                    let fields = self.field_inits()?;
                    let span = expr.span.to(self.prev_span());
                    expr = Expr { kind: ExprKind::Record { path, type_args: args, fields }, span };
                }
                _ => return Ok(expr),
            }
        }
    }

    /// `(params): Result { body }` (11.8); `None`, with nothing consumed,
    /// when the parentheses are not a closure's parameter list.
    fn try_closure(&mut self) -> Option<PResult<Expr>> {
        let (pos, errors, recovering) = (self.pos, self.diags.list.len(), self.recovering);
        let start = self.span();
        let header = (|| -> PResult<(Vec<ClosureParam>, Option<TypeExpr>, bool)> {
            self.expect(Tok::LParen)?;
            let mut params = Vec::new();
            loop {
                self.skip_newlines();
                if self.at(&Tok::RParen) {
                    break;
                }
                // `(select: T)` is a closure whatever the name: say what is wrong with it.
                let name = match (self.tok().clone(), self.nth(1)) {
                    (Tok::Kw(kw), Tok::Colon) => {
                        let message =
                            format!("`{}` is a keyword and cannot name a parameter: choose another name", kw.as_str());
                        self.diags.error("E0004", self.span(), message);
                        Ident { name: kw.as_str().into(), span: self.bump() }
                    }
                    _ => self.ident()?,
                };
                let (ty, mode, variadic) = if self.eat(&Tok::Colon) {
                    let mode = self.mode();
                    let variadic = mode == Mode::Value && self.eat(&Tok::Ellipsis);
                    (Some(self.type_expr()?), mode, variadic)
                } else {
                    (None, Mode::Value, false)
                };
                params.push(ClosureParam { name, ty, mode, variadic });
                if !self.eat(&Tok::Comma) {
                    break;
                }
            }
            self.skip_newlines();
            self.expect(Tok::RParen)?;
            let result = if self.eat(&Tok::Colon) { Some(self.result_type()?) } else { None };
            // An arrow with what only the block form writes, said below.
            let written = result.is_some() || params.iter().any(|p| p.ty.is_some() || p.mode != Mode::Value);
            if self.at(&Tok::FatArrow) && written && !self.no_arrow {
                return Ok((params, result, true));
            }
            if !self.at(&Tok::LBrace) {
                return Err(());
            }
            Ok((params, result, false))
        })();
        let Ok((params, result, typed_arrow)) = header else {
            self.pos = pos;
            self.diags.list.truncate(errors);
            self.recovering = recovering;
            return None;
        };
        if typed_arrow {
            let message = "an arrow takes no types, modes or result: a closure with them has a block, as `(x: Int): Int { x * 2 }`";
            self.diags.error("E0004", self.span(), message);
            self.bump();
            return Some(self.expression().map(|body| {
                let span = start.to(body.span);
                let body = Block { stmts: Vec::new(), span: body.span, tail: Some(Box::new(body)) };
                let closure = Closure { is_unsafe: false, params, result, body, arrow: true };
                Expr { kind: ExprKind::Closure(Box::new(closure)), span }
            }));
        }
        Some(self.block().map(|body| {
            let span = start.to(body.span);
            let closure = Closure { is_unsafe: false, params, result, body, arrow: false };
            Expr { kind: ExprKind::Closure(Box::new(closure)), span }
        }))
    }

    /// `x => body`, `(a, b) => body` or `() => body` (11.8): a closure whose
    /// body is one expression, the longest that follows; `None`, with
    /// nothing consumed, when the tokens ahead are not one.
    fn try_arrow(&mut self) -> Option<PResult<Expr>> {
        if self.no_arrow {
            return None;
        }
        // `test => ...`: a keyword names no parameter, as in a block's list.
        if let Tok::Kw(kw) = self.tok()
            && self.nth(1) == &Tok::FatArrow
            && !matches!(kw, Kw::None | Kw::True | Kw::False | Kw::SelfValue)
        {
            let message = format!("`{}` is a keyword and cannot name a parameter: choose another name", kw.as_str());
            return Some(self.error(message));
        }
        if !self.arrow_ahead() {
            return None;
        }
        let start = self.span();
        let mut names = Vec::new();
        match self.tok().clone() {
            Tok::Ident(name) => names.push(Ident { name, span: self.bump() }),
            Tok::LParen => {
                self.bump();
                while !self.eat(&Tok::RParen) {
                    match self.tok().clone() {
                        Tok::Ident(name) => names.push(Ident { name, span: self.bump() }),
                        _ => {
                            self.bump();
                        }
                    }
                }
            }
            _ => return None,
        }
        self.bump();
        self.skip_newlines();
        let statement = matches!(
            self.tok(),
            Tok::Kw(Kw::Let | Kw::Var | Kw::Return | Kw::Fail | Kw::Break | Kw::Continue | Kw::Defer)
        );
        if self.at(&Tok::LBrace) || statement {
            let list: Vec<&str> = names.iter().map(|name| name.name.as_str()).collect();
            let message = format!(
                "an arrow's body is one expression: a closure with statements has a block, `({}) {{ ... }}`",
                list.join(", ")
            );
            return Some(self.error(message));
        }
        Some(self.expression().map(|body| {
            let span = start.to(body.span);
            let params = names
                .into_iter()
                .map(|name| ClosureParam { name, ty: None, mode: Mode::Value, variadic: false })
                .collect();
            let body = Block { stmts: Vec::new(), span: body.span, tail: Some(Box::new(body)) };
            let closure = Closure { is_unsafe: false, params, result: None, body, arrow: true };
            Expr { kind: ExprKind::Closure(Box::new(closure)), span }
        }))
    }

    /// Whether an arrow's head is next: `x =>`, or names between commas in
    /// parentheses and `=>`.
    fn arrow_ahead(&self) -> bool {
        match self.tok() {
            Tok::Ident(_) => self.nth(1) == &Tok::FatArrow,
            Tok::LParen => {
                let (mut at, mut name) = (1, true);
                loop {
                    match self.nth(at) {
                        Tok::Newline => {}
                        Tok::RParen => return self.nth(at + 1) == &Tok::FatArrow,
                        Tok::Ident(_) if name => name = false,
                        Tok::Comma if !name => name = true,
                        _ => return false,
                    }
                    at += 1;
                }
            }
            _ => false,
        }
    }

    /// Parses where `=>` ends an arm's head, so that an arrow there goes in
    /// parentheses.
    fn arm_head<T>(&mut self, parse: impl FnOnce(&mut Self) -> T) -> T {
        let no_arrow = std::mem::replace(&mut self.no_arrow, true);
        let result = parse(self);
        self.no_arrow = no_arrow;
        result
    }

    /// `[Type, ...]` directly followed by a call. Undone without diagnostics
    /// when the brackets are not type arguments (23.27).
    fn try_generic_arguments(&mut self) -> Option<Vec<TypeExpr>> {
        let (pos, errors, recovering) = (self.pos, self.diags.list.len(), self.recovering);
        let attempt = (|| -> PResult<Vec<TypeExpr>> {
            self.expect(Tok::LBracket)?;
            let mut args = vec![self.type_expr()?];
            while self.eat(&Tok::Comma) && !self.at(&Tok::RBracket) {
                args.push(self.type_expr()?);
            }
            self.expect(Tok::RBracket)?;
            // Type arguments precede a call or a record literal; an index
            // never has several items.
            if !self.at(&Tok::LParen) && !(self.at(&Tok::LBrace) && !self.no_brace) && args.len() < 2 {
                return Err(());
            }
            Ok(args)
        })();
        if attempt.is_err() {
            self.pos = pos;
            self.diags.list.truncate(errors);
            self.recovering = recovering;
        }
        attempt.ok()
    }

    /// `base[index]` or `base[start:end:step]` (23.22).
    fn index_or_slice(&mut self, base: Expr) -> PResult<Expr> {
        self.bump();
        self.delimited(|this| this.index_or_slice_inner(base))
    }

    fn index_or_slice_inner(&mut self, base: Expr) -> PResult<Expr> {
        let start = if self.at(&Tok::Colon) { None } else { Some(Box::new(self.expression()?)) };
        if !self.eat(&Tok::Colon) {
            let Some(index) = start else { return self.expected("index") };
            // `map[key, default: value]` (10.11).
            if self.eat(&Tok::Comma) {
                if !matches!(self.tok(), Tok::Ident(name) if name == "default") {
                    return self.expected("`default: value`, the value of a missing key");
                }
                self.bump();
                self.expect(Tok::Colon)?;
                let default = Box::new(self.expression()?);
                self.expect(Tok::RBracket)?;
                let span = base.span.to(self.prev_span());
                return Ok(Expr { kind: ExprKind::Entry { base: Box::new(base), key: index, default }, span });
            }
            self.expect(Tok::RBracket)?;
            let span = base.span.to(self.prev_span());
            return Ok(Expr { kind: ExprKind::Index { base: Box::new(base), index }, span });
        }
        let end =
            if matches!(self.tok(), Tok::Colon | Tok::RBracket) { None } else { Some(Box::new(self.expression()?)) };
        // A second `:` requires the step (23.22).
        let step = if self.eat(&Tok::Colon) { Some(Box::new(self.expression()?)) } else { None };
        self.expect(Tok::RBracket)?;
        let span = base.span.to(self.prev_span());
        Ok(Expr { kind: ExprKind::Slice { base: Box::new(base), start, end, step }, span })
    }

    /// `self`, `mut self` or `var self` first; otherwise
    /// `name: [ref|mut|var] Type` or `name: ...Type` (11.3, 11.5). A pattern
    /// in the place of the name goes in `apart`, with the name it gets.
    fn parameter(&mut self, first: bool, apart: &mut Vec<(Pattern, Ident)>) -> PResult<Param> {
        let start = self.span();
        let receiver_mode = match (self.tok(), self.nth(1)) {
            (Tok::Kw(Kw::SelfValue), _) => Some(Mode::Ref),
            (Tok::Kw(Kw::Mut), Tok::Kw(Kw::SelfValue)) => Some(Mode::Mut),
            (Tok::Kw(Kw::Var), Tok::Kw(Kw::SelfValue)) => Some(Mode::Var),
            (Tok::Kw(Kw::Ref), Tok::Kw(Kw::SelfValue)) => {
                return self.error("`ref self` is redundant: a plain `self` receiver is already a shared loan");
            }
            _ => None,
        };
        if let Some(mode) = receiver_mode {
            if mode != Mode::Ref {
                self.bump();
            }
            let span = self.bump();
            if !first {
                return self.error("the receiver `self` must be the first parameter");
            }
            return Ok(Param {
                uses: Vec::new(),
                name: Ident { name: "self".into(), span },
                ty: None,
                mode,
                variadic: false,
                default: None,
                span: start.to(span),
            });
        }
        // C's `...` ends the parameters of an `extern fn`.
        if self.at(&Tok::Ellipsis) {
            let span = self.bump();
            let name = Ident { name: "...".into(), span };
            let uses = Vec::new();
            return Ok(Param { uses, name, ty: None, mode: Mode::Value, variadic: true, default: None, span });
        }
        let (annotations, uses) = self.annotations()?;
        self.misplaced(&annotations, "a parameter");
        let name = match self.pattern_for_name() {
            Some(pattern) => {
                let name = Ident { name: self.free_name(apart), span: pattern.span };
                if !self.at(&Tok::Colon) {
                    let shown = self.file.slice(pattern.span);
                    let message = format!(
                        "a function's parameters are names, each with its type, and `{shown}` is a pattern: name the value, as `{}: Type`",
                        name.name
                    );
                    self.diags.error("E0004", pattern.span, message);
                    self.recovering = true;
                    return Err(());
                }
                apart.push((pattern, name.clone()));
                name
            }
            None => self.ident()?,
        };
        self.expect(Tok::Colon)?;
        let mode = self.mode();
        let variadic = mode == Mode::Value && self.eat(&Tok::Ellipsis);
        let ty = self.type_expr()?;
        let default = if self.eat(&Tok::Eq) { Some(self.expression()?) } else { None };
        let span = name.span.to(self.prev_span());
        Ok(Param { uses, span, name, ty: Some(ty), mode, variadic, default })
    }

    /// The pattern written where the name of a parameter goes; `None`, with
    /// nothing changed, when there is a name or anything else.
    fn pattern_for_name(&mut self) -> Option<Pattern> {
        if self.recovering || matches!(self.tok(), Tok::Ident(_)) && self.nth(1) == &Tok::Colon {
            return None;
        }
        let (pos, told) = (self.pos, self.diags.list.len());
        let pattern = self.delimited(|this| this.pattern());
        let ends = matches!(self.tok(), Tok::Colon | Tok::Comma | Tok::RParen);
        self.diags.list.truncate(told);
        self.recovering = false;
        let pattern = pattern.ok().filter(|pattern| ends && takes_apart(pattern));
        if pattern.is_none() {
            self.pos = pos;
        }
        pattern
    }

    fn mode(&mut self) -> Mode {
        let mode = match self.tok() {
            Tok::Kw(Kw::Ref) => Mode::Ref,
            Tok::Kw(Kw::Mut) => Mode::Mut,
            Tok::Kw(Kw::Var) => Mode::Var,
            _ => return Mode::Value,
        };
        self.bump();
        mode
    }

    fn call_arguments(&mut self) -> PResult<Vec<Arg>> {
        // Inside the parentheses a block or closure is unambiguous, even in a
        // header such as `match` or `for` (23.17).
        self.delimited(|this| this.call_arguments_inner())
    }

    fn call_arguments_inner(&mut self) -> PResult<Vec<Arg>> {
        let mut args = Vec::new();
        loop {
            self.skip_newlines();
            if self.at(&Tok::RParen) {
                break;
            }
            let start = self.span();
            let name = if matches!(self.tok(), Tok::Ident(_)) && self.nth(1) == &Tok::Colon {
                let name = self.ident()?;
                self.bump();
                Some(name)
            } else {
                None
            };
            let mode = self.mode();
            let spread = mode == Mode::Value && self.eat(&Tok::Ellipsis);
            let value = self.expression()?;
            args.push(Arg { span: start.to(value.span), name, value, mode, spread });
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        self.skip_newlines();
        self.expect(Tok::RParen)?;
        Ok(args)
    }

    fn primary(&mut self) -> PResult<Expr> {
        let start = self.span();
        if matches!(self.tok(), Tok::Ident(_) | Tok::LParen | Tok::Kw(_))
            && let Some(arrow) = self.try_arrow()
        {
            return arrow;
        }
        let kind = match self.tok().clone() {
            Tok::Int { value, suffix } => {
                self.bump();
                ExprKind::Int { value, suffix }
            }
            Tok::Float { text, suffix } => {
                self.bump();
                ExprKind::Float { text, suffix }
            }
            Tok::BigInt(digits) => {
                self.bump();
                ExprKind::BigInt(digits)
            }
            Tok::Char(c) => {
                self.bump();
                ExprKind::Char(c)
            }
            Tok::Kw(Kw::True) => {
                self.bump();
                ExprKind::Bool(true)
            }
            Tok::Kw(Kw::False) => {
                self.bump();
                ExprKind::Bool(false)
            }
            Tok::Str(parts) => {
                self.bump();
                ExprKind::Str(self.string_segments(parts)?)
            }
            Tok::Command(pieces) => {
                self.bump();
                ExprKind::Command(self.command_stages(pieces)?)
            }
            Tok::Ident(name) if CONTEXTUAL_CONSTRUCTORS.contains(&name.as_str()) && self.nth(1) == &Tok::LParen => {
                let constructor = CONTEXTUAL_CONSTRUCTORS.iter().find(|c| **c == name).unwrap();
                self.bump();
                self.bump();
                let value = self.delimited(|this| this.expression())?;
                self.expect(Tok::RParen)?;
                ExprKind::Construct(constructor, Box::new(value))
            }
            Tok::Kw(Kw::None) => {
                self.bump();
                ExprKind::None
            }
            // `recover` is a word of the language only before a block (15.9).
            Tok::Ident(name) if name == "try" && self.nth(1) == &Tok::LBrace => {
                return self.error(TRY_BLOCK.to_string());
            }
            Tok::Ident(name) if name == "recover" && self.nth(1) == &Tok::LBrace => {
                self.bump();
                ExprKind::Recover(self.block()?)
            }
            // `within`, only before an expression and a block (11.17).
            Tok::Ident(name) if name == "within" && keyword_at(&self.tokens, self.pos) => {
                self.bump();
                // A deadline, a limit of tasks, or both, separated by a comma.
                let no_brace = std::mem::replace(&mut self.no_brace, true);
                let mut limits = Vec::new();
                let read = loop {
                    match self.expression() {
                        Ok(limit) => limits.push(limit),
                        Err(error) => break Err(error),
                    }
                    if !self.eat(&Tok::Comma) {
                        break Ok(());
                    }
                };
                self.no_brace = no_brace;
                read?;
                ExprKind::Within(limits, self.block()?)
            }
            Tok::Ident(name) => {
                self.bump();
                ExprKind::Path(vec![Ident { name, span: start }])
            }
            Tok::LParen => {
                if !self.no_brace
                    && let Some(closure) = self.try_closure()
                {
                    return closure;
                }
                return self.paren();
            }
            Tok::LBrace if !self.no_brace => {
                let block = self.block()?;
                ExprKind::Block(block)
            }
            Tok::Kw(Kw::If) => return self.if_expression(),
            Tok::Kw(Kw::For) => {
                let (header, body) = self.for_parts()?;
                ExprKind::For(Box::new(header), body)
            }
            Tok::LBracket => return self.bracket_literal(),
            Tok::Kw(Kw::SelfValue) => {
                self.bump();
                ExprKind::Path(vec![Ident { name: "self".into(), span: start }])
            }
            Tok::Kw(Kw::Unsafe) => {
                self.bump();
                if self.at(&Tok::LParen) {
                    let Some(closure) = self.try_closure() else {
                        return self.expected("an unsafe closure: `unsafe (parameters) { ... }`");
                    };
                    let mut closure = closure?;
                    if let ExprKind::Closure(c) = &mut closure.kind {
                        c.is_unsafe = true;
                    }
                    closure.span = start.to(closure.span);
                    return Ok(closure);
                }
                ExprKind::Unsafe(self.block()?)
            }
            Tok::Bang => return self.error("`!` is not a prefix operator: write `not value`".to_string()),
            Tok::Kw(Kw::Let) => {
                let message = "`let` starts a statement, not an expression; there is no `if let`: match the value, `match value { some(x) => ..., none => ... }`";
                return self.error(message.to_string());
            }
            Tok::Kw(Kw::Else) => {
                return self.error(ELSE_WITHOUT_IF.to_string());
            }
            _ => return self.expected("expression"),
        };
        Ok(Expr { kind, span: start.to(self.prev_span()) })
    }

    /// `[]`, `[a, b]`; map literals use `:` (23.23).
    fn bracket_literal(&mut self) -> PResult<Expr> {
        let start = self.bump();
        let result = self.delimited(|this| -> PResult<ExprKind> {
            if this.at(&Tok::Colon) && this.nth(1) == &Tok::RBracket {
                this.bump();
                this.bump();
                return Ok(ExprKind::Map(Vec::new()));
            }
            if this.eat(&Tok::RBracket) {
                return Ok(ExprKind::Array(Vec::new()));
            }
            let first = this.expression()?;
            if this.eat(&Tok::Colon) {
                // A `:` after the first entry's key makes it a map (23.23).
                let mut pairs = vec![(first, this.expression()?)];
                while this.eat(&Tok::Comma) && !this.at(&Tok::RBracket) {
                    let key = this.expression()?;
                    this.expect(Tok::Colon)?;
                    pairs.push((key, this.expression()?));
                }
                this.expect(Tok::RBracket)?;
                return Ok(ExprKind::Map(pairs));
            }
            let mut items = vec![first];
            while this.eat(&Tok::Comma) && !this.at(&Tok::RBracket) {
                items.push(this.expression()?);
            }
            this.expect(Tok::RBracket)?;
            Ok(ExprKind::Array(items))
        });
        Ok(Expr { kind: result?, span: start.to(self.prev_span()) })
    }

    fn paren(&mut self) -> PResult<Expr> {
        let (open, told, recovering) = (self.pos, self.diags.list.len(), self.recovering);
        let start = self.bump();
        if self.eat(&Tok::RParen) {
            return Ok(Expr { kind: ExprKind::Unit, span: start.to(self.prev_span()) });
        }
        let read = self.delimited(|this| this.paren_inner(start));
        let closure = match self.tok() {
            Tok::LBrace => !self.no_brace,
            Tok::FatArrow => !self.no_arrow,
            // A result, where no key of a map ends.
            Tok::Colon => open > 0 && matches!(self.tokens[open - 1].tok, Tok::LParen | Tok::Eq),
            _ => false,
        };
        if !recovering
            && (read.is_err() || closure)
            && let Some(closure) = self.closure_of_patterns(open, told)
        {
            return closure;
        }
        read
    }

    /// `((a, b)) { ... }` or `((a, b)) => ...`, whose parentheses open at
    /// `open`: a closure with a pattern where a parameter's name goes (14.6).
    /// It is an error, told instead of those since `told`, and is read as the
    /// closure to write, `(each) { let (a, b) = each ... }`. `None`, with
    /// nothing changed, when it is not one.
    fn closure_of_patterns(&mut self, open: usize, told: usize) -> Option<PResult<Expr>> {
        let after = (self.pos, self.recovering);
        let others = self.diags.list.split_off(told);
        (self.pos, self.recovering) = (open, false);
        let header = self.delimited(|this| this.pattern_header()).ok().filter(|(params, _)| {
            let arrow = self.at(&Tok::FatArrow) && !self.no_arrow;
            (arrow || self.at(&Tok::LBrace) && !self.no_brace) && params.iter().any(|(p, _)| takes_apart(p))
        });
        self.diags.list.truncate(told);
        let Some((params, result)) = header else {
            (self.pos, self.recovering) = after;
            self.diags.list.extend(others);
            return None;
        };
        self.recovering = false;
        let (mut names, mut apart, mut closure) = (Vec::new(), Vec::new(), Vec::new());
        for (pattern, mut param) in params {
            if let PatternKind::Binding(name) = &pattern.kind {
                names.push(name.name.clone());
            } else if let PatternKind::Wildcard = &pattern.kind {
                names.push("_".into());
            } else {
                param.name.name = self.free_name(&apart);
                names.push(param.name.name.clone());
                apart.push((pattern, param.name.clone()));
            }
            closure.push(param);
        }
        let values = closure.iter().all(|param| param.mode == Mode::Value);
        let told = self.told_apart("closure", &names.join(", "), &apart, values);
        let start = self.tokens[open].span;
        let arrow = self.at(&Tok::FatArrow);
        let head = self.span();
        let body = match arrow {
            true => {
                self.bump();
                self.skip_newlines();
                self.expression().map(|body| Block { stmts: Vec::new(), span: body.span, tail: Some(Box::new(body)) })
            }
            false => self.block(),
        };
        let mut body = match body {
            Ok(body) => body,
            Err(()) => return Some(Err(())),
        };
        let span = start.to(body.span);
        if !self.take_apart(told, apart, &mut body, arrow.then_some(head)) {
            return Some(Ok(Expr { kind: ExprKind::Error, span }));
        }
        let closure = Closure { is_unsafe: false, params: closure, result, body, arrow: false };
        Some(Ok(Expr { kind: ExprKind::Closure(Box::new(closure)), span }))
    }

    /// `(pattern, pattern: Type): Result`, the head of a closure whose
    /// parameters may be patterns: each with the parameter that it would be.
    fn pattern_header(&mut self) -> PResult<PatternHeader> {
        self.expect(Tok::LParen)?;
        let mut params = Vec::new();
        loop {
            self.skip_newlines();
            if self.at(&Tok::RParen) {
                break;
            }
            let pattern = self.pattern()?;
            let (ty, mode) = match self.eat(&Tok::Colon) {
                true => {
                    let mode = self.mode();
                    (Some(self.type_expr()?), mode)
                }
                false => (None, Mode::Value),
            };
            let name = match &pattern.kind {
                PatternKind::Binding(name) => name.clone(),
                _ => Ident { name: "_".into(), span: pattern.span },
            };
            params.push((pattern, ClosureParam { name, ty, mode, variadic: false }));
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        self.skip_newlines();
        self.expect(Tok::RParen)?;
        let result = if self.eat(&Tok::Colon) { Some(self.result_type()?) } else { None };
        Ok((params, result))
    }

    /// A name for one pattern more than those of `apart`, which the code of the
    /// file does not have.
    fn free_name(&self, apart: &[(Pattern, Ident)]) -> String {
        let mut code = self.file.text.to_string();
        for comment in lexer::lex_with_comments(self.file, None, &mut Diagnostics::default()).1.iter().rev() {
            code.replace_range((comment.start - self.file.base) as usize..(comment.end - self.file.base) as usize, " ");
        }
        let taken = |name: &String| {
            code.split(|c: char| !c.is_alphanumeric() && c != '_').any(|word| word == name)
                || apart.iter().any(|(_, other)| other.name == *name)
        };
        let mut names = std::iter::once("each".to_string()).chain((2..).map(|n| format!("each{n}")));
        names.find(|name| !taken(name)).unwrap_or_default()
    }

    /// The error of patterns, `apart`, among the parameters of `what`, which
    /// has a block: how to write them, with `head` in the parentheses, and
    /// whether each parameter is a `value`, which a `let` can take apart.
    fn told_apart(&mut self, what: &str, head: &str, apart: &[(Pattern, Ident)], values: bool) -> Told {
        let (first, name) = &apart[0];
        let (shown, name) = (self.file.slice(first.span), &name.name);
        let instead = match apart.iter().any(|(pattern, _)| may_fail(pattern)) {
            true => format!("({head}) {{ match {name} {{ {shown} => ... }} }}"),
            false => format!("({head}) {{ let {shown} = {name} ... }}"),
        };
        let message = format!(
            "a {what}'s parameters are names, and `{shown}` is a pattern: name the value and take it apart in the block, as `{instead}`"
        );
        self.diags.error("E0004", first.span, message);
        Told { at: self.diags.list.len() - 1, instead, values }
    }

    /// Gives what `told_apart` told its repair, when it compiles whatever the
    /// types are, and takes the values apart in `body`, so that the rest is
    /// read as the program to write. False, with a body that says nothing more,
    /// for a pattern that leaves values out.
    fn take_apart(&mut self, told: Told, apart: Vec<(Pattern, Ident)>, body: &mut Block, arrow: Option<Span>) -> bool {
        if told.values
            && apart.iter().all(|(pattern, _)| never_fails(pattern))
            && let Some(edits) = self.taken_apart(&apart, arrow, body.span)
        {
            let title = format!("write `{}`", told.instead);
            self.diags.list[told.at].fixes.push(crate::diag::Fix { title, safe: false, edits });
        }
        if apart.iter().any(|(pattern, _)| may_fail(pattern)) {
            body.stmts.clear();
            body.tail = Some(Box::new(Expr { kind: ExprKind::Error, span: body.span }));
            return false;
        }
        let lets = apart.into_iter().map(|(pattern, name)| {
            let span = pattern.span;
            let value = Some(Expr { kind: ExprKind::Path(vec![name]), span });
            Stmt { kind: StmtKind::Let { mutable: false, pattern, ty: None, value }, span }
        });
        body.stmts.splice(0..0, lets);
        true
    }

    /// The edits that name the patterns of a closure or a function and take each value apart
    /// at the start of its block, `body`, or of the one that an arrow's
    /// expression goes in, whose `=>` is at `arrow`. None where no line can be
    /// added, or a comment would be lost.
    fn taken_apart(&self, apart: &[(Pattern, Ident)], arrow: Option<Span>, body: Span) -> Option<Vec<(Span, String)>> {
        let file = self.file;
        if lexer::in_literal(file, body) {
            return None;
        }
        let start = (body.start - file.base) as usize;
        let line = file.text[..start].rfind('\n').map_or(0, |at| at + 1);
        let indent: String = file.text[line..].chars().take_while(|c| *c == ' ').collect();
        let mut edits: Vec<(Span, String)> = Vec::new();
        let mut lets = String::new();
        for (pattern, name) in apart {
            edits.push((pattern.span, name.name.clone()));
            lets += &format!("\n{indent}    let {} = {}", file.slice(pattern.span), name.name);
        }
        let written = file.slice(body);
        match arrow {
            Some(arrow) => {
                let between = Span::new(arrow.start, body.start);
                if file.slice(between).contains("//") || file.slice(between).contains("/*") {
                    return None;
                }
                edits.push((between, format!("{{{lets}\n{indent}    ")));
                edits.push((Span::new(body.end, body.end), format!("\n{indent}}}")));
            }
            None => {
                let inside = &written[1..written.len() - 1];
                let (from, to) = (body.start + 1, body.end - 1);
                let blank = |text: &str| text.len() - text.trim_start_matches(' ').len();
                let before = blank(inside);
                // The block's own lines stay as they are.
                if inside[before..].starts_with(['\n', '\r']) {
                    edits.push((Span::new(from, from), lets));
                } else if inside.trim().is_empty() {
                    edits.push((Span::new(from, to), format!("{lets}\n{indent}")));
                } else {
                    let end = to - (inside.len() - inside.trim_end().len()) as u32;
                    edits.push((Span::new(from, from + before as u32), format!("{lets}\n{indent}    ")));
                    edits.push((Span::new(end, to), format!("\n{indent}")));
                }
            }
        }
        Some(edits)
    }

    fn paren_inner(&mut self, start: Span) -> PResult<Expr> {
        let first = self.expression()?;
        if self.eat(&Tok::RParen) {
            let span = start.to(self.prev_span());
            self.parens.push((span, first.span));
            return Ok(Expr { kind: first.kind, span });
        }
        let mut items = vec![first];
        while self.eat(&Tok::Comma) && !self.at(&Tok::RParen) {
            items.push(self.expression()?);
        }
        self.expect(Tok::RParen)?;
        Ok(Expr { kind: ExprKind::Tuple(items), span: start.to(self.prev_span()) })
    }

    /// The stages of a command literal from its pieces (20.5): split at
    /// each `|`, with the `NAME=value` words before a stage's program, and
    /// each redirection with the word after it.
    fn command_stages(&mut self, pieces: Vec<crate::lexer::CommandPiece>) -> PResult<Vec<CommandStage>> {
        use crate::lexer::{CommandPiece, Redirect};
        let mut stages: Vec<CommandStage> = Vec::new();
        let mut stage: Option<CommandStage> = None;
        let mut pieces = pieces.into_iter().peekable();
        let mut last_span = Span::default();
        let mut bad = false;
        while let Some(piece) = pieces.next() {
            match piece {
                CommandPiece::Pipe(span) => {
                    match stage.take() {
                        Some(done) => stages.push(done),
                        None => {
                            self.diags.error(
                                "E0008",
                                span,
                                "a `|` with no command before it: write the stage it reads from",
                            );
                            bad = true;
                        }
                    }
                    last_span = span;
                }
                CommandPiece::Redirect(redirect, span) => {
                    let current = stage.get_or_insert_with(|| CommandStage {
                        env: Vec::new(),
                        words: Vec::new(),
                        redirects: Vec::new(),
                        span,
                    });
                    current.span = current.span.to(span);
                    if redirect == Redirect::ErrorsToOutput {
                        current.redirects.push((redirect, None, span));
                        continue;
                    }
                    match pieces.next_if(|p| matches!(p, CommandPiece::Word(..))) {
                        Some(CommandPiece::Word(parts, None, word_span)) => {
                            let target = Expr { kind: ExprKind::Str(self.string_segments(parts)?), span: word_span };
                            current.span = current.span.to(word_span);
                            current.redirects.push((redirect, Some(target), span));
                        }
                        _ => {
                            self.diags.error("E0008", span, "a redirection names the file after it, as `> {path}`");
                            bad = true;
                        }
                    }
                    last_span = span;
                }
                CommandPiece::Word(parts, spread, span) => {
                    let current = stage.get_or_insert_with(|| CommandStage {
                        env: Vec::new(),
                        words: Vec::new(),
                        redirects: Vec::new(),
                        span,
                    });
                    current.span = current.span.to(span);
                    last_span = span;
                    if let Some(values) = spread {
                        let tokens = lexer::lex(self.file, Some(values), self.diags);
                        let mut inner = Parser {
                            file: self.file,
                            tokens,
                            pos: 0,
                            diags: &mut *self.diags,
                            recovering: false,
                            no_brace: false,
                            no_arrow: false,
                            parens: Vec::new(),
                        };
                        inner.skip_newlines();
                        let value = inner.expression()?;
                        current.words.push(CommandWord::Each(value));
                        continue;
                    }
                    // `NAME=value` before the program sets its environment.
                    let assigned = match parts.first() {
                        Some(StrPart::Text(first)) if current.words.is_empty() => {
                            first.split_once('=').map(|(name, _)| name.to_string()).filter(|name| {
                                !name.is_empty()
                                    && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                                    && !name.starts_with(|c: char| c.is_ascii_digit())
                            })
                        }
                        _ => None,
                    };
                    if let Some(name) = assigned {
                        let name_span = Span::new(span.start, span.start + name.len() as u32);
                        let mut parts = parts;
                        if let StrPart::Text(first) = &mut parts[0] {
                            *first = first[name.len() + 1..].to_string();
                        }
                        let ident = Ident { name, span: name_span };
                        let value = Expr { kind: ExprKind::Str(self.string_segments(parts)?), span };
                        current.env.push((ident, value));
                        continue;
                    }
                    let word = Expr { kind: ExprKind::Str(self.string_segments(parts)?), span };
                    current.words.push(CommandWord::One(word));
                }
            }
        }
        match stage {
            Some(done) => stages.push(done),
            None if !stages.is_empty() => {
                self.diags.error("E0008", last_span, "a `|` with no command after it: write the stage that reads");
                bad = true;
            }
            None => {}
        }
        let count = stages.len();
        for (index, stage) in stages.iter().enumerate() {
            if stage.words.is_empty() {
                let message = if stage.env.is_empty() {
                    "a stage with no program: write the program first"
                } else {
                    "a stage of only `NAME=value` sets the environment of no program: write the program after them"
                };
                self.diags.error("E0008", stage.span, message);
                bad = true;
            }
            if let Some(CommandWord::Each(value)) = stage.words.first() {
                self.diags.error(
                    "E0008",
                    value.span,
                    "a stage's first word is its program, one word: write `{program}`",
                );
                bad = true;
            }
            for (redirect, _, span) in &stage.redirects {
                let wrong = match redirect {
                    Redirect::In => index != 0,
                    Redirect::Out | Redirect::Append => index + 1 != count,
                    _ => false,
                };
                if wrong {
                    let message = match redirect {
                        Redirect::In => "`<` gives the first stage its input; the others read the stage before",
                        _ => "`>` and `>>` take the last stage's output; the others' goes to the stage after",
                    };
                    self.diags.error("E0008", *span, message);
                    bad = true;
                }
            }
        }
        if bad {
            return Err(());
        }
        Ok(stages)
    }

    fn string_segments(&mut self, parts: Vec<StrPart>) -> PResult<Vec<StrSegment>> {
        let mut segments = Vec::new();
        for part in parts {
            match part {
                StrPart::Text(text) => segments.push(StrSegment::Text(text)),
                StrPart::Expr(span, format) => {
                    let tokens = lexer::lex(self.file, Some(span), self.diags);
                    let mut inner = Parser {
                        file: self.file,
                        tokens,
                        pos: 0,
                        diags: &mut *self.diags,
                        recovering: false,
                        no_brace: false,
                        no_arrow: false,
                        parens: Vec::new(),
                    };
                    inner.skip_newlines();
                    let expr = inner.expression()?;
                    inner.skip_newlines();
                    if !inner.at(&Tok::Eof) {
                        return inner.expected("end of interpolation");
                    }
                    let format = format.and_then(|span| {
                        let text = self.file.slice(span);
                        crate::ast::parse_format(text, span)
                            .map_err(|message| self.diags.error("E1118", span, message))
                            .ok()
                    });
                    segments.push(StrSegment::Expr(expr, format));
                }
            }
        }
        Ok(segments)
    }
}

/// What Tondo writes for a word another language begins a statement or
/// declaration with, when the token after it does not fit.
fn foreign_word(word: &str, next: &Tok) -> Option<String> {
    let name = match next {
        Tok::Ident(name) => name.as_str(),
        _ => "Name",
    };
    let hint = match (word, next) {
        ("struct" | "class" | "record" | "data" | "object", Tok::Ident(_)) => format!(
            "a record is `type {name} = {{ field: Type }}`, and its methods are declared apart, as `fn {name}.method(self): Type {{ ... }}`"
        ),
        ("interface" | "protocol", Tok::Ident(_)) => {
            format!("an interface is a trait: `trait {name} {{ fn method(self): Type }}`")
        }
        ("use" | "using" | "require" | "include" | "from", _) => {
            "a module is imported at the top of the file, as `import std.console`".into()
        }
        ("async", Tok::Kw(Kw::Fn)) => {
            "there is no `async`: any function can wait, and `spawn f()` runs one as a task".into()
        }
        ("await", _) => {
            "there is no `await`: call the function, which waits, or `spawn f()` and later `wait()` its `Join`".into()
        }
        ("while", _) => "a loop while a condition holds is `for condition { ... }`".into(),
        ("switch" | "when", _) => "use `match value { pattern => result }`, one arm per line".into(),
        ("throw" | "raise", _) => "a function that returns `T ! E` fails with `fail error`".into(),
        ("def" | "func" | "function" | "fun" | "proc", Tok::Ident(_)) => {
            format!("a function is `fn {name}(value: Type): Result {{ ... }}`")
        }
        ("elif" | "elsif", _) => "write `} else if condition {`".into(),
        ("assert", Tok::Ident(_) | Tok::Int { .. } | Tok::Bang | Tok::Minus) => {
            "`assert` is called as a function: `assert(condition)`, or `assert(condition, \"message\")`".into()
        }
        ("go", Tok::Ident(_)) => {
            format!("a task is `spawn {name}()`; `spawn detached {name}()` for one nothing waits for")
        }
        ("chan", _) => {
            "a channel is `channel[Int](3)`, which gives its two ends: `let (send, receive) = channel[Int](3)`".into()
        }
        ("package", Tok::Ident(_)) => "a file needs no `package`: its directory is its module".into(),
        ("mod" | "namespace" | "module", Tok::Ident(_)) => {
            format!("a module is a file, or a directory of files: there is no `{word}` block")
        }
        ("public" | "export", _) => "`pub` makes a declaration public; without it, its module alone sees it".into(),
        ("private" | "protected" | "internal" | "fileprivate", _) => {
            "a declaration without `pub` is its module's alone".into()
        }
        ("static", _) => "a type's own function is `fn Type.name()`, and a method `fn Type.name(self)`".into(),
        ("final" | "readonly", _) => "a `let` binding does not change, and a `var` one does".into(),
        ("new", Tok::Ident(_)) => match name {
            "List" | "ArrayList" | "LinkedList" | "Vec" | "Array" => "an array is `[]`, of type `Array[T]`".into(),
            "Dictionary" | "HashMap" | "Map" | "TreeMap" | "SortedDictionary" => {
                "a map is `[:]`, of type `Map[K, V]`".into()
            }
            "HashSet" | "Set" | "TreeSet" => "a set is `Set[T]()`, or `Set[1, 2]` with elements".into(),
            _ => format!(
                "a value is made by calling its type, `{name}(...)`, or by a literal: `{name} {{ field: value }}`"
            ),
        },
        ("void", Tok::Ident(_)) => format!("a function is `fn {name}(value: Type) {{ ... }}`, with no result for none"),
        ("lambda", _) => "a closure is `x => x * 2`".into(),
        ("val" | "auto", Tok::Ident(_)) => {
            format!("a binding is `let {name} = value`, or `var {name} = value` for one that changes")
        }
        ("guard", Tok::Kw(Kw::Let)) => "`let v = x ?? return` gives up where `x` has no value, with no `guard`".into(),
        ("extension", Tok::Ident(_)) => {
            format!(
                "a type's methods are declared apart, anywhere in its module: `fn {name}.method(self): Type {{ ... }}`"
            )
        }
        ("template", Tok::Lt) => {
            "a function's type parameters follow its name in brackets: `fn first[T](values: Array[T]): T`".into()
        }
        ("delete", Tok::Ident(_)) => "a value is freed when nothing uses it: there is no `delete`".into(),
        ("suspend", _) => "there is no `suspend`: any function can wait, and `spawn f()` runs one as a task".into(),
        ("case", Tok::Ident(_)) => {
            format!("a variant is written without `case`, capitalized: `{}`", capitalized_word(name))
        }
        ("f" | "F", Tok::Str(_)) => "a string interpolates as it is: `\"total {x}\"`".into(),
        _ => return None,
    };
    Some(hint)
}

/// A word with its first letter capitalized.
pub(crate) fn capitalized_word(word: &str) -> String {
    let mut chars = word.chars();
    chars.next().map_or(String::new(), |first| first.to_uppercase().chain(chars).collect())
}

/// The Tondo type for a type named as another language does.
fn type_named(word: &str) -> String {
    match word {
        "int" | "long" | "int64" | "int32" | "i64" | "i32" | "usize" | "short" => "Int".into(),
        "string" | "str" => "String".into(),
        "bool" | "boolean" => "Bool".into(),
        "float" | "double" | "float64" | "f64" | "float32" | "f32" | "number" => "Float".into(),
        "char" | "rune" => "Char".into(),
        "byte" | "u8" => "Byte".into(),
        _ => capitalized_word(word),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each hint that writes a word of the program again, with one whose
    /// first letter takes two bytes and one whose takes four: `NAME` is the
    /// word, and `TYPE` the word capitalized.
    #[test]
    fn a_hint_writes_a_word_that_begins_outside_ascii() {
        let hints = [
            ("struct NAME {\n}", "a record is `type NAME = { field: Type }`"),
            ("interface NAME {\n}", "`trait NAME { fn method(self): Type }`"),
            ("def NAME() {\n}", "`fn NAME(value: Type): Result { ... }`"),
            ("void NAME() {\n}", "`fn NAME(value: Type) { ... }`"),
            ("extension NAME {\n}", "`fn NAME.method(self): Type { ... }`"),
            ("type NAME struct {\n}", "a record is `type NAME = { field: Type }`"),
            ("type NAME interface {\n}", "`trait NAME { fn method(self): Type }`"),
            ("enum class NAME { Food, Drink }", "an enum is `enum NAME { ... }`"),
            ("data class NAME(val a: String)", "a record is `type NAME = { field: Type }`"),
            ("func (a NAME) total() {\n}", "`fn NAME.total(self): Result`"),
            ("func (a Account) NAME() {\n}", "`fn Account.NAME(self): Result`"),
            ("NAME total() {\n}", "`fn total(value: Type): TYPE { ... }`"),
            ("int NAME() {\n}", "`fn NAME(value: Type): Int { ... }`"),
            ("enum Kind {\n    case NAME\n}", "capitalized: `TYPE`"),
            ("fn main() {\n    go NAME()\n}", "a task is `spawn NAME()`"),
            ("fn main() {\n    new NAME()\n}", "`NAME(...)`, or by a literal: `NAME { field: value }`"),
            ("fn main() {\n    val NAME = 1\n}", "a binding is `let NAME = value`"),
            ("fn main() {\n    NAME := 5\n}", "a new binding is `let NAME = value`"),
            ("fn main() {\n    var y NAME = 3\n}", "as `var y: TYPE = value`"),
            ("fn main() {\n    var NAME int = 3\n}", "as `var NAME: Int = value`"),
            ("fn main() {\n    NAME s = \"a\"\n}", "a binding is `let s: TYPE = value`"),
            ("fn main() {\n    let f = func(x NAME) NAME { x }\n}", "`(x: TYPE): TYPE { ... }`"),
            (
                "fn main() {\n    match 1 {\n        NAME some(part) => part\n    }\n}",
                "`fn some(value: Type): TYPE { ... }`",
            ),
        ];
        for (name, capitalized) in [("ñandú", "Ñandú"), ("𐐨x", "𐐀x")] {
            for (written, hint) in hints {
                let written = written.replace("NAME", name);
                let hint = hint.replace("NAME", name).replace("TYPE", capitalized);
                let mut sources = crate::source::SourceMap::default();
                let index = sources.add(std::path::Path::new("hint.to"), written.clone());
                let mut diags = Diagnostics::default();
                parse_file(sources.file(index), &mut diags);
                let said = diags.render(&sources);
                assert!(said.contains(&hint), "{written}\nlacks {hint}\n{said}");
            }
        }
    }
}
