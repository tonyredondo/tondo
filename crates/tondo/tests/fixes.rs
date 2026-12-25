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
