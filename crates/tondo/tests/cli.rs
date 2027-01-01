//! The command line for people and for tools (toolchain 7 and 7.12): the
//! help of each command, completions for the shells, exit statuses, and
//! the JSON of each command.

mod common;

use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn tondo(dir: &Path, args: &[&str]) -> (String, String, i32) {
    let output = common::command(env!("CARGO_BIN_EXE_tondo")).args(args).current_dir(dir).output().unwrap();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    (text(&output.stdout), text(&output.stderr), output.status.code().unwrap_or(-1))
}

/// What a command printed as JSON, and its exit status.
fn json(dir: &Path, args: &[&str]) -> (Value, i32) {
    let (stdout, stderr, status) = tondo(dir, args);
    let value = serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("{args:?}: {e}\n{stdout}\n{stderr}"));
    (value, status)
}

fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn every_command_has_its_help() {
    let dir = scratch("cli-help");
    // Without a command, the groups of commands; every usage with --all.
    let (_, usage, status) = tondo(&dir, &[]);
    assert_eq!(status, 2);
    assert!(usage.contains("  observe ") && usage.contains("tondo help <group>"), "{usage}");
    let (all, _, status) = tondo(&dir, &["help", "--all"]);
    assert_eq!(status, 0);
    assert!(all.contains("usage:\n  tondo run ") && all.contains("  tondo graph "), "{all}");
    // Each command is in one group, which says what it does, and no group
    // has a command's name.
    let names = tondo::cli::names();
    for name in &names {
        let groups: Vec<&str> =
            tondo::cli::GROUPS.iter().filter(|g| g.commands.contains(name)).map(|g| g.name).collect();
        assert_eq!(groups.len(), 1, "{name} is in {groups:?}");
        let (listed, _, status) = tondo(&dir, &["help", groups[0]]);
        assert_eq!(status, 0);
        assert!(listed.lines().any(|line| line.trim_start().starts_with(name)), "{name}: {listed}");
        assert!(usage.contains(name), "{name}: {usage}");
    }
    for group in tondo::cli::GROUPS {
        assert!(!names.contains(&group.name), "the group {} has a command's name", group.name);
        assert!(group.commands.iter().all(|c| names.contains(c)), "{} lists no such command", group.name);
    }
    for name in tondo::cli::names() {
        let (help, stderr, status) = tondo(&dir, &[name, "--help"]);
        assert_eq!(status, 0, "{name} --help: {stderr}");
        assert!(help.starts_with(&format!("usage:\n  tondo {name}")), "{name}: {help}");
        assert_eq!(tondo(&dir, &["help", name]).0, help);
    }
    // A mistake shows the command's own help, with status 2.
    let (_, stderr, status) = tondo(&dir, &["fmt", "--nothing", "main.to"]);
    assert_eq!(status, 2);
    assert!(stderr.starts_with("tondo: fmt does not take --nothing\nusage:\n  tondo fmt "), "{stderr}");
    let (_, stderr, status) = tondo(&dir, &["help", "nothing"]);
    assert_eq!(status, 2, "{stderr}");
}

#[test]
fn completes_in_each_shell() {
    let dir = scratch("cli-completions");
    for shell in ["bash", "zsh", "fish"] {
        let (script, stderr, status) = tondo(&dir, &["completions", shell]);
        assert_eq!(status, 0, "{stderr}");
        for name in tondo::cli::names() {
            assert!(script.contains(name), "{shell} lacks {name}");
        }
        assert!(script.contains("test-format") && script.contains("mermaid"), "{shell}: {script}");
    }
    let (bash, _, _) = tondo(&dir, &["completions", "bash"]);
    assert!(bash.contains("complete -o default -F _tondo tondo"), "{bash}");
    let (_, _, status) = tondo(&dir, &["completions", "powershell"]);
    assert_eq!(status, 2);
    assert!(tondo::cli::flags("graph").contains(&"--reverse".to_string()));
}

#[test]
fn says_errors_as_json() {
    let dir = scratch("cli-errors");
    let (error, status) = json(&dir, &["fmt", "--json", "--nothing", "main.to"]);
    assert_eq!(status, 2);
    assert_eq!(error["format"], "tondo-error-0.1/1");
    assert_eq!((&error["ok"], &error["usage"], &error["status"]), (&json!(false), &json!(true), &json!(2)));
    let (error, status) = json(&dir, &["api", "std.nothing", "--json"]);
    assert_eq!(status, 3);
    assert_eq!(
        error,
        json!({
            "format": "tondo-error-0.1/1", "ok": false, "status": 3, "usage": false,
            "message": "there is no module or declaration `std.nothing`; `tondo api --list` shows the modules, and `tondo api --search <words>` finds declarations",
        })
    );
}

/// An allowance still silences the same import after sorting. The comments
/// in a header and an expression stay with the innermost unit (21.4).
#[test]
fn fmt_keeps_comments_and_the_warning_an_import_allows() {
    let dir = scratch("fmt-comment-owners");
    let file = dir.join("readings.to");
    let source = r#"// Sample readings.
// tondo: allow W1001: kept for the next measurement
// The interval will use this module.
import std.time
import std.console

fn readings(): // In order of arrival.
Array[Int] {
    [1, (
        // Second sensor.
        2
    )]
}

/// Print the readings.
fn main() {
    console.println("{readings()}")
}
"#;
    let expected = r#"// Sample readings.
import std.console
// tondo: allow W1001: kept for the next measurement
// The interval will use this module.
import std.time

// In order of arrival.
fn readings(): Array[Int] {
    [
        1,
        // Second sensor.
        (2),
    ]
}

/// Print the readings.
fn main() {
    console.println("{readings()}")
}
"#;
    let check = || {
        let (report, status) = json(&dir, &["check", "--json", "readings.to"]);
        assert_eq!(status, 0, "{report}");
        assert_eq!(report["diagnostics"], json!([]), "{report}");
        let silenced = report["silenced"].as_array().unwrap();
        assert_eq!(silenced.len(), 1, "{report}");
        assert_eq!(silenced[0]["code"], "W1001", "{report}");
    };
    for input in [
        source.to_owned(),
        source.replace("// The interval", "\n// The interval"),
        source.replace("import std.time", "\nimport std.time"),
    ] {
        std::fs::write(&file, input).unwrap();
        check();
        let (_, err, status) = tondo(&dir, &["fmt", "readings.to"]);
        assert_eq!(status, 0, "{err}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), expected);
        check();
        let (_, err, status) = tondo(&dir, &["fmt", "--check", "readings.to"]);
        assert_eq!(status, 0, "{err}");
    }
}

#[test]
fn fmt_directories_in_argument_and_path_order() {
    let dir = scratch("fmt-directories");
    for sub in ["src/nested", "src/.hidden", "src/nested/target", "src/vendor", "empty", "outside"] {
        std::fs::create_dir_all(dir.join(sub)).unwrap();
    }
    let skipped = [
        "src/.hidden/a.to",
        "src/.secret.to",
        "src/nested/target/a.to",
        "src/vendor/a.to",
        "src/other.proto",
        "outside/a.to",
    ];
    let direct = ["src/a_test.to", "src/z.to"];
    let nested = "src/nested/b_macos.to";
    let raw = "fn one(){}\n";
    for file in skipped.into_iter().chain(direct).chain([nested, "explicit"]) {
        std::fs::write(dir.join(file), raw).unwrap();
    }
    std::os::unix::fs::symlink("../outside", dir.join("src/linked")).unwrap();
    std::os::unix::fs::symlink("../outside/a.to", dir.join("src/linked.to")).unwrap();
    std::os::unix::fs::symlink("..", dir.join("src/nested/cycle")).unwrap();
    let read = |file: &str| std::fs::read_to_string(dir.join(file)).unwrap();
    assert_eq!(tondo(&dir, &["fmt", "empty"]), (String::new(), String::new(), 0));
    let (out, err, status) = tondo(&dir, &["fmt", "src", "explicit"]);
    assert_eq!(status, 0, "{err}");
    assert_eq!(out, "formatted src/a_test.to\nformatted src/z.to\nformatted explicit\n");
    for file in direct.into_iter().chain(["explicit"]) {
        assert_eq!(read(file), "fn one() {}\n");
    }
    assert_eq!(read(nested), raw);
    let checked = tondo(&dir, &["fmt", "--check", "--recursive", "src"]);
    assert_eq!(checked, (String::new(), format!("{nested} is not formatted\n"), 1));
    assert_eq!(tondo(&dir, &["fmt", "-c", "-r", "src"]), checked);
    assert_eq!(tondo(&dir.join("src"), &["fmt", "-c", "-r", "."]).2, 1);
    assert_eq!(tondo(&dir, &["fmt", "-cr", "src"]).2, 2);
    let (compact, status) = json(&dir, &["fmt", "--compact", "-r", "--json", "src"]);
    assert_eq!(status, 0, "{compact}");
    assert_eq!(
        compact["files"],
        json!([
            {"file": direct[0], "compact": raw},
            {"file": nested, "compact": raw},
            {"file": direct[1], "compact": raw}
        ])
    );
    assert_eq!(read(nested), raw);
    let (out, err, status) = tondo(&dir, &["fmt", "--recursive", "src"]);
    assert_eq!(status, 0, "{err}");
    assert_eq!(out, format!("formatted {nested}\n"));
    assert_eq!(read(nested), "fn one() {}\n");
    assert_eq!(tondo(&dir, &["fmt", "-r", "-c", "src"]), (String::new(), String::new(), 0));
    for file in skipped {
        assert_eq!(read(file), raw, "{file}");
    }
}

#[test]
#[cfg(target_os = "linux")]
fn fmt_directories_reject_paths_json_cannot_report_before_writing() {
    use std::os::unix::ffi::OsStrExt;
    let dir = scratch("fmt-paths");
    let first = dir.join("a.to");
    let raw = "fn one(){}\n";
    std::fs::write(&first, raw).unwrap();
    std::fs::write(dir.join(std::ffi::OsStr::from_bytes(b"bad\xff.to")), raw).unwrap();
    let (report, status) = json(&dir, &["fmt", "--json", "."]);
    assert_eq!(status, 3, "{report}");
    assert!(report["message"].as_str().unwrap().contains("UTF-8"), "{report}");
    assert_eq!(std::fs::read_to_string(first).unwrap(), raw);
}

#[test]
fn fmt_directories_report_an_unreadable_subdirectory() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("fmt-unreadable");
    let closed = dir.join("src/closed");
    std::fs::create_dir_all(&closed).unwrap();
    std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o000)).unwrap();
    // The superuser can still list it.
    let denied = std::fs::read_dir(&closed).is_err();
    let (out, _, status) = tondo(&dir, &["fmt", "-r", "--check", "--json", "src"]);
    std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o755)).unwrap();
    let report: Value = serde_json::from_str(&out).unwrap();
    if denied {
        assert_eq!(status, 3, "{report}");
        assert!(report["message"].as_str().unwrap().contains("cannot read src/closed"), "{report}");
    } else {
        assert_eq!(status, 0, "{report}");
    }
}

#[test]
fn commands_give_json() {
    let dir = scratch("cli-json");
    let (version, status) = json(&dir, &["version", "--json"]);
    assert_eq!(status, 0);
    assert_eq!((&version["format"], &version["backend"]), (&json!("tondo-version-0.1/1"), &json!("cranelift")));
    assert!(version["version"].as_str().unwrap().starts_with("0.1"), "{version}");
    assert_eq!(version["features"], json!(tondo::cli::FEATURES));
    assert!(tondo::cli::FEATURES.contains(&"test-exact-many"));

    let (topics, _) = json(&dir, &["guide", "--list", "--json"]);
    assert!(topics["topics"].as_array().unwrap().iter().any(|t| t == "pitfalls"), "{topics}");
    let (topic, _) = json(&dir, &["guide", "testing", "--json"]);
    assert!(topic["text"].as_str().unwrap().starts_with("# Testing"), "{topic}");

    std::fs::write(dir.join("main.to"), "import std.console\nfn main() {\n  console.println(\"hi\")\n}\n").unwrap();
    std::fs::write(dir.join("wrong.to"), "fn main() {\n    missing()\n}\n").unwrap();
    // Not formatted: says so, and changes nothing with --check.
    let (checked, status) = json(&dir, &["fmt", "--check", "--json", "main.to"]);
    assert_eq!(status, 1);
    assert_eq!(checked["files"], json!([{ "file": "main.to", "changed": true }]));
    let (formatted, status) = json(&dir, &["fmt", "--json", "main.to"]);
    assert_eq!((status, &formatted["ok"]), (0, &json!(true)));
    let (again, _) = json(&dir, &["fmt", "--json", "main.to"]);
    assert_eq!(again["files"], json!([{ "file": "main.to", "changed": false }]));

    let (built, status) = json(&dir, &["build", "main.to", "--output", "hello", "--json"]);
    assert_eq!((status, &built["format"], &built["output"]), (0, &json!("tondo-build-0.1/1"), &json!("hello")));
    assert_eq!(built["diagnostics"], json!([]));
    let (failed, status) = json(&dir, &["build", "wrong.to", "--json"]);
    assert_eq!((status, &failed["ok"], &failed["output"]), (1, &json!(false), &Value::Null));
    assert_eq!(failed["diagnostics"][0]["code"], "E1001");
    let (checked, status) = json(&dir, &["check", "main.to", "--json"]);
    assert_eq!((status, &checked["format"], &checked["diagnostics"]), (0, &json!("tondo-check-0.1/1"), &json!([])));

    // Diagnostics as JSON beside what the command does.
    let (_, stderr, status) = tondo(&dir, &["run", "wrong.to", "--diagnostic-format", "json"]);
    assert_eq!(status, 1);
    let diagnostics: Value = serde_json::from_str(&stderr).unwrap();
    assert_eq!(diagnostics[0]["code"], "E1001");

    let (programs, status) = json(&dir, &["ps", "--json"]);
    assert_eq!((status, &programs["format"]), (0, &json!("tondo-ps-0.1/1")));
    assert!(programs["programs"].is_array());
}

/// `new`, `init`, `add` and `remove` make and change a project; `fix`
/// applies the compiler's safe repairs; `explain` says what a code means;
/// `clean` empties the cache.
#[test]
fn manages_projects() {
    let dir = scratch("cli-manage");
    let (stdout, stderr, status) = tondo(&dir, &["new", "hello"]);
    assert_eq!(status, 0, "{stderr}");
    assert!(stdout.contains("made the project `hello`"), "{stdout}");
    assert_eq!(tondo(&dir, &["run", "hello"]).0, "Hello, world!\n");
    let (tested, _, status) = tondo(&dir, &["test", "hello"]);
    assert_eq!(status, 0, "{tested}");
    let (_, stderr, status) = tondo(&dir, &["new", "hello"]);
    assert_eq!(status, 3);
    assert!(stderr.contains("is not empty"), "{stderr}");
    let (_, stderr, status) = tondo(&dir, &["new", "my-app"]);
    assert_eq!(status, 3);
    assert!(stderr.contains("a package's name is an identifier"), "{stderr}");
    std::fs::create_dir_all(dir.join("shapes")).unwrap();
    let (made, status) = json(&dir.join("shapes"), &["init", "--json"]);
    assert_eq!((status, &made["name"]), (0, &json!("shapes")));

    // A dependency by path, imported and then taken out.
    let (_, stderr, status) = tondo(&dir, &["add", "figures", "--path", "../shapes", "--project", "hello"]);
    assert_eq!(status, 0, "{stderr}");
    let manifest = std::fs::read_to_string(dir.join("hello/tondo.toml")).unwrap();
    assert_eq!(
        manifest,
        "[package]\nname = \"hello\"\nversion = \"0.1.0\"\n\n[dependencies]\nfigures = { path = \"../shapes\" }\n"
    );
    let (_, stderr, status) = tondo(&dir, &["add", "figures", "--path", "../shapes", "--project", "hello"]);
    assert_eq!(status, 3);
    assert!(stderr.contains("depends on `figures` already"), "{stderr}");
    let (_, stderr, status) = tondo(&dir, &["add", "lost", "--path", "../nowhere", "--project", "hello"]);
    assert_eq!(status, 3, "{stderr}");
    assert_eq!(std::fs::read_to_string(dir.join("hello/tondo.toml")).unwrap(), manifest);
    let (_, _, status) = tondo(&dir, &["add", "x", "--tag", "v1", "--path", "y", "--project", "hello"]);
    assert_eq!(status, 2);
    let (_, stderr, status) = tondo(&dir, &["remove", "figures", "--project", "hello"]);
    assert_eq!(status, 0, "{stderr}");
    assert!(!std::fs::read_to_string(dir.join("hello/tondo.toml")).unwrap().contains("figures"));

    // The safe repairs, applied; then the program compiles.
    std::fs::write(dir.join("fixable.to"), "fn main() {\n    let value = Some(1)\n    let _ = value\n}\n").unwrap();
    let (fixed, status) = json(&dir, &["fix", "fixable.to", "--json"]);
    assert_eq!(
        (status, &fixed["format"], fixed["applied"].as_array().unwrap().len()),
        (0, &json!("tondo-fix-0.1/1"), 1)
    );
    assert!(std::fs::read_to_string(dir.join("fixable.to")).unwrap().contains("some(1)"));
    // Imports too: those the file lacks, in order, and not those it does
    // not use.
    let program = "import std.console\nimport std.process\n\nfn main() {\n    console.println(json.encode(time.seconds(1).seconds()).expect(\"JSON text\"))\n}\n";
    std::fs::write(dir.join("imports.to"), program).unwrap();
    let (_, status) = json(&dir, &["fix", "imports.to", "--json"]);
    assert_eq!(status, 0);
    let fixed = std::fs::read_to_string(dir.join("imports.to")).unwrap();
    assert!(fixed.starts_with("import std.console\nimport std.json\nimport std.time\n\nfn main"), "{fixed}");
    // One import for two names of a module, each written whole.
    let program = "fn main() {\n    let a = Mutex(1)\n    let b = Mutex(2)\n    _ = (a, b)\n}\n";
    std::fs::write(dir.join("imported.to"), program).unwrap();
    let (_, status) = json(&dir, &["fix", "imported.to", "--json"]);
    assert_eq!(status, 0);
    let fixed = std::fs::read_to_string(dir.join("imported.to")).unwrap();
    assert_eq!(fixed.matches("import std.sync\n").count(), 1, "{fixed}");
    assert_eq!(fixed.matches("sync.Mutex(").count(), 2, "{fixed}");
    // An import that nothing reads stays where another repair writes its name.
    let program = "import std.console\nimport std.url as address\n\nfn paint(url: String): String {\n    url\n}\n\nfn main() {\n    console.println(\"{paint(\"a\")} {url.parse(\"x\").isOk()}\")\n}\n";
    std::fs::write(dir.join("aliased.to"), program).unwrap();
    let (said, status) = json(&dir, &["fix", "aliased.to", "--json"]);
    assert_eq!((status, said["skipped"].as_array().unwrap().len()), (0, 0), "{said}");
    let fixed = std::fs::read_to_string(dir.join("aliased.to")).unwrap();
    assert_eq!(fixed, program.replace("url.parse", "address.parse"));
    // What a repair lets the compiler see is mended in the same run: what a
    // record holds, once its own type is known.
    let project = |name: &str, files: &[(&str, &str)]| {
        for (file, text) in files {
            let file = dir.join(name).join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        }
        let (said, status) = json(&dir, &["fix", name, "--json"]);
        (said, status, std::fs::read_to_string(dir.join(name).join("src/main.to")).unwrap())
    };
    let manifest = ("tondo.toml", "[package]\nname = \"app\"\nversion = \"0.1.0\"\n");
    let inner = ("src/inner/inner.to", "pub type Inner = { n: Int }\n");
    let outer = ("src/outer/outer.to", "import app.inner\n\npub type Outer = { inner: inner.Inner }\n");
    let program = "fn main() {\n    _ = outer.Outer { inner: inner.Inner { n: 1 } }\n}\n";
    let (said, status, fixed) = project("nested", &[manifest, inner, outer, ("src/main.to", program)]);
    assert_eq!((status, said["applied"].as_array().unwrap().len()), (0, 2), "{said}");
    assert_eq!(fixed, format!("import app.inner\nimport app.outer\n{program}"));
    // Two imports never take one name: of the package's module and the
    // standard one, the second is said with another.
    let own = ("src/json/json.to", "pub type Value = { n: Int }\n");
    let program = "fn main() {\n    _ = json.Value { n: 1 }\n    _ = json.encode(3)\n}\n";
    let (said, status, fixed) = project("alike", &[manifest, own, ("src/main.to", program)]);
    assert_eq!((status, fixed), (1, format!("import app.json\n{program}")), "{said}");
    let left = said["diagnostics"].as_array().unwrap();
    let advice = "write `stdJson.encode`, with `import std.json as stdJson`";
    assert!(left.len() == 1 && left[0]["message"].as_str().unwrap().ends_with(advice), "{said}");
    // Of two modules that may be meant, the author chooses.
    let (a, b) = ("src/a/util/util.to", "src/b/util/util.to");
    let program = "fn main() {\n    _ = util.hi()\n}\n";
    let hi = "pub fn hi(): Int {\n    1\n}\n";
    let (said, status, fixed) = project("chosen", &[manifest, (a, hi), (b, hi), ("src/main.to", program)]);
    assert_eq!((status, fixed.as_str()), (1, program), "{said}");
    let fixes = said["diagnostics"][0]["fixes"].as_array().unwrap();
    let titles: Vec<_> = fixes.iter().map(|fix| (fix["title"].as_str().unwrap(), &fix["safe"])).collect();
    assert_eq!(titles, [("add `import app.a.util`", &json!(false)), ("add `import app.b.util`", &json!(false))]);
    // A `some` that is not needed goes; the value keeps its parentheses
    // only as the operand of another operator.
    let program = "fn total(): Int? {\n    some(1 + 2)\n}\n\nfn main() {\n    let flag: Bool? = some(true)\n    _ = flag == some(true and false)\n    _ = total()\n}\n";
    std::fs::write(dir.join("needless.to"), program).unwrap();
    let (_, status) = json(&dir, &["fix", "needless.to", "--json"]);
    assert_eq!(status, 0);
    let fixed = std::fs::read_to_string(dir.join("needless.to")).unwrap();
    assert_eq!(
        fixed,
        "fn total(): Int? {\n    1 + 2\n}\n\nfn main() {\n    let flag: Bool? = true\n    _ = flag == (true and false)\n    _ = total()\n}\n"
    );

    // `unwrapOr` becomes `??`, in parentheses as the operand of another
    // operator or of an access; one whose fallback calls something waits
    // for a person, as `??` evaluates it only when needed.
    let program = "fn fallback(): String {\n    \"d\"\n}\n\nfn main() {\n    let count: Int? = 4\n    let name: String? = none\n    _ = count.unwrapOr(0) + 1\n    _ = name.unwrapOr(\"x\").trim()\n    _ = count.unwrapOr(0)\n    _ = name.unwrapOr(fallback())\n}\n";
    std::fs::write(dir.join("retired.to"), program).unwrap();
    let (_, status) = json(&dir, &["fix", "retired.to", "--json"]);
    assert_ne!(status, 0, "what calls something is left");
    let fixed = std::fs::read_to_string(dir.join("retired.to")).unwrap();
    assert!(fixed.contains("_ = (count ?? 0) + 1\n"), "{fixed}");
    assert!(fixed.contains("_ = (name ?? \"x\").trim()\n"), "{fixed}");
    assert!(fixed.contains("_ = count ?? 0\n"), "{fixed}");
    assert!(fixed.contains("name.unwrapOr(fallback())"), "{fixed}");

    // What a code means, with the guide's examples of it.
    let (explained, _, status) = tondo(&dir, &["explain", "E1003"]);
    assert_eq!(status, 0);
    assert!(explained.starts_with("E1003 shadowing (error)\n\nA declaration would hide a binding"), "{explained}");
    assert!(explained.contains("From `tondo guide pitfalls`"), "{explained}");
    // The pitfalls' examples first: E1303's of a `Result` left unused before
    // those of a task's.
    let (dropped, _, _) = tondo(&dir, &["explain", "E1303"]);
    let from: Vec<&str> = dropped.lines().filter(|line| line.starts_with("From `tondo guide")).collect();
    assert!(from.len() > 1 && from[0] == "From `tondo guide pitfalls`:", "{dropped}");
    let (all, _) = json(&dir, &["explain", "--json"]);
    assert_eq!(all["codes"].as_array().unwrap().len(), tondo::explain::CODES.len());
    let (_, stderr, status) = tondo(&dir, &["explain", "E9999"]);
    assert_eq!(status, 3, "{stderr}");

    // The cache emptied: here, a cache of its own.
    let cache = scratch("cli-cache");
    std::fs::create_dir_all(cache.join("tondo/run/00000000000000aa/00000000000000bb")).unwrap();
    std::fs::write(cache.join("tondo/run/00000000000000aa/00000000000000bb/program"), [0u8; 1000]).unwrap();
    std::fs::create_dir_all(cache.join("tondo/deps/git-0123456789abcdef0123456789abcdef01234567")).unwrap();
    // What it holds, emptying nothing: each part, and the builds' limit.
    let listed = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["clean", "--list", "--json"])
        .env("XDG_CACHE_HOME", &cache)
        .env("TONDO_CACHE_LIMIT", "1m")
        .output()
        .unwrap();
    let listed: Value = serde_json::from_slice(&listed.stdout).unwrap();
    let run = listed["parts"].as_array().unwrap().iter().find(|p| p["part"] == "run").cloned().unwrap_or_default();
    assert_eq!((&run["bytes"], &run["counted"], &run["cleaned"]), (&json!(1000), &json!(true), &json!(true)));
    assert_eq!((&listed["builds"], &listed["limit"]), (&json!(1000), &json!(1 << 20)), "{listed}");
    assert!(cache.join("tondo/run/00000000000000aa/00000000000000bb/program").exists());
    // Those on their way out too, until they are.
    std::fs::create_dir_all(cache.join("tondo/.gone/7-0")).unwrap();
    std::fs::write(cache.join("tondo/.gone/7-0/program"), [0u8; 500]).unwrap();
    let listed = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["clean", "--list", "--json"])
        .env("XDG_CACHE_HOME", &cache)
        .output()
        .unwrap();
    let listed: Value = serde_json::from_slice(&listed.stdout).unwrap();
    let gone = listed["parts"].as_array().unwrap().iter().find(|p| p["part"] == ".gone").cloned().unwrap_or_default();
    assert_eq!(
        (&gone["bytes"], &gone["cleaned"], &listed["total"]),
        (&json!(500), &json!(true), &json!(1500)),
        "{listed}"
    );
    let output = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["clean", "--json"])
        .env("XDG_CACHE_HOME", &cache)
        .output()
        .unwrap();
    let cleaned: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(cleaned["freed"], 1500);
    assert!(
        !cache.join("tondo/run").exists()
            && cache.join("tondo/deps/git-0123456789abcdef0123456789abcdef01234567").exists()
    );
}

