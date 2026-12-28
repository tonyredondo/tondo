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

/// Each change that the text of a declaration does not show, as it names a
/// type by its last name or not at all: one replacement in the files of a
/// library, with a program of another package that uses it, whether that
/// compiles after it, and what the comparison says.
#[test]
fn a_change_that_no_text_shows_breaks_who_no_longer_compiles() {
    use Said::{Breaks, Kept, Same};
    const HELD: &str = "pub type Config = {
    port: Int
    priv attempts: Int
}

type Within = { n: Int }

pub fn make(): Config {
    Config { port: 1, attempts: 1 }
}
";
    const BOX: &str = "pub type Box[T] = {
    port: Int
    priv inner: Array[Int]
}

pub fn make[T](x: T): Box[T] {
    Box[T] { port: 1, inner: [1] }
}
";
    const CIRCLES: [(&str, &str); 2] = [
        (
            "one/shapes/shapes.to",
            "pub type Circle = { r: Int }\n\npub annotation Mark = {\n    n: Int\n}\n\npub trait Shape {\n    fn sides(self): Int {\n        0\n    }\n}\n",
        ),
        (
            "two/shapes/shapes.to",
            "pub type Circle = { r: String }\n\npub annotation Mark = {\n    n: Int\n}\n\npub trait Shape {\n    fn sides(self): Int {\n        0\n    }\n}\n",
        ),
    ];
    const THING: &str = "pub type Thing = { n: Int }\n\npub fn Thing.go(self): Int {\n    1\n}\n";
    const GIVES: &str = "import lib.internal.things\n\npub fn thing(): things.Thing {\n    things.Thing { n: 1 }\n}\n";
    const Y: &str = "pub type Y = { n: Int }\n\n";
    const NAMED_FOR: &str = "impl WHAT {\n    fn name(self): Int {\n        1\n    }\n}\n\n";
    const ENCODE: &str = "impl serialization.Encode for Config {
    fn encode[S: serialization.Sink](self, out: S) {
        out.int(self.port)
    }
}

";
    const SHOWS: &str = r#"import std.meta

