//! The implementations of `protobuf.Message` and `protobuf.Enum` that the
//! compiler writes (standard library 14.12): for each record whose fields
//! carry `@protobuf.Field`, code that writes and reads it field by field
//! with the exact protobuf type of each, and for each enum whose variants
//! carry `@protobuf.Value`, its numbers. A field or variant that protobuf
//! cannot write is `E1910`, with what to write instead.

use crate::diag::Diagnostics;
use crate::lexer::literal;
use crate::modules::{ModuleSource, PackageInfo, Places};
use crate::source::{SourceMap, Span};
use crate::{ast, parser};
use std::fmt::Write;
use std::path::Path;

/// The alias a file imports a standard module under, if any.
fn alias_of(file: &ast::Module, module: &str) -> Option<String> {
    file.imports
        .iter()
        .find(|i| matches!(&i.path[..], [s, m] if s.name == "std" && m.name == module))
        .map(|i| i.alias.as_ref().unwrap_or(i.path.last().unwrap()).name.clone())
}

/// A use of an annotation of `std.protobuf` among some: `@protobuf.Field(1)`.
fn annotation<'a>(uses: &'a [ast::AnnotationUse], alias: &str, name: &str) -> Option<&'a ast::AnnotationUse> {
    uses.iter().find(|u| matches!(&u.path[..], [module, annotation] if module.name == alias && annotation.name == name))
}

/// How an annotation says to write a field.
struct Annotated {
    number: i64,
    encoding: String,
    packed: bool,
    /// Its name in the `.proto`, when it is not the field's.
    name: Option<String>,
}

/// What a value of a field's type is to protobuf.
#[derive(Clone)]
enum Kind {
    /// A scalar, by its protobuf type: `int32`, `sint64`, `string`...
    Scalar(&'static str),
    Timestamp,
    Duration,
    /// A `json.Value` as a `Value`, a `Struct` or a `ListValue`.
    Json(&'static str),
    /// A message, by its type as written, and whether it is a group.
    Message(String, bool),
    /// A protobuf enum, by its type as written.
    Enum(String),
    /// A `oneof`: each variant's name, number, kind and name in the
    /// `.proto`.
    OneOf(Vec<(String, i64, Kind, String)>),
}

/// The shape of a field: its kind once, or optional, repeated or a map.
enum Shape {
    Single(Kind),
    Optional(Kind),
    /// An optional scalar as a wrapper of `google.protobuf`.
    Wrapped(Kind),
    Repeated(Kind),
    Map(Kind, Kind),
    /// The field that keeps the fields the message does not know.
    Unknown,
}

/// The numbers from here down stand for those that could not be read.
const MISSED: i64 = -1;

/// Where a type is declared: its module and file.
struct Found<'a> {
    module: usize,
    file: &'a ast::Module,
    item: &'a ast::Item,
}

/// Writes the implementations of every module whose files import
/// `std.protobuf`.
pub fn derive(
    modules: &mut [ModuleSource],
    packages: &[PackageInfo],
    sources: &mut SourceMap,
    diags: &mut Diagnostics,
) {
    let places = Places::new(modules, packages);
    let constants = crate::meta::Constants::new(modules, packages, sources);
    let mut texts: Vec<Vec<String>> = modules.iter().map(|m| vec![String::new(); m.files.len()]).collect();
    for (module_index, module) in modules.iter().enumerate() {
        let implemented = crate::derive::implemented(module);
        let implemented = |of: &str, ty: &ast::Ident| implemented.contains(&(of.into(), ty.name.clone()));
        for (file_index, (file, _)) in module.files.iter().enumerate() {
            let Some(alias) = alias_of(file, "protobuf") else { continue };
            let generator = Generator {
                modules,
                places: &places,
                constants: &constants,
                module: module_index,
                file,
                alias: &alias,
                sources,
                within: &[],
            };
            let mut text = String::new();
            for item in &file.items {
                match item {
                    ast::Item::Type(t) => {
                        // A message may have no numbered field: it is empty,
                        // or has only a oneof, as a `.proto` file's may.
                        if let ast::TypeBody::Record(fields) = &t.body
                            && (fields.iter().any(|f| {
                                annotation(&f.uses, &alias, "Field").is_some()
                                    || annotation(&f.uses, &alias, "Unknown").is_some()
                            }) || annotation(&t.uses, &alias, "Name").is_some())
                            && !implemented("std.protobuf.Message", &t.name)
                            && let Some(code) = generator.message(t, fields, diags)
                        {
                            text.push_str(&code);
                        }
                    }
                    ast::Item::Enum(e) => {
                        if e.variants.iter().any(|v| annotation(&v.uses, &alias, "Value").is_some())
                            && !implemented("std.protobuf.Enum", &e.name)
                            && let Some(code) = generator.enumeration(e, diags)
                        {
                            text.push_str(&code);
                        }
                    }
                    _ => {}
                }
            }
            texts[module_index][file_index] = text;
        }
    }
    constants.leave(diags);
    for (module_index, module) in modules.iter_mut().enumerate() {
        for (file_index, (file, _)) in module.files.iter_mut().enumerate() {
            let text = std::mem::take(&mut texts[module_index][file_index]);
            if text.is_empty() {
                continue;
            }
            let name = format!("{}.protobuf.derived.to", module.path.join("."));
            let id = sources.add(Path::new(&name), text);
            sources.set_identity(id, format!("<derived>/{name}"), module.path.join("."));
            let generated = parser::parse_written(sources.file(id), diags);
            file.items.extend(generated.items);
        }
    }
}

struct Generator<'a> {
    modules: &'a [ModuleSource],
    places: &'a Places<'a>,
    /// The values of the constants that annotations name.
    constants: &'a crate::meta::Constants,
    module: usize,
    file: &'a ast::Module,
    /// The alias of `std.protobuf` in the file.
    alias: &'a str,
    sources: &'a SourceMap,
    /// The aliases and the `oneof` enums whose types it is reading, by the
    /// place of each: one met again has no end.
    within: &'a [Span],
}

