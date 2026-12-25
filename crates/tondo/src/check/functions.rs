//! Functions: their context, ownership, scripts, closures, `defer` and `spawn`.

use super::*;

impl<'a> Checker<'a> {
    pub(super) fn new_cx(&self, result: Ty) -> FnCx {
        let (success, error) = match self.types.kind(result) {
            TyKind::Result(ok, err) => (*ok, Some(*err)),
            _ => (result, None),
        };
        FnCx {
            immediate: Vec::new(),
            errors_before: self.error_count(),
            entry_values: Vec::new(),
            withs: Vec::new(),
            locals: Vec::new(),
            local_defs: HashMap::new(),
            result_span: None,
            mutable: Vec::new(),
            scopes: Scopes::opened(),
            result: success,
            error,
            infer_error: false,
            undeclared: None,
            gathers: false,
            loops: Vec::new(),
            diverged: false,
            parent: None,
            env: None,
            captures: Vec::new(),
            loans_kept: Vec::new(),
            mutates: false,
            infer_result: false,
            params: Vec::new(),
            deferred: false,
            cleanup: false,
            changed_capture: None,
            body: false,
            unsafe_region: false,
            unsafe_body: false,
            lent: Vec::new(),
            test_member: false,
            setup: false,
            named: Vec::new(),
            reads: HashSet::new(),
            template: false,
            per_element: false,
            per_call: false,
            written: false,
            turn_arrays: Vec::new(),
            collecting: Vec::new(),
            turn_body: None,
            wants: Wants::Nothing,
            array_body: false,
            closure_body: false,
            arrow_body: false,
            arrow_head: None,
            end_arrow: None,
            end_for: None,
            end_dropped: false,
        }
    }

    pub(super) fn function(&mut self, f: &ast::FnDecl, id: FnId) -> hir::Function {
        self.leaving = Some(f.name.span);
        self.calling = Some(id);
        let signature = self.signatures[id.0 as usize].clone();
        let scope = self.fn_scopes[id.0 as usize].clone();
        let trait_default = scope.self_type.is_some_and(|ty| matches!(self.types.kind(ty), TyKind::Param(_)));
        self.naming = self.traced_name(f, id);
        let outer_types = std::mem::replace(&mut self.type_params, scope.types);
        let outer_self = std::mem::replace(&mut self.self_type, scope.self_type);
        let outer_implementing = std::mem::replace(&mut self.implementing, scope.implementing);
        let outer_module = self.enter(scope.module);
        // An opaque result's witness is inferred from the body (12.8).
        let opaque = match self.types.kind(signature.result) {
            TyKind::Opaque(..) => Some(signature.result),
            TyKind::Result(ok, _) if matches!(self.types.kind(*ok), TyKind::Opaque(..)) => Some(*ok),
            _ => None,
        };
        let mut cx = match opaque {
            Some(opaque) => {
                let open = match self.types.kind(signature.result) {
                    TyKind::Result(_, error) => self.types.intern(TyKind::Result(Ty::ERROR, *error)),
                    _ => Ty::ERROR,
                };
                let mut cx = self.new_cx(open);
                cx.infer_result = true;
                let _ = opaque;
                cx
            }
            None => self.new_cx(signature.result),
        };
        cx.per_call = f.name.name != "main";
        cx.written = f.written;
        let mut params = Vec::new();
        for (param, ty) in f.params.iter().zip(signature.params) {
            // `mut` and `var` parameters, receivers included, borrow the
            // caller's place (16.3); `ref` and values are read-only values.
            let loan = matches!(param.mode, ast::Mode::Mut | ast::Mode::Var);
            let key = crate::index::Key::Param(id.0, param.name.name.clone());
            let local = self.declare_with(&mut cx, &param.name, ty, loan, Some(key));
            cx.params[local.0 as usize] = Some(param.mode);
            params.push(local);
        }
        let success = (!cx.infer_result).then_some(cx.result);
        cx.result_span = f.result.as_ref().map(|t| (t.span, f.public));
        // `main` without a declared error infers it, as a script does (20.2).
        let main = f.result.is_none() && Some(id) == self.main_fn();
        cx.infer_error = main;
        cx.gathers = true;
        cx.body = true;
        cx.unsafe_region = signature.is_unsafe;
        cx.unsafe_body = signature.is_unsafe;
        // Only a trait's required methods end at their signature.
        let nothing = ast::Block { stmts: Vec::new(), tail: None, span: f.span };
        let (written, success) = match &f.body {
            Some(written) => (written, success),
            None => {
                let name = &f.name.name;
                let message =
                    format!("`{name}` has no body: write what it does in a block after its signature, `{{ }}`");
                self.diags.error("E0004", f.name.span, message);
                (&nothing, None)
            }
        };
        let body = self.block(&mut cx, written, success);
        if let Some(opaque) = opaque {
            self.record_witness(&cx, opaque, &body, f);
        }
        // What a signature promises is not this body's to use: a trait's default
        // speaks for every implementation, and a parameter may only give a `T`.
        for (param, local) in f.params.iter().zip(&params) {
            if trait_default || self.gives_type(f, param) {
                cx.reads.insert(*local);
            }
        }
        self.unused(&cx, &params);
        if let Some((error, at, code)) = cx.undeclared {
            self.undeclared_error(f, signature.result, error, at, code);
        }
        self.type_params = outer_types;
        self.self_type = outer_self;
        self.implementing = outer_implementing;
        self.calling = None;
        let result = match cx.error {
            Some(error) if main => {
                let result = self.types.intern(TyKind::Result(Ty::UNIT, error));
                self.signatures[id.0 as usize].result = result;
                result
            }
            _ => signature.result,
        };
        let mut function = hir::Function {
            name: self.naming.clone(),
            generics: signature.generics,
            params,
            modes: signature.modes,
            fallible: cx.error.is_some(),
            locals: cx.locals,
            result,
            body,
            moves: HashSet::new(),
            test: false,
            needs: 0,
            span: f.name.span,
        };
        self.ownership(&mut function, &cx.params);
        self.enter(outer_module);
        function
    }

    /// The name a trace gives a function: a trait's method by the type,
    /// `Cell.display`, and `Box.display[Int]` once monomorphized.
    pub(super) fn traced_name(&self, f: &ast::FnDecl, id: FnId) -> String {
        let scope = &self.fn_scopes[id.0 as usize];
        match (&scope.implementing, scope.self_type) {
            (Some(_), Some(target)) => {
                let target = self.types.display(target);
                format!("{}.{}", target.split('[').next().unwrap_or(&target), f.name.name)
            }
            _ => self.signatures[id.0 as usize].name.clone(),
        }
    }

    /// Checks moves and obligations (8.10) once the body is typed; whether
    /// a closure body gives a capture away.
    pub(super) fn ownership(&mut self, function: &mut hir::Function, params: &[Option<ast::Mode>]) -> bool {
        let (signatures, traits, externs) = (&self.signatures, &self.traits, &self.externs);
        let modes = |callee: Callee| match callee {
            Callee::Fn(id) => signatures.get(id.0 as usize).map(|s| s.modes.clone()).unwrap_or_default(),
            Callee::Trait(id, index) => traits[id.0 as usize].methods[index as usize].signature.modes.clone(),
            Callee::Std(function) => function.modes(),
            // C borrows what it receives.
            Callee::Extern(id) => vec![ast::Mode::Ref; externs[id as usize].params.len()],
        };
        // The parameter modes of the type parameters bound by `Call...`.
        let bound_modes: HashMap<Ty, Vec<ast::Mode>> = self
            .call_bounds
            .iter()
            .filter_map(|(&param, &(_, signature))| match self.types.kind(signature) {
                TyKind::Fn(_, _, _, modes, _) => Some((param, modes.clone())),
                _ => None,
            })
            .collect();
        // The type parameters a call consumes.
        let once: HashSet<Ty> =
            self.call_bounds.iter().filter(|(_, (p, _))| *p == Protocol::CallOnce).map(|(&t, _)| t).collect();
        let context = crate::ownership::Context { params, modes: &modes, bound_modes: &bound_modes, once: &once };
        let gives;
        (function.moves, gives) = crate::ownership::check(&mut self.types, function, context, self.diags);
        gives
    }

