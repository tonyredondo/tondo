//! What reaches the disk below a directory held open (the runtime's
//! `confined.rs`) is held here to the places of `common::confinement`: the
//! trees of the disk of `std.fs`, the archives `std.archive` extracts, the
//! names of files a dump, a recording or a build gives the tools, the files a
//! package's manifest names or its program embeds, and the sources that reach
//! the disk by a path rather than through such a directory, each with why.
//! What `std.http` serves and takes is held to them in `tests/http.rs`.

mod common;

use common::confinement::{self, Formats, Read, Write};
use std::path::{Path, PathBuf};

/// What a tree of the disk, `fs.disk`, gives at the places of
/// `common::confinement`, operation by operation in the tables' order:
/// reading, the entry, whether it exists, listing, writing, making
/// directories and removing. Nothing outside the tree is read, changed or
/// made.
#[test]
fn disk_trees_stay_inside_their_directory() {
    let program = r#"import std.console
import std.fs

fn main() {
    let top = fs.disk("tree/root")
    for asked in [ASKED] {
        let fields = asked.split(" ")
        // The trees below the top to ask, as `read@dir>deep-dir`.
        let (kind, subs) = fields[0].splitOnce("@") ?? (fields[0], "")
        let tree = subs.split(">").reduce(top, (tree, sub) => tree.sub(sub))
        let (path, place) = (fields[1], fields[2])
        let answer = match kind {
            "read" => match tree.readText(path) {
                ok(text) => "gives {text.replace("\n", "\\n")}"
                err(error) => failed(error)
            }
            "entry" => match tree.metadata(path) {
                ok(found) => "gives {named(found.kind)}"
                err(error) => failed(error)
            }
            "exists" => "{tree.exists(path)}"
            "list" => match tree.list(path) {
                ok(names) => "gives {names.join(" ")}"
                err(error) => failed(error)
            }
            "write" => match written(tree, fields[3], path) {
                ok(_) => match fs.readText("tree/root/{place}") {
                    ok(text) => "gives {text.replace("\n", "\\n")}"
                    err(error) => "lost {error}"
                }
                err(error) => failed(error)
            }
            "make" => match tree.createDirectory(path) {
                ok(_) => match fs.metadata("tree/root/{place}") {
                    ok(found) => "gives {named(found.kind)}"
                    err(error) => "lost {error}"
                }
                err(error) => failed(error)
            }
            _ => match tree.remove(path, recursive: kind == "remove-all") {
                ok(_) => match fs.metadata("tree/root/{if place == "-" { path } else { place }}") {
                    ok(found) => "kept {named(found.kind)}"
                    err(_) => "gives"
                }
                err(error) => failed(error)
            }
        }
        console.println("{asked}\t{answer}")
    }
}

/// Writes the file at `path` of the tree in its directory `parent`, which
/// is made first, as a writer does.
fn written(tree: fs.FileSystem, parent: String, path: String): !fs.FsError {
    if parent != "." {
        tree.createDirectory(parent)?
    }
    tree.writeText(path, "written {path}\n")?
}

/// The name of a failure the tables tell apart.
fn failed(error: fs.FsError): String {
    match error {
        fs.FsError.PermissionDenied => "refused"
        fs.FsError.NotFound => "missing"
        fs.FsError.InvalidName => "invalid"
        other => "failed {other}"
    }
}

/// The name of a kind, as the tables write it.
fn named(kind: fs.FileKind): String {
    match kind {
        fs.FileKind.File => "file"
        fs.FileKind.Directory => "directory"
        fs.FileKind.Symlink => "link"
        _ => "other"
    }
}
"#;
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("disk-trees-inside");
    let _ = std::fs::remove_dir_all(&dir);
    let layout = confinement::lay_out(&dir.join("tree"));
    let before = confinement::Outside::take(&layout);
    // Each operation, as `kind path place`, and what it must answer. A `..`
    // that leaves is refused by its spelling, before the disk is asked.
    let refused = |path: &str| if path.contains("..") { "invalid" } else { "refused" };
    let answer = |path: &str, read: Read| match read {
        Read::Gives(text) => format!("gives {}", text.replace('\n', "\\n")),
        Read::Refused => refused(path).into(),
        Read::Missing => "missing".into(),
    };
    let mut asked: Vec<(String, String)> = Vec::new();
    for case in confinement::READS {
        asked.push((format!("read {} -", case.path), answer(case.path, case.read.clone())));
        asked.push((format!("entry {} -", case.path), answer(case.path, case.entry())));
        let exists = matches!(case.read, Read::Gives(_));
        asked.push((format!("exists {} -", case.path), exists.to_string()));
    }
    for case in confinement::LISTINGS {
        let path = if case.path.is_empty() { "." } else { case.path };
        asked.push((format!("list {path} -"), answer(case.path, case.lists())));
    }
    for case in confinement::SUBS {
        let subs = case.subs.join(">");
        for (path, _) in confinement::SUB_READS {
            let read = case.read(path);
            asked.push((format!("exists@{subs} {path} -"), matches!(read, Read::Gives(_)).to_string()));
            asked.push((format!("read@{subs} {path} -"), answer(path, read)));
        }
        let kept = |stays: &str| if case.stays { stays.to_string() } else { refused("").to_string() };
        asked.push((format!("entry@{subs} nested.txt -"), kept("gives file")));
        asked.push((format!("list@{subs} . -"), answer("", case.lists())));
    }
    for case in confinement::WRITES {
        let (place, expected) = match case.write {
            Write::Lands(place) => (place, format!("gives written {}\\n", case.path)),
            Write::Refused => ("-", refused(case.path).into()),
        };
        let parent = case.path.rsplit_once('/').map_or(".", |(parent, _)| parent);
        asked.push((format!("write {} {place} {parent}", case.path), expected));
    }
    for case in confinement::DIRECTORIES {
        let (place, expected) = match case.write {
            Write::Lands(place) => (place, "gives directory".into()),
            Write::Refused => ("-", refused(case.path).to_string()),
        };
        asked.push((format!("make {} {place}", case.path), expected));
    }
    for case in confinement::SUBS {
        let subs = case.subs.join(">");
        let kept = |stays: &str| if case.stays { stays.to_string() } else { refused("").to_string() };
        asked.push((format!("write@{subs} sub.txt dir/sub.txt ."), kept("gives written sub.txt\\n")));
        asked.push((format!("make@{subs} sub-made/deeper dir/sub-made/deeper"), kept("gives directory")));
        asked.push((
            format!("remove@{subs} {} dir/sub.txt", if case.stays { "sub.txt" } else { "nested.txt" }),
            kept("gives"),
        ));
        asked.push((
            format!("remove-all@{subs} {} dir/sub-made", if case.stays { "sub-made" } else { "inner" }),
            kept("gives"),
        ));
    }
    for case in confinement::REMOVALS {
        let kind = if case.recursive { "remove-all" } else { "remove" };
        let expected = if case.gone { "gives".into() } else { refused(case.path).to_string() };
        asked.push((format!("{kind} {} -", case.path), expected));
    }
    let list: Vec<String> = asked.iter().map(|(line, _)| format!("\"{line}\"")).collect();
    std::fs::write(dir.join("main.to"), program.replace("ASKED", &list.join(", "))).unwrap();
    let output = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["run", "main.to"])
        .current_dir(&dir)
        .env("TONDO_RT_CHECK_LEAKS", "1")
        .output()
        .unwrap();
    let (stdout, stderr) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "{stderr}");
    let answers: Vec<&str> = stdout.lines().collect();
    assert_eq!(answers.len(), asked.len(), "{stdout}\n{stderr}");
    let mut wrong = Vec::new();
    for ((line, expected), answer) in asked.iter().zip(&answers) {
        let got = answer.strip_prefix(line.as_str()).and_then(|rest| rest.strip_prefix('\t'));
        // A listing's names come in no order.
        let right = match got {
            Some(got) if line.starts_with("list ") => sorted(got) == sorted(expected),
            Some(got) => got == expected,
            None => false,
        };
        if !right {
            wrong.push(format!("{line}: expected `{expected}`, answered `{answer}`"));
        }
    }
    assert!(wrong.is_empty(), "{} of {} answers are wrong:\n{}", wrong.len(), asked.len(), wrong.join("\n"));
    assert!(confinement::no_temporary_files(&layout.root), "a write left its temporary file");
    assert_eq!(confinement::Outside::take(&layout), before);
}