impl Generator<'_> {
    fn text(&self, span: Span) -> String {
        self.sources.slice(span).to_string()
    }

    /// The number, encoding, packing and name an annotation gives. One that
    /// cannot be read is missed, with a value that breaks nothing in its place:
    /// for a number one that no other has, as `missed` finds.
    fn annotated(&self, uses: &[ast::AnnotationUse], name: &str) -> Option<Annotated> {
        let found = annotation(uses, self.alias, name)?;
        let mut annotated = Annotated { number: 0, encoding: "Default".into(), packed: true, name: None };
        // Those without a name are the fields in their order, whatever has one between.
        let mut fields = ["number", "encoding", "packed", "name"].into_iter();
        for arg in &found.args {
            let field = arg.name.as_ref().map_or_else(|| fields.next(), |name| Some(name.name.as_str()));
            let value = self.constants.read(&arg.value);
            match (field, &value.kind) {
                (Some("number"), _) => {
                    let number = crate::derive::written(value).and_then(|number| number.int());
                    annotated.number = number.unwrap_or_else(|| {
                        self.miss(&arg.value);
                        MISSED - i64::from(arg.value.span.start)
                    });
                }
                (Some("encoding"), ast::ExprKind::Path(path))
                    if path.iter().rev().nth(1).is_some_and(|owner| owner.name == "Encoding")
                        || not_an_encoding(&path.last().unwrap().name).is_none() =>
                {
                    annotated.encoding = path.last().unwrap().name.clone();
                }
                (Some("packed"), ast::ExprKind::Bool(packed)) => annotated.packed = *packed,
                (Some("name"), ast::ExprKind::None) => {}
                (Some("name"), _) if let Some(text) = value.literal_text() => annotated.name = Some(text),
                (Some("encoding" | "packed" | "name"), _) => self.miss(&arg.value),
                // The checker says that it is none of the annotation's.
                _ => {}
            }
        }
        Some(annotated)
    }

    fn miss(&self, argument: &ast::Expr) {
        self.constants.miss("std.protobuf", argument, self.sources);
    }

    /// Whether a number is in the place of one that could not be read.
    fn missed(&self, number: i64) -> bool {
        u32::try_from(MISSED - number).is_ok_and(|start| self.constants.missed(start))
    }

    /// The declaration a type names, in this module or one it imports.
    fn find(&self, ty: &ast::TypeExpr) -> Option<Found<'_>> {
        let ast::TypeKind::Path { segments, args } = &ty.kind else { return None };
        if !args.is_empty() {
            return None;
        }
        let names: Vec<&str> = segments.iter().map(|s| s.name.as_str()).collect();
        let (module, name) = match names.as_slice() {
            [name] => (self.module, *name),
            [alias, name] => {
                let import = self
                    .file
                    .imports
                    .iter()
                    .find(|i| i.alias.as_ref().unwrap_or(i.path.last().unwrap()).name == *alias)?;
                let path: Vec<&str> = import.path.iter().map(|i| i.name.as_str()).collect();
                let target = self.places.imported(self.module, &path)?;
                (target, *name)
            }
            _ => return None,
        };
        self.modules[module].files.iter().find_map(|(file, _)| {
            let item = file.items.iter().find(|item| match item {
                ast::Item::Type(t) => t.name.name == name,
                ast::Item::Enum(e) => e.name.name == name,
                ast::Item::Alias(a) => a.name.name == name,
                _ => false,
            })?;
            Some(Found { module, file, item })
        })
    }

    /// The standard module and name a type names, as `("time", "DateTime")`.
    fn standard(&self, ty: &ast::TypeExpr) -> Option<(String, String)> {
        let ast::TypeKind::Path { segments, args } = &ty.kind else { return None };
        let [alias, name] = &segments[..] else { return None };
        if !args.is_empty() {
            return None;
        }
        let import =
            self.file.imports.iter().find(|i| i.alias.as_ref().unwrap_or(i.path.last().unwrap()).name == alias.name)?;
        match &import.path[..] {
            // The alias `protobuf.JsonValue` is a `json.Value`.
            [std, module] if std.name == "std" && module.name == "protobuf" && name.name == "JsonValue" => {
                Some(("json".into(), "Value".into()))
            }
            [std, module] if std.name == "std" => Some((module.name.clone(), name.name.clone())),
            _ => None,
        }
    }

    /// `within`, with the declaration at `place`; where it is there already,
    /// what is `wrong` with it.
    fn inside(&self, place: Span, wrong: &str) -> Result<Vec<Span>, String> {
        if self.within.contains(&place) {
            return Err(format!("`{}` {wrong}", self.text(place)));
        }
        Ok([self.within, &[place]].concat())
    }

    /// The kind of a value of a type, written with an encoding; or why
    /// protobuf has none for it.
    fn kind(&self, ty: &ast::TypeExpr, encoding: &str) -> Result<Kind, String> {
        if let Some(message) = not_an_encoding(encoding) {
            return Err(message);
        }
        let plain = |name: &str| matches!(&ty.kind, ast::TypeKind::Path { segments, args } if args.is_empty() && segments.len() == 1 && segments[0].name == name);
        let bytes = matches!(&ty.kind, ast::TypeKind::Path { segments, args } if segments.len() == 1 && segments[0].name == "Array" && matches!(&args[..], [inner] if matches!(&inner.kind, ast::TypeKind::Path { segments, args } if args.is_empty() && segments.len() == 1 && segments[0].name == "Byte")));
        let scalar = |default: &'static str, zigzag: Option<&'static str>, fixed: Option<&'static str>| match encoding {
            "Default" | "Wrapper" => Ok(Kind::Scalar(default)),
            "ZigZag" => zigzag.map(Kind::Scalar).ok_or_else(|| format!("a `{default}` has no zigzag encoding")),
            "Fixed" => fixed.map(Kind::Scalar).ok_or_else(|| format!("a `{default}` has no fixed encoding")),
            other => Err(format!("`Encoding.{other}` does not go with a `{default}`")),
        };
        if plain("Int32") {
            return scalar("int32", Some("sint32"), Some("sfixed32"));
        }
        if plain("Int") || plain("Int64") {
            return scalar("int64", Some("sint64"), Some("sfixed64"));
        }
        if plain("UInt32") {
            return scalar("uint32", None, Some("fixed32"));
        }
        if plain("UInt") || plain("UInt64") {
            return scalar("uint64", None, Some("fixed64"));
        }
        for (name, protobuf) in
            [("Bool", "bool"), ("Float32", "float"), ("Float", "double"), ("Float64", "double"), ("String", "string")]
        {
            if plain(name) {
                return scalar(protobuf, None, None);
            }
        }
        if bytes {
            return scalar("bytes", None, None);
        }
        // An alias is its type, read where it is declared; a message or an
        // enum keeps the name written here.
        if let Some(Found { module, file, item: ast::Item::Alias(alias) }) = self.find(ty) {
            let protobuf = alias_of(file, "protobuf").unwrap_or_default();
            let within =
                self.inside(alias.name.span, "is an alias that comes back to itself: write the type it stands for")?;
            let declared = Generator { module, file, alias: &protobuf, within: &within, ..*self };
            let written = self.text(ty.span);
            return match declared.kind(&alias.target, encoding)? {
                Kind::Message(_, group) => Ok(Kind::Message(written, group)),
                Kind::Enum(_) => Ok(Kind::Enum(written)),
                kind => Ok(kind),
            };
        }
        if let Some((module, name)) = self.standard(ty) {
            return match (module.as_str(), name.as_str(), encoding) {
                ("time", "DateTime", "Default") => Ok(Kind::Timestamp),
                ("time", "Duration", "Default") => Ok(Kind::Duration),
                ("json", "Value", "Default") => Ok(Kind::Json("Value")),
                ("json", "Value", "Struct") => Ok(Kind::Json("Struct")),
                ("json", "Value", "List") => Ok(Kind::Json("List")),
                ("protobuf", "Any" | "Empty" | "FieldMask", "Default") => Ok(Kind::Message(self.text(ty.span), false)),
                _ => Err(format!("protobuf has no type for `{}`: {FIELD_TYPES}", self.text(ty.span))),
            };
        }
        let written = self.text(ty.span);
        match self.find(ty).map(|found| found.item) {
            Some(ast::Item::Type(t)) if matches!(t.body, ast::TypeBody::Record(_)) => match encoding {
                "Default" => Ok(Kind::Message(written, false)),
                "Group" => Ok(Kind::Message(written, true)),
                other => Err(format!("`Encoding.{other}` does not go with a message")),
            },
            Some(ast::Item::Enum(e))
                if e.variants.iter().any(|v| annotation(&v.uses, self.alias, "Value").is_some()) =>
            {
                Ok(Kind::Enum(written))
            }
            Some(ast::Item::Enum(e))
                if e.variants.iter().any(|v| annotation(&v.uses, self.alias, "Field").is_some()) =>
            {
                let (module, file) = self.find(ty).map_or((self.module, self.file), |found| (found.module, found.file));
                let within = self.inside(e.name.span, "holds itself with no message between: put it in one")?;
                let mut variants = Vec::new();
                for variant in &e.variants {
                    let Some(annotated) = self.annotated(&variant.uses, "Field") else {
                        return Err(format!(
                            "the variant `{}` of the `oneof` `{written}` needs `@{}.Field(number)`",
                            variant.name.name, self.alias
                        ));
                    };
                    let ast::VariantPayload::Tuple(types) = &variant.payload else {
                        return Err(format!(
                            "the variant `{}` of the `oneof` `{written}` holds one value: `{}(T)`",
                            variant.name.name, variant.name.name
                        ));
                    };
                    let [inner] = &types[..] else {
                        return Err(format!(
                            "the variant `{}` of the `oneof` `{written}` holds one value",
                            variant.name.name
                        ));
                    };
                    // The variant's type is written in the enum's file.
                    let generator = Generator { module, file, within: &within, ..*self };
                    let kind = generator.kind(inner, &annotated.encoding)?;
                    let qualified = match kind {
                        Kind::Message(name, group) if !name.contains('.') && written.contains('.') => {
                            let module = written.rsplit_once('.').map_or("", |(m, _)| m);
                            Kind::Message(format!("{module}.{name}"), group)
                        }
                        Kind::Enum(name) if !name.contains('.') && written.contains('.') => {
                            let module = written.rsplit_once('.').map_or("", |(m, _)| m);
                            Kind::Enum(format!("{module}.{name}"))
                        }
                        kind => kind,
                    };
                    // A variant's name in the `.proto`: its own, or the
                    // variant's in lowercase from its first letter.
                    let vname = &variant.name.name;
                    let proto = annotated.name.clone().unwrap_or_else(|| {
                        let mut chars = vname.chars();
                        chars.next().map_or_else(String::new, |c| c.to_lowercase().chain(chars).collect())
                    });
                    variants.push((vname.clone(), annotated.number, qualified, proto));
                }
                Ok(Kind::OneOf(variants))
            }
            _ => Err(format!(
                "protobuf has no type for `{written}`: {FIELD_TYPES}; an enum whose variants carry `@{0}.Value` is a protobuf enum, and one whose variants carry `@{0}.Field` a `oneof`",
                self.alias
            )),
        }
    }

    /// The shape of a field.
    fn shape(&self, field: &ast::FieldDecl, annotated: &Annotated) -> Result<Shape, String> {
        let encoding = annotated.encoding.as_str();
        if let Some(message) = not_an_encoding(encoding) {
            return Err(message);
        }
        let ty = &field.ty;
        if let Some((module, name)) = self.standard(ty)
            && module == "protobuf"
            && name == "UnknownFields"
        {
            return Ok(Shape::Unknown);
        }
        if encoding == "Wrapper" && !matches!(ty.kind, ast::TypeKind::Optional(_)) {
            return Err("`Encoding.Wrapper` goes with an optional value, `T?`".into());
        }
        match &ty.kind {
            ast::TypeKind::Optional(inner) => {
                if encoding == "Wrapper" {
                    return match self.kind(inner, "Default")? {
                        kind @ Kind::Scalar(_) => Ok(Shape::Wrapped(kind)),
                        _ => {
                            Err("`Encoding.Wrapper` goes with an optional number, `Bool`, `String` or `Array[Byte]`"
                                .into())
                        }
                    };
                }
                Ok(Shape::Optional(self.kind(inner, encoding)?))
            }
            ast::TypeKind::Path { segments, args } if segments.len() == 1 && segments[0].name == "Array" => {
                let [element] = &args[..] else { return Err("an `Array` has one type of element".into()) };
                if matches!(&element.kind, ast::TypeKind::Path { segments, args } if args.is_empty() && segments.len() == 1 && segments[0].name == "Byte")
                {
                    return Ok(Shape::Single(self.kind(ty, encoding)?));
                }
                match self.kind(element, encoding)? {
                    Kind::OneOf(..) => Err("a `oneof` is an optional field, `T?`, not an array".into()),
                    kind => Ok(Shape::Repeated(kind)),
                }
            }
            ast::TypeKind::Path { segments, args } if segments.len() == 1 && segments[0].name == "Map" => {
                let [key, value] = &args[..] else { return Err("a `Map` has a key and a value".into()) };
                let key = self.kind(key, "Default")?;
                if !matches!(key, Kind::Scalar(name) if !matches!(name, "float" | "double" | "bytes")) {
                    return Err("the key of a map is an integer, `Bool` or `String`".into());
                }
                match self.kind(value, encoding)? {
                    Kind::OneOf(..) => Err("the value of a map is not a `oneof`".into()),
                    value => Ok(Shape::Map(key, value)),
                }
            }
            _ => match self.kind(ty, encoding)? {
                Kind::OneOf(..) => Err("a `oneof` is an optional field: write its type as `T?`".into()),
                kind => Ok(Shape::Single(kind)),
            },
        }
    }

    fn message(&self, t: &ast::TypeDecl, fields: &[ast::FieldDecl], diags: &mut Diagnostics) -> Option<String> {
        let p = self.alias;
        let name = &t.name.name;
        if !t.generics.is_empty() {
            diags.error("E1910", t.name.span, "a protobuf message is a type without type parameters");
            return None;
        }
        let mut write = String::new();
        let mut locals = String::new();
        let mut arms = String::new();
        let mut checks = String::new();
        let mut parts = Vec::new();
        let mut unknown: Option<String> = None;
        let mut numbers: Vec<(i64, &str)> = Vec::new();
        // The JSON of the message, field by field, as the bytes are.
        let mut json_write = String::new();
        let mut json_arms = String::new();
        let mut aliases: Vec<(String, String)> = Vec::new();
        let mut failed = false;
        for field in fields {
            let fname = &field.name.name;
            let local = format!("__field_{fname}");
            // The field that keeps unknown fields needs no number, nor does
            // a `oneof`, whose variants have theirs.
            let plain = || Annotated { number: 0, encoding: "Default".into(), packed: true, name: None };
            // One with a variant that protobuf cannot write is one too, and its
            // shape says why.
            let numbered = |item: &ast::Item| matches!(item, ast::Item::Enum(e) if e.variants.iter().any(|v| annotation(&v.uses, p, "Field").is_some()));
            let oneof = matches!(&field.ty.kind, ast::TypeKind::Optional(inner)
                if self.find(inner).is_some_and(|found| numbered(found.item))
                    || matches!(self.kind(inner, "Default"), Ok(Kind::OneOf(_))));
            let Some(annotated) = self
                .annotated(&field.uses, "Field")
                .or_else(|| annotation(&field.uses, p, "Unknown").map(|_| plain()))
                .or_else(|| oneof.then(plain))
            else {
                if field.annotations.iter().any(|a| a.name.name == "ignore") && field.default.is_some() {
                    continue;
                }
                diags.error(
                    "E1910",
                    field.name.span,
                    format!("the field `{fname}` of the protobuf message `{name}` needs a number: write `@{p}.Field(n)` before it, or `@ignore` with a default value"),
                );
                failed = true;
                continue;
            };
            let shape = match self.shape(field, &annotated) {
                Ok(shape) => shape,
                Err(why) => {
                    diags.error("E1910", field.ty.span, format!("the field `{fname}`: {why}"));
                    failed = true;
                    continue;
                }
            };
            if let Shape::Unknown = shape {
                if annotation(&field.uses, p, "Unknown").is_none() {
                    diags.error("E1910", field.name.span, format!("a `{p}.UnknownFields` field is written `@{p}.Unknown {fname}: {p}.UnknownFields = {p}.UnknownFields {{}}`"));
                    failed = true;
                    continue;
                }
                unknown = Some(fname.clone());
                let _ = writeln!(write, "        __out.unknown(self.{fname})");
                let _ = writeln!(locals, "        var {local} = {p}.UnknownFields {{}}");
                parts.push(format!("{fname}: {local}"));
                continue;
            }
            // The numbers of the field, its own or its `oneof`'s.
            let owned: Vec<i64> = match &shape {
                Shape::Optional(Kind::OneOf(variants)) => variants.iter().map(|v| v.1).collect(),
                _ => vec![annotated.number],
            };
            for number in owned {
                if self.missed(number) {
                    continue;
                }
                if !(1..=536_870_911).contains(&number) || (19_000..=19_999).contains(&number) {
                    diags.error("E1910", field.name.span, format!("the field `{fname}` has the number {number}: a field number goes from 1 to 536870911, without 19000 to 19999, which protobuf keeps"));
                    failed = true;
                } else if let Some((_, other)) = numbers.iter().find(|(n, _)| *n == number) {
                    diags.error(
                        "E1910",
                        field.name.span,
                        format!("the field `{fname}` has the number {number}, which `{other}` has already"),
                    );
                    failed = true;
                }
                numbers.push((number, fname));
            }
            let default = field.default.as_ref().map(|d| self.text(d.span));
            let ty = self.text(field.ty.span);
            let number = annotated.number;
            // Its names in JSON: lowerCamel, or `@name`; and the `.proto`'s.
            let proto_name = annotated.name.clone().unwrap_or_else(|| fname.clone());
            let json = named(&field.annotations).unwrap_or_else(|| json_name(&proto_name));
            let field_keys = keys(&json, &mut aliases, &proto_name);
            let path = literal(&format!("$.{json}"));
            let named_field = format!("__out.field({}, {})", literal(&json), literal(&proto_name));
            match &shape {
                Shape::Single(kind) => {
                    let value = format!("self.{fname}");
                    match (&default, kind) {
                        // A field with its default value is not written, as
                        // proto3 does with its zeros.
                        (Some(default), Kind::Scalar(_) | Kind::Enum(_) | Kind::Json(_)) => {
                            let condition = match default.as_str() {
                                "\"\"" | "[]" => format!("not {value}.isEmpty()"),
                                _ => format!("{value} != ({default})"),
                            };
                            let _ = writeln!(
                                write,
                                "        if {condition} {{\n            {}\n        }}",
                                put(kind, number, &value)
                            );
                            let _ = writeln!(
                                json_write,
                                "        if {condition} {{\n            {named_field}\n            {}\n        }}",
                                json_put(kind, &value)
                            );
                        }
                        _ => {
                            let _ = writeln!(write, "        {}", put(kind, number, &value));
                            let _ = writeln!(json_write, "        {named_field}\n        {}", json_put(kind, &value));
                        }
                    }
                    json_arms.push_str(&json_arm(&field_keys, kind, &path, &local, default.is_none()));
                    match &default {
                        Some(default) => {
                            let _ = writeln!(locals, "        var {local}: {ty} = {default}");
                            arms.push_str(&self.arm(number, kind, fname, &local, false));
                            parts.push(format!("{fname}: {local}"));
                        }
                        None => {
                            let _ = writeln!(locals, "        var {local}: {ty}? = none");
                            arms.push_str(&self.arm(number, kind, fname, &local, true));
                            let _ = writeln!(
                                checks,
                                "        let {local}Read = match {local} {{\n            some(__value) => __value\n            none => fail __input.missing({fname:?})\n        }}"
                            );
                            parts.push(format!("{fname}: {local}Read"));
                        }
                    }
                }
                Shape::Optional(Kind::OneOf(variants)) => {
                    let _ = writeln!(
                        write,
                        "        match self.{fname} {{\n            some(__chosen) => match __chosen {{"
                    );
                    let _ = writeln!(
                        json_write,
                        "        match self.{fname} {{\n            some(__chosen) => match __chosen {{"
                    );
                    for (variant, number, kind, proto) in variants {
                        let enum_name = ty.trim_end_matches('?');
                        let _ = writeln!(
                            write,
                            "                {enum_name}.{variant}(__value) => {}",
                            put(kind, *number, "__value")
                        );
                        let json = json_name(proto);
                        let _ = writeln!(
                            json_write,
                            "                {enum_name}.{variant}(__value) => {{\n                    __out.field({}, {})\n                    {}\n                }}",
                            literal(&json),
                            literal(proto),
                            json_put(kind, "__value")
                        );
                        let read = json_read(kind, "__field", &literal(&format!("$.{json}")));
                        let arm = match kind {
                            Kind::Enum(_) => format!(
                                "                {} => match {read} {{\n                    some(__found) => {local} = some({enum_name}.{variant}(__found))\n                    none => {{}}\n                }}\n",
                                keys(&json, &mut aliases, proto)
                            ),
                            _ => format!(
                                "                {} => {local} = some({enum_name}.{variant}({read}))\n",
                                keys(&json, &mut aliases, proto)
                            ),
                        };
                        json_arms.push_str(&arm);
                    }
                    let _ = writeln!(json_write, "            }}\n            none => {{}}\n        }}");
                    let _ = writeln!(write, "            }}\n            none => {{}}\n        }}");
                    let _ = writeln!(locals, "        var {local}: {ty} = none");
                    for (variant, number, kind, _) in variants {
                        let enum_name = ty.trim_end_matches('?');
                        let read = self.read(kind, fname);
                        arms.push_str(&format!(
                            "                {number} => {local} = some({enum_name}.{variant}({read}))\n"
                        ));
                        if let Kind::Enum(_) = kind {
                            // A closed enum's unknown number leaves the `oneof` as it was.
                            let last = arms.rfind(&format!("                {number} =>")).unwrap_or(0);
                            arms.truncate(last);
                            arms.push_str(&format!(
                                "                {number} => match {read} {{\n                    some(__value) => {local} = some({enum_name}.{variant}(__value))\n                    none => {{}}\n                }}\n"
                            ));
                        }
                    }
                    parts.push(format!("{fname}: {local}"));
                }
                Shape::Optional(kind) => {
                    let _ = writeln!(
                        write,
                        "        match self.{fname} {{\n            some(__value) => {}\n            none => {{}}\n        }}",
                        put(kind, number, "__value")
                    );
                    let _ = writeln!(locals, "        var {local}: {ty} = {}", default.as_deref().unwrap_or("none"));
                    arms.push_str(&self.arm(number, kind, fname, &local, true));
                    parts.push(format!("{fname}: {local}"));
                    let _ = writeln!(
                        json_write,
                        "        match self.{fname} {{\n            some(__value) => {{\n                {named_field}\n                {}\n            }}\n            none => {{}}\n        }}",
                        json_put(kind, "__value")
                    );
                    json_arms.push_str(&json_arm(&field_keys, kind, &path, &local, true));
                }
                Shape::Wrapped(kind) => {
                    let Kind::Scalar(scalar) = kind else { unreachable!("a wrapper holds a scalar") };
                    let zero = zero(scalar);
                    let condition = match *scalar {
                        "string" | "bytes" => "not __value.isEmpty()".to_string(),
                        _ => format!("__value != {zero}"),
                    };
                    let _ = writeln!(
                        write,
                        "        match self.{fname} {{\n            some(__value) => {{\n                __out.begin({number})\n                if {condition} {{\n                    {}\n                }}\n                __out.end()\n            }}\n            none => {{}}\n        }}",
                        put(kind, 1, "__value")
                    );
                    let inner = ty.trim_end_matches('?');
                    let _ = writeln!(locals, "        var {local}: {ty} = {}", default.as_deref().unwrap_or("none"));
                    arms.push_str(&format!(
                        "                {number} => {{\n                    __input.enter({fname:?})?\n                    var __wrapped: {inner} = {zero}\n                    for {{\n                        match __input.next()? {{\n                            0 => break\n                            1 => __wrapped = {}\n                            _ => __input.skip()?\n                        }}\n                    }}\n                    {local} = some(__wrapped)\n                }}\n",
                        self.read(kind, fname)
                    ));
                    parts.push(format!("{fname}: {local}"));
                    let _ = writeln!(
                        json_write,
                        "        match self.{fname} {{\n            some(__value) => {{\n                {named_field}\n                {}\n            }}\n            none => {{}}\n        }}",
                        json_put(kind, "__value")
                    );
                    json_arms.push_str(&json_arm(&field_keys, kind, &path, &local, true));
                }
                Shape::Repeated(kind) => {
                    let packable = matches!(kind, Kind::Enum(_))
                        || matches!(kind, Kind::Scalar(s) if !matches!(*s, "string" | "bytes"));
                    if packable && annotated.packed {
                        let _ = writeln!(
                            write,
                            "        if not self.{fname}.isEmpty() {{\n            __out.begin({number})\n            for __value in self.{fname} {{\n                {}\n            }}\n            __out.end()\n        }}",
                            put(kind, 0, "__value")
                        );
                    } else {
                        let _ = writeln!(
                            write,
                            "        for __value in self.{fname} {{\n            {}\n        }}",
                            put(kind, number, "__value")
                        );
                    }
                    let _ = writeln!(locals, "        var {local}: {ty} = {}", default.as_deref().unwrap_or("[]"));
                    let read = self.read(kind, fname);
                    let push = match kind {
                        Kind::Enum(_) => format!(
                            "match {read} {{\n                    some(__value) => {local}.push(__value)\n                    none => {{}}\n                }}"
                        ),
                        _ => format!("{local}.push({read})"),
                    };
                    if packable {
                        arms.push_str(&format!(
                            "                {number} => if __input.isPacked() {{\n                    __input.enterPacked({fname:?})?\n                    for __input.more() {{\n                        {push}\n                    }}\n                }} else {{\n                    {push}\n                }}\n"
                        ));
                    } else {
                        arms.push_str(&format!("                {number} => {push}\n"));
                    }
                    parts.push(format!("{fname}: {local}"));
                    let _ = writeln!(
                        json_write,
                        "        if not self.{fname}.isEmpty() {{\n            {named_field}\n            __out.beginArray()\n            for __value in self.{fname} {{\n                {}\n            }}\n            __out.endArray()\n        }}",
                        json_put(kind, "__value")
                    );
                    let read = json_read(kind, "__item", &path);
                    let push = match kind {
                        Kind::Enum(_) => format!(
                            "match {read} {{\n                        some(__found) => {local}.push(__found)\n                        none => {{}}\n                    }}"
                        ),
                        _ => format!("{local}.push({read})"),
                    };
                    let _ = writeln!(
                        json_arms,
                        "                {field_keys} => {{\n                    for __item in __input.array(__field, {path})? {{\n                        {push}\n                    }}\n                }}"
                    );
                }
                Shape::Map(key, value) => {
                    let _ = writeln!(
                        write,
                        "        for (__key, __value) in {p}.entries(self.{fname}, __out.deterministic()) {{\n            __out.begin({number})\n            {}\n            {}\n            __out.end()\n        }}",
                        put(key, 1, "__key"),
                        put(value, 2, "__value")
                    );
                    let ast::TypeKind::Path { args, .. } = &field.ty.kind else { unreachable!("a map") };
                    let (key_ty, value_ty) = (self.text(args[0].span), self.text(args[1].span));
                    let Kind::Scalar(key_scalar) = key else { unreachable!("a key is a scalar") };
                    let _ = writeln!(locals, "        var {local}: {ty} = {}", default.as_deref().unwrap_or("[:]"));
                    let read_value = match value {
                        Kind::Enum(_) => format!("__entryValue = {}", self.read(value, fname)),
                        _ => format!("__entryValue = some({})", self.read(value, fname)),
                    };
                    arms.push_str(&format!(
                        "                {number} => {{\n                    __input.enter({fname:?})?\n                    var __entryKey: {key_ty} = {}\n                    var __entryValue: {value_ty}? = none\n                    for {{\n                        match __input.next()? {{\n                            0 => break\n                            1 => __entryKey = {}\n                            2 => {read_value}\n                            _ => __input.skip()?\n                        }}\n                    }}\n                    {local}[__entryKey] = match __entryValue {{\n                        some(__present) => __present\n                        none => {}\n                    }}\n                }}\n",
                        zero(key_scalar),
                        self.read(key, fname),
                        self.missing_value(value)
                    ));
                    parts.push(format!("{fname}: {local}"));
                    let _ = writeln!(
                        json_write,
                        "        if not self.{fname}.isEmpty() {{\n            {named_field}\n            __out.begin()\n            for (__key, __value) in {p}.entries(self.{fname}, true) {{\n                __out.key(\"{{__key}}\")\n                {}\n            }}\n            __out.end()\n        }}",
                        json_put(value, "__value")
                    );
                    let key_read = match *key_scalar {
                        "string" => "__entryKey".to_string(),
                        "bool" => format!("__input.boolKey(__entryKey, {path})?"),
                        scalar => format!("__input.{}(__input.text(__entryKey), {path})?", json_method(scalar)),
                    };
                    let read = json_read(value, "__entryValue", &path);
                    let put_entry = match value {
                        Kind::Enum(_) => format!(
                            "match {read} {{\n                        some(__found) => {local}[{key_read}] = __found\n                        none => {{}}\n                    }}"
                        ),
                        _ => format!("{local}[{key_read}] = {read}"),
                    };
                    let _ = writeln!(
                        json_arms,
                        "                {field_keys} => {{\n                    for (__entryKey, __entryValue) in __input.entries(__field, {path})? {{\n                        {put_entry}\n                    }}\n                }}"
                    );
                }
                Shape::Unknown => unreachable!("handled above"),
            }
        }
        if failed {
            return None;
        }
        let fallback = match &unknown {
            Some(field) => format!("__field_{field} = __input.keep(__field_{field})?"),
            None => "__input.skip()?".to_string(),
        };
        let full = literal(&self.full_name(&t.uses, name));
        // A field's `.proto` name becomes its JSON name, which the arms match.
        let (renaming, matched) = if aliases.is_empty() {
            (String::new(), "__key")
        } else {
            let mut renaming = String::from("            let __named = match __key {\n");
            for (from, to) in &aliases {
                let _ = writeln!(renaming, "                {} => {}", literal(from), literal(to));
            }
            renaming.push_str("                _ => __key\n            }\n");
            (renaming, "__named")
        };
        let mut out = format!("impl {p}.Message for {name} {{\n    fn writeTo(self, __out: {p}.Writer) {{\n");
        // A message's own fields first, then those it did not know.
        let (own, kept): (Vec<&str>, Vec<&str>) =
            write.lines().partition(|line| !line.trim_start().starts_with("__out.unknown("));
        for line in own.iter().chain(kept.iter()) {
            out.push_str(line);
            out.push('\n');
        }
        let _ = write!(
            out,
            "    }}\n\n    fn readFrom(__input: {p}.Reader): {name} ! {p}.ProtobufError {{\n{locals}        for {{\n            match __input.next()? {{\n                0 => break\n{arms}                _ => {fallback}\n            }}\n        }}\n{checks}        {name} {{ {} }}\n    }}\n\n    fn protobufName(): String {{\n        {full}\n    }}\n\n    fn writeJson(self, __out: {p}.JsonWriter): !{p}.ProtobufError {{\n        __out.begin()\n{json_write}        __out.end()\n    }}\n\n    fn readJson(__input: {p}.JsonReader, __document: {p}.JsonValue): {name} ! {p}.ProtobufError {{\n{locals}        for (__key, __field) in __input.fields(__document, \"$\")? {{\n{renaming}            match {matched} {{\n{json_arms}                _ => __input.unknown(__key, \"$\")?\n            }}\n        }}\n{checks}        {name} {{ {} }}\n    }}\n}}\n\n",
            parts.join(", "),
            parts.join(", ")
        );
        Some(out)
    }

    /// The value of a map's entry that has none: the zero of its type.
    fn missing_value(&self, kind: &Kind) -> String {
        let p = self.alias;
        match kind {
            Kind::Scalar(scalar) => zero(scalar).to_string(),
            Kind::Message(name, _) => format!("{p}.Message.readFrom[{name}]({p}.emptyReader())?"),
            Kind::Enum(name) => format!("{p}.Enum.fromNumber[{name}](0).expect(\"a protobuf enum has a value 0\")"),
            Kind::Timestamp => format!("{p}.epoch()"),
            // The file names `time.Duration` to have one.
            Kind::Duration => format!("{}.Duration.Zero", alias_of(self.file, "time").unwrap_or_else(|| "time".into())),
            Kind::Json(_) => format!("{p}.nullValue()"),
            Kind::OneOf(..) => unreachable!("a map holds no oneof"),
        }
    }

    /// The match arm that reads field `number` into `local`, wrapped in
    /// `some` when the local is optional.
    fn arm(&self, number: i64, kind: &Kind, name: &str, local: &str, optional: bool) -> String {
        let read = self.read(kind, name);
        match (kind, optional) {
            // A closed enum's unknown number leaves the field as it was.
            (Kind::Enum(_), true) => format!(
                "                {number} => match {read} {{\n                    some(__value) => {local} = some(__value)\n                    none => {{}}\n                }}\n"
            ),
            (Kind::Enum(_), false) => format!(
                "                {number} => match {read} {{\n                    some(__value) => {local} = __value\n                    none => {{}}\n                }}\n"
            ),
            (_, true) => format!("                {number} => {local} = some({read})\n"),
            (_, false) => format!("                {number} => {local} = {read}\n"),
        }
    }

    /// The expression that reads a value of a kind, after its tag; an
    /// enum's gives an option.
    fn read(&self, kind: &Kind, name: &str) -> String {
        match kind {
            Kind::Scalar(scalar) => format!("__input.{}({name:?})?", method(scalar)),
            Kind::Timestamp => format!("__input.timestamp({name:?})?"),
            Kind::Duration => format!("__input.duration({name:?})?"),
            Kind::Json(which) => format!("__input.json{which}({name:?})?"),
            Kind::Message(ty, false) => format!("__input.message[{ty}]({name:?})?"),
            Kind::Message(ty, true) => format!("__input.group[{ty}]({name:?})?"),
            Kind::Enum(ty) => format!("__input.enumValue[{ty}]({name:?})?"),
            Kind::OneOf(..) => unreachable!("a oneof is read by its variants"),
        }
    }

    /// The full name of a message: `@protobuf.Name`, or its own.
    fn full_name(&self, uses: &[ast::AnnotationUse], name: &str) -> String {
        let found = annotation(uses, self.alias, "Name").and_then(|found| found.args.first());
        let given = found.and_then(|arg| {
            let text = self.constants.read(&arg.value).literal_text();
            if text.is_none() {
                self.miss(&arg.value);
            }
            text
        });
        given.unwrap_or_else(|| name.to_string())
    }

    fn enumeration(&self, e: &ast::EnumDecl, diags: &mut Diagnostics) -> Option<String> {
        let p = self.alias;
        let name = &e.name.name;
        let mut numbers: Vec<(i64, &str)> = Vec::new();
        let mut open: Option<&str> = None;
        let mut failed = false;
        for variant in &e.variants {
            let vname = &variant.name.name;
            match (&variant.payload, self.annotated(&variant.uses, "Value")) {
                (ast::VariantPayload::Unit, Some(annotated)) => {
                    if !(-2_147_483_648..=2_147_483_647).contains(&annotated.number) {
                        diags.error("E1910", variant.name.span, format!("the value of `{vname}` is not an `Int32`"));
                        failed = true;
                    }
                    numbers.push((annotated.number, vname));
                }
                (ast::VariantPayload::Tuple(types), None)
                    if vname == "Unrecognized"
                        && matches!(&types[..], [ty] if matches!(&ty.kind, ast::TypeKind::Path { segments, args } if args.is_empty() && segments.len() == 1 && segments[0].name == "Int32")) =>
                {
                    open = Some(vname);
                }
                _ => {
                    diags.error(
                        "E1910",
                        variant.name.span,
                        format!("the variant `{vname}` of the protobuf enum `{name}` needs a number, `@{p}.Value(n)`; only `Unrecognized(Int32)`, which keeps the numbers the enum does not know, has none"),
                    );
                    failed = true;
                }
            }
        }
        if failed {
            return None;
        }
        let mut out = format!("impl {p}.Enum for {name} {{\n    fn number(self): Int32 {{\n        match self {{\n");
        for (number, variant) in &numbers {
            let _ = writeln!(out, "            {name}.{variant} => {number}");
        }
        if let Some(open) = open {
            let _ = writeln!(out, "            {name}.{open}(__number) => __number");
        }
        let _ = write!(
            out,
            "        }}\n    }}\n\n    fn fromNumber(__number: Int32): {name}? {{\n        match __number {{\n"
        );
        let mut seen = Vec::new();
        for (number, variant) in &numbers {
            if !seen.contains(number) {
                seen.push(*number);
                let _ = writeln!(out, "            {number} => some({name}.{variant})");
            }
        }
        match open {
            Some(open) => {
                let _ = writeln!(out, "            _ => some({name}.{open}(__number))");
            }
            None => out.push_str("            _ => none\n"),
        }
        out.push_str("        }\n    }\n");
        // Its values' names in the `.proto`, `@name` or the variant's, which
        // JSON writes and reads.
        let proto = |variant: &str| {
            e.variants
                .iter()
                .find(|v| v.name.name == variant)
                .and_then(|v| named(&v.annotations))
                .unwrap_or_else(|| variant.to_string())
        };
        let _ = write!(out, "\n    fn protobufValueName(self): String {{\n        match self {{\n");
        for (_, variant) in &numbers {
            let _ = writeln!(out, "            {name}.{variant} => {}", literal(&proto(variant)));
        }
        if let Some(open) = open {
            let _ = writeln!(out, "            {name}.{open}(__number) => \"{{__number}}\"");
        }
        let _ = write!(
            out,
            "        }}\n    }}\n\n    fn fromProtobufValueName(__name: String): {name}? {{\n        match __name {{\n"
        );
        for (_, variant) in &numbers {
            let _ = writeln!(out, "            {} => some({name}.{variant})", literal(&proto(variant)));
        }
        out.push_str("            _ => none\n        }\n    }\n}\n\n");
        Some(out)
    }
}

