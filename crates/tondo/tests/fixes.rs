//! A repair leaves its file better than it was. Each one that `tondo check`
//! offers in the projects of `tests/projects` is applied alone to a copy: the
//! program then has fewer errors or none, and one of a warning gives it no
//! error. Nor does one write an import that is refused. One that accepts a
//! warning asks for its reason, which no repair knows, so it is left out.
//!
//! In two projects a name is not written as a message shows it.
//! `written_names` has a dependency, types of the root, an alias and inner
//! modules; `written_tests` has files under `tests/`, one called as the
//! package. There each of these errors has its repair, too.
//!
//! The arms that a repair adds to a `match` are held apart, for each form of a
//! type and each place of a `match`.

mod common;

use serde_json::Value;
use std::path::{Path, PathBuf};

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let to = to.join(entry.file_name());
        match entry.file_type().unwrap().is_dir() {
            true => copy(&entry.path(), &to),
            false => drop(std::fs::copy(entry.path(), to).unwrap()),
        }
    }
}

/// What `tondo check` finds in a project, and how many errors.
fn check(dir: &Path) -> (Vec<Value>, usize) {
    let ran = common::command(env!("CARGO_BIN_EXE_tondo")).args(["check", "--json"]).current_dir(dir).output().unwrap();
    let found: Value = serde_json::from_slice(&ran.stdout)
        .unwrap_or_else(|e| panic!("{}: {e}: {}", dir.display(), String::from_utf8_lossy(&ran.stderr)));
    let list = found["diagnostics"].as_array().unwrap().clone();
    let errors = list.iter().filter(|d| d["severity"] == "error").count();
    (list, errors)
}

/// Applies the edits of a fix, each by its place in the file as it is.
fn apply(dir: &Path, fix: &Value) {
    let mut edits: Vec<(PathBuf, usize, usize, &str)> = Vec::new();
    for edit in fix["edits"].as_array().unwrap() {
        let at = |end: &str| edit["range"][end]["byte"].as_u64().unwrap() as usize;
        let file = dir.join(edit["file"].as_str().unwrap());
        edits.push((file, at("start"), at("end"), edit["replacement"].as_str().unwrap()));
    }
    edits.sort_by_key(|(_, start, ..)| *start);
    for (file, start, end, replacement) in edits.iter().rev() {
        let mut text = std::fs::read_to_string(file).unwrap();
        text.replace_range(start..end, replacement);
        std::fs::write(file, text).unwrap();
    }
}

/// Applies each fix of a project alone, and gives how many it has and what
/// went wrong.
fn each_fix(project: &Path) -> (usize, Vec<String>) {
    let name = project.file_name().unwrap().to_string_lossy().into_owned();
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("fixes").join(&name);
    let fresh = || {
        let _ = std::fs::remove_dir_all(&dir);
        copy(project, &dir);
    };
    fresh();
    let (list, before) = check(&dir);
    let (mut count, mut wrong) = (0, Vec::new());
    for found in &list {
        let code = found["code"].as_str().unwrap();
        if name.starts_with("written_")
            && ["E1105", "E1114", "E1204", "E1301"].contains(&code)
            && found["fixes"].as_array().unwrap().is_empty()
        {
            wrong.push(format!("{name}: {} {}\n  has no repair", found["file"], found["message"]));
        }
        for fix in found["fixes"].as_array().unwrap() {
            if fix["title"].as_str().unwrap().starts_with("accept `") {
                continue;
            }
            count += 1;
            fresh();
            apply(&dir, fix);
            let (left, after) = check(&dir);
            // An arm for one of the cases that a match lacks leaves the others.
            let title = fix["title"].as_str().unwrap();
            let gone = !left.iter().any(|d| d["message"] == found["message"] && d["file"] == found["file"]);
            let one_of = title.starts_with("add an arm for `") && gone && found["fixes"].as_array().unwrap().len() > 1;
            let same = found["severity"] != "error" || one_of;
            let fewer = after == 0 || after < before || same && after == before;
            // The linker refuses it, and the checker then says nothing of the rest.
            let of_imports = |d: &&Value| ["E1002", "E1003", "E1006", "E1008"].contains(&d["code"].as_str().unwrap());
            let refused =
                left.iter().filter(of_imports).any(|d| !list.iter().any(|had| had["message"] == d["message"]));
            if !fewer || refused {
                let messages = |list: &[Value]| {
                    let errors = list.iter().filter(|d| d["severity"] == "error");
                    errors.map(|d| format!("\n    {} {}", d["file"], d["message"])).collect::<String>()
                };
                wrong.push(format!(
                    "{name}: {}\n  {}\n  {}\n  leaves {after} errors of {before}:{}",
                    found["message"],
                    fix["title"],
                    fix["edits"],
                    messages(&left)
                ));
            }
        }
    }
    (count, wrong)
}

