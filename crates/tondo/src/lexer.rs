//! Lexer (spec 5 and 23.2–23.3).
//!
//! Lexing runs in two passes: the first produces raw tokens with one marker
//! per run of physical newlines, the second applies the closed algorithm of
//! 5.2 to decide which markers become significant `Newline` tokens.

use crate::diag::Diagnostics;
use crate::source::{SourceFile, Span};
use unicode_normalization::UnicodeNormalization;

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Ident(String),
    Kw(Kw),
    Int {
        value: u128,
        suffix: Option<&'static str>,
    },
    Float {
        text: String,
        suffix: Option<&'static str>,
    },
    /// A decimal integer wider than `u128`, which only a `math.BigInt` or a
    /// `math.Decimal` holds.
    BigInt(String),
    Char(char),
    Str(Vec<StrPart>),
    /// `$(git log -n {count} | head -5)` (20.5): its words, `|` and
    /// redirections, as the compiler splits them.
    Command(Vec<CommandPiece>),
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Comma,
    Dot,
    DotDot,
    DotDotEq,
    Ellipsis,
    Colon,
    FatArrow,
    Eq,
    EqEq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Amp,
    Pipe,
    Caret,
    Tilde,
    Shl,
    Shr,
    Bang,
    Question,
    /// `??`, the value of an option or a result, or else what follows.
    Coalesce,
    /// `@`, which starts an annotation of a record field.
    At,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    PercentEq,
    AmpEq,
    PipeEq,
    CaretEq,
    ShlEq,
    ShrEq,
    Newline,
    Eof,
}

/// Whether the text after the `:` of braces in a string is a format
/// (language 19.6), or one that means to be and does not read, as `.2f`,
/// rather than text, as `{color: red}`: it starts as a format does, or is
/// one letter.
fn format_like(text: &str) -> bool {
    let mut chars = text.chars();
    let (first, second) = (chars.next(), chars.next());
    crate::template_syntax::spec(text).is_ok()
        || !text.contains(char::is_whitespace)
            && (first.is_some_and(|c| c.is_ascii_digit() || "<>^+-#.,_".contains(c))
                || matches!(second, Some('<' | '>' | '^'))
                || first.is_some_and(|c| c.is_ascii_alphabetic()) && second.is_none())
}

/// A piece of a string literal: decoded text or the source span of an
/// interpolated expression, which the parser lexes and parses on its own,
/// and that of its format after `:`, if it has one.
#[derive(Clone, Debug, PartialEq)]
pub enum StrPart {
    Text(String),
    Expr(Span, Option<Span>),
}

/// A string literal that reads as `text`, for the code the toolchain
/// writes: its braces twice, as one alone interpolates.
pub fn literal(text: &str) -> String {
    // Before the escapes, whose braces, as in `\u{200b}`, are their own.
    format!("{:?}", text.replace('{', "{{").replace('}', "}}"))
}

/// A piece of a command literal (20.5).
#[derive(Clone, Debug, PartialEq)]
pub enum CommandPiece {
    /// What lies between spaces: its parts, joined into one argument, and
    /// the span of `{...values}` when it is one, an argument for each.
    Word(Vec<StrPart>, Option<Span>, Span),
    /// `|`: what a stage writes is what the next reads.
    Pipe(Span),
    Redirect(Redirect, Span),
}

/// Where a redirection of a command literal sends a stream (20.5).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Redirect {
    /// `<`: the first stage reads a file.
    In,
    /// `>`: the last stage writes one.
    Out,
    /// `>>`: the last stage adds to one.
    Append,
    /// `2>`: a stage's errors to a file.
    Errors,
    /// `2>>`: a stage's errors added to a file.
    ErrorsAppend,
    /// `2>&1`: a stage's errors where its output goes.
    ErrorsToOutput,
}

macro_rules! keywords {
    ($($name:ident = $text:literal,)*) => {
        #[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
        pub enum Kw { $($name,)* }

        impl Kw {
            pub fn lookup(text: &str) -> Option<Kw> {
                match text { $($text => Some(Kw::$name),)* _ => None }
            }

            pub fn as_str(self) -> &'static str {
                match self { $(Kw::$name => $text,)* }
            }
        }
    };
}

keywords! {
    Alias = "alias", And = "and", As = "as", Break = "break",
    Const = "const", Continue = "continue", Defer = "defer", Derive = "derive",
    Else = "else", Enum = "enum", Extern = "extern", Fail = "fail", False = "false",
    Fn = "fn", For = "for", If = "if", Impl = "impl", Import = "import", In = "in",
    Let = "let", Match = "match", Mut = "mut", None = "none", Not = "not",
    Or = "or", Priv = "priv", Pub = "pub", Ref = "ref", Return = "return",
    Select = "select", SelfValue = "self", Spawn = "spawn", Suite = "suite",
    Test = "test", Trait = "trait", True = "true", Type = "type",
    Unsafe = "unsafe", Var = "var", With = "with",
}

impl Tok {
    pub fn describe(&self) -> String {
        match self {
            Tok::Ident(name) => format!("identifier `{name}`"),
            Tok::Kw(kw) => format!("`{}`", kw.as_str()),
            Tok::Int { .. } | Tok::Float { .. } | Tok::BigInt(_) => "number".into(),
            Tok::Char(_) => "character literal".into(),
            Tok::Str(_) => "string literal".into(),
            Tok::Newline => "end of line".into(),
            Tok::Eof => "end of file".into(),
            other => format!("`{}`", punct_text(other)),
        }
    }
}

fn punct_text(tok: &Tok) -> &'static str {
    PUNCTUATION.iter().find(|(_, t)| t == tok).map_or("?", |(text, _)| text)
}

/// The entries of `PUNCTUATION` by the byte they start with, in its order.
fn by_first_byte() -> &'static [Vec<usize>; 128] {
    static TABLE: std::sync::OnceLock<[Vec<usize>; 128]> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table: [Vec<usize>; 128] = std::array::from_fn(|_| Vec::new());
        for (index, (text, _)) in PUNCTUATION.iter().enumerate() {
            table[text.as_bytes()[0] as usize].push(index);
        }
        table
    })
}

/// Longest spellings first, so a linear scan implements maximal munch.
static PUNCTUATION: &[(&str, Tok)] = &[
    ("...", Tok::Ellipsis),
    ("..=", Tok::DotDotEq),
    ("<<=", Tok::ShlEq),
    (">>=", Tok::ShrEq),
    ("??", Tok::Coalesce),
    ("..", Tok::DotDot),
    ("=>", Tok::FatArrow),
    ("==", Tok::EqEq),
    ("!=", Tok::NotEq),
    ("<=", Tok::Le),
    (">=", Tok::Ge),
    ("<<", Tok::Shl),
    (">>", Tok::Shr),
    ("+=", Tok::PlusEq),
    ("-=", Tok::MinusEq),
    ("*=", Tok::StarEq),
    ("/=", Tok::SlashEq),
    ("%=", Tok::PercentEq),
    ("&=", Tok::AmpEq),
    ("|=", Tok::PipeEq),
    ("^=", Tok::CaretEq),
    ("(", Tok::LParen),
    (")", Tok::RParen),
    ("[", Tok::LBracket),
    ("]", Tok::RBracket),
    ("{", Tok::LBrace),
    ("}", Tok::RBrace),
    (",", Tok::Comma),
    (".", Tok::Dot),
    (":", Tok::Colon),
    ("=", Tok::Eq),
    ("<", Tok::Lt),
    (">", Tok::Gt),
    ("+", Tok::Plus),
    ("-", Tok::Minus),
    ("*", Tok::Star),
    ("/", Tok::Slash),
    ("%", Tok::Percent),
    ("&", Tok::Amp),
    ("|", Tok::Pipe),
    ("^", Tok::Caret),
    ("~", Tok::Tilde),
    ("!", Tok::Bang),
    ("@", Tok::At),
    ("?", Tok::Question),
];