/// The words of an answer, sorted.
fn sorted(answer: &str) -> Vec<&str> {
    let mut words: Vec<&str> = answer.split(' ').collect();
    words.sort();
    words
}

/// What `Archive.extract` does with the archives of
/// `common::confinement::EXTRACTIONS`, each written as a tar, a tar.gz, a
/// tar.zst and a zip, as those that can hold its entries, and extracted
/// into a root of its own: whether it stops, with what words, and what it
/// leaves below the root; nothing outside the root is read, changed or
/// made, nor the root's mode changed.
#[test]
fn archives_extract_inside_their_directory() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("archives-inside");
    let jobs: Vec<_> = extractions(&dir)
        .into_iter()
        .map(|(line, case, layout)| {
            let (outside, mode) = (confinement::Outside::take(&layout), mode_of(&layout.root));
            (line, case, layout, outside, mode)
        })
        .collect();
    let output = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["run", "main.to"])
        .current_dir(&dir)
        .env("TONDO_RT_CHECK_LEAKS", "1")
        .output()
        .unwrap();
    let (stdout, stderr) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "{stderr}");
    let answers: Vec<&str> = stdout.lines().collect();
    assert_eq!(answers.len(), jobs.len(), "{stdout}\n{stderr}");
    let (mut wrong, mut disagreeing) = (Vec::new(), 0);
    for ((line, case, layout, outside, mode), answer) in jobs.iter().zip(&answers) {
        let format = line.split('\t').next().unwrap();
        let before = wrong.len();
        let got = answer.strip_prefix(line.as_str()).and_then(|rest| rest.strip_prefix('\t')).unwrap_or(answer);
        let right = match case.stops {
            None => got == "extracted",
            Some(words) => got != "extracted" && got.contains(words),
        };
        if !right {
            let expected = case.stops.map_or("extracted".to_string(), |words| format!("a stop with `{words}`"));
            wrong.push(format!("{format} {}: answered `{got}`, not {expected}: {}", case.name, case.why));
        }
        for disagreement in confinement::left_behind(layout, case) {
            wrong.push(format!("{format} {disagreement}"));
        }
        if &confinement::Outside::take(layout) != outside {
            wrong.push(format!("{format} {}: what lies outside the root changed", case.name));
        }
        if mode_of(&layout.root) != *mode {
            wrong.push(format!("{format} {}: the root's mode changed", case.name));
        }
        confinement::reopen(&layout.root);
        disagreeing += usize::from(wrong.len() > before);
    }
    assert!(wrong.is_empty(), "{disagreeing} of {} extractions disagree:\n{}", jobs.len(), wrong.join("\n"));
}

fn mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode()
}

/// The program that extracts each archive of `jobs.txt` and answers how.
const EXTRACTING: &str = r#"import std.archive
import std.console
import std.fs
import std.gzip
import std.zstd

fn main(): !fs.FsError {
    for job in fs.readText("jobs.txt")?.lines() {
        let fields = job.split("\t")
        let bytes = fs.readBytes(fields[1])?
        let packed = match fields[0] {
            "tar.gz" => gzip.compress(bytes)
            "tar.zst" => zstd.compress(bytes)
            _ => bytes
        }
        let answer = match archive.read(packed) {
            ok(read) => match read.extract(fields[2]) {
                ok(_) => "extracted"
                err(error) => "{error}"
            }
            err(error) => "unread: {error}"
        }
        console.println("{job}\t{answer}")
    }
}
"#;

