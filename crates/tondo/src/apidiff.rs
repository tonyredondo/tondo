//! `tondo api --diff <rev>` (toolchain 7.3): what the project's public API
//! lost, changed or gained since a commit, and which of it breaks who uses
//! it.

use crate::apimodel::{Ambiguous, Calls, Change, Declared, Fact, Giver, Since};
use crate::ast::{Item, TypeKind};
use crate::diag::{Diagnostic, Severity};
use crate::driver::Analysis;
use crate::project::{Target, shown_targets};
use crate::source::{SourceFile, Span};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// By module, kind and name; an `impl`, which has none, by its trait and its
/// target as the compiler resolved them.
type Api<'a> = BTreeMap<&'a Key, &'a Public>;
type Key = (String, String, String);

/// A public declaration: what it is called, its text, what it is to who uses
/// it, and where it is.
struct Public {
    name: String,
    declaration: String,
    contract: crate::api::Contract,
    /// None when it names what is not there, and of a `derive`.
    declared: Option<Declared>,
    /// The type that a `derive` is for.
    derived: Option<String>,
    file: String,
    line: usize,
}

/// What a version of the project has: its public declarations, by module,
/// kind and name; those of its `internal` modules, which are its own to
/// change at will but for the types that the others give out; and its
/// dependencies.
#[derive(Default)]
struct Version {
    api: BTreeMap<Key, Public>,
    internal: BTreeMap<Key, Public>,
    /// What calls of methods find by the traits of its types.
    calls: Calls,
    /// The name of the package.
    package: String,
    dependencies: BTreeMap<String, Dependency>,
}

#[derive(Default, PartialEq)]
struct Dependency {
    /// Its commit in its repository, or where it is from the project: how
    /// many directories up, and the path from there.
    place: String,
    files: BTreeMap<String, String>,
}

impl Version {
    /// `whole` when neither version has errors, as what the bodies of one
    /// that has them need is not all known.
    fn of(analysis: &Analysis, whole: bool) -> Version {
        let mut version = Version::default();
        let package = analysis.source_id.strip_prefix("pkg:").unwrap_or_default();
        version.package = package.to_string();
        version.calls = analysis.index.as_ref().map_or_else(Calls::default, |index| index.calls.clone());
        let of = |module: &str| module.split('.').next().unwrap_or_default().to_string();
        for file in analysis.sources.files() {
            if file.dependency {
                let label = of(&file.module);
                let inside = file.logical.strip_prefix(&format!("{label}/")).unwrap_or(&file.logical).to_string();
                version.dependencies.entry(label).or_default().files.insert(inside, file.text.clone());
                continue;
            }
            // A `.proto` file is what the compiler writes of it.
            let made = file.logical.starts_with("<proto>/") || file.logical.starts_with("<generated>/");
            if of(&file.module) != package || !made && !(file.own && file.path.extension().is_some_and(|e| e == "to")) {
                continue;
            }
            let internal = file.module.split('.').skip(1).any(|part| part == "internal");
            version.read(analysis, file, whole, internal);
        }
        for (label, dir, commit) in analysis.project.iter().flat_map(|project| &project.dependencies) {
            let root = analysis.project.as_ref().map_or(Path::new(""), |project| &project.dir);
            let mut above = root.ancestors().enumerate();
            let place = match commit {
                Some(commit) => format!("{commit:?}"),
                None => format!("{:?}", above.find_map(|(up, from)| Some((up, dir.strip_prefix(from).ok()?)))),
            };
            if let Some(dependency) = version.dependencies.get_mut(label) {
                dependency.place = place;
            }
        }
        version
    }

