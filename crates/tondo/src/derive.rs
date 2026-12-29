//! Implementations the compiler writes as Tondo source for every record,
//! enum and newtype whose parts allow them, unless the program writes its
//! own: `serialization.Encode` and `serialization.Decode` when the program
//! brings `std.serialization`, as every format does (standard library
//! 14.7), and `reflect.Reflect` when it imports `std.reflect` (14.8). They go into the type's module, and the rest of the
//! compiler checks them like any other source.

use crate::diag::Diagnostics;
use crate::lexer::literal;
use crate::modules::{ModuleSource, PRELUDE, PackageInfo, Places, Seen};
use crate::source::SourceMap;
use crate::stdlib::source;
use crate::{ast, parser};
use std::collections::HashSet;
use std::path::Path;

/// One kind of automatic implementation.
#[derive(Copy, Clone, PartialEq, Eq)]
enum Kind {
    Serialization,
    Reflect,
}

impl Kind {
    /// The standard module whose traits it implements.
    fn module(self) -> &'static str {
        match self {
            Kind::Serialization => "serialization",
            Kind::Reflect => "reflect",
        }
    }

    fn traits(self) -> &'static [&'static str] {
        match self {
            Kind::Serialization => &["Encode", "Decode"],
            Kind::Reflect => &["Reflect"],
        }
    }

    /// Whether a file brings the module: by importing it, or a standard
    /// module that imports it, as `std.http` imports `std.json`, which
    /// imports `std.serialization`.
    fn brought(self, file: &ast::Module) -> bool {
        file.imports.iter().any(|i| source(&i.path).is_some_and(|name| crate::stdlib::brings(name, self.module())))
    }

    /// Whether an intrinsic type with these arguments has the
    /// implementations when its arguments do; `None` for another name.
    fn builtin(self, name: &str, args: &[ast::TypeExpr]) -> Option<bool> {
        Some(match (self, name, args) {
            (Kind::Serialization, name, []) if crate::types::IntTy::from_name(name).is_some() => true,
            (Kind::Serialization, "Byte" | "Float" | "Float64" | "Float32" | "Bool" | "String", []) => true,
            (Kind::Serialization, "Array" | "Option", [_]) => true,
            // Its key is asked by what holds it (`Context::allowed`).
            (Kind::Serialization, "Map", [_, _]) => true,
            (
                Kind::Reflect,
                "Int" | "Int8" | "Int16" | "Int32" | "Int64" | "Int128" | "UInt" | "UInt8" | "UInt16" | "UInt32"
                | "UInt64" | "UInt128" | "Float" | "Float32" | "Float64" | "Bool" | "Char" | "Byte" | "String" | "Unit",
                [],
            ) => true,
            (Kind::Reflect, "Array" | "Option" | "Deque" | "Set" | "Ref", [_]) => true,
            (Kind::Reflect, "Map", [_, _]) => true,
            _ => return None,
        })
    }

    /// Whether a type of a standard module has the implementations.
    fn standard(self, module: &str, name: &str) -> bool {
        match (self, module) {
            // Every error of the standard library, shown as its message.
            (Kind::Reflect, _) if name.ends_with("Error") => true,
            (Kind::Serialization, "json") => matches!(name, "Value" | "Number" | "Raw"),
            (Kind::Serialization, "toml" | "yaml" | "messagepack" | "cbor") => name == "Value",
            (Kind::Serialization, "serialization") => name == "Bytes",
            (Kind::Serialization, "time") => matches!(name, "Duration" | "DateTime" | "ZonedDateTime"),
            (Kind::Serialization, "model") => matches!(name, "Queue" | "Bag"),
            (Kind::Reflect, "reflect") => name == "Value",
            (Kind::Reflect, "json" | "yaml" | "toml") => name == "Value",
            (Kind::Reflect, "url") => name == "Url",
            (Kind::Reflect, "template") => matches!(name, "Html" | "TemplateError"),
            (Kind::Serialization, "template") => name == "Html",
            (Kind::Serialization, "http") => matches!(name, "UploadedFile" | "Saved"),
            (Kind::Reflect | Kind::Serialization, "protobuf") => {
                matches!(name, "Any" | "Empty" | "FieldMask" | "UnknownFields")
            }
            (Kind::Reflect | Kind::Serialization, "math") => matches!(name, "BigInt" | "Decimal"),
            (Kind::Reflect | Kind::Serialization, "uuid") => name == "Uuid",
            (Kind::Reflect, "sync") => matches!(name, "Mutex" | "RwLock" | "Atomic" | "Map" | "Semaphore"),
            (Kind::Reflect, "model") => matches!(name, "Queue" | "Bag"),
            (Kind::Reflect, "sql") => matches!(name, "Database" | "SqlError"),
            (Kind::Reflect, "time") => {
                matches!(name, "Duration" | "DateTime" | "ZonedDateTime" | "Zone" | "Weekday" | "IsoWeek")
            }
            _ => false,
        }
    }
}

/// A record, enum or newtype of the program.
struct Declared {
    module: usize,
    file: usize,
    name: String,
    generics: Vec<String>,
    /// The bounds of each generic parameter, as written: `Number + Ordered`.
    bounds: Vec<String>,
}

/// A `pub` method that reflection can call: it takes `self` or `mut self`
/// and parameters by value whose types, like its result, implement
/// `Reflect`.
struct Method {
    name: String,
    mutating: bool,
    /// The types of its parameters after the receiver, and of its result,
    /// as written.
    params: Vec<String>,
    result: String,
    /// Whether that result can be in a `reflect.Value`, as it is written.
    crosses: bool,
    /// Whether that result is `Copy` for sure.
    copies: bool,
    /// Whether each parameter can be made of a value for sure: of another,
    /// only the checker knows.
    built: bool,
    /// The names of its parameters after the receiver.
    names: Vec<String>,
    /// How many arguments a call must give: those before the defaults.
    required: usize,
    /// Whether its last parameter takes the arguments left, `name: ...T`.
    variadic: bool,
    /// Which parameters are `reflect.Value`, which take an argument as it is.
    values: Vec<bool>,
    /// Whether the program annotates it, and each of its parameters after
    /// the receiver (27.13).
    annotated: bool,
    annotated_params: Vec<bool>,
    /// Its `///` documentation.
    docs: Option<String>,
}

/// A variant as the generator matches it: the pattern that binds its
/// payload to `__part` locals, and the payload's labels with their locals.
struct Arm<'a> {
    variant: &'a str,
    pattern: String,
    parts: Vec<(String, String)>,
    payload: &'a ast::VariantPayload,
}

/// What an arm of a generated `match self` gives, from its variant.
type ArmBody<'a> = &'a dyn Fn(&str, &[(String, String)], &ast::VariantPayload) -> String;

/// The alias a file imports a standard module under, if any.
pub(crate) fn alias_of(file: &ast::Module, module: &str) -> Option<String> {
    file.imports
        .iter()
        .find(|i| matches!(&i.path[..], [s, m] if s.name == "std" && m.name == module))
        .map(|i| i.alias.as_ref().unwrap_or(i.path.last().unwrap()).name.clone())
}

/// Writes the automatic implementations of every kind the program asks for,
/// and those of `serialization` too when `serialized`: a package's types have
/// them in the programs that use it, whether it does or not.
pub fn derive(
    modules: &mut [ModuleSource],
    packages: &[PackageInfo],
    serialized: bool,
    sources: &mut SourceMap,
    diags: &mut Diagnostics,
) {
    // A contract's declarations first: they write and read values, which
    // asks for the implementations below.
    crate::plugins::derive(modules, sources, diags);
    derive_display(modules, sources, diags);
    for kind in [Kind::Serialization, Kind::Reflect] {
        let asked = serialized && kind == Kind::Serialization;
        if asked || modules.iter().any(|m| m.files.iter().any(|(f, _)| kind.brought(f))) {
            derive_kind(kind, modules, packages, sources, diags);
        }
    }
    crate::protobuf::derive(modules, packages, sources, diags);
}

/// Whether a type is `Send` as it is written: made of numbers, texts and
/// collections of them, which any program's are.
fn crosses(ty: &ast::TypeExpr) -> bool {
    match &ty.kind {
        ast::TypeKind::Path { segments, args } => {
            matches!(&segments[..], [name] if Kind::Reflect.builtin(&name.name, args) == Some(true) && name.name != "Ref")
                && args.iter().all(crosses)
        }
        ast::TypeKind::Optional(inner) => crosses(inner),
        ast::TypeKind::Tuple(items) | ast::TypeKind::Union(items) => items.iter().all(crosses),
        ast::TypeKind::Fn { .. } => true,
        _ => false,
    }
}

/// Some code as an argument, where a `fail` alone is a statement.
fn blocked(code: String) -> String {
    if code.starts_with("fail ") { format!("{{\n{code}\n}}") } else { code }
}

/// What a derived reflection names for `Copy` alone, where its other guards
/// name a function that asks more, or a method.
pub(crate) const COPIED: &str = "(copy)";

/// What a written type is, through the aliases that `alias` knows, those of a
/// module: another's is left where it is, as is one that comes back to itself.
fn meant<'t>(
    alias: impl Fn(&str) -> Option<&'t ast::TypeExpr>,
    generics: &[String],
    ty: &'t ast::TypeExpr,
) -> &'t ast::TypeExpr {
    let (mut meant, mut through) = (ty, Vec::new());
    while let ast::TypeKind::Path { segments, args } = &meant.kind
        && let ([name], []) = (&segments[..], &args[..])
        && !generics.contains(&name.name)
        && !through.contains(&&name.name)
        && let Some(target) = alias(&name.name)
    {
        through.push(&name.name);
        meant = target;
    }
    meant
}

/// The modules of a program, for what a type is through the aliases that lead
/// to it, in any file of its module or of one that it imports.
struct Names<'a> {
    modules: &'a [ModuleSource],
    places: Places<'a>,
    /// The implementations of `Encode` and `Decode` that it writes.
    written: &'a [Impl<'a>],
}

/// An `impl` of a trait, by its name, that a file of a module writes.
struct Impl<'a> {
    of: &'static str,
    module: usize,
    file: &'a ast::Module,
    decl: &'a ast::ImplDecl,
    generics: Vec<String>,
}

/// The implementations of these traits of `std.serialization` that the
/// program writes.
fn impls<'a>(modules: &'a [ModuleSource], traits: &[&'static str]) -> Vec<Impl<'a>> {
    let mut found = Vec::new();
    for (module, source) in modules.iter().enumerate().filter(|_| !traits.is_empty()) {
        let seen = Seen::new(source);
        for (file, decl) in source.files.iter().flat_map(|(file, _)| file.items.iter().map(move |item| (file, item))) {
            let ast::Item::Impl(decl) = decl else { continue };
            let ast::TypeKind::Path { segments, .. } = &decl.trait_ref.kind else { continue };
            let named = seen.whole(file, segments);
            let of = traits
                .iter()
                .find(|of| named.as_deref().and_then(|n| n.strip_prefix("std.serialization.")) == Some(of));
            let generics = decl.generics.iter().map(|g| g.name.name.clone()).collect();
            found.extend(of.map(|of| Impl { of, module, file, decl, generics }));
        }
    }
    found
}

/// A type as a file writes it, whose names are those of the file and the type
/// parameters in scope there.
#[derive(Clone, Copy)]
struct Typed<'a> {
    ty: &'a ast::TypeExpr,
    module: usize,
    file: &'a ast::Module,
    generics: &'a [String],
}

impl<'a> Typed<'a> {
    fn optional(self) -> Option<Self> {
        optional(self.ty).map(|ty| Typed { ty, ..self })
    }

    fn single(self) -> Option<&'a str> {
        single(self.ty)
    }
}

impl<'a> Names<'a> {
    /// The module that a file of `module` imports as `alias`, with its path.
    fn import(&self, module: usize, file: &'a ast::Module, alias: &str) -> Option<(Vec<&'a str>, Option<usize>)> {
        let import = file.imports.iter().find(|i| i.alias.as_ref().unwrap_or(i.path.last().unwrap()).name == alias)?;
        let path: Vec<&str> = import.path.iter().map(|i| i.name.as_str()).collect();
        let target = self.places.imported(module, &path);
        Some((path, target))
    }

