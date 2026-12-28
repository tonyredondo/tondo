//! Live builds (toolchain 7.10): the image registers its tables before
//! anything runs. Every call of one of the program's functions loads its
//! address from a slot; a patch maps new code and points the slots at it,
//! and reaches what it needs of the image and of the runtime through the
//! other tables. A live program listens for the tools whatever its
//! environment says.

use super::tasks::Unseen;
use super::{Release, Str, str_bytes};
use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// The image's tables, as the compiler lays them out (`codegen::live_tables`).
#[repr(C)]
pub struct Info {
    slots: *mut usize,
    capacity: u64,
    used: u64,
    runtime: *const usize,
    runtime_count: u64,
    c: *const usize,
    c_count: u64,
    data: *mut usize,
    data_count: u64,
    data_capacity: u64,
    build: *const Str,
    sites: u64,
}

static INFO: AtomicPtr<Info> = AtomicPtr::new(std::ptr::null_mut());
/// The slots in use, the image's and every patch's, and the patches.
static USED: AtomicU64 = AtomicU64::new(0);
static PATCHES: AtomicU64 = AtomicU64::new(0);
/// When the process started, in nanoseconds since the epoch, which tells
/// the manifest of its patches from one that an earlier process of the
/// build left under the same pid.
static STARTED: AtomicU64 = AtomicU64::new(0);

/// Called by a live build's process before anything else.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_live(info: *const Info) {
    let tables = unsafe { &*info };
    USED.store(tables.used, Ordering::Relaxed);
    DATA.store(tables.data_count, Ordering::Relaxed);
    let started = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    STARTED.store(started.map_or(0, |since| since.as_nanos() as u64), Ordering::Relaxed);
    PARENT.store(unsafe { libc::getppid() }, Ordering::Relaxed);
    INFO.store(info as *mut Info, Ordering::Release);
}

/// The process that started the program: the tool, for one whose panics are
/// held.
static PARENT: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// Whether the program is a live build.
pub(crate) fn on() -> bool {
    !INFO.load(Ordering::Acquire).is_null()
}

/// Whether a panic waits for the code to change (`tondo run --watch`, and a
/// tool's sessions) instead of ending the program.
pub(crate) fn holds_panics() -> bool {
    on() && super::config::on(&super::config::config().live_hold)
}

/// A task a panic holds until a patch: what wakes it, where it is, what the
/// panic said, and its frame.
struct HeldPanic {
    wait: Arc<super::tasks::Wait>,
    task: u64,
    at: String,
    message: String,
    frame: Option<super::tasks::Probe>,
}

static PANICKED: Mutex<Vec<HeldPanic>> = Mutex::new(Vec::new());

/// How many patches went in.
pub(crate) fn patches() -> u64 {
    PATCHES.load(Ordering::Acquire)
}

/// Waits for a patch: true when one came, false when the task is cancelled, or
/// the tool that holds the panic has gone, killed, and no fix will come.
/// The program is not stuck meanwhile: the patch comes from outside.
pub(crate) fn wait_for_patch(task: u64, at: String, message: String, frame: Option<super::tasks::Probe>) -> bool {
    let wait = super::tasks::Wait::new();
    let held = HeldPanic { wait: wait.clone(), task, at, message, frame };
    PANICKED.lock().unwrap_or_else(|e| e.into_inner()).push(held);
    super::tasks::HOST_WORK.fetch_add(1, Ordering::SeqCst);
    let watched = wait.clone();
    let _ = super::tasks::try_spawn_thread(Some(64 * 1024), move || until_the_tool_goes(watched));
    let fired = wait.block();
    super::tasks::HOST_WORK.fetch_sub(1, Ordering::SeqCst);
    PANICKED.lock().unwrap_or_else(|e| e.into_inner()).retain(|held| !Arc::ptr_eq(&held.wait, &wait));
    fired == 0
}

/// Ends the wait of a held panic once the process that started the program is
/// gone, which nothing tells: it asks at a pace, for as long as the panic is
/// held.
fn until_the_tool_goes(wait: Arc<super::tasks::Wait>) {
    let holds = || PANICKED.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|held| Arc::ptr_eq(&held.wait, &wait));
    while holds() {
        if unsafe { libc::getppid() } != PARENT.load(Ordering::Relaxed) {
            let said = "tondo: the tool that held the panic is gone: the panic ends the program\n";
            super::console::tell(said.as_bytes());
            super::tasks::Wait::fire(wait, 1);
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}

/// The tasks a panic holds, as JSON, with the bindings of their frames.
pub(crate) fn held_json() -> String {
    use super::diagnostics::quoted;
    let held = PANICKED.lock().unwrap_or_else(|e| e.into_inner());
    let shown = held.iter().map(|held| {
        let locals = held.frame.map_or(String::new(), |frame| super::debugger::frame_bindings(held.task, frame));
        let (at, message) = (quoted(&held.at), quoted(&held.message));
        format!("{{\"task\":{},\"at\":{at},\"message\":{message},\"locals\":[{locals}]}}", held.task)
    });
    format!("[{}]", shown.collect::<Vec<_>>().join(","))
}

/// A patch went in: the tasks a panic holds start their statements again.
fn let_held_go() -> usize {
    let held = std::mem::take(&mut *PANICKED.lock().unwrap_or_else(|e| e.into_inner()));
    held.into_iter().map(|held| super::tasks::Wait::fire(held.wait, 0)).filter(|&went| went).count()
}

/// `eval <slot>`: what the function of a patch gives, run by a task of its
/// own on a thread of its own, which answers the tool by itself: the program
/// goes on, and the expression may wait.
pub(crate) fn eval(rest: &str, client: &std::os::unix::net::UnixStream) -> String {
    use super::diagnostics::quoted;
    let error = |message: &str| format!("{{\"error\":{}}}", quoted(message));
    let mut words = rest.split_whitespace();
    let Some(slot) = words.next().and_then(|slot| slot.parse().ok()) else { return error("eval takes a slot") };
    let code = match patched_code(slot) {
        Ok(code) => code,
        Err(message) => return error(&message),
    };
    // The bindings it reads, of the frame of a task a panic holds.
    let names: Vec<&str> = words.collect();
    let addresses = match names.is_empty() {
        true => Vec::new(),
        false => {
            let held = PANICKED.lock().unwrap_or_else(|e| e.into_inner());
            let frame = held.first().and_then(|held| Some((held.task, held.frame?)));
            let Some((task, frame)) = frame else { return error("no task a panic holds has those bindings") };
            match super::debugger::binding_addresses(task, frame, &names) {
                Ok(addresses) => addresses,
                Err(message) => return error(&message),
            }
        }
    };
    let Ok(mut client) = client.try_clone() else { return error("the tool went away") };
    struct Call {
        code: u64,
        addresses: Vec<u64>,
        said: Result<String, String>,
    }
    extern "C" fn inner(frame: *mut u8) {
        let call = unsafe { &mut *(frame as *mut Call) };
        call.said = super::panics::expression(call.code, &call.addresses);
    }
    let started = super::tasks::try_spawn_thread(None, move || {
        use std::io::Write;
        // The end of the program waits for its answer, also when what it does
        // is what ends `main`.
        let Some(_answering) = super::diagnostics::Writing::of_a_task() else { return };
        let mut call = Call { code, addresses, said: Err(String::new()) };
        unsafe { super::tasks::tondo_rt_callback(super::compiled::Run::new(inner), (&raw mut call).cast(), None) };
        let answer = match &call.said {
            Ok(text) => format!("{{\"called\":{}}}\n", quoted(text)),
            Err(message) => format!("{{\"error\":{}}}\n", quoted(message)),
        };
        super::tasks::stalls::here(super::tasks::stalls::Point::Answer);
        let _ = client.write_all(answer.as_bytes());
    });
    match started {
        Ok(_) => String::new(),
        Err(_) => error("the program has no thread for it"),
    }
}

/// What `tondo reload` asks first: the build, and what its patches took.
pub(crate) fn describe() -> String {
    let info = INFO.load(Ordering::Acquire);
    if info.is_null() {
        return "{\"error\":\"the program is not a live build: build it with --live\"}".into();
    }
    let info = unsafe { &*info };
    let build = String::from_utf8_lossy(unsafe { str_bytes(&info.build) }).into_owned();
    format!(
        "{{\"live\":true,\"build\":\"{build}\",\"capacity\":{},\"used\":{},\"sites\":{},\"patches\":{},\"started\":{}}}",
        info.capacity,
        USED.load(Ordering::Relaxed),
        super::debugger::sites(),
        PATCHES.load(Ordering::Relaxed),
        STARTED.load(Ordering::Relaxed)
    )
}

/// Applies the patch in the file at `path` (`link::patch` writes it): maps
/// it, relocates it, fills what it takes of the image and the runtime,
/// makes it code, registers its tables and points the slots at it. After a
/// tab, the functions no task may be in, whose frames may hold values of a
/// type the patch changes: the world stops while the stacks are looked at
/// and the patch goes in. A part that starts with `?` is not one of them but a
/// breakpoint's condition compiled for the patch's code: `?<breakpoint>
/// [<hash of its bindings> [<slot> <binding>...]]`. When the patch's code has a
/// breakpoint's line whose condition it does not bring so, it does not go in,
/// and the answer is what it `asks` for. The part `!stay` says that it only adds
/// what a tool runs: a panic goes on waiting for a fix.
///
/// The tasks stopped for the reload of `tool` go on as it ends, in or refused,
/// as the tool has nothing left to ask of them. A patch of a tool whose stop
/// ended before is refused, as it would convert values under running tasks, and
/// so is one of a tool that did not stop them while another holds them.
///
/// While it converts values with identity in place, no collection runs. One
/// lets its garbage go once the world goes on, on a thread that no stop and no
/// barrier waits for, and what the patch converts may be what that thread is
/// freeing. The patch waits for it before it stops the world, as a collection in
/// a given order runs in a task, which would stand still with the lock.
pub(crate) fn patch(request: &str, tool: i32) -> String {
    {
        let mut stop = stop();
        if stop.forgets(tool) {
            return passes("the tasks went on before the patch came: reload again");
        }
        if stop.holder.is_some_and(|holder| holder != tool) {
            return passes(ANOTHER);
        }
        stop.patching = true;
    }
    let answer = patched(request);
    let mut stop = stop();
    stop.patching = false;
    stop.let_go();
    answer
}

fn refused(message: &str) -> String {
    format!("{{\"error\":{}}}", super::diagnostics::quoted(message))
}

/// A refusal that is over in a moment, for which nobody starts the program
/// again, as `tondo run --watch` does for the others.
fn passes(message: &str) -> String {
    format!("{{\"error\":{},\"passes\":true}}", super::diagnostics::quoted(message))
}

const STAY: &str = "!stay";
const CHANGED: &str = "the program changed since the patch was made: reload again";

fn patched(request: &str) -> String {
    let mut parts = request.split('\t');
    let path = parts.next().unwrap_or_default();
    let mut stays = false;
    let parts = parts.filter(|&part| {
        stays |= part == STAY;
        part != STAY
    });
    let (conditions, guarded): (Vec<&str>, Vec<&str>) = parts.partition(|part| part.starts_with('?'));
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) => return refused(&format!("cannot read the patch {path}: {e}")),
    };
    if !converts_in_place(&bytes) {
        return put_in(&bytes, &guarded, &conditions, stays);
    }
    let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
    super::cycles::without_collections_until(until, || put_in(&bytes, &guarded, &conditions, stays))
        .unwrap_or_else(|| passes("a collection of garbage was not over within 2 s: reload again"))
}

