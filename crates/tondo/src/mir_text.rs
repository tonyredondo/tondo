//! The MIR as text, to see what the compiler made of a function and what
//! each pass of a release build changed: `TONDO_DUMP_MIR=<name>` writes to
//! standard error every function whose name holds `<name>`, after lowering
//! and after each pass; `TONDO_DUMP_MIR=<name>@<pass>` after that pass
//! alone (`lower`, `inline`, `elide`, `thread`, `lends`, `moves`, `unroll`,
//! `prove`, `stack`). Nothing is done when it is not set.

use crate::ast::BinOp;
use crate::mir::*;
use crate::source::SourceMap;
use crate::types::Types;

/// What `TONDO_DUMP_MIR` asks for: the functions, and the stage.
fn asked() -> Option<&'static (String, Option<String>)> {
    static ASKED: std::sync::OnceLock<Option<(String, Option<String>)>> = std::sync::OnceLock::new();
    ASKED
        .get_or_init(|| {
            let value = std::env::var("TONDO_DUMP_MIR").ok().filter(|value| !value.is_empty())?;
            Some(match value.split_once('@') {
                Some((name, stage)) => (name.to_string(), Some(stage.to_string())),
                None => (value, None),
            })
        })
        .as_ref()
}

static REMARKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Asks the passes for their remarks, or no longer (`tondo optimizations`).
pub fn ask_remarks(asked: bool) {
    REMARKING.store(asked, std::sync::atomic::Ordering::Relaxed);
}

/// Whether the passes say what they did of the source.
pub fn remarking() -> bool {
    REMARKING.load(std::sync::atomic::Ordering::Relaxed)
}

/// A remark of a pass on the source at `span`, when they are asked for:
/// `text` is only made then.
pub fn remark(body: &mut Body, span: crate::source::Span, kind: &'static str, text: impl FnOnce() -> String) {
    remark_by(body, span, kind, None, true, None, text);
}

/// A remark that names another place's code after its text, as the call
/// that keeps a value: `tondo optimizations` writes that code and where it
/// is, when it is the program's.
pub fn remark_by(
    body: &mut Body,
    span: crate::source::Span,
    kind: &'static str,
    by: Option<crate::mir::By>,
    given: bool,
    scope: Option<u32>,
    text: impl FnOnce() -> String,
) {
    if remarking() && !(span.start == 0 && span.end == 0) {
        body.remarks.push(Remark { span, kind, text: text(), by, given, scope, callee: None, places: None });
    }
}

/// A call that stays a call of `callee`, whose places the view sums.
pub fn remark_call(body: &mut Body, span: crate::source::Span, callee: u32, text: impl FnOnce() -> String) {
    remark(body, span, "call", text);
    if let Some(remark) = body.remarks.last_mut().filter(|remark| remark.span == span && remark.kind == "call") {
        remark.callee = Some(callee);
    }
}

/// Whether the MIR of the function `name` is to be written, so that its
/// passes note what they decide.
pub fn noting(name: &str) -> bool {
    asked().is_some_and(|(asked, _)| name.contains(asked.as_str()))
}

/// Notes what `pass` decided of the function and why, when its MIR is to
/// be written: `text` is only made then.
pub fn note(body: &mut Body, pass: &str, text: impl FnOnce() -> String) {
    if asked().is_some_and(|(name, _)| body.name.contains(name.as_str())) {
        body.notes.push(format!("{pass}: {}", text()));
    }
}

/// Writes the bodies `TONDO_DUMP_MIR` asks for as they are after `stage`.
pub fn dump(stage: &str, bodies: &[Body], types: &Types, sources: &SourceMap) {
    let Some((name, only)) = asked() else { return };
    if only.as_deref().is_some_and(|only| only != stage) {
        return;
    }
    for body in bodies.iter().filter(|body| body.name.contains(name.as_str())) {
        eprintln!("== {} after {stage}\n{}", body.name, text(body, types, Some(sources)));
    }
}