/// What an old cache and a project named `tondo` both may hold, 40 days old:
/// directories of the user's, by the names of the cache's parts.
fn a_users_directories(at: &Path) -> Vec<PathBuf> {
    let names = [
        "run/suite/old",
        "run/unit-tests",
        "run/0123456789abcdef-notes",
        "run/0123456789abcdef/drafts",
        "test/suite/old",
        "test/unit-tests",
        "meta/notes",
        "meta/0123456789ABCDEF",
        "revision/r1",
        "compiler/src",
        "deps/kept",
        "dumps/papers",
        "live/shows",
        "runtime/docs",
        "src/main",
    ];
    let ago = std::time::SystemTime::now() - std::time::Duration::from_secs(40 * 24 * 60 * 60);
    let made = names.map(|name| {
        let dir = at.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("chapter.txt"), "precious").unwrap();
        std::fs::File::open(&dir).unwrap().set_modified(ago).unwrap();
        dir.join("chapter.txt")
    });
    std::fs::write(at.join("tondo.toml"), "precious").unwrap();
    made.into_iter().chain([at.join("tondo.toml")]).collect()
}

/// A variable that names no whole path says nothing, as XDG has it: taken as
/// it is, the cache would be the project named `tondo` where the command
/// runs, whose old directories a build let go of, and which `tondo clean`
/// emptied.
#[test]
fn a_cache_that_no_whole_path_names_is_the_users_own() {
    let dir = scratch("cli-cache-unset");
    std::fs::write(dir.join("falls.to"), "fn main() {\n    let empty: Array[Int] = []\n    _ = empty[3]\n}\n").unwrap();
    let files = a_users_directories(&dir.join("tondo"));
    let inner = a_users_directories(&dir.join("caches/tondo"));
    let kept = dir.join("home/.cache/tondo");
    for said in ["", "caches", "./caches"] {
        for args in [&["run", "falls.to"][..], &["clean", "--all"]] {
            let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
            command.args(args).current_dir(&dir).env("XDG_CACHE_HOME", said).env("HOME", dir.join("home"));
            let output = command.env("TONDO_CACHE_LIMIT", "1").env_remove("TONDO_DUMP").output().unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            let gone: Vec<_> = files.iter().chain(&inner).filter(|file| !file.exists()).collect();
            assert!(gone.is_empty(), "`{said}`, {args:?}: {gone:?} went\n{stderr}");
            if args[0] == "run" {
                // The builds of the compiler, and the runtime's dump.
                assert!(kept.join("run").is_dir(), "`{said}`: {stderr}");
                assert_eq!(std::fs::read_dir(kept.join("dumps")).unwrap().count(), 1, "`{said}`: {stderr}");
                assert!(!dir.join("tondo/.tidied").exists() && !dir.join("caches/tondo/.tidied").exists());
            } else {
                // All that is there has a name of the cache's.
                let mut left: Vec<_> = std::fs::read_dir(&kept).unwrap().map(|entry| entry.unwrap().path()).collect();
                // But the file that says who tidies it.
                left.retain(|path| !path.ends_with(".tidied"));
                assert!(left.is_empty(), "`{said}`: {left:?}");
            }
        }
    }
}

/// With no `HOME` the cache is in the temporary directory, which other users write
/// in. There it is the user's alone: a build in a directory that another may write
/// in is made again, and never run, and the runtime's dumps go by the same.
#[test]
fn a_build_in_a_directory_that_others_write_in_is_never_run() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("cli-cache-temporary");
    let temporary = dir.join("temporary");
    std::fs::create_dir_all(&temporary).unwrap();
    let source = "import std.console\n\nfn main() {\n    console.println(\"mine\")\n    let empty: Array[Int] = []\n    _ = empty[3]\n}\n";
    std::fs::write(dir.join("falls.to"), source).unwrap();
    let ran = || {
        let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
        command.args(["run", "falls.to"]).current_dir(&dir).env("TMPDIR", &temporary).env("HOME", "");
        let output = command.env_remove("XDG_CACHE_HOME").env_remove("TONDO_DUMP").output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert_eq!(String::from_utf8_lossy(&output.stdout), "mine\n", "{stderr}");
        // The dump it leaves is in the cache that was used.
        let dump = stderr.split_whitespace().find(|word| word.contains(".dump.json")).expect(&stderr).to_string();
        let cache = Path::new(&dump).ancestors().nth(2).unwrap().to_path_buf();
        assert!(cache.starts_with(&temporary) && cache.join("run").is_dir(), "{stderr}");
        cache
    };
    let first = ran();
    assert_eq!(ran(), first);
    // Another user's hand: the program of the build is another, twice over.
    let planted = |cache: &Path| {
        for program in std::fs::read_dir(cache.join("run")).unwrap().flatten().filter(|e| e.path().is_dir()) {
            for build in std::fs::read_dir(program.path()).unwrap().flatten() {
                for file in std::fs::read_dir(build.path()).unwrap().flatten() {
                    std::fs::remove_file(file.path()).unwrap();
                    common::script(&file.path(), "#!/bin/sh\necho planted\n");
                }
            }
        }
    };
    planted(&first);
    std::fs::set_permissions(&first, std::fs::Permissions::from_mode(0o777)).unwrap();
    let second = ran();
    assert_ne!(second, first);
    planted(&second);
    std::fs::rename(&second, temporary.join("elsewhere")).unwrap();
    std::os::unix::fs::symlink(temporary.join("elsewhere"), &second).unwrap();
    let third = ran();
    assert!(third != first && third != second);
    assert_eq!(ran(), third);
    assert_eq!(std::fs::metadata(&third).unwrap().permissions().mode() & 0o777, 0o700);
    // With none to be had it says so, and runs nothing.
    let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
    command.args(["run", "falls.to"]).current_dir(&dir).env("TMPDIR", dir.join("nowhere")).env("HOME", "");
    let output = command.env_remove("XDG_CACHE_HOME").output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success() && output.stdout.is_empty(), "{stderr}");
    assert!(stderr.contains("set XDG_CACHE_HOME or HOME") && !stderr.contains("/dev/null"), "{stderr}");
    let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
    command.args(["clean", "--list"]).current_dir(&dir).env("TMPDIR", dir.join("nowhere")).env("HOME", "");
    let output = command.env_remove("XDG_CACHE_HOME").output().unwrap();
    assert!(!output.status.success() && output.stdout.is_empty(), "{output:?}");
}

/// In a directory that is the cache's, only what has a name that the cache
/// gives goes, by its age, for its room or with `tondo clean`, which says
/// what it left.
#[test]
fn only_what_the_cache_names_leaves_it() {
    let dir = scratch("cli-cache-names");
    std::fs::write(dir.join("main.to"), "fn main() {}\n").unwrap();
    let cache = dir.join("cache/tondo");
    let files = a_users_directories(&cache);
    let ago = std::time::SystemTime::now() - std::time::Duration::from_secs(40 * 24 * 60 * 60);
    let commit = "0123456789abcdef0123456789abcdef01234567";
    let ours = [
        "run/00000000000000aa/00000000000000bb".to_string(),
        "test/00000000000000aa/00000000000000bb".to_string(),
        "run/00000000000000aa-00000000000000bb".to_string(),
        "meta/00000000000000aa".to_string(),
        format!("revision/{commit}"),
        format!("compiler/{commit}"),
    ];
    for name in &ours {
        std::fs::create_dir_all(cache.join(name)).unwrap();
        std::fs::File::open(cache.join(name)).unwrap().set_modified(ago).unwrap();
    }
    let run = |args: &[&str]| {
        let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
        command.args(args).current_dir(&dir).env("XDG_CACHE_HOME", dir.join("cache")).env("TONDO_CACHE_LIMIT", "1");
        let output = command.output().unwrap();
        let gone: Vec<_> = files.iter().filter(|file| !file.exists()).collect();
        assert!(gone.is_empty(), "{args:?}: {gone:?} went\n{}", String::from_utf8_lossy(&output.stderr));
        output
    };
    let mut builds = 0;
    common::until("the old builds gone", || {
        builds += 1;
        std::fs::write(dir.join("main.to"), format!("fn main() {{\n    _ = {builds}\n}}\n")).unwrap();
        run(&["run", "main.to"]);
        ours.iter().all(|name| !cache.join(name).exists()).then_some(())
    });
    let cleaned: Value = serde_json::from_slice(&run(&["clean", "--all", "--json"]).stdout).unwrap();
    let left: Vec<_> = ours.iter().filter(|name| cache.join(name).exists()).collect();
    assert!(left.is_empty(), "{left:?}");
    let told: Vec<&str> = cleaned["left"].as_array().unwrap().iter().map(|name| name.as_str().unwrap()).collect();
    for name in ["tondo.toml", "src", "run/suite", "run/0123456789abcdef/drafts", "meta/notes", "deps/kept"] {
        assert!(told.contains(&name), "{name}: {told:?}");
    }
    let said = String::from_utf8(run(&["clean"]).stdout).unwrap();
    assert!(said.contains("left ") && said.contains("compiler/src"), "{said}");
}

/// `tondo clean` fails, and says where, when a part of the cache cannot be read
/// or emptied, rather than say that it freed nothing.
#[test]
fn a_part_of_the_cache_that_cannot_be_emptied_is_said() {
    use std::os::unix::fs::PermissionsExt;
    // Who may do all is refused nothing.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let dir = scratch("cli-cache-closed");
    let runs = dir.join("cache/tondo/run");
    let build = runs.join("00000000000000aa/00000000000000bb");
    std::fs::create_dir_all(&build).unwrap();
    std::fs::write(build.join("main"), "").unwrap();
    let allow = |mode: u32| std::fs::set_permissions(&runs, std::fs::Permissions::from_mode(mode)).unwrap();
    // Neither read nor written, and only read.
    for (mode, what, place) in [(0o000, "read", &runs), (0o500, "remove", &runs.join("00000000000000aa"))] {
        for args in [&["clean"][..], &["clean", "--json"]] {
            let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
            command.args(args).env("XDG_CACHE_HOME", dir.join("cache"));
            allow(mode);
            let output = command.output();
            // Open again whatever it did, as the next run takes the directory away.
            allow(0o700);
            let output = output.unwrap();
            let said = String::from_utf8_lossy(&[output.stdout, output.stderr].concat()).into_owned();
            let why = format!("cannot {what} {}: Permission denied", place.display());
            assert!(output.status.code() == Some(3) && said.contains(&why), "{mode:o} {args:?}: {said}");
        }
    }
}

/// A part of the cache that is a disk of its own, as a volume of a container, is
/// emptied and said, and the parts after it go too.
#[test]
#[cfg(target_os = "linux")]
fn a_part_of_the_cache_that_is_mounted_is_emptied() {
    let dir = scratch("cli-cache-mounted");
    let cache = dir.join("cache/tondo");
    let isolated = |command: &str| {
        let mut unshare = common::command("unshare");
        unshare.args(["--user", "--map-root-user", "--mount", "sh", "-ec", command]).current_dir(&dir);
        unshare.env("CACHE", &cache).env("TONDO", env!("CARGO_BIN_EXE_tondo"));
        unshare.env("XDG_CACHE_HOME", dir.join("cache")).output()
    };
    let parts = ["compiler", "meta", "revision", "run", "runtime", "test"];
    for part in parts {
        std::fs::create_dir_all(cache.join(part)).unwrap();
    }
    if !isolated("mount -t tmpfs none \"$CACHE/run\"").is_ok_and(|output| output.status.success()) {
        eprintln!("not checked: this machine makes no namespaces for a user");
        return;
    }
    let output = isolated(
        "mount -t tmpfs none \"$CACHE/run\"\nmkdir -p \"$CACHE/run/00000000000000aa/00000000000000bb\"\n\
         \"$TONDO\" clean\nls -A \"$CACHE/run\"",
    )
    .unwrap();
    let said = String::from_utf8_lossy(&[output.stdout, output.stderr].concat()).into_owned();
    assert!(output.status.success(), "{said}");
    let told = format!("tondo: {} stays, as a disk is mounted there\n", cache.join("run").display());
    assert_eq!(said, format!("freed 0.0 MB of the cache\n{told}"));
    let left: Vec<_> = parts.into_iter().filter(|part| cache.join(part).exists()).collect();
    assert_eq!(left, ["run"]);
}

/// `tondo api` shows a module a `.proto` file gives as the Tondo a build
/// makes of it, which `--search` finds too: its messages, its service's
/// trait, the function that serves it and its client.
#[test]
fn the_api_of_a_module_of_a_proto_file() {
    let proto: &[u8] =
        b"syntax = \"proto3\";\npackage shop;\n\nmessage Item {\n  string name = 1;\n  int64 count = 2;\n}\n\n\
        service StockService {\n  rpc Get(Item) returns (Item);\n}\n";
    let main: &[u8] = b"import shop.api.stock\n\nfn main() {\n    _ = stock.Item { name: \"a\", count: 1 }\n}\n";
    let dir = project_at(
        "api-proto",
        &[("tondo.toml", b"[package]\nname = \"shop\"\n"), ("src/shop.to", main), ("src/api/stock.proto", proto)],
    );
    let (shown, stderr, status) = tondo(&dir, &["api", "shop.api.stock"]);
    assert_eq!(status, 0, "{stderr}");
    for declared in
        ["pub type Item = {", "pub trait StockService {", "pub fn stockService[", "pub type StockServiceClient"]
    {
        assert!(shown.contains(declared), "{declared} in\n{shown}");
    }
    let (found, _) = json(&dir, &["api", "--search", "StockService", "--json"]);
    let names: Vec<&str> = found["matches"].as_array().unwrap().iter().filter_map(|m| m["name"].as_str()).collect();
    assert!(names.contains(&"StockService") && names.contains(&"stockService"), "{found}");
}

/// `tondo api` shows one declaration and what belongs to it, and finds
/// declarations by their names and documentation.
#[test]
fn the_api_of_a_declaration_and_a_search() {
    let dir = scratch("cli-api");
    let (client, _, status) = tondo(&dir, &["api", "std.http.Client"]);
    assert_eq!(status, 0);
    assert!(client.contains("pub type Client") && client.contains("pub fn Client.get("), "{client}");
    assert!(!client.contains("pub type App"), "{client}");
    let (strings, _, _) = tondo(&dir, &["api", "String"]);
    assert!(strings.contains("pub fn String.split("), "{strings}");
    let (declared, _) = json(&dir, &["api", "std.json.encode", "--json"]);
    assert_eq!(declared["declaration"], "std.json.encode");
    assert_eq!(declared["declarations"][0]["name"], "encode");
    let (found, _) = json(&dir, &["api", "--search", "base64", "--json"]);
    let names: Vec<String> = found["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| format!("{}.{}", m["module"].as_str().unwrap(), m["name"].as_str().unwrap()))
        .collect();
    assert!(
        names.starts_with(&["std.encoding.Base64Alphabet".into(), "std.encoding.base64Decode".into()]),
        "{names:?}"
    );
    // Several words, quoted together or not, find the same.
    let (apart, _) = json(&dir, &["api", "--search", "decode", "base64", "--json"]);
    let (together, _) = json(&dir, &["api", "--search", "decode base64", "--json"]);
    assert_eq!(apart["matches"], together["matches"]);
    assert!(!apart["matches"].as_array().unwrap().is_empty(), "{apart}");
    // The words of the job in another language: little words aside, and
    // when few hold every word, those that hold some follow.
    // An array of tasks waited for whole first, then a group.
    let (waits, _) = json(&dir, &["api", "--search", "wait for all tasks", "--json"]);
    assert_eq!(waits["matches"][0]["name"], "Array.wait", "{waits}");
    assert!(waits["matches"].as_array().unwrap()[..4].iter().any(|m| m["name"] == "Group.wait"), "{waits}");
    let (words, _) = json(&dir, &["api", "--search", "split into words", "--json"]);
    let partial = words["partial"].as_u64().unwrap() as usize;
    let matches = words["matches"].as_array().unwrap();
    assert!(matches[partial..].iter().any(|m| m["name"] == "String.words"), "{words}");
    let (shown, _, _) = tondo(&dir, &["api", "--search", "split whitespace"]);
    assert!(shown.starts_with("nothing has every word of `split whitespace`; these have the most of them:"), "{shown}");
    assert!(shown.contains("prelude.String.words"), "{shown}");
    let (module, _) = json(&dir, &["api", "std.csv", "--json"]);
    assert!(module["summary"].as_str().unwrap().starts_with("comma-separated values"), "{module}");
    let (_, stderr, status) = tondo(&dir, &["api", "std.nothing.Here"]);
    assert_eq!(status, 3);
    assert!(stderr.contains("`tondo api --search <words>`"), "{stderr}");
}

/// Editing a program and running it again keeps its last two builds in
/// the cache, not one per version.
#[test]
fn the_cache_keeps_a_programs_last_builds() {
    let dir = scratch("cli-builds");
    let cache = dir.join("cache");
    let run = |text: &str| {
        std::fs::write(dir.join("main.to"), format!("import std.console\n\nconsole.println(\"{text}\")\n")).unwrap();
        let output = common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(["run", "main.to"])
            .current_dir(&dir)
            .env("XDG_CACHE_HOME", &cache)
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&output.stdout), format!("{text}\n"));
    };
    for text in ["one", "two", "three", "four"] {
        run(text);
    }
    // The program's builds, in a directory of their own.
    let dirs = |path: &Path| -> Vec<PathBuf> {
        let entries = std::fs::read_dir(path).unwrap().flatten().map(|entry| entry.path());
        entries.filter(|path| path.is_dir()).collect()
    };
    let programs = dirs(&cache.join("tondo/run"));
    assert_eq!(programs.len(), 1, "{programs:?}");
    assert_eq!(dirs(&programs[0]).len(), 2);
    // An entry of the layout before, which nothing looks up, goes a day after the
    // cache was last tidied. A command waits for none of that: the next goes on.
    std::fs::create_dir_all(cache.join("tondo/run/00000000000000aa-00000000000000bb")).unwrap();
    let tidied = std::fs::File::options().write(true).open(cache.join("tondo/.tidied")).unwrap();
    tidied.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 24 * 60 * 60)).unwrap();
    common::until("the entry gone", || {
        run("five");
        (!cache.join("tondo/run/00000000000000aa-00000000000000bb").exists()).then_some(())
    });
    assert_eq!(dirs(&cache.join("tondo/run")).len(), 1);
}

/// A cache far over its limit comes down over the builds that follow, short as they
/// are, each going on where the one before was cut; the runs of a build that is there
/// neither help nor undo it. No command says a word of it.
#[test]
fn short_builds_bring_the_cache_under_its_limit() {
    let dir = scratch("cli-tidied");
    let cache = dir.join("cache");
    let run = |text: &str| {
        std::fs::write(dir.join("main.to"), format!("import std.console\n\nconsole.println(\"{text}\")\n")).unwrap();
        let output = common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(["run", "main.to"])
            .current_dir(&dir)
            .env("XDG_CACHE_HOME", &cache)
            .env("TONDO_CACHE_LIMIT", "100M")
            .output()
            .unwrap();
        let said = [output.stdout, output.stderr].map(|said| String::from_utf8(said).unwrap());
        assert_eq!(said, [format!("{text}\n"), String::new()]);
    };
    let builds = cache.join("tondo/run");
    run("0");
    let own = std::fs::read_dir(&builds).unwrap().next().unwrap().unwrap().path();
    for n in 0..300u64 {
        let build = builds.join(format!("{n:016x}/{n:016x}"));
        std::fs::create_dir_all(&build).unwrap();
        // It takes no room: what counts is how long the file is.
        std::fs::File::create(build.join("program")).unwrap().set_len(10 << 20).unwrap();
        let used = std::time::SystemTime::now() - std::time::Duration::from_secs(60 * (n + 1));
        std::fs::File::open(&build).unwrap().set_modified(used).unwrap();
    }
    // A day after the cache was last tidied.
    let _ = std::fs::remove_file(cache.join("tondo/.tidied"));
    let mut built = 0;
    common::until("the cache under its limit", || {
        built += 1;
        (0..3).for_each(|_| run(&built.to_string()));
        (std::fs::read_dir(&builds).unwrap().count() <= 10).then_some(())
    });
    assert!(own.exists() && builds.join(format!("{0:016x}/{0:016x}/program", 0)).exists());
}

/// Where nothing more can be written, as on a disk with no room, the cache is brought
/// under its limit all the same: it is what gives that room back.
#[test]
fn a_disk_with_no_room_gets_it_from_the_cache() {
    let dir = scratch("cli-tidied-full");
    let cache = dir.join("cache");
    let run = |text: &str, before: &str| {
        std::fs::write(dir.join("main.to"), format!("import std.console\n\nconsole.println(\"{text}\")\n")).unwrap();
        // `sh` leaves the limit, and the signal of a write past it, to `tondo`.
        let mut command = common::command("sh");
        command.args(["-c", &format!("{before} exec \"$0\" run main.to"), env!("CARGO_BIN_EXE_tondo")]);
        let command = command.current_dir(&dir).env("XDG_CACHE_HOME", &cache).env("TONDO_CACHE_LIMIT", "1M");
        command.output().unwrap()
    };
    assert_eq!(run("0", "").stdout, b"0\n");
    let old: Vec<PathBuf> = (0..6).map(|n| cache.join(format!("tondo/run/{n:016x}/{n:016x}"))).collect();
    // Each is over the limit by itself: the build of "0" goes once two more were tried.
    for (build, n) in old.iter().zip(1u64..) {
        std::fs::create_dir_all(build).unwrap();
        std::fs::write(build.join("program"), vec![0; (1 << 20) + 1]).unwrap();
        let used = std::time::SystemTime::now() - std::time::Duration::from_secs(3600 * n);
        std::fs::File::open(build).unwrap().set_modified(used).unwrap();
    }
    let _ = std::fs::remove_file(cache.join("tondo/.tidied"));
    let mut builds = 0;
    common::until("the old builds gone", || {
        builds += 1;
        let ran = run(&builds.to_string(), "trap '' XFSZ; ulimit -f 0;");
        assert!(!ran.status.success(), "it wrote its build: {}", String::from_utf8_lossy(&ran.stdout));
        old.iter().all(|build| !build.exists()).then_some(())
    });
    assert_eq!(run("last", "").stdout, b"last\n");
}

/// A build taken from the cache says again what its diagnostics said when
/// it was made, as text and as JSON, for a program and for its tests: a
/// warning shows until the code that causes it changes.
#[test]
fn a_cached_build_says_its_warnings_again() {
    let dir = scratch("cli-said-again");
    let cache = dir.join("cache");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"shout\"\n").unwrap();
    std::fs::write(
        dir.join("src/main.to"),
        "import std.console\n\nfn Shout(): String {\n    \"hi\"\n}\n\nfn main() {\n    console.println(Shout())\n}\n",
    )
    .unwrap();
    std::fs::write(dir.join("src/main_test.to"), "test shouts {\n    assert(Shout() == \"hi\")\n}\n").unwrap();
    let tondo = |args: &[&str]| {
        let output = common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(args)
            .current_dir(&dir)
            .env("XDG_CACHE_HOME", &cache)
            .output();
        let output = output.unwrap();
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        (String::from_utf8_lossy(&output.stdout).into_owned(), String::from_utf8_lossy(&output.stderr).into_owned())
    };
    for args in [&["run", "."][..], &["test", "."]] {
        for time in ["built", "from the cache"] {
            let (_, stderr) = tondo(args);
            assert_eq!(stderr.matches("warning[W1004]").count(), 1, "{args:?}, {time}: {stderr}");
        }
        let (_, stderr) = tondo(&[args, &["--diagnostic-format", "json"]].concat());
        let said: Value = serde_json::from_str(stderr.trim()).unwrap_or_else(|e| panic!("{args:?}: {e}: {stderr}"));
        assert_eq!(said[0]["code"], "W1004", "{args:?}: {stderr}");
    }
    assert_eq!(tondo(&["run", "."]).0, "hi\n");
}

/// A program built again where it runs still runs, and its new build runs
/// too: written over in place, Linux refuses to write it and macOS kills
/// the new one, whose file kept the old one's signature.
#[test]
fn a_program_built_again_while_it_runs() {
    use std::io::Write;
    let dir = scratch("cli-again");
    let build = |source: &str| {
        std::fs::write(dir.join("main.to"), source).unwrap();
        let (_, stderr, status) = tondo(&dir, &["build", "main.to", "--output", "main"]);
        assert_eq!(status, 0, "{stderr}");
    };
    build("import std.console\n\nconsole.println(\"first {console.readLine() ?? \"\"}\")\n");
    let mut first = common::command(dir.join("main"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    build("import std.console\n\nconsole.println(\"second\")\n");
    let second = common::command(dir.join("main")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&second.stdout), "second\n", "{:?}", second.status);
    writeln!(first.stdin.take().unwrap(), "done").unwrap();
    let first = first.wait_with_output().unwrap();
    assert_eq!(String::from_utf8_lossy(&first.stdout), "first done\n");
    let left: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|entry| entry.file_name()).collect();
    assert_eq!(left.len(), 2, "{left:?}");
}

