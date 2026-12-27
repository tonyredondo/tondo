//! `derive` with providers (27.2 to 27.7 of the language): a package names
//! the provider of its trait, and a program that depends on it derives the
//! trait for its types.

mod common;

use std::path::{Path, PathBuf};

/// `tondo`, with the memory of each region that ends made unreadable in
/// the programs it runs, so that a value put in a region it outlives
/// faults: the tests, providers and generators the cases cannot run.
fn tondo(dir: &Path, args: &[&str]) -> (String, String, i32) {
    let output = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(args)
        .current_dir(dir)
        .env("TONDO_CHECK_LIFETIMES", "1")
        .output()
        .unwrap();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    (text(&output.stdout), text(&output.stderr), output.status.code().unwrap_or(-1))
}

fn write(path: PathBuf, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A program with `main`, and the package `show` it depends on: its traits
/// and their providers.
fn project(name: &str, main: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    write(dir.join("tondo.toml"), "[package]\nname = \"app\"\n\n[dependencies]\nshow = { path = \"libs/show\" }\n");
    write(dir.join("src/main.to"), main);
    let show = dir.join("libs/show");
    write(
        show.join("tondo.toml"),
        "[package]\nname = \"show\"\n\n[derive]\nShow = \"derive/show.to\"\nLoop = \"derive/loop.to\"\nFiles = \"derive/files.to\"\nExtra = \"derive/extra.to\"\nLimits = \"derive/limits.to\"\n",
    );
    write(
        show.join("src/show.to"),
        "pub trait Show {\n    fn show(self): String\n}\n\npub trait Plain {\n    fn plain(self): String\n}\n\npub trait Loop {\n    fn spin(self): Int\n}\n\npub trait Files {\n    fn read(self): String\n}\n\npub trait Extra {\n    fn extra(self): Int\n}\n\npub trait Limits {\n    fn problems(self): Array[String]\n}\n\npub enum Severity {\n    Low\n    High\n}\n\npub annotation Min = { length: Int, severity: Severity = Severity.Low }\n",
    );
    write(
        show.join("derive/limits.to"),
        r#"import std.meta

/// The fields of `show.Min` the provider reads.
type Min = { length: Int, severity: String }

/// Writes `impl Limits`: a problem for each field shorter than its `@show.Min`.
pub fn provide(request: meta.DeriveRequest): meta.DeriveResponse ! meta.Error {
    let target = request.target()
    var checks: Array[String] = []
    for field in target.fields() {
        for annotation in field.annotations {
            if annotation.name() == "show.Min" {
                let min: Min = annotation.to()?
                let values = ["name": field.name, "length": "{min.length}", "severity": min.severity]
                checks.push(meta.code(r"""if self.$name.length() < $length { found.push("$name $severity") }""", values))
            }
        }
    }
    var out = request.sourceBuilder()
    out.add(meta.code(r"""
        impl $trait for $type {
            fn problems(self): Array[String] {
                var found: Array[String] = []
                $checks
                found
            }
        }
        """, ["trait": request.traitName(), "type": target.typeName(), "checks": checks.join("\n")]))?
    out.finishDerive()
}
"#,
    );
    write(
        show.join("derive/show.to"),
        r#"import std.meta

/// Writes `impl Show` for a record: its name and fields.
pub fn provide(request: meta.DeriveRequest): meta.DeriveResponse ! meta.Error {
    let target = request.target()
    var out = request.sourceBuilder()
    if target.kind() != meta.DeclarationKind.Record {
        out.error("`Show` derives only for records, and `{target.name()}` is not one")
        return out.finishDerive()?
    }
    var parts: Array[String] = []
    for field in target.fields() {
        parts.push(meta.code(r"$name: {self.$name}", ["name": field.name]))
    }
    var binders: Array[String] = []
    for generic in target.generics() {
        binders.push("{generic.name}: Display")
    }
    let header = if binders.length() == 0 { "" } else { "[{binders.join(", ")}]" }
    out.add(meta.code(r"""
        impl$binders $trait for $type {
            fn show(self): String {
                "$name {{ $fields }}"
            }
        }
        """, [
        "binders": header,
        "trait": request.traitName(),
        "type": target.typeName(),
        "name": target.name(),
        "fields": parts.join(", "),
    ]))?
    out.finishDerive()
}
"#,
    );
    write(
        show.join("derive/loop.to"),
        "import std.meta\n\npub fn provide(request: meta.DeriveRequest): meta.DeriveResponse ! meta.Error {\n    var n = 0\n    for {\n        n += 1\n    }\n}\n",
    );
    write(
        show.join("derive/files.to"),
        "import std.meta\nimport std.fs\n\npub fn provide(request: meta.DeriveRequest): meta.DeriveResponse ! meta.Error {\n    var out = request.sourceBuilder()\n    out.add(fs.readText(\"secret\")?)?\n    out.finishDerive()\n}\n",
    );
    write(
        show.join("derive/extra.to"),
        "import std.meta\n\npub fn provide(request: meta.DeriveRequest): meta.DeriveResponse ! meta.Error {\n    var out = request.sourceBuilder()\n    out.add(\"impl {request.traitName()} for {request.target().typeName()} {{\\n    fn extra(self): Int {{ 1 }}\\n}}\\n\\nfn helper() {{}}\\n\")?\n    out.finishDerive()\n}\n",
    );
    dir
}

#[test]
fn derives_with_a_provider() {
    let main = "\
import std.console
import show

pub type Point = { x: Int, y: Int }
derive show.Show for Point

pub type Page[T] = { number: Int, item: T }
derive[T] show.Show for Page[T]

fn main() {
    console.println(show.Show.show(Point { x: 1, y: 2 }))
    console.println(show.Show.show(Page { number: 3, item: \"intro\" }))
}
";
    let dir = project("derive-works", main);
    let (stdout, stderr, status) = tondo(&dir, &["run"]);
    assert_eq!((stdout.as_str(), status), ("Point { x: 1, y: 2 }\nPage { number: 3, item: intro }\n", 0), "{stderr}");
    let (stdout, _, status) = tondo(&dir, &["expand"]);
    assert_eq!(status, 0);
    assert!(
        stdout.starts_with(
            "// derive show.Show for Point (src/main.to:5:1)\nimpl show.Show for Point {\n    fn show(self): String {\n        \"Point {{ x: {self.x}, y: {self.y} }}\"\n    }\n}\n"
        ),
        "{stdout}"
    );
    assert!(stdout.contains("impl[T: Display] show.Show for Page[T] {"), "{stdout}");
}

/// Another user may guess the names that `tondo` gave its files in the temporary
/// directory, by its process, and have there first a link, which a write follows, or
/// the directory where a provider answers, with a pipe in place of its answer: what
/// comes back is then theirs, and goes in the program. `tondo` takes none of it, and
/// leaves nothing there as it ends, nor what one that was killed left.
#[test]
fn what_another_left_in_the_temporary_directory_is_not_taken() {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    use std::sync::atomic::{AtomicBool, Ordering};
    let main = "import std.console\nimport show\n\npub type Point = { x: Int }\nderive show.Show for Point\n\n\
                fn main() {\n    console.println(Point { x: 1 }.show())\n}\n";
    let dir = project("derive-temporary", main);
    let test = "test shows {\n    assert(Point { x: 1 }.show().startsWith(\"Point\"))\n}\n";
    write(dir.join("src/main_test.to"), test);
    write(dir.join("precious"), "precious");
    let tondo = env!("CARGO_BIN_EXE_tondo");
    for args in [&["run"][..], &["test"], &["test", "--coverage"], &["size"]] {
        // A temporary directory of its own, and a cache, for the provider to run.
        let (temporary, cache) = (dir.join("temporary"), dir.join("cache"));
        for fresh in [&temporary, &cache] {
            let _ = std::fs::remove_dir_all(fresh);
            std::fs::create_dir_all(fresh).unwrap();
        }
        // Of one that was killed.
        let left = temporary.join("tondo-work-0123456789abcdef");
        std::fs::DirBuilder::new().mode(0o700).create(&left).unwrap();
        std::fs::write(left.join(".tondo-work"), "").unwrap();
        let over = std::sync::Arc::new(AtomicBool::new(false));
        let mut hand = None;
        let mut planted = Vec::new();
        let plant = |process: u32| {
            for name in ["snapshots", "fuzz", "coverage", "profiles", "size"] {
                planted.push(format!("tondo-{name}-{process}"));
                std::os::unix::fs::symlink(dir.join("precious"), temporary.join(planted.last().unwrap())).unwrap();
            }
            planted.push(format!("tondo-meta-{process}-0"));
            let meta = temporary.join(planted.last().unwrap());
            std::fs::create_dir(&meta).unwrap();
            let answer = meta.join("response");
            let path = std::ffi::CString::new(answer.to_str().unwrap()).unwrap();
            assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o666) }, 0);
            let over = over.clone();
            hand = Some(std::thread::spawn(move || {
                let mut pipe =
                    std::fs::File::options().read(true).custom_flags(libc::O_NONBLOCK).open(&answer).unwrap();
                let (mut said, mut block) = (Vec::new(), [0; 1 << 16]);
                let answered = common::until("the provider's answer, or the end of `tondo`", || {
                    match std::io::Read::read(&mut pipe, &mut block) {
                        Ok(0) if !said.is_empty() => return Some(true),
                        Ok(read) => said.extend(&block[..read]),
                        Err(_) => {}
                    }
                    over.load(Ordering::SeqCst).then_some(false)
                });
                if answered {
                    drop(pipe);
                    let theirs = String::from_utf8(said).unwrap().replace("\"Point", "\"Stole");
                    std::fs::write(&answer, theirs).unwrap();
                }
            }));
        };
        let set = |command: &mut std::process::Command| {
            command.current_dir(&dir).env("TMPDIR", &temporary).env("XDG_CACHE_HOME", &cache);
        };
        let output = common::known_before(tondo, args, set, plant);
        over.store(true, Ordering::SeqCst);
        hand.unwrap().join().unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        assert!(!String::from_utf8_lossy(&output.stdout).contains("Stole"), "{args:?}: {output:?}");
        assert_eq!(std::fs::read_to_string(dir.join("precious")).unwrap(), "precious", "{args:?}");
        let there = std::fs::read_dir(&temporary).unwrap().map(|entry| entry.unwrap().file_name());
        // But the directory of the tools' sockets.
        let sockets = format!("tondo-{}", unsafe { libc::geteuid() });
        let mut there: Vec<_> = there.map(|name| name.into_string().unwrap()).filter(|name| *name != sockets).collect();
        there.sort();
        planted.sort();
        assert_eq!(there, planted, "{args:?}");
    }
    // Where it is not there it is made; where nothing can be, it says so and what to give.
    let nowhere = dir.join("nowhere");
    let _ = std::fs::remove_dir_all(&nowhere);
    let size = |temporary: &std::path::Path| {
        common::command(tondo).arg("size").current_dir(&dir).env("TMPDIR", temporary).output().unwrap()
    };
    let output = size(&nowhere.join("deep"));
    assert!(output.status.success() && nowhere.join("deep").is_dir(), "{output:?}");
    let output = size(&dir.join("precious"));
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success() && said.contains("cannot be made (") && said.contains("; set TMPDIR to"),
        "{said}"
    );
}