    /// The alias that a type names, and what it stands for where it is
    /// declared. One of the library is left where it is, as is what the
    /// program may not name.
    fn alias(&self, written: Typed<'a>) -> Option<(&'a ast::AliasDecl, Typed<'a>)> {
        let ast::TypeKind::Path { segments, args } = &written.ty.kind else { return None };
        let (module, name) = match &segments[..] {
            [name] if !written.generics.contains(&name.name) => (written.module, name),
            [module, name] => match self.import(written.module, written.file, &module.name)? {
                (path, Some(target)) if path[0] != "std" => (target, name),
                _ => return None,
            },
            _ => return None,
        };
        let named = |file: &'a ast::Module| {
            file.items.iter().find_map(|item| match item {
                ast::Item::Alias(a) if a.name.name == name.name && (a.public || module == written.module) => Some(a),
                _ => None,
            })
        };
        let (file, alias) =
            self.modules[module].files.iter().find_map(|(file, _)| named(file).map(|alias| (file, alias)))?;
        args.is_empty().then_some((alias, Typed { ty: &alias.target, module, file, generics: &[] }))
    }

    /// Whether an `impl` for `target` may be for `given` too, whose names are
    /// those of where it is: a type parameter of the `impl` takes any type,
    /// or one that `bounded` allows where it has a bound. Each pair is `asked`
    /// once, as an alias that comes back to itself has no end.
    fn covers(
        &self,
        own: &Impl<'a>,
        (target, given): (Typed<'a>, Typed<'a>),
        bounded: &dyn Fn(Typed<'a>) -> bool,
        asked: &std::cell::RefCell<Vec<[*const ast::TypeExpr; 2]>>,
    ) -> bool {
        let pair = [std::ptr::from_ref(target.ty), std::ptr::from_ref(given.ty)];
        if asked.borrow().contains(&pair) {
            return true;
        }
        asked.borrow_mut().push(pair);
        // A bound is asked of the type as it is written: what asks it knows
        // the aliases it has been through, for one that comes back to itself.
        let written = given;
        let (target, given) = (self.meant(target), self.meant(given));
        let parameter = |of: Typed<'a>| of.single().filter(|name| of.generics.iter().any(|g| g == name));
        if let Some(name) = parameter(target) {
            let free = own.decl.generics.iter().any(|g| g.name.name == name && g.bounds.is_empty());
            return free || bounded(written);
        }
        let one = |of: &'a ast::TypeExpr, ty: &'a ast::TypeExpr| {
            self.covers(own, (Typed { ty: of, ..target }, Typed { ty, ..given }), bounded, asked)
        };
        let each = |targets: &'a [ast::TypeExpr], types: &'a [ast::TypeExpr]| {
            targets.len() == types.len() && targets.iter().zip(types).all(|(of, ty)| one(of, ty))
        };
        if let (Some(target), Some(given)) = (target.optional(), given.optional()) {
            return self.covers(own, (target, given), bounded, asked);
        }
        match (&target.ty.kind, &given.ty.kind) {
            (ast::TypeKind::Path { args: targets, .. }, ast::TypeKind::Path { args, .. }) => {
                parameter(given).is_none() && self.named(target) == self.named(given) && each(targets, args)
            }
            (ast::TypeKind::Tuple(targets), ast::TypeKind::Tuple(types)) => each(targets, types),
            (ast::TypeKind::Result { ok: of, err: target }, ast::TypeKind::Result { ok, err }) => {
                one(target, err) && of.as_ref().zip(ok.as_ref()).is_none_or(|(of, ok)| one(of, ok))
            }
            // The checker knows whether two of these are one.
            (ast::TypeKind::Union(_), ast::TypeKind::Union(_))
            | (ast::TypeKind::Fn { .. }, ast::TypeKind::Fn { .. }) => true,
            _ => false,
        }
    }

    /// The module and the name of a type that is no alias: no module for one
    /// that every file names, where `Int64` is `Int` and `Float64`, `Float`.
    fn named(&self, ty: Typed<'a>) -> Option<(Vec<String>, String)> {
        let ast::TypeKind::Path { segments, .. } = &ty.ty.kind else { return None };
        let own = |file: &ast::Module, name: &str| {
            file.items.iter().any(|item| match item {
                ast::Item::Type(t) => t.name.name == name,
                ast::Item::Enum(e) => e.name.name == name,
                _ => false,
            })
        };
        match &segments[..] {
            [name] => {
                let module = &self.modules[ty.module];
                if module.files.iter().any(|(file, _)| own(file, &name.name)) {
                    return Some((module.path.clone(), name.name.clone()));
                }
                let number = crate::types::IntTy::from_name(&name.name).map(|int| format!("{int:?}"));
                let float = || if name.name == "Float64" { "Float".to_string() } else { name.name.clone() };
                Some((Vec::new(), number.unwrap_or_else(float)))
            }
            [module, name] => {
                let (path, target) = self.import(ty.module, ty.file, &module.name)?;
                let whole = || path.iter().map(|part| part.to_string()).collect();
                Some((target.map_or_else(whole, |target| self.modules[target].path.clone()), name.name.clone()))
            }
            _ => None,
        }
    }

    /// What a written type is, through its aliases: the one that what looks at
    /// how a type is written has to look at. One that comes back to itself,
    /// which the checker refuses, is left where it does.
    fn meant(&self, written: Typed<'a>) -> Typed<'a> {
        let (mut meant, mut through) = (written, Vec::new());
        while let Some((alias, target)) = self.alias(meant)
            && !through.contains(&alias.span)
        {
            through.push(alias.span);
            meant = target;
        }
        meant
    }
}

/// The traits that a module implements for its types: each by the module that
/// declares it, as `std.serialization.Encode`, or by its name alone when it is
/// the prelude's, and the type's name. An `impl`, the type and an alias of it
/// may each be in a file of the module's own.
pub(crate) fn implemented(module: &ModuleSource) -> HashSet<(String, String)> {
    let seen = Seen::new(module);
    let items = || module.files.iter().flat_map(|(file, _)| file.items.iter().map(move |item| (file, item)));
    let aliases: std::collections::HashMap<&str, &ast::TypeExpr> = items()
        .filter_map(|(_, item)| match item {
            ast::Item::Alias(a) => Some((a.name.name.as_str(), &a.target)),
            _ => None,
        })
        .collect();
    let alias = |name: &str| aliases.get(name).copied();
    let impls = items().filter_map(|(file, item)| match item {
        ast::Item::Impl(ast::ImplDecl { trait_ref, target, .. }) => match &trait_ref.kind {
            ast::TypeKind::Path { segments, .. } => {
                Some((seen.whole(file, segments)?, single(meant(alias, &[], target))?.to_string()))
            }
            _ => None,
        },
        _ => None,
    });
    impls.collect()
}

/// What an option holds, `T?` or `Option[T]`; not a union with one.
fn optional(ty: &ast::TypeExpr) -> Option<&ast::TypeExpr> {
    match &ty.kind {
        ast::TypeKind::Optional(inner) => Some(inner),
        ast::TypeKind::Path { args, .. } if single(ty) == Some("Option") => args.first(),
        _ => None,
    }
}

/// A number written as a literal: its value without the sign, if it is an
/// integer.
pub(crate) struct Written {
    pub integer: Option<u128>,
    negative: bool,
}

impl Written {
    /// The `Float` of an integer, however it is written, as `0x10`.
    fn whole(&self) -> Option<String> {
        self.integer.map(|value| format!("{}{value}.0", if self.negative { "-" } else { "" }))
    }

    /// Whether it is an integer that one of this type may be.
    fn fits(&self, ty: crate::types::IntTy) -> bool {
        self.integer.is_some_and(|value| value <= if self.negative { ty.min().unsigned_abs() } else { ty.max() })
    }

    /// The integer with its sign, if it is one that an `Int` holds.
    pub fn int(&self) -> Option<i64> {
        let value = i128::try_from(self.integer?).ok()?;
        i64::try_from(if self.negative { -value } else { value }).ok()
    }
}

/// The number that `value` is, unless it is a constant or any other code.
pub(crate) fn written(value: &ast::Expr) -> Option<Written> {
    let (literal, negative) = match &value.kind {
        ast::ExprKind::Unary(ast::UnaryOp::Neg, inner) => (inner.as_ref(), true),
        _ => (value, false),
    };
    match literal.kind {
        ast::ExprKind::Int { value, .. } => Some(Written { integer: Some(value), negative }),
        ast::ExprKind::Float { .. } => Some(Written { integer: None, negative }),
        _ => None,
    }
}

/// The name of a type that is one alone, as `Array` of `Array[Int]`.
fn single(ty: &ast::TypeExpr) -> Option<&str> {
    match &ty.kind {
        ast::TypeKind::Path { segments, .. } if segments.len() == 1 => Some(&segments[0].name),
        _ => None,
    }
}

/// `Display` for each enum whose variants hold nothing, as the name of the
/// variant a value is, unless its module implements `Display` for it
/// (language 19.6): the prelude's, whatever the module calls its own.
pub(crate) fn derive_display(modules: &mut [ModuleSource], sources: &mut SourceMap, diags: &mut Diagnostics) {
    let mut texts: Vec<Vec<String>> = modules.iter().map(|m| vec![String::new(); m.files.len()]).collect();
    for (module_index, module) in modules.iter().enumerate() {
        // Those of the types it shows itself are left out.
        let implemented = implemented(module);
        for (file_index, (file, _)) in module.files.iter().enumerate() {
            for item in &file.items {
                let ast::Item::Enum(e) = item else { continue };
                let plain = e.variants.iter().all(|v| matches!(v.payload, ast::VariantPayload::Unit));
                // A variant written twice is an error of its own (E1505), as
                // a prelude name is (E1005).
                let named: HashSet<&str> = e.variants.iter().map(|v| v.name.name.as_str()).collect();
                let repeated = named.len() != e.variants.len();
                if !plain
                    || repeated
                    || crate::check::reserved_type(&e.name.name)
                    || e.variants.is_empty()
                    || !e.generics.is_empty()
                    || implemented.contains(&("Display".into(), e.name.name.clone()))
                {
                    continue;
                }
                let name = &e.name.name;
                let arms: String =
                    e.variants.iter().map(|v| format!("            {name}.{0} => \"{0}\"\n", v.name.name)).collect();
                texts[module_index][file_index].push_str(&format!(
                    "impl {PRELUDE}.Display for {name} {{\n    fn display(self): String {{\n        match self {{\n{arms}        }}\n    }}\n}}\n"
                ));
            }
        }
    }
    for (module_index, module) in modules.iter_mut().enumerate() {
        for (file_index, (file, _)) in module.files.iter_mut().enumerate() {
            let text = std::mem::take(&mut texts[module_index][file_index]);
            if text.is_empty() {
                continue;
            }
            let name = format!("{}.display.derived.to", module.path.join("."));
            let id = sources.add(Path::new(&name), text);
            sources.set_identity(id, format!("<derived>/{name}"), module.path.join("."));
            let generated = parser::parse_written(sources.file(id), diags);
            file.items.extend(generated.items);
        }
    }
}

fn derive_kind(
    kind: Kind,
    modules: &mut [ModuleSource],
    packages: &[PackageInfo],
    sources: &mut SourceMap,
    diags: &mut Diagnostics,
) {
    let mut declared: Vec<Declared> = Vec::new();
    for (module, source) in modules.iter().enumerate() {
        for (file, (parsed, _)) in source.files.iter().enumerate() {
            for item in &parsed.items {
                let (name, generics) = match item {
                    // C structs cross to C, not to other formats or reflection.
                    ast::Item::Type(t) if t.foreign => continue,
                    // A prelude name is an error of its own (E1005).
                    ast::Item::Type(t) if crate::check::reserved_type(&t.name.name) => continue,
                    ast::Item::Enum(e) if crate::check::reserved_type(&e.name.name) => continue,
                    ast::Item::Type(t) => (&t.name.name, &t.generics),
                    ast::Item::Enum(e) => (&e.name.name, &e.generics),
                    _ => continue,
                };
                let bounds = generics
                    .iter()
                    .map(|g| g.bounds.iter().map(|b| sources.slice(b.span)).collect::<Vec<_>>().join(" + "))
                    .collect();
                let generics = generics.iter().map(|g| g.name.name.clone()).collect();
                declared.push(Declared { module, file, name: name.clone(), generics, bounds });
            }
        }
    }
    let traits: &[&str] = if kind == Kind::Serialization { &["Encode", "Decode"] } else { &[] };
    let written = impls(modules, traits);
    let names = Names { modules, places: Places::new(modules, packages), written: &written };
    let constants = crate::meta::Constants::new(modules, packages, sources);
    let find = |module: usize, name: &str| declared.iter().position(|d| d.module == module && d.name == name);
    // Which types qualify for a trait: all their parts have it, computed as a
    // greatest fixed point so that recursive types qualify.
    let qualify = |of: &'static str| {
        let mut qualifies = vec![true; declared.len()];
        loop {
            let mut changed = false;
            for index in 0..declared.len() {
                if !qualifies[index] {
                    continue;
                }
                let d = &declared[index];
                let file = &modules[d.module].files[d.file].0;
                let context = Context { kind, of, module: d.module, file, generics: &d.generics, names: &names };
                let ok = parts(file, &d.name)
                    .iter()
                    .all(|ty| context.allowed(ty, &|m, n| find(m, n).is_some_and(|i| qualifies[i])))
                    && (kind != Kind::Serialization
                        || fields(file, &d.name).iter().all(|f| {
                            !ignored(f) || f.default.is_some() || names.meant(context.typed(&f.ty)).optional().is_some()
                        }));
                if !ok {
                    qualifies[index] = false;
                    changed = true;
                }
            }
            if !changed {
                return qualifies;
            }
        }
    };
    // By trait: a type may have `Encode` alone, as one that holds a type
    // whose `Encode` the program writes.
    let mut qualified: Vec<Vec<bool>> = kind.traits().iter().map(|of| qualify(of)).collect();
    // Reflection carries a part it cannot look into as it is (`opaqueOf`):
    // every type of the program has it, and those whose parts all have it
    // are complete, which reflection can build from a `Value`.
    let of = kind.traits()[0];
    let complete = qualified[0].clone();
    if kind == Kind::Reflect {
        qualified[0].fill(true);
    }
    let qualifies = &qualified[0];
    let implemented: Vec<HashSet<(String, String)>> = modules.iter().map(implemented).collect();
    // A generic type whose `Reflect` the program writes may have it for some
    // of the types given to it: only the checker knows for which.
    let sure: Vec<bool> = declared
        .iter()
        .zip(&complete)
        .map(|(d, &complete)| {
            let own = || implemented[d.module].contains(&("std.reflect.Reflect".into(), d.name.clone()));
            complete && (d.generics.is_empty() || !own())
        })
        .collect();
    // The methods reflection calls, by declaration, and those it cannot.
    let (methods, unreflected): (Vec<Vec<Method>>, Vec<_>) = declared
        .iter()
        .map(|d| match kind {
            Kind::Serialization => (Vec::new(), Vec::new()),
            Kind::Reflect => {
                let allowed = |ty: Typed, among: &[bool]| {
                    let context =
                        Context { kind, of, module: ty.module, file: ty.file, generics: ty.generics, names: &names };
                    context.allowed(ty.ty, &|m, n| find(m, n).is_some_and(|i| among[i]))
                };
                // Its arguments are built from values, and its result shown.
                let built = |ty: Typed| allowed(ty, &complete);
                let shown = |ty: Typed| allowed(ty, qualifies);
                let sure = |ty: Typed| allowed(ty, &sure);
                callable(d, &names, &built, &shown, &sure, sources)
            }
        })
        .collect();
    let module_name = kind.module();
    let fallback = format!("__{module_name}");
    // The code of every file is made before any is added, as what a name is
    // may be in any of them.
    let mut texts: Vec<Vec<String>> = modules.iter().map(|m| vec![String::new(); m.files.len()]).collect();
    for (module_index, module) in modules.iter().enumerate() {
        for (file_index, (file, _)) in module.files.iter().enumerate() {
            let text = &mut texts[module_index][file_index];
            let alias = alias_of(file, module_name).unwrap_or_else(|| fallback.clone());
            for (index, d) in declared.iter().enumerate() {
                if d.module != module_index || d.file != file_index || !qualified.iter().any(|of| of[index]) {
                    continue;
                }
                let implemented = |name: &str| implemented[module_index].contains(&(name.into(), d.name.clone()));
                let item = file.items.iter().find(|item| match item {
                    ast::Item::Type(t) => t.name.name == d.name,
                    ast::Item::Enum(e) => e.name.name == d.name,
                    _ => false,
                });
                let Some(item) = item else { continue };
                let noted = NOTED.iter().filter_map(|&format| Some((format, alias_of(file, format)?))).collect();
                let displayed = implemented("Display");
                let validate = alias_of(file, "validate");
                let ruled = implemented("std.validate.Rules");
                let context = Context { kind, of, module: d.module, file, generics: &d.generics, names: &names };
                let opaque = |ty: &ast::TypeExpr| {
                    kind == Kind::Reflect && !context.allowed(ty, &|m, n| find(m, n).is_some_and(|i| qualifies[i]))
                };
                let copies = |ty: &ast::TypeExpr| {
                    crosses(ty) || context.allowed(ty, &|m, n| find(m, n).is_some_and(|i| sure[i]))
                };
                let reflects = |ty: &ast::TypeExpr| {
                    let ast::TypeKind::Path { segments, args } = &ty.kind else { return false };
                    // Neither a type of the library nor an alias finds one.
                    let found = std::cell::Cell::new(false);
                    let whole = context.allowed(ty, &|m, n| {
                        found.set(find(m, n).is_some());
                        found.get()
                    });
                    let alias = names.alias(context.typed(ty)).is_some();
                    whole && found.get() && args.is_empty() && !alias
                        || segments.len() == 1 && args.is_empty() && d.generics.contains(&segments[0].name)
                };
                let generator = Generator {
                    alias: &alias,
                    noted,
                    sources,
                    declared: d,
                    file,
                    names: &names,
                    displayed,
                    validate,
                    ruled,
                    constants: &constants,
                    opaque: &opaque,
                    copies: &copies,
                    reflects: &reflects,
                };
                for (&name, qualifies) in kind.traits().iter().zip(&qualified) {
                    if !qualifies[index] {
                        continue;
                    }
                    if implemented(&format!("std.{module_name}.{name}")) {
                        if kind == Kind::Reflect {
                            text.push_str(&generator.left_unreflected(item));
                        }
                        continue;
                    }
                    text.push_str(&match name {
                        "Encode" => generator.encode(item),
                        "Decode" => generator.decode(item),
                        _ => generator.reflect(item, &methods[index]),
                    });
                }
            }
        }
    }
    for (module, texts) in modules.iter_mut().zip(texts) {
        for ((file, _), text) in module.files.iter_mut().zip(texts) {
            if text.is_empty() {
                continue;
            }
            let span = file.imports.first().map_or(crate::source::Span::new(0, 0), |i| i.span);
            let ident = |name: &str| ast::Ident { name: name.into(), span };
            if alias_of(file, module_name).is_none() {
                file.imports.push(ast::Import {
                    path: vec![ident("std"), ident(module_name)],
                    alias: Some(ident(&fallback)),
                    span,
                    line: span,
                });
            }
            // The rules the code checks, from a module of their own.
            if text.contains("__rules.") && alias_of(file, "rules").is_none() {
                file.imports.push(ast::Import {
                    path: vec![ident("std"), ident("rules")],
                    alias: Some(ident("__rules")),
                    span,
                    line: span,
                });
            }
            // A type's own rules, when its file does not import them.
            if text.contains("__validate.") && alias_of(file, "validate").is_none() {
                file.imports.push(ast::Import {
                    path: vec![ident("std"), ident("validate")],
                    alias: Some(ident("__validate")),
                    span,
                    line: span,
                });
            }
            let name = match kind {
                Kind::Serialization => format!("{}.derived.to", module.path.join(".")),
                Kind::Reflect => format!("{}.reflect.derived.to", module.path.join(".")),
            };
            let id = sources.add(Path::new(&name), text);
            sources.set_identity(id, format!("<derived>/{name}"), module.path.join("."));
            let generated = parser::parse_written(sources.file(id), diags);
            file.items.extend(generated.items);
        }
    }
    constants.leave(diags);
    // The methods reflection cannot call, on their type's declaration, for
    // what serves its methods to say so (`std.mcp`).
    for (d, unreflected) in declared.iter().zip(unreflected).filter(|(_, u)| !u.is_empty()) {
        for item in modules[d.module].files[d.file].0.items.iter_mut() {
            match item {
                ast::Item::Type(t) if t.name.name == d.name => t.unreflected = unreflected.clone(),
                ast::Item::Enum(e) if e.name.name == d.name => e.unreflected = unreflected.clone(),
                _ => {}
            }
        }
    }
}

