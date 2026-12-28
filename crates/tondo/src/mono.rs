//! Monomorphization: one copy of each function per combination of type
//! arguments reachable from `main`, with every type parameter substituted.
//! Generic code is checked once (12.1); lowering and code generation only
//! see concrete types.

use crate::ast::BinOp;
use crate::diag::Diagnostics;
use crate::hir::{
    Arm, Block, Callee, Expr, ExprKind, FnId, Function, ImplInfo, Local, LocalId, PatKind, Pattern, Place, PlaceStep,
    Program, Protocol, ReflectOp, Segment, Stmt, TraitId, TraitInfo,
};
use crate::source::Span;
use crate::types::{AdtKind, CursorKind, Handle, NONE, Payload, SOME, Ty, TyKind, Types};
use std::collections::{HashMap, HashSet, VecDeque};

/// The instances waiting to be made past which the last one goes first. A
/// function that calls itself with ever larger type arguments in two ways has
/// twice as many at each level: one after another to the bound ends, and all
/// of a level before the next does not. No program of the repository has a
/// thousand waiting.
const MANY_WAITING: usize = 10_000;

/// How many instances may lead from `main` to one before it is asked whether
/// the type arguments grow on the way. Types can count, as an odometer does:
/// an argument that gains a level each time the count doubles is some 2^39
/// instances away from the bound on its depth. Where nothing grows, as in a
/// line of functions each calling the next, it is asked again at twice as many.
const LONGEST_CHAIN: usize = 50_000;

pub fn monomorphize(program: Program, diags: &mut Diagnostics) -> Option<Program> {
    monomorphize_with(program, &[], false, diags)
}

/// The same, with more functions that are not generic built as if called:
/// a test build's own, which coverage counts even when nothing calls them.
/// With `views`, those the debugger shows values with, which a build that it
/// cannot stop needs none of.
pub fn monomorphize_with(program: Program, roots: &[FnId], views: bool, diags: &mut Diagnostics) -> Option<Program> {
    let Program {
        mut types,
        functions,
        main,
        traits,
        impls,
        externs,
        mut exports,
        c_api,
        tests,
        contexts,
        field_defaults,
        unchecked,
        bounds,
        call_bounds,
        by_events,
        library,
        ..
    } = program;
    let index = ImplIndex::new(&types, &impls);
    // A program without `Vector[T]` has nothing to give a width.
    let vectors = types.widest;
    let (widths, clones) = if vectors { widths(&mut types) } else { Default::default() };
    // An argument within the bound is made larger once by the code it is
    // given to, and is held to the bound again where that code calls.
    types.slack = 8;
    let mut mono = Mono {
        types: &mut types,
        functions: &functions,
        traits: &traits,
        impls: &impls,
        index: &index,
        unchecked: &unchecked,
        bounds: &bounds,
        call_bounds: &call_bounds,
        instances: HashMap::new(),
        queue: VecDeque::new(),
        site: None,
        origins: HashMap::new(),
        out: Vec::new(),
        display: HashMap::new(),
        shown_parts: HashMap::new(),
        longest: LONGEST_CHAIN,
        runaway: None,
        conversions: Vec::new(),
        held: None,
        widest: Vec::new(),
        holds: HashMap::new(),
        widths,
        vectors,
        level: 0,
        clones,
        uses: HashMap::new(),
        mentions: HashMap::new(),
        clone_of: HashMap::new(),
        unions: HashMap::new(),
        made: Vec::new(),
        named: functions
            .iter()
            .enumerate()
            .filter(|(_, f)| {
                crate::simd::FLOAT_FORMS.iter().any(|(n, w, s)| [*n, *w, *s].contains(&f.name.as_str()))
                    || UNSEEN.contains(&f.name.as_str())
            })
            .map(|(at, f)| (f.name.as_str(), FnId(at as u32)))
            .collect(),
    };
    // A failing `main` shows its error with `Display` (20.10).
    if let Some(main) = main
        && let TyKind::Result(_, error) = *mono.types.kind(functions[main.0 as usize].result)
    {
        mono.collect_described(error);
    }
    let main = main.map(|main| mono.instance(main, Vec::new()));
    // What C calls is reached from C.
    for export in &mut exports {
        export.function = mono.instance(export.function, Vec::new());
    }
    for &root in roots {
        mono.instance(root, Vec::new());
    }
    // The runtime makes a context's initial value when a task first reads it.
    let contexts: Vec<crate::hir::ContextFns> = contexts
        .into_iter()
        .map(|fns| crate::hir::ContextFns {
            maker: mono.instance(fns.maker, Vec::new()),
            log: fns.log.map(|f| mono.instance(f, Vec::new())),
            label: fns.label.map(|f| mono.instance(f, Vec::new())),
            computed: fns
                .computed
                .into_iter()
                .map(|(field, f, named)| (field, mono.instance(f, Vec::new()), named))
                .collect(),
        })
        .collect();
    mono.drain();
    mono.types.reveal_definitions();
    // The views the debugger shows the values of a type as, for every type
    // a function holds or gives, when the program implements `debug.View`. A
    // view gives a value too, and may be the only one that makes its type.
    let view = traits.iter().position(|t| t.name == "debug.View").map(|i| TraitId(i as u32));
    let view = view.filter(|&view| impls.iter().any(|i| i.trait_id == view));
    let mut found = Views::default();
    if let Some(view) = view.filter(|_| views && mono.sound(&Mark::default())) {
        found.waiting.push_back((mono.held_since(0), Vec::new()));
        while let Some((held, chain)) = found.waiting.pop_front() {
            for ty in held {
                mono.collect_view(view, ty, &chain, &mut found);
            }
        }
    }
    let viewless = view.is_some() && !views;
    if let Some(runaway) = mono.runaway.take() {
        let (span, message) = mono.growth(&runaway).unwrap_or_else(|| {
            let name = &mono.functions[runaway.id.0 as usize].name;
            (runaway.site.map(|(_, span)| span), nested(name, mono.types.too_deep(&runaway.args)))
        });
        // What the compiler wrote for a union has no place.
        match span.filter(|&span| span != Span::default()) {
            Some(span) => diags.error("E1112", span, message),
            None => diags.error_without_span("E1112", message),
        }
        return None;
    }
    if let Some(past) = mono.types.past_bound.first() {
        diags.error_without_span("E1112", nested(&mono.types.template(past.template).name, past.deep));
        return None;
    }
    // `reflect.convert` between the types it is instantiated with (27.10).
    for (span, from, to) in std::mem::take(&mut mono.conversions) {
        let mut missing = Vec::new();
        match mono.types.converts(from, to, &mut missing) {
            Ok(()) => {
                for field in missing {
                    let message =
                        format!("`{field}` is filled with `none`: `{}` has no such field", mono.types.display(from));
                    diags.warning("W1012", span, message);
                }
            }
            Err(why) => diags.error("E2110", span, format!("`reflect.convert` cannot convert here: {why}")),
        }
    }
    // A `Vector[T]` lives in locals, parameters and results (18.11): the
    // checker saw the rest, and this the instances of generic functions.
    let mut reported = HashSet::new();
    for (span, ty, vector) in std::mem::take(&mut mono.widest) {
        if !reported.insert(span) {
            continue;
        }
        let vector = mono.types.display(vector);
        let what = match mono.types.is_closure(ty) {
            true => format!("this closure captures a `{vector}`"),
            false => format!("`{}` keeps a `{vector}`", mono.types.display(ty)),
        };
        let message = crate::simd::kept(&what, &vector);
        diags.error("E1120", span, message);
    }
    if diags.has_errors() {
        return None;
    }
    let display = std::mem::take(&mut mono.display);
    let shown_parts = std::mem::take(&mut mono.shown_parts).into_keys().collect();
    // Each view with the type it gives.
    let views: HashMap<Ty, (FnId, Ty)> = found
        .found
        .into_iter()
        .map(|(ty, view)| (ty, (view, mono.out[view.0 as usize].as_ref().expect("a view's instance").result)))
        .collect();
    let clones = std::mem::take(&mut mono.clone_of);
    let functions = mono.out.into_iter().map(|f| f.expect("every instance is generated")).collect();
    Some(Program {
        types,
        functions,
        main,
        traits,
        impls,
        display,
        shown_parts,
        bounds: HashMap::new(),
        call_bounds: HashMap::new(),
        views,
        viewless,
        externs,
        exports,
        c_api,
        tests,
        contexts,
        field_defaults,
        unchecked: HashSet::new(),
        clones,
        by_events,
        library,
    })
}

/// The types that take the place of `Vector[T]` and `Mask[T]` (18.11): in
/// the code of the build's level, its widest accelerated width, and in the
/// clones for versions, 256 bits; and whether there are clones, as on x64
/// below `x86-64-v3`, where a version has vectors of 256 bits.
fn widths(types: &mut Types) -> ([HashMap<Ty, Ty>; 2], bool) {
    use crate::types::{FloatTy, IntTy, Width};
    let level = crate::driver::checked_level();
    let x64 = level.arch == crate::project::Arch::X64;
    let wide = x64 && level.flags.contains(&"has_avx") && level.flags.contains(&"has_avx2");
    let base = if wide { Width::W256 } else { Width::W128 };
    let mut lanes: Vec<TyKind> = [IntTy::I8, IntTy::I16, IntTy::I32, IntTy::I64, IntTy::U8, IntTy::U16, IntTy::U32]
        .into_iter()
        .chain([IntTy::U64])
        .map(TyKind::Int)
        .collect();
    lanes.extend([TyKind::Byte, TyKind::Float(FloatTy::F32), TyKind::Float(FloatTy::F64)]);
    let mut maps = [HashMap::new(), HashMap::new()];
    for lane in lanes {
        let lane = types.intern(lane);
        for (map, width) in maps.iter_mut().zip([base, Width::W256]) {
            for (from, to) in [
                (TyKind::Vector(Width::Widest, lane), TyKind::Vector(width, lane)),
                (TyKind::Mask(Width::Widest, lane), TyKind::Mask(width, lane)),
            ] {
                let (from, to) = (types.intern(from), types.intern(to));
                map.insert(from, to);
            }
        }
    }
    (maps, x64 && !wide)
}