/// Whether a patch converts what values with identity hold, by the count its
/// table has after its slots, its identities and its conversions, where `apply`
/// reads it.
fn converts_in_place(patch: &[u8]) -> bool {
    let word = |at: usize| Some(u64::from_le_bytes(patch.get(at..at + 8)?.try_into().ok()?) as usize);
    let objects = || {
        let (image, table) = (40 + word(8)?, 40 + word(16)?);
        let conversions = 5 + word(table + 24)? * 2 + word(table + 32)? * 2;
        let objects = table + (conversions + 1 + word(table + conversions * 8)? * 3) * 8;
        if objects < image { word(objects) } else { None }
    };
    objects().is_some_and(|count| count > 0)
}

/// `patched`, with no collection running when it converts in place.
fn put_in(patch: &[u8], guarded: &[&str], conditions: &[&str], stays: bool) -> String {
    let answer = |result: Result<String, String>| {
        result.unwrap_or_else(|e| if e == CHANGED { passes(CHANGED) } else { refused(&e) })
    };
    if guarded.is_empty() {
        return answer(apply(patch, conditions, stays));
    }
    if !super::tasks::stop_world(std::time::Duration::from_secs(2)) {
        return refused(&format!(
            "the program did not stop for the patch within 2 s: {}; reload again",
            super::diagnostics::RAN_ON
        ));
    }
    let mut alive = Vec::new();
    for shot in super::tasks::snapshot(None, super::tasks::Others::Asked) {
        // It may be in a function whose frames hold values of the old shape.
        if let Some(unseen) = shot.unseen {
            super::tasks::resume_world();
            return refused(not_known(unseen));
        }
        for &address in &shot.stack {
            let Some(frame) = super::trace::describe(address) else { continue };
            if guarded.contains(&frame.function) {
                let at = frame.at.map_or(String::new(), |(file, line)| format!("{file}:{line}"));
                alive.push(format!(
                    "{{\"task\":{},\"function\":{},\"at\":{}}}",
                    shot.id,
                    super::diagnostics::quoted(frame.function),
                    super::diagnostics::quoted(&at)
                ));
            }
        }
    }
    let result = match alive.is_empty() {
        true => answer(apply(patch, conditions, stays)),
        false => format!("{{\"error\":\"alive\",\"alive\":[{}]}}", alive.join(",")),
    };
    super::tasks::resume_world();
    result
}