/// The `pub` methods of a type that reflection can call, from every file
/// of its module: whose parameters it can build, `built`, and whose
/// result it can show, `shown`; and those with a receiver it cannot, each
/// with where it is and why. Of a type that is not `sure`, the checker says
/// whether it has what this asks: its method is in both, with no reason.
fn callable(
    declared: &Declared,
    names: &Names,
    built: &dyn Fn(Typed) -> bool,
    shown: &dyn Fn(Typed) -> bool,
    sure: &dyn Fn(Typed) -> bool,
    sources: &SourceMap,
) -> (Vec<Method>, Vec<ast::Unreflected>) {
    let (mut found, mut skipped) = (Vec::new(), Vec::new());
    for (file, _) in &names.modules[declared.module].files {
        let typed = |ty| Typed { ty, module: declared.module, file, generics: &declared.generics };
        for item in &file.items {
            let ast::Item::Fn(f) = item else { continue };
            if !f.public || f.owner.as_ref().is_none_or(|o| o.name != declared.name) {
                continue;
            }
            // A function of the type without a receiver is no method.
            let Some((receiver, params)) = f.params.split_first().filter(|(r, _)| r.ty.is_none()) else { continue };
            let text = |ty: &ast::TypeExpr| sources.slice(ty.span).to_string();
            let why = if !f.generics.is_empty() {
                Some("it has type parameters".to_string())
            } else if !matches!(receiver.mode, ast::Mode::Ref | ast::Mode::Mut) {
                Some("its receiver is not `self` or `mut self`".to_string())
            } else if let Some(p) = params.iter().find(|p| p.mode != ast::Mode::Value) {
                Some(format!("its parameter `{}` is a loan, and reflection passes values", p.name.name))
            } else if let Some((p, ty)) =
                params.iter().find_map(|p| Some((p, p.ty.as_ref()?)).filter(|(_, ty)| !built(typed(ty))))
            {
                Some(format!(
                    "its parameter `{}` is `{}`, which reflection cannot build from a value: a type without `Reflect`, or one that holds such a part",
                    p.name.name,
                    text(ty)
                ))
            } else {
                f.result
                    .as_ref()
                    .filter(|r| !shown(typed(r)))
                    .map(|r| format!("its result is `{}`, which has no `Reflect`", text(r)))
            };
            let known = params.iter().filter_map(|p| p.ty.as_ref()).chain(&f.result).all(|ty| sure(typed(ty)));
            if why.is_some() || !known {
                skipped.push((f.name.name.clone(), f.name.span, why.clone()));
            }
            if why.is_some() {
                continue;
            }
            let mutating = receiver.mode == ast::Mode::Mut;
            {
                let variadic = params.last().is_some_and(|p| p.variadic);
                let fixed = &params[..params.len() - usize::from(variadic)];
                let value = |ty| {
                    let meant = names.meant(typed(ty));
                    let reflected = alias_of(meant.file, "reflect");
                    matches!(&meant.ty.kind, ast::TypeKind::Path { segments, args } if args.is_empty()
                        && matches!(&segments[..], [m, v] if Some(&m.name) == reflected.as_ref() && v.name == "Value"))
                };
                found.push(Method {
                    name: f.name.name.clone(),
                    mutating,
                    params: params.iter().filter_map(|p| p.ty.as_ref()).map(text).collect(),
                    result: f.result.as_ref().map_or_else(|| "Unit".to_string(), text),
                    crosses: f.result.as_ref().is_none_or(crosses),
                    copies: f.result.as_ref().is_none_or(|ty| crosses(ty) || sure(typed(ty))),
                    built: params.iter().filter_map(|p| p.ty.as_ref()).all(|ty| sure(typed(ty))),
                    names: params.iter().map(|p| p.name.name.clone()).collect(),
                    required: fixed.iter().rposition(|p| p.default.is_none()).map_or(0, |i| i + 1),
                    variadic,
                    values: params.iter().map(|p| p.ty.as_ref().is_some_and(value)).collect(),
                    annotated: !f.uses.is_empty(),
                    annotated_params: params.iter().map(|p| !p.uses.is_empty()).collect(),
                    docs: docs(sources, f.name.span),
                });
            }
        }
    }
    (found, skipped)
}

/// The `///` lines just before a declaration, without their markers.
pub(crate) fn docs(sources: &SourceMap, span: crate::source::Span) -> Option<String> {
    let file = sources.file_of(span.start);
    let before = &file.text[..(span.start - file.base) as usize];
    // The text before the name on its own line, such as `priv `, goes first.
    let mut lines: Vec<&str> = before.lines().collect();
    if !before.ends_with('\n') {
        lines.pop();
    }
    let mut found: Vec<&str> = Vec::new();
    for line in lines.iter().rev() {
        match line.trim_start().strip_prefix("///") {
            Some(doc) => found.push(doc.strip_prefix(' ').unwrap_or(doc)),
            // The program's annotations go between the documentation and
            // what it documents.
            None if line.trim_start().starts_with('@') => {}
            None => break,
        }
    }
    found.reverse();
    (!found.is_empty()).then(|| found.join("\n"))
}

/// `.documented(some("..."))` for the documentation of a variant or a
/// method, nothing without it.
fn documented(docs: Option<String>) -> String {
    docs.map_or(String::new(), |docs| format!(".documented(some({}))", literal(&docs)))
}

/// The types of the parts of a declaration.
fn parts<'a>(file: &'a ast::Module, name: &str) -> Vec<&'a ast::TypeExpr> {
    for item in &file.items {
        match item {
            ast::Item::Type(t) if t.name.name == name => {
                return match &t.body {
                    ast::TypeBody::Record(fields) => fields.iter().map(|f| &f.ty).collect(),
                    ast::TypeBody::Newtype(inner) => vec![inner],
                    ast::TypeBody::Opaque => Vec::new(),
                };
            }
            ast::Item::Enum(e) if e.name.name == name => {
                return e
                    .variants
                    .iter()
                    .flat_map(|v| match &v.payload {
                        ast::VariantPayload::Unit => Vec::new(),
                        ast::VariantPayload::Tuple(types) => types.iter().collect(),
                        ast::VariantPayload::Record(fields) => fields.iter().map(|f| &f.ty).collect(),
                    })
                    .collect();
            }
            _ => {}
        }
    }
    Vec::new()
}

/// The fields of a record, or of the record variants of an enum.
fn fields<'a>(file: &'a ast::Module, name: &str) -> Vec<&'a ast::FieldDecl> {
    for item in &file.items {
        match item {
            ast::Item::Type(t) if t.name.name == name => {
                if let ast::TypeBody::Record(fields) = &t.body {
                    return fields.iter().collect();
                }
            }
            ast::Item::Enum(e) if e.name.name == name => {
                return e
                    .variants
                    .iter()
                    .flat_map(|v| match &v.payload {
                        ast::VariantPayload::Record(fields) => fields.iter().collect(),
                        _ => Vec::new(),
                    })
                    .collect();
            }
            _ => {}
        }
    }
    Vec::new()
}

/// Where a type expression is written: its module, file and the type
/// parameters in scope.
struct Context<'a> {
    kind: Kind,
    /// Which of the traits of `kind` is asked for.
    of: &'static str,
    module: usize,
    file: &'a ast::Module,
    generics: &'a [String],
    names: &'a Names<'a>,
}

impl<'a> Context<'a> {
    fn typed(&self, ty: &'a ast::TypeExpr) -> Typed<'a> {
        Typed { ty, module: self.module, file: self.file, generics: self.generics }
    }

    /// Whether values of the type have the implementations, given which
    /// declarations of the program do.
    fn allowed(&self, ty: &'a ast::TypeExpr, declared: &dyn Fn(usize, &str) -> bool) -> bool {
        self.allowed_in(ty, declared, &[])
    }

    /// Whether a type that `module` declares has the implementations with the
    /// arguments it is written with. The program's own are for what they
    /// say, whatever its parts are; the compiler writes the rest by these.
    fn has(
        &self,
        ty: &'a ast::TypeExpr,
        module: usize,
        name: &str,
        declared: &dyn Fn(usize, &str) -> bool,
        through: &[crate::source::Span],
    ) -> bool {
        let ast::TypeKind::Path { args, .. } = &ty.kind else { return false };
        let derived = || declared(module, name) && args.iter().all(|ty| self.allowed_in(ty, declared, through));
        let bounded = |given: Typed<'a>| {
            let context = Context { module: given.module, file: given.file, generics: given.generics, ..*self };
            context.allowed_in(given.ty, declared, through)
        };
        let own =
            |of: &str| {
                let mut own = (self.names.written.iter())
                    .filter(|own| own.of == of && own.module == module)
                    .map(|own| (own, Typed { ty: &own.decl.target, module, file: own.file, generics: &own.generics }))
                    .filter(|(_, target)| self.names.meant(*target).single() == Some(name))
                    .peekable();
                own.peek()?;
                Some(own.any(|(own, target)| {
                    self.names.covers(own, (target, self.typed(ty)), &bounded, &Default::default())
                }))
            };
        match self.kind {
            Kind::Serialization => own(self.of).unwrap_or_else(derived),
            Kind::Reflect => derived(),
        }
    }

