//! What a public declaration asks of who uses it and gives them, with every
//! name resolved: what `tondo api --diff` compares (toolchain 7.3). The
//! checker makes it (`check::public`) from the signatures it resolved, as the
//! text of a declaration names a type by its last name, by an alias or not
//! at all.

use std::collections::{BTreeMap, BTreeSet};

/// One thing that is so of a declaration.
#[derive(Clone, Debug, PartialEq)]
pub enum Fact {
    /// Who uses the declaration relies on it as it is, as the type of a
    /// parameter: another breaks them.
    Is(String),
    /// What is as its author wrote it, as the arguments of an annotation:
    /// `Is`, but none of its words is a path from another package.
    Written(String),
    /// Whether they may leave it out, as an argument with a default.
    May(bool),
    /// What a type parameter must be: what its declaration says, and what
    /// only the body needs (language 16.13). `function` where those who use
    /// the declaration only call it, and no one implements it.
    Bounds { written: BTreeSet<String>, needed: BTreeSet<String>, function: bool },
    /// What an `impl` result promises, each trait with those it requires; and
    /// the methods it has of them, each with its trait.
    Promises { bounds: BTreeSet<String>, methods: BTreeSet<(String, String)> },
    /// The names of the fields, of the cases or of the methods, in their
    /// order, and whether who uses them counts on it, as in a type of C.
    Order { of: &'static str, names: Vec<String>, counts: bool },
    /// What a type can do, as `Key`: what its type parameters must be for
    /// that, or `None` when it cannot whatever they are.
    Can(Option<BTreeSet<String>>),
    /// The features of the processor that a call needs (toolchain 7.8).
    Needs(BTreeSet<String>),
    /// What crosses to a plugin, as the text that it and its program compare
    /// (standard library 14.48). It names private fields, so it is not told.
    Crosses(String),
}

/// A public declaration as others see it: its facts by what each is of, as
/// `parameter 0`, or `method `go`: parameter 0` within another. No fact names
/// what is private: that a type lost `Key` is one, and the field that took it
/// is not (language 7.6).
#[derive(Clone, Debug, Default)]
pub struct Declared {
    pub facts: BTreeMap<String, Fact>,
    /// What an `impl` is of, its trait and its target, which no other is of.
    pub is: Option<String>,
    /// The type or the trait that it declares, or belongs to as a method.
    pub of: Option<String>,
    /// The types and the traits that its facts name, by their whole paths.
    pub names: BTreeSet<String>,
    /// The names of its type parameters, which the facts have by their places,
    /// as `#0`: its own under no name, and those of a trait's method under it.
    pub params: BTreeMap<String, Vec<String>>,
}

/// What calls find by the traits of the package's types and of those its
/// implementations are for (language 12.7).
#[derive(Clone, Debug, Default)]
pub struct Calls {
    /// Each type by its whole path, with what its type parameters must be.
    pub receivers: BTreeMap<String, Receiver>,
    /// All the package's implementations, as `Declared::is`.
    pub impls: BTreeSet<String>,
    /// The methods of each of the package's traits, private ones too.
    pub traits: BTreeMap<String, BTreeSet<String>>,
}

/// A type that methods are called on.
#[derive(Clone, Debug, Default)]
pub struct Receiver {
    /// As who reads of it knows it.
    pub shown: String,
    /// The types and the traits that it names, by their whole paths.
    pub names: BTreeSet<String>,
    /// The methods that it has by its traits, each with those that give it.
    pub methods: BTreeMap<String, BTreeMap<String, Giver>>,
}

/// A trait that gives a type a method.
#[derive(Clone, Debug)]
pub struct Giver {
    pub shown: String,
    /// The package's implementations that it rests on, as `Declared::is`: its
    /// own, and those of what that one asks. A bound, the language and another
    /// package need none.
    pub by: BTreeSet<String>,
    /// Whether the method takes `self`, without which no value calls it.
    pub called: bool,
}

impl Receiver {
    /// Each method that comes from two traits or more, and those.
    pub fn ambiguities(&self) -> Vec<(String, Vec<String>)> {
        let two = self.methods.iter().filter(|(_, givers)| givers.len() > 1);
        two.map(|(method, givers)| (method.clone(), givers.keys().cloned().collect())).collect()
    }
}

/// A call that found its method in one trait, and finds it in more.
#[derive(Debug)]
pub struct Ambiguous<'a> {
    pub on: &'a Receiver,
    pub method: &'a str,
    pub givers: Vec<&'a Giver>,
    /// Those that did not give it, by the whole path of each trait.
    pub came: Vec<(&'a str, &'a Giver)>,
}