/// A function's MIR: its locals, then each block's statements and how it
/// ends, each assignment with where it is in the source, given the sources.
/// It says all that a statement does, and so has no arm for the rest: what the
/// check of who owns each value remembers of a body goes by it (`owns/looks.rs`).
pub fn text(body: &Body, types: &Types, sources: Option<&SourceMap>) -> String {
    let mut out = String::new();
    let local = |local: &Local| format!("l{}", local.0);
    let params: Vec<String> = body
        .params
        .iter()
        .enumerate()
        .map(|(index, param)| {
            let loan = body.loans.get(index).copied().unwrap_or(false);
            let own = body.takes.get(index).copied().unwrap_or(false);
            format!(
                "{}{}",
                if loan {
                    "var "
                } else if own {
                    "own "
                } else {
                    ""
                },
                local(param)
            )
        })
        .collect();
    out.push_str(&format!("params ({})", params.join(", ")));
    if let Some(ret) = &body.ret {
        out.push_str(&format!(" -> {}", local(ret)));
    }
    out.push('\n');
    for note in &body.notes {
        out.push_str(&format!("  note {note}\n"));
    }
    for (index, ty) in body.locals.iter().enumerate() {
        let name = body.names.get(index).cloned().flatten().map(|name| format!(" `{name}`")).unwrap_or_default();
        let framed = if body.framed.contains(&Local(index as u32)) { " (in the frame)" } else { "" };
        out.push_str(&format!("  l{index}: {}{name}{framed}\n", types.display(*ty)));
    }
    for (index, block) in body.blocks.iter().enumerate() {
        out.push_str(&format!("b{index}:\n"));
        for statement in &block.stmts {
            out.push_str(&format!("    {}\n", statement_text(statement, types, sources)));
        }
        out.push_str(&format!("    {}\n", terminator_text(&block.terminator)));
    }
    out
}

fn statement_text(statement: &Statement, types: &Types, sources: Option<&SourceMap>) -> String {
    match statement {
        Statement::Assign(place, rvalue, span) => {
            let at = match sources {
                Some(sources) if span.start != 0 || span.end != 0 => format!("  @{}", sources.location(*span)),
                _ => String::new(),
            };
            format!("{} = {}{at}", place_text(place), rvalue_text(rvalue, types))
        }
        Statement::Retain(place) => format!("retain {}", place_text(place)),
        Statement::Release(place) => format!("release {}", place_text(place)),
        Statement::DeferPush(body, place) => format!("defer push fn{} {}", body.0, place_text(place)),
        Statement::DeferPop => "defer pop".to_string(),
        Statement::Ended(local) => format!("l{} ended", local.0),
        Statement::Lend(local, place) => format!("l{} = lend {}", local.0, place_text(place)),
        Statement::Clear(local) => format!("clear l{}", local.0),
        Statement::Moved(place) => format!("moved {}", place_text(place)),
        Statement::LendAt(local, guard) => format!("l{} = lend the value of {}", local.0, operand_text(guard)),
        Statement::OsrLoad(point) => format!("load the state of point {point}"),
        Statement::Failing(operand, _, _) => format!("failing {}", operand_text(operand)),
    }
}

fn terminator_text(terminator: &Terminator) -> String {
    match terminator {
        Terminator::Goto(to) => format!("goto b{}", to.0),
        Terminator::Branch(condition, then, otherwise) => {
            format!("branch {} ? b{} : b{}", operand_text(condition), then.0, otherwise.0)
        }
        Terminator::Return(operand) => format!("return {}", operand_text(operand)),
        Terminator::Panic { code, message, .. } => match message {
            Some(message) => format!("panic P{code:04} {}", operand_text(message)),
            None => format!("panic P{code:04}"),
        },
        Terminator::Unreachable => "unreachable".to_string(),
    }
}

