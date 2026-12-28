//! When the check of who owns each value looks at the bodies, and what it
//! remembers of what it judged.
//!
//! A look costs much the first time, so a body that was judged is not judged
//! again, in this program or in another: what tells one body from another, and
//! what was said of it, is kept in the directory cargo builds in, under a key
//! of what the check is made of (`SOURCES`).

use super::{Outcome, Why, check, signatures};
use crate::mir::*;
use crate::source::SourceMap;
use crate::types::{Ty, Types};
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, DefaultHasher, Hash, Hasher};
use std::io::{Read, Write};
use std::sync::Mutex;

/// The stages it looks after: the lowering, the last pass before the regions,
/// where a value that a pass lost may end and be hidden, and the last of all.
const LOOKS: [&str; 3] = ["lower", "hoist", "regions"];

/// Whether it looks after every pass, which gives the name of the one at
/// fault, and at each program as a live build too.
pub fn every_pass() -> bool {
    std::env::var("TONDO_OWNS").as_deref() == Ok("passes")
}

/// Whether it judges every body, and neither asks what it remembers nor keeps
/// it: what it says then depends on no key.
fn anew() -> bool {
    std::env::var("TONDO_OWNS").as_deref() == Ok("anew")
}

/// How much a body may take: all that it is given where every pass is looked
/// at, and with `TONDO_OWNS=full` after the usual three; for the tests a fourth of
/// that, as the few functions that take more would take most of the time.
/// `owns-cuts.txt` has what each leaves with no whole answer.
fn work() -> u64 {
    match every_pass() || std::env::var("TONDO_OWNS").as_deref() == Ok("full") {
        true => super::WORK,
        false => super::WORK / 4,
    }
}

/// Whether it looks after `stage`: after none with `TONDO_OWNS=off`.
fn looks(stage: &str) -> bool {
    let off = || std::env::var("TONDO_OWNS").as_deref() == Ok("off");
    every_pass() || LOOKS.contains(&stage) && !off()
}

/// What a refusal says after itself: how to have the pass named.
pub fn hint(stage: &str) -> &'static str {
    match stage != "lower" && !every_pass() {
        true => " (TONDO_OWNS=passes in the environment looks after every pass, and names the one at fault)",
        false => "",
    }
}

/// What the check is made of and what it reads of a body: with any of them
/// changed, what was kept is another check's. What it asks of the types and of
/// the functions of the runtime is in the key of each body, as their files
/// change every day.
const SOURCES: [&str; 6] = [
    include_str!("../owns.rs"),
    include_str!("before.rs"),
    include_str!("looks.rs"),
    include_str!("table.rs"),
    include_str!("../mir.rs"),
    include_str!("../mir_text.rs"),
];

/// What was judged, each body with what was said of it, zero that it is right
/// and else why it is not judged whole, from one: nine bytes for each in a
/// file that every program adds to, and reads on as it goes.
struct Kept {
    said: HashMap<u64, u8, BuildHasherDefault<crate::hash::Fast>>,
    file: Option<(std::fs::File, std::fs::File)>,
}

impl Kept {
    fn open() -> Kept {
        let mut hasher = DefaultHasher::new();
        (SOURCES, work()).hash(&mut hasher);
        let directory = std::path::Path::new(env!("TONDO_OWNS_KEPT"));
        let path = directory.join(format!("{:016x}", hasher.finish()));
        let _ = std::fs::create_dir_all(directory);
        // What an older check kept goes once no build has added to it for a
        // week.
        if !path.exists() {
            let old = |entry: &std::fs::DirEntry| {
                let kept = entry.metadata().and_then(|about| about.modified()).ok().and_then(|at| at.elapsed().ok());
                kept.is_some_and(|age| age.as_secs() > 7 * 24 * 3600)
            };
            let entries = std::fs::read_dir(directory).into_iter().flatten().flatten();
            entries.filter(old).for_each(|entry| drop(std::fs::remove_file(entry.path())));
        }
        let adds = std::fs::File::options().append(true).create(true).open(&path).ok();
        let file = adds.and_then(|adds| Some((std::fs::File::open(&path).ok()?, adds)));
        Kept { said: HashMap::default(), file }
    }

