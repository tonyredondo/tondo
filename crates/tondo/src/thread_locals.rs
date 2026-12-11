//! `tondo asm --runtime --thread-locals` (toolchain 7.19, decision 393):
//! the places of the runtime's machine code that use the address of a
//! thread-local made before a call that may switch the task out of its
//! thread. A task may go on on another thread after such a call, and the
//! compiler, which knows nothing of that, may take a thread-local's address
//! once in a function and use it after the call: the value read or written
//! there is then the thread's the task left. A thread-local read and set
//! through functions never inlined, as `worker` and `undelivered` are, has
//! its address taken in them, on the thread the task is on.
//!
//! What it reads: the runtime's own objects in its archive, function by
//! function, following registers and the frame's slots from where an
//! address of a thread-local is made to where it is used, through every
//! path of the function. A call may switch when what it calls reaches
//! `stacks::switch`, except through `work::run`, which switches into a task
//! and returns on its own thread, or when it reaches a function of the
//! runtime's `compiled`, through which every call into the program's code
//! goes: that code may wait. Another call through a pointer is taken for
//! one that does not switch: the runtime's closures and wakers never switch
//! the task that calls them.

use object::{Object, ObjectSection, ObjectSymbol};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

/// The uses the runtime's state keeps safe, as its task cannot leave its
/// thread between the address and its use: a part of the function's name,
/// one of the thread-local's, and why, in one sentence that names that
/// state. An entry that matches no use is an error, so that the list
/// follows the code.
const ALLOWED: &[(&str, &str, &str)] = &[
    (
        "tondo_runtime::http::block_outside",
        "tokio::runtime::context::CONTEXT",
        "it runs on a thread with no task, which no call switches",
    ),
    (
        "tondo_runtime::diagnostics::serving::answer",
        "RandomState>::new::KEYS",
        "it runs on the thread that serves the tools, which has no task, as it checks, and no call switches",
    ),
];

/// What switches a task out of a thread, and what switches into a task and
/// comes back on the same thread.
const SWITCH: &str = "tondo_runtime::tasks::stacks::switch";
const INTO: &str = "tondo_runtime::tasks::work::run";
/// The module of the runtime's calls into the program's code, which may
/// switch the task.
const COMPILED: &str = "tondo_runtime::compiled::";

/// Whether a function of the runtime, by its symbol, switches the task or
/// calls the program's code, which may.
fn switches(raw: &str) -> bool {
    let name = shown(raw);
    name == SWITCH || name.trim_start_matches('<').starts_with(COMPILED)
}

/// A use of a thread-local's address made before a call that may switch
/// the task.
pub struct Stale {
    pub function: String,
    pub thread_local: String,
    /// Where it is used, in the function.
    pub at: Vec<usize>,
    /// The call before it, where in the function, and the calls from it to
    /// `stacks::switch`.
    pub call_at: usize,
    pub path: Vec<String>,
    /// Why the runtime's state allows it, when `ALLOWED` names it.
    pub allowed: Option<&'static str>,
}

/// What the check found in the runtime.
pub struct Report {
    pub stale: Vec<Stale>,
    /// The entries of `ALLOWED` that match no use.
    pub unmatched: Vec<(&'static str, &'static str)>,
    pub functions: usize,
    pub reading: usize,
    pub switching: usize,
}

impl Report {
    /// Whether every use is allowed and every allowed one is still there.
    pub fn ok(&self) -> bool {
        self.stale.iter().all(|s| s.allowed.is_some()) && self.unmatched.is_empty()
    }

    pub fn text(&self) -> String {
        let mut out = String::new();
        for stale in &self.stale {
            let at: Vec<String> = stale.at.iter().map(|at| format!("+{at:#x}")).collect();
            out.push_str(&format!(
                "{}: the address of {} used at {} was made before the call at +{:#x}, which may switch the task:\n",
                stale.function,
                stale.thread_local,
                at.join(", "),
                stale.call_at
            ));
            if stale.at.contains(&stale.call_at) {
                out.push_str(&format!(
                    "    at +{:#x} it is given to that call, which may use it on another thread\n",
                    stale.call_at
                ));
            }
            for (n, function) in stale.path.iter().enumerate() {
                out.push_str(&format!("    {}{function}\n", if n == 0 { "" } else { "→ " }));
            }
            if let Some(reason) = stale.allowed {
                out.push_str(&format!("    allowed: {reason}\n"));
            }
        }
        for (function, thread_local) in &self.unmatched {
            out.push_str(&format!(
                "the allowed use of {thread_local} in {function} is no longer in the runtime: take it out of ALLOWED \
                 in crates/tondo/src/thread_locals.rs\n"
            ));
        }
        let refused = self.stale.iter().filter(|s| s.allowed.is_none()).count();
        if refused > 0 {
            out.push_str(&format!(
                "{refused} {} of a thread-local's address after a call that may switch the task to another thread, \
                 where the address is the thread's the task left: read and set the thread-local through functions \
                 marked #[inline(never)], as `worker` and `undelivered` are, so that its address is taken on the \
                 thread the task is on; where the runtime's state keeps the task on its thread between the two, add \
                 the use to ALLOWED in crates/tondo/src/thread_locals.rs with that state, in one sentence. `tondo asm \
                 --runtime <function>` shows the code\n",
                if refused == 1 { "use" } else { "uses" }
            ));
        } else if self.unmatched.is_empty() {
            let allowed = match self.stale.len() {
                0 => String::new(),
                n => format!(" but where allowed, {n} {}", if n == 1 { "use" } else { "uses" }),
            };
            out.push_str(&format!(
                "no address of a thread-local outlives a call that may switch its task{allowed}: {} functions of the \
                 runtime read, {} with a thread-local, {} that may switch\n",
                self.functions, self.reading, self.switching
            ));
        }
        out
    }

    pub fn json(&self) -> Value {
        let stale: Vec<Value> = self
            .stale
            .iter()
            .map(|s| {
                json!({
                    "function": s.function,
                    "thread_local": s.thread_local,
                    "at": s.at,
                    "call_at": s.call_at,
                    "path": s.path,
                    "allowed": s.allowed,
                })
            })
            .collect();
        let unmatched: Vec<Value> =
            self.unmatched.iter().map(|(f, t)| json!({ "function": f, "thread_local": t })).collect();
        json!({
            "stale": stale,
            "unmatched": unmatched,
            "functions": self.functions,
            "reading": self.reading,
            "switching": self.switching,
        })
    }
}

/// One instruction: where it is in its function, its text, the function a
/// relocation in it names, and the thread-local one names.
struct Instruction {
    at: usize,
    end: usize,
    text: String,
    target: Option<String>,
    thread_local: Option<String>,
}

struct Function {
    name: String,
    body: Vec<Instruction>,
}

/// The instruction sets the check reads, as the runtime's objects say.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Isa {
    X86,
    Arm,
}

impl Isa {
    fn of(architecture: object::Architecture) -> Option<Isa> {
        match architecture {
            object::Architecture::X86_64 => Some(Isa::X86),
            object::Architecture::Aarch64 => Some(Isa::Arm),
            _ => None,
        }
    }