fn apply(bytes: &[u8], conditions: &[&str], stays: bool) -> Result<String, String> {
    let info = unsafe { INFO.load(Ordering::Acquire).as_ref() }.ok_or("the program is not a live build")?;
    let word = |at: usize| -> Result<u64, String> {
        let slice = bytes.get(at..at + 8).ok_or("the patch is cut short")?;
        Ok(u64::from_le_bytes(slice.try_into().expect("8 bytes")))
    };
    if bytes.get(..8) != Some(b"TONDOPT1") {
        return Err("the file is not a patch of this tondo".into());
    }
    let (size, table, words, entries) = (word(8)? as usize, word(16)? as usize, word(24)? as usize, word(32)? as usize);
    let image_at = 40;
    let words_at = image_at + size;
    let entries_at = words_at + words * 8;
    let moves_at = entries_at + entries * 16;
    if bytes.len() < moves_at || table + 40 > size {
        return Err("the patch is damaged".into());
    }
    let (mut moves, redirects, gone) = moves(&bytes[moves_at..])?;
    let length = size.next_multiple_of(65536);
    let base = map(length)?;
    let image = unsafe { std::slice::from_raw_parts_mut(base, length) };
    writable(true);
    image[..size].copy_from_slice(&bytes[image_at..words_at]);
    let at = |offset: usize| -> Result<*mut u64, String> {
        match offset + 8 <= size {
            true => Ok(unsafe { base.add(offset) } as *mut u64),
            false => Err("the patch is damaged".into()),
        }
    };
    for index in 0..words {
        let place = at(word(words_at + index * 8)? as usize)?;
        unsafe { place.write_unaligned(place.read_unaligned().wrapping_add(base as u64)) };
    }
    let lookup = |table: *const usize, count: u64, index: u32| -> Result<u64, String> {
        match (index as u64) < count {
            true => Ok(unsafe { *table.add(index as usize) } as u64),
            false => Err("the patch needs what the program does not have: start it again".into()),
        }
    };
    for index in 0..entries {
        let entry = entries_at + index * 16;
        let place = at(word(entry)? as usize)?;
        let (table, index) = (word(entry + 8)? as u32, (word(entry + 8)? >> 32) as u32);
        let value = match table {
            0 => info.slots as u64,
            1 => lookup(info.runtime, info.runtime_count, index)?,
            2 => lookup(info.c, info.c_count, index)?,
            3 => lookup(info.data, DATA.load(Ordering::Acquire).max(info.data_count), index)?,
            _ => return Err("the patch is damaged".into()),
        };
        unsafe { place.write_unaligned(value) };
    }
    writable(false);
    executable(base, length)?;
    // The patch's table: its tables of traces and of probes, where its
    // sites start, then the slots it sets and the identities it adds.
    let table = unsafe { base.add(table) } as *const u64;
    let read = |index: usize| unsafe { *table.add(index) };
    let (trace, debug, sites, slots, identities) = (read(0), read(1), read(2), read(3) as usize, read(4) as usize);
    if table as usize + (6 + slots * 2 + identities * 2) * 8 > base as usize + size {
        return Err("the patch is damaged".into());
    }
    // Then its conversions of the old values frames bring.
    let at = 5 + slots * 2 + identities * 2;
    let count = read(at) as usize;
    if table as usize + (6 + slots * 2 + identities * 2 + count * 3) * 8 > base as usize + size {
        return Err("the patch is damaged".into());
    }
    let conversions: Vec<Conversion> = (0..count)
        .map(|index| {
            let word = |offset: usize| read(at + 1 + index * 3 + offset) as usize;
            unsafe {
                Conversion {
                    convert: std::mem::transmute::<usize, Convert>(word(0)),
                    from: (word(1) != 0).then(|| std::mem::transmute::<usize, Release>(word(1))),
                    to: (word(2) != 0).then(|| std::mem::transmute::<usize, Release>(word(2))),
                }
            }
        })
        .collect();
    let current = super::debugger::sites() as u64;
    if debug != 0 && sites != current {
        return Err(CHANGED.into());
    }
    // Then what values with identity hold that converts in place, which
    // happens while every task waits at the reload's barrier: all of it is
    // converted first, and put in once the patch is.
    let objects_at = at + 1 + count * 3;
    let objects =
        if table as usize + (objects_at + 1) * 8 <= base as usize + size { read(objects_at) as usize } else { 0 };
    if table as usize + (objects_at + 1 + objects * 7) * 8 > base as usize + size {
        return Err("the patch is damaged".into());
    }
    let mut held = Vec::new();
    for index in 0..objects {
        let word = |offset: usize| read(objects_at + 1 + index * 7 + offset);
        let conversion = *conversions.get(word(0) as usize).ok_or("the patch is damaged")?;
        held.push(Held {
            conversion,
            from: word(1) as usize,
            to: word(2) as usize,
            size: word(3) as usize,
            align: word(4) as usize,
            release: unsafe { (word(5) != 0).then(|| std::mem::transmute::<u64, Release>(word(5))) },
            visit: unsafe { (word(6) != 0).then(|| std::mem::transmute::<u64, super::cycles::Visit>(word(6))) },
        });
    }

    // Then what registers the contexts of the new code, if it has any.
    let contexts_at = objects_at + 1 + objects * 7;
    let contexts = match table as usize + (contexts_at + 1) * 8 <= base as usize + size {
        true => read(contexts_at),
        false => 0,
    };

    // The code of the breakpoints' conditions, which the patch sets a slot to,
    // or which is the same as the one there.
    let mut set: Vec<(u64, u64)> = (0..slots).map(|index| (read(5 + index * 2), read(6 + index * 2))).collect();
    let set_to = |slot: u64| set.iter().find(|(other, _)| *other == slot).map(|&(_, address)| address);
    let given = |condition: &&str| -> Option<super::debugger::Given> {
        let mut words = condition.trim_start_matches('?').split(' ');
        let breakpoint = words.next()?.parse().ok()?;
        let bindings = words.next().and_then(|hash| hash.parse().ok());
        let slot: Option<u64> = words.next().and_then(|slot| slot.parse().ok());
        let code = slot.and_then(|slot| set_to(slot).or_else(|| slot_code(slot))).filter(|&code| code != 0);
        Some(super::debugger::Given {
            breakpoint,
            bindings,
            code: code.map(|c| (c, words.map(String::from).collect())),
        })
    };
    let given: Vec<_> = conditions.iter().filter_map(given).collect();
    let added = (debug != 0).then(|| super::debugger::read_table(debug as *const _)).flatten();
    let asks = added.as_ref().map(|added| added.asks(&given)).unwrap_or_default();
    if !asks.is_empty() {
        // Nothing leads to the patch yet.
        unsafe { libc::munmap(base as *mut libc::c_void, length) };
        return Ok(format!("{{\"asks\":[{}]}}", asks.join(",")));
    }

    if set.iter().any(|&(slot, _)| slot >= info.capacity) {
        return Err("the program has no room for more functions: start it again".into());
    }
    for index in 0..identities {
        let (slot, address) = (read(5 + slots * 2 + index * 2), read(6 + slots * 2 + index * 2));
        if slot >= info.data_capacity {
            return Err("the program has no room for more types: start it again".into());
        }
        unsafe { (info.data.add(slot as usize) as *const AtomicU64).as_ref() }
            .expect("the image's table")
            .store(address, Ordering::Release);
        DATA.fetch_max(slot + 1, Ordering::AcqRel);
    }
    if !super::trace::add(trace as *const _) {
        return Err("the program has no room for more patches: start it again".into());
    }
    FIRST_SITES.lock().unwrap_or_else(|e| e.into_inner()).push(sites as usize);
    // The conditions with it, before any slot leads to the new code: no task
    // passes its lines without them. Those for the code that runs already come
    // once the patch is in, as they may call any function of it.
    let older = added.map(|added| super::debugger::add_table(added, given)).unwrap_or_default();
    let slot_at =
        |slot: u64| unsafe { (info.slots.add(slot as usize) as *const AtomicU64).as_ref() }.expect("the image's slots");
    // The program may run meanwhile: the functions that it does not have yet go
    // first, as nothing calls them before one that it has changes.
    set.sort_by_key(|&(slot, _)| slot_at(slot).load(Ordering::Acquire) != 0);
    let mut before = Vec::new();
    for (slot, address) in set {
        super::tasks::stalls::here(super::tasks::stalls::Point::Slot);
        before.push((slot, slot_at(slot).swap(address, Ordering::AcqRel)));
        USED.fetch_max(slot + 1, Ordering::AcqRel);
    }
    let contexts = (contexts != 0)
        .then(|| super::contexts::renew(unsafe { std::mem::transmute::<u64, super::compiled::Register>(contexts) }));
    // The conversions call the patch's code, through its slots: with every
    // task waiting at the barrier, nothing else does yet, and should one
    // value not convert, the slots lead back to the old code.
    let kept = Kept::found(&held);
    super::tasks::stalls::here(super::tasks::stalls::Point::Convert);
    let staged = match stage(&kept, &held) {
        Ok(staged) => staged,
        Err((why, object)) => {
            // A task that went on meanwhile may be in a function that the patch
            // changed, which calls the ones that it added: those stay. No other
            // patch takes their slots, as `USED` counts them.
            for (slot, address) in before.into_iter().filter(|&(_, address)| address != 0) {
                slot_at(slot).store(address, Ordering::Release);
            }
            if let Some(before) = contexts {
                super::contexts::go_back(before);
            }
            // Which of the patch's objects, as `tondo` may know why.
            let object = object.map_or("null".to_string(), |object| object.to_string());
            kept.let_go();
            return Ok(format!("{{\"error\":{},\"object\":{object}}}", super::diagnostics::quoted(why)));
        }
    };
    commit(staged, &held);
    kept.let_go();
    // Values of a closure that is only numbered otherwise run its new code.
    for &(from, to) in &redirects {
        if from as u64 >= info.capacity || to as u64 >= info.capacity {
            return Err("the patch is damaged".into());
        }
        let slot = |index: u32| unsafe { (info.slots.add(index as usize) as *const AtomicU64).as_ref() };
        let code = slot(to).expect("the image's slots").load(Ordering::Acquire);
        slot(from).expect("the image's slots").store(code, Ordering::Release);
    }
    LED.lock().unwrap_or_else(|e| e.into_inner()).extend(redirects.iter().map(|&(from, _)| from as u64));
    // Frames of the old code move once the slots lead to the new: never
    // before, when the state would reach the old code. Each enters this
    // patch's code, which its state is for, even once another came.
    for (_, found) in &mut moves {
        if found.slot >= info.capacity || found.conversions.iter().any(|c| c.index as usize >= conversions.len()) {
            return Err("the patch is damaged".into());
        }
        let params = found.params.iter_mut().flat_map(|p| p.converted.iter_mut().chain(p.back.iter_mut()));
        let parts = found.conversions.iter_mut().chain(params).chain(found.result.iter_mut().map(|(r, _)| r));
        for converted in parts {
            let found = conversions.get(converted.index as usize).ok_or("the patch is damaged")?;
            converted.conversion = Some(*found);
        }
        found.code = unsafe { (info.slots.add(found.slot as usize) as *const AtomicU64).as_ref() }
            .expect("the image's slots")
            .load(Ordering::Acquire);
    }
    super::debugger::gave(&gone);
    super::debugger::add_older(older);
    let moving = moves.len();
    TOLD.lock().unwrap_or_else(|e| e.into_inner()).clear();
    *MOVES.write().unwrap_or_else(|e| e.into_inner()) = moves;
    PENDING.store(moving > 0, Ordering::Release);
    let patches = PATCHES.fetch_add(1, Ordering::AcqRel) + 1;
    let retried = if stays { 0 } else { let_held_go() };
    Ok(format!(
        "{{\"patched\":true,\"functions\":{slots},\"patches\":{patches},\"moves\":{moving},\"retried\":{retried}}}"
    ))
}