    /// The implicit `main` of a root script (spec 20.3). Its error type is
    /// inferred from the `?` and `fail` in its statements.
    pub(super) fn script_main(&mut self, statements: &[ast::Stmt]) -> hir::Function {
        self.naming = "main".into();
        self.leaving = None;
        // The statements are the root module's, as its functions are.
        self.enter(0);
        let mut cx = self.new_cx(Ty::UNIT);
        cx.infer_error = true;
        self.scripting = true;
        let stmts = self.statements(&mut cx, statements);
        self.scripting = false;
        self.unused(&cx, &[]);
        let ty = if cx.diverged { Ty::NEVER } else { Ty::UNIT };
        let body = hir::Block { stmts, tail: None, ty };
        let result = match cx.error {
            Some(error) => self.types.intern(TyKind::Result(Ty::UNIT, error)),
            None => Ty::UNIT,
        };
        let mut function = hir::Function {
            name: "main".into(),
            generics: Vec::new(),
            params: Vec::new(),
            modes: Vec::new(),
            fallible: cx.error.is_some(),
            locals: cx.locals,
            result,
            body,
            moves: HashSet::new(),
            test: false,
            needs: 0,
            span: statements.first().map_or(Span::default(), |s| s.span),
        };
        self.ownership(&mut function, &cx.params);
        function
    }

    /// The error type a `fail` or `?` may produce here, inferring it in a
    /// root script; `None` in an infallible function.
    pub(super) fn error_channel(&mut self, cx: &mut FnCx, produced: Ty, span: Span, code: &'static str) -> Option<Ty> {
        match cx.error {
            // What infers its errors fails with the union of what it
            // propagates (20.3).
            _ if cx.infer_error => {
                let channel = match cx.error {
                    Some(error) => self.types.union(&[error, produced]),
                    None => produced,
                };
                cx.error = Some(channel);
                Some(channel)
            }
            Some(error) => Some(error),
            None if cx.gathers => {
                cx.undeclared = Some(match cx.undeclared {
                    Some((before, at, code)) => (self.types.union(&[before, produced]), at, code),
                    None => (produced, span, code),
                });
                None
            }
            None => {
                self.diags.error(code, span, "this function cannot fail; declare its result as `T ! E`");
                None
            }
        }
    }

    /// `?` or `fail` in a function that declares no error: what it
    /// propagates, with the result that declares it and the imports that
    /// name it.
    pub(super) fn undeclared_error(&mut self, f: &ast::FnDecl, success: Ty, error: Ty, at: Span, code: &'static str) {
        if self.types.has_error(error) {
            return;
        }
        let members = self.types.members(error).unwrap_or_default().to_vec();
        if members.iter().any(|&m| self.types.param(m).is_some()) {
            let message = format!(
                "`{}` cannot fail, but this propagates {}. {}",
                f.name.name,
                self.display(error),
                self.enum_instead(&[], &members, error)
            );
            self.diags.error(code, at, message);
            return;
        }
        let result = self.types.intern(TyKind::Result(success, error));
        let declared = self.types.display(result);
        let message = format!(
            "`{}` cannot fail, but this propagates {}: declare its result as `{declared}`",
            f.name.name,
            self.display(error)
        );
        self.diags.error(code, at, message);
        let mut edits = match &f.result {
            Some(written) => vec![(written.span, declared.clone())],
            None => {
                // After the parameters' `)`.
                let body = f.body.as_ref().map_or(f.span.end, |b| b.span.start);
                let between = self.sources.slice(Span::new(f.name.span.end, body));
                let Some(close) = between.rfind(')') else { return };
                let place = f.name.span.end + close as u32 + 1;
                vec![(Span::new(place, place), format!(": {declared}"))]
            }
        };
        edits.extend(self.imports_naming(error, at));
        // Callers of a function that now fails must handle it.
        self.diags.fix(format!("declare the result as `{declared}`"), false, edits);
    }

    /// The imports a file lacks to name a type as it is shown, as
    /// `text.TextError` needs `import std.text`.
    pub(super) fn imports_naming(&self, ty: Ty, at: Span) -> Vec<(Span, String)> {
        let file = self.sources.file_of(at.start);
        let imported: HashSet<&str> = file
            .text
            .lines()
            .filter_map(|line| {
                let path = line.strip_prefix("import ")?.trim();
                Some(match path.split_once(" as ") {
                    Some((_, alias)) => alias.trim(),
                    None => path.rsplit('.').next().unwrap_or(path),
                })
            })
            .collect();
        let shown = self.types.display(ty);
        let mut modules: Vec<&str> = shown
            .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.'))
            .filter_map(|name| name.rsplit_once('.').map(|(module, _)| module))
            .filter(|module| !module.contains('.') && !imported.contains(module))
            .collect();
        modules.dedup();
        let standard = crate::api::standard_modules();
        modules
            .into_iter()
            .filter_map(|module| {
                let path = format!("std.{module}");
                let path = match standard.contains(&path) {
                    true => path,
                    false => self.module_paths.iter().find(|p| p.last().is_some_and(|l| l == module))?.join("."),
                };
                Some((self.import_place(at, &path), format!("import {path}\n")))
            })
            .collect()
    }

    /// Where an import of `path` goes in the file of `at`: before the first
    /// import that sorts after it, as the formatter orders them, or after
    /// the last one, or at the file's start.
    /// The standard modules that declare `name`, those the file of `at`
    /// imports first.
    pub(super) fn declaring(&self, at: Span, name: &str) -> Vec<String> {
        let mut owners = crate::api::declaring(name);
        owners.sort_by_key(|owner| !self.imported(at, owner));
        owners
    }

    /// Whether an expression only makes a value, with no call in it.
    pub(super) fn only_a_value(written: &ast::Expr) -> bool {
        use ast::ExprKind as E;
        match &written.kind {
            E::Int { .. } | E::Float { .. } | E::BigInt(_) | E::Bool(_) | E::Char(_) | E::Path(_) => true,
            E::Str(segments) => segments.iter().all(|segment| match segment {
                ast::StrSegment::Text(_) => true,
                ast::StrSegment::Expr(part, _) => Self::only_a_value(part),
            }),
            E::Field(base, _) | E::TupleSlot(base, _) => Self::only_a_value(base),
            E::Binary(_, left, right) => Self::only_a_value(left) && Self::only_a_value(right),
            E::Tuple(parts) | E::Array(parts) => parts.iter().all(Self::only_a_value),
            _ => false,
        }
    }

    /// What a statement or the end of a block with no value leaves (5.2, 11.9):
    /// a call abandons its result, but a value with no call does nothing, and
    /// W1018 a call whose `String` nothing uses, made for nothing or meant to
    /// be written. At the end of a `for`'s body, each also says how the loop
    /// gives its values (13.3). Whether it was an error.
    pub(super) fn dropped_value(&mut self, written: &ast::Expr, value: &hir::Expr, turn: TurnHint) -> bool {
        let plain = !matches!(value.ty, Ty::UNIT | Ty::NEVER) && !self.types.has_error(value.ty);
        if plain && Self::only_a_value(written) && self.types.is_copy(value.ty) {
            let message = format!(
                "this value does nothing: use it, return it from a function that declares its type, \
                or discard it with `_ = ...`{}",
                self.turn_hint(turn)
            );
            self.diags.error("E1306", value.span, message);
            let start = Span::new(value.span.start, value.span.start);
            self.diags.fix("discard it with `_ = ...`", false, vec![(start, "_ = ".into())]);
            return true;
        }
        let call = match &written.kind {
            ast::ExprKind::Try(inner) => &inner.kind,
            kind => kind,
        };
        if !matches!(call, ast::ExprKind::Call { .. }) {
            return false;
        }
        if value.ty != Ty::STRING {
            if plain && !self.loses_failure(value.ty) {
                self.dropped_result(call, value, turn);
            }
            return false;
        }
        if Self::benchmark(value) {
            let message = "nothing checks the `String` this benchmark's body gives: hold it with \
                           `assert(testing.bench(...) == ...)`, or discard it with `_ = ...`";
            self.diags.warning("W1018", value.span, message);
            let start = Span::new(value.span.start, value.span.start);
            self.diags.fix("discard it with `_ = ...`", false, vec![(start, "_ = ".into())]);
            return false;
        }
        let message = format!(
            "nothing uses the `String` of this call, and making it has a cost: write it with \
            `console.println(...)`, or discard it with `_ = ...`{}",
            self.turn_hint(turn)
        );
        self.diags.warning("W1018", value.span, message);
        let (start, end) = (Span::new(value.span.start, value.span.start), Span::new(value.span.end, value.span.end));
        let console = self.imported_as(value.span, "std.console");
        let mut edits = vec![(start, format!("{console}.println(")), (end, ")".to_string())];
        if !self.imported(value.span, "std.console") {
            edits.push((self.import_place(value.span, "std.console"), "import std.console\n".to_string()));
        }
        self.diags.fix("write it with `console.println`", false, edits);
        self.diags.fix("discard it with `_ = ...`", false, vec![(start, "_ = ".into())]);
        false
    }