/// In `dir`, emptied first, `EXTRACTING` as main.to and each archive of
/// `EXTRACTIONS` in the formats that can hold its entries, beside the
/// layout it is to be extracted into; jobs.txt names them, a line each,
/// which comes back with its case and layout.
fn extractions(dir: &Path) -> Vec<(String, &'static confinement::ExtractCase, confinement::Layout)> {
    if dir.exists() {
        confinement::reopen(dir);
        std::fs::remove_dir_all(dir).unwrap();
    }
    std::fs::create_dir_all(dir.join("archives")).unwrap();
    let mut jobs = Vec::new();
    for case in confinement::EXTRACTIONS {
        let mut written = Vec::new();
        if case.formats != Formats::Zip {
            let tar = dir.join("archives").join(format!("{}.tar", case.name));
            std::fs::write(&tar, archives::tar(case.entries)).unwrap();
            written.extend([("tar", tar.clone()), ("tar.gz", tar.clone()), ("tar.zst", tar)]);
        }
        if case.formats != Formats::Tar {
            let zip = dir.join("archives").join(format!("{}.zip", case.name));
            std::fs::write(&zip, archives::zip(case.entries)).unwrap();
            written.push(("zip", zip));
        }
        for (format, archive) in written {
            let layout = confinement::lay_out(&dir.join(format).join(case.name));
            let line = format!("{format}\t{}\t{}", archive.display(), layout.root.display());
            jobs.push((line, case, layout));
        }
    }
    let lines: Vec<&str> = jobs.iter().map(|(line, ..)| line.as_str()).collect();
    std::fs::write(dir.join("jobs.txt"), lines.join("\n")).unwrap();
    std::fs::write(dir.join("main.to"), EXTRACTING).unwrap();
    jobs
}

/// The same extractions in a debug build whose run is recorded and then
/// replayed (toolchain 7.6): each call of the system an extraction makes
/// below its root, cap-std's too, is in the recording, so the replay,
/// which makes none of them, answers each archive as the run did with
/// nothing left beside it but the executable and the recording. On Linux
/// the recording holds the `openat2` calls that resolve the paths.
#[test]
fn archives_extract_the_same_in_a_replay() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("archives-replayed");
    let jobs = extractions(&dir);
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "--debug", "main.to", "--output", "extracting"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let run = |variable: &str| {
        let output = common::command(dir.join("extracting"))
            .current_dir(&dir)
            .env(variable, dir.join("calls"))
            .output()
            .unwrap();
        (output.status.code(), String::from_utf8_lossy(&output.stdout).into_owned(), output.stderr)
    };
    let (recorded, answers, stderr) = run("TONDO_RT_RECORD");
    assert_eq!(recorded, Some(0), "{}", String::from_utf8_lossy(&stderr));
    assert_eq!(answers.lines().count(), jobs.len(), "{answers}");
    #[cfg(target_os = "linux")]
    {
        let (_, calls) = common::recorded_calls(&dir.join("calls"));
        let openat2 = common::recorded_id("syscall") ^ libc::SYS_openat2 as u32;
        let held = common::each_call(&calls).into_iter().filter(|&(_, id)| id == openat2).count();
        assert!(held > 0, "the recording holds no call of `openat2`: the replay would make them itself");
    }
    // A call that got past the recorder would find no job, archive or root.
    confinement::reopen(&dir);
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            std::fs::remove_dir_all(&path).unwrap();
        } else if !path.ends_with("extracting") && !path.ends_with("calls") {
            std::fs::remove_file(&path).unwrap();
        }
    }
    let (replayed, again, stderr) = run("TONDO_RT_REPLAY");
    assert_eq!((replayed, &again), (Some(0), &answers), "{}", String::from_utf8_lossy(&stderr));
}

/// An ordinary run, of a release build that nothing records, still
/// resolves each path below a root with the kernel's `openat2`: where that
/// call answers that the path leaves the root, no archive is extracted,
/// where cap-std's own resolution of a component at a time would extract
/// them. Linux only; where no filter of system calls takes, as under an
/// emulator, it says it skipped.
#[cfg(target_os = "linux")]
#[test]
fn an_ordinary_run_resolves_below_a_root_with_openat2() {
    use std::os::unix::process::CommandExt;
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("archives-openat2");
    let jobs = extractions(&dir);
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "main.to", "--output", "extracting"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let mut command = common::command(dir.join("extracting"));
    command.current_dir(&dir);
    unsafe { command.pre_exec(|| common::refuse_call(libc::SYS_openat2, libc::EXDEV)) };
    let output = match command.output() {
        Err(error) if matches!(error.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS)) => {
            eprintln!("skipped: no filter of system calls takes here: {error}");
            return;
        }
        output => output.unwrap(),
    };
    let (stdout, stderr) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "{stderr}");
    assert_eq!(stdout.lines().count(), jobs.len(), "{stdout}");
    let extracted: Vec<&str> = stdout.lines().filter(|answer| answer.ends_with("\textracted")).collect();
    assert!(extracted.is_empty(), "extracted where `openat2` refused every path:\n{}", extracted.join("\n"));
}