pub fn place_text(place: &Place) -> String {
    let mut out = format!("l{}", place.local.0);
    for projection in &place.path {
        match projection {
            Proj::Field(field) => out.push_str(&format!(".{field}")),
            Proj::Variant(variant, field) => out.push_str(&format!(".v{variant}.{field}")),
            Proj::Index(index, _) => out.push_str(&format!("[l{}]", index.0)),
            Proj::InBounds(index) => out.push_str(&format!("[l{} in bounds]", index.0)),
            Proj::Deref => out.push_str(".*"),
            Proj::Captures(_) => out.push_str(".captures"),
        }
    }
    out
}

pub fn operand_text(operand: &Operand) -> String {
    match operand {
        Operand::Copy(place) => place_text(place),
        Operand::Const(constant) => match constant {
            Const::Int(value, _) => value.to_string(),
            Const::Float(bits, _) => f64::from_bits(*bits).to_string(),
            Const::Char(c) => format!("{c:?}"),
            Const::Bool(b) => b.to_string(),
            Const::Str(text) => format!("{text:?}"),
            Const::Bytes(bytes, _) => format!("<{} bytes>", bytes.len()),
            Const::Unit => "()".to_string(),
        },
    }
}

fn list(operands: &[Operand]) -> String {
    operands.iter().map(operand_text).collect::<Vec<_>>().join(", ")
}

/// The operands, each with whether it is retained as it is taken.
fn counted(operands: &[Operand], retained: &[bool]) -> String {
    let each = operands.iter().enumerate();
    each.map(|(index, operand)| with_count(operand, retained.get(index) == Some(&true))).collect::<Vec<_>>().join(", ")
}

fn with_count(operand: &Operand, retained: bool) -> String {
    format!("{}{}", operand_text(operand), if retained { " (retained)" } else { "" })
}

fn range_text(range: &[Option<Operand>; 3]) -> String {
    let part = |part: &Option<Operand>| part.as_ref().map(operand_text).unwrap_or_default();
    range.iter().map(part).collect::<Vec<_>>().join(":")
}

fn case_text(case: &SelectCase) -> String {
    let SelectCase { stays, op, operands, out, retain } = case;
    let op = op.map(|op| format!("{op:?}")).unwrap_or_else(|| "sleep".to_string());
    let retained = if *retain { " (retained)" } else { "" };
    let stays = if *stays { " (stays)" } else { "" };
    format!("l{} = {op}({}){retained}{stays}", out.0, list(operands))
}