#[derive(Clone, Debug)]
pub struct Token {
    pub tok: Tok,
    pub span: Span,
}

/// Binary operators that continue an expression across a newline (5.2).
fn is_binary_continuation(tok: &Tok) -> bool {
    matches!(
        tok,
        Tok::Plus
            | Tok::Minus
            | Tok::Star
            | Tok::Slash
            | Tok::Percent
            | Tok::Shl
            | Tok::Shr
            | Tok::Amp
            | Tok::Caret
            | Tok::Pipe
            | Tok::DotDot
            | Tok::DotDotEq
            | Tok::Lt
            | Tok::Le
            | Tok::Gt
            | Tok::Ge
            | Tok::EqEq
            | Tok::NotEq
            | Tok::Coalesce
            | Tok::Kw(Kw::In | Kw::And | Kw::Or | Kw::With)
    )
}

/// Tokens after which a newline never ends a line (5.2).
fn suppresses_following_newline(tok: &Tok) -> bool {
    is_binary_continuation(tok)
        || matches!(
            tok,
            Tok::Comma
                | Tok::Dot
                | Tok::Colon
                | Tok::FatArrow
                | Tok::Bang
                | Tok::Eq
                | Tok::PlusEq
                | Tok::MinusEq
                | Tok::StarEq
                | Tok::SlashEq
                | Tok::PercentEq
                | Tok::AmpEq
                | Tok::PipeEq
                | Tok::CaretEq
                | Tok::ShlEq
                | Tok::ShrEq
                | Tok::Tilde
                | Tok::Kw(Kw::Not | Kw::Spawn | Kw::Fail | Kw::Defer)
        )
}

const INT_SUFFIXES: [&str; 10] = ["i8", "i16", "i32", "i64", "i128", "u8", "u16", "u32", "u64", "u128"];
const FLOAT_SUFFIXES: [&str; 2] = ["f32", "f64"];

/// Lexes a whole file, or the source range of an interpolated expression.
pub fn lex(file: &SourceFile, range: Option<Span>, diags: &mut Diagnostics) -> Vec<Token> {
    lex_with_comments(file, range, diags).0
}

/// The tokens of a file, and those of each expression that its texts and its
/// commands have in braces, apart.
pub fn lex_within(file: &SourceFile) -> Vec<Vec<Token>> {
    fn codes(parts: &[StrPart]) -> impl Iterator<Item = Span> {
        parts.iter().filter_map(|part| match part {
            StrPart::Expr(code, _) => Some(*code),
            StrPart::Text(_) => None,
        })
    }
    let mut all = vec![lex(file, None, &mut Diagnostics::default())];
    let mut read = 0;
    while let Some(tokens) = all.get(read) {
        let mut inside = Vec::new();
        for token in tokens {
            match &token.tok {
                Tok::Str(parts) => inside.extend(codes(parts)),
                Tok::Command(pieces) => {
                    for piece in pieces {
                        if let CommandPiece::Word(parts, spread, _) = piece {
                            inside.extend(codes(parts).chain(*spread));
                        }
                    }
                }
                _ => {}
            }
        }
        all.extend(inside.into_iter().map(|code| lex(file, Some(code), &mut Diagnostics::default())));
        read += 1;
    }
    all
}

/// Where the value of a call's first argument starts, whose parenthesis opens
/// before `at`: past its name, if it is written with one.
pub fn past_name(tokens: &[Token], at: usize) -> usize {
    let named = matches!(tokens.get(at..at + 2), Some([name, colon])
        if matches!(name.tok, Tok::Ident(_)) && colon.tok == Tok::Colon);
    if named { at + 2 } else { at }
}

/// The text of a literal, if it interpolates nothing.
pub fn whole_text(parts: &[StrPart]) -> Option<String> {
    parts
        .iter()
        .map(|part| match part {
            StrPart::Text(text) => Some(text.as_str()),
            StrPart::Expr(..) => None,
        })
        .collect()
}

/// Whether `span` is inside a literal, as code that a text interpolates.
pub fn in_literal(file: &SourceFile, span: Span) -> bool {
    let tokens = lex(file, None, &mut Diagnostics::default());
    tokens.iter().any(|token| token.span.start < span.start && span.end < token.span.end)
}

/// The tokens and the spans of the comments, which the formatter keeps.
pub fn lex_with_comments(file: &SourceFile, range: Option<Span>, diags: &mut Diagnostics) -> (Vec<Token>, Vec<Span>) {
    let (start, end) = match range {
        Some(span) => ((span.start - file.base) as usize, (span.end - file.base) as usize),
        None => (0, file.text.len()),
    };
    let mut lexer = Lexer {
        text: &file.text,
        base: file.base,
        pos: start,
        end,
        diags,
        raw: Vec::new(),
        bracketed: Vec::new(),
        delims: Vec::new(),
        comments: Vec::new(),
    };
    if range.is_none() && file.text.starts_with("#!") {
        lexer.pos = file.text.find('\n').unwrap_or(file.text.len());
    }
    lexer.run();
    let comments = lexer.comments;
    (significant_newlines(lexer.raw, lexer.bracketed, file.base + end as u32), comments)
}

/// Keeps, of the runs of physical newlines the tokens hold as `Newline`,
/// those that end a statement: not inside `(` or `[` (the runs at the
/// indices of `bracketed`), not after a token that continues the line, and
/// not before one that does. In place, as the tokens can be many.
fn significant_newlines(mut raw: Vec<Token>, bracketed: Vec<usize>, end: u32) -> Vec<Token> {
    let mut bracketed = bracketed.into_iter().peekable();
    let mut kept: usize = 0;
    for i in 0..raw.len() {
        if raw[i].tok == Tok::Newline {
            if bracketed.next_if_eq(&i).is_some() {
                continue;
            }
            let previous = kept.checked_sub(1).map(|p| &raw[p].tok);
            if previous.is_none_or(|t| *t == Tok::Newline || suppresses_following_newline(t)) {
                continue;
            }
            // A run of newlines is followed by a token, or by the end. A
            // `with` continues the line only as a record's update, before
            // `{`; before a name it changes a context (11.16). A `-` starts
            // a negative number, as a `match` arm's `-1 =>`. A keyword
            // before `:`, as `in:`, names a field (5.4), which no operator
            // is followed by.
            let next = raw.get(i + 1).map(|t| &t.tok);
            let context = next == Some(&Tok::Kw(Kw::With)) && raw.get(i + 2).is_some_and(|t| t.tok != Tok::LBrace);
            let field = matches!(next, Some(Tok::Kw(_))) && raw.get(i + 2).is_some_and(|t| t.tok == Tok::Colon);
            let continues = |t: &Tok| *t == Tok::Dot || (is_binary_continuation(t) && *t != Tok::Minus);
            // `else {` and `else if` at the start of a line go on with the
            // `if` before them; a `select`'s `else =>` is an arm of its own.
            let otherwise = next == Some(&Tok::Kw(Kw::Else))
                && raw.get(i + 2).is_some_and(|t| matches!(t.tok, Tok::LBrace | Tok::Kw(Kw::If)));
            if (next.is_some_and(continues) && !context && !field) || otherwise {
                continue;
            }
        }
        raw.swap(kept, i);
        kept += 1;
    }
    raw.truncate(kept);
    let mut out = raw;
    if out.last().is_some_and(|t| t.tok != Tok::Newline) {
        out.push(Token { tok: Tok::Newline, span: Span::new(end, end) });
    }
    out.push(Token { tok: Tok::Eof, span: Span::new(end, end) });
    out
}