/// The functions of `std.reflect` that `ReflectOp::Unseen` and
/// `ReflectOp::Part` call.
pub(crate) const UNSEEN: [&str; 11] = [
    "reflect.kept",
    "reflect.asItIs",
    "reflect.unseenArray",
    "reflect.unseenDeque",
    "reflect.unseenSet",
    "reflect.unseenMap",
    "reflect.unseenOption",
    "reflect.unseenResult",
    "reflect.unseenRef",
    "reflect.unseenLayers",
    "reflect.unseenParts",
];

/// The method of `Reflect` that `ReflectOp::Broken` calls.
pub(crate) const RULES: &str = "reflectRules";

/// The trait whose method interpolation uses (see the checker).
const DISPLAY: TraitId = TraitId(0);

/// What a trait method of a concrete `Self` is.
enum Resolved {
    Fn(FnId, Vec<Ty>),
    /// The intrinsic `Display` of a built-in value.
    Display,
    /// `next` of an intrinsic cursor.
    Cursor(CursorKind),
    /// A method of the arithmetic of a number or a duration, which the
    /// compiler computes (18.10).
    Arithmetic,
    /// A function the compiler wrote for this type, already concrete.
    Made(FnId),
}

/// The implementations of each trait that may apply to a type, in their
/// order: those whose target is a record, an enum or an instance of a
/// generic one, which match only that type or instances of the same one,
/// and the others, which any type may match. Looking at all of a trait's
/// for each type made a program's every derived `Encode` cost as much as
/// the program had types.
struct ImplIndex {
    named: HashMap<(TraitId, Head), Vec<usize>>,
    others: HashMap<TraitId, Vec<usize>>,
}

/// What an implementation's target names that a type must name too.
#[derive(Copy, Clone, PartialEq, Eq, Hash)]
enum Head {
    Template(crate::types::TemplateId),
    Type(Ty),
}

fn head(types: &Types, ty: Ty) -> Option<Head> {
    match types.kind(ty) {
        TyKind::Adt(_) => Some(types.instance_of(ty).map_or(Head::Type(ty), |(template, _)| Head::Template(template))),
        _ => None,
    }
}

impl ImplIndex {
    fn new(types: &Types, impls: &[ImplInfo]) -> ImplIndex {
        let mut index = ImplIndex { named: HashMap::new(), others: HashMap::new() };
        for (at, implementation) in impls.iter().enumerate() {
            match head(types, implementation.target) {
                Some(head) => index.named.entry((implementation.trait_id, head)).or_default().push(at),
                None => index.others.entry(implementation.trait_id).or_default().push(at),
            }
        }
        index
    }

    /// The implementations of `trait_id` that may apply to `ty`, in order.
    fn candidates(&self, types: &Types, trait_id: TraitId, ty: Ty) -> Vec<usize> {
        let none: &[usize] = &[];
        let named = head(types, ty).and_then(|head| self.named.get(&(trait_id, head))).map_or(none, Vec::as_slice);
        let others = self.others.get(&trait_id).map_or(none, Vec::as_slice);
        let mut merged = Vec::with_capacity(named.len() + others.len());
        let (mut i, mut j) = (0, 0);
        while i < named.len() || j < others.len() {
            if j == others.len() || (i < named.len() && named[i] < others[j]) {
                merged.push(named[i]);
                i += 1;
            } else {
                merged.push(others[j]);
                j += 1;
            }
        }
        merged
    }
}

/// The implementations of the views that led to a type, each with how many
/// parts the type it was taken for has.
type Chain = Vec<(usize, u32)>;

/// The views the debugger shows values with, as they are looked for.
#[derive(Default)]
struct Views {
    /// The `view` of each type that has one.
    found: HashMap<Ty, FnId>,
    /// The types looked at, and whether one is shown as it is for the views
    /// that led to it.
    seen: HashMap<Ty, bool>,
    /// The types still to look at, with the views that led to them. A view may
    /// give a larger type that the same implementation takes, and that one a
    /// larger one without end: an implementation is taken again only for a
    /// smaller type, and any other is shown as it is.
    waiting: VecDeque<(Vec<Ty>, Chain)>,
}

/// How far monomorphization was before it made a view.
#[derive(Default)]
struct Mark {
    out: usize,
    conversions: usize,
    widest: usize,
    past_bound: usize,
}

struct Runaway {
    id: FnId,
    args: Vec<Ty>,
    site: Option<(FnId, Span)>,
}

/// What `E1112` says of a type argument past the bound that nothing makes
/// grow: the program writes it so.
pub(crate) fn nested(name: &str, deep: bool) -> String {
    let (much, bound) = match deep {
        true => ("nested more than", format!("{} deep", crate::types::MAX_DEPTH)),
        false => ("of more than", format!("{} parts", crate::types::MAX_PARTS)),
    };
    format!(
        "`{name}` is given a type argument {much} {bound}: name its inner part with a `type` of its own, as \
         `type Row = {{ cells: Array[Int] }}`"
    )
}

struct Mono<'a> {
    types: &'a mut Types,
    functions: &'a [Function],
    traits: &'a [TraitInfo],
    impls: &'a [ImplInfo],
    index: &'a ImplIndex,
    /// The functions whose bodies were not checked, which none reaches.
    unchecked: &'a HashSet<FnId>,
    bounds: &'a HashMap<Ty, Vec<(TraitId, Vec<Ty>)>>,
    call_bounds: &'a HashMap<Ty, (Protocol, Ty)>,
    instances: HashMap<(FnId, Vec<Ty>), FnId>,
    /// The user `Display.display` of types displayed inside collections.
    display: HashMap<Ty, FnId>,
    /// The records and enums that show their parts, whose parts' `Display`
    /// is collected, and how many functions there were then.
    shown_parts: HashMap<Ty, usize>,
    queue: VecDeque<(FnId, Vec<Ty>, FnId, usize)>,
    out: Vec<Option<Function>>,
    /// The function being made and the place in it that needs an instance,
    /// and the first place that needed each one, with how many instances led
    /// there.
    site: Option<(FnId, Span)>,
    origins: HashMap<FnId, (FnId, Span, usize)>,
    /// How many instances may lead to one before `growth` is asked.
    longest: usize,
    /// The first function whose type arguments passed the bound, or that a
    /// long line in which they grow led to, with them and the place that
    /// gives them. Nothing more is made after it.
    runaway: Option<Runaway>,
    /// The calls of `reflect.convert`, from and to which type, checked once
    /// every instance is known.
    conversions: Vec<(crate::source::Span, Ty, Ty)>,
    /// The first place of the function being made that keeps a vector of
    /// the widest width where it may not be, with its type and the vector's;
    /// those of every function; and which types keep one.
    held: Option<(Span, Ty, Ty)>,
    widest: Vec<(Span, Ty, Ty)>,
    holds: HashMap<Ty, Option<Ty>>,
    /// The width `Vector[T]` and `Mask[T]` take in the code being made
    /// (18.11): the level's widest, or 256 bits in a clone for a version;
    /// as types to put in their place.
    widths: [HashMap<Ty, Ty>; 2],
    vectors: bool,
    level: usize,
    /// Whether a function that uses `Vector[T]` gets a clone of 256 bits
    /// for its version, as x64 below `x86-64-v3` has; which functions use
    /// one; which types hold one; and the clone of each instance.
    clones: bool,
    uses: HashMap<FnId, bool>,
    mentions: HashMap<Ty, bool>,
    clone_of: HashMap<FnId, FnId>,
    /// The `Encode` or `Decode` written for a union, by trait, union and
    /// the format's type.
    unions: HashMap<(TraitId, Ty, Vec<Ty>), FnId>,
    /// The functions written here whose calls are still to resolve.
    made: Vec<(Function, FnId)>,
    /// The functions of `simd::FLOAT_FORMS` and `UNSEEN` by name.
    named: HashMap<&'a str, FnId>,
}

impl<'a> Mono<'a> {
    /// The first type given to `id` that is not `Send` or `Share` where its
    /// body needs it, with the parameter it is given for.
    fn untaken(&self, id: FnId, args: &[Ty]) -> Option<(Ty, Ty)> {
        let generics = self.functions[id.0 as usize].generics.iter().copied();
        generics.zip(args.iter().copied()).find(|&(param, arg)| {
            self.types
                .param(param)
                .is_some_and(|def| (def.send && !self.types.is_send(arg)) || (def.share && !self.types.is_share(arg)))
        })
    }

    /// Whether `e` is left out with what holds it: what the reflection of a
    /// generic type says of a method that the types given cannot call.
    fn left_out(&mut self, e: &Expr, map: &HashMap<Ty, Ty>) -> bool {
        let ExprKind::Reflect(op @ (ReflectOp::Callable | ReflectOp::Uncallable), _, values) = &e.kind else {
            return false;
        };
        let (_, called) = values.split_last().expect("what is left out");
        let callable = called.iter().all(|function| {
            let ExprKind::FnValue(id, types) = &function.kind else { unreachable!("a function") };
            let types: Vec<Ty> = types.iter().map(|&t| self.ty(t, map)).collect();
            let generics = &self.functions[id.0 as usize].generics;
            let given: HashMap<Ty, Ty> = generics.iter().copied().zip(types).collect();
            generics.iter().all(|&param| self.holds(param, &given, &mut HashSet::new()))
        });
        callable != (*op == ReflectOp::Callable)
    }