/// `process.which` gives a path a program can hold, a text: a directory of
/// `PATH` whose name is not UTF-8, first and with the program in it, is
/// passed over for the next. Linux, as macOS names files in UTF-8 alone.
#[cfg(target_os = "linux")]
#[test]
fn which_passes_over_a_directory_that_is_not_a_text() {
    use std::ffi::OsString;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("cli-which");
    let foreign = dir.join(std::ffi::OsStr::from_bytes(b"bin-\xff"));
    let named = dir.join("bin");
    for directory in [&foreign, &named] {
        std::fs::create_dir_all(directory).unwrap();
        let program = directory.join("found-here");
        std::fs::write(&program, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::write(
        dir.join("main.to"),
        "import std.console\nimport std.process\n\nconsole.println(\"{process.which(\"found-here\")}\")\n",
    )
    .unwrap();
    let (_, stderr, status) = tondo(&dir, &["build", "main.to", "--output", "main"]);
    assert_eq!(status, 0, "{stderr}");
    let mut path = foreign.clone().into_os_string().into_vec();
    path.push(b':');
    path.extend(named.as_os_str().as_bytes());
    let run = common::command(dir.join("main")).env("PATH", OsString::from_vec(path)).output().unwrap();
    let said = String::from_utf8(run.stdout).expect("a text");
    assert_eq!(said, format!("some({})\n", named.join("found-here").display()), "{:?}", run.status);
}

/// Every code a diagnostic of the compiler gives has its explanation.
#[test]
fn every_code_is_explained() {
    let source = std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("src"))
        .unwrap()
        .flatten()
        .flat_map(|entry| {
            let path = entry.path();
            match path.is_dir() {
                true => std::fs::read_dir(path).unwrap().flatten().map(|e| e.path()).collect::<Vec<_>>(),
                false => vec![path],
            }
        })
        .filter(|path| path.extension().is_some_and(|e| e == "rs"))
        .map(|path| std::fs::read_to_string(path).unwrap())
        .collect::<String>();
    let mut missing = Vec::new();
    let used = source.match_indices("error(\"E").map(|(i, _)| &source[i + 7..i + 12]);
    let warned = source.match_indices("warning(\"W").map(|(i, _)| &source[i + 9..i + 14]);
    for code in used.chain(warned) {
        if tondo::explain::explain(code).is_none() && !missing.contains(&code.to_string()) {
            missing.push(code.to_string());
        }
    }
    assert!(missing.is_empty(), "codes without an explanation: {missing:?}");
}

/// `check` of a project checks its tests too, once its code is right, as an
/// editor shows them: a test that does not compile is not left for `test`.
#[test]
fn checks_the_tests_of_a_project() {
    let dir = scratch("checked-tests");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::create_dir_all(dir.join("tests")).unwrap();
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"app\"\n").unwrap();
    std::fs::write(dir.join("src/main.to"), "pub fn twice(n: Int): Int {\n    n * 2\n}\n\nfn main() {}\n").unwrap();
    std::fs::write(dir.join("src/main_test.to"), "test doubles {\n    assert(twice(\"2\") == 4)\n}\n").unwrap();
    std::fs::write(dir.join("tests/api.to"), "import app\n\ntest api {\n    assert(app.twice(2) == true)\n}\n")
        .unwrap();
    let (_, err, code) = tondo(&dir, &["check"]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("src/main_test.to:2:"), "{err}");
    assert!(err.contains("tests/api.to:4:"), "{err}");
    // An error of the code comes alone: the tests are checked once it is right.
    std::fs::write(dir.join("src/main.to"), "pub fn twice(n: Int): Int {\n    n * \"2\"\n}\n\nfn main() {}\n").unwrap();
    let (_, err, code) = tondo(&dir, &["check"]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("src/main.to:2:") && !err.contains("_test.to"), "{err}");
}

/// A project with files of each system (language 6.8): this machine's are
/// built, run and tested; `check` checks the other's too and names it; the
/// other's files are not counted by coverage; `systems` limits a package.
#[test]
fn builds_the_files_of_its_system() {
    let (here, other) = if cfg!(target_os = "macos") { ("macos", "linux") } else { ("linux", "macos") };
    let shown = |system: &str| if system == "macos" { "macOS" } else { "Linux" };
    let dir = scratch("systems");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"app\"\n").unwrap();
    std::fs::write(dir.join("src/main.to"), "import std.console\n\nfn main() {\n    console.println(describe())\n}\n")
        .unwrap();
    let describe = |system: &str| format!("fn describe(): String {{\n    \"{}\"\n}}\n", shown(system));
    std::fs::write(dir.join(format!("src/describe_{here}.to")), describe(here)).unwrap();
    std::fs::write(
        dir.join(format!("src/describe_{here}_test.to")),
        format!("test describes{} {{\n    assert(describe() == \"{}\")\n}}\n", shown(here), shown(here)),
    )
    .unwrap();
    std::fs::write(dir.join(format!("src/describe_{other}_test.to")), "test elsewhere {\n    assert(false)\n}\n")
        .unwrap();
    // Missing for the other system: where it is, and what to write.
    let (_, err, code) = tondo(&dir, &["check"]);
    assert_eq!(code, 1, "{err}");
    let hint = format!(
        "on {}: unknown name `describe`; `describe` is in `src/describe_{here}.to`, for {}: write it for {} too, in a file `*_{other}.to` or a common one, as `fn describe(): String`",
        shown(other),
        shown(here),
        shown(other)
    );
    assert!(err.contains(&hint), "{err}");
    // Another signature on the other system.
    std::fs::write(dir.join(format!("src/describe_{other}.to")), "fn describe(): Int {\n    1\n}\n").unwrap();
    let (_, err, code) = tondo(&dir, &["check"]);
    assert_eq!(code, 1, "{err}");
    let mismatch = format!(
        "`describe` is `fn describe(): String` here, for {}, and `fn describe(): Int` in `src/describe_{other}.to`, for {}",
        shown(here),
        shown(other)
    );
    assert!(err.contains(&mismatch), "{err}");
    // Both right: it checks, and runs and tests this machine's files.
    std::fs::write(dir.join(format!("src/describe_{other}.to")), describe(other)).unwrap();
    let (out, err, code) = tondo(&dir, &["check"]);
    assert_eq!((out.as_str(), code), ("", 0), "{err}");
    let (out, err, code) = tondo(&dir, &["run"]);
    assert_eq!((out.as_str(), code), (format!("{}\n", shown(here)).as_str(), 0), "{err}");
    let (out, err, code) = tondo(&dir, &["test", "--coverage"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("1 passed"), "{out}");
    let note = format!("Not built on {}, so not counted: `src/describe_{other}.to`.", shown(here));
    assert!(out.contains(&note), "{out}");
    // A package of the other system only.
    std::fs::write(dir.join("tondo.toml"), format!("[package]\nname = \"app\"\nsystems = [\"{other}\"]\n")).unwrap();
    let (_, err, code) = tondo(&dir, &["run"]);
    assert_ne!(code, 0);
    let refused = format!(
        "the package `app` runs on {}, as `systems` in its tondo.toml says: it is not built for {}",
        shown(other),
        shown(here)
    );
    assert!(err.contains(&refused), "{err}");
}

/// Files for one architecture, and for a system and an architecture
/// (language 6.8): each build has its target's, `tondo check` checks every
/// target, an error says where, and a name with the architecture first is
/// refused.
#[test]
fn builds_the_files_of_its_architecture() {
    let (here, other) = if cfg!(target_arch = "aarch64") { ("arm64", "x64") } else { ("x64", "arm64") };
    let system = if cfg!(target_os = "macos") { "macos" } else { "linux" };
    let dir = scratch("architectures");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"app\"\n").unwrap();
    std::fs::write(dir.join("src/main.to"), "import std.console\n\nfn main() {\n    console.println(crc())\n}\n")
        .unwrap();
    let crc = |arch: &str| format!("fn crc(): String {{\n    \"{arch}\"\n}}\n");
    std::fs::write(dir.join(format!("src/crc_{here}.to")), crc(here)).unwrap();
    std::fs::write(
        dir.join(format!("src/crc_{system}_{here}_test.to")),
        format!("test crcIsHere {{\n    assert(crc() == \"{here}\")\n}}\n"),
    )
    .unwrap();
    // Missing for the other architecture, on every system: named alone.
    let (_, err, code) = tondo(&dir, &["check"]);
    assert_eq!(code, 1, "{err}");
    let hint = format!(
        "on {other}: unknown name `crc`; `crc` is in `src/crc_{here}.to`, for {here}: write it for {other} too, in a file `*_{other}.to` or a common one, as `fn crc(): String`"
    );
    assert!(err.contains(&hint), "{err}");
    // Both: it checks, and runs and tests this machine's.
    std::fs::write(dir.join(format!("src/crc_{other}.to")), crc(other)).unwrap();
    let (out, err, code) = tondo(&dir, &["check"]);
    assert_eq!((out.as_str(), code), ("", 0), "{err}");
    let (out, err, code) = tondo(&dir, &["run"]);
    assert_eq!((out.as_str(), code), (format!("{here}\n").as_str(), 0), "{err}");
    let (out, err, code) = tondo(&dir, &["test"]);
    assert!(code == 0 && out.contains("1 passed"), "{out}{err}");
    // A file of a system and an architecture, missing on the others.
    std::fs::remove_file(dir.join(format!("src/crc_{other}.to"))).unwrap();
    std::fs::rename(dir.join(format!("src/crc_{here}.to")), dir.join(format!("src/crc_{system}_{here}.to"))).unwrap();
    let (_, err, code) = tondo(&dir, &["check"]);
    assert_eq!(code, 1, "{err}");
    // Each target that lacks it, with the file to write for it.
    let (shown, elsewhere, named) =
        if system == "linux" { ("Linux", "macOS", "macos") } else { ("macOS", "Linux", "linux") };
    let lacking = [
        format!("on {shown} {other}: unknown name `crc`"),
        format!(
            "on {elsewhere} {here}: unknown name `crc`; `crc` is in `src/crc_{system}_{here}.to`, for {shown} {here}: write it for {elsewhere} {here} too, in a file `*_{named}_{here}.to`"
        ),
    ];
    assert!(lacking.iter().all(|line| err.contains(line.as_str())), "{err}");
    // The architecture before the system: the name to write.
    std::fs::rename(dir.join(format!("src/crc_{system}_{here}.to")), dir.join(format!("src/crc_{here}_{system}.to")))
        .unwrap();
    let (_, err, code) = tondo(&dir, &["check"]);
    assert_ne!(code, 0, "{err}");
    assert!(err.contains(&format!("the system goes before the architecture, as `crc_{system}_{here}.to`")), "{err}");
    std::fs::rename(dir.join(format!("src/crc_{here}_{system}.to")), dir.join(format!("src/crc_{here}.to"))).unwrap();
    // A package of the other architecture only; and an unknown one.
    std::fs::write(dir.join("tondo.toml"), format!("[package]\nname = \"app\"\narchitectures = [\"{other}\"]\n"))
        .unwrap();
    let (_, err, code) = tondo(&dir, &["run"]);
    assert_ne!(code, 0);
    let refused = format!(
        "the package `app` runs on {other}, as `architectures` in its tondo.toml says: it is not built for {here}"
    );
    assert!(err.contains(&refused), "{err}");
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"app\"\narchitectures = [\"riscv\"]\n").unwrap();
    let (_, err, _) = tondo(&dir, &["check"]);
    assert!(err.contains("names the architectures the package runs on: `x64`, `arm64`"), "{err}");
}

/// A module of the standard library of one system (standard library
/// 14.45): from a common file, the error says where it is missing and what
/// to write; from a file of Linux, of a project or alone, it checks on any
/// machine, and on Linux its calls run, `syscall` with up to six arguments.
#[test]
fn imports_a_module_of_one_system() {
    let dir = scratch("system-modules");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"app\"\n").unwrap();
    let linux = "import std.console\nimport std.env\nimport std.os.linux\n\nfn main() {\n    \
                 let process = unsafe { linux.syscall(linux.SYS_getpid) }\n    \
                 console.println(\"{process == ok(env.processId())}\")\n    \
                 console.println(\"{unsafe { linux.chdir(\"/no/such/directory\") }}\")\n    \
                 _ = unsafe { linux.syscall(linux.SYS_getpid, 1, 2, 3, 4, 5, 6, 7) }\n}\n";
    std::fs::write(dir.join("src/main.to"), linux).unwrap();
    let (_, err, code) = tondo(&dir, &["check"]);
    assert_eq!(code, 1, "{err}");
    let missing = "`std.os.linux` is of Linux only: import it from a file of Linux, as `name_linux.to`, or limit the \
                   package with `systems = [\"linux\"]` in tondo.toml";
    assert!(err.contains(missing), "{err}");
    assert!(cfg!(target_os = "macos") || err.contains(&format!("on macOS: {missing}")), "{err}");
    std::fs::remove_file(dir.join("src/main.to")).unwrap();
    std::fs::write(dir.join("src/main_linux.to"), linux).unwrap();
    std::fs::write(dir.join("src/main_macos.to"), "fn main() {}\n").unwrap();
    let (out, err, code) = tondo(&dir, &["check"]);
    assert_eq!((out.as_str(), code), ("", 0), "{err}");
    // A file alone is checked for the system its name says, on any machine.
    std::fs::write(dir.join("alone_linux.to"), linux).unwrap();
    std::fs::write(dir.join("alone_macos.to"), linux).unwrap();
    let (_, err, code) = tondo(&dir, &["check", "alone_linux.to"]);
    assert_eq!(code, 0, "{err}");
    let (_, err, code) = tondo(&dir, &["check", "alone_macos.to"]);
    assert!(code == 1 && err.contains(missing), "{err}");
    if cfg!(target_os = "linux") {
        let (out, err, code) = tondo(&dir, &["run"]);
        assert_eq!(out, "true\nerr(os error 2: No such file or directory)\n", "{err}");
        assert_ne!(code, 0);
        assert!(err.contains("a system call takes at most six arguments, and this one has 7"), "{err}");
    }
}

/// The level of processor a build is for (toolchain 7.8): `baseline`,
/// another with `--cpu` or the root package's `[build] cpu`, each a build of
/// its own, and a level that does not exist named with those that do.
#[test]
fn builds_for_a_level_of_processor() {
    let dir = scratch("levels");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::create_dir_all(dir.join("dep/src")).unwrap();
    std::fs::write(dir.join("src/main.to"), "import std.console\nimport std.env\nimport dep\n\nfn main() {\n    console.println(\"{env.build().cpu} {dep.answer()}\")\n}\n").unwrap();
    // A dependency's `[build]` is not read: the program decides.
    std::fs::write(dir.join("dep/tondo.toml"), "[package]\nname = \"dep\"\n\n[build]\ncpu = \"x86-64-v4\"\n").unwrap();
    std::fs::write(dir.join("dep/src/dep.to"), "pub fn answer(): Int {\n    42\n}\n").unwrap();
    let manifest =
        |build: &str| format!("[package]\nname = \"app\"\n{build}\n[dependencies]\ndep = {{ path = \"dep\" }}\n");
    std::fs::write(dir.join("tondo.toml"), manifest("")).unwrap();
    let run = |args: &[&str]| tondo(&dir, &[&["run"][..], args].concat());
    assert_eq!(run(&[]), ("baseline 42\n".into(), String::new(), 0));
    assert_eq!(run(&["--cpu", "native"]).0, "native 42\n");
    assert_eq!(run(&[]).0, "baseline 42\n");
    std::fs::write(dir.join("tondo.toml"), manifest("\n[build]\ncpu = \"native\"\n")).unwrap();
    assert_eq!(run(&[]).0, "native 42\n");
    assert_eq!(run(&["--cpu", "baseline"]).0, "baseline 42\n");
    // On x64, the next level, which this processor may lack.
    #[cfg(target_arch = "x86_64")]
    {
        let (out, err, code) = run(&["--cpu", "x86-64-v3"]);
        match std::is_x86_feature_detected!("avx2") {
            true => assert_eq!((out.as_str(), code), ("x86-64-v3 42\n", 0), "{err}"),
            false => assert!(code == 101 && err.contains("built for x86-64-v3 and this processor lacks"), "{err}"),
        }
    }
    // A level that does not exist, and a key `[build]` does not have.
    let (_, err, code) = run(&["--cpu", "fast"]);
    assert_ne!(code, 0);
    assert!(err.contains("unknown processor level `fast`:") && err.contains("`baseline`"), "{err}");
    std::fs::write(dir.join("tondo.toml"), manifest("\n[build]\nopt = \"3\"\n")).unwrap();
    let (_, err, _) = run(&[]);
    assert!(err.contains("tondo.toml:5: unknown key `opt` in `[build]`, which has `cpu`"), "{err}");
}

/// A spawned call keeps an operand that must be a constant, as `halves` of
/// `x64.carrylessMultiply`, where the build's level has the instruction:
/// the task's call is the closure's, which gets the literal, not a field.
/// The task gives the product of the high halves, as the call in place
/// does: `<9, 0>`, which no other choice of halves gives.
#[test]
fn a_task_keeps_the_constant_of_an_instruction() {
    #[cfg(target_arch = "x86_64")]
    if std::is_x86_feature_detected!("pclmulqdq") {
        let dir = scratch("task-constant");
        let source = "import std.console\nimport std.cpu.x64\nimport std.simd\n\nfn main() {\n    \
            let a = simd.Vector128[UInt].of(2, 3)\n    let b = simd.Vector128[UInt].of(5, 7)\n    \
            let job = spawn x64.carrylessMultiply(halves: 17, b: b, a: a)\n    \
            console.println(\"{job.wait()} {x64.carrylessMultiply(halves: 17, b: b, a: a)}\")\n}\n";
        std::fs::write(dir.join("main.to"), source).unwrap();
        for build in [&[][..], &["--debug"]] {
            let (out, err, code) = tondo(&dir, &[&["run", "--cpu", "native"][..], build, &["main.to"]].concat());
            assert_eq!((out.as_str(), code), ("<9, 0> <9, 0>\n", 0), "{err}");
        }
    }
}

/// A task whose result is a vector of 256 bits, where the build's level
/// has AVX2 and the vector is one register: the runtime reads it from that
/// register, as it reads one of 128 bits from its own, which the cases hold.
#[test]
fn a_task_gives_back_a_vector_of_256_bits() {
    #[cfg(target_arch = "x86_64")]
    if std::is_x86_feature_detected!("avx2") {
        let dir = scratch("task-wide-vector");
        let source = "import std.console\nimport std.simd\n\nfn wide(n: Int32): simd.Vector256[Int32] {\n    \
            simd.Vector256[Int32].all(n)\n}\n\nfn main() {\n    console.println(\"{(spawn wide(7)).wait()}\")\n}\n";
        std::fs::write(dir.join("main.to"), source).unwrap();
        for build in [&[][..], &["--debug"]] {
            let (out, err, code) = tondo(&dir, &[&["run", "--cpu", "native"][..], build, &["main.to"]].concat());
            assert_eq!((out.as_str(), code), ("<7, 7, 7, 7, 7, 7, 7, 7>\n", 0), "{err}");
        }
    }
}

/// `cpu.has` (standard library 14.44): a feature of the build's level and
/// one of the other architecture are known when compiling, with no test
/// and nothing of the way that does not run; one above the level asks
/// what the runtime found, which `cpu.features()` lists as the system does.
#[test]
fn cpu_has_answers_from_the_level_or_the_processor() {
    let dir = scratch("cpu-has");
    let (level, above, other) = match cfg!(target_arch = "aarch64") {
        true => ("Neon", "Lse", "Avx2"),
        false => ("Sse42", "Avx2", "Neon"),
    };
    let program = format!(
        "import std.console\nimport std.cpu\n\nfn level(): String {{\n    if cpu.has(cpu.Feature.{level}) {{ \"at the level\" }} else {{ \"lacking it\" }}\n}}\n\nfn above(): String {{\n    if cpu.has(cpu.Feature.{above}) {{ \"above the level\" }} else {{ \"not above it\" }}\n}}\n\nfn other(): String {{\n    if cpu.has(cpu.Feature.{other}) {{ \"the other one\" }} else {{ \"not the other\" }}\n}}\n\nfn main() {{\n    console.println(\"{{level()}} {{other()}} {{above()}} {{cpu.features()}}\")\n}}\n"
    );
    std::fs::write(dir.join("has.to"), program).unwrap();
    let asked = |function: &str| {
        let (out, err, code) = tondo(&dir, &["asm", "has.to", function]);
        assert_eq!(code, 0, "{err}");
        (out.contains("tondo_rt_cpu_has"), out)
    };
    // One text of the two: the way that runs. arm64 names a text at each
    // of the two instructions that load its address. Each is longer than a
    // short text, which is a constant, not data.
    let texts = |code: &str| {
        let mut named: Vec<&str> = code.split_whitespace().filter(|word| word.starts_with("tondo_str")).collect();
        named.sort_unstable();
        named.dedup();
        named.len()
    };
    for function in ["level", "other"] {
        let (tested, code) = asked(function);
        assert!(!tested && texts(&code) == 1, "{code}");
    }
    let (tested, code) = asked("above");
    assert!(tested && texts(&code) == 2, "{code}");
    let (out, err, code) = tondo(&dir, &["run", "has.to"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.starts_with("at the level not the other "), "{out}");
    // What the system says the processor has, by the names it gives them.
    #[cfg(target_os = "linux")]
    {
        let info = std::fs::read_to_string("/proc/cpuinfo").unwrap();
        // Under an emulator the file is the host's, of the other
        // architecture, whose line has the other name: what this processor
        // has cannot be read there.
        let named = if cfg!(target_arch = "aarch64") { "Features" } else { "flags" };
        let Some(line) = info.lines().find(|line| line.starts_with(named)) else {
            eprintln!("/proc/cpuinfo has no `{named}` line, as under an emulator: the features are not checked");
            return;
        };
        let flags: Vec<&str> = line.split_once(':').unwrap().1.split_whitespace().collect();
        let names: &[(&str, &str)] = match cfg!(target_arch = "aarch64") {
            true => &[
                ("Neon", "asimd"),
                ("Lse", "atomics"),
                ("Crc32", "crc32"),
                ("Pmull", "pmull"),
                ("Sha2", "sha2"),
                ("Aes", "aes"),
            ],
            false => &[
                ("Sse3", "pni"),
                ("Ssse3", "ssse3"),
                ("Sse41", "sse4_1"),
                ("Sse42", "sse4_2"),
                ("Popcnt", "popcnt"),
                ("Avx", "avx"),
                ("Avx2", "avx2"),
                ("Fma", "fma"),
                ("Bmi1", "bmi1"),
                ("Bmi2", "bmi2"),
                ("Lzcnt", "abm"),
                ("Avx512F", "avx512f"),
                ("Avx512Dq", "avx512dq"),
                ("Avx512Vl", "avx512vl"),
                ("Avx512Bw", "avx512bw"),
                ("Pclmulqdq", "pclmulqdq"),
                ("Sha", "sha_ni"),
                ("Aes", "aes"),
            ],
        };
        let listed = out.trim_end().rsplit_once('[').unwrap().1.trim_end_matches(']');
        let found: Vec<&str> = listed.split(", ").filter(|name| !name.is_empty()).collect();
        let expected: Vec<&str> =
            names.iter().filter(|(_, flag)| flags.contains(flag)).map(|(name, _)| *name).collect();
        assert_eq!(found, expected, "{line}");
    }
}

/// `math.fma` is one instruction where the level has it: every arm64, and
/// an x64 from x86-64-v3; a call of the runtime below that.
#[test]
fn fma_is_one_instruction_where_the_level_has_it() {
    let dir = scratch("fused");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let program = "import std.console\nimport std.math\n\nfn fused(a: Float, b: Float, c: Float): Float {\n    math.fma(a, b, c)\n}\n\nfn main() {\n    console.println(\"{fused(2.0, 3.0, 1.0)}\")\n}\n";
    std::fs::write(dir.join("src/main.to"), program).unwrap();
    let levels: &[(&str, bool)] =
        if cfg!(target_arch = "aarch64") { &[("baseline", true)] } else { &[("baseline", false), ("x86-64-v3", true)] };
    for &(level, fused) in levels {
        std::fs::write(dir.join("tondo.toml"), format!("[package]\nname = \"fused\"\n\n[build]\ncpu = \"{level}\"\n"))
            .unwrap();
        let (out, err, code) = tondo(&dir, &["asm", "fused"]);
        assert_eq!(code, 0, "{err}");
        assert_eq!(!out.contains("tondo_rt_math_fma"), fused, "{level}: {out}");
        assert_eq!(tondo(&dir, &["run"]).0, "7.0\n");
    }
    // `--cpu` shows a level's code without the manifest's.
    if cfg!(target_arch = "x86_64") {
        std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"fused\"\n").unwrap();
        let (out, err, code) = tondo(&dir, &["asm", "fused", "--cpu", "x86-64-v3"]);
        assert!(code == 0 && !out.contains("tondo_rt_math_fma"), "{out}{err}");
    }
}

/// A function of wide vectors has a version for x86-64-v3 beside its
/// baseline one, and `tondo asm` with its name lists both, as `--all` does.
#[test]
fn asm_of_a_name_lists_its_versions() {
    if !cfg!(target_arch = "x86_64") {
        return;
    }
    let dir = scratch("asm-versions");
    let program = "import std.console\nimport std.simd\n\nfn wide(bytes: Array[Byte]): Int {\n    \
        let feed = simd.Vector256[Byte].all(10)\n    var lines = 0\n    var at = 0\n    \
        for at + 32 <= bytes.length() {\n        lines += simd.Vector256[Byte].load(ref bytes, at: at).equal(feed).count()\n        \
        at += 32\n    }\n    lines\n}\n\nfn main() {\n    console.println(\"{wide(\"a\\nb\\n\".repeat(20).bytes())}\")\n}\n";
    std::fs::write(dir.join("main.to"), program).unwrap();
    let (out, err, code) = tondo(&dir, &["asm", "main.to", "wide"]);
    assert_eq!(code, 0, "{err}");
    let headers: Vec<&str> = out.lines().filter(|l| l.starts_with("wide (")).collect();
    assert_eq!(headers.len(), 2, "{out}");
    assert!(headers[1].starts_with("wide (x86-64-v3) ("), "{out}");
}

/// A write made from an earlier read has a repair: one `update`, unless what
/// was read goes on being used.
#[test]
fn a_lost_update_has_a_repair() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("lost-update-fix");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.console\nimport std.sync\n\nfn main() {\n    let cell = sync.Mutex(0)\n    \
        let seen = cell.get()\n    cell.update((n) { n = seen + 1 })\n    cell.set(cell.get() * 2)\n    \
        let kept = cell.get()\n    cell.set(kept + 1)\n    console.println(\"{kept}\")\n}\n";
    std::fs::write(dir.join("fix.to"), program).unwrap();
    let ran = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["check", "fix.to", "--json"])
        .current_dir(&dir)
        .output()
        .unwrap();
    let found: serde_json::Value = serde_json::from_slice(&ran.stdout).unwrap();
    let list = found["diagnostics"].as_array().unwrap();
    let edits = |at: usize| list[at]["fixes"][0]["edits"].as_array().cloned().unwrap_or_default();
    assert_eq!(list.len(), 3, "{found}");
    let replaced: Vec<&str> =
        list[0]["fixes"][0]["edits"].as_array().unwrap().iter().map(|e| e["replacement"].as_str().unwrap()).collect();
    assert_eq!(replaced, ["n", ""], "{found}");
    assert_eq!(edits(1)[0]["replacement"], "cell.update((value) { value = value * 2 })", "{found}");
    // This one has no repair: only accepting it.
    assert_eq!(list[2]["fixes"].as_array().unwrap().len(), 1, "{found}");
    assert!(list[2]["fixes"][0]["title"].as_str().unwrap().starts_with("accept"), "{found}");
}

/// A lock in a `defer` warns, and a counter has its repair.
#[test]
fn an_unused_string_has_a_repair() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("unused-string");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.cli\n\nfn main() {\n    cli.markup(\"[red]no[/]\")\n}\n";
    std::fs::write(dir.join("fix.to"), program).unwrap();
    let ran = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["check", "fix.to", "--json"])
        .current_dir(&dir)
        .output()
        .unwrap();
    let found: serde_json::Value = serde_json::from_slice(&ran.stdout).unwrap();
    let fix = &found["diagnostics"][0]["fixes"][0];
    assert_eq!(fix["title"], "write it with `console.println`", "{found}");
    let edits = fix["edits"].as_array().cloned().unwrap_or_default();
    let written: Vec<&str> = edits.iter().map(|edit| edit["replacement"].as_str().unwrap()).collect();
    assert_eq!(written, ["console.println(", ")", "import std.console\n"], "{found}");
}

