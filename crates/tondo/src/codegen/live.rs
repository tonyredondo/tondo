//! Live builds: the slots calls go through, and the tables a reload reads.

use super::*;

/// A live build's slots (toolchain 7.10): the table every call of the
/// program's functions goes through, the slot of each function, and its
/// identity; and what the image registers with the runtime.
pub(super) struct LiveCodegen {
    pub(super) slots: DataId,
    pub(super) info: DataId,
    pub(super) slot_of: Vec<u32>,
    pub(super) identities: Vec<String>,
    /// Each compiled function's code, hashed, by its function.
    pub(super) code: HashMap<FuncId, u64>,
    /// For a patch: the types whose identity the running program holds,
    /// and the number its debugger's sites start from; and the code the
    /// program runs, hashed, by identity, which a patch leaves where it is
    /// unless it changes.
    pub(super) patch: Option<(Vec<String>, u32)>,
    pub(super) known: HashMap<String, u64>,
    /// A patch's conversions, and the release glue of what each converts
    /// from and to; and of those that convert what values with identity
    /// hold, the identity of the old type, and the new one's size and
    /// alignment, release and visit glue.
    pub(super) conversions: Vec<(FuncId, Option<FuncId>, Option<FuncId>)>,
    pub(super) objects: Vec<LiveObject>,
    /// The word of each function's first site, the function, and the
    /// site's number in the build.
    pub(super) sites: Vec<(DataId, usize, usize)>,
    /// The site of each point that has a probe, by function and point.
    pub(super) point_sites: HashMap<(usize, u32), u32>,
    /// What each point's state is in its function, as `point_layout` lays
    /// it out, by function and point.
    pub(super) layouts: HashMap<(usize, u32), StateLayout>,
    /// The parameter that a frame may have given away at each point, which
    /// a restart could not pass again, by function and point.
    given: HashMap<(usize, u32), String>,
    /// The number of each context in the program's tables, and of each of
    /// its fields; and a patch's function that registers its contexts.
    pub(super) contexts: Vec<(u32, Vec<u32>)>,
    pub(super) register: Option<FuncId>,
    pub(super) called: Called,
}

/// What the code of a build may call: a function of the program, or glue.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Callable {
    Function(FnId),
    Glue(FuncId),
}

/// What the code of each function and of each glue calls, as the code was
/// made, and of which statement: a reload asks it what old code may run, as
/// the `Display` that the glue of a collection calls.
#[derive(Default)]
pub(super) struct Called {
    /// Whose code is being made, and the statement, none for what belongs to
    /// no one of them.
    of: Option<Callable>,
    pub(super) at: Option<(u32, u32)>,
    calls: HashMap<Callable, ByStatement>,
    /// The questions asked and the calls each looked at, which a test holds
    /// to the size of a function.
    #[cfg(test)]
    work: std::cell::Cell<usize>,
}

/// What a function's code or a piece of glue's calls, by statement, each once.
type ByStatement = HashMap<Option<(u32, u32)>, HashSet<Callable>>;

impl Called {
    pub(super) fn add(&mut self, called: Callable) {
        if let Some(of) = self.of {
            self.calls.entry(of).or_default().entry(self.at).or_default().insert(called);
        }
    }

    /// The functions that a function's code calls, itself or through glue:
    /// in all of it, or in one statement and in what is of none.
    fn functions(&self, index: usize, statement: Option<(u32, u32)>) -> std::collections::BTreeSet<u32> {
        let mut found = std::collections::BTreeSet::new();
        let (mut seen, mut next) = (HashSet::new(), Vec::new());
        #[cfg(test)]
        self.work.set(self.work.get() + 1);
        if let Some(own) = self.calls.get(&Callable::Function(FnId(index as u32))) {
            match statement {
                Some(_) => next.extend([None, statement].iter().filter_map(|at| own.get(at)).flatten()),
                None => next.extend(own.values().flatten()),
            }
        }
        while let Some(called) = next.pop() {
            #[cfg(test)]
            self.work.set(self.work.get() + 1);
            match called {
                Callable::Function(id) => _ = found.insert(id.0),
                Callable::Glue(_) if seen.insert(called) => {
                    next.extend(self.calls.get(&called).into_iter().flat_map(HashMap::values).flatten());
                }
                Callable::Glue(_) => {}
            }
        }
        found
    }
}