    /// Whether a value is what `testing.bench` gives (testing 10.4), with
    /// its `?` or not.
    pub(super) fn benchmark(value: &hir::Expr) -> bool {
        match &value.kind {
            hir::ExprKind::Try(inner) => Self::benchmark(inner),
            hir::ExprKind::Block(block) => matches!(
                block.stmts.first(),
                Some(hir::Stmt::Expr(hir::Expr { kind: hir::ExprKind::Call(Callee::Std(StdFn::BenchStart), ..), .. }))
            ),
            _ => false,
        }
    }

    /// W1018 of a result that is not a text, when the call has no other effect:
    /// a method of the language that only reads, or a function of the program
    /// that only computes, which is known once all are declared.
    pub(super) fn dropped_result(&mut self, call: &ast::ExprKind, value: &hir::Expr, turn: TurnHint) {
        // A call whose operands run before their slots is the call it ends
        // with, at the place the user wrote it.
        let mut called = value;
        while let hir::ExprKind::Arguments(block) = &called.kind
            && let Some(tail) = &block.tail
        {
            called = tail;
        }
        if let hir::ExprKind::Call(Callee::Fn(id), ..) = &called.kind {
            self.dropped_calls.push(DroppedCall { function: *id, span: value.span, turn, arrow: None });
        } else if let ast::ExprKind::Call { callee, .. } = call
            && let Some(method) = match &callee.kind {
                ast::ExprKind::Field(_, method) => Some(method),
                // `names.length()` on a binding is a path.
                ast::ExprKind::Path(segments) if segments.len() > 1 => segments.last(),
                _ => None,
            }
            && let Some(receiver) = Self::receiver(called)
            && self.only_reads(receiver.ty, &method.name)
        {
            self.result_unused(value.span, turn);
        }
    }

    /// What a dropped value at the end of a `for`'s body adds: how the loop
    /// gives its values, for one who expected them.
    fn turn_hint(&self, turn: TurnHint) -> String {
        match turn {
            TurnHint::Bind => {
                "; a `for` gives its values when it is bound or returned, as `let values = for ... { ... }`".into()
            }
            TurnHint::Return => "; a `for` gives its values when it is returned, as `return for ... { ... }`".into(),
            TurnHint::Arrow => {
                format!("; a `for` gives its values as an arrow's body, as `{} => for ... {{ ... }}`", self.arrow_head)
            }
            TurnHint::None => String::new(),
        }
    }

    /// The value a method of the language is called on, in what its call
    /// became: `map.get(key)` an operation of the map, `text.isEmpty()` a
    /// comparison of its length.
    fn receiver(value: &hir::Expr) -> Option<&hir::Expr> {
        match &value.kind {
            hir::ExprKind::Length(receiver) => Some(receiver),
            hir::ExprKind::Binary(BinOp::Eq, length, _) => match &length.kind {
                hir::ExprKind::Length(_) | hir::ExprKind::StrOp(hir::StrOp::ByteLength, _) => Self::receiver(length),
                _ => None,
            },
            hir::ExprKind::MapOp(_, values) | hir::ExprKind::ArrayOp(_, values) | hir::ExprKind::StrOp(_, values) => {
                values.first()
            }
            hir::ExprKind::Call(Callee::Std(_), _, args) => args.first(),
            _ => None,
        }
    }

    pub(super) fn result_unused(&mut self, span: Span, turn: TurnHint) {
        let message = format!(
            "nothing uses what this call gives, and it does nothing else: use it, or discard it with `_ = ...`{}",
            self.turn_hint(turn)
        );
        self.diags.warning("W1018", span, message);
        self.diags.fix("discard it with `_ = ...`", false, vec![(Span::new(span.start, span.start), "_ = ".into())]);
    }

    /// Whether a method of a collection or a text leaves its receiver as it is.
    pub(super) fn only_reads(&self, ty: Ty, name: &str) -> bool {
        let owner = match self.types.kind(ty) {
            TyKind::String => "String",
            TyKind::Array(_) => "Array",
            TyKind::Deque(_) => "Deque",
            TyKind::Map(..) => "Map",
            TyKind::Set(_) => "Set",
            _ => return false,
        };
        crate::api::builtin_doc(owner, name).is_some_and(|(declaration, _)| declaration.contains("(self"))
    }

    /// Whether a function of the program only computes: what it does is
    /// arithmetic, values and calls of others that do. Anything else counts as
    /// an effect, a panic included, so that this only says what it knows.
    pub(super) fn only_computes(&mut self, bodies: &[&ast::FnDecl], id: FnId, seen: &mut HashSet<u32>) -> bool {
        if !seen.insert(id.0) {
            return true;
        }
        let Some(f) = bodies.get(id.0 as usize) else { return false };
        let plain = f.params.iter().all(|param| matches!(param.mode, ast::Mode::Value | ast::Mode::Ref));
        // By the names that its own module sees: `emit(1)` of a parameter is
        // no call of a function `emit` of the root's.
        let outer = self.enter(f.module);
        let computes =
            plain && f.foreign.is_none() && f.body.as_ref().is_some_and(|body| self.block_computes(bodies, body, seen));
        self.enter(outer);
        computes
    }

    pub(super) fn block_computes(
        &mut self,
        bodies: &[&ast::FnDecl],
        block: &ast::Block,
        seen: &mut HashSet<u32>,
    ) -> bool {
        let stmts = block.stmts.iter().all(|stmt| match &stmt.kind {
            ast::StmtKind::Let { value: Some(value), .. } | ast::StmtKind::Return(Some(value)) => {
                self.computes(bodies, value, seen)
            }
            ast::StmtKind::Expr(value) => self.computes(bodies, value, seen),
            _ => false,
        });
        stmts && block.tail.iter().all(|tail| self.computes(bodies, tail, seen))
    }

    pub(super) fn computes(&mut self, bodies: &[&ast::FnDecl], value: &ast::Expr, seen: &mut HashSet<u32>) -> bool {
        use ast::ExprKind as E;
        match &value.kind {
            E::Int { .. } | E::Float { .. } | E::BigInt(_) | E::Bool(_) | E::Char(_) | E::Unit | E::Path(_) => true,
            E::Str(segments) => segments.iter().all(|segment| match segment {
                ast::StrSegment::Text(_) => true,
                ast::StrSegment::Expr(part, _) => self.computes(bodies, part, seen),
            }),
            E::Field(base, _) | E::TupleSlot(base, _) | E::Unary(_, base) => self.computes(bodies, base, seen),
            E::Binary(_, left, right) => self.computes(bodies, left, seen) && self.computes(bodies, right, seen),
            E::Tuple(parts) | E::Array(parts) => parts.iter().all(|part| self.computes(bodies, part, seen)),
            E::Block(block) => self.block_computes(bodies, block, seen),
            E::If { condition, then, otherwise } => {
                self.computes(bodies, condition, seen)
                    && self.block_computes(bodies, then, seen)
                    && otherwise.iter().all(|part| self.computes(bodies, part, seen))
            }
            E::Call { callee, args } => {
                let E::Path(path) = &callee.kind else { return false };
                let [name] = path.as_slice() else { return false };
                let Some(&ModuleName::Fn(id)) = self.names.get(&name.name) else { return false };
                args.iter().all(|arg| self.computes(bodies, &arg.value, seen)) && self.only_computes(bodies, id, seen)
            }
            _ => false,
        }
    }