/// What a field may hold, for the errors that say it.
const FIELD_TYPES: &str = "a field holds an `Int32`, `Int`, `UInt32`, `UInt`, `Float32`, `Float`, `Bool`, `String` or `Array[Byte]`, a message, a protobuf enum, `time.DateTime`, `time.Duration` or `json.Value`";

/// The statement that writes a value of a kind as field `number`.
fn put(kind: &Kind, number: i64, value: &str) -> String {
    match kind {
        Kind::Scalar(scalar) => format!("__out.{}({number}, {value})", method(scalar)),
        Kind::Timestamp => format!("__out.timestamp({number}, {value})"),
        Kind::Duration => format!("__out.duration({number}, {value})"),
        Kind::Json(which) => format!("__out.json{which}({number}, {value})"),
        Kind::Message(_, false) => format!("__out.message({number}, {value})"),
        Kind::Message(_, true) => format!("__out.group({number}, {value})"),
        Kind::Enum(_) => format!("__out.enumValue({number}, {value})"),
        Kind::OneOf(..) => unreachable!("a oneof is written by its variants"),
    }
}

/// The method of `Writer` and `Reader` for a scalar.
fn method(scalar: &str) -> &'static str {
    match scalar {
        "int32" => "int32",
        "int64" => "int64",
        "uint32" => "uint32",
        "uint64" => "uint64",
        "sint32" => "sint32",
        "sint64" => "sint64",
        "fixed32" => "fixed32",
        "fixed64" => "fixed64",
        "sfixed32" => "sfixed32",
        "sfixed64" => "sfixed64",
        "bool" => "bool",
        "float" => "float",
        "double" => "double",
        "string" => "string",
        _ => "bytes",
    }
}

