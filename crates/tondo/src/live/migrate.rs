//! Data migration (toolchain 7.10): a patch that changes what a type is
//! made of converts the values of the old shape that a frame holds as the
//! frame moves to the new code. Values have no identity (4.1 of the
//! language), so a converted copy is the value. The patch rebuilds each old
//! type from the running build's manifest, as a type of its own of the same
//! name, and a function that converts a value of it, or gives `none`.

use crate::hir::{
    Arm, Block, Callee, Expr, ExprKind, FnId, Function, Local, LocalId, Mutation, PatKind, Pattern, Place, Program,
    Stmt, TaskOp,
};
use crate::source::Span;
use crate::types::{AdtKind, Field, Payload, Ty, TyKind, Types};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// What a patch does with values of the old types frames hold: the
/// function that converts those of an old type to a new one, by their keys;
/// why values of others do not convert; and what converting does to them.
#[derive(Default)]
pub(super) struct Migrations {
    pub conversions: HashMap<(String, String), FnId>,
    pub refused: HashMap<String, String>,
    pub notes: Vec<String>,
    /// The conversions back, from a new type to the old one, by their keys,
    /// of those that lose nothing: what the old code takes back from the
    /// new, a result or a value it lent.
    pub backs: HashMap<(String, String), FnId>,
    /// The types of `conversions` whose values have identity.
    pub handles: HashSet<(String, String)>,
    /// Of the types whose values convert in place and do not convert: a
    /// function that gives `none`, with which the runtime refuses the patch
    /// if a value of one is alive, and why, by their keys.
    pub refusals: HashMap<String, (FnId, String)>,
    /// Of the conversions, by their keys, those that give `none` for some
    /// values, and for which.
    pub doubts: HashMap<(String, String), String>,
    /// Of the types whose values convert in place, those that cannot be
    /// rebuilt, and so whose values cannot either.
    pub unknown: Vec<String>,
    /// The fields renamed of each context, by its name now: their new names
    /// by their old ones.
    pub contexts: HashMap<String, HashMap<String, String>>,
}

/// Adds to the program the conversions of the old types `wanted`, by their
/// keys, which `structures` describes, those of `held` in place; and of the
/// captures of the old `closures`, by their keys and their functions' names,
/// to those of the closures of the same functions now. `latest` and `known` are
/// the types and the contexts as the last reload left them.
pub(super) fn add(
    program: &mut Program,
    structures: &serde_json::Map<String, Value>,
    wanted: &[String],
    held: &[String],
    closures: &[(String, String)],
    renamed: &HashMap<String, String>,
    (latest, known): (&serde_json::Map<String, Value>, &[super::Context]),
) -> Migrations {
    let mut migrations = Migrations::default();
    let Program { types, functions, .. } = program;
    let mut rebuild = Rebuild::new(types, structures);
    rebuild.renamed = renamed.clone();
    let mut pairs = Vec::new();
    for (key, name) in closures {
        let Some(old) = rebuild.old(key) else { continue };
        let mut captures: Vec<Ty> = functions
            .iter()
            .filter(|f| f.name == *name)
            .filter_map(|f| f.params.first().map(|env| f.locals[env.0 as usize].ty))
            .collect();
        captures.dedup();
        for new in captures {
            if super::type_key(rebuild.types, new) != *key {
                pairs.push((key.clone(), old, new));
            }
        }
    }
    for key in wanted {
        // A closure's captures go with the closure they are now, above.
        if structures.get(key).and_then(|s| s["adt"].as_str()).is_some_and(|name| name.starts_with("closure")) {
            continue;
        }
        match (rebuild.old(key), rebuild.now(key)) {
            (Some(old), Some(new)) if old != new => pairs.push((key.clone(), old, new)),
            (Some(_), Some(_)) => {}
            (None, _) => {
                let shown = key.split(" @").next().unwrap_or(key);
                migrations.refused.insert(key.clone(), format!("a reload does not convert a `{shown}`"));
                if held.contains(key) {
                    migrations.unknown.push(shown.to_string());
                }
            }
            (_, None) => {
                let shown = key.split(" @").next().unwrap_or(key);
                migrations.refused.insert(key.clone(), format!("`{shown}` is not a type of the new code"));
            }
        }
    }
    let records: HashSet<Ty> = program
        .contexts
        .iter()
        .filter_map(|fns| match *program.types.kind(program.functions[fns.maker.0 as usize].result) {
            TyKind::Handle(_, record) => Some(record),
            _ => None,
        })
        .collect();
    let mut plan = Plan {
        types: &program.types,
        contexts: &records,
        defaults: &program.field_defaults,
        renamed,
        checked: HashMap::new(),
        taken: HashMap::new(),
        trail: Vec::new(),
        open: HashMap::new(),
        wrong: false,
        said: Vec::new(),
        latest,
    };
    let (pairs, refused): (Vec<_>, Vec<_>) =
        pairs.into_iter().partition(|(key, old, new)| match plan.check(*old, *new) {
            Fate::Never(why) | Fate::Another(why) => {
                migrations.refused.insert(key.clone(), why);
                false
            }
            _ => true,
        });
    // Back, quietly: what converting does is said of the way forward.
    let notes = plan.notes();
    let backs: Vec<(String, Ty, Ty)> = pairs
        .iter()
        .filter(|(_, old, new)| {
            lossless(plan.types, renamed, *new, *old, &mut HashSet::new()) && plan.check(*new, *old).kept()
        })
        .cloned()
        .collect();
    for &(_, old, new) in pairs.iter().chain(&refused).filter(|(.., new)| records.contains(new)) {
        if let Some((context, fields)) = plan.fields_renamed(old, new) {
            migrations.contexts.entry(context).or_default().extend(fields);
        }
    }
    let checked = plan.checked.into_iter().map(|(pair, (fate, _))| (pair, fate)).collect();
    migrations.notes = notes;
    let mut generate = Generate { program, checked, memo: HashMap::new(), renamed, contexts: &records, known };
    for (key, old, new) in pairs {
        let function = generate.function(old, new);
        let doubts = match &generate.checked[&(old, new)] {
            Fate::ByValue(why) => Some(why.join("; ")),
            _ => None,
        };
        let keys = (key, super::type_key(&generate.program.types, new));
        if let Some(why) = doubts {
            migrations.doubts.insert(keys.clone(), why);
        }
        if matches!(generate.program.types.kind(old), TyKind::Handle(..)) {
            migrations.handles.insert(keys.clone());
        }
        migrations.conversions.insert(keys, function);
    }
    for (key, old, new) in backs {
        let function = generate.function(new, old);
        let new = super::type_key(&generate.program.types, new);
        migrations.backs.insert((new, key), function);
    }
    for (key, old, new) in refused {
        if held.contains(&key) {
            let function = generate.refusal(old, new);
            let why = migrations.refused[&key].clone();
            migrations.refusals.insert(key, (function, why));
        }
    }
    migrations
}

/// Whether a field gets `default`, in place of a value that does not convert
/// or as a new one: the zeros of a context's computed field are for a new one
/// alone, which no `with` has set.
fn gives(default: &Expr, replaces: bool) -> bool {
    !(replaces && matches!(default.kind, ExprKind::TaskOp(TaskOp::Zeroed, _)))
}