    fn read(&mut self, analysis: &Analysis, file: &SourceFile, whole: bool, internal: bool) {
        let index = analysis.index.as_ref();
        let text = match index {
            Some(index) if whole => index.bounded(file, Span::new(file.base, file.base + file.text.len() as u32)),
            _ => file.text.clone(),
        };
        let items = crate::parser::parse_file(file, &mut Default::default()).items;
        let written =
            |one: &&SourceFile| one.module == file.module && one.path.extension().is_some_and(|e| e == "proto");
        let written = analysis.sources.files().find(written);
        for shown in crate::api::render_each(&text, false) {
            let Some(declared) = crate::api::declarations(&shown.text).into_iter().next() else { continue };
            let text_of = |key: &str| declared[key].as_str().unwrap_or_default().to_string();
            let start = crate::fmt::item_span(&items[shown.item]).start;
            // Of what a `.proto` file declares, the line that names it there.
            let (path, line) = match written {
                Some(proto) => {
                    let name = text_of("name");
                    let named = |line: &str| line.split_whitespace().nth(1) == Some(name.trim_end_matches('{'));
                    (proto.logical.clone(), proto.text.lines().position(named).map_or(1, |line| line + 1))
                }
                None => (file.logical.clone(), file.line_col(start).0),
            };
            let declared = index.and_then(|index| index.public.as_ref()?.get(&start).cloned());
            // Its module says nothing: that of its trait or of its target.
            let key = match declared.as_ref().and_then(|declared| declared.is.clone()) {
                Some(is) => (String::new(), text_of("kind"), is),
                None => (file.module.clone(), text_of("kind"), text_of("name")),
            };
            let name = format!("{}.{}", file.module, text_of("name"));
            // Always one of its own module (language 27.2).
            let derived = match &items[shown.item] {
                Item::Derive(derive) => match &derive.target.kind {
                    TypeKind::Path { segments, .. } => segments.last().map(|of| format!("{}.{}", file.module, of.name)),
                    _ => None,
                },
                _ => None,
            };
            let public = Public {
                name,
                declaration: text_of("declaration"),
                contract: shown.contract,
                declared,
                derived,
                file: path,
                line,
            };
            let api = if internal { &mut self.internal } else { &mut self.api };
            api.insert(key, public);
        }
    }

    /// Whether another package can have an `impl` of a trait for a type of its
    /// own (language 12.6): it names the trait, and those that it requires,
    /// unless one of these is there for every type.
    fn others_implement(&self, of: &str) -> bool {
        if of.split('.').next() != Some(self.package.as_str()) {
            return true;
        }
        let declared = self.api.values().filter_map(|public| public.declared.as_ref());
        let Some(one) = declared.into_iter().find(|one| one.is_trait() && one.of.as_deref() == Some(of)) else {
            return false;
        };
        let Some(Fact::Is(requires)) = one.facts.get("requires") else { return false };
        // An `impl` for every type may be of the trait with any arguments, as
        // `impl[U, T] Sealed[U] for T`.
        let every = |required: &str| {
            let name = |of: &str| of.split('[').next().map(str::to_string);
            self.calls.impls.iter().filter_map(|one| one.rsplit_once(" for ")).any(|(of, target)| {
                let any = target.strip_prefix('#').is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()));
                any && (of == required || of.contains('#') && name(of) == name(required))
            })
        };
        requires
            .split(" + ")
            .filter(|one| !one.is_empty())
            .all(|required| every(required) || self.others_implement(required.split('[').next().unwrap_or(required)))
    }

    /// Packages that share a name are numbered as they are found, `units` and
    /// `units@2`, and another dependency changes which is which. One that is
    /// where one of `old` is, or has its files, is that one.
    fn numbered_as(&mut self, old: &Version) {
        let base = |label: &str| label.split('@').next().unwrap_or_default().to_string();
        let mut labels = BTreeMap::<String, String>::new();
        let place = |new: &Dependency, was: &Dependency, _: bool| new.place == was.place;
        let number = |new: &Dependency, was: &Dependency, same: bool| same && new.files == was.files;
        let files = |new: &Dependency, was: &Dependency, _: bool| new.files == was.files;
        for is in [&place as &dyn Fn(&Dependency, &Dependency, bool) -> bool, &number, &files] {
            for (label, new) in &self.dependencies {
                let found = old.dependencies.iter().find(|(other, was)| {
                    let free = !labels.contains_key(label) && !labels.values().any(|taken| taken == *other);
                    free && base(other) == base(label) && is(new, was, label == *other)
                });
                if let Some((other, _)) = found {
                    labels.insert(label.clone(), other.clone());
                }
            }
        }
        // One that is no other keeps its number, or takes a free one.
        for label in self.dependencies.keys().filter(|label| !labels.contains_key(*label)).cloned().collect::<Vec<_>>()
        {
            let taken = |one: &String| labels.values().any(|other| other == one);
            let mut free = std::iter::once(label.clone()).chain((2..).map(|n| format!("{}@{n}", base(&label))));
            let one = free.find(|one| !taken(one)).unwrap_or_default();
            labels.insert(label, one);
        }
        if labels.iter().all(|(label, one)| label == one) {
            return;
        }
        // The first name of each path, as `units@2` in `Map[units@2.len.Meter, Int]`.
        let path = |text: &str| -> String {
            let part = |c: char| c.is_alphanumeric() || matches!(c, '_' | '@' | '.');
            let mut written = String::new();
            for piece in text.split_inclusive(|c| !part(c)) {
                let (first, rest) = piece.split_at(piece.find('.').unwrap_or(0));
                written.push_str(labels.get(first).map_or(first, String::as_str));
                written.push_str(rest);
            }
            written
        };
        for api in [&mut self.api, &mut self.internal] {
            *api = std::mem::take(api)
                .into_iter()
                .map(|((module, kind, name), mut public)| {
                    public.declared = public.declared.map(|declared| declared.renamed(&path));
                    let name = public.declared.as_ref().and_then(|declared| declared.is.clone()).unwrap_or(name);
                    ((module, kind, name), public)
                })
                .collect();
        }
        self.calls = std::mem::take(&mut self.calls).renamed(&path);
        self.dependencies = std::mem::take(&mut self.dependencies)
            .into_iter()
            .map(|(label, files)| (labels.remove(&label).unwrap_or(label), files))
            .collect();
    }

    /// What is to compare: the public declarations, and those of `internal`
    /// modules that are of a type or a trait that one of them gives out, which
    /// who uses the package has without its name.
    fn shown(&self) -> Api<'_> {
        let mut given: BTreeSet<String> =
            self.api.values().flat_map(|public| public.names().map(str::to_string).chain(public.of())).collect();
        let mut shown: Api = self.api.iter().collect();
        loop {
            let before = shown.len();
            for (key, public) in &self.internal {
                if public.of().is_some_and(|of| given.contains(&of)) && shown.insert(key, public).is_none() {
                    given.extend(public.names().map(str::to_string));
                }
            }
            if shown.len() == before {
                return shown;
            }
        }
    }
}