    /// The same of a type found within the aliases `through`. One that comes
    /// back to these has no end, and no implementation: the checker refuses
    /// it (`E1106`).
    fn allowed_in(
        &self,
        ty: &'a ast::TypeExpr,
        declared: &dyn Fn(usize, &str) -> bool,
        through: &[crate::source::Span],
    ) -> bool {
        // It goes on with the names of where it is declared.
        if let Some((alias, target)) = self.names.alias(self.typed(ty)) {
            let context = Context { module: target.module, file: target.file, generics: target.generics, ..*self };
            return !through.contains(&alias.span)
                && context.allowed_in(target.ty, declared, &[through, &[alias.span]].concat());
        }
        let one = |ty: &'a ast::TypeExpr| self.allowed_in(ty, declared, through);
        let each = |types: &'a [ast::TypeExpr]| types.iter().all(one);
        match &ty.kind {
            ast::TypeKind::Optional(inner) => one(inner),
            // A tuple is a list, and a union the member it holds (14.6).
            ast::TypeKind::Tuple(items) | ast::TypeKind::Union(items) if self.kind == Kind::Serialization => {
                each(items)
            }
            ast::TypeKind::Result { ok, err } if self.kind == Kind::Reflect => {
                ok.as_ref().is_none_or(|ok| one(ok)) && one(err)
            }
            ast::TypeKind::Path { segments, args } => {
                let names: Vec<&str> = segments.iter().map(|s| s.name.as_str()).collect();
                match (names.as_slice(), args.as_slice()) {
                    ([name], []) if self.generics.iter().any(|g| g == name) => true,
                    (["Map"], [key, _])
                        if self.kind == Kind::Serialization
                            && self.names.meant(self.typed(key)).single() != Some("String") =>
                    {
                        false
                    }
                    ([name], args) if let Some(builtin) = self.kind.builtin(name, args) => builtin && each(args),
                    ([name], _) => self.has(ty, self.module, name, declared, through),
                    ([module, name], args) => {
                        let Some((path, target)) = self.names.import(self.module, self.file, module) else {
                            return false;
                        };
                        if let ["std", standard] = path.as_slice() {
                            // Reflection carries what `std.sync` shares as it is,
                            // and the collections of `std.model` as their items.
                            let opaque = self.kind == Kind::Reflect && *standard == "sync";
                            let holds = *standard == "model" && each(args);
                            return (args.is_empty() || opaque || holds) && self.kind.standard(standard, name);
                        }
                        target.is_some_and(|target| self.has(ty, target, name, declared, through))
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }
}

/// The name a field has in every format, `@name` or its own.
fn wire(field: &ast::FieldDecl) -> String {
    named(&field.annotations).unwrap_or_else(|| field.name.name.clone())
}

/// The types of the parts of a variant's payload, in order.
fn payload_types(payload: &ast::VariantPayload) -> Vec<&ast::TypeExpr> {
    match payload {
        ast::VariantPayload::Unit => Vec::new(),
        ast::VariantPayload::Tuple(types) => types.iter().collect(),
        ast::VariantPayload::Record(fields) => fields.iter().map(|f| &f.ty).collect(),
    }
}

/// The name of a variant outside the program: its `@name`, or its own.
fn variant_wire(variant: &ast::VariantDecl) -> String {
    named(&variant.annotations).unwrap_or_else(|| variant.name.name.clone())
}

/// The text of `@name("text")` among some annotations.
fn named(annotations: &[ast::Annotation]) -> Option<String> {
    annotations.iter().find(|a| a.name.name == "name").and_then(|a| match &a.argument {
        Some(ast::AnnotationArg::Text(text)) => Some(text.clone()),
        _ => None,
    })
}

/// Whether `@secret` is among some annotations.
fn secret(annotations: &[ast::Annotation]) -> bool {
    annotations.iter().any(|a| a.name.name == "secret")
}

/// The names of the `@secret` ones of some fields.
fn hidden_fields(fields: &[ast::FieldDecl]) -> Vec<&str> {
    fields.iter().filter(|f| secret(&f.annotations)).map(|f| f.name.name.as_str()).collect()
}

fn ignored(field: &ast::FieldDecl) -> bool {
    field.annotations.iter().any(|a| a.name.name == "ignore")
}

/// Whether a field that is `none` is left out of every format: `@omitNone`
/// on it or on its record.
fn omits_none(field: &ast::FieldDecl, record: bool) -> bool {
    record || field.annotations.iter().any(|a| a.name.name == "omitNone")
}

/// The formats whose annotations the implementations give them as notes
/// (standard library 14.7).
const NOTED: &[&str] = &["xml"];

/// The integer of the language that a type is, by its name.
fn integer(name: &str) -> Option<crate::types::IntTy> {
    if name == "Byte" { Some(crate::types::IntTy::U8) } else { crate::types::IntTy::from_name(name) }
}

/// Of what type the bounds of a rule are written for, which says what is made
/// of one that is no value of its field's type, or whose type has no order.
#[derive(Clone, Copy, PartialEq)]
enum Asked {
    /// `Decode` refuses it.
    Decoded,
    /// It is compared as a `Float`, as `validate.check` does by reflection.
    Reflected,
    /// It is not asked: the program writes the type's `Reflect`.
    Unreflected,
}

/// Writes the source of the implementations for one declaration.
struct Generator<'a> {
    /// The alias of the standard module in the type's file.
    alias: &'a str,
    /// The formats of `NOTED` the type's file imports, and their aliases.
    noted: Vec<(&'static str, String)>,
    /// Whether the type's file implements `Display` for it, which
    /// reflection shows it with.
    displayed: bool,
    /// The alias of `std.validate` in the type's file, whose rules `Decode`
    /// checks (standard library 14.35).
    validate: Option<String>,
    /// Whether the type implements `validate.Rules`, which `Decode` checks
    /// after its fields' rules, and reflection gives.
    ruled: bool,
    /// The values of the constants that annotations name.
    constants: &'a crate::meta::Constants,
    sources: &'a SourceMap,
    declared: &'a Declared,
    /// The type's file.
    file: &'a ast::Module,
    names: &'a Names<'a>,
    /// Whether reflection carries a part of this type as it is, as it has
    /// no `Reflect`.
    opaque: &'a dyn Fn(&ast::TypeExpr) -> bool,
    /// Whether a part of this type is `Copy` for sure: all that it holds has
    /// `Reflect`. Of another, only the checker knows.
    copies: &'a dyn Fn(&ast::TypeExpr) -> bool,
    /// Whether this type is a declaration of the program, whose `Reflect`
    /// asks nothing of it.
    reflects: &'a dyn Fn(&ast::TypeExpr) -> bool,
}

impl Generator<'_> {
    fn text(&self, ty: &ast::TypeExpr) -> String {
        self.sources.slice(ty.span).to_string()
    }

    /// A part as a `reflect.Value`, as it is when its type has no `Reflect`.
    fn value_of(&self, ty: &ast::TypeExpr, expr: &str) -> String {
        let r = self.alias;
        let carried = format!("{r}.opaqueOf({expr})");
        match (self.opaque)(ty) {
            true => carried,
            false => self.if_reflected(ty, format!("{r}.valueOf({expr})"), &carried),
        }
    }

    /// The function of `std.reflect` that asks what a part needs to be in a
    /// `reflect.Value`: `Reflect` too, where its type has it for sure.
    fn taker(&self, ty: &ast::TypeExpr) -> String {
        let sure = (self.copies)(ty) || (self.reflects)(ty);
        format!("{}.{}", self.alias, if sure && !(self.opaque)(ty) { "valueOf" } else { "opaqueOf" })
    }

    /// `code`, with the element or the arm it is, only where a part of type
    /// `ty` can be in a `reflect.Value`: one that is not `Send` cannot, which
    /// only the checker knows.
    fn if_held(&self, ty: &ast::TypeExpr, code: String) -> String {
        match crosses(ty) {
            true => code,
            false => format!("__callable[{}]({}, {code})", self.text(ty), self.taker(ty)),
        }
    }

    /// The arm of a `match` on a part's name, as `if_held` leaves it.
    fn held_arm(&self, ty: &ast::TypeExpr, label: &str, code: String) -> String {
        let guard = match crosses(ty) {
            true => String::new(),
            false => format!(" if {}", self.if_held(ty, "true".into())),
        };
        format!("{label:?}{guard} => {}", self.if_held(ty, code))
    }

    /// `code`, only where all of `types` are `Copy`, and else `otherwise`:
    /// for the code that takes one of them out of where it is.
    fn if_copied(&self, types: &[&ast::TypeExpr], code: String, otherwise: &str) -> String {
        let asked: Vec<String> = types.iter().filter(|ty| !(self.copies)(ty)).map(|ty| self.text(ty)).collect();
        let asked = match asked.as_slice() {
            [] => return code,
            [only] => only.clone(),
            all => format!("({})", all.join(", ")),
        };
        let held = |code: &str| format!("__callable[{asked}]({COPIED:?}, {code})");
        format!("match true {{\n_ if {} => {}\n_ => {otherwise}\n}}", held("true"), held(&blocked(code)))
    }

    /// `code`, with a part's own `Reflect`, or `otherwise` where the type of
    /// the part, as `Array[File]` or `Ref[File]`, has none for what it holds.
    fn if_reflected(&self, ty: &ast::TypeExpr, code: String, otherwise: &str) -> String {
        if (self.copies)(ty) || (self.reflects)(ty) {
            return code;
        }
        let held = |code: &str| format!("__callable[{}]({}.typeOf, {code})", self.text(ty), self.alias);
        format!("(match true {{ _ if {} => {}, _ => {otherwise} }})", held("true"), held(&blocked(code)))
    }

    /// The failure of what would take a part of `owner` that is not `Copy`.
    fn uncopied(&self, owner: &str) -> String {
        self.left_out("WrongType", "", &format!("`{owner}` holds what is not `Copy`, and reflection makes none"))
    }

    /// Why the part `label` of `owner` is not set, nor `owner` built with it:
    /// it is left out, or carried as it is.
    fn refused(&self, ty: &ast::TypeExpr, label: &str, owner: &str) -> String {
        let message = format!("`{owner}.{label}` is not `Copy`, and reflection leaves it out");
        self.if_copied(&[ty], self.opaque_error(owner, label, ty), &self.left_out("NoField", label, &message))
    }

    /// `code`, which takes a part as `to()` makes it, where one can be made.
    fn if_built(&self, ty: &ast::TypeExpr, label: &str, owner: &str, code: String) -> String {
        match (self.reflects)(ty) {
            true => self.if_copied(&[ty], code, &self.refused(ty, label, owner)),
            false => self.if_reflected(ty, code, &self.refused(ty, label, owner)),
        }
    }

    /// The arm that tells of the part `label` of `owner` when it is left out,
    /// or nothing for one that never is.
    fn left_out_arm(&self, ty: &ast::TypeExpr, label: &str, owner: &str, indent: &str) -> String {
        if crosses(ty) {
            return String::new();
        }
        let arm = |asks: &str, lacks: &str| {
            let message = format!("`{owner}.{label}` is not `{lacks}`, and reflection leaves it out");
            let guard = format!("__uncallable[{}]({asks}, true)", self.text(ty));
            format!("{indent}{label:?} if {guard} => {}\n", self.left_out("NoField", label, &message))
        };
        let copied = if (self.copies)(ty) { String::new() } else { arm(&format!("{COPIED:?}"), "Copy") };
        copied + &arm(&self.taker(ty), "Send")
    }

    /// The failure that tells of a part or a method that is left out.
    fn left_out(&self, kind: &str, name: &str, message: &str) -> String {
        let r = self.alias;
        let (name, message) = (literal(name), literal(message));
        format!("fail {r}.ReflectError {{ kind: {r}.ReflectErrorKind.{kind}, path: {name}, message: {message} }}")
    }

    /// The description of a part's type.
    fn info_of(&self, ty: &ast::TypeExpr) -> String {
        let r = self.alias;
        let ty_text = self.text(ty);
        let info = |function: &str| format!("{r}.{function}[{ty_text}]()");
        match (self.opaque)(ty) {
            true => info("opaqueInfo"),
            false => self.if_reflected(ty, info("typeInfo"), &info("opaqueInfo")),
        }
    }

    /// The failure of setting a part reflection carries as it is, or of
    /// building the value with it.
    fn opaque_error(&self, owner: &str, part: &str, ty: &ast::TypeExpr) -> String {
        let r = self.alias;
        format!("fail {r}.ReflectError.opaque({}, {}, {})", literal(owner), literal(part), literal(&self.text(ty)))
    }

    /// The first visible field carried as it is, which keeps reflection from
    /// building the value from another.
    fn unbuilt<'f>(&self, fields: &'f [ast::FieldDecl]) -> Option<&'f ast::FieldDecl> {
        fields.iter().find(|f| !f.private && (self.opaque)(&f.ty))
    }

    /// The notes of the annotations of formats among some, as an array:
    /// `serialization.Note { format: "xml", name: "Name", value: "item" }`
    /// for `@xml.Name("item")`.
    fn notes(&self, uses: &[ast::AnnotationUse]) -> String {
        let s = self.alias;
        let notes: Vec<String> = uses
            .iter()
            .filter_map(|annotation| {
                let [module, name] = &annotation.path[..] else { return None };
                let (format, _) = self.noted.iter().find(|(_, alias)| *alias == module.name)?;
                let value = annotation.args.first().map_or(String::new(), |arg| {
                    self.constants.read(&arg.value).literal_text().unwrap_or_else(|| {
                        self.constants.miss(&format!("std.{format}"), &arg.value, self.sources);
                        String::new()
                    })
                });
                Some(format!("{s}.Note {{ format: {format:?}, name: {:?}, value: {} }}", name.name, literal(&value)))
            })
            .collect();
        format!("[{}]", notes.join(", "))
    }

    /// `impl[T: module.Trait] module.Trait for Name[T]`
    fn header(&self, name: &str) -> String {
        let j = self.alias;
        let d = self.declared;
        if d.generics.is_empty() {
            return format!("impl {j}.{name} for {} {{\n", d.name);
        }
        // A parameter keeps the bounds its type gives it.
        let binders: Vec<String> = d
            .generics
            .iter()
            .zip(&d.bounds)
            .map(|(g, bounds)| match bounds.is_empty() {
                true => format!("{g}: {j}.{name}"),
                false => format!("{g}: {bounds} + {j}.{name}"),
            })
            .collect();
        format!("impl[{}] {j}.{name} for {}[{}] {{\n", binders.join(", "), d.name, d.generics.join(", "))
    }

    fn target(&self) -> String {
        let d = self.declared;
        if d.generics.is_empty() { d.name.clone() } else { format!("{}[{}]", d.name, d.generics.join(", ")) }
    }

    fn encode(&self, item: &ast::Item) -> String {
        let s = self.alias;
        let mut out = self.header("Encode");
        out.push_str(&format!("    fn encode[__S: {s}.Sink](self, __out: __S) {{\n"));
        match item {
            ast::Item::Type(t) => match &t.body {
                ast::TypeBody::Record(fields) => {
                    let omits = t.annotations.iter().any(|a| a.name.name == "omitNone");
                    out.push_str(&self.write_fields((&t.name.name, &t.uses), fields, omits, "self.", "        "))
                }
                ast::TypeBody::Newtype(_) => out.push_str(&format!("        {s}.Encode.encode(self.value, __out)\n")),
                ast::TypeBody::Opaque => unreachable!("extern types are not derived"),
            },
            ast::Item::Enum(e) => {
                out.push_str("        match self {\n");
                for variant in &e.variants {
                    let path = format!("{}.{}", e.name.name, variant.name.name);
                    let key = literal(&variant_wire(variant));
                    match &variant.payload {
                        ast::VariantPayload::Unit => {
                            out.push_str(&format!("            {path} => __out.text({key})\n"))
                        }
                        ast::VariantPayload::Tuple(types) => {
                            let names: Vec<String> = (0..types.len()).map(|i| format!("__{i}")).collect();
                            out.push_str(&format!("            {path}({}) => {{\n", names.join(", ")));
                            out.push_str(&format!(
                                "                __out.beginMap(1)\n                __out.key({key})\n"
                            ));
                            if types.len() > 1 {
                                out.push_str(&format!("                __out.beginList({})\n", types.len()));
                            }
                            for name in &names {
                                out.push_str(&format!("                {s}.Encode.encode({name}, __out)\n"));
                            }
                            if types.len() > 1 {
                                out.push_str("                __out.endList()\n");
                            }
                            out.push_str("                __out.endMap()\n            }\n");
                        }
                        ast::VariantPayload::Record(fields) => {
                            let names: Vec<String> =
                                fields.iter().map(|f| format!("{}: __field_{}", f.name.name, f.name.name)).collect();
                            out.push_str(&format!("            {path} {{ {} }} => {{\n", names.join(", ")));
                            out.push_str(&format!(
                                "                __out.beginMap(1)\n                __out.key({key})\n"
                            ));
                            let record = (variant.name.name.as_str(), variant.uses.as_slice());
                            out.push_str(&self.write_fields(record, fields, false, "__field_", "                "));
                            out.push_str("                __out.endMap()\n            }\n");
                        }
                    }
                }
                out.push_str("        }\n");
            }
            _ => {}
        }
        out.push_str("    }\n}\n\n");
        out
    }

    /// The statements that write the fields of a record as a map, each
    /// value read as `{prefix}name`, after the record's name and notes. A
    /// format without null leaves out the optional ones that are `none`, and
    /// every format those of `@omitNone`, or all of them with `omits`.
    fn write_fields(
        &self,
        (name, uses): (&str, &[ast::AnnotationUse]),
        fields: &[ast::FieldDecl],
        omits: bool,
        prefix: &str,
        indent: &str,
    ) -> String {
        let s = self.alias;
        let written: Vec<&ast::FieldDecl> = fields.iter().filter(|f| !ignored(f)).collect();
        let optional = |f: &ast::FieldDecl| self.optional(f);
        let mut out = String::new();
        // A `none` asks the format whether it leaves the member out; a
        // value asks nothing.
        let count = if written.iter().any(|f| optional(f)) {
            out.push_str(&format!("{indent}var __count = {}\n", written.len()));
            for field in written.iter().filter(|f| optional(f)) {
                let name = &field.name.name;
                let omitted = if omits_none(field, omits) { "true" } else { "__out.omitsNone()" };
                out.push_str(&format!(
                    "{indent}let __skip_{name} = match {prefix}{name} {{\n{indent}    none => {omitted}\n{indent}    _ => false\n{indent}}}\n{indent}if __skip_{name} {{\n{indent}    __count -= 1\n{indent}}}\n"
                ));
            }
            "__count".to_string()
        } else {
            written.len().to_string()
        };
        let notes = self.notes(uses);
        out.push_str(&format!(
            "{indent}__out.beginRecord({s}.Record {{ name: {name:?}, count: {count}, notes: {notes} }})\n"
        ));
        for field in written {
            let value = format!("{prefix}{}", field.name.name);
            let (key, notes) = (literal(&wire(field)), self.notes(&field.uses));
            let write = match notes.as_str() {
                "[]" => format!("__out.key({key})"),
                _ => format!("__out.field({s}.Field {{ name: {key}, notes: {notes} }})"),
            };
            let write = format!("{write}\n{indent}{s}.Encode.encode({value}, __out)");
            if optional(field) {
                out.push_str(&format!(
                    "{indent}if not __skip_{} {{\n{indent}    {}\n{indent}}}\n",
                    field.name.name,
                    write.replace(&format!("\n{indent}"), &format!("\n{indent}    "))
                ));
            } else {
                out.push_str(&format!("{indent}{write}\n"));
            }
        }
        out.push_str(&format!("{indent}__out.endMap()\n"));
        out
    }

    /// The statements that read the members of a map into `__field_name`
    /// locals, one per field, until its end: named apart from the modules
    /// the prelude imports as `__name`, as `__text`. The source finds each
    /// key among the fields' and skips the members of none of them.
    fn read_fields(&self, fields: &[ast::FieldDecl], indent: &str) -> String {
        let s = self.alias;
        let mut out = String::new();
        let read: Vec<&ast::FieldDecl> = fields.iter().filter(|f| !ignored(f)).collect();
        for field in &read {
            let ty = self.text(&field.ty);
            // `A | B?` would be a union with an option: the parentheses keep
            // the whole type.
            let whole = matches!(field.ty.kind, ast::TypeKind::Optional(_) | ast::TypeKind::Union(_));
            let local = if whole { format!("({ty})?") } else { format!("{ty}?") };
            out.push_str(&format!("{indent}var __field_{}: {local} = none\n", field.name.name));
        }
        let names: Vec<String> = read.iter().map(|field| literal(&wire(field))).collect();
        out.push_str(&format!("{indent}let __fieldNames: Array[String] = [{}]\n", names.join(", ")));
        let notes: Vec<String> = read.iter().map(|field| self.notes(&field.uses)).collect();
        if notes.iter().any(|notes| notes != "[]") {
            out.push_str(&format!("{indent}__input.fields([{}])\n", notes.join(", ")));
        }
        out.push_str(&format!("{indent}for {{\n{indent}    match __input.nextField(__fieldNames)? {{\n"));
        for (index, field) in read.iter().enumerate() {
            out.push_str(&format!(
                "{indent}        some({index}) => {{\n{indent}            __field_{} = some({s}.Decode.decode[{}](__input, __input.value()?)?)\n{indent}        }}\n",
                field.name.name,
                self.text(&field.ty)
            ));
        }
        out.push_str(&format!(
            "{indent}        some(_) => {{}}\n{indent}        none => break\n{indent}    }}\n{indent}}}\n"
        ));
        out
    }

    /// The fields of a record literal from the `__field_name` locals; one
    /// the input leaves out has its default.
    fn fields(&self, fields: &[ast::FieldDecl], indent: &str) -> String {
        fields.iter().map(|f| format!("{indent}{}: {}\n", f.name.name, self.field(f, indent))).collect()
    }

    /// The value of one of them.
    fn field(&self, field: &ast::FieldDecl, indent: &str) -> String {
        let name = &field.name.name;
        let default = field.default.as_ref().map(|default| self.sources.slice(default.span).to_string());
        if ignored(field) {
            default.unwrap_or_else(|| "none".to_string())
        } else if default.is_some() || self.optional(field) {
            let default = default.unwrap_or_else(|| "none".to_string());
            format!(
                "match __field_{name} {{\n{indent}    some(__value) => __value\n{indent}    none => {default}\n{indent}}}"
            )
        } else if self.meant(&field.ty).single() == Some("Array") {
            // A format may write an empty one as nothing.
            format!(
                "match __field_{name} {{\n{indent}    some(__value) => __value\n{indent}    none => __input.missingList({})?\n{indent}}}",
                literal(&wire(field))
            )
        } else {
            format!("__input.required(__field_{name}, {})?", literal(&wire(field)))
        }
    }

    /// What a type written in the type's file is.
    fn meant<'t>(&'t self, ty: &'t ast::TypeExpr) -> Typed<'t> {
        let Declared { module, generics, .. } = self.declared;
        self.names.meant(Typed { ty, module: *module, file: self.file, generics })
    }

    /// What a field holds, of an option what is in it, and its type as the
    /// file of the declaration may write it: none where the option is an alias
    /// of another file, whose names this one may not have, for what is no
    /// number of the language.
    fn held<'t>(&'t self, field: &'t ast::FieldDecl) -> (Typed<'t>, Option<String>) {
        let ty = self.meant(&field.ty);
        let Some(held) = ty.optional() else { return (ty, Some(self.text(&field.ty))) };
        let name = match std::ptr::eq(held.file, self.file) {
            true => Some(self.text(held.ty)),
            false => self.names.meant(held).single().filter(|_| self.has_order(held)).map(str::to_string),
        };
        (held, name)
    }