impl LiveCodegen {
    pub(super) fn new(
        module: &mut ObjectModule,
        build: &mut crate::live::Build,
        bodies: &[Body],
        types: &Types,
        contexts: &[(crate::hir::ContextFns, Ty)],
    ) -> Result<LiveCodegen, String> {
        if build.capacity == 0 {
            build.capacity = crate::live::capacity(bodies.len());
        }
        let used = build.patch.as_ref().map_or(0, |base| base.used);
        let mut next = build.slots.values().max().map_or(0, |&slot| slot + 1).max(used);
        let mut seen: HashMap<String, u32> = HashMap::new();
        let (mut slot_of, mut identities) = (Vec::new(), Vec::new());
        // A closure is its function's n-th of so many: an edit that adds
        // or removes one makes them all others.
        let mut closures: HashMap<&str, (u32, u32)> = HashMap::new();
        for body in bodies.iter().filter(|b| b.name.starts_with("closure in ")) {
            closures.entry(&body.name).or_default().1 += 1;
        }
        for body in bodies {
            let params: Vec<String> = body
                .params
                .iter()
                .zip(&body.loans)
                .enumerate()
                .map(|(place, (param, &loan))| {
                    // Who lets go of a value is a part of how it is passed:
                    // code that lends one calls no code that takes it.
                    let ty = body.locals[param.0 as usize];
                    let taken = body.takes.get(place).copied().unwrap_or(false);
                    let lent = types.needs_drop(ty) && !types.is_copy(ty) && !taken;
                    let how = if loan {
                        "mut "
                    } else if lent {
                        "ref "
                    } else {
                        ""
                    };
                    format!("{how}{}", types.display(ty))
                })
                .collect();
            let name = match closures.get_mut(body.name.as_str()) {
                Some((ordinal, total)) => {
                    *ordinal += 1;
                    format!("{} {ordinal}/{total}", body.name)
                }
                None => body.name.clone(),
            };
            let mut signature: Vec<Ty> = body.params.iter().map(|p| body.locals[p.0 as usize]).collect();
            signature.push(body.result);
            let digest = crate::live::shape_digest(types, &signature);
            let base = format!("{name}({}): {}", params.join(", "), types.display(body.result));
            let base = if digest.is_empty() { base } else { format!("{base} @{digest}") };
            build.holds.entry(body.name.clone()).or_default().extend(crate::live::held(types, &body.locals, false));
            // Closures share a name: the first of a function keeps it.
            let count = seen.entry(base.clone()).or_insert(0);
            let identity = if *count == 0 { base } else { format!("{base} #{count}") };
            *count += 1;
            let slot = *build.slots.entry(identity.clone()).or_insert_with(|| {
                next += 1;
                next - 1
            });
            if slot >= build.capacity {
                return Err("this live build has no room for more functions: start it again".into());
            }
            slot_of.push(slot);
            identities.push(identity);
        }
        let contexts = contexts.iter().map(|(fns, record)| crate::live::context(types, fns, *record)).collect();
        let contexts = crate::live::numbered(&mut build.contexts, contexts);
        // A patch uses the running program's slots, and says how to set them.
        let (linkage, info) = match build.patch.is_some() {
            true => (Linkage::Import, "tondo_patch"),
            false => (Linkage::Local, "tondo_live"),
        };
        let slots = module.declare_data("tondo_live_slots", linkage, true, false).map_err(|e| e.to_string())?;
        let info = module.declare_data(info, Linkage::Local, false, false).map_err(|e| e.to_string())?;
        let patch = build.patch.as_ref().map(|base| (base.data.clone(), base.sites));
        let known = build.patch.as_ref().map(|base| base.code.clone()).unwrap_or_default();
        Ok(LiveCodegen {
            slots,
            info,
            slot_of,
            identities,
            code: HashMap::new(),
            patch,
            known,
            conversions: Vec::new(),
            objects: Vec::new(),
            sites: Vec::new(),
            point_sites: HashMap::new(),
            layouts: HashMap::new(),
            given: (bodies.iter().enumerate())
                .flat_map(|(index, body)| {
                    let first = |point: &crate::mir::Point| Some(called(types, body, *point.given.first()?));
                    (0u32..).zip(&body.points).filter_map(move |(at, point)| Some(((index, at), first(point)?)))
                })
                .collect(),
            contexts,
            register: None,
            called: Called::default(),
        })
    }

    /// The first parameter that a frame may have given away at each site
    /// where it may have given one.
    pub(super) fn given_at(&self) -> HashMap<u32, &str> {
        self.given.iter().filter_map(|(point, name)| Some((*self.point_sites.get(point)?, name.as_str()))).collect()
    }