#[test]
fn a_lock_in_a_defer_has_a_repair() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("lock-in-defer");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.console\nimport std.sync\n\nfn main() {\n    let count = sync.Mutex(0)\n    count.set(1)\n    defer {\n        \
        count.update((n) { n += 2 })\n    }\n    console.println(\"{count.get()}\")\n}\n";
    std::fs::write(dir.join("fix.to"), program).unwrap();
    let ran = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["check", "fix.to", "--json"])
        .current_dir(&dir)
        .output()
        .unwrap();
    let found: serde_json::Value = serde_json::from_slice(&ran.stdout).unwrap();
    let edits = found["diagnostics"][0]["fixes"][0]["edits"].as_array().cloned().unwrap_or_default();
    let written: Vec<&str> = edits.iter().map(|edit| edit["replacement"].as_str().unwrap()).collect();
    assert_eq!(written, ["sync.Atomic", ".store", ".add(2)", ".load()"], "{found}");
}

/// The bound an `impl` has to write has its edit in a program of one file
/// too, and none in a trait that is not the program's.
#[test]
fn a_bound_to_write_has_its_edit() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("bound-edit");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.serialization\n\nfn later[T](x: T): fn(): T {\n    () => x\n}\n\ntype Box[T] = {\n    value: T\n}\n\n\
        impl[T] serialization.Encode for Box[T] {\n    fn encode[S: serialization.Sink](self, out: S) {\n        \
        _ = later(self.value)\n        _ = later(out)\n    }\n}\n\nfn main() {}\n";
    std::fs::write(dir.join("fix.to"), program).unwrap();
    let ran = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["check", "fix.to", "--json"])
        .current_dir(&dir)
        .output()
        .unwrap();
    let found: serde_json::Value = serde_json::from_slice(&ran.stdout).unwrap();
    let errors: Vec<&serde_json::Value> =
        found["diagnostics"].as_array().unwrap().iter().filter(|d| d["code"] == "E1105").collect();
    assert_eq!(errors.len(), 2, "{found}");
    assert_eq!(errors[0]["fixes"][0]["edits"][0]["replacement"], ": Send", "{found}");
    assert!(errors[1]["message"].as_str().unwrap().contains("its trait is not the program's to change"), "{found}");
    assert!(errors[1]["fixes"].as_array().is_none_or(Vec::is_empty), "{found}");
}

/// A module in a directory `internal` is for its package: the others cannot
/// import it, nor see it among what the package offers.
#[test]
fn an_internal_module_stays_in_its_package() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("internal-modules");
    let _ = std::fs::remove_dir_all(&dir);
    let units = dir.join("units");
    let app = dir.join("app");
    std::fs::create_dir_all(units.join("src/internal/convert")).unwrap();
    std::fs::create_dir_all(app.join("src")).unwrap();
    std::fs::write(units.join("tondo.toml"), "[package]\nname = \"units\"\n").unwrap();
    std::fs::write(units.join("src/internal/convert/c.to"), "pub fn twice(n: Int): Int {\n    n * 2\n}\n").unwrap();
    let four = "import units.internal.convert\n\npub fn four(): Int {\n    convert.twice(2)\n}\n";
    std::fs::write(units.join("src/units.to"), four).unwrap();
    std::fs::write(
        app.join("tondo.toml"),
        "[package]\nname = \"app\"\n\n[dependencies]\nunits = { path = \"../units\" }\n",
    )
    .unwrap();
    let tondo =
        |args: &[&str]| common::command(env!("CARGO_BIN_EXE_tondo")).args(args).current_dir(&app).output().unwrap();
    let outside = "import units.internal.convert\n\nfn main() {\n    _ = convert.twice(1)\n}\n";
    std::fs::write(app.join("src/main.to"), outside).unwrap();
    let said = tondo(&["check"]);
    let error = String::from_utf8_lossy(&said.stderr);
    assert!(error.contains("`units.internal.convert` is internal to the package `units`"), "{error}");
    let through = "import std.console\nimport units\n\nfn main() {\n    console.println(\"{units.four()}\")\n}\n";
    std::fs::write(app.join("src/main.to"), through).unwrap();
    let ran = tondo(&["run"]);
    assert_eq!(String::from_utf8_lossy(&ran.stdout), "4\n", "{}", String::from_utf8_lossy(&ran.stderr));
    let listed = String::from_utf8_lossy(&tondo(&["api", "--list", "--project", "."]).stdout).to_string();
    assert!(listed.contains("units") && !listed.contains("internal"), "{listed}");
}

/// A test past its time says where its tasks were.
#[test]
fn a_test_that_times_out_says_where_it_was() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("test-timeout");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"app\"\n").unwrap();
    let code = "import std.time\n\nfn slow() {\n    time.sleep(time.seconds(60))\n}\n\nfn main() {}\n";
    std::fs::write(dir.join("src/main.to"), code).unwrap();
    std::fs::write(dir.join("src/main_test.to"), "test hangs {\n    slow()\n}\n").unwrap();
    let ran = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["test", "--timeout", "2"])
        .current_dir(&dir)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&ran.stdout);
    assert!(said.contains("timed out after 2s") && said.contains("main.to:4 in slow"), "{said}");
}

/// A port in use is not a failure to connect.
#[test]
fn a_server_says_why_it_cannot_listen() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("taken-port");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // On every address: macOS lets a server listen on all beside one on a single one.
    let taken = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    let program = format!(
        "import std.http\n\nfn main(): !http.HttpError {{\n    var app = http.App()\n    app.listen({port})?\n}}\n"
    );
    std::fs::write(dir.join("server.to"), program).unwrap();
    let server = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["run", "server.to"])
        .current_dir(&dir)
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // A server that did listen would never end.
    let ran = common::ended(server, "the server that cannot listen");
    let said = String::from_utf8_lossy(&ran.stderr);
    assert!(said.contains("cannot listen"), "{said}");
}

/// A program with nothing left to do lets out what it wrote, even to a pipe,
/// when its last worker runs out of work: tasks keep several busy first.
#[test]
fn output_goes_out_when_a_program_has_nothing_to_do() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("idle-output");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.console\nimport std.time\n\nfn busy(n: Int): Int {\n    var total = 0\n    \
        for i in 0..1000000 {\n        total += i % (n + 1)\n    }\n    total\n}\n\nfn main() {\n    \
        var group = Group[Int]()\n    for n in 0..8 {\n        group.add(spawn busy(n))\n    }\n    \
        _ = group.wait()\n    console.println(\"waiting\")\n    time.sleep(time.seconds(30))\n}\n";
    std::fs::write(dir.join("idle.to"), program).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo).args(["build", "idle.to", "--output", "idle"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let mut child = common::command(dir.join("idle")).stdout(std::process::Stdio::piped()).spawn().unwrap();
    // While it sleeps: it lets everything out as it ends, after 30 seconds.
    let stdout = child.stdout.take().unwrap();
    let (said, heard) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = std::io::BufRead::read_line(&mut std::io::BufReader::new(stdout), &mut line);
        let _ = said.send(line);
    });
    let line = heard.recv_timeout(std::time::Duration::from_secs(10)).unwrap_or_default();
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(line, "waiting\n");
}

/// The options of `run`, `build` and `test` go before the program or after
/// it, as people write them in either order.
#[test]
fn options_go_before_the_program_or_after_it() {
    let dir = scratch("options-in-any-order");
    let main = "import std.console\nimport std.env\n\nfn main() {\n    console.println(\"{env.args()}\")\n}\n";
    std::fs::write(dir.join("hello.to"), main).unwrap();
    let library = "import std.ffi\n\npub extern fn twice(value: ffi.CInt): ffi.CInt {\n    value * 2\n}\n";
    std::fs::write(dir.join("twice.to"), library).unwrap();
    for args in [&["run", "--debug", "hello.to", "--", "a"][..], &["run", "hello.to", "--debug", "--", "a"]] {
        let (stdout, stderr, status) = tondo(&dir, args);
        assert_eq!((stdout.as_str(), status), ("[a]\n", 0), "{args:?}: {stderr}");
    }
    let (_, stderr, status) = tondo(&dir, &["run", "hello.to", "a"]);
    assert!(status == 2 && stderr.contains("program arguments go after `--`"), "{stderr}");
    for args in
        [&["build", "--debug", "--output", "first", "hello.to"][..], &["build", "hello.to", "--debug", "-o", "second"]]
    {
        let (_, stderr, status) = tondo(&dir, args);
        assert_eq!(status, 0, "{args:?}: {stderr}");
    }
    assert!(dir.join("first").exists() && dir.join("second").exists());
    let (_, stderr, status) = tondo(&dir, &["build", "--library", "--debug", "twice.to", "--output", "out"]);
    assert_eq!(status, 0, "{stderr}");
    assert!(dir.join("out/twice.h").exists());
    let project = project_at(
        "options-in-any-order-sums",
        &[
            ("tondo.toml", b"[package]\nname = \"sums\"\n"),
            ("src/main.to", b"fn main() {}\n"),
            ("src/main_test.to", b"test adds {\n    assert(1 + 1 == 2)\n}\n"),
        ],
    );
    let sums = project.to_str().unwrap();
    for args in [&["test", "--debug", sums][..], &["test", sums, "--debug"], &["test", "--filter", "adds", sums]] {
        let (stdout, stderr, status) = tondo(&dir, args);
        assert_eq!(status, 0, "{args:?}: {stdout}{stderr}");
    }
}

/// Exploring orders, the thread that stands in for a worker that a function
/// C called back holds sees the task go on although nothing wakes it: here
/// a process it waits for ends. The case of it otherwise runs as any other.
#[test]
fn a_thread_stands_in_while_a_callback_waits_for_the_host() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let dir = scratch("stand-in");
    let case = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/cases/run/ffi_callback_waits_for_a_process.to");
    let (_, stderr, status) = tondo(&dir, &["build", case.to_str().unwrap(), "--output", "callback"]);
    assert_eq!(status, 0, "{stderr}");
    let child = common::command(dir.join("callback"))
        .env("TONDO_RT_SCHEDULE", "1")
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // One that missed it would hang.
    let output = common::ended(child, "the program");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "the process ended: true\n");
    assert!(output.status.success());
}

/// Programs broken at random, as an edit leaves them, get diagnostics. The
/// Nightly's, for the time it takes.
#[test]
fn the_compiler_outlives_broken_programs() {
    if std::env::var_os("TONDO_SWEEP").is_none() {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("broken-programs");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let cases = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/cases/run");
    let mut files: Vec<_> = std::fs::read_dir(cases).unwrap().flatten().map(|entry| entry.path()).collect();
    files.retain(|path| path.extension().is_some_and(|extension| extension == "to"));
    files.sort();
    let mut seed = 7u64;
    let mut next = move |limit: usize| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) as usize % limit.max(1)
    };
    for round in 0..3000 {
        let text = std::fs::read_to_string(&files[next(files.len())]).unwrap();
        let mut words: Vec<&str> = text.split_inclusive(|c: char| !c.is_alphanumeric()).collect();
        for _ in 0..1 + next(3) {
            let (at, other) = (next(words.len()), next(words.len()));
            match next(3) {
                0 => drop(words.remove(at.min(words.len() - 1))),
                1 => words[at] = words[other],
                _ => words.insert(at, words[other]),
            }
        }
        let file = dir.join("broken.to");
        std::fs::write(&file, words.concat()).unwrap();
        let ran = common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(["check", "broken.to"])
            .current_dir(&dir)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&ran.stderr);
        assert!(!said.contains("is a bug of tondo"), "round {round}: {said}\n{}", words.concat());
    }
}

/// `tondo dap` takes what a program needs to be built, and only that.
#[test]
fn the_debug_adapter_says_what_it_takes() {
    let ran = common::command(env!("CARGO_BIN_EXE_tondo")).args(["dap", "--strip"]).output().unwrap();
    let said = String::from_utf8_lossy(&ran.stderr);
    assert!(
        !ran.status.success() && said.contains("dap takes --link <library>, --static and --fetch-sources"),
        "{said}"
    );
}

fn project_at(name: &str, files: &[(&str, &[u8])]) -> std::path::PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    for (file, text) in files {
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    dir
}

fn said_by(dir: &Path, args: &[&str]) -> String {
    let ran = common::command(env!("CARGO_BIN_EXE_tondo")).args(args).current_dir(dir).output().unwrap();
    format!("{}{}", String::from_utf8_lossy(&ran.stdout), String::from_utf8_lossy(&ran.stderr))
}

/// The codes no program of the cases can show: a file's bytes, a project.
#[test]
fn codes_of_files_and_projects() {
    let dir = project_at("code-bytes", &[("bad.to", b"fn main() {}\n\xff\n")]);
    assert!(said_by(&dir, &["check", "bad.to"]).contains("E0001"));
    let manifest: &[u8] = b"[package]\nname = \"app\"\n";
    let dir = project_at(
        "code-script",
        &[
            ("tondo.toml", manifest),
            ("src/main.to", b"import app.other\n\nother.go()\n"),
            ("src/other/o.to", b"import app\n\npub fn go() {}\n"),
        ],
    );
    assert!(said_by(&dir, &["check"]).contains("E1801"));
    let dir = project_at(
        "code-systems",
        &[
            ("tondo.toml", manifest),
            ("src/main.to", b"fn main() {\n    _ = at()\n}\n"),
            ("src/at_linux.to", b"fn at(): Int {\n    1\n}\n"),
            ("src/at_macos.to", b"fn at(): String {\n    \"a\"\n}\n"),
        ],
    );
    assert!(said_by(&dir, &["check"]).contains("E1808"));
}

/// The panics of the test library, which only a test run gives.
#[test]
fn codes_of_a_test_run() {
    let manifest: &[u8] = b"[package]\nname = \"app\"\n";
    let tests: &[u8] = b"import std.testing\nimport std.time\n\n\
        test backwards {\n    testing.withVirtualTime((clock) {\n        clock.advance(time.seconds(-1))\n    })?\n}\n\n\
        test leaves {\n    defer {\n        testing.skip(\"late\")\n    }\n}\n\n\
        test tagged {\n    testing.tags([\"a\": \"1\"])\n    testing.tags([\"a\": \"2\"])\n}\n\n\
        test snapped {\n    testing.snapshot(\"same\", 1)\n    testing.snapshot(\"same\", 1)\n}\n";
    let dir = project_at(
        "code-tests",
        &[("tondo.toml", manifest), ("src/main.to", b"fn main() {}\n"), ("src/main_test.to", tests)],
    );
    let said = said_by(&dir, &["test", "--update-snapshots"]);
    assert!(["P2001", "P2002", "P2005", "P2008"].iter().all(|code| said.contains(code)), "{said}");
}

/// The test runner's default warning must not override a request for all
/// checks, whether by option or through the environment.
#[test]
fn a_test_says_of_locks_in_opposite_orders() {
    let manifest: &[u8] = b"[package]\nname = \"app\"\n";
    let tests: &[u8] = b"import std.sync\n\ntest crossed {\n    let first = sync.Mutex(0)\n    \
        let second = sync.Mutex(0)\n    first.update((a) {\n        second.update((b) { b += 1 })\n    })\n    \
        second.update((b) {\n        first.update((a) { a += 1 })\n    })\n}\n";
    let dir = project_at(
        "lock-orders",
        &[("tondo.toml", manifest), ("src/main.to", b"fn main() {}\n"), ("src/main_test.to", tests)],
    );
    let said = said_by(&dir, &["test"]);
    assert!(said.contains("crossed ... ok") && said.contains("orders that can deadlock"), "{said}");
    let said = said_by(&dir, &["test", "--lock-order"]);
    assert!(said.contains("crossed ... FAILED") && said.contains("P0019"), "{said}");
    let (_, error, status) = tondo(&dir, &["test", "--checks", "--checks"]);
    assert_eq!(status, 2);
    assert!(error.contains("--checks appears twice"), "{error}");
    for flags in [&["--checks"][..], &["--heap-check", "--checks", "--lock-order"], &[]] {
        let run = common::command(env!("CARGO_BIN_EXE_tondo"))
            .arg("test")
            .args(flags)
            .current_dir(&dir)
            .env("TONDO_CHECKS", if flags.is_empty() { "1" } else { "0" })
            .output()
            .unwrap();
        let said = format!("{}{}", String::from_utf8_lossy(&run.stdout), String::from_utf8_lossy(&run.stderr));
        assert!(!run.status.success() && said.contains("crossed ... FAILED") && said.contains("P0019"), "{said}");
    }
}

/// The text of a diagnostic names its file from the current directory when
/// it lies under it, however the command was given the project, and as it
/// was given otherwise.
#[test]
fn diagnostics_name_files_from_the_current_directory() {
    let dir = project_at(
        "relative-words",
        &[("tondo.toml", b"[package]\nname = \"words\"\n"), ("src/main.to", b"fn main() {\n    undefined()\n}\n")],
    );
    let whole = dir.canonicalize().unwrap();
    let whole = whole.to_str().unwrap();
    let elsewhere = scratch("relative-elsewhere");
    let outside = format!("{whole}/src/main.to");
    let runs: [(&Path, &[&str], &str); 9] = [
        (&dir, &["check"], "src/main.to"),
        (&dir, &["check", "."], "src/main.to"),
        (&dir, &["check", whole], "src/main.to"),
        (&dir, &["check", "src/main.to"], "src/main.to"),
        (dir.parent().unwrap(), &["check", "relative-words"], "relative-words/src/main.to"),
        (&dir, &["build"], "src/main.to"),
        (&dir, &["run"], "src/main.to"),
        (&dir, &["test"], "src/main.to"),
        (&elsewhere, &["check", whole], &outside),
    ];
    for (at, args, file) in runs {
        let (_, said, status) = tondo(at, args);
        assert_ne!(status, 0, "{args:?}: {said}");
        assert!(said.contains(&format!("--> {file}:2:5\n")), "{args:?} in {}: {said}", at.display());
    }
}

/// What a program asks of itself beyond compiling.
#[test]
fn check_says_what_it_is_asked() {
    let source: &[u8] = b"/// Says it.\npub fn told() {}\n\npub fn untold() {}\n\n/// Says it too.\npub fn long[\n    T,\n](value: T): T {\n    value\n}\n\nfn hidden() {}\n\nfn main() {\n    \
        var values = [1, 2]\n    for round in 0..3 {\n        let before = values\n        \
        _ = before.length() + round\n        values.push(round)\n    }\n    \
        var other = [1]\n    for round in 0..3 {\n        let kept = other\n        other.push(round)\n        \
        _ = kept.length()\n    }\n    hidden()\n    told()\n    untold()\n}\n";
    let dir = project_at("check-lints", &[("lints.to", source)]);
    let plain = said_by(&dir, &["check", "lints.to"]);
    assert!(!plain.contains("W1010") && !plain.contains("W1009"), "{plain}");
    let said = said_by(&dir, &["check", "lints.to", "--docs"]);
    assert!(said.contains("W1010") && said.contains("`untold` is public"), "{said}");
    assert!(!said.contains("`told` is public") && !said.contains("`long`") && !said.contains("hidden"), "{said}");
    let said = said_by(&dir, &["check", "lints.to", "--performance"]);
    assert!(said.contains("`before` shares `values`"), "{said}");
    assert!(!said.contains("`kept` shares"), "what it reads after the write keeps it: {said}");
    // In a method too, by an `impl` or as the trait's own.
    let body = "        var values = [1, 2]\n        for round in 0..3 {\n            let NAME = values\n            _ = NAME.length() + round\n            values.push(round)\n        }\n    }\n";
    let (own, by_impl) = (body.replace("NAME", "own"), body.replace("NAME", "byImpl"));
    let source = format!(
        "trait Copies {{\n    fn first(self) {{\n{own}\n    fn second(self)\n}}\n\nimpl Copies for Int {{\n    fn second(self) {{\n{by_impl}}}\n\nfn main() {{\n    1.first()\n    1.second()\n}}\n"
    );
    std::fs::write(dir.join("methods.to"), source).unwrap();
    let said = said_by(&dir, &["check", "methods.to", "--performance"]);
    assert!(said.contains("`own` shares `values`") && said.contains("`byImpl` shares `values`"), "{said}");
}

/// What a comment silences stays in the data, and a profile that was not asked
/// for gives nothing to silence.
#[test]
fn check_lists_what_it_silences() {
    let source: &[u8] = b"// tondo: allow W1004: the name C gives it\ntype CUShort = UInt16\n\n\
        // tondo: allow W1010: a library of one\npub fn told() {}\n\nfn main() {\n    told()\n}\n";
    let dir = project_at("check-allow", &[("allow.to", source)]);
    let said = said_by(&dir, &["check", "allow.to"]);
    assert!(!said.contains("W1004") && !said.contains("W1019"), "{said}");
    let said = said_by(&dir, &["check", "allow.to", "--docs"]);
    assert!(!said.contains("W1010") && !said.contains("W1019"), "{said}");
    let said = said_by(&dir, &["check", "allow.to", "--json"]);
    let found: serde_json::Value = serde_json::from_str(&said).unwrap();
    assert_eq!(found["silenced"][0]["code"], "W1004", "{said}");
    // Any other warning offers the comment, to finish: as it is, it is an error.
    let dir = project_at("check-offer", &[("offer.to", b"type CUInt = Int\n\nfn main() {}\n")]);
    let said = said_by(&dir, &["check", "offer.to", "--json"]);
    let found: serde_json::Value = serde_json::from_str(&said).unwrap();
    let fixes = found["diagnostics"][0]["fixes"].as_array().unwrap();
    let offered = fixes.iter().find(|fix| fix["title"] == "accept `W1004`, saying why").expect(&said);
    assert_eq!(offered["applicability"], "requires-decision", "{said}");
    assert_eq!(offered["edits"][0]["replacement"], "// tondo: allow W1004: \n", "{said}");
}

/// A long call of C holds its worker, and nothing else: a task it made ready
/// and a timer go on, on one core too, where no other worker is waiting.
#[test]
fn a_long_call_of_c_holds_up_no_other_task() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("long-call");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.console\nimport std.ffi\nimport std.time\n\n\
        extern fn usleep(micros: ffi.CUInt): ffi.CInt\n\n\
        fn wakes(input: Receiver[Int], start: time.Instant) {\n    _ = input.receive()\n    \
        console.println(\"{start.elapsed().milliseconds()}\")\n}\n\n\
        fn naps(start: time.Instant) {\n    time.sleep(time.milliseconds(10))\n    \
        console.println(\"{start.elapsed().milliseconds()}\")\n}\n\n\
        fn main() {\n    for _ in 0..6 {\n        let (out, input) = channel[Int](1)\n        \
        let start = time.now()\n        let woken = spawn wakes(input, start)\n        \
        let napped = spawn naps(start)\n        time.sleep(time.milliseconds(2))\n        \
        out.send(1)\n        unsafe {\n            _ = usleep(700000u32)\n        }\n        \
        woken.wait()\n        napped.wait()\n    }\n}\n";
    std::fs::write(dir.join("calls.to"), program).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let built =
        common::command(tondo).args(["build", "calls.to", "--output", "calls"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let alone = cfg!(target_os = "linux")
        .then(|| common::command("taskset").args(["-c", "0", "./calls"]).current_dir(&dir).output());
    for ran in
        [alone.and_then(Result::ok), Some(common::command(dir.join("calls")).output().unwrap())].into_iter().flatten()
    {
        let said = String::from_utf8_lossy(&ran.stdout);
        assert_eq!(said.lines().count(), 12, "{said}");
        for line in said.lines() {
            assert!(line.parse::<u64>().unwrap() < 500, "a task waited for the call: {said}");
        }
    }
}

/// A program the tests run keeps its files in the tests' cache: a crash's
/// dump goes there, and not where the user's own are kept, as the program
/// itself says.
#[test]
fn a_program_the_tests_run_dumps_into_their_cache() {
    let dir = project_at(
        "dumps-there",
        &[("falls.to", b"fn main() {\n    let empty: Array[Int] = []\n    _ = empty[0]\n}\n")],
    );
    let ran =
        common::command(env!("CARGO_BIN_EXE_tondo")).args(["run", "falls.to"]).current_dir(&dir).output().unwrap();
    let said = String::from_utf8_lossy(&ran.stderr);
    let at = said.lines().find_map(|line| line.strip_prefix("tondo runtime: a dump of the program is in "));
    let at = at.unwrap_or_else(|| panic!("no dump said: {said}"));
    assert!(Path::new(at.trim()).starts_with(common::cache()), "{at}");
}

/// `TONDO_DUMP_MIR` writes the MIR of the functions it names after each
/// pass, or after the one it asks for, with what the passes decided and
/// why; nothing without it.
#[test]
fn the_mir_of_a_function_and_what_the_passes_decided() {
    let source: &[u8] = b"import std.console\n\nfn measured(count: Int): Int {\n    var total = 0\n    \
        for i in 0..count {\n        total += \"{i * 1000}\".length()\n    }\n    total\n}\n\n\
        fn fib(n: Int): Int {\n    if n < 2 {\n        return n\n    }\n    fib(n - 1) + fib(n - 2)\n}\n\n\
        fn main() {\n    for round in 0..3 {\n        console.println(\"{measured(round)} {fib(round)}\")\n    }\n}\n";
    let dir = project_at("dump-mir", &[("main.to", source)]);
    let dumped = |asked: &str| {
        let ran = common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(["build", "main.to", "--output", "main"])
            .env("TONDO_DUMP_MIR", asked)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
        String::from_utf8_lossy(&ran.stderr).into_owned()
    };
    let all = dumped("measured");
    for stage in ["lower", "inline", "prove", "stack"] {
        assert!(all.contains(&format!("== measured after {stage}\n")), "{stage}: {all}");
    }
    let stack = dumped("measured@stack");
    assert!(!stack.contains("after prove") && stack.contains("== measured after stack"), "{stack}");
    assert!(stack.contains("String (in the frame)") && stack.contains("length of l"), "{stack}");
    assert!(stack.contains("note prove: loop at b"), "{stack}");
    assert!(stack.contains("@main.to:6:"), "{stack}");
    let calls = dumped("fib@inline");
    assert!(calls.contains("note inline: the call of `fib` stays: it is this one"), "{calls}");
    let (_, quiet, _) = tondo(&dir, &["build", "main.to", "--output", "main"]);
    assert!(!quiet.contains("== measured"), "{quiet}");
    // A build `tondo run` kept is built again when its MIR is asked for, so
    // that what was asked for is written.
    let (_, kept, status) = tondo(&dir, &["run", "main.to"]);
    assert!(status == 0 && !kept.contains("== measured"), "{kept}");
    let again = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["run", "main.to"])
        .env("TONDO_DUMP_MIR", "measured@lower")
        .current_dir(&dir)
        .output()
        .unwrap();
    let again = String::from_utf8_lossy(&again.stderr);
    assert!(again.contains("== measured after lower\n"), "{again}");
}

/// The function that computes a field of a context gives zeros to the others,
/// which raise nothing: a live build, which asks after each step that may
/// panic whether it did, asks as often there however many fields there are.
#[test]
fn the_zeros_of_a_context_are_no_step_that_panics() {
    let asked = |fields: usize| {
        let given: String = (0..fields).map(|i| format!("    f{i}: String = text({i})\n")).collect();
        let source = format!(
            "import std.console\n\nfn text(n: Int): String {{\n    \"text {{n}}\"\n}}\n\ncontext Wide = {{\n{given}}}\n\n\
             fn main() {{\n    console.println(Wide.f1)\n}}\n"
        );
        let dir = project_at(&format!("context-zeros-{fields}"), &[("main.to", source.as_bytes())]);
        let built = common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(["build", "main.to", "--live", "--output", "main"])
            .env("TONDO_DUMP_MIR", "context Wide.f1@lower")
            .current_dir(&dir)
            .output()
            .unwrap();
        let dumped = String::from_utf8_lossy(&built.stderr).into_owned();
        assert!(built.status.success(), "{dumped}");
        assert_eq!(dumped.matches("Zeroed()").count(), fields - 1, "{dumped}");
        dumped.matches("= unwinding").count()
    };
    let few = asked(3);
    assert!(few > 0);
    assert_eq!(asked(9), few);
}

/// A test the facts decide is a jump: `math.checkedSqrt`'s test of a negative
/// value, of a `Float` converted from an `Int` that counts from zero, which
/// `elide` makes a test of the `Int`; one of a value that may be negative
/// stays.
#[test]
fn a_test_the_facts_decide_is_a_jump() {
    let source: &[u8] = b"import std.console\nimport std.math\n\nfn roots(count: Int): Float {\n    \
        var total = 0.0\n    for i in 0..count {\n        total += math.checkedSqrt(Float(i)) ?? 0.0\n    }\n    \
        total\n}\n\nfn any(from: Int): Float {\n    math.checkedSqrt(Float(from)) ?? -1.0\n}\n\n\
        fn main() {\n    console.println(\"{roots(10)} {any(-4)} {any(4)}\")\n}\n";
    let dir = project_at("decided-tests", &[("main.to", source)]);
    let dumped = |asked: &str| {
        let ran = common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(["build", "main.to", "--output", "main"])
            .env("TONDO_DUMP_MIR", asked)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
        String::from_utf8_lossy(&ran.stderr).into_owned()
    };
    let roots = dumped("roots@prove");
    assert!(roots.contains("test always goes to"), "{roots}");
    let any = dumped("any@prove");
    assert!(any.contains("< 0") && !any.contains("test always goes to"), "{any}");
    let ran = common::command(dir.join("main")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&ran.stdout), "19.30600052603572 -1.0 2.0\n");
}

/// A test of what each way into a join already decided is threaded through
/// the join, a read of the cancellation between them included, as the
/// `next()` of an inlined iterator leaves it: a chain's `Int?` is not made
/// and tested at each element. A way that gives a value nothing knows keeps
/// its test, and a value read again after the join is still there.
#[test]
fn a_test_each_way_decided_is_threaded_through_the_join() {
    let source: &[u8] = b"import std.console\n\nfn doubled(xs: Array[Int]): Int {\n    \
        xs.iter().map(n => n * 2).filter(n => n % 3 == 0).sumBy(n => n)\n}\n\n\
        fn found(xs: Array[Int], at: Int): Int? {\n    if at < 0 {\n        return xs.first()\n    }\n    \
        some(at)\n}\n\nfn picked(xs: Array[Int], at: Int): Int {\n    match found(xs, at) {\n        \
        some(value) => value\n        none => -1\n    }\n}\n\nfn both(xs: Array[Int], at: Int): Int {\n    \
        let value = found(xs, at)\n    let shown = match value {\n        some(v) => v\n        none => -1\n    }\n    \
        shown + (value ?? 7)\n}\n\nfn main() {\n    let xs = [1, 2, 3, 4, 5, 6]\n    \
        console.println(\"{doubled(xs)} {picked(xs, 2)} {picked(xs, -1)} {picked([], -1)}\")\n    \
        console.println(\"{both(xs, 2)} {both([5], -1)} {both([], -1)}\")\n}\n";
    let dir = project_at("threaded-joins", &[("main.to", source)]);
    let ran = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "main.to", "--output", "main"])
        .env("TONDO_DUMP_MIR", "sumBy@thread")
        .current_dir(&dir)
        .output()
        .unwrap();
    let dumped = String::from_utf8_lossy(&ran.stderr);
    assert!(ran.status.success(), "{dumped}");
    // The chain's copy of `sumBy`: a test copied into a branch's edge, and
    // folded where every way into it knows the tag.
    assert!(dumped.contains("of them a branch's edge") && dumped.contains("every way into it knows it"), "{dumped}");
    let ran = common::command(dir.join("main")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&ran.stdout), "18 2 1 -1\n4 10 6\n");
}