    /// The concrete function for `id` applied to `args`, queued on first use.
    fn instance(&mut self, id: FnId, args: Vec<Ty>) -> FnId {
        // `sum`, `sumBy` and `math.dot` of floats add in the order 18.5
        // fixes.
        let name = self.functions[id.0 as usize].name.as_str();
        let form = crate::simd::FLOAT_FORMS.iter().find(|(n, ..)| *n == name).and_then(|&(_, wide, narrow)| match args
            .split_last()
        {
            Some((last, rest)) if *last == Ty::F64 => self.named.get(wide).map(|&form| (form, rest.to_vec())),
            Some((last, rest)) if *last == Ty::F32 => self.named.get(narrow).map(|&form| (form, rest.to_vec())),
            _ => None,
        });
        let (id, args) = form.unwrap_or((id, args));
        if let Some(&instance) = self.instances.get(&(id, args.clone())) {
            return instance;
        }
        let name = &self.functions[id.0 as usize].name;
        assert!(
            !self.unchecked.contains(&id),
            "`{name}` is compiled but its body was not checked: check/reach.rs misses what reaches it"
        );
        if let Some((param, arg)) = self.untaken(id, &args) {
            panic!(
                "`{name}` is compiled with {} for `{}`, which it cannot take: check/needs.rs misses what gives it",
                self.types.display(arg),
                self.types.display(param)
            );
        }
        let instance = FnId(self.out.len() as u32);
        let origin = self.origin();
        if self.runaway.is_none() {
            let long = origin.is_some_and(|(.., before)| before > self.longest);
            let deep = args.iter().any(|&a| self.types.passes_bound(a, 1));
            if long || deep {
                let runaway = Runaway { id, args: args.clone(), site: self.site };
                if deep || self.growth(&runaway).is_some() {
                    self.runaway = Some(runaway);
                    return instance;
                }
                self.longest *= 2;
            }
        }
        self.origins.extend(origin.map(|origin| (instance, origin)));
        let mut function = Function {
            name: name.clone(),
            generics: Vec::new(),
            params: Vec::new(),
            modes: Vec::new(),
            fallible: false,
            locals: Vec::new(),
            result: Ty::UNIT,
            body: Block { stmts: Vec::new(), tail: None, ty: Ty::UNIT },
            moves: Default::default(),
            test: false,
            needs: self.functions[id.0 as usize].needs,
            span: self.functions[id.0 as usize].span,
        };
        if !args.is_empty() {
            let shown: Vec<String> = args.iter().map(|&a| self.types.display(a)).collect();
            function.name = format!("{name}[{}]", shown.join(", "));
        }
        self.out.push(None);
        self.instances.insert((id, args.clone()), instance);
        // A function that uses `Vector[T]`, or is given one, copied with 256
        // bits of it for its version (18.11), right after it.
        if self.clones && (self.uses(id) || args.iter().any(|&arg| self.mentions(arg))) {
            let clone = FnId(self.out.len() as u32);
            self.out.push(None);
            self.clone_of.insert(instance, clone);
            self.origins.extend(origin.map(|origin| (clone, origin)));
            self.queue.push_back((id, args.clone(), clone, 1));
        }
        self.queue.push_back((id, args, instance, 0));
        instance
    }

    /// The instance a direct call goes to: in a clone of 256 bits, the
    /// callee's clone, when it has one, as a version calls versions.
    fn direct(&mut self, id: FnId, args: Vec<Ty>) -> FnId {
        let instance = self.instance(id, args);
        match self.level {
            1 => self.clone_of.get(&instance).copied().unwrap_or(instance),
            _ => instance,
        }
    }

    /// Whether the code of a function, before its type arguments, has a
    /// `Vector[T]` or a `Mask[T]`.
    fn uses(&mut self, id: FnId) -> bool {
        if !self.vectors {
            return false;
        }
        if let Some(&known) = self.uses.get(&id) {
            return known;
        }
        let function = &self.functions[id.0 as usize];
        let types = &*self.types;
        let has = |ty: Ty| types.reaches_widest(ty).is_some();
        let mut found = function.locals.iter().any(|local| has(local.ty)) || has(function.result);
        if !found {
            crate::check::each_expr(&function.body, &mut |e| {
                found |= has(e.ty) || matches!(e.kind, ExprKind::Lanes(ty) if has(ty));
            });
        }
        self.uses.insert(id, found);
        found
    }

    fn ty(&mut self, ty: Ty, map: &HashMap<Ty, Ty>) -> Ty {
        let ty = self.unfixed(ty, map);
        self.fixed(ty)
    }

    /// The type with the type arguments, before `Vector[T]` has a width.
    fn unfixed(&mut self, ty: Ty, map: &HashMap<Ty, Ty>) -> Ty {
        let ty = self.types.subst(ty, map);
        self.types.reveal(ty)
    }

    /// The type with `Vector[T]` and `Mask[T]` of the width of the code
    /// being made (18.11).
    fn fixed(&mut self, ty: Ty) -> Ty {
        match self.vectors && self.mentions(ty) {
            true => self.types.subst(ty, &self.widths[self.level]),
            false => ty,
        }
    }

    /// Whether a type is or has a `Vector[T]` or a `Mask[T]`.
    fn mentions(&mut self, ty: Ty) -> bool {
        let types = &*self.types;
        *self.mentions.entry(ty).or_insert_with(|| types.reaches_widest(ty).is_some())
    }

    fn function(&mut self, f: &mut Function, map: &HashMap<Ty, Ty>) {
        if !f.generics.is_empty() {
            let shown: Vec<String> = f.generics.iter().map(|g| self.types.display(map[g])).collect();
            f.name = format!("{}[{}]", f.name, shown.join(", "));
        }
        // The checker saw what the code writes; here what type arguments make.
        self.held = None;
        let instance = !f.generics.is_empty();
        f.generics.clear();
        for local in &mut f.locals {
            let ty = self.unfixed(local.ty, map);
            // A closure's body holds the closure: where it is made says it.
            if !self.types.is_closure(ty) {
                self.note_held(ty, local.span);
            }
            local.ty = self.fixed(ty);
        }
        f.result = self.ty(f.result, map);
        self.block(&mut f.body, map);
        let held = self.held.take();
        self.widest.extend(held.filter(|_| instance && self.level == 0));
    }

    /// The first place of the function being made that keeps a `Vector[T]`
    /// or a `Mask[T]` where it may not be (18.11).
    fn note_held(&mut self, ty: Ty, span: Span) {
        if !self.vectors || span == Span::default() || self.held.is_some_and(|(at, ..)| at.start <= span.start) {
            return;
        }
        let types = &*self.types;
        if let Some(vector) = *self.holds.entry(ty).or_insert_with(|| types.holds_widest(ty)) {
            self.held = Some((span, ty, vector));
        }
    }

    fn block(&mut self, block: &mut Block, map: &HashMap<Ty, Ty>) {
        block.ty = self.ty(block.ty, map);
        for stmt in &mut block.stmts {
            self.stmt(stmt, map);
        }
        if let Some(tail) = &mut block.tail {
            self.expr(tail, map);
        }
    }

    fn stmt(&mut self, stmt: &mut Stmt, map: &HashMap<Ty, Ty>) {
        match stmt {
            Stmt::Let(_, value)
            | Stmt::Observe(_, value)
            | Stmt::Expr(value)
            | Stmt::Fail(value)
            | Stmt::Return(Some(value)) => self.expr(value, map),
            Stmt::Defer { closure, call, .. } => {
                self.expr(closure, map);
                self.expr(call, map);
            }
            Stmt::Lend { place, .. } => self.place(place, map),
            Stmt::LockSync { handle, .. } => self.expr(handle, map),
            Stmt::ContextSet { value, .. } => self.expr(value, map),
            Stmt::ContextsActivate { activate, .. } => self.expr(activate, map),
            Stmt::CheckLent(_) | Stmt::AwaitChange(..) => {}
            Stmt::Destructure(pattern, value) => {
                self.pattern(pattern, map);
                self.expr(value, map);
            }
            Stmt::Assign { path, value, .. } => {
                self.steps(path, map);
                self.expr(value, map);
            }
            Stmt::AssignSlice { path, bounds, value, .. } => {
                self.steps(path, map);
                for bound in bounds.iter_mut().flatten() {
                    self.expr(bound, map);
                }
                self.expr(value, map);
            }
            Stmt::Loop { condition, body, .. } => {
                if let Some(condition) = condition {
                    self.expr(condition, map);
                }
                self.block(body, map);
            }
            Stmt::ForEach { pattern, source, body } => {
                self.pattern(pattern, map);
                self.expr(source, map);
                self.block(body, map);
            }
            Stmt::ForRange { start, end, body, .. } => {
                self.expr(start, map);
                self.expr(end, map);
                self.block(body, map);
            }
            Stmt::Return(None) | Stmt::Break | Stmt::Continue => {}
        }
    }

    fn steps(&mut self, steps: &mut [PlaceStep], map: &HashMap<Ty, Ty>) {
        for step in steps {
            match step {
                PlaceStep::Index(index) => self.expr(index, map),
                PlaceStep::Entry { key, default } => {
                    self.expr(key, map);
                    self.expr(default, map);
                }
                PlaceStep::Field(_) => {}
            }
        }
    }

    fn place(&mut self, place: &mut Place, map: &HashMap<Ty, Ty>) {
        self.steps(&mut place.path, map);
    }

    fn exprs(&mut self, exprs: &mut [Expr], map: &HashMap<Ty, Ty>) {
        for e in exprs {
            self.expr(e, map);
        }
    }

