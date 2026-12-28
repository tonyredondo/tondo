//! Links the modules of a package into one program (6.1–6.3, 7.5).
//!
//! Imports are checked here, and every reference to another module is
//! resolved: a declaration of a module other than the root is renamed after
//! its module path (`User` in `app.models` becomes `models.User`), as are
//! the paths that reach it (`models.User` through `import app.models`). The
//! root's declarations keep their bare names, which its own code alone sees:
//! another module's reference to one is spelled apart (`Root::spelling`), so
//! that no binding takes it. The checker then sees a single namespace, in
//! which those names display as written.

use crate::ast::*;
use crate::diag::Diagnostics;
use crate::source::{SourceFile, Span};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub struct ModuleSource {
    /// The module path, starting with the package name.
    pub path: Vec<String>,
    /// The package it belongs to; the root's is 0.
    pub package: usize,
    /// Its files, and whether each is the root file of the program.
    pub files: Vec<(Module, bool)>,
}

/// The names a module declares, and whether each is `pub`.
#[derive(Debug, Default)]
struct Declarations {
    /// Types, enums, aliases and traits.
    types: HashMap<String, bool>,
    /// Those of them that are traits.
    traits: HashSet<String>,
    /// Functions and newtype constructors.
    values: HashMap<String, bool>,
    /// Where each declaration starts, after its annotations, where `pub`
    /// goes.
    starts: HashMap<String, Span>,
}

impl Declarations {
    fn get(&self, name: &str) -> Option<bool> {
        self.types.get(name).or(self.values.get(name)).copied()
    }
}

/// Where a path appears, which decides the names its first segment may
/// refer to.
#[derive(Copy, Clone, PartialEq)]
enum Position {
    /// A single name in an expression: a value, never a type.
    Value,
    /// A type, or the first segment of a longer path.
    Any,
}

/// A package of the program: its name and its dependencies by alias, as
/// indices of packages.
pub struct PackageInfo {
    pub name: String,
    pub dependencies: HashMap<String, usize>,
    /// What only its tests may import (`[dev-dependencies]`).
    pub dev_dependencies: HashMap<String, usize>,
}

/// A name of the library as a trace and a message show it: `files.walk` for
/// the `std.files.walk` of a module that no program imports.
pub(crate) fn library_name(name: &str) -> &str {
    name.strip_prefix("std.").unwrap_or(name)
}

/// What the files of a package call it, whose name in the program may end in
/// `@2` to be told from another: `import json.lines` in `json@2`.
pub(crate) fn own_name(package: &str) -> &str {
    package.split('@').next().unwrap_or(package)
}

/// The package and the path of the module that a file of `package` writes as
/// `path`. The first name is its package's, or the one its `tondo.toml` gives
/// a dependency, and the module may have another in the program. Which of them
/// the file may import, the linker says.
pub(crate) fn written(packages: &[PackageInfo], package: usize, path: &[&str]) -> Option<(usize, Vec<String>)> {
    let (first, inner) = path.split_first()?;
    let own = &packages[package];
    let target = match *first == own_name(&own.name) {
        true => package,
        false => *own.dependencies.get(*first).or_else(|| own.dev_dependencies.get(*first))?,
    };
    Some((target, std::iter::once(packages[target].name.clone()).chain(inner.iter().map(|s| s.to_string())).collect()))
}

/// What a file of `package` writes to import the module that is `path` in the
/// program: `written` the other way. The path as it is, of the library or of a
/// package that this one does not declare.
pub(crate) fn spelled(packages: &[PackageInfo], package: usize, path: &str) -> String {
    let (first, inner) = path.split_once('.').map_or((path, None), |(first, inner)| (first, Some(inner)));
    let own = &packages[package];
    let named = |&(_, &of): &(&String, &usize)| packages[of].name == first;
    let name = match first == own.name {
        true => own_name(first),
        // Of two names for one, the first by the alphabet.
        false => {
            let names = own.dependencies.iter().chain(&own.dev_dependencies).filter(named).map(|(name, _)| name);
            names.min().map_or(first, String::as_str)
        }
    };
    inner.map_or(name.to_string(), |inner| format!("{name}.{inner}"))
}

/// What the first name of a path is in a file: a module that the file imports,
/// for a path with a name in it, a declaration of the file's own module, or
/// else what every file sees, as the prelude's. The linker asks it, and so does
/// the code derived before it links (`Seen`), so that both name the same.
enum First<M> {
    Imported(M),
    Own,
    Elsewhere,
}

fn first<M>(segments: &[Ident], imported: impl FnOnce(&str) -> Option<M>, own: impl FnOnce(&str) -> bool) -> First<M> {
    match segments {
        [alias, _, ..] if let Some(module) = imported(&alias.name) => First::Imported(module),
        [name, ..] if own(&name.name) => First::Own,
        _ => First::Elsewhere,
    }
}

/// What the files of a module name, before it is linked.
pub(crate) struct Seen<'a> {
    module: &'a ModuleSource,
    decls: Declarations,
}

impl<'a> Seen<'a> {
    pub(crate) fn new(module: &'a ModuleSource) -> Self {
        Self { module, decls: declarations(module) }
    }

    /// A type or a trait that `file` names, by the module that declares it as
    /// the file imports it: `std.serialization.Encode`, whatever name the file
    /// gives the import. One of the prelude is its name alone.
    pub(crate) fn whole(&self, file: &Module, segments: &[Ident]) -> Option<String> {
        let imported = |alias: &str| file.imports.iter().find(|i| i.alias_name() == alias).map(Import::path_text);
        let name = &segments.last()?.name;
        Some(match first(segments, imported, |name| self.decls.get(name).is_some()) {
            First::Imported(module) => format!("{module}.{name}"),
            First::Own => format!("{}.{name}", self.module.path.join(".")),
            First::Elsewhere => name.clone(),
        })
    }
}

/// Where each module is, for the code written from the declarations before
/// they are linked.
pub(crate) struct Places<'a> {
    packages: &'a [PackageInfo],
    modules: Vec<(usize, Vec<String>)>,
}

impl<'a> Places<'a> {
    pub(crate) fn new(modules: &[ModuleSource], packages: &'a [PackageInfo]) -> Self {
        Places { packages, modules: modules.iter().map(|m| (m.package, m.path.clone())).collect() }
    }

    /// The module that a file of `module` imports as `path`.
    pub(crate) fn imported(&self, module: usize, path: &[&str]) -> Option<usize> {
        let place = written(self.packages, self.modules[module].0, path)?;
        self.modules.iter().position(|module| *module == place)
    }
}