impl Ambiguous<'_> {
    /// Whether it says the same of another type, as of `Box[Int]` where the
    /// other is of any `Box[T]`.
    pub fn repeats(&self, other: &Ambiguous) -> bool {
        self.method == other.method && self.traits() == other.traits()
    }

    fn traits(&self) -> Vec<&str> {
        self.givers.iter().map(|one| one.shown.as_str()).collect()
    }

    pub fn why(&self) -> String {
        let traits = self.traits().join("` and in `");
        format!("a call of `{}` on `{}` finds it in `{traits}`, and must say which", self.method, self.on.shown)
    }
}

impl Calls {
    /// The calls that are ambiguous since `old`, on the types whose names are
    /// all `known` to who uses either version.
    pub fn ambiguous_since<'a>(&'a self, old: &Calls, known: &impl Fn(&str) -> bool) -> Vec<Ambiguous<'a>> {
        let mut found = Vec::new();
        for (at, on) in self.receivers.iter().filter(|(_, on)| on.names.iter().all(|name| known(name))) {
            for (method, givers) in on.methods.iter().filter(|(_, givers)| givers.len() > 1) {
                // A type that only this version has a reason to look at, as the
                // `Box[Int]` of a new `impl`, had what was there already.
                let there = |(of, one): &(&String, &Giver)| {
                    let methods = old.traits.get(of.split('[').next().unwrap_or(of));
                    one.by.is_subset(&old.impls) && methods.is_none_or(|had| had.contains(method))
                };
                let had: BTreeMap<&String, &Giver> = match old.receivers.get(at) {
                    Some(was) => was.methods.get(method).into_iter().flatten().collect(),
                    None => givers.iter().filter(there).collect(),
                };
                if had.len() == 1 && had.values().all(|one| one.called) {
                    let came = givers.iter().filter(|(of, _)| !had.contains_key(of));
                    let came = came.map(|(of, one)| (of.as_str(), one)).collect();
                    found.push(Ambiguous { on, method, givers: givers.values().collect(), came });
                }
            }
        }
        found
    }

    /// Every path in it as `path` gives it.
    pub fn renamed(self, path: &impl Fn(&str) -> String) -> Calls {
        let giver = |(of, one): (String, Giver)| {
            (path(&of), Giver { shown: path(&one.shown), by: one.by.iter().map(|by| path(by)).collect(), ..one })
        };
        let receiver = |one: Receiver| Receiver {
            names: one.names.iter().map(|name| path(name)).collect(),
            methods: one.methods.into_iter().map(|(name, all)| (name, all.into_iter().map(giver).collect())).collect(),
            ..one
        };
        Calls {
            receivers: self.receivers.into_iter().map(|(at, one)| (path(&at), receiver(one))).collect(),
            impls: self.impls.iter().map(|one| path(one)).collect(),
            traits: self.traits,
        }
    }
}

/// What a change is to who uses the declaration.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Change {
    #[default]
    None,
    /// They still compile.
    Kept,
    Breaks,
}

/// What changed of a declaration, and each change in a sentence.
#[derive(Debug, Default, PartialEq)]
pub struct Since {
    pub change: Change,
    pub why: Vec<String>,
}