/// What `public`, a declaration of the other version, is in this one. An
/// `impl` that did not resolve in one of the two is found by its text.
fn same<'a>(api: &Api<'a>, key: &Key, public: &Public) -> Option<&'a Public> {
    api.get(key).copied().or_else(|| {
        let by_text =
            |other: &&Public| other.name == public.name && (other.declared.is_none() || public.declared.is_none());
        (key.1 == "impl").then(|| api.values().copied().find(by_text)).flatten()
    })
}

/// The types that a contract of plugins reaches, whose order is in the
/// fingerprint that a plugin and its program compare (standard library 14.48).
fn contracted(api: &Api) -> BTreeSet<String> {
    let declared = || api.values().filter_map(|public| public.declared.as_ref());
    let contract = |one: &&Declared| matches!(one.facts.get("can plugin.Contract"), Some(Fact::Can(Some(_))));
    let mut found: BTreeSet<String> = declared().filter(contract).flat_map(|one| one.names.clone()).collect();
    loop {
        let before = found.len();
        let of = |one: &&Declared| one.is_type() && one.of.as_ref().is_some_and(|of| found.contains(of));
        let more: Vec<String> = declared().filter(of).flat_map(|one| one.names.clone()).collect();
        found.extend(more);
        if found.len() == before {
            return found;
        }
    }
}

/// Whether a declaration is at fault of a call, by one of the ways to be.
type Way<'a> = &'a dyn Fn(&Key, &Public) -> bool;