/// Whether every value of `from` converts to `to` and nothing of it is
/// lost: each field of `to` comes from one of `from`, each variant of
/// `from` is one of `to`, and each number fits. A pair `seen` is looked at
/// once: one that loses something says so of the whole.
fn lossless(types: &Types, renamed: &HashMap<String, String>, from: Ty, to: Ty, seen: &mut HashSet<(Ty, Ty)>) -> bool {
    if from == to || !seen.insert((from, to)) {
        return true;
    }
    let all = |a: &[Ty], b: &[Ty], seen: &mut HashSet<(Ty, Ty)>| {
        a.len() == b.len() && a.iter().zip(b).all(|(&x, &y)| lossless(types, renamed, x, y, seen))
    };
    match (types.kind(from).clone(), types.kind(to).clone()) {
        (TyKind::Adt(a), TyKind::Adt(b)) => match (types.adt(a).kind.clone(), types.adt(b).kind.clone()) {
            (AdtKind::Record(from), AdtKind::Record(to)) => keeps(types, renamed, &from, &to, seen),
            (AdtKind::Newtype(x), AdtKind::Newtype(y)) => lossless(types, renamed, x, y, seen),
            (AdtKind::Enum(from), AdtKind::Enum(to)) => {
                let payload = |p: &Payload, q: &Payload, seen: &mut HashSet<(Ty, Ty)>| match (p, q) {
                    (Payload::Unit, Payload::Unit) => true,
                    (Payload::Tuple(a), Payload::Tuple(b)) => all(a, b, seen),
                    (Payload::Record(a), Payload::Record(b)) => keeps(types, renamed, a, b, seen),
                    _ => false,
                };
                let found = targets(&from, &to, &mut |p, q| payload(p, q, seen));
                from.iter().zip(found).all(|(v, t)| t.is_some_and(|t| payload(&v.payload, &to[t].payload, seen)))
            }
            _ => false,
        },
        (TyKind::Option(a), TyKind::Option(b))
        | (TyKind::Array(a), TyKind::Array(b))
        | (TyKind::Deque(a), TyKind::Deque(b))
        | (TyKind::Set(a), TyKind::Set(b)) => lossless(types, renamed, a, b, seen),
        (TyKind::Map(k, v), TyKind::Map(j, w)) | (TyKind::Result(k, v), TyKind::Result(j, w)) => {
            all(&[k, v], &[j, w], seen)
        }
        (TyKind::Tuple(a), TyKind::Tuple(b)) => all(&a, &b, seen),
        // A value with identity is itself, what it holds converted in place.
        (TyKind::Handle(..), TyKind::Handle(..)) => follows(types, renamed, from, to),
        (TyKind::Union(a), TyKind::Union(b)) => {
            let found = members(types, renamed, &a, &b);
            a.iter().zip(found).all(|(&x, y)| y.is_some_and(|y| lossless(types, renamed, x, b[y], seen)))
        }
        _ => types.numeric_conversion(from, to) == Some(false),
    }
}

/// Whether each field of `to` comes from one of `from`, and its value is not
/// lost.
fn keeps(
    types: &Types,
    renamed: &HashMap<String, String>,
    from: &[Field],
    to: &[Field],
    seen: &mut HashSet<(Ty, Ty)>,
) -> bool {
    let found = sources(from, to, &mut |x, y| lossless(types, renamed, x, y, seen));
    to.iter()
        .zip(found)
        .all(|(field, source)| source.is_some_and(|i| lossless(types, renamed, from[i].ty, field.ty, seen)))
}

/// Whether two nominal types are one before and after the change.
fn same(types: &Types, renamed: &HashMap<String, String>, a: crate::types::AdtId, b: crate::types::AdtId) -> bool {
    let (a, b) = (super::adt_name(types, a), super::adt_name(types, b));
    a == b || renamed.get(&a) == Some(&b) || renamed.get(&b) == Some(&a)
}

/// Whether two types are one before and after the change: written the same,
/// but for the types renamed.
fn follows(types: &Types, renamed: &HashMap<String, String>, old: Ty, new: Ty) -> bool {
    let each = |a: &[Ty], b: &[Ty]| a.len() == b.len() && a.iter().zip(b).all(|(&x, &y)| follows(types, renamed, x, y));
    old == new
        || match (types.kind(old), types.kind(new)) {
            (TyKind::Adt(a), TyKind::Adt(b)) => same(types, renamed, *a, *b),
            (TyKind::Option(a), TyKind::Option(b))
            | (TyKind::Array(a), TyKind::Array(b))
            | (TyKind::Deque(a), TyKind::Deque(b))
            | (TyKind::Set(a), TyKind::Set(b)) => each(&[*a], &[*b]),
            (TyKind::Map(k, v), TyKind::Map(j, w)) | (TyKind::Result(k, v), TyKind::Result(j, w)) => {
                each(&[*k, *v], &[*j, *w])
            }
            (TyKind::Tuple(a), TyKind::Tuple(b)) => each(a, b),
            (TyKind::Handle(a, x), TyKind::Handle(b, y)) => a == b && each(&[*x], &[*y]),
            (TyKind::Fn(a, r, v, m, u), TyKind::Fn(b, s, w, n, z)) => {
                (v, m, u) == (w, n, z) && each(a, b) && each(&[*r], &[*s])
            }
            // The members of the two may be in another order.
            (TyKind::Union(a), TyKind::Union(b)) => {
                a.len() == b.len() && members(types, renamed, a, b).iter().all(Option::is_some)
            }
            _ => false,
        }
}

/// Which member of a union each member of another is, if it is one: the
/// same type before and after the change.
fn members(types: &Types, renamed: &HashMap<String, String>, from: &[Ty], to: &[Ty]) -> Vec<Option<usize>> {
    from.iter()
        .map(|&a| to.iter().position(|&b| follows(types, renamed, a, b) || follows(types, renamed, b, a)))
        .collect()
}

/// The types of the running program, rebuilt from its manifest: those that
/// are the same now are the new ones; the others, types of their own.
struct Rebuild<'a> {
    types: &'a mut Types,
    structures: &'a serde_json::Map<String, Value>,
    /// The new program's types by how they show, and its nominal types by
    /// name.
    shown: HashMap<String, Ty>,
    named: HashMap<String, Ty>,
    ghosts: HashMap<String, Ty>,
    /// The ghosts by the order they began in: when one cannot be rebuilt,
    /// those begun since may hold it.
    begun: Vec<String>,
    /// The new names of the types renamed, by their old ones.
    renamed: HashMap<String, String>,
}

