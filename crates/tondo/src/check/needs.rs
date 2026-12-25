//! What a generic body needs of its type parameters (16.13). A body that
//! moves a `T` to another task needs `T` to be `Send`, and so does one that
//! gives it to a function that needs it. Nothing makes its author write it:
//! it is found here once every body is checked, taken from each function to
//! those that use it, and checked where a type is given.
//!
//! A parameter whose use does not say which body runs has to be written: a
//! trait's method is called without knowing its implementation. The compiler
//! writes some itself, and nobody can edit those: what they need is found, and
//! a use of their trait gives them types, as a call does to a function.

use super::*;
use crate::hash::FastSet;
use std::collections::hash_map::Entry;

/// A type parameter and whether it must be `Share`, or else `Send`.
pub(super) type Asked = (Ty, bool);

/// What a signature asks of type parameters.
pub(super) struct Opened {
    asked: Vec<Asked>,
    relied: Vec<Relied>,
    span: Span,
    why: &'static str,
    by: By,
}

/// A type given to a parameter of an implementation the compiler wrote, so
/// that `ty` has the trait.
pub(super) struct Relied {
    pub(super) param: Ty,
    pub(super) actual: Ty,
    pub(super) ty: Ty,
    pub(super) trait_id: TraitId,
}

/// Who asks for a trait, as an error says it, and the error's code.
#[derive(Clone, Default)]
pub(super) struct By(pub(super) &'static str, pub(super) String);

/// The first place of a body that asks for it.
struct Need {
    span: Span,
    why: String,
    /// What the function used there asks of its own parameter.
    from: Option<Asked>,
}

/// A type given to a parameter of the function `callee`, or of `callee` as
/// an implementation that the compiler wrote for `ty`.
struct Given {
    actual: Ty,
    span: Span,
    callee: String,
    relied: Option<(Ty, By)>,
}

#[derive(Default)]
struct Needs {
    found: HashMap<Asked, Need>,
    order: Vec<Asked>,
    given: HashMap<Ty, Vec<Given>>,
}

impl Needs {
    fn add(&mut self, open: Vec<Asked>, span: Span, from: Option<Asked>, why: impl Fn(Asked) -> String) {
        for asked in open {
            if let Entry::Vacant(place) = self.found.entry(asked) {
                place.insert(Need { span, why: why(asked), from });
                self.order.push(asked);
            }
        }
    }
}

/// Where a parameter that must have its bounds written is declared.
enum Written {
    Impl,
    /// Of a trait's method, and whether the trait is the program's to change.
    Method(String, bool),
    Trait(String),
    /// `Self`, with the trait's parameters.
    Implementer(String, Vec<Ty>),
    Type(String),
}

/// What the generic type `ty` asks of an argument that lacks it.
#[derive(Clone)]
struct Unmet {
    ty: Ty,
    param: Ty,
    actual: Ty,
    missing: String,
}

/// An expression whose type holds one that lacks something, and whether it
/// is a literal of that type.
struct Made {
    unmet: Unmet,
    here: bool,
    span: Span,
}

/// What generic types ask of their arguments, as it is found.
#[derive(Default)]
struct Bounded {
    /// The types whose parts all have what is asked, looked at once for
    /// every expression that has them.
    met: FastSet<Ty>,
    /// Those that lack something where they are written, told there, and of
    /// them those that the program wrote.
    told: HashSet<Ty>,
    own: HashSet<Ty>,
    made: Vec<Made>,
}

pub(super) fn capability(share: bool) -> &'static str {
    if share { "Share" } else { "Send" }
}

/// The bound that `bound_holds` says is missing, as it is written.
fn bound_of(missing: &str) -> &str {
    missing.trim_start_matches('`').split('`').next().unwrap_or_default()
}

/// What advice adds for the modules a file does not import yet.
fn after_imports(paths: &[String]) -> String {
    let imports: Vec<String> = paths.iter().map(|path| format!("`import {path}`")).collect();
    if imports.is_empty() { String::new() } else { format!(", after {}", imports.join(" and ")) }
}

