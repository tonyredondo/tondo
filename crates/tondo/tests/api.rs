//! `tondo api` (toolchain 7.2) and `tondo fmt --compact` (7).

mod common;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

fn tondo(dir: &Path, args: &[&str]) -> (String, String, i32) {
    let output = common::command(env!("CARGO_BIN_EXE_tondo")).args(args).current_dir(dir).output().unwrap();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    (text(&output.stdout), text(&output.stderr), output.status.code().unwrap_or(-1))
}

fn write(path: PathBuf, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

#[test]
fn shows_declarations_without_bodies() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("api-project");
    let _ = std::fs::remove_dir_all(&dir);
    write(dir.join("tondo.toml"), "[package]\nname = \"app\"\n\n[dependencies]\nshapes = { path = \"libs/shapes\" }\n");
    write(dir.join("src/main.to"), "import app.models\n\nfn main() {}\n");
    write(
        dir.join("src/models/models.to"),
        r#"import std.io as stream

/// A person.
pub type User = {
    /// What they are called.
    name: String
    priv secret: String
}

pub fn User.new(name: String): User {
    User { name, secret: "" }
}

/// Writes the user.
pub fn save(user: User, out: stream.Writer): Unit ! stream.IoError {
    out.writeLine(user.name)?
}

fn helper(): Int {
    1
}

/// Things that have a size.
pub trait Sized {
    /// How big.
    fn size(self): Int
}

impl Sized for User {
    fn size(self): Int {
        self.name.length()
    }
}

test helps {
    assert helper() == 1
}
"#,
    );
    write(dir.join("libs/shapes/tondo.toml"), "[package]\nname = \"shapes\"\n");
    write(dir.join("libs/shapes/src/shapes.to"), "/// A circle.\npub type Circle = { radius: Float }\n");

    let (stdout, stderr, status) = tondo(&dir, &["api", "app.models"]);
    assert_eq!(status, 0, "{stderr}");
    assert_eq!(
        stdout,
        "\
/// A person.
pub type User = {
    /// What they are called.
    name: String
    // private fields
}

pub fn User.new(name: String): User

/// Writes the user.
pub fn save(user: User, out: io.Writer): Unit ! io.IoError

/// Things that have a size.
pub trait Sized {
    /// How big.
    fn size(self): Int
}

impl Sized for User
"
    );
    let (stdout, _, _) = tondo(&dir, &["api", "--private", "app.models"]);
    assert!(stdout.contains("priv secret: String") && stdout.contains("fn helper(): Int"), "{stdout}");
    assert!(!stdout.contains("helps"), "{stdout}");
    let (stdout, _, _) = tondo(&dir, &["api"]);
    assert!(stdout.starts_with("// module app.models\n\n/// A person."), "{stdout}");
    let (stdout, _, _) = tondo(&dir, &["api", "shapes"]);
    assert_eq!(stdout, "/// A circle.\npub type Circle = {\n    radius: Float\n}\n");
    let (stdout, _, _) = tondo(&dir, &["api", "--list"]);
    assert!(
        stdout.contains("std.http\n") && stdout.contains("prelude\n") && stdout.contains("app.models\n"),
        "{stdout}"
    );
    let (stdout, _, _) = tondo(&dir, &["api", "std.fs"]);
    assert!(stdout.contains("pub fn readText(path: String): String ! FsError"), "{stdout}");
    let (stdout, _, _) = tondo(&dir, &["api", "std.csv"]);
    assert!(stdout.contains("pub fn rows(input: io.Reader, separator: Char = ','): Rows"), "{stdout}");
    // As data: each declaration's kind, name, text and documentation.
    let json = |args: &[&str]| -> serde_json::Value {
        let (stdout, stderr, status) = tondo(&dir, args);
        assert_eq!(status, 0, "{stderr}");
        serde_json::from_str(&stdout).unwrap()
    };
    let models = json(&["api", "app.models", "--json"]);
    assert_eq!((&models["format"], &models["module"]), (&"tondo-api-0.1/1".into(), &"app.models".into()));
    let declarations = models["declarations"].as_array().unwrap();
    let named: Vec<(&str, &str)> =
        declarations.iter().map(|d| (d["kind"].as_str().unwrap(), d["name"].as_str().unwrap())).collect();
    assert_eq!(
        named,
        [("type", "User"), ("fn", "User.new"), ("fn", "save"), ("trait", "Sized"), ("impl", "Sized for User")]
    );
    assert_eq!(declarations[0]["doc"], "A person.");
    assert_eq!(declarations[2]["declaration"], "pub fn save(user: User, out: io.Writer): Unit ! io.IoError");
    assert_eq!(declarations[3]["declaration"], "pub trait Sized {\n    /// How big.\n    fn size(self): Int\n}");
    let whole = json(&["api", "--json"]);
    assert_eq!(whole["modules"][0]["module"], "app.models");
    let list = json(&["api", "--list", "--json"]);
    let list: Vec<&str> = list["modules"].as_array().unwrap().iter().map(|m| m.as_str().unwrap()).collect();
    assert!(list.contains(&"std.http") && list.contains(&"app.models"), "{list:?}");
    let prelude = json(&["api", "prelude", "--json"]);
    let names: Vec<&str> =
        prelude["declarations"].as_array().unwrap().iter().map(|d| d["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"Option.map") && names.contains(&"Iterator[T] for ArrayIterator[T]"), "{names:?}");
    let (_, stderr, status) = tondo(&dir, &["api", "std.nothing"]);
    assert_eq!(
        (status, stderr.trim()),
        (
            3,
            "tondo: there is no module or declaration `std.nothing`; `tondo api --list` shows the modules, and `tondo api --search <words>` finds declarations"
        )
    );
}

/// What `tondo api --diff` says of a declaration that changed.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Said {
    /// Nothing: the API is as it was.
    Same,
    /// Changed, and who uses it still compiles.
    Kept,
    Breaks,
}

/// Each change of a module's text, with a program that uses the module: what
/// the comparison says of the change, beside whether the program compiles
/// after it. The compiler answers for the comparison, which reads the same
/// text on both sides and would lose the same thing from both.
#[test]
fn a_change_of_the_api_breaks_who_no_longer_compiles() {
    use Said::{Breaks, Kept, Same};
    let config = |port: &str, attempts: &str| {
        format!("pub type Config = {{\n    port: Int{port}\n    priv attempts: Int{attempts}\n}}\n")
    };
    let open = |port: &str| format!("pub type Config = {{\n{port}\n}}\n");
    let go = |params: &str| format!("pub fn go({params}): Int {{\n    1\n}}\n");
    let body = |statement: &str| format!("fn main() {{\n    {statement}\n}}\n");
    let named = |body: &str| format!("pub trait Named {{\n    fn name(self): String{body}\n}}\n");
    let written = " {\n        \"x\"\n    }";
    let long = "a".repeat(80);
    let built = body("_ = options.Config {}");
    let called = body("_ = options.go()");
    let own = "type Own = { n: Int }\n\nimpl options.Named for Own {}\n\nfn main() {\n    _ = Own { n: 1 }\n}\n";
    let up = body("_ = match options.Way.Up {\n        options.Way.Up => 1\n    }");
    let closure = "type Own = { f: fn(): Int }\n\nfn main() {\n    _ = options.keep(Own { f: () { 1 } })\n}\n";
    // A change, the module before and after it, who uses it, whether that
    // compiles after it, and what the comparison says.
    let changes: Vec<(&str, String, String, String, bool, Said)> = vec![
        ("a public default goes", config(" = 1", " = 3"), config("", " = 3"), built.clone(), false, Breaks),
        (
            "a public default comes",
            config("", " = 3"),
            config(" = 1", " = 3"),
            body("_ = options.Config { port: 1 }"),
            true,
            Kept,
        ),
        (
            "a public default is another",
            config(" = 1", " = 3"),
            config(" = (1 + 1)", " = 3"),
            built.clone(),
            true,
            Kept,
        ),
        ("a private default is another", config(" = 1", " = 3"), config(" = 1", " = 4"), built.clone(), true, Same),
        ("a private default goes", config(" = 1", " = 3"), config(" = 1", ""), built.clone(), false, Breaks),
        ("a private default comes", config(" = 1", ""), config(" = 1", " = 3"), body("_ = options.go()"), true, Kept),
        (
            "a private field comes with no default",
            config(" = 1", " = 3"),
            config(" = 1", " = 3\n    priv more: Int"),
            built.clone(),
            false,
            Breaks,
        ),
        (
            "a private field comes with a default",
            config(" = 1", " = 3"),
            config(" = 1", " = 3\n    priv more: Int = 1"),
            built.clone(),
            true,
            Same,
        ),
        (
            "an open record's default goes",
            open("    port: Int = 1"),
            open("    port: Int"),
            built.clone(),
            false,
            Breaks,
        ),
        (
            "an open record's default is another",
            open("    port: Int = 1"),
            open("    port: Int = 2"),
            built.clone(),
            true,
            Kept,
        ),
        (
            "a field's documentation is another",
            open("    /// One.\n    port: Int = 1"),
            open("    /// Two.\n    // Why.\n    port: Int = 1"),
            built.clone(),
            true,
            Same,
        ),
        ("a parameter's default goes", go("n: Int = 1"), go("n: Int"), called.clone(), false, Breaks),
        ("a parameter's default comes", go("n: Int"), go("n: Int = 1"), body("_ = options.go(1)"), true, Kept),
        (
            "a parameter's default is another, and no longer fits the line",
            go("a: String = \"a\", b: String = \"b\""),
            go(&format!("a: String = \"{long}\", b: String = \"b\"")),
            called.clone(),
            true,
            Kept,
        ),
        ("a parameter's name is another", go("n: Int"), go("m: Int"), body("_ = options.go(n: 1)"), false, Breaks),
        (
            "a parameter is lent",
            go("n: Array[Int]"),
            go("n: var Array[Int]"),
            body("let n = [1]\n    _ = options.go(n)"),
            false,
            Breaks,
        ),
        (
            "a constraint comes",
            "pub fn keep[T](x: T): T {\n    x\n}\n".into(),
            "pub fn keep[T: Display](x: T): T {\n    x\n}\n".into(),
            closure.into(),
            false,
            Breaks,
        ),
        (
            "a case comes",
            "pub enum Way {\n    Up\n}\n".into(),
            "pub enum Way {\n    Up\n    Down\n}\n".into(),
            up,
            false,
            Breaks,
        ),
        ("a trait's method loses its body", named(written), named(""), own.into(), false, Breaks),
        (
            "a trait's method gets a body",
            named(""),
            named(written),
            own.replace("Own {}", "Own {\n    fn name(self): String {\n        \"o\"\n    }\n}"),
            true,
            Kept,
        ),
        (
            "a trait's method has another body",
            named(written),
            named(&written.replace('x', "y")),
            own.into(),
            true,
            Same,
        ),
        (
            "a constant is another",
            "pub const Max: Int = 1\n".into(),
            "pub const Max: Int = 2\n".into(),
            body("_ = options.Max"),
            true,
            Kept,
        ),
        (
            "an import has another name",
            "import std.io\n\npub fn go(to: io.Writer): Int {\n    1\n}\n".into(),
            "import std.io as stream\n\npub fn go(to: stream.Writer): Int {\n    1\n}\n".into(),
            body("_ = 1"),
            true,
            Same,
        ),
    ];
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("api-consumers");
    let _ = std::fs::remove_dir_all(&root);
    let check =
        |at: usize, (what, before, after, consumer, compiles, said): &(&str, String, String, String, bool, Said)| {
            let dir = root.join(at.to_string());
            let module = dir.join("src/options/config.to");
            // What the case is not about, for those that call it.
            let text = |text: &str| {
                if consumer.contains("options.go") && !text.contains("fn go(") {
                    format!("{text}\npub fn go(): Int {{\n    1\n}}\n")
                } else {
                    text.to_string()
                }
            };
            write(dir.join("tondo.toml"), "[package]\nname = \"sample\"\nversion = \"0.1.0\"\n");
            write(dir.join("src/main.to"), &format!("import sample.options\n\n{consumer}"));
            write(module.clone(), &text(before));
            let (out, err, code) = tondo(&dir, &["check"]);
            assert_eq!(code, 0, "{what}, before: {out}{err}");
            commit(&dir);
            write(module, &text(after));
            let (out, err, code) = tondo(&dir, &["check"]);
            assert_eq!(code == 0, *compiles, "{what}, after: {out}{err}");
            let (out, err, code) = tondo(&dir, &["api", "--diff", "HEAD", "--json"]);
            let found: serde_json::Value = serde_json::from_str(&out).unwrap_or_else(|_| panic!("{what}: {out}{err}"));
            assert!(
                found["removed"] == serde_json::json!([]) && found["added"] == serde_json::json!([]),
                "{what}: {out}"
            );
            let changed: Vec<bool> =
                found["changed"].as_array().unwrap().iter().map(|one| one["breaks"].as_bool().unwrap()).collect();
            let expected: &[bool] = match said {
                Same => &[],
                Kept => &[false],
                Breaks => &[true],
            };
            assert_eq!(changed, expected, "{what}: {out}");
            assert_eq!(
                (&found["breaks"], code),
                (&(*said == Breaks).into(), i32::from(*said == Breaks)),
                "{what}: {out}"
            );
            assert!(*compiles || *said == Breaks, "{what}: who uses it no longer compiles");
        };
    // A few at a time, as each starts the compiler three times.
    std::thread::scope(|scope| {
        for part in 0..4 {
            let (changes, check) = (&changes, &check);
            scope.spawn(move || {
                for (at, change) in changes.iter().enumerate().filter(|(at, _)| at % 4 == part) {
                    check(at, change);
                }
            });
        }
    });
}

/// Makes a repository of `dir` with what it holds as its commit.
fn commit(dir: &Path) {
    for args in [&["init", "--quiet"][..], &["add", "-A"], &["commit", "--quiet", "-m", "one"]] {
        let status = common::command("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .status()
            .unwrap();
        assert!(status.success(), "{args:?}");
    }
}

/// What another module may leave out shows, and nothing of a private field
/// but that it has a value; and a brace in a text ends no declaration.
#[test]
fn shows_what_may_be_left_out() {
    let source = "/// How it starts.
pub type Config = {
    /// Where it listens.
    @name(\"p\")
    port: Int = (80 + 1)
    priv attempts: Int = 3
    opening: String = \"{{\"
}

pub type Held = {
    priv one: Int = 1
    priv two: Int
}

pub trait Named {
    fn name(self): String

    /// In short.
    fn short(self): String {
        self.name()
    }
}

derive json.Encode for Config

derive[T] json.Encode for Page[T]
";
    let shown = tondo::api::render(source, false);
    let expected = "/// How it starts.
pub type Config = {
    /// Where it listens.
    @name(\"p\")
    port: Int = (80 + 1)
    opening: String = \"{{\"
    // private fields, each with a default
}

pub type Held = {
    // private fields
}

pub trait Named {
    fn name(self): String

    /// In short.
    fn short(self): String { ... }
}

derive json.Encode for Config

derive[T] json.Encode for Page[T]
";
    assert_eq!(shown, expected);
    let declared = tondo::api::declarations(&shown);
    let names: Vec<&str> = declared.iter().map(|d| d["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["Config", "Held", "Named", "json.Encode for Config", "json.Encode for Page[T]"]);
}

#[test]
fn prints_files_compactly() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("api-compact");
    let _ = std::fs::remove_dir_all(&dir);
    write(
        dir.join("main.to"),
        "import std.console\n\n// Says hello.\nfn main() {\n    let total = 1 +\n        2\n    console.println(\"{total}\")\n}\n",
    );
    let (stdout, stderr, status) = tondo(&dir, &["fmt", "--compact", "main.to"]);
    assert_eq!(status, 0, "{stderr}");
    assert_eq!(
        stdout,
        "import std.console\n// Says hello.\nfn main(){let total=1+2\nconsole.println(\"{total}\")\n}\n"
    );
    write(dir.join("again.to"), &stdout);
    let (_, _, status) = tondo(&dir, &["fmt", "again.to"]);
    assert_eq!(status, 0);
    let formatted = std::fs::read_to_string(dir.join("again.to")).unwrap();
    assert_eq!(
        formatted,
        "import std.console\n\n// Says hello.\nfn main() {\n    let total = 1 + 2\n    console.println(\"{total}\")\n}\n"
    );
}

/// The text of a comment line: what follows `//` or `///` and a space.
fn comment(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    trimmed.strip_prefix("///").or(trimmed.strip_prefix("//")).map(|l| l.strip_prefix(' ').unwrap_or(l))
}

/// The examples the standard library's comments carry, a `tondo` block in
/// a module's header or a declaration's `///`: each, with its file and
/// the line it starts at.
fn standard_examples() -> Vec<(String, usize, String)> {
    let files = tondo::stdlib::sources().chain(tondo::api::intrinsic_files());
    let mut found = Vec::new();
    for (name, text) in files {
        let lines: Vec<&str> = text.lines().collect();
        let mut at = 0;
        while at < lines.len() {
            if comment(lines[at]).is_some_and(|l| l.trim() == "```tondo") {
                let start = at + 1;
                let mut code = String::new();
                at += 1;
                while at < lines.len() && comment(lines[at]).is_some_and(|l| l.trim() != "```") {
                    code.push_str(comment(lines[at]).unwrap_or_default());
                    code.push('\n');
                    at += 1;
                }
                found.push((name.to_string(), start, code));
            }
            at += 1;
        }
    }
    found
}

/// Every public type of the standard library shows how it is used: an
/// example in its `///`, which `standard_examples_compile` compiles.
#[test]
fn every_standard_type_has_an_example() {
    let mut missing = Vec::new();
    // C's types, which `tondo bind` writes, are C's to explain.
    for module in tondo::api::standard_modules() {
        let Some(text) = tondo::api::shown(&module) else { continue };
        for declaration in tondo::api::declarations(&text) {
            let kind = declaration["kind"].as_str().unwrap_or_default();
            let doc = declaration["doc"].as_str().unwrap_or_default();
            if ["type", "enum", "trait", "alias", "context"].contains(&kind) && !doc.contains("```tondo") {
                missing.push(format!("{module}.{}", declaration["name"].as_str().unwrap_or_default()));
            }
        }
    }
    assert!(missing.is_empty(), "these types have no example in their `///`: {missing:?}");
}

/// Every error of the standard library has `Reflect`, as its message, so a
/// method that fails with one is a tool of `std.mcp`; the derivation of
/// `Reflect` counts on it (`derive.rs`).
#[test]
fn every_standard_error_has_reflect() {
    let (mut missing, mut errors) = (Vec::new(), 0);
    // std.reflect implements it for the errors of modules no Tondo completes.
    let reflection = tondo::api::standard("std.reflect").unwrap_or_default();
    for module in tondo::api::standard_modules() {
        let Some(text) = tondo::api::standard(&module) else { continue };
        for declaration in tondo::api::declarations(&text) {
            let kind = declaration["kind"].as_str().unwrap_or_default();
            let name = declaration["name"].as_str().unwrap_or_default();
            errors += usize::from(["type", "enum"].contains(&kind) && name.ends_with("Error"));
            // By its name, or with its module's, as `text.TextError`.
            let implemented = text.lines().chain(reflection.lines()).any(|line| {
                line.starts_with("impl ")
                    && line.contains("Reflect for ")
                    && (line.ends_with(&format!(" {name}")) || line.ends_with(&format!(".{name}")))
            });
            if ["type", "enum"].contains(&kind) && name.ends_with("Error") && !implemented {
                missing.push(format!("{module}.{name}"));
            }
        }
    }
    assert!(errors > 25, "only {errors} errors in the standard library");
    assert!(missing.is_empty(), "these errors have no `Reflect`, which reflection shows as their message: {missing:?}");
}

/// Every example of the standard library's documentation compiles, and
/// each module that a program imports has one at its head, which `tondo
/// api` and an editor's hover show.
#[test]
fn standard_examples_compile() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("std-examples");
    let _ = std::fs::remove_dir_all(&dir);
    let examples = standard_examples();
    let failures: Vec<String> = std::thread::scope(|scope| {
        let handles: Vec<_> = examples
            .chunks(8)
            .enumerate()
            .map(|(chunk, examples)| {
                let dir = dir.clone();
                scope.spawn(move || {
                    let mut failures = Vec::new();
                    for (index, (file, line, code)) in examples.iter().enumerate() {
                        let case = dir.join(format!("{chunk}-{index}"));
                        // An example of tests is a test file of a project.
                        let (_, stderr, status) = match code.lines().any(|l| l.starts_with("test ")) {
                            true => {
                                write(case.join("tondo.toml"), "[package]\nname = \"example\"\n");
                                write(case.join("src/main.to"), "fn main() {}\n");
                                write(case.join("src/main_test.to"), code);
                                tondo(&case, &["test", "--list"])
                            }
                            // One of a module of one system or architecture, in a
                            // file of it.
                            false => {
                                let only = ["linux", "macos", "x64", "arm64"];
                                let target = only.into_iter().find(|s| file.ends_with(&format!("_{s}")));
                                let main = format!("main{}.to", target.map(|s| format!("_{s}")).unwrap_or_default());
                                write(case.join(&main), code);
                                tondo(&case, &["check", &main])
                            }
                        };
                        if status != 0 {
                            failures.push(format!("std/{file}.to:{line}:\n{code}\n{stderr}"));
                        }
                    }
                    failures
                })
            })
            .collect();
        handles.into_iter().flat_map(|h| h.join().unwrap()).collect()
    });
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    let missing: Vec<String> = tondo::api::standard_modules()
        .into_iter()
        .filter(|module| module != "prelude" && tondo::api::example(module).is_none())
        .collect();
    assert!(missing.is_empty(), "these modules have no example at their head: {missing:?}");
}

/// The warnings of the standard library are dropped, so nobody would see them
/// come back: it has none, but those it accepts and says why.
#[test]
fn the_standard_library_has_no_warnings() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("std-warnings");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (modules, stderr, status) = tondo(&dir, &["api", "--list"]);
    assert_eq!(status, 0, "{stderr}");
    let names = modules.lines().filter_map(|line| line.split_whitespace().next());
    // Those of one system or architecture, as `std.os.linux`, from a file
    // of it.
    let mut files: HashMap<&str, String> = HashMap::new();
    for name in names.map(|name| name.trim_start_matches("std.")).filter(|n| !matches!(*n, "prelude" | "testing")) {
        let file = name
            .rsplit('.')
            .next()
            .filter(|last| matches!(*last, "linux" | "macos" | "x64" | "arm64"))
            .unwrap_or_default();
        files.entry(file).or_default().push_str(&format!("import std.{name}\n"));
    }
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"all\"\n").unwrap();
    for (system, imports) in &files {
        let (file, main) = match *system {
            "" => ("main.to".to_string(), "\nfn main() {}\n"),
            system => (format!("main_{system}.to"), ""),
        };
        std::fs::write(dir.join(file), format!("{imports}{main}")).unwrap();
    }
    let output = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["check", "--json"])
        .env("TONDO_STD_WARNINGS", "1")
        .current_dir(&dir)
        .output()
        .unwrap();
    let found: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let diagnostics = found["diagnostics"].as_array().unwrap();
    assert!(found["ok"] == true && diagnostics.len() > 10, "{found}");
    let own: Vec<_> = diagnostics.iter().filter(|d| d["file"].as_str().unwrap().starts_with("<std>")).collect();
    assert!(own.is_empty(), "{own:#?}");
}

/// What the body of a public function of the library needs of its type
/// parameters is written in its signature, as its API is read from the text
/// (language 16.13). An editor's analysis finds what is not.
#[test]
fn the_standard_library_writes_what_its_functions_need() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("std-needs");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let modules = tondo::api::standard_modules();
    let imported = modules.iter().filter(|name| !matches!(name.as_str(), "prelude" | "std.testing"));
    let here = |name: &&String| match name.rsplit('.').next() {
        Some(last @ ("linux" | "macos")) => last == std::env::consts::OS,
        Some("x64") => cfg!(target_arch = "x86_64"),
        Some("arm64") => cfg!(target_arch = "aarch64"),
        _ => true,
    };
    let imports: String = imported.filter(here).map(|name| format!("import {name}\n")).collect();
    std::fs::write(dir.join("all.to"), format!("{imports}\nfn main() {{}}\n")).unwrap();
    let analysis = tondo::driver::analyze_for_editor(&dir.join("all.to"), false, HashMap::new()).unwrap();
    assert!(!analysis.diags.has_errors(), "{}", analysis.diags.render(&analysis.sources));
    let index = analysis.index.as_ref().unwrap();
    let mut missing = Vec::new();
    let mut read = 0;
    for file in analysis.sources.files().filter(|file| file.logical.starts_with("<std>/")) {
        read += 1;
        let whole = tondo::source::Span::new(file.base, file.base + file.text.len() as u32);
        let written = tondo::api::render(&file.text, false);
        let needed = tondo::api::render(&index.bounded(file, whole), false);
        let lines = needed.lines().zip(written.lines()).filter(|(needed, written)| needed != written);
        missing.extend(lines.map(|(needed, _)| format!("{}: {needed}", file.logical)));
    }
    assert!(read > 50, "only {read} files of the library were read");
    assert!(missing.is_empty(), "these public functions do not write what they need:\n{}", missing.join("\n"));
}