/// The zero of a scalar's type.
fn zero(scalar: &str) -> &'static str {
    match scalar {
        "bool" => "false",
        "float" | "double" => "0.0",
        "string" => "\"\"",
        "bytes" => "[]",
        _ => "0",
    }
}

/// The text of `@name("text")` among a field's annotations.
fn named(annotations: &[ast::Annotation]) -> Option<String> {
    annotations.iter().find(|a| a.name.name == "name").and_then(|a| match &a.argument {
        Some(ast::AnnotationArg::Text(text)) => Some(text.clone()),
        _ => None,
    })
}

/// A field's name in JSON, as protoc gives it: `user_id` is `userId`.
fn json_name(name: &str) -> String {
    let mut out = String::new();
    let mut upper = false;
    for c in name.chars() {
        if c == '_' {
            upper = true;
        } else if upper {
            out.push(c.to_ascii_uppercase());
            upper = false;
        } else {
            out.push(c);
        }
    }
    out
}

/// The pattern of a field's key in JSON, its JSON name; its `.proto` name,
/// which reading takes too, becomes it first.
fn keys(json: &str, aliases: &mut Vec<(String, String)>, proto: &str) -> String {
    if json != proto && !aliases.iter().any(|(from, _)| from == proto) {
        aliases.push((proto.to_string(), json.to_string()));
    }
    literal(json)
}