    /// Whether the file of `at` imports the module `path`.
    pub(super) fn imported(&self, at: Span, path: &str) -> bool {
        let file = self.sources.file_of(at.start);
        file.text
            .lines()
            .any(|line| line.strip_prefix("import ").and_then(|w| w.split_whitespace().next()) == Some(path))
    }

    /// The name the file of `at` gives the module `path`: its alias, or its
    /// last segment.
    pub(super) fn imported_as(&self, at: Span, path: &str) -> String {
        let file = self.sources.file_of(at.start);
        let alias = file.text.lines().find_map(|line| {
            let mut words = line.strip_prefix("import ")?.split_whitespace();
            (words.next()? == path).then(|| (words.next() == Some("as")).then(|| words.next()).flatten()).flatten()
        });
        alias.map(str::to_string).unwrap_or_else(|| path.rsplit('.').next().unwrap_or(path).to_string())
    }

    pub(super) fn import_place(&self, at: Span, path: &str) -> Span {
        let file = self.sources.file_of(at.start);
        let mut place = None;
        let mut offset = 0;
        for line in file.text.split_inclusive('\n') {
            if let Some(written) = line.strip_prefix("import ") {
                if written.trim() > path {
                    place = Some(offset);
                    break;
                }
                place = Some(offset + line.len());
            }
            offset += line.len();
        }
        let place = file.base + place.unwrap_or(0) as u32;
        Span::new(place, place)
    }

    /// `main` used as a value or called: where the program starts, whose
    /// error its body infers (20.2), is not.
    pub(super) fn main_called(&mut self, span: Span) -> hir::Expr {
        let message = "`main` is where the program starts, and nothing calls it: move what it does to a function, \
                       and call that";
        self.diags.error("E1803", span, message);
        Self::error_expr(span)
    }

    /// The root module's `main`.
    pub(super) fn main_fn(&self) -> Option<FnId> {
        match self.names.get("main") {
            Some(&ModuleName::Fn(id)) => Some(id),
            _ => None,
        }
    }

    /// Goes on in the code of `module`, and gives the one it leaves.
    pub(super) fn enter(&mut self, module: u32) -> u32 {
        let outside = module != 0;
        (self.names.outside, self.type_names.outside, self.trait_names.outside) = (outside, outside, outside);
        std::mem::replace(&mut self.module, module)
    }

    pub(super) fn lookup(&self, cx: &FnCx, name: &str) -> Option<LocalId> {
        cx.scopes.find(name)
    }

    /// Whether `name` is a binding in sight, which comes before any
    /// declaration of that name (7.11).
    pub(super) fn bound(&self, cx: &FnCx, name: &str) -> bool {
        self.lookup(cx, name).is_some() || self.visible_capture(cx, name)
    }

    /// Whether `name` is a binding of an enclosing function, which a
    /// closure can capture.
    pub(super) fn visible_capture(&self, cx: &FnCx, name: &str) -> bool {
        !cx.template
            && cx
                .parent
                .as_deref()
                .is_some_and(|parent| self.lookup(parent, name).is_some() || self.visible_capture(parent, name))
    }

    /// Reads the binding `name` of an enclosing function from inside a
    /// closure, capturing it on first use (11.8).
    pub(super) fn capture(&mut self, cx: &mut FnCx, name: &str, span: Span) -> Option<hir::Expr> {
        if cx.template {
            return None;
        }
        let env = cx.env?;
        let test_member = cx.test_member;
        if let Some(index) = cx.captures.iter().position(|c| c.name == name)
            && let Some(&(_, lent)) = cx.loans_kept.iter().find(|(i, _)| *i == index as u32)
        {
            return Some(Self::mk(hir::ExprKind::Local(lent), cx.captures[index].ty, span));
        }
        // A `defer` block uses a `ref` parameter of its function as the loan
        // it is, which outlives the block (13.7): the closure holds a copy
        // of it, which its body lends as a `ref` parameter.
        let deferred_loan = cx.deferred
            && cx.parent.as_deref().is_some_and(|parent| {
                self.lookup(parent, name).is_some_and(|local| {
                    parent.params[local.0 as usize] == Some(ast::Mode::Ref) && Some(local) != parent.env
                })
            });
        if deferred_loan && !cx.captures.iter().any(|c| c.name == name) {
            let parent = cx.parent.as_deref_mut()?;
            let local = self.lookup(parent, name)?;
            parent.reads.insert(local);
            let ty = parent.locals[local.0 as usize].ty;
            let source = Self::mk(hir::ExprKind::Loan(hir::Place { local, path: Vec::new() }), ty, span);
            cx.captures.push(Capture { name: name.into(), ty, source, mutable: false });
            let index = cx.captures.len() as u32 - 1;
            let lent = self.hidden_local(cx, ty);
            cx.params[lent.0 as usize] = Some(ast::Mode::Ref);
            cx.loans_kept.push((index, lent));
            return Some(Self::mk(hir::ExprKind::Local(lent), ty, span));
        }
        let index = match cx.captures.iter().position(|c| c.name == name) {
            Some(index) => index,
            None => {
                let parent = cx.parent.as_deref_mut()?;
                if let Some(local) = self.lookup(parent, name) {
                    parent.reads.insert(local);
                }
                if test_member && let Some(local) = self.lookup(parent, name) {
                    let index = local.0 as usize;
                    let ty = parent.locals[index].ty;
                    let why = if parent.params[index].is_some_and(|m| m != ast::Mode::Value) {
                        Some("a loan".to_string())
                    } else if parent.mutable[index] {
                        Some("a `var`".to_string())
                    } else if !self.types.is_copy(ty) {
                        Some(format!("of type {}, which is not `Copy`", self.display(ty)))
                    } else {
                        None
                    };
                    if let Some(why) = why {
                        let message = format!(
                            "a test cannot use `{name}` of its suite, {why}: a suite shares only `let` bindings of `Copy` types; make what the test needs inside it"
                        );
                        self.diags.error("E2005", span, message);
                        return Some(Self::error_expr(span));
                    }
                }
                let (source, mutable) = match self.lookup(parent, name) {
                    Some(local)
                        if matches!(
                            parent.params[local.0 as usize],
                            Some(ast::Mode::Ref | ast::Mode::Mut | ast::Mode::Var)
                        ) =>
                    {
                        // A loan never escapes into a closure (16.5).
                        let message = if name == "self" {
                            "a closure cannot capture the receiver `self`, a loan; copy what it needs first, as in `let offset = self.offset`".to_string()
                        } else {
                            format!(
                                "a closure cannot capture `{name}`, a loan; copy what it needs into a binding first, or pass it as a closure parameter"
                            )
                        };
                        self.diags.error("E1402", span, message);
                        return Some(Self::error_expr(span));
                    }
                    Some(local) => {
                        let ty = parent.locals[local.0 as usize].ty;
                        let mutable = parent.mutable[local.0 as usize] && Some(local) != parent.env;
                        (Self::mk(hir::ExprKind::Local(local), ty, span), mutable)
                    }
                    None => {
                        let source = self.capture(parent, name, span)?;
                        let mutable = parent.captures.iter().any(|c| c.name == name && c.mutable);
                        (source, mutable)
                    }
                };
                self.check_lent_read(parent, &source, span);
                // A defer block is no value that outlives its scope.
                if !cx.unsafe_body && !cx.deferred && self.holds_pointer(source.ty) {
                    let message = format!(
                        "a closure that captures `{name}`, which holds a raw pointer, is `unsafe`: write `unsafe (...) {{ ... }}`"
                    );
                    self.diags.error("E1702", span, message);
                }
                cx.captures.push(Capture { name: name.into(), ty: source.ty, source, mutable });
                cx.captures.len() - 1
            }
        };
        let closure = Self::mk(hir::ExprKind::Local(env), cx.locals[env.0 as usize].ty, span);
        Some(Self::mk(hir::ExprKind::Field(Box::new(closure), index as u32), cx.captures[index].ty, span))
    }

