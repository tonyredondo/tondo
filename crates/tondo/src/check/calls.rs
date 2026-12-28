//! Calls: generic, method, language, trait and dot calls, function values, arguments.

use super::statements::Passed;
use super::*;

/// How a function form calls what it names, given the closure's parameters
/// and the modes they are passed in.
type FormCall<'a> = Box<dyn Fn(Vec<ast::Expr>, &[ast::Mode]) -> ast::Expr + 'a>;

/// What a method is before any trait is asked for it.
pub(super) enum Before {
    /// Of a vector's lanes (18.11).
    Lanes,
    Number(&'static crate::numbers::Entry),
    /// Of a tuple with tasks, by its items.
    Tuple(Vec<Ty>),
    /// Of an array of tasks, by the prelude's function that it is.
    Tasks(&'static str),
    /// One that the type declares.
    Own(FnId),
    /// One of `Iterator`'s, by its place and the element.
    Iterator(usize, Ty),
    /// One that the language gives.
    Language,
}

impl<'a> Checker<'a> {
    /// `value.method[T](...)`: a method's own type parameters, given; its
    /// type's come from the value.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn generic_method_call(
        &mut self,
        cx: &mut FnCx,
        receiver: &ast::Expr,
        method: &ast::Ident,
        type_args: &[ast::TypeExpr],
        args: &[ast::Arg],
        expected: Option<Ty>,
        span: Span,
    ) -> hir::Expr {
        let value = self.expr(cx, receiver, None);
        let types: Vec<Ty> = type_args.iter().map(|t| self.resolve_type(t)).collect();
        if value.ty == Ty::ERROR {
            return Self::error_expr(span);
        }
        if self.vectored(value.ty).is_some() {
            return self.simd_converted(value, method, &types, args, span);
        }
        let key = self.owner_key(value.ty);
        let Some(&id) = self.methods.get(&(key, method.name.clone())) else {
            let message = format!(
                "{} has no method `{}` with type parameters of its own: call it as `value.{}(...)`",
                self.display(value.ty),
                method.name,
                method.name
            );
            self.diags.error("E1104", span, message);
            return Self::error_expr(span);
        };
        self.index_refer(method, crate::index::Key::Fn(id.0));
        self.check_method_visible(id, method.span);
        let signature = self.signatures[id.0 as usize].clone();
        // The owner's own parameters come first: a generic type's, or an
        // intrinsic one's, as `T` of `Array[T]`.
        let owner = match self.types.instance_of(key) {
            Some((template, _)) => self.types.template(template).params.len(),
            None => match self.types.kind(value.ty) {
                TyKind::Array(_) | TyKind::Deque(_) | TyKind::Set(_) | TyKind::Option(_) => 1,
                TyKind::Map(..) | TyKind::Result(..) => 2,
                _ => 0,
            },
        };
        let own = &signature.generics[owner.min(signature.generics.len())..];
        if own.len() != types.len() {
            let message = match own.len() {
                0 => format!("`{0}` takes no type arguments: call it as `value.{0}(...)`", method.name),
                n => format!("`{}` takes {n} type argument(s), and {} are given", method.name, types.len()),
            };
            self.diags.error("E1104", span, message);
            return Self::error_expr(span);
        }
        let prebound = own.iter().copied().zip(types).collect();
        self.dot_call(cx, Callee::Fn(id), signature, prebound, value, method, args, expected, span)
    }

    /// Type arguments given to what takes none: a path of an unknown name,
    /// as a module not imported, says so; any other, that it takes none.
    pub(super) fn not_generic(&mut self, cx: &FnCx, segments: &[ast::Ident], span: Span) -> hir::Expr {
        let first = segments[0].name.as_str();
        if self.lookup(cx, first).is_some()
            || self.visible_capture(cx, first)
            || self.names.contains_key(first)
            || self.intrinsic_owner(first).is_some()
            || self.type_named(first).is_some()
        {
            let path = segments.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(".");
            let message = format!("`{path}` takes no type arguments: call it as `{path}(...)`");
            self.diags.error("E1104", span, message);
        } else {
            self.unknown_name(cx, first, segments[0].span);
        }
        Self::error_expr(span)
    }

    /// A path with type arguments written before `.name(...)`: `Box[Float]`,
    /// which parses as an index, or `Pair[Int, String]`.
    fn typed_receiver(receiver: &ast::Expr) -> Option<(&[ast::Ident], Vec<ast::TypeExpr>)> {
        let (base, written) = match &receiver.kind {
            ast::ExprKind::Index { base, index } => (base, vec![Self::type_of_expr(index)?]),
            ast::ExprKind::Generic { base, args } => (base, args.clone()),
            _ => return None,
        };
        let ast::ExprKind::Path(segments) = &base.kind else { return None };
        Some((segments, written))
    }

    /// The generic type and its type arguments written before `.name(...)`:
    /// `Box[Float]`, which parses as an index, or `Pair[Int, String]`.
    fn explicit_owner(&mut self, cx: &FnCx, receiver: &ast::Expr) -> Option<(crate::types::TemplateId, Vec<Ty>)> {
        let (base, written) = match &receiver.kind {
            ast::ExprKind::Index { base, index } => (base, vec![Self::type_of_expr(index)?]),
            ast::ExprKind::Generic { base, args } => (base, args.clone()),
            _ => return None,
        };
        let ast::ExprKind::Path(segments) = &base.kind else { return None };
        let first = segments[0].name.as_str();
        if self.lookup(cx, first).is_some()
            || self.visible_capture(cx, first)
            || matches!(self.names.get(first), Some(ModuleName::Const(_)))
        {
            return None;
        }
        let name = segments.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(".");
        let Some(&TypeName::Template(template)) = self.type_names.get(&name) else { return None };
        Some((template, written.iter().map(|t| self.resolve_type(t)).collect()))
    }

    /// `Box[Float].name(...)`: the function `name` of `Box`, with `T` given.
    #[allow(clippy::too_many_arguments)]
    fn owner_call(
        &mut self,
        cx: &mut FnCx,
        template: crate::types::TemplateId,
        given: Vec<Ty>,
        method: &ast::Ident,
        args: &[ast::Arg],
        expected: Option<Ty>,
        span: Span,
    ) -> hir::Expr {
        let declared = self.types.template(template);
        let (params, name) = (declared.params.clone(), declared.name.clone());
        if params.len() != given.len() {
            let message = format!("`{name}` takes {} type argument(s), and {} are given", params.len(), given.len());
            self.diags.error("E1104", span, message);
            return Self::error_expr(span);
        }
        let owner = self.types.instantiate(template, params);
        let Some(id) = self.methods.get(&(owner, method.name.clone())).copied() else {
            let message = format!("`{name}` has no operation named `{}`", method.name);
            self.diags.error("E1001", method.span, message);
            return Self::error_expr(span);
        };
        self.index_refer(method, crate::index::Key::Fn(id.0));
        self.check_method_visible(id, span);
        let signature = self.signatures[id.0 as usize].clone();
        let prebound = signature.generics.iter().copied().zip(given).collect();
        let target = CallTarget { prebound, ..CallTarget::new(Callee::Fn(id), signature, expected) };
        self.call_signature(cx, target, None, args, span)
    }

    /// `Array[T]()` and `Array.withCapacity[T](capacity)`.
    pub(super) fn generic_call(
        &mut self,
        cx: &mut FnCx,
        base: &ast::Expr,
        type_args: &[ast::TypeExpr],
        args: &[ast::Arg],
        expected: Option<Ty>,
        span: Span,
    ) -> hir::Expr {
        // `value.cast[U]()` of any expression, such as a call's result.
        if let ast::ExprKind::Field(receiver, method) = &base.kind
            && matches!(method.name.as_str(), "cast" | "toPointer" | "toFunction")
        {
            let receiver = self.expr(cx, receiver, None);
            let types: Vec<Ty> = type_args.iter().map(|t| self.resolve_type(t)).collect();
            return self.raw(cx, receiver, method, types, args, span);
        }
        if let ast::ExprKind::Field(receiver, method) = &base.kind {
            return self.generic_method_call(cx, receiver, method, type_args, args, expected, span);
        }
        let ast::ExprKind::Path(segments) = &base.kind else {
            return self.unsupported_expr(span, "generic calls");
        };
        let names: Vec<&str> = segments.iter().map(|s| s.name.as_str()).collect();
        // The annotations of a type, for a derived reflection: it takes no
        // value, so the type need not be `Copy`.
        if let (["__described"], [_], [described]) = (names.as_slice(), type_args, args)
            && self.sources.file_of(span.start).derived()
        {
            let outer = std::mem::replace(&mut self.described, true);
            let described = self.expr(cx, &described.value, expected);
            self.described = outer;
            return described;
        }
        // What the reflection of a generic type leaves out (`ReflectOp`).
        if let ([op @ ("__callable" | "__uncallable" | "__displayed" | "__implemented")], [ty], [first, second]) =
            (names.as_slice(), type_args, args)
            && self.sources.file_of(span.start).derived()
        {
            // A type that is not there is told where the program writes it.
            let told = self.diags.list.len();
            let ty = self.resolve_type(ty);
            self.diags.list.truncate(told);
            let op = match *op {
                "__callable" => hir::ReflectOp::Callable,
                "__uncallable" => hir::ReflectOp::Uncallable,
                "__implemented" => hir::ReflectOp::Implemented,
                _ => hir::ReflectOp::Displayed,
            };
            // One inside what another leaves out is left out with it.
            let outer = self.left_out;
            self.left_out |= op != hir::ReflectOp::Displayed;
            let mut values = match op {
                hir::ReflectOp::Displayed | hir::ReflectOp::Implemented => vec![self.expr(cx, &first.value, None)],
                _ => match self.reflected_call(ty, first) {
                    Some(called) => called,
                    None => {
                        self.left_out = outer;
                        return Self::error_expr(span);
                    }
                },
            };
            let expected = if op == hir::ReflectOp::Implemented { Some(values[0].ty) } else { expected };
            let second = self.expr(cx, &second.value, expected);
            self.left_out = outer;
            let result = second.ty;
            values.push(second);
            return Self::mk(hir::ExprKind::Reflect(op, ty, values), result, span);
        }
        // `pointer.cast[U]()`, `address.toPointer[T]()` and their qualified
        // forms `Pointer.cast[U](pointer)` and `UInt64.toPointer[T](address)`.
        // `record.field.cast[U]()`: a receiver of several segments.
        let value = self.lookup(cx, names[0]).is_some()
            || self.visible_capture(cx, names[0])
            || self.value_named(cx, segments).is_some_and(|n| names.len() > n);
        if names.len() > 2 && matches!(names[names.len() - 1], "cast" | "toPointer" | "toFunction") && value {
            let (method, prefix) = segments.split_last().unwrap();
            let receiver_span = prefix[0].span.to(prefix.last().unwrap().span);
            let receiver = ast::Expr { kind: ast::ExprKind::Path(prefix.to_vec()), span: receiver_span };
            let receiver = self.expr(cx, &receiver, None);
            let types: Vec<Ty> = type_args.iter().map(|t| self.resolve_type(t)).collect();
            return self.raw(cx, receiver, method, types, args, span);
        }
        if let [first, method @ ("cast" | "toPointer" | "toFunction")] = names.as_slice() {
            let raw = match *first {
                "Pointer" | "UInt" | "UInt64" if self.lookup(cx, first).is_none() => None,
                _ if self.lookup(cx, first).is_some() || self.visible_capture(cx, first) => {
                    let receiver =
                        ast::Expr { kind: ast::ExprKind::Path(vec![segments[0].clone()]), span: segments[0].span };
                    Some(self.expr(cx, &receiver, None))
                }
                _ => return self.not_generic(cx, segments, span),
            };
            let types: Vec<Ty> = type_args.iter().map(|t| self.resolve_type(t)).collect();
            let method = ast::Ident { name: (*method).to_string(), span: segments[1].span };
            return match raw {
                Some(receiver) => self.raw(cx, receiver, &method, types, args, span),
                None => {
                    let [first, rest @ ..] = args else { return self.arity_error(span, 1, 0) };
                    let receiver = self.expr(cx, &first.value, None);
                    self.raw(cx, receiver, &method, types, rest, span)
                }
            };
        }
        // `value.method[T](...)` of a value a name gives: a local, a constant
        // or a context's field, as `value.field.method[T](...)`.
        if names.len() >= 2 && value {
            let (method, prefix) = segments.split_last().unwrap();
            let receiver_span = prefix[0].span.to(prefix.last().unwrap().span);
            let receiver = ast::Expr { kind: ast::ExprKind::Path(prefix.to_vec()), span: receiver_span };
            return self.generic_method_call(cx, &receiver, method, type_args, args, expected, span);
        }
        if let [trait_name, _] = names.as_slice()
            && let Some(&trait_id) = self.trait_names.get(trait_name)
            && !self.names.contains_key(trait_name)
            && !self.type_params.iter().any(|(name, _)| name == trait_name)
        {
            let explicit: Vec<Ty> = type_args.iter().map(|t| self.resolve_type(t)).collect();
            self.index_refer(&segments[0], crate::index::Key::Trait(trait_id.0));
            return self.trait_call(cx, trait_id, &segments[1], explicit, args, expected, span);
        }
        if let [name] = names.as_slice()
            && !self.bound(cx, name)
            && let Some(ModuleName::Fn(id)) = self.names.get(name).copied()
        {
            let explicit = type_args.iter().map(|t| self.resolve_type(t)).collect();
            let signature = self.signatures[id.0 as usize].clone();
            let target = CallTarget { explicit, ..CallTarget::new(Callee::Fn(id), signature, expected) };
            return self.call_signature(cx, target, None, args, span);
        }
        if let ["channel"] = names.as_slice()
            && self.lookup(cx, "channel").is_none()
        {
            return self.channel(cx, type_args, args, span);
        }
        if let ["Ref"] = names.as_slice()
            && self.lookup(cx, "Ref").is_none()
        {
            let [value] = type_args else {
                self.diags.error("E1104", span, "`Ref` takes one type argument: `Ref[T](value)`");
                return Self::error_expr(span);
            };
            let value = self.resolve_type(value);
            return self.ref_new(cx, args, Some(value), expected, span);
        }
        // `memory.take[T](pointer)`: the value, moved out of the memory.
        if let [module, "take"] = names.as_slice()
            && !self.bound(cx, module)
            && let Some(ModuleName::Module(StdModule::InternalMemory)) = self.names.get(module)
        {
            let ([ty], [arg]) = (type_args, args) else {
                self.diags.error("E1104", span, "`take` takes one type argument and a pointer");
                return Self::error_expr(span);
            };
            let ty = self.resolve_type(ty);
            let pointer = self.types.intern(TyKind::Pointer(ty));
            let value = self.expr(cx, &arg.value, Some(pointer));
            let value = self.coerce(value, pointer);
            if !cx.unsafe_region {
                self.diags.error("E1701", span, "`take` is a raw operation: write it inside `unsafe { ... }`");
            }
            return Self::mk(hir::ExprKind::Pointer(hir::PointerOp::Take, vec![value]), ty, span);
        }
        // `memory.sizeOf[T]()` and `memory.alignOf[T]()`, which `std.ffi` exposes.
        if let [module, query @ ("sizeOf" | "alignOf")] = names.as_slice()
            && !self.bound(cx, module)
            && let Some(ModuleName::Module(StdModule::InternalMemory)) = self.names.get(module)
        {
            let [ty] = type_args else {
                self.diags.error("E1104", span, format!("`{query}` takes one type argument"));
                return Self::error_expr(span);
            };
            if !args.is_empty() {
                return self.arity_error(span, 0, args.len());
            }
            let ty = self.resolve_type(ty);
            if self.types.c_layout(ty).is_some_and(|l| l.opaque) {
                let message = format!("{} is opaque: C alone knows its size", self.display(ty));
                self.diags.error("E1703", span, message);
            }
            return Self::mk(hir::ExprKind::Layout(ty, *query == "alignOf"), Ty::INT, span);
        }
        // `native.unbox[T](box)`, `native.is[T](box)` and `native.typeName[T]()`
        // of `std.internal.reflect`, which `std.reflect` is written on.
        if let [module, op @ ("unbox" | "is" | "typeName" | "identity" | "capabilities")] = names.as_slice()
            && !self.bound(cx, module)
            && let Some(ModuleName::Module(StdModule::InternalReflect)) = self.names.get(module)
        {
            let boxed = self.types.handle(Handle::ReflectBox, Ty::UNIT);
            if let Some((op, result)) = match *op {
                "typeName" => Some((hir::ReflectOp::Name, Ty::STRING)),
                "identity" => Some((hir::ReflectOp::Identity, Ty::INT)),
                "capabilities" => Some((hir::ReflectOp::Capabilities, Ty::INT)),
                _ => None,
            } {
                let [ty] = type_args else {
                    self.diags.error("E1104", span, "this operation takes one type argument");
                    return Self::error_expr(span);
                };
                let ty = self.resolve_type(ty);
                return Self::mk(hir::ExprKind::Reflect(op, ty, Vec::new()), result, span);
            }
            let [arg] = args else {
                return self.arity_error(span, 1, args.len());
            };
            let [ty] = type_args else {
                self.diags.error("E1104", span, format!("`{op}` takes one type argument"));
                return Self::error_expr(span);
            };
            let ty = self.resolve_type(ty);
            let value = self.expr(cx, &arg.value, Some(boxed));
            let value = self.coerce(value, boxed);
            let (op, result) =
                if *op == "unbox" { (hir::ReflectOp::Unbox, ty) } else { (hir::ReflectOp::Is, Ty::BOOL) };
            return Self::mk(hir::ExprKind::Reflect(op, ty, vec![value]), result, span);
        }
        if let Some(retired) = self.retired_new(cx, segments, span) {
            return retired;
        }
        if let [module, _] = names.as_slice()
            && args.is_empty()
            && !self.bound(cx, module)
            && let Some(ModuleName::Module(StdModule::Sync)) = self.names.get(module)
        {
            let types: Vec<Ty> = type_args.iter().map(|t| self.resolve_type(t)).collect();
            return self.sync_empty(&segments[1], types, args, span);
        }
        if let ["Group"] = names.as_slice() {
            let [result] = type_args else {
                self.diags.error("E1104", span, "`Group` takes one type argument, the tasks' result");
                return Self::error_expr(span);
            };
            if !args.is_empty() {
                return self.arity_error(span, 0, args.len());
            }
            let result = self.resolve_type(result);
            let ty = self.types.handle(Handle::Group, result);
            return Self::mk(hir::ExprKind::TaskOp(hir::TaskOp::GroupNew, Vec::new()), ty, span);
        }
        if let ["Map" | "Set"] = names.as_slice() {
            let types: Vec<Ty> = type_args.iter().map(|t| self.resolve_type(t)).collect();
            let ty = match (names[0], types.as_slice()) {
                ("Map", [key, value]) => {
                    self.require_key(*key, span);
                    self.map_type(*key, *value)
                }
                ("Set", [element]) => {
                    self.require_key(*element, span);
                    self.types.intern(TyKind::Set(*element))
                }
                _ => {
                    self.diags.error("E1104", span, "wrong number of type arguments");
                    return Self::error_expr(span);
                }
            };
            if !args.is_empty() {
                return self.arity_error(span, 0, args.len());
            }
            return Self::mk(hir::ExprKind::MapOp(hir::MapOp::New, Vec::new()), ty, span);
        }
        let (op, params) = match names.as_slice() {
            ["Array" | "Deque"] => (hir::ArrayOp::New, Vec::new()),
            ["Array", "withCapacity"] => (hir::ArrayOp::WithCapacity, vec![Ty::INT]),
            _ => return self.not_generic(cx, segments, span),
        };
        let [element] = type_args else {
            self.diags.error("E1104", span, format!("`{}` takes one type argument", names[0]));
            return Self::error_expr(span);
        };
        let element = self.resolve_type(element);
        let array = if names[0] == "Deque" {
            self.types.intern(TyKind::Deque(element))
        } else {
            self.types.intern(TyKind::Array(element))
        };
        if args.len() != params.len() {
            return self.arity_error(span, params.len(), args.len());
        }
        let values = args
            .iter()
            .zip(params)
            .map(|(a, t)| {
                let v = self.expr(cx, &a.value, Some(t));
                self.coerce(v, t)
            })
            .collect();
        let ty = match op {
            hir::ArrayOp::New => array,
            _ => self.types.intern(TyKind::Result(array, self.collection_error)),
        };
        Self::mk(hir::ExprKind::ArrayOp(op, values), ty, span)
    }

    /// `receiver.method(args)` on an intrinsic collection (std.collections).
    pub(super) fn method_call(
        &mut self,
        cx: &mut FnCx,
        receiver: &ast::Expr,
        method: &ast::Ident,
        args: &[ast::Arg],
        expected: Option<Ty>,
        span: Span,
    ) -> hir::Expr {
        let value = self.expr(cx, receiver, None);
        if let Some(retired) = self.retired_fallback(cx, &value, receiver, method, args, span) {
            return retired;
        }
        // `function.raw()`: the C function a library's function holds
        // (standard library 19.3).
        if method.name == "raw"
            && args.is_empty()
            && let Some(function) = self.library_function(value.ty)
        {
            return Self::library_raw(value, function, span);
        }
        self.method_of(cx, value, method, args, expected, span)
    }

    /// The `extern fn` type `F` of an `ffi.Function[F]`, when `ty` is one.
    pub(super) fn library_function(&self, ty: Ty) -> Option<Ty> {
        let (template, args) = self.types.instance_of(ty)?;
        let declared = self.types.template(template);
        let ffi = self.types.declaring("std.ffi");
        let named = declared.name.rsplit('.').next() == Some("Function");
        (named && ffi.is_some() && declared.module == ffi).then(|| args[0])
    }

    /// The C function at the address an `ffi.Function[F]` holds, as `F`.
    fn library_raw(function: hir::Expr, ty: Ty, span: Span) -> hir::Expr {
        let address = Self::mk(hir::ExprKind::Field(Box::new(function), 0), Ty::int(IntTy::U64), span);
        Self::mk(hir::ExprKind::Retype(Box::new(address)), ty, span)
    }

    /// `unwrapOr`, `orElse` and `getOr`, which `??` replaced (17.13): an
    /// error whose fix writes `value ?? fallback` or `map[key] ?? fallback`,
    /// in parentheses where the call was the operand of another operator or
    /// of an access. The fallback is then evaluated only when needed, so the
    /// fix is safe only for one that calls nothing.
    fn retired_fallback(
        &mut self,
        cx: &mut FnCx,
        value: &hir::Expr,
        receiver: &ast::Expr,
        method: &ast::Ident,
        args: &[ast::Arg],
        span: Span,
    ) -> Option<hir::Expr> {
        let kind = self.types.kind(self.types.repr(value.ty)).clone();
        let (key, fallback) = match (method.name.as_str(), &kind, args) {
            ("unwrapOr", TyKind::Option(_) | TyKind::Result(..), [fallback]) => (None, fallback),
            ("orElse", TyKind::Option(_), [fallback]) => (None, fallback),
            ("getOr", TyKind::Map(..), [key, fallback]) => (Some(key), fallback),
            _ => return None,
        };
        let text = |this: &Self, span: Span| this.sources.slice(span).to_string();
        let left = match key {
            Some(key) => format!("{}[{}]", text(self, receiver.span), text(self, key.value.span)),
            None => text(self, receiver.span),
        };
        let written = format!("{left} ?? {}", text(self, fallback.value.span));
        let shown = if key.is_some() { "map[key] ?? fallback" } else { "value ?? fallback" };
        let message =
            format!("`{}` is gone: write `{shown}`, which evaluates the fallback only when needed", method.name);
        self.diags.error("E1001", method.span, message);
        // Inside a chain of `?.`, `??` would take the whole chain: no fix.
        if !Self::after_hole(receiver) {
            let replacement = if self.needs_parentheses(span) { format!("({written})") } else { written };
            let safe = Self::calls_nothing(&fallback.value);
            self.diags.fix(format!("write `{shown}`"), safe, vec![(span, replacement)]);
        }
        // What the arguments use is used.
        for arg in args {
            self.expr(cx, &arg.value, None);
        }
        Some(Self::error_expr(span))
    }

    /// Whether `??` written in place of `span` needs parentheses: the source
    /// has an operator or an access around it, and none of its own.
    fn needs_parentheses(&self, span: Span) -> bool {
        let file = self.sources.file_of(span.start);
        let (start, end) = ((span.start - file.base) as usize, (span.end - file.base) as usize);
        let written = &file.text[start..end];
        // Parentheses of its own that hold all of it.
        if written.starts_with('(') && written.ends_with(')') {
            let mut depth = 0;
            let closes_at_end = written.char_indices().all(|(at, c)| {
                match c {
                    '(' => depth += 1,
                    ')' => depth -= 1,
                    _ => {}
                }
                depth > 0 || at == written.len() - 1
            });
            if closes_at_end {
                return false;
            }
        }
        let before = file.text[..start].trim_end();
        let after = file.text[end..].trim_start();
        let word = |text: &str, w: &str, at_end: bool| {
            if at_end {
                text.strip_suffix(w).is_some_and(|rest| !rest.ends_with(|c: char| c.is_alphanumeric() || c == '_'))
            } else {
                text.strip_prefix(w).is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
            }
        };
        let operator_after = after
            .starts_with(['.', '?', '[', '(', '+', '-', '*', '/', '%', '<', '>', '=', '!', '&', '|', '^'])
            && !after.starts_with("=>")
            && !after.starts_with("??");
        let operator_before = (before.ends_with(['+', '-', '*', '/', '%', '<', '>', '!', '&', '|', '^', '~'])
            || ["==", "!=", "<=", ">=", "..", "..="].iter().any(|op| before.ends_with(op)))
            && !before.ends_with("=>")
            && !before.ends_with("->");
        // A `with` after it updates it only before `{`: before a name it
        // starts a statement of its own.
        let update = word(after, "with", false) && after["with".len()..].trim_start().starts_with('{');
        operator_after
            || operator_before
            || update
            || ["and", "or", "in"].iter().any(|w| word(after, w, false))
            || ["and", "or", "not", "in", "spawn"].iter().any(|w| word(before, w, true))
    }

    /// Whether an expression goes on from the hole of a `?.` chain.
    fn after_hole(expr: &ast::Expr) -> bool {
        match &expr.kind {
            ast::ExprKind::Hole => true,
            ast::ExprKind::Field(base, _)
            | ast::ExprKind::TupleSlot(base, _)
            | ast::ExprKind::Try(base)
            | ast::ExprKind::Index { base, .. }
            | ast::ExprKind::Generic { base, .. } => Self::after_hole(base),
            ast::ExprKind::Call { callee, .. } => Self::after_hole(callee),
            _ => false,
        }
    }

    /// Whether an expression calls nothing, so that evaluating it or not
    /// makes no difference.
    fn calls_nothing(expr: &ast::Expr) -> bool {
        use ast::ExprKind as E;
        match &expr.kind {
            E::Int { .. }
            | E::Float { .. }
            | E::BigInt(_)
            | E::Bool(_)
            | E::Char(_)
            | E::Unit
            | E::None
            | E::Path(_) => true,
            E::Str(segments) => segments.iter().all(|segment| match segment {
                ast::StrSegment::Text(_) => true,
                ast::StrSegment::Expr(part, _) => Self::calls_nothing(part),
            }),
            E::Field(base, _) | E::TupleSlot(base, _) | E::Unary(_, base) | E::Construct(_, base) => {
                Self::calls_nothing(base)
            }
            E::Binary(_, left, right) => Self::calls_nothing(left) && Self::calls_nothing(right),
            E::Tuple(items) | E::Array(items) | E::Set(items) => items.iter().all(Self::calls_nothing),
            E::Map(pairs) => pairs.iter().all(|(key, value)| Self::calls_nothing(key) && Self::calls_nothing(value)),
            E::Record { fields, .. } => fields.iter().filter_map(|f| f.value.as_ref()).all(Self::calls_nothing),
            E::Closure(_) => true,
            _ => false,
        }
    }

    /// `Array.concat(a, b)`: a method the language gives, with its receiver
    /// written first and the loan of one that changes it in sight (11.5).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn language_call(
        &mut self,
        cx: &mut FnCx,
        owner: Ty,
        receiver: &ast::Arg,
        method: &ast::Ident,
        args: &[ast::Arg],
        expected: Option<Ty>,
        span: Span,
    ) -> hir::Expr {
        let changes = MUTATIONS.contains(&method.name.as_str());
        let value = self.expr(cx, &receiver.value, None);
        if self.owner_key(value.ty) != owner && !self.types.has_error(value.ty) {
            let message = format!("expected {}, found {}", self.display(owner), self.display(value.ty));
            self.diags.error("E1102", value.span, message);
            return Self::error_expr(span);
        }
        match (changes, receiver.mode) {
            (true, ast::Mode::Var) | (false, ast::Mode::Value) => {}
            (true, _) => {
                let text = self.sources.file_of(value.span.start).slice(value.span);
                let message = format!("`{}` changes its receiver: write `var {text}`", method.name);
                self.diags.error("E1407", receiver.span, message);
            }
            (false, mode) => {
                let message = format!("the receiver `self` is already a shared loan: remove `{}`", mode.keyword());
                self.diags.error("E1407", receiver.span, message);
            }
        }
        self.method_of(cx, value, method, args, expected, span)
    }

