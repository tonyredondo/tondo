//! Calls: direct, indirect, of the runtime and that may fail.

use super::*;

impl<'a, 'b> FnCodegen<'a, 'b> {
    pub(super) fn call(&mut self, callee: Callee, args: &[Operand], result: Option<ir::Value>) -> Option<ir::Value> {
        if let Callee::Extern(id) = callee {
            let declared = &self.e.cg.externs()[id as usize];
            let (params, result_ty, symbol) = (declared.params.clone(), declared.result, declared.symbol.clone());
            return self.c_call(CTarget::Symbol(symbol), &params, result_ty, args, result);
        }
        // A frame that moves passes its parameters, and where the result
        // goes, from where the runtime says, a word each.
        let moved = self.osr_params.take();
        let result = match (moved, result) {
            (Some(base), Some(_)) => Some(self.e.fb.ins().load(POINTER, flags(), base, 0)),
            _ => result,
        };
        let mut values: Vec<ir::Value> = result.into_iter().collect();
        let moved_word = |fb: &mut FunctionBuilder, index: usize, ty: ir::Type| {
            moved.map(|base| fb.ins().load(ty, flags(), base, (index as i32 + 1) * 8))
        };
        let loans = match callee {
            Callee::Fn(id) => self.e.cg.loans(id),
            Callee::Std(_) => Vec::new(),
            Callee::Trait(..) | Callee::Extern(_) => unreachable!("handled before"),
        };
        let mut spilled = Vec::new();
        for (index, arg) in args.iter().enumerate() {
            if loans.get(index).copied().unwrap_or(false) {
                let Operand::Copy(place) = arg else { unreachable!("a loan is a place") };
                let address = self.loan_address(place, &mut spilled);
                values.push(moved_word(&mut self.e.fb, index, POINTER).unwrap_or(address));
                continue;
            }
            match self.operand(arg) {
                Val::Scalar(value) => {
                    let ty = self.e.fb.func.dfg.value_type(value);
                    values.push(moved_word(&mut self.e.fb, index, ty).unwrap_or(value));
                }
                Val::Memory(value) => values.push(moved_word(&mut self.e.fb, index, POINTER).unwrap_or(value)),
                Val::Zero => {}
            }
        }
        // The region a copy that takes its caller's is given.
        if let (Callee::Fn(_), Some(region)) = (callee, self.pass_region.take()) {
            values.push(region);
        }
        let result = match callee {
            Callee::Fn(id) => {
                let state = self.osr_arg.take();
                match self.unwind_to.filter(|_| state.is_none() && self.e.cg.slot_of(id).is_none()) {
                    Some(unwind) => {
                        let func = self.e.cg.direct(id);
                        let callee = self.e.cg.declare_func_in_func(func, self.e.fb.func);
                        self.try_call(Called::Direct(callee), &values, unwind, &spilled)
                    }
                    None => {
                        let call = call_body_with(self.e.cg, &mut self.e.fb, id, &values, state);
                        self.e.fb.inst_results(call).first().copied()
                    }
                }
            }
            Callee::Std(StdFn::ConsolePrint) => self.e.call_rt(Rt::ConsolePrint, &values),
            Callee::Std(StdFn::ConsolePrintln) => self.e.call_rt(Rt::ConsolePrintln, &values),
            Callee::Std(StdFn::ConsoleSet(index)) => {
                let index = self.e.fb.ins().iconst(types::I64, index as i64);
                self.e.call_rt(Rt::ConsoleSet, &[index, values[0]])
            }
            Callee::Std(StdFn::Number(_)) => unreachable!("assigned by `number`"),
            Callee::Std(StdFn::Simd(_)) => unreachable!("assigned by `simd`"),
            // A character of a text, read in place when it is ASCII; the
            // offset checked unless `prove` showed it within the text.
            Callee::Std(StdFn::Native(index))
                if crate::hir::NATIVES[index as usize].symbol == "tondo_rt_text_scalar_at" =>
            {
                let guard = crate::hir::NATIVES[index as usize].name != "scalarWithin";
                let in_place = self.held_in_place(&args[0]);
                Some(self.decoded(values[0], values[1], Rt::Native(index), guard, in_place))
            }
            // A byte of a text, read in place: 256 outside it, unless
            // `prove` showed the offset within.
            Callee::Std(StdFn::Native(index))
                if crate::hir::NATIVES[index as usize].symbol == "tondo_rt_text_byte_at" =>
            {
                let (text, offset) = (values[0], values[1]);
                let read = |this: &mut Self| {
                    let address = this.e.fb.ins().iadd(text, offset);
                    this.e.fb.ins().uload8(types::I64, flags(), address, STRING_BYTES as i32)
                };
                let within = crate::hir::NATIVES[index as usize].name == "byteWithin";
                let short = |this: &mut Self| {
                    let byte = this.short_byte(text, offset, types::I64);
                    if within {
                        return vec![byte];
                    }
                    let length = this.short_length(text);
                    let inside = this.e.fb.ins().icmp(IntCC::UnsignedLessThan, offset, length);
                    let outside = this.e.fb.ins().iconst(types::I64, 256);
                    vec![this.e.fb.ins().select(inside, byte, outside)]
                };
                let long = |this: &mut Self| {
                    if within {
                        return vec![read(this)];
                    }
                    let (inside, done) = (this.e.fb.create_block(), this.e.fb.create_block());
                    this.e.fb.append_block_param(done, types::I64);
                    let length = this.e.fb.ins().load(types::I64, flags(), text, STRING_LENGTH);
                    let inside_text = this.e.fb.ins().icmp(IntCC::UnsignedLessThan, offset, length);
                    let outside = this.e.fb.ins().iconst(types::I64, 256);
                    this.e.fb.ins().brif(inside_text, inside, &[], done, &[outside.into()]);
                    this.e.fb.switch_to_block(inside);
                    let byte = read(this);
                    this.e.fb.ins().jump(done, &[byte.into()]);
                    this.e.fb.switch_to_block(done);
                    vec![this.e.fb.block_params(done)[0]]
                };
                let in_place = self.held_in_place(&args[0]);
                Some(self.by_form(text, in_place, &[types::I64], short, long)[0])
            }
            Callee::Std(StdFn::Native(index)) => {
                // Arithmetic the processor does in one instruction, as
                // `hir::IN_ONE_INSTRUCTION` lists it, and a fused multiply
                // and add where the level has it (toolchain 7.8).
                let fused = fused_multiply_add(self.e.cg.isa());
                let ins = self.e.fb.ins();
                match crate::hir::NATIVES[index as usize].symbol {
                    // A character's code is its scalar, made an `Int`.
                    "tondo_rt_char_code" => Some(ins.uextend(types::I64, values[0])),
                    "tondo_rt_char_ascii" => Some(ins.ireduce(types::I32, values[0])),
                    "tondo_rt_math_sqrt" => Some(ins.sqrt(values[0])),
                    "tondo_rt_math_floor" => Some(ins.floor(values[0])),
                    "tondo_rt_math_ceil" => Some(ins.ceil(values[0])),
                    "tondo_rt_math_trunc" => Some(ins.trunc(values[0])),
                    "tondo_rt_math_round" => Some(ins.nearest(values[0])),
                    "tondo_rt_math_fma" if fused => Some(ins.fma(values[0], values[1], values[2])),
                    // What a model's marks need, only in a build of tests.
                    "tondo_rt_model_recording" => Some(ins.iconst(types::I8, self.e.cg.testing() as i64)),
                    // What it gives, in the region the analysis chose, or
                    // on the heap.
                    _ if crate::hir::NATIVES[index as usize].makes_in_region() => {
                        let region = self.region_or_null();
                        values.push(region);
                        let made = self.e.call_rt(Rt::Native(index), &values);
                        // `betweenWithin` is the cut of a trim of whitespace.
                        let native = &crate::hir::NATIVES[index as usize];
                        let kind = match (native.module, native.name) {
                            ("text", "between") => Some(Cut::Between),
                            ("text", "trim" | "betweenWithin") => Some(Cut::Trim),
                            ("text", "split") => Some(Cut::Split),
                            ("text", "lines") => Some(Cut::Lines),
                            ("text", "words") => Some(Cut::Words),
                            _ => None,
                        };
                        if let (Some(made), Some(kind)) = (made, kind) {
                            self.count_cut(made, kind);
                        }
                        made
                    }
                    _ => self.e.call_rt(Rt::Native(index), &values),
                }
            }
            Callee::Std(StdFn::Process(ProcessFn::Exit)) => self.e.call_rt(Rt::Process(ProcessFn::Exit), &values),
            Callee::Std(StdFn::Process(ProcessFn::Detach)) => self.e.call_rt(Rt::Process(ProcessFn::Detach), &values),
            Callee::Std(StdFn::Process(ProcessFn::Signal)) => {
                // The variant of `process.Signal`.
                let signal = self.operand_ty(&args[1]);
                let value = self.operand(&args[1]);
                let tag = self.e.tag(signal, value);
                let tag = self.e.fb.ins().uextend(types::I64, tag);
                self.e.call_rt(Rt::Process(ProcessFn::Signal), &[values[0], tag])
            }
            Callee::Std(StdFn::CpuHas) => {
                // The variant of `cpu.Feature`.
                let feature = self.operand_ty(&args[0]);
                let value = self.operand(&args[0]);
                let tag = self.e.tag(feature, value);
                let tag = self.e.fb.ins().uextend(types::I64, tag);
                self.e.call_rt(Rt::CpuHas, &[tag])
            }
            Callee::Std(StdFn::Cpu(instruction)) => self.instruction(instruction, args, &values),
            Callee::Std(StdFn::ConsoleEprint) => self.e.call_rt(Rt::ConsoleEprint, &values),
            Callee::Std(StdFn::ConsoleEprintln) => self.e.call_rt(Rt::ConsoleEprintln, &values),
            Callee::Std(StdFn::Io(IoFn::BufferClear)) => self.e.call_rt(Rt::Io(IoFn::BufferClear), &values),
            Callee::Std(StdFn::TimeSleep) => self.e.call_rt(Rt::Sleep, &values),
            Callee::Std(StdFn::CutCheckpoint) => None,
            Callee::Std(StdFn::Checkpoint) => {
                self.checkpoint();
                None
            }
            Callee::Std(StdFn::TestLog) => self.e.call_rt(Rt::TestLog, &values),
            Callee::Std(StdFn::TestTags) => self.e.call_rt(Rt::TestTags, &values),
            Callee::Std(StdFn::TestWhere) => {
                let location = self.location(self.span);
                self.e.call_rt(Rt::TestWhere, &[location])
            }
            Callee::Std(StdFn::PanicUnwind(code)) => {
                self.keep_registers();
                let code = self.e.fb.ins().iconst(types::I32, i64::from(code));
                let location = self.location(self.span);
                values.insert(0, code);
                values.push(location);
                self.e.call_rt(Rt::PanicUnwind, &values)
            }
            Callee::Std(StdFn::ContextGet(index)) => {
                let index = self.e.context_number(index);
                let index = self.e.fb.ins().iconst(types::I64, i64::from(index));
                self.e.call_rt(Rt::ContextGet, &[index])
            }
            Callee::Std(StdFn::ContextField(index, field)) => {
                let field = self.e.context_field(index, field);
                let index = self.e.context_number(index);
                let index = self.e.fb.ins().iconst(types::I64, i64::from(index));
                let field = self.e.fb.ins().iconst(types::I64, i64::from(field));
                let location = self.location(self.span);
                self.e.call_rt(Rt::ContextField, &[index, field, location])
            }
            Callee::Std(StdFn::ContextSet(index, near)) => {
                let far = args[1..].iter().map(|field| match field {
                    Operand::Const(Const::Int(field, _)) => *field as u32,
                    _ => unreachable!("a field's number"),
                });
                let fields = (0..64).filter(|field| near & 1 << field != 0).chain(far);
                let numbers: Vec<u32> = fields.map(|field| self.e.context_field(index, field)).collect();
                let (near, far): (Vec<u32>, Vec<u32>) = numbers.into_iter().partition(|&number| number < 64);
                let near = near.iter().fold(0u64, |set, number| set | 1 << number);
                let near = self.e.fb.ins().iconst(types::I64, near as i64);
                let far = far.iter().map(u32::to_string).collect::<Vec<String>>().join(",");
                let far = self.e.string_ptr(&far);
                let index = self.e.context_number(index);
                let index = self.e.fb.ins().iconst(types::I64, i64::from(index));
                // Where it is, for the tools that show which `with` set a
                // field (toolchain 7.6).
                let at = format!("{} in {}", self.e.cg.sources().location(self.span), self.body.name);
                let at = self.e.string_ptr(&at);
                self.e.call_rt(Rt::ContextSet, &[index, values[0], near, far, at])
            }
            Callee::Std(StdFn::ContextRestore) => self.e.call_rt(Rt::ContextRestore, &values),
            Callee::Std(StdFn::RecoverEnter) => self.e.call_rt(Rt::RecoverEnter, &[]),
            Callee::Std(StdFn::RecoverEnd) => self.e.call_rt(Rt::RecoverEnd, &[]),
            Callee::Std(StdFn::RecoverLeave) => self.e.call_rt(Rt::RecoverLeave, &[]),
            Callee::Std(StdFn::RecoverCatch) => self.e.call_rt(Rt::RecoverCatch, &[]),
            Callee::Std(StdFn::RecoverUnread) => self.e.call_rt(Rt::RecoverUnread, &[]),
            Callee::Std(StdFn::WithinEnter) => self.e.call_rt(Rt::WithinEnter, &values),
            Callee::Std(StdFn::SpawnDetached) => self.e.call_rt(Rt::SpawnDetached, &[]),
            Callee::Std(StdFn::WithinLeave) => self.e.call_rt(Rt::WithinLeave, &[]),
            Callee::Std(StdFn::WithinCatch) => self.e.call_rt(Rt::WithinCatch, &[]),
            Callee::Std(StdFn::LimitEnter) => self.e.call_rt(Rt::LimitEnter, &values),
            Callee::Std(StdFn::LimitLeave) => self.e.call_rt(Rt::LimitLeave, &[]),
            Callee::Std(StdFn::UnwindHold) => self.e.call_rt(Rt::UnwindHold, &[]),
            Callee::Std(StdFn::PanicHeld) => self.e.call_rt(Rt::PanicHeld, &[]),
            // A function that returns from here goes to its caller's way,
            // through its frame's return address (15.9).
            Callee::Std(StdFn::UnwindResume) if self.returns => self.e.call_rt(Rt::UnwindReturn, &[]),
            Callee::Std(StdFn::UnwindResume) => self.e.call_rt(Rt::UnwindResume, &[]),
            Callee::Std(StdFn::DeferEnd) => self.e.call_rt(Rt::DeferEnd, &[]),
            Callee::Std(StdFn::CancelReturn) => self.e.call_rt(Rt::CancelReturn, &[]),
            Callee::Std(StdFn::DefersRan) => self.e.call_rt(Rt::DefersRan, &[]),
            Callee::Std(StdFn::ClockBegin) => {
                values.push(self.location(self.span));
                self.e.call_rt(Rt::ClockBegin, &values)
            }
            Callee::Std(StdFn::ClockEnd) => self.e.call_rt(Rt::ClockEnd, &values),
            Callee::Std(StdFn::BenchStart) => {
                values.push(self.location(self.span));
                self.e.call_rt(Rt::BenchStart, &values)
            }
            Callee::Std(StdFn::BenchNext) => self.e.call_rt(Rt::BenchNext, &values),
            Callee::Std(StdFn::BenchEnd) => self.e.call_rt(Rt::BenchEnd, &values),
            Callee::Std(StdFn::AllocationsStart) => self.e.call_rt(Rt::AllocationsStart, &values),
            Callee::Std(StdFn::AllocationsSince) => self.e.call_rt(Rt::AllocationsSince, &values),
            Callee::Std(StdFn::Keep) => {
                // The value as a word the runtime is given, so that its
                // computation stays.
                let fb = &mut self.e.fb;
                let word = match values.first().copied() {
                    None => fb.ins().iconst(types::I64, 0),
                    Some(value) => match fb.func.dfg.value_type(value) {
                        types::I64 => value,
                        types::F64 => fb.ins().bitcast(types::I64, MemFlagsData::new(), value),
                        types::F32 => {
                            let bits = fb.ins().bitcast(types::I32, MemFlagsData::new(), value);
                            fb.ins().uextend(types::I64, bits)
                        }
                        types::I128 => fb.ins().ireduce(types::I64, value),
                        _ => fb.ins().uextend(types::I64, value),
                    },
                };
                self.e.call_rt(Rt::Keep, &[word])
            }
            Callee::Std(StdFn::ClockSettle) => self.e.call_rt(Rt::ClockSettle, &values),
            Callee::Std(StdFn::ClockAdvance) => {
                values.push(self.location(self.span));
                self.e.call_rt(Rt::ClockAdvance, &values)
            }
            Callee::Std(function @ (StdFn::TestAttach | StdFn::TestSnapshot)) => {
                // Their panics name where they were called.
                values.push(self.location(self.span));
                let rt = if function == StdFn::TestAttach { Rt::TestAttach } else { Rt::TestSnapshot };
                self.e.call_rt(rt, &values)
            }
            Callee::Std(
                StdFn::Fs(_)
                | StdFn::Path(_)
                | StdFn::Io(_)
                | StdFn::Env(_)
                | StdFn::Process(_)
                | StdFn::TimeNow
                | StdFn::TimeUnix
                | StdFn::TimeUtc
                | StdFn::TimeUtcNow
                | StdFn::ConsoleFlush
                | StdFn::ConsoleReadLine
                | StdFn::ConsoleStream(_),
            ) => unreachable!("built where they are assigned"),
            Callee::Trait(..) | Callee::Extern(_) => unreachable!("handled before"),
        };
        for (var, slot) in spilled {
            self.unspill(var, slot);
        }
        result
    }