    fn optional(&self, field: &ast::FieldDecl) -> bool {
        self.meant(&field.ty).optional().is_some()
    }

    /// The checks of the rules of `std.validate` on the fields of a record or
    /// of a variant, each read as `place` and its name, one element of an array
    /// each, for `__rules.found`; the checker says which rules do not go with
    /// their field (`E1908`), and those are left out here.
    fn rules<'f>(
        &self,
        fields: impl IntoIterator<Item = &'f ast::FieldDecl>,
        place: &str,
        indent: &str,
        of: Asked,
    ) -> String {
        let Some(validate) = &self.validate else { return String::new() };
        let mut out = String::new();
        for field in fields {
            let (held, held_name) = self.held(field);
            let optional = self.optional(field);
            let inner = self.names.meant(held).single().unwrap_or_default();
            let path = literal(&wire(field));
            let value = if optional { "__v".to_string() } else { format!("{place}{}", field.name.name) };
            let text = inner == "String";
            let counted = text || matches!(inner, "Array" | "Map" | "Set");
            let integer = integer(inner);
            let float = matches!(inner, "Float" | "Float32" | "Float64");
            for rule in &field.uses {
                let [module, name] = &rule.path[..] else { continue };
                if module.name != *validate {
                    continue;
                }
                let argument = |field: &str, position: usize| {
                    let named = rule.args.iter().find(|a| a.name.as_ref().is_some_and(|n| n.name == field));
                    named.or_else(|| rule.args.iter().filter(|a| a.name.is_none()).nth(position))
                };
                let source = |arg: &ast::Arg| self.sources.slice(arg.value.span).to_string();
                let check = match name.name.as_str() {
                    "Min" | "Max" if of != Asked::Decoded => {
                        let Some(ty) = &held_name else { continue };
                        let compared = self.compared(held, rule, &path, &value);
                        if text || counted || inner == "Bool" {
                            continue;
                        } else if self.has_order(held) {
                            let Some(check) = compared else { continue };
                            check
                        } else {
                            let otherwise = match of {
                                Asked::Reflected => self.compared_as_float(held, rule, &path, &value),
                                _ => "none".to_string(),
                            };
                            let held = |code: &str| format!("__callable[{ty}](__rules.bounded, {code})");
                            match compared {
                                Some(check) => format!(
                                    "(match true {{ _ if {} => {}, _ => {otherwise} }})",
                                    held("true"),
                                    held(&check)
                                ),
                                None => otherwise,
                            }
                        }
                    }
                    "Length" if counted => {
                        let min = argument("min", 0).map_or("0".to_string(), source);
                        let max = argument("max", 1).map_or("none".to_string(), source);
                        let unit = if text { "character" } else { "element" };
                        format!("__rules.length({path}, {value}.length(), {min}, {max}, {unit:?})")
                    }
                    "Min" | "Max" if integer.is_some() || float || !(text || counted || inner == "Bool") => {
                        let Some(argument) = argument("value", 0) else { continue };
                        let read = self.constants.read(&argument.value);
                        let number = written(read);
                        let held = self.names.meant(held);
                        let compared = match (number, integer) {
                            (Some(number), Some(integer)) if number.fits(integer) => {
                                Some((value.clone(), self.sources.slice(read.span).to_string()))
                            }
                            // The checker refuses it (E1908) decoded or not.
                            (_, Some(_)) if written(&argument.value).is_some() => None,
                            (Some(number), None) if float || number.integer.is_some() || self.decimal(held) => {
                                let whole = number.whole().filter(|_| float);
                                Some((
                                    value.clone(),
                                    whole.unwrap_or_else(|| self.sources.slice(read.span).to_string()),
                                ))
                            }
                            (None, None) if float && inner != "Float32" => Some((value.clone(), source(argument))),
                            _ => None,
                        };
                        // The checker says what is wrong with it (E1908).
                        let Some((value, bound)) = compared else {
                            self.constants.miss("std.validate", &argument.value, self.sources);
                            continue;
                        };
                        let which = if name.name == "Min" { "atLeast" } else { "atMost" };
                        format!("__rules.{which}({path}, {value}, {bound})")
                    }
                    "Matches" if text => {
                        let Some(pattern) = argument("pattern", 0).map(source) else { continue };
                        format!("__rules.matching({path}, {value}, {pattern})")
                    }
                    "Email" if text => format!("__rules.email({path}, {value})"),
                    _ => continue,
                };
                let check = match optional {
                    true => format!(
                        "match {place}{} {{\n{indent}    some(__v) => {check}\n{indent}    none => none\n{indent}}}",
                        field.name.name
                    ),
                    false => check,
                };
                out.push_str(&format!("{indent}{check},\n"));
            }
        }
        out
    }

    /// The description of a field, `described`, with its bounds,
    /// `@validate.Min` and `@validate.Max`, compared in the field's type, as
    /// the code for `Decode` does: an annotation keeps its bound as a `Float`,
    /// which is not each integer. As it was where the type has no order, or
    /// the bound is no value of it: `validate.check` compares as `Float` there.
    fn bounded(&self, field: &ast::FieldDecl, described: String) -> String {
        let (held, Some(ty)) = self.held(field) else { return described };
        if (self.opaque)(&field.ty) {
            return described;
        }
        let bounds = field.uses.iter().filter(|rule| self.bound(rule).is_some());
        let checks: Option<Vec<String>> = bounds.map(|rule| self.compared(held, rule, "\"\"", "__v")).collect();
        let Some(checks) = checks.filter(|checks| !checks.is_empty()) else { return described };
        let with = |field: &str| format!("__rules.bounded[{ty}]({field}, __v => [{}])", checks.join(", "));
        if self.has_order(held) {
            return with(&described);
        }
        let held = |code: &str| format!("__callable[{ty}](__rules.bounded, {code})");
        format!("(match {described} {{ __info if {} => {}, __info => __info }})", held("true"), held(&with("__info")))
    }

    /// The function of `std.rules` that compares by a rule and its bound, if
    /// the rule is `@validate.Min` or `@validate.Max`.
    fn bound<'r>(&self, rule: &'r ast::AnnotationUse) -> Option<(&'static str, &'r ast::Expr)> {
        let ([module, name], [argument]) = (&rule.path[..], &rule.args[..]) else { return None };
        let which = match name.name.as_str() {
            "Min" => "atLeast",
            "Max" => "atMost",
            _ => return None,
        };
        (Some(&module.name) == self.validate.as_ref()).then_some((which, &argument.value))
    }

    /// Whether `held` is a number of the language, which has an order.
    fn has_order(&self, held: Typed) -> bool {
        let named = self.names.meant(held).single().unwrap_or_default();
        matches!(named, "Byte" | "Float" | "Float32" | "Float64") || crate::types::IntTy::from_name(named).is_some()
    }

    /// `value`, of the type `held`, compared with a bound in that type, for a
    /// type that may not be decoded. None where the bound is no value of it,
    /// which the code for `Decode` refuses. What has no order in the language
    /// goes in `__callable[held](__rules.bounded, …)`.
    fn compared(&self, held: Typed, rule: &ast::AnnotationUse, path: &str, value: &str) -> Option<String> {
        let (which, argument) = self.bound(rule)?;
        let meant = self.names.meant(held);
        let named = meant.single().unwrap_or_default();
        let integer = integer(named);
        let read = self.constants.read(argument);
        let number = written(read);
        let mut bound = self.sources.slice(if number.is_some() { read.span } else { argument.span }).to_string();
        match (number, integer, named) {
            (_, _, "String" | "Bool" | "Array" | "Map" | "Set") => return None,
            (Some(number), Some(int), _) if number.integer.is_some() => {
                if !number.fits(int) {
                    return None;
                }
            }
            (Some(number), None, "Float" | "Float32" | "Float64") => bound = number.whole().unwrap_or(bound),
            (Some(Written { integer: Some(value), .. }), None, _) if value <= i64::MAX as u128 => {}
            (Some(Written { integer: None, .. }), None, _) if self.decimal(meant) => {}
            // The type of a constant's, as that of the annotation's bound.
            (None, None, "Float" | "Float64") => {}
            // One that `Decode` does not compare with is a `Float` still.
            _ if written(argument).is_none() && (integer.is_some() || named == "Float32") => {
                return Some(format!("__rules.{which}({path}, Float({value}), {})", self.sources.slice(argument.span)));
            }
            _ => return None,
        }
        Some(format!("__rules.{which}({path}, {value}, {bound})"))
    }

    /// `compared`, but as `Float`s, of what the field holds as reflection
    /// carries it. Nothing of what it does not carry, nor of a type whose
    /// parts are named in another file.
    fn compared_as_float(&self, held: Typed, rule: &ast::AnnotationUse, path: &str, value: &str) -> String {
        let (Some((which, bound)), true) = (self.bound(rule), std::ptr::eq(held.file, self.file)) else {
            return "none".into();
        };
        // An integer is written as a `Float`, `3.0`.
        let whole = written(self.constants.read(bound)).and_then(|number| number.whole());
        let bound = whole.unwrap_or_else(|| self.sources.slice(bound.span).to_string());
        let value = self.value_of(held.ty, value);
        let checked = format!("__rules.{which}AsFloat({path}, {value}, {bound})");
        match crosses(held.ty) {
            true => checked,
            false => format!(
                "(match true {{ _ if {} => {}, _ => none }})",
                self.if_held(held.ty, "true".into()),
                self.if_held(held.ty, checked)
            ),
        }
    }

    /// Whether `held` is the `Decimal` of `std.math`.
    fn decimal(&self, held: Typed) -> bool {
        self.names.named(held).is_some_and(|(module, name)| module == ["std", "math"] && name == "Decimal")
    }

    fn decode(&self, item: &ast::Item) -> String {
        let s = self.alias;
        let mut out = self.header("Decode");
        let target = self.target();
        out.push_str(&format!(
            "    fn decode[__S: {s}.Source](__input: __S, __first: {s}.Event): {target} ! {s}.Error {{\n"
        ));
        let name = &self.declared.name;
        match item {
            ast::Item::Type(t) => match &t.body {
                ast::TypeBody::Record(fields) => {
                    out.push_str(&format!("        __input.beginMap(__first, {name:?})?\n"));
                    out.push_str(&self.read_fields(fields, "        "));
                    let checks = self.rules(fields, "__value.", "            ", Asked::Decoded);
                    if checks.is_empty() && !self.ruled {
                        out.push_str(&format!(
                            "        {name} {{\n{}        }}\n",
                            self.fields(fields, "            ")
                        ));
                    } else {
                        out.push_str(&format!(
                            "        let __value: {} = {name} {{\n{}        }}\n",
                            self.target(),
                            self.fields(fields, "            ")
                        ));
                        let own = match self.ruled {
                            true => format!(".concat({})", self.own_rules("__value")),
                            false => String::new(),
                        };
                        out.push_str(&self.kept_rules(&format!("__rules.found([\n{checks}        ]){own}")));
                    }
                }
                ast::TypeBody::Newtype(inner) if self.ruled => {
                    out.push_str(&format!(
                        "        let __value: {} = {name}({s}.Decode.decode[{}](__input, __first)?)\n",
                        self.target(),
                        self.text(inner)
                    ));
                    out.push_str(&self.kept_rules(&self.own_rules("__value")));
                }
                ast::TypeBody::Newtype(inner) => {
                    out.push_str(&format!(
                        "        {name}({s}.Decode.decode[{}](__input, __first)?)\n",
                        self.text(inner)
                    ));
                }
                ast::TypeBody::Opaque => unreachable!("extern types are not derived"),
            },
            ast::Item::Enum(e) => {
                // The name it met is the value, which no error gives.
                let names: Vec<String> = e.variants.iter().map(|v| format!("`{}`", variant_wire(v))).collect();
                let message = format!("unknown variant of `{name}`, which has {}", names.join(", "));
                let unknown = format!("fail __input.failure({s}.ErrorKind.Type, {})", literal(&message));
                // The rules of its own are asked of the variant read.
                let end = match self.ruled {
                    true => {
                        out.push_str(&format!("        let __value: {} = match __first {{\n", self.target()));
                        self.kept_rules(&self.own_rules("__value"))
                    }
                    false => {
                        out.push_str("        match __first {\n");
                        String::new()
                    }
                };
                out.push_str(&format!(
                    "            {s}.Event.Untyped(__untyped) => {s}.Decode.decode[{target}](__input, {s}.Event.Text(__untyped))?\n"
                ));
                out.push_str(&format!("            {s}.Event.Text(__variant) => match __variant {{\n"));
                for variant in &e.variants {
                    if let ast::VariantPayload::Unit = variant.payload {
                        out.push_str(&format!(
                            "                {} => {name}.{}\n",
                            literal(&variant_wire(variant)),
                            variant.name.name
                        ));
                    }
                }
                out.push_str(&format!("                _ => {unknown}\n            }}\n"));
                let carrying = e.variants.iter().any(|v| !matches!(v.payload, ast::VariantPayload::Unit));
                if !carrying {
                    out.push_str(&format!(
                        "            _ => fail __input.mismatch(__first, \"a variant of `{name}`\")\n        }}\n"
                    ));
                    out.push_str(&end);
                    out.push_str("    }\n}\n\n");
                    return out;
                }
                out.push_str(&format!("            {s}.Event.BeginMap => {{\n"));
                out.push_str(&format!(
                    "                let __variant = match __input.nextKey()? {{\n                    some(__key) => __key\n                    none => fail __input.failure({s}.ErrorKind.Type, \"expected a variant of `{name}`\")\n                }}\n"
                ));
                // A variant need not hold every type parameter.
                out.push_str(&format!(
                    "                let __event = __input.value()?\n                let __value: {} = match __variant {{\n",
                    self.target()
                ));
                for variant in &e.variants {
                    let path = format!("{name}.{}", variant.name.name);
                    let key = literal(&variant_wire(variant));
                    match &variant.payload {
                        ast::VariantPayload::Unit => {}
                        ast::VariantPayload::Tuple(types) if types.len() == 1 => {
                            out.push_str(&format!(
                                "                    {key} => {path}({s}.Decode.decode[{}](__input, __event)?)\n",
                                self.text(&types[0])
                            ));
                        }
                        ast::VariantPayload::Tuple(types) => {
                            out.push_str(&format!(
                                "                    {key} => {{\n                        __input.beginList(__event, {key})?\n"
                            ));
                            for (index, ty) in types.iter().enumerate() {
                                out.push_str(&format!(
                                    "                        let __{index} = {s}.Decode.decode[{}](__input, __input.value()?)?\n",
                                    self.text(ty)
                                ));
                            }
                            let names: Vec<String> = (0..types.len()).map(|i| format!("__{i}")).collect();
                            out.push_str(&format!(
                                "                        __input.endList()?\n                        {path}({})\n                    }}\n",
                                names.join(", ")
                            ));
                        }
                        ast::VariantPayload::Record(fields) => {
                            out.push_str(&format!(
                                "                    {key} => {{\n                        __input.beginMap(__event, {key})?\n"
                            ));
                            let indent = "                        ";
                            out.push_str(&self.read_fields(fields, indent));
                            let checks = self.rules(fields, "__part_", "                            ", Asked::Decoded);
                            let parts = if checks.is_empty() {
                                self.fields(fields, "                            ")
                            } else {
                                for field in fields {
                                    let (name, ty) = (&field.name.name, self.text(&field.ty));
                                    let value = self.field(field, indent);
                                    out.push_str(&format!("{indent}let __part_{name}: {ty} = {value}\n"));
                                }
                                out.push_str(&format!(
                                    "{indent}let __violations = __rules.found([\n{checks}{indent}])\n{indent}if not __violations.isEmpty() {{\n{indent}    fail __input.invalid(__violations)\n{indent}}}\n"
                                ));
                                fields.iter().map(|f| format!("{indent}    {0}: __part_{0}\n", f.name.name)).collect()
                            };
                            out.push_str(&format!("{indent}{path} {{\n{parts}{indent}}}\n                    }}\n"));
                        }
                    }
                }
                out.push_str(&format!("                    _ => {unknown}\n                }}\n"));
                out.push_str(&format!(
                    "                match __input.nextKey()? {{\n                    none => __value\n                    some(_) => fail __input.failure({s}.ErrorKind.Type, \"a variant of `{name}` is a map with one key\")\n                }}\n            }}\n"
                ));
                out.push_str(&format!(
                    "            _ => fail __input.mismatch(__first, \"a variant of `{name}`\")\n        }}\n"
                ));
                out.push_str(&end);
            }
            _ => {}
        }
        out.push_str("    }\n}\n\n");
        out
    }

    /// The end of a `decode` that has read `__value`: the failure with those of
    /// `rules` it breaks, or the value.
    fn kept_rules(&self, rules: &str) -> String {
        format!(
            "        let __violations = {rules}\n        if not __violations.isEmpty() {{\n            fail __input.invalid(__violations)\n        }}\n        __value\n"
        )
    }
}