impl Since {
    pub fn add(&mut self, change: Change, why: String) {
        self.change = self.change.max(change);
        if change != Change::None && !self.why.contains(&why) {
            self.why.push(why);
        }
    }
}

impl Declared {
    /// Every path in it as `path` gives it.
    pub fn renamed(self, path: &impl Fn(&str) -> String) -> Declared {
        let set = |words: BTreeSet<String>| words.iter().map(|word| path(word)).collect();
        let fact = |fact| match fact {
            Fact::Is(is) => Fact::Is(path(&is)),
            Fact::Bounds { written, needed, function } => {
                Fact::Bounds { written: set(written), needed: set(needed), function }
            }
            Fact::Promises { bounds, methods } => Fact::Promises {
                bounds: set(bounds),
                methods: methods.into_iter().map(|(method, of)| (method, path(&of))).collect(),
            },
            Fact::Can(can) => Fact::Can(can.map(set)),
            Fact::Crosses(text) => Fact::Crosses(path(&text)),
            fact => fact,
        };
        Declared {
            facts: self.facts.into_iter().map(|(of, found)| (path(&of), fact(found))).collect(),
            is: self.is.map(|is| path(&is)),
            of: self.of.map(|of| path(&of)),
            names: set(self.names),
            params: self.params,
        }
    }

    /// Whether an `impl` is for every instance of its type, and not for
    /// `Box[Int]` alone.
    pub fn is_for_all(&self) -> bool {
        let target = self.is.as_ref().and_then(|is| is.split_once(" for ")).map_or("", |(_, target)| target);
        let args = target.split_once('[').map(|(_, args)| args.trim_end_matches(']').split(", "));
        args.into_iter().flatten().enumerate().all(|(at, arg)| arg == format!("#{at}"))
    }

    /// The trait of an `impl` that is for every type, as `impl[T] A for T`,
    /// by its whole path and as a person reads it.
    pub fn for_every_type(&self) -> Option<(&str, String)> {
        let (of, target) = self.is.as_ref()?.split_once(" for ")?;
        // The one parameter that is the target has the first place.
        (target == "#0").then(|| (of.split('[').next().unwrap_or(of), self.lettered("", of)))
    }

    /// Whether it declares a type, and not a method of one.
    pub fn is_type(&self) -> bool {
        self.facts.contains_key("kind")
    }

    pub fn is_trait(&self) -> bool {
        self.facts.contains_key("requires")
    }

    /// What changed since `old`, of the declaration `name`. What bodies need
    /// counts when `whole`: a program with errors does not say all of it. The
    /// order of its parts counts when `ordered`, whatever they are.
    pub fn since(&self, old: &Declared, name: &str, whole: bool, ordered: bool) -> Since {
        let mut found = Since::default();
        let places: BTreeSet<&String> = self.facts.keys().chain(old.facts.keys()).collect();
        let another = self.facts.get("kind") != old.facts.get("kind");
        for place in places {
            let (was, is) = (old.facts.get(place), self.facts.get(place));
            let change = match (was, is) {
                (Some(was), Some(is)) => is.since(was, whole, ordered),
                // A type that another implementation gave something new.
                (None, Some(Fact::Can(_))) => Change::None,
                (Some(Fact::Can(can)), None) if can.is_none() => Change::None,
                // Of what is a contract now, or no longer, that is said.
                (None, Some(Fact::Crosses(_))) | (Some(Fact::Crosses(_)), None) => Change::None,
                _ => Change::Breaks,
            };
            if change == Change::None {
                continue;
            }
            // The parts of a record say nothing of the enum it is now.
            if another && place != "kind" && !place.starts_with("can ") {
                found.change = found.change.max(change);
                continue;
            }
            found.change = found.change.max(change);
            for why in (Changed { old, new: self, name, whole }).say(place) {
                found.add(change, why);
            }
        }
        found
    }
}