#[test]
fn every_repair_leaves_fewer_errors() {
    let projects = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/projects");
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(projects).unwrap().map(|entry| entry.unwrap().path()).collect();
    dirs.retain(|dir| dir.join("tondo.toml").exists());
    dirs.sort();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let done = std::sync::Mutex::new((0, Vec::new()));
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(4);
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                while let Some(dir) = dirs.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                    let (count, wrong) = each_fix(dir);
                    let mut done = done.lock().unwrap();
                    done.0 += count;
                    done.1.extend(wrong);
                }
            });
        }
    });
    let (count, mut wrong) = done.into_inner().unwrap();
    wrong.sort();
    println!("{count} repairs applied");
    assert!(wrong.is_empty(), "{} of {count} repairs:\n{}", wrong.len(), wrong.join("\n"));
}

/// What the programs of this file import.
const SHAPES: &str = "\
pub enum Shape { Dot, Circle(Float), Rect { w: Float, solid: Bool } }
pub type Meters = Int
pub type Flag = Bool
pub type Safe = { name: String, priv open: Bool }
pub type Box[T] = { value: T, on: Bool }
pub enum Tree[T] { Leaf, Node(T) }
pub fn safe(): Safe { Safe { name: \"a\", open: true } }
enum Secret { A, B }
pub fn secret(): Secret { Secret.A }
pub fn maybe(): Option[Secret] | Int { 1 }
pub fn tree(): Tree[Secret] { Tree.Leaf }
pub fn boxed(): Box[Secret] | Int { 1 }
";

/// Types, what is matched, the arms there are and how many repairs are
/// offered: one for the case that is missing, two when it is one of several,
/// and none where the arm could not be written.
const ARMS: [(&str, &str, &str, usize); 49] = [
    // The braces of a pattern are text in what its arm says.
    ("enum Kind { A, B { flag: Bool } }", "Kind", "Kind.A => 1", 1),
    ("enum Kind { A, B { x: Bool, y: Bool } }", "Kind", "Kind.A => 1\nKind.B { x: true, y: true } => 2", 2),
    ("enum Kind { A { type: Bool }, B }", "Kind?", "some(B) => 1\nsome(A { type: true }) => 1", 2),
    ("", "shapes.Shape", "shapes.Shape.Dot => 1\nshapes.Shape.Rect { solid: true, .. } => 1", 2),
    ("", "shapes.Box[Int]", "shapes.Box { on: true, .. } => 1", 1),
    ("", "serialization.Error", "", 1),
    // A record and a newtype that the compiler makes have no pattern.
    ("", "time.Duration", "", 1),
    ("", "time.DateTime", "", 1),
    ("", "(Bool, time.Duration)", "(true, _) => 1", 1),
    ("", "time.Duration?", "none => 1", 1),
    ("", "time.Duration | Int", "Int(n) => n", 1),
    ("", "time.TimeError", "", 2),
    // Those that the library declares in a module of its own have one.
    ("", "(Bool, fs.Metadata)", "(true, _) => 1", 1),
    ("", "io.IoLimits", "io.IoLimits { maxLineBytes: 1, .. } => 1", 1),
    ("", "io.IoLimits | Int", "Int(n) => n\nio.IoLimits { maxLineBytes: 1, .. } => 1", 1),
    ("", "(Bool, time.ZonedDateTime)", "(true, _) => 1", 1),
    // What another module keeps for itself.
    ("", "shapes.Safe", "shapes.Safe { name: \"a\", .. } => 1", 1),
    ("", "shapes.Secret", "", 1),
    ("", "Option[shapes.Secret] | Int", "Int(n) => n", 1),
    ("", "shapes.Box[shapes.Secret] | Int", "Int(n) => n", 1),
    // One that takes it as an argument is written without it.
    ("", "shapes.Tree[shapes.Secret]", "", 2),
    ("", "shapes.Tree[shapes.Secret]", "shapes.Tree.Leaf => 1", 1),
    // A function has no path to test it by.
    ("", "fn(Int): Int | String", "String(_) => 1", 1),
    ("", "fn(Int): Int | String", "", 2),
    ("", "(Bool, fn(Int): Int | String)", "(true, _) => 1", 2),
    // The members of a union, whose types a pattern writes as paths.
    ("", "String? | Int", "Int(n) => n", 1),
    ("", "String? | Int", "Int(n) => n\nnone => 1", 1),
    ("", "String? | Option[Int]", "", 2),
    ("", "String? | Option[Int]", "Option[Int](_) => 1\nOption[String](none) => 1", 1),
    ("", "Result[Int, String] | Int", "Int(n) => n", 1),
    ("", "Result[Unit, String] | Result[Int, Bool]", "Result[Unit, String](ok(_)) => 1", 2),
    ("", "Array[Int] | Int", "Int(n) => n\nArray[Int]([]) => 0", 1),
    ("", "Bool | Int", "Int(n) => n\ntrue => 0", 1),
    ("type Flag = Bool", "Flag | Int", "Int(n) => n\nFlag(Flag(true)) => 1", 1),
    ("type Pair = { on: Bool, n: Int }", "Pair | Int", "Int(n) => n\nPair { on: true, .. } => 1", 1),
    ("enum Kind { A, B }", "Kind | Int", "Kind.A => 1", 2),
    ("", "shapes.Box[Int] | Int", "Int(n) => n\nshapes.Box[Int](shapes.Box { on: true, .. }) => 1", 1),
    ("", "shapes.Tree[Int] | shapes.Tree[Bool]", "shapes.Tree[Bool](shapes.Tree.Node(true)) => 1", 2),
    // Newtypes, generic types, arrays and tuples.
    ("", "shapes.Meters", "", 1),
    ("", "shapes.Flag", "shapes.Flag(true) => 1", 1),
    ("", "shapes.Tree[shapes.Tree[Bool]]", "shapes.Tree.Leaf => 1\nshapes.Tree.Node(shapes.Tree.Node(true)) => 1", 2),
    ("type Bag = Array[Bool]", "Bag", "Bag([]) => 0\nBag([true]) => 1", 2),
    ("", "Array[Bool]", "[true, ..] => 1", 2),
    ("", "(Unit, Bool)", "((), true) => 1", 1),
    ("", "Int ! String", "ok(n) => n", 1),
    ("", "fn(Int): Int", "", 1),
    ("", "Float", "1.5 => 1", 1),
    // Each of a few dozen cases, and one of more than that.
    ("", "(Bool, Bool, Bool, Bool, Bool)", "(true, true, true, true, true) => 1", 2),
    ("", "(Bool, Bool, Bool, Bool, Bool, Bool)", "(true, true, true, true, true, true) => 1", 1),
];

/// The same of whole programs, for where the `match` is.
const PLACES: [(&str, usize); 5] = [
    ("fn f(on: Bool): Int { match on { true => 1 } }\nfn main() {}\n", 1),
    ("fn f(on: Bool): Int { match on {} }\nfn main() {}\n", 2),
    // A line more inside a text of one line would end it.
    ("fn f(on: Bool): String { \"{match on { true => 1 }}\" }\nfn main() {}\n", 0),
    ("fn f(on: Bool): String {\n    \"\"\"\n    {\"{match on { true => 1 }}\"}\n    \"\"\"\n}\nfn main() {}\n", 0),
    (
        "fn f(on: Bool): String {\n    \"\"\"\n    {match on {\n        true => 1\n    }}\n    \"\"\"\n}\nfn main() {}\n",
        1,
    ),
];

/// Applies each repair of a program that is wrong in one thing, `code`, and
/// gives what is wrong with them. Each leaves the program right; but an arm
/// for one of the cases that a `match` lacks leaves the others.
fn repairs(name: &str, main: &str, code: &str, offered: usize) -> Vec<String> {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("fixes").join("programs").join(name);
    std::fs::create_dir_all(dir.join("src/shapes")).unwrap();
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"app\"\n").unwrap();
    std::fs::write(dir.join("src/shapes/shapes.to"), SHAPES).unwrap();
    let file = dir.join("src/main.to");
    std::fs::write(&file, main).unwrap();
    let found = || {
        // But the error of `SHAPES`, whose public function gives a private type.
        let of_main = |d: &Value| d["code"] == code || d["severity"] == "error" && d["code"] != "E1503";
        check(&dir).0.into_iter().filter(of_main).collect::<Vec<_>>()
    };
    let shown =
        |list: &[Value]| list.iter().map(|d| format!("\n    {} {}", d["code"], d["message"])).collect::<String>();
    let list = found();
    let [told] = list.as_slice() else { return vec![format!("{main}\n  is wrong in more:{}", shown(&list))] };
    let accepts = |fix: &&Value| fix["title"].as_str().unwrap().starts_with("accept `");
    let fixes: Vec<&Value> = told["fixes"].as_array().unwrap().iter().filter(|fix| !accepts(fix)).collect();
    let mut wrong = Vec::new();
    if told["code"] != code || fixes.len() != offered {
        wrong.push(format!("{main}\n  has {} repairs, not {offered}, of:{}", fixes.len(), shown(&list)));
    }
    for fix in fixes {
        apply(&dir, fix);
        let left = found();
        let one = fix["title"].as_str().unwrap().starts_with("add an arm for `");
        let another = |d: &Value| d["code"] == "E1204" && d["message"] != told["message"];
        if !(left.is_empty() || one && matches!(left.as_slice(), [left] if another(left))) {
            wrong.push(format!("{}\n  has now:{}", std::fs::read_to_string(&file).unwrap(), shown(&left)));
        }
        std::fs::write(&file, main).unwrap();
    }
    wrong
}

#[test]
fn every_arm_that_a_repair_adds_compiles() {
    let mut wrong = Vec::new();
    for (index, (types, value, written, offered)) in ARMS.into_iter().enumerate() {
        let mut main = String::new();
        for (name, import) in [
            ("fs", "std.fs"),
            ("io", "std.io"),
            ("serialization", "std.serialization"),
            ("shapes", "app.shapes"),
            ("time", "std.time"),
        ] {
            if [value, written].iter().any(|text| text.contains(&format!("{name}."))) {
                main += &format!("import {import}\n");
            }
        }
        let (parameter, matched) = match value {
            // A signature cannot name the private type: a call gives it.
            "shapes.Secret" => ("", "shapes.secret()"),
            "Option[shapes.Secret] | Int" => ("", "shapes.maybe()"),
            "shapes.Tree[shapes.Secret]" => ("", "shapes.tree()"),
            "shapes.Box[shapes.Secret] | Int" => ("", "shapes.boxed()"),
            _ => (&*format!("value: {value}"), "value"),
        };
        let written: String = written.lines().map(|arm| format!("        {arm}\n")).collect();
        main += &format!(
            "{types}\nfn f({parameter}): Int {{\n    match {matched} {{\n{written}    }}\n}}\nfn main() {{}}\n"
        );
        wrong.extend(repairs(&format!("arm{index}"), &main, "E1204", offered));
    }
    for (index, (main, offered)) in PLACES.into_iter().enumerate() {
        wrong.extend(repairs(&format!("place{index}"), main, "E1204", offered));
    }
    assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong.join("\n"));
}