/// What a body needs of `Send` and `Share` is part of a function's public
/// signature, written or not: `tondo api` shows it, and its `--diff` says
/// when a body starts to need it.
#[test]
fn what_a_body_needs_is_part_of_the_api() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("needs");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"kept\"\nversion = \"0.1.0\"\n").unwrap();
    let source = dir.join("src/kept.to");
    let before = "pub fn keep[T: ~Copy](x: T): T {\n    x\n}\n\nfn share[T: ~Copy + Share](x: T): T {\n    x\n}\n\n\
        pub fn later[T](x: T): fn(): T {\n    () => x\n}\n\nfn private[T: ~Copy](x: T): T {\n    share(x)\n}\n";
    std::fs::write(&source, before).unwrap();
    let git = |args: &[&str]| {
        let status = common::command("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(&dir)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
    };
    git(&["init", "--quiet"]);
    git(&["add", "-A"]);
    git(&["commit", "--quiet", "-m", "one"]);
    let (out, err, code) = tondo(&dir, &["api"]);
    assert_eq!((code, err.as_str()), (0, ""), "{out}");
    assert!(
        out.contains("pub fn later[T: Send](x: T): fn(): T") && out.contains("pub fn keep[T: ~Copy](x: T)"),
        "{out}"
    );
    // A file of the project, and what its module keeps to itself.
    let (out, _, _) = tondo(&dir, &["api", "src/kept.to", "--private"]);
    assert!(out.contains("fn private[T: ~Copy + Share](x: T): T"), "{out}");

    std::fs::write(&source, before.replacen("    x\n", "    private(x)\n", 1)).unwrap();
    let (out, err, code) = tondo(&dir, &["api", "--diff", "HEAD", "--json"]);
    assert_eq!((code, err.as_str()), (1, ""), "{out}");
    let found: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(found["changed"].as_array().unwrap().len(), 1, "{out}");
    assert_eq!(found["changed"][0]["was"], "pub fn keep[T: ~Copy](x: T): T", "{out}");
    assert_eq!(found["changed"][0]["is"], "pub fn keep[T: ~Copy + Share](x: T): T", "{out}");
    assert_eq!(found["changed"][0]["line"], 1, "{out}");
    // Said in words or found in the body, it is the same signature.
    let written = before.replace("later[T]", "later[T: Send]");
    std::fs::write(&source, written).unwrap();
    let (out, err, code) = tondo(&dir, &["api", "--diff", "HEAD"]);
    assert_eq!((code, err.as_str()), (0, ""), "{out}");

    // With an error, only what is written is compared, and it says so.
    std::fs::write(&source, format!("{before}\nfn wrong(): Int {{\n    true\n}}\n")).unwrap();
    let (out, err, code) = tondo(&dir, &["api", "--diff", "HEAD"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(err.contains("the project has errors"), "{err}");
    let (_, err, code) = tondo(&dir, &["api"]);
    assert_eq!(code, 0);
    assert!(err.contains("the program has errors"), "{err}");
}

/// The public API of the standard library, every declaration of every
/// module, as recorded in `tests/snapshots/std-api.txt`: a change to it, as
/// the refactoring's moves could make by mistake, shows here
/// (docs/refactor.md, phase 0.5). `TONDO_UPDATE_API=1` records it again, on
/// purpose.
#[test]
fn the_standard_api_is_as_recorded() {
    let dir = std::env::temp_dir();
    let (listed, _, _) = tondo(&dir, &["api", "--list", "--json"]);
    let listed: serde_json::Value = serde_json::from_str(&listed).unwrap();
    let mut text = String::new();
    for module in listed["modules"].as_array().unwrap().iter().filter_map(|m| m.as_str()) {
        if module != "prelude" && !module.starts_with("std.") {
            continue;
        }
        let (shown, stderr, status) = tondo(&dir, &["api", module, "--json"]);
        assert_eq!(status, 0, "{module}: {stderr}");
        let shown: serde_json::Value = serde_json::from_str(&shown).unwrap();
        let mut declarations: Vec<&str> =
            shown["declarations"].as_array().unwrap().iter().filter_map(|d| d["declaration"].as_str()).collect();
        declarations.sort();
        text.push_str(&format!("== {module}\n"));
        for declaration in declarations {
            text.push_str(declaration);
            text.push('\n');
        }
    }
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/snapshots/std-api.txt");
    if std::env::var_os("TONDO_UPDATE_API").is_some() {
        write(path, &text);
        return;
    }
    let recorded = std::fs::read_to_string(&path).unwrap_or_default();
    if recorded != text {
        let before: std::collections::BTreeSet<&str> = recorded.lines().collect();
        let after: std::collections::BTreeSet<&str> = text.lines().collect();
        let gone: Vec<&&str> = before.difference(&after).take(20).collect();
        let new: Vec<&&str> = after.difference(&before).take(20).collect();
        panic!(
            "the standard library's API changed; if on purpose, run with TONDO_UPDATE_API=1\ngone: {gone:#?}\nnew: {new:#?}"
        );
    }
}

/// `tondo api --diff` compares the API of each target the package runs on,
/// not of this machine's alone, and says of which ones a change is.
#[test]
fn the_api_is_compared_on_every_target() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("api-targets");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let write = |name: &str, text: &str| std::fs::write(dir.join(name), text).unwrap();
    write("tondo.toml", "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"0.1\"\n");
    write("src/watch.to", "pub fn every(): Int {\n    1\n}\n\npub fn all(): Int {\n    1\n}\n");
    for system in ["linux", "macos"] {
        let text = "pub fn name(): String {\n    \"SYSTEM\"\n}\n\npub fn gone(): Int {\n    1\n}\n";
        write(&format!("src/watch_{system}.to"), &text.replace("SYSTEM", system));
    }
    let git = |args: &[&str]| {
        let status = common::command("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(&dir)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
    };
    git(&["init", "--quiet"]);
    git(&["add", "-A"]);
    git(&["commit", "--quiet", "-m", "one"]);
    let (out, err, code) = tondo(&dir, &["api", "--diff", "HEAD"]);
    assert_eq!((code, err.as_str(), out.as_str()), (0, "", "the public API is as it was at HEAD\n"));
    // One change on every target, and one on each system alone.
    write("src/watch.to", "pub fn every(by: Int): Int {\n    by\n}\n\npub fn all(): Int {\n    1\n}\n");
    write("src/watch_linux.to", "pub fn name(): String {\n    \"linux\"\n}\n");
    write("src/watch_macos.to", "pub fn name(): Int {\n    1\n}\n\npub fn gone(): Int {\n    1\n}\n");
    let (out, err, code) = tondo(&dir, &["api", "--diff", "HEAD"]);
    assert_eq!((code, err.as_str()), (1, ""), "{out}");
    for said in [
        "removed app.gone on Linux\n",
        "changed app.every at src/watch.to:1\n",
        "changed app.name on macOS at src/watch_macos.to:1\n",
    ] {
        assert!(out.contains(said), "{said}{out}");
    }
    let (out, _, code) = tondo(&dir, &["api", "--diff", "HEAD", "--json"]);
    assert_eq!(code, 1, "{out}");
    let found: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!((found["removed"].as_array().unwrap().len(), &found["removed"][0]["targets"]), (1, &"Linux".into()));
    let changed = found["changed"].as_array().unwrap();
    let targets = |name: &str| &changed.iter().find(|change| change["name"] == name).unwrap()["targets"];
    assert_eq!(changed.len(), 2, "{out}");
    assert!(targets("app.every").is_null() && targets("app.name") == "macOS", "{out}");
    // A version whose files are all of one system runs on no other, though its
    // `tondo.toml` does not say so.
    std::fs::remove_file(dir.join("src/watch.to")).unwrap();
    std::fs::remove_file(dir.join("src/watch_macos.to")).unwrap();
    git(&["add", "-A"]);
    git(&["commit", "--quiet", "-m", "two"]);
    write("src/watch_macos.to", "pub fn name(): Int {\n    1\n}\n");
    let (out, err, code) = tondo(&dir, &["api", "--diff", "HEAD"]);
    assert_eq!((code, err.as_str(), out.as_str()), (0, "", "added app.name on macOS\n"));
    // A check for the targets that it has no file for says what to write.
    std::fs::remove_file(dir.join("src/watch_macos.to")).unwrap();
    let (_, err, code) = tondo(&dir, &["check"]);
    assert!(code != 0 && err.contains("has no source file for macOS"), "{err}");
    assert!(err.contains("say in tondo.toml what the package runs on, with `systems = [\"linux\"]`"), "{err}");
    // Files of two systems, each for one architecture, leave out a pair alone,
    // which nothing in tondo.toml says.
    std::fs::rename(dir.join("src/watch_linux.to"), dir.join("src/watch_linux_x64.to")).unwrap();
    write("src/watch_macos_arm64.to", "pub fn name(): Int {\n    1\n}\n");
    let (_, err, code) = tondo(&dir, &["check"]);
    assert!(code != 0 && err.contains("has no source file for") && !err.contains("tondo.toml"), "{err}");
}

/// Whether `name` and what a program declares under it is no matter of the
/// standard library's code (7.11): a program that declares, one time as
/// functions of each number of parameters and another as constants, every name
/// that the library writes for a parameter or a field, and as types every one
/// it writes for a type, compiles with every module imported.
#[test]
fn a_program_may_declare_any_name_the_library_uses() {
    fn sources(dir: &Path, text: &mut String) {
        for entry in std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().path()) {
            if entry.is_dir() {
                sources(&entry, text);
            } else if entry.extension().is_some_and(|e| e == "to") {
                text.push_str(&std::fs::read_to_string(&entry).unwrap());
            }
        }
    }
    let mut text = String::new();
    sources(&Path::new(env!("CARGO_MANIFEST_DIR")).join("std"), &mut text);
    let (mut values, mut types) = (std::collections::BTreeSet::new(), std::collections::BTreeSet::new());
    for line in text.lines().map(str::trim_start).filter(|line| !line.starts_with("//")) {
        for word in line.split_inclusive(|c: char| !c.is_alphanumeric() && c != '_') {
            let name = word.trim_end_matches(|c: char| !c.is_alphanumeric() && c != '_');
            if name.starts_with(|c: char| c.is_ascii_lowercase()) && word.ends_with(':') {
                values.insert(name);
            } else if name.starts_with(|c: char| c.is_ascii_uppercase()) {
                types.insert(name);
            }
        }
    }
    values.retain(|name| tondo::lexer::Kw::lookup(name).is_none());
    types.remove("Self");
    assert!(values.contains("next") && types.contains("Request"), "{values:?} {types:?}");

    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("library-names");
    let _ = std::fs::remove_dir_all(&dir);
    // What it says of a program, as JSON.
    let errors = |name: &str, program: &str| -> Vec<serde_json::Value> {
        let path = dir.join(name);
        write(path.clone(), program);
        let (stdout, stderr, _) = tondo(&dir, &["check", "--json", path.to_str().unwrap()]);
        let report: serde_json::Value =
            serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("{e}: {stdout}{stderr}"));
        let found = report["diagnostics"].as_array().unwrap().iter().filter(|d| d["severity"] == "error");
        found.cloned().collect()
    };
    // The lines a program may have: some it may not, as `assert`, or a module
    // of another system.
    let allowed = |name: &str, lines: &[String]| -> String {
        let found = errors(name, &(lines.concat() + "\nfn main() {}\n"));
        let refused: std::collections::HashSet<usize> =
            found.iter().map(|error| error["range"]["start"]["line"].as_u64().unwrap() as usize).collect();
        assert!(refused.len() * 4 < lines.len(), "{name}: {} refused", refused.len());
        lines.iter().enumerate().filter(|(line, _)| !refused.contains(line)).map(|(_, text)| text.as_str()).collect()
    };
    let modules = tondo::api::standard_modules();
    let modules = modules.iter().filter(|module| module.starts_with("std.") && *module != "std.testing");
    let imports: Vec<String> =
        modules.map(|module| format!("import {module} as the{}\n", module.replace('.', "_"))).collect();
    let imports = allowed("imports.to", &imports);
    let function = |count: usize| {
        let params = vec!["_: Int"; count].join(", ");
        move |name: &str| format!("fn {name}({params}): Int {{ {count} }}\n")
    };
    let kinds: Vec<(String, Vec<String>)> = (0..4)
        .map(|count| (format!("functions{count}"), values.iter().map(|name| function(count)(name)).collect()))
        .chain([
            ("constants".into(), values.iter().map(|name| format!("const {name}: Int = 1\n")).collect()),
            ("types".into(), types.iter().map(|name| format!("type {name} = {{ n: Int }}\n")).collect()),
        ])
        .collect();
    std::thread::scope(|scope| {
        for (kind, declarations) in &kinds {
            let (errors, allowed, imports) = (&errors, &allowed, &imports);
            scope.spawn(move || {
                let kept = allowed(&format!("{kind}_alone.to"), declarations);
                let found = errors(&format!("{kind}.to"), &format!("{imports}\n{kept}\nfn main() {{}}\n"));
                assert!(found.is_empty(), "{kind}: {found:#?}");
            });
        }
    });
}