impl Fact {
    fn since(&self, old: &Fact, whole: bool, ordered: bool) -> Change {
        let kept = |kept: bool| if kept { Change::Kept } else { Change::Breaks };
        if self == old {
            return Change::None;
        }
        match (old, self) {
            (Fact::May(_), Fact::May(is)) => kept(*is),
            (Fact::Bounds { .. }, Fact::Bounds { function, .. }) => {
                let (was, is) = (old.bounds(whole), self.bounds(whole));
                // One with type arguments may be what finds another parameter.
                let plain = || was.difference(&is).all(|gone| !gone.contains('['));
                if was == is { Change::None } else { kept(*function && is.is_subset(&was) && plain()) }
            }
            // A method that one of its traits gained is said of the trait.
            (Fact::Promises { bounds: was, methods: had }, Fact::Promises { bounds, methods }) => {
                match clash(had, methods) {
                    None if was == bounds => Change::None,
                    clash => kept(was.is_subset(bounds) && clash.is_none()),
                }
            }
            // What came or went is said of itself.
            (Fact::Order { names: was, .. }, Fact::Order { names, counts, .. }) => {
                let same = was.iter().collect::<BTreeSet<_>>() == names.iter().collect();
                if same && was != names { kept(!counts && !ordered) } else { Change::None }
            }
            (Fact::Can(was), Fact::Can(is)) => match (was, is) {
                (Some(was), Some(is)) => kept(is.is_subset(was)),
                (_, is) => kept(is.is_some()),
            },
            (Fact::Needs(was), Fact::Needs(is)) if !whole || is.is_subset(was) => Change::None,
            _ => Change::Breaks,
        }
    }

    /// Whoever says a bound, it is the same one.
    fn bounds(&self, whole: bool) -> BTreeSet<&String> {
        match self {
            Fact::Bounds { written, needed, .. } => written.iter().chain(needed.iter().filter(|_| whole)).collect(),
            _ => BTreeSet::new(),
        }
    }
}

/// A method that a result has now by a trait, and had by another: a call of it
/// no longer says which.
fn clash<'a>(had: &BTreeSet<(String, String)>, has: &'a BTreeSet<(String, String)>) -> Option<&'a str> {
    let two = |(method, of): &&(String, String)| had.iter().any(|(one, was)| one == method && was != of);
    has.iter().filter(|one| !had.contains(*one)).find(two).map(|(method, _)| method.as_str())
}

/// Two versions of a declaration, to say how they differ.
struct Changed<'a> {
    old: &'a Declared,
    new: &'a Declared,
    name: &'a str,
    whole: bool,
}