    /// Gives the runner the members of a suite: `[node, glue, fn value]`
    /// for each, read while it runs them; then releases the values.
    pub(super) fn test_members(&mut self, members: &[(u32, Operand, bool)]) {
        // `[node, glue, fn value]` for each member, read by the
        // runner while it runs them.
        let size = (members.len() as u32 * 24).max(8);
        let slot = self.e.fb.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, size, 3));
        let address = self.e.fb.ins().stack_addr(POINTER, slot, 0);
        let mut objects = Vec::new();
        for (index, (node, member, retain)) in members.iter().enumerate() {
            let ty = self.operand_ty(member);
            let object = self.scalar(member);
            if *retain {
                self.e.refcount(ty, Val::Scalar(object), false);
            }
            let glue = self.e.cg.glue(Glue::Test, ty);
            let glue = self.e.cg.declare_func_in_func(glue, self.e.fb.func);
            let glue = self.e.fb.ins().func_addr(POINTER, glue);
            let node = self.e.fb.ins().iconst(types::I64, *node as i64);
            let offset = index as i32 * 24;
            self.e.fb.ins().store(flags(), node, address, offset);
            self.e.fb.ins().store(flags(), glue, address, offset + 8);
            self.e.fb.ins().store(flags(), object, address, offset + 16);
            objects.push((ty, object));
        }
        let count = self.e.fb.ins().iconst(types::I64, members.len() as i64);
        self.e.call_rt(Rt::TestMembers, &[address, count]);
        for (ty, object) in objects {
            self.e.refcount(ty, Val::Scalar(object), true);
        }
    }

    /// A call through a `fn(...)` value: its code receives the captures'
    /// address first (see `Codegen::uniform_signature`).
    pub(super) fn call_indirect(
        &mut self,
        callee: &Operand,
        args: &[Operand],
        result: Option<ir::Value>,
    ) -> Option<ir::Value> {
        if let TyKind::CFn(params, result_ty, _) = self.e.cg.types().kind(self.operand_ty(callee)).clone() {
            let code = self.scalar(callee);
            return self.c_call(CTarget::Address(code), &params, result_ty, args, result);
        }
        let TyKind::Fn(params, result_ty, _, modes, _) = self.e.cg.types().kind(self.operand_ty(callee)).clone() else {
            unreachable!("an indirect call goes through a `fn(...)` value")
        };
        let loans: Vec<bool> = modes.iter().map(|m| matches!(m, Mode::Mut | Mode::Var)).collect();
        let object = self.scalar(callee);
        let code = self.e.fb.ins().load(POINTER, flags(), object, 16);
        let captures = self.e.fb.ins().iadd_imm_s(object, FN_HEADER);
        let mut values: Vec<ir::Value> = result.into_iter().collect();
        values.push(captures);
        let mut spilled = Vec::new();
        for (arg, &loan) in args.iter().zip(&loans) {
            if loan {
                let Operand::Copy(place) = arg else { unreachable!("a loan is a place") };
                values.push(self.loan_address(place, &mut spilled));
                continue;
            }
            match self.operand(arg) {
                Val::Scalar(value) | Val::Memory(value) => values.push(value),
                Val::Zero => {}
            }
        }
        let signature = self.e.cg.uniform_signature(&params, &loans, result_ty);
        let signature = self.e.fb.import_signature(signature);
        let result = match self.unwind_to.filter(|_| !self.e.cg.live()) {
            Some(unwind) => self.try_call(Called::Indirect(signature, code), &values, unwind, &spilled),
            None => {
                let call = self.e.fb.ins().call_indirect(signature, code, &values);
                self.e.fb.inst_results(call).first().copied()
            }
        };
        for (var, slot) in spilled {
            self.unspill(var, slot);
        }
        result
    }

    /// A call of compiled code that a panic may unwind (15.9), as a
    /// `try_call`: when the callee unwinds, the runtime makes it return to
    /// the handler, which goes the way the check after the call would have.
    /// A call that returns as usual costs nothing more, and needs no check.
    pub(super) fn try_call(
        &mut self,
        callee: Called,
        args: &[ir::Value],
        unwind: ir::Block,
        spilled: &[(Variable, ir::Value)],
    ) -> Option<ir::Value> {
        use cranelift_codegen::ir::{BlockArg, BlockCall, ExceptionTableData, ExceptionTableItem};
        let signature = match callee {
            Called::Direct(callee) => self.e.fb.func.dfg.ext_funcs[callee].signature,
            Called::Indirect(signature, _) => signature,
        };
        let returns: Vec<ir::Type> =
            self.e.fb.func.dfg.signatures[signature].returns.iter().map(|r| r.value_type).collect();
        let (next, handler) = (self.e.fb.create_block(), self.e.fb.create_block());
        for &ty in &returns {
            self.e.fb.append_block_param(next, ty);
        }
        let pool = &mut self.e.fb.func.dfg.value_lists;
        let normal = BlockCall::new(next, (0..returns.len() as u32).map(BlockArg::TryCallRet), pool);
        let caught = BlockCall::new(handler, [], pool);
        let table = ExceptionTableData::new(signature, normal, [ExceptionTableItem::Default(caught)]);
        let table = self.e.fb.func.dfg.exception_tables.push(table);
        match callee {
            Called::Direct(callee) => self.e.fb.ins().try_call(callee, args, table),
            Called::Indirect(_, code) => self.e.fb.ins().try_call_indirect(code, args, table),
        };
        self.e.fb.switch_to_block(handler);
        self.e.fb.set_cold_block(handler);
        for &(var, slot) in spilled {
            self.unspill(var, slot);
        }
        self.e.fb.ins().jump(unwind, &[]);
        self.e.fb.switch_to_block(next);
        self.tried = true;
        self.e.fb.block_params(next).first().copied()
    }

    /// The address a loan of `place` passes; a local held in a variable is
    /// spilled to the stack and recorded in `spilled` to reload after the call.
    pub(super) fn loan_address(&mut self, place: &Place, spilled: &mut Vec<(Variable, ir::Value)>) -> ir::Value {
        if self.e.cg.class(self.place_ty(place)) == Class::Zero {
            self.check_index(place);
            return self.e.fb.ins().iconst(POINTER, 0);
        }
        if let Storage::Var(var) = self.storage[place.local.0 as usize]
            && place.path.is_empty()
        {
            let slot = self.spill(var);
            spilled.push((var, slot));
            return slot;
        }
        self.pointer_to(place, true)
    }

    /// A function of `std.cpu.x64` or `std.cpu.arm64`, the instruction it
    /// is (standard library 14.47); the checker let it be only where its
    /// feature is sure, and the function is compiled with that feature.
    fn instruction(
        &mut self,
        instruction: crate::instructions::Instruction,
        args: &[Operand],
        values: &[ir::Value],
    ) -> Option<ir::Value> {
        use crate::instructions::Instruction as I;
        let ins = self.e.fb.ins();
        Some(match instruction {
            I::Crc32cByte => ins.crc32c8(values[0], values[1]),
            I::Crc32cInt => ins.crc32c64(values[0], values[1]),
            I::Pdep => ins.x86_pdep(values[0], values[1]),
            I::Pext => ins.x86_pext(values[0], values[1]),
            I::AesEnc => ins.x86_aesenc(values[0], values[1]),
            I::AesEncLast => ins.x86_aesenclast(values[0], values[1]),
            I::AesDec => ins.x86_aesdec(values[0], values[1]),
            I::AesDecLast => ins.x86_aesdeclast(values[0], values[1]),
            I::Pclmulqdq => {
                let Operand::Const(Const::Int(halves, _)) = args[2] else {
                    unreachable!("the checker asks for a constant `halves`")
                };
                ins.x86_pclmulqdq(values[0], values[1], halves as u8)
            }
            I::Aese => ins.aarch64_aese(values[0], values[1]),
            I::Aesd => ins.aarch64_aesd(values[0], values[1]),
            I::Aesmc => ins.aarch64_aesmc(values[0]),
            I::Aesimc => ins.aarch64_aesimc(values[0]),
            I::Pmull => ins.aarch64_pmull64(values[0], values[1]),
            I::Pause => {
                ins.spin_hint();
                return None;
            }
        })
    }
}

/// Whether the code's processor multiplies and adds in one instruction:
/// every arm64, and an x64 with FMA.
pub(super) fn fused_multiply_add(isa: &dyn cranelift_codegen::isa::TargetIsa) -> bool {
    isa.name() == "aarch64" || isa.isa_flags().iter().any(|flag| flag.name == "has_fma" && flag.as_bool() == Some(true))
}