impl<'a> Rebuild<'a> {
    fn new(types: &'a mut Types, structures: &'a serde_json::Map<String, Value>) -> Rebuild<'a> {
        let mut shown = HashMap::new();
        let mut named = HashMap::new();
        for ty in types.all() {
            if let TyKind::Adt(id) = types.kind(ty) {
                named.entry(super::adt_name(types, *id)).or_insert(ty);
            }
            if !matches!(types.kind(ty), TyKind::Param(_) | TyKind::Opaque(..) | TyKind::Error) {
                shown.entry(types.display(ty)).or_insert(ty);
            }
        }
        Rebuild { types, structures, shown, named, ghosts: HashMap::new(), begun: Vec::new(), renamed: HashMap::new() }
    }

    /// The type of the new program a key names, when it is the same one.
    fn unchanged(&self, key: &str) -> Option<Ty> {
        let shown = key.split(" @").next().unwrap_or(key);
        self.shown.get(shown).copied().filter(|&now| super::type_key(self.types, now) == key)
    }

    /// The old type of a key: a type of the new program when it is the
    /// same, or one rebuilt as it was; or nothing, when something in it is
    /// not rebuilt.
    fn old(&mut self, key: &str) -> Option<Ty> {
        if let Some(&ghost) = self.ghosts.get(key) {
            return Some(ghost);
        }
        let structure = self.structures.get(key)?.clone();
        if let Some(name) = structure["adt"].as_str() {
            if let Some(&now) = self.named.get(name)
                && super::type_key(self.types, now) == key
            {
                return Some(now);
            }
            let (id, ghost) = self.types.declare_adt(name.to_string());
            let before = self.begun.len();
            self.ghosts.insert(key.to_string(), ghost);
            self.begun.push(key.to_string());
            let Some(kind) = self.adt_kind(&structure, &mut |r: &mut Self, key| r.old(key)) else {
                for key in self.begun.split_off(before) {
                    self.ghosts.remove(&key);
                }
                return None;
            };
            self.types.define_adt(id, kind);
            return Some(ghost);
        }
        if let Some(now) = self.unchanged(key) {
            return Some(now);
        }
        self.composite(&structure, false, &mut |r: &mut Self, key| r.old(key))
    }

    /// The type of the new program a value of the old type of a key becomes:
    /// the nominal types of the same names.
    fn now(&mut self, key: &str) -> Option<Ty> {
        let structure = self.structures.get(key)?.clone();
        if let Some(name) = structure["adt"].as_str() {
            let name = self.renamed.get(name).map_or(name, String::as_str);
            return self.named.get(name).copied();
        }
        let shown = key.split(" @").next().unwrap_or(key);
        self.composite(&structure, true, &mut |r: &mut Self, key| r.now(key)).or_else(|| self.shown.get(shown).copied())
    }

    fn composite(
        &mut self,
        structure: &Value,
        written: bool,
        each: &mut dyn FnMut(&mut Self, &str) -> Option<Ty>,
    ) -> Option<Ty> {
        let parts = |r: &mut Self, name: &str, each: &mut dyn FnMut(&mut Self, &str) -> Option<Ty>| {
            let keys = structure[name].as_array()?.clone();
            keys.iter().map(|k| each(r, k.as_str()?)).collect::<Option<Vec<Ty>>>()
        };
        let kind = if let Some(items) = parts(self, "option", each) {
            TyKind::Option(items[0])
        } else if let Some(items) = parts(self, "array", each) {
            TyKind::Array(items[0])
        } else if let Some(items) = parts(self, "deque", each) {
            TyKind::Deque(items[0])
        } else if let Some(items) = parts(self, "set", each) {
            TyKind::Set(items[0])
        } else if let Some(items) = parts(self, "map", each) {
            TyKind::Map(items[0], items[1])
        } else if let Some(items) = parts(self, "result", each) {
            TyKind::Result(items[0], items[1])
        } else if let Some(items) = parts(self, "tuple", each) {
            TyKind::Tuple(items)
        } else if let Some(items) = parts(self, "union", each) {
            // The members of a type that is another are in the order they
            // had, which is that of its values' tags.
            return Some(match written {
                true => self.types.union(&items),
                false => self.types.intern(TyKind::Union(items)),
            });
        } else if let Some(params) = parts(self, "fn", each) {
            let result = each(self, structure["result"].as_str()?)?;
            let mode = |shown: &Value| crate::ast::Mode::ALL.into_iter().find(|m| Some(m.keyword()) == shown.as_str());
            let modes = structure["modes"].as_array()?.iter().map(mode).collect::<Option<Vec<_>>>()?;
            TyKind::Fn(params, result, structure["variadic"].as_bool()?, modes, structure["unsafe"].as_bool()?)
        } else {
            let items = parts(self, "of", each)?;
            let name = structure["handle"].as_str().unwrap_or_default();
            let handle = crate::types::Handle::CONVERTED.into_iter().find(|h| h.name() == name)?;
            return Some(self.types.handle(handle, items[0]));
        };
        Some(self.types.intern(kind))
    }

    fn adt_kind(&mut self, structure: &Value, each: &mut dyn FnMut(&mut Self, &str) -> Option<Ty>) -> Option<AdtKind> {
        let fields = |r: &mut Self, list: &Value, each: &mut dyn FnMut(&mut Self, &str) -> Option<Ty>| {
            list.as_array()?
                .iter()
                .map(|field| {
                    let ty = each(r, field[1].as_str()?)?;
                    Some(Field {
                        name: field[0].as_str()?.to_string(),
                        ty,
                        private: field[2].as_bool()?,
                        secret: false,
                    })
                })
                .collect::<Option<Vec<Field>>>()
        };
        if structure.get("record").is_some() {
            return Some(AdtKind::Record(fields(self, &structure["record"], each)?));
        }
        if let Some(inner) = structure["newtype"].as_str() {
            return Some(AdtKind::Newtype(each(self, inner)?));
        }
        let variants = structure["enum"].as_array()?.clone();
        let mut out = Vec::new();
        for variant in &variants {
            let payload = if let Some(items) = variant["tuple"].as_array() {
                Payload::Tuple(items.iter().map(|k| each(self, k.as_str()?)).collect::<Option<Vec<Ty>>>()?)
            } else if variant.get("record").is_some() {
                Payload::Record(fields(self, &variant["record"], each)?)
            } else {
                Payload::Unit
            };
            out.push(crate::types::Variant { name: variant["name"].as_str()?.to_string(), payload });
        }
        Some(AdtKind::Enum(out))
    }
}

/// What becomes of the values of an old type where the new code has one of
/// another.
#[derive(Clone, PartialEq)]
enum Fate {
    /// Every one converts.
    Converts,
    /// What it holds says whether it converts, for these reasons: a number
    /// may not fit, a variant may be gone.
    ByValue(Vec<String>),
    /// None converts, and nothing stands for one, as they are the same
    /// nominal type before and after the change: what holds one does not
    /// convert either.
    Never(String),
    /// They are not the same type: in place of a value goes a default or an
    /// empty one, which the report says.
    Another(String),
}

impl Fate {
    /// Whether the new value is made from the old one, if it can be.
    fn kept(&self) -> bool {
        !matches!(self, Fate::Another(_))
    }

    /// What becomes of what always holds a value of each of the two.
    fn and(self, other: Fate) -> Fate {
        match (self, other) {
            (Fate::Another(why), _) | (_, Fate::Another(why)) => Fate::Another(why),
            (Fate::Never(why), _) | (_, Fate::Never(why)) => Fate::Never(why),
            (Fate::ByValue(mut why), Fate::ByValue(more)) => {
                why.extend(more);
                why.sort();
                why.dedup();
                Fate::ByValue(why)
            }
            (fate, Fate::Converts) | (Fate::Converts, fate) => fate,
        }
    }
}

/// Which old types convert to the new ones, and what converting does.
struct Plan<'a> {
    types: &'a Types,
    defaults: &'a crate::hir::FieldDefaults,
    /// The records of the contexts, whose defaults are their initial values.
    contexts: &'a HashSet<Ty>,
    renamed: &'a HashMap<String, String>,
    /// What becomes of each old type as each new one, and what to say of it.
    checked: HashMap<(Ty, Ty), (Fate, Vec<Said>)>,
    /// What each pair is taken to become while it is checked, where it was
    /// found to be other than `Converts`.
    taken: HashMap<(Ty, Ty), Fate>,
    /// The pairs looked at since the first of them.
    trail: Vec<(Ty, Ty)>,
    /// The pairs being checked, and whether what each is taken to become has
    /// been used; and whether one that was used turned out wrong.
    open: HashMap<(Ty, Ty), bool>,
    wrong: bool,
    /// What to say of the pair being checked.
    said: Vec<Said>,
    /// The shapes of the running program's types as the last reload left
    /// them, by name.
    latest: &'a serde_json::Map<String, Value>,
}

/// What to say of the values of a type: something, or what to say of those
/// of a type it is made of.
enum Said {
    Note(String),
    Of(Ty, Ty),
}