    /// Where a call gives its result.
    fn result(self) -> &'static str {
        match self {
            Isa::X86 => "rax",
            Isa::Arm => "x0",
        }
    }

    /// Where a call takes its arguments, and where a function gives back
    /// its result.
    fn arguments(self) -> &'static [&'static str] {
        match self {
            Isa::X86 => &["rdi", "rsi", "rdx", "rcx", "r8", "r9"],
            Isa::Arm => &["x0", "x1", "x2", "x3", "x4", "x5", "x6", "x7"],
        }
    }

    fn results(self) -> &'static [&'static str] {
        match self {
            Isa::X86 => &["rax", "rdx"],
            Isa::Arm => &["x0", "x1"],
        }
    }

    /// The registers a call may change.
    fn clobbered(self) -> &'static [&'static str] {
        match self {
            Isa::X86 => &["rax", "rcx", "rdx", "rsi", "rdi", "r8", "r9", "r10", "r11"],
            Isa::Arm => &[
                "x0", "x1", "x2", "x3", "x4", "x5", "x6", "x7", "x8", "x9", "x10", "x11", "x12", "x13", "x14", "x15",
                "x16", "x17", "x18", "x30",
            ],
        }
    }

    /// The stack's pointer and the frame's.
    fn frame(self) -> &'static [&'static str] {
        match self {
            Isa::X86 => &["rsp", "rbp"],
            Isa::Arm => &["sp", "x29"],
        }
    }

    /// Whether a branch's `$+n` counts from the instruction's end, as
    /// x86's, or from the instruction itself, as AArch64's.
    fn counts_from_end(self) -> bool {
        self == Isa::X86
    }

    /// A register by its full name, as `rax` for `eax` or `al`.
    fn register(self, word: &str) -> Option<String> {
        match self {
            Isa::X86 => {
                let full = match word {
                    "rip" => return None,
                    "al" | "ah" | "ax" | "eax" | "rax" => "rax",
                    "bl" | "bh" | "bx" | "ebx" | "rbx" => "rbx",
                    "cl" | "ch" | "cx" | "ecx" | "rcx" => "rcx",
                    "dl" | "dh" | "dx" | "edx" | "rdx" => "rdx",
                    "sil" | "si" | "esi" | "rsi" => "rsi",
                    "dil" | "di" | "edi" | "rdi" => "rdi",
                    "bpl" | "bp" | "ebp" | "rbp" => "rbp",
                    "spl" | "sp" | "esp" | "rsp" => "rsp",
                    _ => {
                        let number = word.strip_prefix('r')?;
                        let digits = number.trim_end_matches(['b', 'w', 'd']);
                        let n: u8 = digits.parse().ok()?;
                        return (8..16).contains(&n).then(|| format!("r{n}"));
                    }
                };
                Some(full.to_string())
            }
            Isa::Arm => {
                match word {
                    "sp" | "wsp" => return Some("sp".into()),
                    "fp" => return Some("x29".into()),
                    "lr" => return Some("x30".into()),
                    _ => {}
                }
                let number = word.strip_prefix('x').or_else(|| word.strip_prefix('w'))?;
                let n: u8 = number.parse().ok()?;
                (n < 31).then(|| format!("x{n}"))
            }
        }
    }

    fn kind(self, mnemonic: &str, operands: &[&str]) -> Kind {
        use Kind::*;
        match self {
            Isa::X86 => match mnemonic {
                "call" => Call,
                "jmp" => Jump,
                "ret" | "retf" => Return,
                "ud2" | "int3" | "hlt" => Stop,
                m if m.starts_with('j') => Branch,
                "cmp" | "test" | "bt" | "nop" => NoWrite,
                "push" => Push,
                "pop" => Pop,
                "leave" => Leave,
                m if m.starts_with("cmov") => Join,
                "mov" | "movabs" | "lea" => Copy,
                "add" | "sub" | "adc" | "sbb" | "or" | "and" => Join,
                "xchg" => Swap,
                _ => Other,
            },
            Isa::Arm => match mnemonic {
                "bl" | "blr" | "blraa" | "blrab" | "blraaz" | "blrabz" => Call,
                "b" | "br" | "braa" | "brab" | "braaz" | "brabz" => Jump,
                "ret" | "retaa" | "retab" => Return,
                "brk" | "udf" | "hlt" => Stop,
                "cbz" | "cbnz" | "tbz" | "tbnz" => Branch,
                m if m.starts_with("b.") => Branch,
                "cmp" | "cmn" | "tst" | "nop" | "prfm" | "dmb" | "dsb" | "isb" => NoWrite,
                m if m.starts_with("st") && !m.starts_with("stx") && !m.starts_with("stlx") => Store,
                "ldp" | "ldnp" | "ldpsw" => LoadPair,
                "mov" | "movz" | "ldr" | "ldur" | "adrp" | "adr" => Copy,
                // It sets some bits of its register, and keeps the others.
                "movk" => NoWrite,
                "add" | "adds" | "sub" | "subs" | "orr" | "and" => Join,
                m if m.starts_with("csel") => Join,
                _ if operands.is_empty() => NoWrite,
                _ => Other,
            },
        }
    }

    /// Whether an instruction reads the thread's own pointer: on x86 the
    /// word at `fs:0`, which holds it; an access at `fs:` and a
    /// thread-local's offset reaches that thread-local in the thread the
    /// code runs on.
    fn thread_pointer(self, instruction: &Instruction) -> bool {
        let text = instruction.text.as_str();
        match self {
            Isa::X86 => {
                let (mnemonic, operands) = parts(text);
                mnemonic == "mov"
                    && instruction.thread_local.is_none()
                    && operands.get(1).is_some_and(|o| o.ends_with("fs:[0x0]"))
            }
            Isa::Arm => text.starts_with("mrs ") && text.contains("tpidr_el0"),
        }
    }
}

/// What an instruction does that this follows.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Call,
    Jump,
    Branch,
    Return,
    Stop,
    /// Writes no register.
    NoWrite,
    /// Its first operand's register or slot takes the second's value.
    Copy,
    /// Its first operand's register takes its own value and the others'.
    Join,
    Swap,
    /// x86's: a register or a constant pushed on the stack, a register
    /// popped from it, and the frame's pointer let go of.
    Push,
    Pop,
    Leave,
    /// Its first operands stored to the memory after them: AArch64's.
    Store,
    /// Its first registers loaded from the memory after them.
    LoadPair,
    /// Its first operand takes a value made of none of its others.
    Other,
}

/// A name as a person reads it, without the crates' hashes.
fn shown(raw: &str) -> String {
    format!("{:#}", rustc_demangle::demangle(raw))
}

/// A thread-local by its name, without the parts its macro adds.
fn thread_local_name(raw: &str) -> String {
    let name = shown(raw);
    name.split("::{").next().unwrap_or(&name).to_string()
}

/// The uses of thread-locals' addresses after a call that may switch the
/// task, in the runtime's archive `bytes`.
pub fn check(bytes: &[u8]) -> Result<Report, String> {
    let archive = object::read::archive::ArchiveFile::parse(bytes).map_err(|e| format!("the runtime: {e}"))?;
    let mut functions = Vec::new();
    let mut found = None;
    for member in archive.members().flatten() {
        if !String::from_utf8_lossy(member.name()).starts_with("tondo_runtime-") {
            continue;
        }
        let data = member.data(bytes).map_err(|e| format!("the runtime: {e}"))?;
        let file = object::File::parse(data).map_err(|e| format!("the runtime: {e}"))?;
        let isa = Isa::of(file.architecture())
            .ok_or_else(|| format!("the runtime is for {:?}, which the check does not read", file.architecture()))?;
        found = Some((isa, file.format() == object::BinaryFormat::MachO));
        read_object(&file, &mut functions);
    }
    let (isa, macho) = found.ok_or("the runtime's archive has none of its own objects")?;
    analyze(isa, macho, &functions)
}

/// What `check` finds in the functions of the runtime, of `isa`, and Mach-O
/// objects with `macho`.
fn analyze(isa: Isa, macho: bool, functions: &[Function]) -> Result<Report, String> {
    let callees = callees(isa, functions);
    let switching = may_switch(functions, &callees);
    let returning = returning(isa, functions);
    let own: HashSet<&str> = functions.iter().map(|f| f.name.as_str()).collect();
    if !switching.iter().any(|f| shown(f) == SWITCH)
        || !switching.iter().any(|f| shown(f) != SWITCH && switches(f))
        || !functions.iter().any(|f| shown(&f.name) == INTO)
    {
        return Err(format!(
            "the runtime has no `{SWITCH}`, no function in `{COMPILED}` or no `{INTO}`: the check knows what \
             switches a task by their names, in crates/tondo/src/thread_locals.rs"
        ));
    }
    let reading: Vec<&Function> =
        functions.iter().filter(|f| f.body.iter().any(|i| i.thread_local.is_some() || isa.thread_pointer(i))).collect();
    if reading.is_empty() {
        return Err("no function of the runtime reads a thread-local: the check reads none of them".into());
    }
    let mut stale: Vec<Stale> = Vec::new();
    for function in &reading {
        let name = shown(&function.name);
        let mut uses: Vec<(String, usize, String, usize)> =
            stale_uses(isa, macho, function, &switching, &returning, &own)
                .into_iter()
                .map(|(thread_local, at, call_at, call)| (thread_local, call_at, call, at))
                .collect();
        uses.sort();
        for (thread_local, call_at, call, at) in uses {
            if let Some(last) = stale.last_mut()
                && last.function == name
                && last.thread_local == thread_local
                && last.call_at == call_at
            {
                last.at.push(at);
                continue;
            }
            let allowed = ALLOWED.iter().find(|(f, t, _)| name.contains(f) && thread_local.contains(t)).map(|e| e.2);
            let path = path_to_switch(&call, &callees, &switching);
            stale.push(Stale { function: name.clone(), thread_local, at: vec![at], call_at, path, allowed });
        }
    }
    let unmatched = ALLOWED
        .iter()
        .filter(|(f, t, _)| !stale.iter().any(|s| s.function.contains(f) && s.thread_local.contains(t)))
        .map(|(f, t, _)| (*f, *t))
        .collect();
    Ok(Report { stale, unmatched, functions: functions.len(), reading: reading.len(), switching: switching.len() })
}