/// Why each declaration makes ambiguous a call that was not: what is at fault
/// of a call is the first of these that there is. Each `impl` that is new and
/// gives the method, or lets the type have what another gives; each such one
/// that changed; the trait that gained the method; the types of the call that
/// changed; and any `impl` that gives it, or any of its types, as they were.
fn ambiguous<'a>(now: &Version, before: &Version, is: &Api<'a>, was: &Api) -> BTreeMap<&'a Key, Vec<String>> {
    let declares = |api: &Api| -> BTreeSet<String> {
        let all = api.values().filter_map(|public| public.declared.as_ref());
        all.filter(|one| one.is_type() || one.is_trait()).filter_map(|one| one.of.clone()).collect()
    };
    let (new, old) = (declares(is), declares(was));
    // What others cannot name or get, no call of theirs is on.
    let known =
        |name: &str| name.split('.').next() != Some(now.package.as_str()) || new.contains(name) && old.contains(name);
    let added: Vec<&Key> =
        is.iter().filter(|(key, one)| key.1 == "impl" && same(was, key, one).is_none()).map(|(key, _)| *key).collect();
    let changed = |key: &Key, one: &Public| {
        let facts = |public: &Public| public.declared.as_ref().map(|one| one.facts.clone());
        same(was, key, one).is_some_and(|old| facts(old) != facts(one))
    };
    let calls = now.calls.ambiguous_since(&before.calls, &known);
    let mut found = BTreeMap::<&Key, Vec<&Ambiguous>>::new();
    for call in &calls {
        let rests = |key: &Key, by: &[&Giver]| key.1 == "impl" && by.iter().any(|one| one.by.contains(&key.2));
        let new: Vec<&Giver> = call.came.iter().map(|(_, one)| *one).collect();
        let came = |key: &Key, _: &Public| rests(key, &new);
        let gained = |key: &Key, one: &Public| {
            let of = one.declared.as_ref().filter(|one| one.is_trait()).and_then(|one| one.of.as_deref());
            let given = |of: &str| call.came.iter().any(|(path, _)| path.split('[').next() == Some(of));
            changed(key, one) && of.is_some_and(given)
        };
        let named = |_: &Key, one: &Public| {
            let of = one.declared.as_ref().filter(|one| one.is_type()).and_then(|one| one.of.as_ref());
            of.is_some_and(|of| call.on.names.contains(of))
        };
        let ways: [Way; 7] = [
            &|key, one| came(key, one) && added.contains(&key),
            &|key, one| came(key, one) && changed(key, one),
            &gained,
            &|key, one| named(key, one) && changed(key, one),
            &came,
            &named,
            &|key, _| rests(key, &call.givers),
        ];
        let of =
            |way: &Way| -> Vec<&'a Key> { is.iter().filter(|(key, one)| way(key, one)).map(|(key, _)| *key).collect() };
        let at_fault = ways.iter().map(of).find(|found| !found.is_empty()).unwrap_or_default();
        for key in at_fault {
            let said = found.entry(key).or_default();
            if !said.iter().any(|other| call.repeats(other)) {
                said.push(call);
            }
        }
    }
    found.into_iter().map(|(key, said)| (key, said.into_iter().map(Ambiguous::why).collect())).collect()
}

/// Whether all of `one` is in `other`, in its order.
fn within<T: PartialEq>(one: &[T], other: &[T]) -> bool {
    let mut rest = other.iter();
    one.iter().all(|value| rest.any(|other| other == value))
}

impl Public {
    /// The type or the trait that it is of.
    fn of(&self) -> Option<String> {
        self.declared.as_ref().and_then(|declared| declared.of.clone()).or_else(|| self.derived.clone())
    }

    fn names(&self) -> impl Iterator<Item = &str> {
        self.declared.iter().flat_map(|declared| &declared.names).map(String::as_str)
    }

    /// What changed since `old`. Another value of a default or of a constant
    /// changes what a program does, and not whether it compiles.
    fn since(&self, old: &Public, whole: bool, ordered: bool) -> Since {
        let short = old.name.rsplit('.').next().unwrap_or(&old.name);
        let mut found = Since::default();
        match (&self.declared, &old.declared) {
            (Some(new), Some(was)) => found = new.since(was, short, whole, ordered),
            _ if self.contract == old.contract => {}
            _ => {
                let change = if self.contract.breaks(&old.contract) { Change::Breaks } else { Change::Kept };
                found.add(change, "its text is another, and it names what is not there".into());
            }
        }
        // A default that came or went is said by itself.
        let (is, was) = (&self.contract.values, &old.contract.values);
        if self.declared.is_some() && old.declared.is_some() && !within(is, was) && !within(was, is) {
            found.add(Change::Kept, "a value written in it is another".into());
        }
        found
    }