/// What a build does with the files a package's manifest names, for each
/// row of `common::confinement::PACKAGE_FILES`: the provider of a trait, a
/// generator's program and its input, each in the project and in a package
/// it depends on, through `tondo check`, `tondo expand` and `tondo run`,
/// whose cache key reads them too. Each builds from the package's own file,
/// or stops saying why; none shows, builds from or changes the file outside
/// the package, which says `OUTSIDE_SECRET`.
#[test]
fn package_files_stay_inside_their_package() {
    use common::confinement::{Gives, PACKAGE_FILES};
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("package-files");
    let _ = std::fs::remove_dir_all(&base);
    let kinds = ["provider", "program", "input"];
    let wrong = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for kind in kinds {
            for dependency in [false, true] {
                let (base, wrong) = (&base, &wrong);
                scope.spawn(move || {
                    for (index, case) in PACKAGE_FILES.iter().enumerate() {
                        let place = if dependency { "a dependency" } else { "the project" };
                        let dir =
                            base.join(format!("{kind}-{}-{index}", if dependency { "dependency" } else { "project" }));
                        let package = lay_out_package(&dir, kind, dependency, case.name, case.there);
                        let outside = package.parent().unwrap().join("outside/file.to");
                        let before = std::fs::read(&outside).unwrap();
                        let app = dir.join("app");
                        for command in ["check", "expand", "run"] {
                            let child = common::command(env!("CARGO_BIN_EXE_tondo"))
                                .args([command, "."])
                                .current_dir(&app)
                                .stdout(std::process::Stdio::piped())
                                .stderr(std::process::Stdio::piped())
                                .spawn()
                                .unwrap();
                            let output = common::ended(child, &format!("`tondo {command}` of {kind} {}", case.name));
                            let said = format!(
                                "{}{}",
                                String::from_utf8_lossy(&output.stdout),
                                String::from_utf8_lossy(&output.stderr)
                            );
                            let right = match case.gives {
                                Gives::Builds => {
                                    output.status.success() && (command != "run" || said.trim() == "inside")
                                }
                                Gives::Refused => {
                                    !output.status.success() && said.contains("is not a file inside the package")
                                }
                                Gives::Unread(words) => !output.status.success() && said.contains(words),
                            };
                            if !right || said.contains("OUTSIDE_SECRET") {
                                let line = format!(
                                    "the {kind} `{}` of {place}, {}: `tondo {command}` should give {:?}, and said: {}",
                                    case.name,
                                    case.why,
                                    case.gives,
                                    said.trim()
                                );
                                eprintln!("{line}");
                                wrong.lock().unwrap().push(line);
                            }
                        }
                        assert_eq!(std::fs::read(&outside).unwrap(), before, "the file outside changed");
                    }
                });
            }
        }
    });
    let wrong = wrong.into_inner().unwrap();
    let cases = PACKAGE_FILES.len() * kinds.len() * 2 * 3;
    assert!(wrong.is_empty(), "{} of {cases} answers are wrong:\n{}", wrong.len(), wrong.join("\n"));
}

/// Lays out in `dir` the project `app`, whose `main` prints what the file
/// of `kind` gives: the project's own, or with `dependency` that of the
/// package `dep` it depends on, in `app/libs/dep`. The package's manifest
/// names the file `name`, with `there` made at it; its own file is
/// `made/deep/file.to`, and the one it must not read `outside/file.to`,
/// beside it. Gives the package's directory.
fn lay_out_package(dir: &Path, kind: &str, dependency: bool, name: &str, there: common::confinement::There) -> PathBuf {
    use common::confinement::There;
    let write = |path: PathBuf, text: &str| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    let app = dir.join("app");
    let package = if dependency { app.join("libs/dep") } else { app.clone() };
    let outside = package.parent().unwrap().join("outside");
    // What the file says, inside the package and outside it.
    let file = |said: &str| match kind {
        "provider" => PROVIDER.replace("SAID", said),
        "program" => GENERATOR.replace("SAID", said),
        _ => format!("{said}\n"),
    };
    write(package.join("made/deep/file.to"), &file("inside"));
    write(outside.join("file.to"), &file("OUTSIDE_SECRET"));
    let named = name.replace("OUTSIDE", outside.to_str().unwrap());
    let quoted = format!("\"{}\"", named.replace('\\', "\\\\").replace('"', "\\\""));
    let declared = match kind {
        "provider" => format!("[derive]\nSaid = {quoted}\n"),
        "program" => format!("[generators.made]\nprogram = {quoted}\noutputs = [\"made\"]\n"),
        _ => {
            write(package.join("gen/made.to"), &GENERATOR.replace("SAID", "no input"));
            format!("[generators.made]\nprogram = \"gen/made.to\"\ninputs = [{quoted}]\noutputs = [\"made\"]\n")
        }
    };
    let trait_text = "pub trait Said {\n    fn said(self): String\n}\n";
    let (qualifier, imported) = match (kind, dependency) {
        ("provider", false) => ("", ""),
        ("provider", true) => ("dep.", "import dep\n"),
        (_, false) => ("", "import app.made\n"),
        (_, true) => ("", "import dep.made\n"),
    };
    let shown = match kind {
        "provider" => "Point { x: 1 }.said()",
        _ => "made.Said",
    };
    let mut main = format!("import std.console\n{imported}\n");
    if kind == "provider" {
        if !dependency {
            main.push_str(&format!("{trait_text}\n"));
        }
        main.push_str(&format!("pub type Point = {{ x: Int }}\n\nderive {qualifier}Said for Point\n\n"));
    }
    main.push_str(&format!("fn main() {{\n    console.println({shown})\n}}\n"));
    write(app.join("src/main.to"), &main);
    match dependency {
        true => {
            write(
                app.join("tondo.toml"),
                "[package]\nname = \"app\"\n\n[dependencies]\ndep = { path = \"libs/dep\" }\n",
            );
            write(package.join("tondo.toml"), &format!("[package]\nname = \"dep\"\n\n{declared}"));
            let source = if kind == "provider" { trait_text } else { "pub const Name: String = \"dep\"\n" };
            write(package.join("src/dep.to"), source);
        }
        false => write(app.join("tondo.toml"), &format!("[package]\nname = \"app\"\n\n{declared}")),
    }
    let at = package.join(&named);
    match there {
        There::Nothing => {}
        There::LinkInside => std::os::unix::fs::symlink("deep/file.to", &at).unwrap(),
        There::LinkOut => std::os::unix::fs::symlink("../../outside/file.to", &at).unwrap(),
        There::DirectoryOut => std::os::unix::fs::symlink("../outside", package.join("linked")).unwrap(),
        There::Directory => std::fs::create_dir_all(&at).unwrap(),
        There::Fifo => {
            let path = std::ffi::CString::new(at.to_str().unwrap()).unwrap();
            assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o644) }, 0, "{}", std::io::Error::last_os_error());
        }
    }
    package
}