/// Merges the modules into one. Declarations record their module's
/// number, 0 for the root.
pub fn link(mut modules: Vec<ModuleSource>, root: usize, packages: &[PackageInfo], diags: &mut Diagnostics) -> Module {
    let first = modules.remove(root);
    modules.insert(0, first);
    let root = 0;
    let decls: Vec<Declarations> = modules.iter().map(declarations).collect();
    // The root package's modules are named after their path inside it, and
    // other packages' after their whole path, unless that is ambiguous.
    // Standard modules are named without `std`: `json.Value`. So a module of
    // the package called as one of them, `app.json`, has its whole path,
    // whether the program imports `std.json` or not: the checker asks for the
    // library's names in any program, and an import added to one that runs
    // must not rename its types. One that no program can import gives way
    // itself: `std.shapes.Shape`.
    let prefix = |module: &ModuleSource, whole: bool| match &module.path[..] {
        [package] => package.clone(),
        [_, rest @ ..] if packages[module.package].name == "std" && !crate::api::hidden(&rest.join(".")) => {
            rest.join(".")
        }
        [_, rest @ ..] if module.package == 0 && !whole && !crate::api::of_library(&rest.join(".")) => rest.join("."),
        path => path.join("."),
    };
    let mut prefixes: Vec<Option<String>> =
        modules.iter().enumerate().map(|(i, m)| (i != root).then(|| prefix(m, false))).collect();
    let mut distinct = HashSet::new();
    if !prefixes.iter().flatten().all(|p| distinct.insert(p.clone())) {
        prefixes = modules.iter().enumerate().map(|(i, m)| (i != root).then(|| prefix(m, true))).collect();
    }
    let by_path: HashMap<(usize, String), usize> =
        modules.iter().enumerate().map(|(i, m)| ((m.package, m.path.join(".")), i)).collect();
    let script = modules[root].files.iter().any(|(file, is_root)| *is_root && !file.statements.is_empty());

    // Each file's imports of this package's modules, by alias.
    let mut edges: Vec<Vec<(usize, Span)>> = vec![Vec::new(); modules.len()];
    let mut file_imports: Vec<Vec<HashMap<String, usize>>> = Vec::new();
    // And of the standard modules the compiler implements, by alias, each as
    // `Linker::hosted` spells it.
    let mut file_hosted: Vec<Vec<HashMap<String, String>>> = Vec::new();
    let mut std_imports: Vec<Import> = Vec::new();
    for (index, module) in modules.iter().enumerate() {
        let mut per_file = Vec::new();
        let mut hosted_per_file = Vec::new();
        for (file, _) in &module.files {
            let mut aliases = HashMap::new();
            let mut hosted = HashMap::new();
            let mut named = HashMap::new();
            for import in &file.imports {
                let path: Vec<&str> = import.path.iter().map(|i| i.name.as_str()).collect();
                let alias = import.alias.as_ref().unwrap_or(import.path.last().unwrap());
                if decls[index].get(&alias.name).is_some() {
                    let message = format!(
                        "the import `{}` would shadow a declaration of this module; import it `as` another name",
                        alias.name
                    );
                    diags.error("E1003", alias.span, message);
                }
                let package = &packages[module.package];
                // A module with `internal` in its path is its package's alone.
                if path[1..].contains(&"internal") && path[0] != own_name(&package.name) {
                    let message = format!(
                        "`{}` is internal to the package `{}`: only its own modules import it",
                        path.join("."),
                        path[0]
                    );
                    diags.error("E1008", import.span, message);
                    continue;
                }
                let written =
                    packages.iter().position(|p| p.name == "std").and_then(|std| by_path.get(&(std, path.join("."))));
                if let Some(&target) = written {
                    // A standard module written in Tondo.
                    import.named_once(&mut named, diags);
                    aliases.insert(alias.name.clone(), target);
                    edges[index].push((target, import.span));
                    continue;
                }
                if path == ["std", "testing"] && file.class == SourceClass::Production {
                    let message =
                        "`std.testing` is only for tests: import it in a `_test.to` file or a file under `tests/`";
                    diags.error("E2003", import.span, message);
                }
                if path[0] == "std" {
                    let name = format!("{}{MARK}{}{MARK}", alias.name, import.path_text());
                    if !std_imports.iter().any(|i| i.alias_name() == name) {
                        let alias = Some(Ident { name: name.clone(), span: alias.span });
                        std_imports.push(Import { alias, ..import.clone() });
                    }
                    import.named_once(&mut named, diags);
                    hosted.insert(alias.name.clone(), name);
                    continue;
                }
                // The first segment names this package or a dependency.
                let found = package.dependencies.get(path[0]).or_else(|| {
                    package.dev_dependencies.get(path[0]).filter(|_| file.class != SourceClass::Production)
                });
                let (target_package, inner) = match found {
                    _ if path[0] == own_name(&package.name) => (module.package, path[1..].to_vec()),
                    Some(&dependency) => (dependency, path[1..].to_vec()),
                    None if package.dev_dependencies.contains_key(path[0]) => {
                        let message = format!(
                            "`{}` is a dev-dependency, which only tests import: a `_test.to` file or a file under `tests/`; to use it in the program, declare it under `[dependencies]`",
                            path[0]
                        );
                        diags.error("E1008", import.span, message);
                        continue;
                    }
                    None => {
                        let mut names: Vec<String> = package.dependencies.keys().map(|k| format!("`{k}`")).collect();
                        names.sort();
                        let wanted = path.join(".");
                        let standard = format!("std.{wanted}");
                        let message = if crate::api::standard_modules().contains(&standard) {
                            format!(
                                "module `{wanted}` is not available: the standard one is `{standard}`, `import {standard}`"
                            )
                        } else {
                            let dependencies = match names.is_empty() {
                                true => String::new(),
                                false => format!(", or a dependency's: {}", names.join(", ")),
                            };
                            format!(
                                "module `{wanted}` is not available: an import starts with `std`, as `import std.console`, with this package's name, `{}`{dependencies}",
                                own_name(&package.name)
                            )
                        };
                        diags.error("E1008", import.span, message);
                        continue;
                    }
                };
                let full: Vec<&str> =
                    std::iter::once(packages[target_package].name.as_str()).chain(inner.iter().copied()).collect();
                let Some(&target) = by_path.get(&(target_package, full.join("."))) else {
                    let message = format!("the package `{}` has no module `{}`", path[0], path.join("."));
                    diags.error("E1008", import.span, message);
                    continue;
                };
                if target == index {
                    diags.error("E1006", import.span, "a module cannot import itself");
                    continue;
                }
                if target == root && script {
                    let message = "the root file is a script, so its module cannot be imported; move shared declarations to another module";
                    diags.error("E1801", import.span, message);
                    continue;
                }
                import.named_once(&mut named, diags);
                aliases.insert(alias.name.clone(), target);
                edges[index].push((target, import.span));
            }
            per_file.push(aliases);
            hosted_per_file.push(hosted);
        }
        file_imports.push(per_file);
        file_hosted.push(hosted_per_file);
    }
    report_cycles(&modules, &edges, diags);

    let module_paths = modules.iter().map(|m| m.path.clone()).collect();
    let paths: Vec<String> = modules.iter().map(|m| m.path.join(".")).collect();
    // How other modules' references to the root's declarations start: its path,
    // as they are written, `app.next`, and a mark. No module's names start so,
    // nor those of the library that the checker asks its tables for, whether
    // the program has them or not: `regex.Regex`, and a root called `regex`.
    let spelling = format!("{}{MARK}root{MARK}", paths[root]);
    let unpublished = |values: &HashMap<String, bool>| {
        let private =
            values.iter().filter(|&(_, public)| !public).map(|(name, _)| (name.clone(), decls[root].starts[name]));
        private.collect::<Vec<_>>()
    };
    let private = [&decls[root].types, &decls[root].values].into_iter().flat_map(unpublished).collect();
    let mut links = Links::new(&modules, &edges, packages, script);
    let mut merged = Module {
        imports: std_imports,
        module_paths,
        root: Root { spelling: spelling.clone(), private },
        ..Module::default()
    };
    for (index, module) in modules.into_iter().enumerate() {
        let package = own_name(&packages[module.package].name);
        // The names the module declares and imports share its scope.
        let files = module.files.iter().map(|(file, _)| file);
        let names: Vec<&Ident> = files
            .flat_map(|file| {
                let aliases = file.imports.iter().map(|i| i.alias.as_ref().unwrap_or(i.path.last().unwrap()));
                aliases.chain(file.items.iter().filter_map(declared_name))
            })
            .collect();
        confusables(&names, diags);
        let mut outer: HashMap<String, Vec<(String, String)>> = HashMap::new();
        for name in &names {
            let skeleton = skeleton(&name.name);
            outer.entry(skeleton.clone()).or_default().push((skeleton, name.name.clone()));
        }
        let imported = file_imports[index].iter().zip(&file_hosted[index]);
        for ((file, is_root), (imports, hosted)) in module.files.into_iter().zip(imported) {
            let class = file.class;
            let mut linker = Linker {
                module: index,
                class,
                conventions: !file.bound,
                implementing: false,
                written: None,
                imports,
                hosted,
                decls: &decls,
                prefixes: &prefixes,
                root: &spelling,
                paths: &paths,
                used: HashSet::new(),
                commands: false,
                outer: &outer,
                bindings: &mut links.bindings,
                visible: Visible::default(),
                templates: file.templates.iter().cloned().collect(),
                diags,
            };
            if let Some(shebang) = file.shebang.filter(|_| !is_root || file.statements.is_empty()) {
                let message = "only a root script, whose code is at the top level, starts with `#!`: remove this line";
                linker.diags.error("E1805", shebang, message);
            }
            let Module { items, statements, imports: written, malformed, .. } = file;
            for mut item in items {
                linker.item(&mut item);
                merged.items.push(item);
            }
            if is_root {
                let mut statements = statements;
                statements.iter_mut().for_each(|s| linker.stmt(s));
                merged.statements = statements;
            } else if let Some(first) = statements.first() {
                let message = "top-level statements belong in the root file of the program; move them into a function";
                linker.diags.error("E1804", first.span, message);
            }
            // The names of this package's modules.
            for import in written.iter().filter(|i| i.path[0].name == package) {
                import.path[1..].iter().for_each(|segment| linker.convention(segment, Case::Camel));
            }
            // An import that is an error, one that names no module, is not
            // also unused.
            let standard = crate::api::standard_modules();
            let failed = |import: &crate::ast::Import| {
                let named = import.path.iter().map(|segment| segment.name.as_str()).collect::<Vec<_>>().join(".");
                let unknown = matches!(import.path.as_slice(), [std, rest @ ..] if std.name == "std"
                    && rest.first().is_some_and(|first| first.name != "internal")
                    && !standard.contains(&named));
                unknown
                    || linker
                        .diags
                        .list
                        .iter()
                        .any(|d| d.severity == crate::diag::Severity::Error && d.span == Some(import.span))
            };
            // A command, `$( )`, uses `std.process`, which runs it.
            let runs = |i: &crate::ast::Import| {
                linker.commands
                    && matches!(i.path.as_slice(), [std, process] if std.name == "std" && process.name == "process")
            };
            let unused: Vec<&crate::ast::Import> = written
                .iter()
                .filter(|i| !malformed && !linker.used.contains(i.alias_name()) && !runs(i) && !failed(i))
                .collect();
            for import in unused {
                let message = format!("`{}` is imported but never used: remove the import", import.alias_name());
                linker.diags.warning("W1001", import.span, message);
                if import.line != import.span {
                    linker.diags.fix("remove the import", true, vec![(import.line, String::new())]);
                }
            }
        }
    }
    links.declared = decls;
    merged.links = Arc::new(links);
    merged
}

