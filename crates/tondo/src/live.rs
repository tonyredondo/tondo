//! Live builds (toolchain 7.10): debug builds whose code changes while
//! they run. Every call of one of the program's functions goes through a
//! slot of a table, and the image keeps tables of what a patch may use of
//! it: the runtime's functions, the functions of C it calls and the
//! identity of each type. A patch is the program compiled again; the
//! runtime maps it and points the slots at its functions, and the old
//! code stays for the frames still in it.

mod migrate;
mod osr;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;

/// What codegen needs of a live build, and what it tells of it.
#[derive(Clone)]
pub struct Build {
    /// The build's identity, which its program reports.
    pub id: String,
    /// The slot of each function by its identity: its name, its
    /// parameters and its result.
    pub slots: HashMap<String, u32>,
    pub capacity: u32,
    /// The runtime's functions, in the order of the image's table.
    pub runtime: Vec<String>,
    /// The functions of C the image calls, and the types whose identity it
    /// holds, in the order of their tables.
    pub c: Vec<String>,
    pub data: Vec<String>,
    /// A hash of each function's code, to tell what a patch changes.
    pub code: HashMap<String, u64>,
    /// The debugger's sites of the build.
    pub sites: u32,
    /// For a patch: what the running program has.
    pub patch: Option<Base>,
    /// The nominal types a frame of each function may keep in values with
    /// identity, which a patch does not convert, by the function's name.
    pub holds: HashMap<String, std::collections::BTreeSet<String>>,
    /// Each function's lines and points, by its identity: what moves frames
    /// to new code; and what each type their states hold is made of, by its
    /// key.
    pub points: serde_json::Map<String, serde_json::Value>,
    /// The points of the versions of functions that patches replaced since
    /// the build, which frames may still run, as `points` each.
    pub older: Vec<serde_json::Value>,
    pub structures: serde_json::Map<String, serde_json::Value>,
    /// For a patch: the functions that convert values of the running
    /// program's types to the new ones, in the order of the patch's table;
    /// and those of them that convert what values with identity hold, in
    /// place, by their places there.
    pub migrations: Vec<crate::hir::FnId>,
    pub objects: Vec<usize>,
    /// For a patch: the entries its functions need, which a compilation
    /// finds out and the next one writes.
    pub catch_ups: CatchUps,
    /// The contexts, each by its number in the program's tables.
    pub contexts: Vec<Context>,
    /// The nominal types that patches took out, by name, each with the last
    /// shape it had, which old code may still read.
    pub gone: HashMap<String, String>,
}

/// A context of a live build: its name, and the name of each of its fields,
/// by the field's number in the program's tables, with whether its first
/// value was computed in some version of the code; one that is gone has no
/// name.
pub type Context = (String, Vec<(String, bool)>);

/// A context by its functions and its record.
pub(crate) fn context(types: &crate::types::Types, fns: &crate::hir::ContextFns, record: crate::types::Ty) -> Context {
    let crate::types::TyKind::Adt(id) = *types.kind(record) else { unreachable!("a context is a record") };
    let crate::types::AdtKind::Record(fields) = &types.adt(id).kind else { unreachable!("a context is a record") };
    let computed = |at: u32| fns.computed.iter().any(|&(field, ..)| field == at);
    let fields = (0..).zip(fields).map(|(at, field)| (field.name.clone(), computed(at))).collect();
    (adt_name(types, id), fields)
}

/// Has the conversions give a context's new fields their initial values, as a
/// type's new fields get their defaults: the constants, and for the computed
/// ones the zeros that a record has until a task first reads them.
fn initial_values(program: &mut crate::hir::Program) {
    use crate::hir::{ExprKind, TaskOp};
    for fns in &program.contexts {
        // The maker gives `Ref(record)`.
        let made = program.functions[fns.maker.0 as usize].body.tail.as_deref().map(|made| &made.kind);
        let Some(ExprKind::TaskOp(TaskOp::RefNew, record)) = made else { unreachable!("a `Ref`") };
        let ExprKind::Record(values) = &record[0].kind else { unreachable!("a record") };
        let mut given = vec![None; values.len()];
        values.iter().for_each(|(field, value)| given[*field as usize] = Some(value.clone()));
        program.field_defaults.records.insert(record[0].ty, given);
    }
}

/// Has the fields given a constant, whose first values the running program
/// computed, computed still, each by a function that gives the constant. The
/// record that a task may have read holds zeros for such a field, and the
/// value computed, if a task read it, is where the function put it.
fn computed_still(program: &mut crate::hir::Program, known: &[Context]) {
    use crate::hir::{ExprKind, FnId, TaskOp};
    use crate::types::{Handle, TyKind};
    let (types, functions) = (&program.types, &mut program.functions);
    let now = program.contexts.iter().map(|fns| {
        let TyKind::Handle(Handle::Ref, record) = *types.kind(functions[fns.maker.0 as usize].result) else {
            unreachable!("a context's maker gives a `Ref`")
        };
        context(types, fns, record)
    });
    let (now, mut known): (Vec<Context>, _) = (now.collect(), known.to_vec());
    let numbers = numbered(&mut known, now.clone());
    for ((fns, (_, fields)), (number, places)) in program.contexts.iter_mut().zip(now).zip(numbers) {
        for ((at, (name, computed)), place) in (0u32..).zip(fields).zip(places) {
            if computed || !known[number as usize].1[place as usize].1 {
                continue;
            }
            // The maker gives `Ref(record)`, with the constant in it.
            let mut function = functions[fns.maker.0 as usize].clone();
            let given = |function: &mut crate::hir::Function, keep: bool| {
                let made = function.body.tail.as_deref_mut().map(|made| &mut made.kind);
                let Some(ExprKind::TaskOp(TaskOp::RefNew, record)) = made else { unreachable!("a `Ref`") };
                let ExprKind::Record(values) = &mut record[0].kind else { unreachable!("a record") };
                for (_, value) in values.iter_mut().filter(|(field, _)| (*field == at) != keep) {
                    value.kind = ExprKind::TaskOp(TaskOp::Zeroed, Vec::new());
                }
            };
            given(&mut function, true);
            given(&mut functions[fns.maker.0 as usize], false);
            function.name = format!("{}.{name}", function.name);
            let named = function.name.trim_start_matches("context ").to_string();
            functions.push(function);
            fns.computed.push((at, FnId(functions.len() as u32 - 1), named));
        }
    }
}

/// The numbers of the contexts `now` and of their fields, among those `known`,
/// which gets the ones it has not: a program's tables and the fields a `with`
/// set in them go by them, so that a patch keeps each one's. One that is gone
/// loses its name, and its number is nobody's from then on.
pub(crate) fn numbered(known: &mut Vec<Context>, now: Vec<Context>) -> Vec<(u32, Vec<u32>)> {
    for (name, _) in known.iter_mut().filter(|(name, _)| !now.iter().any(|(now, _)| now == name)) {
        name.clear();
    }
    let mut numbers = Vec::new();
    for (context, has) in now {
        let at = known.iter().position(|(other, _)| *other == context).unwrap_or_else(|| {
            known.push((context, Vec::new()));
            known.len() - 1
        });
        let fields = &mut known[at].1;
        for (name, _) in fields.iter_mut().filter(|(name, _)| !has.iter().any(|(now, _)| now == name)) {
            name.clear();
        }
        let mut places = Vec::new();
        for (name, computed) in has {
            let place = fields.iter().position(|(known, _)| *known == name).unwrap_or(fields.len());
            match fields.get_mut(place) {
                Some(field) => field.1 |= computed,
                None => fields.push((name, computed)),
            }
            places.push(place as u32);
        }
        numbers.push((at as u32, places));
    }
    numbers
}

/// The entries of each point: the statements each runs, by their points. A
/// version of the code that passed other bindings needs another.
pub type Entries = std::collections::BTreeMap<u32, std::collections::BTreeSet<Vec<u32>>>;
/// The entries of each function, by its name and where it starts.
pub type CatchUps = HashMap<(String, u32), Entries>;

/// The types renamed, new names by old: of the types the old program had
/// and the new has not, each of those the new has and the old had not of the
/// same kind and mostly the same fields or variants, if it is the one.
fn renamed_types(
    old: &serde_json::Map<String, serde_json::Value>,
    new: &HashMap<String, String>,
) -> HashMap<String, String> {
    // A shape's kind and the names of its fields or variants, or what a
    // newtype wraps.
    let members = |shape: &str| -> (char, Vec<String>) {
        if let Some(inner) = shape.strip_prefix("= ") {
            return ('=', vec![inner.to_string()]);
        }
        let record = shape.starts_with('{');
        let (mut depth, mut word, mut names, mut naming) = (0, String::new(), Vec::new(), true);
        for c in shape.chars() {
            match c {
                '{' | '[' | '(' => depth += 1,
                '}' | ']' | ')' => depth -= 1,
                _ => {}
            }
            let top = if record { depth == 1 } else { depth == 0 };
            match c {
                ':' if record && top && naming => {
                    names.push(word.trim().to_string());
                    naming = false;
                }
                ',' if record && top => (word, naming) = (String::new(), true),
                '|' if !record && top => (word, naming) = (String::new(), true),
                c if !record && top && naming && (c == '(' || c == ' ' && !word.trim().is_empty()) => {
                    names.push(word.trim().to_string());
                    naming = false;
                }
                c if top && naming && c != '{' => word.push(c),
                _ => {}
            }
        }
        if !record && naming && !word.trim().is_empty() {
            names.push(word.trim().to_string());
        }
        (if record { '{' } else { '|' }, names)
    };
    let gone: Vec<(&String, &str)> =
        old.iter().filter(|(name, _)| !new.contains_key(*name)).filter_map(|(n, s)| Some((n, s.as_str()?))).collect();
    let fresh: Vec<(&String, &String)> = new.iter().filter(|(name, _)| !old.contains_key(*name)).collect();
    let mut renamed = HashMap::new();
    for (name, shape) in gone {
        let (kind, names) = members(shape);
        let mut scored: Vec<(f64, &String)> = fresh
            .iter()
            .filter_map(|(now, shape)| {
                let (other, members) = members(shape);
                let common = names.iter().filter(|n| members.contains(n)).count();
                let all = names.len() + members.len() - common;
                (other == kind && all > 0).then(|| (common as f64 / all as f64, *now))
            })
            .collect();
        scored.sort_by(|a, b| b.0.total_cmp(&a.0));
        if let [(best, now), rest @ ..] = scored.as_slice()
            && *best >= 0.5
            && rest.first().is_none_or(|r| r.0 < *best)
        {
            renamed.insert(name.clone(), (*now).clone());
        }
    }
    renamed
}

/// A statement's place, as text.
pub(crate) fn path_text(path: &[u32]) -> String {
    path.iter().map(u32::to_string).collect::<Vec<_>>().join(".")
}

/// A line's hash, whatever its indentation.
pub(crate) fn line_hash(line: &str) -> u64 {
    u64::from_str_radix(&crate::driver::fingerprint(&[line.trim().as_bytes()]), 16).unwrap_or(0)
}

/// What a patch builds on: the types whose identity the running program
/// holds, the number of its debugger's sites, and that of the slots it ever set:
/// those of a patch it refused too, whose code a task may still be in.
#[derive(Clone)]
pub struct Base {
    pub data: Vec<String>,
    pub sites: u32,
    pub used: u32,
    pub code: HashMap<String, u64>,
}

impl Build {
    pub fn new(runtime: Vec<String>) -> Build {
        Build {
            id: build_id(),
            slots: HashMap::new(),
            capacity: 0,
            runtime,
            c: Vec::new(),
            data: Vec::new(),
            code: HashMap::new(),
            sites: 0,
            patch: None,
            holds: HashMap::new(),
            points: serde_json::Map::new(),
            older: Vec::new(),
            structures: serde_json::Map::new(),
            migrations: Vec::new(),
            objects: Vec::new(),
            catch_ups: CatchUps::new(),
            contexts: Vec::new(),
            gone: HashMap::new(),
        }
    }
}