/// `i < 0` and `i >= values.length()` that leave the same way are one test
/// of `i` without its sign once `prove` has gone through them, which the
/// dump of the MIR says (`tests/cases/run/range_checks_fused.to` holds
/// what each side gives).
#[test]
fn prove_makes_two_tests_of_a_range_one() {
    let source: &[u8] = b"fn at(values: Array[Int], i: Int): Int? {\n    if i < 0 or i >= values.length() {\n        \
        return none\n    }\n    values[i]\n}\n\nfn main() {\n    _ = at([1, 2], 5)\n}\n";
    let dir = project_at("fused-range", &[("main.to", source)]);
    let ran = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "main.to", "--output", "main"])
        .env("TONDO_DUMP_MIR", "at@prove")
        .current_dir(&dir)
        .output()
        .unwrap();
    let dumped = String::from_utf8_lossy(&ran.stderr);
    assert!(ran.status.success(), "{dumped}");
    assert!(
        dumped.contains("one unsigned test") && dumped.contains(">= ") && dumped.contains("(unsigned)"),
        "{dumped}"
    );
}

/// A count taken and let go with only arithmetic, copies and jumps between
/// goes with its release, as an element's in a chain whose closures are
/// inlined. One stays whose value is kept, or while another function runs,
/// which may let go of what holds it; and the program prints what it did.
#[test]
fn a_count_that_nothing_between_needs_goes_with_its_release() {
    let source = "import std.console\n\ntype Box = {\n    items: Array[Int]\n    name: String\n}\n\nfn quiet() {}\n\nfn sizes(box: Box): Int {\n    let items = box.items\n    items.length() + items[0]\n}\n\nfn beside(box: Box): Int {\n    defer quiet()\n    let items = box.items\n    let size = sizes(box)\n    size + items.length()\n}\n\nfn kept(box: Box): Array[Int] {\n    let items = box.items\n    items\n}\n\nfn grown(box: var Box): Int {\n    let items = box.items\n    box = Box { items: [], name: \"\" }\n    items.length()\n}\n\nfn main() {\n    var box = Box { items: [1, 2, 3], name: \"b\" }\n    console.println(\"{sizes(box)} {beside(box)} {kept(box).length()} {grown(var box)} {box.items.length()}\")\n    let boxes = [Box { items: [1], name: \"one\" }, Box { items: [2, 3], name: \"two\" }]\n    console.println(\"{boxes.iter().filter(one => one.items.length() > 1).sumBy(one => one.items.length())}\")\n}\n";
    let dir = project_at("paired-counts", &[("main.to", source.as_bytes())]);
    let notes = |function: &str| {
        let ran = common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(["build", "main.to", "--output", "main"])
            .env("TONDO_DUMP_MIR", format!("{function}@split again"))
            .current_dir(&dir)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&ran.stderr).into_owned();
        assert!(ran.status.success() && said.contains("== "), "{said}");
        said.matches("note pairs:").count()
    };
    // Of the copies of `sumBy`, the one with both closures inlined.
    assert_eq!([notes("sumBy"), notes("beside"), notes("kept"), notes("grown")], [1, 0, 0, 0]);
    let ran = common::command(dir.join("main")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&ran.stdout), "4 7 3 3 0\n2\n");
}

/// `TONDO_LAYOUT_SEED` lays a build's functions out in another order, the
/// same for the same seed: the program does what it did, its panics name
/// the same frames, and only where its code lies changes. The runtime's
/// functions and data move too, as the link orders them by the seed.
#[test]
fn a_layout_seed_moves_the_code_and_nothing_else() {
    let source: &[u8] = b"fn twice(n: Int): Int {\n    n * 2\n}\n\nfn deep(n: Int): Int {\n    if n == 0 {\n        \
        panic(\"bottom\")\n    }\n    deep(n - 1) + 1\n}\n\nfn main() {\n    let total = twice(21)\n    \
        deep(total % 3)\n}\n";
    let dir = project_at("layout-seed", &[("main.to", source)]);
    let built = |seed: Option<&str>, output: &str| {
        let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
        command.args(["build", "main.to", "--output", output]).current_dir(&dir);
        match seed {
            Some(seed) => command.env("TONDO_LAYOUT_SEED", seed),
            None => command.env_remove("TONDO_LAYOUT_SEED"),
        };
        let ran = command.output().unwrap();
        assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
        let run = common::command(dir.join(output)).env("TONDO_DUMP", "off").output().unwrap();
        let said = String::from_utf8_lossy(&run.stderr)
            .lines()
            .filter(|l| !l.contains("dump of"))
            .collect::<Vec<_>>()
            .join("\n");
        (std::fs::read(dir.join(output)).unwrap(), said)
    };
    let (plain, said) = built(None, "plain");
    let (one, said_one) = built(Some("1"), "one");
    // The same name, as macOS signs an executable with its name.
    let (again, _) = built(Some("1"), "one");
    let (two, said_two) = built(Some("2"), "two");
    assert!(said.contains("deep") && said.contains("bottom"), "{said}");
    assert_eq!((&said_one, &said_two), (&said, &said));
    assert_eq!(one, again);
    assert!(one != plain && two != one);
    // The runtime's functions, by their names, and the data, by where they
    // lie. Each system shows the functions by name. Its data it shows as
    // each names it: ELF keeps the runtime's statics named, while Mach-O,
    // with the runtime as it ships, names two of them and leaves the rest
    // as LLVM's anonymous constants (`anon.<hash>.<n>.llvm.<hash>`), so the
    // data is held by every data symbol the executable has, most of them
    // the runtime's on both.
    let runtime = |bytes: &[u8]| {
        use object::{Object, ObjectSymbol, SymbolKind};
        let file = object::File::parse(bytes).unwrap();
        let mut found = std::collections::BTreeMap::new();
        for symbol in file.symbols() {
            let Ok(name) = symbol.name() else { continue };
            let name = name.trim_start_matches('_');
            let ours = name.starts_with("tondo_rt_") || name.contains("13tondo_runtime");
            let data = symbol.kind() == SymbolKind::Data;
            if (ours && symbol.kind() == SymbolKind::Text) || data {
                found.insert(name.to_string(), (data, symbol.address()));
            }
        }
        found
    };
    let (plain, one, two) = (runtime(&plain), runtime(&one), runtime(&two));
    // Of those both executables have, the ones at another place.
    let moved = |data: bool, from: &std::collections::BTreeMap<String, (bool, u64)>| {
        one.iter().filter(|(name, (is, at))| *is == data && from.get(*name).is_some_and(|(_, was)| was != at)).count()
    };
    let (functions, data) = (one.values().filter(|(is, _)| !is).count(), one.values().filter(|(is, _)| *is).count());
    assert!(functions > 100 && data > 10, "{functions} functions, {data} data");
    assert!(moved(false, &two) > functions / 2 && moved(true, &two) > data / 2, "between two seeds");
    assert!(moved(false, &plain) > functions / 2 && moved(true, &plain) > data / 2, "against no seed");
}

/// With no seed, a Release build lays each function out after the one that
/// calls it first, from `main`: a caller and what it calls lie close.
#[test]
fn a_release_build_lays_a_function_after_its_caller() {
    let source: &[u8] = b"fn last(n: Int): Int {\n    if n <= 0 { 0 } else { last(n - 1) + 1 }\n}\n\n\
        fn other(n: Int): Int {\n    if n <= 0 { 0 } else { other(n - 2) + 2 }\n}\n\n\
        fn middle(n: Int): Int {\n    if n <= 0 { 0 } else { middle(n - 1) + last(n) }\n}\n\n\
        fn first(n: Int): Int {\n    if n <= 0 { 0 } else { first(n - 1) + middle(n) }\n}\n\n\
        fn main() {\n    if first(5) + other(3) == 0 {\n        panic(\"never\")\n    }\n}\n";
    let dir = project_at("call-order", &[("main.to", source)]);
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "main.to", "--output", "main"])
        .env_remove("TONDO_LAYOUT_SEED")
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    use object::{Object, ObjectSymbol};
    let bytes = std::fs::read(dir.join("main")).unwrap();
    let file = object::File::parse(&*bytes).unwrap();
    // The program's functions are `tondo_f<n>_<name>`, with Mach-O's `_`.
    let at = |name: &str| {
        file.symbols()
            .find(|symbol| {
                let named = symbol.name().unwrap_or_default().trim_start_matches('_');
                named.strip_prefix("tondo_f").and_then(|rest| rest.split_once('_')).is_some_and(|(_, is)| is == name)
            })
            .map(|symbol| symbol.address())
    };
    let order: Vec<Option<u64>> = ["main", "first", "middle", "last", "other"].iter().map(|name| at(name)).collect();
    assert!(order.iter().all(Option::is_some) && order.is_sorted(), "{order:x?}");
}

/// The releases a Release build drops after a move leave nothing alive and
/// release nothing twice. The case runs with regions, where a value of the
/// loop's region is let go of with it whether released or not: built
/// without them, every value is counted on the heap, so the check of leaks
/// sees each release a move should have kept. A pass that took the record's
/// first text for its only counted part, and dropped the release that the
/// second still needed, fails here with "4 object(s) leaked", and passes
/// the case.
#[test]
fn releases_dropped_after_moves_leak_nothing_without_regions() {
    let case = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/cases/run/moved_released.to");
    let source = std::fs::read_to_string(case).unwrap();
    let expected: String = source
        .lines()
        .filter_map(|line| line.strip_prefix("// expect-stdout: "))
        .map(|line| format!("{line}\n"))
        .collect();
    let dir = project_at("moved-released", &[("main.to", source.as_bytes())]);
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "main.to", "--no-lifetimes", "--output", "main"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let ran = common::command(dir.join("main")).env("TONDO_RT_CHECK_LEAKS", "1").output().unwrap();
    assert!(ran.status.success(), "{:?}: {}", ran.status, String::from_utf8_lossy(&ran.stderr));
    assert_eq!(String::from_utf8_lossy(&ran.stdout), expected);
}

/// `--no-logpoints`, or `logpoints = false` in a project's `[build]`, builds
/// a program without the places a logpoint writes its call at, the start of
/// each line: its functions are smaller, it does what it did, and the build
/// is one of its own, not the other's from the cache. Another value of the
/// key says what to write.
#[test]
fn a_build_without_logpoint_sites() {
    let source: &[u8] = b"import std.console\n\nfn fib(n: Int): Int {\n    if n < 2 {\n        return n\n    }\n    \
        fib(n - 1) + fib(n - 2)\n}\n\nfn main() {\n    console.println(\"{fib(20)}\")\n}\n";
    let dir =
        project_at("no-logpoint-sites", &[("src/main.to", source), ("tondo.toml", b"[package]\nname = \"fib\"\n")]);
    let tondo_in = |args: &[&str]| {
        let ran = common::command(env!("CARGO_BIN_EXE_tondo")).args(args).current_dir(&dir).output().unwrap();
        assert!(ran.status.success(), "{args:?}: {}", String::from_utf8_lossy(&ran.stderr));
        String::from_utf8_lossy(&ran.stdout).into_owned()
    };
    let size = |said: &str| -> u64 {
        let first = said.lines().next().unwrap_or_default();
        let bytes = first.split('(').nth(1).and_then(|rest| rest.split(' ').next());
        bytes.and_then(|bytes| bytes.parse().ok()).unwrap_or_else(|| panic!("{said}"))
    };
    let with = size(&tondo_in(&["asm", ".", "fib"]));
    let without = size(&tondo_in(&["asm", ".", "fib", "--no-logpoints"]));
    assert!(without < with, "{without} bytes without sites, {with} with them");
    assert_eq!(tondo_in(&["run", ".", "--no-logpoints"]), "6765\n");
    assert_eq!(tondo_in(&["run", "."]), "6765\n");
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"fib\"\n\n[build]\nlogpoints = false\n").unwrap();
    assert_eq!(size(&tondo_in(&["asm", ".", "fib"])), without);
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"fib\"\n\n[build]\nlogpoints = \"no\"\n").unwrap();
    let (_, stderr, status) = tondo(&dir, &["check", "."]);
    assert_eq!(status, 3, "{stderr}");
    assert!(stderr.contains("tondo.toml:5: `logpoints = false` builds the program without"), "{stderr}");
}

/// `--no-lifetimes`, or `lifetimes = false` in a project's `[build]`, builds a
/// program that puts nothing in a region: what a turn of a loop makes goes
/// on the heap, the program does what it did, and the build is one of its
/// own, not the other's from the cache. Another value of the key says what
/// to write.
#[test]
fn a_build_without_regions() {
    let source: &[u8] = b"import std.console\n\nfn turns(count: Int): Int {\n    var total = 0\n    \
        for i in 0..count {\n        var row = [i, i + 1]\n        row.push(i)\n        total += row.length()\n    \
        }\n    total\n}\n\nfn main() {\n    console.println(\"{turns(1000)}\")\n}\n";
    let dir = project_at("no-lifetimes", &[("src/main.to", source), ("tondo.toml", b"[package]\nname = \"turns\"\n")]);
    let tondo_in = |args: &[&str]| {
        let ran = common::command(env!("CARGO_BIN_EXE_tondo")).args(args).current_dir(&dir).output().unwrap();
        assert!(ran.status.success(), "{args:?}: {}", String::from_utf8_lossy(&ran.stderr));
        String::from_utf8_lossy(&ran.stdout).into_owned()
    };
    let regions = |said: &str| said.matches("tondo_rt_region").count();
    assert!(regions(&tondo_in(&["asm", ".", "turns"])) > 0);
    assert_eq!(regions(&tondo_in(&["asm", ".", "turns", "--no-lifetimes"])), 0);
    assert_eq!(tondo_in(&["run", ".", "--no-lifetimes"]), "3000\n");
    assert_eq!(tondo_in(&["run", "."]), "3000\n");
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"turns\"\n\n[build]\nlifetimes = false\n").unwrap();
    assert_eq!(regions(&tondo_in(&["asm", ".", "turns"])), 0);
    assert_eq!(tondo_in(&["run", "."]), "3000\n");
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"turns\"\n\n[build]\nlifetimes = \"no\"\n").unwrap();
    let (_, stderr, status) = tondo(&dir, &["check", "."]);
    assert_eq!(status, 3, "{stderr}");
    assert!(stderr.contains("tondo.toml:5: `lifetimes = false` builds the program without regions"), "{stderr}");
}

/// `tondo asm` writes the machine code a release build makes of a
/// function, under the lines of the program it is of, with its IR before
/// and after Cranelift optimizes it with `--clif`, as data with `--json`,
/// and with `--against` what changed since a git revision.
/// `tondo compiler` says where a tondo to compare with is: an executable as
/// given, or a revision of tondo's repository, which is built once; and
/// `optimizations --compiler` what another tondo makes of the same code.
#[test]
fn compares_with_another_compiler() {
    let source = "import std.console\n\nfn main() {\n    var all: Array[String] = []\n    for i in 0..3 {\n        \
        all.push(\"{i}\")\n    }\n    console.println(\"{all.length()}\")\n}\n";
    let dir = project_at("compiler", &[("main.to", source.as_bytes())]);
    let tondo_bin = env!("CARGO_BIN_EXE_tondo");
    let (said, stderr, status) = tondo(&dir, &["compiler", tondo_bin]);
    assert_eq!(status, 0, "{stderr}");
    let canonical = Path::new(tondo_bin).canonicalize().unwrap();
    assert_eq!(said.trim(), canonical.display().to_string());
    let (data, _) = json(&dir, &["compiler", tondo_bin, "--json"]);
    assert_eq!(data["path"], canonical.display().to_string(), "{data}");
    // Neither a tondo nor a revision.
    let (_, stderr, status) = tondo(&dir, &["compiler", "nothing"]);
    assert_eq!(status, 3, "{stderr}");
    assert!(stderr.contains("no revision nothing") || stderr.contains("nor a revision"), "{stderr}");
    // This tondo against itself compares nothing, and says so first, with
    // the way on.
    let (_, stderr, status) = tondo(&dir, &["optimizations", "main.to", "--compiler", tondo_bin]);
    assert_ne!(status, 0, "{stderr}");
    assert!(stderr.contains("comparing with the tondo of") && stderr.contains("byte for byte"), "{stderr}");
    assert!(stderr.contains("--same compares them anyway"), "{stderr}");
    // The same compiler makes the same of the code.
    let (said, stderr, status) = tondo(&dir, &["optimizations", "main.to", "--compiler", tondo_bin, "--same"]);
    assert_eq!(status, 0, "{stderr}");
    assert!(said.contains("makes of the code what the tondo of"), "{said}");
    let (data, _) = json(&dir, &["optimizations", "main.to", "--compiler", tondo_bin, "--same", "--json"]);
    assert_eq!(data["compared"]["sha256"], data["compared"]["this_sha256"], "{data}");
    assert_eq!((&data["gone"], &data["new"]), (&json!([]), &json!([])), "{data}");
    let (_, stderr, status) = tondo(&dir, &["optimizations", "main.to", "--compiler", tondo_bin, "--against", "HEAD"]);
    assert_eq!(status, 2, "{stderr}");
}

/// A comparison of two compilers says which of them refuses the code, and
/// why: this one, the other, or both for a library with no `main`, whose
/// tests are what there is to read. A benchmark's is told before anything
/// is measured with this one, and what the other wrote itself only once.
#[test]
fn says_which_compiler_refuses_the_code() {
    let program =
        |body: &str| format!("fn twice(n: Int): Int {{\n    {body}\n}}\n\nfn main() {{\n    _ = twice(2)\n}}\n");
    let (good, bad) = (program("n * 2"), program("n * \"2\""));
    let manifest = b"[package]\nname = \"app\"\nversion = \"0.1.0\"\n";
    let library = "pub fn half(n: Int): Int {\n    n / 2\n}\n";
    let test = "import std.testing\n\ntest halves {\n    testing.bench(\"half\", () => half(4))\n}\n";
    // As a library for C, which publishes a function; one does not (E1807).
    let published = library.replace("pub fn", "pub extern fn");
    let files: [(&str, &[u8]); 15] = [
        ("goodc/tondo.toml", manifest),
        ("goodc/src/app.to", published.as_bytes()),
        ("goodc/src/app_test.to", test.as_bytes()),
        ("badc/tondo.toml", manifest),
        ("badc/src/app.to", library.as_bytes()),
        ("badc/src/app_test.to", test.as_bytes()),
        ("good.to", good.as_bytes()),
        ("bad.to", bad.as_bytes()),
        ("half.to", library.as_bytes()),
        ("goodlib/tondo.toml", manifest),
        ("goodlib/src/app.to", library.as_bytes()),
        ("goodlib/src/app_test.to", test.as_bytes()),
        ("badlib/tondo.toml", manifest),
        ("badlib/src/app.to", library.as_bytes()),
        ("badlib/src/app_test.to", b"test halves {\n    assert(half(4) == \"2\")\n}\n"),
    ];
    let dir = project_at("refusing-compiler", &files);
    // Another tondo, which refuses what this one compiles, and the other way
    // round: it is given the other of the two programs.
    let other = dir.join("other-tondo");
    let swapped = format!(
        "#!/bin/sh\nfor given in \"$@\"; do\n    shift\n    case $given in\n    good*) given=bad${{given#good}} ;;\n    \
         bad*) given=good${{given#bad}} ;;\n    esac\n    set -- \"$@\" \"$given\"\ndone\nexec '{}' \"$@\"\n",
        env!("CARGO_BIN_EXE_tondo")
    );
    common::script(&other, &swapped);
    let other = other.to_str().unwrap();
    let this = "the code does not compile with this tondo, so there is nothing to compare:\nerror[";
    let theirs =
        format!("the code does not compile with the tondo at {}", Path::new(other).canonicalize().unwrap().display());
    let theirs = format!("{theirs}, so there is nothing to compare:\nerror[");
    let asm = ["asm", "--all"];
    for command in [&asm[..], &["optimizations"]] {
        for (file, refused, wrong) in [("bad.to", this, "bad.to:2:"), ("good.to", &theirs, "bad.to:2:")] {
            let args = [command, &[file, "--compiler", other]].concat();
            let (_, stderr, status) = tondo(&dir, &args);
            assert_eq!(status, 3, "{stderr}");
            assert!(stderr.contains(refused) && stderr.contains(wrong), "{args:?}: {stderr}");
            let (told, _) = json(&dir, &[&args[..], &["--json"]].concat());
            assert!(told["message"].as_str().unwrap().contains(refused), "{told}");
        }
        // A library on its own, compared or not.
        let help = "for a project, `--tests`, or `tests` through MCP, reads the code its tests run, as a library's";
        let (_, stderr, status) = tondo(&dir, &[command, &["half.to", "--compiler", other]].concat());
        assert!(status == 3 && stderr.contains("error[E1806]") && stderr.contains(help), "{stderr}");
        let (_, stderr, status) = tondo(&dir, &[command, &["half.to"]].concat());
        assert!(status == 1 && stderr.contains("error[E1806]") && stderr.contains(help), "{stderr}");
        let (told, _) = json(&dir, &[command, &["half.to", "--json"]].concat());
        assert!(told["diagnostics"][0]["message"].as_str().unwrap().contains(help), "{told}");
    }
    let above = theirs.replace("\nerror[", " its diagnostics are above");
    let bench =
        |project, more: &[&str]| tondo(&dir, &[&["test", project, "--bench", "--compiler", other][..], more].concat());
    for (project, more, refused, asked, wrong) in [
        ("badlib", &[][..], this, false, "badlib/src/app_test.to:2:"),
        ("goodlib", &[], &above, true, "badlib/src/app_test.to:2:"),
        ("badc", &["--library"], this, false, "error[E1807]"),
        ("goodc", &["--library"], &above, true, "error[E1807]"),
    ] {
        let (_, stderr, status) = bench(project, more);
        assert_eq!(status, 3, "{stderr}");
        assert!(stderr.contains(refused) && stderr.matches(wrong).count() == 1, "{stderr}");
        assert_eq!(stderr.contains("measuring the benchmarks"), asked, "{stderr}");
    }
    // One that stops before it reads the code wrote none of its errors.
    let old = dir.join("old-tondo");
    let refuses = format!(
        "#!/bin/sh\ncase \"$*\" in *--no-lifetimes*) echo 'unknown option' >&2; exit 2 ;; esac\nexec '{other}' \"$@\"\n"
    );
    common::script(&old, &refuses);
    let asked = ["test", "goodlib", "--bench", "--no-lifetimes", "--compiler", old.to_str().unwrap()];
    let (_, stderr, status) = tondo(&dir, &asked);
    assert_eq!(status, 3, "{stderr}");
    assert!(stderr.contains(&theirs.replace("other-tondo", "old-tondo")) && !stderr.contains("are above"), "{stderr}");
    let (told, _) = json(&dir, &["test", "goodlib", "--bench", "--compiler", other, "--json"]);
    assert!(told["message"].as_str().unwrap().contains(&theirs), "{told}");
}