    /// A closure expression (11.8). Its type is an anonymous record of the
    /// bindings it captures; its body is a function whose first parameter
    /// is the closure, generic over the enclosing type parameters.
    pub(super) fn closure(
        &mut self,
        cx: &mut FnCx,
        closure: &ast::Closure,
        expected: Option<Ty>,
        span: Span,
    ) -> hir::Expr {
        // Where an optional function is expected, a closure is that
        // function, which the coercion of its value makes `some`.
        let expected = match expected.map(|ty| self.types.kind(ty)) {
            Some(&TyKind::Option(inner)) if matches!(self.types.kind(inner), TyKind::Fn(..)) => Some(inner),
            _ => expected,
        };
        let parts = (&closure.params[..], closure.result.as_ref(), &closure.body);
        self.closure_parts(cx, parts, expected, (false, closure.arrow), closure.is_unsafe, span)
    }

    /// A closure from its parts; a `defer` block is a closure without
    /// parameters whose body cannot leave its scope (13.7), and an arrow
    /// one whose body is a place where a value is wanted (11.8).
    pub(super) fn closure_parts(
        &mut self,
        cx: &mut FnCx,
        (closure_params, closure_result, closure_body): (&[ast::ClosureParam], Option<&ast::TypeExpr>, &ast::Block),
        expected: Option<Ty>,
        (deferred, arrow): (bool, bool),
        is_unsafe: bool,
        span: Span,
    ) -> hir::Expr {
        let kind = ClosureKind { deferred, is_unsafe, test: false, infer_error: false };
        // The arrow a hint may write for it.
        let plain = !deferred && !arrow && !is_unsafe && closure_result.is_none();
        let head = match closure_params {
            [one] if one.ty.is_none() => Some(one.name.name.clone()),
            params if params.iter().all(|p| p.ty.is_none()) => {
                let names: Vec<&str> = params.iter().map(|p| p.name.name.as_str()).collect();
                Some(format!("({})", names.join(", ")))
            }
            _ => None,
        };
        let body = |this: &mut Self, cx: &mut FnCx, success| {
            cx.closure_body = !deferred;
            cx.arrow_body = arrow;
            cx.arrow_head = head.filter(|_| plain);
            cx.cleanup = deferred;
            let (told, calls) = (this.diags.list.len(), this.dropped_calls.len());
            let block = this.block(cx, closure_body, success);
            if arrow {
                let names: Vec<&str> = closure_params.iter().map(|p| p.name.name.as_str()).collect();
                let head = format!("({})", names.join(", "));
                this.discards_in_a_block(&head, span, closure_body.span, told);
                // What is told once every function is known (`W1018`).
                for call in this.dropped_calls[calls..].iter_mut().filter(|call| call.span == closure_body.span) {
                    call.arrow = Some((head.clone(), span));
                }
            }
            this.changed_capture(cx, closure_body.span);
            block
        };
        self.closure_with(cx, (closure_params, closure_result), expected, kind, span, body)
    }

    /// An arrow's body is one expression (11.8), so what was told of it since
    /// `told` discards it in a block, `n => f(n)` as `(n) { _ = f(n) }`, or
    /// keeps its task in one. A comment before the body keeps the repair
    /// from being offered, as it would take the comment out.
    pub(super) fn discards_in_a_block(&mut self, head: &str, closure: Span, body: Span, told: usize) {
        let before = self.sources.slice(Span::new(closure.start, body.start));
        let commented = before.contains("//") || before.contains("/*");
        for said in self.diags.list[told..].iter_mut().filter(|d| d.span == Some(body)) {
            for discard in ["_ = ...", "_ = spawn detached ..."] {
                said.message = said.message.replace(&format!("`{discard}`"), &format!("`{head} {{ {discard} }}`"));
            }
            if let Some((start, rest)) = said.message.split_once("`let job = ")
                && let Some((spawned, end)) = rest.rsplit_once("` and later ")
            {
                said.message = format!("{start}`{head} {{ let job = {spawned} ... }}` and later {end}");
            }
            said.fixes.retain_mut(|fix| {
                if !matches!(fix.edits.as_slice(), [(at, text)] if at.start == body.start && text == "_ = ") {
                    return true;
                }
                fix.title = format!("discard it with `{head} {{ _ = ... }}`");
                let end = Span::new(body.end, body.end);
                fix.edits = vec![(Span::new(closure.start, body.start), format!("{head} {{ _ = ")), (end, " }".into())];
                !commented
            });
        }
    }