    fn expr(&mut self, e: &mut Expr, map: &HashMap<Ty, Ty>) {
        let ty = self.unfixed(e.ty, map);
        if !matches!(e.kind, ExprKind::Local(_)) || !self.types.is_closure(ty) {
            self.note_held(ty, e.span);
        }
        e.ty = self.fixed(ty);
        if let ExprKind::Reflect(
            op @ (ReflectOp::Callable | ReflectOp::Uncallable | ReflectOp::Displayed),
            ty,
            values,
        ) = &mut e.kind
        {
            let ty = self.ty(*ty, map);
            let last = values.pop().expect("two values or more");
            if *op != ReflectOp::Displayed || !self.displays(ty, &mut HashSet::new()) {
                *e = last;
                return self.expr(e, map);
            }
            *op = ReflectOp::Describe;
        }
        if let ExprKind::Reflect(ReflectOp::Implemented, ty, values) = &mut e.kind {
            let ty = self.ty(*ty, map);
            let other = values.pop().expect("two values");
            let call = values.pop().expect("two values");
            let ExprKind::Call(Callee::Trait(trait_id, _), ..) = call.kind else { unreachable!("a trait's method") };
            *e = if self.implements(trait_id, ty, &[], &mut HashSet::new()) { call } else { other };
            return self.expr(e, map);
        }
        if let ExprKind::Reflect(
            op @ (ReflectOp::Same | ReflectOp::Unseen | ReflectOp::Part | ReflectOp::Broken),
            ty,
            values,
        ) = &mut e.kind
        {
            let (op, ty) = (*op, self.ty(*ty, map));
            let mut values = std::mem::take(values);
            self.exprs(&mut values, map);
            self.at(e.span);
            let last = values.pop().expect("a value");
            *e = match op {
                ReflectOp::Same if self.types.is_equatable(ty) => {
                    let left = values.pop().expect("two values");
                    let equal = ExprKind::Binary(crate::ast::BinOp::Eq, Box::new(left), Box::new(last));
                    let equal = Expr { kind: equal, ty: Ty::BOOL, span: e.span };
                    Expr { kind: ExprKind::Variant(SOME, vec![(0, equal)]), ty: e.ty, span: e.span }
                }
                ReflectOp::Same => Expr { kind: ExprKind::Variant(NONE, Vec::new()), ty: e.ty, span: e.span },
                ReflectOp::Part => self.part(last, ty, e.ty),
                ReflectOp::Broken => self.broken(last, ty, e.ty),
                _ => self.unseen(last, ty, e.ty),
            };
            return;
        }
        match &mut e.kind {
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Char(_)
            | ExprKind::Bool(_)
            | ExprKind::Str(_)
            | ExprKind::Bytes(_)
            | ExprKind::Unit
            | ExprKind::Local(_)
            | ExprKind::ExternFn(_)
            | ExprKind::ContextRead(..)
            | ExprKind::Error => {}
            ExprKind::Layout(ty, _) | ExprKind::Lanes(ty) => *ty = self.ty(*ty, map),
            ExprKind::Reflect(op, ty, values) => {
                *ty = self.ty(*ty, map);
                self.exprs(values, map);
                if *op == ReflectOp::Describe {
                    self.at(e.span);
                    self.collect_described(*ty);
                }
            }
            // `Array.join` displays each element, as an interpolation of
            // the array would.
            ExprKind::ArrayOp(crate::hir::ArrayOp::Join, operands) => {
                self.exprs(operands, map);
                self.at(e.span);
                self.collect_display(operands[0].ty);
            }
            ExprKind::Array(items) => {
                items.retain(|item| !self.left_out(item, map));
                self.exprs(items, map);
            }
            ExprKind::Aggregate(items)
            | ExprKind::Set(items)
            | ExprKind::ArrayOp(_, items)
            | ExprKind::StrOp(_, items)
            | ExprKind::Pointer(_, items)
            | ExprKind::TaskOp(_, items)
            | ExprKind::MapOp(_, items) => self.exprs(items, map),
            ExprKind::Record(fields) | ExprKind::Variant(_, fields) => {
                for (_, value) in fields {
                    self.expr(value, map);
                }
            }
            ExprKind::With(base, updates) => {
                self.expr(base, map);
                for (_, value) in updates {
                    self.expr(value, map);
                }
            }
            ExprKind::Field(inner, _)
            | ExprKind::Retype(inner)
            | ExprKind::Widen(inner)
            | ExprKind::RefValue(inner)
            | ExprKind::Fixed(inner)
            | ExprKind::Length(inner)
            | ExprKind::Try(inner)
            | ExprKind::Convert(inner)
            | ExprKind::Unary(_, inner)
            | ExprKind::Spawn(inner)
            | ExprKind::Panic(inner, _) => self.expr(inner, map),
            ExprKind::TestMembers(members) => members.iter_mut().for_each(|(_, member)| self.expr(member, map)),
            ExprKind::Match(scrutinee, arms) => {
                self.expr(scrutinee, map);
                arms.retain(|arm| !arm.guard.as_ref().is_some_and(|guard| self.left_out(guard, map)));
                for arm in arms {
                    self.pattern(&mut arm.pattern, map);
                    if let Some(guard) = &mut arm.guard {
                        self.expr(guard, map);
                    }
                    self.expr(&mut arm.body, map);
                }
            }
            ExprKind::Select(arms, otherwise) => {
                for arm in arms {
                    self.expr(&mut arm.operation, map);
                    if let Some(pattern) = &mut arm.pattern {
                        self.pattern(pattern, map);
                    }
                    self.expr(&mut arm.body, map);
                }
                if let Some(otherwise) = otherwise {
                    self.expr(otherwise, map);
                }
            }
            ExprKind::Index(base, index) | ExprKind::Binary(_, base, index) => {
                self.expr(base, map);
                self.expr(index, map);
            }
            ExprKind::Slice(base, parts) => {
                self.expr(base, map);
                for part in parts.iter_mut().flatten() {
                    self.expr(part, map);
                }
            }
            ExprKind::Loan(place) | ExprKind::CursorNext(place, _) | ExprKind::PlaceValue(place) => {
                self.place(place, map)
            }
            ExprKind::Region(place, parts) | ExprKind::SharedRegion(place, parts) => {
                self.place(place, map);
                for part in parts.iter_mut().flatten() {
                    self.expr(part, map);
                }
            }
            ExprKind::Mutate(_, place, values) => {
                self.place(place, map);
                self.exprs(values, map);
            }
            ExprKind::Map(entries) => {
                for (key, value) in entries {
                    self.expr(key, map);
                    self.expr(value, map);
                }
            }
            ExprKind::Call(callee, type_args, args) => {
                self.exprs(args, map);
                self.at(e.span);
                // A `Vector[T]` among them takes its width in the instance.
                let types: Vec<Ty> = type_args.iter().map(|&t| self.unfixed(t, map)).collect();
                type_args.clear();
                match *callee {
                    Callee::Fn(id) => {
                        if self.functions[id.0 as usize].name == "reflect.convert" {
                            self.conversions.push((e.span, types[1], types[0]));
                        }
                        *callee = Callee::Fn(self.direct(id, types))
                    }
                    Callee::Trait(trait_id, method) => match self.resolve(trait_id, method, &types) {
                        Resolved::Fn(id, types) => *callee = Callee::Fn(self.direct(id, types)),
                        // A built-in value displays itself.
                        Resolved::Display => {
                            let value = args.pop().expect("`display` has a receiver");
                            self.collect_display(value.ty);
                            e.kind = ExprKind::Interpolate(vec![Segment::Value(value)]);
                        }
                        Resolved::Cursor(kind) => {
                            let Some(Expr { kind: ExprKind::Loan(place), .. }) = args.pop() else {
                                unreachable!("`next` borrows its cursor")
                            };
                            e.kind = ExprKind::CursorNext(place, kind);
                        }
                        Resolved::Arithmetic => {
                            let name = self.traits[trait_id.0 as usize].methods[method as usize].clone();
                            e.kind = self.arithmetic(&name, std::mem::take(args), e.ty);
                        }
                        Resolved::Made(instance) => *callee = Callee::Fn(instance),
                    },
                    Callee::Std(_) | Callee::Extern(_) => {}
                }
            }
            ExprKind::FnValue(id, type_args) => {
                let types: Vec<Ty> = type_args.iter().map(|&t| self.unfixed(t, map)).collect();
                type_args.clear();
                self.at(e.span);
                *id = self.instance(*id, types);
            }
            ExprKind::CallValue(callee, args) => {
                self.expr(callee, map);
                self.exprs(args, map);
                self.at(e.span);
                // A closure is called directly; its body borrows the closure.
                if let Some((body, types, _)) = self.types.closure(callee.ty) {
                    let body = self.direct(FnId(body), types);
                    let callee =
                        std::mem::replace(&mut **callee, Expr { kind: ExprKind::Unit, ty: Ty::UNIT, span: e.span });
                    let (ty, span) = (callee.ty, callee.span);
                    let place = Place::of(callee).expect("the checker calls closures through places");
                    let mut values = vec![Expr { kind: ExprKind::Loan(place), ty, span }];
                    values.append(args);
                    e.kind = ExprKind::Call(Callee::Fn(body), Vec::new(), values);
                }
            }
            ExprKind::Callback(inner, target) => {
                self.expr(inner, map);
                self.at(e.span);
                *target = match &inner.kind {
                    ExprKind::FnValue(id, _) => *id,
                    _ => {
                        let (id, types, _) = self.types.closure(inner.ty).expect("a function or a closure");
                        self.instance(FnId(id), types)
                    }
                };
            }
            ExprKind::Erase(closure, body) => {
                self.expr(closure, map);
                self.at(e.span);
                let (id, types, _) = self.types.closure(closure.ty).expect("only a closure is erased");
                *body = self.instance(FnId(id), types);
            }
            ExprKind::If(condition, then, otherwise) => {
                self.expr(condition, map);
                self.block(then, map);
                if let Some(otherwise) = otherwise {
                    self.expr(otherwise, map);
                }
            }
            ExprKind::Block(block) | ExprKind::Arguments(block) | ExprKind::Template(block, _) => {
                self.block(block, map)
            }
            ExprKind::Recover(block, caught) => {
                self.block(block, map);
                self.expr(caught, map);
            }
            ExprKind::Within(limit, block, failure) => {
                self.expr(limit, map);
                self.block(block, map);
                if let Some(failure) = failure {
                    self.expr(failure, map);
                }
            }
            ExprKind::Interpolate(segments) => {
                for segment in segments {
                    if let Segment::Value(value) = segment {
                        self.expr(value, map);
                        self.at(value.span);
                        self.collect_display(value.ty);
                    }
                }
            }
            ExprKind::Assert { condition, parts, detail, .. } => {
                self.expr(condition, map);
                self.exprs(parts, map);
                if let Some(detail) = detail {
                    self.expr(detail, map);
                }
            }
        }
    }

