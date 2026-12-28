//! `?`, collection literals, numbers, templates, display, strings and paths.

use super::*;
use std::collections::hash_map::Entry;

impl<'a> Checker<'a> {
    /// `value?` propagates `none` or an error out of the enclosing function
    /// and otherwise yields the payload (15.2).
    pub(super) fn try_expr(&mut self, cx: &mut FnCx, inner: &ast::Expr, expected: Option<Ty>, span: Span) -> hir::Expr {
        if cx.deferred {
            self.diags.error("E1410", span, "a defer block cannot propagate an error; handle it inside the block");
        }
        // A call learns the success type it should give: `decode(text)?`,
        // and so does one at the end of a chain, `value.get(path)?.to()?`.
        let hint = match &inner.kind {
            ast::ExprKind::Call { .. } | ast::ExprKind::Navigate(..) => expected,
            _ => None,
        };
        let outer = self.tried.replace(inner.span);
        let value = self.expr(cx, inner, hint);
        self.tried = outer;
        self.try_value(cx, value, span)
    }

    /// `?` on a value already checked, written at the end of `span`.
    pub(super) fn try_value(&mut self, cx: &mut FnCx, value: hir::Expr, span: Span) -> hir::Expr {
        if self.wait_as_result(&value) {
            return Self::error_expr(span);
        }
        self.note_propagation(cx, value.ty, Span::new(span.end - 1, span.end), "?");
        self.note_exit(cx, Span::new(span.end - 1, span.end));
        match self.types.kind(value.ty).clone() {
            TyKind::Option(payload) => {
                if !matches!(self.types.kind(cx.result), TyKind::Option(_)) {
                    // A function that fails with `Failure` says what is missing.
                    let message = match cx.error {
                        Some(error) if Some(error) == self.failure_type() => {
                            "`?` on an option needs the function to return an option; this one fails with `Failure`, so say what is missing with `.context(\"...\")?`".to_string()
                        }
                        // A closure whose result is not known yet.
                        _ if cx.result == Ty::ERROR && cx.parent.is_some() => {
                            "`?` on an option needs the closure to return an option: declare its result after its parameters, `(...): T? { ... }`".to_string()
                        }
                        _ => format!(
                            "`?` on an option needs the function to return an option, but it returns {}",
                            self.display(cx.result)
                        ),
                    };
                    self.diags.error("E1301", span, message);
                }
                Self::mk(hir::ExprKind::Try(Box::new(value)), payload, span)
            }
            // What cannot fail propagates nothing: its success comes out.
            TyKind::Result(ok, Ty::NEVER) => Self::mk(hir::ExprKind::Try(Box::new(value)), ok, span),
            TyKind::Result(ok, error) => {
                if let Some(channel) = self.error_channel(cx, error, span, "E1301")
                    && channel != error
                    && channel != Ty::ERROR
                    && !self.types.has_error(error)
                    && !self.types.has_error(channel)
                {
                    // Widening into an error union is a closed set inclusion (15.3).
                    let produced = self.types.members(error).map_or(vec![error], <[Ty]>::to_vec);
                    let declared = self.types.members(channel).map_or(vec![channel], <[Ty]>::to_vec);
                    let missing: Vec<Ty> = produced.iter().copied().filter(|t| !declared.contains(t)).collect();
                    if !missing.is_empty() && Some(channel) == self.failure_type() {
                        let message = format!(
                            "`?` would propagate {} but the function fails with `Failure`: say what it was doing with `.context(\"...\")?`, which keeps the error as the cause",
                            self.display(error)
                        );
                        self.diags.error("E1301", span, message);
                    } else if !missing.is_empty() {
                        let missing_text: Vec<String> = missing.iter().map(|&t| self.display(t)).collect();
                        let widened = self.types.union(&[channel, error]);
                        let result = self.types.intern(TyKind::Result(cx.result, widened));
                        let members = self.types.members(widened).unwrap_or_default().to_vec();
                        if members.iter().any(|&m| self.types.param(m).is_some()) {
                            let message = format!(
                                "`?` would propagate {} but the function fails with {}. {}",
                                self.display(error),
                                self.display(channel),
                                self.enum_instead(&declared, &members, error, span)
                            );
                            self.diags.error("E1301", span, message);
                            return Self::mk(hir::ExprKind::Try(Box::new(value)), ok, span);
                        }
                        // As the file writes it, if it can.
                        let written = self.written_at(&self.types.whole(result), span);
                        let shown = written.as_ref().map_or_else(|| self.display(result), |(w, _)| format!("`{w}`"));
                        let message = format!(
                            "`?` would propagate {} but the function fails with {}; {} is missing: declare the result as {shown}",
                            self.display(error),
                            self.display(channel),
                            missing_text.join(", ")
                        );
                        self.diags.error("E1301", span, message);
                        // Widening a public function's errors changes its interface.
                        if let (Some((place, public)), Some((widened, lacking))) = (cx.result_span, written) {
                            let title = format!("declare the result as `{widened}`");
                            let mut edits = vec![(place, widened)];
                            edits.extend(self.importing(&lacking, span));
                            self.diags.fix(title, !public, edits);
                        }
                    }
                }
                Self::mk(hir::ExprKind::Try(Box::new(value)), ok, span)
            }
            TyKind::Error => Self::error_expr(span),
            // A benchmark of a body that cannot fail gives its value itself.
            _ if Self::benchmark(&value) => {
                let message = format!(
                    "`testing.bench` of a body that cannot fail gives its value, {}, not `T ! E`: write it without `?`",
                    self.display(value.ty)
                );
                self.diags.error("E1301", span, message);
                self.diags.fix("write it without `?`", true, vec![(Span::new(span.end - 1, span.end), String::new())]);
                value
            }
            _ => {
                let message = format!("`?` applies to `T?` or `T ! E`, not {}", self.display(value.ty));
                self.diags.error("E1301", span, message);
                Self::error_expr(span)
            }
        }
    }

    /// For an editor: a place where the function being checked may leave,
    /// but not a closure in it, which leaves only itself.
    pub(super) fn note_exit(&mut self, cx: &FnCx, at: Span) {
        if cx.parent.is_none()
            && let (Some(function), Some(index)) = (self.leaving, self.index.as_mut())
        {
            index.exits.push((function, at));
        }
    }

    /// For an editor's hover: what a `?` or a `fail` does with a value of
    /// type `ty` where it is written.
    pub(super) fn note_propagation(&mut self, cx: &FnCx, ty: Ty, at: Span, what: &str) {
        if self.index.is_none() || ty == Ty::ERROR {
            return;
        }
        let from = match (cx.parent.is_some(), cx.infer_error) {
            (true, _) => "the closure".to_string(),
            (false, true) if self.naming == "main" => "`main`".to_string(),
            _ => format!("`{}`", self.naming),
        };
        // What the error does once out of the function.
        let error = match self.types.kind(ty).clone() {
            TyKind::Result(_, error) => Some(error),
            TyKind::Option(_) => None,
            _ => Some(ty),
        };
        let then = match cx.error {
            _ if cx.infer_error && cx.parent.is_none() && self.naming == "main" => {
                ", which ends the program: it prints `error: ` and the error's `Display`, and exits with 1".to_string()
            }
            Some(channel) if Some(channel) != error => format!(", which fails with `{}`", self.types.display(channel)),
            _ => String::new(),
        };
        let note = match (what, self.types.kind(ty).clone()) {
            ("fail", _) => format!("`fail` ends {from} with the `{}`{then}", self.types.display(ty)),
            (_, TyKind::Option(payload)) => {
                format!("`?` gives the `{}`, or returns `none` from {from}", self.types.display(payload))
            }
            (_, TyKind::Result(ok, Ty::NEVER)) => {
                format!("`?` gives the `{}`: what it applies to cannot fail", self.types.display(ok))
            }
            (_, TyKind::Result(ok, error)) => format!(
                "`?` gives the `{}`, or returns the `{}` from {from}{then}",
                self.types.display(ok),
                self.types.display(error)
            ),
            _ => return,
        };
        if let Some(index) = self.index.as_mut() {
            index.notes.push((at, note));
        }
    }

    /// The prelude's `Failure` (15.10).
    pub(super) fn failure_type(&self) -> Option<Ty> {
        match self.type_names.get("Failure") {
            Some(&TypeName::Nominal(ty)) => Some(ty),
            _ => None,
        }
    }

    /// A map type; its entry tuple `(K, V)` is interned too, for iteration.
    pub(super) fn map_type(&mut self, key: Ty, value: Ty) -> Ty {
        self.types.intern(TyKind::Tuple(vec![key, value]));
        self.types.intern(TyKind::Option(value));
        self.types.intern(TyKind::Map(key, value))
    }

    pub(super) fn require_key(&mut self, ty: Ty, span: Span) {
        if self.left_out {
            return;
        }
        if let Some(deferred) = &mut self.deferred_keys {
            deferred.push((ty, span));
            return;
        }
        if !self.types.is_key(ty) {
            let message = format!("{} cannot be a map key or set element: it is not `Key`", self.display(ty));
            self.diags.error("E1105", span, message);
            if !self.sources.file_of(span.start).derived() {
                self.wrong_keys.insert(ty);
            }
        }
    }

    pub(super) fn map_literal(
        &mut self,
        cx: &mut FnCx,
        pairs: &[(ast::Expr, ast::Expr)],
        expected: Option<Ty>,
        span: Span,
    ) -> hir::Expr {
        let (mut key, mut value) = match expected.map(|t| self.types.kind(t)) {
            Some(TyKind::Map(key, value)) => (Some(*key), Some(*value)),
            _ => (None, None),
        };
        let inferring = u32::from(key.is_none());
        let mut entries = Vec::new();
        let mut constants = HashMap::new();
        for (k, v) in pairs {
            self.inferring += inferring;
            let k = self.expr(cx, k, key);
            self.inferring -= inferring;
            let k = match key {
                Some(key) => self.coerce(k, key),
                None => {
                    key = Some(k.ty);
                    k
                }
            };
            if let Some(constant) = constant_key(&self.types, &k) {
                match constants.entry(constant) {
                    Entry::Occupied(first) => {
                        self.diags.error("E1116", k.span, "this key appears more than once in the literal");
                        self.diags.related(*first.get(), "the same key is here");
                    }
                    Entry::Vacant(first) => {
                        first.insert(k.span);
                    }
                }
            }
            self.inferring += inferring;
            let v = self.expr(cx, v, value);
            self.inferring -= inferring;
            let v = match value {
                Some(value) => self.coerce(v, value),
                None => {
                    value = Some(v.ty);
                    v
                }
            };
            entries.push((k, v));
        }
        let (Some(key), Some(value)) = (key, value) else {
            self.diags.error("E1101", span, "an empty map literal needs an expected `Map[K, V]` type");
            return Self::error_expr(span);
        };
        self.require_key(key, span);
        let ty = self.map_type(key, value);
        Self::mk(hir::ExprKind::Map(entries), ty, span)
    }