pub fn provide(request: meta.DeriveRequest): meta.DeriveResponse ! meta.Error {
    let target = request.target()
    var out = request.sourceBuilder()
    out.add(meta.code(r"impl $trait for $type { fn show(self): Int { 1 } }", [
        "trait": request.traitName(),
        "type": target.typeName(),
    ]))?
    out.finishDerive()
}
"#;
    const REQUIRES: &str = "pub trait A {\n    fn go(self): Int {\n        1\n    }\n}\n\npub trait B: A {\n    fn other(self): Int {\n        1\n    }\n}\n\ntype R = { n: Int }\n\nimpl A for R {}\n\nimpl B for R {}\n\npub fn make(): impl A {\n    R { n: 1 }\n}\n";
    const RULE: &str = "pub trait Rule {\n    fn rule(self): Int\n}\n\n";
    let two_impls = |one: &str, other: &str| {
        let brought =
            if one.contains("a.Circle") { "import lib.one.shapes as a\nimport lib.two.shapes as b\n\n" } else { "" };
        let types = "pub type Box[T] = { v: T }\n\npub type Pair[A, B] = { a: A, b: B }\n\n";
        let traits =
            "pub trait Named {\n    fn name(self): Int\n}\n\npub trait Codec[T] {\n    fn name(self): Int\n}\n\n";
        let impls = [one, other].map(|what| NAMED_FOR.replace("WHAT", what).replace("impl [", "impl[")).concat();
        format!("{brought}{Y}{types}{traits}{impls}")
    };
    let options = |text: &str| vec![("options/options.to", text.to_string())];
    let with = |text: &str| -> Vec<(&str, String)> {
        CIRCLES.iter().map(|(path, text)| (*path, text.to_string())).chain(options(text)).collect()
    };
    let given = |things: &str| {
        vec![("internal/things/things.to", things.to_string()), ("options/options.to", GIVES.to_string())]
    };
    let main = |body: &str| format!("fn main() {{\n    {body}\n}}\n");
    let ruled = |impls: &str| {
        let gives =
            format!("import lib.internal.things\n\npub fn go[T: things.Rule](x: T): Int {{\n    x.rule()\n}}\n\n{Y}");
        vec![("internal/things/things.to", format!("{RULE}{impls}")), ("options/options.to", gives)]
    };
    let rule = |what: &str| format!("impl{what} {{\n    fn rule(self): Int {{\n        1\n    }}\n}}\n\n");
    let need = |bound: &str| format!("fn need[T: {bound}](x: T) {{}}\n\nfn main() {{\n    need(options.make())\n}}\n");
    let own = |methods: &str| {
        format!("type Own = {{ n: Int }}\n\nimpl options.Named for Own {{\n{methods}}}\n\n{}", main("_ = Own { n: 1 }"))
    };
    let named = "    fn name(self): Int {\n        1\n    }\n";
    let function = "attempts: fn(): Int";
    // What takes it from the record, with what gives it a value.
    let taken = |ty: &str, value: &str| {
        vec![
            ("priv attempts: Int".into(), format!("priv attempts: {ty}")),
            ("attempts: 1".into(), format!("attempts: {value}")),
        ]
    };
    // A contract of plugins, with a type that it reaches and one that not.
    let crossing = |fields: &str| {
        options(&format!(
            "import std.plugin\n\ntype Within = {{ n: Int }}\n\npub type Part = {{\n    a: Int\n    {fields}\n}}\n\npub type Other = {{\n    a: Int\n    priv beside: Int = 0\n}}\n\npub type Note = {{ parts: Array[Part] }}\n\n@plugin.Contract\npub trait T {{\n    fn a(self, note: Note): Int ! plugin.Error\n}}\n"
        ))
    };
    let loads = || main("_ = options.TPlugin.load(\"a\")");
    let alias = |text: &str| options(&format!("alias Id = Int\n\n{text}"));
    let other = || vec![("alias Id = Int".into(), "alias Id = String".into())];
    let elsewhere = || vec![("import lib.one.shapes".into(), "import lib.two.shapes".into())];
    let same = |from: &str, to: &str| vec![(from.to_string(), to.to_string())];
    // A change, the library, what is replaced in it, who uses it, whether that
    // compiles after it, and what the comparison says.
    type Files = Vec<(&'static str, String)>;
    type Change = Vec<(String, String)>;
    let changes: Vec<(&str, Files, Change, String, bool, Said)> = vec![
        // What a private field takes from its record.
        (
            "equality",
            options(HELD),
            taken("fn(): Int", "() { 1 }"),
            main("_ = options.make() == options.make()"),
            false,
            Breaks,
        ),
        (
            "equality, by a type within",
            options(
                &HELD.replace("attempts: Int", "attempts: Within").replace("attempts: 1", "attempts: Within { n: 1 }"),
            ),
            vec![("{ n: Int }".into(), "{ n: fn(): Int }".into()), ("{ n: 1 }".into(), "{ n: () { 1 } }".into())],
            main("_ = options.make() == options.make()"),
            false,
            Breaks,
        ),
        ("a key", options(HELD), taken("Float", "1.0"), need("Key"), false, Breaks),
        (
            "the copy",
            options(&format!("{HELD}\nfn one(): Int {{\n    1\n}}\n")),
            taken("Join[Int]", "spawn one()"),
            main("let a = options.make()\n    let b = a\n    _ = a.port + b.port"),
            false,
            Breaks,
        ),
        ("what goes to a task", options(HELD), taken("Pointer[Int]?", "none"), need("Send"), false, Breaks),
        (
            "its text",
            options(HELD),
            taken("fn(): Int", "() { 1 }"),
            format!("import std.console\n\n{}", main("console.println(\"{options.make()}\")")),
            false,
            Breaks,
        ),
        (
            "what is written as JSON, which only who uses it does",
            options(HELD),
            taken("fn(): Int", "() { 1 }"),
            format!("import std.json\n\n{}", main("_ = json.encode(options.make())")),
            false,
            Breaks,
        ),
        (
            "a key of a generic type, where its type is one",
            options(&BOX.replace("Array[Int]", "T").replace("[1]", "x")),
            vec![("inner: T".into(), "inner: Array[T]".into()), ("inner: x".into(), "inner: [x]".into())],
            need("Key").replace("make()", "make(1)"),
            false,
            Breaks,
        ),
        (
            "equality of a generic type, of its type now",
            options(BOX),
            vec![("inner: Array[Int]".into(), "inner: Array[T]".into()), ("inner: [1]".into(), "inner: [x]".into())],
            format!(
                "type Own = {{ f: fn(): Int }}\n\n{}",
                main("let own = Own { f: () { 1 } }\n    _ = options.make(own) == options.make(own)")
            ),
            false,
            Breaks,
        ),
        ("nothing: a field as able as it was", options(HELD), taken("String", "\"a\""), need("Key"), true, Same),
        // What a name is of.
        (
            "an alias of a parameter",
            alias("pub fn go(id: Id): Int {\n    1\n}\n"),
            other(),
            main("_ = options.go(1)"),
            false,
            Breaks,
        ),
        (
            "an alias of an alias",
            alias("pub alias Name = Id\n"),
            other(),
            main("let n: options.Name = 1\n    _ = n"),
            false,
            Breaks,
        ),
        (
            "an alias of a field",
            alias("pub type R = { id: Id }\n"),
            other(),
            main("_ = options.R { id: 1 }"),
            false,
            Breaks,
        ),
        (
            "an alias of a case",
            alias("pub enum E {\n    A(Id)\n}\n"),
            other(),
            main("_ = options.E.A(1)"),
            false,
            Breaks,
        ),
        ("an alias of a newtype", alias("pub type W = Id\n"), other(), main("_ = options.W(1)"), false, Breaks),
        (
            "an alias of a trait's method",
            alias("pub trait Named {\n    fn name(self): Id\n}\n"),
            other(),
            own(named),
            false,
            Breaks,
        ),
        (
            "an alias of an implementation",
            alias(
                "pub trait Named {\n    fn name(self): Int\n}\n\nimpl Named for Id {\n    fn name(self): Int {\n        1\n    }\n}\n",
            ),
            other(),
            "fn need[T: options.Named](x: T) {}\n\nfn main() {\n    need(1)\n}\n".into(),
            false,
            Breaks,
        ),
        (
            "an alias of a bound",
            alias("pub fn go[C: Iterator[Id]](c: C): Int {\n    1\n}\n"),
            other(),
            format!(
                "type Own = {{ n: Int }}\n\nimpl Iterator[Int] for Own {{\n    fn next(mut self): Int? {{\n        none\n    }}\n}}\n\n{}",
                main("_ = options.go(Own { n: 1 })")
            ),
            false,
            Breaks,
        ),
        (
            "a type of another module",
            with("import lib.one.shapes\n\npub fn go(c: shapes.Circle): Int {\n    1\n}\n"),
            elsewhere(),
            format!("import lib.one.shapes\n\n{}", main("_ = options.go(shapes.Circle { r: 1 })")),
            false,
            Breaks,
        ),
        (
            "a public alias of a type of another module",
            with("import lib.one.shapes\n\npub alias Circle = shapes.Circle\n"),
            elsewhere(),
            main("_ = options.Circle { r: 1 }"),
            false,
            Breaks,
        ),
        (
            "a trait of another module, which one requires",
            with("import lib.one.shapes\n\npub trait Named: shapes.Shape {\n    fn name(self): Int\n}\n"),
            elsewhere(),
            format!("import lib.one.shapes\n\n{}\nimpl shapes.Shape for Own {{}}\n", own(named)),
            false,
            Breaks,
        ),
        (
            "what makes a trait an interface of C",
            options("import std.ffi\n\n@ffi.Interface\npub trait Named {\n    fn name(self): Int32\n}\n"),
            vec![("import std.ffi\n\n@ffi.Interface\n".into(), String::new())],
            format!(
                "import std.ffi\n\n@ffi.Interface\npub trait Own: options.Named {{\n    fn own(self): Int32\n}}\n\n{}",
                main("")
            ),
            false,
            Breaks,
        ),
        (
            "what makes a trait a plugin's contract",
            options(
                "import std.plugin\n\n@plugin.Contract\npub trait Named {\n    fn name(self): Int ! plugin.Error\n}\n",
            ),
            same("@plugin.Contract\n", ""),
            main("_ = options.NamedPlugin.load(\"a\")"),
            false,
            Breaks,
        ),
        // An `impl` is of what its names are of, whatever they read.
        (
            "one of two implementations of types of one name",
            with(&two_impls("Named for a.Circle", "Named for b.Circle")),
            same(&NAMED_FOR.replace("WHAT", "Named for a.Circle"), ""),
            format!(
                "import lib.one.shapes\n\nfn need[T: options.Named](x: T) {{}}\n\n{}",
                main("need(shapes.Circle { r: 1 })")
            ),
            false,
            Breaks,
        ),
        (
            "one of two implementations of traits of one name",
            with(&format!(
                "import lib.one.shapes as a\nimport lib.two.shapes as b\n\n{Y}impl a.Shape for Y {{}}\n\nimpl b.Shape for Y {{}}\n"
            )),
            same("impl a.Shape for Y {}\n\n", ""),
            format!(
                "import lib.one.shapes\n\nfn need[T: shapes.Shape](x: T) {{}}\n\n{}",
                main("need(options.Y { n: 1 })")
            ),
            false,
            Breaks,
        ),
        (
            "one of two implementations of a trait by its argument",
            with(&two_impls("Codec[a.Circle] for Y", "Codec[b.Circle] for Y")),
            same(&NAMED_FOR.replace("WHAT", "Codec[a.Circle] for Y"), ""),
            format!(
                "import lib.one.shapes\n\nfn need[T: options.Codec[shapes.Circle]](x: T) {{}}\n\n{}",
                main("need(options.Y { n: 1 })")
            ),
            false,
            Breaks,
        ),
        (
            "the name of an implementation's type parameter",
            options(&two_impls("[T: Display] Named for Box[T]", "Named for Y")),
            same("[T: Display] Named for Box[T]", "[U: Display] Named for Box[U]"),
            need("options.Named").replace("make()", "Box { v: 1 }"),
            true,
            Same,
        ),
        (
            "the order of an implementation's type parameters",
            options(&two_impls("[A: Display, B] Named for Pair[A, B]", "Named for Y")),
            same("[A: Display, B]", "[B, A: Display]"),
            need("options.Named").replace("make()", "Pair { a: 1, b: 2 }"),
            true,
            Same,
        ),
        (
            "an implementation for the same type by an alias",
            options(&format!("alias Id = Int\n\n{}", two_impls("Named for Int", "Named for Y"))),
            same("Named for Int", "Named for Id"),
            need("options.Named").replace("options.make()", "1"),
            true,
            Same,
        ),
        // A type that writes its own of what the compiler wrote for it.
        (
            "how a type is encoded",
            options(&format!("import std.serialization\n\n{HELD}")),
            same("pub fn make", &format!("{ENCODE}pub fn make")),
            format!("import std.json\n\n{}", main("_ = json.encode(options.make())")),
            true,
            Same,
        ),
        (
            "reflection, which no type loses",
            options(&format!(
                "import std.reflect\n\n{HELD}\nfn shown(): reflect.Value {{\n    reflect.valueOf(make())\n}}\n"
            )),
            vec![
                ("import std.reflect\n\n".into(), String::new()),
                ("\nfn shown(): reflect.Value {\n    reflect.valueOf(make())\n}\n".into(), String::new()),
            ],
            format!("import std.reflect\n\n{}", main("_ = reflect.valueOf(options.make())")),
            true,
            Same,
        ),
        (
            "an annotation by another name of its module",
            options("import std.validate\n\npub type A = {\n    @validate.Min(1)\n    n: Int\n}\n"),
            vec![
                ("import std.validate".into(), "import std.validate as v".into()),
                ("@validate.".into(), "@v.".into()),
            ],
            main("_ = options.A { n: 1 }"),
            true,
            Same,
        ),
        (
            "an annotation of the same name from another module",
            with("import lib.one.shapes\n\npub type A = {\n    @shapes.Mark(1)\n    n: Int\n}\n"),
            elsewhere(),
            main("_ = options.A { n: 1 }"),
            true,
            Breaks,
        ),
        (
            "a type that is secret now",
            options("pub type Id = { n: Int }\n"),
            same("pub type Id", "@secret\npub type Id"),
            format!(
                "context Trace = {{\n    @log\n    id: options.Id = options.Id {{ n: 1 }}\n}}\n\n{}",
                main("_ = Trace.id")
            ),
            false,
            Breaks,
        ),
        // What the compiler writes of a file, or finds in a body.
        (
            "a field of a message",
            vec![("options.proto", "syntax = \"proto3\";\n\nmessage User {\n  string name = 1;\n}\n".into())],
            same("string name", "int32 name"),
            main("_ = options.User { name: \"a\" }"),
            false,
            Breaks,
        ),
        // Another order, where it says nothing and where it does.
        ("the order of a record's fields", options("pub type R = {\n    a: Int\n    b: Int\n}\n"), same("a: Int\n    b: Int\n", "b: Int\n    a: Int\n"), main("_ = options.R { a: 1, b: 2 }"), true, Kept),
        ("the order of an enum's cases", options("pub enum E {\n    A\n    B\n}\n\npub fn make(): E {\n    E.A\n}\n"), same("A\n    B\n", "B\n    A\n"), main("_ = match options.make() {\n        A => 1\n        B => 2\n    }"), true, Kept),
        ("the order of a trait's methods", options("pub trait T {\n    fn a(self): Int\n    fn b(self): Int\n}\n"), same("fn a(self): Int\n    fn b(self): Int\n", "fn b(self): Int\n    fn a(self): Int\n"), "type Own = { n: Int }\n\nimpl options.T for Own {\n    fn a(self): Int {\n        1\n    }\n\n    fn b(self): Int {\n        1\n    }\n}\n\nfn main() {\n    _ = Own { n: 1 }.a()\n}\n".into(), true, Kept),
        ("the order of an annotation's fields", options("pub annotation Mark = {\n    a: Int = 1\n    b: String = \"\"\n}\n"), same("a: Int = 1\n    b: String = \"\"\n", "b: String = \"\"\n    a: Int = 1\n"), "type Own = {\n    @options.Mark(1)\n    n: Int\n}\n\nfn main() {\n    _ = Own { n: 1 }\n}\n".into(), false, Breaks),
        // Who uses these still compiles, and has another layout, another table
        // or another contract than what was compiled before.
        ("the order of the fields of a type of C", options("pub extern type R = {\n    a: Int32\n    b: Int32\n}\n"), same("a: Int32\n    b: Int32\n", "b: Int32\n    a: Int32\n"), main("_ = options.R { a: 1, b: 2 }"), true, Breaks),
        ("the order of the methods of an interface", options("import std.ffi\n\n@ffi.Interface(id: \"176FBED1-A55C-4796-98CA-A9DA0EF883E7\")\npub trait T: ffi.Unknown {\n    fn a(self): Int32\n    fn b(self): Int32\n}\n"), same("fn a(self): Int32\n    fn b(self): Int32\n", "fn b(self): Int32\n    fn a(self): Int32\n"), main("_ = 1"), true, Breaks),
        ("the order of the methods of a contract", options("import std.plugin\n\n@plugin.Contract\npub trait T {\n    fn a(self): Int ! plugin.Error\n    fn b(self): Int ! plugin.Error\n}\n"), same("fn a(self): Int ! plugin.Error\n    fn b(self): Int ! plugin.Error\n", "fn b(self): Int ! plugin.Error\n    fn a(self): Int ! plugin.Error\n"), main("_ = options.TPlugin.load(\"a\")"), true, Breaks),
        ("a private field that a contract reaches", crossing("priv attempts: Int = 0"), same("attempts: Int = 0", "attempts: String = \"\""), loads(), true, Breaks),
        ("the name of a private field that a contract reaches", crossing("priv attempts: Int = 0"), same("attempts", "inner"), loads(), true, Breaks),
        ("a private field that comes to what a contract reaches", crossing("b: Int = 0"), same("b: Int = 0", "b: Int = 0\n    priv attempts: Int = 0"), loads(), true, Breaks),
        ("the place of a private field that a contract reaches", crossing("b: Int = 0\n    priv attempts: Int = 0"), same("b: Int = 0\n    priv attempts: Int = 0", "priv attempts: Int = 0\n    b: Int = 0"), loads(), true, Breaks),
        ("a private type that a contract reaches", crossing("priv within: Within? = none"), same("n: Int }", "n: String }"), loads(), true, Breaks),
        ("a private field that no contract reaches", crossing("b: Int = 0"), same("priv beside: Int = 0", "priv beside: String = \"\""), loads(), true, Same),
        ("the order of the fields that a contract reaches", options("import std.plugin\n\npub type Part = {\n    a: Int\n    b: Int\n}\n\npub type Note = { within: Array[Part] }\n\n@plugin.Contract\npub trait T {\n    fn a(self, note: Note): Int ! plugin.Error\n}\n"), same("a: Int\n    b: Int\n", "b: Int\n    a: Int\n"), main("_ = options.TPlugin.load(\"a\")"), true, Breaks),
        // A bound that goes.
        ("a bound of a function", options("pub fn go[T: Display](x: T): Int {\n    1\n}\n"), same(": Display", ""), main("_ = options.go(1)"), true, Kept),
        ("a bound of a function that finds a type", options("pub fn first[I: Iterator[T], T](items: I): T? {\n    none\n}\n"), same(": Iterator[T]", ""), main("_ = options.first([1].iter())"), false, Breaks),
        ("a bound of a trait's method", options("pub trait T {\n    fn a[X: Display](self, x: X): Int\n}\n"), same(": Display", ""), "type Own = { n: Int }\n\nimpl options.T for Own {\n    fn a[X: Display](self, x: X): Int {\n        1\n    }\n}\n\nfn main() {\n    _ = Own { n: 1 }.a(1)\n}\n".into(), false, Breaks),
        // A result that promises more.
        ("an `impl` result of another trait too", options("pub trait A {\n    fn go(self): Int {\n        1\n    }\n}\n\npub trait B {\n    fn other(self): Int {\n        1\n    }\n}\n\ntype R = { n: Int }\n\nimpl A for R {}\n\nimpl B for R {}\n\npub fn make(): impl A {\n    R { n: 1 }\n}\n"), same("impl A {", "impl A + B {"), main("_ = options.make().go()"), true, Kept),
        ("an `impl` result of two traits with one method", options("pub trait A {\n    fn go(self): Int {\n        1\n    }\n}\n\npub trait B {\n    fn go(self): Int {\n        1\n    }\n}\n\ntype R = { n: Int }\n\nimpl A for R {}\n\nimpl B for R {}\n\npub fn make(): impl A {\n    R { n: 1 }\n}\n"), same("impl A {", "impl A + B {"), main("_ = options.make().go()"), false, Breaks),
        // A result has the traits it says, and not those that they require.
        (
            "an `impl` result of a trait that requires the other",
            options(REQUIRES),
            same("impl A {", "impl B {"),
            main("_ = options.make().go()"),
            false,
            Breaks,
        ),
        (
            "an `impl` result that loses a trait that the other requires",
            vec![("options/options.to", REQUIRES.replace("impl A {", "impl A + B {"))],
            same("impl A + B {", "impl B {"),
            main("_ = options.make().go()"),
            false,
            Breaks,
        ),
        (
            "a trait that is a contract now",
            options("import std.plugin\n\npub trait T {\n    fn a(self): Int ! plugin.Error\n}\n"),
            same("pub trait T", "@plugin.Contract\npub trait T"),
            main("_ = 1"),
            true,
            Kept,
        ),
        (
            "a trait that is a contract no more",
            options("import std.plugin\n\n@plugin.Contract\npub trait T {\n    fn a(self): Int ! plugin.Error\n}\n"),
            same("@plugin.Contract\n", ""),
            main("_ = options.TPlugin.load(\"a\")"),
            false,
            Breaks,
        ),
        (
            "an own `Display` that goes, of an instance whose part has none",
            options("pub type Box[T] = { v: T }\n\nimpl Display for Box[fn(): Int] {\n    fn display(self): String {\n        \"b\"\n    }\n}\n"),
            same("impl Display for Box[fn(): Int] {\n    fn display(self): String {\n        \"b\"\n    }\n}\n", ""),
            main("let f: fn(): Int = () { 1 }\n    _ = \"{options.Box { v: f }}\""),
            false,
            Breaks,
        ),
        (
            "an own `Display` that goes, with a bound that is no ability",
            options("pub trait Hid {\n    fn hid(self): Int {\n        1\n    }\n}\n\npub type Own = { f: fn(): Int }\n\nimpl Hid for Own {}\n\npub type Box[T] = { v: T }\n\nimpl[T: Hid] Display for Box[T] {\n    fn display(self): String {\n        \"b\"\n    }\n}\n"),
            same("impl[T: Hid] Display for Box[T] {\n    fn display(self): String {\n        \"b\"\n    }\n}\n", ""),
            main("_ = \"{options.Box { v: options.Own { f: () { 1 } } }}\""),
            false,
            Breaks,
        ),
        (
            "an own `Encode` that goes, of an instance whose part has none",
            options("import std.serialization\n\npub type Box[T] = { v: T }\n\nimpl serialization.Encode for Box[fn(): Int] {\n    fn encode[S: serialization.Sink](self, out: S) {\n        out.int(1)\n    }\n}\n"),
            same("impl serialization.Encode for Box[fn(): Int] {\n    fn encode[S: serialization.Sink](self, out: S) {\n        out.int(1)\n    }\n}\n", ""),
            format!("import std.json\n\n{}", main("let f: fn(): Int = () { 1 }\n    _ = json.encode(options.Box { v: f })")),
            false,
            Breaks,
        ),
        (
            "an own `Encode` for one instance",
            options(&format!("import std.serialization\n\n{BOX}")),
            vec![("pub fn make".into(), format!("{}pub fn make", ENCODE.replace("Config", "Box[Int]")))],
            format!("import std.json\n\n{}", main("_ = json.encode(options.make(\"a\"))")),
            false,
            Breaks,
        ),
        // What a type can do now, and could not.
        ("a private field gives `==`", options("pub type Config = {\n    port: Int\n    priv inner: fn(): Int\n}\n\npub fn make(): Config {\n    Config { port: 1, inner: () { 1 } }\n}\n"), vec![("fn(): Int\n}".into(), "Int\n}".into()), ("() { 1 }".into(), "1".into())], main("_ = options.make()"), true, Kept),
        // An implementation that goes.
        ("an own `Encode` that goes", options(&format!("import std.serialization\n\n{ENCODE}{HELD}")), same(ENCODE, ""), format!("import std.json\n\n{}", main("_ = json.encode(options.make())")), true, Kept),
        ("an own `Display` that goes", options("pub type C = { n: Int }\n\nimpl Display for C {\n    fn display(self): String {\n        \"c\"\n    }\n}\n"), same("impl Display for C {\n    fn display(self): String {\n        \"c\"\n    }\n}\n", ""), main("_ = \"{options.C { n: 1 }}\""), true, Kept),
        ("an own `Display` that goes, where the compiler writes none", options("pub type C = { n: Int, f: fn(): Int }\n\nimpl Display for C {\n    fn display(self): String {\n        \"c\"\n    }\n}\n"), same("impl Display for C {\n    fn display(self): String {\n        \"c\"\n    }\n}\n", ""), main("_ = \"{options.C { n: 1, f: () { 1 } }}\""), false, Breaks),
        ("an implementation of a private trait", options("trait Hid {\n    fn hid(self): Int\n}\n\npub type C = { n: Int }\n\nimpl Hid for C {\n    fn hid(self): Int {\n        1\n    }\n}\n\npub fn go(): Int {\n    C { n: 1 }.n\n}\n"), same("impl Hid for C {\n    fn hid(self): Int {\n        1\n    }\n}\n", ""), main("_ = options.C { n: 1 }.hid()"), false, Breaks),
        // A type of an `internal` module that a public signature gives out.
        (
            "a method of an internal type",
            given(THING),
            same("Thing.go(self)", "Thing.go(self, by: Int)"),
            main("_ = options.thing().go()"),
            false,
            Breaks,
        ),
        (
            "a method of an internal type goes",
            given(THING),
            same("pub fn Thing.go", "fn Thing.go"),
            main("_ = options.thing().go()"),
            false,
            Breaks,
        ),
        (
            "a field of an internal type",
            given(THING),
            vec![("n: Int", "m: Int"), ("n: 1", "m: 1")].into_iter().map(|(a, b)| (a.into(), b.into())).collect(),
            main("_ = options.thing().n"),
            false,
            Breaks,
        ),
        (
            "an implementation of an internal trait for a type of the language",
            ruled(&rule(" Rule for Int")),
            vec![(rule(" Rule for Int"), String::new())],
            main("_ = options.go(1)"),
            false,
            Breaks,
        ),
        (
            "an implementation of an internal trait for the arrays of what has it",
            ruled(&[rule(" Rule for Int"), rule("[T: Rule] Rule for Array[T]")].concat()),
            vec![(rule("[T: Rule] Rule for Array[T]"), String::new())],
            main("_ = options.go([1])"),
            false,
            Breaks,
        ),
        (
            "an internal type that another one gives",
            given(&format!(
                "{THING}\npub type Far = {{ far: Int }}\n\npub fn Thing.far(self): Far {{\n    Far {{ far: 1 }}\n}}\n"
            )),
            same("{ far: ", "{ away: "),
            main("_ = options.thing().far().far"),
            false,
            Breaks,
        ),
        (
            "an implementation for an internal type",
            given(&format!(
                "{THING}\npub trait Hid {{\n    fn hid(self): Int\n}}\n\nimpl Hid for Thing {{\n    fn hid(self): Int {{\n        1\n    }}\n}}\n"
            )),
            same("impl Hid for Thing {\n    fn hid(self): Int {\n        1\n    }\n}\n", ""),
            main("_ = options.thing().hid()"),
            false,
            Breaks,
        ),
        (
            "an internal type that nothing gives",
            given(&format!("{THING}\npub type Far = {{ far: Int }}\n")),
            same("far: Int", "away: String"),
            main("_ = options.thing().go()"),
            true,
            Same,
        ),
        // The same declaration, said in another way.
        (
            "the order of bounds",
            options("pub fn go[T: Display + Key](x: T): T {\n    x\n}\n"),
            same("Display + Key", "Key + Display"),
            main("_ = options.go(1)"),
            true,
            Same,
        ),
        (
            "the name of a type parameter",
            options("pub fn go[T](x: Array[T]): T? {\n    none\n}\n"),
            vec![("[T]".into(), "[U]".into()), ("T?".into(), "U?".into())],
            main("_ = options.go([1])"),
            true,
            Same,
        ),
        (
            "the same type by an alias",
            alias("pub fn go(x: Int): Int {\n    x\n}\n"),
            same("x: Int", "x: Id"),
            main("_ = options.go(1)"),
            true,
            Same,
        ),
        (
            "the order of errors",
            options(
                "pub type A = { a: Int }\n\npub type B = { b: Int }\n\npub fn go(x: Int): Int ! (A | B) {\n    x\n}\n",
            ),
            same("A | B", "B | A"),
            main("_ = options.go(1)"),
            true,
            Same,
        ),
    ];
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("api-unseen");
    let _ = std::fs::remove_dir_all(&root);
    let check =
        |at: usize, (what, before, change, consumer, compiles, said): &(&str, Files, Change, String, bool, Said)| {
            let (lib, app) = (root.join(format!("{at}/lib")), root.join(format!("{at}/app")));
            write(lib.join("tondo.toml"), "[package]\nname = \"lib\"\nversion = \"0.1.0\"\n");
            write(
                app.join("tondo.toml"),
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nlib = { path = \"../lib\" }\n",
            );
            write(app.join("src/main.to"), &format!("import lib.options\n{consumer}"));
            before.iter().for_each(|(path, text)| write(lib.join("src").join(path), text));
            let (out, err, code) = tondo(&app, &["check"]);
            assert_eq!(code, 0, "{what}, before: {out}{err}");
            commit(&lib);
            for (path, text) in before {
                let text = change.iter().fold(text.clone(), |text, (from, to)| text.replace(from, to));
                write(lib.join("src").join(path), &text);
            }
            let (out, err, code) = tondo(&lib, &["check"]);
            assert_eq!(code, 0, "{what}, the library: {out}{err}");
            let (out, err, code) = tondo(&app, &["check"]);
            assert_eq!(code == 0, *compiles, "{what}, after: {out}{err}");
            let (out, err, code) = tondo(&lib, &["api", "--diff", "HEAD", "--json"]);
            assert_eq!((code, err.as_str()), (i32::from(*said == Breaks), ""), "{what}: {out}");
            let found: serde_json::Value = serde_json::from_str(&out).unwrap_or_else(|_| panic!("{what}: {out}"));
            assert_eq!(found["breaks"], *said == Breaks, "{what}: {out}");
            let none = serde_json::json!([]);
            let changed = found["changed"].as_array().unwrap();
            assert!(changed.iter().all(|one| !one["why"].as_array().unwrap().is_empty()), "{what}: {out}");
            // An `impl` is what it is of: for another type, another one.
            assert_eq!(found["changed"] == none && found["removed"] == none, *said == Same, "{what}: {out}");
            assert!(*compiles || *said == Breaks, "{what}: who uses it no longer compiles");
            // Nothing of what is private (language 7.6).
            assert!(
                !["attempts", "Within", "inner", function].iter().any(|private| out.contains(private)),
                "{what}: {out}"
            );
        };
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
    // What it does not compare, it says. A name of nothing.
    let dir = root.join("nothing");
    write(dir.join("tondo.toml"), "[package]\nname = \"lib\"\nversion = \"0.1.0\"\n");
    write(dir.join("src/internal/things/things.to"), THING);
    write(dir.join("src/options/options.to"), GIVES);
    commit(&dir);
    write(
        dir.join("src/options/options.to"),
        &GIVES.replace("pub fn thing(): things.Thing", "pub fn thing(): things.Gone"),
    );
    let (out, err, _) = tondo(&dir, &["api", "--diff", "HEAD"]);
    assert!(err.contains("`lib.options.thing` names what is not there, so it was compared by its text"), "{out}{err}");
    // A `derive` for an `internal` type that a public function gives.
    let dir = root.join("derive");
    write(
        dir.join("show/tondo.toml"),
        "[package]\nname = \"show\"\nversion = \"0.1.0\"\n\n[derive]\nShow = \"derive/show.to\"\n",
    );
    write(dir.join("show/src/show/show.to"), "pub trait Show {\n    fn show(self): Int\n}\n");
    write(dir.join("show/derive/show.to"), SHOWS);
    write(
        dir.join("tondo.toml"),
        "[package]\nname = \"lib\"\nversion = \"0.1.0\"\n\n[dependencies]\nshow = { path = \"show\" }\n",
    );
    let things = format!("import show.show\n\n{THING}\npub fn keep[T: show.Show](x: T): T {{\n    x\n}}\n");
    write(dir.join("src/internal/things/things.to"), &format!("{things}\nderive show.Show for Thing\n"));
    write(dir.join("src/options/options.to"), GIVES);
    commit(&dir);
    write(dir.join("src/internal/things/things.to"), &things);
    let (out, err, code) = tondo(&dir, &["api", "--diff", "HEAD"]);
    assert_eq!((code, err.as_str()), (1, ""), "{out}");
    assert!(out.contains("removed lib.internal.things.show.Show for Thing"), "{out}");
    // A dependency that is another, where what is public names a type of it.
    let dir = root.join("dependency");
    write(dir.join("units/tondo.toml"), "[package]\nname = \"units\"\nversion = \"0.1.0\"\n");
    write(dir.join("units/src/length/length.to"), "pub type Meter = { n: Int }\n");
    write(
        dir.join("tondo.toml"),
        "[package]\nname = \"lib\"\nversion = \"0.1.0\"\n\n[dependencies]\nunits = { path = \"units\" }\n",
    );
    write(dir.join("src/options/options.to"), "import units.length\n\npub fn go(m: length.Meter): Int {\n    1\n}\n");
    commit(&dir);
    let (out, err, code) = tondo(&dir, &["api", "--diff", "HEAD"]);
    assert_eq!((code, err.as_str()), (0, ""), "{out}");
    write(dir.join("units/src/length/length.to"), "pub type Meter = { n: String }\n");
    let (out, err, code) = tondo(&dir, &["api", "--diff", "HEAD"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(
        err.contains("the dependency `units`, which is not as it was at HEAD: what changed in it was not compared"),
        "{err}"
    );
}

/// Each change says why it is one, as the text may read the same, and names
/// nothing private.
#[test]
fn a_change_says_why() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("api-why");
    let _ = std::fs::remove_dir_all(&dir);
    write(dir.join("tondo.toml"), "[package]\nname = \"lib\"\nversion = \"0.1.0\"\n");
    let module = dir.join("src/options/options.to");
    write(module.clone(), WHY.0);
    commit(&dir);
    write(module, WHY.1);
    let (out, err, code) = tondo(&dir, &["api", "--diff", "HEAD"]);
    assert_eq!((code, err.as_str()), (1, ""), "{out}");
    // What a result's trait gained is the trait's.
    assert!(!out.contains("lib.options.g "), "{out}");
    let why: Vec<&str> = out.lines().filter_map(|line| line.trim().strip_prefix("why ")).collect();
    assert_eq!(why, WHY.2, "{out}");
    // What crosses to a plugin, of its contract, though a private field took it.
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("api-why-contract");
    let _ = std::fs::remove_dir_all(&dir);
    write(dir.join("tondo.toml"), "[package]\nname = \"lib\"\nversion = \"0.1.0\"\n");
    let module = dir.join("src/options/options.to");
    let contract = "import std.plugin\n\npub type Part = {\n    a: Int\n    priv held: Int = 0\n}\n\n@plugin.Contract\npub trait T {\n    fn a(self, part: Part): Int ! plugin.Error\n}\n";
    write(module.clone(), contract);
    commit(&dir);
    write(module, &contract.replace("held: Int = 0", "held: String = \"\""));
    let (out, err, code) = tondo(&dir, &["api", "--diff", "HEAD"]);
    assert_eq!((code, err.as_str()), (1, ""), "{out}");
    assert!(out.starts_with("changed lib.options.T at src/options/options.to:9\n"), "{out}");
    let why = "    why what crosses to a plugin is another, and one built before is refused\n";
    assert!(out.ends_with(why) && out.matches("changed ").count() == 1, "{out}");
}

/// A module, another version of it, and why each declaration changed.
const WHY: (&str, &str, &[&str]) = (
    "alias Id = Int

pub type Bag[T] = {
    n: Int
    priv held: Array[Int]
}

pub type Config = {
    port: Int = 1
    @Mark(1)
    host: String
    priv inner: Int
}

pub annotation Mark = {
    n: Int
}

pub const Most: Int = 1

pub trait Named {
    fn name[X: Display](self, x: X): Int
    fn other(self): Int {
        1
    }
}

pub enum Way {
    Up(Int)
    Down
}

pub fn a(id: Id, by: Int = 1): Id {
    id
}

pub fn b[T](x: T): Int ! String {
    1
}

pub fn c(x: Array[Int]) {}

pub fn d[A: Display, B](f: fn(A): B, x: A): B {
    f(x)
}

pub fn e[A, B](x: A, y: B) {}

type Own = { n: Int }

impl Named for Own {
    fn name[X: Display](self, x: X): Int {
        1
    }
}

pub fn g(): impl Named {
    Own { n: 1 }
}
",
    "alias Id = String

pub type Bag[T] = {
    n: Int
    priv held: Array[T]
}

pub type Config = {
    host: String
    port: Int
    priv inner: fn(): Int
}

pub annotation Mark = {
    n: Int
}

pub const Most: Int = 2

pub trait Named {
    fn name[X](self, x: Array[X]): Int
    fn other(self): Int
    fn last(self): Int
}

pub enum Way {
    Up(String)
    Left
}

pub fn a(id: Id, by: Int = 2): Id {
    id
}

pub fn b[U: Key](x: U): Int {
    1
}

pub fn c(y: var Array[Int], z: Int) {}

pub fn d[B, A: Display](f: fn(A): B, x: A): B {
    f(x)
}

pub fn e[B: Key, A](x: B, y: A) {}

type Own = { n: Int }

impl Named for Own {
    fn name[X](self, x: Array[X]): Int {
        1
    }

    fn other(self): Int {
        1
    }

    fn last(self): Int {
        1
    }
}

pub fn g(): impl Named {
    Own { n: 1 }
}
",
    &[
        "a value written in it is another",
        "case `Down` is gone",
        "case `Left` is new",
        "value 1 of case `Up` was `Int` and is `String`",
        "parameter `id` was `Int` and is `String`",
        "the result was `Int` and is `String`",
        "a value written in it is another",
        "the result was `Int ! String` and is `Int`",
        "type parameter `T` must be `Key` now",
        "parameter `x` is `var` now",
        "the name of parameter 1 was `x` and is `y`",
        "parameter `z` is new",
        "the order of the type parameters is another",
        "type parameter `B` must be `Key` now",
        "method `last` is new",
        "parameter `x` of method `name` was `X` and is `Array[X]`",
        "type parameter `X` of method `name` need not be `Display`",
        "method `other` no longer has a body",
        "`Bag` needs `Copy` of `T` now to have `Copy`",
        "`Bag` needs `Display` of `T` now to have `Display`",
        "`Bag` needs `==` of `T` now to have `==`",
        "`Bag` needs `Send` of `T` now to have `Send`",
        "`Bag` needs `Share` of `T` now to have `Share`",
        "`Config` no longer has `Display`",
        "`Config` no longer has `==`",
        "`Config` no longer has `Key`",
        "`Config` no longer has `Decode`",
        "`Config` no longer has `Encode`",
        "field `host` no longer has the annotation `lib.options.Mark`",
        "field `port` no longer has a default",
        "the order of its fields is another",
    ],
);

/// Two packages of one name are numbered as they are found: a private
/// dependency that comes gives its number to neither a type nor a change.
#[test]
fn another_package_of_the_same_name_changes_no_type() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("api-packages");
    let _ = std::fs::remove_dir_all(&dir);
    for version in ["one", "two"] {
        let units = dir.join(version);
        write(units.join("tondo.toml"), "[package]\nname = \"units\"\nversion = \"0.1.0\"\n");
        write(
            units.join("src/length/length.to"),
            "pub type Meter = { n: Int }\n\npub annotation Of = {\n    s: String\n}\n",
        );
    }
    let lib = dir.join("lib");
    let manifest = |old: &str| {
        format!(
            "[package]\nname = \"lib\"\nversion = \"0.1.0\"\n\n[dependencies]\n{old}units = {{ path = \"../two\" }}\n"
        )
    };
    let go = "import units.length\n\npub fn go(m: length.Meter): Int {\n    m.n\n}\n\nimpl Display for Held {\n    fn display(self): String {\n        \"held\"\n    }\n}\n\npub type Held = {\n    @length.Of(\"units.count\")\n    @name(\"units.m\")\n    m: length.Meter\n}\n\npub enum Kept {\n    @length.Of(\"units.count\")\n    All\n}\n";
    write(lib.join("tondo.toml"), &manifest(""));
    write(lib.join("src/options/options.to"), go);
    commit(&dir);
    // It comes first, by its name here.
    write(lib.join("tondo.toml"), &manifest("before = { path = \"../one\" }\n"));
    write(lib.join("src/own/own.to"), "import before.length\n\nfn own(m: length.Meter): Int {\n    m.n\n}\n");
    let (out, err, code) = tondo(&lib, &["api", "--diff", "HEAD"]);
    assert_eq!((code, err.as_str(), out.as_str()), (0, "", "the public API is as it was at HEAD\n"));
    // The dependency's path goes to the other one, which has the same files.
    std::fs::remove_dir_all(lib.join("src/own")).unwrap();
    write(lib.join("tondo.toml"), &manifest("").replace("../two", "../one"));
    let (out, err, code) = tondo(&lib, &["api", "--diff", "HEAD"]);
    assert_eq!((code, out.as_str()), (0, "the public API is as it was at HEAD\n"), "{err}");
    assert!(err.contains("the dependency `units`, which is not as it was at HEAD"), "{err}");
    write(lib.join("tondo.toml"), &manifest("before = { path = \"../one\" }\n"));
    // A type that comes from the other one is another.
    write(lib.join("src/options/options.to"), &go.replace("import units.length", "import before.length"));
    let (out, err, code) = tondo(&lib, &["api", "--diff", "HEAD"]);
    assert_eq!((code, err.as_str()), (1, ""), "{out}");
    let changed = ["go", "Held", "Kept"].map(|name| format!("changed lib.options.{name} at "));
    assert!(changed.iter().all(|line| out.contains(line)), "{out}");
}

/// The version compared with is in a worktree of its own, which goes also when
/// a signal ends the comparison.
#[cfg(unix)]
#[test]
fn a_signal_leaves_no_worktree() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("api-signal");
    let _ = std::fs::remove_dir_all(&dir);
    let (lib, temporary) = (dir.join("lib"), dir.join("tmp"));
    std::fs::create_dir_all(&temporary).unwrap();
    write(lib.join("tondo.toml"), "[package]\nname = \"lib\"\nversion = \"0.1.0\"\n");
    write(lib.join("src/options/options.to"), "import std.http\n\npub fn go(request: http.Request): Int {\n    1\n}\n");
    commit(&lib);
    for signal in [libc::SIGINT, libc::SIGTERM] {
        let errors = common::Errors::of("tondo api");
        let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
        command.args(["api", "--diff", "HEAD"]).current_dir(&lib).env("TMPDIR", &temporary);
        command.stdout(std::process::Stdio::null()).stderr(errors.file());
        common::ends_by_signals(&mut command);
        let mut child = command.spawn().unwrap();
        // Git has written the project there: the comparison goes on.
        let there = |one: &std::fs::DirEntry| one.path().join("worktree/tondo.toml").exists();
        let made = || std::fs::read_dir(&temporary).unwrap().flatten().find(there);
        common::until("the worktree", made);
        assert_eq!(unsafe { libc::kill(child.id() as i32, signal) }, 0);
        let status = child.wait().unwrap();
        assert_eq!(std::os::unix::process::ExitStatusExt::signal(&status), Some(signal), "{status}");
        assert_eq!(std::fs::read_dir(&temporary).unwrap().count(), 0, "{signal}");
        let listed = common::command("git").args(["worktree", "list"]).current_dir(&lib).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&listed.stdout).lines().count(), 1, "{signal}");
    }
}