    /// The fact of the type that says it can do what this `impl` gives it.
    fn gives(&self) -> Option<String> {
        self.declared.as_ref()?.is.as_ref()?.split(" for ").next().map(|given| format!("can {given}"))
    }
}

/// The two versions of a project for a target, each empty when it does not
/// run on it, and which one has errors.
fn both(now: Option<&Path>, before: Option<&Path>) -> Result<(Version, Version, Option<&'static str>), String> {
    let analyzed = |dir: Option<&Path>| dir.map(crate::driver::analyze_public).transpose();
    let (new, old) = (analyzed(now)?, analyzed(before)?);
    // A function that is not the same on every target is no error of a body.
    let hides = |d: &Diagnostic| d.severity == Severity::Error && d.code != Some("E1808");
    let whole = |analysis: &Option<Analysis>| analysis.as_ref().is_none_or(|a| !a.diags.list.iter().any(hides));
    let wrong = match (whole(&new), whole(&old)) {
        (true, true) => None,
        (true, false) => Some("the version compared with"),
        (false, _) => Some("the project"),
    };
    let version = |analysis: Option<Analysis>| {
        analysis.map_or_else(Version::default, |analysis| Version::of(&analysis, wrong.is_none()))
    };
    let (mut new, old) = (version(new), version(old));
    new.numbered_as(&old);
    Ok((new, old, wrong))
}