/// How many compilations a patch takes at most: a binding that runs again may
/// need another that the frame passed.
const ENTRY_PASSES: usize = 4;

/// A new build's identity: when and where it was made.
fn build_id() -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    crate::driver::fingerprint(&[&now.as_nanos().to_le_bytes(), &std::process::id().to_le_bytes()])
}

/// Room for the functions a patch adds.
pub fn capacity(functions: usize) -> u32 {
    (functions * 2 + 4096) as u32
}

/// Where the manifest of a build is kept.
pub fn manifest_path(id: &str) -> PathBuf {
    crate::driver::cache_dir().join("live").join(format!("{id}.json"))
}

/// The manifest of a process of the build `id` after its patches, known by
/// its pid and by when it started, which its runtime says (`live`): an
/// earlier process of the build may have had the pid, as the first
/// processes of every container do, and left its own.
fn process_manifest(id: &str, pid: u32, live: &serde_json::Value) -> PathBuf {
    manifest_path(&format!("{id}-{pid}-{}", live["started"].as_u64().unwrap_or(0)))
}

/// The file a tool has locked from before it sends a process a patch until the
/// process's manifest tells of it: one that ends between the two, killed, lets
/// it go.
fn process_lock(id: &str, pid: u32, live: &serde_json::Value) -> Result<std::fs::File, String> {
    let file = process_manifest(id, pid, live).with_extension("lock");
    std::fs::File::create(&file).map_err(|e| format!("cannot write {}: {e}", file.display()))
}

/// Whether another tool has that file locked, by what came of trying to.
fn held_by_another(tried: Result<(), std::fs::TryLockError>) -> bool {
    matches!(tried, Err(std::fs::TryLockError::WouldBlock))
}