/// Programs with a binding or a parameter that nothing reads, and whether
/// `_name` is offered for it: not where the program would not compile.
const UNUSED: [(&str, &str, usize); 21] = [
    ("W1002", "fn main() {\n    let x = 1\n}\n", 1),
    // The name of a field stays.
    (
        "W1002",
        "type P = { x: Int, y: Int }\nfn main() {\n    let P { x, y } = P { x: 1, y: 2 }\n    assert(y == 2)\n}\n",
        1,
    ),
    (
        "W1002",
        "type P = { x: Int, y: Int }\nfn main() {\n    let P { x: a, y } = P { x: 1, y: 2 }\n    assert(y == 2)\n}\n",
        1,
    ),
    (
        "W1002",
        "type P = { x: String, y: Int }\nfn f(p: P): Int {\n    match p {\n        P { ref x, y } => y\n    }\n}\nfn main() {\n    _ = f(P { x: \"a\", y: 2 })\n}\n",
        1,
    ),
    (
        "W1002",
        "enum E { A { x: Int, y: Int }, B }\nfn f(e: E): Int {\n    match e {\n        A { x, y } => y\n        B => 0\n    }\n}\nfn main() {\n    _ = f(E.B)\n}\n",
        1,
    ),
    (
        "W1002",
        "fn main() {\n    let n = match [1, 2] {\n        [a, ..tail] => a\n        [] => 0\n    }\n    assert(n == 1)\n}\n",
        1,
    ),
    // Written where another name would not be seen.
    ("W1002", "fn main() {\n    var total = 0\n    total = 5\n}\n", 0),
    // The name is there.
    ("W1002", "fn main() {\n    let _x = 1\n    let x = 2\n    assert(_x == 1)\n}\n", 0),
    (
        "W1002",
        "fn f(_x: Int): Int {\n    if _x > 1 {\n        let x = 2\n    }\n    _x\n}\nfn main() {\n    _ = f(1)\n}\n",
        0,
    ),
    (
        "W1002",
        "fn main() {\n    let x = 2\n    let g = (n: Int) {\n        let _x = n\n        _x\n    }\n    assert(g(1) == 1)\n}\n",
        0,
    ),
    ("W1003", "fn f(x: Int, _x: Int): Int {\n    _x\n}\nfn main() {\n    _ = f(1, 2)\n}\n", 0),
    // A call names the parameter.
    ("W1003", "fn f(x: Int, y: Int): Int {\n    y\n}\nfn main() {\n    _ = f(1, 2)\n}\n", 1),
    ("W1003", "fn f(x: Int, y: Int): Int {\n    y\n}\nfn main() {\n    _ = f(x: 1, y: 2)\n}\n", 0),
    ("W1003", "fn main() {\n    _ = f(y: 2, x: 1)\n}\nfn f(x: Int, y: Int): Int {\n    y\n}\n", 0),
    // It names another function's, one of the library's, or the trait's.
    (
        "W1003",
        "fn f(x: Int): Int {\n    1\n}\nfn g(x: Int): Int {\n    x\n}\nfn main() {\n    _ = f(1) + g(x: 2)\n}\n",
        1,
    ),
    (
        "W1003",
        "import std.http\nfn f(limits: Int, timeout: Int): Int {\n    timeout\n}\nfn main() {\n    _ = f(1, 2)\n    _ = http.get(\"x\")\n}\n",
        1,
    ),
    (
        "W1003",
        "trait T {\n    fn put(self, n: Int): Int\n}\ntype P = { x: Int }\nimpl T for P {\n    fn put(self, n: Int): Int {\n        self.x\n    }\n}\nfn main() {\n    _ = T.put(P { x: 1 }, n: 2)\n}\n",
        1,
    ),
    // Methods, whose receiver counts in the place of each.
    (
        "W1003",
        "type P = { x: Int }\nfn P.put(self, n: Int, m: Int): Int {\n    self.x + m\n}\nfn main() {\n    _ = P { x: 1 }.put(n: 2, m: 3)\n}\n",
        0,
    ),
    (
        "W1003",
        "type P = { x: Int }\nfn P.put(self, n: Int, m: Int): Int {\n    self.x + m\n}\nfn main() {\n    _ = P { x: 1 }.put(2, m: 3)\n}\n",
        1,
    ),
    ("W1003", "fn main() {\n    let g = (x: Int) { 1 }\n    assert(g(1) == 1)\n}\n", 1),
    ("W1003", "fn main() {\n    assert([1].map(x => 2) == [2])\n}\n", 1),
];