/// What a patch converts in place in values with identity that hold a type
/// of another shape: its conversion, the identities of the old type and the
/// new, the new one's size and alignment, and its release and visit glue.
struct Held {
    conversion: Conversion,
    from: usize,
    to: usize,
    size: usize,
    align: usize,
    release: Option<Release>,
    visit: Option<super::cycles::Visit>,
}

/// A value with identity's new content, converted, before it goes in.
enum Staged {
    Ref(usize, *mut u8, usize),
    Sync(usize, *mut u8, usize),
    Channel(usize, super::tasks::Ring, usize),
}

/// The values with identity of a type of another shape, what each is
/// (`OBJECT_*`) and its place in `held`, each with a count of the reload's own.
/// A task that waited as the barrier looked may go on until its next statement,
/// where it stops, or to its end: what it lets go of as a block or a function
/// ends, or with its contexts, may be the last use of one that converts.
struct Kept(Vec<(usize, u8, usize)>);

impl Kept {
    /// Every one there is. One whose last use is gone already is not among them:
    /// whoever let go of it frees it, with the value it has, once it took it
    /// out of the table, which it cannot meanwhile.
    fn found(held: &[Held]) -> Kept {
        if held.is_empty() {
            return Kept(Vec::new());
        }
        let used = |object: usize| {
            // The first word of each, as the collector reads it.
            let count = unsafe { &*(object as *const std::sync::atomic::AtomicUsize) };
            count.fetch_update(Ordering::Acquire, Ordering::Relaxed, |n| (n > 0).then_some(n + 1)).is_ok()
        };
        let one = |(&object, &(identity, kind, _)): (&usize, &(usize, u8, Option<Release>))| {
            let index = held.iter().position(|h| h.from == identity)?;
            used(object).then_some((object, kind, index))
        };
        Kept(objects().iter().filter_map(one).collect())
    }

    /// Lets go of them, once they hold their new values or keep the old: those
    /// a task let go of meanwhile end here, by the rules of `commit`.
    fn let_go(self) {
        super::cycles::let_go_apart(|| {
            for (object, kind, _) in self.0 {
                unsafe {
                    match kind {
                        // The table says what releases its value.
                        OBJECT_REF => super::tondo_rt_ref_release(object as *mut super::RefHeader, None),
                        OBJECT_SYNC => super::sync::tondo_rt_sync_release(object as *mut super::sync::SyncObject),
                        _ => super::tasks::tondo_rt_receiver_release(object as *mut super::tasks::ChannelObject),
                    }
                }
            }
        });
    }
}

/// What every value with identity of a type of another shape holds,
/// converted; or nothing, and why, with the place in `held` of one that does
/// not convert.
fn stage(kept: &Kept, held: &[Held]) -> Result<Vec<Staged>, (&'static str, Option<usize>)> {
    let mut staged = Vec::new();
    for &(object, kind, index) in &kept.0 {
        let h = &held[index];
        let convert = |from: *const u8, to: *mut u8| unsafe { (h.conversion.convert)(from, to) } != 0;
        let layout = std::alloc::Layout::from_size_align(h.size.max(1), h.align.max(1)).expect("a layout");
        let fine = match kind {
            OBJECT_REF => {
                let to = unsafe { libc::calloc(1, h.size.max(1)) } as *mut u8;
                let from = super::ref_payload(object as *mut u8);
                let fine = super::contexts::converting(object, || convert(from, to));
                match fine {
                    true => staged.push(Staged::Ref(object, to, index)),
                    false => unsafe { libc::free(to as *mut libc::c_void) },
                }
                fine
            }
            OBJECT_SYNC if super::sync::sync_locked(object) => {
                unstage(staged, held);
                return Err((
                    "a task holds the lock of a `std.sync` value of a type that changed shape, and the old code uses its value: reload when it lets go of it",
                    None,
                ));
            }
            OBJECT_SYNC => {
                let to = unsafe { std::alloc::alloc(layout) };
                let fine = convert(super::sync::sync_value(object), to);
                match fine {
                    true => staged.push(Staged::Sync(object, to, index)),
                    false => unsafe { std::alloc::dealloc(to, layout) },
                }
                fine
            }
            OBJECT_CHANNEL => {
                let mut each = |from: *const u8, to: *mut u8| convert(from, to);
                match unsafe { super::tasks::channel_convert(object, &mut each, h.size, h.align, h.release) } {
                    Some(buffer) => {
                        staged.push(Staged::Channel(object, buffer, index));
                        true
                    }
                    None => false,
                }
            }
            _ => true,
        };
        if !fine {
            unstage(staged, held);
            return Err((
                "what a `Ref`, a channel or a `std.sync` value holds does not convert: it is of a variant the new code does not have or whose payload does not convert, or a number that does not fit",
                Some(index),
            ));
        }
    }
    Ok(staged)
}

/// Releases what `stage` made, which does not go in: never the last use of
/// what the old values hold, as they stay.
fn unstage(staged: Vec<Staged>, held: &[Held]) {
    for staged in staged {
        let (value, index, freed) = match &staged {
            Staged::Ref(_, value, index) => (*value, *index, 0),
            Staged::Sync(_, value, index) => (*value, *index, 1),
            Staged::Channel(_, buffer, index) => {
                let h = &held[*index];
                let layout = std::alloc::Layout::from_size_align(h.size.max(1), h.align.max(1)).expect("a layout");
                let value = unsafe { std::alloc::alloc(layout) };
                for at in 0..buffer.len() / h.size.max(1) {
                    buffer.read(at * h.size, value, h.size);
                    if let Some(release) = h.release {
                        unsafe { release.call(value) };
                    }
                }
                unsafe { std::alloc::dealloc(value, layout) };
                continue;
            }
        };
        let h = &held[index];
        if let Some(release) = h.release {
            unsafe { release.call(value) };
        }
        match freed {
            0 => unsafe { libc::free(value as *mut libc::c_void) },
            _ => unsafe {
                std::alloc::dealloc(
                    value,
                    std::alloc::Layout::from_size_align(h.size.max(1), h.align.max(1)).expect("a layout"),
                )
            },
        }
    }
}

/// What `commit` took out of a value with identity, and what releases it: a
/// `Ref`'s, in its own memory, a cell's or a channel's.
pub(crate) enum Old {
    Ref(*mut u8, Option<Release>),
    Cell(Vec<u64>, Option<Release>),
    Channel(super::tasks::Queued),
}

impl Old {
    unsafe fn let_go(self) {
        match self {
            Old::Ref(value, release) => unsafe {
                if let Some(release) = release {
                    release.call(value);
                }
                libc::free(value as *mut libc::c_void);
            },
            Old::Cell(mut value, Some(release)) => unsafe { release.call(value.as_mut_ptr() as *mut u8) },
            Old::Cell(_, None) => {}
            Old::Channel(values) => unsafe { values.let_go() },
        }
    }
}

/// Puts in what `stage` made: each value with identity holds its value of
/// the new type. The old ones go once every new one is in and the table is
/// let go of: an old value may hold the last count of another of the table,
/// which then goes too, or of what a release waits for, as a job that runs,
/// which it does not wait for here.
fn commit(staged: Vec<Staged>, held: &[Held]) {
    let mut objects = objects();
    let mut olds = Vec::new();
    for staged in staged {
        let (object, index) = match &staged {
            Staged::Ref(object, _, index) | Staged::Sync(object, _, index) | Staged::Channel(object, _, index) => {
                (*object, *index)
            }
        };
        let h = &held[index];
        match staged {
            Staged::Ref(object, value, _) => {
                let (old, release) = (super::ref_payload(object as *mut u8), h.conversion.from);
                super::ref_set_payload(object as *mut u8, value);
                olds.push(Old::Ref(old, release));
            }
            Staged::Sync(object, value, _) => {
                olds.push(unsafe { super::sync::sync_commit(object, value, h.size, h.align, h.release, h.visit) })
            }
            Staged::Channel(object, buffer, _) => {
                let old = unsafe { super::tasks::channel_commit(object, buffer, h.size, h.align, h.release, h.visit) };
                olds.push(Old::Channel(old))
            }
        }
        if let Some(entry) = objects.get_mut(&object) {
            entry.0 = h.to;
            if entry.1 == OBJECT_REF {
                entry.2 = h.release;
            }
        }
    }
    drop(objects);
    super::cycles::let_go_apart(|| olds.into_iter().for_each(|old| unsafe { old.let_go() }));
}