/// Takes that file, or says that another tool has it: one that only looks
/// (`another_at`) has it for an instant, and is asked again.
fn another_has(lock: &std::fs::File) -> bool {
    (0..50).all(|_| {
        let held = held_by_another(lock.try_lock());
        if held {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        held
    })
}

/// Whether another tool has a patch on its way to the process `pid`, which
/// answers nothing as it takes one in: asked before the process is.
fn another_at(pid: u32) -> bool {
    let process = format!("-{pid}-");
    let locked = |entry: std::fs::DirEntry| {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        name.ends_with(".lock")
            && name.contains(&process)
            && std::fs::File::open(entry.path()).is_ok_and(|lock| held_by_another(lock.try_lock_shared()))
    };
    std::fs::read_dir(crate::driver::cache_dir().join("live")).into_iter().flatten().flatten().any(locked)
}

/// What ends the message of a refusal that passes.
pub const AGAIN: &str = ": reload again";
const ANOTHER: &str = "another tool is reloading the program: reload again";
const UNKNOWN: &str =
    "the program took a reload whose answer never came, so what it runs now is not known: start it again";

/// How a live program was built, which a patch builds it again with.
pub struct Options {
    pub statically: bool,
    pub target: Option<crate::target::Target>,
    pub libraries: Vec<String>,
    /// The build of a project's tests, which a patch analyzes the same.
    pub tests: bool,
}

/// The object of a live build of the program at `path`, whose manifest it
/// keeps for the patches.
pub fn compile(
    analysis: &crate::driver::Analysis,
    path: &std::path::Path,
    options: &Options,
) -> Result<Vec<u8>, String> {
    let mut build = Build::new(crate::driver::runtime_functions(options.statically, options.target)?);
    let object = crate::driver::compile(analysis, true, options.target, Some(&mut build))?;
    let types = &analysis.program.as_ref().expect("a checked program").types;
    save(&build, &shapes(types), path, options, None)?;
    Ok(object)
}

/// A nominal type's name, as manifests key it.
fn adt_name(types: &crate::types::Types, id: crate::types::AdtId) -> String {
    let adt = types.adt(id);
    match &adt.instance {
        Some((_, args)) if !adt.name.contains('[') => {
            let args: Vec<String> = args.iter().map(|&arg| types.display(arg)).collect();
            format!("{}[{}]", adt.name, args.join(", "))
        }
        _ => adt.name.clone(),
    }
}

/// What a nominal type is made of: its fields, its variants, or what a
/// newtype wraps.
fn adt_shape(types: &crate::types::Types, id: crate::types::AdtId) -> String {
    use crate::types::{AdtKind, Payload};
    let fields = |fields: &[crate::types::Field]| {
        let fields: Vec<String> = fields.iter().map(|f| format!("{}: {}", f.name, types.display(f.ty))).collect();
        format!("{{ {} }}", fields.join(", "))
    };
    match &types.adt(id).kind {
        AdtKind::Record(record) => fields(record),
        AdtKind::Newtype(inner) => format!("= {}", types.display(*inner)),
        AdtKind::Enum(variants) => {
            let variants: Vec<String> = variants
                .iter()
                .map(|v| match &v.payload {
                    Payload::Unit => v.name.clone(),
                    Payload::Tuple(items) => {
                        let items: Vec<String> = items.iter().map(|&t| types.display(t)).collect();
                        format!("{}({})", v.name, items.join(", "))
                    }
                    Payload::Record(record) => format!("{} {}", v.name, fields(record)),
                })
                .collect();
            variants.join(" | ")
        }
    }
}

/// What each nominal type is made of. A patch may change one only when no
/// running frame may hold a value of the old one.
fn shapes(types: &crate::types::Types) -> HashMap<String, String> {
    (0..types.adt_count())
        .map(|index| crate::types::AdtId(index as u32))
        .map(|id| (adt_name(types, id), adt_shape(types, id)))
        .collect()
}

/// The nominal types a value of these types holds, through fields,
/// variants, elements and captures; with `signatures`, also those the
/// parameters and results of function types name.
pub(crate) fn reachable(
    types: &crate::types::Types,
    tys: &[crate::types::Ty],
    signatures: bool,
) -> std::collections::BTreeSet<u32> {
    use crate::types::{AdtKind, TyKind};
    fn walk(
        types: &crate::types::Types,
        ty: crate::types::Ty,
        signatures: bool,
        seen: &mut std::collections::BTreeSet<u32>,
    ) {
        let each = |tys: &[crate::types::Ty], seen: &mut std::collections::BTreeSet<u32>| {
            tys.iter().for_each(|&t| walk(types, t, signatures, seen))
        };
        match types.kind(ty) {
            TyKind::Adt(id) => {
                if seen.insert(id.0) {
                    match &types.adt(*id).kind {
                        AdtKind::Record(fields) => fields.iter().for_each(|f| walk(types, f.ty, signatures, seen)),
                        AdtKind::Newtype(inner) => walk(types, *inner, signatures, seen),
                        AdtKind::Enum(variants) => variants.iter().for_each(|v| each(&v.payload.types(), seen)),
                    }
                }
            }
            TyKind::Tuple(items) | TyKind::Union(items) | TyKind::Opaque(_, items) => each(items, seen),
            TyKind::Option(t)
            | TyKind::Array(t)
            | TyKind::Deque(t)
            | TyKind::Set(t)
            | TyKind::Pointer(t)
            | TyKind::CArray(t, _)
            | TyKind::Handle(_, t) => walk(types, *t, signatures, seen),
            TyKind::Result(a, b) | TyKind::Map(a, b) => each(&[*a, *b], seen),
            TyKind::Fn(params, result, ..) | TyKind::CFn(params, result, _) if signatures => {
                each(params, seen);
                walk(types, *result, signatures, seen);
            }
            _ => {}
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    for &ty in tys {
        walk(types, ty, signatures, &mut seen);
    }
    seen
}

/// A digest of the shapes of the nominal types these types reach, which a
/// live build's identities carry: a function or type whose shapes change
/// is another, and the old code keeps the old one.
pub(crate) fn shape_digest(types: &crate::types::Types, tys: &[crate::types::Ty]) -> String {
    let adts = reachable(types, tys, true);
    if adts.is_empty() {
        return String::new();
    }
    let mut text: Vec<String> = adts
        .into_iter()
        .map(crate::types::AdtId)
        .map(|id| format!("{} {}", adt_name(types, id), adt_shape(types, id)))
        .collect();
    // Whatever their order in the program: a patch rebuilds an old type
    // from the outside in, and its values are found by this.
    text.sort();
    let text = text.join("\n");
    crate::driver::fingerprint(&[text.as_bytes()])[..8].to_string()
}

/// The names of the nominal types a frame of a function may keep in values
/// with identity, by the types of its locals: with `converted`, in those a
/// reload converts in place (`Handle::CONVERTED`), and guards on them, which
/// it does not while they are held; otherwise in the others, as tasks and
/// shared collections.
pub(crate) fn held(types: &crate::types::Types, locals: &[crate::types::Ty], converted: bool) -> Vec<String> {
    use crate::types::{AdtKind, TyKind};
    fn walk(
        types: &crate::types::Types,
        ty: crate::types::Ty,
        converted: bool,
        seen: &mut HashSet<u32>,
        out: &mut Vec<crate::types::Ty>,
    ) {
        let mut each = |tys: &[crate::types::Ty], seen: &mut HashSet<u32>| {
            tys.iter().for_each(|&t| walk(types, t, converted, seen, out))
        };
        match types.kind(ty) {
            TyKind::Handle(handle, state)
                if (crate::types::Handle::CONVERTED.contains(handle) || *handle == crate::types::Handle::Guard)
                    == converted =>
            {
                out.push(*state)
            }
            TyKind::Handle(_, state) => each(&[*state], seen),
            TyKind::Adt(id) if seen.insert(id.0) => match &types.adt(*id).kind {
                AdtKind::Record(fields) => each(&fields.iter().map(|f| f.ty).collect::<Vec<_>>(), seen),
                AdtKind::Newtype(inner) => each(&[*inner], seen),
                AdtKind::Enum(variants) => variants.iter().for_each(|v| each(&v.payload.types(), seen)),
            },
            TyKind::Tuple(items) | TyKind::Union(items) => each(items, seen),
            TyKind::Option(t) | TyKind::Array(t) | TyKind::Deque(t) | TyKind::Set(t) => each(&[*t], seen),
            TyKind::Result(a, b) | TyKind::Map(a, b) => each(&[*a, *b], seen),
            _ => {}
        }
    }
    let (mut seen, mut inner) = (HashSet::new(), Vec::new());
    for &local in locals {
        walk(types, local, converted, &mut seen, &mut inner);
    }
    reachable(types, &inner, false).into_iter().map(|id| adt_name(types, crate::types::AdtId(id))).collect()
}

/// The functions a body takes as values, by their places in the program:
/// anything may call them.
pub(crate) fn taken(body: &crate::mir::Body) -> BTreeSet<u32> {
    let statements = body.blocks.iter().flat_map(|block| &block.stmts);
    let taken = statements.filter_map(|statement| match statement {
        crate::mir::Statement::Assign(_, rvalue, _) => match &**rvalue {
            crate::mir::Rvalue::FnValue(id) | crate::mir::Rvalue::Callback(id, _) => Some(id.0),
            _ => None,
        },
        _ => None,
    });
    taken.collect()
}

/// A call a frame may be in: where it is, the nominal types that the rest of
/// its statement may reach, the functions it calls there, and the points of
/// the statements that may follow it.
type Touched = (crate::source::Span, BTreeSet<String>, BTreeSet<u32>, BTreeSet<u32>);

/// What a frame may do from a place on, up to where the next statement of the
/// program starts: the nominal types it reaches, by their places in a list of
/// them, the functions it calls, and the points where the next may start.
#[derive(Clone, Default, PartialEq)]
struct Rest {
    names: BTreeSet<usize>,
    calls: BTreeSet<u32>,
    points: BTreeSet<u32>,
}

impl Rest {
    fn add(&mut self, other: &Self) {
        self.names.extend(&other.names);
        self.calls.extend(&other.calls);
        self.points.extend(&other.points);
    }
}

/// For each call a frame may be in, by where it is: the nominal types that
/// the rest of its statement, up to where the next starts, may reach through
/// values with identity, which a reload converts in place, the functions of
/// the program that it calls, by `called` of each statement's block and place
/// there, and the points where the next may start. One
/// that starts in the middle of a line has no probe for its frame to move at:
/// it goes on with this one, at the block that `past` gives.
///
/// Each block is read from its end, once and again only where a loop comes
/// back to it: a statement of the program may be thousands of calls, and a
/// walk from each to its end is the square of them.
pub(crate) fn touches(
    types: &crate::types::Types,
    locals: &[crate::types::Ty],
    blocks: &[crate::mir::BlockData],
    past: &dyn Fn(u32) -> Option<crate::mir::BlockId>,
    called: &dyn Fn(u32, u32) -> BTreeSet<u32>,
) -> Vec<Touched> {
    use crate::mir::{Rvalue, Statement, Terminator};
    let reached: Vec<Vec<String>> = locals.iter().map(|&ty| held(types, &[ty], true)).collect();
    let known: Vec<&String> = reached.iter().flatten().collect::<BTreeSet<_>>().into_iter().collect();
    let place = |name: &String| known.binary_search(&name).expect("a known type");
    let reached: Vec<Vec<usize>> = reached.iter().map(|names| names.iter().map(place).collect()).collect();
    let names = |used: &[crate::mir::Local]| -> Vec<usize> {
        used.iter().flat_map(|local| &reached[local.0 as usize]).copied().collect()
    };
    let restart = |statement: &Statement| match statement {
        Statement::Assign(_, rvalue, _) => match **rvalue {
            Rvalue::Restart(point) => Some(point),
            _ => None,
        },
        _ => None,
    };
    // What is left from the start of a block, given that of each other;
    // `each` is told what is left after each of its statements.
    let from = |index: usize, starts: &[Rest], each: &mut dyn FnMut(usize, &Rest)| {
        let block = &blocks[index];
        let mut rest = Rest::default();
        // What it returns is the caller's, whichever code it runs.
        if !matches!(block.terminator, Terminator::Return(_)) {
            let mut used = Vec::new();
            crate::mir::terminator_uses(&block.terminator, &mut used);
            rest.names.extend(names(&used));
        }
        crate::mir::successors(&block.terminator).into_iter().for_each(|next| rest.add(&starts[next]));
        for (at, statement) in block.stmts.iter().enumerate().rev() {
            each(at, &rest);
            if let Some(point) = restart(statement) {
                rest = match past(point) {
                    Some(block) => starts[block.0 as usize].clone(),
                    None => Rest { points: [point].into(), ..Rest::default() },
                };
                continue;
            }
            let mut used = Vec::new();
            reaching(statement, &mut used);
            rest.names.extend(names(&used));
            rest.calls.extend(called(index as u32, at as u32));
        }
        rest
    };
    let next: Vec<Vec<usize>> = blocks
        .iter()
        .map(|block| {
            let past = block.stmts.iter().filter_map(restart).filter_map(past).map(|block| block.0 as usize);
            crate::mir::successors(&block.terminator).into_iter().chain(past).collect()
        })
        .collect();
    let mut before: Vec<Vec<usize>> = vec![Vec::new(); blocks.len()];
    for (index, next) in next.iter().enumerate() {
        next.iter().for_each(|&next| before[next].push(index));
    }
    // Each block after those it goes on to, but where a loop comes back.
    let (mut order, mut seen) = (Vec::new(), vec![false; blocks.len()]);
    for first in 0..blocks.len() {
        let mut way = if std::mem::replace(&mut seen[first], true) { Vec::new() } else { vec![(first, 0)] };
        while let Some((index, place)) = way.last_mut() {
            match next[*index].get(*place) {
                Some(&next) => {
                    *place += 1;
                    if !std::mem::replace(&mut seen[next], true) {
                        way.push((next, 0));
                    }
                }
                None => {
                    order.push(*index);
                    way.pop();
                }
            }
        }
    }
    let mut starts = vec![Rest::default(); blocks.len()];
    let mut waiting = vec![true; blocks.len()];
    let mut queue: std::collections::VecDeque<usize> = order.into();
    while let Some(index) = queue.pop_front() {
        waiting[index] = false;
        let rest = from(index, &starts, &mut |_, _| {});
        if rest != starts[index] {
            starts[index] = rest;
            for &index in &before[index] {
                if !std::mem::replace(&mut waiting[index], true) {
                    queue.push_back(index);
                }
            }
        }
    }
    let mut out = Vec::new();
    for (index, block) in blocks.iter().enumerate() {
        let first = out.len();
        from(index, &starts, &mut |at, rest| {
            let statement = &block.stmts[at];
            let span = match statement {
                Statement::Assign(_, rvalue, span)
                    if matches!(
                        **rvalue,
                        Rvalue::Call(..) | Rvalue::CallIndirect(..) | Rvalue::TaskOp(..) | Rvalue::Select(..)
                    ) =>
                {
                    *span
                }
                // One that waits for a task or a process.
                Statement::Release(_) => match crate::mir::release_place(&block.stmts, at) {
                    Some(span) => span,
                    None => return,
                },
                _ => return,
            };
            // What the call itself reaches too.
            let mut used = Vec::new();
            reaching(statement, &mut used);
            let names = rest.names.iter().copied().chain(names(&used)).map(|name| known[name].clone()).collect();
            out.push((span, names, rest.calls.clone(), rest.points.clone()));
        });
        out[first..].reverse();
    }
    out
}

/// The locals a statement may reach what values with identity hold through,
/// with the old code. A function of the program it calls runs the new code,
/// through its slot, and copies, retains and releases leave what they hold
/// alone: a value with identity releases it with the glue of its new type.
fn reaching(statement: &crate::mir::Statement, used: &mut Vec<crate::mir::Local>) {
    use crate::mir::{Operand, Place, Proj, Rvalue, Statement};
    // Whether a place is outside what a `Ref` holds.
    let outside = |place: &Place| !place.path.iter().any(|p| matches!(p, Proj::Deref));
    let plain = |operand: &Operand| match operand {
        Operand::Copy(place) => outside(place),
        Operand::Const(_) => true,
    };
    match statement {
        Statement::Assign(place, rvalue, _) if outside(place) => match &**rvalue {
            Rvalue::Call(crate::hir::Callee::Fn(_), operands) if operands.iter().all(plain) => return,
            Rvalue::Use(operand) if plain(operand) => return,
            _ => {}
        },
        Statement::Retain(place) | Statement::Release(place) if outside(place) => return,
        // What is left empty in the frame was let go of or given away.
        Statement::Moved(place) if outside(place) => return,
        Statement::Clear(_) => return,
        _ => {}
    }
    // What it makes counts too: a `Ref` the old code makes holds the old shape.
    let mut defined = Vec::new();
    crate::mir::statement_locals(statement, used, &mut defined);
    used.extend(defined);
}

/// How a live build's tables and manifests name a type: as it is shown,
/// and the digest of the shapes it reaches.
pub(crate) fn type_key(types: &crate::types::Types, ty: crate::types::Ty) -> String {
    let digest = shape_digest(types, &[ty]);
    match digest.is_empty() {
        true => types.display(ty),
        false => format!("{} @{digest}", types.display(ty)),
    }
}

/// What a type is made of, by the keys of the types it is made of, which
/// `out` gets too: what a patch rebuilds a type of an older shape from.
pub(crate) fn describe(
    types: &crate::types::Types,
    ty: crate::types::Ty,
    out: &mut serde_json::Map<String, serde_json::Value>,
) -> String {
    use crate::types::{AdtKind, Payload, TyKind};
    use serde_json::json;
    let key = type_key(types, ty);
    if out.contains_key(&key) {
        return key;
    }
    // Recursive types reach themselves.
    out.insert(key.clone(), serde_json::Value::Null);
    let keys = |tys: &[crate::types::Ty], out: &mut serde_json::Map<String, serde_json::Value>| -> Vec<String> {
        tys.iter().map(|&t| describe(types, t, out)).collect()
    };
    let fields = |fields: &[crate::types::Field], out: &mut serde_json::Map<String, serde_json::Value>| {
        let described: Vec<serde_json::Value> =
            fields.iter().map(|f| json!([f.name, describe(types, f.ty, out), f.private])).collect();
        described
    };
    let described = match types.kind(ty).clone() {
        TyKind::Adt(id) => {
            let name = adt_name(types, id);
            match types.adt(id).kind.clone() {
                AdtKind::Record(record) => json!({ "adt": name, "record": fields(&record, out) }),
                AdtKind::Newtype(inner) => json!({ "adt": name, "newtype": describe(types, inner, out) }),
                AdtKind::Enum(variants) => {
                    let variants: Vec<serde_json::Value> = variants
                        .iter()
                        .map(|v| match &v.payload {
                            Payload::Unit => json!({ "name": v.name }),
                            Payload::Tuple(items) => json!({ "name": v.name, "tuple": keys(items, out) }),
                            Payload::Record(record) => json!({ "name": v.name, "record": fields(record, out) }),
                        })
                        .collect();
                    json!({ "adt": name, "enum": variants })
                }
            }
        }
        TyKind::Option(t) => json!({ "option": keys(&[t], out) }),
        TyKind::Array(t) => json!({ "array": keys(&[t], out) }),
        TyKind::Deque(t) => json!({ "deque": keys(&[t], out) }),
        TyKind::Set(t) => json!({ "set": keys(&[t], out) }),
        TyKind::Map(k, v) => json!({ "map": keys(&[k, v], out) }),
        TyKind::Result(a, b) => json!({ "result": keys(&[a, b], out) }),
        TyKind::Tuple(items) => json!({ "tuple": keys(&items, out) }),
        TyKind::Union(items) => json!({ "union": keys(&items, out) }),
        TyKind::Fn(params, result, variadic, modes, is_unsafe) => {
            let modes: Vec<&str> = modes.iter().map(|mode| mode.keyword()).collect();
            let (params, result) = (keys(&params, out), keys(&[result], out));
            json!({ "fn": params, "result": result[0], "modes": modes, "variadic": variadic, "unsafe": is_unsafe })
        }
        TyKind::Handle(handle, state) => json!({ "handle": handle.name(), "of": keys(&[state], out) }),
        // What a patch does not rebuild: scalars, which do not change, and
        // what `unsafe` code handles.
        _ => json!({ "other": types.display(ty) }),
    };
    out.insert(key.clone(), described);
    key
}

/// Writes a build's manifest: the build's own, or one process's after
/// its patches.
fn save(
    build: &Build,
    shapes: &HashMap<String, String>,
    path: &std::path::Path,
    options: &Options,
    process: Option<(u32, &serde_json::Value)>,
) -> Result<(), String> {
    // The path as it was given, and where from: the places in its code
    // name its files so, and a patch's must name them the same.
    let manifest = serde_json::json!({
        "build": build.id,
        "dir": std::env::current_dir().map_err(|e| e.to_string())?,
        "path": path,
        "static": options.statically,
        "tests": options.tests,
        "target": options.target.map(crate::target::Target::name),
        "libraries": options.libraries,
        "capacity": build.capacity,
        "slots": build.slots,
        "runtime": build.runtime,
        "c": build.c,
        "data": build.data,
        "code": build.code,
        "sites": build.sites,
        "types": shapes,
        "holds": build.holds,
        "points": build.points,
        "older": build.older,
        "contexts": build.contexts,
        "gone": build.gone,
        "structures": build.structures,
        // How many patches the process has with this one, by which what it
        // tells is known to be of what the process runs.
        "patches": process.map_or(0, |(_, live)| live["patches"].as_u64().unwrap_or(0) + 1),
    });
    let file = match process {
        Some((pid, live)) => process_manifest(&build.id, pid, live),
        None => manifest_path(&build.id),
    };
    std::fs::create_dir_all(file.parent().expect("a directory")).map_err(|e| e.to_string())?;
    // Whole or not at all, should this tool end meanwhile.
    let writing = file.with_extension(format!("{}.writing", std::process::id()));
    std::fs::write(&writing, manifest.to_string())
        .and_then(|()| std::fs::rename(&writing, &file))
        .map_err(|e| format!("cannot write {}: {e}", file.display()))
}

/// What a reload did: the functions whose code changed and those it added;
/// how many places of the old code move frames to the new, and where they
/// stay on the old code and why.
pub struct Reloaded {
    pub changed: Vec<String>,
    pub added: Vec<String>,
    pub moves: usize,
    pub stays: Vec<String>,
    /// What converting values of types of another shape does to them.
    pub notes: Vec<String>,
    /// The bindings frames passed that run again as they move.
    pub again: Vec<String>,
    /// How many tasks a panic held start their statements again.
    pub retried: u64,
    /// Where frames stay on the old code, by file and line.
    pub stay_lines: Vec<serde_json::Value>,
    /// The breakpoints whose condition does not compile for the new code,
    /// where they do not stop, and why.
    pub conditions: Vec<String>,
    /// The slots of the functions that the program is made of now, by their
    /// identities.
    slots: HashMap<String, u32>,
}

/// Why a reload did not happen: the program does not compile, the change needs
/// it started again, what is in the way is over in a moment and the same reload
/// goes in after it, the program is gone, or anything else.
pub enum Refused {
    Diagnostics(String),
    Restart(String),
    Passes(String),
    Gone(String),
    Failed(String),
}

impl From<String> for Refused {
    fn from(message: String) -> Refused {
        match () {
            // As one that a debugger has stopped, until it goes on.
            _ if message.ends_with(crate::observe::BUSY) => Refused::Passes(message),
            _ if message.ends_with(crate::observe::ENDED) => Refused::Gone(message),
            _ => Refused::Failed(message),
        }
    }
}

/// Builds the program a live process runs again from its sources, and
/// patches the process `pid` with it; `ask` sends the process a request
/// and gives its answer.
pub fn reload(pid: u32, ask: &mut dyn FnMut(&str) -> Result<serde_json::Value, String>) -> Result<Reloaded, Refused> {
    patched(pid, ask, None)
}

/// A breakpoint's condition that only compiled code reads: a patch brings it
/// compiled for its code, as the runtime takes no patch whose lines a task
/// would pass without asking it.
struct Condition {
    breakpoint: u64,
    text: String,
    file: String,
    line: u64,
    /// The bindings it names at its line, with their types, and the runtime's
    /// hash of them.
    bindings: Vec<(String, String)>,
    hash: u64,
    /// Why it does not compile with those.
    failed: Option<String>,
}

impl Condition {
    /// Those the runtime tells.
    fn all(told: &serde_json::Value) -> Vec<Condition> {
        let text = |value: &serde_json::Value| value.as_str().unwrap_or_default().to_string();
        let told = told.as_array().into_iter().flatten();
        told.map(|told| Condition {
            breakpoint: told["id"].as_u64().unwrap_or_default(),
            text: text(&told["condition"]),
            file: text(&told["file"]),
            line: told["line"].as_u64().unwrap_or_default(),
            bindings: typed(&told["bindings"]),
            hash: told["hash"].as_u64().unwrap_or_default(),
            failed: None,
        })
        .collect()
    }
}

/// The name of the function of the `n`th condition of a patch, 0 that of a
/// breakpoint as it is set. The next patch's take the same slots: the runtime
/// keeps the code each breakpoint was given, as no patch's code is unmapped.
fn condition_name(n: impl std::fmt::Display) -> String {
    format!("tondoDebugCondition{n}")
}

/// What came of a patch: it went in, or the runtime asks for the conditions of
/// these breakpoints first.
enum Patched {
    In(Box<Reloaded>),
    Asks(Vec<Condition>),
}

/// How many times a patch is made again as its files changed meanwhile.
const CHANGES: usize = 8;

/// A reload that brings the breakpoints' conditions compiled for its code, but
/// that of `later`, which the caller compiles.
fn patched(
    pid: u32,
    ask: &mut dyn FnMut(&str) -> Result<serde_json::Value, String>,
    later: Option<u64>,
) -> Result<Reloaded, Refused> {
    let (live, mut manifest) = manifest_of(pid, ask)?;
    forget_replaced(&mut manifest, ask);
    let strings = |key: &str| -> Vec<String> {
        manifest[key].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(String::from)).collect()
    };
    let path = std::path::PathBuf::from(manifest["path"].as_str().unwrap_or_default());
    let options = Options {
        statically: manifest["static"].as_bool().unwrap_or(false),
        target: manifest["target"].as_str().and_then(|t| crate::target::Target::parse(t).ok()),
        libraries: strings("libraries"),
        tests: manifest["tests"] == true,
    };
    let dir = std::path::PathBuf::from(manifest["dir"].as_str().unwrap_or("."));
    // Where it knows none, the runtime asks for them as the patch comes.
    let conditions = Condition::all(&ask("conditions")?["conditions"]);
    let here = std::env::current_dir().map_err(|e| e.to_string())?;
    std::env::set_current_dir(&dir).map_err(|e| format!("cannot go to {}: {e}", dir.display()))?;
    let reloaded =
        with_conditions(conditions, later, &mut |brought| patch(pid, ask, &manifest, &path, &options, &live, brought));
    let _ = std::env::set_current_dir(here);
    reloaded
}

/// Lets go of the versions that patches replaced and no frame runs, which none
/// will again (`live::running` of the runtime): each reload maps every one left
/// to the new code, and reads and writes its points, so a session of many edits
/// would cost more at each. All stay where the program does not say.
fn forget_replaced(manifest: &mut serde_json::Value, ask: &mut dyn FnMut(&str) -> Result<serde_json::Value, String>) {
    let some = |older: &serde_json::Value| older.as_array().is_some_and(|older| !older.is_empty());
    if !some(&manifest["older"]) {
        return;
    }
    let Ok(answer) = ask("running") else { return };
    let Some(running) = answer["running"].as_array() else { return };
    let running: Vec<(std::ops::Range<i64>, &str)> =
        running.iter().filter_map(|one| Some((one[0].as_i64()?..one[1].as_i64()?, one[2].as_str()?))).collect();
    let first = |entry: &serde_json::Value| {
        entry["points"].as_array().into_iter().flatten().find_map(|point| point["site"].as_i64())
    };
    // A frame of a function that the manifest does not name may be any of its
    // patch's; and one with no statement says not of which patch it is.
    let known: HashSet<&str> = versions(manifest).map(|(identity, _)| osr::shown_name(identity)).collect();
    let running: Vec<_> =
        running.into_iter().map(|(sites, name)| (sites, Some(name).filter(|name| known.contains(name)))).collect();
    let runs = |identity: &String, entry: &serde_json::Value| {
        let (name, site) = (osr::shown_name(identity), first(entry));
        running.iter().any(|(sites, function)| {
            function.is_none_or(|function| function == name) && site.is_none_or(|site| sites.contains(&site))
        })
    };
    let mut older = manifest["older"].clone();
    for version in older.as_array_mut().into_iter().flatten() {
        if let Some(functions) = version.as_object_mut() {
            functions.retain(|identity, entry| runs(identity, entry));
        }
    }
    if let Some(older) = older.as_array_mut() {
        older.retain(|version| version.as_object().is_none_or(|functions| !functions.is_empty()));
    }
    manifest["older"] = older;
}

/// The conditions a patch brings, and that which its caller compiles after;
/// and whether the patch was sent, as what the program refuses then is not for
/// a condition that does not compile.
struct Brought<'a> {
    conditions: Vec<&'a Condition>,
    later: Option<u64>,
    sent: bool,
}

/// Makes a patch with the conditions it brings: with those of the code before
/// at first, as most reloads leave their bindings as they were, then with those
/// the runtime asks for. One that does not compile is told and left out.
fn with_conditions(
    mut conditions: Vec<Condition>,
    later: Option<u64>,
    patch: &mut dyn FnMut(&mut Brought) -> Result<Patched, Refused>,
) -> Result<Reloaded, Refused> {
    let (mut guessed, mut changes) = (true, 0);
    loop {
        let tried: Vec<usize> = (0..conditions.len()).filter(|&i| conditions[i].failed.is_none()).collect();
        let mut brought = Brought { conditions: conditions.iter().collect(), later, sent: false };
        let answer = patch(&mut brought);
        let sent = brought.sent;
        match answer {
            Ok(Patched::In(mut reloaded)) => {
                let failed = conditions.iter().filter_map(|c| Some((c, c.failed.as_ref()?)));
                let told = failed.map(|(c, why)| {
                    let (file, line, text) = (&c.file, c.line, &c.text);
                    format!("the breakpoint at {file}:{line} does not stop where the code of its line changed, as its condition `{text}` does not compile now: {why}")
                });
                reloaded.conditions = told.collect();
                return Ok(*reloaded);
            }
            Ok(Patched::Asks(asked)) => {
                changes += 1;
                if changes > CHANGES {
                    return Err(Refused::Passes("the files change as the patch is made: reload again".into()));
                }
                guessed = false;
                for asked in asked {
                    conditions.retain(|c| c.breakpoint != asked.breakpoint);
                    conditions.push(asked);
                }
            }
            Err(refused) if sent || tried.is_empty() => return Err(refused),
            // With the bindings of the code before, it may only want others:
            // without them, the runtime asks for those there are.
            Err(_) if guessed => {
                guessed = false;
                conditions.clear();
            }
            Err(refused) => match tried.as_slice() {
                [one] => conditions[*one].failed = Some(told(refused)),
                // Which of them it is: each alone, which goes in without the
                // others only where their breakpoints are gone.
                _ => {
                    for &one in &tried {
                        let mut brought = Brought { conditions: vec![&conditions[one]], later, sent: false };
                        let answer = patch(&mut brought);
                        let sent = brought.sent;
                        match answer {
                            Ok(Patched::Asks(_)) => {}
                            Ok(Patched::In(reloaded)) => return Ok(*reloaded),
                            Err(refused) if sent => return Err(refused),
                            Err(refused) => conditions[one].failed = Some(told(refused)),
                        }
                    }
                    if tried.iter().all(|&one| conditions[one].failed.is_none()) {
                        return Err(refused);
                    }
                }
            },
        }
    }
}

/// What a running live build says of itself, and the manifest of its
/// build, or of its process once a patch went in: the one of the patches it
/// has. A tool that ended before its patch was answered left none.
fn manifest_of(
    pid: u32,
    ask: &mut dyn FnMut(&str) -> Result<serde_json::Value, String>,
) -> Result<(serde_json::Value, serde_json::Value), Refused> {
    if another_at(pid) {
        return Err(Refused::Passes(ANOTHER.into()));
    }
    let (live, manifest) = read_manifest(pid, ask)?;
    if of_its_patches(&live, &manifest) {
        return Ok((live, manifest));
    }
    // Another tool may be about to write it, or did between the two looks. With
    // its lock none is, and one more look says.
    let lock = process_lock(live["build"].as_str().unwrap_or_default(), pid, &live)?;
    if held_by_another(lock.try_lock_shared()) {
        return Err(Refused::Passes(ANOTHER.into()));
    }
    let (live, manifest) = read_manifest(pid, ask)?;
    match of_its_patches(&live, &manifest) {
        true => Ok((live, manifest)),
        false => Err(Refused::Restart(UNKNOWN.into())),
    }
}

/// Whether the manifest tells of every patch the process has.
fn of_its_patches(live: &serde_json::Value, manifest: &serde_json::Value) -> bool {
    live["patches"].as_u64().unwrap_or(0) == manifest["patches"].as_u64().unwrap_or(0)
}

/// `manifest_of`, of whichever patches it is.
fn read_manifest(
    pid: u32,
    ask: &mut dyn FnMut(&str) -> Result<serde_json::Value, String>,
) -> Result<(serde_json::Value, serde_json::Value), String> {
    let live = ask("live")?;
    if let Some(error) = live["error"].as_str() {
        return Err(error.to_string());
    }
    let id = live["build"].as_str().unwrap_or_default().to_string();
    let file = [process_manifest(&id, pid, &live), manifest_path(&id)].into_iter().find(|f| f.exists());
    let file = file.ok_or_else(|| format!("tondo has no manifest of the build {id}: build it again with --live"))?;
    let text = std::fs::read_to_string(&file).map_err(|e| format!("cannot read {}: {e}", file.display()))?;
    let manifest = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))?;
    Ok((live, manifest))
}