fn rvalue_text(rvalue: &Rvalue, types: &Types) -> String {
    match rvalue {
        Rvalue::Use(operand) => operand_text(operand),
        Rvalue::Unary(op, operand) => format!("{op:?} {}", operand_text(operand)),
        Rvalue::Binary(op, a, b) => {
            let checked = matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem | BinOp::Shl);
            let checked = if checked { "  (checked)" } else { "" };
            format!("{} {} {}{checked}", operand_text(a), op.as_str(), operand_text(b))
        }
        Rvalue::Exact(op, a, b) => {
            let exact = if matches!(op, BinOp::Ge | BinOp::Lt) { "unsigned" } else { "exact" };
            format!("{} {} {}  ({exact})", operand_text(a), op.as_str(), operand_text(b))
        }
        Rvalue::Increment(operand) => format!("{} + 1", operand_text(operand)),
        Rvalue::Call(callee, operands) => format!("call {callee:?}({})", list(operands)),
        Rvalue::CallIndirect(callee, operands) => format!("call {}({})", operand_text(callee), list(operands)),
        Rvalue::FnValue(id) => format!("fn{}", id.0),
        Rvalue::ExternFn(id) => format!("extern fn{id}"),
        Rvalue::Callback(id, closure) => {
            format!("{} fn{}", if *closure { "closure callback" } else { "callback" }, id.0)
        }
        Rvalue::Layout(ty, align) => format!("{} of {}", if *align { "alignment" } else { "size" }, types.display(*ty)),
        Rvalue::Reflect(op, ty, operands, retained) => {
            format!("reflect {op:?} {}({})", types.display(*ty), counted(operands, &[*retained]))
        }
        Rvalue::Fixed(operand, _) => format!("fixed {}", operand_text(operand)),
        Rvalue::Erase(env, id, retained) => format!("closure fn{} of {}", id.0, with_count(env, *retained)),
        Rvalue::Spawn(body, retained, detached) => {
            format!("spawn {}{}", if *detached { "detached " } else { "" }, with_count(body, *retained))
        }
        Rvalue::Started(join) => format!("started {}", operand_text(join)),
        Rvalue::TestMembers(members) => {
            let members =
                members.iter().map(|(node, body, retained)| format!("{node}: {}", with_count(body, *retained)));
            format!("test members {}", members.collect::<Vec<_>>().join(", "))
        }
        Rvalue::TaskOp(op, operands, retained, _) => format!("{op:?}({})", counted(operands, retained)),
        Rvalue::Select(cases, blocking, _) => {
            let cases = cases.iter().map(case_text).collect::<Vec<_>>().join(" | ");
            format!("select {cases}{}", if *blocking { "" } else { " | else" })
        }
        Rvalue::Cancelled(crate::hir::Stops::WhenCut) => "cancelled in its wait".to_string(),
        Rvalue::Cancelled(_) => "cancelled".to_string(),
        Rvalue::Unwinding(Hears::All) => "unwinding".to_string(),
        Rvalue::Unwinding(Hears::Own) => "unwinding of its own".to_string(),
        Rvalue::Unwinding(Hears::Later) => "unwinding of its own, or late".to_string(),
        Rvalue::Restart(point) => format!("restart at point {point}"),
        Rvalue::Transfer(point) => format!("transfer at point {point}"),
        Rvalue::CallOsr(id, operands, state) => {
            format!("call fn{} for a live frame({}) with {}", id.0, list(operands), operand_text(state))
        }
        Rvalue::OsrPoint => "live point".to_string(),
        Rvalue::Concat(pieces) => {
            let pieces: Vec<String> = pieces
                .iter()
                .map(|piece| match piece {
                    Piece::Text(text) => format!("{text:?}"),
                    Piece::Value(operand, ty) => format!("{{{}: {}}}", operand_text(operand), types.display(*ty)),
                    Piece::Taken(place) => format!("{{{} taken}}", place_text(place)),
                })
                .collect();
            format!("concat {}", pieces.join(" "))
        }
        Rvalue::Aggregate(operands) => format!("({})", list(operands)),
        Rvalue::Variant(variant, operands) => format!("variant {variant}({})", list(operands)),
        Rvalue::Discriminant(place) => format!("tag of {}", place_text(place)),
        Rvalue::Convert(operand) => format!("convert {}", operand_text(operand)),
        Rvalue::Array(operands, retained) => format!("[{}]", counted(operands, retained)),
        Rvalue::ArrayOp(op, operands, _) => format!("{op:?}({})", list(operands)),
        Rvalue::Slice(array, range, _) => format!("slice {}[{}]", operand_text(array), range_text(range)),
        Rvalue::AssignSlice(place, range, values, _) => {
            format!("assign slice {}[{}] of {}", place_text(place), range_text(range), operand_text(values))
        }
        Rvalue::CheckRegion(array, range, beside, _) => {
            let beside = match beside {
                Overlap::Region(range) => range_text(range),
                Overlap::Index(index) => operand_text(index),
            };
            format!("check region {}[{}] beside [{beside}]", operand_text(array), range_text(range))
        }
        Rvalue::Length(operand) => format!("length of {}", operand_text(operand)),
        Rvalue::StrOp(op, operands, _) => format!("{op:?}({})", list(operands)),
        Rvalue::Pointer(op, operands, retained) => {
            // Only a write takes a value, its second operand.
            format!("pointer {op:?}({})", counted(operands, &[false, *retained]))
        }
        Rvalue::MapOp(op, operands, _) => format!("{op:?}({})", list(operands)),
        Rvalue::Mutate(mutation, place, operands, retained, _) => {
            format!("{mutation:?} {}({})", place_text(place), counted(operands, retained))
        }
    }
}