/// What changed, or may have, that the comparison does not say, for a person
/// to look at.
fn unsaid(new: &Version, old: &Version, rev: &str) -> Vec<String> {
    let mut said = Vec::new();
    for ((_, kind, _), public) in new.api.iter().chain(&old.api) {
        // A `derive` is what it writes.
        if public.declared.is_none() && kind != "derive" {
            said.push(format!(
                "`{}` names what is not there, so it was compared by its text, which does not say where a name comes from",
                public.name
            ));
        }
    }
    let named: BTreeSet<&str> =
        [new, old].into_iter().flat_map(|one| one.shown().into_values()).flat_map(Public::names).collect();
    for (package, now) in &new.dependencies {
        let used = named.iter().any(|name| name.split('.').next() == Some(package));
        if used && old.dependencies.get(package).is_some_and(|was| was != now) {
            said.push(format!(
                "public declarations name types of the dependency `{package}`, which is not as it was at {rev}: what changed in it was not compared"
            ));
        }
    }
    said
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
    let (mut wrong, mut notes) = (None, BTreeSet::new());
    for (targets, new, old) in &groups {
        if worktree.asked_to_end() {
            break;
        }
        let (now, before, errors) =
            crate::driver::for_target(targets[0], || both(new.then_some(root), old.then_some(&project)))?;
        wrong = wrong.or(errors);
        let (is, was) = (now.shown(), before.shown());
        let ambiguous = ambiguous(&now, &before, &is, &was);
        let mut ordered = contracted(&is);
        ordered.extend(contracted(&was));
        // An implementation that went where the compiler writes one now is no
        // loss, and is said of its type.
        let mut written = BTreeMap::<String, Vec<String>>::new();
        let gone = was.iter().filter(|(key, old)| key.1 == "impl" && same(&is, key, old).is_none());
        for (_, old) in gone {
            let (Some(of), Some(given)) = (old.of(), old.gives()) else { continue };
            // What each needs for it, the type's own fact compares: one for an
            // instance, or with a bound that no ability is, had more.
            let able = |api: &Api| {
                let types = api.values().filter_map(|public| public.declared.as_ref());
                let mut types = types.filter(|one| one.is_type() && one.of.as_ref() == Some(&of));
                types.any(|one| matches!(one.facts.get(&given), Some(Fact::Can(Some(_)))))
            };
            if old.declared.as_ref().is_some_and(Declared::is_for_all) && able(&was) && able(&is) {
                written.entry(of).or_default().push(given);
            }
        }
        for (key, old) in &was {
            let Some(new) = same(&is, key, old) else {
                let given = old.of().zip(old.gives()).filter(|_| key.1 == "impl");
                if given.is_some_and(|(of, given)| written.get(&of).is_some_and(|all| all.contains(&given))) {
                    continue;
                }
                // A type that nothing gives out any more: what gave it says so.
                if !now.internal.contains_key(*key) {
                    removed.add(json!({ "name": old.name, "was": old.declaration }), targets);
                }
                continue;
            };
            let within = old.of().is_some_and(|of| ordered.contains(&of));
            let mut since = new.since(old, errors.is_none(), within);
            if old.declared.as_ref().is_some_and(Declared::is_type) {
                for given in old.of().and_then(|of| written.get(&of)).into_iter().flatten() {
                    let given = given.trim_start_matches("can ").rsplit('.').next().unwrap_or_default();
                    since.add(Change::Kept, format!("the compiler writes its `{given}` now"));
                }
            }
            for why in ambiguous.get(*key).into_iter().flatten() {
                since.add(Change::Breaks, why.clone());
            }
            if since.change != Change::None {
                let change = json!({
                    "name": old.name, "was": old.declaration, "is": new.declaration, "file": new.file,
                    "line": new.line, "breaks": since.change == Change::Breaks, "why": since.why,
                });
                changed.add(change, targets);
            }
        }
        notes.extend(unsaid(&now, &before, rev));
        for (key, new) in is.iter().filter(|(key, new)| same(&was, key, new).is_none()) {
            let mut why = ambiguous.get(*key).cloned().unwrap_or_default();
            // One of others for a type of theirs is another of the same.
            let every = new.declared.as_ref().and_then(Declared::for_every_type);
            if let Some((_, shown)) = every.filter(|(of, _)| before.others_implement(of)) {
                why.push(format!("it is for every type, and an `impl` of `{shown}` for a type of others overlaps it"));
            }
            let change = json!({
                "name": new.name, "is": new.declaration, "file": new.file, "line": new.line,
                "breaks": !why.is_empty(), "why": why,
            });
            added.add(change, targets);
        }
    }
    drop(worktree);
    if let Some(which) = wrong {
        eprintln!(
            "{which} has errors, so what functions need without saying it, as `Send` or a feature of the processor, is not compared"
        );
    }
    notes.iter().for_each(|note| eprintln!("{note}"));
    let all: Vec<Target> = groups.iter().flat_map(|(targets, ..)| targets.clone()).collect();
    let [removed, changed, added] = [removed, changed, added].map(|changes| changes.listed(&all));
    let breaks = !removed.is_empty() || changed.iter().chain(&added).any(|one| one["breaks"] == true);
    if json {
        let report = json!({ "breaks": breaks, "removed": removed, "changed": changed, "added": added });
        crate::cli::print_json("api-diff", true, report);
        return Ok(breaks);
    }
    let text = |value: &Value, key: &str| value[key].as_str().unwrap_or_default().to_string();
    let on = |value: &Value| value["targets"].as_str().map_or(String::new(), |targets| format!(" on {targets}"));
    let whys = |one: &Value| {
        for why in one["why"].as_array().into_iter().flatten() {
            println!("    why {}", why.as_str().unwrap_or_default());
        }
    };
    for gone in &removed {
        println!("removed {}{}\n    was {}", text(gone, "name"), on(gone), text(gone, "was"));
    }
    for one in &changed {
        let still = if one["breaks"] == true { "" } else { ", and who uses it still compiles" };
        println!("changed {}{} at {}:{}{still}", text(one, "name"), on(one), text(one, "file"), one["line"]);
        println!("    was {}\n    is  {}", text(one, "was"), text(one, "is"));
        whys(one);
    }
    for new in &added {
        let broken = if new["breaks"] == true { ", and who uses it may no longer compile" } else { "" };
        println!("added {}{}{broken}", text(new, "name"), on(new));
        whys(new);
    }
    if removed.is_empty() && changed.is_empty() && added.is_empty() {
        println!("the public API is as it was at {rev}");
    }
    Ok(breaks)
}