    /// What a method of `ty` is before any trait is asked for it (12.7). Of a
    /// type parameter, what it is of each type that its bounds admit.
    pub(super) fn before_traits(&mut self, ty: Ty, method: &str) -> Option<Before> {
        if self.vectored(ty).is_some() {
            return Some(Before::Lanes);
        }
        // The named operations of a number (18.9), and of any integer on a
        // `T: Integer` (18.10).
        let entry = match self.number_kind(ty) {
            Some(kind) => crate::numbers::find(kind, method, true),
            None if self.bound_by(ty, self.integer) => crate::numbers::find_integer(method, true),
            None => None,
        };
        if let Some(entry) = entry {
            return Some(Before::Number(entry));
        }
        // `wait()`, `waitOrCancel()` and `cancel()` of tasks (11.11).
        let of_tasks = match method {
            "wait" => Some("prelude.waitTasks"),
            "waitOrCancel" => Some("prelude.waitOrCancelTasks"),
            "cancel" => Some("prelude.cancelTasks"),
            _ => None,
        };
        if let Some(name) = of_tasks {
            if let Some(items) = self.tuple_of_tasks(ty) {
                return Some(Before::Tuple(items));
            }
            if self.tasks_array(ty) {
                return Some(Before::Tasks(name));
            }
        }
        let key = (self.owner_key(ty), method.to_string());
        if let Some(&id) = self.methods.get(&key) {
            return Some(Before::Own(id));
        }
        if let Some(index) = self.traits[ITERATOR.0 as usize].methods.iter().position(|m| m.name == method)
            && let Some(element) = self.iterator_element(ty)
        {
            return Some(Before::Iterator(index, element));
        }
        (!self.is_abstract(ty) && self.language_method(ty, method)).then_some(Before::Language)
    }

    /// `method` called on a value already checked.
    pub(super) fn method_of(
        &mut self,
        cx: &mut FnCx,
        value: hir::Expr,
        method: &ast::Ident,
        args: &[ast::Arg],
        expected: Option<Ty>,
        span: Span,
    ) -> hir::Expr {
        let ty = value.ty;
        let first = self.before_traits(ty, &method.name);
        if let Some(Before::Lanes) = first {
            return self.simd_method(cx, value, method, args, expected, span);
        }
        if self.result_only_method(&method.name) && self.wait_as_result(&value) {
            return Self::error_expr(span);
        }
        if self.is_http_route(ty, method, args) {
            return self.http_route(cx, value, method, args, expected, span);
        }
        if let Some(Before::Number(entry)) = first {
            let signature = self.number_signature(ty, entry);
            let callee = Callee::Std(StdFn::Number(entry.op));
            return self.dot_call(cx, callee, signature, HashMap::new(), value, method, args, expected, span);
        }
        if let Some(Before::Tuple(items)) = first {
            return self.tuple_tasks(cx, value, items, method, args, span);
        }
        // `wait()` and `cancel()` of an array of tasks (11.11): each task's,
        // in the array's order, by the prelude's `waitTasks` and
        // `cancelTasks`, as `Join` is no type a method can be declared on.
        // `all()` with no test is taken for a wait, and told so.
        if self.tasks_array(ty) && method.name == "all" && args.is_empty() {
            return self.no_method(ty, method, span);
        }
        if self.tasks_array(ty) && method.name == "waitOrCancel" && !self.tasks_fail(ty) {
            return self.wait_or_cancel_unfailing(ty, method, span);
        }
        if let Some(Before::Tasks(name)) = first
            && let Some(&ModuleName::Fn(id)) = self.names.get(name)
        {
            // The array is its first parameter, given as the receiver.
            let signature = Signature { receiver: Some(ast::Mode::Value), ..self.signatures[id.0 as usize].clone() };
            return self.dot_call(cx, Callee::Fn(id), signature, HashMap::new(), value, method, args, expected, span);
        }
        if let Some(Before::Own(id)) = first {
            self.index_refer(method, crate::index::Key::Fn(id.0));
            self.check_method_visible(id, method.span);
            let signature = self.signatures[id.0 as usize].clone();
            return self.dot_call(cx, Callee::Fn(id), signature, HashMap::new(), value, method, args, expected, span);
        }
        if self.is_abstract(ty) {
            // A type parameter has the methods of the traits it is bound by (12.7).
            let bounds = self.bounds_of(ty);
            let found: Vec<(TraitId, Vec<Ty>, usize)> = bounds
                .iter()
                .filter_map(|(t, a)| {
                    let index = self.traits[t.0 as usize].methods.iter().position(|m| m.name == method.name)?;
                    Some((*t, a.clone(), index))
                })
                .collect();
            return match found.as_slice() {
                [(trait_id, trait_args, index)] => {
                    self.trait_dot_call(cx, *trait_id, trait_args.clone(), *index, value, method, args, expected, span)
                }
                [] => self.no_method(ty, method, span),
                _ => {
                    let names: Vec<String> = found
                        .iter()
                        .map(|(t, ..)| format!("`{}.{}(value)`", self.traits[t.0 as usize].name, method.name))
                        .collect();
                    let message =
                        format!("`{}` comes from more than one bound; write {}", method.name, names.join(" or "));
                    self.diags.error("E1004", method.span, message);
                    Self::error_expr(span)
                }
            };
        }
        // Inside an `impl`, the implemented trait's methods on `Self` (11.5).
        if let Some((trait_id, trait_args)) = self.implementing.clone()
            && Some(ty) == self.self_type
            && let Some(index) = self.traits[trait_id.0 as usize].methods.iter().position(|m| m.name == method.name)
        {
            return self.trait_dot_call(cx, trait_id, trait_args, index, value, method, args, expected, span);
        }
        // `Iterator`'s methods on any type implementing it (11.5).
        if let Some(Before::Iterator(index, element)) = first {
            return self.trait_dot_call(cx, ITERATOR, vec![element], index, value, method, args, expected, span);
        }
        // A trait's method on a concrete value, when one trait gives it (12.7);
        // those of the type itself and of the language go first.
        if first.is_none() {
            let givers = self.traits_with(ty, &method.name);
            match givers.as_slice() {
                [] => {}
                [(giver, trait_args)] => {
                    let index = self.traits[giver.0 as usize].methods.iter().position(|m| m.name == method.name);
                    let index = index.expect("a trait that has the method");
                    let trait_args = trait_args.clone();
                    return self.trait_dot_call(cx, *giver, trait_args, index, value, method, args, expected, span);
                }
                _ => {
                    // The same trait more than once, with other arguments,
                    // goes by a bound that names them.
                    if givers.iter().all(|(t, _)| *t == givers[0].0) {
                        let trait_name = self.traits[givers[0].0.0 as usize].name.clone();
                        let named: Vec<String> = givers
                            .iter()
                            .map(|(_, a)| {
                                let a: Vec<String> = a.iter().map(|&a| self.types.display(a)).collect();
                                format!("`{trait_name}[{}]`", a.join(", "))
                            })
                            .collect();
                        let message = format!(
                            "`{}` comes from {}, which {} implements each: call it through a bound that names one, as `fn f[P: {}](value: P)`",
                            method.name,
                            named.join(" and "),
                            self.display(ty),
                            named[0].trim_matches('`')
                        );
                        self.diags.error("E1004", method.span, message);
                        return Self::error_expr(span);
                    }
                    let name = |(t, _): &(TraitId, Vec<Ty>)| {
                        format!("`{}.{}(value)`", self.traits[t.0 as usize].name, method.name)
                    };
                    let mut names: Vec<String> = givers.iter().map(name).collect();
                    names.dedup();
                    let message =
                        format!("`{}` comes from more than one trait; write {}", method.name, names.join(" or "));
                    self.diags.error("E1004", method.span, message);
                    return Self::error_expr(span);
                }
            }
        }
        // `DateTime`'s methods, written in Tondo (14.3.4): the functions of
        // `std.time`'s companions that take a `DateTime` first.
        if Some(ty) == self.datetime
            && let Some(id) = Self::companions(StdModule::Time).iter().find_map(|companion| {
                match self.names.get(&format!("std.{companion}.{}", method.name)) {
                    Some(&ModuleName::Fn(id)) if self.signatures[id.0 as usize].params.first() == Some(&ty) => Some(id),
                    _ => None,
                }
            })
        {
            let signature = self.signatures[id.0 as usize].clone();
            let target = CallTarget::new(Callee::Fn(id), signature, expected);
            return self.call_signature(cx, target, Some(value), args, span);
        }
        if Some(ty) == self.duration || Some(ty) == self.instant {
            return self.time_method(cx, value, method, args, span);
        }
        if matches!(self.types.kind(ty), TyKind::Pointer(_))
            || (ty == Ty::int(IntTy::U64) && matches!(method.name.as_str(), "toPointer" | "toFunction"))
        {
            return self.raw(cx, value, method, Vec::new(), args, span);
        }
        if let Some(types) = self.process
            && ty == types.result
            && method.name == "text"
        {
            if !args.is_empty() {
                return self.arity_error(span, 0, args.len());
            }
            let stdout = self.field_access(value, FieldRef::Name("stdout"), method.span, span);
            let result = self.types.intern(TyKind::Result(Ty::STRING, types.error));
            let callee = Callee::Std(StdFn::Process(hir::ProcessFn::Text));
            return Self::mk(hir::ExprKind::Call(callee, Vec::new(), vec![stdout]), result, span);
        }
        if matches!(self.types.kind(ty), TyKind::Adt(_)) {
            // A field holding a function is called (11.5).
            if self.record_has_field(ty, &method.name) {
                let field = self.field_access(value, FieldRef::Name(&method.name), method.span, span);
                if self.callable(field.ty).is_some() {
                    return self.call_value(cx, field, args, None, span);
                }
                return self.no_method(ty, method, span);
            }
            return self.no_method(ty, method, span);
        }
        if MUTATIONS.contains(&method.name.as_str())
            && matches!(self.types.kind(ty), TyKind::Array(_) | TyKind::Deque(_) | TyKind::Map(..) | TyKind::Set(_))
        {
            return self.mutation_call(cx, value, method, args, span);
        }
        if ty == Ty::STRING {
            return self.string_method(cx, value, method, args, span);
        }
        if let TyKind::Handle(handle, state) = *self.types.kind(ty) {
            if handle == Handle::File {
                return self.file_method(cx, value, method, args, span);
            }
            if matches!(handle, Handle::Writer | Handle::Reader | Handle::Buffer) {
                return self.io_method(cx, value, handle, method, args, span);
            }
            if matches!(handle, Handle::Command | Handle::Pipeline | Handle::Process) {
                return self.process_method(cx, value, handle, method, args, span);
            }
            if matches!(handle, Handle::JsonReader | Handle::JsonWriter | Handle::Regex) {
                let receiver = match handle {
                    Handle::JsonReader => hir::NativeTy::JsonReader,
                    Handle::JsonWriter => hir::NativeTy::JsonWriter,
                    _ => hir::NativeTy::Regex,
                };
                let found = hir::NATIVES.iter().position(|n| n.receiver == Some(receiver) && n.name == method.name);
                let Some(index) = found else { return self.no_method(ty, method, span) };
                let native = &hir::NATIVES[index];
                if args.len() != native.params.len() {
                    return self.arity_error(span, native.params.len(), args.len());
                }
                let mut values = vec![value];
                for (arg, &param) in args.iter().zip(native.params) {
                    let param = self.native_ty(param);
                    let argument = self.expr(cx, &arg.value, Some(param));
                    values.push(self.coerce(argument, param));
                }
                let result = self.native_ty(native.result);
                let callee = Callee::Std(StdFn::Native(index as u16));
                return Self::mk(hir::ExprKind::Call(callee, Vec::new(), values), result, span);
            }
            if handle == Handle::Clock {
                return self.clock_method(cx, value, method, args, span);
            }
            // A cancelled task's `defer` ends at a wait: a lock another holds.
            // An `Atomic` of a type the processor does not change at once takes one too,
            // which nobody knows yet of a type parameter.
            let scalar = atomic_scalar(&self.types, state);
            let waits = match handle {
                Handle::Mutex | Handle::RwLock => method.name != "tryUpdate",
                Handle::Atomic => !scalar && self.types.param(state).is_none(),
                _ => false,
            };
            if cx.deferred && waits {
                let lock = match handle {
                    Handle::Atomic => format!("the lock that an `Atomic` of {} takes", self.display(state)),
                    _ => "the lock".to_string(),
                };
                let message = format!(
                    "in a cancelled task this `defer` ends here if another task holds {lock}, and what it does is \
                     lost: use an `Atomic` of an integer of up to 64 bits, a `Bool` or a `Char`, or send to a channel \
                     with room, which need no wait, or take the lock in a `within`, whose waits go on until its deadline"
                );
                self.diags.warning("W1017", span, message);
                let receiver = Span::new(span.start, method.span.start.saturating_sub(1));
                if scalar && let Some(edits) = self.as_counter(self.sources.slice(receiver), span) {
                    self.diags.fix("make it a counter: an `Atomic`, which needs no lock", false, edits);
                }
            }
            if handle.locked() || matches!(handle, Handle::Semaphore | Handle::Permit | Handle::Barrier) {
                let cell = Self::cell(cx, &value)
                    .filter(|_| matches!(handle, Handle::Mutex | Handle::RwLock | Handle::Atomic));
                let checked = self.sync_method(cx, value, handle, state, method, args, span);
                if let Some(cell) = cell {
                    self.cell_use(cell, method, args, span);
                }
                return checked;
            }
            return self.handle_method(cx, value, handle, state, method, args, span);
        }
        let kind = self.types.kind(ty).clone();
        let (element, sequence) = match kind {
            TyKind::Array(element) | TyKind::Deque(element) | TyKind::Set(element) => {
                (element, !matches!(kind, TyKind::Set(_)))
            }
            TyKind::Map(key, _) => (key, false),
            TyKind::Error => return Self::error_expr(span),
            _ => return self.no_method(ty, method, span),
        };
        if let Some(cursor) = match (method.name.as_str(), &kind) {
            ("entries", TyKind::Map(..)) => Some(CursorKind::Entries),
            ("keys", TyKind::Map(..)) => Some(CursorKind::Keys),
            ("values", TyKind::Map(..) | TyKind::Set(_)) => Some(CursorKind::Values),
            _ => None,
        } {
            // A lazy cursor over the collection, in insertion order (10.2.3).
            if !args.is_empty() {
                return self.arity_error(span, 0, args.len());
            }
            let (set, args) = match kind {
                TyKind::Set(element) => (true, vec![element]),
                TyKind::Map(key, value) => (false, vec![key, value]),
                _ => unreachable!("a map or set"),
            };
            let template = self.cursor_templates[&(cursor, set)];
            let cursor = self.types.instantiate(template, args);
            let start = Self::mk(hir::ExprKind::Int(0), Ty::INT, span);
            return Self::mk(hir::ExprKind::Record(vec![(0, value), (1, start)]), cursor, span);
        }
        match method.name.as_str() {
            "length" | "isEmpty" => {
                if !args.is_empty() {
                    return self.arity_error(span, 0, args.len());
                }
                let length = Self::mk(hir::ExprKind::Length(Box::new(value)), Ty::INT, span);
                if method.name == "length" {
                    return length;
                }
                let zero = Self::mk(hir::ExprKind::Int(0), Ty::INT, span);
                let kind = hir::ExprKind::Binary(BinOp::Eq, Box::new(length), Box::new(zero));
                return Self::mk(kind, Ty::BOOL, span);
            }
            "get" | "contains" if !sequence => {
                let result = match kind {
                    TyKind::Map(_, entry) if method.name == "get" => self.types.intern(TyKind::Option(entry)),
                    _ if method.name == "contains" => Ty::BOOL,
                    _ => return self.no_method(ty, method, span),
                };
                let op = if method.name == "get" { hir::MapOp::Get } else { hir::MapOp::Contains };
                let [arg] = args else { return self.arity_error(span, 1, args.len()) };
                let arg = self.expr(cx, &arg.value, Some(element));
                let arg = self.coerce(arg, element);
                return Self::mk(hir::ExprKind::MapOp(op, vec![value, arg]), result, span);
            }
            _ => {}
        }
        let is_array = matches!(kind, TyKind::Array(_));
        let (op, params, result) = match method.name.as_str() {
            "get" if sequence => (hir::ArrayOp::Get, vec![Ty::INT], self.types.intern(TyKind::Option(element))),
            "slice" if is_array => {
                let result = self.types.intern(TyKind::Result(ty, self.collection_error));
                (hir::ArrayOp::SliceChecked, vec![Ty::INT, Ty::INT], result)
            }
            "concat" if is_array => (hir::ArrayOp::Concat, vec![ty], ty),
            "repeat" if is_array => (hir::ArrayOp::Repeat, vec![Ty::INT], ty),
            _ => return self.no_method(ty, method, span),
        };
        if args.len() != params.len() {
            return self.arity_error(span, params.len(), args.len());
        }
        let mut values = vec![value];
        for (arg, ty) in args.iter().zip(params) {
            let arg = self.expr(cx, &arg.value, Some(ty));
            values.push(self.coerce(arg, ty));
        }
        Self::mk(hir::ExprKind::ArrayOp(op, values), result, span)
    }

    /// The intrinsic methods of `String` (19.2, 19.6).
    pub(super) fn string_method(
        &mut self,
        cx: &mut FnCx,
        text: hir::Expr,
        method: &ast::Ident,
        args: &[ast::Arg],
        span: Span,
    ) -> hir::Expr {
        let char_option = self.types.intern(TyKind::Option(Ty::CHAR));
        let int_option = self.types.intern(TyKind::Option(Ty::INT));
        let checked = self.types.intern(TyKind::Result(Ty::STRING, self.text_error));
        use hir::StrOp as S;
        // As `"{a}{b}"`, which grows `a` in place when nothing else holds
        // it: `text = text.concat(more)` in a loop is linear.
        if method.name == "concat" {
            let [arg] = args else { return self.arity_error(span, 1, args.len()) };
            let arg = self.expr(cx, &arg.value, Some(Ty::STRING));
            let arg = self.coerce(arg, Ty::STRING);
            let segments = vec![hir::Segment::Value(text), hir::Segment::Value(arg)];
            return Self::mk(hir::ExprKind::Interpolate(segments), Ty::STRING, span);
        }
        let (op, params, result) = match method.name.as_str() {
            "length" | "byteLength" | "isEmpty" => (S::ByteLength, vec![], Ty::INT),
            "byteAt" => (S::ByteAt, vec![Ty::INT], Ty::BYTE),
            "get" => (S::Get, vec![Ty::INT], char_option),
            "contains" => (S::Contains, vec![Ty::STRING], Ty::BOOL),
            "startsWith" => (S::StartsWith, vec![Ty::STRING], Ty::BOOL),
            "endsWith" => (S::EndsWith, vec![Ty::STRING], Ty::BOOL),
            "find" => (S::Find, vec![Ty::STRING], int_option),
            "replace" => (S::Replace, vec![Ty::STRING, Ty::STRING], Ty::STRING),
            "toLowerAscii" => (S::LowerAscii, vec![], Ty::STRING),
            "toUpperAscii" => (S::UpperAscii, vec![], Ty::STRING),
            "slice" => (S::SliceChecked, vec![Ty::INT, Ty::INT], checked),
            "bytes" => (S::Bytes, vec![], self.types.intern(TyKind::Array(Ty::BYTE))),
            _ => return self.no_method(Ty::STRING, method, span),
        };
        if args.len() != params.len() {
            return self.arity_error(span, params.len(), args.len());
        }
        let mut values = vec![text];
        for (arg, ty) in args.iter().zip(params) {
            let arg = self.expr(cx, &arg.value, Some(ty));
            values.push(self.coerce(arg, ty));
        }
        let kind = match method.name.as_str() {
            "length" => hir::ExprKind::Length(Box::new(values.remove(0))),
            "isEmpty" => {
                let length = Self::mk(hir::ExprKind::StrOp(S::ByteLength, values), Ty::INT, span);
                let zero = Self::mk(hir::ExprKind::Int(0), Ty::INT, span);
                let kind = hir::ExprKind::Binary(BinOp::Eq, Box::new(length), Box::new(zero));
                return Self::mk(kind, Ty::BOOL, span);
            }
            _ => hir::ExprKind::StrOp(op, values),
        };
        Self::mk(kind, result, span)
    }

    /// The generic function a name refers to, when it is not a binding.
    pub(super) fn specialization(&self, cx: &FnCx, e: &ast::Expr) -> Option<FnId> {
        let ast::ExprKind::Path(segments) = &e.kind else { return None };
        let [name] = segments.as_slice() else { return None };
        if self.bound(cx, &name.name) {
            return None;
        }
        match self.names.get(&name.name) {
            Some(&ModuleName::Fn(id)) if !self.signatures[id.0 as usize].generics.is_empty() => Some(id),
            _ => None,
        }
    }

    /// An expression written where a type is meant, as a type.
    pub(super) fn type_of_expr(e: &ast::Expr) -> Option<ast::TypeExpr> {
        let kind = match &e.kind {
            ast::ExprKind::Path(segments) => ast::TypeKind::Path { segments: segments.clone(), args: Vec::new() },
            ast::ExprKind::Index { base, index } => {
                let ast::TypeKind::Path { segments, .. } = Self::type_of_expr(base)?.kind else { return None };
                ast::TypeKind::Path { segments, args: vec![Self::type_of_expr(index)?] }
            }
            _ => return None,
        };
        Some(ast::TypeExpr { kind, span: e.span })
    }

    /// Whether the types given to each function named as a value in a constant
    /// have the bounds the function asks, reported otherwise.
    pub(super) fn values_hold(&mut self, value: &mut hir::Expr) -> bool {
        if let hir::ExprKind::FnValue(id, types) = &value.kind {
            let signature = &self.signatures[id.0 as usize];
            let (generics, name) = (signature.generics.clone(), signature.name.clone());
            let map: HashMap<Ty, Ty> = generics.iter().copied().zip(types.iter().copied()).collect();
            for (&param, &actual) in generics.iter().zip(types) {
                if let Some(missing) = self.bound_holds(param, actual, &map) {
                    let why = self.unpublished_bound(actual, &missing);
                    let (actual, param) = (self.display(actual), self.types.display(param));
                    let message =
                        format!("{actual} does not implement {missing}, which `{name}` requires of `{param}`{why}");
                    self.diags.error("E1105", value.span, message);
                    return false;
                }
            }
        }
        hir::constant_parts(value).unwrap_or_default().into_iter().all(|part| self.values_hold(part))
    }

    /// A named function as a `fn(...)` value (11.7). A generic function is
    /// specialized by explicit arguments or by the expected function type.
    pub(super) fn fn_value(&mut self, id: FnId, explicit: Vec<Ty>, expected: Option<Ty>, span: Span) -> hir::Expr {
        self.repeatable(id, span);
        let signature = self.signatures[id.0 as usize].clone();
        // What reads its argument when the program compiles.
        let path = self.fn_scopes.get(id.0 as usize).and_then(|scope| self.module_paths.get(scope.module as usize));
        let compiled = path.is_some_and(|path| match (&path[..], &signature.name[..]) {
            ([std, module], "embed.text" | "embed.bytes" | "embed.files") => std == "std" && module == "embed",
            ([std, module], "template.html" | "template.text") => std == "std" && module == "template",
            _ => false,
        });
        if compiled {
            let (code, args) = match signature.name.starts_with("embed") {
                true => ("E1904", "(\"static\")"),
                false => ("E1906", "[T](r\"...\")"),
            };
            let name = &signature.name;
            let message = format!(
                "`{name}` reads its argument when the program compiles, so it is no function value: call it by its name, `{name}{args}`"
            );
            self.diags.error(code, span, message);
            return Self::error_expr(span);
        }
        if signature.receiver.is_some() {
            let method = signature.name.rsplit('.').next().unwrap_or_default();
            let message = format!(
                "a method is a value only where a function is expected, as `items.map({0})` or `let f: fn(...) = {0}`; here write a closure that calls it, such as `(x) {{ x.{method}() }}`",
                signature.name
            );
            self.diags.error("E1102", span, message);
            return Self::error_expr(span);
        }
        let mut inference = Inference::new(signature.generics.clone());
        if !explicit.is_empty() {
            if explicit.len() != signature.generics.len() {
                let message =
                    format!("expected {} type argument(s), found {}", signature.generics.len(), explicit.len());
                self.diags.error("E1104", span, message);
                return Self::error_expr(span);
            }
            inference.map.extend(signature.generics.iter().copied().zip(explicit));
        }
        let generic = self.types.intern(TyKind::Fn(
            signature.params.clone(),
            signature.result,
            signature.variadic,
            signature.modes.clone(),
            signature.is_unsafe,
        ));
        if let Some(expected) = expected {
            self.unify(&mut inference, generic, expected);
        }
        let ty = self.inferred(&inference, generic);
        // A type parameter that the signature does not mention is known only
        // when it is written.
        let type_args: Option<Vec<Ty>> = signature.generics.iter().map(|g| inference.map.get(g).copied()).collect();
        if let (Some(ty), Some(type_args)) = (ty, type_args) {
            let mut value = Self::mk(hir::ExprKind::FnValue(id, type_args), ty, span);
            // The type parameters of a record are of any type: a literal
            // that leaves the field out says which.
            return if self.template_default || self.values_hold(&mut value) { value } else { Self::error_expr(span) };
        }
        let name = &signature.name;
        let known = |g: &Ty| self.types.display(*inference.map.get(g).unwrap_or(&Ty::INT));
        let written = signature.generics.iter().map(known).collect::<Vec<_>>().join(", ");
        let message = match ty {
            None => {
                format!(
                    "`{name}` is generic: specialize it, as in `{name}[{written}]`, or give the expected `fn(...)` type"
                )
            }
            Some(_) => {
                let missing = signature.generics.iter().filter(|g| !inference.map.contains_key(g));
                let missing =
                    missing.map(|&g| format!("`{}`", self.types.display(g))).collect::<Vec<_>>().join(" and ");
                format!(
                    "`{name}` is generic and its type does not say {missing}: specialize it, as in `{name}[{written}]`"
                )
            }
        };
        self.diags.error("E1101", span, message);
        Self::error_expr(span)
    }