/// Why there is no manifest for what only a live build does, `needs`.
fn without(refused: Refused, needs: &str) -> String {
    match refused {
        Refused::Failed(message) | Refused::Gone(message) => format!("{message}: {needs}"),
        refused => told(refused),
    }
}

/// `goto`: has the stopped frame at `place`, `file:line in function`, go on
/// at the statement at `line` of its function, by the move the runtime's
/// `goto` takes, in hexadecimal; its answer, or why it does not go there.
pub fn goto(
    pid: u32,
    ask: &mut dyn FnMut(&str) -> Result<serde_json::Value, String>,
    place: &str,
    line: u64,
) -> Result<serde_json::Value, String> {
    let (live, mut manifest) = manifest_of(pid, ask)
        .map_err(|refused| without(refused, "a frame goes to another line in a live build, debugged with --live"))?;
    let stopped = "the program runs: `pause` stops it, or a breakpoint";
    let (at, function) = place.split_once(" in ").ok_or(stopped)?;
    let from = at.rsplit_once(':').and_then(|(_, line)| line.parse().ok()).ok_or(stopped)?;
    let points = manifest["points"].as_object().into_iter().flatten();
    let Some((identity, entry)) = points.into_iter().find(|(identity, _)| osr::shown(identity) == function) else {
        return Err(format!("the live build has no statements of `{function}`"));
    };
    let slot = manifest["slots"][identity.as_str()].as_u64().ok_or(format!("`{function}` has no slot"))?;
    let (bytes, gone) = osr::goto(entry, slot as u32, from, line)?;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let answer = ask(&format!("goto {line} {hex}"))?;
    if let Some(error) = answer["error"].as_str() {
        return Err(error.to_string());
    }
    // Only a frame that goes gives away what it takes there.
    if !gone.is_empty() {
        let gone: Vec<_> = gone.into_iter().map(|key| (identity.clone(), key)).collect();
        osr::mark_gone(&mut manifest["points"], &gone);
        let file = process_manifest(live["build"].as_str().unwrap_or_default(), pid, &live);
        std::fs::write(&file, manifest.to_string())
            .map_err(|e| format!("the frame goes to line {line}, but {} cannot be written: {e}", file.display()))?;
    }
    Ok(answer)
}

