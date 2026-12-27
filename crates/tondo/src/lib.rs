//! The Tondo compiler.

pub mod affected;
pub mod api;
pub mod apidiff;
pub mod apimodel;
pub mod ast;
pub mod bind;
pub mod bisect;
pub mod built;
pub mod captured;
pub mod check;
pub mod cli;
pub mod codegen;
pub mod compact;
// The runtime's: what a tool opens by a name from outside stays below a
// directory held open.
#[path = "../../tondo-runtime/src/confined.rs"]
pub mod confined;
pub mod cores;
pub mod dap;
pub mod debug;
pub mod debuginfo;
pub mod deps;
pub mod derive;
pub mod diag;
pub mod disassembly;
pub mod doctest;
pub mod driver;
pub mod elide;
pub mod embed;
pub mod exhaust;
pub mod explain;
pub mod fetch;
pub mod fmt;
pub mod graph;
pub mod guide;
pub mod hash;
pub mod header;
pub mod hir;
pub mod hoist;
pub mod index;
pub mod inline;
pub mod instructions;
pub mod interfaces;
pub mod lends;
pub mod lexer;
pub mod link;
pub mod lints;
pub mod live;
pub mod lower;
pub mod lsp;
pub mod machine;
pub mod manage;
pub mod mcp;
pub mod measured;
pub mod meta;
pub mod mir;
pub mod mir_text;
pub mod modules;
pub mod mono;
pub mod moves;
pub mod numbers;
pub mod observe;
pub mod ownership;
pub mod owns;
pub mod pairs;
pub mod parallel;
pub mod parser;
pub mod plugins;
#[path = "../../tondo-runtime/src/pprof.rs"]
pub mod pprof;
pub mod profile;
pub mod project;
pub mod proto;
pub mod protobuf;
pub mod prove;
pub mod regions;
pub mod reserve;
#[cfg(feature = "rules")]
pub mod rules;
pub mod simd;
pub mod size;
pub mod split;
pub mod stack;
pub mod verify;
// Its kinds of error are the runtime's; the compiler reads only their names.
pub mod refactor;
#[allow(dead_code)]
#[path = "../../tondo-runtime/src/regex_dialect.rs"]
mod regex_dialect;
pub mod roots;
pub mod runner;
pub mod setup;
pub mod source;
mod standing;
pub mod stdlib;
pub mod takes;
pub mod target;
#[path = "../../tondo-runtime/src/template_syntax.rs"]
pub mod template_syntax;
pub mod templates;
/// A text's layout, which the code generator and the reader of cores read
/// as the runtime makes it.
#[allow(dead_code)]
#[path = "../../tondo-runtime/src/text_layout.rs"]
pub mod text_layout;
pub mod thread;
pub mod thread_locals;
/// The patterns of `std.time`, which the checker checks in a literal
/// (standard library 14.3.5).
mod time_pattern;
pub mod times;
pub mod toml;
pub mod types;
pub mod unroll;
// Where the cache is, as the runtime finds it for its dumps.
#[path = "../../tondo-runtime/src/user_cache.rs"]
pub mod user_cache;

/// A command that serves a peer for long, an editor, an agent, a program or
/// a relay, ignores SIGPIPE and handles the error of a write to an end that
/// closed: `tondo` puts the signal back to its default for every command,
/// as one whose output goes to `head` should end quietly, and a server so
/// ended would leave its peer a session that died without a word.
pub fn serving() {
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
}