    /// `value(args)` for a `fn(...)`, a closure or a type parameter with a
    /// call bound (11.7, 11.8). Arguments are positional.
    pub(super) fn call_value(
        &mut self,
        cx: &mut FnCx,
        callee: hir::Expr,
        args: &[ast::Arg],
        expected: Option<Ty>,
        span: Span,
    ) -> hir::Expr {
        if callee.ty == Ty::ERROR {
            return Self::error_expr(span);
        }
        // A function of a library is called as the C function it holds
        // (standard library 19.3).
        if let Some(function) = self.library_function(callee.ty) {
            let raw = Self::library_raw(callee, function, span);
            return self.call_value(cx, raw, args, expected, span);
        }
        if let TyKind::CFn(params, result, variadic) = self.types.kind(callee.ty).clone() {
            return self.c_value_call(cx, callee, (params, result, variadic), args, expected, span);
        }
        let Some(Callable { params, result, variadic, mutates, once, modes, is_unsafe }) = self.callable(callee.ty)
        else {
            let message = format!("{} cannot be called", self.display(callee.ty));
            self.diags.error("E1102", callee.span, message);
            return Self::error_expr(span);
        };
        if is_unsafe && !cx.unsafe_region {
            let message =
                "this function value is `unsafe`: call it inside `unsafe { ... }`, once its preconditions hold";
            self.diags.error("E1701", span, message);
        }
        if mutates && self.shared_place(cx, &callee) && !self.types.is_copy(callee.ty) {
            let text = self.sources.file_of(callee.span.start).slice(callee.span);
            let message = match once {
                true => format!("`{text}` is a shared loan, and calling it would consume it: take it by value"),
                false => format!("`{text}` is a shared loan, and calling it can change it: take it as `mut`"),
            };
            self.diags.error("E1407", callee.span, message);
            return Self::error_expr(span);
        }
        if let Some(arg) = args.iter().find(|a| a.name.is_some()) {
            self.diags.error("E1102", arg.span, "a call through a function value takes positional arguments");
            return Self::error_expr(span);
        }
        let names = (0..params.len()).map(|i| format!("argument{}", i + 1)).collect();
        let signature = Signature {
            params,
            names,
            receiver: None,
            modes,
            variadic,
            result,
            generics: Vec::new(),
            name: "this function".into(),
            defaults: Vec::new(),
            is_unsafe: false,
            foreign: false,
        };
        // A placeholder callee; the checked arguments are what matters.
        let target = CallTarget::new(Callee::Fn(FnId(u32::MAX)), signature, expected);
        let call = self.call_signature(cx, target, None, args, span);
        let hir::ExprKind::Call(_, _, values) = call.kind else { return call };
        // A closure is called through a place it may change; a `var` binding
        // keeps the changes, and anything else is copied first (11.8).
        let direct = matches!(self.types.kind(callee.ty), TyKind::Fn(..));
        let keep = !direct && self.var_place(cx, &callee) && mutates || !direct && !mutates && self.is_place(&callee);
        if direct || keep {
            return Self::mk(hir::ExprKind::CallValue(Box::new(callee), values), call.ty, span);
        }
        let local = self.hidden_local(cx, callee.ty);
        let (ty, callee_span, result) = (callee.ty, callee.span, call.ty);
        let read = Self::mk(hir::ExprKind::Local(local), ty, callee_span);
        let call = Self::mk(hir::ExprKind::CallValue(Box::new(read), values), result, span);
        Self::with_arguments(vec![hir::Stmt::Let(local, callee)], call)
    }

    /// Whether a value expression reads a place.
    pub(super) fn is_place(&self, value: &hir::Expr) -> bool {
        match &value.kind {
            hir::ExprKind::Local(_) => true,
            hir::ExprKind::Field(base, _) | hir::ExprKind::Retype(base) | hir::ExprKind::Index(base, _) => {
                self.is_place(base)
            }
            _ => false,
        }
    }

    /// Whether a value expression reads a place of a `var` binding.
    pub(super) fn var_place(&self, cx: &FnCx, value: &hir::Expr) -> bool {
        match &value.kind {
            hir::ExprKind::Local(local) => cx.mutable[local.0 as usize] && Some(*local) != cx.env,
            hir::ExprKind::Field(base, _) | hir::ExprKind::Retype(base) | hir::ExprKind::Index(base, _) => {
                self.var_place(cx, base)
            }
            _ => false,
        }
    }

    /// Whether `value` is reached through a `ref` parameter.
    pub(super) fn shared_place(&self, cx: &FnCx, value: &hir::Expr) -> bool {
        match &value.kind {
            hir::ExprKind::Local(local) => {
                cx.params[local.0 as usize] == Some(ast::Mode::Ref) && Some(*local) != cx.env
            }
            hir::ExprKind::Field(base, _) | hir::ExprKind::Retype(base) | hir::ExprKind::Index(base, _) => {
                self.shared_place(cx, base)
            }
            _ => false,
        }
    }

    /// `App()`, which is `App()`: a type is built by calling it (11.5). A
    /// type of the program may have a `new` of its own.
    pub(super) fn retired_new(&mut self, cx: &FnCx, segments: &[ast::Ident], span: Span) -> Option<hir::Expr> {
        let [prefix @ .., owner, last] = segments else { return None };
        if last.name != "new" || self.bound(cx, &segments[0].name) {
            return None;
        }
        let ty = match prefix {
            [] => self.type_named(&owner.name),
            [module] => self.module_type(&module.name, &owner.name),
            _ => None,
        };
        if let Some(ty) = ty {
            let key = self.owner_key(ty);
            if self.methods.contains_key(&(key, "new".to_string())) {
                return None;
            }
        }
        let qualified = !prefix.is_empty() || owner.name.contains('.');
        if !qualified && !matches!(owner.name.as_str(), "Array" | "Deque" | "Group" | "Map" | "Set") {
            return None;
        }
        let name = Self::path_text(&segments[..segments.len() - 1]);
        let message = format!("a type is built by calling it: `{name}(...)`, without `.new`");
        self.diags.error("E1001", last.span, message);
        let dot = Span::new(owner.span.end, last.span.end);
        self.diags.fix(format!("write `{name}(...)`"), true, vec![(dot, String::new())]);
        Some(Self::error_expr(span))
    }

    /// The first field of a record whose type implements `trait_id`, and a
    /// name for the record, as a hint writes them: `sumBy(user => user.age)`.
    fn field_with(&mut self, ty: Ty, trait_id: Option<TraitId>) -> Option<(String, String)> {
        let trait_id = trait_id?;
        let TyKind::Adt(id) = *self.types.kind(ty) else { return None };
        let AdtKind::Record(fields) = self.types.adt(id).kind.clone() else { return None };
        let field = fields.into_iter().find(|field| self.satisfies(field.ty, trait_id, &[]))?;
        let shown = self.types.display(ty);
        let mut chars = shown.rsplit('.').next().unwrap_or_default().chars();
        let item = chars.next().map_or("item".to_string(), |first| first.to_lowercase().chain(chars).collect());
        Some((item, field.name))
    }