/// `call`: what `expression` gives in the stopped frame at `place`, `file:line
/// in function`, of a live build whose bindings there are `bindings`, names
/// and types. It may call the program's functions: a patch adds a function
/// that reads the bindings it names and shows its value, which the stopped
/// task calls.
pub fn call(
    pid: u32,
    ask: &mut dyn FnMut(&str) -> Result<serde_json::Value, String>,
    place: &str,
    expression: &str,
    bindings: &[(String, String)],
) -> Result<String, String> {
    let file = place.split_once(" in ").and_then(|(at, _)| at.rsplit_once(':')).map(|(file, _)| file);
    let file = file.ok_or("the program runs: `pause` stops it, or a breakpoint")?;
    let ending = format!("    let tondoCalled = {expression}\n    \"{{tondoCalled}}\"");
    let added = Added { name: "tondoDebugCall", result: "String", expression, ending: &ending, bindings };
    let (slot, names) =
        compiled(pid, ask, file, &added, None).map_err(|e| e.replace("a function runs", "a call runs"))?;
    let answer = ask(&format!("call {slot} {}", names.join(" ")))?;
    match answer["called"].as_str() {
        Some(value) => Ok(value.to_string()),
        None => Err(answer["error"].as_str().unwrap_or("the call failed").to_string()),
    }
}

/// `tondo eval <pid|name> <expression>`: what an expression gives in a
/// running live build, without stopping it: the program's functions and
/// types are at hand, as those of the file of its `main`, and its files as
/// they are now; with a task a panic holds, those of its file and the
/// bindings of its frame.
pub fn eval(name: &str, expression: &str) -> Result<String, String> {
    let mut value = None;
    eval_each(name, expression, None, Some(1), &mut |said| value = Some(said))?;
    value.expect("a value")
}

/// What an expression gives, again and again each so often while `told` is
/// given values: compiled once, so that looking adds nothing to the program.
pub fn eval_each(
    name: &str,
    expression: &str,
    every: Option<std::time::Duration>,
    count: Option<u64>,
    told: &mut dyn FnMut(Result<String, String>),
) -> Result<(), String> {
    let mut program = crate::observe::connect(name)?;
    let pid = program.pid;
    // As its value below.
    program.patience = Some(std::time::Duration::from_secs(60));
    let mut ask = |request: &str| program.ask(request);
    let (_, manifest) = manifest_of(pid, &mut ask).map_err(|refused| without(refused, "`eval` is for a live build"))?;
    // With a task a panic holds, in its file, with the bindings of its frame.
    let held = ask("held")?;
    let held = &held["held"][0];
    let at = held["at"].as_str().and_then(|at| at.split_once(" in ")).and_then(|(at, _)| at.rsplit_once(':'));
    let file = match at {
        Some((file, _)) => file.to_string(),
        None => {
            let points = manifest["points"].as_object().into_iter().flatten();
            let main = points.into_iter().find(|(identity, _)| osr::shown(identity) == "main");
            main.and_then(|(_, entry)| entry["file"].as_str()).ok_or("the program has no `main`")?.to_string()
        }
    };
    let locals = held["locals"].as_array().into_iter().flatten();
    let bindings: Vec<(String, String)> = locals
        .filter_map(|local| Some((local["name"].as_str()?.to_string(), local["type"].as_str()?.to_string())))
        .collect();
    let ending = format!("    let tondoCalled = {expression}\n    \"{{tondoCalled}}\"");
    let added = Added { name: "tondoEval", result: "String", expression, ending: &ending, bindings: &bindings };
    let (slot, names) =
        compiled(pid, &mut ask, &file, &added, None).map_err(|e| e.replace("a function runs", "an expression runs"))?;
    let _ = program.reader.get_ref().set_read_timeout(Some(std::time::Duration::from_secs(60)));
    for round in 1..=count.unwrap_or(u64::MAX) {
        let answer = program.ask(&format!("eval {slot} {}", names.join(" ")))?;
        told(match answer["called"].as_str() {
            Some(value) => Ok(value.to_string()),
            None => Err(answer["error"].as_str().unwrap_or("the expression failed").to_string()),
        });
        match every {
            Some(every) if Some(round) != count => std::thread::sleep(every),
            _ => {}
        }
    }
    Ok(())
}

/// A function a live patch adds to a file of the program, in memory: it reads
/// the bindings of `bindings` that `expression` names from the addresses its
/// argument holds, and ends with `ending`, its result of type `result`.
struct Added<'a> {
    name: &'a str,
    result: &'a str,
    expression: &'a str,
    ending: &'a str,
    bindings: &'a [(String, String)],
}

impl Added<'_> {
    /// The bindings it reads, in order.
    fn named(&self) -> impl Iterator<Item = &(String, String)> {
        let words: Vec<&str> = self.expression.split(|c: char| !(c.is_alphanumeric() || c == '_')).collect();
        self.bindings.iter().filter(move |(name, _)| words.contains(&name.as_str()))
    }

    fn text(&self) -> String {
        let mut text = format!("\nfn {}(at: UInt64): {} {{\n", self.name, self.result);
        for (index, (binding, ty)) in self.named().enumerate() {
            text.push_str(&format!(
                "    let {binding} = unsafe {{ at.toPointer[UInt64]().offset({index}).read().toPointer[{ty}]().read() }}\n"
            ));
        }
        text + &format!("{}\n}}\n", self.ending)
    }
}

/// Has the program take a function in with a patch: gives its slot and the
/// bindings it reads, in order. `later` is the breakpoint whose condition it is.
fn compiled(
    pid: u32,
    ask: &mut dyn FnMut(&str) -> Result<serde_json::Value, String>,
    file: &str,
    added: &Added,
    later: Option<u64>,
) -> Result<(u64, Vec<String>), String> {
    let name = added.name;
    let (_, manifest) = manifest_of(pid, ask)
        .map_err(|refused| without(refused, "a function runs in a live build, debugged with --live"))?;
    let path = std::path::PathBuf::from(manifest["dir"].as_str().unwrap_or(".")).join(file);
    // It only adds what a tool runs: a panic goes on waiting for a fix.
    let mut stays = |request: &str| match request.starts_with("patch ") {
        true => ask(&format!("{request}\t!stay")),
        false => ask(request),
    };
    let function = [(path, name.to_string(), added.text())];
    let done = crate::driver::with_added(&function, || patched(pid, &mut stays, later)).map_err(told)?;
    // It compiles the files as they are, so what was saved goes in with it.
    let saved: Vec<&str> = done.changed.iter().map(String::as_str).filter(|changed| *changed != name).collect();
    if !saved.is_empty() {
        eprintln!("tondo: this also took in what was saved: {} changed", saved.join(", "));
    }
    for line in &done.conditions {
        eprintln!("tondo: {line}");
    }
    let slot = done.slots.iter().find(|(identity, _)| osr::shown(identity) == name).map(|(_, &slot)| slot);
    let slot = slot.ok_or("the patch did not add the function")?;
    Ok((slot.into(), added.named().map(|(binding, _)| binding.clone()).collect()))
}

/// Why the code the debugger wrote did not compile: the compiler's errors,
/// without the places in it, which the user did not write, nor the warnings of
/// the files beside it.
fn told(refused: Refused) -> String {
    let text = match refused {
        Refused::Diagnostics(text) => text,
        refused => return refused.reason(),
    };
    let place = |line: &str| {
        let line = line.trim_start();
        line.starts_with("-->")
            || line.split_once('|').is_some_and(|(n, _)| n.trim().chars().all(|c| c.is_ascii_digit()))
    };
    let mut warns = false;
    let said = text.lines().filter(|line| {
        if line.starts_with("warning") || line.starts_with("error") {
            warns = line.starts_with("warning");
        }
        !warns && !place(line)
    });
    said.collect::<Vec<_>>().join("\n")
}