/// A provider of `Said`, whose `said` gives `SAID`.
const PROVIDER: &str = r#"import std.meta

pub fn provide(request: meta.DeriveRequest): meta.DeriveResponse ! meta.Error {
    var out = request.sourceBuilder()
    let values = ["trait": request.traitName(), "type": request.target().typeName()]
    out.add(meta.code(r"""
        impl $trait for $type {
            fn said(self): String {
                "SAID"
            }
        }
        """, values))?
    out.finishDerive()
}
"#;

/// A generator of the module `made`, whose `Said` is what its input says,
/// or `SAID` when it has none.
const GENERATOR: &str = r#"import std.meta

pub fn generate(request: meta.GenerateRequest): meta.GenerateResponse ! meta.Error {
    var said = "SAID"
    for input in request.inputs() {
        said = input.text()?.trim()
    }
    var out = request.sourceBuilder()
    out.write("made", "pub const Said: String = \"{said}\"")?
    out.finish()
}
"#;

/// Each row of `EMBEDDED`, a program that embeds files of its package or
/// includes a template of it, through `tondo check` and `tondo run`: each
/// builds and prints what the row says, or stops saying why; none shows,
/// builds from or changes the file outside the package, which says
/// `OUTSIDE_SECRET`, and none waits on a FIFO.
#[test]
fn embedded_files_stay_inside_their_package() {
    use common::confinement::{EMBEDDED, Embeds};
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("embedded-files");
    let _ = std::fs::remove_dir_all(&base);
    let wrong = std::sync::Mutex::new(Vec::new());
    let threads = 4;
    std::thread::scope(|scope| {
        for thread in 0..threads {
            let (base, wrong) = (&base, &wrong);
            scope.spawn(move || {
                for (index, case) in EMBEDDED.iter().enumerate().filter(|(index, _)| index % threads == thread) {
                    let app = lay_out_embedding(&base.join(index.to_string()), case);
                    let outside = app.parent().unwrap().join("outside/secret.txt");
                    let before = std::fs::read(&outside).unwrap();
                    for command in ["check", "run"] {
                        let child = common::command(env!("CARGO_BIN_EXE_tondo"))
                            .args([command, "."])
                            .current_dir(&app)
                            .stdout(std::process::Stdio::piped())
                            .stderr(std::process::Stdio::piped())
                            .spawn()
                            .unwrap();
                        let output = common::ended(child, &format!("`tondo {command}` of {:?}", case.embedding));
                        let printed = String::from_utf8_lossy(&output.stdout);
                        let said = format!("{printed}{}", String::from_utf8_lossy(&output.stderr));
                        let right = match case.embeds {
                            Embeds::Prints(text) => {
                                output.status.success() && (command != "run" || printed.trim() == text)
                            }
                            Embeds::Refused(words) => !output.status.success() && said.contains(words),
                        };
                        if !right || said.contains("OUTSIDE_SECRET") {
                            let line = format!(
                                "{:?} with {:?}, {}: `tondo {command}` should give {:?}, and said: {}",
                                case.embedding,
                                case.beside,
                                case.why,
                                case.embeds,
                                said.trim()
                            );
                            eprintln!("{line}");
                            wrong.lock().unwrap().push(line);
                        }
                    }
                    assert_eq!(std::fs::read(&outside).unwrap(), before, "the file outside changed");
                }
            });
        }
    });
    let wrong = wrong.into_inner().unwrap();
    let cases = EMBEDDED.len() * 2;
    assert!(wrong.is_empty(), "{} of {cases} answers are wrong:\n{}", wrong.len(), wrong.join("\n"));
}

/// Lays out in `dir` the project `app` of `case`, whose `static` holds
/// `page.txt`, which says `inside`, and what the row puts beside it, and
/// `outside/secret.txt` beside the project. Gives the project's directory.
fn lay_out_embedding(dir: &Path, case: &common::confinement::EmbedCase) -> PathBuf {
    use common::confinement::{Beside, Embedding};
    let write = |path: PathBuf, text: &str| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    let app = dir.join("app");
    let outside = dir.join("outside");
    write(outside.join("secret.txt"), "OUTSIDE_SECRET\n");
    write(app.join("tondo.toml"), "[package]\nname = \"app\"\n");
    write(app.join("static/page.txt"), "inside\n");
    let program = match case.embedding {
        Embedding::Files => r#"const Site: fs.FileSystem = embed.files("../static")

fn main(): !fs.FsError {
    for entry in Site.walk()? {
        if entry.kind == fs.FileKind.File {
            console.println("{entry.path}: {Site.readText(entry.path)?.trim()}")
        }
    }
}
"#
        .to_string(),
        Embedding::Text(path) => format!("fn main() {{\n    console.println(embed.text(\"{path}\").trim())\n}}\n"),
        Embedding::Bytes(path) => format!("fn main() {{\n    console.println(embed.bytes(\"{path}\").length())\n}}\n"),
        Embedding::Include(name) => {
            write(app.join("static/card.txt"), &format!("{{{{ include \"{name}\" }}}}"));
            r#"pub type Data = { name: String }

fn main() {
    let card = template.text[Data](embed.text("../static/card.txt"))
    console.println(card.render(Data { name: "card" }).trim())
}
"#
            .to_string()
        }
    };
    let imports = match case.embedding {
        Embedding::Files => "import std.console\nimport std.embed\nimport std.fs\n",
        Embedding::Include(_) => "import std.console\nimport std.embed\nimport std.template\n",
        _ => "import std.console\nimport std.embed\n",
    };
    write(app.join("src/main.to"), &format!("{imports}\n{program}"));
    let beside = app.join("static");
    match case.beside {
        Beside::Nothing => {}
        Beside::LinkInside => std::os::unix::fs::symlink("page.txt", beside.join("also.txt")).unwrap(),
        Beside::Dangling => std::os::unix::fs::symlink("nothing.txt", beside.join("gone.txt")).unwrap(),
        Beside::LinkOut => std::os::unix::fs::symlink("../../outside/secret.txt", beside.join("leak.txt")).unwrap(),
        Beside::DirectoryOut => std::os::unix::fs::symlink("../../outside", beside.join("linked")).unwrap(),
        Beside::AbsoluteInside => {
            std::os::unix::fs::symlink(beside.join("page.txt"), beside.join("absolute.txt")).unwrap()
        }
        Beside::DirectoryTwice => {
            write(beside.join("one/deep.txt"), "inside\n");
            std::os::unix::fs::symlink("one", beside.join("two")).unwrap();
        }
        Beside::LinkBack => std::os::unix::fs::symlink(".", beside.join("again")).unwrap(),
        Beside::LinksRound => {
            for (from, to) in [("one", "two"), ("two", "one")] {
                std::fs::create_dir(beside.join(from)).unwrap();
                std::os::unix::fs::symlink(format!("../{to}"), beside.join(from).join("to")).unwrap();
            }
        }
        Beside::LinkAbove => {
            std::fs::create_dir(beside.join("sub")).unwrap();
            std::os::unix::fs::symlink("../..", beside.join("sub/up")).unwrap();
        }
        Beside::Fifo => {
            let path = std::ffi::CString::new(beside.join("pipe.txt").to_str().unwrap()).unwrap();
            assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o644) }, 0, "{}", std::io::Error::last_os_error());
        }
    }
    app
}