/// While a reload stops every task at a statement: the tasks there, each
/// with the statement's site and the wait it waits in.
static BARRIER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static WAITING: std::sync::Mutex<Vec<(u64, i64, std::sync::Arc<super::tasks::Wait>)>> =
    std::sync::Mutex::new(Vec::new());

/// Whether a reload stops every task at its next statement.
pub(crate) fn barrier() -> bool {
    BARRIER.load(Ordering::Acquire)
}

/// At a statement's probe while a reload stops every task: waits there,
/// leaving its worker to others, until the reload is done or the program ends.
/// Neither a cancel nor a deadline ends that wait: between the barrier's report
/// and the patch the task would go on with the old code, over what the reload
/// converts, and in a `defer` it would be cut short where it waits for nothing.
/// It sees them past the statement's probe, as a task that computes does.
pub(crate) fn park(site: i64) {
    let wait = super::tasks::Wait::new();
    WAITING.lock().unwrap_or_else(|e| e.into_inner()).push((super::tasks::current_id(), site, wait.clone()));
    super::tasks::stalls::note_now("parked");
    if BARRIER.load(Ordering::Acquire) {
        wait.block_fully();
    } else {
        // Let go before it waited: `Stop::let_go` may have claimed the wait.
        wait.leave();
    }
    WAITING.lock().unwrap_or_else(|e| e.into_inner()).retain(|(.., w)| !std::sync::Arc::ptr_eq(w, &wait));
}

/// The stop of a reload, and who asked for it: a tool, by its connection.
struct Stop {
    holder: Option<i32>,
    /// The stops so far, which tells one from a later one.
    number: u64,
    /// A patch goes in, and its values convert: the tasks stay until it ends.
    patching: bool,
    /// The program ends: none stops its tasks any more.
    ends: bool,
    /// The tools whose stop ended before they let it go, or that got none: what
    /// they know of the tasks is no longer so.
    lost: Vec<i32>,
}

static STOP: std::sync::Mutex<Stop> =
    std::sync::Mutex::new(Stop { holder: None, number: 0, patching: false, ends: false, lost: Vec::new() });

const ANOTHER: &str = "another tool is reloading the program: reload again";

fn stop() -> std::sync::MutexGuard<'static, Stop> {
    STOP.lock().unwrap_or_else(|e| e.into_inner())
}

impl Stop {
    /// Whether `tool` lost its stop, which it is told once.
    fn forgets(&mut self, tool: i32) -> bool {
        let lost = self.lost.len();
        self.lost.retain(|&other| other != tool);
        self.lost.len() != lost
    }

    /// The tasks stopped go on, if they are.
    fn let_go(&mut self) {
        if self.holder.take().is_none() {
            return;
        }
        BARRIER.store(false, Ordering::Release);
        for (.., wait) in WAITING.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            if let Some(claim) = wait.claim(0) {
                claim.deliver();
            }
        }
    }

    /// They go on though their tool did not say so, unless its patch goes in,
    /// which lets them go as it ends.
    fn is_lost(&mut self) {
        if !self.patching {
            self.lost.extend(self.holder);
            self.let_go();
        }
    }
}

/// `barrier`: every task stops at its next statement, unless it waits or
/// is in C; the answer is where each is.
pub(crate) fn hold(tool: i32) -> String {
    let number = {
        let mut stop = stop();
        stop.forgets(tool);
        let another = stop.holder.is_some_and(|holder| holder != tool);
        if stop.ends || another {
            stop.lost.push(tool);
            return if stop.ends { refused("the program is ending") } else { passes(ANOTHER) };
        }
        stop.holder = Some(tool);
        stop.number += 1;
        BARRIER.store(true, Ordering::Release);
        stop.number
    };
    // Should the tool that asked stand still, the program goes on after a while.
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(30));
        let mut stop = stop();
        if stop.number == number {
            stop.is_lost();
        }
    });
    settle(&[]);
    report()
}

/// The program ends, and its cleanups have their time from now: the tasks a
/// reload stopped go on, or go on once its patch is in. The tool may be gone,
/// as after a Ctrl-C that reaches both, and nothing else would let them go in
/// that time.
pub(crate) fn ends() {
    if on() {
        let mut stop = stop();
        stop.ends = true;
        stop.is_lost();
    }
}

/// `release`: the tasks stopped for `tool` go on, as they do when it goes.
pub(crate) fn let_go(tool: i32) -> String {
    let mut stop = stop();
    stop.forgets(tool);
    if stop.holder == Some(tool) {
        stop.let_go();
    }
    "{\"released\":true}".into()
}

/// `again <id>...`: the waits of these tasks end, and the statements they
/// wait in start again, where they stop.
pub(crate) fn again(ids: &str) -> String {
    let ids: Vec<u64> = ids.split_whitespace().filter_map(|id| id.parse().ok()).collect();
    for &id in &ids {
        super::tasks::wait_again(id);
    }
    settle(&ids);
    report()
}

/// Waits, a while, until no task runs and those of `ids` are at the
/// barrier.
fn settle(ids: &[u64]) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < deadline {
        let stopped: Vec<u64> = WAITING.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(id, ..)| *id).collect();
        if super::tasks::settled() && ids.iter().all(|id| stopped.contains(id)) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// Why a reload that needs every frame of a task cannot go in.
fn not_known(unseen: Unseen) -> &'static str {
    match unseen {
        Unseen::Bounds => {
            "a call from a thread of C runs on a stack whose bounds the system did not tell, so what it may hold is not known: reload again once it returns"
        }
        Unseen::Threads => {
            "the threads of C that call the program were not looked at in time, so what their calls may hold is not known: reload again"
        }
        Unseen::Deep => {
            "a task is inside more than 8 calls of C, each made by a function the one before called back, so what it may hold is not all known: reload again once they return"
        }
    }
}

/// The first site of each patch's probes, in the order of the patches: what
/// says which version of a function a frame runs.
static FIRST_SITES: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

/// The first and the last site of the code that an address is in, the program's
/// or a patch's.
fn sites_of() -> impl Fn(usize) -> Option<(usize, usize)> {
    let first = FIRST_SITES.lock().unwrap_or_else(|e| e.into_inner()).clone();
    move |address| {
        let image = super::trace::image(address)?;
        let from = image.checked_sub(1).map_or(Some(0), |patch| first.get(patch).copied())?;
        Some((from, first.get(image).copied().unwrap_or_else(super::debugger::sites)))
    }
}

/// The slots of closures that a patch numbered otherwise, which it leads to the
/// code of the ones they are now, and which stay on that code when one after it
/// replaces it and has nothing for them.
static LED: std::sync::Mutex<std::collections::BTreeSet<u64>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

/// The functions that may run code they have now, each by its name with the first
/// and the last site of that code, the program's or a patch's. A version that a
/// patch replaced and that is not here runs no more, ever. Each call reads the
/// slot of its function as it is made, those of a closure, a function's value, a
/// pointer that C has, a context and what shows, compares or hashes a value too
/// (`call_body` of the compiler), so what keeps a version is:
///
/// - a frame, but for one that moved to newer code, which only passes on what that
///   returns;
/// - a slot of `LED`;
/// - what the debugger calls by its address (`debugger::codes`).
///
/// An error where a frame may not have been seen. The world stands meanwhile, so
/// no task is between the slot it read and the call; the rest changes only by what
/// tools ask, and nothing takes the address of code replaced already.
pub(crate) fn running() -> String {
    let led: Vec<u64> = LED.lock().unwrap_or_else(|e| e.into_inner()).iter().copied().collect();
    let called = super::debugger::codes().into_iter().chain(led.into_iter().filter_map(slot_code));
    // A return address is past the call, and so past the first byte.
    let mut addresses: Vec<usize> = called.filter(|&code| code != 0).map(|code| code as usize + 1).collect();
    if !super::tasks::stop_world(std::time::Duration::from_millis(200)) {
        return format!("{{\"error\":\"the program did not stop: {}\"}}", super::diagnostics::RAN_ON);
    }
    let mut unseen = false;
    for shot in super::tasks::snapshot(None, super::tasks::Others::Asked) {
        unseen |= shot.unseen.is_some() || (shot.state == "runs" && shot.stack.is_empty());
        addresses.extend(shot.stack.into_iter().filter(|&address| !super::trace::moved(address)));
    }
    super::tasks::resume_world();
    if unseen {
        return "{\"error\":\"the frames of a task are not all known\"}".to_string();
    }
    let sites = sites_of();
    let mut found = std::collections::BTreeSet::new();
    for address in addresses {
        if let Some((from, to)) = sites(address) {
            found.extend(super::trace::functions(address).into_iter().map(|function| (from, to, function)));
        }
    }
    let found: Vec<String> = found
        .into_iter()
        .map(|(from, to, function)| format!("[{from},{to},{}]", super::diagnostics::quoted(function)))
        .collect();
    format!("{{\"running\":[{}]}}", found.join(","))
}