/// The condition of the breakpoint a `break` answered with, in a live
/// build, compiled: the runtime calls it at the breakpoint's lines instead
/// of evaluating it, and the answer says `compiled`. One the debugger does
/// not read, as a call, that does not compile, deletes the breakpoint, and
/// the answer is the compiler's error; one it reads goes on evaluated.
pub fn compile_condition(
    pid: u32,
    ask: &mut dyn FnMut(&str) -> Result<serde_json::Value, String>,
    answer: &mut serde_json::Value,
) {
    let set = &answer["breakpoint"];
    let (Some(breakpoint), Some(condition)) = (set["id"].as_u64(), set["condition"].as_str().map(String::from)) else {
        return;
    };
    let unparsed = answer["breakpoint"].as_object_mut().and_then(|set| set.remove("unparsed")).is_some();
    match compiled_condition(pid, ask, breakpoint, &condition) {
        Ok(()) => answer["breakpoint"]["compiled"] = true.into(),
        Err(why) if unparsed => {
            let _ = ask(&format!("delete {breakpoint}"));
            *answer = serde_json::json!({ "error": format!("the condition: {why}") });
        }
        Err(_) => {}
    }
}

fn compiled_condition(
    pid: u32,
    ask: &mut dyn FnMut(&str) -> Result<serde_json::Value, String>,
    breakpoint: u64,
    condition: &str,
) -> Result<(), String> {
    let answer = ask(&format!("bindings {breakpoint}"))?;
    let file = answer["file"].as_str().map(String::from).ok_or("the breakpoint is at no line")?;
    let (name, bindings) = (condition_name(0), typed(&answer["bindings"]));
    let ending = format!("    {condition}");
    let added = Added { name: &name, result: "Bool", expression: condition, ending: &ending, bindings: &bindings };
    let (slot, names) = compiled(pid, ask, &file, &added, Some(breakpoint))?;
    let hash = answer["hash"].as_u64().unwrap_or_default();
    let answer = ask(&format!("condition {breakpoint} {slot} {hash} {}", names.join(" ")))?;
    match answer["error"].as_str() {
        Some(error) => Err(error.to_string()),
        None => Ok(()),
    }
}

/// The names and the types of bindings, as the runtime tells them.
fn typed(bindings: &serde_json::Value) -> Vec<(String, String)> {
    let text = |value: &serde_json::Value| value.as_str().unwrap_or_default().to_string();
    bindings.as_array().into_iter().flatten().map(|b| (text(&b["name"]), text(&b["type"]))).collect()
}

/// The rest of a reload, from the directory the program was built in.
fn patch(
    pid: u32,
    ask: &mut dyn FnMut(&str) -> Result<serde_json::Value, String>,
    manifest: &serde_json::Value,
    path: &std::path::Path,
    options: &Options,
    live: &serde_json::Value,
    brought: &mut Brought,
) -> Result<Patched, Refused> {
    let id = live["build"].as_str().unwrap_or_default().to_string();
    let strings = |key: &str| -> Vec<String> {
        manifest[key].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(String::from)).collect()
    };
    // The conditions it brings, after that which its caller added.
    let bringing: Vec<(String, String, &Condition)> = brought
        .conditions
        .iter()
        .filter(|condition| condition.failed.is_none())
        .enumerate()
        .map(|(n, condition)| (condition_name(n + 1), format!("    {}", condition.text), *condition))
        .collect();
    let added = |(name, ending, condition): &'_ (String, String, &Condition)| {
        let (expression, bindings) = (condition.text.as_str(), &condition.bindings);
        let added = Added { name, result: "Bool", expression, ending, bindings };
        let names: Vec<String> = added.named().map(|(name, _)| name.clone()).collect();
        (added.text(), names)
    };
    let dir = std::path::Path::new(manifest["dir"].as_str().unwrap_or("."));
    let functions: Vec<_> = bringing.iter().map(|b| (dir.join(&b.2.file), b.0.clone(), added(b).0)).collect();
    crate::driver::set_debug(true);
    let mut analysis = crate::driver::with_added(&functions, || match manifest["tests"] == true {
        true => crate::driver::analyze_tests(path, false),
        false => crate::driver::analyze(path),
    })?;
    if analysis.program.is_none() {
        return Err(Refused::Diagnostics(analysis.diags.render(&analysis.sources)));
    }
    let types = &analysis.program.as_ref().expect("a checked program").types;
    let shapes = shapes(types);
    // A type of another shape needs that no frame of the old code keeps a
    // value of it in a value with identity, which no conversion reaches:
    // the runtime looks before the patch goes in.
    // One that a patch before took out may come back in another shape.
    let mut gone: HashMap<String, String> = serde_json::from_value(manifest["gone"].clone()).unwrap_or_default();
    gone.extend(serde_json::from_value::<HashMap<String, String>>(manifest["types"].clone()).unwrap_or_default());
    let mut reshaped: Vec<String> = gone
        .iter()
        .filter(|(name, shape)| shapes.get(*name).is_some_and(|now| now != *shape))
        .map(|(name, _)| name.clone())
        .collect();
    // A type renamed is another shape to the frames that keep the old one.
    let renamed = renamed_types(manifest["types"].as_object().unwrap_or(&serde_json::Map::new()), &shapes);
    reshaped.extend(renamed.keys().cloned());
    reshaped.sort();
    gone.retain(|name, _| !shapes.contains_key(name) && !renamed.contains_key(name));
    let guarded: Vec<String> = manifest["holds"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, held)| {
            held.as_array().into_iter().flatten().any(|t| t.as_str().is_some_and(|t| reshaped.iter().any(|r| r == t)))
        })
        .map(|(name, _)| name.clone())
        .collect();
    let known: HashMap<String, u64> = serde_json::from_value(manifest["code"].clone()).unwrap_or_default();
    let (runtime, c, data) = (strings("runtime"), strings("c"), strings("data"));
    let mut contexts: Vec<Context> = serde_json::from_value(manifest["contexts"].clone()).unwrap_or_default();
    for (name, _) in &mut contexts {
        if let Some(now) = renamed.get(name) {
            *name = now.clone();
        }
    }
    let mut build = Build {
        id: id.clone(),
        slots: serde_json::from_value(manifest["slots"].clone()).unwrap_or_default(),
        capacity: manifest["capacity"].as_u64().unwrap_or(0) as u32,
        runtime: runtime.clone(),
        c: c.clone(),
        data: data.clone(),
        code: HashMap::new(),
        sites: 0,
        patch: Some(Base {
            data: data.clone(),
            sites: live["sites"].as_u64().unwrap_or(0) as u32,
            used: live["used"].as_u64().unwrap_or(0) as u32,
            code: known.clone(),
        }),
        holds: HashMap::new(),
        points: serde_json::Map::new(),
        older: Vec::new(),
        structures: serde_json::Map::new(),
        migrations: Vec::new(),
        objects: Vec::new(),
        catch_ups: CatchUps::new(),
        contexts,
        gone,
    };
    // The values of the old types frames hold convert as the frames move,
    // with the parameters of those that move to a function of another
    // identity.
    let functions = || versions(manifest).map(|(_, function)| function);
    let held = functions()
        .flat_map(|function| function["points"].as_array().into_iter().flatten())
        .flat_map(|point| point["state"].as_array().into_iter().flatten());
    let passed = functions().flat_map(|function| function["params"].as_array().into_iter().flatten());
    let mut wanted: Vec<String> =
        held.chain(passed).filter_map(|item| item["type"].as_str().map(String::from)).collect();
    wanted.extend(functions().filter_map(|function| function["result"].as_str().map(String::from)));
    // What values with identity hold converts in place.
    let converted = |name: &str| crate::types::Handle::CONVERTED.iter().any(|h| h.name() == name);
    let held: Vec<String> = manifest["structures"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, s)| s["handle"].as_str().is_some_and(converted))
        .filter_map(|(_, s)| s["of"][0].as_str().map(String::from))
        .collect();
    wanted.extend(held.iter().cloned());
    wanted.sort();
    wanted.dedup();
    let empty = serde_json::Map::new();
    let structures = manifest["structures"].as_object().unwrap_or(&empty);
    // A closure's captures, by the closure's function.
    let closures: Vec<(String, String)> = versions(manifest)
        .filter(|(identity, _)| identity.starts_with("closure in "))
        .filter_map(|(identity, function)| {
            let captures = function["params"].as_array()?.first()?["type"].as_str()?.to_string();
            Some((captures, osr::base(identity).split('(').next()?.to_string()))
        })
        .collect();
    let program = analysis.program.as_mut().expect("a checked program");
    let latest = manifest["types"].as_object().unwrap_or(&empty);
    initial_values(program);
    let left = (latest, &build.contexts[..]);
    let migrated = migrate::add(program, structures, &wanted, &held, &closures, &renamed, left);
    // A field keeps its number where the conversions keep its value.
    for (name, fields) in &mut build.contexts {
        let Some(renamed) = migrated.contexts.get(name) else { continue };
        for (name, _) in fields {
            if let Some(now) = renamed.get(name) {
                *name = now.clone();
            }
        }
    }
    computed_still(program, &build.contexts);
    if let Some(unknown) = migrated.unknown.first() {
        return Err(Refused::Restart(format!(
            "a `Ref`, a channel, a context or a `std.sync` value may hold a `{unknown}`, which a reload does not convert: start the program again"
        )));
    }
    let mut migrations =
        osr::Migrations { refused: migrated.refused, handles: migrated.handles, ..osr::Migrations::default() };
    // Why what is held in place may not convert, by the place of its
    // conversion: the runtime refuses the patch if a value does not.
    let mut refusals = HashMap::new();
    for (keys, function) in migrated.conversions {
        if held.contains(&keys.0) {
            build.objects.push(build.migrations.len());
            if let Some(why) = migrated.doubts.get(&keys) {
                let what = "what a `Ref`, a channel, a context or a `std.sync` value holds does not convert";
                refusals.insert(build.migrations.len(), format!("{what}: {why}"));
            }
        }
        if let Some(why) = migrated.doubts.get(&keys) {
            migrations.doubts.insert(build.migrations.len(), why.clone());
        }
        migrations.conversions.insert(keys, build.migrations.len());
        build.migrations.push(function);
    }
    for (keys, function) in migrated.backs {
        migrations.backs.insert(keys, build.migrations.len());
        build.migrations.push(function);
    }
    // With a value alive that never converts, the runtime refuses it too.
    for (function, why) in migrated.refusals.into_values() {
        refusals.insert(build.migrations.len(), why);
        build.objects.push(build.migrations.len());
        build.migrations.push(function);
    }
    use crate::link::patch::External;
    let resolve = |name: &str| -> Result<External, String> {
        let at = |list: &[String], table: u32| {
            list.iter().position(|n| n == name).map(|i| External { table, index: i as u32 })
        };
        if name == "tondo_live_slots" {
            return Ok(External { table: 0, index: 0 });
        }
        if let Some(index) = name.strip_prefix("tondo_live_data").and_then(|i| i.parse().ok()) {
            return Ok(External { table: 3, index });
        }
        at(&runtime, 1).or_else(|| at(&c, 2)).ok_or_else(|| {
            format!("the change calls `{name}`, which the running program does not link: start it again")
        })
    };
    let olds: Vec<&serde_json::Value> =
        std::iter::once(&manifest["points"]).chain(manifest["older"].as_array().into_iter().flatten()).collect();
    // The moves say which bindings the frames that passed them need to run
    // again, for which the code needs entries: another compilation adds them.
    let prepared = build.clone();
    let mut passes = 0;
    let (mut patch, set, moves) = loop {
        let object =
            crate::driver::compile(&analysis, true, options.target, Some(&mut build)).map_err(Refused::Failed)?;
        let patch = crate::link::patch::link(&object, &resolve, "tondo_patch").map_err(Refused::Restart)?;
        // The functions whose code changes, which the patch sets, and how
        // their frames move to it.
        let set: Vec<String> = build
            .code
            .iter()
            .filter(|(identity, hash)| known.get(*identity) != Some(hash))
            .map(|(i, _)| i.clone())
            .collect();
        let points = serde_json::Value::Object(build.points.clone());
        let moves = osr::moves(&olds, &points, &set, &build.slots, &migrations, &renamed, &build.catch_ups);
        passes += 1;
        if moves.wanted.is_empty() || passes == ENTRY_PASSES {
            break (patch, set, moves);
        }
        let mut wanted = std::mem::take(&mut build.catch_ups);
        for (function, entries) in moves.wanted {
            for (point, lets) in entries {
                wanted.entry(function.clone()).or_default().entry(point).or_default().extend(lets);
            }
        }
        build = prepared.clone();
        build.catch_ups = wanted;
    };
    patch.extend(&moves.bytes);
    brought.sent = true;
    // Until the manifest tells of the patch, as this function ends.
    let lock = process_lock(&id, pid, live)?;
    // Another may have had it since this one read the manifest, whose patch this
    // one knows nothing of.
    if another_has(&lock) || ask("live")?["patches"] != live["patches"] {
        return Err(Refused::Passes(ANOTHER.into()));
    }
    // Of this tool alone, as another may patch the program meanwhile.
    let patch_file = crate::driver::cache_dir().join("live").join(format!("patch-{pid}-{}.bin", std::process::id()));
    std::fs::write(&patch_file, &patch).map_err(|e| format!("cannot write {}: {e}", patch_file.display()))?;
    // What values with identity hold converts in place, while every task
    // waits at a statement for it.
    let held_now = !build.objects.is_empty();
    let old = OldCode { manifest, code: &build.code, set: &set, moves: &moves, reshaped: &reshaped };
    if held_now && let Err(why) = stop_tasks(ask, &old) {
        let _ = std::fs::remove_file(&patch_file);
        let _ = ask("release");
        return Err(why);
    }
    let mut request = vec![format!("patch {}", patch_file.display())];
    request.extend(guarded);
    request.extend(brought.later.map(|breakpoint| format!("?{breakpoint}")));
    let failed = brought.conditions.iter().filter(|condition| condition.failed.is_some());
    request.extend(failed.map(|condition| format!("?{} {}", condition.breakpoint, condition.hash)));
    for one in &bringing {
        let slot = build.slots.iter().find(|(identity, _)| osr::shown(identity) == one.0).map(|(_, slot)| slot);
        let slot = slot.ok_or("the patch did not add a breakpoint's condition".to_string())?;
        let words = [format!("?{} {} {slot}", one.2.breakpoint, one.2.hash)].into_iter().chain(added(one).1);
        request.push(words.collect::<Vec<_>>().join(" "));
    }
    let answer = ask(&request.join("\t"));
    let _ = std::fs::remove_file(&patch_file);
    let answer = match answer {
        // Sent, and nobody is left to tell it to go on.
        Err(why) if why.starts_with(crate::observe::LOST) => {
            return Err(Refused::Failed(format!("{}: {why}", crate::observe::MAY_GO_IN)));
        }
        answer => answer,
    };
    if held_now {
        let _ = ask("release");
    }
    let answer = answer?;
    if answer["asks"].is_array() {
        return Ok(Patched::Asks(Condition::all(&answer["asks"])));
    }
    if let Some(alive) = answer["alive"].as_array() {
        let shown: Vec<String> = reshaped.iter().map(|t| format!("`{t}`")).collect();
        let places: Vec<String> = alive
            .iter()
            .map(|frame| {
                let function = frame["function"].as_str().unwrap_or_default();
                match frame["at"].as_str().filter(|at| !at.is_empty()) {
                    Some(at) => format!("`{function}` ({at})"),
                    None => format!("`{function}`"),
                }
            })
            .collect();
        let mut places = places;
        places.dedup();
        return Err(Refused::Restart(format!(
            "{} changed what {} made of, and {} may keep values of the old shape in a task or a collection of `std.sync`, which a reload does not convert: start the program again",
            shown.join(", "),
            if shown.len() == 1 { "it is" } else { "they are" },
            places.join(", "),
        )));
    }
    if let Some(error) = answer["error"].as_str() {
        if answer["passes"] == true {
            return Err(Refused::Passes(error.to_string()));
        }
        let object = answer["object"].as_u64().and_then(|object| build.objects.get(object as usize));
        let why = object.and_then(|index| refusals.get(index)).map_or(error, String::as_str);
        return Err(Refused::Restart(why.to_string()));
    }
    let mut changed = Vec::new();
    let mut added = Vec::new();
    for (identity, hash) in &build.code {
        // A closure without its place among its function's; conversions
        // are the patch's own.
        let name = identity.split('(').next().unwrap_or(identity);
        if name.starts_with("migrate ") || name.rsplit('.').next().is_some_and(|n| n.starts_with(&condition_name(""))) {
            continue;
        }
        let name = match name.rsplit_once(' ') {
            Some((closure, place)) if place.contains('/') && closure.starts_with("closure in ") => closure,
            _ => name,
        }
        .to_string();
        // A function whose signature reaches a type of another shape, or
        // a closure numbered otherwise, is another identity, but the same.
        match known.get(identity) {
            Some(old) if old == hash => {}
            Some(_) => changed.push(name),
            None if known.keys().any(|k| osr::with_names(&osr::base(k), &renamed) == osr::base(identity)) => {
                changed.push(name)
            }
            None => added.push(name),
        }
    }
    let slots = build.slots.iter().filter(|(identity, _)| build.code.contains_key(*identity));
    let slots = slots.map(|(identity, &slot)| (identity.clone(), slot)).collect();
    let mut code = known;
    // The slot of a closure numbered otherwise now leads to that one's code:
    // should its number come back, the patch that brings it sets it again.
    code.retain(|identity, _| !moves.redirected.contains(identity));
    code.extend(build.code.drain());
    build.code = code;
    // The points of the code each function runs now, and what the types
    // of their states are made of.
    for (key, structure) in manifest["structures"].as_object().into_iter().flatten() {
        build.structures.entry(key.clone()).or_insert_with(|| structure.clone());
    }
    let mut points = manifest["points"].as_object().cloned().unwrap_or_default();
    let mut replaced = serde_json::Map::new();
    for identity in &set {
        if let Some(entry) = build.points.get(identity)
            && let Some(old) = points.insert(identity.clone(), entry.clone())
        {
            replaced.insert(identity.clone(), old);
        }
    }
    let mut points = serde_json::Value::Object(points);
    osr::mark_gone(&mut points, &moves.gone);
    build.points = serde_json::from_value(points).expect("the points");
    build.older = manifest["older"].as_array().cloned().unwrap_or_default();
    if !replaced.is_empty() {
        build.older.push(serde_json::Value::Object(replaced));
    }
    save(&build, &shapes, path, options, Some((pid, live)))?;
    drop(lock);
    changed.sort();
    changed.dedup();
    added.sort();
    added.dedup();
    // What this reload's changes of shape do; conversions from older
    // versions, which frames may still hold, go without saying.
    let mut notes: Vec<String> = migrated
        .notes
        .into_iter()
        .filter(|note| {
            let name = note.trim_start_matches('`').split(['.', '`']).next().unwrap_or_default();
            reshaped.iter().any(|r| r == name || renamed.get(r).is_some_and(|now| now == name))
        })
        .collect();
    notes.extend(renamed.iter().map(|(old, new)| format!("`{old}` is `{new}` now")));
    notes.sort();
    notes.dedup();
    let retried = answer["retried"].as_u64().unwrap_or(0);
    Ok(Patched::In(Box::new(Reloaded {
        changed,
        added,
        moves: moves.count,
        stays: moves.stays,
        notes,
        again: moves.again,
        retried,
        stay_lines: moves.stay_lines,
        conditions: Vec::new(),
        slots,
    })))
}