impl Changed<'_> {
    /// What changed at a place, in sentences.
    fn say(&self, place: &str) -> Vec<String> {
        let parts: Vec<&str> = place.split(": ").collect();
        let scoped = |part: &str| {
            part.contains('`')
                || part.starts_with("parameter ")
                || part.starts_with("type parameter ")
                || numbered(part)
        };
        let has = |one: &Declared, scope: &str| {
            one.facts
                .keys()
                .any(|of| of.strip_prefix(scope).is_some_and(|rest| rest.is_empty() || rest.starts_with(": ")))
        };
        let scopes = parts.iter().take_while(|part| scoped(part)).count();
        for end in 1..=scopes {
            let scope = parts[..end].join(": ");
            match (has(self.old, &scope), has(self.new, &scope)) {
                (false, true) => return vec![format!("{} is new", noun(self.new, &parts[..end]))],
                (true, false) => return vec![format!("{} is gone", noun(self.old, &parts[..end]))],
                _ => {}
            }
        }
        let (scope, what) = (&parts[..scopes], parts.get(scopes).copied().unwrap_or_default());
        // What is of a method has its type parameters.
        let method = scope.first().filter(|part| part.starts_with("method ")).copied().unwrap_or_default();
        let (was, is) = (self.old.facts.get(place), self.new.facts.get(place));
        // Every place that has one of them is another, though it reads the same.
        let names = |one: &Declared| one.params.get(method).cloned().unwrap_or_default();
        let (had, has) = (names(self.old), names(self.new));
        let moved = had != has && had.iter().collect::<BTreeSet<_>>() == has.iter().collect();
        let moved = moved.then(|| {
            let of = if method.is_empty() { String::new() } else { format!(" of {method}") };
            vec![format!("the order of the type parameters{of} is another")]
        });
        let subject = if scope.is_empty() { "it".to_string() } else { noun(self.old, scope) };
        let of = |what: &str| if scope.is_empty() { what.to_string() } else { format!("{what} of {subject}") };
        match (was, is) {
            (_, Some(Fact::Can(_))) | (Some(Fact::Can(_)), _) => {
                self.say_ability(what.strip_prefix("can ").unwrap_or(what), was, is)
            }
            (_, Some(Fact::May(may))) => {
                let (no_longer, now) = if *may { ("", " now") } else { (" no longer", "") };
                vec![match (what, was) {
                    ("private fields", None) => format!("{subject} has private fields now"),
                    ("private fields", _) => {
                        format!("another module can{no_longer} write {subject} as a literal{now}")
                    }
                    _ if *may => format!("{subject} has a {what} now"),
                    _ => format!("{subject} no longer has a {what}"),
                }]
            }
            (Some(Fact::May(_)), None) => vec![format!("{subject} has no private fields now")],
            (Some(old), Some(new @ Fact::Bounds { needed, .. })) => {
                // Those of one name, where the names changed places.
                let one = place.rsplit_once(' ').filter(|_| moved.is_some()).and_then(|(before, at)| {
                    let at =
                        had.iter().position(|name| Some(name) == at.parse().ok().and_then(|at: usize| has.get(at)))?;
                    self.old.facts.get(&format!("{before} {at}"))
                });
                let subject = if one.is_some() { noun(self.new, scope) } else { subject };
                let named = |of: &Declared, bound: &String| match one {
                    Some(_) => of.lettered(method, bound),
                    None => bound.clone(),
                };
                let was: BTreeSet<String> =
                    one.unwrap_or(old).bounds(self.whole).into_iter().map(|bound| named(self.old, bound)).collect();
                let is: BTreeMap<String, &String> =
                    new.bounds(self.whole).into_iter().map(|bound| (named(self.new, bound), bound)).collect();
                let came = is.iter().filter(|(name, _)| !was.contains(*name)).map(|(_, bound)| {
                    let by = if needed.contains(*bound) { ", as the body needs" } else { "" };
                    format!("{subject} must be `{}` now{by}", self.new.lettered(method, bound))
                });
                let went = was.iter().filter(|name| !is.contains_key(*name));
                let went = went.map(|bound| format!("{subject} need not be `{}`", self.old.lettered(method, bound)));
                let said: Vec<String> = came.chain(went).collect();
                if said.is_empty() { moved.unwrap_or_default() } else { said }
            }
            (Some(Fact::Promises { bounds: was, methods: had }), Some(Fact::Promises { bounds, methods })) => {
                let two = clash(had, methods).map(|method| {
                    format!("{} has the method `{method}` of two traits, and a call must say which", of("the result"))
                });
                let went = was.difference(bounds).map(|gone| format!("{} is no longer `{gone}`", of("the result")));
                let came = bounds.difference(was).map(|new| format!("{} is `{new}` too", of("the result")));
                went.chain(came).chain(two).map(|said| self.new.lettered(method, &said)).collect()
            }
            // The fields of a case that has its values by their places now.
            (None, Some(Fact::Order { .. })) | (Some(Fact::Order { .. }), None) => {
                vec![format!("{subject} has its values in another way")]
            }
            (_, Some(Fact::Order { of, .. })) => vec![format!("the order of {} {of} is another", its(scope, &subject))],
            (_, Some(Fact::Needs(is))) => {
                let had = match was {
                    Some(Fact::Needs(had)) => had.clone(),
                    _ => BTreeSet::new(),
                };
                is.difference(&had).map(|new| format!("a call needs `{new}` of the processor now")).collect()
            }
            (_, Some(Fact::Crosses(_))) => {
                vec!["what crosses to a plugin is another, and one built before is refused".into()]
            }
            // One that came or went is said by its name.
            (_, Some(Fact::Written(_))) | (Some(Fact::Written(_)), _) => {
                let names = place.trim_end_matches(" as written");
                let same = self.old.facts.get(names) == self.new.facts.get(names);
                if same { vec![format!("{} say something else", of("the annotations"))] } else { Vec::new() }
            }
            (Some(Fact::Is(was)), Some(Fact::Is(is))) if what == "annotations" => {
                let [had, has] = [was, is].map(|all| all.split(' ').filter(|one| !one.is_empty()).collect::<Vec<_>>());
                let went = had.iter().filter(|one| !has.contains(*one));
                let came = has.iter().filter(|one| !had.contains(*one));
                let said: Vec<String> = went
                    .map(|one| format!("{subject} no longer has the annotation `{one}`"))
                    .chain(came.map(|one| format!("{subject} has the annotation `{one}` now")))
                    .collect();
                if said.is_empty() { vec![format!("{} are others", of("the annotations"))] } else { said }
            }
            (Some(Fact::Is(was)), Some(Fact::Is(is))) if what == "mode" && is.is_empty() => {
                vec![format!("{subject} is no longer `{was}`")]
            }
            (_, Some(Fact::Is(is))) if what == "mode" => vec![format!("{subject} is `{is}` now")],
            _ => {
                let text = |one: &Declared, fact: Option<&Fact>| match fact {
                    Some(Fact::Is(text)) if text.is_empty() => "nothing".to_string(),
                    Some(Fact::Is(text)) => format!("`{}`", one.lettered(method, text)),
                    Some(Fact::Promises { bounds, .. }) => {
                        let bounds: Vec<&str> = bounds.iter().map(String::as_str).collect();
                        format!("`impl {}`", one.lettered(method, &bounds.join(" + ")))
                    }
                    _ => "nothing".to_string(),
                };
                let (was, is) = (text(self.old, was), text(self.new, is));
                if let (true, Some(moved)) = (was == is, moved) {
                    return moved;
                }
                let what = match what {
                    "" => subject.clone(),
                    "kind" => "it".to_string(),
                    "call" => of("a call"),
                    "target" | "type" => "its type".to_string(),
                    "value" => "the type it holds".to_string(),
                    "requires" => "what it requires".to_string(),
                    "name" => {
                        let at = scope.last().and_then(|part| part.strip_prefix("parameter ")?.parse::<usize>().ok());
                        let which = format!("the name of parameter {}", at.unwrap_or_default() + 1);
                        if method.is_empty() { which } else { format!("{which} of {method}") }
                    }
                    what => of(&format!("the {what}")),
                };
                vec![format!("{what} was {was} and is {is}")]
            }
        }
    }

    /// What a type can do that it could not, or no longer.
    fn say_ability(&self, what: &str, was: Option<&Fact>, is: Option<&Fact>) -> Vec<String> {
        let needs = |fact: Option<&Fact>| match fact {
            Some(Fact::Can(needs)) => needs.clone(),
            _ => None,
        };
        let (was, is) = (needs(was), needs(is));
        let name = self.name;
        match what {
            "be logged" if is.is_some() => return vec![format!("`{name}` can be logged now")],
            "be logged" => return vec![format!("`{name}` can no longer be logged")],
            "ffi.Interface" | "plugin.Contract" if is.is_some() => return vec![format!("`{name}` is `@{what}` now")],
            "ffi.Interface" | "plugin.Contract" => return vec![format!("`{name}` is no longer `@{what}`")],
            _ => {}
        }
        let what = ability(what);
        let (Some(was), Some(is)) = (&was, &is) else {
            let now = if is.is_some() { format!("has `{what}` now") } else { format!("no longer has `{what}`") };
            return vec![format!("`{name}` {now}")];
        };
        // A need is `#0: Key`.
        let of = |one: &Declared, need: &str| {
            let (param, bound) = need.split_once(": ").unwrap_or((need, ""));
            format!("`{}` of `{}`", ability(bound), one.lettered("", param))
        };
        let came = is.difference(was).map(|need| format!("`{name}` needs {} now to have `{what}`", of(self.new, need)));
        let went =
            was.difference(is).map(|need| format!("`{name}` no longer needs {} to have `{what}`", of(self.old, need)));
        came.chain(went).collect()
    }
}

