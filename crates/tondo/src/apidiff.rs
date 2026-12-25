//! `tondo api --diff <rev>` (toolchain 7.3): what the project's public API
//! lost, changed or gained since a commit, and which of it breaks who uses
//! it.

use crate::api::Files;
use crate::project::{Target, shown_targets};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

type Api = BTreeMap<(String, String, String), Public>;

/// A public declaration: its text, what it asks of who uses it, and where
/// it is.
struct Public {
    declaration: String,
    contract: crate::api::Contract,
    file: String,
    line: usize,
}

/// The public declarations of the project at `dir`, by module, kind and name,
/// from the text `read` gives of each file.
fn public(dir: &Path, read: impl Fn(&Path) -> Result<String, String>) -> Result<Api, String> {
    let packages = crate::deps::resolve(dir, None)?;
    let package = packages.first().ok_or("the project has no package")?;
    let (files, _) = package.sources(Some(crate::driver::target()))?;
    let mut found = BTreeMap::new();
    // What is internal is the package's own, to change at will.
    for file in files.into_iter().filter(|file| !file.module.iter().skip(1).any(|part| part == "internal")) {
        let text = read(&file.path)?;
        let module = file.module.join(".");
        let path = file.path.strip_prefix(&package.dir).unwrap_or(&file.path).display().to_string();
        for shown in crate::api::render_each(&text, false) {
            let Some(declared) = crate::api::declarations(&shown.text).into_iter().next() else { continue };
            let text_of = |key: &str| declared[key].as_str().unwrap_or_default().to_string();
            let declaration = text_of("declaration");
            let first = declaration.lines().next().unwrap_or_default();
            let line = text
                .lines()
                .position(|line| line.trim() == first.trim() || line.contains(first.trim_end_matches(" {")));
            let place = (module.clone(), text_of("kind"), text_of("name"));
            let line = line.map_or(1, |line| line + 1);
            found.insert(place, Public { declaration, contract: shown.contract, file: path.clone(), line });
        }
    }
    Ok(found)
}

/// The public API of two versions of a project for a target, empty for a
/// version that does not run on it, and which version has errors. What the
/// bodies need of type parameters is compared when both could be checked, or
/// else one would seem to have lost it.
fn both(now: Option<&Path>, before: Option<&Path>) -> Result<(Api, Api, Option<&'static str>), String> {
    let read = |dir: Option<&Path>, read: &dyn Fn(&Path) -> Result<String, String>| match dir {
        Some(dir) => public(dir, read),
        None => Ok(Api::new()),
    };
    let [new, old] = [now, before].map(|dir| dir.map(Files::of));
    let text = |files: &Option<Files>, path: &Path| files.as_ref().expect("the files of a version").text(path);
    let found = (read(now, &|path| text(&new, path))?, read(before, &|path| text(&old, path))?);
    let whole = |files: &Option<Files>| files.as_ref().is_none_or(Files::whole);
    let wrong = match (whole(&new), whole(&old)) {
        (true, true) => return Ok((found.0, found.1, None)),
        (true, false) => "the version compared with",
        (false, _) => "the project",
    };
    let written =
        |path: &Path| std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()));
    Ok((read(now, &written)?, read(before, &written)?, Some(wrong)))
}

/// The targets either version runs on, this machine's first, in groups that
/// each version is one program for, with whether each version runs there.
fn targets(now: &Path, before: &Path) -> Result<Vec<(Vec<Target>, bool, bool)>, String> {
    // A version whose files are all of other targets does not run on one, and
    // may not have said so in its `systems`.
    let runs = |dir: &Path| -> Result<Vec<(Target, Vec<Target>)>, String> {
        let checked = crate::driver::checked_targets(dir)?;
        let has_files = |&&(target, _): &&(Target, Vec<Target>)| crate::project::sources(dir, "", Some(target)).is_ok();
        let running: Vec<_> = checked.iter().filter(has_files).cloned().collect();
        // With files for none, what is wrong with them is said as they are read.
        Ok(if running.is_empty() { checked } else { running })
    };
    let (new, old) = (runs(now)?, runs(before)?);
    let place = |checked: &[(Target, Vec<Target>)], target| checked.iter().position(|(_, all)| all.contains(&target));
    let here = crate::driver::target();
    let mut all = Target::ALL;
    all.sort_by_key(|t| (t.system != here.system, t.arch != here.arch));
    // Of each version, the program that a target is of.
    type Programs = (Option<usize>, Option<usize>);
    let mut groups: Vec<(Programs, Vec<Target>)> = Vec::new();
    for target in all {
        let at = (place(&new, target), place(&old, target));
        match groups.iter_mut().find(|(other, _)| *other == at) {
            Some((_, targets)) => targets.push(target),
            None => groups.push((at, vec![target])),
        }
    }
    groups.retain(|(at, _)| *at != (None, None));
    Ok(groups.into_iter().map(|((new, old), targets)| (targets, new.is_some(), old.is_some())).collect())
}