/// Each version of each function's points the manifest knows, by identity,
/// the current ones first: a frame may still run an older one.
fn versions(manifest: &serde_json::Value) -> impl Iterator<Item = (&String, &serde_json::Value)> {
    std::iter::once(&manifest["points"])
        .chain(manifest["older"].as_array().into_iter().flatten())
        .flat_map(|points| points.as_object().into_iter().flatten())
}

/// Where a frame is: its function, file, line and column.
type FramePlace = (String, String, u64, u64);

/// Stops every task of the program at a statement, so that what values with
/// identity hold can convert in place: the barrier stops those that run, and
/// those that wait start their statements again, where they can. A frame
/// that, before its next statement, may reach a value with identity holding
/// a type that changed shape, or a task that does not stop, refuses it.
fn stop_tasks(ask: &mut dyn FnMut(&str) -> Result<serde_json::Value, String>, old: &OldCode) -> Result<(), Refused> {
    let (manifest, reshaped) = (old.manifest, old.reshaped);
    old.values()?;
    // Each call a frame may be in, by function and place: what the rest of
    // its statement reaches, and whether a wait there starts its statement
    // again.
    let mut calls: HashMap<FramePlace, (Vec<String>, bool)> = HashMap::new();
    for (identity, entry) in versions(manifest) {
        let file = entry["file"].as_str().unwrap_or_default().to_string();
        for call in entry["calls"].as_array().into_iter().flatten() {
            let key = (
                osr::shown_name(identity).to_string(),
                file.clone(),
                call["line"].as_u64().unwrap_or(0),
                call["column"].as_u64().unwrap_or(0),
            );
            let touches: Vec<String> =
                call["touches"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(String::from)).collect();
            let again = call["again"].as_bool() == Some(true);
            let found = calls.entry(key).or_insert((Vec::new(), true));
            found.0.extend(touches);
            found.1 &= again;
        }
    }
    let place = |frame: &serde_json::Value| {
        (
            frame["function"].as_str().unwrap_or_default().to_string(),
            frame["file"].as_str().unwrap_or_default().to_string(),
            frame["line"].as_u64().unwrap_or(0),
            frame["column"].as_u64().unwrap_or(0),
        )
    };
    let shown = |p: &FramePlace| format!("`{}` ({}:{})", p.0, p.1, p.2);
    // Whether the rest of the statement at a call may reach a type that
    // changed shape in a value with identity.
    let reaches = |p: &FramePlace| match calls.get(p) {
        Some((touches, _)) => touches.iter().any(|t| reshaped.contains(t)),
        None => true,
    };
    let report = ask("barrier")?;
    if let Some(why) = report["error"].as_str() {
        let refused = if report["passes"] == true { Refused::Passes } else { Refused::Failed };
        return Err(refused(why.to_string()));
    }
    let mut again = Vec::new();
    for task in report["tasks"].as_array().into_iter().flatten() {
        let state = task["state"].as_str().unwrap_or_default();
        let frames: Vec<FramePlace> = task["frames"].as_array().into_iter().flatten().map(place).collect();
        if let Some(why) = task["unseen"].as_str() {
            return Err(Refused::Restart(why.to_string()));
        }
        if state == "runs" || state == "ready" {
            let at = frames.first().map_or("an unknown place".to_string(), shown);
            return Err(Refused::Restart(format!(
                "a task at {at} did not stop at a statement for the reload: reload again"
            )));
        }
        // The frames below the innermost wait for their calls to return.
        for frame in frames.iter().skip(1) {
            if reaches(frame) {
                return Err(Refused::Restart(format!(
                    "a task is in a call at {} whose statement may use, after the call, what a `Ref`, a channel or a `std.sync` value of a type that changed shape holds, with the old code: reload when the task is past it; if it stays there, as in a wait, write the call in a `let` statement of its own, or start the program again",
                    shown(frame)
                )));
            }
        }
        let Some(innermost) = frames.first() else { continue };
        match state {
            "waits" if calls.get(innermost).is_some_and(|(_, again)| *again) => again.push(task["id"].to_string()),
            "waits" | "in C" if reaches(innermost) => {
                let what = if state == "waits" { WAITS } else { "a task is in a call of C at" };
                return Err(Refused::Restart(format!("{what} {}{CANNOT}", shown(innermost))));
            }
            _ => {}
        }
    }
    if again.is_empty() {
        return old.frames(&report, &place);
    }
    let report = ask(&format!("again {}", again.join(" ")))?;
    for task in report["tasks"].as_array().into_iter().flatten() {
        if let Some(why) = task["unseen"].as_str() {
            return Err(Refused::Restart(why.to_string()));
        }
        if again.contains(&task["id"].to_string()) && task["state"] != "statement" {
            let at = task["frames"].as_array().and_then(|f| f.first()).map(place);
            let at = at.as_ref().map_or("an unknown place".to_string(), shown);
            return Err(Refused::Restart(format!("{WAITS} {at}{CANNOT}")));
        }
    }
    old.frames(&report, &place)
}

