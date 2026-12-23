//! What a generic body needs of its type parameters (16.13). A body that
//! moves a `T` to another task needs `T` to be `Send`, and so does one that
//! gives it to a function that needs it. Nothing makes its author write it:
//! it is found here once every body is checked, taken from each function to
//! those that use it, and checked where a type is given.
//!
//! A parameter whose use does not say which body runs has to be written: a
//! trait's method is called without knowing its implementation. The compiler
//! writes some itself, and nobody can edit those: what they need is found,
//! and then each use of their trait is asked again.

use super::*;
use std::collections::hash_map::Entry;

/// A type parameter and whether it must be `Share`, or else `Send`.
pub(super) type Asked = (Ty, bool);

/// What a signature asks of type parameters.
pub(super) struct Opened {
    asked: Vec<Asked>,
    span: Span,
    why: &'static str,
}

/// The first place of a body that asks for it.
struct Need {
    span: Span,
    why: String,
    /// What the function used there asks of its own parameter.
    from: Option<Asked>,
}

/// A type given to a parameter of the function `callee`.
struct Given {
    actual: Ty,
    span: Span,
    callee: String,
}

#[derive(Default)]
struct Needs {
    found: HashMap<Asked, Need>,
    order: Vec<Asked>,
    given: HashMap<Ty, Vec<Given>>,
    /// The methods that the function looked at calls only where the types
    /// given can (`ReflectOp::Callable`).
    reflected: HashSet<FnId>,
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
}

fn capability(share: bool) -> &'static str {
    if share { "Share" } else { "Send" }
}