#[test]
fn an_unused_name_is_renamed_where_it_compiles() {
    let programs = UNUSED.into_iter().enumerate();
    let wrong: Vec<String> = programs
        .flat_map(|(index, (code, main, offered))| repairs(&format!("unused{index}"), main, code, offered))
        .collect();
    assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong.join("\n"));
}

/// Closures with a pattern where the name of a parameter goes, and whether the
/// repair is offered, which names the value and takes it apart in the block:
/// not for a pattern that may leave values out, nor where a line cannot go.
const PATTERNS: [(&str, usize); 14] = [
    ("let x = [(1, 2)].map(((a, b)) { a + b })\nassert(x == [3])", 1),
    ("let x = [(1, 2)].map(((a, b)) => a + b)\nassert(x == [3])", 1),
    ("let x = [(1, 2)].map(((a, b)) {\n    let c = a\n    c + b\n})\nassert(x == [3])", 1),
    ("let x = [(1, 2)].map(((a, b)) =>\n    a + b)\nassert(x == [3])", 1),
    ("let x = [(1, (2, 3))].map(((a, (_, c))) => a + c)\nassert(x == [4])", 1),
    ("let x = [(1, 2)].map(((a, b): (Int, Int)): Int { a + b })\nassert(x == [3])", 1),
    ("let x = [(1, 2)].map(((a, b)): Int { a + b })\nassert(x == [3])", 1),
    (
        "let add = ((a, b): (Int, Int), (c, _): (Int, Int), d: Int) { a + b + c + d }\nassert(add((1, 2), (3, 4), 5) == 11)",
        1,
    ),
    ("let each = 1\nlet x = [(1, 2)].map(((a, b)) => a + b + each)\nassert(x == [4])", 1),
    ("let x = [(1, 2)].map(((_, _)) {})\nassert(x.length() == 1)", 1),
    ("let x = \"{[(1, 2)].map(((a, b)) => a + b)}\"\nassert(x == \"[3]\")", 0),
    ("let x = [(1, 2)].map(((a, b)) => // why\n    a + b)\nassert(x == [3])", 0),
    ("let x = [shapes.Meters(1)].map((shapes.Meters(n)) => n)\nassert(x == [1])", 0),
    ("let x = [some(1)].map((some(n)) => n)\nassert(x.length() == 1)", 0),
];

