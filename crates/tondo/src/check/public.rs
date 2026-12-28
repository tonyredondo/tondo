//! What the package's public declarations ask and give, with every name
//! resolved, which `tondo api --diff` compares (`crate::apimodel`).

use super::*;
use crate::apimodel::{Declared, Fact};
use std::collections::BTreeSet;

/// What a type can do of itself, by its parts.
const ABILITIES: [&str; 6] = ["Copy", "Equatable", "Key", "Send", "Share", "Display"];

/// The facts of a declaration as they are found, with its type parameters
/// by their places: `T` is no other than `U`.
pub(super) struct Finding {
    pub(super) declared: Declared,
    places: HashMap<Ty, Ty>,
    /// Whether every name so far resolved.
    pub(super) resolved: bool,
}

impl Default for Finding {
    fn default() -> Finding {
        Finding { declared: Declared::default(), places: HashMap::new(), resolved: true }
    }
}

impl Finding {
    fn fact(&mut self, of: impl Into<String>, fact: Fact) {
        self.declared.facts.insert(of.into(), fact);
    }

    fn is(&mut self, of: impl Into<String>, is: impl Into<String>) {
        self.fact(of, Fact::Is(is.into()));
    }
}

impl Checker<'_> {
    /// Leaves in the index, by where each starts, what the package's public
    /// declarations are to who uses them. One whose names do not all resolve
    /// is not there.
    pub(super) fn index_public(&mut self, items: &[ast::Item], bodies: &[&ast::FnDecl], functions: &[hir::Function]) {
        if self.index.as_ref().is_none_or(|index| index.public.is_none()) {
            return;
        }
        let functions: HashMap<u32, (FnId, u32)> = bodies
            .iter()
            .zip(functions)
            .zip(0..)
            .map(|((f, made), id)| (f.span.start, (FnId(id), made.needs)))
            .collect();
        let (mut found, mut types) = (HashMap::new(), Vec::new());
        for item in items {
            let (module, span) = match item {
                ast::Item::Fn(f) if f.public => (f.module, f.span),
                ast::Item::Type(t) if t.public => (t.module, t.span),
                ast::Item::Enum(e) if e.public => (e.module, e.span),
                ast::Item::Trait(t) if t.public => (t.module, t.span),
                ast::Item::Alias(a) if a.public => (a.module, a.span),
                ast::Item::Const(c) if c.public => (c.module, c.span),
                ast::Item::Impl(i) => (i.module, i.span),
                _ => continue,
            };
            let own = self.module_paths[module as usize].first() == self.module_paths[0].first();
            if !own || self.sources.file_of(span.start).derived() {
                continue;
            }
            let outer = self.enter(module);
            let mut finding = Finding::default();
            self.public_item(item, &functions, &mut finding);
            if let ast::Item::Type(ast::TypeDecl { name, .. }) | ast::Item::Enum(ast::EnumDecl { name, .. }) = item {
                types.extend(self.nominal(&name.name).map(|(ty, _)| ty));
            }
            self.enter(outer);
            if finding.resolved {
                found.insert(span.start, finding.declared);
            }
        }
        if let Some(index) = &mut self.index {
            index.public = Some(found);
        }
        self.index_givers(types);
    }

    /// The type that a name declares, as its own type parameters make it, and
    /// those.
    fn nominal(&mut self, name: &str) -> Option<(Ty, Vec<Ty>)> {
        match self.type_names.get(name) {
            Some(&TypeName::Nominal(ty)) => Some((ty, Vec::new())),
            Some(&TypeName::Template(template)) => {
                let params = self.types.template(template).params.clone();
                Some((self.types.instantiate(template, params.clone()), params))
            }
            _ => None,
        }
    }

    fn public_item(&mut self, item: &ast::Item, functions: &HashMap<u32, (FnId, u32)>, to: &mut Finding) {
        match item {
            ast::Item::Fn(f) => {
                to.declared.of = f.owner.as_ref().map(|owner| self.path_of(&owner.name, f.module));
                if let Some(&(id, needs)) = functions.get(&f.span.start) {
                    let signature = self.signatures[id.0 as usize].clone();
                    self.place_params("", &signature.generics, 0, to);
                    self.public_fn("", f, &signature, to);
                    let named = crate::target::FEATURE_NAMES.iter().enumerate();
                    let needs = named.filter(|(bit, _)| needs & (1 << bit) != 0).map(|(_, name)| name.to_string());
                    to.fact("features", Fact::Needs(needs.collect()));
                } else if let Some(&ModuleName::Extern(id)) = self.names.get(&f.name.name) {
                    let (params, result) = (self.externs[id as usize].params.clone(), self.externs[id as usize].result);
                    self.public_params("", f, &params, to);
                    self.public_type("result", result, to);
                } else {
                    to.resolved = false;
                }
            }
            ast::Item::Type(_) | ast::Item::Enum(_) => self.public_nominal(item, to),
            ast::Item::Trait(t) => {
                to.declared.of = Some(self.path_of(&t.name.name, t.module));
                let Some(&id) = self.trait_names.get(&t.name.name) else {
                    to.resolved = false;
                    return;
                };
                let def = &self.traits[id.0 as usize];
                let (params, requires) = (def.params.clone(), def.requires.clone());
                let methods: Vec<(Span, Signature)> =
                    def.methods.iter().map(|m| (m.span, m.signature.clone())).collect();
                to.resolved &= requires.len() == t.requires.len();
                self.place_params("", &params, 0, to);
                self.public_bounds("", &params, false, to);
                let requires: BTreeSet<String> =
                    requires.iter().map(|required| self.trait_path(required, to)).collect();
                to.is("requires", listed(requires));
                // What a plugin is loaded as, or another interface requires.
                let made = [("ffi.Interface", self.is_interface(t)), ("plugin.Contract", self.is_contract(t))];
                for (name, made) in made {
                    to.fact(format!("can {name}"), Fact::Can(made.then(BTreeSet::new)));
                }
                for f in &t.methods {
                    let of = format!("method `{}`: ", f.name.name);
                    let Some((_, signature)) = methods.iter().find(|(span, _)| *span == f.name.span) else {
                        to.resolved = false;
                        continue;
                    };
                    self.place_params(&of, &signature.generics[1 + params.len()..], params.len(), to);
                    self.public_fn(&of, f, signature, to);
                    to.fact(format!("{of}body"), Fact::May(f.body.is_some()));
                }
                if self.is_contract(t)
                    && let Some(text) = self.contract_text(&t.name.name)
                {
                    to.fact("crosses", Fact::Crosses(text));
                }
                // A table of C has them in their order, and so has a contract.
                let counts = self.is_interface(t) || self.is_contract(t);
                let names = t.methods.iter().map(|f| f.name.name.clone()).collect();
                to.fact("order", Fact::Order { of: "methods", names, counts });
            }
            ast::Item::Alias(a) => {
                let target = self.resolve_type(&a.target);
                self.public_type("target", target, to);
            }
            ast::Item::Const(c) => {
                to.declared.of = c.owner.as_ref().map(|owner| self.path_of(&owner.name, c.module));
                let ty = c.ty.as_ref().map_or(Ty::ERROR, |ty| self.resolve_type(ty));
                self.public_type("type", ty, to);
            }
            ast::Item::Impl(i) => {
                let Some(at) = self.impls.iter().position(|def| def.span == i.span) else {
                    to.resolved = false;
                    return;
                };
                let target = self.impls[at].target;
                let generics = self.place_impl(at, to);
                self.public_bounds("", &generics, false, to);
                let is = self.trait_for(at, to);
                let of = is.split(" for ").next().unwrap_or_default().to_string();
                to.declared.is = Some(is);
                // For a type of others, as `Int`, it is one more of its trait.
                let package = self.module_paths[0].first();
                let own =
                    self.nominal_path(target).filter(|path| path.split('.').next() == package.map(|p| p.as_str()));
                to.declared.of = own.or_else(|| of.split('[').next().map(str::to_string));
            }
            ast::Item::Test(_) | ast::Item::Derive(_) => {}
        }
    }

    /// A record, an enum or a newtype.
    fn public_nominal(&mut self, item: &ast::Item, to: &mut Finding) {
        let (name, module) = match item {
            ast::Item::Type(t) => (&t.name.name, t.module),
            ast::Item::Enum(e) => (&e.name.name, e.module),
            _ => return,
        };
        to.declared.of = Some(self.path_of(name, module));
        let Some((ty, params)) = self.nominal(name) else {
            to.resolved = false;
            return;
        };
        self.place_params("", &params, 0, to);
        self.public_bounds("", &params, false, to);
        let TyKind::Adt(id) = *self.types.kind(ty) else { return };
        // A context of who uses it logs no field that is `@secret`.
        to.fact("can be logged", Fact::Can((!secret_type(item)).then(BTreeSet::new)));
        match (item, self.types.adt(id).kind.clone()) {
            (ast::Item::Type(t), AdtKind::Newtype(inner)) => {
                to.is("kind", if t.foreign { "extern newtype" } else { "newtype" });
                self.public_type("value", inner, to);
            }
            (ast::Item::Type(t), AdtKind::Record(found)) => {
                let kind = match (&t.body, t.foreign) {
                    (ast::TypeBody::Opaque, _) => "opaque",
                    (_, true) => "extern record",
                    _ if t.context => "context",
                    _ if t.annotation => "annotation",
                    _ => "record",
                };
                to.is("kind", kind);
                if let ast::TypeBody::Record(fields) = &t.body {
                    // The arguments of an annotation go by their places, and
                    // C has the fields where they are.
                    self.public_fields("", fields, &found, t.annotation || t.foreign, to);
                }
            }
            (ast::Item::Enum(e), AdtKind::Enum(found)) => {
                to.is("kind", "enum");
                let names = e.variants.iter().map(|v| v.name.name.clone()).collect();
                to.fact("order", Fact::Order { of: "cases", names, counts: false });
                to.resolved &= e.variants.len() == found.len();
                for (variant, found) in e.variants.iter().zip(found) {
                    let of = format!("case `{}`", variant.name.name);
                    self.annotated(&format!("{of}: annotations"), &variant.annotations, &variant.uses, to);
                    match (&variant.payload, found.payload) {
                        (ast::VariantPayload::Record(fields), Payload::Record(found)) => {
                            self.public_fields(&format!("{of}: "), fields, &found, false, to)
                        }
                        (_, payload) => {
                            for (at, ty) in payload.types().into_iter().enumerate() {
                                self.public_type(format!("{of}: {at}"), ty, to);
                            }
                        }
                    }
                }
            }
            _ => to.resolved = false,
        }
        if to.resolved {
            self.public_abilities(ty, &params, to);
        }
    }

    fn public_fields(&mut self, of: &str, fields: &[ast::FieldDecl], found: &[Field], counts: bool, to: &mut Finding) {
        for field in fields.iter().filter(|field| !field.private) {
            let name = format!("{of}field `{}`", field.name.name);
            let ty = found.iter().find(|found| found.name == field.name.name).map_or(Ty::ERROR, |found| found.ty);
            self.public_type(&name, ty, to);
            to.fact(format!("{name}: default"), Fact::May(field.default.is_some()));
            self.annotated(&format!("{name}: annotations"), &field.annotations, &field.uses, to);
        }
        let names = fields.iter().filter(|field| !field.private).map(|field| field.name.name.clone()).collect();
        to.fact(format!("{of}order"), Fact::Order { of: "fields", names, counts });
        // Another module may write the record as a literal while every field
        // that it cannot name has a value.
        if fields.iter().any(|field| field.private) {
            let given = fields.iter().all(|field| !field.private || field.default.is_some());
            to.fact(format!("{of}private fields"), Fact::May(given));
        }
    }

    /// The annotations of a field or a case: where each of the program's is
    /// declared, and their arguments and the language's as they are written.
    fn annotated(&self, of: &str, annotations: &[ast::Annotation], uses: &[ast::AnnotationUse], to: &mut Finding) {
        let mut paths = Vec::new();
        let mut written: Vec<String> =
            annotations.iter().map(|a| crate::api::one_line(self.sources.slice(a.span))).collect();
        for annotation in uses {
            let [name] = annotation.path.as_slice() else {
                to.resolved = false;
                continue;
            };
            let Some(&TypeName::Nominal(ty)) = self.type_names.get(&name.name) else {
                to.resolved = false;
                continue;
            };
            let path = self.nominal_path(ty).unwrap_or_default();
            let used = crate::api::one_line(self.sources.slice(annotation.span));
            written.push(used.find('(').map_or("()", |at| &used[at..]).to_string());
            paths.push(path.clone());
            to.declared.names.insert(path);
        }
        to.is(of, paths.join(" "));
        to.fact(format!("{of} as written"), Fact::Written(written.join(" ")));
    }

    fn public_fn(&mut self, of: &str, f: &ast::FnDecl, signature: &Signature, to: &mut Finding) {
        let own = signature.generics.len().saturating_sub(f.owner_generics.len() + f.generics.len());
        // Those of a trait's method are for who implements it too.
        self.public_bounds(of, &signature.generics[own..], of.is_empty(), to);
        self.public_params(of, f, &signature.params, to);
        let (value, error) = match *self.types.kind(signature.result) {
            TyKind::Result(value, error) if self.types.opaque(value).is_some() => (value, Some(error)),
            _ => (signature.result, None),
        };
        match self.types.opaque(value).map(|(def, _)| def.carrier) {
            // Who uses an `impl` result has its bounds, and not its type.
            Some(carrier) => {
                let (bounds, _) = self.bounds_as_said(carrier, to);
                let mut methods = BTreeSet::new();
                // Those that one of them requires it does not have (language 12.8).
                for promised in self.bounds.get(&carrier).cloned().unwrap_or_default() {
                    let named = self.traits[promised.0.0 as usize].methods.iter().map(|method| method.name.clone());
                    let named: Vec<String> = named.collect();
                    let path = self.trait_path(&promised, to);
                    methods.extend(named.into_iter().map(|method| (method, path.clone())));
                }
                to.fact(format!("{of}result"), Fact::Promises { bounds, methods });
                if let Some(error) = error {
                    self.public_type(format!("{of}error"), error, to);
                }
            }
            None => self.public_type(format!("{of}result"), value, to),
        }
    }

    fn public_params(&mut self, of: &str, f: &ast::FnDecl, params: &[Ty], to: &mut Finding) {
        let foreign = f.foreign.as_ref().map(|foreign| if foreign.variadic { " extern ..." } else { " extern" });
        let called = if f.is_unsafe { "unsafe" } else { "safe" };
        to.is(format!("{of}call"), format!("{called}{}", foreign.unwrap_or_default()));
        to.resolved &= f.params.len() == params.len();
        for ((at, param), &ty) in f.params.iter().enumerate().zip(params) {
            let name = format!("{of}parameter {at}");
            self.public_type(&name, ty, to);
            to.is(format!("{name}: name"), &param.name.name);
            let variadic = if param.variadic { "..." } else { "" };
            to.is(format!("{name}: mode"), format!("{}{variadic}", param.mode.keyword()));
            to.fact(format!("{name}: default"), Fact::May(param.default.is_some()));
        }
    }

    /// What an `impl` is of: its trait and its target.
    pub(super) fn impl_path(&mut self, at: usize) -> String {
        let mut to = Finding::default();
        self.place_impl(at, &mut to);
        self.trait_for(at, &mut to)
    }

    /// Gives the type parameters of an `impl` their places.
    fn place_impl(&mut self, at: usize, to: &mut Finding) -> Vec<Ty> {
        let def = &self.impls[at];
        let generics = self.by_target(&def.generics, def.target, &def.trait_args);
        self.place_params("", &generics, 0, to);
        generics
    }

    fn trait_for(&mut self, at: usize, to: &mut Finding) -> String {
        let def = &self.impls[at];
        let (of, target) = ((def.trait_id, def.trait_args.clone()), def.target);
        format!("{} for {}", self.trait_path(&of, to), self.written_whole(target, to))
    }

    /// The type parameters of an `impl` by where they stand in its target and
    /// then in its trait, as the order it declares them in says nothing.
    fn by_target(&self, generics: &[Ty], target: Ty, args: &[Ty]) -> Vec<Ty> {
        let mut found = Vec::new();
        for &ty in [target].iter().chain(args).chain(generics) {
            self.types.params_in(ty, &mut found);
        }
        let mut seen = HashSet::new();
        found.into_iter().filter(|param| generics.contains(param) && seen.insert(*param)).collect()
    }

    /// Gives type parameters their places, from `first` on, and leaves the
    /// names that they have there: those of a trait's method, `of`, come after
    /// the trait's.
    pub(super) fn place_params(&mut self, of: &str, params: &[Ty], first: usize, to: &mut Finding) {
        let named = |&param: &Ty| self.types.param(param).map_or(String::new(), |def| def.name.clone());
        to.declared.params.insert(of.trim_end_matches(": ").to_string(), params.iter().map(named).collect());
        self.place_from(params, first, to);
    }

    fn place_from(&mut self, params: &[Ty], first: usize, to: &mut Finding) {
        for (at, &param) in params.iter().enumerate() {
            let place = self.types.declare_param(format!("#{}", first + at));
            to.places.insert(param, place);
        }
    }

    fn public_type(&mut self, of: impl Into<String>, ty: Ty, to: &mut Finding) {
        let written = self.written_whole(ty, to);
        to.is(of, written);
    }

    /// A type with where each name in it is declared.
    pub(super) fn written_whole(&mut self, ty: Ty, to: &mut Finding) -> String {
        to.resolved &= !self.unresolved(ty, &mut HashSet::new());
        let placed = self.types.subst(ty, &to.places);
        let (written, names) = crate::modules::identified(&self.types.whole(placed));
        to.declared.names.extend(names);
        written
    }

    /// Whether an error left a type, or a part of it, without one.
    fn unresolved(&self, ty: Ty, seen: &mut HashSet<Ty>) -> bool {
        if self.types.has_error(ty) {
            return true;
        }
        if !seen.insert(ty) {
            return false;
        }
        let args = self.types.instance_of(ty).map_or(Vec::new(), |(_, args)| args.to_vec());
        let parts = self.types.components(ty).or_else(|| self.types.variants(ty).map(|cases| cases.concat()));
        args.into_iter().chain(parts.into_iter().flatten()).any(|part| self.unresolved(part, seen))
    }

    pub(super) fn trait_path(&mut self, (id, args): &(TraitId, Vec<Ty>), to: &mut Finding) -> String {
        let name = self.traits[id.0 as usize].name.clone();
        let path = match self.trait_modules.get(id) {
            Some(&module) => self.path_of(&name, module),
            None => name,
        };
        to.declared.names.insert(path.clone());
        let args: Vec<String> = args.iter().map(|&arg| self.written_whole(arg, to)).collect();
        if args.is_empty() { path } else { format!("{path}[{}]", args.join(", ")) }
    }

    /// The path of what a module declares under `name`, which the linker may
    /// have written with the module's.
    pub(super) fn path_of(&self, name: &str, module: u32) -> String {
        let bare = name.rsplit('.').next().unwrap_or(name);
        format!("{}.{bare}", self.module_paths[module as usize].join("."))
    }

    pub(super) fn nominal_path(&self, ty: Ty) -> Option<String> {
        let TyKind::Adt(id) = *self.types.kind(ty) else { return None };
        Some(crate::modules::identified(&self.types.whole_name(id)).0)
    }

    fn public_bounds(&mut self, of: &str, params: &[Ty], function: bool, to: &mut Finding) {
        for (at, &param) in params.iter().enumerate() {
            let (written, needed) = self.bounds_as_said(param, to);
            to.fact(format!("{of}type parameter {at}"), Fact::Bounds { written, needed, function });
        }
    }

    /// The bounds of a type parameter: those it declares and those that only
    /// a body needs.
    pub(super) fn bounds_as_said(&mut self, param: Ty, to: &mut Finding) -> (BTreeSet<String>, BTreeSet<String>) {
        let (mut written, mut needed) = (BTreeSet::new(), BTreeSet::new());
        let Some(def) = self.types.param(param) else { return (written, needed) };
        let has = [def.copy, def.equatable, def.key, def.send, def.share];
        let end = self.param_decls.get(&param).map(|span| span.end);
        let index = self.index.as_ref();
        let found = index.and_then(|index| index.needs.iter().find(|(at, _)| Some(*at) == end)).map(|(_, bound)| bound);
        for (name, _) in ABILITIES.iter().zip(has).filter(|(_, has)| *has) {
            let by_body = found.is_some_and(|bound| bound.split([' ', ':', '+']).any(|word| word == *name));
            if by_body { &mut needed } else { &mut written }.insert(name.to_string());
        }
        for bound in self.bounds.get(&param).cloned().unwrap_or_default() {
            written.insert(self.trait_path(&bound, to));
        }
        if let Some((protocol, signature)) = self.call_bounds.get(&param).copied() {
            written.insert(format!("{protocol:?}[{}]", self.written_whole(signature, to)));
        }
        (written, needed)
    }

    /// What a type can do that its declaration does not say: by its parts,
    /// the private ones too, and by the implementations that the compiler
    /// writes when they allow them. The result is all that is told of a part
    /// that is private (7.6).
    fn public_abilities(&mut self, ty: Ty, params: &[Ty], to: &mut Finding) {
        // Every type parameter able to do all, and then all but one thing at
        // a time: what the type cannot do then, it needs of that one.
        let all = self.with_params(ty, params, None);
        let mut can: Vec<Option<BTreeSet<String>>> =
            self.abilities(all).into_iter().map(|able| able.then(BTreeSet::new)).collect();
        for (at, &param) in params.iter().enumerate() {
            let has = self
                .types
                .param(param)
                .map_or([false; 5], |def| [def.copy, def.equatable, def.key, def.send, def.share]);
            for (lacks, name) in ABILITIES.iter().enumerate() {
                // What the type asks of it, it has.
                if has.get(lacks) == Some(&true) {
                    continue;
                }
                let without = self.with_params(ty, params, Some((at, lacks)));
                for (can, able) in can.iter_mut().zip(self.abilities(without)) {
                    if let (Some(needs), false) = (can, able) {
                        needs.insert(format!("#{at}: {name}"));
                    }
                }
            }
        }
        for (name, can) in ABILITIES.iter().zip(can) {
            to.fact(format!("can {name}"), Fact::Can(can));
        }
        // Whether the compiler writes it or the program does, it can. Every
        // type has `Reflect`, once a program uses it.
        let coded = ["serialization.Encode", "serialization.Decode"].map(|name| self.trait_names.get(name).copied());
        let written: Vec<(TraitId, Vec<Ty>, Option<Vec<Ty>>)> = self
            .impls
            .iter()
            .filter(|def| coded.contains(&Some(def.trait_id)) && self.head(def.target) == self.head(ty))
            .map(|def| {
                let generics = self.by_target(&def.generics, def.target, &def.trait_args);
                // One for `Box[Int]` ends the compiler's for every other.
                let args = self.types.instance_of(def.target).map_or(&[][..], |(_, args)| args);
                let all =
                    args.iter().enumerate().all(|(at, arg)| def.generics.contains(arg) && !args[..at].contains(arg));
                (def.trait_id, def.trait_args.clone(), all.then_some(generics))
            })
            .collect();
        for (id, args, generics) in written {
            let outer = std::mem::take(&mut to.places);
            let (every, generics) = (generics.is_some(), generics.unwrap_or_default());
            self.place_from(&generics, 0, to);
            let name = self.trait_path(&(id, args), to);
            let mut needs = BTreeSet::new();
            for (at, &param) in generics.iter().enumerate() {
                let (bounds, _) = self.bounds_as_said(param, to);
                needs.extend(bounds.into_iter().map(|bound| format!("#{at}: {bound}")));
            }
            to.places = outer;
            to.fact(format!("can {name}"), Fact::Can(every.then_some(needs)));
        }
    }

    /// `ty` with type parameters that can do all of `ABILITIES`, but for the
    /// one at a place, which lacks one.
    fn with_params(&mut self, ty: Ty, params: &[Ty], lacking: Option<(usize, usize)>) -> Ty {
        let mut map = HashMap::new();
        for (at, &param) in params.iter().enumerate() {
            let able = self.types.declare_param(format!("#{at}"));
            let has = |ability: usize| lacking != Some((at, ability));
            let def = self.types.param_mut(able);
            // A key is equatable, so what is not equatable is no key.
            (def.copy, def.equatable, def.key) = (has(0), has(1), has(1) && has(2));
            (def.send, def.share) = (has(3), has(4));
            if has(5) {
                self.bounds.insert(able, vec![(DISPLAY, Vec::new())]);
            }
            map.insert(param, able);
        }
        self.types.subst(ty, &map)
    }

    fn abilities(&mut self, ty: Ty) -> [bool; 6] {
        let [send, share] = [false, true].map(|share| {
            let mut open = Vec::new();
            self.types.capability(ty, share, &mut open).is_none() && open.is_empty()
        });
        // An `impl Display` that the module writes says its own bounds.
        let shows = self.impl_candidates(DISPLAY, ty).into_iter().any(|index| {
            let def = &self.impls[index];
            self.head(def.target) == self.head(ty) && !self.sources.file_of(def.span.start).derived()
        });
        let shown = shows || self.satisfies(ty, DISPLAY, &[]);
        [self.types.is_copy(ty), self.types.is_equatable(ty), self.types.is_key(ty), send, share, shown]
    }
}

/// A set of bounds, whose order says nothing (12.5).
fn listed(bounds: BTreeSet<String>) -> String {
    bounds.into_iter().collect::<Vec<_>>().join(" + ")
}