impl Generator<'_> {
    /// `impl Reflect`: fields by name, the variant, display, conversion by
    /// shape and the `pub` methods.
    fn reflect(&self, item: &ast::Item, methods: &[Method]) -> String {
        let mut out = self.header("Reflect");
        match item {
            ast::Item::Type(t) => match &t.body {
                ast::TypeBody::Record(fields) => out.push_str(&self.reflect_record(fields)),
                ast::TypeBody::Newtype(inner) => {
                    let name = &self.declared.name;
                    let parts = [("value".to_string(), "self.value".to_string())];
                    let text = format!("\"{name}({})\"", self.shown(&parts, &[inner], &[], false));
                    // One of a secret type is secret, which only the checker
                    // knows.
                    let text = match crosses(inner) {
                        true => text,
                        false => format!(
                            "if {}.typeInfo[{name}]().secret() {{ \"<secret>\" }} else {{ {text} }}",
                            self.alias
                        ),
                    };
                    out.push_str(&format!(
                        "    fn reflectShow(self, __nested: Bool): String {{\n        {text}\n    }}\n\n"
                    ));
                    let wrapped = format!("some({})", self.value_of(inner, "self.value"));
                    let wrapped = match crosses(inner) {
                        true => wrapped,
                        false => format!(
                            "match true {{ _ if {} => {}, _ => none }}",
                            self.if_held(inner, "true".into()),
                            self.if_held(inner, wrapped)
                        ),
                    };
                    out.push_str(&format!(
                        "    fn reflectUnderlying(self): {}.Value? {{\n        {wrapped}\n    }}\n\n",
                        self.alias
                    ));
                    // From the shape `std.shapes` gives a newtype, and from
                    // no value of the program (27.10 of the language).
                    if !(self.opaque)(inner) {
                        let r = self.alias;
                        out.push_str(&format!(
                            "    fn reflectFrom(__value: {r}.Value): {} ! {r}.ReflectError {{\n        match (__value.variant(), __value.elements().first()) {{\n            (some(\"(newtype)\"), some(__wrapped)) => {{\n{}            }}\n            _ => fail {r}.ReflectError.wrongType({name:?}, __value)\n        }}\n    }}\n\n",
                            self.target(),
                            self.kept_if_built(&[("value", inner)], &format!("{name}(__wrapped.to()?)"), "                ")
                        ));
                    }
                }
                ast::TypeBody::Opaque => unreachable!("extern types are not derived"),
            },
            ast::Item::Enum(e) => out.push_str(&self.reflect_enum(e)),
            _ => {}
        }
        // A type with a `Display` shows as it displays, and a `@secret` one
        // without it as `<secret>`.
        let hidden = matches!(item, ast::Item::Type(t) if secret(&t.annotations));
        if (self.displayed || hidden)
            && let Some(start) = out.find("    fn reflectShow(")
            && let Some(length) = out[start..].find("\n    }\n\n")
        {
            let open = "    fn reflectShow(self, __nested: Bool): String {\n        ";
            // Its `impl` may ask more of a type parameter than reflection
            // does; a type that lacks it shows its parts.
            let parts = if hidden { "\"<secret>\"" } else { &out[start + open.len()..start + length] };
            let shown = match (self.displayed, self.declared.generics.is_empty()) {
                (false, _) => parts.to_string(),
                (true, true) => "\"{self}\"".to_string(),
                (true, false) => format!("__displayed[{}](self, {parts})", self.target()),
            };
            out.replace_range(start..start + length + 8, &format!("{open}{shown}\n    }}\n\n"));
        }
        out.push_str(&self.reflect_methods(methods));
        out.push_str(&self.reflect_description(item, methods));
        // The rules `validate.check` reads here: of the fields it does not see
        // and the type's own.
        let mut broken = Vec::new();
        if let ast::Item::Type(ast::TypeDecl { body: ast::TypeBody::Record(fields), .. }) = item {
            let hidden = self.rules(fields.iter().filter(|f| f.private), "self.", "            ", Asked::Reflected);
            if !hidden.is_empty() {
                broken.push(format!("__rules.found([\n{hidden}        ])"));
            }
        }
        broken.extend(self.rules_unreflected(item));
        if self.ruled {
            broken.push(self.own_rules("self"));
        }
        if let Some((first, rest)) = broken.split_first() {
            let rest: String = rest.iter().map(|more| format!(".concat({more})")).collect();
            out.push_str(&format!(
                "    fn reflectRules(self): Array[(String, String)] {{\n        {first}{rest}.map((__v) {{ (__v.path, __v.message) }})\n    }}\n\n",
            ));
        }
        out.push_str("}\n\n");
        out
    }

    /// The rules of the fields that the reflection of a generic type describes,
    /// asked only of one given a type that has none, as a tuple: a `Value`
    /// carries it as it is, and describes nothing of it.
    fn rules_unreflected(&self, item: &ast::Item) -> Option<String> {
        if self.declared.generics.is_empty() {
            return None;
        }
        let asked = self.rules_of_fields(item, &|f| !f.private, Asked::Reflected)?;
        // The arm goes with its guard, but the checker reads it as any other
        // code.
        Some(format!(
            "(match true {{ _ if __uncallable[{}]({}.valueOf, true) => {asked}, _ => __rules.found([]) }})",
            self.target(),
            self.alias
        ))
    }

    /// The rules of a generic type whose `Reflect` the program writes, which
    /// may be for some of its types alone: `validate.check` asks a value of
    /// another by this, as nothing is derived for the type (`std.rules`).
    fn left_unreflected(&self, item: &ast::Item) -> String {
        if self.declared.generics.is_empty() {
            return String::new();
        }
        // In parentheses, as a `match` that begins a line ends it.
        let mut broken: Vec<String> = self
            .rules_of_fields(item, &|_| true, Asked::Unreflected)
            .map(|asked| format!("({asked})"))
            .into_iter()
            .collect();
        if self.ruled {
            broken.push(self.own_rules("self"));
        }
        let Some((first, rest)) = broken.split_first() else { return String::new() };
        let rest: String = rest.iter().map(|more| format!(".concat({more})")).collect();
        let d = self.declared;
        let binders: Vec<String> = d
            .generics
            .iter()
            .zip(&d.bounds)
            .map(|(name, bounds)| if bounds.is_empty() { name.clone() } else { format!("{name}: {bounds}") })
            .collect();
        format!(
            "impl[{}] __rules.Unreflected for {} {{\n    fn __broken(self): Array[(String, String)] {{\n        {first}{rest}.map((__v) {{ (__v.path, __v.message) }})\n    }}\n}}\n\n",
            binders.join(", "),
            self.target()
        )
    }

    /// The rules of the fields of a value, `self`, those of a record that
    /// `asked` takes and those of a variant; none where no field has one.
    fn rules_of_fields(&self, item: &ast::Item, asked: &dyn Fn(&ast::FieldDecl) -> bool, of: Asked) -> Option<String> {
        Some(match item {
            ast::Item::Type(ast::TypeDecl { body: ast::TypeBody::Record(fields), .. }) => {
                let checks = self.rules(fields.iter().filter(|f| asked(f)), "self.", "            ", of);
                (!checks.is_empty()).then(|| format!("__rules.found([\n{checks}        ])"))?
            }
            ast::Item::Enum(e) => {
                let held = e.variants.iter().flat_map(|v| payload_types(&v.payload));
                let lent = if held.into_iter().all(|ty| (self.copies)(ty)) { "" } else { "ref " };
                let mut arms = Vec::new();
                for variant in &e.variants {
                    let ast::VariantPayload::Record(fields) = &variant.payload else { continue };
                    let checks = self.rules(fields, "__field_", "                ", of);
                    if !checks.is_empty() {
                        let bound: Vec<String> =
                            fields.iter().map(|f| format!("{0}: {lent}__field_{0}", f.name.name)).collect();
                        arms.push(format!(
                            "            {}.{} {{ {} }} => __rules.found([\n{checks}            ])\n",
                            self.declared.name,
                            variant.name.name,
                            bound.join(", ")
                        ));
                    }
                }
                if arms.is_empty() {
                    return None;
                }
                if arms.len() < e.variants.len() {
                    arms.push("            _ => []\n".into());
                }
                format!("match self {{\n{}        }}", arms.concat())
            }
            _ => return None,
        })
    }

    /// The value `made` from `__value` by reflection, which keeps the type's
    /// own rules when `__value` was read from outside (`std.rules`).
    fn kept(&self, made: &str, indent: &str) -> String {
        match self.ruled {
            true => format!(
                "{indent}let __made: {} = {made}\n{indent}__rules.kept(__value, __made.reflectRules())?\n{indent}__made\n",
                self.target()
            ),
            false => format!("{indent}{made}\n"),
        }
    }

    /// `kept`, or the failure of a type with one of `parts`, each its label
    /// and its type, that reflection makes none of.
    fn kept_if_built(&self, parts: &[(&str, &ast::TypeExpr)], made: &str, indent: &str) -> String {
        let kept = self.kept(made, indent);
        if parts.iter().all(|(_, ty)| (self.copies)(ty)) {
            return kept;
        }
        format!("{indent}{}\n", self.if_all_built(parts, &self.declared.name, format!("{{\n{kept}{indent}}}")))
    }

    /// `code`, which makes an `owner` with all of `parts`, where each can be
    /// made.
    fn if_all_built(&self, parts: &[(&str, &ast::TypeExpr)], owner: &str, code: String) -> String {
        let types: Vec<&ast::TypeExpr> = parts.iter().map(|(_, ty)| *ty).collect();
        let copied = self.if_copied(&types, code, &self.uncopied(owner));
        parts.iter().filter(|(_, ty)| !(self.reflects)(ty)).fold(copied, |code, (label, ty)| {
            let failed = self.if_copied(&[ty], self.opaque_error(owner, label, ty), &self.uncopied(owner));
            self.if_reflected(ty, code, &failed)
        })
    }

    /// What `value` breaks of its type's own rules, `validate.Rules`: the one
    /// place that decides whom they are asked of. An `impl` for some of a
    /// generic type alone, as `Box[Int]` or by a bound, is asked of those, and
    /// the others have none.
    fn own_rules(&self, value: &str) -> String {
        let broken = format!("{}.Rules.violations({value})", self.validating());
        match self.declared.generics.is_empty() {
            true => broken,
            false => format!("__implemented[{}]({broken}, [])", self.target()),
        }
    }

    /// The alias of `std.validate` in the type's file, or the one its
    /// derived code imports.
    fn validating(&self) -> &str {
        self.validate.as_deref().unwrap_or("__validate")
    }

    /// `value`, with what holds it, only where reflection can call `method`
    /// with the types given to a generic type: it may ask more of them than
    /// its type does, and so may its body (16.13), its parameters and its
    /// result, which may not be `Send` in any type (`if_held`). Nothing in
    /// `value` is asked of the type itself.
    fn if_callable(&self, method: &Method, value: String) -> String {
        match self.always_callable(method) {
            true => value,
            false => format!("__callable[{}]({:?}, {value})", self.target(), method.name),
        }
    }

    fn always_callable(&self, method: &Method) -> bool {
        self.declared.generics.is_empty() && method.crosses && method.built
    }

    /// `reflectDescription`: the kind, generic arguments, visible fields
    /// with their documentation, variants and methods.
    fn reflect_description(&self, item: &ast::Item, methods: &[Method]) -> String {
        let r = self.alias;
        let info = |ty: &str| format!("{r}.typeInfo[{ty}]()");
        // The program's annotations of a thing (27.13), which the checker
        // gives as their values: where it is, and a method by its name.
        let target = self.target();
        let notes = |place: u32, index: usize, part: usize, method: &str| {
            format!(
                ".annotated(__described[{target}]({r}.annotationsOf[{target}]({place}, {index}, {part}, {method:?})))"
            )
        };
        // A record's fields, or a record variant's (`variant`).
        let fields = |fields: &[ast::FieldDecl], variant: Option<usize>| -> String {
            let described: Vec<String> = fields
                .iter()
                .enumerate()
                .filter(|(_, f)| !f.private)
                .map(|(ordinal, f)| {
                    let docs = docs(self.sources, f.name.span)
                        .map_or("none".to_string(), |d| format!("some({})", literal(&d)));
                    let annotated = match (f.uses.is_empty(), variant) {
                        (true, _) => String::new(),
                        (false, None) => notes(1, ordinal, 0, ""),
                        (false, Some(variant)) => notes(3, variant, ordinal, ""),
                    };
                    let named = named(&f.annotations)
                        .map_or(String::new(), |name| format!(".externallyNamed({})", literal(&name)));
                    let hidden = if secret(&f.annotations) { ".hidden()" } else { "" };
                    let mut described = format!(
                        "{r}.FieldInfo.of({:?}, {ordinal}, {docs}, {}){annotated}",
                        f.name.name,
                        self.info_of(&f.ty)
                    );
                    described = self.bounded(f, described);
                    if let Some(default) = f.default.as_ref().filter(|_| !(self.opaque)(&f.ty)) {
                        let value = format!("{r}.valueOf[{}]({})", self.text(&f.ty), self.sources.slice(default.span));
                        // It is given with the type's own `Reflect`, or not at all.
                        let held = |code: &str| format!("__callable[{}]({r}.valueOf, {code})", self.text(&f.ty));
                        described = match crosses(&f.ty) {
                            true => format!("{described}.defaulted({value})"),
                            false => format!(
                                "(match {described} {{ __info if {} => {}, __info => __info }})",
                                held("true"),
                                held(&format!("__info.defaulted({value})"))
                            ),
                        };
                    }
                    format!("{described}{named}{hidden}")
                })
                .collect();
            format!("[{}]", described.join(", "))
        };
        let mut parts: Vec<String> = Vec::new();
        let kind = match item {
            ast::Item::Type(t) => match &t.body {
                ast::TypeBody::Record(declared) => {
                    parts.push(format!("fields: {}", fields(declared, None)));
                    "Record"
                }
                ast::TypeBody::Newtype(inner) => {
                    parts.push(format!("underlying: some({})", self.info_of(inner)));
                    "Newtype"
                }
                ast::TypeBody::Opaque => "Opaque",
            },
            ast::Item::Enum(e) => {
                let variants: Vec<String> = e
                    .variants
                    .iter()
                    .enumerate()
                    .map(|(ordinal, v)| {
                        let name = &v.name.name;
                        let (kind, elements, named) = match &v.payload {
                            ast::VariantPayload::Unit => ("Unit", "[]".to_string(), "[]".to_string()),
                            ast::VariantPayload::Tuple(types) => {
                                let elements: Vec<String> = types.iter().map(|t| self.info_of(t)).collect();
                                ("Tuple", format!("[{}]", elements.join(", ")), "[]".to_string())
                            }
                            ast::VariantPayload::Record(declared) => {
                                ("Record", "[]".to_string(), fields(declared, Some(ordinal)))
                            }
                        };
                        let annotated = if v.uses.is_empty() { String::new() } else { notes(2, ordinal, 0, "") };
                        let external = self::named(&v.annotations)
                            .map_or(String::new(), |name| format!(".externallyNamed({})", literal(&name)));
                        format!(
                            "{r}.VariantInfo.of({name:?}, {ordinal}, {r}.VariantPayloadKind.{kind}, {elements}, {named}){annotated}{}{external}",
                            documented(docs(self.sources, v.name.span))
                        )
                    })
                    .collect();
                parts.push(format!("variants: [{}]", variants.join(", ")));
                "Enum"
            }
            _ => "Opaque",
        };
        let (annotated, name) = match item {
            ast::Item::Type(t) => (!t.uses.is_empty(), Some(t.name.span)),
            ast::Item::Enum(e) => (!e.uses.is_empty(), Some(e.name.span)),
            _ => (false, None),
        };
        if let Some(docs) = name.and_then(|span| docs(self.sources, span)) {
            parts.push(format!("docs: some({})", literal(&docs)));
        }
        if annotated {
            parts.push(format!("annotations: __described[{target}]({r}.annotationsOf[{target}](0, 0, 0, \"\"))"));
        }
        let generics: Vec<String> = self.declared.generics.iter().map(|g| info(g)).collect();
        if !generics.is_empty() {
            parts.push(format!("generics: [{}]", generics.join(", ")));
        }
        let described: Vec<String> = methods
            .iter()
            .map(|m| {
                let receiver = if m.mutating { "Mut" } else { "Ref" };
                let params: Vec<String> = m
                    .params
                    .iter()
                    .enumerate()
                    .map(|(i, ty)| {
                        // Its index among all the parameters counts the receiver.
                        let annotated = if m.annotated_params[i] { notes(5, i + 1, 0, &m.name) } else { String::new() };
                        // A variadic parameter holds an array of what it takes.
                        let held = if m.variadic && i + 1 == m.params.len() { format!("Array[{ty}]") } else { ty.clone() };
                        format!(
                            "{r}.ParameterInfo.of({i}, {}, {r}.ParameterMode.Value, {:?}){annotated}",
                            info(&held),
                            m.names[i]
                        )
                    })
                    .collect();
                let annotated = if m.annotated { notes(4, 0, 0, &m.name) } else { String::new() };
                let described = format!(
                    "{r}.MethodInfo.of({:?}, {r}.ParameterMode.{receiver}, {r}.FunctionInfo.of([{}], {}, {}, false)){annotated}{}",
                    m.name,
                    params.join(", "),
                    info(&m.result),
                    m.variadic,
                    documented(m.docs.clone())
                );
                self.if_callable(m, described)
            })
            .collect();
        if !described.is_empty() {
            parts.push(format!("methods: [{}]", described.join(", ")));
        }
        let mut out = format!(
            "    fn reflectDescription(): {r}.TypeDescription {{\n        {r}.TypeDescription.of({r}.TypeKind.{kind})"
        );
        if !parts.is_empty() {
            out.push_str(" with {\n");
            for part in parts {
                out.push_str(&format!("            {part}\n"));
            }
            out.push_str("        }");
        }
        out.push_str("\n    }\n\n");
        out
    }

    /// `"a: {show(a)}, b: {show(b)}"`, for parts, the locals they are in
    /// and their types: one carried as it is shows as `<` its type `>`, and
    /// a `@secret` field, whose label is in `hidden`, as `<secret>`.
    fn shown(&self, parts: &[(String, String)], types: &[&ast::TypeExpr], hidden: &[&str], labels: bool) -> String {
        let r = self.alias;
        let shown: Vec<String> = parts
            .iter()
            .zip(types)
            .map(|((label, local), ty)| {
                let text = literal(&format!("<{}>", self.text(ty)));
                let value = if hidden.contains(&label.as_str()) {
                    "<secret>".to_string()
                } else if (self.opaque)(ty) {
                    text[1..text.len() - 1].to_string()
                } else {
                    let shown = format!("{r}.Reflect.reflectShow({local}, true)");
                    format!("{{{}}}", self.if_reflected(ty, shown, &text))
                };
                if labels { format!("{label}: {value}") } else { value }
            })
            .collect();
        shown.join(", ")
    }

    /// The fields of a record literal from the fields of `__value`.
    /// The fields of a record literal from a reflected value's; one it
    /// leaves out has its default, and a private one, which reflection does
    /// not show, always.
    fn converted(&self, fields: &[ast::FieldDecl], indent: &str) -> String {
        let mut out = String::new();
        for field in fields.iter().filter(|f| !f.private) {
            let name = &field.name.name;
            if let Some(default) = &field.default {
                let default = self.sources.slice(default.span);
                out.push_str(&format!(
                    "{indent}{name}: match __value.optional({name:?})? {{\n{indent}    some(__found) => __found.to()?\n{indent}    none => {default}\n{indent}}}\n"
                ));
            } else if self.optional(field) {
                out.push_str(&format!(
                    "{indent}{name}: match __value.optional({name:?})? {{\n{indent}    some(__found) => __found.to()?\n{indent}    none => none\n{indent}}}\n"
                ));
            } else {
                out.push_str(&format!("{indent}{name}: (__value.get({name:?})?).to()?\n"));
            }
        }
        out
    }

    fn reflect_record(&self, fields: &[ast::FieldDecl]) -> String {
        let (r, name) = (self.alias, &self.declared.name);
        let visible: Vec<&ast::FieldDecl> = fields.iter().filter(|f| !f.private).collect();
        let listed: Vec<String> = visible.iter().map(|f| self.if_held(&f.ty, format!("{:?}", f.name.name))).collect();
        let missing = format!("fail {r}.ReflectError.noField({name:?}, __name, [{}])", listed.join(", "));
        let mut out = format!(
            "    fn reflectGet(self, __name: String): {r}.Value ! {r}.ReflectError {{\n        match __name {{\n"
        );
        for f in &visible {
            let n = &f.name.name;
            let value = self.value_of(&f.ty, &format!("self.{n}"));
            out.push_str(&format!("            {}\n", self.held_arm(&f.ty, n, value)));
        }
        for f in &visible {
            out.push_str(&self.left_out_arm(&f.ty, &f.name.name, name, "            "));
        }
        out.push_str(&format!("            _ => {missing}\n        }}\n    }}\n\n"));
        out.push_str(&format!(
            "    fn reflectSet(mut self, __name: String, __value: {r}.Value): Unit ! {r}.ReflectError {{\n        match __name {{\n"
        ));
        for f in &visible {
            let n = &f.name.name;
            let set = if (self.opaque)(&f.ty) {
                self.opaque_error(name, n, &f.ty)
            } else {
                let set = format!("{{\n                self.{n} = __value.to()?\n            }}");
                self.if_built(&f.ty, n, name, set)
            };
            out.push_str(&format!("            {n:?} => {set}\n"));
        }
        out.push_str(&format!("            _ => {missing}\n        }}\n    }}\n\n"));
        out.push_str(&format!("    fn reflectFields(self): Array[{r}.Field]? {{\n        some([\n"));
        for f in &visible {
            let n = &f.name.name;
            let field = format!("{r}.Field {{ name: {n:?}, value: {} }}", self.value_of(&f.ty, &format!("self.{n}")));
            out.push_str(&format!("            {},\n", self.if_held(&f.ty, field)));
        }
        out.push_str("        ])\n    }\n\n");
        let parts: Vec<(String, String)> =
            visible.iter().map(|f| (f.name.name.clone(), format!("self.{}", f.name.name))).collect();
        let types: Vec<&ast::TypeExpr> = visible.iter().map(|f| &f.ty).collect();
        let text = if parts.is_empty() {
            name.clone()
        } else {
            format!("{name} {{{{ {} }}}}", self.shown(&parts, &types, &hidden_fields(fields), true))
        };
        out.push_str(&format!("    fn reflectShow(self, __nested: Bool): String {{\n        \"{text}\"\n    }}\n\n"));
        out.push_str(&format!("    fn reflectFrom(__value: {r}.Value): {} ! {r}.ReflectError {{\n", self.target()));
        if fields.iter().any(|f| f.private && f.default.is_none()) {
            out.push_str(&format!("        fail {r}.ReflectError.privateFields({name:?}, __value)\n"));
        } else if let Some(field) = self.unbuilt(fields) {
            out.push_str(&format!("        {}\n", self.opaque_error(name, &field.name.name, &field.ty)));
        } else {
            let parts: Vec<(&str, &ast::TypeExpr)> = visible.iter().map(|f| (f.name.name.as_str(), &f.ty)).collect();
            let made = format!("{name} {{\n{}        }}", self.converted(fields, "            "));
            out.push_str(&self.kept_if_built(&parts, &made, "        "));
        }
        out.push_str("    }\n\n");
        out
    }

    fn reflect_enum(&self, e: &ast::EnumDecl) -> String {
        let (r, name) = (self.alias, &self.declared.name);
        // A part that may not be `Copy` stays where it is.
        let held: Vec<&ast::TypeExpr> = e.variants.iter().flat_map(|v| payload_types(&v.payload)).collect();
        let lent = if held.iter().all(|ty| (self.copies)(ty)) { "" } else { "ref " };
        // Each variant's pattern binding its payload to `__part` locals, and
        // the payload's labels with their locals.
        let variants: Vec<Arm> = e
            .variants
            .iter()
            .map(|v| {
                let variant = v.name.name.as_str();
                let (pattern, parts) = match &v.payload {
                    ast::VariantPayload::Unit => (format!("{name}.{variant}"), Vec::new()),
                    ast::VariantPayload::Tuple(types) => {
                        let parts: Vec<(String, String)> =
                            (0..types.len()).map(|i| (i.to_string(), format!("__{i}"))).collect();
                        let locals: Vec<String> = parts.iter().map(|(_, l)| format!("{lent}{l}")).collect();
                        (format!("{name}.{variant}({})", locals.join(", ")), parts)
                    }
                    ast::VariantPayload::Record(fields) => {
                        let parts: Vec<(String, String)> =
                            fields.iter().map(|f| (f.name.name.clone(), format!("__field_{}", f.name.name))).collect();
                        let bound: Vec<String> = parts.iter().map(|(f, l)| format!("{f}: {lent}{l}")).collect();
                        (format!("{name}.{variant} {{ {} }}", bound.join(", ")), parts)
                    }
                };
                Arm { variant, pattern, parts, payload: &v.payload }
            })
            .collect();
        let record = |payload: &ast::VariantPayload| matches!(payload, ast::VariantPayload::Record(_));
        let arms = |body: ArmBody| -> String {
            let mut out = String::from("        match self {\n");
            for arm in &variants {
                out.push_str(&format!(
                    "            {} => {}\n",
                    arm.pattern,
                    body(arm.variant, &arm.parts, arm.payload)
                ));
            }
            out.push_str("        }\n");
            out
        };
        let mut out =
            format!("    fn reflectVariant(self): String? {{\n{}    }}\n\n", arms(&|v, _, _| format!("some({v:?})")));
        out.push_str(&format!(
            "    fn reflectElements(self): Array[{r}.Value]? {{\n{}    }}\n\n",
            arms(&|_, parts, payload| {
                if record(payload) {
                    return "some([])".into();
                }
                let types = payload_types(payload);
                let values: Vec<String> = parts.iter().zip(&types).map(|((_, l), ty)| self.value_of(ty, l)).collect();
                let values = format!("some([{}])", values.join(", "));
                // Each is told by its place, so all of them are given or none.
                let asked: Vec<String> = types.iter().filter(|ty| !crosses(ty)).map(|ty| self.text(ty)).collect();
                let held = |code: &str| match asked.as_slice() {
                    [only] => format!("__callable[{only}]({r}.opaqueOf, {code})"),
                    all => format!("__callable[({})]({r}.opaqueOf, {code})", all.join(", ")),
                };
                match asked.is_empty() {
                    true => values,
                    false => format!("match true {{ _ if {} => {}, _ => none }}", held("true"), held(&values)),
                }
            })
        ));
        out.push_str(&format!(
            "    fn reflectFields(self): Array[{r}.Field]? {{\n{}    }}\n\n",
            arms(&|_, parts, payload| {
                let fields: Vec<String> = if record(payload) {
                    parts
                        .iter()
                        .zip(payload_types(payload))
                        .map(|((f, l), ty)| {
                            let field = format!("{r}.Field {{ name: {f:?}, value: {} }}", self.value_of(ty, l));
                            self.if_held(ty, field)
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                format!("some([{}])", fields.join(", "))
            })
        ));
        let missing = |variant: &str, parts: &[(String, String)], payload: &ast::VariantPayload| {
            let listed: Vec<String> = parts
                .iter()
                .zip(payload_types(payload))
                .map(|((f, _), ty)| self.if_held(ty, format!("{f:?}")))
                .collect();
            format!("fail {r}.ReflectError.noField(\"{name}.{variant}\", __name, [{}])", listed.join(", "))
        };
        out.push_str(&format!(
            "    fn reflectGet(self, __name: String): {r}.Value ! {r}.ReflectError {{\n{}    }}\n\n",
            arms(&|variant, parts, payload| {
                let mut body = String::from("match __name {\n");
                for ((label, local), ty) in parts.iter().zip(payload_types(payload)) {
                    let arm = self.held_arm(ty, label, self.value_of(ty, local));
                    body.push_str(&format!("                {arm}\n"));
                }
                for ((label, _), ty) in parts.iter().zip(payload_types(payload)) {
                    body.push_str(&self.left_out_arm(ty, label, &format!("{name}.{variant}"), "                "));
                }
                body.push_str(&format!("                _ => {}\n            }}", missing(variant, parts, payload)));
                body
            })
        ));
        // Another payload takes the parts that stay out of the one there is.
        let set = |variant: &str, parts: &[(String, String)], payload: &ast::VariantPayload| {
            let owner = format!("{name}.{variant}");
            let mut body = String::from("match __name {\n");
            let types = payload_types(payload);
            for (index, (label, _)) in parts.iter().enumerate() {
                if (self.opaque)(types[index]) {
                    let failed = self.opaque_error(&owner, label, types[index]);
                    body.push_str(&format!("                {label:?} => {failed}\n"));
                    continue;
                }
                let values: Vec<String> = parts
                    .iter()
                    .enumerate()
                    .map(|(i, (f, l))| {
                        let value = if i == index { "__value.to()?".to_string() } else { l.clone() };
                        if record(payload) { format!("{f}: {value}") } else { value }
                    })
                    .collect();
                let rebuilt = if record(payload) {
                    format!("{name}.{variant} {{ {} }}", values.join(", "))
                } else {
                    format!("{name}.{variant}({})", values.join(", "))
                };
                let set = format!("{{\n                    self = {rebuilt}\n                }}");
                body.push_str(&format!(
                    "                {label:?} => {}\n",
                    self.if_built(types[index], label, &owner, set)
                ));
            }
            body.push_str(&format!("                _ => {}\n            }}", missing(variant, parts, payload)));
            body
        };
        let taken = |arm: &Arm| arm.pattern.replace("ref __", "__");
        let every: Vec<String> = variants
            .iter()
            .map(|arm| format!("            {} => {}\n", taken(arm), set(arm.variant, &arm.parts, arm.payload)))
            .collect();
        let every = format!("match self {{\n{}        }}", every.concat());
        // Of an enum that is not `Copy`, the parts of a variant that is.
        let some: Vec<String> = variants
            .iter()
            .map(|arm| {
                let types = payload_types(arm.payload);
                if types.iter().all(|ty| (self.copies)(ty)) {
                    return format!("            {} => {}\n", taken(arm), set(arm.variant, &arm.parts, arm.payload));
                }
                let mut body = String::from("match __name {\n");
                for ((label, _), ty) in arm.parts.iter().zip(&types) {
                    let failed = self.if_built(ty, label, &format!("{name}.{}", arm.variant), self.uncopied(name));
                    body.push_str(&format!("                {label:?} => {failed}\n"));
                }
                let missing = missing(arm.variant, &arm.parts, arm.payload);
                format!("            {} => {body}                _ => {missing}\n            }}\n", arm.pattern)
            })
            .collect();
        let set = match lent {
            "" => every,
            _ => self.if_copied(&held, every, &format!("match self {{\n{}        }}", some.concat())),
        };
        out.push_str(&format!(
            "    fn reflectSet(mut self, __name: String, __value: {r}.Value): Unit ! {r}.ReflectError {{\n        {set}\n    }}\n\n"
        ));
        out.push_str(&format!(
            "    fn reflectShow(self, __nested: Bool): String {{\n{}    }}\n\n",
            arms(&|variant, parts, payload| match payload {
                ast::VariantPayload::Unit => format!("{variant:?}"),
                ast::VariantPayload::Tuple(_) => {
                    format!("\"{variant}({})\"", self.shown(parts, &payload_types(payload), &[], false))
                }
                ast::VariantPayload::Record(fields) => {
                    let shown = self.shown(parts, &payload_types(payload), &hidden_fields(fields), true);
                    format!("\"{variant} {{{{ {shown} }}}}\"")
                }
            })
        ));
        out.push_str(&format!("    fn reflectFrom(__value: {r}.Value): {} ! {r}.ReflectError {{\n", self.target()));
        let mut made = String::from("match __value.variant() {\n");
        let wrong = format!("fail {r}.ReflectError.wrongType({name:?}, __value)");
        for v in &e.variants {
            let variant = &v.name.name;
            let body = match &v.payload {
                ast::VariantPayload::Unit => format!("{name}.{variant}"),
                ast::VariantPayload::Tuple(types) if types.iter().any(|t| (self.opaque)(t)) => {
                    let (index, ty) = types.iter().enumerate().find(|(_, t)| (self.opaque)(t)).unwrap();
                    self.opaque_error(&format!("{name}.{variant}"), &index.to_string(), ty)
                }
                ast::VariantPayload::Record(fields) if self.unbuilt(fields).is_some() => {
                    let field = self.unbuilt(fields).unwrap();
                    self.opaque_error(&format!("{name}.{variant}"), &field.name.name, &field.ty)
                }
                ast::VariantPayload::Tuple(types) => {
                    let items: Vec<String> = (0..types.len()).map(|i| format!("__items[{i}].to()?")).collect();
                    let built = format!(
                        "{{\n                let __items = __value.elements()\n                if __items.length() != {} {{\n                    {wrong}\n                }}\n                {name}.{variant}({})\n            }}",
                        types.len(),
                        items.join(", ")
                    );
                    let labels: Vec<String> = (0..types.len()).map(|i| i.to_string()).collect();
                    let parts: Vec<(&str, &ast::TypeExpr)> = labels.iter().map(String::as_str).zip(types).collect();
                    self.if_all_built(&parts, &format!("{name}.{variant}"), built)
                }
                ast::VariantPayload::Record(fields) => {
                    let built =
                        format!("{name}.{variant} {{\n{}            }}", self.converted(fields, "                "));
                    let parts: Vec<(&str, &ast::TypeExpr)> =
                        fields.iter().map(|f| (f.name.name.as_str(), &f.ty)).collect();
                    self.if_all_built(&parts, &format!("{name}.{variant}"), built)
                }
            };
            made.push_str(&format!("            some({variant:?}) => {body}\n"));
        }
        made.push_str(&format!("            _ => {wrong}\n        }}"));
        out.push_str(&format!("{}    }}\n\n", self.kept(&made, "        ")));
        out
    }

    /// `reflectCall` and `reflectCallMut`, when the type has methods to call.
    fn reflect_methods(&self, methods: &[Method]) -> String {
        if methods.is_empty() {
            return String::new();
        }
        let (r, name) = (self.alias, &self.declared.name);
        let listed: Vec<String> = methods.iter().map(|m| self.if_callable(m, format!("{:?}", m.name))).collect();
        let mut out = String::new();
        for (function, receiver) in [("reflectCall", "self"), ("reflectCallMut", "mut self")] {
            out.push_str(&format!(
                "    fn {function}({receiver}, __method: String, __args: Array[{r}.Value]): {r}.Value ! {r}.ReflectError {{\n        match __method {{\n"
            ));
            for method in methods {
                let m = &method.name;
                let guard = match self.always_callable(method) {
                    true => String::new(),
                    false => format!(" if {}", self.if_callable(method, "true".into())),
                };
                if method.mutating && receiver == "self" {
                    out.push_str(&format!(
                        "            {m:?}{guard} => fail {r}.ReflectError.needsMut({name:?}, __method)\n"
                    ));
                    continue;
                }
                // A call gives the arguments up to those with defaults, and
                // any more for a variadic parameter.
                let fixed = method.params.len() - usize::from(method.variadic);
                let arg =
                    |i: usize| if method.values[i] { format!("__args[{i}]") } else { format!("__args[{i}].to()?") };
                let mut arm = "match __args.length() {\n".to_string();
                let last = if method.variadic { fixed } else { fixed + 1 };
                for count in method.required..last {
                    let args: Vec<String> = (0..count).map(arg).collect();
                    arm.push_str(&format!("                {count} => {r}.valueOf(self.{m}({}))\n", args.join(", ")));
                }
                if method.variadic {
                    let mut args: Vec<String> = (0..fixed).map(arg).collect();
                    args.push("...__rest".into());
                    let rest = if method.values[fixed] {
                        format!("let __rest = __args.drop({fixed})")
                    } else {
                        format!(
                            "var __rest: Array[{}] = []\n                    for __arg in __args.drop({fixed}) {{\n                        __rest.push(__arg.to()?)\n                    }}",
                            method.params[fixed]
                        )
                    };
                    arm.push_str(&format!(
                        "                __count if __count >= {fixed} => {{\n                    {rest}\n                    {r}.valueOf(self.{m}({}))\n                }}\n",
                        args.join(", ")
                    ));
                }
                arm.push_str(&format!(
                    "                __count => fail {r}.ReflectError.arguments({name:?}, __method, {}, __count, optional: {}, variadic: {})\n            }}",
                    method.required,
                    fixed - method.required,
                    method.variadic
                ));
                out.push_str(&format!("            {m:?}{guard} => {}\n", self.if_callable(method, arm)));
            }
            for method in methods.iter().filter(|method| !self.always_callable(method)) {
                let m = &method.name;
                let why = match self.declared.generics.is_empty() && method.built {
                    true => "gives what is not `Send`",
                    false => "gives what is not `Send`, or asks more than its types have",
                };
                if !method.copies {
                    let message = format!("`{name}.{m}` gives what is not `Copy`, and reflection leaves it out");
                    out.push_str(&format!(
                        "            {m:?} if __uncallable[{}]({COPIED:?}, true) => {}\n",
                        method.result,
                        self.left_out("NoMethod", m, &message)
                    ));
                    let message = format!(
                        "`{name}.{m}` gives a `{}`, which has no `Reflect`, and reflection leaves it out",
                        method.result
                    );
                    out.push_str(&format!(
                        "            {m:?} if __uncallable[{}]({r}.typeOf, true) => {}\n",
                        method.result,
                        self.left_out("NoMethod", m, &message)
                    ));
                }
                let message = format!("`{name}.{m}` {why}, and reflection leaves it out");
                out.push_str(&format!(
                    "            {m:?} if __uncallable[{}]({m:?}, true) => {}\n",
                    self.target(),
                    self.left_out("NoMethod", m, &message)
                ));
            }
            out.push_str(&format!(
                "            _ => fail {r}.ReflectError.noMethod({name:?}, __method, [{}])\n        }}\n    }}\n\n",
                listed.join(", ")
            ));
        }
        out
    }
}