impl Plan<'_> {
    fn note(&mut self, note: String) {
        self.said.push(Said::Note(note));
    }

    /// Whether a type has the shape that the last reload left it.
    fn current(&self, id: crate::types::AdtId) -> bool {
        let shape = self.latest.get(&super::adt_name(self.types, id)).and_then(Value::as_str);
        shape == Some(super::adt_shape(self.types, id).as_str())
    }

    /// The name now of a record as the last reload left it, and of its fields
    /// that have another one and keep their values, by the old one.
    fn fields_renamed(&mut self, old: Ty, new: Ty) -> Option<(String, HashMap<String, String>)> {
        let (&TyKind::Adt(a), &TyKind::Adt(b)) = (self.types.kind(old), self.types.kind(new)) else { return None };
        if !self.current(a) {
            return None;
        }
        let types = self.types;
        let (AdtKind::Record(from), AdtKind::Record(to)) = (&types.adt(a).kind, &types.adt(b).kind) else {
            return None;
        };
        let found = sources(from, to, &mut |a, b| self.fits(a, b).kept());
        let renamed = to.iter().zip(found).filter_map(|(field, source)| {
            let old = &from[source?].name;
            (*old != field.name).then(|| (old.clone(), field.name.clone()))
        });
        Some((super::adt_name(types, b), renamed.collect()))
    }

    /// What converting does to the values of the types checked: of each once,
    /// and only of those of the shapes that the last reload left. Conversions
    /// from older versions, which frames may still need, go without saying.
    fn notes(&mut self) -> Vec<String> {
        let mut notes = Vec::new();
        let mut seen = HashSet::new();
        let mut next: Vec<(&Said, bool)> = self.said.iter().map(|said| (said, true)).collect();
        while let Some((said, current)) = next.pop() {
            match *said {
                Said::Note(ref note) if current => notes.push(note.clone()),
                Said::Note(_) => {}
                Said::Of(old, new) => {
                    let current = match self.types.kind(old) {
                        TyKind::Adt(id) => self.current(*id),
                        _ => current,
                    };
                    if seen.insert((old, new, current)) {
                        let said = self.checked.get(&(old, new)).map_or(&[][..], |(_, said)| said);
                        next.extend(said.iter().map(|said| (said, current)));
                    }
                }
            }
        }
        self.said.clear();
        notes
    }

    /// What becomes of a value of `old` as one of `new`. A recursive type is
    /// taken to convert if the rest of it does. When that turns out wrong,
    /// all that was looked at since the first type is looked at again, with
    /// what was found of each: once for each time that the news goes around,
    /// and not once more for each type inside another.
    fn check(&mut self, old: Ty, new: Ty) -> Fate {
        if old == new {
            return Fate::Converts;
        }
        let pair = (old, new);
        self.said.push(Said::Of(old, new));
        if let Some((done, _)) = self.checked.get(&pair) {
            if let Some(used) = self.open.get_mut(&pair) {
                *used = true;
            }
            return done.clone();
        }
        if !self.open.is_empty() {
            return self.look(pair);
        }
        loop {
            let done = self.look(pair);
            if !std::mem::take(&mut self.wrong) {
                self.trail.clear();
                self.taken.clear();
                return done;
            }
            // One that does not convert does not whatever the others do.
            for pair in self.trail.drain(..) {
                if matches!(self.checked[&pair].0, Fate::Converts | Fate::ByValue(_)) {
                    let (found, _) = self.checked.remove(&pair).expect("looked at");
                    self.taken.insert(pair, found);
                }
            }
            if let Some((done, _)) = self.checked.get(&pair) {
                self.taken.clear();
                return done.clone();
            }
        }
    }

    fn look(&mut self, pair: (Ty, Ty)) -> Fate {
        let taken = self.taken.get(&pair).cloned().unwrap_or(Fate::Converts);
        self.checked.insert(pair, (taken.clone(), Vec::new()));
        self.open.insert(pair, false);
        let said = std::mem::take(&mut self.said);
        let done = taken.clone().and(self.check_kinds(pair.0, pair.1));
        let said = std::mem::replace(&mut self.said, said);
        let used = self.open.remove(&pair) == Some(true);
        self.wrong |= used && done != taken;
        self.trail.push(pair);
        self.checked.insert(pair, (done.clone(), said));
        done
    }

    /// What becomes of a value of `old` as one of `new` itself, or as its
    /// `some`.
    fn fits(&mut self, old: Ty, new: Ty) -> Fate {
        match (self.check(old, new), self.types.kind(new)) {
            (Fate::Another(why), &TyKind::Option(inner)) => match self.check(old, inner) {
                Fate::Another(_) => Fate::Another(why),
                fate => fate,
            },
            (fate, _) => fate,
        }
    }

    /// What becomes of what may hold a value of `old`, and may not: one that
    /// holds none loses nothing.
    fn may_hold(&mut self, old: Ty, new: Ty) -> Fate {
        match self.check(old, new) {
            Fate::Never(why) => {
                self.note(format!("{why}; a frame holding a `{}` stays on the old code", self.types.display(new)));
                Fate::ByValue(vec![why])
            }
            fate => fate,
        }
    }

    fn check_kinds(&mut self, old: Ty, new: Ty) -> Fate {
        let types = self.types;
        match (types.kind(old).clone(), types.kind(new).clone()) {
            (TyKind::Adt(a), TyKind::Adt(b)) => {
                let name = types.display(new);
                match self.check_adts(a, b, new, &name) {
                    Fate::Another(why) if same(types, self.renamed, a, b) => Fate::Never(why),
                    fate => fate,
                }
            }
            (TyKind::Option(a), TyKind::Option(b))
            | (TyKind::Array(a), TyKind::Array(b))
            | (TyKind::Deque(a), TyKind::Deque(b))
            | (TyKind::Set(a), TyKind::Set(b)) => self.may_hold(a, b),
            (TyKind::Map(k, v), TyKind::Map(j, w)) | (TyKind::Result(k, v), TyKind::Result(j, w)) => {
                self.may_hold(k, j).and(self.may_hold(v, w))
            }
            (TyKind::Tuple(from), TyKind::Tuple(to)) if from.len() == to.len() => {
                from.iter().zip(&to).fold(Fate::Converts, |fate, (&a, &b)| fate.and(self.check(a, b)))
            }
            // A value with identity is itself: the reload converts what it
            // holds in place, to what its type is now and to no other, or is
            // not applied.
            (TyKind::Handle(..), TyKind::Handle(..)) if follows(types, self.renamed, old, new) => Fate::Converts,
            // A union's value is one of a member, which converts to the
            // member it is now.
            (TyKind::Union(from), TyKind::Union(to)) => {
                let found = members(types, self.renamed, &from, &to);
                if found.iter().all(Option::is_none) {
                    return Fate::Another(format!(
                        "a `{}` does not convert to a `{}`",
                        types.display(old),
                        types.display(new)
                    ));
                }
                from.iter().zip(found).fold(Fate::Converts, |fate, (&member, target)| {
                    fate.and(match target {
                        Some(target) => self.may_hold(member, to[target]),
                        None => Fate::ByValue(vec![format!(
                            "`{}` is no member of `{}` now",
                            types.display(member),
                            types.display(new)
                        )]),
                    })
                })
            }
            // A function made before the reload takes and gives values of the
            // old types.
            (TyKind::Fn(..), TyKind::Fn(..)) if follows(types, self.renamed, old, new) => {
                Fate::Never(self.of_old_types(old, new))
            }
            // A number converts as `T(x)` does.
            _ => match types.numeric_conversion(old, new) {
                Some(false) => Fate::Converts,
                Some(true) => {
                    Fate::ByValue(vec![format!("a `{}` may not fit in a `{}`", types.display(old), types.display(new))])
                }
                None => {
                    Fate::Another(format!("a `{}` does not convert to a `{}`", types.display(old), types.display(new)))
                }
            },
        }
    }

    /// Why no function of a type converts to the type it is now: the first
    /// type of its parameters and result that changed.
    fn of_old_types(&self, old: Ty, new: Ty) -> String {
        let named = |ty: Ty| super::reachable(self.types, &[ty], true).into_iter().map(crate::types::AdtId);
        let shape = |id| super::adt_shape(self.types, id);
        let changed = named(old).find(|&a| {
            let now = named(new).find(|&b| same(self.types, self.renamed, a, b));
            now.is_none_or(|b| shape(a) != shape(b) || super::adt_name(self.types, a) != super::adt_name(self.types, b))
        });
        let shown = self.types.display(old);
        let changed = changed.map_or(shown.clone(), |id| super::adt_name(self.types, id));
        format!("`{changed}` changed, and a `{shown}` made before that takes or gives the old one")
    }

    /// What becomes of a nominal type's values, by its fields, variants or
    /// what it wraps.
    fn check_adts(&mut self, a: crate::types::AdtId, b: crate::types::AdtId, new: Ty, name: &str) -> Fate {
        match (self.types.adt(a).kind.clone(), self.types.adt(b).kind.clone()) {
            (AdtKind::Record(from), AdtKind::Record(to)) => self.fields(name, &from, &to, Some(new)),
            (AdtKind::Newtype(from), AdtKind::Newtype(to)) => match self.fits(from, to) {
                Fate::Another(_) => Fate::Another(format!("`{name}` wraps another type now")),
                fate => fate,
            },
            (AdtKind::Enum(from), AdtKind::Enum(to)) => {
                // Trying pairs says nothing: those chosen say what becomes of
                // their values.
                let tried = self.said.len();
                let found = targets(&from, &to, &mut |a, b| self.payload(name, a, b).kept());
                self.said.truncate(tried);
                let mut fate = Fate::Converts;
                for (variant, target) in from.iter().zip(found) {
                    let shown = format!("`{name}.{}`", variant.name);
                    let stays = "a frame holding one stays on the old code";
                    let Some(now) = target.map(|t| &to[t]) else {
                        self.note(format!("{shown} is gone: {stays}"));
                        fate = fate.and(Fate::ByValue(vec![format!("{shown} is gone")]));
                        continue;
                    };
                    if now.name != variant.name {
                        self.note(format!("{shown} is `{}` now", now.name));
                    }
                    fate = fate.and(match self.payload(name, &variant.payload, &now.payload) {
                        // Said of the type that does not convert, as this one
                        // may be the same.
                        Fate::Never(why) => {
                            self.note(format!("{why}; a frame holding a {shown} stays on the old code"));
                            Fate::ByValue(vec![why])
                        }
                        Fate::Another(_) => {
                            self.note(format!("{shown} carries something else: {stays}"));
                            Fate::ByValue(vec![format!("{shown} carries something else")])
                        }
                        fate => fate,
                    });
                }
                fate
            }
            _ => Fate::Another(format!("`{name}` is another kind of type now")),
        }
    }

    /// A record's fields, by name: those of the same type or of a type that
    /// converts keep their values, and the new ones, and those of another
    /// type, get their defaults, a record's, or the empty value of their
    /// type.
    fn fields(&mut self, name: &str, from: &[Field], to: &[Field], record: Option<Ty>) -> Fate {
        // What a closure captures is its own business; the types of the
        // values it captures are not.
        let before = self.said.len();
        let checked = self.record_fields(name, from, to, record);
        let made = self.said.split_off(before);
        // Nothing becomes of the values of one that does not convert.
        if matches!(checked, Fate::Converts | Fate::ByValue(_)) {
            let own = |said: &Said| matches!(said, Said::Note(note) if note.starts_with("`closure"));
            self.said.extend(made.into_iter().filter(|said| !own(said)));
        }
        checked
    }

    fn record_fields(&mut self, name: &str, from: &[Field], to: &[Field], record: Option<Ty>) -> Fate {
        // A field whose value may not be lost is renamed no less.
        let closure = is_closure(name);
        let tried = self.said.len();
        let found = sources(from, to, &mut |a, b| !closure && self.fits(a, b).kept());
        self.said.truncate(tried);
        let mut fate = Fate::Converts;
        for (index, (field, source)) in to.iter().zip(&found).enumerate() {
            let default = record.and_then(|record| self.defaults.given(self.types, record, index));
            let default = default.filter(|default| gives(default, source.is_some()));
            let value = source.map(|i| self.fits(from[i].ty, field.ty)).filter(Fate::kept);
            let kept = value.is_some();
            // A capture has no default nor empty value: the closure would
            // read what it never had.
            if closure && !kept {
                let change = if source.is_some() { "of another type than" } else { "which it did not capture" };
                return Fate::Another(format!("it captures `{}` now, {change} when it was made", field.name));
            }
            fate = fate.and(value.unwrap_or(Fate::Converts));
            if matches!(fate, Fate::Never(_)) {
                return fate;
            }
            if !kept && default.is_some_and(|default| crate::hir::holds_function(&mut default.clone())) {
                let change = if source.is_some() { "has another type" } else { "is new" };
                let instead = match empty_text(self.types, field.ty) {
                    Some(empty) => format!(", or leave out its default, and they get {empty}"),
                    None => String::new(),
                };
                return Fate::Another(format!(
                    "`{name}.{}` {change} and its default holds a function, which the values alive cannot be given: start the program again{instead}",
                    field.name
                ));
            }
            let empty = match default {
                Some(_) if record.is_some_and(|record| self.contexts.contains(&record)) => {
                    Some("its initial value".to_string())
                }
                Some(_) => Some("its default".to_string()),
                None => empty_text(self.types, field.ty),
            };
            match source.map(|i| &from[i]) {
                Some(old) if old.name != field.name => {
                    self.note(format!("`{name}.{}` is `{}` now", old.name, field.name))
                }
                Some(old) if kept => {
                    let to = self.types.display(field.ty);
                    let numeric = (old.ty != field.ty).then(|| self.types.numeric_conversion(old.ty, field.ty));
                    match numeric.flatten() {
                        Some(false) => self.note(format!("`{name}.{}` is `{to}` now: values alive convert", field.name)),
                        Some(true) => self.note(format!(
                            "`{name}.{}` is `{to}` now: values alive convert when they fit, and a frame holding one that does not stays on the old code",
                            field.name
                        )),
                        None if matches!(self.types.kind(field.ty), TyKind::Union(_)) && self.renames(old.ty, field.ty) => {
                            self.note(format!(
                                "`{name}.{}` is `{to}` now: values alive convert to the same member, and a frame holding one of a member that is gone stays on the old code",
                                field.name
                            ))
                        }
                        None if self.renames(old.ty, field.ty) => self.note(format!(
                            "`{name}.{}` is `{to}` now: values alive keep what the two types have by the same name",
                            field.name
                        )),
                        None => {}
                    }
                }
                Some(old) => match empty {
                    Some(empty) => {
                        // Another part of the program may hold it too.
                        let held = match *self.types.kind(old.ty) {
                            TyKind::Option(inner) => inner,
                            _ => old.ty,
                        };
                        let gone = match self.types.kind(held) {
                            TyKind::Handle(..) => format!(" and let go of their `{}`", self.types.display(held)),
                            _ => String::new(),
                        };
                        self.note(format!("`{name}.{}` has another type: values alive get {empty}{gone}", field.name))
                    }
                    None => {
                        return Fate::Another(format!(
                            "`{name}.{}` has another type, which has no empty value to start with",
                            field.name
                        ));
                    }
                },
                None => match empty {
                    Some(empty) => self.note(format!("`{name}.{}` is new: values alive get {empty}", field.name)),
                    None => {
                        let shown = self.types.display(field.ty);
                        // A default that holds a function is of no use here.
                        let instead = match self.types.kind(field.ty) {
                            TyKind::Fn(..) => format!("make it `({shown})?`, or start the program again"),
                            _ => format!("give it a default, `{}: {shown} = ...`, or make it `{shown}?`", field.name),
                        };
                        return Fate::Another(format!(
                            "`{name}.{}` is new and `{shown}` has no empty value to start with: {instead}",
                            field.name
                        ));
                    }
                },
            }
        }
        for (index, field) in from.iter().enumerate() {
            if !found.contains(&Some(index)) {
                self.note(format!("`{name}.{}` is gone", field.name));
            }
        }
        fate
    }

    /// Whether a value of `old` becomes one of a type of another name, as a
    /// field that was an `A` and is a `B`, not one of `T` that is a `T?`.
    fn renames(&self, old: Ty, new: Ty) -> bool {
        let named = |ty: Ty| super::osr::with_names(&self.types.display(ty), self.renamed);
        let (before, now) = (named(old), self.types.display(new));
        before != now && !matches!(*self.types.kind(new), TyKind::Option(inner) if before == self.types.display(inner))
    }

    /// What becomes of a variant's payload.
    fn payload(&mut self, name: &str, from: &Payload, to: &Payload) -> Fate {
        match (from, to) {
            (Payload::Unit, Payload::Unit) => Fate::Converts,
            (Payload::Tuple(a), Payload::Tuple(b)) if a.len() == b.len() => {
                a.iter().zip(b).fold(Fate::Converts, |fate, (&x, &y)| fate.and(self.fits(x, y)))
            }
            (Payload::Record(a), Payload::Record(b)) => self.fields(name, a, b, None),
            _ => Fate::Another(format!("`{name}` carries something else")),
        }
    }
}