fn read_object(file: &object::File, out: &mut Vec<Function>) {
    let macho = file.format() == object::BinaryFormat::MachO;
    let plain = |raw: &str| -> String { if macho { raw.strip_prefix('_').unwrap_or(raw) } else { raw }.to_string() };
    // The name of what a relocation reaches: a function, by its symbol or
    // by the section of its own it is in, and whether it is a thread-local.
    let reached = |target: object::RelocationTarget, flags: object::RelocationFlags| -> (Option<String>, bool) {
        let object::RelocationTarget::Symbol(index) = target else { return (None, false) };
        let Ok(symbol) = file.symbol_by_index(index) else { return (None, false) };
        let tls_relocation = match flags {
            // TLSGD, TLSLD, DTPOFF32, GOTTPOFF, TPOFF32; GOTPC32_TLSDESC, TLSDESC_CALL.
            object::RelocationFlags::Elf { r_type } if file.architecture() == object::Architecture::X86_64 => {
                matches!(r_type.0, 19..=23 | 34 | 35)
            }
            // The TLS relocations of AArch64's ELF, 0x200 to 0x23f.
            object::RelocationFlags::Elf { r_type } => (0x200..0x240).contains(&r_type.0),
            // X86_64_RELOC_TLV; ARM64_RELOC_TLVP_LOAD_PAGE21 and PAGEOFF12.
            object::RelocationFlags::MachO { r_type, .. } if file.architecture() == object::Architecture::X86_64 => {
                r_type.0 == 9
            }
            object::RelocationFlags::MachO { r_type, .. } => matches!(r_type.0, 8 | 9),
            _ => false,
        };
        let tls = tls_relocation
            || symbol.kind() == object::SymbolKind::Tls
            || symbol
                .section_index()
                .and_then(|i| file.section_by_index(i).ok())
                .is_some_and(|s| matches!(s.kind(), object::SectionKind::Tls | object::SectionKind::TlsVariables));
        let name = match symbol.kind() {
            object::SymbolKind::Section => symbol
                .section_index()
                .and_then(|i| file.section_by_index(i).ok())
                .and_then(|s| s.name().ok().map(|n| n.strip_prefix(".text.").unwrap_or(n).to_string())),
            _ => symbol.name().ok().map(&plain),
        };
        (name, tls)
    };
    let mut starts: Vec<(usize, u64)> = file
        .symbols()
        .filter(|s| !s.is_undefined())
        .filter_map(|s| Some((s.section_index()?.0, s.address())))
        .collect();
    starts.sort_unstable();
    let mut relocations: HashMap<usize, Vec<(u64, Option<String>, bool)>> = HashMap::new();
    for section in file.sections() {
        if section.kind() != object::SectionKind::Text {
            continue;
        }
        let list = relocations.entry(section.index().0).or_default();
        for (at, relocation) in section.relocations() {
            let (name, tls) = reached(relocation.target(), relocation.flags());
            list.push((at, name, tls));
        }
        list.sort_by_key(|(at, ..)| *at);
    }
    for symbol in file.symbols() {
        if symbol.kind() != object::SymbolKind::Text || symbol.is_undefined() {
            continue;
        }
        let (Ok(raw), Some(index)) = (symbol.name(), symbol.section_index()) else { continue };
        let Ok(section) = file.section_by_index(index) else { continue };
        let Ok(code) = section.data() else { continue };
        let size = match symbol.size() {
            0 => {
                let next = starts.iter().find(|&&(s, a)| s == index.0 && a > symbol.address()).map(|&(_, a)| a);
                next.unwrap_or(section.address() + section.size()).saturating_sub(symbol.address())
            }
            size => size,
        };
        let start = (symbol.address() - section.address()) as usize;
        let Some(code) = code.get(start..start + size as usize) else { continue };
        let reloc = relocations.get(&index.0).map(Vec::as_slice).unwrap_or(&[]);
        let body = crate::disassembly::decode(code)
            .into_iter()
            .map(|(at, length, text)| {
                let range = (start + at) as u64..(start + at + length) as u64;
                let first = reloc.partition_point(|(r, ..)| *r < range.start);
                let (mut target, mut thread_local) = (None, None);
                for (_, name, tls) in reloc[first..].iter().take_while(|(r, ..)| range.contains(r)) {
                    match (name, tls) {
                        (Some(name), true) => thread_local = Some(name.clone()),
                        (Some(name), false) => target = Some(name.clone()),
                        _ => {}
                    }
                }
                Instruction { at, end: at + length, text, target, thread_local }
            })
            .collect();
        out.push(Function { name: plain(raw), body });
    }
}

/// What a register or a slot of the frame holds that this follows: what
/// leads to a thread-local, as its descriptor or offset, or its address,
/// with the call that may have switched the task since it was made: names
/// and calls by their numbers in the function's `Flow`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Held {
    Descriptor(u32),
    /// What an ELF descriptor gives: the thread-local's offset from the
    /// thread's pointer, which in a library loaded while the program runs
    /// is the thread's own too.
    Offset(u32, Option<u32>),
    Address(u32, Option<u32>),
    /// The address of one of the runtime's functions, loaded from the
    /// table of the image's addresses to be called through a register.
    Function(u32),
}

/// How a call finds a thread-local, when it does.
#[derive(Clone, Copy)]
enum Finder {
    Address,
    Variable,
    Descriptor,
}

/// A register, by the number of its name; a slot of the frame, by its
/// offset from where the stack's pointer is when the function starts; or,
/// where the check lost count of the stack's or the frame's pointer, one at
/// an offset from it.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Place {
    Register(u32),
    Slot(i64),
    From(u32, i64),
}

/// What the registers and slots hold before an instruction, and where the
/// stack's and the frame's pointers are from the stack's at the start,
/// while the check can count them.
#[derive(Clone)]
struct State {
    places: BTreeMap<Place, BTreeSet<Held>>,
    stack: Option<i64>,
    frame: Option<i64>,
}

impl State {
    fn get(&self, place: Place) -> BTreeSet<Held> {
        self.places.get(&place).cloned().unwrap_or_default()
    }

    fn set(&mut self, place: Place, value: BTreeSet<Held>) {
        if value.is_empty() {
            self.places.remove(&place);
        } else {
            self.places.insert(place, value);
        }
    }

    /// Takes in what `other` holds, from another path; whether that
    /// changed it.
    fn merge(&mut self, other: &State) -> bool {
        let mut changed = false;
        for (place, value) in &other.places {
            let entry = self.places.entry(*place).or_default();
            let size = entry.len();
            entry.extend(value.iter().copied());
            changed |= entry.len() != size;
        }
        for (mine, theirs) in [(&mut self.stack, other.stack), (&mut self.frame, other.frame)] {
            if mine.is_some() && *mine != theirs {
                *mine = None;
                changed = true;
            }
        }
        changed
    }
}

/// The thread's own pointer, before an offset names a thread-local of it.
const POINTER: &str = "the thread's pointer";

/// An instruction's mnemonic, past its prefixes, and its operands.
fn parts(text: &str) -> (&str, Vec<&str>) {
    let mut rest = text.trim();
    let mut mnemonic = "";
    while !rest.is_empty() {
        let (word, after) = rest.split_once(' ').unwrap_or((rest, ""));
        rest = after.trim_start();
        if !matches!(word, "lock" | "rep" | "repz" | "repnz" | "repe" | "repne" | "notrack" | "bnd") {
            mnemonic = word;
            break;
        }
    }
    let mut operands = Vec::new();
    let (mut depth, mut from) = (0, 0);
    for (at, c) in rest.char_indices() {
        match c {
            '[' | '{' => depth += 1,
            ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                operands.push(rest[from..at].trim());
                from = at + 1;
            }
            _ => {}
        }
    }
    if !rest[from..].trim().is_empty() {
        operands.push(rest[from..].trim());
    }
    (mnemonic, operands)
}

fn registers(isa: Isa, operand: &str) -> Vec<String> {
    operand.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').filter_map(|w| isa.register(w)).collect()
}

fn memory(operand: &str) -> bool {
    operand.contains('[')
}

/// The register and the offset an operand's memory is at, when it is one
/// register and a constant: `[rbp - 0x50]`, `[sp, #0x10]` or `[sp, #-0x10]!`.
fn based(isa: Isa, operand: &str) -> Option<(String, i64)> {
    let inner = &operand[operand.find('[')? + 1..operand.rfind(']')?];
    let (mut base, mut offset, mut sign) = (None, 0, 1);
    for word in inner.split([' ', ',']).filter(|w| !w.is_empty()) {
        match word {
            "+" => sign = 1,
            "-" => sign = -1,
            _ => match isa.register(word) {
                Some(register) => {
                    if base.replace(register).is_some() {
                        return None;
                    }
                }
                None => {
                    offset += sign * immediate(word)?;
                    sign = 1;
                }
            },
        }
    }
    Some((base?, offset))
}