/// Starts and ends what sets a name apart from another that a program writes
/// the same: the root's `app.next`, and `time` in two files that import two
/// modules by it. The tables of the checker have it, and nothing it says or
/// gives (`shown`).
const MARK: char = '\0';

/// The alias and the path of a name that `Linker::hosted` spells.
pub(crate) fn marked(name: &str) -> Option<(&str, &str)> {
    let (alias, path) = name.split_once(MARK)?;
    Some((alias, path.strip_suffix(MARK)?))
}

/// A name as the compiler shows it, `models.User`, with the module that
/// declares it, which says what a file writes for it (`Links::written`):
/// `MARK path bare MARK shown MARK MARK`. No path is of what no file writes.
pub(crate) fn placed(path: &str, shown: &str) -> String {
    let (prefix, bare) = shown.rsplit_once('.').unwrap_or(("", shown));
    match path.starts_with("std.") {
        // The prelude's.
        true if prefix.is_empty() => shown.to_string(),
        // A module of the library may be written in another that nobody
        // imports: `time.DateTime`.
        true => format!("{MARK}std.{prefix} {bare}{MARK}{shown}{MARK}{MARK}"),
        false => format!("{MARK}{path} {bare}{MARK}{shown}{MARK}{MARK}"),
    }
}

/// `text` as a person reads it.
pub(crate) fn shown(text: &str) -> String {
    text.split(MARK).step_by(2).collect()
}

/// `text` with each name by the module that declares it, as
/// `app.models.User`, whatever the compiler shows for it, and those names.
pub(crate) fn identified(text: &str) -> (String, Vec<String>) {
    let (mut written, mut names) = (String::new(), Vec::new());
    // Between the marks: what is written, a path and a name, what is shown,
    // and nothing.
    for (at, piece) in text.split(MARK).enumerate() {
        match at % 4 {
            0 => written.push_str(piece),
            1 => {
                names.push(piece.replace(' ', "."));
                written.push_str(names.last().unwrap());
            }
            _ => {}
        }
    }
    (written, names)
}

/// Who may import whom, for what the compiler writes into a file: a name of
/// another module goes there as that file writes it, with the import it lacks.
#[derive(Debug, Default)]
pub struct Links {
    /// Each module's path, after its package's own name, and its package.
    modules: Vec<(String, usize)>,
    /// The modules each one imports.
    imports: Vec<Vec<usize>>,
    /// What the modules of each package call the packages they may import, and
    /// whether only its tests may.
    names: Vec<HashMap<usize, (String, bool)>>,
    /// The package of the files under `tests/`, `app_tests`, if there are.
    tests: Option<String>,
    /// Whether the root is a script, which no module imports.
    script: bool,
    /// What each module declares.
    declared: Vec<Declarations>,
    /// Where each name is bound in a body.
    bindings: HashMap<String, Vec<u32>>,
}

impl Links {
    fn new(modules: &[ModuleSource], edges: &[Vec<(usize, Span)>], packages: &[PackageInfo], script: bool) -> Links {
        let names = packages.iter().enumerate().map(|(index, package)| {
            // Of two names for one, the first by the alphabet.
            let called = |of: &HashMap<String, usize>, tests: bool| {
                let mut called: Vec<_> = of.iter().map(|(name, &of)| (of, (name.clone(), tests))).collect();
                called.sort_by(|(_, a), (_, b)| b.cmp(a));
                called
            };
            let (dev, all) = (called(&package.dev_dependencies, true), called(&package.dependencies, false));
            dev.into_iter().chain(all).chain([(index, (own_name(&package.name).to_string(), false))]).collect()
        });
        let integration = |m: &&ModuleSource| m.files.iter().any(|(file, _)| file.class == SourceClass::Integration);
        Links {
            tests: modules.iter().find(integration).map(|m| m.path[0].clone()),
            modules: modules.iter().map(|m| (m.path.join("."), m.package)).collect(),
            imports: edges.iter().map(|edges| edges.iter().map(|&(target, _)| target).collect()).collect(),
            names: names.collect(),
            script,
            ..Links::default()
        }
    }

    /// The path of a file's module: one under `tests/` has its package's name
    /// too, `app_tests.start`, so that `tests/app.to` is not the root.
    fn module_of(&self, file: &SourceFile) -> String {
        match &self.tests {
            Some(tests) if !file.own && !file.dependency && file.logical.starts_with("tests/") => {
                format!("{tests}.{}", file.module)
            }
            _ => file.module.clone(),
        }
    }

    /// What a file writes to import the module at `path`, and whether it can;
    /// none where its package does not know the module's.
    pub fn import_of(&self, file: &SourceFile, path: &str) -> Option<(String, Reach)> {
        if path.starts_with("std.") {
            return Some((path.to_string(), Reach::Import));
        }
        let own = self.module_of(file);
        let here = self.modules.iter().position(|(module, _)| *module == own)?;
        let package = self.modules[here].1;
        // Two packages may have one name, and then a module's own comes first.
        let named = |index: &usize| self.modules[*index].0 == path;
        let found: Vec<usize> = (0..self.modules.len()).filter(named).collect();
        let to = *found.iter().find(|&&index| self.modules[index].1 == package).or(found.first())?;
        let (name, tests) = self.names[package].get(&self.modules[to].1)?;
        let inside = path.split_once('.').map(|(_, rest)| rest);
        let internal = inside.is_some_and(|rest| rest.split('.').any(|part| part == "internal"));
        if *tests && (file.own || file.dependency) || internal && self.modules[to].1 != package {
            return None;
        }
        let written = inside.map_or(name.clone(), |rest| format!("{name}.{rest}"));
        let reach = match self.script && to == 0 {
            true => Reach::Script,
            false if self.uses(to, here) => Reach::Cycle,
            false => Reach::Import,
        };
        Some((written, reach))
    }

    /// Whether a module imports another, itself or through what it imports.
    fn uses(&self, module: usize, other: usize) -> bool {
        self.reached(module).contains(&other)
    }