/// The code of the running program that may go on after a reload that
/// converts values in place, which it would read with their old layout.
struct OldCode<'a> {
    manifest: &'a serde_json::Value,
    /// The code of the new program, by identity, and that which changes.
    code: &'a HashMap<String, u64>,
    set: &'a [String],
    moves: &'a osr::Moves,
    reshaped: &'a [String],
}

impl OldCode<'_> {
    /// Whether a version of a function is the code that runs after the
    /// reload too, which reads what it converts as the new code does.
    fn same(&self, identity: &String, entry: &serde_json::Value) -> bool {
        let current = self.manifest["points"].get(identity).is_some_and(|now| std::ptr::eq(now, entry));
        current && self.code.contains_key(identity) && !self.set.contains(identity)
    }

    /// Why a frame of a version of a function, at a statement of this site,
    /// may stay on that code.
    fn stays(&self, identity: &str, site: i64) -> Option<String> {
        if let Some(doubt) = self.moves.moving.get(&site) {
            return doubt.clone();
        }
        let why = self.moves.staying.get(&site).or_else(|| self.moves.unmatched.get(identity));
        Some(why.map_or(NOTHING, String::as_str).to_string())
    }

    /// The points of a version's statements and their sites, the first where
    /// a call starts.
    fn sites(entry: &serde_json::Value) -> impl Iterator<Item = (u64, i64)> + '_ {
        let points = entry["points"].as_array().into_iter().flatten();
        points.filter_map(|p| Some((p["point"].as_u64()?, p["site"].as_i64()?)))
    }

    /// Why a call of a function that old code makes may read what the reload
    /// converted: it is no function of the new program, its frame stays, and
    /// it, or a function it calls, reaches a type that changed shape.
    fn starts(&self, identity: &str, seen: &mut HashSet<String>) -> Option<String> {
        if self.code.contains_key(identity) || !seen.insert(identity.to_string()) {
            return None;
        }
        let (_, entry) = versions(self.manifest).find(|(known, _)| *known == identity)?;
        let why = match Self::sites(entry).next() {
            Some((_, site)) => self.stays(identity, site)?,
            None => NOTHING.to_string(),
        };
        self.reads(entry, seen).then_some(why)
    }

    /// Whether a version's own code, or that of an old function it calls,
    /// may read what the reload converts.
    fn reads(&self, entry: &serde_json::Value, seen: &mut HashSet<String>) -> bool {
        // An earlier `tondo` did not say.
        let Some(reaches) = entry["reaches"].as_array() else { return true };
        reaches.iter().any(|t| t.as_str().is_some_and(|t| self.reshaped.iter().any(|r| r == t)))
            || self.calls(&entry["uses"], seen).is_some()
    }

    fn calls(&self, uses: &serde_json::Value, seen: &mut HashSet<String>) -> Option<String> {
        uses.as_array().into_iter().flatten().filter_map(|f| f.as_str()).find_map(|f| self.starts(f, seen))
    }

    /// Refuses the reload when a closure or a function taken as a value,
    /// which may be anywhere, would go on with the old code.
    fn values(&self) -> Result<(), Refused> {
        let taken = versions(self.manifest)
            .flat_map(|(_, entry)| entry["takes"].as_array().into_iter().flatten())
            .filter_map(|f| f.as_str());
        let closures = versions(self.manifest).map(|(f, _)| f.as_str()).filter(|f| f.starts_with("closure in "));
        for identity in closures.chain(taken) {
            if let Some(why) = self.starts(identity, &mut HashSet::new()) {
                let name = osr::shown_name(identity);
                let what = match name.strip_prefix("closure in ") {
                    Some(function) => format!("a closure of `{function}` made before the reload"),
                    None => format!("`{name}`, which the program took as a value,"),
                };
                return Err(goes_on(&what, &why));
            }
        }
        Ok(())
    }

    /// Refuses the reload when a frame would go on with the old code. One
    /// stopped at a statement goes on from there; one that waits for a call
    /// to return, with the rest of that statement and then from the next.
    fn frames(
        &self,
        report: &serde_json::Value,
        place: &dyn Fn(&serde_json::Value) -> FramePlace,
    ) -> Result<(), Refused> {
        for task in report["tasks"].as_array().into_iter().flatten() {
            let site = task["site"].as_i64();
            for (index, frame) in task["frames"].as_array().into_iter().flatten().enumerate() {
                let at = place(frame);
                // Its version, which the site tells; else any of them.
                let site = site.filter(|&site| {
                    index == 0 && versions(self.manifest).any(|(_, e)| Self::sites(e).any(|(_, s)| s == site))
                });
                let known: Vec<_> = versions(self.manifest)
                    .filter(|(identity, entry)| {
                        // One without statements has no file either.
                        osr::shown_name(identity) == at.0 && entry["file"].as_str().is_none_or(|file| file == at.1)
                    })
                    .collect();
                // The code it runs, the program's or a patch's, holds one
                // version of each function. An earlier runtime does not say.
                let sites = frame["sites"][0].as_i64().zip(frame["sites"][1].as_i64());
                let runs = |entry: &serde_json::Value| {
                    let (_, first) = Self::sites(entry).next()?;
                    sites.map(|(from, to)| (from..to).contains(&first))
                };
                let told = known.iter().any(|(_, entry)| runs(entry) == Some(true));
                let old = known
                    .into_iter()
                    .filter(|(identity, entry)| !self.same(identity, entry) && !(told && runs(entry) == Some(false)))
                    .find_map(|(identity, entry)| self.frame(identity, entry, &at, site));
                if let Some(why) = old {
                    return Err(goes_on(&format!("a frame of `{}` ({}:{})", at.0, at.1, at.2), &why));
                }
            }
        }
        Ok(())
    }

    /// Why a frame of this version may read what the reload converts, at a
    /// site, or in a call at a place.
    fn frame(&self, identity: &str, entry: &serde_json::Value, at: &FramePlace, site: Option<i64>) -> Option<String> {
        let stays = match site {
            Some(site) => Self::sites(entry).find(|&(_, s)| s == site).and_then(|_| self.stays(identity, site)),
            None if Self::sites(entry).next().is_none() => Some(NOTHING.to_string()),
            None => {
                let calls = entry["calls"].as_array().into_iter().flatten();
                let calls: Vec<_> = calls.filter(|call| call["line"] == at.2 && call["column"] == at.3).collect();
                if let Some(why) = calls.iter().find_map(|call| self.calls(&call["uses"], &mut HashSet::new())) {
                    return Some(why);
                }
                // An earlier `tondo` did not say which may be next, nor does
                // a place that is no call's.
                let next = |point: u64| {
                    calls.is_empty()
                        || calls
                            .iter()
                            .any(|call| call["next"].as_array().is_none_or(|n| n.iter().any(|p| *p == point)))
                };
                Self::sites(entry).filter(|&(point, _)| next(point)).find_map(|(_, site)| self.stays(identity, site))
            }
        };
        stays.filter(|_| self.reads(entry, &mut HashSet::new()))
    }
}

const NOTHING: &str = "the new code has nothing for it to go on at";

/// The refusal of a reload for `what` stays on the old code.
fn goes_on(what: &str, why: &str) -> Refused {
    Refused::Restart(format!(
        "{what} may go on with the old code, which would read what a `Ref`, a channel, a context or a `std.sync` value of a type that changed shape holds: {why}. Change that, or start the program again"
    ))
}

const WAITS: &str = "a task waits at";
/// Why a task waiting there stops a reload, and what to do.
const CANNOT: &str = " in a statement that may use, after the wait, what a `Ref`, a channel or a `std.sync` value of a type that changed shape holds, and the wait cannot end for the statement to start again: write the call that waits in a `let` statement of its own, reload when the task is past it, or start the program again";

/// `tondo reload <pid|name>`: the running live program `name`.
pub fn reload_named(name: &str) -> Result<Reloaded, Refused> {
    reload_at(name, None, None)
}

/// A reload of the running live program `name`, here, or where `via`
/// reaches, whose patch has `patience` to go in, or as long as the program
/// lives.
pub fn reload_at(name: &str, via: Option<&str>, patience: Option<std::time::Duration>) -> Result<Reloaded, Refused> {
    let mut program = match via {
        Some(via) => crate::observe::connect_via(name, Some(via)),
        None => crate::observe::connect(name),
    }
    .map_err(Refused::Gone)?;
    let pid = program.pid;
    program.patience = patience;
    reload(pid, &mut |request| program.ask(request))
}

impl Refused {
    /// Whether what the files say is why: they do not compile, or their change
    /// needs the program started again.
    pub fn of_the_files(&self) -> bool {
        matches!(self, Refused::Diagnostics(_) | Refused::Restart(_))
    }

    /// Why, with nothing around it.
    pub fn reason(self) -> String {
        match self {
            Refused::Diagnostics(message)
            | Refused::Restart(message)
            | Refused::Passes(message)
            | Refused::Gone(message)
            | Refused::Failed(message) => message,
        }
    }

    /// The refusal as one message.
    pub fn message(&self) -> String {
        match self {
            Refused::Diagnostics(text) => format!("{}\nnot reloaded: the program goes on as it was", text.trim_end()),
            Refused::Restart(message)
            | Refused::Passes(message)
            | Refused::Gone(message)
            | Refused::Failed(message) => format!("not reloaded: {message}"),
        }
    }

    /// As `tondo reload --json` and the debugger's `reload` say it: why,
    /// and whether the change needs the program started again.
    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({ "message": self.message(), "restart": matches!(self, Refused::Restart(_)) })
    }
}

impl Reloaded {
    /// What a reload says it did, then where frames stay on the old code.
    pub fn summary(&self) -> String {
        let mut summary = self.changes();
        if self.moves > 0 {
            summary.push_str("; frames move to the new code at their next statement");
        }
        if self.retried > 0 {
            summary.push_str(&format!("\n{} that panicked starts its statement again", self.retried));
        }
        for line in self.notes.iter().chain(&self.again).chain(&self.stays).chain(&self.conditions) {
            summary.push('\n');
            summary.push_str(line);
        }
        summary
    }

    /// As JSON, for the debugger's and agents' protocols.
    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "changed": self.changed,
            "added": self.added,
            "moves": self.moves,
            "stays": self.stays,
            "converted": self.notes,
            "again": self.again,
            "retried": self.retried,
            "stay_lines": self.stay_lines,
        })
    }

    fn changes(&self) -> String {
        let list = |names: &[String]| names.join(", ");
        match (self.changed.is_empty(), self.added.is_empty()) {
            (true, true) => "reloaded: no function changed".into(),
            (false, true) => format!("reloaded: {} changed ({})", self.changed.len(), list(&self.changed)),
            (true, false) => format!("reloaded: {} added ({})", self.added.len(), list(&self.added)),
            (false, false) => format!(
                "reloaded: {} changed ({}), {} added ({})",
                self.changed.len(),
                list(&self.changed),
                self.added.len(),
                list(&self.added)
            ),
        }
    }
}