    /// The function and type arguments of a trait method for a concrete
    /// `Self` (the first of `types`); `Display` for the intrinsic `Display` of
    /// built-in values and standard errors. The checker guarantees an implementation exists.
    fn resolve(&mut self, trait_id: TraitId, method: u32, types: &[Ty]) -> Resolved {
        let self_ty = types[0];
        let count = self.traits[trait_id.0 as usize].param_count;
        let (trait_args, own) = types[1..].split_at(count);
        if trait_id == DISPLAY && !matches!(self.types.kind(self_ty), TyKind::Adt(_)) {
            return Resolved::Display;
        }
        let intrinsic = matches!(self.types.kind(self_ty), TyKind::Int(_) | TyKind::Float(_))
            || self.types.shown.get(&self_ty) == Some(&crate::types::Shown::Duration);
        if self.traits[trait_id.0 as usize].arithmetic && intrinsic {
            return Resolved::Arithmetic;
        }
        // A union is no `Array[T]` nor any other target an implementation
        // could match: the compiler writes its own.
        if let TyKind::Union(members) = self.types.kind(self_ty).clone() {
            let name = self.traits[trait_id.0 as usize].name.clone();
            if name == "serialization.Encode" || name == "serialization.Decode" {
                return Resolved::Made(self.union_codec(trait_id, self_ty, &members, own));
            }
        }
        if let Some((implementation, map)) = self.implementation(trait_id, self_ty, trait_args) {
            if implementation.intrinsic && method == 0 {
                return Resolved::Cursor(self.types.cursor(self_ty).expect("an intrinsic cursor"));
            }
            return match implementation.methods.get(method as usize).copied().flatten() {
                Some(id) => {
                    let binders = implementation.generics.iter().map(|g| map[g]);
                    Resolved::Fn(id, binders.chain(own.iter().copied()).collect())
                }
                None => {
                    let default = self.traits[trait_id.0 as usize].defaults[method as usize];
                    Resolved::Fn(default.expect("a method without implementation has a default"), types.to_vec())
                }
            };
        }
        // The standard library's error enums display intrinsically too.
        if trait_id == DISPLAY {
            return Resolved::Display;
        }
        panic!("no implementation of trait {} for {}", trait_id.0, self.types.display(self_ty));
    }

    /// A call of a function of `UNSEEN` with `types`, already concrete.
    fn helper(&mut self, name: &str, types: Vec<Ty>, values: Vec<Expr>, result: Ty) -> Expr {
        let callee = Callee::Fn(self.direct(self.named[name], types));
        let span = values[0].span;
        Expr { kind: ExprKind::Call(callee, Vec::new(), values), ty: result, span }
    }

    /// `value` as a `reflect.Value`, the type `result`.
    fn part(&mut self, value: Expr, ty: Ty, result: Ty) -> Expr {
        let reflect = self.reflect();
        let name = match self.implements(reflect, ty, &[], &mut HashSet::new()) {
            true => "reflect.kept",
            false => "reflect.asItIs",
        };
        self.helper(name, vec![ty], vec![value], result)
    }

    /// The rules that `value` breaks, which no `Reflect` of its type tells.
    fn broken(&mut self, value: Expr, ty: Ty, result: Ty) -> Expr {
        let span = value.span;
        let at = self.traits[self.reflect().0 as usize].methods.iter().position(|m| m == RULES).expect("a method");
        let derived = self.unreflected(ty).map(|found| (found, at));
        let asked = derived.or_else(|| self.left_unreflected(ty).map(|found| (found, 0)));
        let asked = asked.and_then(|((found, map), at)| {
            let types: Vec<Ty> = found.generics.iter().map(|g| map[g]).collect();
            found.methods[at].map(|id| (id, types))
        });
        let kind = match asked.filter(|(id, types)| self.untaken(*id, types).is_none()) {
            Some((id, types)) => ExprKind::Call(Callee::Fn(self.direct(id, types)), Vec::new(), vec![value]),
            None => ExprKind::Array(Vec::new()),
        };
        Expr { kind, ty: result, span }
    }

    /// The `Reflect` derived for a generic type, where `ty` lacks it for the
    /// types given to it alone.
    fn unreflected(&mut self, ty: Ty) -> Option<(&'a ImplInfo, HashMap<Ty, Ty>)> {
        let reflect = self.reflect();
        let lacks =
            matches!(self.types.kind(ty), TyKind::Adt(_)) && !self.implements(reflect, ty, &[], &mut HashSet::new());
        self.implementation(reflect, ty, &[]).filter(|(found, _)| lacks && found.derived)
    }

    /// What the compiler wrote for the rules of a generic type whose `Reflect`
    /// is the program's, where `ty` lacks it for the types given to it. The
    /// program may have a trait of that name.
    fn left_unreflected(&mut self, ty: Ty) -> Option<(&'a ImplInfo, HashMap<Ty, Ty>)> {
        let reflect = self.reflect();
        if self.implements(reflect, ty, &[], &mut HashSet::new()) {
            return None;
        }
        let named = |at: &usize| self.traits[*at].name == "rules.Unreflected";
        let traits: Vec<usize> = (0..self.traits.len()).filter(named).collect();
        let mut found = traits.into_iter().filter_map(|at| self.implementation(TraitId(at as u32), ty, &[]));
        found.find(|(found, _)| found.derived)
    }

    fn reflect(&self) -> TraitId {
        TraitId(self.traits.iter().position(|t| t.name == "reflect.Reflect").expect("a trait of the library") as u32)
    }

    /// How many optionals and unions a type is, one in another.
    fn layers(&self, ty: Ty) -> i128 {
        match self.types.kind(ty) {
            TyKind::Option(held) => 1 + self.layers(*held),
            TyKind::Union(members) => 1 + members.iter().map(|&m| self.layers(m)).max().unwrap_or(0),
            _ => 0,
        }
    }