/// The method of `JsonWriter` and `JsonReader` for a scalar.
fn json_method(scalar: &str) -> &'static str {
    match scalar {
        "int32" | "sint32" | "sfixed32" => "int32",
        "uint32" | "fixed32" => "uint32",
        "int64" | "sint64" | "sfixed64" => "int64",
        "uint64" | "fixed64" => "uint64",
        "bool" => "bool",
        "float" => "float",
        "double" => "double",
        "string" => "string",
        _ => "bytes",
    }
}

/// The statement that writes a value of a kind as JSON.
fn json_put(kind: &Kind, value: &str) -> String {
    match kind {
        Kind::Scalar(scalar) => format!("__out.{}({value})", json_method(scalar)),
        Kind::Timestamp => format!("__out.timestamp({value})"),
        Kind::Duration => format!("__out.duration({value})"),
        Kind::Json(_) => format!("__out.jsonValue({value})"),
        Kind::Message(..) => format!("__out.message({value})?"),
        Kind::Enum(_) => format!("__out.enumValue({value})"),
        Kind::OneOf(..) => unreachable!("a oneof is written by its variants"),
    }
}

/// The expression that reads a value of a kind from the JSON in `value`;
/// an enum's gives an option. `path` is a literal, as [`json_arm`]'s.
fn json_read(kind: &Kind, value: &str, path: &str) -> String {
    match kind {
        Kind::Scalar(scalar) => format!("__input.{}({value}, {path})?", json_method(scalar)),
        Kind::Timestamp => format!("__input.timestamp({value}, {path})?"),
        Kind::Duration => format!("__input.duration({value}, {path})?"),
        Kind::Json(_) => value.to_string(),
        Kind::Message(ty, _) => format!("__input.message[{ty}]({value}, {path})?"),
        Kind::Enum(ty) => format!("__input.enumValue[{ty}]({value}, {path})?"),
        Kind::OneOf(..) => unreachable!("a oneof is read by its variants"),
    }
}