/// Whether a type, by its name, is what a closure captures.
fn is_closure(name: &str) -> bool {
    name.starts_with("closure")
}

/// Which old field each new field takes its value from: the one of its
/// name; or, when as many fields are gone as are new, the one gone in the
/// same order, if its value fits: a field renamed.
fn sources(from: &[Field], to: &[Field], fits: &mut dyn FnMut(Ty, Ty) -> bool) -> Vec<Option<usize>> {
    let mut found: Vec<Option<usize>> = to.iter().map(|f| from.iter().position(|g| g.name == f.name)).collect();
    let gone: Vec<usize> = (0..from.len()).filter(|&i| !to.iter().any(|f| f.name == from[i].name)).collect();
    let new: Vec<usize> = (0..to.len()).filter(|&j| found[j].is_none()).collect();
    if !gone.is_empty() && gone.len() == new.len() && gone.iter().zip(&new).all(|(&i, &j)| fits(from[i].ty, to[j].ty)) {
        for (&i, &j) in gone.iter().zip(&new) {
            found[j] = Some(i);
        }
    }
    found
}

/// Which new variant each old variant is: the one of its name; or, when as
/// many variants are gone as are new, the new one in the same order, if its
/// payload converts: a variant renamed.
fn targets(
    from: &[crate::types::Variant],
    to: &[crate::types::Variant],
    converts: &mut dyn FnMut(&Payload, &Payload) -> bool,
) -> Vec<Option<usize>> {
    let mut found: Vec<Option<usize>> = from.iter().map(|v| to.iter().position(|w| w.name == v.name)).collect();
    let gone: Vec<usize> = (0..from.len()).filter(|&i| found[i].is_none()).collect();
    let new: Vec<usize> = (0..to.len()).filter(|&j| !from.iter().any(|v| v.name == to[j].name)).collect();
    if !gone.is_empty()
        && gone.len() == new.len()
        && gone.iter().zip(&new).all(|(&i, &j)| converts(&from[i].payload, &to[j].payload))
    {
        for (&i, &j) in gone.iter().zip(&new) {
            found[i] = Some(j);
        }
    }
    found
}