    pub(super) fn set_literal(
        &mut self,
        cx: &mut FnCx,
        items: &[ast::Expr],
        expected: Option<Ty>,
        span: Span,
    ) -> hir::Expr {
        let mut element = match expected.map(|t| self.types.kind(t)) {
            Some(TyKind::Set(element)) => Some(*element),
            _ => None,
        };
        let inferring = u32::from(element.is_none());
        let mut values = Vec::new();
        let mut constants = HashSet::new();
        for item in items {
            self.inferring += inferring;
            let value = self.expr(cx, item, element);
            self.inferring -= inferring;
            let value = match element {
                Some(element) => self.coerce(value, element),
                None => {
                    element = Some(value.ty);
                    value
                }
            };
            if let Some(constant) = constant_key(&self.types, &value)
                && !constants.insert(constant)
            {
                self.diags.warning("W1011", value.span, "this entry appears earlier in the set: remove it");
            }
            values.push(value);
        }
        let Some(element) = element else {
            self.diags.error("E1101", span, "an empty set literal needs an expected `Set[T]` type");
            return Self::error_expr(span);
        };
        self.require_key(element, span);
        let ty = self.types.intern(TyKind::Set(element));
        Self::mk(hir::ExprKind::Set(values), ty, span)
    }

    pub(super) fn not_indexable(&mut self, base: hir::Expr, span: Span) -> hir::Expr {
        if base.ty != Ty::ERROR {
            let message = format!("{} cannot be indexed", self.display(base.ty));
            self.diags.error("E1102", base.span, message);
        }
        Self::error_expr(span)
    }

    pub(super) fn array_literal(
        &mut self,
        cx: &mut FnCx,
        items: &[ast::Expr],
        expected: Option<Ty>,
        span: Span,
    ) -> hir::Expr {
        let mut element = match expected.map(|t| self.types.kind(t)) {
            Some(TyKind::Array(element)) => Some(*element),
            _ => None,
        };
        // Without one expected, the first element gives the others' type.
        let inferring = u32::from(element.is_none());
        let mut values = Vec::new();
        for item in items {
            self.inferring += inferring;
            let value = self.expr(cx, item, element);
            self.inferring -= inferring;
            let value = match element {
                Some(element) => self.coerce(value, element),
                None => {
                    element = Some(value.ty);
                    value
                }
            };
            values.push(value);
        }
        let Some(element) = element else {
            self.diags.error("E1101", span, "an empty array literal needs an expected `Array[T]` type");
            return Self::error_expr(span);
        };
        let ty = self.types.intern(TyKind::Array(element));
        Self::mk(hir::ExprKind::Array(values), ty, span)
    }

    pub(super) fn unsupported_expr(&mut self, span: Span, what: &str) -> hir::Expr {
        self.diags.unsupported(span, what);
        Self::error_expr(span)
    }

    /// A literal, `-` before it when `negative`: the least value of a
    /// signed type is written so (18.8).
    pub(super) fn int_literal(
        &mut self,
        negative: bool,
        magnitude: u128,
        suffix: Option<&str>,
        expected: Option<Ty>,
        span: Span,
    ) -> hir::Expr {
        if suffix.is_none()
            && let Some(target) = expected
            && let Some(exact) =
                self.exact_literal(&format!("{}{magnitude}", if negative { "-" } else { "" }), target, span)
        {
            return exact;
        }
        // A literal where a program's `Number` or a `T: Number` is expected is
        // `Number.fromInt[T](literal)` (18.10).
        if suffix.is_none()
            && let Some(target) = expected
            && let Some(number) = self.number
            && self.number_kind(target).is_none()
            && !matches!(self.types.kind(target), TyKind::Error | TyKind::Never)
            && self.satisfies(target, number, &[])
            && let Some(index) = self.traits[number.0 as usize].methods.iter().position(|m| m.name == "fromInt")
        {
            let literal = self.int_literal(negative, magnitude, None, Some(Ty::INT), span);
            let call = hir::ExprKind::Call(Callee::Trait(number, index as u32), vec![target], vec![literal]);
            return Self::mk(call, target, span);
        }
        // Where a `Byte` is expected, a literal from 0 to 255 is one (5.7).
        let unwrapped = expected.map(|t| match *self.types.kind(t) {
            TyKind::Option(inner) => inner,
            _ => t,
        });
        if suffix.is_none() && unwrapped == Some(Ty::BYTE) {
            if negative && magnitude != 0 || magnitude > 255 {
                let sign = if negative { "-" } else { "" };
                let message = format!("literal `{sign}{magnitude}` is not a `Byte`, which holds 0 to 255");
                self.diags.error("E1102", span, message);
            }
            return Self::mk(hir::ExprKind::Int(magnitude.min(255) as i128), Ty::BYTE, span);
        }
        let int = match suffix {
            Some(suffix) => IntTy::from_suffix(suffix),
            None => self.expected_number(expected, false).and_then(|t| self.types.as_int(t)).unwrap_or(IntTy::I64),
        };
        let fits = match negative {
            true => magnitude == 0 || (int.signed() && magnitude <= int.min().unsigned_abs()),
            false => magnitude <= int.max(),
        };
        if !fits {
            let sign = if negative { "-" } else { "" };
            let message = format!("literal `{sign}{magnitude}` does not fit in `{}`", int.name());
            self.diags.error("E1102", span, message);
        }
        let value = if negative { (magnitude as i128).wrapping_neg() } else { magnitude as i128 };
        Self::mk(hir::ExprKind::Int(value), Ty::int(int), span)
    }

    /// A literal where a `math.BigInt` or a `math.Decimal` is expected: that
    /// number, exact, from the literal's text (standard library 14.5).
    pub(super) fn exact_literal(&mut self, text: &str, target: Ty, span: Span) -> Option<hir::Expr> {
        let named =
            |this: &Self, name: &str| matches!(this.type_names.get(name), Some(&TypeName::Nominal(ty)) if ty == target);
        let maker = if named(self, "math.BigInt") && !text.contains(['.', 'e', 'E']) {
            "math.bigIntOf"
        } else if named(self, "math.Decimal") {
            // decimalOf assumes its argument parses. Use the same bound as
            // Decimal.parse without converting the coefficient to a float.
            if let Some((_, exponent)) = text.split_once(['e', 'E'])
                && let Some(&ModuleName::Const(id)) = self.names.get("math.MaxDecimalExponent")
                && let ast::ExprKind::Int { value: limit, .. } = self.consts[id].decl.value.kind
                && exponent.parse::<i128>().ok().is_none_or(|n| n.unsigned_abs() > limit)
            {
                let message = format!(
                    "the exponent of a math.Decimal literal must be between -{limit} and {limit}. Write the number in full without an exponent"
                );
                self.diags.error("E1102", span, message);
                return Some(Self::error_expr(span));
            }
            "math.decimalOf"
        } else {
            return None;
        };
        let Some(&ModuleName::Fn(id)) = self.names.get(maker) else { return None };
        let literal = Self::mk(hir::ExprKind::Str(text.to_string()), Ty::STRING, span);
        Some(Self::mk(hir::ExprKind::Call(Callee::Fn(id), Vec::new(), vec![literal]), target, span))
    }

    /// An integer literal wider than `u128`, which only a `math.BigInt` or a
    /// `math.Decimal` holds.
    pub(super) fn big_literal(&mut self, digits: &str, expected: Option<Ty>, span: Span) -> hir::Expr {
        if let Some(target) = expected
            && let Some(exact) = self.exact_literal(digits, target, span)
        {
            return exact;
        }
        let message = "integer literal is too large: a `UInt128` (`u128` suffix), the widest integer, holds up to 340282366920938463463374607431768211455, and a `math.BigInt` any integer";
        self.diags.error("E0003", span, message);
        Self::error_expr(span)
    }

    /// The integer or float type an unsuffixed literal takes from its
    /// context: the expected type, or the only such member of an expected
    /// union or option.
    pub(super) fn expected_number(&self, expected: Option<Ty>, float: bool) -> Option<Ty> {
        let fits = |t: &Ty| match self.types.kind(*t) {
            TyKind::Int(_) => !float,
            TyKind::Float(_) => float,
            _ => false,
        };
        let mut ty = expected?;
        if let TyKind::Option(inner) = self.types.kind(ty) {
            ty = *inner;
        }
        match self.types.members(ty) {
            Some(members) => match members.iter().filter(|t| fits(t)).collect::<Vec<_>>().as_slice() {
                [only] => Some(**only),
                _ => None,
            },
            None => fits(&ty).then_some(ty),
        }
    }

    pub(super) fn float_literal(
        &mut self,
        text: &str,
        suffix: Option<&str>,
        negative: bool,
        expected: Option<Ty>,
        span: Span,
    ) -> hir::Expr {
        if suffix.is_none()
            && let Some(target) = expected
            && let Some(exact) = self.exact_literal(&format!("{}{text}", if negative { "-" } else { "" }), target, span)
        {
            return exact;
        }
        let ty = match suffix {
            Some("f32") => Ty::F32,
            Some(_) => Ty::F64,
            None if self.expected_number(expected, true) == Some(Ty::F32) => Ty::F32,
            None => Ty::F64,
        };
        // Parse in the target format so rounding happens once (5.8).
        let value = if ty == Ty::F32 { text.parse::<f32>().map(f64::from) } else { text.parse::<f64>() };
        let value = value.unwrap_or(f64::INFINITY);
        if value.is_infinite() {
            let message = format!("literal `{text}` does not fit in {}", self.display(ty));
            self.diags.error("E1102", span, message);
        }
        Self::mk(hir::ExprKind::Float(if negative { -value } else { value }), ty, span)
    }