/// A body that starts to need a feature of the processor asks it of who calls
/// the function, and nothing written says so (toolchain 7.8).
#[test]
fn a_feature_that_a_body_needs_is_part_of_the_api() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("api-features");
    let _ = std::fs::remove_dir_all(&dir);
    write(dir.join("tondo.toml"), "[package]\nname = \"lib\"\nversion = \"0.1.0\"\narchitectures = [\"x64\"]\n");
    let source = |body: &str| {
        format!(
            "import std.cpu.x64\n\npub fn go(n: UInt): UInt {{\n    {body}\n}}\n\nfn spread(n: UInt): UInt {{\n    x64.depositBits(n, 0xF0)\n}}\n"
        )
    };
    write(dir.join("src/lib.to"), &source("n"));
    commit(&dir);
    write(dir.join("src/lib.to"), &source("spread(n)"));
    let (out, err, code) = tondo(&dir, &["api", "--diff", "HEAD"]);
    assert_eq!((code, err.as_str()), (1, ""), "{out}");
    assert!(out.starts_with("changed lib.go at src/lib.to:3\n"), "{out}");
    let guarded = "if cpu.has(cpu.Feature.Bmi2) {\n        return spread(n)\n    }\n    n";
    write(
        dir.join("src/lib.to"),
        &source(guarded).replace("import std.cpu.x64\n", "import std.cpu\nimport std.cpu.x64\n"),
    );
    let (out, err, code) = tondo(&dir, &["api", "--diff", "HEAD"]);
    assert_eq!((code, err.as_str()), (0, ""), "{out}");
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