impl Declared {
    /// A text with the type parameters by their names, and not by their places.
    fn lettered(&self, method: &str, text: &str) -> String {
        let of = |of: &str| self.params.get(of).into_iter().flatten();
        let all: Vec<&String> = of("").chain(of(method).filter(|_| !method.is_empty())).collect();
        let mut pieces = text.split('#');
        let mut written = pieces.next().unwrap_or_default().to_string();
        for piece in pieces {
            let end = piece.find(|c: char| !c.is_ascii_digit()).unwrap_or(piece.len());
            match piece[..end].parse::<usize>().ok().and_then(|at| all.get(at)) {
                Some(name) => written.push_str(name),
                None => written.extend(["#", &piece[..end]]),
            }
            written.push_str(&piece[end..]);
        }
        written
    }
}

/// What a person calls a place, from the inside out: ``field `x` of case `Up` ``.
fn noun(one: &Declared, scopes: &[&str]) -> String {
    let named = |(at, part): (usize, &&str)| {
        let within = scopes[..at].first().copied().unwrap_or_default();
        if let Some(place) = part.strip_prefix("type parameter ").and_then(|at| at.parse::<usize>().ok()) {
            let name = one.params.get(within).and_then(|names| names.get(place));
            return name.map_or(part.to_string(), |name| format!("type parameter `{name}`"));
        }
        if part.starts_with("parameter ") {
            let of = [&scopes[..=at], &["name"]].concat().join(": ");
            if let Some(Fact::Is(name)) = one.facts.get(&of) {
                return format!("parameter `{name}`");
            }
        }
        match part.parse::<usize>() {
            Ok(at) => format!("value {}", at + 1),
            Err(_) => part.to_string(),
        }
    };
    scopes.iter().enumerate().map(named).rev().collect::<Vec<_>>().join(" of ")
}