/// The match arm that reads a field of JSON into `local`, wrapped in
/// `some` when the local is optional.
fn json_arm(keys: &str, kind: &Kind, path: &str, local: &str, optional: bool) -> String {
    let read = json_read(kind, "__field", path);
    match (kind, optional) {
        (Kind::Enum(_), true) => format!(
            "                {keys} => match {read} {{\n                    some(__found) => {local} = some(__found)\n                    none => {{}}\n                }}\n"
        ),
        (Kind::Enum(_), false) => format!(
            "                {keys} => match {read} {{\n                    some(__found) => {local} = __found\n                    none => {{}}\n                }}\n"
        ),
        (_, true) => format!("                {keys} => {local} = some({read})\n"),
        (_, false) => format!("                {keys} => {local} = {read}\n"),
    }
}

/// Why a name is none of the variants of `protobuf.Encoding`, with the one
/// meant when only its case differs.
fn not_an_encoding(name: &str) -> Option<String> {
    const ENCODINGS: [&str; 7] = ["Default", "ZigZag", "Fixed", "Group", "Wrapper", "Struct", "List"];
    if ENCODINGS.contains(&name) {
        return None;
    }
    Some(match ENCODINGS.iter().find(|encoding| encoding.eq_ignore_ascii_case(name)) {
        Some(meant) => format!("there is no `Encoding.{name}`: write `Encoding.{meant}`"),
        None => format!("there is no `Encoding.{name}`: the encodings are `{}`", ENCODINGS.join("`, `")),
    })
}