/// A constant operand: `0x58`, `#0x10`, `#-0x10`, or `0xffffffffffffff80`
/// for -0x80.
fn immediate(word: &str) -> Option<i64> {
    let word = word.trim_start_matches('#');
    let (negative, digits) = word.strip_prefix('-').map_or((false, word), |d| (true, d));
    let value = match digits.strip_prefix("0x") {
        Some(hex) => u64::from_str_radix(hex, 16).ok()? as i64,
        None => digits.parse().ok()?,
    };
    Some(if negative { -value } else { value })
}

/// The bytes a register of a pair takes in memory.
fn width(register: &str) -> i64 {
    match register.chars().next() {
        Some('w' | 's') => 4,
        Some('q') => 16,
        _ => 8,
    }
}

/// Where a branch's operand `$+n` or `$-n` goes, in its function.
fn branch(isa: Isa, instruction: &Instruction, operand: &str) -> Option<usize> {
    let rest = operand.strip_prefix('$')?;
    let (sign, hex) = rest.split_at(1);
    let n = i64::from_str_radix(hex.trim_start_matches("0x"), 16).ok()?;
    let from = if isa.counts_from_end() { instruction.end } else { instruction.at } as i64;
    let to = if sign == "-" { from - n } else { from + n };
    usize::try_from(to).ok()
}

/// The names of registers and thread-locals, and the calls, a function's
/// flow numbers, and how it reads operands.
struct Flow {
    isa: Isa,
    names: Vec<String>,
    numbers: HashMap<String, u32>,
    calls: Vec<(usize, String)>,
}

impl Flow {
    fn new(isa: Isa) -> Flow {
        let mut flow = Flow { isa, names: Vec::new(), numbers: HashMap::new(), calls: Vec::new() };
        flow.number(POINTER);
        flow
    }

    fn number(&mut self, name: &str) -> u32 {
        if let Some(&n) = self.numbers.get(name) {
            return n;
        }
        let n = self.names.len() as u32;
        self.names.push(name.to_string());
        self.numbers.insert(name.to_string(), n);
        n
    }

    /// A call by where it is, the same each time the flow comes to it.
    fn call(&mut self, at: usize, target: &str) -> u32 {
        match self.calls.iter().position(|(a, _)| *a == at) {
            Some(n) => n as u32,
            None => {
                self.calls.push((at, target.to_string()));
                self.calls.len() as u32 - 1
            }
        }
    }

    fn register(&mut self, name: &str) -> Place {
        Place::Register(self.number(name))
    }

    /// The registers an operand names.
    fn registers(&mut self, operand: &str) -> Vec<Place> {
        registers(self.isa, operand).iter().map(|r| self.register(r)).collect()
    }

    /// What the registers an operand names hold, together.
    fn held(&mut self, state: &State, operand: &str) -> BTreeSet<Held> {
        self.registers(operand).into_iter().flat_map(|r| state.get(r)).collect()
    }

    /// The runtime's functions an operand, a register or a slot, may hold:
    /// where a call or a jump through it goes.
    fn functions(&mut self, state: &State, operand: &str) -> Vec<String> {
        let held = match memory(operand) {
            true => self.slot(state, operand, 0).map(|p| state.get(p)).unwrap_or_default(),
            false => self.held(state, operand),
        };
        held.iter()
            .filter_map(|h| if let Held::Function(n) = h { Some(self.names[*n as usize].clone()) } else { None })
            .collect()
    }

    /// The stale addresses `registers` hold: the thread-local and the call.
    fn stale(&mut self, state: &State, registers: &[&str]) -> Vec<(u32, u32)> {
        let held: BTreeSet<Held> = registers.iter().flat_map(|r| self.held(state, r)).collect();
        stale_in(&held).collect()
    }

    /// Whether `register` is the stack's pointer, or the frame's.
    fn pointer(&self, register: &str) -> Option<bool> {
        let [stack, frame] = self.isa.frame() else { unreachable!() };
        match register {
            r if r == *stack => Some(true),
            r if r == *frame => Some(false),
            _ => None,
        }
    }

    /// Where the stack's or the frame's pointer is, from the stack's at the
    /// start.
    fn at(&self, state: &State, register: &str) -> Option<i64> {
        match self.pointer(register)? {
            true => state.stack,
            false => state.frame,
        }
    }

    /// Counts a write to the stack's or the frame's pointer `register`.
    fn moved(&self, state: &mut State, register: &str, to: Option<i64>) {
        match self.pointer(register) {
            Some(true) => state.stack = to,
            Some(false) => state.frame = to,
            None => {}
        }
    }

    /// The slot of the frame at `extra` bytes past where an operand's
    /// memory is, when it is at a constant from the stack's or the frame's
    /// pointer.
    fn slot(&mut self, state: &State, operand: &str, extra: i64) -> Option<Place> {
        let (base, offset) = based(self.isa, operand)?;
        self.pointer(&base)?;
        Some(match self.at(state, &base) {
            Some(at) => Place::Slot(at + offset + extra),
            None => Place::From(self.number(&base), offset + extra),
        })
    }

    /// Counts what an AArch64 load or store with `!` or a constant after
    /// its memory does to the stack's or the frame's pointer it is at.
    fn written_back(&self, state: &mut State, operands: &[&str]) {
        let Some(m) = operands.iter().position(|o| memory(o)) else { return };
        let Some((base, offset)) = based(self.isa, operands[m]) else { return };
        let by = match operands.get(m + 1) {
            Some(after) if self.isa == Isa::Arm => immediate(after),
            _ if operands[m].ends_with('!') => Some(offset),
            _ => return,
        };
        let to = self.at(state, &base).zip(by).map(|(at, by)| at + by);
        self.moved(state, &base, to);
    }
}

/// The stale addresses of a value: the thread-local and the call.
fn stale_in(value: &BTreeSet<Held>) -> impl Iterator<Item = (u32, u32)> + '_ {
    value.iter().filter_map(|h| if let Held::Address(n, Some(c)) = h { Some((*n, *c)) } else { None })
}

/// What a value made of these holds: an offset added to the thread's
/// pointer is the address of the thread-local the offset names.
fn joined(mut value: BTreeSet<Held>) -> BTreeSet<Held> {
    let names: Vec<(u32, Option<u32>)> = value
        .iter()
        .filter_map(|h| match h {
            Held::Descriptor(n) => Some((*n, None)),
            Held::Offset(n, by) => Some((*n, *by)),
            Held::Address(..) | Held::Function(_) => None,
        })
        .collect();
    let pointers: Vec<Held> = value.iter().filter(|h| matches!(h, Held::Address(0, _))).copied().collect();
    if !names.is_empty() && !pointers.is_empty() {
        for pointer in pointers {
            value.remove(&pointer);
            if let Held::Address(_, by) = pointer {
                value.extend(names.iter().map(|&(name, stale)| Held::Address(name, stale.or(by))));
            }
        }
        value.retain(|h| matches!(h, Held::Address(..)));
    }
    value
}

/// What each function calls, jumps or branches to, by name.
fn callees(isa: Isa, functions: &[Function]) -> HashMap<&str, Vec<&str>> {
    let own: HashSet<&str> = functions.iter().map(|f| f.name.as_str()).collect();
    let mut out: HashMap<&str, Vec<&str>> = HashMap::new();
    for function in functions {
        let list = out.entry(function.name.as_str()).or_default();
        for instruction in &function.body {
            let Some(target) = &instruction.target else { continue };
            let (mnemonic, operands) = parts(&instruction.text);
            match isa.kind(mnemonic, &[]) {
                // A branch with a relocation is a tail call made only on one
                // condition.
                Kind::Call | Kind::Jump | Kind::Branch => list.push(target.as_str()),
                // One of the runtime's functions loaded from the table of the
                // image's addresses, which the code loads to call it through
                // a register.
                Kind::Copy
                    if mnemonic != "lea"
                        && own.contains(target.as_str())
                        && operands.get(1).is_some_and(|o| memory(o))
                        && !operands.first().is_some_and(|o| memory(o)) =>
                {
                    list.push(target.as_str())
                }
                _ => {}
            }
        }
    }
    out
}