    /// What was said of the body of `key`, by this program or by another, also
    /// one that runs now: as many start at once, each would else judge the
    /// library's functions again.
    fn said(&mut self, key: u64) -> Option<u8> {
        if !self.said.contains_key(&key)
            && let Some((reads, _)) = &mut self.file
        {
            let mut bytes = Vec::new();
            let _ = reads.read_to_end(&mut bytes);
            let (records, _) = bytes.as_chunks::<9>();
            let read = records.iter().map(|record| (u64::from_le_bytes(*record.first_chunk().unwrap()), record[8]));
            self.said.reserve(records.len());
            self.said.extend(read.filter(|&(_, said)| usize::from(said) <= Why::ALL.len()));
        }
        self.said.get(&key).copied()
    }

    fn keep(&mut self, key: u64, said: u8) {
        self.said.insert(key, said);
        if let Some((_, adds)) = &mut self.file {
            let mut record = [said; 9];
            record[..8].copy_from_slice(&key.to_le_bytes());
            let _ = adds.write_all(&record);
        }
    }
}

/// The first body that the check refuses after `stage`, and why. Those it
/// judged in part, or not at all, are added to the file that
/// `TONDO_OWNS_CUTS` names: the file each is of, its name, why and the stage
/// (`tests/common`).
pub fn look<'a>(stage: &str, bodies: &'a [Body], types: &Types, sources: &SourceMap) -> Option<(&'a Body, String)> {
    static KEPT: Mutex<Option<Kept>> = Mutex::new(None);
    if !looks(stage) {
        return None;
    }
    let (signatures, work) = (signatures(bodies), work());
    let mut shapes = HashMap::new();
    let (mut cuts, mut refused) = (String::new(), None);
    let mut kept = (!anew()).then(|| KEPT.lock().unwrap_or_else(|poisoned| poisoned.into_inner()));
    let mut kept = kept.as_mut().map(|kept| kept.get_or_insert_with(Kept::open));
    for body in bodies {
        let mut known = kept.as_mut().map(|kept| (key(body, &signatures, types, &mut shapes), kept));
        let said = match known.as_mut().and_then(|(key, kept)| kept.said(*key)) {
            Some(said) => said,
            None => {
                let said = match check(body, types, &signatures, work) {
                    Outcome::Right => 0,
                    Outcome::Cut(why) => 1 + why as u8,
                    Outcome::Refused(why) => {
                        refused = Some((body, why));
                        break;
                    }
                };
                if let Some((key, kept)) = known {
                    kept.keep(key, said);
                }
                said
            }
        };
        if let Some(why) = usize::from(said).checked_sub(1) {
            let file = sources.position(body.span.start).0;
            cuts += &format!("{file}\t{}\t{}\t{stage}\n", body.name, Why::ALL[why].text());
        }
    }
    if let Some(path) = std::env::var_os("TONDO_OWNS_CUTS").filter(|_| !cuts.is_empty())
        && let Ok(mut file) = std::fs::File::options().append(true).create(true).open(path)
    {
        let _ = file.write_all(cuts.as_bytes());
    }
    refused
}