/// Changes, each once, with the targets that have it.
#[derive(Default)]
struct Changes(Vec<(Value, Vec<Target>)>);

impl Changes {
    fn add(&mut self, change: Value, targets: &[Target]) {
        match self.0.iter_mut().find(|(other, _)| *other == change) {
            Some((_, all)) => all.extend(targets),
            None => self.0.push((change, targets.to_vec())),
        }
    }

    /// Each with its targets where they are not all of `all`.
    fn listed(self, all: &[Target]) -> Vec<Value> {
        let named = |(mut change, targets): (Value, Vec<Target>)| {
            if targets.len() < all.len() {
                change["targets"] = json!(shown_targets(&targets, all));
            }
            change
        };
        self.0.into_iter().map(named).collect()
    }
}

/// Says what changed; gives whether anything that breaks did.
pub fn diff(root: &Path, rev: &str, json: bool) -> Result<bool, String> {
    let (worktree, project) = crate::bisect::Worktree::at(root, rev)?;
    let groups = targets(root, &project)?;
    let (mut removed, mut changed, mut added) = (Changes::default(), Changes::default(), Changes::default());
    let mut wrong = None;
    for (targets, new, old) in &groups {
        let (now, before, errors) =
            crate::driver::for_target(targets[0], || both(new.then_some(root), old.then_some(&project)))?;
        wrong = wrong.or(errors);
        let item = |(module, _, name): &(String, String, String)| format!("{module}.{name}");
        for (key, old) in &before {
            match now.get(key) {
                None => removed.add(json!({ "name": item(key), "was": old.declaration }), targets),
                // Another value of a default or of a constant changes what a
                // program does, and not whether it compiles.
                Some(new) if new.contract != old.contract => {
                    let change = json!({
                        "name": item(key), "was": old.declaration, "is": new.declaration, "file": new.file,
                        "line": new.line, "breaks": new.contract.breaks(&old.contract),
                    });
                    changed.add(change, targets);
                }
                Some(_) => {}
            }
        }
        for (key, new) in now.iter().filter(|(key, _)| !before.contains_key(key)) {
            let change = json!({ "name": item(key), "is": new.declaration, "file": new.file, "line": new.line });
            added.add(change, targets);
        }
    }
    drop(worktree);
    if let Some(which) = wrong {
        eprintln!("{which} has errors, so what functions need of `Send` and `Share` without saying it is not compared");
    }
    let all: Vec<Target> = groups.iter().flat_map(|(targets, ..)| targets.clone()).collect();
    let [removed, changed, added] = [removed, changed, added].map(|changes| changes.listed(&all));
    let breaks = !removed.is_empty() || changed.iter().any(|one| one["breaks"] == true);
    if json {
        let report = json!({ "breaks": breaks, "removed": removed, "changed": changed, "added": added });
        crate::cli::print_json("api-diff", true, report);
        return Ok(breaks);
    }
    let text = |value: &Value, key: &str| value[key].as_str().unwrap_or_default().to_string();
    let on = |value: &Value| value["targets"].as_str().map_or(String::new(), |targets| format!(" on {targets}"));
    for gone in &removed {
        println!("removed {}{}\n    was {}", text(gone, "name"), on(gone), text(gone, "was"));
    }
    for one in &changed {
        let still = if one["breaks"] == true { "" } else { ", and who uses it still compiles" };
        println!("changed {}{} at {}:{}{still}", text(one, "name"), on(one), text(one, "file"), one["line"]);
        println!("    was {}\n    is  {}", text(one, "was"), text(one, "is"));
    }
    for new in &added {
        println!("added {}{}", text(new, "name"), on(new));
    }
    if removed.is_empty() && changed.is_empty() && added.is_empty() {
        println!("the public API is as it was at {rev}");
    }
    Ok(breaks)
}