    /// `value.method(args)` for method `index` of a trait with `Self` set to
    /// the receiver's type.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn trait_dot_call(
        &mut self,
        cx: &mut FnCx,
        trait_id: TraitId,
        trait_args: Vec<Ty>,
        index: usize,
        value: hir::Expr,
        method: &ast::Ident,
        args: &[ast::Arg],
        expected: Option<Ty>,
        span: Span,
    ) -> hir::Expr {
        self.index_refer(method, crate::index::Key::TraitMethod(trait_id.0, method.name.clone()));
        // The prelude's methods of an iterator copy it (10.17).
        if trait_id == ITERATOR && index > 0 && !self.types.is_copy(value.ty) && !self.types.has_error(value.ty) {
            let message = format!(
                "`{}` copies the iterator, and {} is not `Copy`: go through it with `for`",
                method.name,
                self.display(value.ty)
            );
            self.diags.error("E1406", method.span, message);
            return Self::error_expr(span);
        }
        let signature = self.traits[trait_id.0 as usize].methods[index].signature.clone();
        // `Self` and the trait's parameters, first in every method's generics.
        let mut prebound = HashMap::from([(signature.generics[0], value.ty)]);
        prebound.extend(signature.generics[1..].iter().copied().zip(trait_args));
        let callee = Callee::Trait(trait_id, index as u32);
        self.dot_call(cx, callee, signature, prebound, value, method, args, expected, span)
    }

    /// `Trait.method(...)`, with `Self` given first in `explicit` or taken
    /// from the receiver argument (12.7).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn trait_call(
        &mut self,
        cx: &mut FnCx,
        trait_id: TraitId,
        method: &ast::Ident,
        explicit: Vec<Ty>,
        args: &[ast::Arg],
        expected: Option<Ty>,
        span: Span,
    ) -> hir::Expr {
        self.index_refer(method, crate::index::Key::TraitMethod(trait_id.0, method.name.clone()));
        let def = &self.traits[trait_id.0 as usize];
        let Some(index) = def.methods.iter().position(|m| m.name == method.name) else {
            let message = format!("trait `{}` has no method `{}`", def.name, method.name);
            self.diags.error("E1001", method.span, message);
            return Self::error_expr(span);
        };
        let signature = def.methods[index].signature.clone();
        // `Trait.op[Self, Own...]`: the trait's parameters come from its bounds.
        let mut prebound = HashMap::new();
        if let Some((&self_ty, own)) = explicit.split_first() {
            prebound.insert(signature.generics[0], self_ty);
            let own_params = &signature.generics[1 + def.params.len()..];
            prebound.extend(own_params.iter().copied().zip(own.iter().copied()));
        }
        let target =
            CallTarget { prebound, ..CallTarget::new(Callee::Trait(trait_id, index as u32), signature, expected) };
        self.call_signature(cx, target, None, args, span)
    }

    /// The `for` loop over a cursor of type `ty` yielding `element` (10.17):
    /// the loop owns a copy and calls `Iterator.next` until `none`.
    pub(super) fn for_cursor(
        &mut self,
        cx: &mut FnCx,
        pattern: &ast::Pattern,
        source: hir::Expr,
        element: Ty,
        body: &ast::Block,
    ) -> hir::Stmt {
        let (ty, span) = (source.ty, source.span);
        let cursor = self.hidden_local(cx, ty);
        cx.mutable[cursor.0 as usize] = true;
        let option = self.types.intern(TyKind::Option(element));
        let loan = Self::mk(hir::ExprKind::Loan(hir::Place { local: cursor, path: Vec::new() }), ty, span);
        let next =
            Self::mk(hir::ExprKind::Call(Callee::Trait(ITERATOR, 0), vec![ty, element], vec![loan]), option, span);
        self.until_none(cx, pattern, element, body, Some((cursor, source)), next, span)
    }

    /// `for value in receiver` (11.13): receives until the channel is
    /// closed and empty.
    pub(super) fn for_receiver(
        &mut self,
        cx: &mut FnCx,
        pattern: &ast::Pattern,
        source: hir::Expr,
        element: Ty,
        body: &ast::Block,
    ) -> hir::Stmt {
        let (ty, span) = (source.ty, source.span);
        let receiver = self.hidden_local(cx, ty);
        let option = self.types.intern(TyKind::Option(element));
        let read = Self::mk(hir::ExprKind::Local(receiver), ty, span);
        let next = Self::mk(hir::ExprKind::TaskOp(hir::TaskOp::Receive, vec![read]), option, span);
        self.until_none(cx, pattern, element, body, Some((receiver, source)), next, span)
    }

    /// `for value in group` (11.12): takes the next task to finish until
    /// none is left, with a loan of the group each turn, which so stays
    /// the program's.
    pub(super) fn for_group(
        &mut self,
        cx: &mut FnCx,
        pattern: &ast::Pattern,
        source: hir::Expr,
        element: Ty,
        body: &ast::Block,
    ) -> Option<hir::Stmt> {
        let (ty, span) = (source.ty, source.span);
        let place = self.loan_place(cx, source, "a `for` over a group", true, true)?;
        let option = self.types.intern(TyKind::Option(element));
        let group = Self::mk(hir::ExprKind::Loan(place), ty, span);
        let next = Self::mk(hir::ExprKind::TaskOp(hir::TaskOp::GroupNext, vec![group]), option, span);
        Some(self.until_none(cx, pattern, element, body, None, next, span))
    }

    /// A loop that binds `pattern` to each value `next` gives until `none`,
    /// after storing `source`, if given, in a hidden local.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn until_none(
        &mut self,
        cx: &mut FnCx,
        pattern: &ast::Pattern,
        element: Ty,
        body: &ast::Block,
        stored: Option<(LocalId, hir::Expr)>,
        next: hir::Expr,
        span: Span,
    ) -> hir::Stmt {
        let option = next.ty;
        cx.scopes.open();
        let context = PatternContext { in_match: false, mutable: false, loans: Loans::None };
        let pattern = self.pattern(cx, pattern, element, context);
        if let Some(missing) = crate::exhaust::refutation(&self.types, element, &pattern) {
            let message = format!("this pattern can fail, for example on `{missing}`");
            self.diags.error("E1201", pattern.span, message);
        }
        cx.loops.push(false);
        let body = self.turn_body(cx, body);
        cx.loops.pop();
        cx.scopes.close();
        let pattern_span = pattern.span;
        let some = hir::Pattern { kind: hir::PatKind::Variant(SOME, vec![pattern]), ty: option, span: pattern_span };
        let none = hir::Pattern { kind: hir::PatKind::Variant(NONE, Vec::new()), ty: option, span: pattern_span };
        let stop = hir::Block { stmts: vec![hir::Stmt::Break], tail: None, ty: Ty::NEVER };
        let arms = vec![
            hir::Arm { pattern: some, guard: None, body: Self::mk(hir::ExprKind::Block(body), Ty::UNIT, span) },
            hir::Arm { pattern: none, guard: None, body: Self::mk(hir::ExprKind::Block(stop), Ty::NEVER, span) },
        ];
        let step = Self::mk(hir::ExprKind::Match(Box::new(next), arms), Ty::UNIT, span);
        let body = hir::Block { stmts: vec![hir::Stmt::Expr(step)], tail: None, ty: Ty::UNIT };
        let mut stmts: Vec<hir::Stmt> =
            stored.map(|(cursor, source)| hir::Stmt::Let(cursor, source)).into_iter().collect();
        stmts.push(hir::Stmt::Loop { condition: None, body, span });
        hir::Stmt::Expr(Self::mk(hir::ExprKind::Block(hir::Block { stmts, tail: None, ty: Ty::UNIT }), Ty::UNIT, span))
    }

    /// The element type of a cursor: a type implementing `Iterator[T]` or a
    /// type parameter bound by it.
    pub(super) fn iterator_element(&mut self, ty: Ty) -> Option<Ty> {
        if self.is_abstract(ty) {
            return self.bounds_of(ty).into_iter().find(|(t, _)| *t == ITERATOR).map(|(_, args)| args[0]);
        }
        let candidates: Vec<(Ty, Ty, Vec<Ty>)> = self
            .impls
            .iter()
            .filter(|i| i.trait_id == ITERATOR)
            .map(|i| (i.target, i.trait_args[0], i.generics.clone()))
            .collect();
        for (target, element, generics) in candidates {
            let mut map = HashMap::new();
            if self.types.matches(target, ty, &generics, &mut map) {
                return Some(self.types.subst(element, &map));
            }
        }
        None
    }

    /// A warning of `tondo check --performance` (22.8), when the check asks
    /// for them; those of the standard library and of dependencies are
    /// dropped as every other warning of theirs.
    pub(super) fn costly(&mut self, code: &'static str, span: Span, message: String) {
        if crate::lints::performance() {
            self.diags.warning(code, span, message);
        }
    }

    /// Whether code runs on every turn of something: a loop's body, or a
    /// closure's, which an iterator calls for each element.
    pub(super) fn turns(cx: &FnCx) -> bool {
        !cx.loops.is_empty() || cx.per_element
    }

    /// `array` searched at `span`, by `contains` or `in`: when it is a
    /// binding declared before loops, each of them keeps it, to say whether
    /// it pushes to it too (W1023).
    pub(super) fn searched(cx: &mut FnCx, array: &hir::Expr, span: Span) {
        let hir::ExprKind::Local(local) = array.kind else { return };
        for turns in &mut cx.turn_arrays {
            if (local.0 as usize) < turns.start {
                turns.searched.push((local, span, array.span));
            }
        }
    }

    /// A binding pushed to, or inserted into, in the loops it was declared
    /// before (W1023).
    pub(super) fn grown(cx: &mut FnCx, local: hir::LocalId) {
        for turns in &mut cx.turn_arrays {
            if (local.0 as usize) < turns.start {
                turns.grown.insert(local);
            }
        }
    }

    /// W1023: an array searched at `span` on every turn of a loop that
    /// pushes to it, so that each turn looks at more of it: a `Set` beside
    /// it finds one at once.
    pub(super) fn searched_while_grown(&mut self, span: Span, array: Span) {
        let (code, array) = (self.sources.slice(span), self.sources.slice(array).to_string());
        let code = code.strip_prefix('(').and_then(|code| code.strip_suffix(')')).unwrap_or(code).to_string();
        let set = format!("{array}Set");
        let message = format!(
            "`{code}` looks at every element of `{array}`, which this loop pushes to, so each turn looks at more: \
             keep a `Set` beside it, `var {set} = {array}.toSet()` before the loop, ask `{set}.contains(...)`, and \
             `{set}.insert(...)` with each push"
        );
        self.costly("W1023", span, message);
    }

    /// What `tondo check --performance` says of a call: an array searched by
    /// a loop that pushes to it (W1023), or a pattern compiled each time the
    /// code that compiles it runs (W1025).
    pub(super) fn costly_call(&mut self, cx: &mut FnCx, called: &hir::Expr) {
        let hir::ExprKind::Call(hir::Callee::Fn(id), _, args) = &called.kind else { return };
        match self.signatures[id.0 as usize].name.as_str() {
            "Array.contains" if !args.is_empty() => Self::searched(cx, &args[0], called.span),
            "regex.Regex.compile"
                if (!cx.loops.is_empty() || cx.per_call)
                    && matches!(args.first().map(|a| &a.kind), Some(hir::ExprKind::Str(_))) =>
            {
                let code = self.sources.slice(called.span).to_string();
                let message = format!(
                    "`{code}` compiles its pattern every time this code runs: a context's field compiles it once, \
                     when first read: `context Patterns = {{ pattern: regex.Regex = {code}? }}`, and \
                     `Patterns.pattern` reads it"
                );
                self.costly("W1025", called.span, message);
            }
            _ => {}
        }
    }

    /// A method that changes a collection's extent or contents; the
    /// receiver must be a `var` place (10.5).
    pub(super) fn mutation_call(
        &mut self,
        cx: &mut FnCx,
        receiver: hir::Expr,
        method: &ast::Ident,
        args: &[ast::Arg],
        span: Span,
    ) -> hir::Expr {
        use hir::Mutation as M;
        let (ty, receiver_span) = (receiver.ty, receiver.span);
        let operation = format!("`{}`", method.name);
        let Some(hir::Place { local, path }) = self.loan_place(cx, receiver, &operation, true, true) else {
            return Self::error_expr(span);
        };
        let option = |this: &mut Self, t: Ty| this.types.intern(TyKind::Option(t));
        let (mutation, params, result) = match (method.name.as_str(), self.types.kind(ty).clone()) {
            ("push", TyKind::Array(e) | TyKind::Deque(e)) => (M::Push, vec![e], Ty::UNIT),
            ("pushFront", TyKind::Deque(e)) => (M::PushFront, vec![e], Ty::UNIT),
            ("pop", TyKind::Array(e) | TyKind::Deque(e)) => (M::Pop, vec![], option(self, e)),
            ("popFront", TyKind::Deque(e)) => (M::PopFront, vec![], option(self, e)),
            ("insert", TyKind::Array(e)) => (M::InsertAt, vec![Ty::INT, e], Ty::UNIT),
            ("removeAt", TyKind::Array(e)) => (M::RemoveAt, vec![Ty::INT], option(self, e)),
            ("clear", TyKind::Array(_) | TyKind::Deque(_) | TyKind::Map(..) | TyKind::Set(_)) => {
                (M::Clear, vec![], Ty::UNIT)
            }
            ("insert", TyKind::Map(k, v)) => (M::Insert, vec![k, v], option(self, v)),
            ("remove", TyKind::Map(k, v)) => (M::Remove, vec![k], option(self, v)),
            ("insert", TyKind::Set(k)) => (M::Insert, vec![k], Ty::BOOL),
            ("remove", TyKind::Set(k)) => (M::Remove, vec![k], Ty::BOOL),
            (_, TyKind::Error) => return Self::error_expr(span),
            _ => return self.no_method(ty, method, span),
        };
        if args.len() != params.len() {
            return self.arity_error(span, params.len(), args.len());
        }
        if matches!(mutation, M::Push | M::InsertAt)
            && path.is_empty()
            && matches!(self.types.kind(ty), TyKind::Array(_))
        {
            Self::grown(cx, local);
        }
        let values: Vec<hir::Expr> = args
            .iter()
            .zip(params)
            .map(|(a, t)| {
                let v = self.expr(cx, &a.value, Some(t));
                self.coerce(v, t)
            })
            .collect();
        // A queue taken from its front, the whole array moved each time.
        if matches!(mutation, M::RemoveAt)
            && matches!(values.first().map(|v| &v.kind), Some(hir::ExprKind::Int(0)))
            && Self::turns(cx)
        {
            let (code, array) = (self.sources.slice(span).to_string(), self.sources.slice(receiver_span).to_string());
            let message = format!(
                "`{code}` moves every other element of `{array}` on every turn: a `Deque` takes its first at once, \
                 with `popFront()`; or find where to cut once and take a `slice`"
            );
            self.costly("W1024", span, message);
        }
        // The receiver is lent before the values, as a method's `var self`
        // is (16.3): a value that changes it is `E1403`.
        let place = hir::Place { local, path };
        let receiver = Self::mk(hir::ExprKind::Loan(place.clone()), ty, receiver_span);
        self.check_loan_overlap(cx, std::iter::once(&receiver).chain(&values).map(|v| (v, Passed::Given)), span);
        Self::mk(hir::ExprKind::Mutate(mutation, place, values), result, span)
    }

    /// `value.method(args)` for an inherent method (11.5): the receiver is
    /// borrowed, or loaned for `mut self` and `var self`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn dot_call(
        &mut self,
        cx: &mut FnCx,
        callee: Callee,
        signature: Signature,
        prebound: HashMap<Ty, Ty>,
        receiver: hir::Expr,
        method: &ast::Ident,
        args: &[ast::Arg],
        expected: Option<Ty>,
        span: Span,
    ) -> hir::Expr {
        let ty = receiver.ty;
        let receiver = match signature.receiver {
            None => return self.no_receiver(ty, method, span),
            Some(mode @ (ast::Mode::Mut | ast::Mode::Var)) => {
                let receiver_span = receiver.span;
                let operation = format!("`{}`", method.name);
                // A trait's method may give `self` another value, as a
                // function a handle is lent to may.
                let own = !matches!(callee, Callee::Trait(..));
                match self.loan_place(cx, receiver, &operation, mode == ast::Mode::Var, own) {
                    Some(place) => Self::mk(hir::ExprKind::Loan(place), ty, receiver_span),
                    None => return Self::error_expr(span),
                }
            }
            Some(_) => receiver,
        };
        let target = CallTarget { prebound, ..CallTarget::new(callee, signature, expected) };
        self.call_signature(cx, target, Some(receiver), args, span)
    }

    pub(super) fn no_method(&mut self, ty: Ty, method: &ast::Ident, span: Span) -> hir::Expr {
        let mut message = format!("{} has no method `{}`", self.display(ty), method.name);
        if let Some(hint) = self.method_hint(ty, &method.name) {
            message = format!("{message}: {hint}");
        } else if let Some(trait_name) = self.implemented_trait_with(ty, &method.name) {
            // Implementations do not add methods to dot-calls on concrete types (12.7).
            message = format!(
                "{message}: `{0}` comes from the trait `{trait_name}`; call `{trait_name}.{0}(value, ...)`",
                method.name
            );
        } else if let Some(element) = self.iterator_element(ty)
            && let Some(hint) = self.collected_hint(element, &method.name)
        {
            // An iterator's adapters are lazy: an array has the rest.
            let message = format!("{message}: it is an iterator, and {hint}");
            self.diags.error("E1001", method.span, message);
            let call =
                if method.name == "toArray" { "collect".to_string() } else { format!("collect().{}", method.name) };
            self.diags.fix(format!("call `{call}`"), false, vec![(method.span, call)]);
            return Self::error_expr(span);
        } else if let Some(near) = self.closest_method(ty, &method.name) {
            message = format!("{message}; did you mean `{near}`?");
            self.diags.error("E1001", method.span, message);
            self.diags.fix(format!("call `{near}`"), false, vec![(method.span, near)]);
            return Self::error_expr(span);
        } else if let Some(shown) = self.api_name(ty) {
            message = format!("{message}: `tondo api {shown}` shows the methods it has");
        }
        self.diags.error("E1001", method.span, message);
        Self::error_expr(span)
    }

    /// E1001: `method` of `ty`, which has no `self`, where it needs one.
    fn no_receiver(&mut self, ty: Ty, method: &ast::Ident, span: Span) -> hir::Expr {
        let (owner, name) = (self.types.display(ty), &method.name);
        let message =
            format!("`{name}` is an operation of `{owner}` without a receiver: call it as `{owner}.{name}(...)`");
        self.diags.error("E1001", method.span, message);
        Self::error_expr(span)
    }

    /// What to write for `name` on an iterator of `element`, when an array
    /// has it, or it would make one: `collect()` first.
    fn collected_hint(&mut self, element: Ty, name: &str) -> Option<String> {
        if matches!(name, "toArray" | "toList" | "toVec" | "array" | "list") {
            return Some("`collect()` makes an array of its elements".into());
        }
        let array = self.types.intern(TyKind::Array(element));
        let key = self.owner_key(array);
        let of_array = self.methods.keys().any(|(owner, method)| *owner == key && method == name)
            || crate::api::builtin_methods("Array").contains(&name);
        of_array.then(|| format!("`collect()` makes an array of its elements, which has `{name}`"))
    }

    /// The name `tondo api` shows a type of the prelude or of a standard
    /// module by, with its methods: `String`, `Option`, `http.Response`;
    /// `none` for a type of the program.
    pub(super) fn api_name(&mut self, ty: Ty) -> Option<String> {
        let shown = match self.types.kind(ty) {
            TyKind::Option(_) => "Option".to_string(),
            TyKind::Result(..) => "Result".to_string(),
            _ => self.types.display(ty).split('[').next().unwrap_or_default().to_string(),
        };
        let known = match shown.split_once('.') {
            Some((module, _)) => {
                module == "prelude" || crate::api::standard_modules().contains(&format!("std.{module}"))
            }
            None => crate::api::standard("prelude").and_then(|api| crate::api::declared(&api, &shown)).is_some(),
        };
        known.then_some(shown)
    }

    /// The method of `ty` whose name looks like a typo of `name`: one the
    /// prelude or the program declares, or one the compiler implements.
    pub(super) fn closest_method(&mut self, ty: Ty, name: &str) -> Option<String> {
        let key = self.owner_key(ty);
        let owner = match self.types.kind(ty) {
            TyKind::String => "String".to_string(),
            TyKind::Array(_) => "Array".to_string(),
            TyKind::Deque(_) => "Deque".to_string(),
            TyKind::Map(..) => "Map".to_string(),
            TyKind::Set(_) => "Set".to_string(),
            _ => self.types.display(ty),
        };
        let declared = self.methods.keys().filter(|(k, _)| *k == key).map(|(_, n)| n.clone());
        let names: Vec<String> =
            declared.chain(crate::api::builtin_methods(&owner).iter().map(|name| name.to_string())).collect();
        closest(name, names.iter().map(String::as_str)).map(String::from)
    }

    /// A trait with a method named `name` that `ty` implements, if any.
    pub(super) fn implemented_trait_with(&mut self, ty: Ty, name: &str) -> Option<String> {
        let found = (0..self.traits.len() as u32).map(TraitId).filter(|t| self.traits[t.0 as usize].params.is_empty());
        let found: Vec<TraitId> =
            found.filter(|t| self.traits[t.0 as usize].methods.iter().any(|m| m.name == name)).collect();
        found.into_iter().find(|&t| self.satisfies(ty, t, &[])).map(|t| self.traits[t.0 as usize].name.clone())
    }

    /// The traits without parameters that give `ty` a method `name`.
    pub(super) fn traits_with(&mut self, ty: Ty, name: &str) -> Vec<(TraitId, Vec<Ty>)> {
        let candidates: Vec<TraitId> = (0..self.traits.len() as u32)
            .map(TraitId)
            .filter(|t| self.traits[t.0 as usize].methods.iter().any(|m| m.name == name))
            .collect();
        self.traits_among(ty, candidates)
    }

    /// Those of `candidates` that `ty` has, one with parameters once for each
    /// implementation of it.
    pub(super) fn traits_among(&mut self, ty: Ty, candidates: Vec<TraitId>) -> Vec<(TraitId, Vec<Ty>)> {
        let mut out = Vec::new();
        for t in candidates {
            match self.traits[t.0 as usize].params.is_empty() {
                true if self.satisfies(ty, t, &[]) => out.push((t, Vec::new())),
                true => {}
                // A trait with parameters, by the arguments of each of its
                // implementations for the type.
                false => out.extend(self.implemented_args(t, ty).into_iter().map(|args| (t, args))),
            }
        }
        out
    }

    /// The arguments of `trait_id` that `ty`'s implementations of it give,
    /// one list for each that holds: `[[Int]]` for `impl Pile[Int] for
    /// Scores`.
    fn implemented_args(&mut self, trait_id: TraitId, ty: Ty) -> Vec<Vec<Ty>> {
        let mut found: Vec<Vec<Ty>> = Vec::new();
        for index in self.impl_candidates(trait_id, ty) {
            let (target, trait_args, generics) =
                (self.impls[index].target, self.impls[index].trait_args.clone(), self.impls[index].generics.clone());
            let mut map = HashMap::new();
            if !self.types.matches(target, ty, &generics, &mut map) {
                continue;
            }
            // Arguments the target does not fix, as `impl[T] Pile[T] for
            // Box`, are none that a call could take.
            let args: Vec<Ty> = trait_args.iter().map(|&a| self.types.subst(a, &map)).collect();
            let mut left = Vec::new();
            args.iter().for_each(|&a| self.types.params_in(a, &mut left));
            if left.iter().any(|g| generics.contains(g)) {
                continue;
            }
            if self.satisfies(ty, trait_id, &args) && !found.contains(&args) {
                found.push(args);
            }
        }
        found
    }

    /// Whether `ty` is an array of tasks, `Array[Join[T]]`.
    pub(super) fn tasks_array(&self, ty: Ty) -> bool {
        matches!(*self.types.kind(self.types.repr(ty)), TyKind::Array(element)
            if matches!(self.types.kind(self.types.repr(element)), TyKind::Handle(Handle::Join, _)))
    }

    /// Whether the tasks of an array of tasks or of a group can fail: their
    /// result is `R ! E`.
    pub(super) fn tasks_fail(&self, ty: Ty) -> bool {
        let tasks = match *self.types.kind(self.types.repr(ty)) {
            TyKind::Array(element) => self.types.repr(element),
            _ => ty,
        };
        let result = self.types.repr(self.types.handle_result(tasks));
        matches!(*self.types.kind(result), TyKind::Result(_, error) if error != Ty::NEVER)
    }

    /// E1620: `waitOrCancel()` of tasks that cannot fail.
    pub(super) fn wait_or_cancel_unfailing(&mut self, ty: Ty, method: &ast::Ident, span: Span) -> hir::Expr {
        let message = format!(
            "the tasks of {} cannot fail, so there is no error to cancel the others on: write `wait()`",
            self.display(ty)
        );
        self.diags.error("E1620", method.span, message);
        self.diags.fix("write `wait()`", true, vec![(method.span, "wait".into())]);
        Self::error_expr(span)
    }

    /// The items of a tuple that holds a task (11.11), whose `wait()`,
    /// `waitOrCancel()` and `cancel()` it has.
    pub(super) fn tuple_of_tasks(&self, ty: Ty) -> Option<Vec<Ty>> {
        let TyKind::Tuple(items) = self.types.kind(self.types.repr(ty)).clone() else { return None };
        items.iter().any(|&item| self.is_join(item)).then_some(items)
    }

    fn is_join(&self, ty: Ty) -> bool {
        matches!(self.types.kind(self.types.repr(ty)), TyKind::Handle(Handle::Join, _))
    }

    /// The error of what a task gives, when it can fail.
    fn task_error(&self, result: Ty) -> Option<(Ty, Ty)> {
        match *self.types.kind(self.types.repr(result)) {
            TyKind::Result(value, error) if error != Ty::NEVER => Some((value, error)),
            _ => None,
        }
    }

    /// `wait()`, `waitOrCancel()` or `cancel()` of a tuple of tasks (11.11),
    /// written with what a single task and a group do, the tuple taken
    /// apart first: `wait()` each task's result, each with its type;
    /// `cancel()` every task, by a group; `waitOrCancel()` the values, or
    /// the first error to happen, as the union of the errors of those that
    /// can fail, which cancels the rest.
    pub(super) fn tuple_tasks(
        &mut self,
        cx: &mut FnCx,
        value: hir::Expr,
        items: Vec<Ty>,
        method: &ast::Ident,
        args: &[ast::Arg],
        span: Span,
    ) -> hir::Expr {
        if !args.is_empty() {
            return self.arity_error(span, 0, args.len());
        }
        let name = method.name.clone();
        if let Some((index, &item)) = items.iter().enumerate().find(|&(_, &item)| !self.is_join(item)) {
            let tasks = self.tasks_array(item) || self.tuple_of_tasks(item).is_some();
            let (what, advice) = match tasks {
                true => {
                    let what = if self.tasks_array(item) { "an array of tasks" } else { "a tuple of tasks" };
                    (what.to_string(), format!("wait it on its own, as `(first.{name}(), rest.{name}())`"))
                }
                false => (self.display(item), format!("wait the tasks on their own, as `(first.{name}(), name)`")),
            };
            let message = format!(
                "`{name}()` is a method of a tuple whose items are all tasks; item {} is {what}: {advice}",
                index + 1
            );
            self.diags.error("E1001", method.span, message);
            return Self::error_expr(span);
        }
        let results: Vec<Ty> = items.iter().map(|&item| self.types.handle_result(item)).collect();
        let errors: Vec<Ty> = results.iter().filter_map(|&r| self.task_error(r).map(|(_, e)| e)).collect();
        if name == "waitOrCancel" && errors.is_empty() {
            return self.wait_or_cancel_unfailing(value.ty, method, span);
        }
        // The tuple taken apart, a task in each binding.
        let joins: Vec<LocalId> = items.iter().map(|&item| self.hidden_local(cx, item)).collect();
        let parts =
            joins.iter().zip(&items).map(|(&local, &ty)| hir::Pattern { kind: hir::PatKind::Binding(local), ty, span });
        let pattern = hir::Pattern { kind: hir::PatKind::Fields(parts.collect()), ty: value.ty, span };
        let mut stmts = vec![hir::Stmt::Destructure(pattern, value)];
        let read = |local: LocalId, ty: Ty| Self::mk(hir::ExprKind::Local(local), ty, span);
        let lent =
            |local: LocalId, ty: Ty| Self::mk(hir::ExprKind::Loan(hir::Place { local, path: Vec::new() }), ty, span);
        let (tail, ty) = match name.as_str() {
            "wait" => {
                let waits = joins
                    .iter()
                    .zip(&items)
                    .zip(&results)
                    .map(|((&join, &item), &result)| {
                        Self::mk(hir::ExprKind::TaskOp(hir::TaskOp::Wait, vec![read(join, item)]), result, span)
                    })
                    .collect();
                let ty = self.types.intern(TyKind::Tuple(results.clone()));
                if !errors.is_empty() {
                    self.tuple_waits.insert(span);
                }
                (Self::mk(hir::ExprKind::Aggregate(waits), ty, span), ty)
            }
            "cancel" => {
                let group_ty = self.types.handle(Handle::Group, results[0]);
                let group = self.hidden_local(cx, group_ty);
                cx.mutable[group.0 as usize] = true;
                let made = Self::mk(hir::ExprKind::TaskOp(hir::TaskOp::GroupNew, Vec::new()), group_ty, span);
                stmts.push(hir::Stmt::Let(group, made));
                for (&join, &item) in joins.iter().zip(&items) {
                    let add =
                        hir::ExprKind::TaskOp(hir::TaskOp::GroupAdd, vec![lent(group, group_ty), read(join, item)]);
                    stmts.push(hir::Stmt::Expr(Self::mk(add, Ty::UNIT, span)));
                }
                let cancel = hir::ExprKind::TaskOp(hir::TaskOp::GroupCancel, vec![read(group, group_ty)]);
                (Self::mk(cancel, Ty::UNIT, span), Ty::UNIT)
            }
            _ => self.tuple_wait_or_cancel(cx, &mut stmts, &joins, &items, &results, &errors, span),
        };
        Self::mk(hir::ExprKind::Block(hir::Block { stmts, tail: Some(Box::new(tail)), ty }), ty, span)
    }

    /// `waitOrCancel()` of a tuple of tasks taken apart into `joins`: a group
    /// of them settles at the first error, which cancels the rest; then
    /// that error, widened to the union of their errors, or every value,
    /// each taken out of the group with its own type.
    #[allow(clippy::too_many_arguments)]
    fn tuple_wait_or_cancel(
        &mut self,
        cx: &mut FnCx,
        stmts: &mut Vec<hir::Stmt>,
        joins: &[LocalId],
        items: &[Ty],
        results: &[Ty],
        errors: &[Ty],
        span: Span,
    ) -> (hir::Expr, Ty) {
        let union = self.types.union(errors);
        let values: Vec<Ty> = results.iter().map(|&r| self.task_error(r).map_or(r, |(value, _)| value)).collect();
        let values_ty = self.types.intern(TyKind::Tuple(values.clone()));
        let ty = self.types.intern(TyKind::Result(values_ty, union));
        let read = |local: LocalId, ty: Ty| Self::mk(hir::ExprKind::Local(local), ty, span);
        let lent =
            |local: LocalId, ty: Ty| Self::mk(hir::ExprKind::Loan(hir::Place { local, path: Vec::new() }), ty, span);
        let group_ty = {
            let failing = self.types.intern(TyKind::Result(Ty::UNIT, union));
            self.types.handle(Handle::Group, failing)
        };
        let group = self.hidden_local(cx, group_ty);
        cx.mutable[group.0 as usize] = true;
        let made = Self::mk(hir::ExprKind::TaskOp(hir::TaskOp::GroupNew, Vec::new()), group_ty, span);
        stmts.push(hir::Stmt::Let(group, made));
        for (&join, &item) in joins.iter().zip(items) {
            let add = hir::ExprKind::TaskOp(hir::TaskOp::GroupAdd, vec![lent(group, group_ty), read(join, item)]);
            stmts.push(hir::Stmt::Expr(Self::mk(add, Ty::UNIT, span)));
        }
        let failed = self.hidden_local(cx, Ty::INT);
        let stops = Self::mk(hir::ExprKind::Bool(true), Ty::BOOL, span);
        let settle = hir::ExprKind::TaskOp(hir::TaskOp::GroupSettle, vec![lent(group, group_ty), stops]);
        stmts.push(hir::Stmt::Let(failed, Self::mk(settle, Ty::INT, span)));
        // What no path reaches: a task the group settled gives its result.
        let never = || {
            let message = Self::mk(hir::ExprKind::Str("a task of the tuple gave no result".into()), Ty::STRING, span);
            Self::mk(hir::ExprKind::Panic(Box::new(message), 8), Ty::NEVER, span)
        };
        // A task's result at its place in the group, or with -1 the first
        // not yet taken, in the order they were added.
        let take = |this: &mut Self, index: i128, result: Ty| {
            let option = this.types.intern(TyKind::Option(result));
            let at = Self::mk(hir::ExprKind::Int(index), Ty::INT, span);
            Self::mk(hir::ExprKind::TaskOp(hir::TaskOp::GroupTake, vec![lent(group, group_ty), at]), option, span)
        };
        let pattern = |kind: hir::PatKind, ty: Ty| hir::Pattern { kind, ty, span };
        // The first error, by the task it came from.
        let mut arms = Vec::new();
        for (index, &result) in results.iter().enumerate() {
            let Some((_, error)) = self.task_error(result) else { continue };
            let option = self.types.intern(TyKind::Option(result));
            let caught = self.hidden_local(cx, error);
            let err = pattern(hir::PatKind::Variant(ERR, vec![pattern(hir::PatKind::Binding(caught), error)]), result);
            let some = pattern(hir::PatKind::Variant(SOME, vec![err]), option);
            let widened = match error == union {
                true => read(caught, error),
                false => Self::mk(hir::ExprKind::Widen(Box::new(read(caught, error))), union, span),
            };
            let failure = Self::mk(hir::ExprKind::Variant(ERR, vec![(0, widened)]), ty, span);
            let other = pattern(hir::PatKind::Wildcard, option);
            let arms_of = vec![
                hir::Arm { pattern: some, guard: None, body: failure },
                hir::Arm { pattern: other, guard: None, body: never() },
            ];
            let taken = Self::mk(hir::ExprKind::Match(Box::new(take(self, index as i128, result)), arms_of), ty, span);
            let at = pattern(hir::PatKind::Literal(hir::Literal::Int(index as i128)), Ty::INT);
            arms.push(hir::Arm { pattern: at, guard: None, body: taken });
        }
        arms.push(hir::Arm { pattern: pattern(hir::PatKind::Wildcard, Ty::INT), guard: None, body: never() });
        let which = Self::mk(hir::ExprKind::Match(Box::new(read(failed, Ty::INT)), arms), ty, span);
        // Every value, each task's taken out with its type.
        let mut taken = Vec::new();
        for (&result, &value) in results.iter().zip(&values) {
            let option = self.types.intern(TyKind::Option(result));
            let got = self.hidden_local(cx, value);
            let inner = match self.task_error(result) {
                Some(_) => pattern(hir::PatKind::Variant(OK, vec![pattern(hir::PatKind::Binding(got), value)]), result),
                None => pattern(hir::PatKind::Binding(got), value),
            };
            let some = pattern(hir::PatKind::Variant(SOME, vec![inner]), option);
            let arms_of = vec![
                hir::Arm { pattern: some, guard: None, body: read(got, value) },
                hir::Arm { pattern: pattern(hir::PatKind::Wildcard, option), guard: None, body: never() },
            ];
            taken.push(Self::mk(hir::ExprKind::Match(Box::new(take(self, -1, result)), arms_of), value, span));
        }
        let all = Self::mk(hir::ExprKind::Aggregate(taken), values_ty, span);
        let succeeded = Self::mk(hir::ExprKind::Variant(OK, vec![(0, all)]), ty, span);
        let none = Self::mk(hir::ExprKind::Int(0), Ty::INT, span);
        let lost =
            Self::mk(hir::ExprKind::Binary(BinOp::Lt, Box::new(read(failed, Ty::INT)), Box::new(none)), Ty::BOOL, span);
        let block = |expr: hir::Expr| hir::Block { stmts: Vec::new(), ty: expr.ty, tail: Some(Box::new(expr)) };
        let chosen = hir::ExprKind::If(Box::new(lost), block(succeeded), Some(Box::new(which)));
        (Self::mk(chosen, ty, span), ty)
    }

    /// Whether `value` is a `wait()` of tasks that can fail, a group's or
    /// an array's, which gives every result, `Array[R ! E]` (11.11, 11.12).
    pub(super) fn waited_results(&self, value: &hir::Expr) -> bool {
        if self.tuple_waits.contains(&value.span) && matches!(self.types.kind(value.ty), TyKind::Tuple(_)) {
            return true;
        }
        let waits = match &value.kind {
            hir::ExprKind::TaskOp(hir::TaskOp::GroupWait, _) => true,
            hir::ExprKind::Call(Callee::Fn(id), ..) => {
                matches!(self.names.get("prelude.waitTasks"), Some(&ModuleName::Fn(wait)) if wait == *id)
            }
            _ => false,
        };
        waits
            && matches!(*self.types.kind(value.ty), TyKind::Array(element)
                if matches!(*self.types.kind(element), TyKind::Result(_, error) if error != Ty::NEVER))
    }

    /// Where `wait` is written in a `wait()` of tasks that can fail.
    pub(super) fn wait_name(&self, value: &hir::Expr) -> Option<Span> {
        if !self.waited_results(value) {
            return None;
        }
        let text = self.sources.file_of(value.span.start).slice(value.span);
        let start = value.span.start + text.rfind("wait")? as u32;
        Some(Span::new(start, start + 4))
    }

    /// E1621: a `wait()` of tasks that can fail used as one result, as
    /// `waitOrCancel()` gives it (11.12).
    pub(super) fn wait_as_result(&mut self, value: &hir::Expr) -> bool {
        if !self.waited_results(value) {
            return false;
        }
        let message = format!(
            "`wait()` gives every task's result, as {}, and cancels none; for the values or the first error, which cancels the other tasks, write `waitOrCancel()`",
            self.display(value.ty)
        );
        self.diags.error("E1621", value.span, message);
        if let Some(name) = self.wait_name(value) {
            self.diags.fix("write `waitOrCancel()`", true, vec![(name, "waitOrCancel".into())]);
        }
        true
    }

    /// Whether `name` is a method of a result that an array does not have.
    pub(super) fn result_only_method(&mut self, name: &str) -> bool {
        let (Some(result), Some(array)) = (self.intrinsic_owner("Result"), self.intrinsic_owner("Array")) else {
            return false;
        };
        self.methods.contains_key(&(result, name.to_string()))
            && !self.methods.contains_key(&(array, name.to_string()))
            && !crate::api::builtin_methods("Array").contains(&name)
    }

    /// Whether the language gives a type of its own a method `name`. Of the
    /// types it has no list of, all it knows.
    pub(super) fn language_method(&self, ty: Ty, name: &str) -> bool {
        let owner = match self.types.kind(ty) {
            TyKind::Adt(_) | TyKind::Tuple(_) | TyKind::Bool | TyKind::Char | TyKind::Byte => return false,
            TyKind::Int(_) | TyKind::Float(_) => return false,
            TyKind::String => "String",
            TyKind::Array(_) => "Array",
            TyKind::Deque(_) => "Deque",
            TyKind::Map(..) => "Map",
            TyKind::Set(_) => "Set",
            _ => return true,
        };
        crate::api::builtin_methods(owner).contains(&name)
    }

    /// The canonical spelling of a method that other languages name
    /// differently (10.2.3).
    pub(super) fn method_hint(&self, ty: Ty, name: &str) -> Option<&'static str> {
        if self.tasks_array(ty) {
            return Some(
                "an array of tasks is waited for whole with `wait()`, which gives every result in the array's \
                 order, with `waitOrCancel()`, which gives the values or the first error and cancels the rest, \
                 or stopped with `cancel()`",
            );
        }
        let hint = match (self.types.kind(ty), name) {
            (TyKind::Option(_), "unwrap" | "get" | "value" | "orElseThrow") => {
                "use `expect(message)`, which panics with the message on `none`; or `value ?? fallback`, `?` or `match`"
            }
            (TyKind::Option(_) | TyKind::Result(..), "unwrap_or" | "getOrElse" | "orElseGet" | "valueOr") => {
                "use `value ?? fallback`"
            }
            (TyKind::Option(_), "isPresent" | "is_some" | "hasValue") => "use `isSome()`",
            (TyKind::Option(_), "is_none" | "isEmpty" | "isAbsent") => "use `isNone()`",
            (TyKind::Result(..), "unwrap" | "get" | "value") => {
                "use `expect(message)`, which panics with the message on an error; or `value ?? fallback`, `?` or `match`"
            }
            (TyKind::Result(..), "is_ok" | "isSuccess") => "use `isOk()`",
            (TyKind::Result(..), "is_err" | "isFailure" | "isError") => "use `isErr()`",
            (TyKind::Result(..), "map_err" | "mapError") => "use `mapErr(transform)`",
            (TyKind::String, "toInt" | "parseInt" | "toInteger" | "toNumber" | "parse" | "atoi" | "toLong") => {
                "use `Int.parse(text)`, which gives `Int ! TextError`, or `Float.parse(text)`"
            }
            (TyKind::String, "toFloat" | "toDouble" | "parseFloat") => "use `Float.parse(text)`",
            (TyKind::String, "toLowerCase" | "lower" | "to_lowercase" | "downcase" | "lowercased") => "use `toLower()`",
            (TyKind::String, "toUpperCase" | "upper" | "to_uppercase" | "upcase" | "uppercased") => "use `toUpper()`",
            (TyKind::String, "strip" | "trimmed" | "trimSpace") => "use `trim()`, `trimStart()` or `trimEnd()`",
            (TyKind::String, "trimChars" | "trimMatches" | "trim_matches" | "trimFunc") => {
                "use `trim(characters)`, `trimStart(characters)` or `trimEnd(characters)`"
            }
            (TyKind::String, "cut" | "partition" | "split_once" | "splitAt") => {
                "use `splitOnce(separator)`, which gives `(String, String)?`"
            }
            (TyKind::String, "splitN" | "splitn") => "use `split(separator, limit: count)`",
            (TyKind::String, "indexOf" | "index" | "firstIndex") => "use `find(text)`, which gives `Int?`",
            (TyKind::String, "includes" | "has") => "use `contains(text)`",
            (TyKind::String, "starts_with" | "hasPrefix") => "use `startsWith(prefix)`",
            (TyKind::String, "ends_with" | "hasSuffix") => "use `endsWith(suffix)`",
            (TyKind::String, "format") => "interpolate the values: `\"{first} and {second}\"`",
            (TyKind::String, "join") => "an array joins its texts, `parts.join(separator)`",
            (TyKind::Array(_), "stream" | "iter" | "into_iter" | "asSequence") => {
                "an array has `map`, `filter` and the rest itself"
            }
            (TyKind::String, "equalsIgnoreCase" | "equalFold" | "eq_ignore_ascii_case" | "caseInsensitiveEquals") => {
                "use `equalsIgnoringCase(other)`"
            }
            (_, "toString" | "to_string" | "str" | "toStr" | "description") => "interpolate it: `\"{value}\"`",
            (_, "equals" | "eq" | "isEqual") => "compare with `==`",
            (_, "clone" | "copy" | "dup" | "deepCopy") => "values are copied on assignment: `let copy = value`",
            (TyKind::Array(_), "forEach" | "for_each" | "each") => "use `for value in array { ... }`",
            (TyKind::Array(_), "sort_by" | "sortWith" | "sorted_by") => "use `sortBy(key)`, or `sortedWith(compare)`",
            (TyKind::Array(_), "addAll" | "append_all" | "push_all") => "use `extend(other)`",
            (TyKind::Map(..), "forEach" | "each" | "items" | "iter") => "use `for (key, value) in map { ... }`",
            (TyKind::Map(..), "getOrDefault" | "get_or_default" | "get_or") => "use `map[key] ?? fallback`",
            (_, "size" | "count" | "len") => "use `length()`",
            (_, "empty") => "use `isEmpty()`",
            (TyKind::String, "charAt" | "at") => "use `text[index]`, or `get(index)` for a `Char?`",
            (TyKind::String, "substring" | "substr" | "slice") => "use `text[start:end]`",
            (
                TyKind::Array(_) | TyKind::Deque(_),
                "append" | "add" | "enqueue" | "pushBack" | "push_back" | "emplace_back",
            ) => "use `push(value)`",
            (TyKind::Array(_) | TyKind::Deque(_), "pop_back" | "removeLast") => "use `pop()`, which returns `T?`",
            (TyKind::Array(_) | TyKind::Deque(_), "peek" | "last" | "back") => "use `get(-1)`, which returns `T?`",
            (TyKind::Array(_) | TyKind::Deque(_), "first" | "front") => "use `get(0)`, which returns `T?`",
            (TyKind::Array(_) | TyKind::Deque(_), "popBack") => "use `pop()`",
            (TyKind::Deque(_), "dequeue" | "shift") => "use `popFront()`",
            (TyKind::Deque(_), "unshift" | "prepend") => "use `pushFront(value)`",
            (TyKind::Array(_), "dequeue" | "shift" | "popFront") => {
                "use `removeAt(0)`, or a `Deque` for a queue: `Deque[T]()` has `popFront()`"
            }
            (TyKind::Array(_), "unshift" | "prepend" | "pushFront") => {
                "use `insert(0, value)`, or a `Deque` for a queue: `Deque[T]()` has `pushFront(value)`"
            }
            (TyKind::Array(_), "remove") => "use `removeAt(index)`",
            (TyKind::Array(_), "indexOf" | "includes") => "use `value in array`",
            (TyKind::Deque(_), "insert" | "removeAt") => "a `Deque` only changes at its ends",
            (TyKind::Map(..), "put" | "set") => "use `insert(key, value)` or `map[key] = value`",
            (TyKind::Map(..), "containsKey" | "has") => "use `contains(key)`",
            (TyKind::Map(..) | TyKind::Set(_), "delete") => "use `remove(key)`",
            (TyKind::Set(_), "add") => "use `insert(value)`",
            (TyKind::Set(_), "has" | "includes") => "use `contains(value)`",
            _ => return None,
        };
        Some(hint)
    }

    pub(super) fn call(
        &mut self,
        cx: &mut FnCx,
        callee: &ast::Expr,
        args: &[ast::Arg],
        expected: Option<Ty>,
        span: Span,
    ) -> hir::Expr {
        // `simd.Vector128[Float32].zero()`: a function of a vector type.
        if let ast::ExprKind::Field(receiver, method) = &callee.kind
            && let Some((segments, written)) = Self::typed_receiver(receiver)
            && self.simd_named(segments).is_some()
        {
            let ty = ast::TypeExpr {
                kind: ast::TypeKind::Path { segments: segments.to_vec(), args: written },
                span: receiver.span,
            };
            let owner = self.resolve_type(&ty);
            if self.types.has_error(owner) {
                return Self::error_expr(span);
            }
            return self.simd_static(cx, owner, method, args, expected, span);
        }
        // `simd.Vector128.zero()`, its lanes' type the one expected.
        if let ast::ExprKind::Path(segments) = &callee.kind
            && let [module, name, method] = segments.as_slice()
            && let Some((width, mask)) = self.simd_named(&[module.clone(), name.clone()])
        {
            let Some(owner) = self.simd_owner(width, mask, expected) else {
                let message = format!(
                    "cannot infer the lanes' type of `simd.{0}`; write it: `simd.{0}[Float32].{1}(...)`",
                    name.name, method.name
                );
                self.diags.error("E1101", span, message);
                return Self::error_expr(span);
            };
            return self.simd_static(cx, owner, method, args, expected, span);
        }
        // `Box[Float].name(...)`: a function of a generic type, its type
        // arguments given where nothing else gives them.
        if let ast::ExprKind::Field(receiver, method) = &callee.kind
            && let Some((template, given)) = self.explicit_owner(cx, receiver)
        {
            return self.owner_call(cx, template, given, method, args, expected, span);
        }
        match &callee.kind {
            ast::ExprKind::Field(receiver, method) => {
                return self.method_call(cx, receiver, method, args, expected, span);
            }
            ast::ExprKind::Path(segments)
                if segments.len() > 1
                    && (self.lookup(cx, &segments[0].name).is_some()
                        || self.visible_capture(cx, &segments[0].name)
                        || self.template_field(cx, &segments[0].name).is_some()) =>
            {
                let (method, prefix) = segments.split_last().unwrap();
                let receiver_span = prefix[0].span.to(prefix.last().unwrap().span);
                let receiver = ast::Expr { kind: ast::ExprKind::Path(prefix.to_vec()), span: receiver_span };
                return self.method_call(cx, &receiver, method, args, expected, span);
            }
            // `Float.NaN.isNaN()`: a method of an intrinsic constant.
            ast::ExprKind::Path(segments)
                if segments.len() == 3
                    && !self.names.contains_key(&segments[0].name)
                    && self.lookup(cx, &segments[0].name).is_none()
                    && self
                        .intrinsic_owner(&segments[0].name)
                        .is_some_and(|ty| self.intrinsic_constant(ty, &segments[1].name).is_some()) =>
            {
                let (method, prefix) = segments.split_last().unwrap();
                let receiver_span = prefix[0].span.to(prefix[1].span);
                let receiver = ast::Expr { kind: ast::ExprKind::Path(prefix.to_vec()), span: receiver_span };
                return self.method_call(cx, &receiver, method, args, expected, span);
            }
            // `Limits.length()`, `Point.Origin.x.abs()`, `Request.user.isSome()`:
            // a method of a constant, of a context's field, or of its fields.
            ast::ExprKind::Path(segments) if self.value_named(cx, segments).is_some_and(|n| segments.len() > n) => {
                let (method, prefix) = segments.split_last().unwrap();
                let receiver_span = prefix[0].span.to(prefix.last().unwrap().span);
                let receiver = ast::Expr { kind: ast::ExprKind::Path(prefix.to_vec()), span: receiver_span };
                return self.method_call(cx, &receiver, method, args, expected, span);
            }
            // `Color.Red.describe()`: a method of a variant without payload.
            ast::ExprKind::Path(segments) if segments.len() == 3 && self.unit_variant(&segments[..2]) => {
                let (method, prefix) = segments.split_last().unwrap();
                let receiver_span = prefix[0].span.to(prefix[1].span);
                let receiver = ast::Expr { kind: ast::ExprKind::Path(prefix.to_vec()), span: receiver_span };
                return self.method_call(cx, &receiver, method, args, expected, span);
            }
            ast::ExprKind::Generic { base, args: type_args } => {
                return self.generic_call(cx, base, type_args, args, expected, span);
            }
            // `call().cast[U]()`: written after a call, the type argument
            // parses as an index.
            ast::ExprKind::Index { base, index } if matches!(&base.kind, ast::ExprKind::Field(_, m) if matches!(m.name.as_str(), "cast" | "toPointer" | "toFunction")) => {
                if let Some(ty) = Self::type_of_expr(index) {
                    return self.generic_call(cx, base, &[ty], args, expected, span);
                }
            }
            _ => {}
        }
        let ast::ExprKind::Path(segments) = &callee.kind else {
            // Any other expression is a value to call (11.7).
            let value = self.expr(cx, callee, None);
            return self.call_value(cx, value, args, expected, span);
        };
        let names: Vec<&str> = segments.iter().map(|s| s.name.as_str()).collect();
        // A constant may be a function (6.5), and so may a context's field.
        let named = self.value_named(cx, segments) == Some(names.len());
        if self.lookup(cx, names[0]).is_some() || self.visible_capture(cx, names[0]) || named {
            let value = self.expr(cx, callee, None);
            return self.call_value(cx, value, args, expected, span);
        }
        match names.as_slice() {
            ["Pointer", operation @ ("read" | "write" | "offset" | "address")] => {
                // The qualified form takes the pointer first (16.12).
                let [first, rest @ ..] = args else { return self.arity_error(span, 1, 0) };
                let receiver = self.expr(cx, &first.value, None);
                let method = ast::Ident { name: (*operation).to_string(), span: segments[1].span };
                if !matches!(self.types.kind(receiver.ty), TyKind::Pointer(_)) && !self.types.has_error(receiver.ty) {
                    let message = format!("expected a `Pointer[T]`, found {}", self.display(receiver.ty));
                    self.diags.error("E1102", receiver.span, message);
                    return Self::error_expr(span);
                }
                return self.raw(cx, receiver, &method, Vec::new(), rest, span);
            }
            ["String", "empty"] => {
                if !args.is_empty() {
                    return self.arity_error(span, 0, args.len());
                }
                return Self::mk(hir::ExprKind::Str(String::new()), Ty::STRING, span);
            }
            ["String", "fromBytes"] => {
                // `ok(text)`, or `InvalidData` when the bytes are not UTF-8.
                let [arg] = args else { return self.arity_error(span, 1, args.len()) };
                let bytes = self.types.intern(TyKind::Array(Ty::BYTE));
                let value = self.expr(cx, &arg.value, Some(bytes));
                let value = self.coerce(value, bytes);
                let maybe = self.types.intern(TyKind::Option(Ty::STRING));
                let ty = self.types.intern(TyKind::Result(Ty::STRING, self.text_error));
                let decoded = Self::mk(hir::ExprKind::StrOp(hir::StrOp::FromBytes, vec![value]), maybe, span);
                let text = self.hidden_local(cx, Ty::STRING);
                let pattern = |kind: hir::PatKind, ty: Ty| hir::Pattern { kind, ty, span };
                let read = Self::mk(hir::ExprKind::Local(text), Ty::STRING, span);
                let invalid = Self::mk(hir::ExprKind::Variant(3, Vec::new()), self.text_error, span);
                let arms = vec![
                    hir::Arm {
                        pattern: pattern(
                            hir::PatKind::Variant(SOME, vec![pattern(hir::PatKind::Binding(text), Ty::STRING)]),
                            maybe,
                        ),
                        guard: None,
                        body: Self::mk(hir::ExprKind::Variant(OK, vec![(0, read)]), ty, span),
                    },
                    hir::Arm {
                        pattern: pattern(hir::PatKind::Variant(NONE, Vec::new()), maybe),
                        guard: None,
                        body: Self::mk(hir::ExprKind::Variant(ERR, vec![(0, invalid)]), ty, span),
                    },
                ];
                return Self::mk(hir::ExprKind::Match(Box::new(decoded), arms), ty, span);
            }
            ["String", "fromChars"] => {
                let [arg] = args else { return self.arity_error(span, 1, args.len()) };
                let chars = self.types.intern(TyKind::Array(Ty::CHAR));
                let value = self.expr(cx, &arg.value, Some(chars));
                let value = self.coerce(value, chars);
                // Building the text cannot fail short of resource exhaustion.
                let text = Self::mk(hir::ExprKind::StrOp(hir::StrOp::FromChars, vec![value]), Ty::STRING, span);
                let ty = self.types.intern(TyKind::Result(Ty::STRING, self.text_error));
                return Self::mk(hir::ExprKind::Variant(OK, vec![(0, text)]), ty, span);
            }
            _ => {}
        }
        if let Some(retired) = self.retired_new(cx, segments, span) {
            return retired;
        }
        if let ["Array", "withCapacity"] = names.as_slice() {
            let message = "`Array.withCapacity` needs its element type: `Array.withCapacity[T](...)`";
            self.diags.error("E1101", span, message);
            return Self::error_expr(span);
        }
        if let [kind @ ("Array" | "Deque" | "Group")] = names.as_slice() {
            self.diags.error("E1101", span, format!("`{kind}` needs its element type: `{kind}[T]()`"));
            return Self::error_expr(span);
        }
        if let [kind @ ("Map" | "Set")] = names.as_slice() {
            let types = if *kind == "Map" { "K, V" } else { "T" };
            self.diags.error("E1101", span, format!("`{kind}` needs what it holds: `{kind}[{types}]()`"));
            return Self::error_expr(span);
        }
        if let ["Ref"] = names.as_slice()
            && self.lookup(cx, "Ref").is_none()
        {
            return self.ref_new(cx, args, None, expected, span);
        }
        if let ["WeakRef"] = names.as_slice()
            && self.lookup(cx, "WeakRef").is_none()
        {
            return self.weak_new(cx, args, expected, span);
        }
        if let ["channel"] = names.as_slice() {
            let message = "`channel` needs the type of its values: `channel[T]()`, or `channel[T](capacity)`";
            self.diags.error("E1101", span, message);
            return Self::error_expr(span);
        }
        // `Trait.method(value, ...)` calls an implementation explicitly (12.7).
        if let [trait_name, _] = names.as_slice()
            && let Some(&trait_id) = self.trait_names.get(trait_name)
            && !self.names.contains_key(trait_name)
            && !self.type_params.iter().any(|(name, _)| name == trait_name)
        {
            self.index_refer(&segments[0], crate::index::Key::Trait(trait_id.0));
            return self.trait_call(cx, trait_id, &segments[1], Vec::new(), args, expected, span);
        }
        // A method of a type of the language, with its receiver written first (11.5).
        if let [type_name, operation] = names.as_slice()
            && !self.names.contains_key(type_name)
            && let Some(owner) = self.intrinsic_owner(type_name)
            && self.number_kind(owner).is_none()
        {
            if let Some(&id) = self.methods.get(&(owner, operation.to_string()))
                && self.signatures[id.0 as usize].receiver.is_some()
            {
                let signature = self.signatures[id.0 as usize].clone();
                let target = CallTarget::new(Callee::Fn(id), signature, expected);
                return self.call_signature(cx, target, None, args, span);
            }
            if crate::api::builtin_methods(type_name).contains(operation) {
                let [first, rest @ ..] = args else { return self.arity_error(span, 1, 0) };
                return self.language_call(cx, owner, first, &segments[1], rest, expected, span);
            }
        }
        // `Type.operation(...)`: an associated operation, or a method with
        // its receiver written first (11.5). Operations and variants never
        // share a name.
        if let [type_name, operation] = names.as_slice()
            && matches!(self.names.get(type_name), None | Some(ModuleName::Fn(_)))
            && let Some(owner) = self.type_named(type_name)
        {
            let integer = self.bound_by(owner, self.integer);
            if let Some(kind) = self.number_kind(owner).or(integer.then_some(crate::numbers::Kind::Int(IntTy::I64))) {
                let find = |receiver: bool| match integer {
                    true => crate::numbers::find_integer(operation, receiver),
                    false => crate::numbers::find(kind, operation, receiver),
                };
                if let Some(entry) = find(false) {
                    return self.number_function(cx, owner, entry, args, expected, span);
                }
                // A method with its receiver written first: `Int.abs(x)` (11.5).
                if let Some(entry) = find(true)
                    && let Some((first, rest)) = args.split_first()
                {
                    let receiver = self.expr(cx, &first.value, Some(owner));
                    let receiver = self.coerce(receiver, owner);
                    let signature = self.number_signature(owner, entry);
                    let callee = Callee::Std(StdFn::Number(entry.op));
                    let target = CallTarget::new(callee, signature, expected);
                    return self.call_signature(cx, target, Some(receiver), rest, span);
                }
            }
            if let Some(id) = self.methods.get(&(owner, operation.to_string())).copied() {
                self.index_refer(&segments[0], crate::index::Key::Type(segments[0].name.clone()));
                self.index_refer(&segments[1], crate::index::Key::Fn(id.0));
                self.check_method_visible(id, span);
                let signature = self.signatures[id.0 as usize].clone();
                let target = CallTarget::new(Callee::Fn(id), signature, expected);
                return self.call_signature(cx, target, None, args, span);
            }
            if self.types.variants(owner).is_none()
                || matches!(self.types.kind(owner), TyKind::Option(_) | TyKind::Result(..))
            {
                let message = format!("`{type_name}` has no operation named `{operation}`");
                self.diags.error("E1001", segments[1].span, message);
                return Self::error_expr(span);
            }
        }
        if let Some(resolved) = self.variant_path(segments) {
            if let Some(arg) = args.iter().find(|a| a.name.is_some() || a.mode != ast::Mode::Value || a.spread) {
                return self.unsupported_expr(arg.span, "this argument form in a variant constructor");
            }
            let Some((ty, variant)) = resolved else { return Self::error_expr(span) };
            let Payload::Tuple(types) = self.payload(ty, variant) else {
                let message = format!("`{}` does not take positional values", Self::path_text(segments));
                self.diags.error("E1102", span, message);
                return Self::error_expr(span);
            };
            if types.len() != args.len() {
                return self.arity_error(span, types.len(), args.len());
            }
            // A generic enum's arguments come from the expected type and the
            // payload; values that need context wait for the others.
            let mut inference = self.generic_inference(ty, expected);
            let mut checked: Vec<Option<hir::Expr>> = (0..args.len()).map(|_| None).collect();
            for pass in 0..2 {
                for (index, (arg, &payload)) in args.iter().zip(&types).enumerate() {
                    if checked[index].is_some() {
                        continue;
                    }
                    let expected = match &inference {
                        Some(inference) => self.inferred(inference, payload),
                        None => Some(payload),
                    };
                    if pass == 0 && expected.is_none() && self.needs_context(&arg.value) {
                        continue;
                    }
                    let inferring = u32::from(inference.is_some());
                    self.inferring += inferring;
                    let value = self.expr(cx, &arg.value, expected);
                    self.inferring -= inferring;
                    if let Some(inference) = &mut inference {
                        self.unify(inference, payload, value.ty);
                    }
                    checked[index] = Some(value);
                }
            }
            let values: Vec<hir::Expr> = checked.into_iter().map(Option::unwrap).collect();
            let (ty, map) = match inference {
                Some(inference) => (self.finish_inference(&inference, ty, span), inference.map),
                None => (ty, HashMap::new()),
            };
            let values = values
                .into_iter()
                .zip(types)
                .enumerate()
                .map(|(index, (value, payload))| {
                    let payload = self.types.subst(payload, &map);
                    (index as u32, self.coerce(value, payload))
                })
                .collect();
            return Self::mk(hir::ExprKind::Variant(variant, values), ty, span);
        }
        match (names.as_slice(), self.names.get(names[0]).copied()) {
            ([_, member], Some(ModuleName::Module(module))) if let Some(id) = self.companion_fn(module, member) => {
                let signature = self.signatures[id.0 as usize].clone();
                let target = CallTarget::new(Callee::Fn(id), signature, expected);
                self.call_signature(cx, target, None, args, span)
            }
            (["panic"], _) => self.panic_call(cx, args, span),
            (["assert"], _) => {
                let Some((condition, parts)) = args.split_first() else {
                    return self.arity_error(span, 1, 0);
                };
                let source = self.sources.slice(condition.value.span).to_string();
                let written = matches!(condition.value.kind, ast::ExprKind::Binary(..));
                let condition = self.expr(cx, &condition.value, Some(Ty::BOOL));
                let condition = self.coerce(condition, Ty::BOOL);
                let (sides, condition, detail) = match written {
                    true => self.compared(cx, condition),
                    false => (Vec::new(), condition, None),
                };
                let parts = parts
                    .iter()
                    .map(|p| {
                        let part = self.expr(cx, &p.value, Some(Ty::STRING));
                        self.coerce(part, Ty::STRING)
                    })
                    .collect();
                let condition = Box::new(condition);
                let assert = Self::mk(hir::ExprKind::Assert { condition, parts, source, detail }, Ty::UNIT, span);
                if sides.is_empty() {
                    return assert;
                }
                let block = hir::Block { stmts: sides, tail: Some(Box::new(assert)), ty: Ty::UNIT };
                Self::mk(hir::ExprKind::Block(block), Ty::UNIT, span)
            }
            ([_], Some(ModuleName::Newtype(ty))) => {
                self.index_refer(&segments[0], crate::index::Key::Type(segments[0].name.clone()));
                let [arg] = args else {
                    return self.arity_error(span, 1, args.len());
                };
                let TyKind::Adt(id) = self.types.kind(ty) else { unreachable!() };
                let AdtKind::Newtype(inner) = self.types.adt(*id).kind else { unreachable!() };
                let value = self.expr(cx, &arg.value, Some(inner));
                let value = self.coerce(value, inner);
                Self::mk(hir::ExprKind::Retype(Box::new(value)), ty, span)
            }
            ([_], Some(ModuleName::Fn(id))) if Some(id) == self.main_fn() => self.main_called(span),
            ([_], Some(ModuleName::Fn(id))) => {
                self.index_refer(&segments[0], crate::index::Key::Fn(id.0));
                let signature = self.signatures[id.0 as usize].clone();
                let target = CallTarget::new(Callee::Fn(id), signature, expected);
                self.call_signature(cx, target, None, args, span)
            }
            ([_], Some(ModuleName::Extern(id))) => self.extern_call(cx, id, args, expected, span),
            ([_, member], Some(ModuleName::Module(StdModule::Console))) => {
                // `print` and `println` only append to the output buffer and
                // cannot fail; delivery errors surface through `flush` (19.1).
                let writer = self.types.handle(Handle::Writer, Ty::UNIT);
                let reader = self.types.handle(Handle::Reader, Ty::UNIT);
                let (function, params, result) = match *member {
                    "print" => (StdFn::ConsolePrint, vec![Ty::STRING], Ty::UNIT),
                    "println" => (StdFn::ConsolePrintln, vec![Ty::STRING], Ty::UNIT),
                    "eprint" => (StdFn::ConsoleEprint, vec![Ty::STRING], Ty::UNIT),
                    "eprintln" => (StdFn::ConsoleEprintln, vec![Ty::STRING], Ty::UNIT),
                    "flush" => {
                        let failing = self.types.intern(TyKind::Result(Ty::UNIT, self.io_error));
                        (StdFn::ConsoleFlush, Vec::new(), failing)
                    }
                    "readLine" => {
                        let line = self.types.intern(TyKind::Option(Ty::STRING));
                        (StdFn::ConsoleReadLine, Vec::new(), line)
                    }
                    "stdout" => (StdFn::ConsoleStream(0), Vec::new(), writer),
                    "stderr" => (StdFn::ConsoleStream(1), Vec::new(), writer),
                    "stdin" => (StdFn::ConsoleStream(2), Vec::new(), reader),
                    "setOutput" => (StdFn::ConsoleSet(0), vec![writer], Ty::UNIT),
                    "setError" => (StdFn::ConsoleSet(1), vec![writer], Ty::UNIT),
                    "setInput" => (StdFn::ConsoleSet(2), vec![reader], Ty::UNIT),
                    _ => {
                        let mut message = format!("module `console` has no function `{member}`");
                        if matches!(*member, "log" | "info" | "WriteLine" | "Println" | "printf" | "debug") {
                            message.push_str(": `console.println(text)` writes a line");
                        } else if matches!(*member, "error" | "warn") {
                            message.push_str(": `console.eprintln(text)` writes a line to the error output");
                        }
                        self.diags.error("E1001", segments[1].span, message);
                        return Self::error_expr(span);
                    }
                };
                let signature = Signature::simple(params, result);
                let target = CallTarget::new(Callee::Std(function), signature, expected);
                self.call_signature(cx, target, None, args, span)
            }
            ([_, member], Some(ModuleName::Module(StdModule::Testing))) => {
                let (function, param) = match *member {
                    // An assertion that fails, or a skip: both end the test
                    // or suite where they are called.
                    "failNow" | "skip" => {
                        let [arg] = args else {
                            return self.arity_error(span, 1, args.len());
                        };
                        let message = self.expr(cx, &arg.value, Some(Ty::STRING));
                        let message = Box::new(self.coerce(message, Ty::STRING));
                        // Cleanup runs to its end: a `skip` there is a panic (testing 7.4).
                        let code = match (*member, cx.deferred) {
                            ("failNow", _) => hir::FAIL_NOW,
                            (_, true) => hir::SKIP_IN_CLEANUP,
                            _ => hir::SKIP,
                        };
                        return Self::mk(hir::ExprKind::Panic(message, code), Ty::NEVER, span);
                    }
                    "withVirtualTime" => return self.with_virtual_time(cx, args, span),
                    "bench" => return self.bench(cx, args, span),
                    "allocations" => return self.allocations(cx, args, span, false),
                    "heapAllocations" => return self.allocations(cx, args, span, true),
                    "fuzz" => return self.fuzz(cx, args, span),
                    "keep" => {
                        let [arg] = args else {
                            return self.arity_error(span, 1, args.len());
                        };
                        let value = self.expr(cx, &arg.value, None);
                        let call = hir::ExprKind::Call(Callee::Std(StdFn::Keep), vec![value.ty], vec![value]);
                        return Self::mk(call, Ty::UNIT, span);
                    }
                    "log" => (StdFn::TestLog, vec![Ty::STRING]),
                    "tags" => (StdFn::TestTags, vec![self.types.intern(TyKind::Map(Ty::STRING, Ty::STRING))]),
                    "attach" => {
                        (StdFn::TestAttach, vec![Ty::STRING, Ty::STRING, self.types.intern(TyKind::Array(Ty::BYTE))])
                    }
                    "snapshot" => return self.snapshot(cx, args, span),
                    _ => {
                        let mut message = format!("module `testing` has no function `{member}`");
                        let lowered = member.to_ascii_lowercase();
                        if ["assert", "check", "expect", "ensure", "verify"]
                            .iter()
                            .any(|word| lowered.starts_with(word))
                        {
                            message.push_str(": a test checks a condition with `assert(condition)`, or `assert(condition, \"message\")`, which needs no import");
                        }
                        self.diags.error("E1001", segments[1].span, message);
                        return Self::error_expr(span);
                    }
                };
                let signature = Signature::simple(param, Ty::UNIT);
                let target = CallTarget::new(Callee::Std(function), signature, expected);
                self.call_signature(cx, target, None, args, span)
            }
            ([_, member @ ("offer" | "tryOffer")], Some(ModuleName::Module(StdModule::InternalChannel))) => {
                let [sender, value] = args else { return self.arity_error(span, 2, args.len()) };
                let sender = self.expr(cx, &sender.value, None);
                let TyKind::Handle(Handle::Sender, item) = *self.types.kind(sender.ty) else {
                    let message = format!("`{member}` sends through a `Sender`, found {}", self.display(sender.ty));
                    self.diags.error("E1102", sender.span, message);
                    return Self::error_expr(span);
                };
                let value = self.expr(cx, &value.value, Some(item));
                let value = self.coerce(value, item);
                let op = if *member == "offer" { hir::TaskOp::Offer } else { hir::TaskOp::TryOffer };
                Self::mk(hir::ExprKind::TaskOp(op, vec![sender, value]), Ty::INT, span)
            }
            ([_, "keep"], Some(ModuleName::Module(StdModule::InternalTasks))) => {
                let [permit] = args else { return self.arity_error(span, 1, args.len()) };
                let ty = self.types.handle(Handle::Permit, Ty::UNIT);
                let permit = self.expr(cx, &permit.value, Some(ty));
                let permit = self.coerce(permit, ty);
                Self::mk(hir::ExprKind::TaskOp(hir::TaskOp::PermitKeep, vec![permit]), Ty::UNIT, span)
            }
            (
                [_, member],
                Some(ModuleName::Module(
                    module @ (StdModule::InternalJson
                    | StdModule::InternalMemory
                    | StdModule::InternalRegex
                    | StdModule::InternalReflect
                    | StdModule::InternalText
                    | StdModule::InternalMath
                    | StdModule::InternalCpu
                    | StdModule::InternalLibrary
                    | StdModule::InternalMeta
                    | StdModule::InternalCodec
                    | StdModule::InternalHttp
                    | StdModule::InternalToml
                    | StdModule::InternalYaml
                    | StdModule::InternalMsgpack
                    | StdModule::InternalProtobuf
                    | StdModule::InternalGrpc
                    | StdModule::InternalCbor
                    | StdModule::InternalNet
                    | StdModule::InternalFuzz
                    | StdModule::InternalModel
                    | StdModule::InternalPanic
                    | StdModule::InternalTime
                    | StdModule::InternalContext
                    | StdModule::InternalFs
                    | StdModule::InternalEnv
                    | StdModule::InternalProcess
                    | StdModule::InternalSql
                    | StdModule::InternalImage
                    | StdModule::InternalTasks),
                )),
            ) => {
                // `checkpoint()`, which compiled code checks in place (11.15),
                // and `cutCheckpoint()`, after which its function's caller asks.
                if module == StdModule::InternalTasks
                    && let Some(point) = match *member {
                        "checkpoint" => Some(StdFn::Checkpoint),
                        "cutCheckpoint" => Some(StdFn::CutCheckpoint),
                        _ => None,
                    }
                {
                    if !args.is_empty() {
                        return self.arity_error(span, 0, args.len());
                    }
                    return Self::mk(
                        hir::ExprKind::Call(hir::Callee::Std(point), Vec::new(), Vec::new()),
                        Ty::UNIT,
                        span,
                    );
                }
                // `has(feature)`: what `cpu.has` answers when the build's
                // level does not say (toolchain 7.8).
                if module == StdModule::InternalCpu && *member == "has" {
                    let [arg] = args else { return self.arity_error(span, 1, args.len()) };
                    let feature = self.expr(cx, &arg.value, None);
                    return Self::mk(
                        hir::ExprKind::Call(hir::Callee::Std(StdFn::CpuHas), Vec::new(), vec![feature]),
                        Ty::BOOL,
                        span,
                    );
                }
                // `raise(code, message)`: a panic of the language's, as
                // `P0006` when shapes do not fit, which the standard
                // library's own code finds (15.9).
                if module == StdModule::InternalPanic && *member == "raise" {
                    let [code, message] = args else { return self.arity_error(span, 2, args.len()) };
                    let ast::ExprKind::Int { value: code, .. } = code.value.kind else {
                        self.diags.error("E1901", code.value.span, "`raise` takes the number of a panic, as `6`");
                        return Self::error_expr(span);
                    };
                    let message = self.expr(cx, &message.value, Some(Ty::STRING));
                    let message = self.coerce(message, Ty::STRING);
                    return Self::mk(hir::ExprKind::Panic(Box::new(message), code as u32), Ty::NEVER, span);
                }
                // `built()`: what `env.build()` reports, read now and kept as
                // a constant (standard library 14.3.6).
                if module == StdModule::InternalEnv && *member == "built" {
                    let described = self.built.as_ref().map(crate::built::describe).unwrap_or_default();
                    return Self::mk(hir::ExprKind::Str(described), Ty::STRING, span);
                }
                // `joined(values, separator)`: the elements' `Display`, with
                // the separator between, into one text, as `Array.join`.
                if module == StdModule::InternalText && *member == "joined" {
                    let [values, separator] = args else { return self.arity_error(span, 2, args.len()) };
                    let values = self.expr(cx, &values.value, None);
                    let separator = self.expr(cx, &separator.value, Some(Ty::STRING));
                    let separator = self.coerce(separator, Ty::STRING);
                    let joined = hir::ExprKind::ArrayOp(hir::ArrayOp::Join, vec![values, separator]);
                    return Self::mk(joined, Ty::STRING, span);
                }
                // `nativeOrder(values)` and `sortedNatively(values)`: what
                // the runtime sorts, as `Array.sorted` does.
                if module == StdModule::InternalText && matches!(*member, "nativeOrder" | "sortedNatively") {
                    let [values] = args else { return self.arity_error(span, 1, args.len()) };
                    let values = self.expr(cx, &values.value, None);
                    let (op, ty) = match *member {
                        "nativeOrder" => (hir::ArrayOp::NativeOrder, Ty::BOOL),
                        _ => (hir::ArrayOp::SortedNatively, values.ty),
                    };
                    return Self::mk(hir::ExprKind::ArrayOp(op, vec![values]), ty, span);
                }
                if module == StdModule::InternalReflect && *member == "same" {
                    let [left, right] = args else { return self.arity_error(span, 2, args.len()) };
                    let values = vec![self.expr(cx, &left.value, None), self.expr(cx, &right.value, None)];
                    let result = self.types.intern(TyKind::Option(Ty::BOOL));
                    return Self::mk(hir::ExprKind::Reflect(hir::ReflectOp::Same, values[0].ty, values), result, span);
                }
                if module == StdModule::InternalReflect
                    && matches!(*member, "box" | "describe" | "unseen" | "part" | "broken")
                {
                    let [arg] = args else {
                        return self.arity_error(span, 1, args.len());
                    };
                    let value = self.expr(cx, &arg.value, None);
                    let own = |this: &Self, name: &str| match this.type_names.get(name) {
                        Some(&TypeName::Nominal(ty)) => ty,
                        _ => unreachable!("`{name}` is `std.reflect`'s, which alone calls this"),
                    };
                    let (op, result) = match *member {
                        "unseen" => (hir::ReflectOp::Unseen, own(self, "reflect.Unseen")),
                        "part" => (hir::ReflectOp::Part, own(self, "reflect.Value")),
                        "broken" => {
                            let rule = self.types.intern(TyKind::Tuple(vec![Ty::STRING, Ty::STRING]));
                            (hir::ReflectOp::Broken, self.types.intern(TyKind::Array(rule)))
                        }
                        "box" => (hir::ReflectOp::Box, self.types.handle(Handle::ReflectBox, Ty::UNIT)),
                        _ => (hir::ReflectOp::Describe, Ty::STRING),
                    };
                    return Self::mk(hir::ExprKind::Reflect(op, value.ty, vec![value]), result, span);
                }
                let module = match module {
                    StdModule::InternalJson => "json",
                    StdModule::InternalMemory => "memory",
                    StdModule::InternalRegex => "regex",
                    StdModule::InternalText => "text",
                    StdModule::InternalMath => "math",
                    StdModule::InternalMeta => "meta",
                    StdModule::InternalCodec => "codec",
                    StdModule::InternalHttp => "http",
                    StdModule::InternalToml => "toml",
                    StdModule::InternalYaml => "yaml",
                    StdModule::InternalMsgpack => "msgpack",
                    StdModule::InternalProtobuf => "protobuf",
                    StdModule::InternalGrpc => "grpc",
                    StdModule::InternalCbor => "cbor",
                    StdModule::InternalNet => "net",
                    StdModule::InternalFuzz => "fuzz",
                    StdModule::InternalModel => "model",
                    StdModule::InternalPanic => "panic",
                    StdModule::InternalTime => "time",
                    StdModule::InternalContext => "context",
                    StdModule::InternalFs => "fs",
                    StdModule::InternalEnv => "env",
                    StdModule::InternalProcess => "process",
                    StdModule::InternalSql => "sql",
                    StdModule::InternalImage => "image",
                    StdModule::InternalTasks => "tasks",
                    StdModule::InternalLibrary => "library",
                    _ => "reflect",
                };
                let found =
                    hir::NATIVES.iter().position(|n| n.receiver.is_none() && n.module == module && n.name == *member);
                let Some(index) = found else {
                    let message = format!("module `{}` has no function `{member}`", segments[0].name);
                    self.diags.error("E1001", segments[1].span, message);
                    return Self::error_expr(span);
                };
                let native = &hir::NATIVES[index];
                let params = native.params.iter().map(|&t| self.native_ty(t)).collect();
                // A channel's values are of the type the caller expects.
                let result = match (native.result, expected) {
                    (hir::NativeTy::Receiver, Some(expected))
                        if matches!(self.types.kind(expected), TyKind::Handle(Handle::Receiver, _)) =>
                    {
                        expected
                    }
                    (result, _) => self.native_ty(result),
                };
                let mut signature = Signature::simple(params, result);
                // A value of one owner is lent to the runtime, which keeps none.
                for (mode, param) in signature.modes.iter_mut().zip(native.params) {
                    if matches!(param, hir::NativeTy::Owned) {
                        *mode = ast::Mode::Ref;
                    }
                }
                let target = CallTarget::new(Callee::Std(StdFn::Native(index as u16)), signature, expected);
                self.call_signature(cx, target, None, args, span)
            }
            ([_, member], Some(ModuleName::Module(StdModule::Process))) => {
                use hir::ProcessFn as P;
                let command = self.types.handle(Handle::Command, Ty::UNIT);
                let s = Ty::STRING;
                let mut signature = match *member {
                    "command" => {
                        let arguments = self.types.intern(TyKind::Array(s));
                        let mut signature = Signature::simple(vec![s, arguments], command);
                        signature.names = vec!["program".into(), "arguments".into()];
                        signature.variadic = true;
                        signature
                    }
                    "shell" => Signature::simple(vec![s], command),
                    "exit" => Signature::simple(vec![Ty::INT], Ty::NEVER),
                    "signals" => {
                        let signal = self.process.expect("declared with the module").signal;
                        let wanted = self.types.intern(TyKind::Array(signal));
                        let mut signature =
                            Signature::simple(vec![wanted], self.types.handle(Handle::Receiver, signal));
                        signature.names = vec!["wanted".into()];
                        signature.variadic = true;
                        signature
                    }
                    _ => {
                        let message =
                            format!("module `process` has no function `{member}`{}", std_alias("process", member));
                        self.diags.error("E1001", segments[1].span, message);
                        return Self::error_expr(span);
                    }
                };
                let function = match *member {
                    "command" => P::Command,
                    "shell" => P::Shell,
                    "signals" => P::Signals,
                    _ => P::Exit,
                };
                if function == P::Shell {
                    signature.names = vec!["text".into()];
                }
                let target = CallTarget::new(Callee::Std(StdFn::Process(function)), signature, expected);
                self.call_signature(cx, target, None, args, span)
            }
            ([_, member], Some(ModuleName::Module(StdModule::Env))) => {
                use hir::EnvFn as E;
                let s = Ty::STRING;
                let names = self.types.intern(TyKind::Array(s));
                let map = self.types.intern(TyKind::Map(s, s));
                let (function, params, result) = match *member {
                    "args" => (E::Args, vec![], names),
                    "get" => (E::Get, vec![("name", s)], self.types.intern(TyKind::Option(s))),
                    "vars" => (E::Vars, vec![], map),
                    "set" => (E::Set, vec![("name", s), ("value", s)], Ty::UNIT),
                    "setAll" => (E::SetAll, vec![("values", map)], Ty::UNIT),
                    "remove" => (E::Remove, vec![("name", s)], Ty::UNIT),
                    "currentDirectory" => (E::CurrentDirectory, vec![], s),
                    "setCurrentDirectory" => {
                        let error = self.env_error.expect("declared with the module");
                        (E::SetCurrentDirectory, vec![("path", s)], self.types.intern(TyKind::Result(Ty::UNIT, error)))
                    }
                    "syncNative" => (E::SyncNative, vec![], Ty::UNIT),
                    "hostname" => (E::Hostname, vec![], s),
                    "processId" => (E::ProcessId, vec![], Ty::INT),
                    "executable" => (E::Executable, vec![], s),
                    "invokedAs" => (E::InvokedAs, vec![], s),
                    _ => {
                        let message = format!("module `env` has no function `{member}`{}", std_alias("env", member));
                        self.diags.error("E1001", segments[1].span, message);
                        return Self::error_expr(span);
                    }
                };
                let (names, params): (Vec<&str>, Vec<Ty>) = params.into_iter().unzip();
                let mut signature = Signature::simple(params, result);
                signature.names = names.into_iter().map(String::from).collect();
                let target = CallTarget::new(Callee::Std(StdFn::Env(function)), signature, expected);
                self.call_signature(cx, target, None, args, span)
            }
            ([_, member], Some(ModuleName::Module(StdModule::Io))) => {
                use hir::IoFn as I;
                let (function, params, result) = match *member {
                    "reader" => (I::Reader, vec![Ty::STRING], self.types.handle(Handle::Reader, Ty::UNIT)),
                    "discard" => (I::Discard, Vec::new(), self.types.handle(Handle::Writer, Ty::UNIT)),
                    "Buffer" => (I::BufferNew, Vec::new(), self.types.handle(Handle::Buffer, Ty::UNIT)),
                    _ => {
                        let message = format!("module `io` has no function `{member}`");
                        self.diags.error("E1001", segments[1].span, message);
                        return Self::error_expr(span);
                    }
                };
                let signature = Signature::simple(params, result);
                let target = CallTarget::new(Callee::Std(StdFn::Io(function)), signature, expected);
                self.call_signature(cx, target, None, args, span)
            }
            ([_, member], Some(ModuleName::Module(StdModule::Sync))) if args.is_empty() => {
                self.sync_empty_expected(&segments[1], args, expected, span)
            }
            ([_, member], Some(ModuleName::Module(StdModule::Sync))) => self.sync_new(cx, member, args, expected, span),
            ([_, member], Some(ModuleName::Module(StdModule::Fs))) => {
                let fs = self.fs.expect("declared with the module");
                let failing = |this: &mut Self, ty: Ty| this.types.intern(TyKind::Result(ty, fs.error));
                let bytes = self.types.intern(TyKind::Array(Ty::BYTE));
                let names = self.types.intern(TyKind::Array(Ty::STRING));
                let s = Ty::STRING;
                use hir::FsFn as F;
                let (function, params, result) = match *member {
                    "readText" => (F::ReadText, vec![("path", s)], failing(self, s)),
                    "readBytes" => (F::ReadBytes, vec![("path", s)], failing(self, bytes)),
                    "writeText" => (F::WriteText, vec![("path", s), ("text", s)], failing(self, Ty::UNIT)),
                    "writeBytes" => (F::WriteBytes, vec![("path", s), ("data", bytes)], failing(self, Ty::UNIT)),
                    "appendText" => (F::AppendText, vec![("path", s), ("text", s)], failing(self, Ty::UNIT)),
                    "exists" => (F::Exists, vec![("path", s)], Ty::BOOL),
                    "list" => (F::List, vec![("path", s)], failing(self, names)),
                    "createDirectory" => (F::CreateDirectory, vec![("path", s)], failing(self, Ty::UNIT)),
                    "rename" => (F::Rename, vec![("from", s), ("to", s)], failing(self, Ty::UNIT)),
                    "copy" => (F::Copy, vec![("from", s), ("to", s)], failing(self, Ty::UNIT)),
                    "remove" => (F::Remove, vec![("path", s), ("recursive", Ty::BOOL)], failing(self, Ty::UNIT)),
                    "open" => (F::Open, vec![("path", s), ("mode", fs.mode)], failing(self, fs.file)),
                    _ => {
                        let message = format!("module `fs` has no function `{member}`{}", std_alias("fs", member));
                        self.diags.error("E1001", segments[1].span, message);
                        return Self::error_expr(span);
                    }
                };
                let (names, params): (Vec<&str>, Vec<Ty>) = params.into_iter().unzip();
                let mut signature = Signature::simple(params, result);
                signature.names = names.into_iter().map(String::from).collect();
                if function == F::Remove {
                    let recursive = Self::mk(hir::ExprKind::Bool(false), Ty::BOOL, span);
                    signature.defaults = vec![None, Some(recursive)];
                }
                let target = CallTarget::new(Callee::Std(StdFn::Fs(function)), signature, expected);
                self.call_signature(cx, target, None, args, span)
            }
            ([_, member], Some(ModuleName::Module(StdModule::Path))) => {
                let part = self.types.intern(TyKind::Option(Ty::STRING));
                use hir::PathFn as P;
                let (function, params, result) = match *member {
                    "join" => (P::Join, vec![Ty::STRING, Ty::STRING], Ty::STRING),
                    "parent" => (P::Parent, vec![Ty::STRING], part),
                    "fileName" => (P::FileName, vec![Ty::STRING], part),
                    "extension" => (P::Extension, vec![Ty::STRING], part),
                    "isAbsolute" => (P::IsAbsolute, vec![Ty::STRING], Ty::BOOL),
                    _ => {
                        let message = format!("module `path` has no function `{member}`{}", std_alias("path", member));
                        self.diags.error("E1001", segments[1].span, message);
                        return Self::error_expr(span);
                    }
                };
                let signature = Signature::simple(params, result);
                let target = CallTarget::new(Callee::Std(StdFn::Path(function)), signature, expected);
                self.call_signature(cx, target, None, args, span)
            }
            ([_, member], Some(ModuleName::Module(StdModule::Time))) => {
                let (duration, instant, datetime) =
                    (self.duration.unwrap(), self.instant.unwrap(), self.datetime.unwrap());
                let (function, params, result) = match *member {
                    "sleep" => (StdFn::TimeSleep, vec![duration], Ty::UNIT),
                    "now" => (StdFn::TimeNow, vec![], instant),
                    "unixTime" => (StdFn::TimeUnix, vec![], duration),
                    "utcNow" => (StdFn::TimeUtcNow, vec![], datetime),
                    "utc" => (StdFn::TimeUtc, vec![duration], datetime),
                    _ => {
                        let Some(factor) = Self::time_unit(member) else {
                            let message =
                                format!("module `time` has no function `{member}`{}", std_alias("time", member));
                            self.diags.error("E1001", segments[1].span, message);
                            return Self::error_expr(span);
                        };
                        // A count in nanoseconds; one that does not fit
                        // panics with `P0005` (14.3.1).
                        let [arg] = args else { return self.arity_error(span, 1, args.len()) };
                        let count = self.expr(cx, &arg.value, Some(Ty::INT));
                        let count = self.coerce(count, Ty::INT);
                        let factor = Self::mk(hir::ExprKind::Int(factor), Ty::INT, span);
                        let nanos = Self::mk(
                            hir::ExprKind::Binary(BinOp::Mul, Box::new(count), Box::new(factor)),
                            Ty::INT,
                            span,
                        );
                        return Self::mk(hir::ExprKind::Retype(Box::new(nanos)), duration, span);
                    }
                };
                let signature = Signature::simple(params, result);
                let target = CallTarget::new(Callee::Std(function), signature, expected);
                self.call_signature(cx, target, None, args, span)
            }
            ([name], None) if Self::numeric_type(name).is_some() => {
                let to = Self::numeric_type(name).unwrap();
                let [arg] = args else {
                    return self.arity_error(span, 1, args.len());
                };
                let value = self.expr(cx, &arg.value, None);
                if value.ty == to {
                    let message = format!("the value is already `{name}`: remove `{name}(...)` around it");
                    self.diags.warning("W1007", span, message);
                }
                match self.conversion_checked(value.ty, to) {
                    _ if value.ty == Ty::ERROR => Self::error_expr(span),
                    Some(false) => Self::mk(hir::ExprKind::Convert(Box::new(value)), to, span),
                    Some(true) => {
                        let ty = self.types.intern(TyKind::Result(to, self.conversion_error));
                        Self::mk(hir::ExprKind::Convert(Box::new(value)), ty, span)
                    }
                    None => {
                        let message = format!("there is no conversion from {} to `{name}`", self.display(value.ty));
                        self.diags.error("E1103", span, message);
                        Self::error_expr(span)
                    }
                }
            }
            (_, None) => {
                self.unknown_path(cx, segments, span);
                // The arguments' unknown names too, as other modules not
                // imported, and the bindings they use; not what follows from
                // a call of nothing.
                let before = self.diags.list.len();
                for arg in args.iter().filter(|a| !matches!(a.value.kind, ast::ExprKind::Closure(_))) {
                    self.expr(cx, &arg.value, None);
                }
                let mut index = 0;
                self.diags.list.retain(|d| {
                    index += 1;
                    index <= before || d.code == Some("E1001")
                });
                self.errors_counted.set((0, 0));
                Self::error_expr(span)
            }
            ([module, member], Some(ModuleName::Module(std))) => {
                // The functions of the module, written in Tondo, to offer
                // the one meant.
                let (names, public) = (&self.names, &self.public_fns);
                let functions: Vec<String> = Self::companions(std)
                    .iter()
                    .flat_map(|companion| {
                        names.iter().filter_map(move |(name, found)| match found {
                            ModuleName::Fn(id) if public.contains(id) => name
                                .strip_prefix("std.")?
                                .strip_prefix(companion)?
                                .strip_prefix('.')
                                .map(str::to_string),
                            _ => None,
                        })
                    })
                    .collect();
                let path = crate::modules::marked(module).map_or(*module, |(_, path)| path);
                let standard = path.rsplit('.').next().unwrap();
                let near = match (std_alias(standard, member), closest(member, functions.iter().map(String::as_str))) {
                    (alias, _) if !alias.is_empty() => alias,
                    (_, Some(near)) => format!("; did you mean `{near}`?"),
                    (alias, None) => alias,
                };
                let message = format!("module `{module}` has no function `{member}`{near}");
                self.diags.error("E1001", segments[1].span, message);
                self.offer_meant(segments[1].span);
                Self::error_expr(span)
            }
            _ => self.unsupported_expr(callee.span, "calling this expression"),
        }
    }

    pub(super) fn arity_error(&mut self, span: Span, expected: usize, found: usize) -> hir::Expr {
        let noun = if expected == 1 { "argument" } else { "arguments" };
        let message = format!("expected {expected} {noun}, found {found}");
        self.diags.error("E1102", span, message);
        Self::error_expr(span)
    }

    /// A call of `callee` with `signature`. A dot-call passes its receiver
    /// already checked; otherwise every parameter comes from `args`, which
    /// may be named, variadic or spread (11.3). Arguments are evaluated in
    /// the order they are written.
    /// Whether `generic` is in `ty` as the error of a result, and whether it is
    /// anywhere else.
    pub(super) fn where_mentioned(&mut self, ty: Ty, generic: Ty) -> (bool, bool) {
        let both = |a: (bool, bool), b: (bool, bool)| (a.0 || b.0, a.1 || b.1);
        match self.types.kind(ty).clone() {
            TyKind::Result(ok, error) if error == generic => (true, self.where_mentioned(ok, generic).1),
            TyKind::Result(ok, error) => {
                let ok = self.where_mentioned(ok, generic);
                let error = self.where_mentioned(error, generic);
                both(ok, error)
            }
            TyKind::Fn(params, result, ..) => {
                let mut found = self.where_mentioned(result, generic);
                for param in params {
                    let inner = self.where_mentioned(param, generic);
                    found = both(found, inner);
                }
                found
            }
            TyKind::Option(inner) | TyKind::Array(inner) | TyKind::Deque(inner) | TyKind::Set(inner) => {
                self.where_mentioned(inner, generic)
            }
            _ if ty == generic => (false, true),
            _ => {
                let marked = self.types.subst(ty, &HashMap::from([(generic, Ty::UNIT)]));
                (false, marked != ty)
            }
        }
    }

    /// How many of the first names of a path are those of a constant (6.5) or
    /// of a context's field (11.16): one of `Name`, two of `Type.Name` and
    /// `Request.user`, and three of `io.IoLimits.Default`, a constant of a type
    /// of the module's companion. None when the whole path names a function of
    /// the type, which a call takes before a constant or a field of its name,
    /// or a method of a context that has no such field.
    fn value_named(&mut self, cx: &FnCx, segments: &[ast::Ident]) -> Option<usize> {
        self.value_in(cx, segments).filter(|&named| named < segments.len() || self.function_named(segments).is_none())
    }

    /// The same, whatever function of the type has the name.
    fn value_in(&mut self, cx: &FnCx, segments: &[ast::Ident]) -> Option<usize> {
        let [first, rest @ ..] = segments else { return None };
        if self.lookup(cx, &first.name).is_some() || self.visible_capture(cx, &first.name) {
            return None;
        }
        // What a context has nothing for is a field misspelt.
        let missing = self.missing_field(segments)
            && (self.function_named(segments).is_some() || self.given_method(segments).is_some());
        let constant = |name: &str| matches!(self.names.get(name), Some(ModuleName::Const(_)));
        Some(match (self.names.get(&first.name), rest) {
            (Some(ModuleName::Const(_)), _) => 1,
            (_, [name, ..]) if constant(&format!("{}.{}", first.name, name.name)) => 2,
            (_, [_, ..]) if self.is_context(&first.name) && !missing => 2,
            (Some(&ModuleName::Module(hosted)), [owner, name, ..])
                if Self::companions(hosted)
                    .iter()
                    .any(|companion| constant(&format!("std.{companion}.{}.{}", owner.name, name.name))) =>
            {
                3
            }
            _ => return None,
        })
    }

    /// The type that owns what a path names: `Type` of `Type.name`, or
    /// `io.IoLimits` of `io.IoLimits.name`, a type of the module's companion.
    fn owner_named(&mut self, segments: &[ast::Ident]) -> Option<Ty> {
        match segments {
            [owner, _] => self.type_named(&owner.name).or_else(|| self.intrinsic_owner(&owner.name)),
            [module, owner, _] => self.module_type(&module.name, &owner.name),
            _ => None,
        }
    }

    /// The function a path names, of those a type declares.
    pub(super) fn function_named(&mut self, segments: &[ast::Ident]) -> Option<FnId> {
        let owner = self.owner_named(segments)?;
        let owner = self.owner_key(owner);
        self.methods.get(&(owner, segments.last()?.name.clone())).copied()
    }

    /// How the method that a path names takes its `self`, of those a trait
    /// gives the type, as `display`. One without `self` is no method. Whether
    /// a generic type has a trait depends on its arguments, which the name
    /// does not say: one that an `impl` gives to some of them counts, and
    /// `Display`, which needs none.
    fn given_method(&mut self, segments: &[ast::Ident]) -> Option<ast::Mode> {
        let (owner, name) = (self.owner_named(segments)?, &segments.last()?.name);
        let mut open = Vec::new();
        self.types.params_in(owner, &mut open);
        let givers: Vec<TraitId> = match open.is_empty() {
            true => self.traits_with(owner, name).into_iter().map(|(giver, _)| giver).collect(),
            false => (0..self.traits.len() as u32)
                .map(TraitId)
                .filter(|&giver| giver == DISPLAY || !self.impl_candidates(giver, owner).is_empty())
                .collect(),
        };
        let method = |giver: TraitId| self.traits[giver.0 as usize].methods.iter().find(|m| m.name == *name);
        givers.into_iter().find_map(|giver| method(giver)?.signature.receiver)
    }

    /// Whether a path names both a constant or a context's field and a method
    /// of the type, which the function expected tells apart.
    fn named_twice(&mut self, cx: &FnCx, segments: &[ast::Ident]) -> bool {
        self.value_in(cx, segments) == Some(segments.len()) && self.method_mode(segments).is_some()
    }

    /// How the method a path names takes its `self`, one that the type
    /// declares or has from a trait.
    fn method_mode(&mut self, segments: &[ast::Ident]) -> Option<ast::Mode> {
        match self.function_named(segments) {
            Some(id) => self.signatures[id.0 as usize].receiver,
            None => self.given_method(segments),
        }
    }

    /// Whether what takes a value of `first` takes one of `owner`, of any
    /// type arguments.
    fn takes_owner(&mut self, owner: Ty, first: Ty) -> bool {
        match (self.types.kind(owner), self.types.kind(first)) {
            (TyKind::Handle(a, _), TyKind::Handle(b, _)) => a == b,
            (TyKind::Vector(..), TyKind::Vector(..))
            | (TyKind::Mask(..), TyKind::Mask(..))
            | (TyKind::Pointer(_), TyKind::Pointer(_))
            | (TyKind::Error, _)
            | (_, TyKind::Error) => true,
            _ => self.owner_key(owner) == self.owner_key(first),
        }
    }

    /// What a name is as a function value, where a function is expected
    /// (11.7): a method with `self`, as `String.toUpper`, a variant with
    /// positional data, a newtype, or `some`, `ok` and `err`; as the closure
    /// that calls it, which compiles as one written out would. `first` is
    /// what the function expected takes first, when that is known.
    ///
    /// Of a constant or a context's field and a method of its name, it is the
    /// method where the function expected takes first a value the method takes
    /// as its `self`, and otherwise the constant or the field. While what it
    /// takes first is not known, it is the constant or the field, which has a
    /// type of its own to say it.
    pub(super) fn function_form(
        &mut self,
        cx: &FnCx,
        expr: &ast::Expr,
        expected: Ty,
        first: Option<Option<(Ty, ast::Mode)>>,
    ) -> Option<ast::Expr> {
        // How many values the function expected takes, and how.
        let wanted = self.expected_modes(expected);
        let ast::ExprKind::Path(segments) = &expr.kind else { return None };
        if self.lookup(cx, &segments[0].name).is_some() || self.visible_capture(cx, &segments[0].name) {
            return None;
        }
        if let Some(named) = self.value_in(cx, segments) {
            let method = match first.flatten().filter(|_| named == segments.len()) {
                Some((ty, given)) => {
                    // What it may do to a value: a method that only reads
                    // its `self` takes any.
                    let rank = |mode: ast::Mode| match mode {
                        ast::Mode::Value | ast::Mode::Ref => 0,
                        ast::Mode::Mut => 1,
                        ast::Mode::Var => 2,
                    };
                    self.method_mode(segments).is_some_and(|own| rank(own) <= rank(given))
                        && self.owner_named(segments).is_some_and(|owner| self.takes_owner(owner, ty))
                }
                None => false,
            };
            if !method {
                return None;
            }
        }
        let span = expr.span;
        let ident = |name: &str| ast::Ident { name: name.to_string(), span };
        let path = |this: &[ast::Ident]| ast::Expr { kind: ast::ExprKind::Path(this.to_vec()), span };
        // What it takes: the mode of each argument of its call.
        let (modes, call): (Vec<ast::Mode>, FormCall<'_>) = match segments.as_slice() {
            // A function that gives `T ! E` is written in terms of its
            // `T`: `ok` gives the value, and `err` fails with it.
            [name] if name.name == "some" => {
                let call = move |mut values: Vec<ast::Expr>, _: &[ast::Mode]| ast::Expr {
                    kind: ast::ExprKind::Construct("some", Box::new(values.remove(0))),
                    span,
                };
                (vec![ast::Mode::Value], Box::new(call))
            }
            [name] if name.name == "ok" => {
                (vec![ast::Mode::Value], Box::new(|mut values: Vec<ast::Expr>, _: &[ast::Mode]| values.remove(0)))
            }
            [name] if name.name == "err" => {
                let call = move |mut values: Vec<ast::Expr>, _: &[ast::Mode]| {
                    let fail = ast::Stmt { kind: ast::StmtKind::Fail(values.remove(0)), span };
                    let block = ast::Block { stmts: vec![fail], tail: None, span };
                    ast::Expr { kind: ast::ExprKind::Block(block), span }
                };
                (vec![ast::Mode::Value], Box::new(call))
            }
            [name] if matches!(self.names.get(&name.name), Some(ModuleName::Newtype(_))) => {
                (vec![ast::Mode::Value], Box::new(Self::calling(path(segments), span)))
            }
            // A method of a trait, which the function expected
            // specializes.
            [owner, method]
                if let Some(&trait_id) = self.trait_names.get(&owner.name)
                    && self.type_named(&owner.name).is_none() =>
            {
                let found = self.traits[trait_id.0 as usize].methods.iter().find(|m| m.name == method.name)?;
                let receiver = found.signature.receiver?;
                let mut modes = found.signature.modes.clone();
                modes[0] = match receiver {
                    ast::Mode::Mut | ast::Mode::Var => receiver,
                    _ => ast::Mode::Value,
                };
                (modes, Box::new(Self::calling(path(segments), span)))
            }
            [.., _] if segments.len() >= 2 => {
                let (method, owner) = segments.split_last()?;
                let owner_ty = match owner {
                    [name] => self.type_named(&name.name).or_else(|| self.intrinsic_owner(&name.name)),
                    [module, name] => self.module_type(&module.name, &name.name),
                    _ => None,
                };
                let owner_ty = owner_ty?;
                // A variant with positional data; what an enum has no method
                // for either is one misspelt.
                let is_method = self.method_mode(segments).is_some();
                if let TyKind::Adt(id) = self.types.kind(self.types.repr(owner_ty))
                    && let AdtKind::Enum(variants) = &self.types.adt(*id).kind
                    && (!is_method || variants.iter().any(|v| v.name == method.name))
                {
                    let variant = variants.iter().find(|v| v.name == method.name)?;
                    let count = variant.payload.types().len();
                    if count == 0 || !matches!(variant.payload, Payload::Tuple(_)) {
                        return None;
                    }
                    (vec![ast::Mode::Value; count], Box::new(Self::calling(path(segments), span)))
                } else if let key = self.owner_key(owner_ty)
                    && let Some(&id) = self.methods.get(&(key, method.name.clone()))
                {
                    // A method with `self`, of all its parameters: a
                    // function value forgets defaults.
                    let signature = &self.signatures[id.0 as usize];
                    let receiver = signature.receiver?;
                    let mut modes = signature.modes.clone();
                    modes[0] = match receiver {
                        ast::Mode::Mut | ast::Mode::Var => receiver,
                        _ => ast::Mode::Value,
                    };
                    if let Some(wanted) = wanted.as_ref().filter(|wanted| wanted.len() != modes.len()) {
                        let name = segments.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(".");
                        let defaults = (0..modes.len()).any(|index| signature.has_default(index));
                        let message = format!(
                            "`{name}` as a function takes {} value{}{}, and here one of {} is expected: write a closure, `{}`",
                            modes.len(),
                            if modes.len() == 1 { "" } else { "s" },
                            if defaults { ", its defaults forgotten as in any function value" } else { "" },
                            wanted.len(),
                            Self::closure_calling(signature, &method.name, wanted.len())
                        );
                        self.diags.error("E1102", span, message);
                        return Some(ast::Expr { kind: ast::ExprKind::Error, span });
                    }
                    (modes, Box::new(Self::calling(path(segments), span)))
                } else if let [owner] = owner
                    && self.intrinsic_function(&owner.name, owner_ty, &method.name)
                {
                    // A function of a type the compiler gives, as
                    // `Int.parse`: called as written, with the values the
                    // function expected, whose failure it passes on when
                    // that function fails too.
                    let called = Self::calling(path(segments), span);
                    let passes = self.fails_with(expected);
                    let call = move |values: Vec<ast::Expr>, modes: &[ast::Mode]| match passes {
                        true => ast::Expr { kind: ast::ExprKind::Try(Box::new(called(values, modes))), span },
                        false => called(values, modes),
                    };
                    (wanted.clone()?, Box::new(call))
                } else {
                    // A method the compiler or a trait gives, as
                    // `String.length` or `Point.display`: called on the first
                    // value, with the others the function expected.
                    let modes = wanted.clone().filter(|wanted| !wanted.is_empty())?;
                    if let Some(Some((ty, _))) = first
                        && !self.takes_owner(owner_ty, ty)
                    {
                        // Not the method that the other type has.
                        if self.another_owner(segments, owner_ty, ty, span).is_none() {
                            match self.traits_with(owner_ty, &method.name).is_empty() {
                                true => self.no_method(owner_ty, method, span),
                                false => self.no_receiver(owner_ty, method, span),
                            };
                        }
                        return Some(ast::Expr { kind: ast::ExprKind::Error, span });
                    }
                    let name = method.clone();
                    let call = move |mut values: Vec<ast::Expr>, modes: &[ast::Mode]| {
                        let receiver = values.remove(0);
                        let callee = ast::Expr { kind: ast::ExprKind::Field(Box::new(receiver), name.clone()), span };
                        let args = values
                            .into_iter()
                            .zip(&modes[1..])
                            .map(|(value, &mode)| ast::Arg { name: None, value, mode, spread: false, span })
                            .collect();
                        ast::Expr { kind: ast::ExprKind::Call { callee: Box::new(callee), args }, span }
                    };
                    (modes, Box::new(call))
                }
            }
            _ => return None,
        };
        let params: Vec<ast::ClosureParam> = (0..modes.len())
            .map(|index| ast::ClosureParam {
                name: ident(&format!("·{index}")),
                ty: None,
                mode: modes[index],
                variadic: false,
            })
            .collect();
        let values = (0..modes.len()).map(|index| path(&[ident(&format!("·{index}"))])).collect();
        let body = ast::Block { stmts: Vec::new(), tail: Some(Box::new(call(values, &modes))), span };
        let closure = ast::Closure { is_unsafe: false, params, result: None, body, arrow: false };
        Some(ast::Expr { kind: ast::ExprKind::Closure(Box::new(closure)), span })
    }

    /// The closure of `count` values that calls a method, with `...` for each
    /// argument that has no default and that none of them is.
    fn closure_calling(signature: &Signature, method: &str, count: usize) -> String {
        if count == 0 {
            return "() { ... }".into();
        }
        // What none of its parameters is called.
        let free = |name: &&str| !signature.names.iter().any(|other| other == name);
        let owner = ["value", "receiver", "owner"].into_iter().find(free).unwrap_or("it");
        let given = |index: usize| match signature.names.get(index).filter(|name| !name.is_empty()) {
            _ if index == 0 => owner.to_string(),
            Some(name) => name.clone(),
            None => "_".into(),
        };
        let taken: Vec<String> = (0..count).map(given).collect();
        let own = signature.params.len() - signature.variadic as usize;
        let args = (1..own).filter_map(|index| match index < count {
            true => Some(given(index)),
            false => (!signature.has_default(index)).then(|| format!("{}: ...", signature.names[index])),
        });
        format!("({}) {{ {owner}.{method}({}) }}", taken.join(", "), args.collect::<Vec<_>>().join(", "))
    }

    /// E1102: `Pair.display` where a function of an `Int` is expected, when
    /// the `display` of a `Pair` is a method that the compiler or a trait gives.
    /// The trait's own name for it is that of every type that has it.
    fn another_owner(&mut self, segments: &[ast::Ident], owner: Ty, first: Ty, span: Span) -> Option<ast::Expr> {
        let (method, path) = segments.split_last()?;
        let name = self.types.display(owner).split('[').next().unwrap_or_default().to_string();
        let builtin = crate::api::builtin_doc(&name, &method.name).is_some_and(|(d, _)| crate::api::takes_self(&d));
        if self.takes_owner(owner, first) || !(builtin || self.given_method(segments).is_some()) {
            return None;
        }
        let (written, owner) = (Self::path_text(segments), Self::path_text(path));
        let givers = self.traits_with(first, &method.name);
        let named = givers.into_iter().find_map(|(giver, _)| self.written_trait(giver, span));
        let instead = match &named {
            Some((giver, _)) => format!("write `{giver}.{}`", method.name),
            None => format!("write a closure, `(value) {{ ... }}`, that makes the `{owner}` it takes"),
        };
        let message = format!(
            "`{written}` as a function takes a value of `{owner}` first, and here it is given one of {}: {instead}",
            self.display(first)
        );
        self.diags.error("E1102", span, message);
        if let Some((giver, lacking)) = named {
            let fix = format!("{giver}.{}", method.name);
            let mut edits = self.importing(&lacking, span);
            edits.push((span, fix.clone()));
            self.diags.fix(format!("write `{fix}`"), false, edits);
        }
        Some(ast::Expr { kind: ast::ExprKind::Error, span })
    }

    /// A trait as the file of `at` writes it, when it may, and its imports.
    fn written_trait(&self, id: TraitId, at: Span) -> Option<(String, Vec<String>)> {
        let own = self.trait_modules.get(&id).is_none_or(|&module| module == self.module);
        (own || self.traits[id.0 as usize].public).then(|| self.written_at(&self.whole_trait(id), at)).flatten()
    }

    /// E1102: a value that is no function, given by its name where one goes:
    /// a constant or a context's field, or, of one with a method's name, the
    /// method of another type.
    fn no_function(&mut self, cx: &FnCx, path: &[ast::Ident], ty: Ty, first: Option<Ty>, span: Span) {
        if let Some(first) = first
            && self.named_twice(cx, path)
            && let Some(owner) = self.owner_named(path)
            && self.another_owner(path, owner, first, span).is_some()
        {
            return;
        }
        let message = format!("a function goes here, and `{}` is of type {}", Self::path_text(path), self.display(ty));
        self.diags.error("E1102", span, message);
    }

    /// Whether a function of type `ty` gives `T ! E`, whose body a closure
    /// writes in terms of `T`.
    fn fails_with(&self, ty: Ty) -> bool {
        let ty = match self.types.kind(ty) {
            TyKind::Option(inner) => *inner,
            _ => ty,
        };
        matches!(self.types.kind(ty), TyKind::Fn(_, result, ..) if matches!(self.types.kind(*result), TyKind::Result(..)))
    }

    /// Whether `Type.name` is a function of a type the compiler gives, which
    /// takes no `self`: `Int.parse`, `String.fromBytes`.
    fn intrinsic_function(&self, owner: &str, owner_ty: Ty, name: &str) -> bool {
        match self.number_kind(owner_ty) {
            Some(kind) => crate::numbers::find(kind, name, false).is_some(),
            None => owner == "String" && matches!(name, "empty" | "fromBytes" | "fromChars"),
        }
    }

    /// A call of `callee` with the values given, each in its mode.
    fn calling(callee: ast::Expr, span: Span) -> impl Fn(Vec<ast::Expr>, &[ast::Mode]) -> ast::Expr {
        move |values: Vec<ast::Expr>, modes: &[ast::Mode]| {
            let args = values
                .into_iter()
                .zip(modes)
                .map(|(value, &mode)| ast::Arg { name: None, value, mode, spread: false, span })
                .collect();
            ast::Expr { kind: ast::ExprKind::Call { callee: Box::new(callee.clone()), args }, span }
        }
    }

    /// How a function that a value of `ty` is takes its values, when `ty`
    /// says: a function type's, or that of the bound of a type parameter.
    fn expected_modes(&self, ty: Ty) -> Option<Vec<ast::Mode>> {
        self.expected_params(ty).map(|(_, modes)| modes)
    }

    /// What it takes first, and how; nothing when it takes no value.
    pub(super) fn expected_first(&self, ty: Ty) -> Option<Option<(Ty, ast::Mode)>> {
        let (params, modes) = self.expected_params(ty)?;
        Some(params.first().copied().zip(modes.first().copied()))
    }

    /// The types of the values it takes too.
    fn expected_params(&self, ty: Ty) -> Option<(Vec<Ty>, Vec<ast::Mode>)> {
        let ty = match self.types.kind(ty) {
            TyKind::Option(inner) => *inner,
            _ => ty,
        };
        let ty = self.call_bounds.get(&ty).map_or(ty, |&(_, bound)| bound);
        match self.types.kind(ty) {
            TyKind::Fn(params, _, _, modes, _) => {
                let values = vec![ast::Mode::Value; params.len()];
                Some((params.clone(), if modes.len() == params.len() { modes.clone() } else { values }))
            }
            TyKind::CFn(params, ..) => Some((params.clone(), vec![ast::Mode::Value; params.len()])),
            _ => None,
        }
    }

    /// What a function that goes in a parameter of type `ty` takes first, as
    /// the arguments of the call have fixed it so far.
    fn known_first(&mut self, inference: &Inference, ty: Ty) -> Option<Option<(Ty, ast::Mode)>> {
        let Some((first, mode)) = self.expected_first(ty)? else { return Some(None) };
        self.fixed(inference, first).then(|| Some((self.types.subst(first, &inference.map), mode)))
    }

    /// Whether the arguments of the call have fixed all of `ty` so far.
    fn fixed(&self, inference: &Inference, ty: Ty) -> bool {
        let mut open = Vec::new();
        self.types.params_in(ty, &mut open);
        open.iter().all(|param| !inference.vars.contains(param) || inference.map.contains_key(param))
    }

    /// Whether `value` is a closure, one of whose parameters takes its type
    /// from what the arguments have yet to fix of `ty`.
    fn lacks_types(&self, inference: &Inference, value: &ast::Expr, ty: Ty) -> bool {
        let ast::ExprKind::Closure(closure) = &value.kind else { return false };
        let Some((params, _)) = self.expected_params(ty) else { return false };
        closure.params.iter().zip(params).any(|(param, ty)| param.ty.is_none() && !self.fixed(inference, ty))
    }

    /// Whether a value of `ty` is a function, which a name can be given as.
    pub(super) fn wants_function(&self, ty: Ty) -> bool {
        match self.types.kind(ty) {
            TyKind::Fn(..) | TyKind::CFn(..) => true,
            TyKind::Option(inner) => matches!(self.types.kind(*inner), TyKind::Fn(..)),
            _ => self.call_bounds.contains_key(&ty),
        }
    }

    pub(super) fn call_signature(
        &mut self,
        cx: &mut FnCx,
        target: CallTarget,
        receiver: Option<hir::Expr>,
        args: &[ast::Arg],
        span: Span,
    ) -> hir::Expr {
        let CallTarget { callee, signature, explicit, prebound, expected } = target;
        if let Callee::Fn(id) = callee {
            self.repeatable(id, span);
            self.check_time_literals(id, &signature, receiver.is_some() as usize, args);
            self.check_template_literals(id, args);
            self.check_regex_literal(id, args);
            self.check_guid_literal(id, args);
            self.note_model_name(id, args);
            if self.is_std_fn(id, "cli", "cli.markup")
                && let Some(arg) = args.first()
                && let ast::ExprKind::Str(segments) = &arg.value.kind
                && let Some(problem) = markup_problem(segments)
            {
                self.diags.error("E1907", arg.value.span, problem);
            }
        }
        let signature = &signature;
        // What a result is expected to give is that of its success, where a
        // `?` takes it and a result is expected of that.
        let gives = match *self.types.kind(signature.result) {
            TyKind::Result(success, _)
                if self.tried == Some(span)
                    && expected.is_some_and(|ty| matches!(self.types.kind(ty), TyKind::Result(..))) =>
            {
                success
            }
            _ => signature.result,
        };
        if signature.is_unsafe && !cx.unsafe_region {
            let message = if signature.foreign {
                format!(
                    "`{}` is a C function: call it inside `unsafe {{ ... }}`, once its preconditions hold",
                    signature.name
                )
            } else {
                format!(
                    "`{}` is `unsafe`: call it inside `unsafe {{ ... }}`, once its preconditions hold",
                    signature.name
                )
            };
            self.diags.error("E1701", span, message);
        }
        let first = receiver.is_some() as usize;
        let count = signature.params.len() - first;
        let fixed = count - signature.variadic as usize;
        // Which argument fills each parameter, then the variadic elements.
        let mut slots: Vec<Option<usize>> = vec![None; fixed];
        let (mut pack, mut spread) = (Vec::new(), None);
        let mut named = false;
        for (index, arg) in args.iter().enumerate() {
            let position = match &arg.name {
                None if named => {
                    self.diags.error("E1102", arg.span, "positional arguments must come before named ones");
                    return Self::error_expr(span);
                }
                None => index,
                Some(name) => {
                    named = true;
                    match signature.names[first..].iter().position(|n| *n == name.name) {
                        Some(position) => {
                            if let Callee::Fn(id) = callee {
                                self.named_arguments.insert((id, first + position));
                                self.index_refer(name, crate::index::Key::Param(id.0, name.name.clone()));
                            }
                            position
                        }
                        None if signature.names[first..].iter().all(String::is_empty) => {
                            let message = "a standard function takes positional arguments; remove the name";
                            self.diags.error("E1102", name.span, message);
                            return Self::error_expr(span);
                        }
                        None => {
                            let known: Vec<String> =
                                signature.names[first..].iter().map(|n| format!("`{n}`")).collect();
                            let message = format!(
                                "no parameter is named `{}`; the parameters are {}",
                                name.name,
                                known.join(", ")
                            );
                            self.diags.error("E1001", name.span, message);
                            return Self::error_expr(span);
                        }
                    }
                }
            };
            if position >= fixed && signature.variadic {
                // Single values may come first; one spread goes last (11.3).
                if spread.is_some() {
                    let message = "a spread `...values` is the last argument, and a call has one at most";
                    self.diags.error("E1102", arg.span, message);
                    return Self::error_expr(span);
                }
                if arg.name.is_some() && !arg.spread {
                    let name = &signature.names[first + fixed];
                    let message = format!("a named variadic argument is an array spread: `{name}: ...[a, b]`");
                    self.diags.error("E1102", arg.span, message);
                    return Self::error_expr(span);
                }
                if arg.spread {
                    spread = Some(index)
                } else {
                    pack.push(index)
                }
                continue;
            }
            if arg.spread {
                self.diags.error("E1102", arg.span, "`...` expands an array only into a variadic parameter");
                return Self::error_expr(span);
            }
            if position >= fixed {
                return self.arity_error(span, fixed, args.len());
            }
            if slots[position].replace(index).is_some() {
                let message = format!("parameter `{}` is given twice", signature.names[first + position]);
                self.diags.error("E1102", arg.span, message);
                return Self::error_expr(span);
            }
        }
        let omitted = |position: usize| slots[position].is_none() && !signature.has_default(first + position);
        if let Some(missing) = (0..fixed).find(|&position| omitted(position)) {
            let message = match signature.names[first + missing].as_str() {
                // A standard function's parameters have no names.
                "" => format!(
                    "missing argument {}, of type {}",
                    missing + 1,
                    self.display(signature.params[first + missing])
                ),
                name => {
                    format!("missing argument `{name}`, of type {}", self.display(signature.params[first + missing]))
                }
            };
            self.diags.error("E1102", span, message);
            return Self::error_expr(span);
        }
        // Type arguments come from explicit arguments, then from the values.
        let mut inference = Inference::new(signature.generics.clone());
        inference.map.extend(prebound);
        if !explicit.is_empty() {
            if explicit.len() != signature.generics.len() {
                let message =
                    format!("expected {} type argument(s), found {}", signature.generics.len(), explicit.len());
                self.diags.error("E1104", span, message);
                return Self::error_expr(span);
            }
            inference.map.extend(signature.generics.iter().copied().zip(explicit));
        }
        if let Some(receiver) = &receiver {
            self.unify(&mut inference, signature.params[0], receiver.ty);
        }
        let element = signature.variadic.then(|| match self.types.kind(signature.params[signature.params.len() - 1]) {
            TyKind::Array(element) => *element,
            _ => Ty::ERROR,
        });
        let parameter_of = |index: usize| match slots.iter().position(|&s| s == Some(index)) {
            Some(position) => first + position,
            None => signature.params.len() - 1,
        };
        let type_of = |index: usize| match (slots.contains(&Some(index)), spread == Some(index)) {
            (true, _) | (false, true) => signature.params[parameter_of(index)],
            (false, false) => element.unwrap_or(Ty::ERROR),
        };
        // Variadic elements are values; every other argument has its parameter's mode.
        let mode_of = |index: usize| {
            if slots.contains(&Some(index)) { signature.modes[parameter_of(index)] } else { ast::Mode::Value }
        };
        // Check the arguments in the order they are written; an unsuffixed
        // literal waits until the others have fixed its type.
        let mut values: Vec<Option<hir::Expr>> = (0..args.len()).map(|_| None).collect();
        // A name given where a function goes, as `String.toUpper`, is the
        // closure that calls it, which waits for the call as one does. What
        // it is may need what the function takes first, which the other
        // arguments may say: then it waits for them, the literals too, but
        // not for a closure whose parameters it may give their types.
        let mut forms: Vec<Option<ast::Arg>> = (0..args.len()).map(|_| None).collect();
        let mut waiting: Vec<bool> = Vec::new();
        for (index, arg) in args.iter().enumerate() {
            let wanted = arg.mode == ast::Mode::Value && !arg.spread && self.wants_function(type_of(index));
            let first = if wanted { self.known_first(&inference, type_of(index)) } else { None };
            let form = if wanted { self.function_form(cx, &arg.value, type_of(index), first) } else { None };
            let twice = matches!(&arg.value.kind, ast::ExprKind::Path(path) if wanted && self.named_twice(cx, path));
            waiting.push(first.is_none() && (form.is_some() || twice));
            forms[index] = form.map(|value| ast::Arg { value, ..arg.clone() });
        }
        // What the body of a function that fails is expected to give is its
        // success, and the call may give the whole: of a result, that says
        // which of the two it is only once it is known.
        let result_expected = expected.is_some_and(|ty| {
            cx.error.is_none() || ty != cx.result || !matches!(self.types.kind(ty), TyKind::Result(..))
        });
        let mut pass = 0;
        while values.iter().any(Option::is_none) {
            let settled = values.iter().flatten().count();
            // What the call is expected to give fixes what the arguments
            // that wait for context, such as closures, may not.
            if pass == 1
                && let Some(expected) = expected
            {
                self.unify(&mut inference, gives, expected);
            }
            for (index, arg) in args.iter().enumerate() {
                if values[index].is_some() {
                    continue;
                }
                if waiting[index] {
                    let first = self.known_first(&inference, type_of(index));
                    if pass == 0 || pass == 1 && first.is_none() {
                        continue;
                    }
                    let form = self.function_form(cx, &arg.value, type_of(index), first);
                    forms[index] = form.map(|value| ast::Arg { value, ..arg.clone() });
                } else if pass < 3
                    && waiting.iter().zip(&values).any(|(&waits, value)| waits && value.is_none())
                    && self.lacks_types(&inference, &arg.value, type_of(index))
                {
                    continue;
                }
                let arg = forms[index].as_ref().unwrap_or(arg);
                let ty = type_of(index);
                // Any value becomes a `reflect.Value` where one is a parameter (27.10).
                let dynamic = self.reflect_value_ty() == Some(ty);
                // A partly known `fn(A): B` waits, for an argument that needs
                // context, until the other arguments and the expected result
                // have fixed what they can.
                let waits = pass == 0 && self.needs_context(&arg.value);
                let expected = match dynamic {
                    true => None,
                    false => self
                        .inferred(&inference, ty)
                        .or_else(|| self.call_expectation(&inference, ty))
                        .or_else(|| {
                            let annotated = matches!(&arg.value.kind, ast::ExprKind::Closure(c) if c.params.iter().all(|p| p.ty.is_some()));
                            let closure = matches!(&arg.value.kind, ast::ExprKind::Closure(c) if c.result.is_none());
                            if waits { None } else { self.fn_expectation(&inference, ty, annotated, closure) }
                        }),
                };
                if pass == 0 && expected.is_none() && self.needs_context(&arg.value) {
                    continue;
                }
                let mode = mode_of(index);
                let total = if arg.mode == ast::Mode::Value { self.total_as_fallible(cx, arg, ty) } else { None };
                let awaited = result_expected && expected.is_none() && !dynamic;
                let made = self.made();
                let inferring = u32::from(!signature.generics.is_empty());
                self.inferring += inferring;
                let value = if let Some(value) = total {
                    value
                } else {
                    self.argument_value(
                        cx,
                        arg,
                        expected,
                        mode,
                        parameter_of(index) < first + usize::from(signature.receiver.is_some()) && first == 0,
                    )
                };
                self.inferring -= inferring;
                // A generic call that its own arguments do not fix, as
                // `box.to()`, waits for what this one is expected to give.
                if pass == 0 && awaited && self.diags.list[made.1..].iter().any(|d| d.code == Some("E1101")) {
                    self.unmake(made);
                    continue;
                }
                // Said here, where its type would say less.
                if let ast::ExprKind::Path(path) = &arg.value.kind
                    && self.wants_function(ty)
                    && !self.wants_function(value.ty)
                    && !self.types.has_error(value.ty)
                    && value.ty != Ty::NEVER
                    && self.callable(value.ty).is_none()
                {
                    let first = self.known_first(&inference, ty).flatten().map(|(first, _)| first);
                    self.no_function(cx, path, value.ty, first, arg.span);
                    values[index] = Some(Self::error_expr(arg.span));
                    continue;
                }
                let value = if dynamic && value.ty != ty && !arg.spread { self.reflect_value(value) } else { value };
                self.unify(&mut inference, ty, value.ty);
                // A closure for a `fn(A): B` parameter fixes what `B` mentions.
                if matches!(self.types.kind(ty), TyKind::Fn(..))
                    && let Some(Callable { params, result, variadic, modes, is_unsafe, .. }) = self.callable(value.ty)
                {
                    let found = self.types.intern(TyKind::Fn(params, result, variadic, modes, is_unsafe));
                    self.unify(&mut inference, ty, found);
                }
                // A callable bound to `F: Call[fn(A): B]` also fixes `A` and `B`.
                if let Some(&(_, bound)) = self.call_bounds.get(&ty)
                    && let Some(Callable { params, result, variadic, modes, is_unsafe, .. }) = self.callable(value.ty)
                {
                    let found = self.types.intern(TyKind::Fn(params, result, variadic, modes, is_unsafe));
                    self.unify(&mut inference, bound, found);
                }
                values[index] = Some(value);
            }
            // Each name or closure read may say what another waits for.
            if pass != 1 || values.iter().flatten().count() == settled {
                pass += 1;
            }
        }
        if let Some(expected) = expected {
            self.unify(&mut inference, gives, expected);
            // `call(...)?` where its success type is expected, which may be
            // an option when the call gives a result.
            match (self.types.kind(gives).clone(), self.types.kind(expected)) {
                (TyKind::Result(..), TyKind::Result(..))
                | (TyKind::Option(_), TyKind::Result(..) | TyKind::Option(_)) => {}
                (TyKind::Result(success, _) | TyKind::Option(success), _) => {
                    self.unify(&mut inference, success, expected)
                }
                _ => {}
            }
        }
        self.infer_from_bounds(&mut inference);
        // An error nothing fixes is that of what does not fail (12.1).
        for &generic in &signature.generics {
            if let std::collections::hash_map::Entry::Vacant(slot) = inference.map.entry(generic) {
                let types: Vec<Ty> = signature.params.iter().copied().chain([signature.result]).collect();
                let (error, elsewhere) = types.iter().fold((false, false), |(error, elsewhere), &ty| {
                    let (e, o) = self.where_mentioned(ty, generic);
                    (error || e, elsewhere || o)
                });
                if error && !elsewhere {
                    slot.insert(Ty::NEVER);
                }
            }
        }
        let unknown: Vec<String> = signature
            .generics
            .iter()
            .filter(|g| !inference.map.contains_key(g))
            .map(|&g| format!("`{}`", self.types.display(g)))
            .collect();
        // An argument that is an error already says why, as a closure whose
        // body is.
        let mut failed = false;
        for value in values.iter().flatten() {
            failed |= self.types.has_error(value.ty)
                || self.callable(value.ty).is_some_and(|callable| self.types.has_error(callable.result));
        }
        if !unknown.is_empty() && failed {
            return Self::error_expr(span);
        }
        if !unknown.is_empty() {
            // A function of a generic type takes the type's arguments before
            // its name: `Box[Float].count()`.
            let form = match signature.name.rsplit_once('.') {
                Some((owner, name))
                    if signature.receiver.is_none()
                        && matches!(self.type_names.get(owner), Some(TypeName::Template(_))) =>
                {
                    format!("`{owner}[...].{name}(...)`")
                }
                _ => "`name[...](...)`".to_string(),
            };
            let message =
                format!("cannot infer {} from the arguments; write the type arguments: {form}", unknown.join(", "));
            self.diags.error("E1101", span, message);
            return Self::error_expr(span);
        }
        let c_arguments = std::mem::replace(&mut self.c_arguments, signature.foreign);
        for (index, value) in values.iter_mut().enumerate() {
            let ty = self.types.subst(type_of(index), &inference.map);
            let raw = value.take().unwrap();
            *value = Some(self.finish_argument(cx, raw, ty, mode_of(index)));
        }
        self.c_arguments = c_arguments;
        // The places the call lends exclusively.
        let exclusive: Vec<_> = receiver
            .iter()
            .chain(values.iter().flatten())
            .filter_map(|arg| match &arg.kind {
                hir::ExprKind::Loan(place) | hir::ExprKind::Region(place, _) => Some(place.clone()),
                _ => None,
            })
            .collect();
        // A plain `self` receiver is read at its turn, before the dot or
        // as the first argument of `Trait.method(value)`.
        let receiver_shared = signature.modes.first() == Some(&ast::Mode::Ref);
        let taken = |index: usize| match mode_of(index) {
            ast::Mode::Ref if first == 0 && signature.receiver.is_some() && parameter_of(index) == 0 => Passed::Read,
            ast::Mode::Ref => Passed::Lent,
            _ => Passed::Given,
        };
        let read = receiver.iter().map(|r| (r, if receiver_shared { Passed::Read } else { Passed::Given }));
        let lent = values.iter().enumerate().filter_map(|(i, v)| v.as_ref().map(|v| (v, taken(i))));
        self.check_loan_overlap(cx, read.chain(lent), span);
        // Preserve the base of a shared slice until the dynamic
        // disjointness check, even when arguments change slots (16.4).
        let mut receiver = receiver;
        if !exclusive.is_empty() {
            for (i, arg) in values.iter_mut().enumerate() {
                if taken(i) == Passed::Lent {
                    Self::shared_region(arg.as_mut().unwrap(), &exclusive);
                }
            }
        }
        let type_args: Vec<Ty> = signature.generics.iter().map(|g| inference.map[g]).collect();
        if let (Callee::Fn(id), Some(&served)) = (callee, type_args.first()) {
            self.serving(id, served);
        }
        // The arguments must meet the bounds of the parameters they replace.
        let asked = !self.left_out;
        for (&param, &actual) in signature.generics.iter().zip(&type_args).filter(|_| asked) {
            if let Some(whole) = self.bound_holds(param, actual, &inference.map) {
                let missing = crate::modules::shown(&whole);
                // The traits the compiler implements by itself say why it did not.
                let automatic = matches!(
                    missing.as_str(),
                    "`reflect.Reflect`" | "`serialization.Encode`" | "`serialization.Decode`"
                );
                // Every type of the program has `Reflect`, with what it cannot
                // look into carried as it is.
                let reflect = missing == "`reflect.Reflect`";
                let lacking =
                    (automatic && !reflect).then(|| self.lacking_field(actual, param, &inference.map)).flatten();
                // A type named like the prelude's has its error already.
                let misnamed = |ty: Ty| self.misnamed.contains(&self.types.display(ty));
                if misnamed(actual) || lacking.as_ref().is_some_and(|(_, ty)| misnamed(*ty)) {
                    return Self::error_expr(span);
                }
                let why = match lacking {
                    Some((field, ty)) => format!(
                        "; the compiler implements it for records whose fields all implement it, and its field `{field}` is {}, which does not",
                        self.display(ty)
                    ),
                    None if reflect => REFLECT_WHY.into(),
                    None if missing == "`Display`"
                        && let Some(reason) = self.undisplayed_part(actual) =>
                    {
                        format!(": {reason}")
                    }
                    None if automatic => {
                        "; the compiler implements it for records, enums and newtypes whose parts all implement it"
                            .into()
                    }
                    // A tensor of what is not a number (10.7).
                    None if signature.name.starts_with("math.Tensor") && missing == "`Number`" => {
                        ": a tensor holds numbers, as `Int`, `Float` or `math.Decimal`".into()
                    }
                    // The mean of integers, which would round (10.7).
                    None if signature.name.starts_with("math.Tensor") && missing == "`Fractional`" => {
                        ": its mean is of floats; for integers, divide the `sum()` as floats, as in `Float(tensor.sum()) / Float(tensor.length())`".into()
                    }
                    // The elements of a record, by one of its fields (14.5).
                    None if matches!(signature.name.as_str(), "Array.sum" | "Iterator.sum")
                        && missing == "`Additive`"
                        && let Some((item, field)) = self.field_with(actual, self.additive) =>
                    {
                        format!(": to add a field of each, `sumBy({item} => {item}.{field})`")
                    }
                    None if matches!(signature.name.as_str(), "Array.min" | "Array.max" | "Iterator.min" | "Iterator.max")
                        && missing == "`Ordered`"
                        && let Some((item, field)) = self.field_with(actual, self.ordered) =>
                    {
                        let by = if signature.name.ends_with("min") { "minBy" } else { "maxBy" };
                        format!(": by a field of each, `{by}({item} => {item}.{field})`")
                    }
                    None if matches!(signature.name.as_str(), "Array.average" | "Iterator.average")
                        && missing == "`Fractional`"
                        && let Some((item, field)) = self.field_with(actual, self.fractional) =>
                    {
                        format!(": of a field of each, `averageBy({item} => {item}.{field})`")
                    }
                    // A lazy chain's values are copied as it goes: tasks are
                    // made by the array's own `map`.
                    None if signature.name.starts_with("Iterator.")
                        && missing.starts_with("`Copy`")
                        && matches!(self.types.kind(self.types.repr(actual)), TyKind::Handle(Handle::Join, _)) =>
                    {
                        ": a lazy chain takes only `Copy` values; map the array itself, `values.map((value) { spawn \
                         work(value) })`, whose result may be a task, then `wait()` for them all"
                            .into()
                    }
                    None if signature.name == "Iterator.average" && missing == "`Fractional`" => {
                        ": an average is of floats; for integers, make them floats first, as in `map(n => Float(n)).average()`".into()
                    }
                    // And their average (14.5).
                    None if signature.name == "Array.average" && missing == "`Fractional`" => {
                        ": an average is of floats; for integers, divide the `sum()` as floats, as in `Float(values.sum()) / Float(values.length())`".into()
                    }
                    None if matches!(signature.name.as_str(), "Array.averageBy" | "Iterator.averageBy")
                        && missing == "`Fractional`" =>
                    {
                        ": an average is of floats; give `value` as a float, as in `averageBy(item => Float(item.count))`".into()
                    }
                    None if signature.name.starts_with("reflect.") && missing == "`Send`" => HELD_WHY.into(),
                    // The type of a `Failure` does not name its cause (15.10).
                    None if signature.name == "Result.context" && missing == "`Send`" => {
                        let told = match self.satisfies(actual, DISPLAY, &[]) {
                            true => r#"error => "{error}""#,
                            false => r#"_ => "what went wrong""#,
                        };
                        format!(
                            ": any task may take a `Failure` with its cause; give it a text of the error instead, \
                             `.mapErr({told}).context(\"...\")`"
                        )
                    }
                    None => self.unpublished_bound(actual, &whole),
                };
                let message = format!(
                    "{} does not implement {missing}, which `{}` requires of `{}`{why}",
                    self.display(actual),
                    signature.name,
                    self.types.display(param),
                );
                self.diags.error("E1105", span, message);
                return Self::error_expr(span);
            }
        }
        if let Callee::Trait(trait_id, _) = callee {
            let count = self.traits[trait_id.0 as usize].params.len();
            let self_ty = inference.map[&signature.generics[0]];
            let trait_args: Vec<Ty> = signature.generics[1..1 + count].iter().map(|p| inference.map[p]).collect();
            if asked && !self.satisfies(self_ty, trait_id, &trait_args) {
                let trait_name = self.traits[trait_id.0 as usize].name.clone();
                // Only the module of the trait or of the type may implement it.
                let own = self.owner(self_ty).is_some_and(|o| o.module == self.module)
                    || self.trait_modules.get(&trait_id) == Some(&self.module);
                let message = if own {
                    format!(
                        "{} does not implement `{trait_name}`: add `impl {trait_name} for {}`",
                        self.display(self_ty),
                        self.types.display(self_ty)
                    )
                } else {
                    format!(
                        "{} does not implement `{trait_name}`, and only its module or the trait's can implement it: wrap it in a newtype of this module, `type Name = {}`, and implement it for that",
                        self.display(self_ty),
                        self.types.display(self_ty)
                    )
                };
                self.diags.error("E1105", span, message);
                return Self::error_expr(span);
            }
        }
        // The values a literal markup interpolates are text, whatever
        // brackets they hold (standard library 14.32).
        if let Callee::Fn(id) = callee
            && self.is_std_fn(id, "cli", "cli.markup")
            && let Some(Some(text)) = values.first_mut()
        {
            self.markup_values(text);
        }
        if matches!(signature.name.as_str(), "reflect.get" | "reflect.set" | "reflect.call" | "reflect.callMut") {
            self.check_reflection(&signature.name, &type_args, args);
        }
        if signature.name == "reflect.annotationsOf" {
            let result = self.types.subst(signature.result, &inference.map);
            return self.annotations_of(type_args[0], args, result, span);
        }
        if signature.name == "protobuf.knownMessages" {
            let result = self.types.subst(signature.result, &inference.map);
            return self.known_messages(result, span);
        }
        if let Callee::Fn(id) = callee
            && signature.receiver.is_none()
            && let Some(kind) = signature.name.rsplit('.').next().and_then(crate::embed::Kind::of)
            && let Some(scope) = self.fn_scopes.get(id.0 as usize)
            && self.module_paths.get(scope.module as usize).is_some_and(|p| p == &["std", "embed"])
        {
            let result = self.types.subst(signature.result, &inference.map);
            return self.embedded(kind, args, result, span);
        }
        if let Callee::Fn(id) = callee
            && signature.receiver.is_none()
            && matches!(signature.name.as_str(), "template.html" | "template.text")
            && let Some(scope) = self.fn_scopes.get(id.0 as usize)
            && self.module_paths.get(scope.module as usize).is_some_and(|p| p == &["std", "template"])
        {
            let result = self.types.subst(signature.result, &inference.map);
            return self.compiled_template(cx, args, result, span);
        }
        // `library.function[F](name)` gives a C function: `F` is an
        // `extern fn` type (standard library 19.3).
        if let Callee::Fn(id) = callee
            && signature.name.ends_with("Library.function")
            && self.fn_scopes.get(id.0 as usize).is_some_and(|scope| {
                self.module_paths.get(scope.module as usize).is_some_and(|path| path == &["std", "ffi"])
            })
            && let Some(&function) = type_args.first()
            && !matches!(self.types.kind(function), TyKind::CFn(..))
            && !self.types.has_error(function)
        {
            let message = format!(
                "`function` gives a C function: its type argument is an `extern fn(...)`, as `extern fn(ffi.CString): ffi.CSize`, not {}",
                self.display(function)
            );
            self.diags.error("E1104", span, message);
            return Self::error_expr(span);
        }
        // `cpu.has(feature)`, which the build's level may answer when
        // compiling (toolchain 7.8).
        if let Callee::Fn(id) = callee
            && self.is_std_fn(id, "cpu", "cpu.has")
            && let &[Some(feature)] = slots.as_slice()
        {
            let feature = values[feature].take().unwrap();
            return Self::mk(
                hir::ExprKind::Call(hir::Callee::Std(StdFn::CpuHas), Vec::new(), vec![feature]),
                Ty::BOOL,
                span,
            );
        }
        // The text of a contract, whose SHA-256 is its fingerprint, which the
        // declarations a contract makes ask for (standard library 14.48).
        if let Callee::Fn(id) = callee
            && self.is_std_fn(id, "plugin", "plugin.contractText")
            && let Some(&plugin) = type_args.first()
            && let Some(contract) = self.types.display(plugin).strip_suffix("Plugin").map(str::to_string)
            && let Some(text) = self.contract_text(&contract)
        {
            return Self::mk(hir::ExprKind::Str(text), Ty::STRING, span);
        }
        // A call has two orders (5.12). The receiver and the supplied
        // expressions run in written order. Only then do their values fill
        // the parameter slots. A call already in order needs no bindings.
        let mut stmts = Vec::new();
        // A default can panic at the call (11.3). It comes after
        // every supplied argument, even when it fills an earlier slot.
        let indices = slots.iter().map(|slot| slot.as_ref().unwrap_or(&usize::MAX)).chain(&pack).chain(&spread);
        if !indices.is_sorted() {
            let written = receiver.iter_mut().map(|value| (value, receiver_shared));
            let given = values.iter_mut().enumerate();
            let given = given.map(|(i, value)| (value.as_mut().unwrap(), mode_of(i) == ast::Mode::Ref));
            // The regions whose bases are not checked yet, with their checks.
            let mut unchecked: Vec<(hir::Place, hir::Stmt)> = Vec::new();
            for (value, shared) in written.chain(given) {
                let ready = unchecked.extract_if(.., |(region, _)| crate::lower::checked_before(region, value));
                stmts.extend(ready.map(|(_, check)| check));
                let region = match &value.kind {
                    hir::ExprKind::Region(place, _) | hir::ExprKind::SharedRegion(place, _) => Some(place.clone()),
                    _ => None,
                };
                let check = self.save_argument(cx, value, shared, &mut stmts);
                match (region, check) {
                    (Some(region), Some(check)) => unchecked.push((region, check)),
                    // Bounds are checked in the order of the arguments.
                    (None, Some(check)) => {
                        stmts.extend(unchecked.drain(..).map(|(_, check)| check));
                        stmts.push(check);
                    }
                    (_, None) => {}
                }
            }
            stmts.extend(unchecked.into_iter().map(|(_, check)| check));
        }
        let result = self.types.subst(signature.result, &inference.map);
        let mut ordered: Vec<hir::Expr> = receiver.into_iter().collect();
        for (position, slot) in slots.into_iter().enumerate() {
            match slot {
                Some(index) => ordered.push(values[index].take().unwrap()),
                None => {
                    let mut value =
                        signature.defaults[first + position].clone().expect("an omitted argument has a default");
                    self.instantiate(&mut value, &inference.map);
                    hir::locate_constant(&mut value, span);
                    ordered.push(value);
                }
            }
        }
        if let Some(array) = signature.variadic.then(|| signature.params[signature.params.len() - 1]) {
            let array = self.types.subst(array, &inference.map);
            let items: Vec<hir::Expr> = pack.iter().map(|&i| values[i].take().unwrap()).collect();
            let value = match spread {
                Some(index) if items.is_empty() => values[index].take().unwrap(),
                // The single values, then the spread array's.
                Some(index) => {
                    let rest = values[index].take().unwrap();
                    let element = match self.types.kind(array) {
                        TyKind::Array(element) => *element,
                        _ => Ty::ERROR,
                    };
                    if !self.types.is_copy(element) {
                        let message = format!(
                            "a spread of {} values, which are not `Copy`, is the only variadic argument: put the single values into its array first",
                            self.display(element)
                        );
                        self.diags.error("E1102", rest.span, message);
                        return Self::error_expr(span);
                    }
                    let front = Self::mk(hir::ExprKind::Array(items), array, span);
                    Self::mk(hir::ExprKind::ArrayOp(hir::ArrayOp::Concat, vec![front, rest]), array, span)
                }
                None => Self::mk(hir::ExprKind::Array(items), array, span),
            };
            ordered.push(value);
        }
        // Special calls use the same evaluation plan.
        let call = if let Callee::Fn(id) = callee
            && let Some(&instruction) = self.instructions.get(&id)
        {
            if instruction == crate::instructions::Instruction::Pclmulqdq {
                self.check_halves(&ordered[2]);
            }
            self.instructions_used.insert(instruction);
            let cpu = Callee::Std(StdFn::Cpu(instruction));
            Self::mk(hir::ExprKind::Call(cpu, Vec::new(), ordered), result, span)
        } else if let Callee::Fn(id) = callee
            && self.is_std_fn(id, "format", "format.apply")
            && let Some(typed) = self.typed_apply(type_args[0])
        {
            let [value, spec] = ordered.try_into().unwrap_or_else(|_| unreachable!("format.apply takes two arguments"));
            self.apply_typed(typed, value, spec, result, span)
        } else {
            if self.is_by_events(callee) {
                self.by_events.insert(span);
            }
            Self::mk(hir::ExprKind::Call(callee, type_args, ordered), result, span)
        };
        Self::with_arguments(stmts, call)
    }

    /// Whether a call writes or reads a value by a method of `serialization`'s
    /// traits, in code of the program that has to ask whether a cancel cut it
    /// (11.15). The library asks for its own where its functions end. An
    /// `Encode` or a `Decode` of the program's is a part of a value, as the
    /// derived ones are: what writes or reads the whole asks after it, and to
    /// ask in it would have every value that holds one ask as well.
    fn is_by_events(&self, callee: Callee) -> bool {
        let is = |id: TraitId, names: &[&str]| {
            let name = self.traits[id.0 as usize].name.as_str();
            name.strip_prefix("serialization.").is_some_and(|name| names.contains(&name))
        };
        matches!(callee, Callee::Trait(id, _) if is(id, &["Sink", "Source", "Encode", "Decode"]))
            && !self.implementing.as_ref().is_some_and(|(id, _)| is(*id, &["Encode", "Decode"]))
            && self.module_paths.get(self.module as usize).is_none_or(|path| path.first().is_none_or(|p| p != "std"))
    }

    /// Keep evaluation outside the invocation. A deferred or spawned call
    /// replaces only the tail with the construction of its captures.
    pub(super) fn with_arguments(stmts: Vec<hir::Stmt>, call: hir::Expr) -> hir::Expr {
        if stmts.is_empty() {
            return call;
        }
        let (ty, span) = (call.ty, call.span);
        let block = hir::Block { stmts, tail: Some(Box::new(call)), ty };
        Self::mk(hir::ExprKind::Arguments(block), ty, span)
    }

    pub(super) fn call_parts(mut call: hir::Expr) -> (Vec<hir::Stmt>, hir::Expr) {
        let mut stmts = Vec::new();
        while let hir::ExprKind::Arguments(block) = &mut call.kind
            && let Some(tail) = block.tail.take()
        {
            stmts.append(&mut block.stmts);
            call = *tail;
        }
        (stmts, call)
    }

    fn shared_region(arg: &mut hir::Expr, exclusive: &[hir::Place]) {
        if let hir::ExprKind::Slice(base, bounds) = &mut arg.kind
            && let Some(place) = hir::Place::of((**base).clone())
            && exclusive.iter().any(|e| !place.apart(e))
        {
            arg.kind = hir::ExprKind::SharedRegion(place, std::mem::take(bounds));
        }
    }

    /// Evaluates an argument now, in `stmts`, for a call that takes it
    /// later. A loan keeps its place, whose bounds the statement given back
    /// checks, for the caller to put where they are checked.
    pub(super) fn save_argument(
        &mut self,
        cx: &mut FnCx,
        value: &mut hir::Expr,
        shared: bool,
        stmts: &mut Vec<hir::Stmt>,
    ) -> Option<hir::Stmt> {
        use hir::ExprKind as E;
        let borrowed = shared && !self.types.is_copy(value.ty);
        let lends = match &value.kind {
            E::SharedRegion(..) => hir::Lends::Shared,
            E::Region(..) => hir::Lends::Region,
            _ => hir::Lends::Place,
        };
        match &mut value.kind {
            E::Loan(place) | E::Region(place, _) | E::SharedRegion(place, _) => {
                // Keep the place itself for overlap checks and writeback.
                // Looking up a map entry can run its default here.
                let check = (!place.path.is_empty()).then(|| {
                    let local = self.hidden_local(cx, value.ty);
                    let place = std::mem::replace(place, hir::Place { local, path: Vec::new() });
                    stmts.push(hir::Stmt::Lend { local, place, argument: Some(value.span), lends });
                    hir::Stmt::CheckLent(local)
                });
                if let E::Region(_, bounds) | E::SharedRegion(_, bounds) = &mut value.kind {
                    for bound in bounds.iter_mut().flatten() {
                        self.save_argument(cx, bound, false, stmts);
                    }
                }
                return check;
            }
            // Instructions that require a literal still see the literal.
            E::Int(_) => return None,
            _ => {}
        }
        let local = self.hidden_local(cx, value.ty);
        let read = Self::mk(E::Local(local), value.ty, value.span);
        let value = std::mem::replace(value, read);
        stmts.push(if borrowed { hir::Stmt::Observe(local, value) } else { hir::Stmt::Let(local, value) });
        None
    }

    /// One argument as written, before its parameter type is final; a
    /// `mut self` or `var self` receiver in a qualified call is a loan.
    /// One argument as written for a parameter passed as `mode`. A plain
    /// `self` receiver written first in a qualified call takes no keyword.
    /// A function that does not fail, named where one that may is expected:
    /// a closure that calls it, whose value is `ok` (12.1).
    pub(super) fn total_as_fallible(&mut self, cx: &mut FnCx, arg: &ast::Arg, param: Ty) -> Option<hir::Expr> {
        if let TyKind::Fn(params, result, false, ..) = self.types.kind(param).clone()
            && matches!(self.types.kind(result), TyKind::Result(..))
            && let ast::ExprKind::Path(segments) = &arg.value.kind
            && let [name] = segments.as_slice()
            && !self.bound(cx, &name.name)
            && let Some(ModuleName::Fn(id)) = self.names.get(&name.name).copied()
            && let Some(signature) = self.signatures.get(id.0 as usize)
            && signature.params.len() == params.len()
            && signature.receiver.is_none()
            && signature.generics.is_empty()
            && !matches!(self.types.kind(signature.result), TyKind::Result(..))
        {
            // What the function takes is known, though the call may not know
            // it yet.
            // Its error, if the call gives one; one it leaves open is `Never`.
            let TyKind::Result(_, error) = self.types.kind(result).clone() else { unreachable!("matched") };
            let error = if matches!(self.types.kind(error), TyKind::Param(..)) { Ty::NEVER } else { error };
            let gives = self.types.intern(TyKind::Result(signature.result, error));
            let modes = signature.modes.clone();
            let expected = self.types.intern(TyKind::Fn(signature.params.clone(), gives, false, modes, false));
            let span = arg.value.span;
            let names: Vec<ast::Ident> =
                (0..params.len()).map(|at| ast::Ident { name: format!("#{at}"), span }).collect();
            let call = ast::Expr {
                kind: ast::ExprKind::Call {
                    callee: Box::new(arg.value.clone()),
                    // Each taken as the function takes it: a `var` or `mut`
                    // parameter lends what the closure was lent.
                    args: names
                        .iter()
                        .enumerate()
                        .map(|(at, name)| ast::Arg {
                            name: None,
                            value: ast::Expr { kind: ast::ExprKind::Path(vec![name.clone()]), span },
                            mode: signature.modes.get(at).copied().unwrap_or(ast::Mode::Value),
                            spread: false,
                            span,
                        })
                        .collect(),
                },
                span,
            };
            let params = names
                .into_iter()
                .enumerate()
                .map(|(at, name)| ast::ClosureParam {
                    name,
                    ty: None,
                    mode: signature.modes.get(at).copied().unwrap_or(ast::Mode::Value),
                    variadic: false,
                })
                .collect();
            let body = ast::Block { stmts: Vec::new(), tail: Some(Box::new(call)), span };
            let closure = ast::Closure { is_unsafe: false, params, result: None, body, arrow: false };
            let wrapped = ast::Expr { kind: ast::ExprKind::Closure(Box::new(closure)), span };
            return Some(self.expr(cx, &wrapped, Some(expected)));
        }
        None
    }

    pub(super) fn argument_value(
        &mut self,
        cx: &mut FnCx,
        arg: &ast::Arg,
        expected: Option<Ty>,
        mode: ast::Mode,
        receiver: bool,
    ) -> hir::Expr {
        let written = if receiver && mode == ast::Mode::Ref { ast::Mode::Value } else { mode };
        if arg.mode != written {
            let message = match (written, receiver) {
                (ast::Mode::Value, true) => {
                    format!("the receiver `self` is already a shared loan: remove `{}`", arg.mode.keyword())
                }
                (ast::Mode::Value, false) => format!("this parameter takes a value: remove `{}`", arg.mode.keyword()),
                (mode, _) => {
                    let text = self.sources.file_of(arg.value.span.start).slice(arg.value.span);
                    format!("this parameter is a `{0}` loan: write `{0} {text}`", mode.keyword())
                }
            };
            let code = if receiver { "E1407" } else { "E1102" };
            self.diags.error(code, arg.span, message);
        }
        self.expr(cx, &arg.value, expected)
    }

    /// An argument coerced to its final parameter type, or the loan of its
    /// place for a `mut self` or `var self` receiver.
    pub(super) fn finish_argument(&mut self, cx: &mut FnCx, value: hir::Expr, ty: Ty, mode: ast::Mode) -> hir::Expr {
        let value = self.coerce(value, ty);
        if !matches!(mode, ast::Mode::Mut | ast::Mode::Var) || matches!(value.kind, hir::ExprKind::Loan(_)) {
            return value;
        }
        if let hir::ExprKind::Slice(..) = value.kind {
            return self.region(cx, value, mode);
        }
        let span = value.span;
        let operation = format!("passing it as `{}`", mode.keyword());
        match self.loan_place(cx, value, &operation, mode == ast::Mode::Var, false) {
            Some(place) => Self::mk(hir::ExprKind::Loan(place), ty, span),
            None => Self::error_expr(span),
        }
    }

    /// `mut values[start:end:step]`: a region of an array lent to a `mut`
    /// parameter, which changes its elements but not its length (16.4).
    pub(super) fn region(&mut self, cx: &mut FnCx, value: hir::Expr, mode: ast::Mode) -> hir::Expr {
        let (span, ty) = (value.span, value.ty);
        let hir::ExprKind::Slice(base, bounds) = value.kind else { unreachable!("called on a slice") };
        if !matches!(self.types.kind(base.ty), TyKind::Array(_)) {
            let message = format!("only a region of an array can be lent, not of {}", self.display(base.ty));
            self.diags.error("E1411", span, message);
            return Self::error_expr(span);
        }
        if mode == ast::Mode::Var {
            let message = format!(
                "a `var` loan takes a whole place, and a region keeps its length: take the parameter as `mut {}`",
                self.types.display(ty)
            );
            self.diags.error("E1411", span, message);
            return Self::error_expr(span);
        }
        match self.loan_place(cx, *base, "lending a region of it as `mut`", false, false) {
            Some(place) => Self::mk(hir::ExprKind::Region(place, bounds), ty, span),
            None => Self::error_expr(span),
        }
    }

    /// The `var` place a value expression denotes, for an operation that
    /// changes it (11.6); reports values that are not such a place.
    /// `structural` operations may change the extent of the root (`var`);
    /// the others keep it (`mut`, 16.3). `receiver` when the value is the
    /// receiver of an operation of its own type, which a handle's operations
    /// act through.
    pub(super) fn loan_place(
        &mut self,
        cx: &mut FnCx,
        value: hir::Expr,
        operation: &str,
        structural: bool,
        receiver: bool,
    ) -> Option<hir::Place> {
        let (span, ty) = (value.span, value.ty);
        let mut steps = Vec::new();
        let mut current = value;
        let local = loop {
            match current.kind {
                hir::ExprKind::Local(local) => break local,
                hir::ExprKind::Field(base, index) => {
                    steps.push(hir::PlaceStep::Field(index));
                    current = *base;
                }
                hir::ExprKind::Retype(base) => current = *base,
                hir::ExprKind::Index(base, index) => {
                    steps.push(hir::PlaceStep::Index(*index));
                    current = *base;
                }
                // A map's entry, which this loan takes as the place it is.
                hir::ExprKind::PlaceValue(place) => {
                    cx.entry_values.retain(|(at, _)| *at != current.span);
                    steps.extend(place.path.into_iter().rev());
                    break place.local;
                }
                hir::ExprKind::Error => return None,
                hir::ExprKind::RefValue(_) => {
                    self.diags.error("E1411", span, format!("{operation} would change it, but {REF_UNCHANGED}"));
                    return None;
                }
                _ => {
                    let message =
                        format!("{operation} changes its receiver, which must be a `var` binding or part of one");
                    self.diags.error("E1411", span, message);
                    return None;
                }
            }
        };
        steps.reverse();
        let place = hir::Place { local, path: steps };
        if let Some((lent, to)) = lent_conflict(cx, &place)
            && to != LentTo::LoopAlone
        {
            let lent = self.place_name(cx, lent);
            self.lent_error(&lent, to, span);
        }
        let hir::Place { local, path: steps } = place;
        if Some(local) == cx.env
            && let Some(hir::PlaceStep::Field(index)) = steps.first()
        {
            // Changing a capture changes the closure's own copy (11.8),
            // which a `defer` block cannot (13.7). An operation of a
            // handle, as `group.next()`, acts on the runtime's object it
            // refers to, which the block shares or was given; a function
            // the handle is lent to may replace it instead.
            let capture = &cx.captures[*index as usize];
            if cx.cleanup && !(receiver && matches!(self.types.kind(ty), TyKind::Handle(..))) {
                cx.changed_capture.get_or_insert_with(|| (capture.name.clone(), capture.ty));
            } else if !capture.mutable {
                let message = format!(
                    "{operation} changes `{0}`, which is not declared with `var`: declare it as `var {0}`",
                    capture.name
                );
                self.diags.error("E1411", span, message);
            }
            cx.mutates = true;
            return Some(hir::Place { local, path: steps });
        }
        // A `defer` block holds a `ref` parameter of its function in a local
        // of its own, named for the parameter here (13.7).
        let kept = cx.loans_kept.iter().find(|(_, lent)| *lent == local).map(|&(index, _)| index as usize);
        let name = match kept {
            Some(index) => cx.captures[index].name.clone(),
            None => cx.locals[local.0 as usize].name.clone(),
        };
        let ty = self.display(cx.locals[local.0 as usize].ty);
        let binding = cx.locals[local.0 as usize].lent;
        match cx.params[local.0 as usize] {
            Some(ast::Mode::Ref) if kept.is_some() => {
                let message = format!(
                    "{operation} changes `{name}`, a `ref` loan, which a `defer` block reads as it is; take it as `{name}: {} {}` and change it where the scope of the `defer` ends",
                    if structural { "var" } else { "mut" },
                    ty.trim_matches('`')
                );
                self.diags.error("E1411", span, message);
            }
            Some(ast::Mode::Mut) if structural && steps.is_empty() && binding => {
                let message = format!(
                    "{operation} can change the length of `{name}`, a `mut` binding that keeps its extent; bind it as `var {name}`"
                );
                self.diags.error("E1411", span, message);
            }
            Some(ast::Mode::Mut) if structural && steps.is_empty() => {
                let message = format!(
                    "{operation} can change the length of `{name}`, a `mut` loan that keeps its extent; take it as `{name}: var {}`",
                    ty.trim_matches('`')
                );
                self.diags.error("E1411", span, message);
            }
            Some(ast::Mode::Mut | ast::Mode::Var) => {}
            Some(_) if binding => {
                let message = format!(
                    "{operation} changes `{name}`, a `ref` binding that only observes its part; borrow it with `mut {name}` in a `for` header"
                );
                self.diags.error("E1411", span, message);
            }
            Some(mode) if !cx.mutable[local.0 as usize] => {
                let what = if mode == ast::Mode::Ref { "a `ref` loan" } else { "a parameter" };
                let message = format!(
                    "{operation} changes `{name}`, which is {what}; take it as `{name}: {} {}` to change the caller's value",
                    if structural { "var" } else { "mut" },
                    ty.trim_matches('`')
                );
                self.diags.error("E1411", span, message);
            }
            _ if !cx.mutable[local.0 as usize] => {
                let message = format!(
                    "{operation} changes `{name}`, which is not declared with `var`: declare it as `var {name}`"
                );
                self.diags.error("E1411", span, message);
            }
            _ => {}
        }
        Some(hir::Place { local, path: steps })
    }
}