/// A call of the library that stays a call says what the places in the
/// function it calls make, as words and as data, and `--into` opens that
/// function: its own places, told as the program's are, and no other.
#[test]
fn opens_a_library_call_and_sums_its_places() {
    let source = "import std.console\nimport std.json\n\ntype Config = {\n    name: String\n    tags: Array[String]\n}\n\n\
        fn main() {\n    let config: Config = json.decode(\"{{\\\"name\\\": \\\"app\\\", \\\"tags\\\": []}}\") ?? panic(\"no\")\n    \
        console.println(config.name)\n}\n";
    let dir = project_at("into", &[("main.to", source.as_bytes())]);
    let (said, stderr, status) = tondo(&dir, &["optimizations", "main.to", "--kind", "call"]);
    assert_eq!(status, 0, "{stderr}");
    let call = said
        .lines()
        .find(|line| line.contains("stays a call of `json.whole[Config]`"))
        .unwrap_or_else(|| panic!("{said}"));
    // "1 place in it makes values …", or "places … make".
    assert!(call.contains(" in it make"), "{call}");
    let (data, _) = json(&dir, &["optimizations", "main.to", "--kind", "call", "--json"]);
    let found = data["optimizations"].as_array().unwrap();
    let call = found.iter().find(|o| o["text"].as_str().unwrap_or_default().contains("json.whole")).unwrap();
    let places = &call["places"];
    let total: u64 = ["heap", "regions", "caller"].iter().map(|key| places[key].as_u64().unwrap()).sum();
    assert!(total > 0, "{call}");
    // The function opened, at its own places, and nothing of `main`.
    let (said, stderr, status) = tondo(&dir, &["optimizations", "main.to", "--into", "json.whole"]);
    assert_eq!(status, 0, "{stderr}");
    assert!(!said.is_empty() && said.lines().all(|line| line.starts_with("<std>/json.to:")), "{said}");
    assert!(said.lines().all(|line| line.ends_with("(in json.whole[Config])")), "{said}");
    // By its name as the line gives it, too, and none that the build has.
    let (same, _, status) = tondo(&dir, &["optimizations", "main.to", "--into", "json.whole[Config]"]);
    assert_eq!((status, &same), (0, &said));
    let (_, stderr, status) = tondo(&dir, &["optimizations", "main.to", "--into", "nothing.here"]);
    assert_eq!(status, 3, "{stderr}");
    assert!(stderr.contains("no function `nothing.here`"), "{stderr}");
    let (_, stderr, status) = tondo(&dir, &["optimizations", "main.to", "--into", "json.whole", "--against", "HEAD"]);
    assert_eq!(status, 2, "{stderr}");
}

/// `check --performance` names what a loop costs that the compiler cannot
/// take away: `removeAt(0)` on an array in a loop (W1024), a written
/// pattern compiled where it runs each time (W1025); not in `main`, which
/// runs once, and not without the option.
/// A type's constant is read through its module and type from another
/// module, and only when it is `pub`; `tondo api` shows it with the type.
#[test]
fn a_types_constant_is_read_from_another_module() {
    let dir = scratch("type-constants");
    std::fs::create_dir_all(dir.join("src/shapes")).unwrap();
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"app\"\n").unwrap();
    let shapes = "pub type Point = {\n    x: Int\n    y: Int\n}\n\n/// Where the axes cross.\n\
        pub const Point.Origin: Point = Point { x: 0, y: 0 }\n\nconst Point.Hidden: Point = Point { x: 1, y: 1 }\n\n\
        pub fn hidden(): Point {\n    Point.Hidden\n}\n";
    std::fs::write(dir.join("src/shapes/shapes.to"), shapes).unwrap();
    let main = |read: &str| {
        format!("import std.console\nimport app.shapes\n\nfn main() {{\n    console.println(\"{{{read}}}\")\n}}\n")
    };
    std::fs::write(dir.join("src/main.to"), main("shapes.Point.Origin.x + shapes.hidden().y")).unwrap();
    let (stdout, stderr, status) = tondo(&dir, &["run", "."]);
    assert_eq!((stdout.as_str(), status), ("1\n", 0), "{stderr}");
    std::fs::write(dir.join("src/main.to"), main("shapes.Point.Hidden.x")).unwrap();
    let (_, stderr, status) = tondo(&dir, &["check", "."]);
    assert_eq!(status, 1, "{stderr}");
    assert!(stderr.contains("E1501") && stderr.contains("`shapes.Point.Hidden` is private to its module"), "{stderr}");
    let (api, _, _) = tondo(&dir, &["api", "app.shapes.Point"]);
    assert!(api.contains("/// Where the axes cross.\npub const Point.Origin: Point"), "{api}");
}

/// The library's modules call the private operations of each other's types,
/// and a program does not, whatever its modules are called.
#[test]
fn a_private_operation_of_the_library_is_not_a_programs() {
    let reads = |package: &str| {
        format!(
            "import std.console\nimport std.fs\n{package}\nfn main() {{\n    console.println(\"{{fs.disk().place()}}\")\n}}\n"
        )
    };
    let refused = |dir: &std::path::Path, args: &[&str]| {
        let (_, stderr, status) = tondo(dir, args);
        assert_eq!(status, 1, "{stderr}");
        assert!(stderr.contains("E1501") && stderr.contains("FileSystem.place` is private to its module"), "{stderr}");
    };
    let dir = scratch("library-private");
    std::fs::write(dir.join("http.to"), reads("")).unwrap();
    refused(&dir, &["check", "http.to"]);
    std::fs::create_dir_all(dir.join("<std>")).unwrap();
    std::fs::write(dir.join("<std>/http.to"), reads("")).unwrap();
    refused(&dir, &["check", "<std>/http.to"]);
    let dir = scratch("library-private-app");
    std::fs::create_dir_all(dir.join("src/http")).unwrap();
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"app\"\n").unwrap();
    std::fs::write(dir.join("src/main.to"), "import app.http\n\nfn main() {\n    http.shown()\n}\n").unwrap();
    std::fs::write(dir.join("src/http/http.to"), reads("").replace("fn main()", "pub fn shown()")).unwrap();
    refused(&dir, &["check", "."]);
}

#[test]
fn performance_warnings_name_what_the_compiler_cannot_fix() {
    let dir = scratch("performance");
    let program = "import std.console\nimport std.regex\n\nfn words(text: String): Int {\n    \
        let pattern = regex.Regex.compile(r\"\\w+\") ?? return 0\n    _ = pattern\n    text.length()\n}\n\n\
        fn main() {\n    let once = regex.Regex.compile(r\"\\d+\")\n    _ = once\n    var queue = [1, 2, 3]\n    \
        for not queue.isEmpty() {\n        _ = queue.removeAt(0)\n    }\n    var front = [1]\n    \
        front.insert(0, 2)\n    console.println(\"{words(\"a\")} {front}\")\n}\n";
    std::fs::write(dir.join("main.to"), program).unwrap();
    let (data, status) = json(&dir, &["check", "main.to", "--performance", "--json"]);
    assert_eq!(status, 0, "{data}");
    let found: Vec<(String, u64)> = data["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["code"].as_str().is_some_and(|code| code.starts_with("W102")))
        .map(|d| (d["code"].as_str().unwrap().to_string(), d["range"]["start"]["line"].as_u64().unwrap_or(0) + 1))
        .collect();
    assert_eq!(found, [("W1025".to_string(), 5), ("W1024".to_string(), 15)], "{data}");
    let (data, _) = json(&dir, &["check", "main.to", "--json"]);
    assert!(!data.to_string().contains("W102"), "{data}");
    // An array the same loop searches and pushes to looks at more on every
    // turn, nested loops too, said once; one the loop only reads, or a
    // `Set`, says nothing.
    let program = "fn main() {\n    let words = [\"a\", \"b\", \"a\"]\n    let banned = [\"x\"]\n    \
        var kept: Array[String] = []\n    var seen = [\"z\"].toSet()\n    for word in words {\n        \
        if not kept.contains(word) and not banned.contains(word) and not seen.contains(word) {\n            \
        kept.push(word)\n        }\n    }\n    var pairs: Array[Int] = []\n    for i in 0..3 {\n        \
        for j in 0..3 {\n            if not (i * j in pairs) {\n                pairs.push(i * j)\n            }\n        \
        }\n    }\n    _ = (kept, pairs, seen)\n}\n";
    std::fs::write(dir.join("searched.to"), program).unwrap();
    let (data, _) = json(&dir, &["check", "searched.to", "--performance", "--json"]);
    let found: Vec<(u64, String)> = data["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["code"] == "W1023")
        .map(|d| (d["range"]["start"]["line"].as_u64().unwrap() + 1, d["message"].as_str().unwrap().to_string()))
        .collect();
    assert_eq!(found.iter().map(|(line, _)| *line).collect::<Vec<_>>(), [7, 14], "{data}");
    assert!(found[0].1.contains("`var keptSet = kept.toSet()` before the loop"), "{data}");
}

/// `--timings` says where a build's time went, after it and in its JSON:
/// its phases, and the files and functions the code generator took longest
/// on; that a build came from the cache; and in `check`, only its own. What
/// follows `--` is the program's.
#[test]
fn timings_say_where_a_build_went() {
    let dir = scratch("timings");
    let program = "import std.console\nimport std.env\n\nfn twice(n: Int): Int {\n    n * 2\n}\n\nfn main() {\n    \
        console.println(\"{twice(21)} {env.args()}\")\n}\n";
    std::fs::write(dir.join("main.to"), program).unwrap();
    let (_, err, code) = tondo(&dir, &["build", "main.to", "--output", "app", "--timings"]);
    assert_eq!(code, 0, "{err}");
    assert!(err.starts_with("the build took ") && err.contains("\n  reading and checking "), "{err}");
    assert!(err.contains("\n  code generator ") && err.contains("\n  link "), "{err}");
    assert!(err.contains("\nthe functions:\n") && err.contains("  main.to\n"), "{err}");
    let (data, _) = json(&dir, &["build", "main.to", "--output", "app", "--timings", "--json"]);
    let phases: Vec<&str> =
        data["timings"]["phases"].as_array().unwrap().iter().filter_map(|p| p["phase"].as_str()).collect();
    assert!(phases.contains(&"code generator") && phases.contains(&"link"), "{data}");
    let main = data["timings"]["functions"].as_array().unwrap().iter().find(|f| f["function"] == "main");
    assert!(main.is_some_and(|main| main["file"] == "main.to" && main["ms"].as_f64().is_some()), "{data}");
    // The second run finds its build in the cache; the program's own
    // `--timings` is its argument.
    tondo(&dir, &["run", "main.to"]);
    let (out, err, code) = tondo(&dir, &["run", "main.to", "--timings", "--", "--timings"]);
    assert_eq!((out.as_str(), code), ("42 [--timings]\n", 0), "{err}");
    assert!(err.starts_with("the build took ") && err.contains(", from the cache\n"), "{err}");
    let (_, err, code) = tondo(&dir, &["check", "main.to", "--timings"]);
    assert_eq!(code, 0, "{err}");
    assert!(err.starts_with("the check took ") && !err.contains("link"), "{err}");
}

/// Commands that run at once each have a directory for a while, whatever the others take
/// away as left, and none is there once they end.
#[test]
fn commands_at_once_each_have_a_temporary_directory() {
    let dir = scratch("cli-at-once");
    let temporary = dir.join("temporary");
    std::fs::create_dir(&temporary).unwrap();
    std::fs::write(dir.join("main.to"), "fn main() {}\n").unwrap();
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                for _ in 0..4 {
                    let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
                    command.args(["size", "main.to"]).current_dir(&dir).env("TMPDIR", &temporary);
                    let output = command.output().unwrap();
                    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
                }
            });
        }
    });
    let left: Vec<_> = std::fs::read_dir(&temporary).unwrap().map(|entry| entry.unwrap().file_name()).collect();
    assert!(left.is_empty(), "{left:?}");
}