/// A call that found its method in one trait and finds it in two is E1004: an
/// `impl` that comes, or what lets a type have another's, breaks who makes the
/// call. The compiler answers here too, and what breaks nobody is not said to.
#[test]
fn an_implementation_breaks_a_call_that_it_makes_ambiguous() {
    let gives = |name: &str, method: &str| {
        format!("pub trait {name} {{\n    fn {method}(self): Int {{\n        1\n    }}\n}}\n\n")
    };
    let ab = format!("{}{}", gives("A", "go"), gives("B", "go"));
    let c = "pub type C = { n: Int }\n\n";
    let boxed = "pub type Box[T] = { v: T }\n\n";
    let show = gives("Show", "show");
    let hid = gives("Hid", "go").replacen("pub ", "", 1);
    let bodies = "pub trait A {\n    fn go(self): Int\n}\n\npub trait B {\n    fn go(self): Int\n}\n\n";
    let body = |of: &str| format!("impl {of} for C {{\n    fn go(self): Int {{\n        1\n    }}\n}}\n");
    let without = "pub trait B {\n    fn go(): Int {\n        1\n    }\n}\n\n";
    let pile = "pub trait Pile[T] {\n    fn top(self, x: T): Int {\n        1\n    }\n}\n\n";
    let held = "pub type G = {\n    n: Int\n    priv f: (fn(): Int)? = none\n}\n\nimpl A for G {}\n";
    let (go, on_box, on_one) = ("options.C { n: 1 }.go()", "options.Box { v: 1 }.go()", "1.go()");
    let read = "options.C { n: 1 }.n";
    // What the change is, the library before it, what is written anew in it,
    // a call, whether it compiles before and after, what is at fault, and the
    // traits that the call finds.
    type Case<'a> = (&'a str, String, (&'a str, String), &'a str, (bool, bool), &'a str, &'a str);
    let new = |text: &str| ("", text.to_string());
    let (broken, fine, never) = ((true, false), (true, true), (false, false));
    let two = "`lib.options.A` and in `lib.options.B`";
    let url = "import std.url\n\npub fn made(): url.Url {\n    url.parse(\"http://a.b/\") ?? panic(\"no\")\n}\n";
    let things = "import dep.things\n\npub fn made(): things.X {\n    things.X { n: 1 }\n}\n";
    let shown = "`Display` and in `lib.options.A`";
    let hidden = "`lib.options.A` and in `lib.options.Hid`";
    let theirs = "`dep.things.D` and in `lib.options.B`";
    let cases: Vec<Case> = vec![
        (
            "a default method",
            format!("{ab}{c}impl A for C {{}}\n"),
            new("impl B for C {}\n"),
            go,
            broken,
            "B for C",
            two,
        ),
        ("a method with no body", format!("{bodies}{c}{}", body("A")), new(&body("B")), go, broken, "B for C", two),
        (
            "a private trait comes",
            format!("{}{hid}{c}impl A for C {{}}\n", gives("A", "go")),
            new("impl Hid for C {}\n"),
            go,
            broken,
            "Hid for C",
            "`lib.options.A` and in `lib.options.Hid`",
        ),
        (
            "a private trait was there",
            format!("{}{hid}{c}impl Hid for C {{}}\n", gives("B", "go")),
            new("impl B for C {}\n"),
            go,
            broken,
            "B for C",
            "`lib.options.B` and in `lib.options.Hid`",
        ),
        (
            "a trait of the language",
            format!("{}{}", gives("A", "display"), "pub type C = { n: Int, f: fn(): Int }\n\nimpl A for C {}\n"),
            new("impl Display for C {\n    fn display(self): String {\n        \"c\"\n    }\n}\n"),
            "options.C { n: 1, f: (): Int { 1 } }.display()",
            broken,
            "Display for C",
            "`Display` and in `lib.options.A`",
        ),
        (
            "other arguments of the trait",
            format!("{pile}{c}impl Pile[Int] for C {{}}\n"),
            new("impl Pile[String] for C {}\n"),
            "options.C { n: 1 }.top(1)",
            broken,
            "Pile[String] for C",
            "`lib.options.Pile[Int]` and in `lib.options.Pile[String]`",
        ),
        (
            "a type of the language",
            format!("{ab}impl A for Int {{}}\n"),
            new("impl B for Int {}\n"),
            on_one,
            broken,
            "B for Int",
            two,
        ),
        (
            "every instance of a type",
            format!("{ab}{boxed}impl[T] A for Box[T] {{}}\n"),
            new("impl[T] B for Box[T] {}\n"),
            on_box,
            broken,
            "B for Box[T]",
            two,
        ),
        (
            "one instance was there",
            format!("{ab}{boxed}impl A for Box[Int] {{}}\n"),
            new("impl[T] B for Box[T] {}\n"),
            on_box,
            broken,
            "B for Box[T]",
            two,
        ),
        (
            "one instance comes",
            format!("{ab}{boxed}impl[T] A for Box[T] {{}}\n"),
            new("impl B for Box[Int] {}\n"),
            on_box,
            broken,
            "B for Box[Int]",
            two,
        ),
        (
            "two that ask other things",
            format!("{ab}{boxed}impl[T: Display] A for Box[T] {{}}\n"),
            new("impl[T: Key] B for Box[T] {}\n"),
            on_box,
            broken,
            "B for Box[T]",
            two,
        ),
        (
            "two that meet in one type",
            format!("{ab}impl[T] A for (T, Int) {{}}\n"),
            new("impl[T] B for (Int, T) {}\n"),
            "(1, 2).go()",
            broken,
            "B for (Int, T)",
            two,
        ),
        (
            "one for all comes",
            format!("{ab}{c}impl A for C {{}}\n"),
            new("impl[T] B for T {}\n"),
            go,
            broken,
            "B for T",
            two,
        ),
        (
            "one for all was there",
            format!("{ab}{c}impl[T] A for T {{}}\n"),
            new("impl B for C {}\n"),
            go,
            broken,
            "B for C",
            two,
        ),
        (
            "two for all",
            format!("{ab}impl[T] A for T {{}}\n"),
            new("impl[T] B for T {}\n"),
            on_one,
            broken,
            "B for T",
            two,
        ),
        // What gives the method was there, and the type did not have it.
        (
            "what another asks for",
            format!("{ab}{show}{c}impl A for C {{}}\n\nimpl[T: Show] B for T {{}}\n"),
            new("impl Show for C {}\n"),
            go,
            broken,
            "Show for C",
            two,
        ),
        (
            "what another asks for, within a type",
            format!("{ab}{show}{c}{boxed}impl[T] A for Box[T] {{}}\n\nimpl[T: Show] B for Box[T] {{}}\n"),
            new("impl Show for C {}\n"),
            "options.Box { v: options.C { n: 1 } }.go()",
            broken,
            "Show for C",
            two,
        ),
        (
            "what another asks for, of the language",
            format!("{ab}{show}{boxed}impl[T] A for Box[T] {{}}\n\nimpl[T: Show] B for Box[T] {{}}\n"),
            new("impl Show for Int {}\n"),
            on_box,
            broken,
            "Show for Int",
            two,
        ),
        (
            "what the compiler writes",
            format!("{}{held}", gives("A", "display")),
            ("    priv f: (fn(): Int)? = none\n", String::new()),
            "options.G { n: 1 }.display()",
            broken,
            "G",
            "`Display` and in `lib.options.A`",
        ),
        (
            "a private trait gains the method",
            format!("{}{}{c}impl A for C {{}}\n\nimpl Hid for C {{}}\n", gives("A", "go"), hid.replace("go", "no")),
            ("fn no(", "fn go(".into()),
            go,
            broken,
            "Hid for C",
            "`lib.options.A` and in `lib.options.Hid`",
        ),
        // What another package or the language gives, on a type that the old
        // version had no reason to look at; and a bound or a trait that is
        // another.
        (
            "the standard library's",
            format!("{url}\n{}", gives("A", "display")),
            new("impl A for url.Url {}\n"),
            "options.made().display()",
            broken,
            "A for url.Url",
            shown,
        ),
        (
            "a dependency's",
            format!("{things}\n{}", gives("B", "go")),
            new("impl B for Int {}\n"),
            on_one,
            broken,
            "B for Int",
            theirs,
        ),
        (
            "a dependency's, for every type",
            format!("{things}\n{}", gives("B", "on")),
            new("impl B for things.X {}\n"),
            "options.made().on()",
            broken,
            "B for things.X",
            "`dep.things.E` and in `lib.options.B`",
        ),
        (
            "the language's, for every type",
            gives("A", "display"),
            new("impl[T] A for T {}\n"),
            "1.display()",
            broken,
            "A for T",
            shown,
        ),
        (
            "the language's, for every instance",
            format!("{}{boxed}", gives("A", "display")),
            new("impl[T] A for Box[T] {}\n"),
            "options.Box { v: 1 }.display()",
            broken,
            "A for Box[T]",
            shown,
        ),
        (
            "a type of theirs has the other",
            ab.clone(),
            new("impl[T] B for T {}\n"),
            "Mine { n: 1 }.go()",
            broken,
            "B for T",
            two,
        ),
        (
            "a type of theirs has what it asks",
            format!("{ab}{show}"),
            new("impl[T: Show] B for T {}\n"),
            "Mine { n: 1 }.go()",
            broken,
            "B for T",
            two,
        ),
        (
            "it asks less",
            format!("{ab}{show}impl A for Int {{}}\n\nimpl[T: Show] B for T {{}}\n"),
            ("impl[T: Show]", "impl[T]".into()),
            on_one,
            broken,
            "B for T",
            two,
        ),
        (
            "it asks less, for every instance",
            format!("{ab}{show}{boxed}impl[T] A for Box[T] {{}}\n\nimpl[T: Show] B for Box[T] {{}}\n"),
            ("impl[T: Show]", "impl[T]".into()),
            on_box,
            broken,
            "B for Box[T]",
            two,
        ),
        (
            "a private trait gains it, of the language",
            format!("{}{}impl A for Int {{}}\n\nimpl Hid for Int {{}}\n", gives("A", "go"), hid.replace("go", "no")),
            ("fn no(", "fn go(".into()),
            on_one,
            broken,
            "Hid for Int",
            "`lib.options.A` and in `lib.options.Hid`",
        ),
        (
            "a public trait gains it",
            format!("{}{}impl A for Int {{}}\n\nimpl B for Int {{}}\n", gives("A", "go"), gives("B", "no")),
            ("fn no(", "fn go(".into()),
            on_one,
            broken,
            "B",
            two,
        ),
        // A type that only the new version looks at, and what the old one had
        // there: an `impl` that gives no call anything, and a trait that had
        // no such method.
        (
            "a trait with no methods",
            format!("{ab}pub trait Mark {{}}\n\n{c}{boxed}impl Mark for C {{}}\n\nimpl[T: Mark] A for Box[T] {{}}\n"),
            new("impl B for Box[C] {}\n"),
            "options.Box { v: options.C { n: 1 } }.go()",
            broken,
            "B for Box[C]",
            two,
        ),
        (
            "a trait whose method the type hides",
            format!(
                "{ab}{show}{c}{boxed}pub fn C.show(self): Int {{\n    0\n}}\n\nimpl Show for C {{}}\n\nimpl[T: Show] A for Box[T] {{}}\n"
            ),
            new("impl B for Box[C] {}\n"),
            "options.Box { v: options.C { n: 1 } }.go()",
            broken,
            "B for Box[C]",
            two,
        ),
        (
            "a private trait gains it, where two meet",
            format!(
                "{}{}impl[T] A for (T, Int) {{}}\n\nimpl[T] Hid for (Int, T) {{}}\n",
                gives("A", "go"),
                hid.replace("go", "no")
            ),
            ("fn no(", "fn go(".into()),
            "(1, 2).go()",
            broken,
            "Hid for (Int, T)",
            hidden,
        ),
        (
            "a private trait gains it, on a type of theirs",
            format!("{}{}impl[T] Hid for T {{}}\n", gives("A", "go"), hid.replace("go", "no")),
            ("fn no(", "fn go(".into()),
            "Mine { n: 1 }.go()",
            broken,
            "Hid for T",
            hidden,
        ),
        (
            "a private trait gains what the language gives",
            format!("{}impl[T] Hid for T {{}}\n", hid.replace("go", "no")),
            ("fn no(", "fn display(".into()),
            "1.display()",
            broken,
            "Hid for T",
            "`Display` and in `lib.options.Hid`",
        ),
        // Nobody's call is another.
        ("no trait gave it", format!("{ab}{c}"), new("impl B for C {}\n"), read, fine, "", ""),
        (
            "the type's own method goes first",
            format!("{ab}{c}pub fn C.go(self): Int {{\n    0\n}}\n\nimpl A for C {{}}\n"),
            new("impl B for C {}\n"),
            go,
            fine,
            "",
            "",
        ),
        (
            "the type's own method is private",
            format!("{ab}{c}fn C.go(self): Int {{\n    0\n}}\n\nimpl A for C {{}}\n"),
            new("impl B for C {}\n"),
            go,
            never,
            "",
            "",
        ),
        (
            "it was ambiguous",
            format!("{ab}{}{c}impl A for C {{}}\n\nimpl B for C {{}}\n", gives("D", "go")),
            new("impl D for C {}\n"),
            go,
            never,
            "",
            "",
        ),
        (
            "two instances",
            format!("{ab}{boxed}impl A for Box[Int] {{}}\n"),
            new("impl B for Box[String] {}\n"),
            on_box,
            fine,
            "",
            "",
        ),
        (
            "a bound that the type lacks",
            format!("{ab}{show}{boxed}impl A for Box[Int] {{}}\n"),
            new("impl[T: Show] B for Box[T] {}\n"),
            on_box,
            fine,
            "",
            "",
        ),
        (
            "a private type",
            format!("{hid}{c}type P = {{ n: Int }}\n\nimpl Hid for P {{}}\n"),
            new(&format!("{}impl[T] B for T {{}}\n", gives("B", "go"))),
            read,
            fine,
            "",
            "",
        ),
        (
            "a type that is new",
            format!("{ab}impl[T] B for T {{}}\n"),
            new("pub type C = { n: Int }\n\nimpl A for C {}\n"),
            on_one,
            fine,
            "",
            "",
        ),
        ("both are new", format!("{ab}{c}"), new("impl A for C {}\n\nimpl B for C {}\n"), read, fine, "", ""),
        (
            "no value called it",
            format!("{}{without}{c}impl B for C {{}}\n", gives("A", "go")),
            new("impl A for C {}\n"),
            go,
            never,
            "",
            "",
        ),
        (
            "a wait of tasks is the language's",
            format!("{}{}impl A for Array[Join[Int]] {{}}\n", gives("A", "wait"), gives("B", "wait")),
            new("impl B for Array[Join[Int]] {}\n"),
            "[spawn one()].wait()",
            fine,
            "",
            "",
        ),
        (
            "a number's own",
            format!("{}{}impl A for Int {{}}\n", gives("A", "abs"), gives("B", "abs")),
            new("impl B for Int {}\n"),
            "1.abs()",
            fine,
            "",
            "",
        ),
        (
            "an array's own",
            format!("{}{}impl[T] A for Array[T] {{}}\n", gives("A", "length"), gives("B", "length")),
            new("impl[T] B for Array[T] {}\n"),
            "[1].length()",
            fine,
            "",
            "",
        ),
        (
            "one of `Iterator`'s",
            format!(
                "{}{}{c}impl Iterator[Int] for C {{\n    fn next(mut self): Int? {{\n        none\n    }}\n}}\n\nimpl A for C {{}}\n",
                gives("A", "count"),
                gives("B", "count")
            ),
            new("impl B for C {}\n"),
            "options.C { n: 1 }.count()",
            fine,
            "",
            "",
        ),
    ];
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("api-ambiguous");
    let _ = std::fs::remove_dir_all(&root);
    let given = "impl D for Int {}\n\nimpl[T] E for T {}\n\npub type X = { n: Int }\n";
    let things = format!("{}{}{given}", gives("D", "go"), gives("E", "on"));
    let check = |at: usize, (what, before, (from, to), call, compiles, fault, traits): &Case| {
        let (lib, app) = (root.join(format!("{at}/lib")), root.join(format!("{at}/app")));
        let dep = root.join(format!("{at}/dep"));
        write(dep.join("tondo.toml"), "[package]\nname = \"dep\"\nversion = \"0.1.0\"\n");
        write(dep.join("src/things/things.to"), &things);
        // What is declared is loaded, imported or not.
        let needs = if before.contains("dep.things") { "\n[dependencies]\ndep = { path = \"../dep\" }\n" } else { "" };
        write(lib.join("tondo.toml"), &format!("[package]\nname = \"lib\"\nversion = \"0.1.0\"\n{needs}"));
        write(
            app.join("tondo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nlib = { path = \"../lib\" }\n",
        );
        // A type of theirs, and tasks, for the calls that ask for them.
        let mut own = String::new();
        if call.contains("Mine") {
            own.push_str("type Mine = { n: Int }\n\nimpl options.A for Mine {}\n\n");
            if before.contains("trait Show") {
                own.push_str("impl options.Show for Mine {}\n\n");
            }
        }
        if call.contains("one()") {
            own.push_str("fn one(): Int {\n    1\n}\n\n");
        }
        write(app.join("src/main.to"), &format!("import lib.options\n\n{own}fn main() {{\n    _ = {call}\n}}\n"));
        let source = lib.join("src/options/options.to");
        write(source.clone(), before);
        let compiled = || {
            let (out, err, code) = tondo(&app, &["check"]);
            (code == 0, out + &err)
        };
        let (ok, said) = compiled();
        assert_eq!(ok, compiles.0, "{what}, before: {said}");
        commit(&root.join(at.to_string()));
        write(source, &if from.is_empty() { format!("{before}\n{to}") } else { before.replacen(from, to, 1) });
        let (out, err, code) = tondo(&lib, &["check"]);
        assert_eq!(code, 0, "{what}, the library: {out}{err}");
        let (ok, said) = compiled();
        assert_eq!(ok, compiles.1, "{what}, after: {said}");
        assert!(ok || !compiles.0 || said.contains("E1004"), "{what}: {said}");
        let (out, err, code) = tondo(&lib, &["api", "--diff", "HEAD", "--json"]);
        let found: serde_json::Value = serde_json::from_str(&out).unwrap_or_else(|_| panic!("{what}: {out}"));
        let broke = compiles.0 && !compiles.1;
        assert_eq!((code, err.as_str(), &found["breaks"]), (i32::from(broke), "", &broke.into()), "{what}: {out}");
        let all = ["added", "changed"].into_iter().flat_map(|kind| found[kind].as_array().unwrap());
        let said: Vec<(&str, &str)> = all
            .flat_map(|one| {
                let whys = one["why"].as_array().unwrap().iter().filter_map(|why| why.as_str());
                whys.filter(|why| why.starts_with("a call of ")).map(|why| (one["name"].as_str().unwrap(), why))
            })
            .collect();
        if !broke {
            assert!(said.is_empty(), "{what}: {said:?}");
            return;
        }
        let [(name, why)] = said.as_slice() else { panic!("{what}: {said:?} of {out}") };
        assert_eq!(*name, format!("lib.options.{fault}"), "{what}");
        let method = call.rsplit('.').next().unwrap().split('(').next().unwrap();
        assert!(why.starts_with(&format!("a call of `{method}` on `")), "{what}: {why}");
        assert!(why.ends_with(&format!(" finds it in {traits}, and must say which")), "{what}: {why}");
    };
    std::thread::scope(|scope| {
        for part in 0..4 {
            let (cases, check) = (&cases, &check);
            scope.spawn(move || {
                for (at, case) in cases.iter().enumerate().filter(|(at, _)| at % 4 == part) {
                    check(at, case);
                }
            });
        }
    });
    // As a person reads it.
    let lib = root.join("0/lib");
    let (out, err, code) = tondo(&lib, &["api", "--diff", "HEAD"]);
    let said = format!(
        "added lib.options.B for C, and who uses it may no longer compile\n    why a call of `go` on `C` finds it in {two}, and must say which\n"
    );
    assert_eq!((code, err.as_str(), out), (1, "", said));
}

/// An `impl` for every type overlaps the one that others have for a type of
/// theirs, E1111, of a trait that was there and that they can implement. The
/// compiler answers here too.
#[test]
fn an_implementation_for_every_type_breaks_who_has_one() {
    let b = "pub trait B {\n    fn go(self): Int {\n        1\n    }\n}\n\n";
    let show = "pub trait Show {\n    fn show(self): Int {\n        1\n    }\n}\n\n";
    let pile = "pub trait Pile[T] {\n    fn top(self, x: T): Int {\n        1\n    }\n}\n\n";
    let sealed =
        "import lib.internal.seal\n\npub trait B: seal.Sealed {\n    fn go(self): Int {\n        1\n    }\n}\n\n";
    let of_b = "impl options.B for Mine {}\n";
    // What the change is, the library before it, what comes, what is written
    // for a type of theirs, whether that compiles before and after, and the
    // trait that the `impl` overlaps one of.
    let cases = [
        ("of any type", b.to_string(), "impl[T] B for T {}\n", of_b, (true, false), Some("lib.options.B")),
        (
            "of what has another trait",
            format!("{b}{show}"),
            "impl[T: Show] B for T {}\n",
            of_b,
            (true, false),
            Some("lib.options.B"),
        ),
        (
            "with one argument of the trait",
            pile.to_string(),
            "impl[T] Pile[Int] for T {}\n",
            "impl options.Pile[Int] for Mine {}\n",
            (true, false),
            Some("lib.options.Pile[Int]"),
        ),
        (
            "with any argument of the trait",
            pile.to_string(),
            "impl[Item, Of] Pile[Item] for Of {}\n",
            "impl options.Pile[Int] for Mine {}\n",
            (true, false),
            Some("lib.options.Pile[Item]"),
        ),
        (
            "of a trait that requires what every type has",
            sealed.to_string(),
            "impl[T: seal.Sealed] B for T {}\n",
            of_b,
            (true, false),
            Some("lib.options.B"),
        ),
        (
            "of a trait that requires, with an argument, what every type has with any",
            sealed.replace("seal.Sealed", "seal.Sealed[Int]"),
            "impl[T: seal.Sealed[Int]] B for T {}\n",
            of_b,
            (true, false),
            Some("lib.options.B"),
        ),
        ("of an array", b.to_string(), "impl[T] B for Array[T] {}\n", of_b, (true, true), None),
        ("of a trait that is new", String::new(), "pub trait B {}\n\nimpl[T] B for T {}\n", "", (true, true), None),
        ("of a private trait", b.replace("pub ", ""), "impl[T] B for T {}\n", "", (true, true), None),
        ("that they cannot have", sealed.to_string(), "impl[T: seal.Sealed] B for T {}\n", of_b, (false, false), None),
    ];
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("api-every");
    let _ = std::fs::remove_dir_all(&root);
    for (at, (what, before, comes, theirs, compiles, of)) in cases.iter().enumerate() {
        let (lib, app) = (root.join(format!("{at}/lib")), root.join(format!("{at}/app")));
        write(lib.join("tondo.toml"), "[package]\nname = \"lib\"\nversion = \"0.1.0\"\n");
        let seal = match *what {
            _ if before.contains("Sealed[Int]") => "pub trait Sealed[Of] {}\n\nimpl[U, T] Sealed[U] for T {}\n",
            what if what.ends_with("every type has") => "pub trait Sealed {}\n\nimpl[T] Sealed for T {}\n",
            _ => "pub trait Sealed {}\n",
        };
        write(lib.join("src/internal/seal/seal.to"), seal);
        write(
            app.join("tondo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nlib = { path = \"../lib\" }\n",
        );
        write(
            app.join("src/main.to"),
            &format!("import lib.options\n\ntype Mine = {{ n: Int }}\n\n{theirs}\nfn main() {{}}\n"),
        );
        let source = lib.join("src/options/options.to");
        write(source.clone(), before);
        let compiled = || {
            let (out, err, code) = tondo(&app, &["check"]);
            (code == 0, out + &err)
        };
        let (ok, said) = compiled();
        assert_eq!(ok, compiles.0, "{what}, before: {said}");
        commit(&lib);
        write(source, &format!("{before}{comes}"));
        let (out, err, code) = tondo(&lib, &["check"]);
        assert_eq!(code, 0, "{what}, the library: {out}{err}");
        let (ok, said) = compiled();
        assert_eq!(ok, compiles.1, "{what}, after: {said}");
        assert!(ok || !compiles.0 || said.contains("E1111"), "{what}: {said}");
        let (out, err, code) = tondo(&lib, &["api", "--diff", "HEAD", "--json"]);
        assert_eq!((code, err.as_str()), (i32::from(of.is_some()), ""), "{what}: {out}");
        let found: serde_json::Value = serde_json::from_str(&out).unwrap_or_else(|_| panic!("{what}: {out}"));
        let last =
            found["added"].as_array().unwrap().iter().find(|one| one["name"].as_str().unwrap().contains(" for "));
        let why =
            of.map(|of| format!("it is for every type, and an `impl` of `{of}` for a type of others overlaps it"));
        // Where another argument of the trait may be a bound, a call of it finds two as well.
        let found = last.unwrap()["why"].as_array().unwrap();
        assert_eq!(found.last().and_then(|why| why.as_str()), why.as_deref(), "{what}: {out}");
        assert_eq!(
            found.len(),
            usize::from(of.is_some()) + usize::from(what.ends_with("argument of the trait")),
            "{out}"
        );
    }
}

/// Each module of the standard library with its declarations, as `tondo api
/// --json` gives them: read once for the tests that ask for them.
fn standard_modules() -> &'static [(String, Vec<serde_json::Value>)] {
    static READ: std::sync::OnceLock<Vec<(String, Vec<serde_json::Value>)>> = std::sync::OnceLock::new();
    READ.get_or_init(|| {
        let dir = std::env::temp_dir();
        let (listed, _, _) = tondo(&dir, &["api", "--list", "--json"]);
        let listed: serde_json::Value = serde_json::from_str(&listed).unwrap();
        let modules = listed["modules"].as_array().unwrap().iter().filter_map(|m| m.as_str());
        let standard = modules.filter(|module| *module == "prelude" || module.starts_with("std."));
        let read = |module: &str| {
            let (shown, stderr, status) = tondo(&dir, &["api", module, "--json"]);
            assert_eq!(status, 0, "{module}: {stderr}");
            let shown: serde_json::Value = serde_json::from_str(&shown).unwrap();
            (module.to_string(), shown["declarations"].as_array().unwrap().clone())
        };
        standard.map(read).collect()
    })
}

/// The public API of the standard library, every declaration of every
/// module, as recorded in `tests/snapshots/std-api.txt`: a change to it, as
/// the refactoring's moves could make by mistake, shows here
/// (docs/refactor.md, phase 0.5). `TONDO_UPDATE_API=1` records it again, on
/// purpose.
#[test]
fn the_standard_api_is_as_recorded() {
    let mut text = String::new();
    for (module, declarations) in standard_modules() {
        let mut declarations: Vec<&str> = declarations.iter().filter_map(|d| d["declaration"].as_str()).collect();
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

/// The types that the compiler implements, of which `tondo api` shows the
/// methods and no declaration, by their modules.
const IMPLEMENTED: [(&str, &[&str]); 2] = [
    (
        "prelude",
        &[
            "Bool",
            "Byte",
            "Char",
            "String",
            "Int",
            "Int8",
            "Int16",
            "Int32",
            "Int128",
            "UInt",
            "UInt8",
            "UInt16",
            "UInt32",
            "UInt128",
            "Float",
            "Float32",
            "Array[T]",
            "Deque[T]",
            "Map[K: Key, V]",
            "Set[K: Key]",
            "Option[T]",
            "Result[T, E]",
            "Ref[T]",
            "WeakRef[T]",
            "Pointer[T]",
            "Join[T]",
            "Group[T]",
            "Sender[T]",
            "Receiver[T]",
            "Command",
            "Pipeline",
        ],
    ),
    ("std.sync", &["Atomic[T]", "Barrier", "Mutex[T]", "Once[T]", "Permit", "RwLock[T]", "Semaphore"]),
];

/// The public types of a standard module that a field may hold, each with its
/// type parameters as they are declared: `Map[K: Key, V]`.
fn types_of(module: &str, declarations: &[serde_json::Value]) -> Vec<String> {
    let mut types: Vec<String> =
        IMPLEMENTED.iter().filter(|(of, _)| *of == module).flat_map(|(_, all)| *all).map(|t| t.to_string()).collect();
    let (mut declared, mut owners) = (Vec::new(), Vec::new());
    for one in declarations {
        let (kind, name) = (one["kind"].as_str().unwrap(), one["name"].as_str().unwrap());
        if let ("fn" | "const", Some((owner, _))) = (kind, name.split_once('.')) {
            owners.push(owner.to_string());
        } else if !matches!(kind, "fn" | "const" | "impl" | "derive") {
            declared.push(name.to_string());
        }
        // The prelude's iterators have no name in a program, and a vector of
        // the machine's width stays in a function.
        let held = match module {
            "prelude" => {
                !name.ends_with("Iterator") && !matches!(name, "MapKeys" | "MapValues" | "MapEntries" | "SetValues")
            }
            "std.simd" => !matches!(name, "Vector" | "Mask"),
            _ => true,
        };
        // An alias of a type of a module that no program sees, as `Panic` of
        // `panics`, is all that is told of it.
        let text = one["declaration"].as_str().unwrap();
        let hidden = kind == "alias"
            && text.split_once(" = ").and_then(|(_, of)| of.split_once('.')).is_some_and(|(of, _)| {
                !standard_modules().iter().any(|(module, _)| module.strip_prefix("std.") == Some(of))
            });
        if hidden || held && matches!(kind, "type" | "enum" | "context" | "annotation") {
            let rest = text.split_once(name).unwrap().1;
            let params = rest.strip_prefix('[').map_or("", |rest| rest.split_once(']').unwrap().0);
            types.push(if params.is_empty() { name.to_string() } else { format!("{name}[{params}]") });
        }
    }
    // `Command`'s methods are in `std.process`, and its name in the prelude.
    let implemented: Vec<&str> =
        IMPLEMENTED.iter().flat_map(|(_, all)| *all).map(|one| one.split('[').next().unwrap()).collect();
    for owner in owners {
        let known = declared.contains(&owner) || implemented.contains(&owner.as_str());
        assert!(known, "`{module}` has methods of `{owner}` and no declaration of it: add it to `IMPLEMENTED`");
    }
    types
}

/// What each public type of the standard library can do of itself, `Copy`,
/// `Equatable`, `Key`, `Send`, `Share` and `Display`, as recorded in
/// `tests/snapshots/std-abilities.txt`: its parts decide it, the private ones
/// too, and its declaration does not show it, so a private field that holds a
/// function takes `Display` from a type and from every program's that has it.
/// The checker says it of a file with a record around each type, once.
#[test]
fn what_the_types_of_the_standard_api_can_do_is_as_recorded() {
    use tondo::apimodel::Fact;
    let (mut imports, mut records, mut names) = (String::new(), String::new(), Vec::new());
    // `std.testing` is for test files.
    for (module, declarations) in standard_modules().iter().filter(|(module, _)| module != "std.testing") {
        let types = types_of(module, declarations);
        if !types.is_empty() && module != "prelude" {
            imports.push_str(&format!("import {module}\n"));
        }
        for written in types {
            // The lanes of a vector are numbers, and no type parameter.
            let written = if module == "std.simd" { written.replace("[T]", "[Int]") } else { written };
            let (name, bounds) = written.trim_end_matches(']').split_once('[').unwrap_or((&written, ""));
            let params: Vec<String> = bounds.split(", ").map(|p| p.split(':').next().unwrap().to_string()).collect();
            let args = if bounds.is_empty() { String::new() } else { format!("[{}]", params.join(", ")) };
            let own = if bounds.is_empty() || module == "std.simd" { String::new() } else { format!("[{bounds}]") };
            // By the last name of its module, as `unix.Fd` of `std.os.unix`.
            let from = if module == "prelude" { "" } else { &format!("{}.", module.rsplit('.').next().unwrap()) };
            records.push_str(&format!("\npub type A{}{own} = {{ it: {from}{name}{args} }}\n", names.len()));
            let of = if module == "prelude" { String::new() } else { format!("{module}.") };
            names.push((format!("{of}{name}{args}"), params));
        }
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("std-abilities");
    write(dir.join("all.to"), &format!("{imports}{records}"));
    let analysis = tondo::driver::analyze_public(&dir.join("all.to")).unwrap();
    assert!(!analysis.diags.has_errors(), "{}", analysis.diags.render(&analysis.sources));
    let public = analysis.index.unwrap().public.unwrap();
    let found: HashMap<&str, _> =
        public.values().filter_map(|one| Some((one.of.as_deref()?.rsplit('.').next()?, &one.facts))).collect();
    let mut text = String::from(
        "// What each public type of std can do; in parentheses, what that asks of its type parameters.\n// Left out: the prelude's iterators, `simd.Vector` and `simd.Mask`, which no field may hold, and `std.testing`'s, of test files.\n",
    );
    for (at, (name, params)) in names.iter().enumerate() {
        let facts = found[format!("A{at}").as_str()];
        let can = ["Copy", "Equatable", "Key", "Send", "Share", "Display"].into_iter().filter_map(|ability| {
            let Fact::Can(needs) = &facts[&format!("can {ability}")] else { panic!("{name}: {facts:?}") };
            let needs: Vec<String> = needs
                .as_ref()?
                .iter()
                .map(|need| {
                    let (place, what) = need.trim_start_matches('#').split_once(": ").unwrap();
                    format!("{}: {what}", params[place.parse::<usize>().unwrap()])
                })
                .collect();
            Some(if needs.is_empty() { ability.to_string() } else { format!("{ability} ({})", needs.join("; ")) })
        });
        let can: Vec<String> = can.collect();
        text.push_str(&format!("{name}: {}\n", if can.is_empty() { "nothing".into() } else { can.join(", ") }));
    }
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/snapshots/std-abilities.txt");
    if std::env::var_os("TONDO_UPDATE_API").is_some() {
        write(path, &text);
        return;
    }
    let recorded = std::fs::read_to_string(&path).unwrap_or_default();
    let read = |text: &str| -> std::collections::BTreeMap<String, Vec<String>> {
        let lines = text.lines().filter(|line| !line.starts_with("//")).filter_map(|line| line.split_once(": "));
        lines.map(|(name, can)| (name.into(), can.split(", ").map(str::to_string).collect())).collect()
    };
    let (before, after) = (read(&recorded), read(&text));
    let mut changes = Vec::new();
    for name in before.keys().chain(after.keys().filter(|name| !before.contains_key(*name))) {
        let (Some(had), Some(has)) = (before.get(name), after.get(name)) else {
            changes.push(format!("{name} {}", if after.contains_key(name) { "is new" } else { "is gone" }));
            continue;
        };
        let without = |these: &[String], those: &[String]| {
            these
                .iter()
                .filter(|one| *one != "nothing" && !those.contains(one))
                .cloned()
                .collect::<Vec<_>>()
                .join(" and ")
        };
        for (what, which) in [("lost", without(had, has)), ("gained", without(has, had))] {
            if !which.is_empty() {
                changes.push(format!("{name} {what} {which}"));
            }
        }
    }
    assert!(
        recorded == text,
        "what the standard library's types can do changed; if on purpose, run with TONDO_UPDATE_API=1.\nA type that lost something breaks the programs that use it so: look at its private fields too.\n{}",
        changes.join("\n")
    );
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