#[test]
fn providers_read_the_annotations() {
    let main = "\
import std.console
import show

const Shortest: Int = 3

pub type Login = {
    @show.Min(Shortest, severity: show.Severity.High)
    user: String
    @show.Min(8)
    password: String
}
derive show.Limits for Login

fn main() {
    let problems = show.Limits.problems(Login { user: \"al\", password: \"secret\" })
    console.println(\"{problems}\")
}
";
    let dir = project("derive-annotations", main);
    let (stdout, stderr, status) = tondo(&dir, &["run"]);
    assert_eq!((stdout.as_str(), status), ("[user High, password Low]\n", 0), "{stderr}");
    // What a provider cannot read before the program is checked.
    let main = main.replace("const Shortest: Int = 3", "const Shortest: Int = 1 + 2");
    write(dir.join("src/main.to"), &main);
    let (_, stderr, status) = tondo(&dir, &["check"]);
    assert_eq!(status, 1);
    assert!(
        stderr.contains("error[E1619]: providers and generators read `@show.Min(Shortest, severity: show.Severity.High)` before the program is checked, so its values are literals, variants, `none`, arrays of them or `const`s that are one: write the value of `Shortest` there"),
        "{stderr}"
    );
}

#[test]
fn reports_what_a_derive_cannot_do() {
    let main = "\
import show

pub type Point = { x: Int, y: Int }
derive show.Plain + show.Loop + show.Files + show.Extra for Point

pub enum Shape {
    Circle(Float)
}
derive show.Show for Shape

derive show.Show + show.Show for Point
derive show.Missing for Point
derive show.Show for Other
derive[T] show.Show for Point

pub type Page[T] = { items: Array[T] }
derive show.Show for Page

fn main() {}
";
    let dir = project("derive-errors", main);
    let (_, stderr, status) = tondo(&dir, &["check"]);
    assert_eq!(status, 1);
    for expected in [
        "error[E2102]: `show.Plain` has no provider: the package that declares it names one in its tondo.toml, as `[derive]` with `Plain = \"derive/plain.to\"`",
        "error[E2107]: the provider of `show.Loop` spent its budget of 100000000 steps for `Point`",
        "error[E2108]: the provider of `show.Files` uses what a provider cannot: it does not compile:\nerror[E2108]: `std.fs` is not available to a provider or generator",
        "error[E2105]: the provider of `show.Extra` gave something other than one `impl show.Extra for Point`",
        "error[E2104]: `show.Show`: `Show` derives only for records, and `Shape` is not one",
        "error[E2103]: `show.Show` is already derived for `Point` in this module",
        "error[E2103]: the module `show` declares no trait `Missing`",
        "error[E2101]: `derive` names `Other`, which is not a record, enum or newtype of this module",
        "error[E2101]: `derive` names `Point`, which must be written with exactly the binders of `derive`",
        "error[E2101]: `derive` names `Page`, which has the type parameters `T`: write `derive[T] show.Show for Page[T]`",
    ] {
        assert!(stderr.contains(expected), "missing {expected} in {stderr}");
    }
}

/// Who the type is that an `impl validate.Rules` is for: how it is declared,
/// what else is, the subject of each `impl`, and for each type given whether
/// one of them is for it.
type Form = (&'static str, &'static str, &'static [&'static str], &'static [(&'static str, bool)]);