    /// A comparison asserted, with each side bound first so that a failure
    /// can show both (15.8): the bindings, the condition on them and what
    /// the failure adds. Sides that cannot be displayed are left alone.
    pub(super) fn compared(
        &mut self,
        cx: &mut FnCx,
        condition: hir::Expr,
    ) -> (Vec<hir::Stmt>, hir::Expr, Option<Box<hir::Expr>>) {
        if let Some(compared) = self.compared_vectors(cx, &condition) {
            return compared;
        }
        let hir::ExprKind::Binary(op, left, right) = &condition.kind else {
            return (Vec::new(), condition, None);
        };
        let comparison = matches!(op, BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge);
        // `a < b` of an `Ordered` type is `compare(a, b) < 0`: its sides are
        // the call's.
        let ordered = match (&left.kind, &right.kind) {
            (hir::ExprKind::Call(Callee::Trait(t, _), _, args), hir::ExprKind::Int(0))
                if Some(*t) == self.ordered && args.len() == 2 =>
            {
                Some((args[0].ty, args[1].ty))
            }
            _ => None,
        };
        let (left_ty, right_ty) = ordered.unwrap_or((left.ty, right.ty));
        let shown = |this: &mut Self, ty: Ty| !this.types.has_error(ty) && this.satisfies(ty, DISPLAY, &[]);
        if !comparison || !shown(self, left_ty) || !shown(self, right_ty) {
            return (Vec::new(), condition, None);
        }
        let hir::ExprKind::Binary(op, left, right) = condition.kind else { unreachable!() };
        let (span, ty) = (condition.span, condition.ty);
        let (zero, call) = (*right, *left);
        let (left, right, rebuild) = match (ordered, call.kind) {
            (Some(_), hir::ExprKind::Call(callee, generics, args)) => {
                let [a, b] = <[hir::Expr; 2]>::try_from(args).ok().expect("two arguments");
                (Box::new(a), Box::new(b), Some((callee, generics, call.ty, call.span)))
            }
            (_, kind) => (Box::new(Self::mk(kind, call.ty, call.span)), Box::new(zero.clone()), None),
        };
        let mut sides = Vec::new();
        let mut reads = Vec::new();
        let mut segments = Vec::new();
        for (label, side) in [("\n  left:  ", *left), ("\n  right: ", *right)] {
            let (side_ty, side_span) = (side.ty, side.span);
            let local = self.hidden_local(cx, side_ty);
            sides.push(hir::Stmt::Let(local, side));
            let read = Self::mk(hir::ExprKind::Local(local), side_ty, side_span);
            reads.push(read.clone());
            segments.push(hir::Segment::Text(label.into()));
            // Quotes show where a string starts and ends.
            let quoted = side_ty == Ty::STRING;
            if quoted {
                segments.push(hir::Segment::Text("\"".into()));
            }
            segments.push(hir::Segment::Value(self.displayed(read)));
            if quoted {
                segments.push(hir::Segment::Text("\"".into()));
            }
        }
        let [left, right] = <[hir::Expr; 2]>::try_from(reads).ok().expect("two sides");
        let (left, right) = match rebuild {
            Some((callee, generics, call_ty, call_span)) => {
                let call = Self::mk(hir::ExprKind::Call(callee, generics, vec![left, right]), call_ty, call_span);
                (call, zero)
            }
            None => (left, right),
        };
        let condition = Self::mk(hir::ExprKind::Binary(op, Box::new(left), Box::new(right)), ty, span);
        let detail = Self::mk(hir::ExprKind::Interpolate(segments), Ty::STRING, span);
        (sides, condition, Some(Box::new(detail)))
    }

    /// `assert(a == b)` of two vectors of `std.simd`, a call that compares
    /// every lane: the same, with both sides shown when it fails.
    fn compared_vectors(
        &mut self,
        cx: &mut FnCx,
        condition: &hir::Expr,
    ) -> Option<(Vec<hir::Stmt>, hir::Expr, Option<Box<hir::Expr>>)> {
        let (negated, inner) = match &condition.kind {
            hir::ExprKind::Unary(UnaryOp::Not, inner) => (true, &**inner),
            _ => (false, condition),
        };
        let same = Callee::Std(StdFn::Simd(crate::simd::SimdOp::Same));
        let hir::ExprKind::Call(callee, _, args) = &inner.kind else { return None };
        if *callee != same || args.len() != 2 {
            return None;
        }
        let (mut sides, mut reads, mut segments) = (Vec::new(), Vec::new(), Vec::new());
        for (label, side) in [("\n  left:  ", &args[0]), ("\n  right: ", &args[1])] {
            let local = self.hidden_local(cx, side.ty);
            sides.push(hir::Stmt::Let(local, side.clone()));
            let read = Self::mk(hir::ExprKind::Local(local), side.ty, side.span);
            reads.push(read.clone());
            segments.push(hir::Segment::Text(label.into()));
            segments.push(hir::Segment::Value(self.displayed(read)));
        }
        let call = Self::mk(hir::ExprKind::Call(same, Vec::new(), reads), Ty::BOOL, inner.span);
        let condition = match negated {
            true => Self::mk(hir::ExprKind::Unary(UnaryOp::Not, Box::new(call)), Ty::BOOL, condition.span),
            false => call,
        };
        let detail = Self::mk(hir::ExprKind::Interpolate(segments), Ty::STRING, condition.span);
        Some((sides, condition, Some(Box::new(detail))))
    }

    /// The field of a template's data that a name which is no binding
    /// reads, if it has one: the closure of a compiled template, or one in
    /// it, sees the fields of its `self` (standard library 14.31).
    pub(super) fn template_field(&self, cx: &FnCx, name: &str) -> Option<String> {
        // The linker names another module's functions after it.
        let bare = name.rsplit('.').next().unwrap_or(name);
        let (_, fields) = self.template_data(cx)?;
        fields.contains(&bare).then(|| bare.to_string())
    }