    /// The `reflect.Unseen` of `value`, the type `result`: the parts of what
    /// has no `Reflect`, and of what has it, those it does not give. The
    /// methods its `Reflect` writes, as those derived for the program's types,
    /// say what it gives.
    fn unseen(&mut self, value: Expr, ty: Ty, result: Ty) -> Expr {
        let span = value.span;
        let mk = |kind: ExprKind, ty: Ty| Expr { kind, ty, span };
        let reflect = self.reflect();
        let reflects = self.implements(reflect, ty, &[], &mut HashSet::new());
        let gives = |this: &mut Self, name: &str| {
            let method = this.traits[reflect.0 as usize].methods.iter().position(|m| m == name).expect("a method");
            reflects && this.implementation(reflect, ty, &[]).is_some_and(|(found, _)| found.methods[method].is_some())
        };
        let lacks = self.unreflected(ty).is_some();
        let kind = self.types.kind(ty).clone();
        let adt = match &kind {
            TyKind::Adt(id) => Some(self.types.adt(*id).kind.clone()),
            _ => None,
        };
        // The parts of one shape, each by the step a path takes to it, or, of
        // an enum and a union, the parts of each variant.
        let (mut fields, mut variants) = (Vec::new(), Vec::new());
        match (&kind, &adt) {
            // It reads as what it refers to, whose rules and `priv` parts it has.
            // It is `Copy` whatever that is, and no `Value` holds what is not.
            (TyKind::Handle(Handle::Ref, t), _) if self.types.is_copy(*t) => {
                return self.helper("reflect.unseenRef", vec![*t], vec![value], result);
            }
            (_, None) if reflects => {}
            (TyKind::Array(t), _) => return self.helper("reflect.unseenArray", vec![*t], vec![value], result),
            (TyKind::Deque(t), _) => return self.helper("reflect.unseenDeque", vec![*t], vec![value], result),
            (TyKind::Set(t), _) => return self.helper("reflect.unseenSet", vec![*t], vec![value], result),
            (TyKind::Map(k, v), _) => return self.helper("reflect.unseenMap", vec![*k, *v], vec![value], result),
            (TyKind::Option(t), _) => {
                let values = vec![value, mk(ExprKind::Int(self.layers(ty)), Ty::INT)];
                return self.helper("reflect.unseenOption", vec![*t], values, result);
            }
            (TyKind::Result(t, e), _) => return self.helper("reflect.unseenResult", vec![*t, *e], vec![value], result),
            (TyKind::Tuple(types), _) => {
                fields = types.iter().enumerate().map(|(at, &t)| (at as u32, format!("[{at}]"), t)).collect();
            }
            (TyKind::Union(members), _) => {
                variants = members.iter().map(|&m| (self.types.display(m), vec![(String::new(), m)])).collect();
            }
            // What a type that is not `Equatable` keeps from its own `Reflect`,
            // as a handle, is nobody's to compare. One that lacks the derived
            // one keeps nothing.
            (_, Some(AdtKind::Record(declared))) => {
                let given = gives(self, "reflectFields");
                if given || lacks || self.types.is_equatable(ty) {
                    let left = declared.iter().enumerate().filter(|(_, f)| !given || f.private);
                    fields = left.map(|(at, f)| (at as u32, f.name.clone(), f.ty)).collect();
                }
            }
            (_, Some(AdtKind::Newtype(inner)))
                if !gives(self, "reflectUnderlying") && (lacks || self.types.is_equatable(ty)) =>
            {
                fields = vec![(0, String::new(), *inner)];
            }
            (_, Some(AdtKind::Enum(declared)))
                if !gives(self, "reflectVariant") && (lacks || self.types.is_equatable(ty)) =>
            {
                variants = declared.iter().map(|v| (v.name.clone(), v.payload.steps())).collect();
            }
            _ => {}
        }
        let made = &self.functions[self.named["reflect.unseenParts"].0 as usize];
        let types: Vec<Ty> = made.params.iter().map(|p| made.locals[p.0 as usize].ty).collect();
        let [text, texts, parts] = types[..] else { unreachable!("`unseenParts` takes a name, steps and parts") };
        let TyKind::Array(part) = *self.types.kind(parts) else { unreachable!("the parts are an array") };
        let of = |this: &mut Self, name: String, steps: Vec<String>, held: Vec<Expr>| {
            let layers = this.layers(ty);
            let steps = steps.into_iter().map(|step| mk(ExprKind::Str(step), text)).collect();
            let mut given = vec![
                mk(ExprKind::Str(name), text),
                mk(ExprKind::Array(steps), texts),
                mk(ExprKind::Array(held), parts),
            ];
            let function = if layers == 0 { "reflect.unseenParts" } else { "reflect.unseenLayers" };
            if layers != 0 {
                given.push(mk(ExprKind::Int(layers), Ty::INT));
            }
            this.helper(function, Vec::new(), given, result)
        };
        if fields.is_empty() && variants.is_empty() {
            return of(self, String::new(), Vec::new(), Vec::new());
        }
        // A function of the type's own, which reads the value more than once.
        let mut locals = vec![Local { name: "self".into(), ty, mutable: false, lent: false, span }];
        let own = || Box::new(mk(ExprKind::Local(LocalId(0)), ty));
        let body = if variants.is_empty() {
            let newtype = matches!(adt, Some(AdtKind::Newtype(_)));
            let (mut steps, mut held) = (Vec::new(), Vec::new());
            for (at, step, ty) in fields {
                let read = if newtype { ExprKind::Retype(own()) } else { ExprKind::Field(own(), at) };
                steps.push(step);
                held.push(self.part(mk(read, ty), ty, part));
            }
            of(self, String::new(), steps, held)
        } else {
            let mut arms = Vec::new();
            for (at, (name, types)) in variants.into_iter().enumerate() {
                let (mut patterns, mut steps, mut held) = (Vec::new(), Vec::new(), Vec::new());
                for (step, ty) in types {
                    let local = LocalId(locals.len() as u32);
                    locals.push(Local { name: "part".into(), ty, mutable: false, lent: false, span });
                    patterns.push(Pattern { kind: PatKind::Binding(local), ty, span });
                    steps.push(step);
                    held.push(self.part(mk(ExprKind::Local(local), ty), ty, part));
                }
                arms.push(Arm {
                    pattern: Pattern { kind: PatKind::Variant(at as u32, patterns), ty, span },
                    guard: None,
                    body: of(self, name, steps, held),
                });
            }
            mk(ExprKind::Match(own(), arms), result)
        };
        let instance = FnId(self.out.len() as u32);
        self.out.push(Some(Function {
            name: format!("what reflection does not see of {}", self.types.display(ty)),
            generics: Vec::new(),
            params: vec![LocalId(0)],
            modes: vec![crate::ast::Mode::Ref],
            locals,
            result,
            fallible: false,
            body: Block { stmts: Vec::new(), tail: Some(Box::new(body)), ty: result },
            moves: Default::default(),
            test: false,
            needs: 0,
            span,
        }));
        mk(ExprKind::Call(Callee::Fn(instance), Vec::new(), vec![value]), result)
    }

    /// A union's `Encode`, which writes the member it holds, or its
    /// `Decode`, which reads the first member that reads the value, in the
    /// order the union writes them (standard library 14.6), for the format
    /// of type `own[0]`.
    fn union_codec(&mut self, trait_id: TraitId, union: Ty, members: &[Ty], own: &[Ty]) -> FnId {
        let key = (trait_id, union, own.to_vec());
        if let Some(&made) = self.unions.get(&key) {
            return made;
        }
        let instance = FnId(self.out.len() as u32);
        self.out.push(None);
        self.unions.insert(key, instance);
        let format = own[0];
        let span = Span::default();
        let mk = |kind: ExprKind, ty: Ty| Expr { kind, ty, span };
        let mut locals: Vec<Local> = Vec::new();
        let mut local = |name: &str, ty: Ty| {
            locals.push(Local { name: name.into(), ty, mutable: false, lent: false, span });
            LocalId(locals.len() as u32 - 1)
        };
        let shown = self.types.display(union);
        let function = if self.traits[trait_id.0 as usize].name == "serialization.Encode" {
            // `match self { member => member.encode(out) }`
            let (value, out) = (local("self", union), local("out", format));
            let arms = members
                .iter()
                .enumerate()
                .map(|(index, &member)| {
                    let held = local("member", member);
                    let args = vec![mk(ExprKind::Local(held), member), mk(ExprKind::Local(out), format)];
                    Arm {
                        pattern: Pattern {
                            kind: PatKind::Variant(
                                index as u32,
                                vec![Pattern { kind: PatKind::Binding(held), ty: member, span }],
                            ),
                            ty: union,
                            span,
                        },
                        guard: None,
                        body: mk(ExprKind::Call(Callee::Trait(trait_id, 0), vec![member, format], args), Ty::UNIT),
                    }
                })
                .collect();
            let tail = mk(ExprKind::Match(Box::new(mk(ExprKind::Local(value), union)), arms), Ty::UNIT);
            Function {
                name: format!("Encode for {shown}"),
                generics: Vec::new(),
                params: vec![value, out],
                modes: vec![crate::ast::Mode::Ref, crate::ast::Mode::Value],
                locals,
                result: Ty::UNIT,
                fallible: false,
                body: Block { stmts: Vec::new(), tail: Some(Box::new(tail)), ty: Ty::UNIT },
                moves: Default::default(),
                test: false,
                needs: 0,
                span,
            }
        } else {
            // `let attempt = unionAttempt(input, first)?`, then for each member
            // `let (read, attempt) = unionMember[T](input, attempt)` and
            // `match read { some(value) => return value }`, and at the end
            // `fail unionFailure(input, attempt, "...")`.
            let helper = |name: &str| {
                let full = format!("serialization.{name}");
                FnId(self.functions.iter().position(|f| f.name == full).expect("a helper of std.serialization") as u32)
            };
            let (attempt_fn, member_fn, failure_fn) =
                (helper("unionAttempt"), helper("unionMember"), helper("unionFailure"));
            let result_of = |this: &mut Self, id: FnId, types: Vec<Ty>| {
                let f = &this.functions[id.0 as usize];
                let map: HashMap<Ty, Ty> = f.generics.iter().copied().zip(types).collect();
                this.ty(f.result, &map)
            };
            let attempt_result = result_of(self, attempt_fn, vec![format]);
            let TyKind::Result(attempt_ty, error) = *self.types.kind(attempt_result) else {
                unreachable!("`unionAttempt` can fail")
            };
            let event = self.functions[attempt_fn.0 as usize].locals[1].ty;
            let (input, first) = (local("input", format), local("first", event));
            let mut attempt = local("attempt", attempt_ty);
            // The members that read the fewest values first: floats, which
            // read integers too, `String`, and a format's `Value`, which
            // reads anything, last; the others by their names, as the union
            // orders them.
            let mut tried: Vec<(usize, Ty)> = members.iter().copied().enumerate().collect();
            tried.sort_by_key(|&(index, member)| {
                let rank = match self.types.kind(member) {
                    TyKind::Float(_) => 1,
                    TyKind::String => 2,
                    _ if matches!(
                        self.types.display(member).as_str(),
                        "json.Value"
                            | "yaml.Value"
                            | "toml.Value"
                            | "messagepack.Value"
                            | "cbor.Value"
                            | "reflect.Value"
                    ) =>
                    {
                        3
                    }
                    _ => 0,
                };
                (rank, index)
            });
            let call = mk(
                ExprKind::Call(
                    Callee::Fn(attempt_fn),
                    vec![format],
                    vec![mk(ExprKind::Local(input), format), mk(ExprKind::Local(first), event)],
                ),
                attempt_result,
            );
            let mut stmts = vec![Stmt::Let(attempt, mk(ExprKind::Try(Box::new(call)), attempt_ty))];
            for (index, member) in tried {
                let pair = result_of(self, member_fn, vec![member, format]);
                let TyKind::Tuple(items) = self.types.kind(pair).clone() else { unreachable!("a pair") };
                let (read, next) = (local("read", items[0]), local("attempt", attempt_ty));
                let call = mk(
                    ExprKind::Call(
                        Callee::Fn(member_fn),
                        vec![member, format],
                        vec![mk(ExprKind::Local(input), format), mk(ExprKind::Local(attempt), attempt_ty)],
                    ),
                    pair,
                );
                let binding = |local: LocalId, ty: Ty| Pattern { kind: PatKind::Binding(local), ty, span };
                let pattern = Pattern {
                    kind: PatKind::Fields(vec![binding(read, items[0]), binding(next, attempt_ty)]),
                    ty: pair,
                    span,
                };
                stmts.push(Stmt::Destructure(pattern, call));
                let value = local("value", member);
                let found = mk(ExprKind::Variant(index as u32, vec![(0, mk(ExprKind::Local(value), member))]), union);
                let returned = Block { stmts: vec![Stmt::Return(Some(found))], tail: None, ty: Ty::NEVER };
                let arms = vec![
                    Arm {
                        pattern: Pattern {
                            kind: PatKind::Variant(SOME, vec![binding(value, member)]),
                            ty: items[0],
                            span,
                        },
                        guard: None,
                        body: mk(ExprKind::Block(returned), Ty::NEVER),
                    },
                    Arm {
                        pattern: Pattern { kind: PatKind::Wildcard, ty: items[0], span },
                        guard: None,
                        body: mk(ExprKind::Unit, Ty::UNIT),
                    },
                ];
                stmts.push(Stmt::Expr(mk(
                    ExprKind::Match(Box::new(mk(ExprKind::Local(read), items[0])), arms),
                    Ty::UNIT,
                )));
                attempt = next;
            }
            let names: Vec<String> = members.iter().map(|&m| format!("`{}`", self.types.display(m))).collect();
            let expected = match names.split_last() {
                Some((last, rest)) if !rest.is_empty() => format!("{} or {last}", rest.join(", ")),
                _ => names.join(""),
            };
            let failure = mk(
                ExprKind::Call(
                    Callee::Fn(failure_fn),
                    vec![format],
                    vec![
                        mk(ExprKind::Local(input), format),
                        mk(ExprKind::Local(attempt), attempt_ty),
                        mk(ExprKind::Str(expected), Ty::STRING),
                    ],
                ),
                error,
            );
            stmts.push(Stmt::Fail(failure));
            Function {
                name: format!("Decode for {shown}"),
                generics: Vec::new(),
                params: vec![input, first],
                modes: vec![crate::ast::Mode::Ref, crate::ast::Mode::Value],
                locals,
                result: self.types.intern(TyKind::Result(union, error)),
                fallible: true,
                body: Block { stmts, tail: None, ty: Ty::NEVER },
                moves: Default::default(),
                test: false,
                needs: 0,
                span,
            }
        };
        self.origins.extend(self.origin().map(|origin| (instance, origin)));
        self.made.push((function, instance));
        instance
    }