    /// A module, and what it imports itself or through what it imports.
    fn reached(&self, module: usize) -> HashSet<usize> {
        let mut seen = HashSet::from([module]);
        let mut left = vec![module];
        while let Some(module) = left.pop() {
            left.extend(self.imports[module].iter().copied().filter(|&target| seen.insert(target)));
        }
        seen
    }

    /// The modules whose values may meet those of one of `others`, as some
    /// module imports both, or is one of the two.
    pub fn meeting(&self, others: &HashSet<usize>) -> HashSet<usize> {
        let reached = (0..self.imports.len()).map(|module| self.reached(module));
        reached.filter(|reached| !reached.is_disjoint(others)).flatten().collect()
    }

    /// `whole`, a type, a bound or a pattern whose names say where they are
    /// declared (`placed`), as `file` writes it: by the name of its import
    /// there, and alone in its own module. With it, what to import that the
    /// file does not, `app.time as appTime` where it calls another module so.
    /// None if it cannot be written there. Whatever writes a name into a file
    /// takes it from here.
    pub fn written(&self, file: &SourceFile, whole: &str) -> Option<(String, Vec<String>)> {
        let mut lacking = Vec::new();
        let written = self.write(file, whole, &mut lacking)?;
        Some((written, lacking))
    }

    /// The same of one of several that go into the file together.
    pub fn write(&self, file: &SourceFile, whole: &str, lacking: &mut Vec<String>) -> Option<String> {
        let own = self.module_of(file);
        let mut pieces = whole.split(MARK);
        let mut written = pieces.next()?.to_string();
        while let Some(placed) = pieces.next() {
            let (path, bare) = placed.split_once(' ')?;
            if path != own {
                written.push_str(&self.module_in(file, path, lacking)?);
                written.push('.');
            }
            written.push_str(bare);
            // Past what is shown and the mark after it.
            written.push_str(pieces.nth(2)?);
        }
        Some(written)
    }

    /// The name `file` has for the module at `path`, or takes with an import,
    /// which goes in `lacking`.
    pub fn module_in(&self, file: &SourceFile, path: &str, lacking: &mut Vec<String>) -> Option<String> {
        if path.is_empty() {
            return None;
        }
        let (import, reach) = self.import_of(file, path)?;
        (file.imports(&import) || reach == Reach::Import).then(|| self.called(file, &import, lacking))
    }

    /// Whether no import of `file` may give `name`: its module declares it, or
    /// the file binds it (7.4).
    pub fn taken(&self, file: &SourceFile, name: &str) -> bool {
        let own = self.module_of(file);
        let here = self.modules.iter().position(|(module, _)| *module == own);
        let text = file.base..=file.base + file.text.len() as u32;
        here.and_then(|here| self.declared.get(here)).is_some_and(|declared| declared.get(name).is_some())
            || self.bindings.get(name).is_some_and(|bound| bound.iter().any(|at| text.contains(at)))
    }

    /// The name `file` has for the module it imports as `import`, or takes
    /// with a line that goes in `lacking`: another than its own where that is
    /// taken, `stdFs` for `std.fs` and `appRoot` for `app`.
    pub fn called(&self, file: &SourceFile, import: &str, lacking: &mut Vec<String>) -> String {
        if file.imports(import) {
            return file.imported_as(import);
        }
        let called = |line: &String| line.rsplit([' ', '.']).next().unwrap_or_default().to_string();
        if let Some(line) = lacking.iter().find(|line| line.split(' ').next() == Some(import)) {
            return called(line);
        }
        let imports = crate::source::imports(&file.text);
        let free = |name: &String| {
            !imports.iter().any(|import| import.name == name)
                && !lacking.iter().any(|line| called(line) == *name)
                && !self.taken(file, name)
        };
        let short = import.rsplit('.').next().unwrap_or(import).to_string();
        if free(&short) {
            lacking.push(import.to_string());
            return short;
        }
        let first = import.split('.').next().unwrap_or(import);
        let mut last = if first == short { "root".chars() } else { short.chars() };
        let alias = format!("{first}{}{}", last.next().unwrap_or_default().to_uppercase(), last.as_str());
        let numbered = (2..).map(|n| format!("{alias}{n}"));
        let alias = std::iter::once(alias.clone()).chain(numbered).find(free).unwrap_or_default();
        lacking.push(format!("{import} as {alias}"));
        alias
    }
}

/// The name of a `pub` declaration.
pub(crate) fn public_name(item: &Item) -> Option<&Ident> {
    match item {
        Item::Fn(f) if f.public => Some(&f.name),
        Item::Type(t) if t.public => Some(&t.name),
        Item::Alias(a) if a.public => Some(&a.name),
        Item::Const(c) if c.public => Some(&c.name),
        Item::Enum(e) if e.public => Some(&e.name),
        Item::Trait(t) if t.public => Some(&t.name),
        _ => None,
    }
}

fn declarations(module: &ModuleSource) -> Declarations {
    let mut decls = Declarations::default();
    for (file, _) in &module.files {
        for item in &file.items {
            match item {
                Item::Fn(f) if f.owner.is_none() => {
                    decls.values.insert(f.name.name.clone(), f.public);
                    decls.starts.insert(f.name.name.clone(), f.span);
                }
                Item::Type(t) => {
                    decls.types.insert(t.name.name.clone(), t.public);
                    decls.starts.insert(t.name.name.clone(), t.span);
                    if let TypeBody::Newtype(_) = t.body {
                        decls.values.insert(t.name.name.clone(), t.public);
                    }
                }
                Item::Enum(e) => {
                    decls.types.insert(e.name.name.clone(), e.public);
                    decls.starts.insert(e.name.name.clone(), e.span);
                }
                Item::Alias(a) => {
                    decls.types.insert(a.name.name.clone(), a.public);
                    decls.starts.insert(a.name.name.clone(), a.span);
                }
                Item::Const(c) if c.owner.is_none() => {
                    decls.values.insert(c.name.name.clone(), c.public);
                    decls.starts.insert(c.name.name.clone(), c.span);
                }
                // A type's constant is named through the type.
                Item::Const(_) => {}
                Item::Trait(t) => {
                    decls.traits.insert(t.name.name.clone());
                    decls.types.insert(t.name.name.clone(), t.public);
                    decls.starts.insert(t.name.name.clone(), t.span);
                }
                Item::Fn(_) | Item::Impl(_) | Item::Test(_) | Item::Derive(_) => {}
            }
        }
    }
    decls
}

/// Reports each import cycle once, from the import that closes it.
fn report_cycles(modules: &[ModuleSource], edges: &[Vec<(usize, Span)>], diags: &mut Diagnostics) {
    // 0: unvisited, 1: on the current path, 2: done.
    let mut state = vec![0u8; modules.len()];
    let mut path: Vec<usize> = Vec::new();
    fn visit(
        node: usize,
        modules: &[ModuleSource],
        edges: &[Vec<(usize, Span)>],
        state: &mut [u8],
        path: &mut Vec<usize>,
        diags: &mut Diagnostics,
    ) {
        state[node] = 1;
        path.push(node);
        for &(next, span) in &edges[node] {
            match state[next] {
                0 => visit(next, modules, edges, state, path, diags),
                1 => {
                    let start = path.iter().position(|&n| n == next).unwrap();
                    let cycle: Vec<String> = path[start..]
                        .iter()
                        .chain([&next])
                        .map(|&n| format!("`{}`", modules[n].path.join(".")))
                        .collect();
                    let message = format!(
                        "modules cannot import each other in a cycle: {} imports {}",
                        cycle[0],
                        cycle[1..].join(", which imports ")
                    );
                    diags.error("E1006", span, message);
                }
                _ => {}
            }
        }
        path.pop();
        state[node] = 2;
    }
    for node in 0..modules.len() {
        if state[node] == 0 {
            visit(node, modules, edges, &mut state, &mut path, diags);
        }
    }
}

impl Import {
    pub(crate) fn alias_name(&self) -> &str {
        &self.alias.as_ref().unwrap_or(self.path.last().unwrap()).name
    }