    /// A closure whose body `check_body` checks in the closure's context,
    /// given the success type it must produce, if known. The closure of a
    /// test or a suite infers its errors, as a script does.
    pub(super) fn closure_with(
        &mut self,
        cx: &mut FnCx,
        (closure_params, closure_result): (&[ast::ClosureParam], Option<&ast::TypeExpr>),
        expected: Option<Ty>,
        ClosureKind { deferred, is_unsafe, test, infer_error }: ClosureKind,
        span: Span,
        check_body: impl FnOnce(&mut Self, &mut FnCx, Option<Ty>) -> hir::Block,
    ) -> hir::Expr {
        // A closure that C calls takes its parameter types from the
        // `extern fn(...)` expected.
        let expected = expected.and_then(|t| match self.types.kind(t).clone() {
            TyKind::CFn(params, result, _) => Some(Callable {
                modes: vec![ast::Mode::Value; params.len()],
                params,
                result,
                variadic: false,
                mutates: false,
                once: false,
                is_unsafe: false,
            }),
            _ => self.callable(t),
        });
        let mut params = Vec::new();
        let mut modes = Vec::new();
        let mut variadic = false;
        for (index, param) in closure_params.iter().enumerate() {
            // A parameter without a type takes its mode from the expected
            // signature too.
            let mode = match (&param.ty, &expected) {
                (None, Some(callable)) => callable.modes.get(index).copied().unwrap_or(ast::Mode::Value),
                _ => param.mode,
            };
            modes.push(mode);
            let ty = match (&param.ty, &expected) {
                (Some(ty), _) => {
                    let ty = self.resolve_type(ty);
                    if param.variadic {
                        variadic = true;
                        self.types.intern(TyKind::Array(ty))
                    } else {
                        ty
                    }
                }
                (None, Some(callable)) if index < callable.params.len() => {
                    variadic = callable.variadic && index + 1 == callable.params.len();
                    callable.params[index]
                }
                (None, _) => {
                    let message =
                        format!("closure parameter `{0}` needs a type: `({0}: Int) {{ ... }}`", param.name.name);
                    self.diags.error("E1101", param.name.span, message);
                    Ty::ERROR
                }
            };
            params.push(ty);
        }
        // Declaring no result where no function type is expected, it
        // infers what it fails with, as `main` does (11.8).
        let infer_error = infer_error || (closure_result.is_none() && expected.is_none());
        let written = closure_result.map(|t| self.resolve_type(t));
        // One that writes what it fails with infers nothing: its result is
        // the one written, not that one inside another.
        let infer_error = infer_error && !written.is_some_and(|t| matches!(self.types.kind(t), TyKind::Result(..)));
        let declared = written.or(expected.as_ref().map(|e| e.result).filter(|&r| r != Ty::ERROR));
        // Expected to give an array of what is not known yet, it infers its
        // result, which must be an array (13.3).
        let array_body = closure_result.is_none()
            && declared.is_some_and(|d| matches!(self.types.kind(d), TyKind::Array(element) if *element == Ty::ERROR));
        let declared = declared.filter(|_| !array_body);
        // Expected to give `T ! E` with `E` not known yet, it infers its
        // errors, none when it cannot fail.
        let infer_failure =
            declared.is_some_and(|d| matches!(self.types.kind(d), TyKind::Result(_, e) if *e == Ty::ERROR));
        let generics: Vec<Ty> = self.type_params.iter().map(|&(_, t)| t).collect();
        let template = self.types.declare_template("closure".into(), generics.clone());
        let env_ty = self.types.instantiate(template, generics.clone());
        let index = self.closure_functions.len();
        self.closure_functions.push(None);
        let body_id = FnId(self.closure_base + index as u32);
        let info = ClosureInfo {
            body: body_id.0,
            params: params.clone(),
            result: declared.unwrap_or(Ty::ERROR),
            variadic,
            modes: modes.clone(),
            mutates: false,
            once: false,
            is_unsafe,
            named: false,
        };
        self.types.declare_closure(template, info);

        let name = match self.closure_name.take() {
            Some(name) => name,
            None if deferred => format!("defer in {}", self.naming),
            None => format!("closure in {}", self.naming),
        };
        // The closures of a test are in the test.
        let outer_naming = test.then(|| std::mem::replace(&mut self.naming, name.clone()));
        // The body is checked in its own context, nested in the current one.
        let mut inner = self.new_cx(declared.unwrap_or(Ty::ERROR));
        inner.infer_result = declared.is_none();
        inner.array_body = array_body;
        inner.infer_error = test || infer_error || infer_failure;
        if infer_failure {
            inner.error = None;
        }
        inner.test_member = test;
        inner.deferred = deferred;
        // A test's body runs once; another closure's, at each call.
        (inner.per_element, inner.per_call) = (!deferred && !test, !test);
        inner.template = std::mem::take(&mut self.templating);
        inner.unsafe_region = is_unsafe;
        inner.unsafe_body = is_unsafe;
        let outer = std::mem::replace(cx, inner);
        cx.parent = Some(Box::new(outer));
        let env = self.hidden_local(cx, env_ty);
        cx.mutable[env.0 as usize] = true;
        cx.env = Some(env);
        let mut locals = vec![env];
        for ((param, &ty), &mode) in closure_params.iter().zip(&params).zip(&modes) {
            let loan = matches!(mode, ast::Mode::Mut | ast::Mode::Var);
            let local = self.declare(cx, &param.name, ty, loan);
            cx.params[local.0 as usize] = Some(mode);
            locals.push(local);
        }
        let success = (!cx.infer_result).then_some(cx.result);
        let mut body = check_body(self, cx, success);
        // The loans a `defer` block keeps, lent from its captures.
        for &(index, lent) in cx.loans_kept.iter().rev() {
            let place = hir::Place { local: env, path: vec![hir::PlaceStep::Field(index)] };
            body.stmts.insert(0, hir::Stmt::Lend { local: lent, place, argument: None, lends: hir::Lends::Place });
        }
        if let Some(outer) = outer_naming {
            self.naming = outer;
        }
        let result = match declared {
            Some(declared) => declared,
            None if cx.result != Ty::ERROR => cx.result,
            None => body.ty,
        };
        let result = match cx.error {
            _ if infer_failure => {
                let success = cx.result;
                self.types.intern(TyKind::Result(success, cx.error.unwrap_or(Ty::NEVER)))
            }
            Some(error) if test || infer_error => self.types.intern(TyKind::Result(result, error)),
            _ => result,
        };
        let parent = cx.parent.take().expect("a closure context has a parent");
        let inner = std::mem::replace(cx, *parent);
        self.unused(&inner, &locals);

        let fields = inner
            .captures
            .iter()
            .map(|c| Field { name: c.name.clone(), ty: c.ty, private: false, secret: false })
            .collect();
        self.types.define_template(template, AdtKind::Record(fields));
        let info = self.types.closure_info_mut(template);
        info.result = result;
        info.mutates = inner.mutates;
        // The body borrows the closure even when called only once.
        let modes = std::iter::once(ast::Mode::Mut).chain(modes).collect();
        let mut params = inner.params;
        params[locals[0].0 as usize] = Some(ast::Mode::Mut);
        let mut function = hir::Function {
            name,
            generics,
            params: locals,
            modes,
            fallible: inner.error.is_some() || infer_failure,
            locals: inner.locals,
            result,
            body,
            moves: HashSet::new(),
            test,
            needs: 0,
            span,
        };
        // A cleanup runs once, so it may give its captures away, but not a
        // loan it keeps; another closure that gives one away is called once
        // (`CallOnce`).
        if self.ownership(&mut function, &params) && !deferred {
            self.types.closure_info_mut(template).once = true;
        }
        self.closure_functions[index] = Some(function);
        // The closure value holds the captured values, read now.
        let values = inner.captures.into_iter().enumerate().map(|(i, c)| (i as u32, c.source)).collect();
        Self::mk(hir::ExprKind::Record(values), env_ty, span)
    }

    /// `defer call(args)` or `defer { block }` (13.7): a closure created
    /// now, holding the values the cleanup uses, and called when the scope
    /// is left in any way, in LIFO order, or while a panic unwinds.
    pub(super) fn defer(&mut self, cx: &mut FnCx, deferred: &ast::Defer, span: Span) -> Option<hir::Stmt> {
        let closure = match deferred {
            ast::Defer::Block(block) => {
                // A cleanup gives nothing back: its final value is dropped (11.9).
                let unit = self.types.intern(TyKind::Fn(Vec::new(), Ty::UNIT, false, Vec::new(), false));
                self.closure_parts(cx, (&[], None, block), Some(unit), (true, false), false, span)
            }
            ast::Defer::Call(call) => {
                let ast::ExprKind::Call { callee, args } = &call.kind else {
                    self.diags.error(
                        "E1410",
                        call.span,
                        "`defer` takes a call, such as `defer close(file)`, or a block",
                    );
                    return None;
                };
                if let Some(arg) = args.iter().find(|arg| arg.mode == ast::Mode::Ref) {
                    self.diags.error(
                        "E1410",
                        arg.span,
                        "a deferred call cannot borrow: pass a value or use a `defer { ... }` block",
                    );
                    return None;
                }
                let before = self.error_count();
                let made = self.made();
                let value = self.expr(cx, call, Some(Ty::UNIT));
                if value.ty != Ty::UNIT && !self.types.has_error(value.ty) {
                    let message = format!(
                        "a deferred call must return `Unit` and cannot fail, but this one returns {}; handle it in `defer {{ ... }}`",
                        self.display(value.ty)
                    );
                    self.diags.error("E1410", call.span, message);
                    return None;
                }
                // An operation the compiler does in place, as `lock.read(...)`
                // or `sender.close()`, is no call that captures can make
                // later: a closure around it is, which takes its receiver
                // and arguments now (13.7) and is checked as a cleanup.
                if !Self::made_by_call(&value)
                    && self.error_count() == before
                    && matches!(callee.kind, ast::ExprKind::Field(..) | ast::ExprKind::Path(_))
                {
                    self.unmake(made);
                    let closure = self.invocation(cx, call, true);
                    if self.types.closure_calls(closure.ty).is_some_and(|(mutates, _)| mutates) {
                        // A `defer` block would change a copy that it captures.
                        let code = self.sources.slice(call.span).to_string();
                        let message = format!(
                            "a deferred call cannot borrow: `{code}` changes its receiver in place, a loan that ends before the scope does; write `{code}` where the block ends instead"
                        );
                        self.diags.error("E1410", call.span, message);
                        return None;
                    }
                    closure
                } else {
                    self.deferred_call(value, span)?
                }
            }
        };
        let local = self.hidden_local(cx, closure.ty);
        cx.mutable[local.0 as usize] = true;
        let read = Self::mk(hir::ExprKind::Local(local), closure.ty, span);
        let call = Self::mk(hir::ExprKind::CallValue(Box::new(read), Vec::new()), Ty::UNIT, span);
        Some(hir::Stmt::Defer { local, closure, call })
    }

    /// The closure of `defer call(args)`: its operands are evaluated now
    /// and the call is made at the end of the scope.
    pub(super) fn deferred_call(&mut self, call: hir::Expr, span: Span) -> Option<hir::Expr> {
        let (stmts, call) = Self::call_parts(call);
        let stmts = Self::captured(stmts);
        let args = match &call.kind {
            hir::ExprKind::Call(_, _, args) | hir::ExprKind::CallValue(_, args) => args,
            hir::ExprKind::Error => return None,
            _ => {
                self.diags.error("E1410", span, "this call cannot be deferred; write it in a `defer { ... }` block");
                return None;
            }
        };
        if args.iter().any(|a| matches!(a.kind, hir::ExprKind::Loan(_) | hir::ExprKind::Region(..))) {
            self.diags.error("E1410", span, "a deferred call cannot borrow: loans end before the scope does");
            return None;
        }
        let name = format!("defer in {}", self.naming);
        Some(Self::with_arguments(stmts, self.call_closure(call, &name, span)))
    }