/// The functions whose calls may switch the task out of its thread.
fn may_switch(functions: &[Function], callees: &HashMap<&str, Vec<&str>>) -> HashSet<String> {
    let mut callers: HashMap<&str, Vec<&str>> = HashMap::new();
    for (&caller, list) in callees {
        for &callee in list {
            callers.entry(callee).or_default().push(caller);
        }
    }
    let mut seen: HashSet<String> = HashSet::new();
    let mut work: Vec<&str> = functions.iter().filter(|f| switches(&f.name)).map(|f| f.name.as_str()).collect();
    while let Some(function) = work.pop() {
        if shown(function) == INTO || !seen.insert(function.to_string()) {
            continue;
        }
        work.extend(callers.get(function).into_iter().flatten());
    }
    seen
}

/// The shortest way from `call` to `stacks::switch` or to a call into the
/// program's code, through functions that may switch, by their names as a
/// person reads them.
fn path_to_switch(call: &str, callees: &HashMap<&str, Vec<&str>>, switching: &HashSet<String>) -> Vec<String> {
    let mut before: HashMap<&str, &str> = HashMap::new();
    let mut work: VecDeque<&str> = VecDeque::from([call]);
    let mut seen: HashSet<&str> = HashSet::from([call]);
    while let Some(function) = work.pop_front() {
        if switches(function) {
            let mut path = vec![shown(function)];
            let mut at = function;
            while let Some(&from) = before.get(at) {
                path.push(shown(from));
                at = from;
            }
            path.reverse();
            return path;
        }
        for &next in callees.get(function).into_iter().flatten() {
            if switching.contains(next) && shown(next) != INTO && seen.insert(next) {
                before.insert(next, function);
                work.push_back(next);
            }
        }
    }
    vec![shown(call)]
}

/// The functions that may return: with a return, or a jump to one that may
/// or that is not the runtime's, or a jump through a pointer.
fn returning(isa: Isa, functions: &[Function]) -> HashSet<String> {
    let own: HashSet<&str> = functions.iter().map(|f| f.name.as_str()).collect();
    let mut out: HashSet<String> = HashSet::new();
    loop {
        let mut more = Vec::new();
        for function in functions.iter().filter(|f| !out.contains(&f.name)) {
            let returns = function.body.iter().any(|i| {
                let (mnemonic, operands) = parts(&i.text);
                match isa.kind(mnemonic, &operands) {
                    Kind::Return => true,
                    Kind::Jump => match &i.target {
                        Some(target) => !own.contains(target.as_str()) || out.contains(target),
                        None => operands.first().is_some_and(|o| !o.starts_with('$')),
                    },
                    Kind::Branch => i.target.as_ref().is_some_and(|t| !own.contains(t.as_str()) || out.contains(t)),
                    _ => false,
                }
            });
            if returns {
                more.push(function.name.clone());
            }
        }
        if more.is_empty() {
            return out;
        }
        out.extend(more);
    }
}