fn its(scope: &[&str], subject: &str) -> String {
    if scope.is_empty() { "its".to_string() } else { format!("{subject}'s") }
}

fn numbered(part: &str) -> bool {
    !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())
}

/// What an ability is called where a program uses it.
fn ability(name: &str) -> &str {
    match name {
        "Equatable" => "==",
        _ if name.contains('[') => name,
        _ => name.rsplit('.').next().unwrap_or(name),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(words: &[&str]) -> BTreeSet<String> {
        words.iter().map(|word| word.to_string()).collect()
    }

    fn one(fact: Fact) -> Declared {
        Declared { facts: [("here".to_string(), fact)].into(), ..Declared::default() }
    }

    #[test]
    fn a_change_breaks_unless_who_uses_it_compiles() {
        let can = |needs: Option<&[&str]>| Fact::Can(needs.map(set));
        let bounds = |written: &[&str], needed: &[&str]| Fact::Bounds {
            written: set(written),
            needed: set(needed),
            function: true,
        };
        let implemented = |written: &[&str]| Fact::Bounds { written: set(written), needed: set(&[]), function: false };
        let needs = |features: &[&str]| Fact::Needs(set(features));
        let order = |names: &[&str], counts| Fact::Order {
            of: "fields",
            names: names.iter().map(|name| name.to_string()).collect(),
            counts,
        };
        let promises = |bounds: &[&str], methods: &[(&str, &str)]| Fact::Promises {
            bounds: set(bounds),
            methods: methods.iter().map(|(method, of)| (method.to_string(), of.to_string())).collect(),
        };
        for (old, new, whole, change) in [
            (Fact::Is("Int".into()), Fact::Is("Int".into()), true, Change::None),
            (Fact::Is("Int".into()), Fact::Is("String".into()), true, Change::Breaks),
            (Fact::May(true), Fact::May(false), true, Change::Breaks),
            (Fact::May(false), Fact::May(true), true, Change::Kept),
            (can(Some(&[])), can(None), true, Change::Breaks),
            (can(Some(&[])), can(Some(&["#0: Key"])), true, Change::Breaks),
            (can(Some(&["#0: Key"])), can(Some(&[])), true, Change::Kept),
            (can(None), can(Some(&[])), true, Change::Kept),
            // What a body needs, once written, asks nothing new.
            (bounds(&[], &["Send"]), bounds(&["Send"], &[]), true, Change::None),
            (bounds(&[], &[]), bounds(&[], &["Send"]), true, Change::Breaks),
            (bounds(&[], &[]), bounds(&[], &["Send"]), false, Change::None),
            // What a function no longer asks, but for what may find a type.
            (bounds(&["Key"], &[]), bounds(&[], &[]), false, Change::Kept),
            (bounds(&["Key"], &[]), bounds(&["Copy"], &[]), true, Change::Breaks),
            (bounds(&["Iterator[#1]"], &[]), bounds(&[], &[]), true, Change::Breaks),
            (implemented(&["Key"]), implemented(&[]), true, Change::Breaks),
            (order(&["a", "b"], false), order(&["b", "a"], false), true, Change::Kept),
            (order(&["a", "b"], true), order(&["b", "a"], true), true, Change::Breaks),
            (order(&["a", "b"], true), order(&["b"], true), true, Change::None),
            (order(&["a", "b"], false), order(&["a", "b"], true), true, Change::None),
            (promises(&["A"], &[("go", "A")]), promises(&["A", "B"], &[("go", "A")]), true, Change::Kept),
            (
                promises(&["A"], &[("go", "A")]),
                promises(&["A", "B"], &[("go", "A"), ("go", "B")]),
                true,
                Change::Breaks,
            ),
            (promises(&["A", "B"], &[]), promises(&["A"], &[]), true, Change::Breaks),
            (promises(&["A"], &[("go", "A")]), promises(&["A"], &[("go", "A"), ("on", "A")]), true, Change::None),
            (needs(&[]), needs(&["Bmi2"]), true, Change::Breaks),
            (needs(&["Bmi2"]), needs(&[]), true, Change::None),
        ] {
            let since = one(new.clone()).since(&one(old.clone()), "It", whole, false);
            assert_eq!(since.change, change, "{old:?} to {new:?}");
            assert_eq!(since.why.is_empty(), change == Change::None, "{old:?} to {new:?}");
        }
        // What a plugin's contract reaches has its order in the contract.
        let ordered = one(order(&["a", "b"], false)).since(&one(order(&["b", "a"], false)), "It", true, true);
        assert_eq!(ordered.change, Change::Breaks);
        // What one side does not have at all.
        let none = Declared::default();
        for (old, new, change) in [
            (none.clone(), one(Fact::Is("Int".into())), Change::Breaks),
            (one(can(Some(&[]))), none.clone(), Change::Breaks),
            (one(can(None)), none.clone(), Change::None),
            (none, one(can(Some(&[]))), Change::None),
        ] {
            assert_eq!(new.since(&old, "It", true, false).change, change);
        }
    }
}