    /// The sites whose probe a point follows, which restarts the frame when
    /// the probe says so.
    pub(super) fn sited(&self) -> HashSet<u32> {
        self.point_sites.values().copied().collect()
    }
}

/// Something `body` owns of what it was called with, in words.
fn called(types: &Types, body: &Body, argument: crate::mir::Argument) -> String {
    let param = body.params[argument.param as usize].0 as usize;
    match argument.capture {
        Some(capture) => {
            let captures = types.captures(body.locals[param]);
            format!("`{}`, which its closure captured,", captures[capture as usize].name)
        }
        None => match &body.names[param] {
            Some(name) => format!("its parameter `{name}`"),
            None => format!("its parameter {}", argument.param + 1),
        },
    }
}

/// Its key across versions, by its place: a frame passes on what it was
/// called with in order, whatever the names are now.
fn argument_key(argument: crate::mir::Argument) -> String {
    match argument.capture {
        Some(capture) => format!("@{}.{capture}", argument.param),
        None => format!("@{}", argument.param),
    }
}

/// What a live build's code hashes see of the names it refers to.
pub(super) struct Labels {
    pub(super) functions: HashMap<FuncId, String>,
    pub(super) data: HashMap<DataId, String>,
}

/// A hash of a function's code and of what it refers to.
pub(super) fn code_hash(code: &Compiled, labels: &Labels) -> u64 {
    use cranelift_module::ModuleRelocTarget;
    let mut parts: Vec<Vec<u8>> = vec![code.bytes.clone()];
    for reloc in &code.relocs {
        let target = match &reloc.name {
            ModuleRelocTarget::User { namespace: 0, index } => {
                labels.functions.get(&FuncId::from_u32(*index)).cloned().unwrap_or_default()
            }
            ModuleRelocTarget::User { index, .. } => {
                labels.data.get(&DataId::from_u32(*index)).cloned().unwrap_or_default()
            }
            other => format!("{other:?}"),
        };
        parts.push(format!("{} {:?} {} {target}", reloc.offset, reloc.kind, reloc.addend).into_bytes());
    }
    let parts: Vec<&[u8]> = parts.iter().map(Vec::as_slice).collect();
    u64::from_str_radix(&crate::driver::fingerprint(&parts), 16).unwrap_or(0)
}