    /// Reports the import when another of its file, in `named`, has its name:
    /// of the same module, this line says nothing more and goes.
    fn named_once(&self, named: &mut HashMap<String, String>, diags: &mut Diagnostics) {
        let alias = self.alias.as_ref().unwrap_or(self.path.last().unwrap());
        let path = self.path_text();
        let Some(first) = named.insert(alias.name.clone(), path.clone()) else { return };
        if first != path {
            let message = format!(
                "`{}` is imported twice in this file, as `{first}` and as `{path}`: import one of them `as` another name",
                alias.name
            );
            return diags.error("E1002", alias.span, message);
        }
        diags.error("E1002", alias.span, format!("`{}` is imported twice in this file: remove this line", alias.name));
        diags.fix("remove the second import", true, vec![(self.line, String::new())]);
    }

    fn path_text(&self) -> String {
        self.path.iter().map(|i| i.name.as_str()).collect::<Vec<_>>().join(".")
    }
}

/// The name a declaration gives the module's scope.
fn declared_name(item: &Item) -> Option<&Ident> {
    match item {
        Item::Fn(f) if f.owner.is_none() => Some(&f.name),
        Item::Type(t) => Some(&t.name),
        Item::Alias(a) => Some(&a.name),
        Item::Const(c) if c.owner.is_none() => Some(&c.name),
        Item::Enum(e) => Some(&e.name),
        Item::Trait(t) => Some(&t.name),
        Item::Fn(_) | Item::Const(_) | Item::Impl(_) | Item::Test(_) | Item::Derive(_) => None,
    }
}

/// The confusable skeleton of a name (UTS #39, 5.4).
fn skeleton(name: &str) -> String {
    unicode_security::skeleton(name).collect()
}

/// The warning for `name` when it looks the same as a name of `seen`: they
/// have the same skeleton, and one of them is not ASCII, as in `pаth` with a
/// Cyrillic `а`. Two ASCII names are told apart, as `modern` and `modem`.
fn confusable<'a>(
    mut seen: impl Iterator<Item = &'a (String, String)>,
    skeleton: &str,
    name: &Ident,
) -> Option<String> {
    let (_, other) =
        seen.find(|(s, other)| s == skeleton && *other != name.name && !(other.is_ascii() && name.name.is_ascii()))?;
    let unusual = if name.name.is_ascii() { other } else { &name.name };
    let points: Vec<String> =
        unusual.chars().filter(|c| !c.is_ascii()).map(|c| format!("U+{:04X}", c as u32)).collect();
    Some(format!(
        "`{}` looks the same as `{other}` in this scope (`{unusual}` has {}): rename one of them",
        name.name,
        points.join(", ")
    ))
}

/// The bindings visible where the linker is, by their skeleton, and the
/// skeletons in the order they came into view, so that a scope lets go of
/// its own and finding the alike takes no search.
#[derive(Default)]
struct Visible {
    order: Vec<String>,
    by_skeleton: HashMap<String, Vec<(String, String)>>,
}

impl Visible {
    fn len(&self) -> usize {
        self.order.len()
    }

    fn push(&mut self, skeleton: String, name: String) {
        self.order.push(skeleton.clone());
        self.by_skeleton.entry(skeleton.clone()).or_default().push((skeleton, name));
    }

    fn truncate(&mut self, len: usize) {
        while self.order.len() > len {
            let skeleton = self.order.pop().unwrap_or_default();
            if let Some(alike) = self.by_skeleton.get_mut(&skeleton) {
                alike.pop();
            }
        }
    }

    fn alike(&self, skeleton: &str) -> impl Iterator<Item = &(String, String)> {
        self.by_skeleton.get(skeleton).into_iter().flatten()
    }
}

/// Warns of each name of `names` that looks the same as an earlier one.
fn confusables(names: &[&Ident], diags: &mut Diagnostics) {
    // The names seen, by their skeleton.
    let mut seen: HashMap<String, Vec<(String, String)>> = HashMap::new();
    for name in names {
        let skeleton = skeleton(&name.name);
        let alike = seen.entry(skeleton.clone()).or_default();
        if let Some(warning) = confusable(alike.iter(), &skeleton, name) {
            diags.warning("W1005", name.span, warning);
        }
        alike.push((skeleton, name.name.clone()));
    }
}

#[derive(Copy, Clone)]
enum Case {
    Pascal,
    Camel,
}

/// `name` in `case`, its acronyms written as words: `HttpClient` for
/// `HTTPClient` or `http_client`. Leading and trailing underscores stay.
fn conventional(name: &str, case: Case) -> String {
    let core = name.trim_matches('_');
    if core.is_empty() {
        return name.to_string();
    }
    let chars: Vec<char> = core.chars().collect();
    let mut words: Vec<String> = Vec::new();
    let mut word = String::new();
    for (i, &c) in chars.iter().enumerate() {
        let previous = i.checked_sub(1).map(|i| chars[i]);
        let next = chars.get(i + 1);
        // A word starts after `_`, at a capital after a lowercase letter or
        // a digit, and at the last capital of an acronym before a word.
        let starts = c.is_uppercase()
            && previous.is_some_and(|p| {
                p.is_lowercase() || p.is_ascii_digit() || (p.is_uppercase() && next.is_some_and(|n| n.is_lowercase()))
            });
        if c == '_' || starts {
            words.extend((!word.is_empty()).then(|| std::mem::take(&mut word)));
        }
        if c != '_' {
            word.push(c);
        }
    }
    words.push(word);
    let mut out = String::from(&name[..name.len() - name.trim_start_matches('_').len()]);
    for (index, word) in words.iter().enumerate() {
        let lower = word.to_lowercase();
        match (index, case) {
            (0, Case::Camel) => out.push_str(&lower),
            _ => {
                let mut chars = lower.chars();
                out.extend(chars.next().map(|c| c.to_uppercase().collect::<String>()));
                out.push_str(chars.as_str());
            }
        }
    }
    out.push_str(&name[name.trim_end_matches('_').len()..]);
    out
}

struct Linker<'a> {
    module: usize,
    /// The class of the file being linked.
    class: SourceClass,
    /// Whether its names follow the conventions of 5.4, unless it keeps
    /// those of C.
    conventions: bool,
    /// Whether the function being linked is a method of an `impl`, whose
    /// name is its trait's, which the trait's declaration answers for.
    implementing: bool,
    /// The parameters of the function being linked, when the compiler wrote
    /// it: each may take the name of a declaration of the module, and in the
    /// function its name is the parameter (7.4).
    written: Option<Vec<String>>,
    /// This file's imports of the package's modules.
    imports: &'a HashMap<String, usize>,
    /// This file's imports of the standard modules the compiler implements,
    /// each with the name it has in the checker's tables: an import is the
    /// file's (6.2), and another file may give its alias to another module.
    hosted: &'a HashMap<String, String>,
    decls: &'a [Declarations],
    /// What declarations of each module are renamed after; the root's keep
    /// their names.
    prefixes: &'a [Option<String>],
    /// What other modules' references to the root's declarations start with.
    root: &'a str,
    /// The path of each module.
    paths: &'a [String],
    /// The first segments of the file's paths, which its imports must name.
    used: HashSet<String>,
    /// Whether the file writes a command, `$( )`, which `std.process` runs.
    commands: bool,
    /// The names of the module's scope, and the bindings visible where the
    /// linker is, with their skeletons.
    /// The names of the module, by their skeleton.
    outer: &'a HashMap<String, Vec<(String, String)>>,
    /// Where each name is bound (`Links::bindings`).
    bindings: &'a mut HashMap<String, Vec<u32>>,
    visible: Visible,
    /// The code of the file's compiled templates, by where their text is.
    templates: HashMap<u32, Expr>,
    diags: &'a mut Diagnostics,
}

/// What sets apart a type of the root module that takes a prelude's name.
pub(crate) const OWN_PREFIX: &str = "root.";

/// How code the compiler writes names a type or a trait of the prelude that
/// the module's own may hide, `__prelude.Command`: a path no program's code
/// resolves.
pub(crate) const PRELUDE: &str = "__prelude";