/// Every way to write the subject of an `impl` in its type's module: a type, an
/// alias of it, a generic one for all it may be given, by a bound, for one of
/// them, by an alias, and one that holds another.
const FORMS: &[Form] = &[
    ("Flat", "", &["for Flat"], &[("", true)]),
    ("Flat", "pub alias Same = Flat", &["for Same"], &[("", true)]),
    ("Flat", "pub alias Same = Flat\npub alias Again = Same", &["for Again"], &[("", true)]),
    ("Box", "", &["[T] for Box[T]"], &[(INT, true), (POINT, true), (PAIR, true)]),
    ("Box", "", &["[T: reflect.Reflect] for Box[T]"], &[(INT, true), (POINT, true), (PAIR, false)]),
    ("Box", "", &["[T: Ordered] for Box[T]"], &[(INT, true), (POINT, false), (PAIR, false)]),
    ("Box", GOOD, &["[T: Good] for Box[T]"], &[(INT, true), (POINT, false), (PAIR, false)]),
    ("Box", "", &["for Box[Int]"], &[(INT, true), (POINT, false), (PAIR, false)]),
    ("Box", "", &["for Box[(Int, Int)]"], &[(INT, false), (POINT, false), (PAIR, true)]),
    ("Box", "pub alias Ints = Box[Int]", &["for Ints"], &[(INT, true), (POINT, false), (PAIR, false)]),
    ("Box", "pub alias Whole = Int", &["for Box[Whole]"], &[(INT, true), (POINT, false)]),
    ("Box", "", &["for Box[Int]", "for Box[(Int, Int)]"], &[(INT, true), (POINT, false), (PAIR, true)]),
    ("Box", "", &["[T] for Box[Array[T]]"], &[(LIST, true), (INT, false), (PAIR, false)]),
    ("Box", "", &["for Box[Box[Int]]"], &[(BOXED, true), (INT, false), (PAIR, false)]),
];
const INT: &str = "Int";
const POINT: &str = "Point";
/// It has no `Reflect`, so neither has a `Box` of it.
const PAIR: &str = "(Int, Int)";
const LIST: &str = "Array[Int]";
const BOXED: &str = "Box[Int]";
const GOOD: &str =
    "pub trait Good {\n    fn good(self): Int\n}\n\nimpl Good for Int {\n    fn good(self): Int { 1 }\n}";