    /// A method of `Additive` or `Number` of a number or a duration, as the
    /// expression the compiler computes it with (18.10).
    fn arithmetic(&mut self, name: &str, mut args: Vec<Expr>, ty: Ty) -> ExprKind {
        let float = matches!(self.types.kind(ty), TyKind::Float(_));
        let mut operator = |op: BinOp| {
            let right = args.pop().expect("two operands");
            let left = args.pop().expect("two operands");
            ExprKind::Binary(op, Box::new(left), Box::new(right))
        };
        match name {
            "zero" | "one" if float => ExprKind::Float(if name == "zero" { 0.0 } else { 1.0 }),
            "zero" => ExprKind::Int(0),
            "one" => ExprKind::Int(1),
            "plus" => operator(BinOp::Add),
            "minus" => operator(BinOp::Sub),
            "times" => operator(BinOp::Mul),
            "dividedBy" => operator(BinOp::Div),
            "fromInt" => {
                let value = args.pop().expect("a value");
                match (float, &value.kind) {
                    (true, _) => ExprKind::Convert(Box::new(value)),
                    // A literal that fits is the number itself.
                    (false, ExprKind::Int(n)) if self.types.as_int(ty).is_some_and(|int| int.holds(*n)) => {
                        ExprKind::Int(*n)
                    }
                    (false, _) => ExprKind::Call(
                        Callee::Std(crate::hir::StdFn::Number(crate::numbers::NumOp::FromInt)),
                        Vec::new(),
                        vec![value],
                    ),
                }
            }
            _ => unreachable!("`{name}` is not of the arithmetic"),
        }
    }

    /// Makes the instances the queue asks for, until none is left.
    fn drain(&mut self) {
        while self.runaway.is_none() {
            let next = match self.queue.len() > MANY_WAITING {
                true => self.queue.pop_back(),
                false => self.queue.pop_front(),
            };
            if let Some((id, args, instance, level)) = next {
                let generic = &self.functions[id.0 as usize];
                let map: HashMap<Ty, Ty> = generic.generics.iter().copied().zip(args).collect();
                let mut function = generic.clone();
                self.level = level;
                self.site = Some((instance, function.span));
                self.function(&mut function, &map);
                self.level = 0;
                self.out[instance.0 as usize] = Some(function);
            } else if let Some((mut function, instance)) = self.made.pop() {
                self.site = Some((instance, function.span));
                self.function(&mut function, &HashMap::new());
                self.out[instance.0 as usize] = Some(function);
            } else {
                break;
            }
        }
        self.site = None;
    }

    /// The function being made and its place, for what it needs there, with
    /// how many instances led to it.
    fn origin(&self) -> Option<(FnId, Span, usize)> {
        let (caller, span) = self.site?;
        Some((caller, span, self.origins.get(&caller).map_or(0, |origin| origin.2) + 1))
    }

    /// Notes the place of the function being made that needs what follows.
    fn at(&mut self, span: Span) {
        if let Some((_, at)) = &mut self.site {
            *at = span;
        }
    }

    /// Where the type arguments that passed the bound grow, and what
    /// `E1112` says of them. None where no function on the way was given more
    /// than the time before.
    fn growth(&self, runaway: &Runaway) -> Option<(Option<Span>, String)> {
        let mut made: HashMap<FnId, (FnId, &[Ty])> =
            self.instances.iter().map(|((id, args), &instance)| (instance, (*id, args.as_slice()))).collect();
        for (instance, &clone) in &self.clone_of {
            made.insert(clone, made[instance]);
        }
        // From the function that passed it back to the first: each with its
        // type arguments and the place that calls it.
        let mut chain = vec![(runaway.id, runaway.args.as_slice(), runaway.site.map(|(_, span)| span))];
        let mut from = runaway.site.map(|(caller, _)| caller);
        while let Some(caller) = from {
            let site = self.origins.get(&caller);
            // One the compiler wrote for a union is not among them.
            if let Some(&(id, args)) = made.get(&caller) {
                chain.push((id, args, site.map(|&(_, span, _)| span)));
            }
            from = site.map(|&(caller, ..)| caller);
        }
        chain.reverse();
        let parts = |args: &[Ty]| args.iter().map(|&arg| self.types.measure(arg).parts as u64).sum::<u64>();
        let name = |id: FnId| self.functions[id.0 as usize].name.as_str();
        // The first turn that gives a function more than it had: of the one
        // that passed the bound, or of the nearest that called it, as what
        // grows may give still more to another.
        let mut turns: HashMap<FnId, Vec<usize>> = HashMap::new();
        for (at, call) in chain.iter().enumerate() {
            turns.entry(call.0).or_default().push(at);
        }
        let grows = |turn: &&[usize]| parts(chain[turn[0]].1) < parts(chain[turn[1]].1);
        let turn =
            chain.iter().rev().find_map(|call| turns.remove(&call.0)?.windows(2).find(grows).map(<[usize]>::to_vec))?;
        // In it, a call that takes a closure and the closure's own call add
        // to the arguments and take off again. The one that makes them grow
        // comes after the last with the fewest.
        let least = (turn[0]..turn[1]).rev().min_by_key(|&at| parts(chain[at].1)).expect("a turn has a call");
        let (id, larger, span) = chain[least + 1];
        let before = (0..=least).rev().find(|&at| chain[at].0 == id).map_or(chain[least].1, |at| chain[at].1);
        let shown = |args: &[Ty]| {
            let text = args.iter().map(|&arg| self.types.display(arg)).collect::<Vec<_>>().join(", ");
            match text.char_indices().nth(80) {
                Some((end, _)) => format!("{}…", &text[..end]),
                None => text,
            }
        };
        let message = format!(
            "`{}` is instantiated with ever larger type arguments, `{}` after `{}`: each is another function, and \
             they would never end. Call it with the type arguments it was given, or give it an enum for what grows, \
             as `enum Tree[T] {{ Leaf(T), Pair(Array[Tree[T]]) }}`",
            name(id),
            shown(larger),
            shown(before)
        );
        Some((span, message))
    }

    fn mark(&self) -> Mark {
        Mark {
            out: self.out.len(),
            conversions: self.conversions.len(),
            widest: self.widest.len(),
            past_bound: self.types.past_bound.len(),
        }
    }

    /// Whether what was made since `mark` has no error.
    fn sound(&self, mark: &Mark) -> bool {
        self.runaway.is_none()
            && self.widest.len() == mark.widest
            && self.types.past_bound.len() == mark.past_bound
            && self.conversions[mark.conversions..]
                .iter()
                .all(|&(_, from, to)| self.types.converts(from, to, &mut Vec::new()).is_ok())
    }

    /// Forgets what was made since `mark`, when nothing was left to make.
    fn back_to(&mut self, mark: &Mark) {
        let kept = |id: &FnId| (id.0 as usize) < mark.out;
        self.runaway = None;
        self.queue.clear();
        self.made.clear();
        self.out.truncate(mark.out);
        self.conversions.truncate(mark.conversions);
        self.widest.truncate(mark.widest);
        self.types.past_bound.truncate(mark.past_bound);
        self.instances.retain(|_, id| kept(id));
        self.unions.retain(|_, id| kept(id));
        self.display.retain(|_, id| kept(id));
        self.clone_of.retain(|id, _| kept(id));
        self.origins.retain(|id, _| kept(id));
        self.shown_parts.retain(|_, functions| *functions <= mark.out);
    }