/// The empty value of a type, as a report shows it, if it has one.
fn empty_text(types: &Types, ty: Ty) -> Option<String> {
    Some(match types.kind(ty) {
        TyKind::Int(_) | TyKind::Byte => "0".into(),
        TyKind::Float(_) => "0.0".into(),
        TyKind::Bool => "false".into(),
        TyKind::String => "\"\"".into(),
        TyKind::Unit => "()".into(),
        TyKind::Option(_) => "none".into(),
        TyKind::Array(_) | TyKind::Deque(_) => "[]".into(),
        TyKind::Set(_) => "Set[]".into(),
        TyKind::Map(..) => "[:]".into(),
        TyKind::Tuple(items) => {
            let items: Option<Vec<String>> = items.iter().map(|&t| empty_text(types, t)).collect();
            format!("({})", items?.join(", "))
        }
        TyKind::Adt(id) => match &types.adt(*id).kind {
            AdtKind::Record(fields) => {
                fields.iter().try_for_each(|f| empty_text(types, f.ty).map(|_| ()))?;
                format!("an empty `{}`", types.display(ty))
            }
            AdtKind::Newtype(inner) => empty_text(types, *inner)?,
            AdtKind::Enum(_) => return None,
        },
        _ => return None,
    })
}

/// The conversion functions, written as the checker writes a program.
struct Generate<'a> {
    program: &'a mut Program,
    checked: HashMap<(Ty, Ty), Fate>,
    memo: HashMap<(Ty, Ty), FnId>,
    renamed: &'a HashMap<String, String>,
    /// The records of the contexts, and the contexts as the last reload left
    /// them, by which a field is known.
    contexts: &'a HashSet<Ty>,
    known: &'a [super::Context],
}

/// A conversion function being written: its locals and statements.
struct Body {
    locals: Vec<Local>,
    stmts: Vec<Stmt>,
}

impl Body {
    fn local(&mut self, name: &str, ty: Ty) -> LocalId {
        self.locals.push(Local { name: format!("<{name}>"), ty, mutable: false, lent: false, span: Span::default() });
        LocalId(self.locals.len() as u32 - 1)
    }
}

fn expr(kind: ExprKind, ty: Ty) -> Expr {
    Expr { kind, ty, span: Span::default() }
}

fn pattern(kind: PatKind, ty: Ty) -> Pattern {
    Pattern { kind, ty, span: Span::default() }
}