/// Where `function` uses the address of a thread-local made before a call
/// that may switch the task: the thread-local, where, where that call is,
/// and what it calls.
fn stale_uses(
    isa: Isa,
    macho: bool,
    function: &Function,
    switching: &HashSet<String>,
    returning: &HashSet<String>,
    own: &HashSet<&str>,
) -> BTreeSet<(String, usize, usize, String)> {
    let body = &function.body;
    let index: HashMap<usize, usize> = body.iter().enumerate().map(|(i, x)| (x.at, i)).collect();
    let kinds: Vec<(Kind, Vec<&str>, &str)> = body
        .iter()
        .map(|i| {
            let (mnemonic, operands) = parts(&i.text);
            (isa.kind(mnemonic, &operands), operands, mnemonic)
        })
        .collect();
    let ends = |i: usize| -> bool {
        let (kind, _, _) = &kinds[i];
        match kind {
            Kind::Jump | Kind::Return | Kind::Stop => true,
            Kind::Call => body[i].target.as_ref().is_some_and(|t| own.contains(t.as_str()) && !returning.contains(t)),
            _ => false,
        }
    };
    // Where a jump through a pointer may go: as the cases of a table of
    // jumps, any start of a block, after an instruction that does not go
    // on to the next or that may branch, or where a branch of the function
    // goes. A case may be one a branch reaches too, and a jump with a
    // relocation leaves the function.
    let branched: HashSet<usize> = body
        .iter()
        .zip(&kinds)
        .filter(|(instruction, (kind, ..))| matches!(kind, Kind::Jump | Kind::Branch) && instruction.target.is_none())
        .filter_map(|(instruction, (_, operands, _))| operands.last().and_then(|o| branch(isa, instruction, o)))
        .filter_map(|to| index.get(&to).copied())
        .collect();
    let landings: Vec<usize> =
        (1..body.len()).filter(|&i| ends(i - 1) || kinds[i - 1].0 == Kind::Branch || branched.contains(&i)).collect();
    let mut flow = Flow::new(isa);
    let mut states: Vec<Option<State>> = vec![None; body.len()];
    // In the order of the code, which takes each block once its paths in
    // are done, but around loops.
    let mut work = BTreeSet::from([0]);
    states[0] = Some(State { places: BTreeMap::new(), stack: Some(0), frame: None });
    let mut found: BTreeSet<(u32, usize, u32)> = BTreeSet::new();
    while let Some(i) = work.pop_first() {
        let Some(mut state) = states[i].clone() else { continue };
        let instruction = &body[i];
        let (kind, operands, mnemonic) = &kinds[i];
        let (kind, mnemonic) = (*kind, *mnemonic);
        // A use: memory at a stale address.
        if mnemonic != "lea" && !mnemonic.starts_with("nop") && !mnemonic.starts_with("prfm") {
            for operand in operands.iter().filter(|o| memory(o)) {
                for value in flow.held(&state, operand) {
                    if let Held::Address(name, Some(call)) = value {
                        found.insert((name, instruction.at, call));
                    }
                }
            }
        }
        let first = operands.first().copied().unwrap_or("");
        let destination = registers(isa, first).into_iter().next().filter(|_| !memory(first));
        let mut next = if i + 1 < body.len() { vec![i + 1] } else { vec![] };
        if isa.thread_pointer(instruction) {
            for register in flow.registers(first) {
                state.set(register, BTreeSet::from([Held::Address(0, None)]));
            }
        } else {
            match kind {
                Kind::Call => {
                    // Through a register that holds one of the runtime's
                    // functions, the call goes there.
                    let through = match instruction.target {
                        None => flow.functions(&state, first),
                        Some(_) => Vec::new(),
                    };
                    let target = instruction
                        .target
                        .as_deref()
                        .or_else(|| through.iter().find(|t| switching.contains(t.as_str())).map(String::as_str));
                    // A use: a stale address given to the call.
                    for (name, call) in flow.stale(&state, isa.arguments()) {
                        found.insert((name, instruction.at, call));
                    }
                    let arguments: BTreeSet<Held> = isa.arguments().iter().flat_map(|r| flow.held(&state, r)).collect();
                    // What the call is given: its operand and first argument.
                    let mut given = flow.held(&state, first);
                    given.extend(flow.held(&state, isa.clobbered()[0]));
                    if isa == Isa::X86 {
                        given.extend(flow.held(&state, "rdi"));
                    }
                    let mut names: Vec<u32> = given
                        .iter()
                        .filter_map(|h| if let Held::Descriptor(n) = h { Some(*n) } else { None })
                        .collect();
                    if let Some(name) = &instruction.thread_local {
                        names.push(flow.number(&thread_local_name(name)));
                    }
                    // What finds a thread-local: `__tls_get_addr`, a C function
                    // that gives its address; Mach-O's `tlv_get_addr`, through
                    // a pointer or by name, which gives it too and keeps more
                    // registers; or ELF's descriptor, through a pointer, which
                    // gives its offset from the thread's pointer and changes
                    // only its result's register and the link's.
                    let finder = match target {
                        Some(t) if t.ends_with("tls_get_addr") => Some(Finder::Address),
                        Some(t) if t.ends_with("tlv_get_addr") => Some(Finder::Variable),
                        None if !names.is_empty() && macho => Some(Finder::Variable),
                        None if !names.is_empty() => Some(Finder::Descriptor),
                        _ => None,
                    };
                    let clobbered = match (finder, isa) {
                        (Some(Finder::Variable), Isa::X86) | (Some(Finder::Descriptor), Isa::X86) => &["rax"][..],
                        (Some(Finder::Variable), Isa::Arm) => &["x0", "x16", "x17", "x30"][..],
                        (Some(Finder::Descriptor), Isa::Arm) => &["x0", "x30"][..],
                        _ => isa.clobbered(),
                    };
                    for register in clobbered {
                        let register = flow.register(register);
                        state.places.remove(&register);
                    }
                    if let Some(finder) = finder
                        && !names.is_empty()
                    {
                        let made = names.iter().map(|&name| match finder {
                            Finder::Descriptor => Held::Offset(name, None),
                            Finder::Address | Finder::Variable => Held::Address(name, None),
                        });
                        let result = flow.register(isa.result());
                        state.set(result, made.collect());
                    } else if let Some(target) = target
                        && switching.contains(target)
                    {
                        let call = flow.call(instruction.at, target);
                        // A use: an address given to a call that may switch,
                        // which may use it on another thread.
                        for value in &arguments {
                            if let Held::Address(name, None) = *value {
                                found.insert((name, instruction.at, call));
                            }
                        }
                        for value in state.places.values_mut() {
                            *value = std::mem::take(value)
                                .into_iter()
                                .map(|h| match h {
                                    Held::Address(n, None) => Held::Address(n, Some(call)),
                                    Held::Offset(n, None) => Held::Offset(n, Some(call)),
                                    other => other,
                                })
                                .collect();
                        }
                    }
                    if ends(i) {
                        next.clear();
                    }
                }
                Kind::Jump => {
                    // A tail call: to a function by its name, or through a
                    // register that holds one of the runtime's.
                    let tail = instruction.target.is_some() || !flow.functions(&state, first).is_empty();
                    // A use: a stale address given to the function a tail
                    // call jumps to.
                    if tail {
                        for (name, call) in flow.stale(&state, isa.arguments()) {
                            found.insert((name, instruction.at, call));
                        }
                    }
                    next = match (tail, branch(isa, instruction, first)) {
                        (true, _) => vec![],
                        (false, Some(to)) => index.get(&to).copied().into_iter().collect(),
                        (false, None) => landings.clone(),
                    };
                }
                Kind::Branch => match &instruction.target {
                    // A tail call on one condition: a use as a jump's.
                    Some(_) => {
                        for (name, call) in flow.stale(&state, isa.arguments()) {
                            found.insert((name, instruction.at, call));
                        }
                    }
                    None => {
                        let to = operands.last().and_then(|o| branch(isa, instruction, o));
                        next.extend(to.and_then(|to| index.get(&to).copied()));
                    }
                },
                Kind::Return => {
                    // A use: a stale address given back.
                    for (name, call) in flow.stale(&state, isa.results()) {
                        found.insert((name, instruction.at, call));
                    }
                    next.clear();
                }
                Kind::Stop => next.clear(),
                Kind::NoWrite => {}
                Kind::Push => {
                    let value = flow.held(&state, first);
                    state.stack = state.stack.map(|at| at - 8);
                    if let Some(at) = state.stack {
                        state.set(Place::Slot(at), value);
                    }
                }
                Kind::Pop => {
                    let value = state.stack.map(|at| state.get(Place::Slot(at))).unwrap_or_default();
                    state.stack = state.stack.map(|at| at + 8);
                    if let Some(register) = &destination {
                        let place = flow.register(register);
                        state.set(place, value);
                        flow.moved(&mut state, register, None);
                    }
                }
                Kind::Leave => {
                    // The stack's pointer to the frame's, and the frame's
                    // popped.
                    state.stack = state.frame.map(|at| at + 8);
                    state.frame = None;
                }
                Kind::Store | Kind::LoadPair => {
                    let m = operands.iter().position(|o| memory(o)).unwrap_or(operands.len());
                    let mut extra = 0;
                    for operand in &operands[..m] {
                        let place = flow.slot(&state, operands.get(m).copied().unwrap_or(""), extra);
                        if kind == Kind::Store {
                            let value = flow.held(&state, operand);
                            match place {
                                Some(place) => state.set(place, value),
                                // A use: a stale address stored where the
                                // check does not follow it.
                                None => found.extend(stale_in(&value).map(|(n, c)| (n, instruction.at, c))),
                            }
                        } else {
                            let value = place.map(|p| state.get(p)).unwrap_or_default();
                            for register in registers(isa, operand) {
                                let place = flow.register(&register);
                                state.set(place, value.clone());
                                flow.moved(&mut state, &register, None);
                            }
                        }
                        extra += width(operand);
                    }
                    flow.written_back(&mut state, operands);
                }
                Kind::Copy => {
                    let source = operands.get(1).copied().unwrap_or("");
                    if let Some(register) = destination.as_deref()
                        && flow.pointer(register).is_some()
                    {
                        // The stack's or the frame's pointer set from the other.
                        let to = match mnemonic {
                            "lea" => {
                                based(isa, source).and_then(|(base, offset)| Some(flow.at(&state, &base)? + offset))
                            }
                            _ if !memory(source) => registers(isa, source).first().and_then(|r| flow.at(&state, r)),
                            _ => None,
                        };
                        flow.moved(&mut state, register, to);
                    } else {
                        // A value read through an address, or at `fs:`, is a
                        // thread-local's value, not what leads to one.
                        let mut read = source.contains("fs:");
                        let mut value = if read {
                            BTreeSet::new()
                        } else if mnemonic == "lea" {
                            flow.held(&state, source)
                        } else if memory(source) {
                            match flow.slot(&state, source, 0) {
                                Some(place) => state.get(place),
                                // Through a descriptor, what it points to leads to
                                // the thread-local too.
                                None => {
                                    let held = flow.held(&state, source);
                                    read = held.iter().any(|h| matches!(h, Held::Address(..)));
                                    held.into_iter().filter(|h| matches!(h, Held::Descriptor(_))).collect()
                                }
                            }
                        } else {
                            registers(isa, source).first().map(|r| flow.held(&state, r)).unwrap_or_default()
                        };
                        // One of the runtime's functions, loaded from the table
                        // of the image's addresses to be called.
                        if mnemonic != "lea"
                            && memory(source)
                            && instruction.thread_local.is_none()
                            && let Some(target) = instruction.target.as_deref()
                            && own.contains(target)
                        {
                            value = BTreeSet::from([Held::Function(flow.number(target))]);
                        }
                        if let Some(name) = &instruction.thread_local
                            && !read
                        {
                            let descriptor = Held::Descriptor(flow.number(&thread_local_name(name)));
                            if value.iter().any(|h| matches!(h, Held::Address(0, _))) {
                                // The thread's pointer and an offset: x86's local exec.
                                value.insert(descriptor);
                                value = joined(value);
                            } else if !value.iter().any(|h| matches!(h, Held::Address(..))) {
                                value = BTreeSet::from([descriptor]);
                            }
                        }
                        if memory(first) {
                            match flow.slot(&state, first, 0) {
                                Some(place) => state.set(place, value),
                                None => found.extend(stale_in(&value).map(|(n, c)| (n, instruction.at, c))),
                            }
                        } else {
                            for register in flow.registers(first) {
                                state.set(register, value.clone());
                            }
                        }
                    }
                    if isa == Isa::Arm {
                        flow.written_back(&mut state, operands);
                    }
                }
                Kind::Join => {
                    if let Some(register) = destination.as_deref()
                        && flow.pointer(register).is_some()
                    {
                        // The stack's or the frame's pointer moved by a
                        // constant: `sub rsp, 0x58`, `add x29, sp, #0x10`.
                        let (from, by): (Option<String>, &str) = match operands.as_slice() {
                            [_, by] => (Some(register.to_string()), by),
                            [_, from, by] => (registers(isa, from).into_iter().next(), by),
                            _ => (None, ""),
                        };
                        let sign = match mnemonic {
                            "add" => Some(1),
                            "sub" => Some(-1),
                            _ => None,
                        };
                        let to = from
                            .and_then(|f| flow.at(&state, &f))
                            .zip(sign.zip(immediate(by)))
                            .map(|(at, (sign, by))| at + sign * by);
                        flow.moved(&mut state, register, to);
                    } else if !memory(first) {
                        // Two operands, as x86's: the first is also read.
                        let sources = if operands.len() == 2 { &operands[..] } else { &operands[1..] };
                        let mut value = BTreeSet::new();
                        for source in sources {
                            match memory(source) {
                                false => value.extend(flow.held(&state, source)),
                                true => {
                                    value.extend(flow.slot(&state, source, 0).map(|p| state.get(p)).unwrap_or_default())
                                }
                            }
                        }
                        if let Some(name) = &instruction.thread_local {
                            value.insert(Held::Descriptor(flow.number(&thread_local_name(name))));
                        }
                        for register in flow.registers(first) {
                            state.set(register, joined(value.clone()));
                        }
                    }
                }
                Kind::Swap => {
                    let (a, b) = (operands.first().copied().unwrap_or(""), operands.get(1).copied().unwrap_or(""));
                    match (memory(a), memory(b), flow.registers(a).first().copied(), flow.registers(b).first().copied())
                    {
                        (false, false, Some(a), Some(b)) => {
                            let (va, vb) = (state.get(a), state.get(b));
                            state.set(a, vb);
                            state.set(b, va);
                        }
                        (true, false, _, Some(r)) | (false, true, Some(r), _) => {
                            found.extend(stale_in(&state.get(r)).map(|(n, c)| (n, instruction.at, c)));
                            state.places.remove(&r);
                        }
                        _ => {}
                    }
                }
                Kind::Other => {
                    if let Some(register) = &destination {
                        for place in flow.registers(first) {
                            state.places.remove(&place);
                        }
                        flow.moved(&mut state, register, None);
                    }
                }
            }
        }
        for n in next {
            let changed = match &mut states[n] {
                slot @ None => {
                    *slot = Some(state.clone());
                    true
                }
                Some(old) => old.merge(&state),
            };
            if changed {
                work.insert(n);
            }
        }
    }
    found
        .into_iter()
        .map(|(name, at, call)| {
            let (call_at, target) = flow.calls[call as usize].clone();
            (flow.names[name as usize].clone(), at, call_at, target)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A function of `lines`, four bytes each: an instruction's text, with
    /// ` ; call <name>` or ` ; tls <name>` for a relocation in it.
    fn function(name: &str, lines: &[&str]) -> Function {
        let body = lines
            .iter()
            .enumerate()
            .map(|(n, line)| {
                let (text, relocation) = line.split_once(" ; ").map_or((*line, None), |(t, r)| (t, Some(r)));
                let (mut target, mut thread_local) = (None, None);
                match relocation.and_then(|r| r.split_once(' ')) {
                    Some(("call", name)) => target = Some(name.to_string()),
                    Some(("tls", name)) => thread_local = Some(name.to_string()),
                    None => {}
                    other => panic!("not a relocation: {other:?}"),
                }
                Instruction { at: n * 4, end: n * 4 + 4, text: text.to_string(), target, thread_local }
            })
            .collect();
        Function { name: name.into(), body }
    }

    /// The uses the check finds in `functions`, with a runtime's `stacks::switch`,
    /// `work::run`, `park`, which switches, and a call into the program's
    /// code: function, thread-local, where and the call before.
    fn uses(isa: Isa, macho: bool, functions: Vec<Function>) -> Vec<(String, String, Vec<usize>, usize)> {
        let call =
            |target: &str| format!("{} ; call {target}", if isa == Isa::X86 { "call $+0x0" } else { "bl $+0x0" });
        let mut all = vec![
            function(SWITCH, &["ret"]),
            function(INTO, &[&call(SWITCH), "ret"]),
            function("park", &[&call(SWITCH), "ret"]),
            function(RELEASE, &["ret"]),
        ];
        all.extend(functions);
        let report = analyze(isa, macho, &all).unwrap();
        report.stale.into_iter().map(|s| (s.function, s.thread_local, s.at, s.call_at)).collect()
    }

    fn found(function: &str, thread_local: &str, at: &[usize], call_at: usize) -> (String, String, Vec<usize>, usize) {
        (function.into(), thread_local.into(), at.to_vec(), call_at)
    }

    #[test]
    fn an_address_kept_across_a_switch_is_stale() {
        let x86 = function(
            "user",
            &[
                "lea rdi, qword [rip] ; tls FOO",
                "call $+0x0 ; call __tls_get_addr",
                "mov rbx, rax",
                "call $+0x0 ; call park",
                "mov rax, qword [rbx]",
                "ret",
            ],
        );
        assert_eq!(uses(Isa::X86, false, vec![x86]), [found("user", "FOO", &[0x10], 0xc)]);
        let arm = function(
            "user",
            &["mrs x8, tpidr_el0", "add x19, x8, #0x0 ; tls FOO", "bl $+0x0 ; call park", "ldr x0, [x19]", "ret"],
        );
        assert_eq!(uses(Isa::Arm, false, vec![arm]), [found("user", "FOO", &[0xc], 0x8)]);
    }

    const RELEASE: &str = "tondo_runtime::compiled::Release::call";

    #[test]
    fn a_call_into_the_programs_code_may_switch() {
        let user = function(
            "user",
            &[
                "lea rdi, qword [rip] ; tls FOO",
                "call $+0x0 ; call __tls_get_addr",
                "mov rbx, rax",
                &format!("call $+0x0 ; call {RELEASE}"),
                "mov rax, qword [rbx]",
                "ret",
            ],
        );
        assert_eq!(uses(Isa::X86, false, vec![user]), [found("user", "FOO", &[0x10], 0xc)]);
    }

    #[test]
    fn a_function_loaded_from_the_table_of_addresses_is_called_through_its_register() {
        let x86 = function(
            "user",
            &[
                "lea rdi, qword [rip] ; tls FOO",
                "call $+0x0 ; call __tls_get_addr",
                "mov rbx, rax",
                "mov r12, qword [rip] ; call park",
                "call r12",
                "mov rax, qword [rbx]",
                "ret",
            ],
        );
        assert_eq!(uses(Isa::X86, false, vec![x86]), [found("user", "FOO", &[0x14], 0x10)]);
        let arm = function(
            "user",
            &[
                "mrs x8, tpidr_el0",
                "add x19, x8, #0x0 ; tls FOO",
                "ldr x9, [x9] ; call park",
                "blr x9",
                "ldr x0, [x19]",
                "ret",
            ],
        );
        assert_eq!(uses(Isa::Arm, false, vec![arm]), [found("user", "FOO", &[0x10], 0xc)]);
        // And a function that calls one so may switch too.
        let calling = function("calling", &["mov rax, qword [rip] ; call park", "call rax", "ret"]);
        let user = function(
            "user",
            &[
                "lea rdi, qword [rip] ; tls FOO",
                "call $+0x0 ; call __tls_get_addr",
                "mov rbx, rax",
                "call $+0x0 ; call calling",
                "mov rax, qword [rbx]",
                "ret",
            ],
        );
        assert_eq!(uses(Isa::X86, false, vec![calling, user]), [found("user", "FOO", &[0x10], 0xc)]);
    }

    #[test]
    fn work_run_comes_back_on_its_thread() {
        let worker = function(
            "worker",
            &[
                "lea rdi, qword [rip] ; tls FOO",
                "call $+0x0 ; call __tls_get_addr",
                "mov rbx, rax",
                &format!("call $+0x0 ; call {INTO}"),
                "mov rax, qword [rbx]",
                "ret",
            ],
        );
        assert_eq!(uses(Isa::X86, false, vec![worker]), []);
    }

    #[test]
    fn a_case_after_a_tail_call_is_where_a_table_may_go() {
        let x86 = function(
            "user",
            &[
                "lea rdi, qword [rip] ; tls FOO",
                "call $+0x0 ; call __tls_get_addr",
                "mov rbx, rax",
                "call $+0x0 ; call park",
                "jmp rax",
                "jmp $+0x0 ; call elsewhere",
                "mov rax, qword [rbx]",
                "ret",
            ],
        );
        assert_eq!(uses(Isa::X86, false, vec![x86]), [found("user", "FOO", &[0x18], 0xc)]);
    }

    #[test]
    fn a_case_a_branch_reaches_too_is_where_a_table_may_go() {
        let x86 = function(
            "user",
            &[
                "lea rdi, qword [rip] ; tls FOO",
                "call $+0x0 ; call __tls_get_addr",
                "mov rbx, rax",
                "test rdi, rdi",
                "jz $+0x10",
                "call $+0x0 ; call park",
                "jmp rax",
                "ret",
                "ret",
                "mov rax, qword [rbx]",
                "ret",
            ],
        );
        assert_eq!(uses(Isa::X86, false, vec![x86]), [found("user", "FOO", &[0x24], 0x14)]);
    }

    #[test]
    fn a_slot_is_the_same_by_the_stack_or_the_frame() {
        let x86 = function(
            "user",
            &[
                "push rbp",
                "mov rbp, rsp",
                "sub rsp, 0x20",
                "lea rdi, qword [rip] ; tls FOO",
                "call $+0x0 ; call __tls_get_addr",
                "mov qword [rbp - 0x10], rax",
                "call $+0x0 ; call park",
                "mov rcx, qword [rsp + 0x10]",
                "mov rax, qword [rcx]",
                "ret",
            ],
        );
        assert_eq!(uses(Isa::X86, false, vec![x86]), [found("user", "FOO", &[0x20], 0x18)]);
        let arm = function(
            "user",
            &[
                "stp x29, x30, [sp, #-0x20]!",
                "mov x29, sp",
                "mrs x8, tpidr_el0",
                "add x19, x8, #0x0 ; tls FOO",
                "str x19, [x29, #0x18]",
                "bl $+0x0 ; call park",
                "ldr x9, [sp, #0x18]",
                "ldr x0, [x9]",
                "ldp x29, x30, [sp], #0x20",
                "ret",
            ],
        );
        assert_eq!(uses(Isa::Arm, false, vec![arm]), [found("user", "FOO", &[0x1c], 0x14)]);
    }

    #[test]
    fn a_register_of_a_pair_is_a_slot_of_its_own() {
        let stored = function(
            "stored",
            &[
                "mrs x8, tpidr_el0",
                "add x19, x8, #0x0 ; tls FOO",
                "stp x20, x19, [sp, #0x10]",
                "bl $+0x0 ; call park",
                "ldr x9, [sp, #0x18]",
                "ldr x0, [x9]",
                "ret",
            ],
        );
        let loaded = function(
            "loaded",
            &[
                "mrs x8, tpidr_el0",
                "add x19, x8, #0x0 ; tls FOO",
                "str x19, [sp, #0x18]",
                "bl $+0x0 ; call park",
                "ldp x20, x9, [sp, #0x10]",
                "ldr x0, [x9]",
                "ret",
            ],
        );
        assert_eq!(
            uses(Isa::Arm, false, vec![stored, loaded]),
            [found("stored", "FOO", &[0x14], 0xc), found("loaded", "FOO", &[0x14], 0xc)]
        );
    }

    #[test]
    fn a_pushed_register_is_a_slot() {
        let x86 = function(
            "user",
            &[
                "lea rdi, qword [rip] ; tls FOO",
                "call $+0x0 ; call __tls_get_addr",
                "push rax",
                "call $+0x0 ; call park",
                "pop rbx",
                "mov rax, qword [rbx]",
                "ret",
            ],
        );
        assert_eq!(uses(Isa::X86, false, vec![x86]), [found("user", "FOO", &[0x14], 0xc)]);
    }

    #[test]
    fn a_stale_address_given_away_is_used() {
        let prefix = [
            "lea rdi, qword [rip] ; tls FOO",
            "call $+0x0 ; call __tls_get_addr",
            "mov rbx, rax",
            "call $+0x0 ; call park",
        ];
        let with = |name: &str, rest: &[&str]| {
            let lines: Vec<&str> = prefix.iter().chain(rest).copied().collect();
            function(name, &lines)
        };
        let functions = vec![
            with("argument", &["mov rdi, rbx", "call $+0x0 ; call helper", "ret"]),
            with("tail", &["mov rsi, rbx", "jmp $+0x0 ; call helper"]),
            with("returned", &["mov rax, rbx", "ret"]),
            with("stored", &["mov qword [r12 + 0x8], rbx", "ret"]),
        ];
        assert_eq!(
            uses(Isa::X86, false, functions),
            [
                found("argument", "FOO", &[0x14], 0xc),
                found("tail", "FOO", &[0x14], 0xc),
                found("returned", "FOO", &[0x14], 0xc),
                found("stored", "FOO", &[0x10], 0xc),
            ]
        );
    }

    #[test]
    fn an_address_given_to_a_call_that_may_switch_is_used() {
        let x86 = function(
            "user",
            &[
                "lea rdi, qword [rip] ; tls FOO",
                "call $+0x0 ; call __tls_get_addr",
                "mov rdi, rax",
                "call $+0x0 ; call park",
                "ret",
            ],
        );
        assert_eq!(uses(Isa::X86, false, vec![x86]), [found("user", "FOO", &[0xc], 0xc)]);
    }

    #[test]
    fn a_value_joined_from_a_slot_keeps_its_address() {
        let x86 = function(
            "user",
            &[
                "lea rdi, qword [rip] ; tls FOO",
                "call $+0x0 ; call __tls_get_addr",
                "mov qword [rsp + 0x8], rax",
                "call $+0x0 ; call park",
                "xor ecx, ecx",
                "cmovne rcx, qword [rsp + 0x8]",
                "mov rax, qword [rcx]",
                "ret",
            ],
        );
        assert_eq!(uses(Isa::X86, false, vec![x86]), [found("user", "FOO", &[0x18], 0xc)]);
    }

    #[test]
    fn adds_and_movk_keep_an_offset() {
        let adds = function(
            "adds",
            &["mrs x8, tpidr_el0", "adds x19, x8, #0x0 ; tls FOO", "bl $+0x0 ; call park", "ldr x0, [x19]", "ret"],
        );
        let movk = function(
            "movk",
            &[
                "mrs x8, tpidr_el0",
                "movz x9, #0x0, lsl #16 ; tls FOO",
                "movk x9, #0x0 ; tls FOO",
                "add x19, x8, x9",
                "bl $+0x0 ; call park",
                "ldr x0, [x19]",
                "ret",
            ],
        );
        assert_eq!(
            uses(Isa::Arm, false, vec![adds, movk]),
            [found("adds", "FOO", &[0xc], 0x8), found("movk", "FOO", &[0x14], 0x10)]
        );
    }

    #[test]
    fn a_tail_call_on_a_condition_may_switch() {
        let maybe = function("maybe_park", &["test rdi, rdi", "jz $+0x0 ; call park", "ret"]);
        let user = function(
            "user",
            &[
                "lea rdi, qword [rip] ; tls FOO",
                "call $+0x0 ; call __tls_get_addr",
                "mov rbx, rax",
                "call $+0x0 ; call maybe_park",
                "mov rax, qword [rbx]",
                "ret",
            ],
        );
        assert_eq!(uses(Isa::X86, false, vec![maybe, user]), [found("user", "FOO", &[0x10], 0xc)]);
    }

    #[test]
    fn a_descriptor_call_keeps_the_other_registers() {
        let arm = function(
            "user",
            &[
                "mrs x8, tpidr_el0",
                "add x9, x8, #0x0 ; tls FOO",
                "adrp x0, $+0x0 ; tls BAR",
                "ldr x1, [x0] ; tls BAR",
                "blr x1 ; tls BAR",
                "mov x19, x9",
                "bl $+0x0 ; call park",
                "ldr x0, [x19]",
                "ret",
            ],
        );
        assert_eq!(uses(Isa::Arm, false, vec![arm]), [found("user", "FOO", &[0x1c], 0x18)]);
    }

    #[test]
    fn a_descriptor_offset_kept_across_a_switch_is_stale() {
        let arm = function(
            "user",
            &[
                "adrp x0, $+0x0 ; tls FOO",
                "ldr x1, [x0] ; tls FOO",
                "blr x1 ; tls FOO",
                "mov x19, x0",
                "bl $+0x0 ; call park",
                "mrs x8, tpidr_el0",
                "add x9, x8, x19",
                "ldr x0, [x9]",
                "ret",
            ],
        );
        assert_eq!(uses(Isa::Arm, false, vec![arm]), [found("user", "FOO", &[0x1c], 0x10)]);
    }

    #[test]
    fn a_mach_o_variable_call_keeps_the_other_registers() {
        let x86 = function(
            "user",
            &[
                "mov rdi, qword [rip] ; tls FOO",
                "call qword [rdi]",
                "mov r10, rax",
                "mov rdi, qword [rip] ; tls BAR",
                "call qword [rdi]",
                "mov rbx, r10",
                "call $+0x0 ; call park",
                "mov rax, qword [rbx]",
                "ret",
            ],
        );
        assert_eq!(uses(Isa::X86, true, vec![x86]), [found("user", "FOO", &[0x1c], 0x18)]);
    }

    #[test]
    fn the_thread_pointer_on_x86_is_the_word_at_fs_0() {
        let made = function(
            "made",
            &[
                "mov rax, qword fs:[0x0]",
                "lea rbx, qword [rax] ; tls FOO",
                "call $+0x0 ; call park",
                "mov rax, qword [rbx]",
                "ret",
            ],
        );
        let read = function(
            "read",
            &[
                "mov eax, dword fs:[0x0] ; tls FOO",
                "mov rbx, rax",
                "call $+0x0 ; call park",
                "mov rax, qword [rbx]",
                "ret",
            ],
        );
        assert_eq!(uses(Isa::X86, false, vec![made, read]), [found("made", "FOO", &[0xc], 0x8)]);
    }

    #[test]
    fn an_address_taken_again_after_a_switch_is_not() {
        let x86 = function(
            "user",
            &[
                "call $+0x0 ; call park",
                "lea rdi, qword [rip] ; tls FOO",
                "call $+0x0 ; call __tls_get_addr",
                "mov rax, qword [rax]",
                "ret",
            ],
        );
        assert_eq!(uses(Isa::X86, false, vec![x86]), []);
    }
}