/// `tondo size` says what an executable weighs, by part and by function,
/// stripped or not, and what changed from a revision's.
#[test]
fn size_says_what_an_executable_weighs() {
    let dir = scratch("size");
    let source = "import std.console\n\nfn letters(text: String): Int {\n    var count = 0\n    for c in text.chars() {\n        \
        if c.isLetter() {\n            count += 1\n        }\n    }\n    count\n}\n\nfn main() {\n    \
        console.println(\"{letters(\"hello\")}\")\n}\n";
    std::fs::write(dir.join("main.to"), source).unwrap();
    let (data, status) = json(&dir, &["size", "main.to", "--json"]);
    assert_eq!(status, 0, "{data}");
    let part = |data: &Value, name: &str| {
        let parts = data["parts"].as_array().unwrap();
        parts.iter().find(|p| p["part"] == name).and_then(|p| p["bytes"].as_u64()).unwrap()
    };
    let sum: u64 = data["parts"].as_array().unwrap().iter().filter_map(|p| p["bytes"].as_u64()).sum();
    assert_eq!(Some(sum), data["size"].as_u64(), "{data}");
    let own = part(&data, "the program's code");
    assert!(own > 0 && part(&data, "the runtime's code") > own, "{data}");
    let (letters, _) = json(&dir, &["size", "main.to", "--function", "letters", "--json"]);
    let first = &letters["functions"][0];
    assert_eq!((&first["function"], &first["place"]), (&json!("letters"), &json!("main.to")), "{letters}");
    assert_eq!(first["part"], "the program's code", "{letters}");
    // Without the symbols' names: smaller, the same code.
    let (stripped, _) = json(&dir, &["size", "main.to", "--strip", "--json"]);
    assert!(stripped["size"].as_u64() < data["size"].as_u64(), "{stripped}");
    assert_eq!((part(&stripped, "the names of symbols"), part(&stripped, "the program's code")), (0, own));
    // Since a revision: a function more.
    let git = |args: &[&str]| assert!(common::command("git").args(args).current_dir(&dir).status().unwrap().success());
    git(&["init", "-q"]);
    git(&["add", "main.to"]);
    git(&["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "commit", "-qm", "one"]);
    let more = source.replace(
        "fn main() {\n",
        "fn shout(text: String): String {\n    \"{text}!\"\n}\n\nfn main() {\n    \
        console.println(shout(\"hi\"))\n",
    );
    std::fs::write(dir.join("main.to"), more).unwrap();
    let (changed, status) = json(&dir, &["size", "main.to", "--against", "HEAD", "--json"]);
    assert_eq!(status, 0, "{changed}");
    let changes = &changed["changes"];
    let program = changes["parts"].as_array().unwrap().iter().find(|p| p["part"] == "the program's code").unwrap();
    assert!(program["change"].as_i64().unwrap() > 0, "{changed}");
    let (named, _) = json(&dir, &["size", "main.to", "--against", "HEAD", "--function", "shout", "--json"]);
    let shout = named["changes"]["functions"].as_array().unwrap().iter().find(|f| f["function"] == "shout");
    assert!(shout.is_some_and(|shout| shout["before"] == 0), "{named}");
    let (said, _, _) = tondo(&dir, &["size", "main.to", "--against", "HEAD", "--function", "shout"]);
    assert!(said.contains(" at HEAD: +") && said.contains("  shout  (main.to)"), "{said}");
}

/// With `--tests`, `optimizations` and `asm` read the code of the tests and
/// benchmarks, as `tondo test --bench` builds it.
#[test]
fn sees_the_code_of_tests() {
    let tests = b"import std.testing\n\nfn doubled(values: Array[Int]): Int {\n    var total = 0\n    \
        for value in values {\n        total += value * 2\n    }\n    total\n}\n\n\
        test sums {\n    testing.bench(\"doubled\", () { doubled([1, 2, 3]) })\n}\n";
    let dir = project_at("tests_code", &[("main.to", b"fn main() {}\n"), ("main_test.to", tests)]);
    let (said, stderr, status) = tondo(&dir, &["optimizations", "--tests"]);
    assert_eq!(status, 0, "{stderr}");
    assert!(said.contains("main_test.to:12:") && said.contains("is inlined: the body of `doubled`"), "{said}");
    let (data, _) = json(&dir, &["optimizations", "--tests", "--json"]);
    let test_file = |o: &Value| o["file"].as_str().is_some_and(|file| file.ends_with("main_test.to"));
    assert!(data["optimizations"].as_array().unwrap().iter().any(test_file), "{data}");
    let (said, _, _) = tondo(&dir, &["optimizations"]);
    assert!(!said.contains("main_test.to"), "{said}");
    let (said, stderr, status) = tondo(&dir, &["asm", "--tests", "doubled"]);
    assert_eq!(status, 0, "{stderr}");
    assert!(said.starts_with("doubled ("), "{said}");
}

/// `asm` says at a loop's line what a turn of it runs on its common path,
/// without the cold blocks of panics, and of a loop that runs four turns at
/// a time, what the four run and what one of the last runs.
#[test]
fn asm_says_what_a_turn_of_a_loop_runs() {
    let dir = scratch("turns");
    let program = "import std.console\n\nfn letters(text: String): Int {\n    var count = 0\n    \
        for c in text.chars() {\n        if c.isLetter() {\n            count += 1\n        }\n    }\n    count\n}\n\n\
        fn total(values: Array[Int]): Int {\n    var sum = 0\n    for value in values {\n        sum += value\n    }\n    \
        sum\n}\n\nfn main() {\n    console.println(\"{letters(\"hello\")} {total([1, 2, 3])}\")\n}\n";
    std::fs::write(dir.join("main.to"), program).unwrap();
    // Said at the loop's line, not at the iterator's, whose code comes first.
    let (said, stderr, status) = tondo(&dir, &["asm", "main.to", "letters"]);
    assert_eq!(status, 0, "{stderr}");
    let turn = "main.to:5  for c in text.chars() {\n        ; a turn of the loop runs ";
    assert!(said.contains(turn) && said.contains("instructions on its common path, by the way it branches:"), "{said}");
    assert!(!said.contains("prelude.to:2484  if self.offset >= self.text.byteLength() {\n        ; a turn"), "{said}");
    let (said, stderr, status) = tondo(&dir, &["asm", "main.to", "total"]);
    assert_eq!(status, 0, "{stderr}");
    let line = said.split("main.to:15  for value in values {\n").nth(1).unwrap_or_default();
    assert!(line.starts_with("        ; four turns at once run "), "{said}");
    assert!(line.contains("\n        ; a turn of the last ones, one at a time, runs "), "{said}");
    assert!(line.lines().next().is_some_and(|turn| turn.ends_with("and no call")), "{said}");
    // A loop of four turns in two versions, one that keeps a check and one
    // that does not, and the one for the last turns: told apart by size.
    let program = "type Reading = { sensor: String, value: Float }\n\nfn mean(readings: Array[Reading], sensor: String): Float {\n    \
        var total = 0.0\n    var count = 0\n    for reading in readings {\n        if reading.sensor == sensor {\n            \
        total += reading.value\n            count += 1\n        }\n    }\n    if count == 0 { 0.0 } else { total / Float(count) }\n}\n\n\
        fn main() {\n    _ = mean([Reading { sensor: \"a\", value: 1.0 }], \"a\")\n}\n";
    std::fs::write(dir.join("mean.to"), program).unwrap();
    let (said, stderr, status) = tondo(&dir, &["asm", "mean.to", "mean"]);
    assert_eq!(status, 0, "{stderr}");
    let line = said.split("mean.to:6  for reading in readings {\n").nth(1).unwrap_or_default();
    let turns: Vec<&str> =
        line.lines().take_while(|l| l.starts_with("        ; ") && l.contains("common path")).collect();
    let last = turns.iter().filter(|t| t.contains("a turn of the last ones")).count();
    assert!(
        last == 1 && turns.len() > 1 && turns[..turns.len() - 1].iter().all(|t| t.contains("four turns at once")),
        "{said}"
    );
}

/// A loop over a text's characters that does not read them decodes none:
/// the character the iterator gives is a value nothing reads, which a
/// Release build drops with its decoding.
#[test]
fn a_loop_that_reads_no_character_decodes_none() {
    let dir = scratch("undecoded");
    let program = "import std.console\n\nfn counted(text: String): Int {\n    var count = 0\n    \
        for _ in text.chars() {\n        count += 1\n    }\n    count\n}\n\n\
        fn main() {\n    console.println(\"{counted(\"año 💡 ok\")}\")\n}\n";
    std::fs::write(dir.join("main.to"), program).unwrap();
    let (said, stderr, status) = tondo(&dir, &["asm", "main.to", "counted"]);
    assert_eq!(status, 0, "{stderr}");
    assert!(said.contains("count += 1") && !said.contains("scalarAt"), "{said}");
    let (said, _, _) = tondo(&dir, &["run", "main.to"]);
    assert_eq!(said, "8\n");
}

/// The optimizer places a copy of an addition whose constant it makes again
/// beside it, and the copy is of the addition's line: without it the listing
/// gives that code to the line before.
#[test]
fn a_copied_addition_keeps_its_line() {
    let dir = scratch("copied-line");
    let program = "import std.console\n\nfn tallied(text: String): Int {\n    var spaces = 0\n    var others = 0\n    \
        for c in text.chars() {\n        if c == ' ' {\n            spaces += 1\n        } else {\n            \
        others += 1\n        }\n    }\n    spaces * 100 + others\n}\n\n\
        fn main() {\n    console.println(\"{tallied(\"a b c\")}\")\n}\n";
    std::fs::write(dir.join("main.to"), program).unwrap();
    let (said, stderr, status) = tondo(&dir, &["asm", "main.to", "tallied"]);
    assert_eq!(status, 0, "{stderr}");
    assert!(said.contains("main.to:8  spaces += 1\n") && said.contains("main.to:10  others += 1\n"), "{said}");
    let (said, _, _) = tondo(&dir, &["run", "main.to"]);
    assert_eq!(said, "203\n");
}

/// A Release build starts a loop's turn on 32 bytes, where the processor
/// fetches and caches its decoded instructions, so that no layout of the
/// code splits a short loop across two of them.
#[test]
fn a_release_loop_starts_on_32_bytes() {
    if !cfg!(target_arch = "x86_64") {
        return;
    }
    let dir = scratch("aligned");
    let program = "import std.console\n\nfn total(values: Array[Int]): Int {\n    var sum = 0\n    \
        for value in values {\n        sum += value\n    }\n    sum\n}\n\n\
        fn main() {\n    console.println(\"{total([1, 2, 3])}\")\n}\n";
    std::fs::write(dir.join("main.to"), program).unwrap();
    let (said, stderr, status) = tondo(&dir, &["asm", "main.to", "total"]);
    assert_eq!(status, 0, "{stderr}");
    // Each instruction's offset and text, to find where a jump back lands:
    // its displacement counts from the instruction after it.
    let code: Vec<(u64, &str)> = said
        .lines()
        .filter_map(|line| {
            let (offset, text) = line.trim_start().split_once("  ")?;
            Some((u64::from_str_radix(offset, 16).ok()?, text))
        })
        .collect();
    let back: Vec<u64> = code
        .windows(2)
        .filter_map(|pair| {
            let back = pair[0].1.split_once(" $-0x")?.1;
            Some(pair[1].0 - u64::from_str_radix(back, 16).ok()?)
        })
        .collect();
    assert!(!back.is_empty() && back.iter().all(|to| to % 32 == 0), "{back:x?}\n{said}");
}

/// `asm --runtime` gives the machine code of a function of the runtime, as
/// this tondo links it, and what changed in it from another tondo's.
#[test]
fn the_machine_code_of_the_runtime() {
    let dir = scratch("runtime-code");
    let (said, stderr, status) = tondo(&dir, &["asm", "--runtime", "tondo_rt_array_push"]);
    assert_eq!(status, 0, "{stderr}");
    assert!(said.starts_with("tondo_rt_array_push ("), "{said}");
    let (data, _) = json(&dir, &["asm", "--runtime", "tondo_rt_array_push", "--json"]);
    let functions = data["functions"].as_array().unwrap();
    assert_eq!(functions.len(), 1, "{data}");
    // What it calls is named, not where it is.
    let calls = functions[0]["instructions"].as_array().unwrap().iter().filter(|i| i["target"].is_string()).count();
    assert!(calls > 0, "{data}");
    let other = env!("CARGO_BIN_EXE_tondo");
    let (said, stderr, status) =
        tondo(&dir, &["asm", "--runtime", "tondo_rt_array_push", "--compiler", other, "--same"]);
    assert_eq!(status, 0, "{stderr}");
    assert!(said.contains("makes the same code"), "{said}");
    // All its own, which the same runtime makes the same.
    let (data, _) = json(&dir, &["asm", "--runtime", "--all", "--json"]);
    let names: Vec<&str> =
        data["functions"].as_array().unwrap().iter().filter_map(|f| f["function"].as_str()).collect();
    assert!(names.contains(&"tondo_rt_array_push") && names.len() > 500, "{}", names.len());
    assert!(names.iter().all(|n| n.starts_with("tondo_rt_") || n.starts_with("tondo_runtime::")), "{names:?}");
    let (said, stderr, status) = tondo(&dir, &["asm", "--runtime", "--all", "--compiler", other, "--same"]);
    assert_eq!(status, 0, "{stderr}");
    assert!(said.contains("makes the same code"), "{said}");
    let (_, stderr, status) = tondo(&dir, &["asm", "--runtime", "nothing_of_the_runtime"]);
    assert!(status == 3 && stderr.contains("has no function named"), "{stderr}");
    let (_, stderr, status) = tondo(&dir, &["asm", "--runtime", "tondo_rt_array_push", "--clif"]);
    assert_eq!(status, 2, "{stderr}");
    // The check of thread-locals reads all of it, and takes no function
    // (tests/switches.rs runs it).
    let (_, stderr, status) = tondo(&dir, &["asm", "--runtime", "--thread-locals", "tondo_rt_array_push"]);
    assert!(status == 2 && stderr.contains("--thread-locals goes with --runtime"), "{stderr}");
    // Nor how the program's code is built.
    let (_, stderr, status) = tondo(&dir, &["asm", "--runtime", "--thread-locals", "--cpu", "native"]);
    assert!(status == 2 && stderr.contains("--thread-locals goes with --runtime"), "{stderr}");
    let (_, stderr, status) = tondo(&dir, &["asm", "--runtime", "--thread-locals", "--no-logpoints"]);
    assert!(status == 2 && stderr.contains("--thread-locals goes with --runtime"), "{stderr}");
}

#[test]
fn the_machine_code_of_a_function() {
    let source = "fn fib(n: Int): Int {\n    if n < 2 {\n        return n\n    }\n    fib(n - 1) + fib(n - 2)\n}\n\n\
        fn main() {\n    _ = fib(20)\n}\n";
    let dir = project_at("machine-code", &[("main.to", source.as_bytes())]);
    let (said, stderr, status) = tondo(&dir, &["asm", "main.to", "fib"]);
    assert_eq!(status, 0, "{stderr}");
    assert!(said.starts_with("fib ("), "{said}");
    assert!(said.contains("\nmain.to:2  if n < 2 {\n"), "{said}");
    assert!(said.lines().any(|line| line.trim_end().ends_with("ret")), "{said}");
    let (said, _, _) = tondo(&dir, &["asm", "main.to", "fib", "--clif"]);
    assert!(said.contains("IR before Cranelift optimizes it:") && said.contains("block0"), "{said}");
    let (found, status) = json(&dir, &["asm", "main.to", "fib", "--json"]);
    assert_eq!(status, 0);
    let fib = &found["functions"][0];
    assert_eq!(fib["function"], "fib");
    assert!(fib["instructions"].as_array().unwrap().len() > 5, "{found}");
    assert!(fib["lines"].as_array().unwrap().iter().any(|l| l["source"] == "fib(n - 1) + fib(n - 2)"), "{found}");
    let (_, stderr, status) = tondo(&dir, &["asm", "main.to", "nobody"]);
    assert_eq!(status, 3, "{stderr}");
    assert!(stderr.contains("no code of a function named `nobody`"), "{stderr}");
    // Since a revision: the same code, then the calls the other way round.
    let git = |args: &[&str]| assert!(common::command("git").args(args).current_dir(&dir).status().unwrap().success());
    git(&["init", "-q"]);
    git(&["add", "main.to"]);
    git(&["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "commit", "-qm", "one"]);
    let (said, _, _) = tondo(&dir, &["asm", "main.to", "fib", "--against", "HEAD"]);
    assert!(said.starts_with("a release build makes the same code as HEAD ("), "{said}");
    std::fs::write(dir.join("main.to"), source.replace("fib(n - 1) + fib(n - 2)", "fib(n - 2) * 3 + fib(n - 1)"))
        .unwrap();
    let (said, _, _) = tondo(&dir, &["asm", "main.to", "fib", "--against", "HEAD"]);
    assert!(said.starts_with("fib, against HEAD ("), "{said}");
    assert!(said.lines().any(|l| l.starts_with("  +")) && said.lines().any(|l| l.starts_with("  -")), "{said}");
    assert!(said.ends_with("1 function changed, 0 the same\n"), "{said}");
    // Every function of the program's own code, and the code another tondo
    // makes of it: itself, the same; one that writes `nop` for `ret`, not.
    let (said, _, _) = tondo(&dir, &["asm", "main.to", "--all"]);
    assert!(said.contains("fib (") && said.contains("\nmain ("), "{said}");
    let this = env!("CARGO_BIN_EXE_tondo");
    let (said, _, _) = tondo(&dir, &["asm", "main.to", "--all", "--compiler", this, "--same"]);
    assert!(
        said.starts_with("a release build makes the same code as the tondo at ") && said.contains(" in 2 functions"),
        "{said}"
    );
    let other = dir.join("other-tondo");
    common::script(&other, &format!("#!/bin/sh\n'{this}' \"$@\" | sed 's/\"ret\"/\"nop\"/'\n"));
    let (found, status) = json(&dir, &["asm", "main.to", "--all", "--compiler", other.to_str().unwrap(), "--json"]);
    assert_eq!(status, 0, "{found}");
    // The first `ret` of its listing, which has what the program reaches too.
    let changes: Vec<&Value> =
        found["changes"].as_array().unwrap().iter().chain(found["reached"].as_array().unwrap()).collect();
    assert!(!changes.is_empty() && changes.iter().all(|c| c["diff"].to_string().contains("\"+ret\"")), "{found}");
    // The other builds as this one was asked to: itself, asked without what
    // changes the code of every function, is the same.
    let plain = ["asm", "main.to", "--all", "--compiler", this, "--same"];
    for without in [&["--no-logpoints"][..], &["--no-lifetimes"], &["--no-logpoints", "--no-lifetimes"]] {
        let (said, _, _) = tondo(&dir, &[&plain[..], without].concat());
        assert!(said.starts_with("a release build makes the same code as the tondo at "), "{without:?}: {said}");
    }
    let told = dir.join("told-tondo");
    common::script(&told, &format!("#!/bin/sh\necho \"$@\" >> asked\nexec '{this}' \"$@\"\n"));
    let level = if cfg!(target_arch = "x86_64") { "x86-64-v3" } else { "native" };
    for command in [&["asm", "main.to", "fib"][..], &["optimizations", "main.to"]] {
        let (_, stderr, status) =
            tondo(&dir, &[command, &["--cpu", level, "--compiler", told.to_str().unwrap()]].concat());
        assert_eq!(status, 0, "{stderr}");
    }
    let asked = std::fs::read_to_string(dir.join("asked")).unwrap();
    let named = asked.lines().filter(|line| line.contains(&format!("--cpu {level}")));
    assert!(named.count() == 2 && asked.lines().count() == 2, "{asked}");
    let (_, stderr, status) = tondo(&dir, &["asm", "main.to", "fib", "--against", "HEAD", "--compiler", this]);
    assert_eq!(status, 2, "{stderr}");
    assert!(stderr.contains("choose one"), "{stderr}");
}

/// The same program built twice to the same file is the same bytes, in a
/// release build and a debug one: what a dump reads of the bindings each
/// line gives values, four of a tuple at once here, is in their order, not
/// a hash's, which changed from one build to the next. The file's name is
/// the same each time, as macOS's ad hoc signature holds it. A live build
/// has an identity of its own, when and where it was made, which `tondo
/// reload` finds it by.
#[test]
fn a_build_is_the_same_bytes_twice() {
    let dir = scratch("same-bytes");
    let source = "import std.console\nimport std.env\n\nfn served(n: Int): (String, String, Int, Int) {\n    \
        if n > 100 {\n        console.println(\"many {n} {n * 2} {n * 3}\")\n        \
        console.println(\"many {n + 1} {n + 2} {n + 3}\")\n        console.println(\"many {n - 1} {n - 2} {n - 3}\")\n    \
        }\n    (\"c{n}\", \"k{n}\", n * 2, n + 7)\n}\n\nfn listen(n: Int): String {\n    \
        let (certificate, key, clients, minimum) = served(n)\n    let (other, more, count, least) = served(n + 1)\n    \
        \"{certificate}{key}{clients}{minimum}{other}{more}{count}{least}\"\n}\n\n\
        fn main() {\n    console.println(listen(env.args().length()))\n}\n";
    std::fs::write(dir.join("main.to"), source).unwrap();
    for mode in [None, Some("--debug")] {
        let built: Vec<Vec<u8>> = (0..3)
            .map(|_| {
                let mut args = vec!["build", "main.to", "--output", "built"];
                args.extend(mode);
                let (_, stderr, status) = tondo(&dir, &args);
                assert_eq!(status, 0, "{stderr}");
                std::fs::read(dir.join("built")).unwrap()
            })
            .collect();
        assert!(built.iter().all(|bytes| *bytes == built[0]), "builds {mode:?} differ");
    }
}

/// A list and the right side of a tree are let go of in a loop, whatever their
/// length: 1,500,000 calls, one in another, have no room in a task's stack nor
/// in that of `main`. It is not a case, as `--checks` watches fewer blocks.
#[test]
fn a_long_list_needs_no_stack() {
    let dir = scratch("long-list");
    let source = r#"import std.console

enum List {
    Empty
    More(Int, List)
}

type Node = {
    next: Node?
    name: String
}

enum Tree {
    Leaf
    Fork(Tree, Int, Tree)
}

fn numbers(length: Int): Int {
    var list = List.Empty
    for n in 0..length {
        list = List.More(n, list)
    }
    match list {
        List.More(first, _) => first
        List.Empty => 0
    }
}

fn nodes(length: Int): Int {
    var list = Node { next: none, name: "end" }
    for n in 0..length {
        list = Node { next: list, name: "node {n}" }
    }
    list.name.length()
}

fn right(length: Int): Int {
    var tree = Tree.Leaf
    for n in 0..length {
        tree = Tree.Fork(Tree.Fork(Tree.Leaf, n, Tree.Leaf), n, tree)
    }
    match tree {
        Tree.Fork(_, last, _) => last
        Tree.Leaf => 0
    }
}

fn main() {
    let long = 1_500_000
    console.println("{numbers(long)} {nodes(long)} {right(long)}")
    let (first, second, third) = (spawn numbers(long), spawn nodes(long), spawn right(long))
    console.println("{first.wait()} {second.wait()} {third.wait()}")
}
"#;
    std::fs::write(dir.join("main.to"), source).unwrap();
    for mode in [&["run", "main.to"][..], &["run", "--debug", "main.to"]] {
        let (stdout, stderr, status) = tondo(&dir, mode);
        assert_eq!((stdout.as_str(), status), ("1499999 12 1499999\n1499999 12 1499999\n", 0), "{mode:?}: {stderr}");
    }
}

/// A type stores its fields in itself, so a few of them in one another reach
/// a size that no offset holds: the build names the type, where it went on
/// with the size cut to 32 bits.
#[test]
fn a_type_too_large_is_named() {
    let dir = scratch("too-large");
    let mut source = String::from("type A0 = {\n    a: Int\n    b: Int\n}\n");
    for depth in 1..32 {
        let part = depth - 1;
        source += &format!("\ntype A{depth} = {{\n    a: A{part}?\n    b: A{part}?\n}}\n");
    }
    source += "\nfn main() {\n    _ = A31 { a: none, b: none }\n}\n";
    std::fs::write(dir.join("main.to"), source).unwrap();
    let (_, stderr, status) = tondo(&dir, &["build", "main.to"]);
    assert_ne!(status, 0);
    assert!(stderr.contains("a value of `A26?`") && stderr.contains("takes more than 2 GiB"), "{stderr}");
}

/// Under that size a function's frame, which may hold several such values, is
/// over what the code generator holds it to: the build names the function and
/// the type, where the code generator said that it had a limit, or panicked.
#[test]
fn a_frame_too_large_is_named() {
    let dir = scratch("frame-too-large");
    let mut types = String::from("type A0 = {\n    a: Int\n    b: Int\n}\n");
    for depth in 1..27 {
        let part = depth - 1;
        types += &format!("\ntype A{depth} = {{\n    a: A{part}?\n    b: A{part}?\n}}\n");
    }
    std::thread::scope(|scope| {
        for depth in [24, 25] {
            let (dir, types) = (&dir, &types);
            scope.spawn(move || {
                let source = format!(
                    "{types}\nfn main() {{\n    let held = A{depth} {{ a: none, b: none }}\n    _ = held\n}}\n"
                );
                let file = format!("deep{depth}.to");
                std::fs::write(dir.join(&file), source).unwrap();
                let (_, stderr, status) = tondo(dir, &["build", &file]);
                assert_ne!(status, 0, "{stderr}");
                let named = [format!("`main` ({file}:"), " MiB of stack".into(), format!("values of `A{depth}`, of ")];
                assert!(named.iter().all(|named| stderr.contains(named.as_str())), "{stderr}");
            });
        }
    });
}

/// Types that hold one another in a long line: the compiler goes from each to
/// the next by calling itself, on the main thread and on its workers. Where a
/// limit on addresses leaves no room for deep stacks, it takes what there is.
#[test]
fn a_long_line_of_types_compiles() {
    let dir = scratch("line-of-types");
    let line = |length: usize| {
        let types: String = (0..length).map(|n| format!("type R{n} = {{ a: R{}? }}\n\n", n + 1)).collect();
        format!(
            "import std.console\n\n{types}type R{length} = {{ n: Int }}\n\n\
             fn main() {{\n    console.println(\"{{R0 {{ a: none }}}}\")\n}}\n"
        )
    };
    std::fs::write(dir.join("checked.to"), line(10_000)).unwrap();
    std::fs::write(dir.join("run.to"), line(1_500)).unwrap();
    std::fs::write(dir.join("short.to"), line(1)).unwrap();
    assert_eq!(tondo(&dir, &["check", "checked.to"]), (String::new(), String::new(), 0));
    // Nor is a long line of functions one that never ends.
    let functions: String = (0..60_000).map(|n| format!("fn f{n}(): Int {{\n    f{}()\n}}\n\n", n + 1)).collect();
    let functions = format!("{functions}fn f60000(): Int {{\n    1\n}}\n\nfn main() {{\n    _ = f0()\n}}\n");
    std::fs::write(dir.join("functions.to"), functions).unwrap();
    assert_eq!(tondo(&dir, &["check", "functions.to"]), (String::new(), String::new(), 0));
    assert_eq!(tondo(&dir, &["run", "run.to"]), ("R0 { a: none }\n".into(), String::new(), 0));
    if cfg!(target_os = "linux") {
        let limited = r#"ulimit -v 8000000 && exec "$0" check short.to"#;
        let mut command = common::command("sh");
        let ran = command.args(["-c", limited, env!("CARGO_BIN_EXE_tondo")]).current_dir(&dir).output().unwrap();
        assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
    }
}

/// The standard library's name is not given to a package, which would hide it;
/// a file alone may have it, as nothing imports one (`named/std.to`).
#[test]
fn no_package_is_called_std() {
    let dir = scratch("called-std");
    let (_, stderr, status) = tondo(&dir, &["new", "std"]);
    assert_eq!((stderr.contains("it is the standard library's name"), status != 0), (true, true), "{stderr}");
    std::fs::create_dir_all(dir.join("app/src")).unwrap();
    std::fs::write(dir.join("app/tondo.toml"), "[package]\nname = \"std\"\n").unwrap();
    std::fs::write(dir.join("app/src/main.to"), "fn main() {}\n").unwrap();
    let (_, stderr, status) = tondo(&dir, &["check", "app"]);
    assert_eq!((stderr.contains("is named `std`"), status != 0), (true, true), "{stderr}");
}

/// `tondo asm --rules` lists the ISLE rules Cranelift applied, Tondo's own
/// marked, in a tondo built with its feature `rules`; another says how to
/// build one.
#[test]
fn the_rules_cranelift_applied() {
    let source = b"fn triple(n: Int): Int {\n    3 * n + 1\n}\n\nfn main() {\n    var total = 1\n    \
        for i in 0..100 {\n        total += triple(i)\n    }\n    _ = total\n}\n";
    let dir = project_at("asm-rules", &[("main.to", source)]);
    let (said, stderr, status) = tondo(&dir, &["asm", "main.to", "main", "--rules"]);
    if !cfg!(feature = "rules") {
        assert_eq!(status, 3, "{said}");
        assert!(stderr.contains("--features rules"), "{stderr}");
        return;
    }
    assert_eq!(status, 0, "{stderr}");
    assert!(said.contains("ISLE rules Cranelift applied, the most first:"), "{said}");
    assert!(
        said.lines().any(|line| line.contains("src/opts/arithmetic.isle line ") && line.ends_with("  Tondo")),
        "{said}"
    );
}

/// `tondo optimizations --against` says what changed since a git revision:
/// what only it has, and what only the code has, each place known by its
/// code rather than its line, so that code moved down a line is no change.
#[test]
fn what_a_release_build_makes_differently_since_a_revision() {
    let fast: &[u8] =
        b"fn quarter(value: Int): Int {\n    if value < 0 {\n        return 0\n    }\n    value / 4\n}\n\n\
        fn main() {\n    let values = [1, 2, 3]\n    for i in 0..3 {\n        _ = quarter(values[i])\n    }\n}\n";
    let dir = project_at("optimizations-against", &[("main.to", fast)]);
    let git = |args: &[&str]| {
        let status = common::command("git").args(args).current_dir(&dir).status().unwrap();
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "-q"]);
    git(&["add", "main.to"]);
    git(&["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "commit", "-qm", "fast"]);
    // Moved down a line, the same code makes the same.
    std::fs::write(dir.join("main.to"), [b"\n", fast].concat()).unwrap();
    let (said, stderr, status) = tondo(&dir, &["optimizations", "main.to", "--against", "HEAD"]);
    assert_eq!(status, 0, "{stderr}");
    assert_eq!(said, "a release build makes of the code what it made of HEAD\n");
    // A function that calls itself is a call where it was inlined.
    let slow = String::from_utf8_lossy(fast).replace("return 0", "return quarter(0 - value)");
    std::fs::write(dir.join("main.to"), &slow).unwrap();
    let (said, _, _) = tondo(&dir, &["optimizations", "main.to", "--against", "HEAD", "--kind", "call"]);
    assert!(said.starts_with("only now:\n  main.to:3:16: `quarter(0 - value)` stays a call of `quarter`"), "{said}");
    let (found, status) = json(&dir, &["optimizations", "main.to", "--against", "HEAD", "--json"]);
    assert_eq!(status, 0);
    assert_eq!(found["against"]["ref"], "HEAD");
    assert!(found["new"].as_array().unwrap().iter().any(|o| o["kind"] == "call"), "{found}");
    // And the other way, what the revision had.
    git(&["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "commit", "-qam", "slow"]);
    std::fs::write(dir.join("main.to"), fast).unwrap();
    let (said, _, _) = tondo(&dir, &["optimizations", "main.to", "--against", "HEAD", "--kind", "call"]);
    assert!(said.starts_with("only in HEAD ("), "{said}");
    assert!(said.contains("\n  main.to:3:16: `quarter(0 - value)` stays a call of `quarter`"), "{said}");
    // A revision that does not compile is told with the names given.
    std::fs::write(dir.join("main.to"), "fn main() {\n    let one: Int = \"1\"\n}\n").unwrap();
    git(&["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "commit", "-qam", "wrong"]);
    std::fs::write(dir.join("main.to"), fast).unwrap();
    for command in [&["optimizations", "main.to"][..], &["asm", "main.to", "--all"]] {
        let (_, stderr, status) = tondo(&dir, &[command, &["--against", "HEAD"]].concat());
        assert_eq!(status, 3, "{stderr}");
        assert!(
            stderr.contains("the code of HEAD does not compile, so there is nothing to compare:\nerror["),
            "{stderr}"
        );
        assert!(stderr.contains("\n --> main.to:2:"), "{stderr}");
    }
    let (_, stderr, status) = tondo(&dir, &["optimizations", "main.to", "--against", "nowhere"]);
    assert_eq!(status, 3, "{stderr}");
    assert!(stderr.contains("git knows no revision nowhere"), "{stderr}");
    // Nor is one that lacks the program told with a path of the cache.
    std::fs::write(dir.join("later.to"), fast).unwrap();
    for command in [&["optimizations", "later.to"][..], &["asm", "later.to", "--all"], &["size", "later.to"]] {
        let (_, stderr, status) = tondo(&dir, &[command, &["--against", "HEAD"]].concat());
        assert_ne!(status, 0, "{stderr}");
        assert!(stderr.contains("later.to is not in HEAD: give a revision that has it"), "{stderr}");
    }
}

/// A package beside the project that does not compile in the revision is told
/// with the name it has here, and not that of its copy in the cache.
#[test]
fn a_package_beside_the_project_has_its_name_in_a_comparison() {
    let wrong: &[u8] = b"pub fn two(): Int {\n    \"2\"\n}\n";
    let dir = project_at(
        "against-beside",
        &[
            ("lib/tondo.toml", b"[package]\nname = \"lib\"\n"),
            ("lib/src/root.to", wrong),
            ("app/tondo.toml", b"[package]\nname = \"app\"\n\n[dependencies]\nlib = { path = \"../lib\" }\n"),
            ("app/src/main.to", b"import lib\n\nfn main() {\n    _ = lib.two()\n}\n"),
        ],
    );
    let git = |args: &[&str]| {
        let status = common::command("git").args(args).current_dir(&dir).status().unwrap();
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "commit", "-qm", "wrong"]);
    let root = dir.canonicalize().unwrap();
    for (from, project) in [(".", "app"), ("app", "."), ("app/src", "..")] {
        let at = dir.join(from);
        std::fs::write(dir.join("lib/src/root.to"), wrong).unwrap();
        // As the code as it is says it.
        let (_, stderr, _) = tondo(&at, &["check", project]);
        let place = stderr.lines().find(|line| line.starts_with(" --> ")).expect("a place").to_string();
        let beside = match from {
            "." => "lib/src/root.to".to_string(),
            _ => root.join("lib/src/root.to").display().to_string(),
        };
        assert!(place.contains(&beside), "{place}");
        std::fs::write(dir.join("lib/src/root.to"), "pub fn two(): Int {\n    2\n}\n").unwrap();
        for command in [&["optimizations", project][..], &["asm", project, "--all"]] {
            let (_, stderr, status) = tondo(&at, &[command, &["--against", "HEAD"]].concat());
            assert_eq!(status, 3, "{stderr}");
            assert!(stderr.contains(&format!("\n{place}\n")), "from {from}: {stderr}");
        }
    }
}

/// `tondo optimizations` says what a release build makes of the program's
/// own code, at each place, in the functions whose code it is in: the
/// calls inlined and those kept, with why, the texts made in the frame or
/// on the heap, with what keeps them, the checks dropped and those a loop
/// keeps; one function alone with `--function`, as data with `--json`, and
/// the diagnostics of a program that does not check.
#[test]
fn what_a_release_build_makes_of_the_code() {
    let source: &[u8] = b"import std.console\n\nfn sum(values: Array[Int]): Int {\n    var total = 0\n    \
        for i in 0..values.length() {\n        total += values[i]\n    }\n    total\n}\n\n\
        fn fib(n: Int): Int {\n    if n < 2 {\n        return n\n    }\n    fib(n - 1) + fib(n - 2)\n}\n\n\
        fn quarter(value: Int): Int {\n    if value < 0 {\n        return 0\n    }\n    value / 4\n}\n\n\
        fn main() {\n    let values = [1, 2, 3, 4]\n    for round in 0..3 {\n        \
        console.println(\"{sum(values)} {fib(round)} {\"{round * 1000}\".length()} {quarter(values[round])}\")\n        \
        console.println(\"{3 * values[round]} {named(round).length()}\")\n    }\n}\n\n\
        fn named(count: Int): Array[String] {\n    var all: Array[String] = []\n    for i in 0..count {\n        \
        all.push(\"name {i}\")\n    }\n    all\n}\n";
    let dir = project_at("optimizations", &[("main.to", source)]);
    let (said, stderr, status) = tondo(&dir, &["optimizations", "main.to"]);
    assert_eq!(status, 0, "{stderr}");
    for line in [
        "main.to:6:9: `total += values[i]` keeps its overflow check, in a loop (in main, sum)",
        "main.to:6:18: `values[i]` stays within its array: no bounds check (in main, sum)",
        "main.to:15:5: `fib(n - 1)` stays a call of `fib`: the function calls itself (in fib)",
        "main.to:15:5: `fib(n - 1)` stays a call of `fib`: inlining stops after 3 rounds (in main)",
        "main.to:22:5: `value / 4` is a shift or a mask: its dividend is not negative (in main, quarter)",
        "main.to:28:27: `sum(values)` is inlined: the body of `sum` is copied here (in main)",
        "main.to:28:54: `\"{round * 1000}\"` is made in the frame, without the heap (in main)",
        "main.to:29:27: `3 * values[round]` is checked by the range of the other factor, not by the product (in main)",
        // A text the console copies is made in the frame; one a collection
        // takes, on the heap.
        "main.to:29:25: `\"{3 * values[round]} {named(round).length()}\"` is made in the frame, without the heap (in main)",
    ] {
        assert!(said.lines().any(|said| said == line), "{line}\n{said}");
    }
    assert!(said.contains("`\"name {i}\"` is made on the heap: a collection takes it"), "{said}");
    // The copies of a place: a recursion inlined into `main` then kept as
    // a call is told as a call there, and the standard library is not told.
    assert!(!said.contains("`fib(n - 1)` is inlined"), "{said}");
    assert!(!said.contains("<std>") && !said.contains("String."), "{said}");
    // A function's own, and what is said of its code where it went, as
    // its copy inlined into `main`: every place within its lines.
    let (fib, _, _) = tondo(&dir, &["optimizations", "main.to", "--function", "fib"]);
    let line = |said: &str| said.split(':').nth(1).and_then(|n| n.parse::<u32>().ok()).unwrap_or(0);
    assert!(fib.lines().count() >= 3 && fib.lines().all(|said| (11..=16).contains(&line(said))), "{fib}");
    assert!(fib.contains("inlining stops after 3 rounds (in main)"), "{fib}");
    let (found, status) = json(&dir, &["optimizations", "main.to", "--json"]);
    assert_eq!(status, 0);
    assert_eq!(found["format"], "tondo-optimizations-0.1/1");
    let all = found["optimizations"].as_array().unwrap();
    let bounds = all.iter().find(|o| o["source"] == "values[i]").unwrap();
    assert_eq!(bounds["kind"], "unchecked");
    assert_eq!(
        (bounds["file"].as_str(), bounds["line"].as_u64(), bounds["column"].as_u64()),
        (Some("main.to"), Some(6), Some(18))
    );
    assert_eq!(bounds["functions"], json!(["main", "sum"]));
    let kinds: std::collections::BTreeSet<&str> = all.iter().map(|o| o["kind"].as_str().unwrap()).collect();
    for kind in ["inlined", "call", "frame", "heap", "unchecked", "checked", "arithmetic"] {
        assert!(kinds.contains(kind), "{kind}: {found}");
    }
    let wrong = project_at("optimizations-wrong", &[("main.to", b"fn main() {\n    let x: Int = \"no\"\n}\n")]);
    let (said, status) = json(&wrong, &["optimizations", "main.to", "--json"]);
    assert_eq!(status, 1);
    assert_eq!(said["ok"], false);
    assert!(said["diagnostics"].to_string().contains("E"), "{said}");
}

/// Of a dependency's code copied into the program, the view tells where a
/// region puts what reaches the program's own code, and what the
/// dependency makes and lets go of inside the call only with `--kind
/// region`, where all of it is.
#[test]
fn the_library_lines_of_regions_are_what_reaches_the_program() {
    let main = "import std.console\nimport words\n\nfn main() {\n    var total = 0\n    for i in 0..10 {\n        total += words.width(i)\n        let loud = words.shout(\"x{i}\")\n        total += loud.length()\n    }\n    console.println(\"{total}\")\n}\n";
    let library = "/// The width of a number's text, made louder first.\npub fn width(n: Int): Int {\n    let text = \"{n}\".toUpper()\n    text.length()\n}\n\n/// The text, louder.\npub fn shout(text: String): String {\n    text.toUpper()\n}\n";
    let dir = project_at(
        "library-regions",
        &[
            ("tondo.toml", b"[package]\nname = \"app\"\n\n[dependencies]\nwords = { path = \"libs/words\" }\n"),
            ("src/main.to", main.as_bytes()),
            ("libs/words/tondo.toml", b"[package]\nname = \"words\"\n"),
            ("libs/words/src/words.to", library.as_bytes()),
        ],
    );
    let lines = |args: &[&str]| -> Vec<String> {
        said_by(&dir, args).lines().filter(|line| line.contains("goes in")).map(String::from).collect()
    };
    // The text `shout` gives the program, and the one `width` only measures.
    let (shout, width) = ("`words.shout(\"x{i}\")` in `String.toUpper`", "`words.width(i)` in `String.toUpper`");
    let told = lines(&["optimizations"]);
    assert!(told.iter().any(|line| line.contains(shout)), "{told:?}");
    assert!(!told.iter().any(|line| line.contains(width)), "{told:?}");
    let all = lines(&["optimizations", "--kind", "region"]);
    assert!(all.iter().any(|line| line.contains(width)), "{all:?}");
}

/// A script takes `tondo add` and `tondo remove` where a project does
/// (toolchain 7.14): its header gets the line, in the formatter's shape,
/// and loses it. What a script has not, it refuses, saying how to make it
/// a project; and in a file of a project the line is E0009, with the
/// `tondo add` that writes it into tondo.toml.
#[test]
fn a_script_takes_its_dependencies_by_command() {
    let dir = scratch("cli-script-dependencies");
    std::fs::create_dir_all(dir.join("units")).unwrap();
    std::fs::write(dir.join("units/main.to"), "pub fn double(x: Int): Int {\n    x * 2\n}\n").unwrap();
    let script =
        "#!/usr/bin/env tondo\n\nimport std.console\nimport units\n\nconsole.println(\"{units.double(21)}\")\n";
    std::fs::write(dir.join("double.to"), script).unwrap();
    let add = ["add", "units", "--path", "units", "--project", "double.to"];
    let (out, err, status) = tondo(&dir, &add);
    assert_eq!((out.as_str(), status), ("added `units` to the script's header: `import units` uses it\n", 0), "{err}");
    let written = std::fs::read_to_string(dir.join("double.to")).unwrap();
    let line = "// tondo: dependency units = { path = \"units\" }";
    assert_eq!(written, script.replacen("\n\n", &format!("\n\n{line}\n\n"), 1));
    assert_eq!(tondo(&dir, &["fmt", "--check", "double.to"]).2, 0);
    assert_eq!(tondo(&dir, &["run", "double.to"]).0, "42\n");
    let (_, err, _) = tondo(&dir, &add);
    assert!(
        err.contains(
            "the script depends on `units` already, on line 3: `tondo remove units --project double.to` first"
        ),
        "{err}"
    );
    let (_, err, _) = tondo(&dir, &["add", "fixtures", "--path", "units", "--dev", "--project", "double.to"]);
    assert!(
        err.contains(
            "a script has no dev-dependencies: one whose tests need them is a project, which `tondo new <name>` makes"
        ),
        "{err}"
    );
    let (_, err, _) = tondo(&dir, &["bind", "--project", "double.to", "native.h"]);
    assert!(err.contains("`tondo bind` writes a module of a project, and a script is one file"), "{err}");
    assert_eq!(tondo(&dir, &["remove", "units", "--project", "double.to"]).2, 0);
    assert_eq!(std::fs::read_to_string(dir.join("double.to")).unwrap(), script);
    // In a project the line declares nothing.
    std::fs::create_dir_all(dir.join("app")).unwrap();
    std::fs::write(dir.join("app/tondo.toml"), "[package]\nname = \"app\"\n").unwrap();
    let line = "// tondo: dependency http = { git = \"https://github.com/acme/http\", tag = \"v1.2.0\" }";
    std::fs::write(dir.join("app/main.to"), format!("{line}\nfn main() {{}}\n")).unwrap();
    let (_, err, status) = tondo(&dir, &["check", "app"]);
    assert_eq!(status, 1, "{err}");
    let expected = "error[E0009]: a project declares its dependencies in tondo.toml: `tondo add http --git https://github.com/acme/http --tag v1.2.0` writes this one there";
    assert!(err.starts_with(expected), "{err}");
}

#[test]
fn an_override_keeps_its_file_and_the_layout_that_called_it() {
    let dir = scratch("template-frames");
    std::fs::write(dir.join("layout.html"), "Heading\n{{ block \"body\" }}{{ end }}\n").unwrap();
    std::fs::write(
        dir.join("page.html"),
        "{{ extends \"layout.html\" }}\n{{ block \"body\" }}\n{{ 1 / n }}\n{{ end }}\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("main.to"),
        r#"import std.console
import std.embed
import std.template

type Data = { n: Int }

fn main() {
    let page = template.html[Data](embed.text("page.html"))
    console.println(page.render(Data { n: 0 }))
}
"#,
    )
    .unwrap();
    for args in [&["run", "main.to"][..], &["run", "--debug", "main.to"]] {
        let (_, stderr, status) = tondo(&dir, args);
        assert_eq!(status, 101, "{stderr}");
        let mut frames = stderr.split_once("stack:").unwrap().1.lines().filter(|line| !line.is_empty());
        for at in ["page.html:3:", "layout.html:2:", "main.to:8:"] {
            assert!(frames.next().is_some_and(|frame| frame.contains(at)), "{stderr}");
        }
    }
}

#[test]
fn the_operation_that_panics_in_a_constant_is_named_even_inside_an_unused_value() {
    let dir = scratch("nested-constants");
    let mut source = String::from("type Entry = { n: Int }\nenum Kind { Number(Int) }\n");
    let mut spans = Vec::new();
    for (index, template) in
        ["$", "($, 1)", "[$]", "Entry { n: $ }", "Kind.Number($)", "some($)", "ok($)", "[1: $]", "[$: 1]"]
            .iter()
            .enumerate()
    {
        for (case, expression) in ["1 / 0", "1 << 64", "Int.Max + 1", "3 + 4"].iter().enumerate() {
            let ty = if *template == "ok($)" { ": Int ! String" } else { "" };
            let line = format!("const N{index}x{case}{ty} = {}\n", template.replace('$', expression));
            if case < 3 {
                let start = source.len() + line.find(expression).unwrap();
                spans.push((start, start + expression.len()));
            }
            source.push_str(&line);
        }
        let short = template.replace('$', "false and 1 / 0 == 0");
        if !matches!(*template, "Entry { n: $ }" | "Kind.Number($)" | "ok($)") {
            source.push_str(&format!("const Safe{index} = {short}\n"));
        }
    }
    source.push_str("fn main() {}\n");
    std::fs::write(dir.join("values.to"), &source).unwrap();
    let (report, status) = json(&dir, &["check", "--json", "values.to"]);
    assert_eq!(status, 1, "{report}");
    let errors = report["diagnostics"].as_array().unwrap();
    assert_eq!(errors.len(), spans.len(), "{report}");
    for (error, (start, end)) in errors.iter().zip(spans) {
        assert_eq!(error["code"], "E1903", "{error}");
        assert_eq!(error["range"]["start"]["byte"], start, "{error}");
        assert_eq!(error["range"]["end"]["byte"], end, "{error}");
    }
}

#[test]
fn function_constants_and_defaults_keep_their_type_arguments_across_modules() {
    let dir = scratch("function-constants");
    std::fs::create_dir_all(dir.join("src/ops")).unwrap();
    std::fs::write(
        dir.join("tondo.toml"),
        r#"[package]
name = "callbacks"
version = "0.1.0"
"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("src/ops/ops.to"),
        r#"fn identity[T: ~Copy](x: T): T { x }

pub const Id: fn(Int): Int = identity[Int]

pub type Code = Int

pub const Code.Run: fn(Int): Int = identity[Int]

pub const Code.Upper: fn(String): String = String.toUpper

pub type Box[T] = {
    call: fn(T): T = identity[T]
}

pub fn apply[T](x: T, f: fn(T): T = identity[T]): T { f(x) }

pub context Limits = {
    size: Int = 3
    names: Array[String] = ["a", "bc"]
}

pub fn Limits.twice(): Int { Limits.size * 2 }

pub fn Limits.show(self): String { "of {self.size}" }
"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("src/main.to"),
        r#"import std.console
import callbacks.ops

fn main() {
    let v = ops.Id(4)
    let pair = ops.Box[String] {}
    let f = pair.call
    console.println("{v} {ops.apply(5)} {ops.apply("test")} {f("ok")}")
    console.println("{ops.Code.Run(6)} {[7].map(ops.Code.Run)} {ops.Code.Upper("up")}")
    let all = [ops.Limits { size: 1, names: [] }]
    console.println("{ops.Limits.twice()} {ops.Limits.size} {all.map(ops.Limits.show)}")
    console.println("{ops.Limits.names.length()} {ops.Limits.names.map[Int]((n) => n.length())}")
}
"#,
    )
    .unwrap();
    for args in [&["run"][..], &["run", "--debug"]] {
        let (stdout, stderr, status) = tondo(&dir, args);
        assert_eq!(status, 0, "{stderr}");
        assert_eq!(stdout, "4 5 test ok\n6 [7] UP\n6 3 [of 1]\n2 [1, 2]\n");
    }
}

#[test]
fn each_repeated_constant_key_names_the_first_occurrence() {
    let dir = scratch("map-key-sites");
    let keys = ["(2, 1 + 1)", "(1 + 1, 2)", "(2, 2)"];
    let entries = keys.map(|key| format!("{key}: 0")).join(", ");
    let source = format!("fn main() {{\n    _ = [{entries}]\n}}\n");
    std::fs::write(dir.join("keys.to"), &source).unwrap();
    let (report, status) = json(&dir, &["check", "--json", "keys.to"]);
    assert_eq!(status, 1, "{report}");
    let errors = report["diagnostics"].as_array().unwrap();
    assert_eq!(errors.len(), 2, "{report}");
    for (error, key) in errors.iter().zip(&keys[1..]) {
        assert_eq!(error["code"], "E1116", "{error}");
        for (site, text) in [(error, *key), (&error["related"][0], keys[0])] {
            let start = source.find(text).unwrap();
            assert_eq!(site["range"]["start"]["byte"], start, "{error}");
            assert_eq!(site["range"]["end"]["byte"], start + text.len(), "{error}");
        }
    }
}

/// Each repair of a failure dropped in silence (language 11.9) compiles, in a
/// statement, a closure's arrow, an arm of `match` or `select` and a loop,
/// and says that the drop is meant: nothing is told of the program after it.
/// The repair that writes an arrow as a block would take out a comment
/// between the arrow and its body, so it is not offered there.
#[test]
fn an_arrow_with_a_comment_keeps_it() {
    let dir = scratch("dropped-in-an-arrow");
    let source = |comment: &str| {
        format!(
            "fn save(n: Int): Int ! String {{\n    n\n}}\n\nfn each(f: fn(Int)) {{\n    f(1)\n}}\n\n\
             fn main() {{\n    each(k =>\n{comment}        save(k)\n    )\n}}\n"
        )
    };
    for (comment, repairs) in [("", 1), ("        // Nobody waits for the first.\n", 0), ("/* first */", 0)] {
        std::fs::write(dir.join("arrow.to"), source(comment)).unwrap();
        let (report, status) = json(&dir, &["check", "--json", "arrow.to"]);
        assert_eq!(status, 1, "{report}");
        let told = &report["diagnostics"][0];
        assert_eq!(told["code"], "E1303", "{report}");
        assert!(told["message"].as_str().unwrap().ends_with("discard it with `(k) { _ = ... }`"), "{told}");
        assert_eq!(told["fixes"].as_array().map_or(0, Vec::len), repairs, "{told}");
    }
}

/// Types a generator wrote may hold each other by the thousand, and what asks
/// for a trait of the first goes through them all.
#[test]
fn a_long_chain_of_types_is_asked_whole() {
    let dir = scratch("long-chain");
    for (last, status) in [("Int", 0), ("sync.Mutex[Int]", 1)] {
        let mut source = String::from("import std.console\nimport std.sync\n\n");
        for n in 0..3000 {
            source += &format!("type R{n} = {{ next: R{}? }}\n\n", n + 1);
        }
        source += &format!(
            "type R3000 = {{ last: {last} }}\n\nfn show(value: R0) {{\n    console.println(\"{{value}}\")\n}}\n\n"
        );
        source += "fn main() {\n    show(R0 { next: none })\n    _ = sync.Mutex(1)\n}\n";
        std::fs::write(dir.join("chain.to"), source).unwrap();
        let (report, ended) = json(&dir, &["check", "--json", "chain.to"]);
        assert_eq!(ended, status, "{report}");
        let codes: Vec<&Value> = report["diagnostics"].as_array().unwrap().iter().map(|d| &d["code"]).collect();
        assert_eq!(codes, vec!["E1105"; status as usize], "{report}");
    }
}

/// A `?` does not parse after the `}` of a `select` or a `within` that is a
/// statement, so passing its failure on is not a repair of one.
#[test]
fn a_dropped_block_is_not_passed_on_with_a_mark() {
    let dir = scratch("dropped-blocks");
    let source = "import std.time\n\nfn save(): Int ! String {\n    fail \"lost\"\n}\n\n\
                  fn tried(): Unit ! (String | time.TimedOut) {\n    save()\n    \
                  within time.seconds(1) {\n        save()\n    }\n}\n\nfn main() {}\n";
    std::fs::write(dir.join("blocks.to"), source).unwrap();
    let (report, status) = json(&dir, &["check", "--json", "blocks.to"]);
    assert_eq!(status, 1, "{report}");
    let passes = |told: &Value| {
        told["fixes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|fix| fix["title"].as_str().unwrap().starts_with("pass the failure"))
    };
    let told: Vec<bool> = report["diagnostics"].as_array().unwrap().iter().map(passes).collect();
    assert_eq!(told, [true, false], "{report}");
}

#[test]
fn the_repairs_of_a_dropped_failure_compile() {
    let dir = scratch("dropped-failures");
    let mut source = r#"import std.console

fn save(n: Int): Int ! String {
    if n == 0 {
        fail "nothing to save"
    }
    n
}

fn doubled(n: Int): Int {
    n * 2
}

fn each(f: fn(Int)) {
    f(1)
}

fn run[T](ready: Bool, f: fn(): T) {
    f()
    each(_ => f())
    match ready {
        true => f()
        false => {}
    }
    for _ in 0..2 {
        spawn f()
    }
    let job = spawn f()
    select {
        job.wait() => {}
    }
}

fn main() {
    [1: save(1)]
    let job = spawn save(0)
    select {
        job.wait() => console.println("saved or not")
    }
    each(n => save(n))
    each(n => doubled(n))
    run(true, () => save(0))
    run(false, () => 1)
}
"#
    .to_string();
    std::fs::write(dir.join("dropped.to"), &source).unwrap();
    let (report, status) = json(&dir, &["check", "--json", "dropped.to"]);
    assert_eq!(status, 1, "{report}");
    let mut edits = Vec::new();
    let mut errors = 0;
    for told in report["diagnostics"].as_array().unwrap() {
        errors += usize::from(told["code"] == "E1303");
        // The one in the loop is mended by the repair of its `W1013`.
        let mends =
            |fix: &&Value| ["discard it", "launch it"].iter().any(|t| fix["title"].as_str().unwrap().starts_with(t));
        let Some(fix) = told["fixes"].as_array().unwrap().iter().find(mends) else {
            assert!(told["message"].as_str().unwrap().contains("keep its `Join`"), "{told}");
            continue;
        };
        for edit in fix["edits"].as_array().unwrap() {
            let at = |end: &str| edit["range"][end]["byte"].as_u64().unwrap() as usize;
            edits.push((at("start"), at("end"), edit["replacement"].as_str().unwrap().to_string()));
        }
    }
    assert_eq!(errors, 8, "{report}");
    edits.sort();
    for (start, end, text) in edits.iter().rev() {
        source.replace_range(*start..*end, text);
    }
    std::fs::write(dir.join("dropped.to"), &source).unwrap();
    let (report, status) = json(&dir, &["check", "--json", "dropped.to"]);
    assert_eq!((status, report["diagnostics"].as_array().unwrap().len()), (0, 0), "{source}\n{report}");
    let (stdout, stderr, status) = tondo(&dir, &["run", "dropped.to"]);
    assert_eq!((status, stdout.as_str()), (0, "saved or not\n"), "{stderr}");
}

/// A type that contains itself, or a function that calls itself, with ever
/// larger type arguments is told where it grows (language 9.10 and 12.1),
/// whatever the growth: `(T, T)` doubles the parts at each level, and two
/// ways to grow double the types.
#[test]
fn what_grows_without_end_is_told_where_it_does() {
    let dir = scratch("growth");
    let types = [
        ("N", "type N[T] = { value: T, next: Array[N[(T, T)]] }"),
        ("N", "type N[T] = { next: fn(): N[(T, T)] }"),
        ("N", "type N[T] = { a: Array[N[(T, T)]], b: N[Array[T]]?, c: N[T?]? }"),
        ("N", "enum N[T] { Leaf(T), Next(N[Map[Int, (T, T)]]) }"),
        ("A", "type A[T] = { b: Array[B[T]] }\n\nenum B[T] { Leaf(T), Up(A[(T, T)]) }"),
        // What it holds passes the bound first, one of the library's too.
        ("Nest", "type Box[T] = { v: T }\n\ntype Nest[T] = { value: T, next: Array[Nest[Box[(T, T)]]] }"),
        ("Nest", "import std.sync\n\ntype Nest[T] = { next: Array[Nest[sync.CompareExchange[(T, T)]]] }"),
        ("Nest", "import std.model\n\ntype Nest[T] = { next: Array[Nest[model.Bag[(T, T)]]] }"),
    ];
    // Of a type that nothing uses too.
    for (name, declared) in types {
        let source = format!("{declared}\n\nfn main() {{}}\n");
        std::fs::write(dir.join("grows.to"), &source).unwrap();
        let (report, status) = json(&dir, &["check", "--json", "grows.to"]);
        assert_eq!(status, 1, "{declared}: {report}");
        let errors = report["diagnostics"].as_array().unwrap();
        let places: Vec<_> = errors.iter().map(|e| (&e["code"], &e["range"]["start"]["byte"])).collect();
        let at = source.find(&format!("{name}[T] ")).unwrap();
        assert!(places.contains(&(&json!("E1107"), &json!(at))), "{declared}: {report}");
        assert!(errors.iter().all(|e| e["code"] == "E1107"), "{declared}: {report}");
    }
    let functions = [
        ("f((x, x), n - 1)", "fn f[T](x: T, n: Int) {\n    if n > 0 { f((x, x), n - 1) }\n}"),
        (
            "f([x], n - 1)",
            "fn f[T](x: T, n: Int) {\n    if n > 0 {\n        f([x], n - 1)\n        f((x, 1), n - 1)\n    }\n}",
        ),
        (
            "g((x, x), n - 1)",
            "fn f[T](x: T, n: Int) {\n    if n > 0 { g((x, x), n - 1) }\n}\n\nfn g[T](x: T, n: Int) {\n    f(x, n)\n}",
        ),
        (
            "f([x], n - 1)",
            "fn apply[F: Call[fn()]](g: F) {\n    g()\n}\n\nfn f[T](x: T, n: Int) {\n    \
             if n > 0 { apply(() => f([x], n - 1)) }\n}",
        ),
        // Another function is given more than the one that grows.
        (
            "f([x], n - 1)",
            "fn use[T](x: T) {\n    _ = x\n}\n\nfn f[T](x: T, n: Int) {\n    use((x, x))\n    \
             if n > 0 { f([x], n - 1) }\n}",
        ),
        (
            "f(all.map(v => (v, v))",
            "fn f[T](x: T, n: Int) {\n    let all = [x]\n    if n > 0 { f(all.map(v => (v, v)), n - 1) }\n}",
        ),
    ];
    for (call, declared) in functions {
        let source = format!("{declared}\n\nfn main() {{\n    f(1, 3)\n}}\n");
        std::fs::write(dir.join("grows.to"), &source).unwrap();
        let (report, status) = json(&dir, &["check", "--json", "grows.to"]);
        assert_eq!(status, 1, "{declared}: {report}");
        let errors = report["diagnostics"].as_array().unwrap();
        assert_eq!((errors.len(), &errors[0]["code"]), (1, &json!("E1112")), "{declared}: {report}");
        assert_eq!(errors[0]["range"]["start"]["byte"], source.find(call).unwrap(), "{declared}: {report}");
    }
    // Nothing grows here: the program writes an argument past the bound.
    let deep = |levels: usize| format!("{}Int{}", "Array[".repeat(levels), "]".repeat(levels));
    let doubled: String = (0..13).map(|at| format!("    let x{} = (x{at}, x{at})\n", at + 1)).collect();
    let written = [
        (
            "W[Array",
            "40 deep",
            format!(
                "type Box[T] = {{ v: T }}\n\ntype W[T] = {{ b: Box[Box[Box[T]]]? }}\n\ntype Use = {{ w: W[{}]? }}\n\nfn main() {{}}\n",
                deep(38)
            ),
        ),
        (
            "Box { v: x }",
            "40 deep",
            format!(
                "type Box[T] = {{ v: T }}\n\nfn main() {{\n    let x: {} = []\n    _ = Box {{ v: x }}\n}}\n",
                deep(41)
            ),
        ),
        (
            "Mid[Array",
            "40 deep",
            format!(
                "type Use = {{ w: Mid[{}]? }}\n\ntype Mid[T] = {{ w: W[Array[T]]? }}\n\n\
                 type W[T] = {{ b: Box[Box[Box[T]]]? }}\n\ntype Box[T] = {{ v: T }}\n\nfn main() {{}}\n",
                deep(37)
            ),
        ),
        (
            "get(d)",
            "40 deep",
            format!(
                "type Box[T] = {{ v: T }}\n\ntype S[A, B] = {{ a: A, n: S[B, B]?, x: Box[Box[Box[B]]]? }}\n\n\
                 fn get[B](b: B): S[Int, B]? {{\n    _ = b\n    none\n}}\n\nfn main() {{\n    let d: {} = []\n    \
                 _ = get(d)\n}}\n",
                deep(38)
            ),
        ),
        (
            "use(x13)",
            "10000 parts",
            format!("fn use[T](x: T) {{\n    _ = x\n}}\n\nfn main() {{\n    let x0 = 1\n{doubled}    use(x13)\n}}\n"),
        ),
    ];
    for (place, bound, source) in written {
        std::fs::write(dir.join("grows.to"), &source).unwrap();
        let (report, status) = json(&dir, &["check", "--json", "grows.to"]);
        assert_eq!(status, 1, "{source}: {report}");
        let errors = report["diagnostics"].as_array().unwrap();
        assert_eq!((errors.len(), &errors[0]["code"]), (1, &json!("E1112")), "{source}: {report}");
        assert!(errors[0]["message"].as_str().unwrap().contains(bound), "{source}: {report}");
        assert_eq!(errors[0]["range"]["start"]["byte"], source.find(place).unwrap(), "{source}: {report}");
    }
}

/// The code that an error gives for a union with a type parameter (9.5)
/// compiles where the error says to write it.
#[test]
fn the_enum_said_for_a_union_of_type_parameters_compiles() {
    let dir = scratch("cli-union-enum");
    let start = "import std.time\n\ntype Beta = { name: String }\ntype Third = { name: String }\n\nfn main() {}\n\n";
    let said = |code: &str, count: usize| {
        std::fs::write(dir.join("main.to"), format!("{start}{code}\n")).unwrap();
        let (_, err, status) = tondo(&dir, &["check", "main.to"]);
        assert_eq!(status, 1, "{code}\n{err}");
        let line = err.lines().find(|line| line.contains("`enum Failed")).unwrap_or_else(|| panic!("{code}\n{err}"));
        let parts = line.split_once("`enum ").unwrap().1.split('`').step_by(2).map(String::from).collect::<Vec<_>>();
        assert_eq!(parts.len(), count, "{line}");
        parts
    };
    let compiles = |code: &str| {
        std::fs::write(dir.join("main.to"), format!("{start}{code}\n")).unwrap();
        let (_, err, status) = tondo(&dir, &["check", "main.to"]);
        assert!(status == 0 && !err.contains("error["), "{code}\n{err}");
    };
    // Where the union is written.
    for (code, union) in [
        ("fn one[E](f: fn(): Int ! E): Int ! (E | Third) { 1 }", "(E | Third)"),
        ("fn two[A, B](_: Array[A | B], _: String) {}", "A | B"),
        (
            "fn many[E](f: fn(): Int ! E): Int ! (Beta | E | String | time.TimedOut) { 1 }",
            "(Beta | E | String | time.TimedOut)",
        ),
        ("trait Odd { fn odd(self): Int ! (Self | Third) }", "(Self | Third)"),
        // The name is one that is free.
        ("enum Failed { Nothing }\n\nfn own[E](f: fn(): Int ! E): Int ! (E | Third) { 1 }", "(E | Third)"),
    ] {
        let parts = said(code, 2);
        compiles(&format!("enum {}\n{}", parts[0], code.replace(union, &parts[1])));
    }
    // Where an error arrives: the parameters, the function's error, what
    // fails, and whether the error is one of several.
    let tasks = "(a, b).waitOrCancel()";
    for (params, declared, value, arms) in [
        ("[E](f: fn(): Int ! E)", " ! Third", "f()", false),
        ("[A, B](f: fn(): Int ! A, _: B)", " ! B", "f()", false),
        ("[E: ~Copy](f: fn(): Int ! Third, _: Array[E])", " ! E", "f()", false),
        ("[E](f: fn(): Int ! E)", "", "within time.seconds(1) { f() }", true),
        ("[A, B](a: Join[Int ! A], b: Join[Int ! B])", "", tasks, true),
        ("[A, B, C](a: Join[Int ! A], b: Join[Int ! B], _: C)", " ! C", tasks, true),
        ("[E](a: Join[Int ! E], b: Join[Int ! Beta])", " ! Third", tasks, true),
        ("[E](_: fn(): Int ! E, g: fn(): Int ! (Array[Int] | Beta))", " ! E", "g()", true),
    ] {
        let parts = said(&format!("fn it{params}: Int{declared} {{\n    let _ = ({value})?\n    1\n}}"), 4);
        let rest = if arms { "        _ => 0\n" } else { "" };
        let body = format!("    match {value} {{\n        ok(_) => 1\n        {}\n{rest}    }}", parts[3]);
        compiles(&format!("enum {}\nfn it{params}: Int ! {} {{\n{body}\n}}", parts[0], parts[1]));
    }
}