impl Codegen<'_> {
    /// Whose code is made from here on, in a live build.
    pub(super) fn made_for(&mut self, of: Option<Callable>) {
        if let Some(live) = &mut self.live {
            (live.called.of, live.called.at) = (of, None);
        }
    }

    /// What a live build's manifest keeps of each function's points, for a
    /// patch to move frames from one version's to another's: a hash of each
    /// of the function's lines, which says what lines stay the same, and of
    /// each point its line among them, what it is, its site and what its
    /// state holds, with each local's name across versions.
    pub(super) fn live_points(&mut self, build: &mut crate::live::Build, bodies: &[Body]) {
        let live = self.live.take().expect("a live build");
        let mut functions = serde_json::Map::new();
        for (index, body) in bodies.iter().enumerate() {
            let placed: Vec<(u32, &crate::mir::Point)> = (0u32..)
                .zip(&body.points)
                .filter(|(number, point)| point.span != Span::default() && live.layouts.contains_key(&(index, *number)))
                .collect();
            // The functions it calls and those it takes as values, and the
            // types it reaches in what a reload converts in place: what its
            // code may read if it goes on after a reload.
            let (calls, values) = (live.called.functions(index, None), crate::live::taken(body));
            let named = |ids: &std::collections::BTreeSet<u32>| -> Vec<&String> {
                ids.iter().map(|&id| &live.identities[id as usize]).collect()
            };
            let reaches = crate::live::held(self.types, &body.locals, true);
            let Some(&(_, first)) = placed.first() else {
                if !(reaches.is_empty() && calls.is_empty() && values.is_empty()) {
                    let entry =
                        serde_json::json!({ "reaches": reaches, "uses": named(&calls), "takes": named(&values) });
                    functions.insert(live.identities[index].clone(), entry);
                }
                continue;
            };
            let lines: Vec<usize> = placed.iter().map(|(_, p)| self.sources.position(p.span.start).1).collect();
            let (top, bottom) = (*lines.iter().min().expect("a point"), *lines.iter().max().expect("a point"));
            let text = &self.sources.file_of(first.span.start).text;
            let hashes: Vec<u64> =
                text.lines().skip(top - 1).take(bottom - top + 1).map(crate::live::line_hash).collect();
            // A closure's lines and its own text, which tell which closure
            // it is when the number of its function's changes.
            let shown: Vec<&str> = text.lines().skip(top - 1).take(bottom - top + 1).map(str::trim).collect();
            let shown = body.name.starts_with("closure in ").then(|| shown.join("\n"));
            let own = shown.is_some().then(|| self.sources.slice(body.span));
            let mut points = Vec::new();
            for (&(number, point), line) in placed.iter().zip(&lines) {
                let (items, size) = &live.layouts[&(index, number)];
                let mut items: Vec<_> = items.iter().collect();
                items.sort_by_key(|(local, ..)| local.0);
                // Bindings of one name live at once are told apart by order.
                let mut named: HashMap<&str, u32> = HashMap::new();
                let state: Vec<serde_json::Value> = items
                    .into_iter()
                    .filter_map(|(local, kept, offset, bytes)| {
                        let key = match &body.origins[local.0 as usize] {
                            Origin::Named(name) => {
                                let rank = named.entry(name).or_insert(0);
                                *rank += 1;
                                format!("{name}/{}", *rank - 1)
                            }
                            Origin::Made(path, made) => format!("#{}/{made}", crate::live::path_text(path)),
                            Origin::Param(_) => return None,
                        };
                        let ty = body.locals[local.0 as usize];
                        let mut item = serde_json::json!({
                            "key": key,
                            "type": crate::live::describe(self.types, ty, &mut build.structures),
                            "lent": matches!(kept, StateKept::Pointer(_)),
                            "owned": self.types.needs_drop(ty),
                            "offset": offset,
                            "size": bytes,
                        });
                        // Said only where it is so, as it rarely is.
                        let (gone, holed) = (("gone", &point.gone), ("holed", &point.holed));
                        for (said, locals) in [gone, holed, ("spent", &point.spent), ("unread", &point.unread)] {
                            if locals.contains(local) {
                                item[said] = true.into();
                            }
                        }
                        Some(item)
                    })
                    .collect();
                let mut made = serde_json::json!({
                    "point": number,
                    "line": line - top,
                    "kind": point.kind,
                    "path": crate::live::path_text(&point.path),
                    "defers": point.defers,
                    "binds": point.binds,
                    "reads": point.reads,
                    "changes": point.changes,
                    "waits": point.waits,
                    "loops": point.loops,
                    "entry_of": point.entry_of,
                    "runs": point.runs,
                    "site": live.point_sites.get(&(index, number)),
                    "size": size,
                    "state": state,
                });
                // As few functions own what they are called with.
                for (said, arguments) in [("given", &point.given), ("needs", &point.needs)] {
                    if !arguments.is_empty() {
                        made[said] = arguments.iter().map(|&argument| argument_key(argument)).collect();
                    }
                }
                points.push(made);
            }
            let file = self.sources.position(first.span.start).0;
            // How its frames get their parameters, which a frame that moves
            // to a function of another identity passes converted; and its
            // result, which the old caller takes.
            let params: Vec<serde_json::Value> = body
                .params
                .iter()
                .zip(&body.loans)
                .enumerate()
                .map(|(place, (param, &loan))| {
                    let ty = body.locals[param.0 as usize];
                    let class = match self.class(ty) {
                        Class::Zero => "zero",
                        Class::Scalar(_) => "scalar",
                        Class::Memory => "memory",
                    };
                    let key = crate::live::describe(self.types, ty, &mut build.structures);
                    let size = self.layout(ty).size;
                    let own = body.takes.get(place).copied().unwrap_or(false);
                    serde_json::json!({ "type": key, "loan": loan, "own": own, "class": class, "size": size })
                })
                .collect();
            let result = crate::live::describe(self.types, body.result, &mut build.structures);
            // A closure's frame works on its captures, through its first
            // parameter; one that changes them or gives them away works on
            // the closure's own, which a copy cannot stand for.
            let (mutates, consumes) = body
                .params
                .first()
                .and_then(|env| self.types.closure_calls(body.locals[env.0 as usize]))
                .unwrap_or_default();
            // What it may give away of what it is called with, in words.
            let owns = crate::mir::Argument::owned(self.types, &body.params, &body.takes, &body.locals, &body.names)
                .into_iter();
            let owns: serde_json::Map<String, serde_json::Value> =
                owns.map(|argument| (argument_key(argument), called(self.types, body, argument).into())).collect();
            let returns = match self.class(body.result) {
                Class::Zero => "zero",
                Class::Scalar(_) => "scalar",
                Class::Memory => "memory",
            };
            // Each call a frame may be in: what the rest of its statement
            // reaches through values with identity, and for a wait, whether
            // its statement can start again.
            let sited = |point| live.point_sites.contains_key(&(index, point));
            let past = |point| (!sited(point)).then(|| body.points[point as usize].continues);
            let called = |block, at| live.called.functions(index, Some((block, at)));
            let mut sites: Vec<serde_json::Value> = crate::live::touches(self.types, &body.locals, &body.blocks, &past, &called)
                .into_iter()
                .map(|(span, touches, after, next)| {
                    let (_, line, column) = self.sources.position(span.start);
                    let again = body.pauses.iter().find(|(at, _)| *at == span).map(|&(_, again)| again);
                    let mut call =
                        serde_json::json!({ "line": line, "column": column, "touches": touches, "next": next, "again": again });
                    if !after.is_empty() {
                        call["uses"] = serde_json::json!(named(&after));
                    }
                    call
                })
                .collect();
            sites.dedup();
            let entry = serde_json::json!({
                "calls": sites,
                "reaches": reaches,
                "uses": named(&calls),
                "takes": named(&values),
                "file": file,
                "top": top,
                "body": [body.name, body.span.start],
                "lines": hashes,
                "points": points,
                "params": params,
                "owns": owns,
                "result": result,
                "mutates": mutates,
                "consumes": consumes,
                "returns": returns,
                "result_size": self.layout(body.result).size,
                "text": shown,
                "own": own,
            });
            functions.insert(live.identities[index].clone(), entry);
        }
        build.points = functions;
        self.live = Some(live);
    }

    /// A live build's tables (toolchain 7.10): the slots, each pointing at
    /// its function; the runtime's functions, the functions of C the
    /// program calls and the identities of its types, which a patch reaches
    /// by their place; and what the image registers with the runtime.
    pub(super) fn live_tables(&mut self, build: &mut crate::live::Build, trace: DataId) -> Result<(), String> {
        let live = self.live.take().expect("a live build");
        build.code = live
            .identities
            .iter()
            .enumerate()
            .filter_map(|(index, identity)| live.code.get(&self.functions[index]).map(|&h| (identity.clone(), h)))
            .collect();
        let base = live.patch.as_ref().map_or(0, |(_, sites)| *sites as u64);
        for &(id, _, first) in &live.sites {
            let mut word = DataDescription::new();
            word.define((base + first as u64).to_le_bytes().to_vec().into_boxed_slice());
            word.set_align(8);
            self.module.define_data(id, &word).map_err(|e| e.to_string())?;
        }
        if let Some((known, sites)) = &live.patch {
            return self.patch_table(build, &live, known.len(), *sites, trace);
        }
        let mut slots = DataDescription::new();
        slots.define(vec![0u8; build.capacity as usize * 8].into_boxed_slice());
        slots.set_align(8);
        for (index, &slot) in live.slot_of.iter().enumerate() {
            let function = self.module.declare_func_in_data(self.functions[index], &mut slots);
            slots.write_function_addr(slot * 8, function);
        }
        self.module.define_data(live.slots, &slots).map_err(|e| e.to_string())?;
        let runtime = self.address_table("tondo_live_runtime", &build.runtime)?;
        // What Cranelift calls itself, besides what the program calls.
        let mut c: Vec<String> = self.c_functions.keys().cloned().collect();
        c.extend(["memcpy", "memmove", "memset", "memcmp"].map(String::from));
        c.sort();
        c.dedup();
        build.c = c;
        let c = self.address_table("tondo_live_c", &build.c)?;
        let mut identities: Vec<(String, DataId)> =
            self.identities.iter().map(|(&ty, &id)| (self.identity_key(ty), id)).collect();
        identities.sort();
        build.data = identities.iter().map(|(name, _)| name.clone()).collect();
        // With room for the types patches add.
        let room = identities.len() + 1024;
        let data =
            self.module.declare_data("tondo_live_data", Linkage::Local, true, false).map_err(|e| e.to_string())?;
        let mut table = DataDescription::new();
        table.define(vec![0u8; room * 8].into_boxed_slice());
        table.set_align(8);
        for (index, (_, id)) in identities.iter().enumerate() {
            let identity = self.module.declare_data_in_data(*id, &mut table);
            table.write_data_addr(index as u32 * 8, identity, 0);
        }
        self.module.define_data(data, &table).map_err(|e| e.to_string())?;
        build.sites = self.debug_sites.len() as u32;
        let id = self.string(&build.id);
        let used = live.slot_of.iter().max().map_or(0, |&slot| slot as u64 + 1);
        let words: [(u64, Option<DataId>); 12] = [
            (0, Some(live.slots)),
            (build.capacity as u64, None),
            (used.max(build.slots.values().max().map_or(0, |&s| s as u64 + 1)), None),
            (0, Some(runtime)),
            (build.runtime.len() as u64, None),
            (0, Some(c)),
            (build.c.len() as u64, None),
            (0, Some(data)),
            (build.data.len() as u64, None),
            (room as u64, None),
            (0, Some(id)),
            (build.sites as u64, None),
        ];
        let mut info = DataDescription::new();
        info.define(words.iter().flat_map(|(value, _)| value.to_le_bytes()).collect::<Vec<u8>>().into_boxed_slice());
        info.set_align(8);
        for (index, (_, target)) in words.iter().enumerate() {
            if let Some(target) = target {
                let target = self.module.declare_data_in_data(*target, &mut info);
                info.write_data_addr(index as u32 * 8, target, 0);
            }
        }
        self.module.define_data(live.info, &info).map_err(|e| e.to_string())?;
        Ok(())
    }

    /// The function of a patch that registers the contexts of its code, which
    /// the runtime calls as it applies the patch.
    pub(super) fn patch_contexts(
        &mut self,
        context: &mut cranelift_codegen::Context,
        fbc: &mut FunctionBuilderContext,
    ) -> Result<FuncId, String> {
        let signature = self.module.make_signature();
        let id =
            self.module.declare_function("tondo_contexts", Linkage::Local, &signature).map_err(|e| e.to_string())?;
        context.func.signature = signature;
        context.func.name = UserFuncName::user(1, 2);
        let fb = FunctionBuilder::new(&mut context.func, fbc);
        let mut e = Emit::new(self, fb);
        let block = e.fb.create_block();
        e.fb.switch_to_block(block);
        e.register_contexts();
        e.fb.ins().return_(&[]);
        e.fb.seal_all_blocks();
        let config = e.cg.module.isa().frontend_config();
        e.fb.finalize(config);
        self.live.as_mut().expect("a live build").register = Some(id);
        Ok(id)
    }

    /// A patch's table, which the runtime reads once it maps the patch:
    /// its tables of stack traces and of the debugger's probes, the site
    /// its probes number from, then the slots it sets and the identities
    /// of the types it adds.
    pub(super) fn patch_table(
        &mut self,
        build: &mut crate::live::Build,
        live: &LiveCodegen,
        known: usize,
        sites: u32,
        trace: DataId,
    ) -> Result<(), String> {
        let mut added: Vec<(String, DataId)> = self
            .identities
            .iter()
            .filter(|(_, id)| self.module.declarations().get_data_decl(**id).linkage != Linkage::Import)
            .map(|(&ty, &id)| (self.identity_key(ty), id))
            .collect();
        added.sort();
        // The functions whose code changes or is new: the others go on
        // running the code the program has, whose frames a later patch
        // moves as it knows their points.
        let set: Vec<usize> = (0..live.slot_of.len())
            .filter(|&index| live.known.get(&live.identities[index]) != live.code.get(&self.functions[index]))
            .collect();
        let start = 40 + set.len() * 16;
        // Then the conversions: their count, and each one's function and
        // the release glue of what it converts from and to.
        let conversions = start + added.len() * 16;
        // Then what values with identity hold that converts: the count, and
        // each one's conversion, old identity, new size and alignment, and
        // release and visit glue.
        let objects = conversions + 8 + live.conversions.len() * 24;
        // Then the function that registers its contexts, or zero.
        let contexts = objects + 8 + live.objects.len() * 56;
        let mut bytes = vec![0u8; contexts + 8];
        bytes[conversions..conversions + 8].copy_from_slice(&(live.conversions.len() as u64).to_le_bytes());
        bytes[objects..objects + 8].copy_from_slice(&(live.objects.len() as u64).to_le_bytes());
        for (index, &(conversion, _, _, size, align, _, _)) in live.objects.iter().enumerate() {
            let at = objects + 8 + index * 56;
            bytes[at..at + 8].copy_from_slice(&(conversion as u64).to_le_bytes());
            bytes[at + 24..at + 32].copy_from_slice(&(size as u64).to_le_bytes());
            bytes[at + 32..at + 40].copy_from_slice(&(align as u64).to_le_bytes());
        }
        bytes[16..24].copy_from_slice(&(sites as u64).to_le_bytes());
        bytes[24..32].copy_from_slice(&(set.len() as u64).to_le_bytes());
        bytes[32..40].copy_from_slice(&(added.len() as u64).to_le_bytes());
        for (at, &index) in set.iter().enumerate() {
            bytes[40 + at * 16..48 + at * 16].copy_from_slice(&(live.slot_of[index] as u64).to_le_bytes());
        }
        for index in 0..added.len() {
            let at = start + index * 16;
            bytes[at..at + 8].copy_from_slice(&((known + index) as u64).to_le_bytes());
        }
        let mut table = DataDescription::new();
        table.define(bytes.into_boxed_slice());
        table.set_align(8);
        let trace = self.module.declare_data_in_data(trace, &mut table);
        table.write_data_addr(0, trace, 0);
        if let Some(debug) = self.debug {
            let debug = self.module.declare_data_in_data(debug, &mut table);
            table.write_data_addr(8, debug, 0);
        }
        for (at, &index) in set.iter().enumerate() {
            let function = self.module.declare_func_in_data(self.functions[index], &mut table);
            table.write_function_addr((48 + at * 16) as u32, function);
        }
        for (index, (name, id)) in added.iter().enumerate() {
            let identity = self.module.declare_data_in_data(*id, &mut table);
            table.write_data_addr((start + index * 16 + 8) as u32, identity, 0);
            build.data.push(name.clone());
        }
        if let Some(register) = live.register {
            let register = self.module.declare_func_in_data(register, &mut table);
            table.write_function_addr(contexts as u32, register);
        }
        for (index, &(convert, from, to)) in live.conversions.iter().enumerate() {
            let at = conversions + 8 + index * 24;
            for (offset, function) in [(0, Some(convert)), (8, from), (16, to)] {
                if let Some(function) = function {
                    let function = self.module.declare_func_in_data(function, &mut table);
                    table.write_function_addr((at + offset) as u32, function);
                }
            }
        }
        for (index, &(_, from, to, _, _, release, visit)) in live.objects.iter().enumerate() {
            let at = objects + 8 + index * 56;
            for (offset, identity) in [(8, from), (16, to)] {
                let identity = self.module.declare_data_in_data(identity, &mut table);
                table.write_data_addr((at + offset) as u32, identity, 0);
            }
            for (offset, function) in [(40, release), (48, visit)] {
                if let Some(function) = function {
                    let function = self.module.declare_func_in_data(function, &mut table);
                    table.write_function_addr((at + offset) as u32, function);
                }
            }
        }
        self.module.define_data(live.info, &table).map_err(|e| e.to_string())?;
        build.sites = sites + self.debug_sites.len() as u32;
        Ok(())
    }

    /// A table of the addresses of functions by name: those the program
    /// declares, or others as imports.
    pub(super) fn address_table(&mut self, name: &str, functions: &[String]) -> Result<DataId, String> {
        use cranelift_module::FuncOrDataId;
        let id = self.module.declare_data(name, Linkage::Local, false, false).map_err(|e| e.to_string())?;
        let mut table = DataDescription::new();
        table.define(vec![0u8; functions.len().max(1) * 8].into_boxed_slice());
        table.set_align(8);
        for (index, function) in functions.iter().enumerate() {
            let offset = index as u32 * 8;
            match self.module.get_name(function) {
                Some(FuncOrDataId::Data(data)) => {
                    let data = self.module.declare_data_in_data(data, &mut table);
                    table.write_data_addr(offset, data, 0);
                }
                found => {
                    let func = match found {
                        Some(FuncOrDataId::Func(func)) => func,
                        _ => {
                            let signature = self.module.make_signature();
                            self.module
                                .declare_function(function, Linkage::Import, &signature)
                                .map_err(|e| e.to_string())?
                        }
                    };
                    let func = self.module.declare_func_in_data(func, &mut table);
                    table.write_function_addr(offset, func);
                }
            }
        }
        self.module.define_data(id, &table).map_err(|e| e.to_string())?;
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mir::{BlockData, BlockId, Const, Local, Operand, Place, Rvalue, Statement, Terminator};

    fn made(rvalue: Rvalue, start: u32) -> Statement {
        Statement::Assign(Place::local(Local(0)), Box::new(rvalue), Span { start, end: start + 1 })
    }

    fn call(start: u32) -> Statement {
        made(Rvalue::Call(crate::hir::Callee::Fn(FnId(1)), Vec::new()), start)
    }

    /// What a function of one statement asks of its calls: `calls` of them, in
    /// blocks of ten that branch over one another, as an expression
    /// of many parts that may fail does.
    fn asked(calls: u32) -> (usize, usize) {
        let mut called = Called { of: Some(Callable::Function(FnId(0))), ..Called::default() };
        let blocks: Vec<BlockData> = (0..calls / 10)
            .map(|block| {
                let stmts = (0..10).map(|at| {
                    called.at = Some((block, at));
                    called.add(Callable::Function(FnId(1 + (block + at) % 5)));
                    called.add(Callable::Glue(FuncId::from_u32(at % 3)));
                    call(block * 10 + at)
                });
                let stmts = stmts.collect();
                let to = |next: u32| BlockId((block + next).min(calls / 10 - 1));
                let terminator = match block + 1 == calls / 10 {
                    true => Terminator::Return(Operand::Const(Const::Unit)),
                    false => Terminator::Branch(Operand::Const(Const::Bool(true)), to(1), to(2)),
                };
                BlockData { stmts, terminator }
            })
            .collect();
        for glue in 0..3 {
            called.of = Some(Callable::Glue(FuncId::from_u32(glue)));
            called.at = None;
            called.add(Callable::Function(FnId(6 + glue)));
        }
        let of = |block, at| called.functions(0, Some((block, at)));
        let sites = crate::live::touches(&Types::default(), &[Ty::INT], &blocks, &|_| None, &of);
        // The first may go on to every function, and the last to none.
        assert_eq!(sites[0].2, (1..9).collect());
        assert!(sites[sites.len() - 1].2.is_empty());
        (sites.len(), called.work.get())
    }

    /// Eight times the calls is eight times the work, and not its square or
    /// its cube: a derived `reflectDescription` is one statement of thousands
    /// of calls, whose build took twenty minutes.
    #[test]
    fn what_a_statement_calls_is_asked_in_its_size() {
        let ((few, small), (many, large)) = (asked(200), asked(1600));
        assert_eq!((few, many), (200, 1600));
        assert!(large <= small * 9, "{small} steps for {few} calls, and {large} for {many}");
    }

    /// What is left after each call where a loop comes back, block 1 to 2 and
    /// back, past a restart without a probe, in 3, and up to one with it, in 4.
    /// What a call calls is ten times its block and its place there.
    #[test]
    fn a_call_is_told_what_is_left_of_its_statement() {
        let block = |index: u32, restart: Option<u32>, terminator| {
            let mut stmts = vec![call(index * 10)];
            if let Some(point) = restart {
                stmts.extend([made(Rvalue::Restart(point), index * 10 + 1), call(index * 10 + 2)]);
            }
            BlockData { stmts, terminator }
        };
        let end = || Terminator::Return(Operand::Const(Const::Unit));
        let blocks = [
            block(0, None, Terminator::Goto(BlockId(1))),
            block(1, None, Terminator::Branch(Operand::Const(Const::Bool(true)), BlockId(2), BlockId(3))),
            block(2, None, Terminator::Goto(BlockId(1))),
            block(3, Some(0), end()),
            block(4, Some(1), Terminator::Goto(BlockId(5))),
            block(5, None, end()),
        ];
        let of = |block: u32, at: u32| std::collections::BTreeSet::from([block * 10 + at]);
        let past = |point| (point == 0).then_some(BlockId(4));
        let sites = crate::live::touches(&Types::default(), &[Ty::INT], &blocks, &past, &of);
        let told: Vec<(u32, Vec<u32>, Vec<u32>)> = sites
            .into_iter()
            .map(|(span, _, calls, points)| (span.start, calls.into_iter().collect(), points.into_iter().collect()))
            .collect();
        let round = vec![10, 20, 30, 40];
        let expected = [
            (0, round.clone(), vec![1]),
            (10, round.clone(), vec![1]),
            (20, round, vec![1]),
            (30, vec![40], vec![1]),
            (32, vec![], vec![]),
            (40, vec![], vec![1]),
            (42, vec![50], vec![]),
            (50, vec![], vec![]),
        ];
        assert_eq!(told, expected);
    }
}