    /// The type of the data of the template whose code is checked, and
    /// the names of its fields.
    pub(super) fn template_data(&self, cx: &FnCx) -> Option<(Ty, Vec<&str>)> {
        let mut at = Some(cx);
        let data = loop {
            let here = at?;
            if here.template {
                let local = self.lookup(here, "self")?;
                break here.locals[local.0 as usize].ty;
            }
            at = here.parent.as_deref();
        };
        let fields = match self.types.kind(data) {
            TyKind::Adt(id) => match &self.types.adt(*id).kind {
                AdtKind::Record(fields) => fields.iter().map(|f| f.name.as_str()).collect(),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        };
        Some((data, fields))
    }

    /// `template.html[T](...)` or `template.text[T](...)` with the code of
    /// its template, which the compiler wrote from its text (standard
    /// library 14.31): a `Template[T]` that holds the closure that writes
    /// it.
    pub(super) fn compiled_template(&mut self, cx: &mut FnCx, args: &[ast::Arg], result: Ty, span: Span) -> hir::Expr {
        let Some(ast::ExprKind::Template(body)) = args.first().map(|a| &a.value.kind) else {
            let message = "a template compiled with the program has its text when the program compiles: write it as a raw string, `r\"...\"`, or read it with `embed.text(\"...\")`; a `template.Set` reads templates while the program runs";
            self.diags.error("E1906", args.first().map_or(span, |a| a.value.span), message);
            return Self::error_expr(span);
        };
        let data = match self.types.kind(result) {
            TyKind::Adt(id) => {
                self.types.adt(*id).instance.as_ref().and_then(|(_, args)| args.first().copied()).unwrap_or(Ty::ERROR)
            }
            _ => Ty::ERROR,
        };
        let render = self.template_closure(cx, body, data, span);
        let ty = self.types.intern(TyKind::Fn(vec![data], Ty::STRING, false, vec![ast::Mode::Value], false));
        let render = self.coerce(render, ty);
        Self::mk(hir::ExprKind::Record(vec![(0, render)]), result, span)
    }

    /// The closure that writes a compiled template for its data, `self`:
    /// checked in a context of its own, which captures nothing.
    pub(super) fn template_closure(&mut self, cx: &mut FnCx, body: &ast::Block, data: Ty, span: Span) -> hir::Expr {
        let param = ast::ClosureParam {
            name: ast::Ident { name: "self".into(), span },
            ty: None,
            mode: ast::Mode::Value,
            variadic: false,
        };
        let expected = self.types.intern(TyKind::Fn(vec![data], Ty::STRING, false, vec![ast::Mode::Value], false));
        let kind = ClosureKind { deferred: false, is_unsafe: false, test: false, infer_error: false };
        self.templating = true;
        self.closure_with(cx, (&[param], None), Some(expected), kind, span, |this, inner, _| {
            let name = ast::Ident { name: crate::templates::OUT.into(), span };
            let out = this.declare(inner, &name, Ty::STRING, true);
            let empty = Self::mk(hir::ExprKind::Str(String::new()), Ty::STRING, span);
            let written = this.block(inner, body, Some(Ty::UNIT));
            let written = Self::mk(hir::ExprKind::Template(written, body.span), Ty::UNIT, span);
            let tail = Self::mk(hir::ExprKind::Local(out), Ty::STRING, span);
            hir::Block {
                stmts: vec![hir::Stmt::Let(out, empty), hir::Stmt::Expr(written)],
                tail: Some(Box::new(tail)),
                ty: Ty::STRING,
            }
        })
    }

    /// Another template a compiled one writes, with its data, with values
    /// by name, or with the same `self`: a closure of its own, called here.
    /// Values by name are a record of their own, which the included
    /// template reads by those names.
    pub(super) fn template_include(
        &mut self,
        cx: &mut FnCx,
        data: Option<&ast::Expr>,
        named: &[(ast::Ident, ast::Expr)],
        body: &ast::Block,
        span: Span,
    ) -> hir::Expr {
        let data = match data {
            Some(data) => self.expr(cx, data, None),
            None if !named.is_empty() => {
                let values: Vec<hir::Expr> = named.iter().map(|(_, value)| self.expr(cx, value, None)).collect();
                if values.iter().any(|value| value.ty == Ty::ERROR) {
                    return Self::error_expr(span);
                }
                let fields: Vec<Field> = named
                    .iter()
                    .zip(&values)
                    .map(|((name, _), value)| Field {
                        name: name.name.clone(),
                        ty: value.ty,
                        private: false,
                        secret: false,
                    })
                    .collect();
                let shown: Vec<String> =
                    fields.iter().map(|f| format!("{}: {}", f.name, self.types.display(f.ty))).collect();
                let (id, ty) = self.types.declare_adt(format!("{{ {} }}", shown.join(", ")));
                self.types.define_adt(id, AdtKind::Record(fields));
                let values = values.into_iter().enumerate().map(|(index, value)| (index as u32, value)).collect();
                Self::mk(hir::ExprKind::Record(values), ty, span)
            }
            None => self.path(cx, &[ast::Ident { name: "self".into(), span }], None, span),
        };
        let closure = self.template_closure(cx, body, data.ty, span);
        let local = self.hidden_local(cx, closure.ty);
        let read = Self::mk(hir::ExprKind::Local(local), closure.ty, span);
        let call = Self::mk(hir::ExprKind::CallValue(Box::new(read), vec![data]), Ty::STRING, span);
        let block =
            hir::Block { stmts: vec![hir::Stmt::Let(local, closure)], tail: Some(Box::new(call)), ty: Ty::STRING };
        Self::mk(hir::ExprKind::Block(block), Ty::STRING, span)
    }

    /// A value a compiled template writes, with its format, and escaped for
    /// its place of HTML: in a script as its JSON, which `Encode` gives; in
    /// any other place, its text, but a `template.Html` in the text of HTML.
    pub(super) fn template_write(
        &mut self,
        cx: &mut FnCx,
        value: &ast::Expr,
        format: Option<&ast::Format>,
        place: Option<u8>,
        span: Span,
    ) -> hir::Expr {
        let value = self.expr(cx, value, None);
        if value.ty == Ty::ERROR {
            return Self::error_expr(span);
        }
        let place_code = |place: u8| Self::mk(hir::ExprKind::Int(place.into()), Ty::INT, span);
        let function = |this: &Self, name: &str| match this.names.get(name) {
            Some(&ModuleName::Fn(id)) => Some(id),
            _ => None,
        };
        // Code of a script: the value as JSON.
        if let Some(place @ (6 | 7)) = place {
            let encodes = match self.trait_names.get("serialization.Encode") {
                Some(&encode) => self.satisfies(value.ty, encode, &[]),
                None => false,
            };
            if !encodes {
                let message = format!(
                    "{} does not implement `serialization.Encode`, which a value in a script needs, as its JSON: write one of its fields, or a value of a record, enum or newtype",
                    self.display(value.ty)
                );
                self.diags.error("E1105", value.span, message);
                return Self::error_expr(span);
            }
            let Some(id) = function(self, "template.scriptValue") else { return Self::error_expr(span) };
            let ty = value.ty;
            let call = hir::ExprKind::Call(Callee::Fn(id), vec![ty], vec![value, place_code(place)]);
            return Self::mk(call, Ty::STRING, span);
        }
        if !self.satisfies(value.ty, DISPLAY, &[]) {
            let message = format!(
                "{} does not implement `Display`, so a template cannot write it: write one of its fields, as `{{{{ post.title }}}}`",
                self.display(value.ty)
            );
            self.diags.error("E1105", value.span, message);
            return Self::error_expr(span);
        }
        let trusted =
            matches!(self.type_names.get("template.Html"), Some(&TypeName::Nominal(html)) if html == value.ty);
        let shown = match format {
            Some(format) => self.formatted(value, format),
            None => self.displayed(value),
        };
        let text = Self::mk(hir::ExprKind::Interpolate(vec![hir::Segment::Value(shown)]), Ty::STRING, span);
        match place {
            None => text,
            Some(0) if trusted => text,
            Some(place) => {
                let Some(id) = function(self, "template.escape") else { return Self::error_expr(span) };
                let call = hir::ExprKind::Call(Callee::Fn(id), Vec::new(), vec![text, place_code(place)]);
                Self::mk(call, Ty::STRING, span)
            }
        }
    }

    /// A value to interpolate: a user type or a type parameter through
    /// `Display.display`, any other as it is.
    pub(super) fn displayed(&mut self, value: hir::Expr) -> hir::Expr {
        if matches!(self.types.kind(value.ty), TyKind::Adt(_) | TyKind::Param(_) | TyKind::Opaque(..)) {
            let (ty, span) = (value.ty, value.span);
            let call = hir::ExprKind::Call(Callee::Trait(DISPLAY, 0), vec![ty], vec![value]);
            Self::mk(call, Ty::STRING, span)
        } else {
            value
        }
    }

    /// A value written with the format of its interpolation (language
    /// 19.6), by the prelude's function for an integer, a float or the
    /// text of any other value.
    pub(super) fn formatted(&mut self, value: hir::Expr, format: &ast::Format) -> hir::Expr {
        let (ty, span) = (value.ty, value.span);
        let integer = matches!(self.types.kind(ty), TyKind::Int(_) | TyKind::Byte) || self.bound_by(ty, self.integer);
        let float = matches!(self.types.kind(ty), TyKind::Float(_));
        // A program's number, as a `math.Decimal`, takes a float's options
        // but scientific notation, on the digits of its `Display`.
        let numeric = !integer
            && !float
            && ty != Ty::STRING
            && !self.types.has_error(ty)
            && self.number.is_some_and(|number| self.satisfies(ty, number, &[]));
        let base = format.spec.kind.filter(|k| "xXob".contains(*k));
        let scientific = format.spec.kind.filter(|k| "eE".contains(*k));
        let refused = [
            (format.spec.plus && !integer && !float && !numeric, "a sign".to_string()),
            (format.spec.zero && !integer && !float && !numeric, "`0`".into()),
            (format.spec.alternate && base.is_none() && integer, "`#` without `x`, `X`, `o` or `b`".into()),
            (format.spec.alternate && !integer, "`#`".into()),
            (
                format.spec.precision.is_some() && integer,
                format!("a precision, `.{}`", format.spec.precision.unwrap_or(0)),
            ),
            (base.is_some() && !integer, format!("the base `{}`", base.unwrap_or('x'))),
            (scientific.is_some() && !float, format!("scientific notation, `{}`", scientific.unwrap_or('e'))),
        ];
        if let Some((_, option)) = refused.iter().find(|(refused, _)| *refused) {
            let takes = if integer {
                "`[[fill]align][+][#][0][width][x|X|o|b]`"
            } else if float {
                "`[[fill]align][+][0][width][.precision][e|E]`"
            } else {
                "`[[fill]align][width][.precision]`"
            };
            let message = format!("a format of {} cannot have {option}: write {takes}", self.display(ty));
            self.diags.error("E1118", format.span, message);
            return self.displayed(value);
        }
        let int = |n: i128| Self::mk(hir::ExprKind::Int(n), Ty::INT, span);
        let flag = |b: bool| Self::mk(hir::ExprKind::Bool(b), Ty::BOOL, span);
        let fill = Self::mk(hir::ExprKind::Char(format.spec.fill), Ty::CHAR, span);
        let align = |default: char| Self::mk(hir::ExprKind::Char(format.spec.align.unwrap_or(default)), Ty::CHAR, span);
        let width = int(format.spec.width.unwrap_or(0).into());
        let precision = int(format.spec.precision.map_or(-1, i128::from));
        let upper = format.spec.kind.is_some_and(|k| k.is_ascii_uppercase());
        let (name, generics, args) = if integer {
            let (value, ty) = match self.types.kind(ty) {
                TyKind::Byte => (Self::mk(hir::ExprKind::Convert(Box::new(value)), Ty::INT, span), Ty::INT),
                _ => (value, ty),
            };
            let radix = match base {
                Some('x' | 'X') => 16,
                Some('o') => 8,
                Some('b') => 2,
                _ => 10,
            };
            let (plus, zero, prefixed) = (flag(format.spec.plus), flag(format.spec.zero), flag(format.spec.alternate));
            let args = vec![value, int(radix), flag(upper), prefixed, plus, zero, width, fill, align('>')];
            ("std.formats.formatInteger", vec![ty], args)
        } else if float {
            let single = flag(ty == Ty::F32);
            let value = match ty == Ty::F32 {
                true => Self::mk(hir::ExprKind::Convert(Box::new(value)), Ty::F64, span),
                false => value,
            };
            let (exponent, plus, zero) = (flag(scientific.is_some()), flag(format.spec.plus), flag(format.spec.zero));
            let args = vec![value, single, precision, exponent, flag(upper), plus, zero, width, fill, align('>')];
            ("std.formats.formatFloat", Vec::new(), args)
        } else if numeric {
            let shown = Self::mk(
                hir::ExprKind::Interpolate(vec![hir::Segment::Value(self.displayed(value))]),
                Ty::STRING,
                span,
            );
            let (plus, zero) = (flag(format.spec.plus), flag(format.spec.zero));
            ("std.formats.formatNumeric", Vec::new(), vec![shown, precision, plus, zero, width, fill, align('>')])
        } else {
            let text = match ty == Ty::STRING {
                true => value,
                false => {
                    let shown = hir::ExprKind::Interpolate(vec![hir::Segment::Value(self.displayed(value))]);
                    Self::mk(shown, Ty::STRING, span)
                }
            };
            ("std.formats.formatText", Vec::new(), vec![text, precision, width, fill, align('<')])
        };
        let Some(&ModuleName::Fn(function)) = self.names.get(name) else { return Self::error_expr(span) };
        Self::mk(hir::ExprKind::Call(Callee::Fn(function), generics, args), Ty::STRING, span)
    }

    /// `sql.Query`, when the program has `std.sql`.
    pub(super) fn query_type(&self) -> Option<Ty> {
        match self.type_names.get("sql.Query") {
            Some(&TypeName::Nominal(ty)) => Some(ty),
            _ => None,
        }
    }

    /// A string literal where a `sql.Query` is expected: its text is SQL,
    /// each value it interpolates a parameter, a query spliced in, and an
    /// array the list of its elements (standard library 14.37), so a value
    /// never becomes SQL.
    pub(super) fn query_literal(
        &mut self,
        cx: &mut FnCx,
        segments: &[ast::StrSegment],
        query: Ty,
        span: Span,
    ) -> hir::Expr {
        let function = |this: &Self, name: &str| match this.names.get(name) {
            Some(&ModuleName::Fn(id)) => Some(id),
            _ => None,
        };
        let (Some(made), Some(text), Some(nested), Some(bound)) = (
            function(self, "sql.made"),
            function(self, "sql.literalText"),
            function(self, "sql.nested"),
            function(self, "sql.bound"),
        ) else {
            return Self::error_expr(span);
        };
        let piece = self.signatures[text.0 as usize].result;
        let encode = self.trait_names.get("serialization.Encode").copied();
        let mut pieces = Vec::new();
        for segment in segments {
            match segment {
                ast::StrSegment::Text(written) => {
                    let literal = Self::mk(hir::ExprKind::Str(written.clone()), Ty::STRING, span);
                    pieces.push(Self::mk(
                        hir::ExprKind::Call(Callee::Fn(text), Vec::new(), vec![literal]),
                        piece,
                        span,
                    ));
                }
                ast::StrSegment::Expr(e, format) => {
                    if let Some(format) = format {
                        let message = "a value of a query is a parameter, which a format does not change: format it before, or drop the format";
                        self.diags.error("E1118", format.span, message);
                    }
                    let value = self.expr(cx, e, None);
                    if value.ty == query {
                        pieces.push(Self::mk(
                            hir::ExprKind::Call(Callee::Fn(nested), Vec::new(), vec![value]),
                            piece,
                            span,
                        ));
                        continue;
                    }
                    // Bytes are one parameter, not a list of numbers.
                    let bytes = self.types.intern(TyKind::Array(Ty::BYTE));
                    let optional = self.types.intern(TyKind::Option(bytes));
                    let binary = match value.ty {
                        ty if ty == bytes => function(self, "sql.boundBytes"),
                        ty if ty == optional => function(self, "sql.boundOptionalBytes"),
                        _ => None,
                    };
                    if let Some(binary) = binary {
                        pieces.push(Self::mk(
                            hir::ExprKind::Call(Callee::Fn(binary), Vec::new(), vec![value]),
                            piece,
                            span,
                        ));
                        continue;
                    }
                    if !self.types.has_error(value.ty)
                        && let Some(encode) = encode
                        && !self.satisfies(value.ty, encode, &[])
                    {
                        let message = format!(
                            "a value a query interpolates is a parameter, and {} is not one: a parameter is a number, a text, bytes, a time, an option or an array of them; interpolate a field, or its JSON as a text",
                            self.display(value.ty)
                        );
                        self.diags.error("E1105", e.span, message);
                        continue;
                    }
                    let ty = value.ty;
                    pieces.push(Self::mk(hir::ExprKind::Call(Callee::Fn(bound), vec![ty], vec![value]), piece, span));
                }
            }
        }
        let array = self.types.intern(TyKind::Array(piece));
        let list = Self::mk(hir::ExprKind::Array(pieces), array, span);
        Self::mk(hir::ExprKind::Call(Callee::Fn(made), Vec::new(), vec![list]), query, span)
    }

    pub(super) fn string(&mut self, cx: &mut FnCx, segments: &[ast::StrSegment], span: Span) -> hir::Expr {
        self.dollars(cx, span);
        if let [ast::StrSegment::Text(text)] = segments {
            return Self::mk(hir::ExprKind::Str(text.clone()), Ty::STRING, span);
        }
        let mut out = Vec::new();
        for (index, segment) in segments.iter().enumerate() {
            match segment {
                ast::StrSegment::Text(text) => out.push(hir::Segment::Text(text.clone())),
                ast::StrSegment::Expr(e, format) => {
                    // Only a lone name in braces may have meant the braces.
                    let lone = matches!(&e.kind, ast::ExprKind::Path(segments) if segments.len() == 1);
                    let outer = std::mem::replace(&mut self.interpolating, lone);
                    let value = self.expr(cx, e, None);
                    self.interpolating = outer;
                    let after_dollar =
                        index > 0 && matches!(&segments[index - 1], ast::StrSegment::Text(text) if text.ends_with('$'));
                    if after_dollar {
                        self.dollar_before(&value);
                    }
                    if !self.satisfies(value.ty, DISPLAY, &[]) {
                        let mut message = format!("{} does not implement `Display`", self.display(value.ty));
                        if let Some(members) = self.types.members(value.ty).map(<[Ty]>::to_vec) {
                            let lacking: Vec<Ty> =
                                members.into_iter().filter(|&m| !self.satisfies(m, DISPLAY, &[])).collect();
                            let lacking: Vec<String> =
                                lacking.into_iter().map(|m| format!("`{}`", self.types.display(m))).collect();
                            message.push_str(&format!(
                                ": {} does not; `match` on its members to format each one",
                                lacking.join(" and ")
                            ));
                        } else if let TyKind::Handle(Handle::Ref, _) = self.types.kind(value.ty) {
                            message.push_str(": an identity has no text; show what it identifies with `.value`");
                        } else if self.iterator_element(value.ty).is_some() {
                            message.push_str(
                                ": it is an iterator, and `collect()` makes an array of its elements, which shows them",
                            );
                            let end = Span::new(value.span.end, value.span.end);
                            self.diags.error("E1105", value.span, message);
                            self.diags.fix("show `collect()`", false, vec![(end, ".collect()".into())]);
                            out.push(hir::Segment::Value(value));
                            continue;
                        } else if let Some(reason) = self.undisplayed_part(value.ty) {
                            // A record or an enum without the `Display` of
                            // a part: what it is, and how to show it.
                            message.push_str(&format!(": {reason}"));
                            if !reason.ends_with(": Display`")
                                && self.owner(value.ty).is_some_and(|o| o.module == self.module)
                            {
                                let name = self.types.display(value.ty);
                                message.push_str(&format!(
                                    "; write what to show, as `impl Display for {name} {{ fn display(self): String {{ ... }} }}`"
                                ));
                            }
                        } else if matches!(self.types.kind(value.ty), TyKind::Adt(_))
                            && self.owner(value.ty).is_some_and(|o| o.module == self.module)
                        {
                            let name = self.types.display(value.ty);
                            message.push_str(&format!(
                                ": add `impl Display for {name} {{ fn display(self): String {{ ... }} }}`"
                            ));
                        } else if matches!(self.types.kind(value.ty), TyKind::Adt(_)) {
                            // Another module's: only that module may implement it.
                            message.push_str(": another module declares it, so write what to show of it, its fields or a `match` on it");
                        }
                        self.diags.error("E1105", value.span, message);
                        out.push(hir::Segment::Value(value));
                        continue;
                    }
                    let value = match format {
                        Some(format) => self.formatted(value, format),
                        None => self.displayed(value),
                    };
                    out.push(hir::Segment::Value(value));
                }
            }
        }
        Self::mk(hir::ExprKind::Interpolate(out), Ty::STRING, span)
    }

    pub(super) fn path(
        &mut self,
        cx: &mut FnCx,
        segments: &[ast::Ident],
        expected: Option<Ty>,
        span: Span,
    ) -> hir::Expr {
        let first = &segments[0];
        let captured = match self.lookup(cx, &first.name) {
            Some(_) => None,
            None => self.capture(cx, &first.name, first.span),
        };
        if let Some(mut value) = captured {
            self.index_local(cx, first);
            for segment in &segments[1..] {
                self.index_expr(value.span, value.ty);
                let span = value.span.to(segment.span);
                value = self.field_access(value, FieldRef::Name(&segment.name), segment.span, span);
            }
            self.check_lent_read(cx, &value, value.span);
            return value;
        }
        if let Some(local) = self.lookup(cx, &first.name) {
            self.index_local(cx, first);
            cx.reads.insert(local);
            let ty = cx.locals[local.0 as usize].ty;
            let mut value = Self::mk(hir::ExprKind::Local(local), ty, first.span);
            for segment in &segments[1..] {
                self.index_expr(value.span, value.ty);
                let span = value.span.to(segment.span);
                value = self.field_access(value, FieldRef::Name(&segment.name), segment.span, span);
            }
            self.check_lent_read(cx, &value, value.span);
            return value;
        }
        // In a template, a name that is no binding is a field of its data,
        // before a function or a constant (standard library 14.31).
        if let Some(field) = self.template_field(cx, &first.name) {
            let mut written = vec![
                ast::Ident { name: "self".into(), span: first.span },
                ast::Ident { name: field, span: first.span },
            ];
            written.extend(segments[1..].iter().cloned());
            return self.path(cx, &written, expected, span);
        }
        // `Type.Name`: a constant of the type (6.5).
        if let [owner, name, rest @ ..] = segments
            && self.lookup(cx, &owner.name).is_none()
            && let Some(&ModuleName::Const(id)) = self.names.get(&format!("{}.{}", owner.name, name.name))
        {
            self.index_refer(owner, crate::index::Key::Type(owner.name.clone()));
            self.index_refer(name, crate::index::Key::Value(format!("{}.{}", owner.name, name.name)));
            let decl = self.consts[id].decl;
            if decl.module != self.module && !decl.public {
                let message =
                    format!("`{}.{}` is private to its module; declare it `pub` to use it here", owner.name, name.name);
                self.diags.error("E1501", name.span, message);
            }
            let mut value = self.const_value(id, name.span);
            for segment in rest {
                let span = value.span.to(segment.span);
                value = self.field_access(value, FieldRef::Name(&segment.name), segment.span, span);
            }
            return value;
        }
        // `io.IoLimits.Default`: a constant of a type of a module's
        // companion, which is the module's own.
        if let [module, owner, name, rest @ ..] = segments
            && self.lookup(cx, &module.name).is_none()
            && let Some(&ModuleName::Module(hosted)) = self.names.get(&module.name)
            && let Some(id) = Self::companions(hosted).iter().find_map(|companion| {
                match self.names.get(&format!("std.{companion}.{}.{}", owner.name, name.name)) {
                    Some(&ModuleName::Const(id)) if self.consts[id].decl.public => Some(id),
                    _ => None,
                }
            })
        {
            let mut value = self.const_value(id, name.span);
            for segment in rest {
                let span = value.span.to(segment.span);
                value = self.field_access(value, FieldRef::Name(&segment.name), segment.span, span);
            }
            return value;
        }
        // `time.Duration.Zero`, the duration of no time.
        if let [module, ty, constant] = segments
            && (ty.name.as_str(), constant.name.as_str()) == ("Duration", "Zero")
            && matches!(self.names.get(&module.name), Some(ModuleName::Module(StdModule::Time)))
            && let Some(duration) = self.duration
        {
            return Self::mk(hir::ExprKind::Int(0), duration, span);
        }
        // The constants of the intrinsic numeric types: `Int.Max`, `Float.Pi`.
        if let [type_name, constant] = segments
            && matches!(self.names.get(&type_name.name), None | Some(ModuleName::Fn(_)))
            && let Some(ty) = self.intrinsic_owner(&type_name.name)
        {
            if let Some(kind) = self.intrinsic_constant(ty, &constant.name) {
                let ty = if matches!(kind, hir::ExprKind::Int(_)) && constant.name == "Bits" { Ty::INT } else { ty };
                return Self::mk(kind, ty, span);
            }
            if let Some(written) = renamed_constant(&constant.name)
                && self.intrinsic_constant(ty, written).is_some()
            {
                return self.renamed_constant(type_name, constant, written, span);
            }
        }
        // `T.Min`, `T.Max` and `T.Bits` of a `T: Integer` (18.10).
        if let [type_name, constant] = segments
            && self.lookup(cx, &type_name.name).is_none()
            && let Some(ty) = self.type_named(&type_name.name)
            && self.bound_by(ty, self.integer)
        {
            use crate::numbers::NumOp;
            let constant_of = |op: NumOp| Callee::Std(StdFn::Number(op));
            let least = Self::mk(hir::ExprKind::Call(constant_of(NumOp::Least), Vec::new(), Vec::new()), ty, span);
            match constant.name.as_str() {
                "Min" => return least,
                "Max" => {
                    return Self::mk(
                        hir::ExprKind::Call(constant_of(NumOp::Greatest), Vec::new(), Vec::new()),
                        ty,
                        span,
                    );
                }
                "Bits" => {
                    return Self::mk(
                        hir::ExprKind::Call(constant_of(NumOp::Width), Vec::new(), vec![least]),
                        Ty::INT,
                        span,
                    );
                }
                "min" | "max" | "bits" => {
                    let written = renamed_constant(&constant.name).unwrap_or_default();
                    return self.renamed_constant(type_name, constant, written, span);
                }
                _ => {}
            }
        }
        // `Context.field`: its value where the code runs (11.16).
        if let [name, field, rest @ ..] = segments
            && !self.context_function(segments)
            && let Some((ty, context)) = self.context_named(std::slice::from_ref(name))
        {
            let reference = self.types.handle(Handle::Ref, ty);
            // For an editor: the `with` that gave the field its value here.
            if let Some(at) =
                self.record_fields(ty, field.span).and_then(|f| f.iter().position(|(n, _)| *n == field.name))
            {
                let sets =
                    |&&(c, ref fields, _): &&(u32, Vec<u32>, Span)| c == context && fields.contains(&(at as u32));
                let set = cx.withs.iter().rev().find(sets).map(|w| w.2);
                if let Some(index) = self.index.as_mut() {
                    index.contexts.push((field.span, set));
                }
                if let Some(reads) = self.initial_reads.as_mut() {
                    reads.push((context, at as u32));
                }
            }
            let mut value = Self::mk(hir::ExprKind::ContextRead(context, reference), ty, name.span);
            for segment in std::iter::once(field).chain(rest) {
                let span = value.span.to(segment.span);
                value = self.field_access(value, FieldRef::Name(&segment.name), segment.span, span);
            }
            return value;
        }
        // `Type.operation` as a value: an associated operation (11.7), of a
        // record, an enum or a newtype.
        if let [type_name, operation] = segments
            && matches!(self.names.get(&type_name.name), None | Some(ModuleName::Fn(_) | ModuleName::Newtype(_)))
            && let Some(owner) = self.type_named(&type_name.name)
            && let Some(&id) = self.methods.get(&(owner, operation.name.clone()))
        {
            self.index_refer(type_name, crate::index::Key::Type(type_name.name.clone()));
            self.index_refer(operation, crate::index::Key::Fn(id.0));
            self.check_method_visible(id, operation.span);
            return self.fn_value(id, Vec::new(), expected, span);
        }
        if let Some(resolved) = self.variant_path(segments) {
            let Some((ty, variant)) = resolved else { return Self::error_expr(span) };
            if let Payload::Unit = self.payload(ty, variant) {
                let ty = match self.generic_inference(ty, expected) {
                    Some(inference) => self.finish_inference(&inference, ty, span),
                    None => ty,
                };
                return Self::mk(hir::ExprKind::Variant(variant, Vec::new()), ty, span);
            }
            let message = format!("`{}` needs a payload", Self::path_text(segments));
            self.diags.error("E1102", span, message);
            return Self::error_expr(span);
        }
        match self.names.get(&first.name) {
            Some(&ModuleName::Fn(id)) if Some(id) == self.main_fn() => self.main_called(span),
            Some(&ModuleName::Fn(id)) if segments.len() == 1 => {
                self.index_refer(first, crate::index::Key::Fn(id.0));
                self.fn_value(id, Vec::new(), expected, span)
            }
            Some(&ModuleName::Const(id)) => {
                self.index_refer(first, crate::index::Key::Value(first.name.clone()));
                let mut value = self.const_value(id, first.span);
                for segment in &segments[1..] {
                    let span = value.span.to(segment.span);
                    value = self.field_access(value, FieldRef::Name(&segment.name), segment.span, span);
                }
                value
            }
            Some(&ModuleName::Extern(id)) if segments.len() == 1 => {
                let declared = &self.externs[id as usize];
                let (params, result, variadic) = (declared.params.clone(), declared.result, declared.variadic);
                let ty = self.types.intern(TyKind::CFn(params, result, variadic));
                Self::mk(hir::ExprKind::ExternFn(id), ty, span)
            }
            Some(ModuleName::Extern(_)) => {
                self.diags.error("E1102", span, "a function has no fields");
                Self::error_expr(span)
            }
            Some(ModuleName::Fn(_)) => {
                self.diags.error("E1102", span, "a function has no fields");
                Self::error_expr(span)
            }
            Some(ModuleName::Newtype(_)) => {
                let message = format!("`{}` constructs a value: write `{}(value)`", first.name, first.name);
                self.diags.error("E1102", span, message);
                Self::error_expr(span)
            }
            Some(ModuleName::Module(_)) => {
                let (code, message) = match segments {
                    [module] => ("E1102", format!("`{}` is a module, not a value", module.name)),
                    [module, member] => ("E1001", format!("module `{}` has no value `{}`", module.name, member.name)),
                    [module, member, ..] => {
                        ("E1001", format!("module `{}` has no type `{}`", module.name, member.name))
                    }
                    [] => unreachable!("a path has a segment"),
                };
                self.diags.error(code, span, message);
                Self::error_expr(span)
            }
            None => {
                self.unknown_path(cx, segments, span);
                Self::error_expr(span)
            }
        }
    }

    /// W1022: another language's interpolation in a literal, which Tondo
    /// writes as it is: `$name` with `name` a binding here. Not `${name}`,
    /// which in Tondo is a dollar and the value, as a price is written.
    /// Text between the literal's braces is code, and the standard
    /// library's literals are its own.
    fn dollars(&mut self, cx: &FnCx, span: Span) {
        let file = self.sources.file_of(span.start);
        if file.logical.starts_with('<') {
            return;
        }
        // Parentheses around it are in its span, with what comments say there.
        let span = match self.sources.slice(span).starts_with('(') {
            true => {
                let tokens = crate::lexer::lex(file, Some(span), &mut Diagnostics::default());
                let literal = tokens.iter().find(|token| matches!(token.tok, crate::lexer::Tok::Str(_)));
                literal.map_or(span, |literal| literal.span)
            }
            false => span,
        };
        let raw = self.sources.slice(span).to_string();
        let bytes = raw.as_bytes();
        let (mut depth, mut at) = (0usize, 0usize);
        let mut found = Vec::new();
        while at < bytes.len() {
            match bytes[at] {
                b'{' if depth == 0 && bytes.get(at + 1) == Some(&b'{') => at += 1,
                b'}' if depth == 0 && bytes.get(at + 1) == Some(&b'}') => at += 1,
                b'{' => depth += 1,
                b'}' => depth = depth.saturating_sub(1),
                b'$' if depth == 0 => {
                    let name: String = raw[at + 1..].chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
                    let starts = name.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_');
                    if starts && self.lookup(cx, &name).is_some() {
                        found.push((at, 1 + name.len(), format!("{{{name}}}")));
                    }
                }
                _ => {}
            }
            at += 1;
        }
        for (offset, length, written) in found {
            let start = span.start + offset as u32;
            let at = Span::new(start, start + length as u32);
            let message =
                format!("`{}` is written as it is: Tondo interpolates `{written}`", &raw[offset..offset + length]);
            self.diags.warning("W1022", at, message);
            self.diags.fix(format!("write `{written}`"), false, vec![(at, written)]);
        }
    }

    /// W1022: `${value}` of a value that is not a number, which another
    /// language interpolates and Tondo writes with a dollar before it: a
    /// price is a number, and stays silent.
    fn dollar_before(&mut self, value: &hir::Expr) {
        let number = matches!(
            self.types.kind(self.types.repr(value.ty)),
            TyKind::Int(_) | TyKind::Float(_) | TyKind::Byte | TyKind::Error
        );
        let file = self.sources.file_of(value.span.start);
        if number || file.logical.starts_with('<') {
            return;
        }
        let before = &file.text[..(value.span.start - file.base) as usize];
        let Some(open) = before.trim_end().strip_suffix('{') else { return };
        let Some(dollar) = open.strip_suffix('$').map(str::len) else { return };
        let after = &file.text[(value.span.end - file.base) as usize..];
        let Some(close) = after.find('}') else { return };
        let start = file.base + dollar as u32;
        let at = Span::new(start, value.span.end + close as u32 + 1);
        let written = self.sources.slice(at).to_string();
        let message = format!(
            "`{written}` writes a `$` and then the {}: Tondo interpolates `{}`; keep the `$` only if it is meant",
            self.display(value.ty),
            &written[1..]
        );
        self.diags.warning("W1022", at, message);
        self.diags.fix("take the `$` away", false, vec![(Span::new(start, start + 1), String::new())]);
    }

    /// `Int.max` for `Int.Max`: a number's constant by the name it had,
    /// before constants of every kind were written in PascalCase.
    fn renamed_constant(&mut self, owner: &ast::Ident, constant: &ast::Ident, written: &str, span: Span) -> hir::Expr {
        let message = format!(
            "`{0}.{1}` is written `{0}.{written}`: a type's constants are written in PascalCase, as every constant is",
            owner.name, constant.name
        );
        self.diags.error("E1001", constant.span, message);
        self.diags.fix(format!("write `{written}`"), true, vec![(constant.span, written.to_string())]);
        Self::error_expr(span)
    }

    /// The types that have a constant named `name`, `Color` of
    /// `const Color.Default`.
    fn constant_owners(&self, name: &str) -> Vec<String> {
        let mut owners: Vec<String> = self
            .names
            .iter()
            .filter(|(_, value)| matches!(value, ModuleName::Const(_)))
            .filter_map(|(key, _)| key.strip_suffix(name)?.strip_suffix('.').map(str::to_string))
            .filter(|owner| self.type_names.contains_key(owner))
            .collect();
        owners.sort();
        owners
    }

    /// Reports a path whose first name is unknown as a value: a method
    /// called on its type, as `Array.repeat(...)`, or an unknown name.
    pub(super) fn unknown_path(&mut self, cx: &FnCx, segments: &[ast::Ident], span: Span) {
        let first = &segments[0];
        if segments.len() > 1 && (self.intrinsic_owner(&first.name).is_some() || self.type_named(&first.name).is_some())
        {
            let (owner, member) = (&first.name, &segments[1].name);
            let message = format!(
                "`{owner}` has no function `{member}`; if `{member}` is a method, call it on a value: `value.{member}(...)`"
            );
            self.diags.error("E1001", span, message);
        } else {
            self.unknown_name(cx, &first.name, first.span);
        }
    }

    /// Offers to write the name the last diagnostic says the program may
    /// have meant, in place of `span`.
    pub(super) fn offer_meant(&mut self, span: Span) {
        let Some(last) = self.diags.list.last() else { return };
        let Some(near) = last.message.split("did you mean `").nth(1).and_then(|rest| rest.split('`').next()) else {
            return;
        };
        let near = near.to_string();
        self.diags.fix(format!("write `{near}`"), false, vec![(span, near)]);
    }

    /// The one enum of the module's names that has a variant `name`.
    fn enum_of_variant(&self, name: &str) -> Option<String> {
        let mut owners = self.type_names.iter().filter_map(|(owner, found)| match found {
            TypeName::Nominal(ty) => match self.types.kind(*ty) {
                TyKind::Adt(id) => match &self.types.adt(*id).kind {
                    AdtKind::Enum(variants) if variants.iter().any(|v| v.name == name) => Some(owner.clone()),
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        });
        let owner = owners.next()?;
        owners.next().is_none().then_some(owner)
    }

    /// Reports an unknown type.
    pub(super) fn report_unknown_type(&mut self, name: &str, span: Span) {
        if self.declared_by_root("type", name, span) {
            return;
        }
        // A type of a module the file does not import, `time.Duration`.
        let module = name.split_once('.').and_then(|(module, _)| Some((module, self.unimported(module, span)?)));
        let Some((module, import)) = module else {
            self.diags.error("E1001", span, unknown_type(name));
            return;
        };
        let message = format!("unknown type `{name}`; {}", self.import_hint(module, &import, span));
        self.diags.error("E1001", span, message);
        self.fix_import(module, &import, span);
    }

    /// What to import for `name`, written at `at`, to be a module in its file,
    /// which has no such import: the package's own module so called, the
    /// standard one, or what another file of the package imports by that name,
    /// `std.time as clock`, if it has what `name.` goes on with. So it must
    /// too where the file binds `name`, as that may be what is meant.
    pub(super) fn unimported(&self, name: &str, at: Span) -> Option<String> {
        let file = self.sources.file_of(at.start);
        let member = Self::member_after(name, at, file);
        self.module_called(name, member, file).filter(|import| {
            let path = import.split(' ').next().unwrap_or(import);
            !self.links.taken(file, name) || member.is_some() && self.has(path, member)
        })
    }

    /// What follows `name` and a dot in its file, which it is written in at
    /// `at`.
    fn member_after<'f>(name: &str, at: Span, file: &'f crate::source::SourceFile) -> Option<&'f str> {
        let after = file.text[(at.start - file.base) as usize..].strip_prefix(name)?.strip_prefix('.')?;
        after.split(|c: char| !(c.is_alphanumeric() || c == '_')).next()
    }

    /// The other modules of the file's package that `name`, written at `at`,
    /// may be as well as `import`: which one is meant, only who writes it
    /// knows.
    fn alike(&self, name: &str, import: &str, at: Span) -> Vec<String> {
        let file = self.sources.file_of(at.start);
        let member = Self::member_after(name, at, file);
        let package = file.module.split('.').next();
        let own = |path: &str| path.split('.').next() == package && path.rsplit('.').next() == Some(name);
        let others = self.module_paths.iter().map(|p| p.join(".")).filter(|path| own(path) && *path != file.module);
        let others = others.filter(|path| path != import && own(import) && self.declares(path, member));
        others.filter(|path| matches!(self.links.import_of(file, path), Some((_, Reach::Import)))).collect()
    }

    /// Whether the module `path`, of the program or the library, declares
    /// `member`.
    fn has(&self, path: &str, member: Option<&str>) -> bool {
        let declared = member.zip(crate::api::standard(path));
        match declared {
            Some((member, module)) => crate::api::declared(&module, member).is_some(),
            None => self.declares(path, member),
        }
    }

    fn module_called(&self, name: &str, member: Option<&str>, file: &crate::source::SourceFile) -> Option<String> {
        let package = |module: &str| module.split('.').next().map(str::to_string);
        // The modules it may import and would call so, its package's first.
        let mut called: Vec<(bool, String, String)> = Vec::new();
        for path in self.module_paths.iter().map(|p| p.join(".")).filter(|path| *path != file.module) {
            match self.links.import_of(file, &path) {
                Some((import, Reach::Import)) if import.rsplit('.').next() == Some(name) => {
                    called.push((package(&path) != package(&file.module), import, path));
                }
                _ => {}
            }
        }
        // Of its package, one which has what follows first, or else a
        // dependency it calls so itself.
        let its = || called.iter().filter(|(other, ..)| !other);
        let own = its().find(|(_, _, path)| self.declares(path, member)).or(its().next());
        let own = own.or(called.iter().find(|(_, import, _)| import == name));
        let standard = Some(format!("std.{name}")).filter(|path| crate::api::standard_modules().contains(path));
        let declares = |path: &str| {
            let declared = member.zip(crate::api::standard(path));
            declared.is_some_and(|(member, module)| crate::api::declared(&module, member).is_some())
        };
        // Of that and the standard one, the one which has what follows.
        if let Some((_, import, path)) = own
            && !(standard.as_deref().is_some_and(declares) && !self.declares(path, member))
        {
            return Some(import.clone());
        }
        if let Some(standard) = standard {
            let known = file.imports(&standard) && file.imported_as(&standard) == name;
            return (!known).then_some(standard);
        }
        if let Some((_, other, _)) = called.first() {
            return Some(other.clone());
        }
        member?;
        let own = |f: &&crate::source::SourceFile| package(&f.module) == package(&file.module);
        let path = crate::api::standard_modules()
            .into_iter()
            .find(|path| self.sources.files().filter(own).any(|f| f.imports(path) && f.imported_as(path) == name))?;
        declares(&path).then(|| format!("{path} as {name}"))
    }

    /// Whether a module of the program declares `member`.
    fn declares(&self, path: &str, member: Option<&str>) -> bool {
        let paths = [Some(path), path.split_once('.').map(|(_, path)| path)];
        member.is_none_or(|member| {
            paths.into_iter().flatten().map(|path| format!("{path}.{member}")).any(|key| {
                self.names.contains_key(&key)
                    || self.type_names.contains_key(&key)
                    || self.trait_names.contains_key(&key)
            })
        })
    }

    /// What `name`, written at `at`, has to be for the module `import` where
    /// its file gives `name` to something else, and what to import for that.
    fn called_elsewhere(&self, name: &str, import: &str, at: Span) -> Option<(String, Vec<String>)> {
        let file = self.sources.file_of(at.start);
        let mut lacking = Vec::new();
        self.links.taken(file, name).then(|| {
            let path = import.split(' ').next().unwrap_or(import);
            (self.links.called(file, path, &mut lacking), lacking)
        })
    }

    fn import_hint(&self, name: &str, import: &str, at: Span) -> String {
        let alike = self.alike(name, import, at);
        if !alike.is_empty() {
            format!(
                "the module `{import}` is called so, and `{}` too: import the one you mean, as `import {import}`",
                alike.join("` and `")
            )
        } else if let Some((written, lacking)) = self.called_elsewhere(name, import, at) {
            let after = super::needs::after_imports(&lacking);
            format!("for the module, write `{written}`{after}, as `{name}` is something else in this file")
        } else if import.contains(' ') {
            format!("another file imports `{name}`, for itself alone: add `import {import}` at the top of this one")
        } else if import.starts_with("std.") {
            format!("`{name}` is a standard module: add `import {import}` at the top of the file")
        } else {
            format!("`{name}` is the module `{import}`: add `import {import}` at the top of the file")
        }
    }

    /// The repair of `name`, written at `at`, which is the module `import`
    /// says to import; or one for each that it may be, for the author to
    /// choose.
    pub(super) fn fix_import(&mut self, name: &str, import: &str, at: Span) {
        let alike = self.alike(name, import, at);
        let safe = alike.is_empty();
        for import in std::iter::once(import).chain(alike.iter().map(String::as_str)) {
            if let Some((written, lacking)) = self.called_elsewhere(name, import, at) {
                let mut edits = self.importing(&lacking, at);
                edits.push((Span::new(at.start, at.start + name.len() as u32), written.clone()));
                self.diags.fix(format!("write `{written}`"), safe, edits);
            } else {
                let place = self.import_place(at, import);
                let import = format!("import {import}");
                self.diags.fix(format!("add `{import}`"), safe, vec![(place, format!("{import}\n"))]);
            }
        }
    }

    /// Reports a name of the program's root module that another module writes
    /// alone, as only the root's own code may (7.11), with the way to reach
    /// it. False for any other name, and for a module of a package that knows
    /// nothing of the root's.
    pub(super) fn declared_by_root(&mut self, what: &str, name: &str, span: Span) -> bool {
        if !(self.names.hidden(name) || self.type_names.hidden(name) || self.trait_names.hidden(name)) {
            return false;
        }
        // `Item(1)` of a type of the module's own that has no such function.
        let own = &self.module_paths[self.module as usize];
        if [own.join("."), own[1..].join(".")].iter().any(|own| self.type_names.contains_key(&format!("{own}.{name}")))
        {
            return false;
        }
        let root = self.module_paths[0].join(".");
        let Some((path, reach)) = self.links.import_of(self.sources.file_of(span.start), &root) else { return false };
        let (written, lacking) = self
            .written_at(&crate::modules::placed(&root, name), span)
            .unwrap_or_else(|| (format!("{}.{name}", self.imported_as(span, &path)), Vec::new()));
        let private = self.root.private.get(name).copied();
        let mut hint = format!("`{name}` is declared by `{path}`: ");
        hint += &match reach {
            Reach::Import => format!(
                "write `{written}`{}{}",
                super::needs::after_imports(&lacking),
                if private.is_none() { "" } else { ", and declare it `pub` there" }
            ),
            Reach::Cycle => format!(
                "this module cannot import `{path}`, which uses it, so move `{name}` to a module that both import, or take it as a parameter"
            ),
            Reach::Script => format!(
                "this module cannot import `{path}`, which is a script, so move `{name}` to a module that both import, or take it as a parameter"
            ),
        };
        self.diags.error("E1001", span, format!("unknown {what} `{name}`; {hint}"));
        if reach == Reach::Import {
            let mut edits = self.importing(&lacking, span);
            edits.push((span, written.clone()));
            if let Some(start) = private {
                edits.push((Span::new(start.start, start.start), "pub ".to_string()));
            }
            self.diags.fix(format!("write `{written}`"), private.is_none(), edits);
        }
        true
    }

    /// Reports `E1001`, pointing habits from other languages at the canonical form.
    pub(super) fn unknown_name(&mut self, cx: &FnCx, name: &str, span: Span) {
        if self.declared_by_root("name", name, span) {
            return;
        }
        let here = self.sources.file_of(span.start).module.clone();
        let unimported = self.unimported(name, span);
        // A binding of the file, called as a module that it is not.
        let file = self.sources.file_of(span.start);
        let hidden = (unimported.is_none() && self.links.taken(file, name))
            .then(|| self.module_called(name, None, file))
            .flatten();
        // What the file writes for it, when the hint says so, and its imports.
        let mut read = None;
        let hint = match name {
            "Some" | "Ok" | "Err" => format!("Tondo writes `{}(...)`", name.to_lowercase()),
            "None" | "null" | "nil" | "undefined" | "NULL" | "nullptr" | "Nothing" => {
                "Tondo writes `none`, the `T?` without a value".into()
            }
            "True" | "TRUE" => "Tondo writes `true`".into(),
            "False" | "FALSE" => "Tondo writes `false`".into(),
            "println" | "print" | "printf" | "puts" | "echo" | "printLn" | "log" => {
                "`console.println(text)` writes a line, after `import std.console`".into()
            }
            "range" => "a range is `0..10`, or `0..=10` with its end".into(),
            "fmt" | "Console" => "`console.println(\"total {x}\")` writes a line, after `import std.console`".into(),
            "strings" => {
                "a `String`'s functions are its methods, as `text.toUpper()`: `tondo api String` lists them".into()
            }
            "strconv" | "parseInt" | "parseFloat" | "atoi" => {
                "`Int.parse(text)` and `Float.parse(text)` read a number, and `\"{n}\"` writes one".into()
            }
            "errors" => "an error is a value: a function whose result is `T ! E` gives it with `fail error`".into(),
            "append" => "`values.push(value)` adds to a `var` array".into(),
            "delete" => "`map.remove(key)` takes an entry out".into(),
            "make" => "`[]`, `[:]` and `channel[T](size)` make an array, a map and a channel".into(),
            "sorted" => "`values.sorted()` gives them in order".into(),
            "sum" => "`values.sum()` adds them".into(),
            "max" | "min" => format!("`values.{name}()` gives one of an array, a `T?`, and `a.{name}(b)` one of two"),
            "enumerate" => {
                "`values.enumerate()` gives each with its index: `for (index, value) in values.enumerate()`".into()
            }
            "zip" => "`a.zip(b)` pairs their elements".into(),
            "pass" => "a block can be empty, `{}`: Tondo needs no `pass`".into(),
            "listOf" | "mutableListOf" | "arrayListOf" | "arrayOf" | "emptyList" => {
                "an array is `[1, 2]`, and one that changes is a `var`: `var values: Array[Int] = []`".into()
            }
            "mapOf" | "mutableMapOf" | "hashMapOf" | "emptyMap" => {
                "a map is `[\"a\": 1]`, and an empty one `[:]`".into()
            }
            "setOf" | "mutableSetOf" | "hashSetOf" | "emptySet" => {
                "a set is `Set[1, 2]`, and an empty one `Set[T]()`".into()
            }
            "JSON" => {
                "`json.encode(value)?` writes JSON and `json.decode[T](text)` reads it, after `import std.json`".into()
            }
            "Math" => {
                "a number has its functions as methods, as `x.floor()` and `x.abs()`, and `std.math` the rest".into()
            }
            "len" | "length" | "size" | "count" | "sizeof" | "strlen" => "use `value.length()`".into(),
            "self" => "a method takes `self` as its first parameter: `fn Type.name(self)`".into(),
            "this" => "a method's receiver is `self`, its first parameter: `fn Type.name(self)`".into(),
            "await" => {
                "there is no `await`: call the function, which waits, or `spawn f()` and later `wait()` its `Join`"
                    .into()
            }
            "HashMap" | "Dictionary" | "dict" | "Dict" | "TreeMap" | "BTreeMap" => {
                "a map is `Map[K, V]`: `[:]` is an empty one, `[\"a\": 1]` one with an entry".into()
            }
            "Vec" | "List" | "ArrayList" | "vector" | "Vector" | "list" => {
                "an array is `Array[T]`: `[]` is an empty one, `[1, 2]` one with elements".into()
            }
            "HashSet" | "TreeSet" | "BTreeSet" => "a set is `Set[T]`, as in `Set[1, 2]`".into(),
            "str" | "toString" | "string" => "interpolate the value: `\"{value}\"`".into(),
            "int" | "float" => format!(
                "a conversion is a call of the type: `{0}(value)`, and `{0}.parse(text)` reads one from a text",
                capitalized(name)
            ),
            "assert_eq" | "assertEquals" | "assertEqual" | "expect" => {
                "`assert(actual == expected)` shows both sides when it fails".into()
            }
            "sleep" => "`time.sleep(time.milliseconds(10))` waits, after `import std.time`".into(),
            "exit" => "`process.exit(code)` ends the program, after `import std.process`".into(),
            "recover" | "catch_unwind" | "rescue" => {
                "`recover { ... }` stops a panic of its block: `ok` with its value, or `err(p)` with the `Panic`".into()
            }
            _ if let Some(module) = &hidden => {
                let dotted = file.text[(span.start - file.base) as usize..]
                    .strip_prefix(name)
                    .is_some_and(|after| after.starts_with('.'));
                let module = match dotted && !file.imports(module) {
                    true => format!("; for the module `{module}`, import it `as` another name"),
                    false => String::new(),
                };
                format!("the `{name}` that this file has is not visible here{module}")
            }
            _ if let Some(import) = &unimported => self.import_hint(name, import, span),
            _ if let Some(found) = self.elsewhere.iter().find(|e| e.name == name && e.module == here) => {
                let target = crate::driver::target();
                // The suffix of a file for this target, as precise as the
                // file that has it.
                let (systems, archs) = crate::project::suffixes(std::path::Path::new(&found.file));
                let (shown, suffix) = match (systems.is_some(), archs.is_some()) {
                    (true, true) => (target.shown(), format!("{}_{}", target.system.name(), target.arch.name())),
                    (false, true) => (target.arch.name().to_string(), target.arch.name().to_string()),
                    _ => (target.system.shown().to_string(), target.system.name().to_string()),
                };
                format!(
                    "`{name}` is in `{}`, for {}: write it for {shown} too, in a file `*_{suffix}.to` or a common one, as `{}`",
                    found.file, found.systems, found.head
                )
            }
            // A variant written alone where its enum is not known.
            _ if let Some(owner) = self.enum_of_variant(name) => {
                read = self.known_at(&owner, span);
                let written = read.as_ref().map_or(&owner, |(written, _)| written);
                format!("`{name}` is a variant of `{owner}`: write `{written}.{name}`")
            }
            // A type's constant written alone, as a variant or a module's
            // constant is.
            _ if let Some(owners) = Some(self.constant_owners(name)).filter(|owners| !owners.is_empty()) => {
                match owners.as_slice() {
                    [owner] => {
                        read = self.known_at(owner, span);
                        let written = read.as_ref().map_or(owner, |(written, _)| written);
                        format!("`{name}` is a constant of `{owner}`, read through it: write `{written}.{name}`")
                    }
                    _ => {
                        let written: Vec<String> = owners.iter().map(|owner| format!("`{owner}.{name}`")).collect();
                        format!("a type's constant is read through it: {}", written.join(", "))
                    }
                }
            }
            _ if self.script_bindings.iter().any(|bound| bound == name) => match self.scripting {
                true => format!("the script declares `{name}` further down: a binding is seen from its `let` on"),
                false => format!(
                    "`{name}` is a binding of the script, which its functions do not see: pass it to the function as a parameter"
                ),
            },
            _ if self.interpolating => format!(
                "inside a string, `{{{name}}}` interpolates it: write `{{{{{name}}}}}` for the braces themselves"
            ),
            _ if let Some((data, fields)) = self.template_data(cx) => {
                let near =
                    closest(name, fields.iter().copied()).map(|n| format!("did you mean `{n}`? ")).unwrap_or_default();
                let fields: Vec<String> = fields.iter().map(|f| format!("`{f}`")).collect();
                match fields.is_empty() {
                    true => format!("it is no binding, and the template's data, {}, has no fields", self.display(data)),
                    false => format!(
                        "{near}it is no binding, nor a field of the template's data, {}, whose fields are {}",
                        self.display(data),
                        fields.join(", ")
                    ),
                }
            }
            // A declaration of a standard module, written without it.
            _ if !crate::api::declaring(name).is_empty() => {
                let owners = self.declaring(span, name);
                let first = &owners[0];
                let shown = format!("{}.{name}", first.strip_prefix("std.").unwrap_or(first));
                let (written, lacking) = self.known_at(&shown, span).unwrap_or((shown, Vec::new()));
                // Java's `System.out.println`.
                let java = match name {
                    "System" => "; Java's `System.out.println(text)` is `console.println(text)`",
                    _ => "",
                };
                let found = match owners.len() {
                    1 => {
                        let after = super::needs::after_imports(&lacking);
                        format!("`{name}` is declared by `{first}`: write `{written}`{after}")
                    }
                    count => {
                        let shown: Vec<String> = owners.iter().take(3).map(|o| format!("`{o}`")).collect();
                        let more = if count > 3 { format!(" and {} more", count - 3) } else { String::new() };
                        format!(
                            "`{name}` is declared by {}{more}: write it with its module, as `{written}`",
                            shown.join(", ")
                        )
                    }
                };
                format!("{found}{java}")
            }
            _ => {
                // The bindings in sight and the module's names, as it writes them.
                let seen =
                    |key: &&String| crate::modules::marked(key).is_none_or(|(_, path)| self.imported(span, path));
                let own = &self.module_paths[self.module as usize];
                let own = [format!("{}.", own.join(".")), format!("{}.", own[1..].join("."))];
                let bare = |key: &String| {
                    let key = crate::modules::shown(key);
                    let key = own.iter().find_map(|own| key.strip_prefix(own.as_str())).unwrap_or(&key).to_string();
                    (!key.contains('.')).then_some(key)
                };
                let shown = self.names.keys().filter(seen).filter_map(bare).collect::<Vec<_>>();
                let mut names: Vec<&str> = shown.iter().map(String::as_str).collect();
                let mut scope = Some(cx);
                while let Some(found) = scope {
                    names.extend(found.scopes.names());
                    scope = found.parent.as_deref();
                }
                match closest(name, names) {
                    Some(near) => format!("did you mean `{near}`?"),
                    None => String::new(),
                }
            }
        };
        let message = match hint.is_empty() {
            true => format!("unknown name `{name}`"),
            false => format!("unknown name `{name}`; {hint}"),
        };
        self.diags.error("E1001", span, message);
        let replacement = match name {
            "Some" | "Ok" | "Err" => Some((true, name.to_lowercase())),
            "None" | "null" | "nil" | "undefined" | "NULL" | "nullptr" | "Nothing" => Some((false, "none".into())),
            "True" | "TRUE" => Some((true, "true".into())),
            "False" | "FALSE" => Some((true, "false".into())),
            "this" => Some((false, "self".into())),
            _ if let Some((owner, _)) = &read => Some((true, format!("{owner}.{name}"))),
            _ => hint
                .strip_prefix("did you mean `")
                .and_then(|h| h.strip_suffix("`?"))
                .map(|near| (false, near.to_string())),
        };
        let owners = if hidden.is_some() { Vec::new() } else { self.declaring(span, name) };
        // A module of that name comes first, as in the hint: `json.encode`
        // wants `std.json` even where `cli.json` is a function.
        if let Some((safe, replacement)) = replacement {
            let mut edits = self.importing(&read.unwrap_or_default().1, span);
            edits.push((span, replacement.clone()));
            self.diags.fix(format!("write `{replacement}`"), safe, edits);
        } else if let Some(import) = unimported {
            self.fix_import(name, &import, span);
        } else if !owners.is_empty() {
            // Each module that declares it, with its import when the file
            // lacks it; the one meaning there is when only one does.
            for owner in owners.iter().take(6) {
                let shown = format!("{}.{name}", owner.strip_prefix("std.").unwrap_or(owner));
                let Some((written, lacking)) = self.known_at(&shown, span) else { continue };
                let mut edits = self.importing(&lacking, span);
                edits.push((span, written.clone()));
                self.diags.fix(format!("write `{written}`"), owners.len() == 1, edits);
            }
        }
    }
}

/// The name a number's constant has now for the one it had: `Max` for `max`.
fn renamed_constant(name: &str) -> Option<&'static str> {
    Some(match name {
        "max" => "Max",
        "min" => "Min",
        "bits" => "Bits",
        "pi" => "Pi",
        "e" => "E",
        "infinity" => "Infinity",
        "nan" => "NaN",
        "epsilon" => "Epsilon",
        _ => return None,
    })
}