impl Generate<'_> {
    /// Whether the plan has a conversion of `old` to `new`, which gives
    /// `none` for a value that does not convert.
    fn converts(&self, old: Ty, new: Ty) -> bool {
        old == new || self.checked.get(&(old, new)).is_some_and(Fate::kept)
    }

    /// The function that converts a value of `old` to `new`, or gives `none`.
    fn function(&mut self, old: Ty, new: Ty) -> FnId {
        if let Some(&id) = self.memo.get(&(old, new)) {
            return id;
        }
        if matches!(self.checked.get(&(old, new)), Some(Fate::Never(_))) {
            return self.refusal(old, new);
        }
        self.written(old, new, &mut |this, body, value| {
            let converted = this.convert(body, value.clone(), old, new);
            match this.program.types.null_in_zeros(old) {
                true => this.unless_zeroed(body, value, converted, new),
                false => converted,
            }
        })
    }

    /// `converted`, with what `body` does for it, unless `old` is zeros,
    /// which become those of `new`: a context's record has them for a field
    /// whose first value is computed, which is in a place of its own.
    fn unless_zeroed(&mut self, body: &mut Body, old: Expr, converted: Expr, new: Ty) -> Expr {
        let option = converted.ty;
        let zeroed = self.some(expr(ExprKind::TaskOp(TaskOp::Zeroed, Vec::new()), new));
        let then = Block { stmts: Vec::new(), tail: Some(Box::new(zeroed)), ty: option };
        let made = Block { stmts: std::mem::take(&mut body.stmts), tail: Some(Box::new(converted)), ty: option };
        let asked = expr(ExprKind::TaskOp(TaskOp::IsZeroed, vec![old]), Ty::BOOL);
        let made = expr(ExprKind::Block(made), option);
        expr(ExprKind::If(Box::new(asked), then, Some(Box::new(made))), option)
    }

    /// A function from `old` to `new?`, whose body `tail` writes of its
    /// parameter.
    fn written(&mut self, old: Ty, new: Ty, tail: &mut dyn FnMut(&mut Self, &mut Body, Expr) -> Expr) -> FnId {
        let option = self.program.types.intern(TyKind::Option(new));
        let id = FnId(self.program.functions.len() as u32);
        let name = format!("migrate {}", self.program.types.display(new));
        let empty = Block { stmts: Vec::new(), tail: None, ty: option };
        self.program.functions.push(Function {
            name,
            generics: Vec::new(),
            params: vec![LocalId(0)],
            modes: vec![crate::ast::Mode::Ref],
            locals: Vec::new(),
            result: option,
            fallible: false,
            body: empty,
            moves: Default::default(),
            test: false,
            needs: 0,
            span: Default::default(),
        });
        self.memo.insert((old, new), id);
        let mut body = Body { locals: Vec::new(), stmts: Vec::new() };
        let param = body.local("old", old);
        let tail = tail(self, &mut body, expr(ExprKind::Local(param), old));
        let function = &mut self.program.functions[id.0 as usize];
        function.locals = body.locals;
        function.body = Block { stmts: body.stmts, tail: Some(Box::new(tail)), ty: option };
        id
    }

    /// The function that gives `none` for any value of `old`, which does not
    /// convert to `new`.
    fn refusal(&mut self, old: Ty, new: Ty) -> FnId {
        self.written(old, new, &mut |this, _, _| {
            let option = this.program.types.intern(TyKind::Option(new));
            expr(ExprKind::Variant(0, Vec::new()), option)
        })
    }

    fn some(&mut self, value: Expr) -> Expr {
        let ty = self.program.types.intern(TyKind::Option(value.ty));
        expr(ExprKind::Variant(1, vec![(0, value)]), ty)
    }

    /// `value` as a value of `new`: itself, converted, its `some`, or the
    /// empty value of `new`, as the plan says.
    fn value(&mut self, value: Expr, old: Ty, new: Ty) -> Expr {
        if old == new {
            return value;
        }
        // A number that always fits converts in place; one that may not, in
        // a function of its own. A value with identity is itself.
        if self.program.types.numeric_conversion(old, new) == Some(false) {
            return expr(ExprKind::Convert(Box::new(value)), new);
        }
        if matches!(self.program.types.kind(old), TyKind::Handle(..)) && self.converts(old, new) {
            return expr(ExprKind::Retype(Box::new(value)), new);
        }
        if self.converts(old, new) {
            let function = self.function(old, new);
            let option = self.program.types.intern(TyKind::Option(new));
            let call = expr(ExprKind::Call(Callee::Fn(function), Vec::new(), vec![value]), option);
            return expr(ExprKind::Try(Box::new(call)), new);
        }
        if let TyKind::Option(inner) = *self.program.types.kind(new)
            && self.converts(old, inner)
        {
            let inner = self.value(value, old, inner);
            return self.some(inner);
        }
        self.empty(new)
    }

    fn empty(&mut self, ty: Ty) -> Expr {
        let types = &self.program.types;
        let kind = match types.kind(ty).clone() {
            TyKind::Int(_) | TyKind::Byte => ExprKind::Int(0),
            TyKind::Float(_) => ExprKind::Float(0.0),
            TyKind::Bool => ExprKind::Bool(false),
            TyKind::String => ExprKind::Str(String::new()),
            TyKind::Unit => ExprKind::Unit,
            TyKind::Option(_) => ExprKind::Variant(0, Vec::new()),
            TyKind::Array(_) | TyKind::Deque(_) => ExprKind::ArrayOp(crate::hir::ArrayOp::New, Vec::new()),
            TyKind::Set(_) => ExprKind::Set(Vec::new()),
            TyKind::Map(..) => ExprKind::Map(Vec::new()),
            TyKind::Tuple(items) => ExprKind::Aggregate(items.iter().map(|&t| self.empty(t)).collect()),
            TyKind::Adt(id) => match types.adt(id).kind.clone() {
                AdtKind::Record(fields) => {
                    ExprKind::Record(fields.iter().enumerate().map(|(i, f)| (i as u32, self.empty(f.ty))).collect())
                }
                AdtKind::Newtype(inner) => ExprKind::Retype(Box::new(self.empty(inner))),
                AdtKind::Enum(_) => unreachable!("the plan gives no enum an empty value"),
            },
            _ => unreachable!("the plan gives this type no empty value"),
        };
        expr(kind, ty)
    }

    /// The new record's fields from the old one's, by name or renamed; a
    /// new one, or one of a type it does not convert to, has its default,
    /// a record's, or its type's empty value.
    fn fields(
        &mut self,
        read: &dyn Fn(usize) -> Expr,
        from: &[Field],
        to: &[Field],
        record: Option<Ty>,
    ) -> Vec<(u32, Expr)> {
        // A closure's captures go by their names alone, as a frame's do.
        let closure = record.is_some_and(|record| is_closure(&self.program.types.display(record)));
        let found = sources(from, to, &mut |a, b| !closure && self.fits(a, b));
        let defaults = record.and_then(|record| {
            let Program { field_defaults, types, .. } = &mut *self.program;
            field_defaults.of(types, record)
        });
        to.iter()
            .zip(found)
            .enumerate()
            .map(|(index, (field, source))| {
                let mut default = defaults.as_ref().and_then(|defaults| defaults.get(index).cloned().flatten());
                default.take_if(|default| !gives(default, source.is_some()));
                // A migration is synthetic. A copied default has no
                // source site in this function either.
                if let Some(value) = &mut default {
                    crate::hir::locate_constant(value, Span::default());
                }
                let value = match (source, default) {
                    (Some(old), Some(default)) if !self.fits(from[old].ty, field.ty) => default,
                    (Some(old), _) => self.value(read(old), from[old].ty, field.ty),
                    (None, Some(default)) => default,
                    (None, None) => self.empty(field.ty),
                };
                (index as u32, value)
            })
            .collect()
    }

    /// The fields of a context's new record that change what they are made of,
    /// each with zeros where the old record has nothing else for it: a
    /// computed one that no `with` set is in a place of its own.
    fn unread(
        &mut self,
        known: &[(String, bool)],
        from: &[Field],
        to: &[Field],
        record: Ty,
        fields: &mut [(u32, Expr)],
    ) {
        let found = sources(from, to, &mut |a, b| self.fits(a, b));
        for ((index, value), source) in fields.iter_mut().zip(found) {
            let Some(old) = source.map(|source| &from[source]).filter(|old| old.ty != to[*index as usize].ty) else {
                continue;
            };
            let Some(number) = known.iter().position(|(name, _)| *name == old.name) else { continue };
            let default = self.program.field_defaults.given(&self.program.types, record, *index as usize);
            let computed = known[number].1 || default.is_some_and(|default| !gives(default, true));
            let ty = value.ty;
            let asked = expr(ExprKind::TaskOp(TaskOp::ContextUnread(number as u32, computed), Vec::new()), Ty::BOOL);
            let zeroed = expr(ExprKind::TaskOp(TaskOp::Zeroed, Vec::new()), ty);
            let zeroed = Block { stmts: Vec::new(), tail: Some(Box::new(zeroed)), ty };
            let made = std::mem::replace(value, expr(ExprKind::Unit, Ty::UNIT));
            *value = expr(ExprKind::If(Box::new(asked), zeroed, Some(Box::new(made))), ty);
        }
    }

    /// The body's value: `old` as `some` of a value of `new`, or `none`.
    fn convert(&mut self, body: &mut Body, old: Expr, from: Ty, to: Ty) -> Expr {
        let option = self.program.types.intern(TyKind::Option(to));
        let types = &self.program.types;
        let field = |base: &Expr, index: usize, ty: Ty| expr(ExprKind::Field(Box::new(base.clone()), index as u32), ty);
        let converted = match (types.kind(from).clone(), types.kind(to).clone()) {
            (TyKind::Adt(a), TyKind::Adt(b)) => match (types.adt(a).kind.clone(), types.adt(b).kind.clone()) {
                (AdtKind::Record(old_fields), AdtKind::Record(new_fields)) => {
                    let read = |index: usize| field(&old, index, old_fields[index].ty);
                    let context = self.contexts.contains(&to).then(|| super::adt_name(types, a));
                    let known = context.and_then(|name| self.known.iter().find(|(known, _)| *known == name));
                    let mut fields = self.fields(&read, &old_fields, &new_fields, Some(to));
                    if let Some((_, known)) = known {
                        self.unread(known, &old_fields, &new_fields, to, &mut fields);
                    }
                    expr(ExprKind::Record(fields), to)
                }
                (AdtKind::Newtype(inner), AdtKind::Newtype(target)) => {
                    let unwrapped = expr(ExprKind::Retype(Box::new(old)), inner);
                    let value = self.value(unwrapped, inner, target);
                    expr(ExprKind::Retype(Box::new(value)), to)
                }
                (AdtKind::Enum(old_variants), AdtKind::Enum(new_variants)) => {
                    return self.variants(body, old, from, to, &old_variants, &new_variants);
                }
                _ => unreachable!("the plan converts records, newtypes and enums"),
            },
            (TyKind::Option(a), TyKind::Option(b)) => {
                let x = body.local("some", a);
                let value = self.value(expr(ExprKind::Local(x), a), a, b);
                let arms = vec![
                    (pattern(PatKind::Variant(0, Vec::new()), from), expr(ExprKind::Variant(0, Vec::new()), to)),
                    (
                        pattern(PatKind::Variant(1, vec![pattern(PatKind::Binding(x), a)]), from),
                        expr(ExprKind::Variant(1, vec![(0, value)]), to),
                    ),
                ];
                return self.choose(old, arms, option);
            }
            (TyKind::Result(a, e), TyKind::Result(b, f)) => {
                let (x, y) = (body.local("ok", a), body.local("err", e));
                let ok = self.value(expr(ExprKind::Local(x), a), a, b);
                let err = self.value(expr(ExprKind::Local(y), e), e, f);
                let arms = vec![
                    (
                        pattern(PatKind::Variant(0, vec![pattern(PatKind::Binding(x), a)]), from),
                        expr(ExprKind::Variant(0, vec![(0, ok)]), to),
                    ),
                    (
                        pattern(PatKind::Variant(1, vec![pattern(PatKind::Binding(y), e)]), from),
                        expr(ExprKind::Variant(1, vec![(0, err)]), to),
                    ),
                ];
                return self.choose(old, arms, option);
            }
            (TyKind::Handle(..), TyKind::Handle(..)) => expr(ExprKind::Retype(Box::new(old)), to),
            (TyKind::Union(old_members), TyKind::Union(new_members)) => {
                let found = members(types, self.renamed, &old_members, &new_members);
                let mut arms = Vec::new();
                for (index, (&member, target)) in old_members.iter().zip(found).enumerate() {
                    let x = body.local("member", member);
                    let value = match target {
                        Some(target) => {
                            let value = self.value(expr(ExprKind::Local(x), member), member, new_members[target]);
                            self.some(expr(ExprKind::Variant(target as u32, vec![(0, value)]), to))
                        }
                        None => expr(ExprKind::Variant(0, Vec::new()), option),
                    };
                    let bound = pattern(PatKind::Binding(x), member);
                    arms.push(Arm {
                        pattern: pattern(PatKind::Variant(index as u32, vec![bound]), from),
                        guard: None,
                        body: value,
                    });
                }
                return expr(ExprKind::Match(Box::new(old), arms), option);
            }
            (TyKind::Tuple(items), TyKind::Tuple(targets)) => {
                let values = items.iter().zip(&targets).enumerate().map(|(i, (&a, &b))| (i, a, b)).collect::<Vec<_>>();
                let values = values.into_iter().map(|(i, a, b)| self.value(field(&old, i, a), a, b)).collect();
                expr(ExprKind::Aggregate(values), to)
            }
            (TyKind::Array(a), TyKind::Array(b)) | (TyKind::Deque(a), TyKind::Deque(b)) => {
                let item = body.local("item", a);
                let value = self.value(expr(ExprKind::Local(item), a), a, b);
                self.collect(body, old, pattern(PatKind::Binding(item), a), to, Mutation::Push, vec![value], Ty::UNIT)
            }
            (TyKind::Set(a), TyKind::Set(b)) => {
                let item = body.local("item", a);
                let value = self.value(expr(ExprKind::Local(item), a), a, b);
                self.collect(body, old, pattern(PatKind::Binding(item), a), to, Mutation::Insert, vec![value], Ty::BOOL)
            }
            (TyKind::Map(k, v), TyKind::Map(j, w)) => {
                let (key, value) = (body.local("key", k), body.local("value", v));
                let entry = self.program.types.intern(TyKind::Tuple(vec![k, v]));
                let entry = pattern(
                    PatKind::Fields(vec![pattern(PatKind::Binding(key), k), pattern(PatKind::Binding(value), v)]),
                    entry,
                );
                let key = self.value(expr(ExprKind::Local(key), k), k, j);
                let value = self.value(expr(ExprKind::Local(value), v), v, w);
                let replaced = self.program.types.intern(TyKind::Option(w));
                self.collect(body, old, entry, to, Mutation::Insert, vec![key, value], replaced)
            }
            _ if self.program.types.numeric_conversion(from, to).is_some() => {
                let error = self.conversion_error();
                let result = self.program.types.intern(TyKind::Result(to, error));
                let converted = expr(ExprKind::Convert(Box::new(old)), result);
                let value = body.local("value", to);
                let arms = vec![
                    Arm {
                        pattern: pattern(PatKind::Variant(0, vec![pattern(PatKind::Binding(value), to)]), result),
                        guard: None,
                        body: self.some(expr(ExprKind::Local(value), to)),
                    },
                    Arm {
                        pattern: pattern(PatKind::Variant(1, vec![pattern(PatKind::Wildcard, error)]), result),
                        guard: None,
                        body: expr(ExprKind::Variant(0, Vec::new()), option),
                    },
                ];
                return expr(ExprKind::Match(Box::new(converted), arms), option);
            }
            _ => unreachable!("the plan converts only these"),
        };
        self.some(converted)
    }

    /// A match of `old` with these arms, each giving its `some`.
    fn choose(&mut self, old: Expr, arms: Vec<(Pattern, Expr)>, option: Ty) -> Expr {
        let arms =
            arms.into_iter().map(|(pattern, value)| Arm { pattern, guard: None, body: self.some(value) }).collect();
        expr(ExprKind::Match(Box::new(old), arms), option)
    }

    /// An enum's variants, by name: a value of one the new type has not, or
    /// whose payload does not convert, gives `none`.
    fn variants(
        &mut self,
        body: &mut Body,
        old: Expr,
        from: Ty,
        to: Ty,
        old_variants: &[crate::types::Variant],
        new_variants: &[crate::types::Variant],
    ) -> Expr {
        let option = self.program.types.intern(TyKind::Option(to));
        let found = targets(old_variants, new_variants, &mut |a, b| self.payload_fits(a, b));
        let mut arms = Vec::new();
        for (index, variant) in old_variants.iter().enumerate() {
            let parts = variant.payload.types();
            let locals: Vec<LocalId> = parts.iter().map(|&t| body.local("payload", t)).collect();
            let patterns = locals.iter().zip(&parts).map(|(&l, &t)| pattern(PatKind::Binding(l), t)).collect();
            let pattern = pattern(PatKind::Variant(index as u32, patterns), from);
            let read = |i: usize| expr(ExprKind::Local(locals[i]), parts[i]);
            let value = match found[index].map(|t| (t, &new_variants[t].payload)) {
                Some((t, Payload::Unit)) if matches!(variant.payload, Payload::Unit) => {
                    self.some(expr(ExprKind::Variant(t as u32, Vec::new()), to))
                }
                Some((t, Payload::Tuple(targets)))
                    if matches!(&variant.payload, Payload::Tuple(items) if items.len() == targets.len()
                        && items.iter().zip(targets).all(|(&a, &b)| self.fits(a, b))) =>
                {
                    let values =
                        parts.iter().zip(targets).enumerate().map(|(i, (&a, &b))| (i, a, b)).collect::<Vec<_>>();
                    let values = values.into_iter().map(|(i, a, b)| (i as u32, self.value(read(i), a, b))).collect();
                    self.some(expr(ExprKind::Variant(t as u32, values), to))
                }
                Some((t, Payload::Record(targets)))
                    if matches!(&variant.payload, Payload::Record(_))
                        && self.record_fits(&variant.payload, targets) =>
                {
                    let Payload::Record(fields) = &variant.payload else { unreachable!() };
                    let values = self.fields(&read, fields, targets, None);
                    self.some(expr(ExprKind::Variant(t as u32, values), to))
                }
                _ => expr(ExprKind::Variant(0, Vec::new()), option),
            };
            arms.push(Arm { pattern, guard: None, body: value });
        }
        expr(ExprKind::Match(Box::new(old), arms), option)
    }

    /// The error of a numeric conversion, which the prelude declares.
    fn conversion_error(&self) -> Ty {
        let types = &self.program.types;
        types
            .all()
            .find(|&ty| matches!(types.kind(ty), TyKind::Adt(id) if types.adt(*id).name == "NumericConversionError"))
            .expect("the prelude's `NumericConversionError`")
    }

    fn fits(&self, old: Ty, new: Ty) -> bool {
        self.converts(old, new)
            || matches!(*self.program.types.kind(new), TyKind::Option(inner) if self.converts(old, inner))
    }

    /// Whether a variant's payload converts, as the plan says.
    fn payload_fits(&self, from: &Payload, to: &Payload) -> bool {
        match (from, to) {
            (Payload::Unit, Payload::Unit) => true,
            (Payload::Tuple(a), Payload::Tuple(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(&x, &y)| self.fits(x, y))
            }
            (Payload::Record(_), Payload::Record(fields)) => self.record_fits(from, fields),
            _ => false,
        }
    }

    /// Whether a record payload converts: as a record does, its new fields
    /// and those of another type getting empty values.
    fn record_fits(&self, from: &Payload, to: &[Field]) -> bool {
        let Payload::Record(from) = from else { return false };
        let found = sources(from, to, &mut |a, b| self.fits(a, b));
        to.iter().zip(found).all(|(field, source)| {
            source.is_some_and(|i| self.fits(from[i].ty, field.ty))
                || empty_text(&self.program.types, field.ty).is_some()
        })
    }

    /// A new collection of the converted items of `old`.
    #[allow(clippy::too_many_arguments)]
    fn collect(
        &mut self,
        body: &mut Body,
        old: Expr,
        item: Pattern,
        to: Ty,
        mutation: Mutation,
        values: Vec<Expr>,
        result: Ty,
    ) -> Expr {
        let out = body.local("out", to);
        let empty = self.empty(to);
        body.stmts.push(Stmt::Let(out, empty));
        let place = Place { local: out, path: Vec::new() };
        let add = expr(ExprKind::Mutate(mutation, place, values), result);
        let each = Block { stmts: vec![Stmt::Expr(add)], tail: None, ty: Ty::UNIT };
        body.stmts.push(Stmt::ForEach { pattern: item, source: old, body: each });
        expr(ExprKind::Local(out), to)
    }
}