    /// The operands of a call that becomes captures. A shared read saved
    /// for an ordinary call leaves its owner in place, but the captures
    /// take the value, as they do when the call is written in order
    /// (11.11, 13.7): a loan, an element of an array or a later use of the
    /// owner is then refused as it is there.
    fn captured(stmts: Vec<hir::Stmt>) -> Vec<hir::Stmt> {
        let take = |stmt| match stmt {
            hir::Stmt::Observe(local, value) => hir::Stmt::Let(local, value),
            stmt => stmt,
        };
        stmts.into_iter().map(take).collect()
    }

    /// A closure that makes `call` later with its callee and arguments,
    /// which are evaluated now and become its captures: the cleanup of
    /// `defer call(...)` and the body of `spawn call(...)`.
    pub(super) fn call_closure(&mut self, call: hir::Expr, name: &str, span: Span) -> hir::Expr {
        let result = call.ty;
        let (callee, values) = match call.kind {
            hir::ExprKind::Call(callee, type_args, args) => (Err((callee, type_args)), args),
            hir::ExprKind::CallValue(callee, args) => {
                let mut values = vec![*callee];
                values.extend(args);
                (Ok(()), values)
            }
            _ => unreachable!("only calls become closures"),
        };
        let generics: Vec<Ty> = self.type_params.iter().map(|&(_, t)| t).collect();
        let template = self.types.declare_template(name.into(), generics.clone());
        let fields = values
            .iter()
            .enumerate()
            .map(|(i, a)| Field { name: format!("argument{i}"), ty: a.ty, private: false, secret: false })
            .collect();
        self.types.define_template(template, AdtKind::Record(fields));
        let env_ty = self.types.instantiate(template, generics.clone());
        let index = self.closure_functions.len();
        let body_id = FnId(self.closure_base + index as u32);
        let info = ClosureInfo {
            body: body_id.0,
            params: Vec::new(),
            result,
            variadic: false,
            modes: Vec::new(),
            mutates: false,
            once: false,
            is_unsafe: false,
            named: false,
        };
        self.types.declare_closure(template, info);
        let env = Self::mk(hir::ExprKind::Local(LocalId(0)), env_ty, span);
        // An integer literal stays one, as an instruction that takes an
        // immediate, as `x64.carrylessMultiply(halves: 17, ...)`, needs it.
        let mut fields: Vec<hir::Expr> = values
            .iter()
            .enumerate()
            .map(|(i, a)| match a.kind {
                hir::ExprKind::Int(_) => a.clone(),
                _ => Self::mk(hir::ExprKind::Field(Box::new(env.clone()), i as u32), a.ty, a.span),
            })
            .collect();
        let invoke = match callee {
            Err((callee, type_args)) => hir::ExprKind::Call(callee, type_args, fields),
            Ok(()) => {
                let callee = fields.remove(0);
                hir::ExprKind::CallValue(Box::new(callee), fields)
            }
        };
        let invoke = Self::mk(invoke, result, span);
        let body = hir::Block { stmts: Vec::new(), tail: Some(Box::new(invoke)), ty: result };
        self.closure_functions.push(Some(hir::Function {
            name: name.into(),
            generics,
            params: vec![LocalId(0)],
            modes: vec![ast::Mode::Mut],
            fallible: false,
            locals: vec![hir::Local { name: format!("<{name}>"), ty: env_ty, mutable: false, lent: false, span }],
            result,
            body,
            moves: HashSet::new(),
            test: false,
            needs: 0,
            span,
        }));
        let values = values.into_iter().enumerate().map(|(i, a)| (i as u32, a)).collect();
        Self::mk(hir::ExprKind::Record(values), env_ty, span)
    }

    /// `spawn call(...)` as a statement: the task belongs to the block,
    /// which waits for it at its end.
    pub(super) fn spawn_statement(&mut self, cx: &mut FnCx, call: &ast::Expr) -> hir::Stmt {
        let join = self.expr(cx, call, None);
        let fails = self.loses_failure(join.ty);
        // In a loop the block is the iteration, so the tasks would run one
        // at a time: almost never what a loop that spawns wants.
        if !cx.loops.is_empty() {
            let message = "each iteration waits for this task at its end, so the tasks run one at a time; map the values to tasks and `wait()` for the array, as `values.map(value => spawn work(value)).wait()`, or add them to a `Group`, or `spawn detached` lets them run at once without waiting";
            self.diags.warning("W1013", call.span, message);
            let start = Span::new(call.span.start, call.span.start);
            // A task that can fail is let go with its failure on purpose.
            let detached = Span::new(call.span.start + "spawn".len() as u32, call.span.start + "spawn".len() as u32);
            match fails {
                false => self.diags.fix("launch it with `spawn detached`", false, vec![(start, "detached ".into())]),
                true => {
                    let edits = vec![(start, "_ = ".into()), (detached, " detached".into())];
                    self.diags.fix("launch it with `_ = spawn detached`", false, edits)
                }
            }
        }
        if fails {
            self.failure_lost(call, join.ty, false);
        }
        let local = self.hidden_local(cx, join.ty);
        hir::Stmt::Let(local, join)
    }

    /// `spawn detached call(...)`: the task runs on, and nothing waits for
    /// it. Its failure would go nowhere, so one that can fail is said to be
    /// dropped on purpose, `_ = spawn detached ...` (11.11).
    pub(super) fn spawn_detached(&mut self, cx: &mut FnCx, call: &ast::Expr, span: Span, discarded: bool) -> hir::Expr {
        let join = self.spawn(cx, call, span);
        if join.ty == Ty::ERROR {
            return join;
        }
        if !discarded && self.loses_failure(join.ty) {
            let written = ast::Expr { kind: call.kind.clone(), span };
            self.failure_lost(&written, join.ty, true);
        }
        // Detachment belongs to the spawn itself, before it can wait
        // for a place under tasks.limit (11.17).
        let (stmts, join) = Self::call_parts(join);
        let detached = Self::mk(hir::ExprKind::TaskOp(hir::TaskOp::Detach, vec![join]), Ty::UNIT, span);
        Self::with_arguments(stmts, detached)
    }

    /// The code of a span as a message quotes it: on one line, and `...` for
    /// one with a comment, which would hide what follows it there.
    pub(super) fn written_shortly(&self, span: Span) -> String {
        let written = self.sources.slice(span);
        match written.contains('\n') {
            false => written.to_string(),
            true if written.contains("//") || written.contains("/*") => "...".into(),
            true => crate::api::one_line(written),
        }
    }

    /// E1303: a task that can fail, whose `Join` is dropped where it is
    /// made, so that nothing would read its failure (11.9).
    fn failure_lost(&mut self, spawned: &ast::Expr, join: Ty, detached: bool) {
        let call = match &spawned.kind {
            ast::ExprKind::Spawn(call, _) => &**call,
            _ => spawned,
        };
        let name = match &call.kind {
            ast::ExprKind::Call { callee, .. } => match &callee.kind {
                ast::ExprKind::Path(path) => path.last().map(|n| n.name.clone()),
                ast::ExprKind::Field(_, field) => Some(field.name.clone()),
                _ => None,
            },
            _ => None,
        };
        let task = name.map_or("the task".to_string(), |name| format!("the task of `{name}`"));
        let text = self.written_shortly(call.span);
        let unknown = self.where_result(join);
        let message = match detached {
            // A `T` has no failure to pass on or to handle here.
            false if !unknown.is_empty() => format!(
                "{task} may fail{unknown}, and nothing will read its failure: keep its `Join`, as `let job = spawn {text}` and later return `job.wait()`, or discard the failure with `_ = job.wait()`"
            ),
            true if !unknown.is_empty() => format!(
                "{task} may fail{unknown}, and nothing will read its failure: discard it on purpose with `_ = spawn detached ...`"
            ),
            false => format!(
                "{task} may fail, and nothing will read its failure: keep its `Join` and wait for it, as `let job = spawn {text}` and later `job.wait()?`, or handle the failure in the task"
            ),
            true => format!(
                "{task} may fail, and nothing will read its failure: handle it in the task, or discard it on purpose with `_ = spawn detached ...`"
            ),
        };
        self.diags.error("E1303", spawned.span, message);
    }