/// Where each task is: at a statement, waiting, in C, or still running; the
/// places of its frames, innermost first, each with the first and the last
/// site of the code it runs, the program's or a patch's; and why they are not
/// all there.
fn report() -> String {
    let sites = sites_of();
    let stopped: Vec<(u64, i64)> =
        WAITING.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(id, site, _)| (*id, *site)).collect();
    let tasks: Vec<String> = super::tasks::snapshot(None, super::tasks::Others::Asked)
        .into_iter()
        .map(|shot| {
            let site = stopped.iter().find(|(id, _)| *id == shot.id).map(|(_, site)| *site);
            let state = if site.is_some() { "statement" } else { shot.state };
            // The statement's own site, which tells the version of the code.
            let site = site.map_or(String::new(), |site| format!("\"site\":{site},"));
            let frames: Vec<String> = shot
                .stack
                .iter()
                .filter_map(|&address| Some((address, super::trace::position(address)?)))
                .map(|(address, (function, file, line, column))| {
                    let sites = sites(address).map_or(String::new(), |(from, to)| format!("\"sites\":[{from},{to}],"));
                    format!(
                        "{{{sites}\"function\":{},\"file\":{},\"line\":{line},\"column\":{column}}}",
                        super::diagnostics::quoted(function),
                        super::diagnostics::quoted(file)
                    )
                })
                .collect();
            let unseen = shot
                .unseen
                .map_or(String::new(), |why| format!("\"unseen\":{},", super::diagnostics::quoted(not_known(why))));
            format!("{{\"id\":{},\"state\":\"{state}\",{site}{unseen}\"frames\":[{}]}}", shot.id, frames.join(","))
        })
        .collect();
    format!("{{\"tasks\":[{}]}}", tasks.join(","))
}

/// The values with identity of a live build, by their address: the
/// identity of the type of what each holds, what it is, a `Ref`, a
/// `std.sync` value or a channel (`OBJECT_*`), and for a `Ref` what releases
/// its value. A reload that changes that type converts what they hold, in
/// place, and the old code then releases a `Ref` with the new glue.
type Objects = std::collections::HashMap<usize, (usize, u8, Option<Release>)>;
static OBJECTS: std::sync::LazyLock<std::sync::Mutex<Objects>> = std::sync::LazyLock::new(Default::default);

fn objects() -> std::sync::MutexGuard<'static, Objects> {
    OBJECTS.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) const OBJECT_REF: u8 = 0;
pub(crate) const OBJECT_SYNC: u8 = 1;
pub(crate) const OBJECT_CHANNEL: u8 = 2;

/// A value with identity a live build makes.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_live_object(object: u64, identity: u64, kind: u8, release: Option<Release>) {
    // A channel that a panic did not make.
    if object == 0 {
        return;
    }
    objects().insert(object as usize, (identity as usize, kind, release));
}

/// A value with identity that goes, and for a `Ref` what releases its value.
pub(crate) fn forget_object(object: usize) -> Option<Release> {
    match on() {
        true => {
            super::contexts::forget(object);
            objects().remove(&object).and_then(|(.., release)| release)
        }
        false => None,
    }
}

/// The identities in use, the image's and the patches'.
static DATA: AtomicU64 = AtomicU64::new(0);

/// Memory for a patch, which becomes code once written.
fn map(length: usize) -> Result<*mut u8, String> {
    #[cfg(target_os = "macos")]
    let (protection, flags) = (libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC, libc::MAP_JIT);
    #[cfg(not(target_os = "macos"))]
    let (protection, flags) = (libc::PROT_READ | libc::PROT_WRITE, 0);
    let address = unsafe {
        libc::mmap(std::ptr::null_mut(), length, protection, libc::MAP_PRIVATE | libc::MAP_ANON | flags, -1, 0)
    };
    match address == libc::MAP_FAILED {
        true => Err(format!("cannot map memory for the patch: {}", std::io::Error::last_os_error())),
        false => Ok(address as *mut u8),
    }
}

/// On Apple silicon, code memory is writable by one thread at a time.
fn writable(on: bool) {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    unsafe {
        unsafe extern "C" {
            fn pthread_jit_write_protect_np(enabled: i32);
        }
        pthread_jit_write_protect_np(i32::from(!on));
    }
    let _ = on;
}

/// Makes the patch code: read and run only, and what the processor
/// fetches of it the new bytes.
fn executable(base: *mut u8, length: usize) -> Result<(), String> {
    #[cfg(not(target_os = "macos"))]
    if unsafe { libc::mprotect(base as *mut libc::c_void, length, libc::PROT_READ | libc::PROT_EXEC) } != 0 {
        return Err(format!("cannot make the patch code: {}", std::io::Error::last_os_error()));
    }
    code_changed(base as usize, length);
    Ok(())
}

/// Code was written at `base`: what the processor caches of it goes.
pub(crate) fn code_changed(base: usize, length: usize) {
    let base = base as *mut u8;
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    unsafe {
        unsafe extern "C" {
            fn sys_icache_invalidate(start: *mut libc::c_void, length: usize);
        }
        sys_icache_invalidate(base as *mut libc::c_void, length);
    }
    #[cfg(all(not(target_os = "macos"), target_arch = "aarch64"))]
    unsafe {
        let ctr: u64;
        std::arch::asm!("mrs {}, ctr_el0", out(reg) ctr);
        let (data, instruction) = (4usize << ((ctr >> 16) & 0xf), 4usize << (ctr & 0xf));
        let (start, end) = (base as usize, base as usize + length);
        let mut line = start & !(data - 1);
        while line < end {
            std::arch::asm!("dc cvau, {}", in(reg) line);
            line += data;
        }
        std::arch::asm!("dsb ish");
        let mut line = start & !(instruction - 1);
        while line < end {
            std::arch::asm!("ic ivau, {}", in(reg) line);
            line += instruction;
        }
        std::arch::asm!("dsb ish", "isb");
    }
    let _ = (base, length);
}

/// How a frame at a site of the old code moves to the new: the slot of its
/// function and the code it enters, the point of that code, the size of
/// its state, and where each part of the old state goes in it, as it is or
/// converted to a value of a type of another shape.
struct Move {
    slot: u64,
    code: u64,
    point: u32,
    size: u32,
    copies: Vec<(u32, u32, u32)>,
    conversions: Vec<Converted>,
    /// For a function of another identity: each parameter, by its place, as
    /// it is or converted, which the new code takes from the runtime; and
    /// for a result of another shape, the conversion back to the caller's,
    /// with the new result's size.
    params: Vec<Param>,
    result: Option<(Converted, u32)>,
}

/// A parameter a frame passes to the new code: its place, and how it is
/// converted, with whether it is passed in memory and the size there.
struct Param {
    index: u32,
    converted: Option<Converted>,
    memory: bool,
    /// Whether the call owns it, and lets go of it.
    own: bool,
    size: u32,
    /// For a value lent to the call: the conversion that puts it back, and
    /// its size in the caller's shape.
    back: Option<Converted>,
    old_size: u32,
}

/// A part of the old state that a conversion of the patch makes a value
/// of the new code: where it is and goes, which conversion, and its type.
struct Converted {
    from: u32,
    to: u32,
    index: u32,
    name: String,
    conversion: Option<Conversion>,
    /// Whether the new code gets nothing in its place, and the old value
    /// goes: what a pattern left of a temporary.
    spent: bool,
}

/// A conversion: what writes the value of the new type, given the old,
/// and whether it could; and what releases a value of either type.
#[derive(Clone, Copy)]
struct Conversion {
    convert: Convert,
    from: Option<Release>,
    to: Option<Release>,
}

type Convert = unsafe extern "C" fn(*const u8, *mut u8) -> u8;

/// A patch's moves, by the site of the old code, the slots that lead to
/// another's code, and the sites a frame may move to with a parameter given
/// away.
type Moves = (Vec<(i64, Move)>, Vec<(u32, u32)>, Vec<(i64, String)>);