struct Lexer<'a> {
    text: &'a str,
    base: u32,
    pos: usize,
    end: usize,
    diags: &'a mut Diagnostics,
    /// The tokens, with each run of physical newlines as one `Newline`, and
    /// the indices of the runs where `(` or `[` is the innermost open
    /// delimiter.
    raw: Vec<Token>,
    bracketed: Vec<usize>,
    delims: Vec<Tok>,
    comments: Vec<Span>,
}

impl Lexer<'_> {
    fn span(&self, start: usize, end: usize) -> Span {
        Span::new(self.base + start as u32, self.base + end as u32)
    }

    fn peek(&self) -> Option<char> {
        self.text[self.pos..self.end].chars().next()
    }

    fn peek_at(&self, offset: usize) -> Option<char> {
        self.text[self.pos..self.end].chars().nth(offset)
    }

    fn rest(&self) -> &str {
        &self.text[self.pos..self.end]
    }

    fn error(&mut self, code: &'static str, start: usize, end: usize, message: impl Into<String>) {
        let span = self.span(start, end);
        self.diags.error(code, span, message);
    }

    fn push(&mut self, tok: Tok, start: usize) {
        let span = self.span(start, self.pos);
        self.raw.push(Token { tok, span });
    }

    fn newline(&mut self, start: usize) {
        if let Some(Token { tok: Tok::Newline, span }) = self.raw.last_mut() {
            span.end = self.base + self.pos as u32;
            return;
        }
        let bracketed = matches!(self.delims.last(), Some(Tok::LParen | Tok::LBracket));
        let span = self.span(start, self.pos);
        if bracketed {
            self.bracketed.push(self.raw.len());
        }
        self.raw.push(Token { tok: Tok::Newline, span });
    }

    fn run(&mut self) {
        while let Some(c) = self.peek() {
            let start = self.pos;
            match c {
                ' ' | '\t' => self.pos += 1,
                '\n' => {
                    self.pos += 1;
                    self.newline(start);
                }
                '\r' => {
                    if self.peek_at(1) == Some('\n') {
                        self.pos += 2;
                        self.newline(start);
                    } else {
                        self.pos += 1;
                        self.error("E0002", start, self.pos, "carriage return outside CRLF");
                    }
                }
                '/' if self.rest().starts_with("//") => {
                    self.pos = self.rest().find('\n').map_or(self.end, |i| self.pos + i);
                    let end = if self.text[..self.pos].ends_with('\r') { self.pos - 1 } else { self.pos };
                    self.comments.push(self.span(start, end));
                }
                '/' if self.rest().starts_with("/*") => self.block_comment(),
                '"' => self.string(false),
                '$' if self.peek_at(1) == Some('(') => self.command(),
                'r' if self.rest().starts_with("r\"") => {
                    self.pos += 1;
                    self.string(true);
                }
                '\'' => self.char_literal(),
                '0'..='9' => self.number(),
                c if c == '_' || unicode_ident::is_xid_start(c) => self.identifier(),
                _ => self.punctuation(c),
            }
        }
    }

    fn block_comment(&mut self) {
        let start = self.pos;
        let mut depth = 0;
        let mut has_newline = false;
        while self.pos < self.end {
            let rest = self.rest();
            if rest.starts_with("/*") {
                depth += 1;
                self.pos += 2;
            } else if rest.starts_with("*/") {
                depth -= 1;
                self.pos += 2;
                if depth == 0 {
                    break;
                }
            } else {
                let c = self.peek().unwrap();
                has_newline |= c == '\n';
                self.pos += c.len_utf8();
            }
        }
        if depth != 0 {
            self.error("E0002", start, start + 2, "unterminated block comment");
        }
        self.comments.push(self.span(start, self.pos));
        if has_newline {
            self.newline(start);
        }
    }

    fn identifier(&mut self) {
        let start = self.pos;
        while let Some(c) = self.peek() {
            if c == '_' || unicode_ident::is_xid_continue(c) {
                self.pos += c.len_utf8();
            } else {
                break;
            }
        }
        // ASCII is already in NFC.
        let text = &self.text[start..self.pos];
        let name: String = if text.is_ascii() { text.to_string() } else { text.nfc().collect() };
        let tok = match Kw::lookup(&name) {
            Some(kw) => Tok::Kw(kw),
            None => Tok::Ident(name),
        };
        self.push(tok, start);
    }

    fn punctuation(&mut self, c: char) {
        let start = self.pos;
        let rest = self.rest();
        // Operators of other languages, with what Tondo writes instead.
        let foreign = [
            ("--", "`--` is not a Tondo operator: write `value -= 1`, or `-(-value)` for a double negation"),
            ("++", "`++` is not a Tondo operator: write `value += 1`"),
            ("&&", "`&&` is not a Tondo operator: write `and`"),
            ("||", "`||` is not a Tondo operator: write `or`"),
        ];
        if let Some((text, message)) = foreign.iter().find(|(text, _)| rest.starts_with(text)) {
            self.pos += text.len();
            self.error("E0002", start, self.pos, *message);
            let span = self.span(start, self.pos);
            match *text {
                "&&" => self.diags.fix("write `and`", true, vec![(span, "and".into())]),
                "||" => self.diags.fix("write `or`", true, vec![(span, "or".into())]),
                "++" => self.diags.fix("write `+= 1`", false, vec![(span, " += 1".into())]),
                "--" => self.diags.fix("write `-= 1`", false, vec![(span, " -= 1".into())]),
                _ => {}
            }
            // Parsing goes on with a binary operator in its place, so the
            // operands raise no further errors.
            match *text {
                "&&" => self.push(Tok::Kw(Kw::And), start),
                "||" => self.push(Tok::Kw(Kw::Or), start),
                _ => {}
            }
            return;
        }
        // A shebang below the first line, skipped as a whole.
        if rest.starts_with("#!") {
            self.pos += rest.find('\n').unwrap_or(rest.len());
            let message = "a shebang goes on the first line of the root script: move it there";
            self.error("E1805", start, self.pos, message);
            return;
        }
        // A template string of other languages, as one error.
        if c == '`' {
            let end = rest[1..]
                .find(['`', '\n'])
                .map_or(rest.len(), |at| at + 1 + usize::from(rest[at + 1..].starts_with('`')));
            self.pos += end;
            let message = "strings use double quotes, and `{name}` inside one interpolates: \"total: {total}\"";
            self.error("E0002", start, self.pos, message);
            // An empty string in its place parses on.
            self.push(Tok::Str(Vec::new()), start);
            return;
        }
        let candidates = c.is_ascii().then(|| &by_first_byte()[c as usize]).map_or(&[][..], Vec::as_slice);
        let found = candidates.iter().map(|&i| &PUNCTUATION[i]).find(|(text, _)| rest.starts_with(text));
        let Some((text, tok)) = found else {
            // After the character, which may take more than one byte.
            let next = &rest[c.len_utf8()..];
            let after = next.chars().next();
            let directive = next.starts_with("include") || next.starts_with("import");
            self.pos += c.len_utf8();
            let message = match (c, after) {
                (';', _) => "`;` is not a Tondo token: a new line ends a statement".to_string(),
                ('#', Some('[' | '!')) => "unexpected character `#`: Tondo works out what a type can do, as `==` and \
copies, and `derive Json for T` writes the rest; an annotation is `@name`"
                    .to_string(),
                ('#', _) if directive => {
                    "unexpected character `#`: a module is imported at the top, as `import std.console`, and the prelude's arrays, maps and texts need none".to_string()
                }
                ('#', _) => "unexpected character `#`: a comment is `// text`".to_string(),
                ('$', Some('"')) => {
                    "unexpected character `$`: a string interpolates as it is, `\"total {x}\"`".to_string()
                }
                ('$', Some('0'..='9')) => {
                    "unexpected character `$`: a closure names its parameters, `x => x * 2`".to_string()
                }
                _ => format!("unexpected character `{c}`"),
            };
            self.error("E0002", start, self.pos, message);
            if c == ';' {
                let span = self.span(start, self.pos);
                self.diags.fix("remove the `;`", true, vec![(span, String::new())]);
            }
            return;
        };
        self.pos += text.len();
        // `value??` written against its value with nothing after it is two
        // propagations, which are written `(value?)?`: it goes on as that. A
        // `??` with a space before it that ends a line goes on with the next.
        let spaced = self.text[..start].ends_with([' ', '\t']);
        if *tok == Tok::Coalesce
            && !spaced
            && self.rest().trim_start_matches([' ', '\t']).starts_with(['\n', '\r', ')', ']', '}', ','])
        {
            let message = "`??` needs what to give when there is no value, as `value ?? fallback`; to propagate twice, write `(value?)?`, and an option of an option is the type `(T?)?`";
            self.error("E0002", start, self.pos, message);
            self.pos = start + 1;
            self.push(Tok::Question, start);
            self.pos = start + 2;
            self.push(Tok::Question, start + 1);
            return;
        }
        match tok {
            Tok::LParen | Tok::LBracket | Tok::LBrace => self.delims.push(tok.clone()),
            Tok::RParen | Tok::RBracket | Tok::RBrace => {
                self.delims.pop();
            }
            _ => {}
        }
        self.push(tok.clone(), start);
    }

    fn digits(&mut self, valid: impl Fn(char) -> bool) -> bool {
        // `_` may only separate two digits.
        let mut ok = matches!(self.peek(), Some(c) if valid(c));
        let mut last_was_digit = false;
        while let Some(c) = self.peek() {
            if valid(c) {
                last_was_digit = true;
            } else if c == '_' {
                ok &= last_was_digit && self.peek_at(1).is_some_and(&valid);
                last_was_digit = false;
            } else {
                break;
            }
            self.pos += 1;
        }
        ok
    }

    fn suffix(&mut self, options: &[&'static str]) -> Option<&'static str> {
        let rest = self.rest();
        let found = options.iter().copied().find(|s| {
            rest.starts_with(s) && !rest[s.len()..].starts_with(|c: char| c == '_' || unicode_ident::is_xid_continue(c))
        })?;
        self.pos += found.len();
        Some(found)
    }

    fn number(&mut self) {
        let start = self.pos;
        let radix = match self.rest().get(..2) {
            Some("0b") => 2,
            Some("0o") => 8,
            Some("0x") => 16,
            _ => 10,
        };
        let mut ok;
        let mut is_float = false;
        if radix != 10 {
            self.pos += 2;
            ok = self.digits(|c| c.is_digit(radix));
        } else {
            ok = self.digits(|c| c.is_ascii_digit());
            let integer = &self.text[start..self.pos];
            ok &= !(integer.len() > 1 && integer.starts_with('0'));
            if self.peek() == Some('.') && self.peek_at(1).is_some_and(|c| c.is_ascii_digit()) {
                is_float = true;
                self.pos += 1;
                ok &= self.digits(|c| c.is_ascii_digit());
            }
            if matches!(self.peek(), Some('e' | 'E')) {
                let save = self.pos;
                self.pos += 1;
                if matches!(self.peek(), Some('+' | '-')) {
                    self.pos += 1;
                }
                if self.peek().is_some_and(|c| c.is_ascii_digit()) {
                    is_float = true;
                    ok &= self.digits(|c| c.is_ascii_digit());
                } else {
                    self.pos = save;
                }
            }
        }
        let digits_end = self.pos;
        let suffix = self.suffix(if is_float { &FLOAT_SUFFIXES } else { &INT_SUFFIXES });
        // An adjacent identifier character makes the whole run malformed.
        while let Some(c) = self.peek() {
            if c == '_' || unicode_ident::is_xid_continue(c) {
                ok = false;
                self.pos += c.len_utf8();
            } else {
                break;
            }
        }
        if !ok {
            self.error("E0003", start, self.pos, "malformed numeric literal");
            self.push(Tok::Int { value: 0, suffix: None }, start);
            return;
        }
        let digits_start = if radix == 10 { start } else { start + 2 };
        let cleaned: String = self.text[digits_start..digits_end].chars().filter(|&c| c != '_').collect();
        if is_float {
            self.push(Tok::Float { text: cleaned, suffix }, start);
            return;
        }
        match u128::from_str_radix(&cleaned, radix) {
            Ok(value) => self.push(Tok::Int { value, suffix }, start),
            Err(_) if radix == 10 && suffix.is_none() => self.push(Tok::BigInt(cleaned), start),
            Err(_) => {
                let message = "integer literal is too large: a `UInt128` (`u128` suffix), the widest integer, holds up to 340282366920938463463374607431768211455";
                self.error("E0003", start, self.pos, message);
                self.push(Tok::Int { value: 0, suffix }, start);
            }
        }
    }

    /// Decodes one escape after `\`; `quote` is the escapable delimiter.
    fn escape(&mut self, quote: char) -> Option<char> {
        let start = self.pos;
        self.pos += 1; // the backslash
        let c = self.peek();
        self.pos += c.map_or(0, char::len_utf8);
        let value = match c {
            Some('n') => Some('\n'),
            Some('r') => Some('\r'),
            Some('t') => Some('\t'),
            Some('\\') => Some('\\'),
            Some('0') => Some('\0'),
            Some(q) if q == quote => Some(q),
            Some('u') if self.peek() == Some('{') => {
                let close = self.rest().find('}').map(|i| self.pos + i);
                let value = close.and_then(|close| {
                    let hex = &self.text[self.pos + 1..close];
                    let valid = (1..=6).contains(&hex.len()) && hex.chars().all(|c| c.is_ascii_hexdigit());
                    self.pos = close + 1;
                    valid.then(|| u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)).flatten()
                });
                if value.is_none() {
                    self.error("E0003", start, self.pos, "invalid unicode escape");
                    return Some('\u{FFFD}');
                }
                value
            }
            _ => None,
        };
        if value.is_none() {
            let message = match c {
                Some('(') => "unknown escape sequence: a string interpolates with braces, `\"total {x}\"`",
                Some('{' | '}') if quote == '"' => {
                    "unknown escape sequence: a brace is written twice, `{{` or `}}`, as `\"{{\\\"a\\\": 1}}\"`"
                }
                _ => {
                    "unknown escape sequence: the escapes are `\\n`, `\\r`, `\\t`, `\\\\`, `\\0`, `\\u{...}`, and `\\\"` in a string or `\\'` in a character"
                }
            };
            self.error("E0003", start, self.pos, message);
        }
        value
    }

    fn char_literal(&mut self) {
        let start = self.pos;
        self.pos += 1;
        let mut chars = Vec::new();
        let mut ok = true;
        loop {
            match self.peek() {
                None | Some('\n' | '\r') => {
                    self.error("E0003", start, self.pos, "unterminated character literal");
                    self.push(Tok::Char('\0'), start);
                    return;
                }
                Some('\'') => {
                    self.pos += 1;
                    break;
                }
                Some('\\') => chars.extend(self.escape('\'')),
                Some(c) => {
                    ok &= !c.is_ascii_control() || c == '\t';
                    chars.push(c);
                    self.pos += c.len_utf8();
                }
            }
        }
        if !ok || chars.len() != 1 {
            self.error("E0003", start, self.pos, "a character literal contains exactly one Unicode scalar");
        }
        self.push(Tok::Char(chars.first().copied().unwrap_or('\0')), start);
    }

    /// Skips an interpolated expression starting after its `{`; returns the
    /// offset of the matching `}`. Nested braces, strings, chars and
    /// comments do not affect the balance.
    fn skip_interpolation(&mut self, multiline: bool) -> Option<usize> {
        let mut depth = 1;
        while let Some(c) = self.peek() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(self.pos);
                    }
                }
                '\n' if !multiline => return None,
                '"' => {
                    self.skip_nested_string();
                    continue;
                }
                '\'' => {
                    self.pos += 1;
                    while let Some(c) = self.peek() {
                        self.pos += c.len_utf8();
                        match c {
                            '\\' => self.pos += self.peek().map_or(0, char::len_utf8),
                            '\'' | '\n' => break,
                            _ => {}
                        }
                    }
                    continue;
                }
                '/' if self.rest().starts_with("//") => {
                    self.pos = self.rest().find('\n').map_or(self.end, |i| self.pos + i);
                    continue;
                }
                '/' if self.rest().starts_with("/*") => {
                    self.block_comment();
                    continue;
                }
                _ => {}
            }
            self.pos += c.len_utf8();
        }
        None
    }

    /// The `:` that starts the format of an interpolation from `from` to
    /// `to`: the first outside parentheses, brackets, braces, strings and
    /// characters (language 19.6).
    fn format_colon(&mut self, from: usize, to: usize) -> Option<usize> {
        let saved = self.pos;
        self.pos = from;
        let mut nest = 0usize;
        let found = loop {
            if self.pos >= to {
                break None;
            }
            let Some(c) = self.peek() else { break None };
            match c {
                '"' => {
                    self.skip_nested_string();
                    continue;
                }
                '\'' => {
                    self.pos += 1;
                    while let Some(c) = self.peek() {
                        self.pos += c.len_utf8();
                        match c {
                            '\\' => self.pos += self.peek().map_or(0, char::len_utf8),
                            '\'' | '\n' => break,
                            _ => {}
                        }
                    }
                    continue;
                }
                '(' | '[' | '{' => nest += 1,
                ')' | ']' | '}' => nest = nest.saturating_sub(1),
                ':' if nest == 0 => break Some(self.pos),
                _ => {}
            }
            self.pos += c.len_utf8();
        };
        self.pos = saved;
        found
    }

    /// At a `{` of a string: where its `}` is, when what is between reads as
    /// text rather than an expression, as JSON: it has `\"`, which no
    /// expression has, or a `:` outside brackets, braces and quotes that
    /// does not start a format, as `{price:.2}` does, and no string of its
    /// own, whose quotes would end the string it is in.
    fn braced_text(&mut self) -> Option<usize> {
        let saved = self.pos;
        self.pos += 1;
        let (mut depth, mut nest, mut text, mut strings) = (0usize, 0usize, false, false);
        let mut colon = None;
        let found = loop {
            let Some(c) = self.peek() else { break None };
            match c {
                '\n' => break None,
                '\\' if self.peek_at(1) == Some('"') => {
                    text = true;
                    self.pos += 2;
                    continue;
                }
                '"' => {
                    strings = true;
                    self.skip_nested_string();
                    continue;
                }
                '\'' => {
                    self.pos += 1;
                    while let Some(c) = self.peek() {
                        self.pos += c.len_utf8();
                        match c {
                            '\\' => self.pos += self.peek().map_or(0, char::len_utf8),
                            '\'' | '\n' => break,
                            _ => {}
                        }
                    }
                    continue;
                }
                '(' | '[' => nest += 1,
                ')' | ']' => nest = nest.saturating_sub(1),
                '{' => depth += 1,
                '}' if depth == 0 => {
                    // A value and a format after the `:` is an interpolation.
                    let formatted = colon.is_some_and(|colon: usize| {
                        let (value, format) = (&self.text[saved + 1..colon], &self.text[colon + 1..self.pos]);
                        !value.trim().is_empty() && format_like(format)
                    });
                    break ((text || colon.is_some() && !formatted) && !strings).then_some(self.pos);
                }
                '}' => depth -= 1,
                ':' if nest == 0 && depth == 0 && colon.is_none() => colon = Some(self.pos),
                _ => {}
            }
            self.pos += c.len_utf8();
        };
        self.pos = saved;
        found
    }

    fn skip_nested_string(&mut self) {
        let multiline = self.rest().starts_with("\"\"\"");
        self.pos += if multiline { 3 } else { 1 };
        while let Some(c) = self.peek() {
            if multiline && self.rest().starts_with("\"\"\"") {
                self.pos += 3;
                return;
            }
            self.pos += c.len_utf8();
            match c {
                '"' if !multiline => return,
                '\\' => self.pos += self.peek().map_or(0, char::len_utf8),
                '{' if self.peek() == Some('{') => self.pos += 1,
                '{' => {
                    if self.skip_interpolation(multiline).is_some() {
                        self.pos += 1;
                    }
                }
                '\n' if !multiline => return,
                _ => {}
            }
        }
    }

    fn string(&mut self, raw: bool) {
        let start = if raw { self.pos - 1 } else { self.pos };
        let multiline = self.rest().starts_with("\"\"\"");
        let open = if multiline { 3 } else { 1 };
        self.pos += open;
        let content_start = self.pos;

        // First pass: find the closing delimiter.
        let content_end = loop {
            let Some(c) = self.peek() else {
                self.error("E0003", start, self.pos, "unterminated string literal");
                self.push(Tok::Str(Vec::new()), start);
                return;
            };
            if multiline && self.rest().starts_with("\"\"\"") {
                break self.pos;
            }
            match c {
                '"' if !multiline => break self.pos,
                '\n' | '\r' if !multiline => {
                    self.error("E0003", start, self.pos, "unterminated string literal");
                    self.push(Tok::Str(Vec::new()), start);
                    return;
                }
                '\\' if !raw => self.pos += 1 + self.rest()[1..].chars().next().map_or(0, char::len_utf8),
                // Braces that hold text are text, which says so below.
                '{' if !raw && self.peek_at(1) != Some('{') && self.braced_text().is_some() => self.pos += 1,
                '{' if !raw && self.peek_at(1) != Some('{') => {
                    self.pos += 1;
                    if self.skip_interpolation(multiline).is_some() {
                        self.pos += 1;
                    }
                }
                '{' if !raw => self.pos += 2,
                _ => self.pos += c.len_utf8(),
            }
        };
        let after = content_end + open;

        // Multiline dedentation (5.10) is computed on the raw source.
        let (mut from, mut to, mut prefix) = (content_start, content_end, "");
        if multiline {
            let content = &self.text[content_start..content_end];
            if content.starts_with("\r\n") {
                from += 2;
            } else if content.starts_with('\n') {
                from += 1;
            }
            if let Some(last_newline) = content.rfind('\n') {
                let tail = &content[last_newline + 1..];
                if content_start + last_newline + 1 >= from && tail.chars().all(|c| c == ' ' || c == '\t') {
                    prefix = tail;
                    to = content_start + last_newline;
                    if self.text[..to].ends_with('\r') {
                        to -= 1;
                    }
                    to = to.max(from);
                }
            }
        }

        // Second pass: decode text and collect interpolations.
        self.pos = from;
        let mut parts = Vec::new();
        let mut text = String::new();
        let mut line_start = multiline;
        // Braces that hold text, as JSON: where each is, to write it twice,
        // and how many are open.
        let (mut doubled, mut open_text) = (Vec::new(), 0usize);
        while self.pos < to {
            if line_start {
                line_start = false;
                let line_end = self.rest().find('\n').map_or(to, |i| (self.pos + i).min(to));
                let line = &self.text[self.pos..line_end];
                if line.trim_end_matches('\r').chars().all(|c| c == ' ' || c == '\t') {
                    let common = line.bytes().zip(prefix.bytes()).take_while(|(a, b)| a == b).count();
                    self.pos += common;
                } else if line.starts_with(prefix) {
                    self.pos += prefix.len();
                } else {
                    self.error(
                        "E0003",
                        self.pos,
                        line_end,
                        "multiline string line does not start with the closing indentation",
                    );
                }
                continue;
            }
            let c = self.peek().unwrap();
            match c {
                '\r' if self.peek_at(1) == Some('\n') => {
                    text.push('\n');
                    self.pos += 2;
                    line_start = true;
                }
                '\r' => {
                    self.error("E0002", self.pos, self.pos + 1, "carriage return outside CRLF");
                    self.pos += 1;
                }
                '\n' => {
                    text.push('\n');
                    self.pos += 1;
                    line_start = true;
                }
                '\\' if !raw => text.extend(self.escape('"')),
                '{' if !raw && self.peek_at(1) == Some('{') => {
                    text.push('{');
                    self.pos += 2;
                }
                '{' if !raw && let Some(close) = self.braced_text() => {
                    doubled.extend([self.pos, close]);
                    open_text += 1;
                    text.push('{');
                    self.pos += 1;
                }
                '}' if !raw && open_text > 0 => {
                    open_text -= 1;
                    text.push('}');
                    self.pos += 1;
                }
                '{' if !raw => {
                    let open_at = self.pos;
                    self.pos += 1;
                    match self.skip_interpolation(multiline) {
                        Some(close) if self.text[open_at + 1..close].trim().is_empty() => {
                            self.error(
                                "E0003",
                                open_at,
                                close + 1,
                                "empty interpolation; braces of the text are written twice: `{{}}`",
                            );
                            self.pos = close + 1;
                        }
                        Some(close) => {
                            if !text.is_empty() {
                                parts.push(StrPart::Text(std::mem::take(&mut text)));
                            }
                            let part = match self.format_colon(open_at + 1, close) {
                                Some(colon) => {
                                    StrPart::Expr(self.span(open_at + 1, colon), Some(self.span(colon + 1, close)))
                                }
                                None => StrPart::Expr(self.span(open_at + 1, close), None),
                            };
                            parts.push(part);
                            self.pos = close + 1;
                        }
                        None => {
                            self.error("E0003", open_at, open_at + 1, "unterminated interpolation");
                            self.pos = to;
                        }
                    }
                }
                '}' if !raw && self.peek_at(1) == Some('}') => {
                    text.push('}');
                    self.pos += 2;
                }
                '}' if !raw => {
                    self.error("E0003", self.pos, self.pos + 1, "unmatched `}` in string literal; write `}}`");
                    self.pos += 1;
                }
                c if c.is_ascii_control() && c != '\t' && !multiline => {
                    self.error("E0003", self.pos, self.pos + 1, "control character in string literal");
                    self.pos += 1;
                }
                c => {
                    text.push(c);
                    self.pos += c.len_utf8();
                }
            }
        }
        if !text.is_empty() || parts.is_empty() {
            parts.push(StrPart::Text(text));
        }
        // The literal with each brace of its text written twice.
        if let (Some(&first), Some(&close)) = (doubled.first(), doubled.get(1)) {
            let mut fixed = String::new();
            for (at, c) in self.text[start..after].char_indices() {
                fixed.push(c);
                if doubled.contains(&(start + at)) {
                    fixed.push(c);
                }
            }
            let message = format!(
                "`{{` in a string starts an interpolation, as in `\"Hello, {{name}}\"`, and these braces hold text: \
                 write each brace of the text twice, `{{{{` and `}}}}`: {fixed}"
            );
            self.error("E0003", first, close + 1, message);
            let edits = doubled.iter().map(|&at| (self.span(at, at), self.text[at..at + 1].to_string())).collect();
            self.diags.fix("write the braces of the text twice", true, edits);
        }
        self.pos = after;
        self.push(Tok::Str(parts), start);
    }
}

