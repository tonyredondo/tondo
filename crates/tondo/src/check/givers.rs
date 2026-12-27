//! Which traits give each method that a value has by them, for `tondo api
//! --diff`: a call that finds one in two is E1004 (language 12.7). Made only
//! when the public declarations are asked for.

use super::public::Finding;
use super::*;
use crate::apimodel::{Calls, Giver, Receiver};
use std::collections::BTreeSet;

impl Checker<'_> {
    /// What the traits give the package's `types`, the types its
    /// implementations are for, and those where two of them meet, as
    /// `Box[Int]` of `impl A for Box[Int]` and `impl[T] B for Box[T]`.
    pub(super) fn index_givers(&mut self, mut types: Vec<Ty>) {
        let own: Vec<usize> = (0..self.impls.len()).filter(|&at| self.of_package(at)).collect();
        types.extend(own.iter().map(|&at| self.impls[at].target));
        let mut calls = Calls { impls: own.iter().map(|&at| self.impl_path(at)).collect(), ..Calls::default() };
        for (id, &module) in &self.trait_modules {
            if self.module_paths[module as usize].first() == self.module_paths[0].first() {
                let def = &self.traits[id.0 as usize];
                let methods = def.methods.iter().map(|m| m.name.clone()).collect();
                calls.traits.insert(self.path_of(&def.name, module), methods);
            }
        }
        for &ty in &types {
            self.index_receiver(ty, &mut calls);
        }
        for &one in &own {
            let (of, target) = (self.impls[one].trait_id, self.impls[one].target);
            let mut others = Vec::new();
            for other in (0..self.traits.len() as u32).map(TraitId) {
                if self.share_a_method(of, other) {
                    others.extend(self.impl_candidates(other, target));
                }
            }
            for other in others {
                if other == one || other < one && self.of_package(other) {
                    continue;
                }
                let Some(ty) = self.meeting(one, other) else { continue };
                self.index_meeting(ty, &[one, other], &types, &mut calls);
            }
            // What others give a type of theirs, or the language to its own,
            // no `impl` here says: as `A` where `impl[T] B for T` is, and
            // `Display` where `impl[T] B for Box[T]` is.
            for other in (0..self.traits.len() as u32).map(TraitId) {
                if self.share_a_method(of, other)
                    && let Some(ty) = self.given_too(one, other)
                {
                    self.index_meeting(ty, &[one], &types, &mut calls);
                }
            }
        }
        if let Some(index) = &mut self.index {
            index.calls = calls;
        }
    }

    /// Leaves in `calls` the type where `ones` give a method with another
    /// trait, and what it is of each of `types`: two traits for any `Box[T]`
    /// with a `T: Show` are two for `Box[C]` from when `C` is `Show`. Not
    /// where each of `ones` has them for all that it is for.
    fn index_meeting(&mut self, ty: Ty, ones: &[usize], types: &[Ty], calls: &mut Calls) {
        if !self.index_receiver(ty, calls) {
            return;
        }
        let targets: Vec<Ty> = ones.iter().map(|&one| self.impls[one].target).collect();
        let mut two = |ty: Ty| {
            let is = self.receiver_path(ty, &mut Finding::default());
            calls.receivers.get(&is).map(Receiver::ambiguities)
        };
        let here = two(ty);
        if targets.into_iter().all(|target| two(target) == here) {
            return;
        }
        for param in self.params_of(ty) {
            for &given in types {
                let instance = self.types.subst(ty, &HashMap::from([(param, given)]));
                self.index_receiver(instance, calls);
            }
        }
    }

    /// Whether an implementation is of a trait or for a type of the package.
    fn of_package(&self, at: usize) -> bool {
        let package = self.module_paths[0].first();
        let def = &self.impls[at];
        let of = self.trait_modules.get(&def.trait_id).and_then(|&module| self.module_paths[module as usize].first());
        let target = self.nominal_path(def.target);
        of == package || target.is_some_and(|path| path.split('.').next() == package.map(|name| name.as_str()))
    }

    /// Whether a type may have a method of one name from two traits, or from
    /// one with other arguments.
    fn share_a_method(&self, one: TraitId, other: TraitId) -> bool {
        let [of, with] = [one, other].map(|id| &self.traits[id.0 as usize]);
        match one == other {
            true => !of.params.is_empty(),
            false => of.methods.iter().any(|m| with.methods.iter().any(|other| other.name == m.name)),
        }
    }

    /// The type that two implementations are both for, whose type parameters
    /// are bounded by what both ask.
    fn meeting(&mut self, one: usize, other: usize) -> Option<Ty> {
        let [(ty, mut vars), (with, more)] =
            [one, other].map(|at| (self.impls[at].target, self.impls[at].generics.clone()));
        vars.extend(more);
        let mut map = HashMap::new();
        if !self.types.unify_both(ty, with, &vars, &mut map) {
            return None;
        }
        // Each as far as the others say what it is; one that holds itself is
        // no type.
        let whole = |types: &mut Types, mut ty: Ty| {
            for _ in 0..vars.len() {
                ty = types.subst(ty, &map);
            }
            ty
        };
        let ty = whole(&mut self.types, ty);
        if self.params_of(ty).iter().any(|param| map.contains_key(param)) {
            return None;
        }
        Some(self.bounded(ty, &vars, None, whole))
    }

    /// The type that an implementation is for, when each of its type
    /// parameters has another trait too: any type, or one that the language
    /// gives a `Display` when its parts have it. What else may give a trait
    /// to `Box[T]` is an `impl`, which this one meets.
    fn given_too(&mut self, one: usize, other: TraitId) -> Option<Ty> {
        let (target, generics) = (self.impls[one].target, self.impls[one].generics.clone());
        let open = generics.contains(&target) || other == DISPLAY && !self.params_of(target).is_empty();
        open.then(|| self.bounded(target, &generics, Some(other), |_, ty| ty))
    }

    /// A type with new type parameters, each bounded by what every one of
    /// `vars` that `whole` says is the same asks, and by a trait more.
    fn bounded(&mut self, ty: Ty, vars: &[Ty], more: Option<TraitId>, whole: impl Fn(&mut Types, Ty) -> Ty) -> Ty {
        let mut both = HashMap::new();
        for param in self.params_of(ty) {
            let name = self.types.param(param).map_or(String::new(), |def| def.name.clone());
            let new = self.types.declare_param(name);
            both.insert(param, new);
            if let Some(id) = more {
                // Its arguments are any: `Pile[T]`, as it declares them.
                let args = self.traits[id.0 as usize].params.clone();
                self.bounds.insert(new, vec![(id, args)]);
            }
        }
        for &var in vars {
            let is = whole(&mut self.types, var);
            let (Some(&param), Some(asks)) = (both.get(&is), self.types.param(var).cloned()) else { continue };
            let def = self.types.param_mut(param);
            def.copy |= asks.copy;
            def.equatable |= asks.equatable;
            def.key |= asks.key;
            def.send |= asks.send;
            def.share |= asks.share;
            for (id, args) in self.bounds.get(&var).cloned().unwrap_or_default() {
                let args = args.into_iter().map(|arg| {
                    let arg = whole(&mut self.types, arg);
                    self.types.subst(arg, &both)
                });
                let bound = (id, args.collect());
                let bounds = self.bounds.entry(param).or_default();
                if !bounds.contains(&bound) {
                    bounds.push(bound);
                }
            }
            if let Some((protocol, signature)) = self.call_bounds.get(&var).copied() {
                let signature = whole(&mut self.types, signature);
                let signature = self.types.subst(signature, &both);
                self.call_bounds.entry(param).or_insert((protocol, signature));
            }
        }
        self.types.subst(ty, &both)
    }

    /// The type parameters in a type, each once.
    fn params_of(&self, ty: Ty) -> Vec<Ty> {
        let (mut found, mut seen) = (Vec::new(), HashSet::new());
        self.types.params_in(ty, &mut found);
        found.retain(|&param| seen.insert(param));
        found
    }

    /// The whole path of a type, with the bounds of its type parameters.
    fn receiver_path(&mut self, ty: Ty, at: &mut Finding) -> String {
        let params = self.params_of(ty);
        self.place_params("", &params, 0, at);
        let mut is = self.written_whole(ty, at);
        for (place, &param) in params.iter().enumerate() {
            let (mut asks, needed) = self.bounds_as_said(param, at);
            asks.extend(needed);
            is.push_str(&format!(", #{place}: {}", asks.into_iter().collect::<Vec<_>>().join(" + ")));
        }
        is
    }

    /// Leaves in `calls` what the traits give a type, and says whether a
    /// method comes from two of them.
    fn index_receiver(&mut self, ty: Ty, calls: &mut Calls) -> bool {
        let mut at = Finding::default();
        let is = self.receiver_path(ty, &mut at);
        if !at.resolved {
            return false;
        }
        if let Some(found) = calls.receivers.get(&is) {
            return !found.ambiguities().is_empty();
        }
        let names: BTreeSet<String> = std::mem::take(&mut at.declared.names);
        let mut found = Receiver { shown: self.types.display(ty), names, ..Receiver::default() };
        for (id, args, by) in self.givers_of(ty) {
            let path = self.trait_path(&(id, args.clone()), &mut at);
            let args: Vec<String> = args.iter().map(|&arg| self.types.display(arg)).collect();
            let shown = path.split('[').next().unwrap_or(&path).to_string();
            let shown = if args.is_empty() { shown } else { format!("{shown}[{}]", args.join(", ")) };
            let methods = self.traits[id.0 as usize].methods.iter();
            let methods: Vec<(String, bool)> =
                methods.map(|m| (m.name.clone(), m.signature.receiver.is_some())).collect();
            for (method, called) in methods {
                if self.before_traits(ty, &method).is_none() {
                    let giver = Giver { shown: shown.clone(), by: by.clone(), called };
                    found.methods.entry(method).or_default().insert(path.clone(), giver);
                }
            }
        }
        let ambiguous = !found.ambiguities().is_empty();
        calls.receivers.insert(is, found);
        ambiguous
    }

    /// The traits that a type has, as a call of a method looks for them, and
    /// the package's implementations that each rests on. One that is any type, as in
    /// `impl[T] A for T`, has those that each such `impl` gives it too.
    fn givers_of(&mut self, ty: Ty) -> Vec<(TraitId, Vec<Ty>, BTreeSet<String>)> {
        let mut found = Vec::new();
        for (id, args) in self.traits_among(ty, (0..self.traits.len() as u32).map(TraitId).collect()) {
            let asked = self.satisfied(ty, id, &args).unwrap_or_default();
            let by = asked.iter().filter_map(|asked| self.given_by(asked)).collect();
            found.push((id, args, by));
        }
        if self.types.param(ty).is_none() {
            return found;
        }
        for (id, args) in self.bounds_of(ty) {
            if !found.iter().any(|(other, with, _)| *other == id && *with == args) {
                found.push((id, args, BTreeSet::new()));
            }
        }
        for at in 0..self.impls.len() {
            let def = &self.impls[at];
            if !def.generics.contains(&def.target) {
                continue;
            }
            let (id, args, generics) = (def.trait_id, def.trait_args.clone(), def.generics.clone());
            let map = HashMap::from([(def.target, ty)]);
            let args: Vec<Ty> = args.into_iter().map(|arg| self.types.subst(arg, &map)).collect();
            let holds = generics.iter().all(|&param| {
                let actual = map.get(&param).copied().unwrap_or(param);
                self.bound_holds(param, actual, &map).is_none()
            });
            if holds && !found.iter().any(|(other, with, _)| *other == id && *with == args) {
                found.push((id, args, self.own_path(at).into_iter().collect()));
            }
        }
        found
    }

    /// The implementation of the package that gives a type a trait; none for a
    /// bound, for what the language gives and for another package's.
    fn given_by(&mut self, (ty, id, args): &Question) -> Option<String> {
        if self.is_abstract(*ty) {
            return None;
        }
        let at = self.impl_candidates(*id, *ty).into_iter().find(|&at| {
            let def = &self.impls[at];
            let mut map = HashMap::new();
            self.types.matches(def.target, *ty, &def.generics, &mut map)
                && def.trait_args.iter().zip(args).all(|(&a, &b)| self.types.matches(a, b, &def.generics, &mut map))
        })?;
        self.own_path(at)
    }

    /// What an implementation is of, when it is the package's.
    fn own_path(&mut self, at: usize) -> Option<String> {
        self.of_package(at).then(|| self.impl_path(at))
    }
}
