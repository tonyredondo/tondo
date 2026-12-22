//! `tondo api --diff <rev>` (toolchain 7.3): what the project's public API
//! lost, changed or gained since a commit, and which of it breaks who uses
//! it.

use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

/// A public declaration: its text, what it asks of who uses it, and where
/// it is.
struct Public {
    declaration: String,
    contract: crate::api::Contract,
    file: String,
    line: usize,
}

/// The public declarations of the project at `dir`, by module, kind and name.
fn public(dir: &Path) -> Result<BTreeMap<(String, String, String), Public>, String> {
    let packages = crate::deps::resolve(dir, None)?;
    let package = packages.first().ok_or("the project has no package")?;
    let (files, _) = package.sources(Some(crate::driver::target()))?;
    let mut found = BTreeMap::new();
    // What is internal is the package's own, to change at will.
    for file in files.into_iter().filter(|file| !file.module.iter().skip(1).any(|part| part == "internal")) {
        let text =
            std::fs::read_to_string(&file.path).map_err(|e| format!("cannot read {}: {e}", file.path.display()))?;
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

/// Says what changed; gives whether anything that breaks did.
pub fn diff(root: &Path, rev: &str, json: bool) -> Result<bool, String> {
    let now = public(root)?;
    let (worktree, project) = crate::bisect::Worktree::at(root, rev)?;
    let before = public(&project);
    drop(worktree);
    let before = before?;
    let item = |(module, _, name): &(String, String, String)| format!("{module}.{name}");
    let (mut removed, mut changed, mut added) = (Vec::new(), Vec::new(), Vec::new());
    for (key, old) in &before {
        match now.get(key) {
            None => removed.push(json!({ "name": item(key), "was": old.declaration })),
            // Another value of a default or of a constant changes what a
            // program does, and not whether it compiles.
            Some(new) if new.contract != old.contract => changed.push(json!({
                "name": item(key), "was": old.declaration, "is": new.declaration, "file": new.file, "line": new.line,
                "breaks": new.contract.breaks(&old.contract),
            })),
            Some(_) => {}
        }
    }
    for (key, new) in now.iter().filter(|(key, _)| !before.contains_key(key)) {
        added.push(json!({ "name": item(key), "is": new.declaration, "file": new.file, "line": new.line }));
    }
    let breaks = !removed.is_empty() || changed.iter().any(|one| one["breaks"] == true);
    if json {
        let report = json!({ "breaks": breaks, "removed": removed, "changed": changed, "added": added });
        crate::cli::print_json("api-diff", true, report);
        return Ok(breaks);
    }
    let text = |value: &Value, key: &str| value[key].as_str().unwrap_or_default().to_string();
    for gone in &removed {
        println!("removed {}\n    was {}", text(gone, "name"), text(gone, "was"));
    }
    for one in &changed {
        let still = if one["breaks"] == true { "" } else { ", and who uses it still compiles" };
        println!("changed {} at {}:{}{still}", text(one, "name"), text(one, "file"), one["line"]);
        println!("    was {}\n    is  {}", text(one, "was"), text(one, "is"));
    }
    for new in &added {
        println!("added {}", text(new, "name"));
    }
    if removed.is_empty() && changed.is_empty() && added.is_empty() {
        println!("the public API is as it was at {rev}");
    }
    Ok(breaks)
}