/// The moves of the last patch, by the site of the old code.
static MOVES: std::sync::RwLock<Vec<(i64, Move)>> = std::sync::RwLock::new(Vec::new());
static PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The moves a patch ends with, after `OSR6`: their count, then each
/// one's site, slot, point, size, count of copies and the copies, count of
/// conversions and each one's place, conversion, whether the new code gets
/// nothing for it and the old goes, and type's name, and count
/// of parameters and each one's place, whether it converts, whether it is
/// in memory, whether the call owns it, its conversion, size and type's name,
/// and whether it goes back, by which conversion, and its old size; whether
/// the result converts back, by which conversion, its new size and type's
/// name; then the count of the slots that lead to another's code and each
/// pair; and the count of the sites where a frame may be that gave a parameter
/// away before it moved, and each one's site and the parameter, in words.
fn moves(bytes: &[u8]) -> Result<Moves, String> {
    if bytes.is_empty() {
        return Ok((Vec::new(), Vec::new(), Vec::new()));
    }
    let damaged = || "the patch's moves are damaged".to_string();
    let mut at = 0usize;
    let mut take = |n: usize| -> Result<&[u8], String> {
        let slice = bytes.get(at..at + n).ok_or_else(damaged)?;
        at += n;
        Ok(slice)
    };
    let u32_of = |b: &[u8]| u32::from_le_bytes(b.try_into().expect("4 bytes"));
    if take(4)? != b"OSR6" {
        return Err(damaged());
    }
    let count = u32_of(take(4)?);
    let mut moves = Vec::new();
    for _ in 0..count {
        let site = i64::from_le_bytes(take(8)?.try_into().expect("8 bytes"));
        let slot = u32_of(take(4)?) as u64;
        let (point, size, copies) = (u32_of(take(4)?), u32_of(take(4)?), u32_of(take(4)?));
        let mut list = Vec::new();
        for _ in 0..copies {
            list.push((u32_of(take(4)?), u32_of(take(4)?), u32_of(take(4)?)));
        }
        let mut conversions = Vec::new();
        for _ in 0..u32_of(take(4)?) {
            let (from, to, index) = (u32_of(take(4)?), u32_of(take(4)?), u32_of(take(4)?));
            let (spent, length) = (u32_of(take(4)?) != 0, u32_of(take(4)?));
            let name = String::from_utf8_lossy(take(length as usize)?).into_owned();
            conversions.push(Converted { from, to, index, name, conversion: None, spent });
        }
        let mut params = Vec::new();
        for _ in 0..u32_of(take(4)?) {
            let (index, converts) = (u32_of(take(4)?), u32_of(take(4)?));
            let (memory, own) = (u32_of(take(4)?), u32_of(take(4)?));
            let (conversion, size, length) = (u32_of(take(4)?), u32_of(take(4)?), u32_of(take(4)?));
            let name = String::from_utf8_lossy(take(length as usize)?).into_owned();
            let converted = (converts != 0).then(|| Converted {
                from: 0,
                to: 0,
                index: conversion,
                name: name.clone(),
                conversion: None,
                spent: false,
            });
            let (backs, back, old_size) = (u32_of(take(4)?), u32_of(take(4)?), u32_of(take(4)?));
            let back =
                (backs != 0).then_some(Converted { from: 0, to: 0, index: back, name, conversion: None, spent: false });
            params.push(Param { index, converted, memory: memory != 0, own: own != 0, size, back, old_size });
        }
        let (returns, back, result_size, length) =
            (u32_of(take(4)?), u32_of(take(4)?), u32_of(take(4)?), u32_of(take(4)?));
        let name = String::from_utf8_lossy(take(length as usize)?).into_owned();
        let result = (returns != 0)
            .then_some((Converted { from: 0, to: 0, index: back, name, conversion: None, spent: false }, result_size));
        moves.push((site, Move { slot, code: 0, point, size, copies: list, conversions, params, result }));
    }
    moves.sort_by_key(|(site, _)| *site);
    let mut redirects = Vec::new();
    for _ in 0..u32_of(take(4)?) {
        redirects.push((u32_of(take(4)?), u32_of(take(4)?)));
    }
    let mut gone = Vec::new();
    for _ in 0..u32_of(take(4)?) {
        let site = i64::from_le_bytes(take(8)?.try_into().expect("8 bytes"));
        let length = u32_of(take(4)?);
        gone.push((site, String::from_utf8_lossy(take(length as usize)?).into_owned()));
    }
    Ok((moves, redirects, gone))
}

/// The move the debugger asked for one frame (`goto`): to another
/// statement of its own code, once, by the task and the frame at the
/// site where it stopped.
static GOTO: std::sync::Mutex<Option<(u64, usize, i64, Move)>> = std::sync::Mutex::new(None);
static GOING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// At a task's next probe, the move it did not make, as when it was not
/// where a statement starts, goes.
pub(crate) fn forget_goto(task: u64) {
    if GOING.load(Ordering::Relaxed) {
        let mut goto = GOTO.lock().unwrap_or_else(|e| e.into_inner());
        if goto.take_if(|(t, ..)| *t == task).is_some() {
            GOING.store(false, Ordering::Relaxed);
        }
    }
}

/// Moves a stopped frame to another statement of its function, as `moves`
/// writes it with no conversion: it goes there as it goes on.
pub(crate) fn goto(task: u64, frame: usize, site: i64, bytes: &[u8]) -> Result<(), String> {
    let info = unsafe { INFO.load(Ordering::Acquire).as_ref() }.ok_or("the program is not a live build")?;
    let (mut moves, _, gone) = moves(bytes)?;
    let Some((_, mut found)) = moves.pop().filter(|_| moves.is_empty()) else {
        return Err("a move to another line is one move".into());
    };
    if found.slot >= info.capacity || !found.conversions.is_empty() {
        return Err("the move is damaged".into());
    }
    found.code = unsafe { (info.slots.add(found.slot as usize) as *const AtomicU64).as_ref() }
        .expect("the image's slots")
        .load(Ordering::Acquire);
    super::debugger::gave(&gone);
    *GOTO.lock().unwrap_or_else(|e| e.into_inner()) = Some((task, frame, site, found));
    GOING.store(true, Ordering::Relaxed);
    Ok(())
}

/// The code a patch put in `slot`, or why there is none: a slot of a live
/// build with no code is one no patch of this process filled, as one a
/// tool read in the manifest of another process.
pub(crate) fn patched_code(slot: u64) -> Result<u64, String> {
    if !on() {
        return Err("the program is not a live build".to_string());
    }
    slot_code(slot)
        .filter(|&code| code != 0)
        .ok_or_else(|| format!("slot {slot} of the live build has no code: no patch of this process filled it"))
}

/// The code a slot of the image leads to now, for the debugger's `call`
/// and its compiled conditions.
pub(crate) fn slot_code(slot: u64) -> Option<u64> {
    let info = unsafe { INFO.load(Ordering::Acquire).as_ref() }?;
    (slot < info.capacity).then(|| {
        unsafe { (info.slots.add(slot as usize) as *const AtomicU64).as_ref() }
            .expect("the image's slots")
            .load(Ordering::Acquire)
    })
}

/// Whether the frame at a probe is the one the debugger moves to another
/// line.
pub(crate) fn going(task: u64, frame: usize, site: i64) -> bool {
    let goto = GOTO.lock().unwrap_or_else(|e| e.into_inner());
    goto.as_ref().is_some_and(|(t, f, s, _)| (*t, *f, *s) == (task, frame, site))
}

/// What a probe answers for its site: whether its frame moves to new code.
pub(crate) fn moving(site: i64) -> u8 {
    if !PENDING.load(Ordering::Acquire) {
        return 0;
    }
    let moves = MOVES.read().unwrap_or_else(|e| e.into_inner());
    if moves.binary_search_by_key(&site, |(s, _)| *s).is_ok() { 2 } else { 0 }
}

/// The state of a frame at a site of the old code as the new code's point
/// expects it, in memory the new code releases; null when it does not move.
/// `params` holds the frame's parameters, a word each, as the call passes
/// them; for a function of another identity the state says where the call
/// takes them from, converted.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_live_transfer(site: i64, old: *const u8, params: *const u64) -> u64 {
    // The frame the debugger moves goes first, once.
    let task = super::tasks::current_id();
    let mut goto = GOTO.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, _, _, found)) = goto.take_if(|(t, _, s, _)| (*t, *s) == (task, site)) {
        GOING.store(false, Ordering::Relaxed);
        drop(goto);
        return unsafe { transferred(site, &found, old, params) };
    }
    drop(goto);
    let moves = MOVES.read().unwrap_or_else(|e| e.into_inner());
    let Ok(index) = moves.binary_search_by_key(&site, |(s, _)| *s) else { return 0 };
    unsafe { transferred(site, &moves[index].1, old, params) }
}