impl Checker<'_> {
    /// Keeps what a signature asks, which `bound_holds` has just found.
    pub(super) fn open(&mut self, span: Span, why: &'static str) {
        if !self.asked.is_empty() {
            let asked = std::mem::take(&mut self.asked);
            self.opened.push(Opened { asked, span, why });
        }
    }

    /// Finds what each body needs of its type parameters, checks it of
    /// every type given to them, and leaves it with what they declare.
    pub(super) fn check_needs(&mut self, functions: &[hir::Function]) {
        let mut needs = Needs::default();
        for Opened { asked, span, why } in std::mem::take(&mut self.opened) {
            needs.add(asked, span, None, |_| why.into());
        }
        let derived = self.derived_parameters();
        let written = self.written_parameters(&derived);
        for function in functions {
            needs.reflected.clear();
            each_expr(&function.body, &mut |e| self.needs_of(e, &mut needs));
        }
        let (mut next, mut renewed, mut refused) = (0, None, HashSet::new());
        loop {
            let Some(&asked) = needs.order.get(next) else {
                // What was found of a derived `impl` is one of its bounds now.
                let Some(asked) = renewed.take() else { break };
                for function in functions {
                    each_expr(&function.body, &mut |e| self.asked_again(e, asked, &mut refused, &mut needs));
                }
                continue;
            };
            next += 1;
            let (param, share) = asked;
            if derived.contains(&param) {
                renewed = Some(asked);
            }
            if let Some(place) = written.get(&param) {
                self.unwritten(asked, place, &needs);
                continue;
            }
            for given in needs.given.remove(&param).unwrap_or_default() {
                let mut open = Vec::new();
                let missing = self.types.capability(given.actual, share, &mut open);
                let name = self.types.display(param);
                needs.add(open, given.span, Some(asked), |(_, share)| {
                    format!("`{}` needs `{}` of its `{name}`", given.callee, capability(share))
                });
                if missing.is_some() {
                    let message = format!(
                        "{} does not implement `{}`, which `{}` requires of `{name}`{}",
                        self.display(given.actual),
                        capability(share),
                        given.callee,
                        self.unpublished(given.actual, share)
                    );
                    self.diags.error("E1105", given.span, message);
                    self.tell_needs(asked, &needs);
                }
                needs.given.entry(param).or_default().push(given);
            }
            let def = self.types.param_mut(param);
            if share { def.share = true } else { def.send = true }
        }
        self.index_needs(&needs, &written);
    }

    /// The type parameters of the implementations the compiler wrote.
    fn derived_parameters(&self) -> HashSet<Ty> {
        let derived = |i: &&ImplDef| self.sources.file_of(i.span.start).derived();
        self.impls.iter().filter(derived).flat_map(|i| i.generics.iter().copied()).collect()
    }

    /// Asks a function's bounds again of the types given to it, now that an
    /// implementation needs `asked`.
    fn asked_again(&mut self, e: &hir::Expr, asked: Asked, refused: &mut HashSet<Span>, needs: &mut Needs) {
        let (signature, types, implements) = match &e.kind {
            hir::ExprKind::Call(Callee::Fn(id), types, _) | hir::ExprKind::FnValue(id, types) => {
                (&self.signatures[id.0 as usize], types, None)
            }
            hir::ExprKind::Call(Callee::Trait(id, method), types, _) => {
                let def = &self.traits[id.0 as usize];
                let own = types[1..=def.params.len()].to_vec();
                (&def.methods[*method as usize].signature, types, Some((types[0], *id, own)))
            }
            _ => return,
        };
        let (generics, name) = (signature.generics.clone(), signature.name.clone());
        let map: HashMap<Ty, Ty> = generics.iter().copied().zip(types.iter().copied()).collect();
        let mut bounds: Vec<(Ty, TraitId, Vec<Ty>)> = implements.into_iter().collect();
        for (param, &actual) in generics.iter().zip(types) {
            for (trait_id, args) in self.bounds.get(param).cloned().unwrap_or_default() {
                let args = args.iter().map(|&arg| self.types.subst(arg, &map)).collect();
                bounds.push((actual, trait_id, args));
            }
        }
        for (actual, trait_id, args) in bounds {
            self.asked.clear();
            let holds = self.satisfies(actual, trait_id, &args);
            let shown = self.traits[trait_id.0 as usize].name.clone();
            needs.add(std::mem::take(&mut self.asked), e.span, Some(asked), |(_, share)| {
                format!("`{shown}`, which `{name}` requires, needs `{}` here", capability(share))
            });
            if !holds && refused.insert(e.span) {
                let message = format!("{} does not implement `{shown}`, which `{name}` requires", self.display(actual));
                self.diags.error("E1105", e.span, message);
                self.tell_needs(asked, needs);
            }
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
    /// an `impl` result that does not publish it.
    pub(super) fn unpublished(&self, ty: Ty, share: bool) -> String {
        match self.types.capability(ty, share, &mut Vec::new()) {
            Some(part) if matches!(self.types.kind(part), TyKind::Opaque(..)) => {
                let (part, capability) = (self.types.display(part), capability(share));
                format!("; if what it hides is, declare the result `{part} + {capability}`")
            }
            _ => String::new(),
        }
    }

    /// Points the diagnostic reported last to the places that ask, from the
    /// function called to the one whose body says why.
    fn tell_needs(&mut self, asked: Asked, needs: &Needs) {
        let mut next = Some(asked);
        while let Some(need) = next.and_then(|asked| needs.found.get(&asked)) {
            self.diags.related(need.span, need.why.clone());
            next = need.from;
        }
    }

    /// What an expression asks, and the types it gives to parameters.
    fn needs_of(&mut self, e: &hir::Expr, needs: &mut Needs) {
        match &e.kind {
            hir::ExprKind::Reflect(hir::ReflectOp::Callable, _, values) => {
                if let hir::ExprKind::FnValue(id, _) = values[0].kind {
                    needs.reflected.insert(id);
                }
            }
            hir::ExprKind::Call(Callee::Fn(id), types, _) | hir::ExprKind::FnValue(id, types)
                if !types.is_empty() && !needs.reflected.contains(id) =>
            {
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
                self.bound_holds(param, actual, &map, 0);
                let name = self.types.display(param);
                needs.add(std::mem::take(&mut self.asked), span, None, |(_, share)| {
                    format!("`{callee}` requires `{}` of its `{name}`", capability(share))
                });
            }
            let given = Given { actual, span, callee: callee.into() };
            needs.given.entry(param).or_default().push(given);
        }
    }

    /// The parameters whose bounds must be written.
    fn written_parameters(&self, derived: &HashSet<Ty>) -> HashMap<Ty, Written> {
        let mut written = HashMap::new();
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

    /// Refuses a need of a parameter whose bounds must be written.
    fn unwritten(&mut self, asked: Asked, place: &Written, needs: &Needs) {
        let (param, share) = asked;
        let (name, capability) = (self.types.display(param), capability(share));
        // The bounds it has, with the one it lacks.
        let declared = self.param_decls.get(&param).copied();
        let text = declared.map_or(name.clone(), |span| self.sources.slice(span).to_string());
        let added = if text.contains(':') { format!(" + {capability}") } else { format!(": {capability}") };
        let bounded = format!("{text}{added}");
        let message = match place {
            Written::Impl => format!(
                "this needs `{name}` to be `{capability}`, and what uses a trait does not see the body of its `impl`: write `impl[{bounded}]`"
            ),
            Written::Method(method, false) => format!(
                "this needs `{name}` to be `{capability}`, which `{method}` does not ask of it, and its trait is not the program's to change: keep `{name}` out of tasks, channels and `fn(...)` values here"
            ),
            Written::Method(method, true) => format!(
                "this needs `{name}` to be `{capability}`, and what calls `{method}` does not see which body runs: write `{bounded}` where the trait declares it, and in its implementations"
            ),
            Written::Trait(owner) => format!(
                "this needs `{name}` to be `{capability}`, and what uses `{owner}` does not see this body: write `trait {owner}[{bounded}]`"
            ),
            Written::Implementer(owner, params) => {
                let names: Vec<String> = params.iter().map(|&p| self.types.display(p)).collect();
                let declared = |p: &Ty| self.param_decls.get(p).map(|&span| self.sources.slice(span).to_string());
                let binders: String = params.iter().filter_map(declared).map(|p| p + ", ").collect();
                let args = if names.is_empty() { String::new() } else { format!("[{}]", names.join(", ")) };
                format!(
                    "this needs every type that implements `{owner}` to be `{capability}`, and nothing says so: move it to a function, as `fn work[{binders}T: {owner}{args} + {capability}](value: T)`"
                )
            }
        };
        let need = &needs.found[&asked];
        self.diags.error("E1105", need.span, message);
        if let Some(span) = declared
            && self.editable(span)
            && !matches!(place, Written::Method(_, false))
        {
            let end = Span::new(span.end, span.end);
            self.diags.fix(format!("require `{capability}` of `{name}`"), false, vec![(end, added)]);
        }
        self.tell_needs(asked, needs);
    }
}