impl Lexer<'_> {
    /// `$( ... )` (language 20.5): the words of a command and its stages,
    /// split when the program compiles, as no shell runs. The first `)`
    /// outside quotes and `{ }` ends it.
    fn command(&mut self) {
        let start = self.pos;
        self.pos += 2;
        let mut pieces = Vec::new();
        // The word being read: its parts, its text so far, where it started,
        // and whether a quote made it a word although it is empty.
        let mut parts: Vec<StrPart> = Vec::new();
        let mut text = String::new();
        let mut word_start: Option<usize> = None;
        let mut spread: Option<Span> = None;
        let end_word = |this: &mut Self,
                        parts: &mut Vec<StrPart>,
                        text: &mut String,
                        word_start: &mut Option<usize>,
                        spread: &mut Option<Span>,
                        pieces: &mut Vec<CommandPiece>| {
            let Some(from) = word_start.take() else { return };
            if !text.is_empty() || parts.is_empty() {
                parts.push(StrPart::Text(std::mem::take(text)));
            }
            pieces.push(CommandPiece::Word(std::mem::take(parts), spread.take(), this.span(from, this.pos)));
        };
        let refuse = |this: &mut Self, from: usize, to: usize, message: String| {
            this.error("E0008", from, to, message);
        };
        loop {
            let Some(c) = self.peek() else {
                self.error(
                    "E0002",
                    start,
                    start + 2,
                    "unterminated command: `$(` ends at the first `)` outside quotes",
                );
                self.push(Tok::Command(pieces), start);
                return;
            };
            let at = self.pos;
            match c {
                ')' => {
                    end_word(self, &mut parts, &mut text, &mut word_start, &mut spread, &mut pieces);
                    self.pos += 1;
                    break;
                }
                ' ' | '\t' | '\n' | '\r' => {
                    end_word(self, &mut parts, &mut text, &mut word_start, &mut spread, &mut pieces);
                    self.pos += 1;
                }
                '\'' => {
                    word_start.get_or_insert(at);
                    self.pos += 1;
                    match self.rest().find('\'') {
                        Some(close) => {
                            text.push_str(&self.text[self.pos..self.pos + close]);
                            self.pos += close + 1;
                        }
                        None => {
                            self.error("E0002", at, at + 1, "unterminated `'` in a command");
                            self.pos = self.end;
                        }
                    }
                }
                '"' => {
                    word_start.get_or_insert(at);
                    self.pos += 1;
                    self.command_quoted(at, &mut parts, &mut text);
                }
                '{' if self.peek_at(1) == Some('{') => {
                    word_start.get_or_insert(at);
                    text.push('{');
                    self.pos += 2;
                }
                '}' if self.peek_at(1) == Some('}') => {
                    word_start.get_or_insert(at);
                    text.push('}');
                    self.pos += 2;
                }
                '{' => {
                    self.pos += 1;
                    let Some(close) = self.skip_interpolation(true) else {
                        self.error("E0003", at, at + 1, "unterminated `{` in a command");
                        self.pos = self.end;
                        continue;
                    };
                    let inner = &self.text[at + 1..close];
                    if inner.trim().is_empty() {
                        refuse(
                            self,
                            at,
                            close + 1,
                            "an empty `{}` in a command; braces as text are written twice: `{{}}`".into(),
                        );
                    } else if let Some(rest) = inner.trim_start().strip_prefix("...") {
                        // `{...values}`: a word of its own.
                        let offset = at + 1 + (inner.len() - rest.len());
                        if word_start.is_some()
                            || !matches!(self.text[close + 1..].chars().next(), Some(' ' | '\t' | '\n' | '\r' | ')'))
                        {
                            refuse(self, at, close + 1, "`{...values}` gives an argument for each element, so it is a word of its own: put spaces around it".into());
                        }
                        word_start = Some(at);
                        spread = Some(self.span(offset, close));
                        self.pos = close + 1;
                        end_word(self, &mut parts, &mut text, &mut word_start, &mut spread, &mut pieces);
                        continue;
                    } else {
                        word_start.get_or_insert(at);
                        if !text.is_empty() {
                            parts.push(StrPart::Text(std::mem::take(&mut text)));
                        }
                        parts.push(match self.format_colon(at + 1, close) {
                            Some(colon) => StrPart::Expr(self.span(at + 1, colon), Some(self.span(colon + 1, close))),
                            None => StrPart::Expr(self.span(at + 1, close), None),
                        });
                    }
                    self.pos = close + 1;
                }
                '}' => {
                    refuse(self, at, at + 1, "a `}` in a command without its `{`; write `}}` for the brace".into());
                    self.pos += 1;
                }
                '|' if self.peek_at(1) == Some('|') => {
                    refuse(self, at, at + 2, "`||` runs a command when another fails, which a shell does: run each one and decide in Tondo, or use `process.shell` for a line a shell must run".into());
                    self.pos += 2;
                }
                '|' => {
                    end_word(self, &mut parts, &mut text, &mut word_start, &mut spread, &mut pieces);
                    self.pos += 1;
                    pieces.push(CommandPiece::Pipe(self.span(at, self.pos)));
                }
                '&' => {
                    let (length, what) = match self.peek_at(1) {
                        Some('&') => (
                            2,
                            "`&&` runs a command when another succeeds, which a shell does: write `.run()?` for each",
                        ),
                        Some('>') => (2, "`&>` sends both streams to a file: write `> file 2>&1`"),
                        _ => (1, "`&` runs a command in the background, which a shell does: `start()` it"),
                    };
                    refuse(self, at, at + length, what.into());
                    self.pos += length;
                }
                ';' => {
                    refuse(
                        self,
                        at,
                        at + 1,
                        "`;` runs commands one after another, which a shell does: write a `$( )` for each".into(),
                    );
                    self.pos += 1;
                }
                '`' => {
                    // Up to the closing one, refused as one.
                    let length = self.text[at + 1..self.end].find('`').map_or(1, |close| close + 2);
                    refuse(self, at, at + length, "backquotes run a command inside another, which a shell does: run it first and give its `text()` as `{value}`".into());
                    self.pos += length;
                }
                '$' => {
                    let name: String =
                        self.text[at + 1..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
                    let (length, message) = match self.peek_at(1) {
                        // Up to its `)`, refused as one.
                        Some('(') => (
                            self.text[at..self.end].find(')').map_or(2, |close| close + 1),
                            "a `$( )` inside another runs a command for its text, which a shell does: run it first and give its `text()` as `{value}`".to_string(),
                        ),
                        Some('{') => (2, "`${...}` reads a variable of the shell, which runs none: write `{env.get(\"NAME\") ?? \"\"}`".to_string()),
                        _ if !name.is_empty() => (1 + name.len(), format!("`${name}` reads a variable of the shell, which runs none: write `{{env.get(\"{name}\") ?? \"\"}}`, or quote the `$`")),
                        _ => (1, "a `$` alone in a command is quoted: `'$'`".to_string()),
                    };
                    refuse(self, at, at + length, message);
                    self.pos += length;
                }
                '*' | '?' => {
                    refuse(
                        self,
                        at,
                        at + 1,
                        format!(
                            "`{c}` matches files in a shell, which runs none: write `{{...fs.glob(\"*.md\")?}}`, or quote it when the character is meant: `'{c}'`"
                        ),
                    );
                    self.pos += 1;
                }
                '~' if word_start.is_none() => {
                    refuse(self, at, at + 1, "a leading `~` is the home directory in a shell, which runs none: write `{env.homeDirectory() ?? \"\"}`, or quote it: `'~'`".into());
                    self.pos += 1;
                }
                '\\' => {
                    refuse(self, at, at + 1, "a backslash outside quotes: quote the word, as `'a b'`".into());
                    self.pos += 1;
                }
                '(' => {
                    refuse(self, at, at + 1, "a `(` inside a command is quoted: `'('`".into());
                    self.pos += 1;
                }
                '<' => {
                    end_word(self, &mut parts, &mut text, &mut word_start, &mut spread, &mut pieces);
                    if self.rest().starts_with("<<") || self.rest().starts_with("<(") {
                        let length = if self.rest().starts_with("<<<") { 3 } else { 2 };
                        refuse(self, at, at + length, "this redirection is a shell's: give the text with `stdin(process.Input.Text(text))`, or run the inner command first".into());
                        self.pos += length;
                    } else {
                        self.pos += 1;
                        pieces.push(CommandPiece::Redirect(Redirect::In, self.span(at, self.pos)));
                    }
                }
                '>' => {
                    end_word(self, &mut parts, &mut text, &mut word_start, &mut spread, &mut pieces);
                    let (redirect, length) =
                        if self.peek_at(1) == Some('>') { (Redirect::Append, 2) } else { (Redirect::Out, 1) };
                    self.pos += length;
                    pieces.push(CommandPiece::Redirect(redirect, self.span(at, self.pos)));
                }
                '2' if word_start.is_none() && self.peek_at(1) == Some('>') => {
                    let (redirect, length) = if self.rest().starts_with("2>&1") {
                        (Redirect::ErrorsToOutput, 4)
                    } else if self.rest().starts_with("2>>") {
                        (Redirect::ErrorsAppend, 3)
                    } else {
                        (Redirect::Errors, 2)
                    };
                    self.pos += length;
                    pieces.push(CommandPiece::Redirect(redirect, self.span(at, self.pos)));
                }
                c => {
                    word_start.get_or_insert(at);
                    text.push(c);
                    self.pos += c.len_utf8();
                }
            }
        }
        if pieces.is_empty() {
            self.error(
                "E0008",
                start,
                self.pos,
                "`$()` runs nothing: write the program and its arguments, as `$(git status)`",
            );
        }
        self.push(Tok::Command(pieces), start);
    }

    /// The rest of a `"..."` inside a command, after its quote: a string's
    /// escapes and interpolations, into the word being read.
    fn command_quoted(&mut self, open: usize, parts: &mut Vec<StrPart>, text: &mut String) {
        loop {
            let Some(c) = self.peek() else {
                self.error("E0002", open, open + 1, "unterminated `\"` in a command");
                return;
            };
            let at = self.pos;
            match c {
                '"' => {
                    self.pos += 1;
                    return;
                }
                '\\' => text.extend(self.escape('"')),
                '{' if self.peek_at(1) == Some('{') => {
                    text.push('{');
                    self.pos += 2;
                }
                '}' if self.peek_at(1) == Some('}') => {
                    text.push('}');
                    self.pos += 2;
                }
                '{' => {
                    self.pos += 1;
                    let Some(close) = self.skip_interpolation(true) else {
                        self.error("E0003", at, at + 1, "unterminated interpolation");
                        self.pos = self.end;
                        return;
                    };
                    if !text.is_empty() {
                        parts.push(StrPart::Text(std::mem::take(text)));
                    }
                    parts.push(match self.format_colon(at + 1, close) {
                        Some(colon) => StrPart::Expr(self.span(at + 1, colon), Some(self.span(colon + 1, close))),
                        None => StrPart::Expr(self.span(at + 1, close), None),
                    });
                    self.pos = close + 1;
                }
                '}' => {
                    self.error("E0003", at, at + 1, "unmatched `}` in string literal; write `}}`");
                    self.pos += 1;
                }
                c => {
                    text.push(c);
                    self.pos += c.len_utf8();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A literal the toolchain writes reads as the text it was given.
    #[test]
    fn a_literal_reads_as_its_text() {
        for text in
            ["", "plain", "in {progress}", "{{}}", "}{", "a \"b\" \\ 'c'", "\n\r\t\0\x1b", "a\u{200b}{b}", "\u{301}é"]
        {
            let written = literal(text);
            let mut sources = SourceMap::default();
            let index = sources.add(std::path::Path::new("literal.to"), written.clone());
            let mut diags = Diagnostics::default();
            let tokens = lex(sources.file(index), None, &mut diags);
            assert!(diags.list.is_empty(), "{written}: {}", diags.render(&sources));
            let Tok::Str(parts) = &tokens[0].tok else { panic!("{written}: {:?}", tokens[0].tok) };
            assert_eq!(*parts, [StrPart::Text(text.into())], "{written}");
        }
    }

    /// Braces that hold text, as JSON, read as text, with one error that
    /// gives the literal with them written twice; an interpolation inside
    /// stays one.
    #[test]
    fn braces_that_hold_text_are_text() {
        let text = r#"let a = "{ \"id\": 1, \"user\": { \"name\": \"{name}\" } }"
let b = "\"{field.replace("\"", "\"\"")}\""
let c = "{"{get("http://127.0.0.1:1/")}".startsWith("err(no")}""#;
        let mut sources = SourceMap::default();
        let index = sources.add(std::path::Path::new("braces.to"), text.to_string());
        let mut diags = Diagnostics::default();
        let tokens = lex(sources.file(index), None, &mut diags);
        assert_eq!(diags.list.len(), 1, "{:?}", diags.list.iter().map(|d| &d.message).collect::<Vec<_>>());
        assert!(diags.list[0].message.ends_with(r#""{{ \"id\": 1, \"user\": {{ \"name\": \"{name}\" }} }}""#));
        let Tok::Str(parts) = &tokens.iter().find(|t| matches!(t.tok, Tok::Str(_))).unwrap().tok else {
            unreachable!()
        };
        assert_eq!(parts[0], StrPart::Text(r#"{ "id": 1, "user": { "name": ""#.into()));
        assert!(matches!(parts[1], StrPart::Expr(..)));
    }
    use crate::source::SourceMap;
    use std::path::Path;

    fn toks(text: &str) -> (Vec<Tok>, usize) {
        let mut sources = SourceMap::default();
        let file = sources.add(Path::new("t.to"), text.into());
        let mut diags = Diagnostics::default();
        let tokens = lex(sources.file(file), None, &mut diags);
        (tokens.into_iter().map(|t| t.tok).collect(), diags.list.len())
    }

    #[test]
    fn newlines_follow_the_continuation_rules() {
        let (t, errors) = toks("let x =\n    1 +\n    2\n\n\nfoo(a,\n b)\n  .bar()");
        assert_eq!(errors, 0);
        let newlines = t.iter().filter(|t| **t == Tok::Newline).count();
        assert_eq!(newlines, 2);
        // A line that starts with `-` does not continue the one before; one
        // that ends with it does.
        let newlines = |text: &str| toks(text).0.iter().filter(|t| **t == Tok::Newline).count();
        assert_eq!(newlines("0 => a\n-1 => b"), 2);
        assert_eq!(newlines("let x = a -\n    b"), 1);
        // A keyword that names a field starts its line; as an operator it
        // continues the one before.
        assert_eq!(newlines("count: Int\nin: Int"), 2);
        assert_eq!(newlines("from: String = \"\"\nor: Bool"), 2);
        assert_eq!(newlines("found = x\n    in names"), 1);
    }

    #[test]
    fn numbers_reject_ambiguous_forms() {
        assert_eq!(toks("1_000 0xFF_A0 42i8 3.14f32 1e9").1, 0);
        for bad in ["01", "1_", "1__0", "42i32x", "0x_1", "1f32"] {
            assert_eq!(toks(bad).1, 1, "{bad}");
        }
        assert!(matches!(toks("0..10").0[..3], [Tok::Int { .. }, Tok::DotDot, Tok::Int { .. }]));
    }

    #[test]
    fn strings_decode_escapes_and_interpolation() {
        let (t, errors) = toks(r#""a\n{x + "}"} {{b}}""#);
        assert_eq!(errors, 0);
        let Tok::Str(parts) = &t[0] else { panic!() };
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0], StrPart::Text("a\n".into()));
        assert_eq!(parts[2], StrPart::Text(" {b}".into()));
    }

    #[test]
    fn multiline_strings_dedent() {
        let (t, errors) = toks("\"\"\"\n    one\n\n      two\n    \"\"\"");
        assert_eq!(errors, 0);
        assert_eq!(t[0], Tok::Str(vec![StrPart::Text("one\n\n  two".into())]));
    }

    #[test]
    fn forbidden_sequences_are_lexical_errors() {
        assert_eq!(toks("a--b").1, 1);
        assert_eq!(toks("a;").1, 1);
        // `??` is an operator, but with nothing after it.
        assert_eq!(toks("a ?? b").1, 0);
        assert_eq!(toks("a??\n").1, 1);
        assert_eq!(toks("f(a??)").1, 1);
        assert_eq!(toks("a ??\nb").1, 0);
    }
}