    /// Whether a checked call is one that captures can make later, rather
    /// than an operation the compiler does in place.
    fn made_by_call(expr: &hir::Expr) -> bool {
        match &expr.kind {
            hir::ExprKind::Call(..) | hir::ExprKind::CallValue(..) | hir::ExprKind::Error => true,
            hir::ExprKind::Arguments(block) => block.tail.as_deref().is_some_and(Self::made_by_call),
            _ => false,
        }
    }

    /// What checking has made so far: closures, diagnostics and templates.
    fn made(&self) -> (usize, usize, usize) {
        (self.closure_functions.len(), self.diags.list.len(), self.types.template_count())
    }

    /// Forgets what a check made since `made`, whose result is dropped to
    /// check the same code again: the closures it made, which nothing
    /// calls, with their templates, which would name the bodies of the
    /// closures the second check makes, and the warnings it gives again.
    fn unmake(&mut self, (closures, diagnostics, templates): (usize, usize, usize)) {
        self.closure_functions.truncate(closures);
        self.diags.list.truncate(diagnostics);
        self.types.forget_closures(templates);
    }

    /// A native operation made of several steps, such as taking a
    /// lock, calling its callback and releasing it. Only evaluation of
    /// the receiver and arguments belongs to the enclosing function; the
    /// rest is checked as the body of a cleanup when it is `deferred`.
    fn invocation(&mut self, cx: &mut FnCx, call: &ast::Expr, deferred: bool) -> hir::Expr {
        let ast::ExprKind::Call { callee, args } = &call.kind else { unreachable!() };
        let kind = ClosureKind { deferred, is_unsafe: false, test: false, infer_error: false };
        // The receiver as `call` resolves it: `a.b.method()` is a path whose
        // receiver is `a.b`, and so is a field of `self`.
        let receiver = match &callee.kind {
            ast::ExprKind::Field(receiver, _) => Some(receiver.span),
            ast::ExprKind::Path(segments)
                if segments.len() > 1
                    && (self.lookup(cx, &segments[0].name).is_some()
                        || self.visible_capture(cx, &segments[0].name)) =>
            {
                Some(segments[0].span.to(segments[segments.len() - 2].span))
            }
            _ => None,
        };
        self.closure_with(cx, (&[], None), None, kind, call.span, |this, inner, _| {
            inner.immediate.extend(receiver);
            inner.immediate.extend(args.iter().map(|arg| arg.value.span));
            let tail = this.expr(inner, call, None);
            hir::Block { stmts: Vec::new(), ty: tail.ty, tail: Some(Box::new(tail)) }
        })
    }

    /// `spawn call(arguments)` (11.11): the callee and arguments are
    /// evaluated now, by value, and a new task makes the call.
    pub(super) fn spawn(&mut self, cx: &mut FnCx, call: &ast::Expr, span: Span) -> hir::Expr {
        self.meta_denied(span, "`spawn`");
        // `std.model`'s own tasks share out its search, and are none of the
        // program's.
        let searching = self.module_paths.get(self.module as usize).is_some_and(|path| path == &["std", "model"]);
        match (self.measuring, self.calling) {
            _ if searching => {}
            (Some(test), _) => _ = self.test_spawns.insert(test),
            (None, Some(caller)) => _ = self.spawning.insert(caller),
            (None, None) => {}
        }
        let ast::ExprKind::Call { args, .. } = &call.kind else {
            let message =
                "`spawn` takes a call, such as `spawn fetch(url)`; put other work in a function and spawn its call";
            self.diags.error("E1611", call.span, message);
            return Self::error_expr(span);
        };
        if let Some(arg) = args.iter().find(|a| a.mode != ast::Mode::Value) {
            let message = format!(
                "a task cannot borrow: remove `{}` to move or copy the value into the task",
                arg.mode.keyword()
            );
            self.diags.error("E1609", arg.span, message);
            return Self::error_expr(span);
        }
        let before = self.error_count();
        let made = self.made();
        let checked = self.expr(cx, call, None);
        // A method the compiler implements in place, as `lock.get()`, is no
        // call it can hand to a task: a closure around it is, made here and
        // called in the task, as the receiver and arguments are given now.
        if !Self::made_by_call(&checked)
            && self.error_count() == before
            && let ast::ExprKind::Call { callee, .. } = &call.kind
            && matches!(callee.kind, ast::ExprKind::Field(..) | ast::ExprKind::Path(_))
        {
            self.unmake(made);
            let closure = self.invocation(cx, call, false);
            if self.types.closure_calls(closure.ty).is_some_and(|(mutates, _)| mutates) {
                let message = "a task cannot borrow: this call changes its receiver in place; make the task return the new value instead";
                self.diags.error("E1609", call.span, message);
                return Self::error_expr(span);
            }
            let called = Self::mk(hir::ExprKind::CallValue(Box::new(closure), Vec::new()), checked.ty, call.span);
            return self.spawn_call(called, span);
        }
        self.spawn_call(checked, span)
    }

    pub(super) fn spawn_call(&mut self, call: hir::Expr, span: Span) -> hir::Expr {
        let (stmts, call) = Self::call_parts(call);
        let stmts = Self::captured(stmts);
        match call.kind {
            hir::ExprKind::Call(_, _, ref args) | hir::ExprKind::CallValue(_, ref args) => {
                if args.iter().any(|a| matches!(a.kind, hir::ExprKind::Loan(_) | hir::ExprKind::Region(..))) {
                    let message = "a task cannot borrow: this call lends a place with `mut` or `var`; make the task return the new value instead";
                    self.diags.error("E1609", span, message);
                    return Self::error_expr(span);
                }
                // What enters the task, and its result that comes back, cross
                // between tasks (16.13).
                let crossing = match &call.kind {
                    hir::ExprKind::CallValue(callee, args) => std::iter::once(&**callee).chain(args).collect(),
                    _ => args.iter().collect::<Vec<_>>(),
                };
                for value in crossing {
                    if let Some(part) = self.types.not_send(value.ty) {
                        let message = format!(
                            "`spawn` moves this value into another task, but it holds {}, which is not `Send`: it stays in the task that has it{}",
                            self.display(part),
                            self.unpublished(part, false)
                        );
                        self.diags.error("E1605", value.span, message);
                        return Self::error_expr(span);
                    }
                }
                if let Some(part) = self.types.not_send(call.ty) {
                    let message = format!(
                        "the task's result goes back to its `Join`, but it holds {}, which is not `Send`{}",
                        self.display(part),
                        self.unpublished(part, false)
                    );
                    self.diags.error("E1605", span, message);
                    return Self::error_expr(span);
                }
                let result = call.ty;
                // A trace names the task by the function it runs.
                let name = match &call.kind {
                    hir::ExprKind::Call(hir::Callee::Fn(id), ..) if (id.0 as usize) < self.signatures.len() => {
                        format!("spawn {}", self.signatures[id.0 as usize].name)
                    }
                    _ => "spawn".to_string(),
                };
                let closure = self.call_closure(call, &name, span);
                let (body, ..) = self.types.closure(closure.ty).expect("a call closure");
                let erased = self.types.intern(TyKind::Fn(Vec::new(), result, false, Vec::new(), false));
                let erased = Self::mk(hir::ExprKind::Erase(Box::new(closure), FnId(body)), erased, span);
                let join = self.types.handle(Handle::Join, result);
                Self::with_arguments(stmts, Self::mk(hir::ExprKind::Spawn(Box::new(erased)), join, span))
            }
            hir::ExprKind::Error => Self::error_expr(span),
            _ => {
                let message = "`spawn` takes a call of a function, method or closure; put this work in a function and spawn its call";
                self.diags.error("E1611", span, message);
                Self::error_expr(span)
            }
        }
    }
}