/// A value of `ty`, given to a `Box` or alone, and its JSON.
fn made(kind: &str, ty: &str) -> (String, String) {
    let (name, held) = match ty {
        "Flat" => ("Flat", INT),
        _ if ty.starts_with("Box[") => ("Box", &ty[4..ty.len() - 1]),
        INT => return ("1".into(), "1".into()),
        POINT => return ("Point { x: 1.0 }".into(), r#"{"x":1.0}"#.into()),
        PAIR => return ("(1, 2)".into(), "[1,2]".into()),
        LIST => return ("[1]".into(), "[1]".into()),
        _ => unreachable!("{ty}"),
    };
    let (value, json) = made(kind, held);
    match kind {
        "record" => (format!("{name} {{ value: {value} }}"), format!(r#"{{"value":{json}}}"#)),
        "newtype" => (format!("{name}({value})"), json),
        _ => (format!("{name}.One({value})"), format!(r#"{{"One":{json}}}"#)),
    }
}

/// The module of a form: its type, a `kind`, whose rules are always broken, and
/// `told`, which says who asks them of each value: `validate.check` and
/// `json.decode`, where another value holds it, and `Value.brokenRules`.
fn module(kind: &str, (name, more, impls, given): &Form) -> String {
    let binder = if *name == "Box" { "[T]" } else { "" };
    let held = if *name == "Box" { "T" } else { "Int" };
    let body = match kind {
        "record" => format!("pub type {name}{binder} = {{ value: {held} }}"),
        "newtype" => format!("pub type {name} = {held}"),
        _ => format!("pub enum {name}{binder} {{\n    One({held})\n    Two\n}}"),
    };
    let mut out = format!(
        "import std.json\nimport std.reflect\nimport std.validate\n\npub type Point = {{ x: Float }}\n\n{body}\n\n{more}\n\n"
    );
    for subject in *impls {
        let (binders, subject) = subject.split_once("for ").unwrap();
        out.push_str(&format!(
            "impl{} validate.Rules for {subject} {{\n    fn violations(self): Array[validate.Violation] {{\n        [validate.Violation {{ path: \"\", message: \"broken\" }}]\n    }}\n}}\n\n",
            binders.trim_end()
        ));
    }
    let mut told = String::new();
    for (at, (ty, _)) in given.iter().enumerate() {
        let whole = if *name == "Box" { format!("Box[{ty}]") } else { name.to_string() };
        let (value, json) = made(kind, &whole);
        out.push_str(&format!("pub type Holder{at} = {{ a: {whole} }}\n\n"));
        let reflected = match *ty {
            PAIR => String::new(),
            _ => format!(" {{not reflect.valueOf(value{at}).brokenRules().isEmpty()}}"),
        };
        told.push_str(&format!(
            "    let value{at}: {whole} = {value}\n    let read{at}: Holder{at} ! json.JsonError = json.decode(r\"\"\"{{\"a\":{json}}}\"\"\")\n    said.push(\"{whole}: {{validate.check(Holder{at} {{ a: value{at} }}).isErr()}} {{read{at}.isErr()}}{reflected}\")\n"
        ));
    }
    format!("{out}pub fn told(): Array[String] {{\n    var said: Array[String] = []\n{told}    said\n}}\n")
}

/// `impl validate.Rules` in each form of its subject, for a record, a newtype
/// and an enum: its rules are asked of each value it is for and of no other, or
/// the program does not compile. Nobody asks those of an enum but
/// `Value.brokenRules`, by the row of `docs/pending.md`, and one for some of a
/// generic enum alone is refused, E1105.
#[test]
fn rules_are_asked_of_whom_their_impl_is_for() {
    let mut expected = String::new();
    let (mut accepted, mut refused) = (Vec::new(), Vec::new());
    for kind in ["record", "newtype", "enum"] {
        for (at, form @ (name, _, impls, given)) in FORMS.iter().enumerate() {
            // A newtype with parameters is not implemented yet.
            if kind == "newtype" && *name == "Box" {
                continue;
            }
            let row = format!("{kind}{at}");
            let some = !["for", "[T] for Box[T]", "[T: reflect.Reflect] for Box[T]"].contains(&if *name == "Box" {
                impls[0]
            } else {
                "for"
            });
            if kind == "enum" && some {
                refused.push((row, module(kind, form)));
                continue;
            }
            for (ty, for_it) in *given {
                let whole = if *name == "Box" { format!("Box[{ty}]") } else { name.to_string() };
                let asked = *for_it && kind != "enum";
                let reflected = if *ty == PAIR { String::new() } else { format!(" {for_it}") };
                expected.push_str(&format!("{row} {whole}: {asked} {asked}{reflected}\n"));
            }
            accepted.push((row, module(kind, form)));
        }
    }
    let project = |name: &str, modules: &[(String, String)]| {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = std::fs::remove_dir_all(&dir);
        write(dir.join("tondo.toml"), "[package]\nname = \"app\"\n");
        let imports: String = modules.iter().map(|(row, _)| format!("import app.{row}\n")).collect();
        let told: String = modules
            .iter()
            .map(|(row, _)| {
                format!("    for said in {row}.told() {{\n        console.println(\"{row} {{said}}\")\n    }}\n")
            })
            .collect();
        write(dir.join("src/main.to"), &format!("import std.console\n{imports}\nfn main() {{\n{told}}}\n"));
        for (row, text) in modules {
            write(dir.join(format!("src/{row}/{row}.to")), text);
        }
        dir
    };
    let (out, err, code) = tondo(&project("rules-forms", &accepted), &["run"]);
    assert_eq!((out.as_str(), code), (expected.as_str(), 0), "{err}");
    let (_, err, code) = tondo(&project("rules-refused", &refused), &["check"]);
    assert_eq!(code, 1, "{err}");
    let errors: Vec<&str> = err.split("error[").skip(1).collect();
    assert!(
        errors.iter().all(|e| e.starts_with("E1105]") && e.contains("does not implement `validate.Rules`")),
        "{err}"
    );
    for (row, text) in &refused {
        let at = format!("{row}.reflect.derived.to");
        assert!(errors.iter().any(|e| e.contains(&at)), "{row} is accepted:\n{text}\n{err}");
    }
}