/// What of the server reaches the disk by a path rather than through a
/// directory held open (`confined.rs`), with why: the runtime's `server.rs`
/// and the sources of `std.http`. A request's path reaches the disk only
/// through a root, so a line that reaches it otherwise fails here until its
/// reason is written.
#[test]
fn the_server_reaches_the_disk_by_a_path_only_where_it_says_why() {
    use common::confinement::{http_reaches, rust_reaches};
    // Each source, a function of it, how many of its lines reach the disk
    // by a path, and why that path is not a request's.
    let reasons: &[(&str, &str, usize, &str)] = &[
        ("server.rs", "drop", 1, "the socket file of a server's Unix listener, at the path the program gave"),
        ("server.rs", "pem", 1, "a certificate or a key, at the path the program gave"),
        ("server.rs", "tondo_rt_http_server_stop", 1, "the socket file of the listener, as `drop`"),
        ("server.rs", "tondo_rt_http_respond_file", 1, "`Reply.file`, at the path the program gave"),
        ("server.rs", "tondo_rt_http_save_body", 1, "`Request.saveTo`, at the path the program gave"),
        ("server.rs", "tondo_rt_http_upload_save", 1, "`Upload.saveTo`, at the path the program gave"),
        ("server.rs", "whole", 3, "what the two before give it, the path the program gave"),
        ("server.rs", "over", 2, "a file of the system's temporary directory, with a name of the runtime's own"),
        ("server.rs", "tondo_rt_http_save_given", 2, "`Request.saveTo`, at the path the program gave"),
        ("server.rs", "make_folders", 1, "what the two of `Request.saveTo` give it, the path the program gave"),
        (
            "server.rs",
            "folders_below",
            1,
            "the directory the program gave `App.uploads`, made before a path is opened inside it",
        ),
        ("app.to", "App.client", 1, "the directory of the client's own socket"),
        ("replies.to", "Reply.file", 1, "the path the program gave"),
        ("requests.to", "Request.saveTo", 2, "the path the program gave"),
        ("requests.to", "Upload.saveTo", 1, "the path the program gave"),
        ("server.to", "send", 2, "a reply's `Payload.File`, which only `Reply.file` makes"),
    ];
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut sources: Vec<Source> = vec![(manifest.join("../tondo-runtime/src/server.rs"), rust_reaches, &[])];
    let mut http: Vec<PathBuf> =
        std::fs::read_dir(manifest.join("std/http")).unwrap().map(|entry| entry.unwrap().path()).collect();
    http.sort();
    let http = http.into_iter().filter(|path| path.extension().is_some_and(|extension| extension == "to"));
    sources.extend(http.map(|path| (path, http_reaches as fn(&str) -> bool, &[][..])));
    let wrong = unexplained(&sources, reasons);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// What of `Archive.extract` reaches the disk by a path rather than through
/// the directory it holds open (`confined.rs`), with why: the runtime's
/// `files/extract.rs` and `std.archive`. An archive's paths reach the disk
/// only below that directory, so a line that reaches it otherwise fails
/// here until its reason is written.
#[test]
fn extraction_reaches_the_disk_by_a_path_only_where_it_says_why() {
    use common::confinement::{rust_reaches, tondo_reaches};
    let reasons: &[(&str, &str, usize, &str)] = &[
        ("extract.rs", "start", 1, "the directory the program gave `extract`, made before it is held open"),
        ("archive.to", "open", 1, "the archive at the path the program gave"),
        ("archive.to", "Archive.files", 1, "a tree in memory, which no path of the disk reaches"),
        ("archive.to", "create", 1, "the archive written at the path the program gave"),
        ("archive.to", "Writer.addFile", 2, "the file the program gave to add, and its metadata"),
    ];
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let sources: [Source; 2] = [
        (manifest.join("../tondo-runtime/src/files/extract.rs"), rust_reaches, &[]),
        (manifest.join("std/archive.to"), tondo_reaches, &[]),
    ];
    let wrong = unexplained(&sources, reasons);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// What of the tools reaches the disk by a path where they use a name a
/// dump, a recording or a build's table gives, with why: `roots.rs`, the
/// `fetch.rs` it brings a repository's files with, and the functions of
/// `debug.rs`, `dap.rs` and `observe.rs` that take such a name. Those names
/// reach the disk only below a directory held open (`confined.rs`), once
/// `roots::clean` says a build gives them, but for those of a program that
/// runs here, which are the user's own; a line that reaches it otherwise
/// fails here until its reason is written.
#[test]
fn names_from_a_dump_reach_the_disk_by_a_path_only_where_they_say_why() {
    use common::confinement::rust_reaches;
    let reasons: &[(&str, &str, usize, &str)] = &[
        ("roots.rs", "table", 1, "the project's directory, which the build was given"),
        ("roots.rs", "of_executable", 1, "the executable the command was given"),
        ("roots.rs", "find", 1, "a file of a program that runs here, by the name it gives, as the user's own"),
        ("roots.rs", "private", 1, "the cache's `sources`, made readable by its user alone"),
        ("roots.rs", "from_repository", 1, "the cache's `git`, where the clone of a repository is"),
        ("fetch.rs", "of", 1, "the cache's clone of a repository, by the hash of its address"),
        ("fetch.rs", "extract", 1, "the directory of the cache an archive was extracted in"),
        (
            "debug.rs",
            "keep_sources",
            3,
            "the program a run here records, the recording's `sources`, and the files its build read here",
        ),
        (
            "debug.rs",
            "line_text",
            1,
            "what `source_for_editor` gives: a file of a program that runs here, or one it found below its directory",
        ),
        ("debug.rs", "source_line", 1, "what `source_for_editor` gives, as `line_text`"),
        ("dap.rs", "source_text", 1, "the cache's copy that `Roots::fetch` gives"),
        (
            "observe.rs",
            "dump_test",
            1,
            "the manifest of the project of a file `here` read, below the directory here or above it",
        ),
    ];
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let sources: [Source; 5] = [
        (manifest.join("src/roots.rs"), rust_reaches, &[]),
        (manifest.join("src/fetch.rs"), rust_reaches, &[]),
        (
            manifest.join("src/debug.rs"),
            rust_reaches,
            &["kept_source", "below", "source_for_editor", "keep_sources", "line_text", "source_line"],
        ),
        (manifest.join("src/dap.rs"), rust_reaches, &["source_of", "editor_source", "source_text"]),
        (
            manifest.join("src/observe.rs"),
            rust_reaches,
            &["roots_of", "sources", "source", "reproduction", "outside", "here", "dump_test"],
        ),
    ];
    let wrong = unexplained(&sources, reasons);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// What of the build reaches the disk by a path where it takes a name a
/// package gives one of its files, the provider of a trait or a generator's
/// program or inputs in its manifest, or a file its program embeds or a
/// template includes, with why: the functions of `deps.rs`, `embed.rs`,
/// `templates.rs`, `meta.rs` and `driver.rs` that take such a name, and
/// those that read the files of a build for a cache key. Those names reach
/// the disk only below the package, through `deps::PackageFile`, so a line
/// that reaches it otherwise fails here until its reason is written.
#[test]
fn package_files_reach_the_disk_by_a_path_only_where_they_say_why() {
    use common::confinement::rust_reaches;
    let reasons: &[(&str, &str, usize, &str)] = &[
        ("deps.rs", "manifest", 1, "the package's own `tondo.toml`, in the directory the build found it"),
        (
            "embed.rs",
            "resolve",
            1,
            "where a name the program writes leads, once it is found below the package, to name it there",
        ),
        ("embed.rs", "missing", 1, "a directory just found below the package, to show it as the package names it"),
        ("embed.rs", "package", 2, "the program's own source and its package's directory, which the build was given"),
        ("meta.rs", "run", 4, "the request and the response, in a directory of the process's own"),
        ("meta.rs", "build", 2, "the directory of the build in the cache, under a key of the program's text"),
        ("meta.rs", "build_in", 2, "the program's text and its executable, in that directory"),
        (
            "driver.rs",
            "bytes",
            1,
            "a source of the build, its manifest or a file of the repository `env.build()` reports, by the path the build found it",
        ),
        ("main.rs", "cached_executable", 3, "the executable in the cache, under the key the build's files make"),
    ];
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let sources: [Source; 8] = [
        (manifest.join("src/deps.rs"), rust_reaches, &["inside", "read", "path", "generator", "manifest"]),
        (
            manifest.join("src/embed.rs"),
            rust_reaches,
            &["read", "resolve", "missing", "join", "directory", "package", "shown", "walk", "visit", "inputs"],
        ),
        (manifest.join("src/templates.rs"), rust_reaches, &["call", "load", "named", "inputs", "references"]),
        (manifest.join("src/meta.rs"), rust_reaches, &["generate", "provider", "run", "build", "build_in"]),
        (
            manifest.join("src/driver.rs"),
            rust_reaches,
            &["at", "of", "bytes", "inputs", "embedded", "sources", "test_inputs"],
        ),
        (manifest.join("src/main.rs"), rust_reaches, &["cached_executable"]),
        (manifest.join("src/runner/mod.rs"), rust_reaches, &["build_dir"]),
        (manifest.join("src/runner/series.rs"), rust_reaches, &["sources_hash"]),
    ];
    let wrong = unexplained(&sources, reasons);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A source, what says of a line of it whether it reaches the disk by a
/// path, and the functions of it that are held to their reasons: all of
/// them when it names none.
type Source = (PathBuf, fn(&str) -> bool, &'static [&'static str]);

/// The functions of `sources` that reach the disk by a path, as each one's
/// scanner says of a line, held to `reasons`: each source's name, a
/// function, how many of its lines do, and why that path is not one that
/// comes from outside the program. What disagrees, said as what to do.
fn unexplained(sources: &[Source], reasons: &[(&str, &str, usize, &str)]) -> Vec<String> {
    use common::confinement::reaching;
    let mut found: Vec<(String, String, usize)> = Vec::new();
    for (source, reaches, watched) in sources {
        let name = source.file_name().unwrap().to_str().unwrap().to_string();
        let code = std::fs::read_to_string(source).unwrap();
        for (function, _) in reaching(&code, reaches) {
            if !watched.is_empty() && !watched.contains(&function.as_str()) {
                continue;
            }
            match found.iter_mut().find(|(file, named, _)| *file == name && *named == function) {
                Some((_, _, count)) => *count += 1,
                None => found.push((name.clone(), function, 1)),
            }
        }
    }
    let mut wrong = Vec::new();
    for (file, function, count) in &found {
        match reasons.iter().find(|(named, listed, _, _)| named == file && listed == function) {
            Some((_, _, listed, _)) if listed == count => {}
            Some((_, _, listed, _)) => wrong.push(format!(
                "{file}: `{function}` reaches the disk by a path in {count} lines, not {listed}: say why of the new ones, or open them through a root"
            )),
            None => wrong.push(format!(
                "{file}: `{function}` reaches the disk by a path in {count} lines: open it through a root (`confined.rs`), or list it here with why that path does not come from outside the program"
            )),
        }
    }
    for (file, function, _, _) in reasons {
        if !found.iter().any(|(named, listed, _)| named == file && listed == function) {
            wrong.push(format!("{file}: `{function}` no longer reaches the disk by a path: take it out of the list"));
        }
    }
    wrong
}

/// Archives written here byte by byte, as `std.archive`'s writer makes no
/// links: a tar as ustar writes it, and a zip whose entries are stored and
/// marked as made on Unix, with their modes.
mod archives {
    use super::confinement::Item;

    /// An entry's name, tar type, bytes and mode, a link's target as its
    /// bytes.
    fn parts(item: &Item) -> (String, u8, &[u8], u32) {
        match *item {
            Item::File(name, text, mode) => (name.into(), b'0', text.as_bytes(), mode),
            Item::Directory(name, mode) => (name.into(), b'5', &[], mode),
            Item::Link(name, target) => (name.into(), b'2', target.as_bytes(), 0o777),
            Item::HardLink(name, target) => (name.into(), b'1', target.as_bytes(), 0o644),
            Item::Special(name, kind) => (name.into(), kind, &[], 0o644),
        }
    }

    pub fn tar(entries: &[Item]) -> Vec<u8> {
        let mut out = Vec::new();
        for item in entries {
            let (name, kind, data, mode) = parts(item);
            let mut header = [0u8; 512];
            header[..name.len()].copy_from_slice(name.as_bytes());
            let mut number = |at: usize, width: usize, value: usize| {
                header[at..at + width].copy_from_slice(format!("{value:0w$o}\0", w = width - 1).as_bytes());
            };
            number(100, 8, mode as usize);
            number(108, 8, 0);
            number(116, 8, 0);
            // A link's target is in its header, not its body.
            let linked = matches!(kind, b'1' | b'2');
            let body = if linked { &[][..] } else { data };
            number(124, 12, body.len());
            number(136, 12, 0);
            header[156] = kind;
            if linked {
                header[157..157 + data.len()].copy_from_slice(data);
            }
            header[257..263].copy_from_slice(b"ustar\0");
            header[263..265].copy_from_slice(b"00");
            header[148..156].fill(b' ');
            let sum: usize = header.iter().map(|&byte| byte as usize).sum();
            header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
            out.extend_from_slice(&header);
            out.extend_from_slice(body);
            out.resize(out.len().next_multiple_of(512), 0);
        }
        out.resize(out.len() + 1024, 0);
        out
    }

    pub fn zip(entries: &[Item]) -> Vec<u8> {
        let (mut out, mut central) = (Vec::new(), Vec::new());
        for item in entries {
            let (name, kind, data, mode) = parts(item);
            let (name, unix) = match kind {
                b'0' => (name, 0o100000 | mode),
                b'5' => (format!("{}/", name.trim_end_matches('/')), 0o040000 | mode),
                b'2' => (name, 0o120000 | mode),
                b'3' => (name, 0o020000 | mode),
                b'4' => (name, 0o060000 | mode),
                b'6' => (name, 0o010000 | mode),
                _ => panic!("a zip holds no entry of the tar type {}", kind as char),
            };
            let (crc, size, offset) = (crc32(data), data.len() as u32, out.len() as u32);
            let common = |out: &mut Vec<u8>| {
                for half in [20u16, 0, 0, 0, 0x21] {
                    out.extend(half.to_le_bytes());
                }
                for word in [crc, size, size] {
                    out.extend(word.to_le_bytes());
                }
                out.extend((name.len() as u16).to_le_bytes());
                out.extend(0u16.to_le_bytes());
            };
            out.extend(0x04034b50u32.to_le_bytes());
            common(&mut out);
            out.extend(name.as_bytes());
            out.extend(data);
            central.extend(0x02014b50u32.to_le_bytes());
            central.extend((3u16 << 8 | 20).to_le_bytes());
            common(&mut central);
            for half in [0u16, 0, 0] {
                central.extend(half.to_le_bytes());
            }
            central.extend((unix << 16).to_le_bytes());
            central.extend(offset.to_le_bytes());
            central.extend(name.as_bytes());
        }
        let (at, length) = (out.len() as u32, central.len() as u32);
        out.extend(central);
        out.extend(0x06054b50u32.to_le_bytes());
        for half in [0u16, 0, entries.len() as u16, entries.len() as u16] {
            out.extend(half.to_le_bytes());
        }
        out.extend(length.to_le_bytes());
        out.extend(at.to_le_bytes());
        out.extend(0u16.to_le_bytes());
        out
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &byte in data {
            crc ^= byte as u32;
            for _ in 0..8 {
                crc = if crc & 1 == 1 { crc >> 1 ^ 0xedb88320 } else { crc >> 1 };
            }
        }
        !crc
    }
}