/// Calls `f` on every expression of a body that asks something of the types
/// it is made with: not on what a derived reflection leaves out where they
/// lack it (`ReflectOp::Callable`).
fn each_asked(block: &hir::Block, f: &mut impl FnMut(&hir::Expr)) {
    expr_until(block, &mut |e| {
        let asked =
            !matches!(e.kind, hir::ExprKind::Reflect(hir::ReflectOp::Callable | hir::ReflectOp::Uncallable, ..));
        if asked {
            f(e);
        }
        asked
    });
}

impl Checker<'_> {
    /// Keeps what a signature asks, which `bound_holds` has just found.
    pub(super) fn open(&mut self, span: Span, why: &'static str, by: By) {
        let relied = self.relied.take().unwrap_or_default();
        if !self.asked.is_empty() || !relied.is_empty() {
            let asked = std::mem::take(&mut self.asked);
            self.opened.push(Opened { asked, relied, span, why, by });
        }
    }

    /// Starts to collect what `open` tells of.
    pub(super) fn ask(&mut self) {
        self.asked.clear();
        self.relied = Some(Vec::new());
    }

    fn rely(&self, relied: Vec<Relied>, span: Span, by: &By, needs: &mut Needs) {
        for Relied { param, actual, ty, trait_id } in relied {
            let callee = self.traits[trait_id.0 as usize].name.clone();
            let given = Given { actual, span, callee, relied: Some((ty, by.clone())) };
            needs.given.entry(param).or_default().push(given);
        }
    }

    /// Finds what each body needs of its type parameters, checks it of
    /// every type given to them, and leaves it with what they declare.
    pub(super) fn check_needs(&mut self, functions: &[hir::Function]) {
        let mut needs = Needs::default();
        for Opened { asked, relied, span, why, by } in std::mem::take(&mut self.opened) {
            needs.add(asked, span, None, |_| why.into());
            self.rely(relied, span, &by, &mut needs);
        }
        let mut bounded = self.type_bounds(&mut needs);
        let derived = self.derived_parameters();
        let written = self.written_parameters(&derived);
        for function in functions {
            each_asked(&function.body, &mut |e| {
                self.needs_of(e, &mut needs);
                self.made_of(e, &mut bounded, &mut needs);
            });
        }
        let (mut next, mut relied, mut unwritten) = (0, false, Vec::new());
        let (mut lacking, mut refused, mut told) = (HashSet::new(), HashSet::new(), HashSet::new());
        while let Some(&asked) = needs.order.get(next) {
            next += 1;
            let (param, share) = asked;
            // Few programs come to need something of a derived `impl`: what
            // the bodies give to them all is looked for only then.
            if derived.contains(&param) && !std::mem::replace(&mut relied, true) {
                for function in functions {
                    each_asked(&function.body, &mut |e| self.relied_on(e, &mut needs));
                }
            }
            if written.contains_key(&param) {
                unwritten.push(asked);
                continue;
            }
            let mut all = needs.given.remove(&param).unwrap_or_default();
            // What a program writes is told of before the code derived for it.
            if relied {
                all.sort_by_key(|given| self.sources.file_of(given.span.start).derived());
            }
            for given in &all {
                let mut open = Vec::new();
                let missing = self.types.capability(given.actual, share, &mut open);
                let name = self.types.display(param);
                needs.add(open, given.span, Some(asked), |(_, share)| {
                    format!("`{}` needs `{}` of its `{name}`", given.callee, capability(share))
                });
                if missing.is_some() {
                    let (actual, lacks) = (self.display(given.actual), capability(share));
                    let hint = self.unpublished(given.actual, share);
                    match &given.relied {
                        None => {
                            let message = format!(
                                "{actual} does not implement `{lacks}`, which `{}` requires of `{name}`{hint}",
                                given.callee
                            );
                            self.diags.error("E1105", given.span, message);
                            lacking.insert(given.span);
                            self.tell_needs(asked, &needs);
                        }
                        Some((ty, By(code, by))) => {
                            // One for each place, whatever it lacks, and one
                            // in derived code only where no other tells of it.
                            let derived = self.sources.file_of(given.span.start).derived();
                            let known = !told.insert((given.actual, asked)) && derived;
                            if !refused.insert(given.span) || known {
                                continue;
                            }
                            let message = format!(
                                "{} does not implement `{}`, which {by}: its {actual} is not `{lacks}`{hint}",
                                self.display(*ty),
                                given.callee
                            );
                            self.diags.error(code, given.span, message);
                            self.tell_needs(asked, &needs);
                        }
                    }
                }
            }
            needs.given.insert(param, all);
            let def = self.types.param_mut(param);
            if share { def.share = true } else { def.send = true }
        }
        // One place that asks both of a parameter is told of once.
        for &asked in &unwritten {
            let (param, share) = asked;
            let other = needs.found.get(&(param, !share)).is_some_and(|other| other.span == needs.found[&asked].span);
            if !(share && other) {
                self.unwritten(asked, other, &written[&param], &needs);
            }
        }
        refused.extend(lacking);
        self.tell_made(&bounded.made, &refused);
        self.drop_derived(&bounded.own);
        self.index_needs(&needs, &written);
    }

    /// The type parameters of the implementations the compiler wrote.
    fn derived_parameters(&self) -> HashSet<Ty> {
        let derived = |i: &&ImplDef| self.sources.file_of(i.span.start).derived();
        self.impls.iter().filter(derived).flat_map(|i| i.generics.iter().copied()).collect()
    }

    /// The types an expression gives to the parameters of derived
    /// implementations, through the traits it asks for.
    fn relied_on(&mut self, e: &hir::Expr, needs: &mut Needs) {
        let mut shown: Vec<(Ty, Span)> = Vec::new();
        self.ask();
        let by = match &e.kind {
            hir::ExprKind::Call(Callee::Fn(id), types, _) | hir::ExprKind::FnValue(id, types) if !types.is_empty() => {
                let signature = &self.signatures[id.0 as usize];
                let (generics, name) = (signature.generics.clone(), signature.name.clone());
                self.bounds_hold(&generics, types);
                name
            }
            hir::ExprKind::Call(Callee::Trait(id, method), types, _) => {
                let def = &self.traits[id.0 as usize];
                let own = types[1..=def.params.len()].to_vec();
                let signature = &def.methods[*method as usize].signature;
                let (generics, name) = (signature.generics.clone(), signature.name.clone());
                self.satisfies(types[0], *id, &own);
                self.bounds_hold(&generics, types);
                name
            }
            hir::ExprKind::Interpolate(segments) => {
                shown.extend(segments.iter().filter_map(|segment| match segment {
                    hir::Segment::Value(value) => Some((value.ty, value.span)),
                    _ => None,
                }));
                String::new()
            }
            hir::ExprKind::ArrayOp(hir::ArrayOp::Join, operands) => {
                shown.push((operands[0].ty, e.span));
                String::new()
            }
            _ => String::new(),
        };
        let relied = self.relied.replace(Vec::new()).unwrap_or_default();
        self.rely(relied, e.span, &By("E1105", format!("`{by}` requires")), needs);
        for (ty, span) in shown {
            self.satisfies(ty, DISPLAY, &[]);
            let relied = self.relied.replace(Vec::new()).unwrap_or_default();
            self.rely(relied, span, &By("E1105", "its `Display` requires".into()), needs);
        }
        (self.asked, self.relied) = (Vec::new(), None);
    }

    /// Asks a signature's bounds of the types given to it.
    fn bounds_hold(&mut self, generics: &[Ty], types: &[Ty]) {
        let map: HashMap<Ty, Ty> = generics.iter().copied().zip(types.iter().copied()).collect();
        for (&param, &actual) in generics.iter().zip(types) {
            self.bound_holds(param, actual, &map);
        }
    }

    /// Leaves what was found where an editor and `tondo api` show it.
    fn index_needs(&mut self, needs: &Needs, written: &HashMap<Ty, Written>) {
        let Some(index) = &mut self.index else { return };
        for (&param, &span) in &self.param_decls {
            let asked = |share| needs.found.contains_key(&(param, share)) && !written.contains_key(&param);
            let bounds: Vec<&str> = [false, true].into_iter().filter(|&share| asked(share)).map(capability).collect();
            if !bounds.is_empty() {
                let first = if self.sources.slice(span).contains(':') { " +" } else { ":" };
                index.needs.push((span.end, format!("{first} {}", bounds.join(" + "))));
            }
        }
        index.needs.sort();
    }

    /// What to write when the part of `ty` that is not `Share`, or `Send`, is
    /// an `impl` result that does not publish it, or shares with several
    /// tasks at once what only one may read.
    pub(super) fn unpublished(&self, ty: Ty, share: bool) -> String {
        let part = self.types.capability(ty, share, &mut Vec::new());
        if let Some(part) = part
            && let TyKind::Handle(Handle::RwLock | Handle::Ref | Handle::Weak, held) =
                *self.types.kind(self.types.repr(part))
            && let Some(alone) = self.types.capability(held, true, &mut Vec::new())
        {
            return format!(
                "; several tasks read what it holds at once, and {} is not `Share`: a `sync.Mutex`, which gives it to one at a time, can go to another task",
                self.display(alone)
            );
        }
        match part {
            Some(part) if matches!(self.types.kind(part), TyKind::Opaque(..)) => {
                let (part, capability) = (self.types.display(part), capability(share));
                format!("; if what it hides is, declare the result `{part} + {capability}`")
            }
            _ => String::new(),
        }
    }

    /// The same for a bound that `bound_holds` found missing: a trait has to
    /// be published by the result itself.
    pub(super) fn unpublished_bound(&self, ty: Ty, missing: &str) -> String {
        match bound_of(missing) {
            bound @ ("Send" | "Share") => self.unpublished(ty, bound == "Share"),
            "Copy" => String::new(),
            bound if matches!(self.types.kind(ty), TyKind::Opaque(..)) => {
                let declared = self.types.opaque(ty).and_then(|(def, _)| self.opaque_decls.get(&def.carrier));
                let (bound, lacking) =
                    declared.map_or((bound.to_string(), Vec::new()), |&at| self.written_at(bound, at));
                let result = format!("{} + {bound}", self.types.display(ty));
                format!("; if what it hides does, declare the result `{result}`{}", after_imports(&lacking))
            }
            _ => String::new(),
        }
    }

    /// Checks what generic types ask of their arguments (12.5) where one is
    /// written.
    fn type_bounds(&mut self, needs: &mut Needs) -> Bounded {
        let (mut bounded, mut places) = (Bounded::default(), HashSet::new());
        for (ty, span) in std::mem::take(&mut self.written_types) {
            if places.insert((ty, span))
                && let Some(unmet) = self.unmet(ty, span, needs)
            {
                self.tell_unmet(&unmet, span);
                bounded.told.insert(ty);
                if !self.sources.file_of(span.start).derived() {
                    bounded.own.insert(ty);
                }
            }
        }
        bounded
    }

    /// Keeps an expression whose type holds one that lacks something, but
    /// for the types told where they are written.
    fn made_of(&mut self, e: &hir::Expr, bounded: &mut Bounded, needs: &mut Needs) {
        if bounded.met.contains(&e.ty) {
            return;
        }
        let mut parts = Vec::new();
        self.types.each_part(e.ty, &mut |part| {
            parts.push(part);
            true
        });
        let mut lacking = parts.clone();
        lacking.retain(|part| !bounded.met.contains(part) && !bounded.told.contains(part));
        let lacking: Vec<Unmet> = lacking.into_iter().filter_map(|part| self.unmet(part, e.span, needs)).collect();
        if lacking.is_empty() {
            bounded.met.extend(parts);
        }
        bounded.made.extend(lacking.into_iter().map(|unmet| Made {
            here: unmet.ty == e.ty
                && matches!(e.kind, hir::ExprKind::Record(_) | hir::ExprKind::Variant(..) | hir::ExprKind::Widen(_)),
            span: e.span,
            unmet,
        }));
    }

    /// Takes out what was told of the code derived for a type that holds one
    /// of `lacking`, or a map or set of a wrong key: the error is where the
    /// program wrote it.
    fn drop_derived(&mut self, lacking: &HashSet<Ty>) {
        if lacking.is_empty() && self.wrong_keys.is_empty() {
            return;
        }
        let holds = |ty: Ty| {
            let mut found = false;
            self.types.each_part(ty, &mut |part| {
                found |= lacking.contains(&part)
                    || matches!(self.types.kind(part), TyKind::Set(key) | TyKind::Map(key, _) if self.wrong_keys.contains(key));
                !found
            });
            found
        };
        let declared = |target: Ty| match (self.types.instance_of(target), self.types.kind(target)) {
            (Some((template, _)), _) => self.types.template(template).kind.as_ref(),
            (None, &TyKind::Adt(id)) => Some(&self.types.adt(id).kind),
            _ => None,
        };
        let derived = self.impls.iter().filter(|i| self.sources.file_of(i.span.start).derived());
        let wrong = derived.filter(|i| declared(i.target).is_some_and(|kind| kind.parts().into_iter().any(holds)));
        let wrong: Vec<Span> = wrong.map(|i| i.span).collect();
        let inside = |at: Span| wrong.iter().any(|span| span.start <= at.start && at.end <= span.end);
        self.diags.list.retain(|told| told.code != Some("E1105") || !told.span.is_some_and(inside));
        self.errors_counted.set((0, 0));
    }

    /// Tells of a type that lacks something at each literal that makes one,
    /// or else where it first shows, but where `refused` says it already.
    fn tell_made(&mut self, found: &[Made], refused: &HashSet<Span>) {
        let mut told: HashSet<Ty> = found.iter().filter(|m| refused.contains(&m.span)).map(|m| m.unmet.ty).collect();
        for made in found.iter().filter(|m| m.here && !refused.contains(&m.span)) {
            self.tell_unmet(&made.unmet, made.span);
            told.insert(made.unmet.ty);
        }
        for made in found {
            if told.insert(made.unmet.ty) {
                self.tell_unmet(&made.unmet, made.span);
            }
        }
    }

    /// The first argument of a generic type that lacks what the type asks.
    /// What depends on type parameters is asked of them.
    fn unmet(&mut self, ty: Ty, span: Span, needs: &mut Needs) -> Option<Unmet> {
        let (template, args) = self.types.instance_of(ty)?;
        let declared = self.types.template(template);
        if !declared.params.iter().any(|&param| self.bounds_something(param)) {
            return None;
        }
        if self.types.has_error(ty) {
            return None;
        }
        let (args, params, name) = (args.to_vec(), declared.params.clone(), declared.name.clone());
        let map: HashMap<Ty, Ty> = params.iter().copied().zip(args.iter().copied()).collect();
        for (param, actual) in params.into_iter().zip(args) {
            self.ask();
            let missing = self.bound_holds(param, actual, &map);
            let relied = self.relied.take().unwrap_or_default();
            if let Some(missing) = missing {
                return Some(Unmet { ty, param, actual, missing });
            }
            let of = self.types.display(param);
            needs.add(std::mem::take(&mut self.asked), span, None, |(_, share)| {
                format!("`{name}` requires `{}` of its `{of}`", capability(share))
            });
            self.rely(relied, span, &By("E1105", format!("`{name}` requires of its `{of}`")), needs);
        }
        None
    }

    /// Whether a type parameter has a bound.
    fn bounds_something(&self, param: Ty) -> bool {
        let capability = |def: &crate::types::ParamDef| def.copy || def.equatable || def.key || def.send || def.share;
        self.types.param(param).is_some_and(capability)
            || self.bounds.get(&param).is_some_and(|bounds| !bounds.is_empty())
            || self.call_bounds.contains_key(&param)
    }

    fn tell_unmet(&mut self, unmet: &Unmet, span: Span) {
        let &Unmet { ty, param, actual, ref missing } = unmet;
        let (template, _) = self.types.instance_of(ty).expect("a generic type");
        let name = self.types.template(template).name.clone();
        let shown = self.display(actual);
        let mut message = format!(
            "{shown} does not implement {missing}, which `{name}` requires of its `{}`",
            self.types.display(param)
        );
        // Generic code writes the bound, unless it gave up `Copy`.
        let declared = self.param_decls.get(&actual).copied().filter(|_| self.types.param(actual).is_some());
        let bound = bound_of(missing);
        let (bound, lacking) = declared.map_or((bound.to_string(), Vec::new()), |at| self.written_at(bound, at));
        let affine = |&span: &Span| bound == "Copy" && self.sources.slice(span).contains("~Copy");
        let fix = declared.filter(|at| !affine(at)).map(|_| self.with_bound(actual, &bound));
        match &fix {
            Some((bounded, _)) => message.push_str(&format!(": write `{bounded}`{}", after_imports(&lacking))),
            None => message.push_str(&self.unpublished_bound(actual, missing)),
        }
        self.diags.error("E1105", span, message);
        if let Some(&declared) = self.param_decls.get(&param) {
            self.diags.related(declared, format!("`{name}` asks it here"));
        }
        if let Some((_, Some(edit))) = fix {
            let import = |path: &String| (self.import_place(edit.0, path), format!("import {path}\n"));
            let edits = lacking.iter().map(import).chain([edit.clone()]).collect();
            self.diags.fix(format!("require `{bound}` of {shown}"), false, edits);
        }
    }

    /// A bound that names traits and types as the whole program does,
    /// `shapes.Named`, as the file of `at` writes it: by the name of its
    /// import there, and alone in its own module. With it, the modules the
    /// file does not import.
    fn written_at(&self, bound: &str, at: Span) -> (String, Vec<String>) {
        let own = &self.sources.file_of(at.start).module;
        let outside = |c: char| !(c.is_alphanumeric() || c == '_' || c == '.');
        let mut lacking = Vec::new();
        let mut written = String::new();
        for piece in bound.split_inclusive(outside) {
            let name = piece.trim_end_matches(outside);
            let shown = match name.rsplit_once('.') {
                Some((prefix, bare)) if format!("{prefix}.") == crate::modules::OWN_PREFIX => bare.to_string(),
                Some((prefix, bare)) => match self.module_path(prefix) {
                    Some(path) if path == *own => bare.to_string(),
                    Some(path) => {
                        let alias = self.imported_as(at, &path);
                        // A dependency is imported by the name its user gives it.
                        let named =
                            [own.as_str(), "std"].map(|p| p.split('.').next()).contains(&path.split('.').next());
                        if named && !self.imported(at, &path) && !lacking.contains(&path) {
                            lacking.push(path);
                        }
                        format!("{alias}.{bare}")
                    }
                    None => name.to_string(),
                },
                None => name.to_string(),
            };
            written.push_str(&shown);
            written.push_str(&piece[name.len()..]);
        }
        (written, lacking)
    }

    /// The path of the module whose declarations the program names with
    /// `prefix`: whole, or without `std` or the program's own package.
    fn module_path(&self, prefix: &str) -> Option<String> {
        let package = self.module_paths.first()?.first()?;
        let standard = format!("std.{prefix}");
        let paths = [prefix.to_string(), standard.clone(), format!("{package}.{prefix}")];
        let known = |path: &String| self.module_paths.iter().any(|p| p.join(".") == *path);
        paths.into_iter().find(known).or_else(|| crate::api::standard_modules().contains(&standard).then_some(standard))
    }

    /// The declaration of a type parameter with one bound more, and the edit
    /// that writes it where the program may be changed.
    fn with_bound(&self, param: Ty, bound: &str) -> (String, Option<(Span, String)>) {
        let declared = self.param_decls.get(&param).copied();
        let text = declared.map_or(self.types.display(param), |span| self.sources.slice(span).to_string());
        let added = if text.contains(':') { format!(" + {bound}") } else { format!(": {bound}") };
        let edit =
            declared.filter(|&span| self.editable(span)).map(|span| (Span::new(span.end, span.end), added.clone()));
        (format!("{text}{added}"), edit)
    }

    /// Points the diagnostic reported last to the places that ask, from the
    /// function called to the one whose body says why.
    fn tell_needs(&mut self, asked: Asked, needs: &Needs) {
        let mut next = Some(asked);
        while let Some((asked, need)) = next.and_then(|asked| Some((asked, needs.found.get(&asked)?))) {
            // Of derived code, the bound it meets is what somebody wrote.
            let written = (self.sources.file_of(need.span.start).derived())
                .then(|| self.askers.get(&asked).and_then(|by| self.param_decls.get(by)))
                .flatten()
                .filter(|&&span| self.editable(span));
            match written {
                Some(&span) => self.diags.related(span, format!("`{}` is required here", capability(asked.1))),
                None => self.diags.related(need.span, need.why.clone()),
            }
            next = need.from;
        }
    }

    /// What an expression asks, and the types it gives to parameters.
    fn needs_of(&mut self, e: &hir::Expr, needs: &mut Needs) {
        match &e.kind {
            hir::ExprKind::Call(Callee::Fn(id), types, _) | hir::ExprKind::FnValue(id, types) if !types.is_empty() => {
                let signature = &self.signatures[id.0 as usize];
                let (generics, name) = (signature.generics.clone(), signature.name.clone());
                self.given(&generics, types, &name, e.span, needs);
            }
            hir::ExprKind::Call(Callee::Trait(id, method), types, _) => {
                let signature = &self.traits[id.0 as usize].methods[*method as usize].signature;
                let (generics, name) = (signature.generics.clone(), signature.name.clone());
                self.given(&generics, types, &name, e.span, needs);
            }
            hir::ExprKind::Spawn(call) => {
                if let hir::ExprKind::Erase(closure, _) = &call.kind {
                    self.crosses(closure.ty, e.span, "`spawn` moves it into another task", needs);
                }
                if let TyKind::Fn(_, result, ..) = *self.types.kind(call.ty) {
                    self.crosses(result, e.span, "the task's result goes back to its `Join`", needs);
                }
            }
            hir::ExprKind::Erase(closure, _) => {
                self.crosses(closure.ty, e.span, "any task may call the function that captures it", needs)
            }
            hir::ExprKind::TaskOp(hir::TaskOp::Channel, _) => {
                self.crosses(e.ty, e.span, "a channel carries it between tasks", needs)
            }
            // What monomorphization displays, by implementations that may ask.
            hir::ExprKind::Interpolate(segments) => {
                for segment in segments {
                    if let hir::Segment::Value(value) = segment {
                        self.shows(value.ty, value.span, needs);
                    }
                }
            }
            hir::ExprKind::ArrayOp(hir::ArrayOp::Join, operands) => self.shows(operands[0].ty, e.span, needs),
            _ => {}
        }
    }

    /// The checker has reported a type that cannot cross; the parameters it
    /// holds are left to whoever gives them a type.
    fn crosses(&mut self, ty: Ty, span: Span, why: &str, needs: &mut Needs) {
        let mut open = Vec::new();
        self.types.capability(ty, false, &mut open);
        needs.add(open, span, None, |_| why.into());
    }

    fn shows(&mut self, ty: Ty, span: Span, needs: &mut Needs) {
        self.asked.clear();
        self.satisfies(ty, DISPLAY, &[]);
        needs.add(std::mem::take(&mut self.asked), span, None, |(_, share)| {
            format!("its `Display` requires `{}`", capability(share))
        });
    }

    fn given(&mut self, generics: &[Ty], types: &[Ty], callee: &str, span: Span, needs: &mut Needs) {
        let map: HashMap<Ty, Ty> = generics.iter().copied().zip(types.iter().copied()).collect();
        for (&param, &actual) in generics.iter().zip(types) {
            if self.types.has_error(actual) {
                continue;
            }
            let mut held = Vec::new();
            self.types.params_in(actual, &mut held);
            // The bounds written were checked of what is known; what they ask
            // of a parameter inside is asked of it.
            if !held.is_empty() {
                self.asked.clear();
                self.bound_holds(param, actual, &map);
                let name = self.types.display(param);
                needs.add(std::mem::take(&mut self.asked), span, None, |(_, share)| {
                    format!("`{callee}` requires `{}` of its `{name}`", capability(share))
                });
            }
            let given = Given { actual, span, callee: callee.into(), relied: None };
            needs.given.entry(param).or_default().push(given);
        }
    }

    /// The parameters whose bounds must be written.
    fn written_parameters(&self, derived: &HashSet<Ty>) -> HashMap<Ty, Written> {
        let mut written = HashMap::new();
        for (_, named) in self.type_names.iter() {
            if let &TypeName::Template(template) = named {
                let declared = self.types.template(template);
                let owner = || Written::Type(declared.name.clone());
                written.extend(declared.params.iter().map(|&param| (param, owner())));
            }
        }
        for def in &self.traits {
            written.insert(def.self_param, Written::Implementer(def.name.clone(), def.params.clone()));
            written.extend(def.params.iter().map(|&param| (param, Written::Trait(def.name.clone()))));
            for method in def.methods.iter().filter(|method| !method.outside) {
                let own = method.signature.generics.iter().skip(1 + def.params.len());
                let place = || Written::Method(method.signature.name.clone(), true);
                written.extend(own.map(|&param| (param, place())));
            }
        }
        for implementation in &self.impls {
            written.extend(implementation.generics.iter().map(|&param| (param, Written::Impl)));
            let def = &self.traits[implementation.trait_id.0 as usize];
            for (id, declared) in implementation.methods.iter().zip(&def.methods) {
                let Some(id) = id else { continue };
                let method = &self.signatures[id.0 as usize];
                let own = method.generics.iter().skip(implementation.generics.len());
                let place = || Written::Method(method.name.clone(), self.editable(declared.span));
                written.extend(own.map(|&param| (param, place())));
            }
        }
        written.retain(|param, _| !derived.contains(param));
        written
    }

    /// Whether what `span` holds is the program's to change.
    fn editable(&self, span: Span) -> bool {
        span != Span::default() && self.sources.file_of(span.start).editable()
    }

    /// Refuses a need of a parameter whose bounds must be written, or its
    /// two where one place asks `both`.
    fn unwritten(&mut self, asked: Asked, both: bool, place: &Written, needs: &Needs) {
        let (param, share) = asked;
        let name = self.types.display(param);
        let (needed, capability) = match both {
            true => ("`Send` and `Share`".to_string(), "Send + Share"),
            false => (format!("`{}`", capability(share)), capability(share)),
        };
        let (bounded, edit) = self.with_bound(param, capability);
        let message = match place {
            Written::Impl => format!(
                "this needs `{name}` to be {needed}, and what uses a trait does not see the body of its `impl`: write `impl[{bounded}]`"
            ),
            Written::Method(method, false) => format!(
                "this needs `{name}` to be {needed}, which `{method}` does not ask of it, and its trait is not the program's to change: keep `{name}` out of tasks, channels and `fn(...)` values here"
            ),
            Written::Method(method, true) => format!(
                "this needs `{name}` to be {needed}, and what calls `{method}` does not see which body runs: write `{bounded}` where the trait declares it, and in its implementations"
            ),
            Written::Trait(owner) => format!(
                "this needs `{name}` to be {needed}, and what uses `{owner}` does not see this body: write `trait {owner}[{bounded}]`"
            ),
            Written::Type(owner) => format!(
                "this needs `{name}` to be {needed}, which a type's declaration says: write `{owner}[{bounded}]` there"
            ),
            Written::Implementer(owner, params) => {
                let names: Vec<String> = params.iter().map(|&p| self.types.display(p)).collect();
                let declared = |p: &Ty| self.param_decls.get(p).map(|&span| self.sources.slice(span).to_string());
                let binders: String = params.iter().filter_map(declared).map(|p| p + ", ").collect();
                let own = ["T", "U", "V", "W"].into_iter().find(|own| names.iter().all(|name| name != own));
                let own = own.unwrap_or("Own");
                let args = if names.is_empty() { String::new() } else { format!("[{}]", names.join(", ")) };
                format!(
                    "this needs every type that implements `{owner}` to be {needed}, and nothing says so: move it to a function, as `fn work[{binders}{own}: {owner}{args} + {capability}](value: {own})`"
                )
            }
        };
        let need = &needs.found[&asked];
        self.diags.error("E1105", need.span, message);
        if let Some(edit) = edit
            && !matches!(place, Written::Method(_, false))
        {
            self.diags.fix(format!("require {needed} of `{name}`"), false, vec![edit]);
        }
        self.tell_needs(asked, needs);
    }
}