    /// The types of what the functions made from `start` on hold and give.
    fn held_since(&self, start: usize) -> Vec<Ty> {
        let made = self.out[start..].iter().flatten();
        made.flat_map(|f| f.locals.iter().map(|l| l.ty).chain([f.result])).collect()
    }

    /// Records the `debug.View.view` of `ty` and of the types inside it, for
    /// those that implement it, where `chain` has the views that led to `ty`.
    fn collect_view(&mut self, view: TraitId, ty: Ty, chain: &[(usize, u32)], views: &mut Views) {
        let known = views.seen.insert(ty, false);
        // One left as it is may have a view by another way.
        if known == Some(false) {
            return;
        }
        if let TyKind::Adt(_) = self.types.kind(ty) {
            for at in self.index.candidates(self.types, view, ty) {
                let implementation = &self.impls[at];
                let mut map = HashMap::new();
                if !self.types.matches(implementation.target, ty, &implementation.generics, &mut map) {
                    continue;
                }
                let parts = self.types.measure(ty).parts;
                if chain.iter().any(|&(before, larger)| before == at && larger <= parts) {
                    views.seen.insert(ty, true);
                } else if implementation.generics.iter().all(|&param| self.holds(param, &map, &mut HashSet::new()))
                    && let Some(id) = implementation.methods.first().copied().flatten()
                {
                    let binders: Vec<Ty> = implementation.generics.iter().map(|g| map[g]).collect();
                    let mark = self.mark();
                    let instance = self.instance(id, binders);
                    self.drain();
                    // The program has no call of it, so nothing in it is an
                    // error of the program: the value is shown as it is.
                    if !self.sound(&mark) {
                        self.back_to(&mark);
                        break;
                    }
                    self.conversions.truncate(mark.conversions);
                    views.found.insert(ty, instance);
                    let chain = chain.iter().copied().chain([(at, parts)]).collect();
                    views.waiting.push_back((self.held_since(mark.out), chain));
                }
                break;
            }
        }
        if known.is_some() {
            return;
        }
        // The debugger looks into a newtype that has no view, and into what
        // holds a value by its address, where a text of the program does not.
        let repr = self.types.repr(ty);
        let parts = match *self.types.kind(repr) {
            TyKind::Handle(Handle::Ref | Handle::Mutex | Handle::RwLock | Handle::Atomic, state) => vec![state],
            _ => self.types.shown_parts(repr),
        };
        for part in parts {
            self.collect_view(view, part, chain, views);
        }
    }

    /// `collect_display` for an error that is described: each member of a
    /// union by itself, and by its name one that has no `Display`, which
    /// nothing asks.
    fn collect_described(&mut self, ty: Ty) {
        if let TyKind::Union(members) = self.types.kind(ty).clone() {
            members.into_iter().for_each(|member| self.collect_described(member));
        } else if self.displays(ty, &mut HashSet::new()) {
            self.collect_display(ty);
        }
    }

    /// The implementation of a trait for a type, with what its parameters
    /// are.
    fn implementation(
        &mut self,
        trait_id: TraitId,
        ty: Ty,
        trait_args: &[Ty],
    ) -> Option<(&'a ImplInfo, HashMap<Ty, Ty>)> {
        let impls = self.impls;
        self.index.candidates(self.types, trait_id, ty).into_iter().find_map(|at| {
            let implementation = &impls[at];
            let generics = &implementation.generics;
            let mut map = HashMap::new();
            let matched = self.types.matches(implementation.target, ty, generics, &mut map)
                && implementation
                    .trait_args
                    .iter()
                    .zip(trait_args)
                    .all(|(&p, &a)| self.types.matches(p, a, generics, &mut map));
            matched.then_some((implementation, map))
        })
    }

    /// Whether a type has a `Display`, which the checker does not know of an
    /// error that depends on type parameters. A type seen already shows if
    /// the rest does.
    fn displays(&mut self, ty: Ty, seen: &mut HashSet<Ty>) -> bool {
        if !seen.insert(ty) || self.types.shown.contains_key(&ty) {
            return true;
        }
        let parts = match self.types.kind(ty).clone() {
            TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::Char
            | TyKind::Byte
            | TyKind::Bool
            | TyKind::String
            | TyKind::Never
            | TyKind::Vector(..)
            | TyKind::Mask(..) => return true,
            TyKind::Array(part) | TyKind::Deque(part) | TyKind::Set(part) | TyKind::Option(part) => vec![part],
            TyKind::Map(left, right) | TyKind::Result(left, right) => vec![left, right],
            TyKind::Tuple(parts) | TyKind::Union(parts) => parts,
            TyKind::Adt(id) => {
                if let Some((implementation, map)) = self.implementation(DISPLAY, ty, &[]) {
                    return implementation.generics.iter().all(|&param| self.holds(param, &map, seen));
                }
                let adt = self.types.adt(id);
                match &adt.kind {
                    _ if adt.module.is_some() && adt.secret => return true,
                    AdtKind::Record(fields) if adt.module.is_some() => {
                        fields.iter().filter(|f| !f.secret).map(|f| f.ty).collect()
                    }
                    AdtKind::Enum(variants) => {
                        let parts: Vec<Ty> = variants
                            .iter()
                            .flat_map(|v| match &v.payload {
                                Payload::Record(fields) => fields.iter().filter(|f| !f.secret).map(|f| f.ty).collect(),
                                payload => payload.types(),
                            })
                            .collect();
                        if adt.module.is_none() && !parts.is_empty() {
                            return false;
                        }
                        parts
                    }
                    _ => return false,
                }
            }
            _ => return false,
        };
        parts.into_iter().all(|part| self.displays(part, seen))
    }

    /// Whether what `map` gives a parameter of an implementation has what
    /// its bounds ask.
    fn holds(&mut self, param: Ty, map: &HashMap<Ty, Ty>, seen: &mut HashSet<Ty>) -> bool {
        let actual = map[&param];
        let types = &mut *self.types;
        if let Some(def) = types.param(param) {
            let (copy, equatable, key, send, share) = (def.copy, def.equatable, def.key, def.send, def.share);
            if (copy && !types.is_copy(actual))
                || (equatable && !types.is_equatable(actual))
                || (key && !types.is_key(actual))
                || (send && !types.is_send(actual))
                || (share && !types.is_share(actual))
            {
                return false;
            }
        }
        if let Some(&(protocol, signature)) = self.call_bounds.get(&param) {
            let signature = self.ty(signature, map);
            let (called, mutates, once) = match self.types.closure(actual) {
                Some((_, _, info)) => {
                    let called = TyKind::Fn(info.params, info.result, info.variadic, info.modes, info.is_unsafe);
                    (self.types.intern(called), info.mutates, info.once)
                }
                None => (actual, false, false),
            };
            if called != signature
                || (once && protocol != Protocol::CallOnce)
                || (mutates && protocol == Protocol::Call)
            {
                return false;
            }
        }
        let bounds = self.bounds;
        bounds.get(&param).into_iter().flatten().all(|(trait_id, args)| {
            let args: Vec<Ty> = args.iter().map(|&arg| self.ty(arg, map)).collect();
            self.implements(*trait_id, actual, &args, seen)
        })
    }

    fn implements(&mut self, trait_id: TraitId, ty: Ty, args: &[Ty], seen: &mut HashSet<Ty>) -> bool {
        if trait_id == DISPLAY {
            return self.displays(ty, seen);
        }
        // What the compiler does itself: the arithmetic of a number or a
        // duration, and writing and reading a union by its members.
        let own = matches!(self.types.kind(ty), TyKind::Int(_) | TyKind::Float(_))
            || self.types.shown.get(&ty) == Some(&crate::types::Shown::Duration);
        let asked = &self.traits[trait_id.0 as usize];
        if own && asked.arithmetic {
            return true;
        }
        if let TyKind::Union(members) = self.types.kind(ty)
            && matches!(asked.name.as_str(), "serialization.Encode" | "serialization.Decode")
        {
            let members = members.clone();
            return members.into_iter().all(|member| self.implements(trait_id, member, args, seen));
        }
        self.implementation(trait_id, ty, args)
            .is_some_and(|(found, map)| found.generics.iter().all(|&param| self.holds(param, &map, seen)))
    }

    /// Records the user `Display` of the types a displayed collection holds,
    /// which code generation calls element by element.
    fn collect_display(&mut self, ty: Ty) {
        if matches!(self.types.kind(ty), TyKind::Adt(_)) {
            if self.display.contains_key(&ty) || self.shown_parts.contains_key(&ty) {
                return;
            }
            if let Resolved::Fn(function, types) = self.resolve(DISPLAY, 0, &[ty]) {
                let instance = self.instance(function, types);
                self.display.insert(ty, instance);
                return;
            }
            // A record or an enum without an `impl Display`, which
            // shows its parts with theirs (language 9.4).
            self.shown_parts.insert(ty, self.out.len());
        }
        for part in self.types.shown_parts(ty) {
            self.collect_display(part);
        }
    }

    fn pattern(&mut self, pattern: &mut Pattern, map: &HashMap<Ty, Ty>) {
        pattern.ty = self.ty(pattern.ty, map);
        match &mut pattern.kind {
            PatKind::Wildcard | PatKind::Binding(_) | PatKind::Literal(_) => {}
            PatKind::Fields(items) | PatKind::Variant(_, items) | PatKind::Array { items, .. } | PatKind::Or(items) => {
                for item in items {
                    self.pattern(item, map);
                }
            }
            PatKind::Newtype(inner) | PatKind::Member(inner) => self.pattern(inner, map),
        }
    }
}