#[test]
fn a_pattern_in_a_closure_is_taken_apart_in_its_block() {
    let mut wrong = Vec::new();
    for (index, (body, offered)) in PATTERNS.into_iter().enumerate() {
        let import = if body.contains("shapes.") { "import app.shapes\n\n" } else { "" };
        let body: String = body.lines().map(|line| format!("    {line}\n")).collect();
        let main = format!("{import}fn main() {{\n{body}}}\n");
        wrong.extend(repairs(&format!("closure{index}"), &main, "E0004", offered));
    }
    assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong.join("\n"));
}

/// The same of functions: also of a method and of an implementation, and not
/// where there is no body, or the parameter is lent.
const PARAMETERS: [(&str, usize); 10] = [
    ("fn f((a, b): (Int, Int)): Int { a + b }\nfn main() { assert(f((1, 2)) == 3) }\n", 1),
    (
        "fn f((a, b): (Int, Int), n: Int = 1): Int {\n    let c = a\n    c + b + n\n}\nfn main() { assert(f((1, 2)) == 4) }\n",
        1,
    ),
    (
        "fn f[T]((a, _): (T, T), (_, d): (T, T), rest: ...T): (T, T) {\n    (a, d)\n}\nfn main() { _ = f((1, 2), (3, 4), 5) }\n",
        1,
    ),
    (
        "type P = { x: Int }\nfn P.add(mut self, (a, b): (Int, Int)) { self.x += a + b }\nfn main() {\n    var p = P { x: 1 }\n    p.add((1, 2))\n    assert(p.x == 4)\n}\n",
        1,
    ),
    (
        "trait T { fn put(self, pair: (Int, Int)): Int }\ntype P = { x: Int }\nimpl T for P {\n    fn put(self, (a, b): (Int, Int)): Int { self.x + a + b }\n}\nfn main() { _ = T.put(P { x: 1 }, (1, 2)) }\n",
        1,
    ),
    ("trait T {\n    fn put(self, (a, b): (Int, Int)): Int { a + b }\n}\nfn main() {}\n", 1),
    ("trait T {\n    fn put(self, (a, b): (Int, Int)): Int\n}\nfn main() {}\n", 0),
    ("extern fn abs((a, b): Int32): Int32\nfn main() {}\n", 0),
    ("fn f((a, b): ref (Int, Int)): Int { a + b }\nfn main() { _ = f(ref (1, 2)) }\n", 0),
    ("fn f(some(n): Int?): Int { n }\nfn main() { _ = f(1) }\n", 0),
];

#[test]
fn a_pattern_in_a_function_is_taken_apart_in_its_body() {
    let programs = PARAMETERS.into_iter().enumerate();
    let wrong: Vec<String> = programs
        .flat_map(|(index, (main, offered))| repairs(&format!("parameter{index}"), main, "E0004", offered))
        .collect();
    assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong.join("\n"));
}