impl Linker<'_> {
    fn renamed(&self, module: usize, name: &str) -> String {
        match &self.prefixes[module] {
            Some(prefix) => format!("{prefix}.{name}"),
            // The root's names keep their spelling, but for those that would
            // be the prelude's, which the rest of the program goes on seeing.
            // A trait may not be called so: the checker says it.
            None => {
                let decls = &self.decls[module];
                let own = crate::check::OWN_NAMES.contains(&name) && decls.types.contains_key(name)
                    || crate::check::NAMED_TRAITS.contains(&name) && decls.traits.contains(name);
                if own { format!("{OWN_PREFIX}{name}") } else { name.to_string() }
            }
        }
    }

    /// A local binding, which must not take the name of a module the file
    /// imports, nor of a value its module declares. The checker reports the
    /// second in the root module, whose names keep their spelling; elsewhere
    /// they are renamed by now.
    fn binding(&mut self, name: &Ident) {
        self.bound(name);
        if name.name == "self" {
            return;
        }
        let imported = self.hosted.contains_key(&name.name) || self.imports.contains_key(&name.name);
        let declared = || self.decls[self.module].values.contains_key(&name.name);
        if imported || self.prefixes[self.module].is_some() && declared() {
            let other = if imported { ", or import the module `as` another name" } else { "" };
            let message = format!(
                "`{}` would shadow a visible binding with the same name: choose another name{other}",
                name.name
            );
            self.diags.error("E1003", name.span, message);
        }
    }

    /// A binding's name, which follows the conventions and is not confused
    /// with another visible one.
    fn bound(&mut self, name: &Ident) {
        self.convention(name, Case::Camel);
        if name.name != "_" {
            let skeleton = skeleton(&name.name);
            let seen = self.outer.get(&skeleton).into_iter().flatten().chain(self.visible.alike(&skeleton));
            if let Some(warning) = confusable(seen, &skeleton, name) {
                self.diags.warning("W1005", name.span, warning);
            }
            self.visible.push(skeleton, name.name.clone());
            self.bindings.entry(name.name.clone()).or_default().push(name.span.start);
        }
    }

    /// Warns of a name that does not follow 5.4 (`W1004`), giving the one
    /// that does.
    fn convention(&mut self, name: &Ident, case: Case) {
        let conventional = conventional(&name.name, case);
        if self.conventions && conventional != name.name {
            let kind = match case {
                Case::Pascal => "types, traits, variants and constants are `PascalCase`",
                Case::Camel => "functions, fields, bindings and modules are `camelCase`",
            };
            let message = format!("`{}` should be `{conventional}`: {kind}, with acronyms written as words", name.name);
            self.diags.warning("W1004", name.span, message);
        }
    }

    /// The program's annotations (27.13): their types' paths and their
    /// arguments.
    fn uses(&mut self, uses: &mut [AnnotationUse]) {
        for annotation in uses {
            self.path(&mut annotation.path, Position::Any);
            annotation.args.iter_mut().for_each(|arg| self.expr(&mut arg.value));
        }
    }

    /// Renames a declaration of this module.
    fn declared(&self, name: &mut Ident) {
        name.name = self.renamed(self.module, &name.name);
    }

    /// Resolves the module part of a path: `alias.Name` through an import,
    /// or a name this module declares.
    fn path(&mut self, segments: &mut Vec<Ident>, position: Position) {
        if let Some(first) = segments.first() {
            self.used.insert(first.name.clone());
        }
        let decls = &self.decls[self.module];
        let own = |name: &str| match position {
            Position::Value => decls.values.contains_key(name),
            Position::Any => decls.get(name).is_some(),
        };
        let seen = first(segments, |alias| self.imports.get(alias).copied(), own);
        if let First::Imported(target) = seen {
            let (alias, name) = (&segments[0], &segments[1]);
            let module = &self.paths[target];
            match self.decls[target].get(&name.name) {
                None => {
                    let declared = &self.decls[target];
                    let public = declared.types.iter().chain(&declared.values).filter(|(_, public)| **public);
                    // The standard module by the name of this one.
                    let last = module.rsplit('.').next().unwrap_or(module);
                    let standard = format!("std.{last}");
                    let has = |api: String| crate::api::declared(&api, &name.name).is_some();
                    let meant = standard != *module && crate::api::standard(&standard).is_some_and(has);
                    match crate::check::closest(&name.name, public.map(|(n, _)| n.as_str())) {
                        _ if meant => {
                            let (first, rest) = last.split_at(1);
                            let other = format!("std{}{rest}", first.to_uppercase());
                            let message = format!(
                                "module `{module}` declares no `{0}`, and `{standard}` does: write `{other}.{0}`, \
                                 with `import {standard} as {other}`",
                                name.name
                            );
                            self.diags.error("E1001", name.span, message);
                        }
                        Some(near) => {
                            let message =
                                format!("module `{module}` declares no `{}`; did you mean `{near}`?", name.name);
                            let edit = vec![(name.span, near.to_string())];
                            self.diags.error("E1001", name.span, message);
                            self.diags.fix(format!("write `{near}`"), false, edit);
                        }
                        None => {
                            let message = format!(
                                "module `{module}` declares no `{}`: `tondo api {module}` shows what it declares",
                                name.name
                            );
                            self.diags.error("E1001", name.span, message);
                        }
                    }
                }
                Some(false) => {
                    let message =
                        format!("`{}` is private to module `{module}`; declare it `pub` to use it here", name.name);
                    self.diags.error("E1501", name.span, message);
                    // A decision: it changes what the module offers.
                    if let Some(start) = self.decls[target].starts.get(&name.name) {
                        let at = Span::new(start.start, start.start);
                        self.diags.fix(format!("declare `{}` `pub`", name.name), false, vec![(at, "pub ".into())]);
                    }
                }
                Some(true) => {}
            }
            let named = match self.prefixes[target] {
                Some(_) => self.renamed(target, &name.name),
                None => format!("{}.{}", self.root, name.name),
            };
            let joined = Ident { name: named, span: alias.span.to(name.span) };
            segments.splice(0..2, [joined]);
            return;
        }
        let Some(first) = segments.first_mut() else { return };
        if let First::Own = seen {
            first.name = self.renamed(self.module, &first.name);
        } else if let Some(hosted) = self.hosted.get(&first.name) {
            first.name.clone_from(hosted);
        }
    }

    fn item(&mut self, item: &mut Item) {
        let module = self.module as u32;
        if self.class != SourceClass::Production
            && let Some(name) = public_name(item)
        {
            let message = format!("a test file cannot export `{}`: remove `pub`", name.name);
            self.diags.error("E2003", name.span, message);
        }
        match item {
            Item::Fn(f) => self.function(f, true),
            Item::Type(t) => {
                t.module = module;
                if let TypeBody::Record(fields) = &t.body {
                    confusables(&fields.iter().map(|f| &f.name).collect::<Vec<_>>(), self.diags);
                }
                if !t.foreign {
                    self.convention(&t.name, Case::Pascal);
                    if let TypeBody::Record(fields) = &t.body {
                        fields.iter().for_each(|f| self.convention(&f.name, Case::Camel));
                    }
                }
                self.declared(&mut t.name);
                self.generics(&mut t.generics);
                self.uses(&mut t.uses);
                match &mut t.body {
                    TypeBody::Record(fields) => fields.iter_mut().for_each(|f| {
                        self.uses(&mut f.uses);
                        self.ty(&mut f.ty);
                        if let Some(default) = &mut f.default {
                            self.expr(default);
                        }
                    }),
                    TypeBody::Newtype(inner) => self.ty(inner),
                    TypeBody::Opaque => {}
                }
            }
            Item::Alias(a) => {
                a.module = module;
                self.convention(&a.name, Case::Pascal);
                self.declared(&mut a.name);
                self.ty(&mut a.target);
            }
            Item::Const(c) => {
                c.module = module;
                self.convention(&c.name, Case::Pascal);
                match &mut c.owner {
                    Some(owner) => self.owner(owner),
                    None => self.declared(&mut c.name),
                }
                if let Some(ty) = &mut c.ty {
                    self.ty(ty);
                }
                self.expr(&mut c.value);
            }
            Item::Enum(e) => {
                e.module = module;
                self.convention(&e.name, Case::Pascal);
                confusables(&e.variants.iter().map(|v| &v.name).collect::<Vec<_>>(), self.diags);
                self.declared(&mut e.name);
                self.generics(&mut e.generics);
                self.uses(&mut e.uses);
                for variant in &mut e.variants {
                    self.convention(&variant.name, Case::Pascal);
                    self.uses(&mut variant.uses);
                    if let VariantPayload::Record(fields) = &variant.payload {
                        fields.iter().for_each(|f| self.convention(&f.name, Case::Camel));
                    }
                    match &mut variant.payload {
                        VariantPayload::Unit => {}
                        VariantPayload::Tuple(types) => types.iter_mut().for_each(|t| self.ty(t)),
                        VariantPayload::Record(fields) => fields.iter_mut().for_each(|f| {
                            self.uses(&mut f.uses);
                            self.ty(&mut f.ty);
                        }),
                    }
                }
            }
            Item::Trait(t) => {
                t.module = module;
                self.uses(&mut t.uses);
                self.convention(&t.name, Case::Pascal);
                self.declared(&mut t.name);
                self.generics(&mut t.generics);
                t.requires.iter_mut().for_each(|r| self.ty(r));
                t.methods.iter_mut().for_each(|m| self.function(m, false));
            }
            Item::Impl(i) => {
                i.module = module;
                // One the compiler writes may name what the prelude has.
                let header = i.methods.iter().any(|f| f.written).then(Vec::new);
                let written = std::mem::replace(&mut self.written, header);
                self.generics(&mut i.generics);
                self.ty(&mut i.trait_ref);
                self.ty(&mut i.target);
                self.written = written;
                for method in &mut i.methods {
                    self.implementing = true;
                    self.function(method, false);
                }
            }
            Item::Test(node) => self.test_node(node),
            // Expanded into implementations before modules are linked.
            Item::Derive(_) => {}
        }
    }

    /// A test or a suite: the module and class it belongs to, and the
    /// paths in its body; its members see the suite's setup bindings.
    fn test_node(&mut self, node: &mut TestNode) {
        match node {
            TestNode::Test(t) => {
                (t.module, t.class) = (self.module as u32, self.class);
                self.block(&mut t.body);
            }
            TestNode::Suite(s) => {
                (s.module, s.class) = (self.module as u32, self.class);
                self.scoped(|linker| {
                    s.setup.iter_mut().for_each(|stmt| linker.stmt(stmt));
                    s.members.iter_mut().for_each(|member| linker.test_node(member));
                });
            }
        }
    }

    /// The type a method or a constant is declared on, one name here: another
    /// module's, `models.User`, is refused by the name it is declared under.
    fn owner(&mut self, owner: &mut Ident) {
        let Span { start, end } = owner.span;
        let mut path = match owner.name.split_once('.') {
            Some((module, name)) => vec![
                Ident { name: module.to_string(), span: Span::new(start, start + module.len() as u32) },
                Ident { name: name.to_string(), span: Span::new(end - name.len() as u32, end) },
            ],
            None => vec![owner.clone()],
        };
        self.path(&mut path, Position::Any);
        owner.name = path.iter().map(|segment| segment.name.as_str()).collect::<Vec<_>>().join(".");
    }

    /// A function; a free one at the top level is a declaration of the
    /// module, and a method's owner is one of its types.
    fn function(&mut self, f: &mut FnDecl, top: bool) {
        f.module = self.module as u32;
        // A C function keeps its names.
        let (conventions, visible) = (self.conventions, self.visible.len());
        self.conventions &= f.foreign.is_none();
        // One named as a type of its module builds it (11.5).
        let implementing = std::mem::take(&mut self.implementing);
        if !implementing && (f.owner.is_some() || !self.decls[self.module].types.contains_key(&f.name.name)) {
            self.convention(&f.name, Case::Camel);
        }
        match &mut f.owner {
            Some(owner) => self.owner(owner),
            None if top => self.declared(&mut f.name),
            None => {}
        }
        let held = f.written.then(|| f.params.iter().filter(|p| p.ty.is_some()).map(|p| p.name.name.clone()).collect());
        let written = std::mem::replace(&mut self.written, held);
        self.generics(&mut f.owner_generics);
        self.generics(&mut f.generics);
        self.uses(&mut f.uses);
        for param in &mut f.params {
            self.uses(&mut param.uses);
            if let Some(ty) = &mut param.ty {
                self.ty(ty);
                match f.written {
                    true => self.bound(&param.name),
                    false => self.binding(&param.name),
                }
            }
            if let Some(default) = &mut param.default {
                self.expr(default);
            }
        }
        if let Some(result) = &mut f.result {
            self.ty(result);
        }
        if let Some(body) = &mut f.body {
            self.block(body);
        }
        self.conventions = conventions;
        self.visible.truncate(visible);
        self.written = written;
    }

    /// Links what `link` does in a scope of its own, whose bindings are not
    /// visible after it.
    fn scoped(&mut self, link: impl FnOnce(&mut Self)) {
        let visible = self.visible.len();
        link(self);
        self.visible.truncate(visible);
    }

    /// A `for`, statement or value: its pattern's bindings are seen in its
    /// body alone.
    fn for_loop(&mut self, header: &mut ForHeader, body: &mut Block) {
        self.scoped(|linker| {
            match header {
                ForHeader::Infinite => {}
                ForHeader::Condition(condition) => linker.expr(condition),
                ForHeader::In { pattern, source } => {
                    linker.pattern(pattern);
                    linker.expr(source);
                }
            }
            linker.block(body);
        })
    }

    fn generics(&mut self, generics: &mut [GenericParam]) {
        for generic in generics {
            generic.bounds.iter_mut().for_each(|b| self.ty(b));
        }
    }

    fn ty(&mut self, ty: &mut TypeExpr) {
        match &mut ty.kind {
            TypeKind::Path { segments, args } => {
                match segments.as_mut_slice() {
                    // As one name, which no source spells, it is what the
                    // compiler adds to a function of the program's.
                    [Ident { name, .. }]
                        if let Some(bare) = name.strip_prefix(PRELUDE).and_then(|rest| rest.strip_prefix('.')) =>
                    {
                        *name = bare.to_string();
                    }
                    [prelude, name]
                        if self.written.is_some()
                            && prelude.name == PRELUDE
                            && crate::check::PRELUDE_TYPES.contains(&name.name.as_str()) =>
                    {
                        segments.remove(0);
                    }
                    _ => self.path(segments, Position::Any),
                }
                args.iter_mut().for_each(|a| self.ty(a));
            }
            TypeKind::Optional(inner) => self.ty(inner),
            TypeKind::Result { ok, err } => {
                if let Some(ok) = ok {
                    self.ty(ok);
                }
                self.ty(err);
            }
            TypeKind::Union(items) | TypeKind::Tuple(items) | TypeKind::Opaque(items) => {
                items.iter_mut().for_each(|t| self.ty(t))
            }
            TypeKind::Fn { params, result, .. } => {
                params.iter_mut().for_each(|t| self.ty(t));
                if let Some(result) = result {
                    self.ty(result);
                }
            }
            TypeKind::NotCopy => {}
        }
    }

    fn block(&mut self, block: &mut Block) {
        self.scoped(|linker| {
            block.stmts.iter_mut().for_each(|s| linker.stmt(s));
            if let Some(tail) = &mut block.tail {
                linker.expr(tail);
            }
        });
    }

    fn stmt(&mut self, stmt: &mut Stmt) {
        match &mut stmt.kind {
            StmtKind::Let { pattern, ty, value, .. } => {
                self.pattern(pattern);
                if let Some(ty) = ty {
                    self.ty(ty);
                }
                if let Some(value) = value {
                    self.expr(value);
                }
            }
            StmtKind::Assign { target, value, .. } => {
                self.expr(target);
                self.expr(value);
            }
            StmtKind::Discard(value) | StmtKind::Fail(value) | StmtKind::Expr(value) => self.expr(value),
            StmtKind::Return(value) => {
                if let Some(value) = value {
                    self.expr(value);
                }
            }
            StmtKind::Break | StmtKind::Continue => {}
            StmtKind::For { header, body } => self.for_loop(header, body),
            StmtKind::Defer(Defer::Call(call)) => self.expr(call),
            StmtKind::Defer(Defer::Block(block)) => self.block(block),
            StmtKind::With { path, fields } => {
                self.path(path, Position::Any);
                self.inits(fields);
            }
            StmtKind::Activate(captured) => self.expr(captured),
        }
    }

    /// The fields of a record. A shorthand reads what its name says, which
    /// may be a declaration of this module's: that is then its value.
    fn inits(&mut self, fields: &mut [FieldInit]) {
        for field in fields {
            let Some(value) = &mut field.value else {
                let mut read = Expr { kind: ExprKind::Path(vec![field.name.clone()]), span: field.name.span };
                self.expr(&mut read);
                let renamed = |segments: &Vec<Ident>| segments[0].name != field.name.name;
                field.value = matches!(&read.kind, ExprKind::Path(segments) if renamed(segments)).then_some(read);
                continue;
            };
            self.expr(value);
        }
    }

    fn expr(&mut self, expr: &mut Expr) {
        if matches!(expr.kind, ExprKind::Str(_) | ExprKind::Call { .. })
            && let Some(code) = self.templates.remove(&expr.span.start)
        {
            // `embed.text(...)` read the template's text.
            if let ExprKind::Call { callee, .. } = &expr.kind
                && let ExprKind::Path(segments) = &callee.kind
            {
                self.used.insert(segments[0].name.clone());
            }
            *expr = code;
        }
        match &mut expr.kind {
            // A parameter of the compiler's function is not the module's
            // declaration of its name.
            ExprKind::Path(segments) if self.written.as_ref().is_some_and(|held| held.contains(&segments[0].name)) => {}
            ExprKind::Path(segments) => {
                let position = if segments.len() == 1 { Position::Value } else { Position::Any };
                self.path(segments, position);
            }
            ExprKind::Record { path, type_args, fields } => {
                self.path(path, Position::Any);
                type_args.iter_mut().for_each(|t| self.ty(t));
                self.inits(fields);
            }
            ExprKind::With { base, updates } => {
                self.expr(base);
                self.inits(updates);
            }
            ExprKind::Coalesce(value, fallback) | ExprKind::Navigate(value, fallback) => {
                self.expr(value);
                self.expr(fallback);
            }
            ExprKind::Call { callee, args } => {
                self.expr(callee);
                args.iter_mut().for_each(|a| self.expr(&mut a.value));
            }
            ExprKind::Generic { base, args } => {
                self.expr(base);
                args.iter_mut().for_each(|t| self.ty(t));
            }
            ExprKind::Field(inner, _)
            | ExprKind::TupleSlot(inner, _)
            | ExprKind::Unary(_, inner)
            | ExprKind::Try(inner)
            | ExprKind::Spawn(inner, _)
            | ExprKind::Construct(_, inner) => self.expr(inner),
            ExprKind::Binary(_, left, right) => {
                self.expr(left);
                self.expr(right);
            }
            ExprKind::Index { base, index } => {
                self.expr(base);
                self.expr(index);
            }
            ExprKind::Entry { base, key, default } => {
                self.expr(base);
                self.expr(key);
                self.expr(default);
            }
            ExprKind::Slice { base, start, end, step } => {
                self.expr(base);
                for part in [start, end, step].into_iter().flatten() {
                    self.expr(part);
                }
            }
            ExprKind::If { condition, then, otherwise } => {
                self.expr(condition);
                self.block(then);
                if let Some(otherwise) = otherwise {
                    self.expr(otherwise);
                }
            }
            ExprKind::Block(block) => self.block(block),
            ExprKind::Match { scrutinee, arms } => {
                self.expr(scrutinee);
                for arm in arms {
                    self.scoped(|linker| {
                        linker.pattern(&mut arm.pattern);
                        if let Some(guard) = &mut arm.guard {
                            linker.expr(guard);
                        }
                        match &mut arm.body {
                            ArmBody::Expr(body) => linker.expr(body),
                            ArmBody::Statement(stmt) => linker.stmt(stmt),
                        }
                    });
                }
            }
            // `sync.Map["one": 1]`, of `std.sync` alone.
            ExprKind::SyncLiteral(path, literal) => {
                self.used.insert(path[0].name.clone());
                if let Some(hosted) = self.hosted.get(&path[0].name) {
                    path[0].name.clone_from(hosted);
                }
                self.expr(literal);
            }
            ExprKind::Select(arms) => {
                for arm in arms {
                    self.scoped(|linker| {
                        if let Some(pattern) = &mut arm.pattern {
                            linker.pattern(pattern);
                        }
                        if let Some(operation) = &mut arm.operation {
                            linker.expr(operation);
                        }
                        match &mut arm.body {
                            ArmBody::Expr(body) => linker.expr(body),
                            ArmBody::Statement(stmt) => linker.stmt(stmt),
                        }
                    });
                }
            }
            ExprKind::Tuple(items) | ExprKind::Array(items) | ExprKind::Set(items) => {
                items.iter_mut().for_each(|e| self.expr(e))
            }
            ExprKind::Map(entries) => {
                for (key, value) in entries {
                    self.expr(key);
                    self.expr(value);
                }
            }
            ExprKind::Str(segments) => {
                for segment in segments {
                    if let StrSegment::Expr(value, _) = segment {
                        self.expr(value);
                    }
                }
            }
            ExprKind::Command(stages) => {
                self.commands = true;
                for stage in stages {
                    for (_, value) in &mut stage.env {
                        self.expr(value);
                    }
                    for word in &mut stage.words {
                        let (CommandWord::One(value) | CommandWord::Each(value)) = word;
                        self.expr(value);
                    }
                    for (_, target, _) in &mut stage.redirects {
                        target.iter_mut().for_each(|target| self.expr(target));
                    }
                }
            }
            ExprKind::Unsafe(block) | ExprKind::Recover(block) => self.block(block),
            ExprKind::Within(limits, block) => {
                limits.iter_mut().for_each(|limit| self.expr(limit));
                self.block(block);
            }
            ExprKind::For(header, body) => self.for_loop(header, body),
            ExprKind::Template(block) => self.block(block),
            ExprKind::TemplateWrite { value, .. } => self.expr(value),
            ExprKind::TemplateInclude { data, named, body } => {
                if let Some(data) = data {
                    self.expr(data);
                }
                for (_, value) in named {
                    self.expr(value);
                }
                self.block(body);
            }
            ExprKind::Closure(closure) => self.scoped(|linker| {
                for param in &mut closure.params {
                    linker.binding(&param.name);
                    if let Some(ty) = &mut param.ty {
                        linker.ty(ty);
                    }
                }
                if let Some(result) = &mut closure.result {
                    linker.ty(result);
                }
                linker.block(&mut closure.body);
            }),
            ExprKind::Int { .. }
            | ExprKind::Float { .. }
            | ExprKind::BigInt(_)
            | ExprKind::Bool(_)
            | ExprKind::Char(_)
            | ExprKind::Unit
            | ExprKind::Hole
            | ExprKind::None
            | ExprKind::Error => {}
        }
    }

    fn pattern(&mut self, pattern: &mut Pattern) {
        match &mut pattern.kind {
            PatternKind::Or(alternatives) => alternatives.iter_mut().for_each(|p| self.pattern(p)),
            PatternKind::Constructor { path, args } => {
                self.path(path, Position::Any);
                args.iter_mut().for_each(|p| self.pattern(p));
            }
            PatternKind::Record { path, fields, .. } => {
                self.path(path, Position::Any);
                for field in fields {
                    match &mut field.pattern {
                        Some(pattern) => self.pattern(pattern),
                        None => self.binding(&field.name),
                    }
                }
            }
            PatternKind::Path(path) => self.path(path, Position::Any),
            PatternKind::Tuple(items) | PatternKind::Array { items, .. } => {
                items.iter_mut().for_each(|p| self.pattern(p))
            }
            PatternKind::Member { ty, inner } => {
                self.ty(ty);
                self.pattern(inner);
            }
            PatternKind::Binding(name) | PatternKind::Loan(_, name) => self.binding(name),
            PatternKind::Literal(_) | PatternKind::Wildcard | PatternKind::None => {}
        }
    }
}