/// The state a move of a frame at `site` gives the new code, or 0 when the
/// frame stays.
unsafe fn transferred(site: i64, found: &Move, old: *const u8, params: *const u64) -> u64 {
    let state = unsafe { libc::calloc(1, 24 + found.size as usize) } as *mut u8;
    if state.is_null() {
        return 0;
    }
    unsafe {
        (state as *mut u64).write(found.point as u64);
        (state as *mut u64).add(1).write(found.code);
        // Every value converts, or the frame stays as it was.
        for (index, converted) in found.conversions.iter().enumerate() {
            let conversion = converted.conversion.expect("a conversion of the patch");
            if converted.spent {
                continue;
            }
            if (conversion.convert)(old.add(converted.from as usize), state.add(24 + converted.to as usize)) == 0 {
                for done in &found.conversions[..index] {
                    if let Some(release) = done.conversion.and_then(|c| c.to) {
                        release.call(state.add(24 + done.to as usize));
                    }
                }
                libc::free(state as *mut libc::c_void);
                stays(site, &converted.name);
                return 0;
            }
        }
        if !found.params.is_empty() || found.result.is_some() {
            match arguments(found, params) {
                Ok(block) => (state as *mut u64).add(2).write(block as u64),
                Err(name) => {
                    for done in &found.conversions {
                        if let Some(release) = done.conversion.and_then(|c| c.to) {
                            release.call(state.add(24 + done.to as usize));
                        }
                    }
                    libc::free(state as *mut libc::c_void);
                    stays(site, &name);
                    return 0;
                }
            }
        }
        // The old values are the new ones now.
        for converted in &found.conversions {
            if let Some(release) = converted.conversion.and_then(|c| c.from) {
                release.call(old.add(converted.from as usize) as *mut u8);
            }
        }
        for &(from, to, size) in &found.copies {
            std::ptr::copy_nonoverlapping(old.add(from as usize), state.add(24 + to as usize), size as usize);
        }
    }
    state as u64
}

/// What the runtime made for the calls that frames make as they move, by
/// the words it gives the calls.
static ARGUMENTS: std::sync::Mutex<Vec<(usize, Vec<Made>)>> = std::sync::Mutex::new(Vec::new());

/// What a call of the new code takes that the runtime made: a parameter
/// converted, which goes once the call returns, unless the call owns it; or
/// one it owns as it is, which the frame no longer has; a value lent,
/// converted, which then goes back to the caller's place in the caller's shape; or a
/// place for a result of another shape, which goes to the caller's place
/// converted back.
enum Made {
    Value { at: usize, release: Option<Release>, memory: bool, own: bool },
    Lent { at: usize, to: usize, size: u32, there: Conversion, back: Conversion },
    Result { at: usize, to: usize, back: Conversion },
}

/// The words a moving frame's call takes where its result goes and its
/// parameters from: each as it is, or converted; or the name of the type
/// of one that does not convert.
unsafe fn arguments(found: &Move, params: *const u64) -> Result<*mut u64, String> {
    let count = found.params.iter().map(|p| p.index as usize + 2).max().unwrap_or(1);
    let block = unsafe { libc::calloc(count, 8) } as *mut u64;
    let mut made: Vec<Made> = Vec::new();
    // Values the frame owns, whose conversion the call owns: the old go.
    let mut owned: Vec<(Release, *mut u8)> = Vec::new();
    // The result, in the new shape, then converted to the caller's place.
    unsafe { block.write(params.read()) };
    if let Some((converted, size)) = &found.result {
        let at = unsafe { libc::calloc(1, (*size).max(1) as usize) };
        let back = converted.conversion.expect("a conversion of the patch");
        made.push(Made::Result { at: at as usize, to: unsafe { params.read() } as usize, back });
        unsafe { block.write(at as u64) };
    }
    for param in &found.params {
        let word = unsafe { params.add(param.index as usize + 1) };
        let at = unsafe { block.add(param.index as usize + 1) };
        let Some(converted) = &param.converted else {
            unsafe { at.write(word.read()) };
            // What the frame owns in memory it clears as it gives it on.
            if param.own && param.memory {
                let kept = unsafe { libc::calloc(1, param.size.max(1) as usize) } as *mut u8;
                unsafe {
                    std::ptr::copy_nonoverlapping(word.read() as *const u8, kept, param.size as usize);
                    at.write(kept as u64);
                }
                made.push(Made::Value { at: kept as usize, release: None, memory: true, own: true });
            }
            continue;
        };
        let conversion = converted.conversion.expect("a conversion of the patch");
        // A value in memory is passed by its address; one in a register, as
        // it is.
        let (from, to) = match param.memory {
            true => {
                (unsafe { word.read() } as *const u8, unsafe { libc::calloc(1, param.size.max(1) as usize) } as *mut u8)
            }
            false => (word as *const u8, at as *mut u8),
        };
        if unsafe { (conversion.convert)(from, to) } == 0 {
            if param.memory {
                unsafe { libc::free(to as *mut libc::c_void) };
            }
            unsafe { release(made) };
            unsafe { libc::free(block as *mut libc::c_void) };
            return Err(converted.name.clone());
        }
        if param.memory {
            unsafe { at.write(to as u64) };
        }
        made.push(match param.back.as_ref().and_then(|b| b.conversion) {
            Some(back) => {
                Made::Lent { at: to as usize, to: from as usize, size: param.old_size, there: conversion, back }
            }
            None => Made::Value { at: to as usize, release: conversion.to, memory: param.memory, own: param.own },
        });
        if param.own {
            owned.extend(conversion.from.map(|release| (release, from as *mut u8)));
        }
    }
    owned.into_iter().for_each(|(release, old)| unsafe { release.call(old) });
    ARGUMENTS.lock().unwrap_or_else(|e| e.into_inner()).push((block as usize, made));
    Ok(block)
}

/// Once a call returns: what the runtime made for it goes, and what goes
/// back to the caller, a value lent or the result, goes there converted.
/// With `returned` false, as when making the call failed, nothing goes back.
unsafe fn release(made: Vec<Made>) {
    unsafe { finish(made, false) }
}

unsafe fn finish(made: Vec<Made>, returned: bool) {
    let free = |at: usize| unsafe { libc::free(at as *mut libc::c_void) };
    for made in made {
        match made {
            Made::Value { at, release, memory, own } => {
                if let Some(release) = release.filter(|_| !(own && returned)) {
                    unsafe { release.call(at as *mut u8) };
                }
                if memory {
                    free(at);
                }
            }
            Made::Lent { at, to, size, there, back } => {
                if returned {
                    // The caller's value is the one the call left, in the
                    // caller's shape, which loses nothing.
                    let again = unsafe { libc::calloc(1, size.max(1) as usize) } as *mut u8;
                    if unsafe { (back.convert)(at as *const u8, again) } != 0 {
                        if let Some(release) = there.from {
                            unsafe { release.call(to as *mut u8) };
                        }
                        unsafe { std::ptr::copy_nonoverlapping(again, to as *mut u8, size as usize) };
                    }
                    free(again as usize);
                }
                if let Some(release) = there.to {
                    unsafe { release.call(at as *mut u8) };
                }
                free(at);
            }
            Made::Result { at, to, back } => {
                if returned && unsafe { (back.convert)(at as *const u8, to as *mut u8) } == 0 {
                    super::runtime_fault("a result did not convert back to the caller's shape");
                }
                if returned && let Some(release) = back.from {
                    unsafe { release.call(at as *mut u8) };
                }
                free(at);
            }
        }
    }
}

/// Once the call of a frame that moved returns: what the runtime converted
/// for it goes, and what goes back to the caller goes there.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_live_args_done(block: u64) {
    if block == 0 {
        return;
    }
    let made = {
        let mut list = ARGUMENTS.lock().unwrap_or_else(|e| e.into_inner());
        let Some(index) = list.iter().position(|(b, _)| *b == block as usize) else { return };
        list.swap_remove(index).1
    };
    unsafe {
        finish(made, true);
        libc::free(block as *mut libc::c_void);
    }
}

/// The types whose values did not convert since the last patch.
static TOLD: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Says, once for each type and patch, that a frame stays on the old code
/// because one of its values does not convert.
fn stays(site: i64, name: &str) {
    let mut told = TOLD.lock().unwrap_or_else(|e| e.into_inner());
    if told.iter().any(|t| t == name) {
        return;
    }
    told.push(name.to_string());
    let place = super::debugger::place(site as usize);
    let said = format!(
        "tondo runtime: a frame at {place} stays on the old code: one of its `{name}` values does not convert: it is of a variant the new code does not have or whose payload does not convert, or a number that does not fit\n"
    );
    super::console::tell(said.as_bytes());
}

/// Releases a state once the new code took it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_live_free(state: u64) {
    unsafe { libc::free(state as *mut libc::c_void) };
}