/// What tells a body from every other, as far as the check goes: all that its
/// MIR does, what the functions it calls take, where its values live, and what
/// the types of its locals and places are made of, as two programs may each
/// have a type of the same name. Not where each statement is in the source, nor
/// the numbers of functions and types, which are others in each program: a
/// function of the library is one body. What the check would refuse and this
/// left out would pass by what was said of a body without the fault.
pub(super) fn key(body: &Body, signatures: &super::Signatures, types: &Types, shapes: &mut HashMap<Ty, u64>) -> u64 {
    let mut hasher = DefaultHasher::new();
    for line in crate::mir_text::text(body, types, None).lines() {
        unnumbered(line).hash(&mut hasher);
    }
    (&body.takes, &body.loans, &body.region, &body.region_calls, &body.given).hash(&mut hasher);
    body.osr.map(|live| live.0).hash(&mut hasher);
    for statement in body.blocks.iter().flat_map(|block| &block.stmts) {
        let Statement::Assign(_, value, _) = statement else { continue };
        crate::verify::may_give_unwinding(value).hash(&mut hasher);
        if let Rvalue::Call(crate::hir::Callee::Fn(id), _) | Rvalue::CallOsr(id, ..) = &**value {
            (signatures.takes.get(id.0 as usize), signatures.loans.get(id.0 as usize)).hash(&mut hasher);
        }
    }
    for &ty in &body.locals {
        shape(ty, types, shapes).hash(&mut hasher);
    }
    // What a closure captured, or a pointer or an array of C holds, may be of
    // a type that no local has, also in the middle of a path.
    let mut place = |place: &Place| {
        let mut ty = body.locals[place.local.0 as usize];
        for &step in &place.path {
            ty = project(types, ty, step);
            shape(ty, types, shapes).hash(&mut hasher);
        }
    };
    for block in &body.blocks {
        for statement in &block.stmts {
            match statement {
                Statement::Assign(to, value, _) => {
                    place(to);
                    rvalue_places(value, &mut place);
                }
                Statement::Retain(at)
                | Statement::Release(at)
                | Statement::Moved(at)
                | Statement::DeferPush(_, at)
                | Statement::Lend(_, at)
                | Statement::LendAt(_, Operand::Copy(at))
                | Statement::Failing(Operand::Copy(at), ..) => place(at),
                Statement::LendAt(_, Operand::Const(_))
                | Statement::Failing(Operand::Const(_), ..)
                | Statement::DeferPop
                | Statement::Clear(_)
                | Statement::Ended(_)
                | Statement::OsrLoad(_) => {}
            }
        }
        if let Terminator::Return(Operand::Copy(at)) = &block.terminator {
            place(at);
        }
    }
    hasher.finish()
}

/// A line of MIR without the numbers of functions and types.
fn unnumbered(line: &str) -> String {
    let mut text = String::with_capacity(line.len());
    let mut number = false;
    for c in line.chars() {
        number =
            c.is_ascii_digit() && (number || ["FnId(", "Ty(", "AdtId(", " fn"].iter().any(|name| text.ends_with(name)));
        if !number {
            text.push(c);
        }
    }
    text
}

#[test]
fn a_line_is_the_same_in_every_program() {
    let line = |callee: u32, ty: u32| format!("    l12 = call Fn(FnId({callee}))(l3) as Ty({ty})");
    assert_eq!(unnumbered(&line(7, 31)), unnumbered(&line(12, 4)));
    assert_eq!(unnumbered(&line(7, 31)), "    l12 = call Fn(FnId())(l3) as Ty()");
    assert_ne!(unnumbered("    l1 = l2"), unnumbered("    l1 = l3"));
}

/// What a type is made of, all the way down.
fn shape(ty: Ty, types: &Types, shapes: &mut HashMap<Ty, u64>) -> u64 {
    *shapes.entry(ty).or_insert_with(|| {
        let mut hasher = DefaultHasher::new();
        let name = |ty: Ty| types.display(ty).to_string();
        for ty in types.reach(ty) {
            let whole = types.repr(ty);
            (name(ty), name(whole), types.needs_drop(ty), types.is_copy(ty)).hash(&mut hasher);
            let parts = |parts: Vec<Ty>| -> Vec<(String, bool)> {
                parts.into_iter().map(|part| (name(part), types.is_boxed(whole, part))).collect()
            };
            types.components(ty).map(parts).hash(&mut hasher);
            types.variants(ty).map(|all| all.into_iter().map(parts).collect::<Vec<_>>()).hash(&mut hasher);
        }
        hasher.finish()
    })
}
