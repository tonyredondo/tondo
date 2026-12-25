//! Logpoints of a running build without probes (toolchain 7.5): the
//! compiler leaves at the start of each line, but in the loops that call
//! nothing, a call that is nothing. A logpoint writes that call, with every
//! thread of the program stopped, and takes it out again. The call saves
//! every register, so what the frame holds reads as at a fault, and a copy
//! of the process shows the values, as in a dump.

use std::io::Write;
use std::os::unix::net::UnixStream;
use std::sync::Mutex;

/// A logpoint set: the sites of its line, what they held, how many times it
/// may yet be hit, and the tool that asked.
struct Logpoint {
    id: u64,
    sites: Vec<Site>,
    left: u64,
    client: UnixStream,
    /// What must hold for a time to count.
    condition: Option<String>,
    /// Where each time leaves a dump of the program, as it was there.
    dump: Option<String>,
    /// For how long, in seconds, each time holds its task, as a breakpoint
    /// of that task alone: the others go on.
    stop: Option<u64>,
    /// A text of the request a task must work for to count.
    request: Option<String>,
    /// A step of a task a logpoint holds: that logpoint, the task, and the
    /// frame it left: only that frame or those that called it count.
    step: Option<(u64, u64, usize)>,
    /// Which times count, and how many went by.
    hits: Option<super::debugger::Hits>,
    count: u64,
    /// For each site, the next of its block, written too; and the hits that
    /// wait for their task to reach it.
    follows: Vec<Follow>,
    followed: Vec<Site>,
    pending: Vec<Pending>,
}

impl Logpoint {
    /// Every place it wrote a call.
    fn written(&self) -> impl Iterator<Item = &Site> {
        self.sites.iter().chain(&self.followed)
    }

    /// Whether it ended, with no hit of it waiting to be sent: a task that
    /// comes to its places goes by, until they are taken out.
    fn off(&self) -> bool {
        self.left == 0 && self.pending.is_empty()
    }

    fn turn_off(&mut self) {
        self.left = 0;
        self.pending.clear();
    }
}

/// A site of a logpoint and the next of its block: where a binding its site
/// did not know yet is taken, as the line leaves it, unless the code between
/// the two gives it a value.
#[derive(Clone)]
struct Follow {
    main: usize,
    next: usize,
    length: usize,
    assigned: Vec<String>,
    /// Where the next site is, `file:line`, which a value taken there says.
    place: String,
}

/// A hit that waits for its task to reach the next site of its block, in the
/// same frame: what its site knew, and whether it is the logpoint's last.
struct Pending {
    task: u64,
    fp: usize,
    main: usize,
    values: Vec<String>,
    last: bool,
    until: std::time::Instant,
}

/// How long a hit waits for the next site, which a task that leaves the block
/// another way never reaches: only the cap of that.
const WAITING: std::time::Duration = std::time::Duration::from_secs(2);

/// What a hit that starts to wait tells the thread that sends those whose
/// time ran out, by a count it changes.
static WAITERS: Mutex<u64> = Mutex::new(0);
static WAITED: std::sync::Condvar = std::sync::Condvar::new();

fn waiters_changed() {
    *WAITERS.lock().unwrap_or_else(|e| e.into_inner()) += 1;
    WAITED.notify_all();
}

/// Where a logpoint holds its task: its number, how long, the task, its frame,
/// its stack's bounds and the code of the calls it is in, innermost first;
/// and the tool that holds it, which may go before the logpoint does.
#[derive(Clone)]
struct Holding {
    id: u64,
    seconds: u64,
    task: u64,
    fp: usize,
    code: Vec<usize>,
    tool: Option<(u64, u64)>,
}

static HOLDING: Mutex<Option<Holding>> = Mutex::new(None);

/// What a library's end, which takes every logpoint out, answers a new one:
/// the program that loaded it goes on, and may call it again.
const ENDING: &str = "the library is ending: ask again once the program calls it again";

const NOBODY_STANDS: &str = "no task stands at this breakpoint";

/// `step <id> next|out|in`: the task logpoint `id` holds goes on to the next
/// line of its function or of those that called it, of those alone, or of
/// any of the program's, which goes into its calls. What this writes it writes
/// when asked: the code as compiled stays as it is. A step refused leaves the
/// task held as it was, for another step or `go`.
pub(crate) fn step(rest: &str, client: &UnixStream) -> String {
    use super::diagnostics::quoted;
    let error = |message: &str| format!("{{\"error\":{}}}", quoted(message));
    let mut words = rest.split_whitespace();
    let (id, how) = (words.next().and_then(|id| id.parse::<u64>().ok()), words.next());
    let stands = |held: &Holding| Some(held.id) == id;
    let held = HOLDING.lock().unwrap_or_else(|e| e.into_inner()).as_ref().filter(|held| stands(held)).cloned();
    let Some(held) = held else { return error(NOBODY_STANDS) };
    let Ok(client) = client.try_clone() else { return error("the tool went away") };
    // The functions of the code it is in, by where each starts.
    let sites = super::debugger::latent_sites();
    let mut starts: Vec<usize> = sites.iter().map(|site| site.start).collect();
    starts.sort();
    starts.dedup();
    let function = |code: usize| starts.iter().rev().find(|&&start| start <= code).copied();
    let wanted: Vec<usize> = held.code.iter().filter_map(|&code| function(code)).collect();
    // Going out is to another function, which the code it was inlined in may
    // be: what tells them apart is where each place says it is.
    let named = |code: usize| {
        let scopes = super::trace::scopes_at(code);
        scopes.first().and_then(|(_, place)| place.rsplit(" in ").next().map(str::to_string))
    };
    let left = held.code.first().and_then(|&site| named(site + 1));
    let into = how == Some("in");
    let places: Vec<(usize, usize)> = sites
        .iter()
        .filter(|site| match into {
            true => !site.file.starts_with("<std>/"),
            false => wanted.contains(&site.start) && (how != Some("out") || named(site.address + 1) != left),
        })
        .map(|site| (site.address, site.length))
        .collect();
    let writing = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    if super::tasks::stopping() {
        return error(ENDING);
    }
    if !super::tasks::stop_world(std::time::Duration::from_secs(2)) {
        return error(&ran_on("step"));
    }
    take_out();
    // Its time may have ended by now; while the program is stopped it stays
    // as it is, held or not.
    let still = HOLDING.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(stands);
    let written = if still { write_calls(&places) } else { Err(NOBODY_STANDS.to_string()) };
    if written.is_ok() {
        HOLDING.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
    let sites = match written {
        Ok(sites) => sites,
        Err(message) => {
            super::tasks::resume_world();
            return error(&message);
        }
    };
    let next = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // Into a call is deeper than the frame it left.
    let step = Some((held.id, held.task, if into { 0 } else { held.fp }));
    let (dump, stop) = (Some("-".to_string()), Some(held.seconds));
    // In the list before the program goes on, or one that ends then would
    // write back a place this one also has.
    lock().push(Logpoint {
        id: next,
        sites,
        left: 1,
        client,
        condition: None,
        dump,
        stop,
        request: None,
        step,
        hits: None,
        count: 0,
        follows: Vec::new(),
        followed: Vec::new(),
        pending: Vec::new(),
    });
    super::tasks::resume_world();
    drop(writing);
    go(&held.id.to_string());
    String::new()
}

struct Site {
    address: usize,
    length: usize,
    original: Vec<u8>,
}

static SET: Mutex<Vec<Logpoint>> = Mutex::new(Vec::new());
/// The number of the next logpoint.
static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
/// One hit at a time: its registers go where a fault's do.
static HIT: Mutex<()> = Mutex::new(());
/// One change of the code at a time, from stopping the program to letting it
/// go: logpoints go from several threads as their tools leave, and one would
/// close a page to writing while another writes.
static WRITING: Mutex<()> = Mutex::new(());

/// The logpoints whose held task may go on, and what wakes it.
static GOING: Mutex<Vec<u64>> = Mutex::new(Vec::new());
static GO: std::sync::Condvar = std::sync::Condvar::new();

/// `go <id>`: the task a logpoint holds goes on.
pub(crate) fn go(id: &str) -> String {
    if let Ok(id) = id.trim().parse() {
        GOING.lock().unwrap_or_else(|e| e.into_inner()).push(id);
        GO.notify_all();
    }
    String::new()
}

/// Holds this task at logpoint `id` until the tool says or the time ends: out
/// of Tondo code, so that collections and dumps go on, and with another worker
/// in its place, so that the other tasks go on when this was the only one.
fn held(id: u64, seconds: u64) {
    let paused = super::tasks::pause_here(super::trace::frame_pointer());
    super::tasks::step_aside();
    let going = GOING.lock().unwrap_or_else(|e| e.into_inner());
    let time = std::time::Duration::from_secs(seconds);
    let (mut going, _) =
        GO.wait_timeout_while(going, time, |going| !going.contains(&id)).unwrap_or_else(|e| e.into_inner());
    going.retain(|&other| other != id);
    drop(going);
    super::tasks::step_back();
    if paused {
        super::tasks::go_on_here();
    }
}

/// Why the program did not stop to change its code for `what`, and what to
/// write in it when that is a loop.
fn ran_on(what: &str) -> String {
    format!(
        "the program did not stop for the {what} within 2 s: {}; a loop that only computes has none, and \
         `tasks.checkpoint()` in it is one",
        super::diagnostics::RAN_ON
    )
}

/// `logpoint <max> <file:line>[\t<condition>[\t<dump>[\t<seconds>[\t<request>[\t<hits>]]]]]`: tells
/// the tool its number and how many places the line has, or gives why not.
pub(crate) fn set(request: &str, client: &UnixStream) -> String {
    use super::diagnostics::quoted;
    let error = |message: &str| format!("{{\"error\":{}}}", quoted(message));
    let mut fields = request.split('\t');
    let request = fields.next().unwrap_or_default();
    let mut given = || fields.next().filter(|field| !field.is_empty()).map(str::to_string);
    let (condition, dump, stop) = (given(), given(), given().and_then(|seconds| seconds.parse().ok()));
    let serving = given();
    let hits = match given().map(|hits| super::debugger::Hits::parse(&hits)).transpose() {
        Ok(hits) => hits,
        Err(message) => return error(&message),
    };
    if let Some(Err(message)) = condition.as_deref().map(super::debugger::valid_expression) {
        return error(&format!("the condition: {message}"));
    }
    let Some((max, place)) = request.split_once(' ') else { return error("logpoint takes a limit and file:line") };
    let (Ok(max), Some((file, line))) = (max.parse::<u64>(), place.rsplit_once(':')) else {
        return error("logpoint takes a limit and file:line");
    };
    let Ok(line) = line.parse::<u32>() else { return error("logpoint takes a limit and file:line") };
    let sites = super::debugger::latent_sites();
    // A tool names a file from where it is, an editor by its whole path.
    let same_file = |site: &&super::debugger::LatentSite| {
        site.file == file || site.file.ends_with(&format!("/{file}")) || file.ends_with(&format!("/{}", site.file))
    };
    let of_file: Vec<&super::debugger::LatentSite> = sites.iter().filter(same_file).collect();
    let at_line: Vec<&super::debugger::LatentSite> = of_file.iter().copied().filter(|site| site.line == line).collect();
    let places: Vec<(usize, usize)> = at_line.iter().map(|site| (site.address, site.length)).collect();
    if places.is_empty() {
        let near = of_file.iter().map(|site| site.line).min_by_key(|known| known.abs_diff(line));
        return error(&match (of_file.is_empty(), near) {
            _ if super::debugger::probed() => format!(
                "a build with --debug has no places for a logpoint, as it has probes: `tondo debug <pid>` logs \
                 at them, with `break {file}:{line} log <message>`, without stopping"
            ),
            _ if sites.is_empty() => "this program has no places for a logpoint or a breakpoint: it was built \
                                      with `--no-logpoints`, or with `logpoints = false` in the `[build]` of its \
                                      tondo.toml; build it again without that to put one in it"
                .to_string(),
            (true, _) => format!("{file} has no places for a logpoint: it is not this program's code"),
            (_, Some(near)) => format!(
                "line {line} has no place for a logpoint: it has no code, or is in a tight loop, which calls nothing; \
                 the nearest line that has one is {near}"
            ),
            _ => format!("line {line} has no place for a logpoint"),
        });
    }
    // A logpoint that shows values and goes on takes, at the next site of
    // the block, the bindings its own did not know yet.
    let plain = condition.is_none() && dump.is_none() && stop.is_none();
    let follows: Vec<Follow> = at_line
        .iter()
        .filter(|_| plain)
        .filter_map(|site| {
            // Past the sites right after it, with no code between, which are
            // the same place: what the lines between assign is not taken.
            let (mut at, mut assigned) = (*site, site.assigned.clone());
            let mut next = sites.iter().find(|other| Some(other.address) == at.next)?;
            while next.address == at.address + at.length
                && let Some(further) = sites.iter().find(|other| Some(other.address) == next.next)
            {
                assigned.extend(next.assigned.iter().cloned());
                (at, next) = (next, further);
            }
            Some(Follow {
                main: site.address,
                next: next.address,
                length: next.length,
                assigned,
                place: format!("{}:{}", next.file, next.line),
            })
        })
        .collect();
    let (Ok(mut client), Ok(kept)) = (client.try_clone(), client.try_clone()) else {
        return error("the tool went away");
    };
    let writing = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    if super::tasks::stopping() {
        return error(ENDING);
    }
    if !super::tasks::stop_world(std::time::Duration::from_secs(2)) {
        return error(&ran_on("logpoint"));
    }
    take_out();
    let mut all = places.clone();
    all.extend(follows.iter().map(|follow| (follow.next, follow.length)));
    let written = write_calls(&all);
    let (sites, followed) = match written {
        Ok(mut sites) => {
            let followed = sites.split_off(places.len());
            (sites, followed)
        }
        Err(message) => {
            super::tasks::resume_world();
            return error(&message);
        }
    };
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let answered = format!("{{\"logpoint\":{id},\"places\":{}}}\n", sites.len());
    // In the list before the program goes on, so that no hit of its calls
    // is lost; the answer goes while the list is held, which a hit waits
    // for, so that the tool reads it before any hit, and a hit that comes
    // once the tool says the logpoint is in place counts.
    let mut set = lock();
    set.push(Logpoint {
        id,
        sites,
        left: max,
        client: kept,
        condition,
        dump,
        stop,
        request: serving,
        step: None,
        hits,
        count: 0,
        follows: follows.clone(),
        followed,
        pending: Vec::new(),
    });
    super::tasks::resume_world();
    drop(writing);
    let _ = client.write_all(answered.as_bytes());
    drop(set);
    if !follows.is_empty() {
        let _ = super::tasks::try_spawn_thread(Some(64 * 1024), move || send_when_waited(id));
    }
    String::new()
}

/// Sends the hits of logpoint `id` whose next site did not come in their
/// time, as their own site knew them, until the logpoint goes.
fn send_when_waited(id: u64) {
    loop {
        let seen = *WAITERS.lock().unwrap_or_else(|e| e.into_inner());
        if super::tasks::stopping() {
            return;
        }
        let (expired, client, wait) = {
            let mut set = lock();
            let Some(logpoint) = set.iter_mut().find(|logpoint| logpoint.id == id) else { return };
            let now = std::time::Instant::now();
            let (expired, kept): (Vec<Pending>, Vec<Pending>) =
                std::mem::take(&mut logpoint.pending).into_iter().partition(|pending| pending.until <= now);
            logpoint.pending = kept;
            let wait = logpoint.pending.iter().map(|pending| pending.until - now).min();
            (expired, logpoint.client.try_clone().ok(), wait)
        };
        if let Some(mut client) = client {
            for pending in expired {
                send_waited(id, &mut client, pending, None);
            }
        }
        let waiters = WAITERS.lock().unwrap_or_else(|e| e.into_inner());
        let unchanged = |count: &mut u64| *count == seen;
        match wait {
            Some(wait) => drop(WAITED.wait_timeout_while(waiters, wait, unchanged)),
            None => drop(WAITED.wait_while(waiters, unchanged)),
        }
    }
}

/// Sends a hit that waited: what its site knew, with what the next site of
/// its block knew besides, as the line left it, of the bindings the code
/// between did not give values.
fn send_waited(id: u64, client: &mut UnixStream, pending: Pending, later: Option<(&Follow, Vec<String>)>) {
    use super::diagnostics::quoted;
    let mut values = pending.values;
    if let Some((follow, later)) = later {
        let known: Vec<String> = values.iter().filter_map(|value| binding_name(value)).collect();
        for value in later {
            let Some(name) = binding_name(&value) else { continue };
            if known.contains(&name) || follow.assigned.contains(&name) {
                continue;
            }
            let Some(open) = value.strip_suffix('}') else { continue };
            values.push(format!("{open},\"from\":{}}}", quoted(&follow.place)));
        }
    }
    let line = format!("{{\"hit\":{id},\"task\":{},\"values\":[{}]}}\n", pending.task, values.join(","));
    if client.write_all(line.as_bytes()).is_err() {
        forget(&[id]);
    } else if pending.last {
        let _ = client.write_all(format!("{{\"done\":{id}}}\n").as_bytes());
        forget(&[id]);
    }
}

/// The name of a binding a line of values shows.
fn binding_name(value: &str) -> Option<String> {
    let (_, rest) = value.split_once(",\"name\":\"")?;
    rest.split_once('"').map(|(name, _)| name.to_string())
}

fn lock() -> std::sync::MutexGuard<'static, Vec<Logpoint>> {
    SET.lock().unwrap_or_else(|e| e.into_inner())
}

/// The calls of sites, which need the code to be writable for a moment.
fn write_calls(places: &[(usize, usize)]) -> Result<Vec<Site>, String> {
    let target = tondo_rt_site as *const () as usize;
    let mut sites = Vec::new();
    let mut edits = Vec::new();
    for &(address, length) in places {
        // A place another logpoint took holds its call, not the program's code.
        let taken = lock()
            .iter()
            .flat_map(Logpoint::written)
            .find(|site| site.address == address)
            .map(|site| site.original.clone());
        let original =
            taken.unwrap_or_else(|| unsafe { std::slice::from_raw_parts(address as *const u8, length) }.to_vec());
        edits.push((address, encoded_call(address, length, target)?));
        sites.push(Site { address, length, original });
    }
    patch(&edits)?;
    Ok(sites)
}

#[cfg(target_arch = "x86_64")]
fn encoded_call(address: usize, length: usize, target: usize) -> Result<Vec<u8>, String> {
    let distance = target as i64 - (address + 5) as i64;
    let distance = i32::try_from(distance).map_err(|_| "the runtime is too far from the program's code")?;
    if length != 5 {
        return Err("this place cannot take a call".into());
    }
    Ok([&[0xe8][..], &distance.to_le_bytes()].concat())
}

#[cfg(target_arch = "aarch64")]
fn encoded_call(address: usize, length: usize, target: usize) -> Result<Vec<u8>, String> {
    let distance = (target as i64 - address as i64) / 4;
    if length != 4 || !(-(1 << 25)..1 << 25).contains(&distance) {
        return Err("this place cannot take a call".into());
    }
    Ok((0x9400_0000u32 | (distance as u32 & 0x03ff_ffff)).to_le_bytes().to_vec())
}

/// Writes code, with every thread of the program stopped, on a system that
/// lets a process do so: the pages of all of it at once, as a step writes
/// many places.
fn patch(edits: &[(usize, Vec<u8>)]) -> Result<(), String> {
    if !cfg!(target_os = "linux") {
        return Err("a logpoint needs Linux: this system does not let a program change its code".into());
    }
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
    let Some(first) = edits.iter().map(|(address, _)| *address).min() else { return Ok(()) };
    let last = edits.iter().map(|(address, bytes)| address + bytes.len()).max().unwrap_or(first);
    let start = first & !(page - 1);
    let protect = |flags| unsafe { libc::mprotect(start as *mut libc::c_void, last - start, flags) };
    if protect(libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC) != 0 {
        return Err(format!(
            "this system does not let the program change its code: {}",
            std::io::Error::last_os_error()
        ));
    }
    for (address, bytes) in edits {
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), *address as *mut u8, bytes.len()) };
    }
    protect(libc::PROT_READ | libc::PROT_EXEC);
    for (address, bytes) in edits {
        super::live::code_changed(*address, bytes.len());
    }
    Ok(())
}

/// How long each try to take out what is off waits for the program to stop,
/// which holds the tasks that do; and how long the thread that tries leaves
/// them between two, from the first wait to the longest. A loop with no safe
/// point may run for hours, and the rest of the program with it.
const TRY: std::time::Duration = std::time::Duration::from_millis(200);
const FIRST_NAP: std::time::Duration = std::time::Duration::from_secs(1);
const LONGEST_NAP: std::time::Duration = std::time::Duration::from_secs(60);

/// Whether a thread takes out what is off, and how many times it was asked to
/// try, which change with the list held; and what wakes it from its nap.
static TAKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static ASKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static OFF: std::sync::Condvar = std::sync::Condvar::new();

/// Ends the logpoints `ids`: off at once, and taken out by a thread apart, as
/// that needs the program stopped, which a loop with no safe point keeps
/// from. This thread may be the one that serves the tools, or in the code
/// that stops, and waits for neither. With no thread to be had, the next
/// logpoint or step takes them out.
fn forget(ids: &[u64]) {
    use std::sync::atomic::Ordering;
    // As when a tool that set none leaves: nothing to try for again.
    if ids.is_empty() {
        return;
    }
    let mut set = lock();
    set.iter_mut().filter(|logpoint| ids.contains(&logpoint.id)).for_each(Logpoint::turn_off);
    ask(&set);
    if !set.iter().any(Logpoint::off) || TAKING.swap(true, Ordering::Relaxed) {
        return;
    }
    drop(set);
    if super::tasks::try_spawn_thread(None, take_out_in_time).is_err() {
        TAKING.store(false, Ordering::Relaxed);
    }
}

/// Has the thread that takes out what is off try at once, with the list held:
/// in its nap or, when it tries meanwhile, before the next.
fn ask(_set: &[Logpoint]) {
    ASKED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    OFF.notify_all();
}

/// Naps between two tries, with the list held, unless it was asked since
/// `seen`; gives the next nap and what was asked by now.
fn nap_unless_asked(
    set: std::sync::MutexGuard<Vec<Logpoint>>,
    nap: std::time::Duration,
    seen: u64,
) -> (std::time::Duration, u64) {
    let asked = || ASKED.load(std::sync::atomic::Ordering::Relaxed);
    let _set = OFF.wait_timeout_while(set, nap, |_| asked() == seen).unwrap_or_else(|e| e.into_inner());
    (nap_after(nap, asked() != seen), asked())
}

/// The nap after `nap`, longer the longer the program does not stop, and not
/// the more tools leave, each of which ends it early.
fn nap_after(nap: std::time::Duration, woken: bool) -> std::time::Duration {
    if woken { FIRST_NAP } else { (nap * 2).min(LONGEST_NAP) }
}

/// Takes out what is off, however long it takes the program to stop.
fn take_out_in_time() {
    let (mut nap, mut seen) = (FIRST_NAP, ASKED.load(std::sync::atomic::Ordering::Relaxed));
    loop {
        let stopped = try_to_take_out();
        let set = lock();
        if !set.iter().any(Logpoint::off) || super::tasks::stopping() {
            TAKING.store(false, std::sync::atomic::Ordering::Relaxed);
            return;
        }
        if !stopped {
            // One more that ends has it try at once, as the program may stop
            // by now.
            (nap, seen) = nap_unless_asked(set, nap, seen);
        }
    }
}

/// At a library's end, with no task left: its logpoints end, and so do the
/// threads that take them out and that send what waited, which it waits for.
/// A tool that sets one meanwhile has it in the list by now, or is refused.
pub(crate) fn stop() {
    let writing = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    lock().iter_mut().for_each(Logpoint::turn_off);
    take_out_soon();
    drop(writing);
    waiters_changed();
    ask(&lock());
}

/// Takes out what is off if the program stops soon; whether it did.
fn try_to_take_out() -> bool {
    let _writing = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    take_out_soon()
}

/// The same, with `WRITING` held.
fn take_out_soon() -> bool {
    let stopped = super::tasks::stop_world(TRY);
    if stopped {
        take_out();
        super::tasks::resume_world();
    }
    stopped
}

/// Puts back what the logpoints that are off wrote, with the program stopped.
fn take_out() {
    let mut set = lock();
    let (gone, kept): (Vec<Logpoint>, Vec<Logpoint>) = std::mem::take(&mut *set).into_iter().partition(Logpoint::off);
    *set = kept;
    if gone.is_empty() {
        return;
    }
    // A place another logpoint also has stays as it is.
    let shared = |site: &&Site| set.iter().flat_map(Logpoint::written).any(|kept| kept.address == site.address);
    let sites = gone.iter().flat_map(Logpoint::written).filter(|site| !shared(site));
    let edits: Vec<(usize, Vec<u8>)> = sites.map(|site| (site.address, site.original.clone())).collect();
    drop(set);
    let _ = patch(&edits);
    // Their threads that send what waited end.
    waiters_changed();
}

/// Ends the logpoints of a tool that went away.
pub(crate) fn tool_gone(client: i32) {
    use std::os::fd::AsRawFd;
    let same = |logpoint: &Logpoint| {
        let (mine, other) = (fd_identity(logpoint.client.as_raw_fd()), fd_identity(client));
        mine.is_some() && mine == other
    };
    let ids: Vec<u64> = lock().iter().filter(|logpoint| same(logpoint)).map(|logpoint| logpoint.id).collect();
    // A task it holds goes on with it, even at a logpoint that ended with
    // its last time, which the list no longer has.
    let gone = fd_identity(client);
    let holding = HOLDING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .filter(|h| gone.is_some() && h.tool == gone)
        .map(|h| h.id);
    ids.iter().chain(&holding).for_each(|id| drop(go(&id.to_string())));
    forget(&ids);
}

/// What a descriptor is open on, which its copies share.
fn fd_identity(fd: i32) -> Option<(u64, u64)> {
    let mut status: libc::stat = unsafe { std::mem::zeroed() };
    (unsafe { libc::fstat(fd, &mut status) } == 0).then_some((status.st_dev as u64, status.st_ino as u64))
}

/// A site was reached: `saved` holds the registers as the trampoline left
/// them, and where the code goes on.
extern "C" fn hit(saved: *const usize) {
    let (registers, floats, address, fp) = unsafe { registers_of(saved) };
    let task = super::tasks::current_id();
    // The next site a hit of this task waits for, in the same frame: the
    // hit goes, with what this site knows besides.
    let waited = {
        let mut set = lock();
        set.iter_mut().find_map(|logpoint| {
            let follow = logpoint.follows.iter().find(|follow| follow.next + follow.length == address)?.clone();
            let at = logpoint.pending.iter().position(|p| p.task == task && p.fp == fp && p.main == follow.main)?;
            let client = logpoint.client.try_clone().ok()?;
            Some((logpoint.id, client, follow, logpoint.pending.remove(at)))
        })
    };
    if let Some((id, mut client, follow, pending)) = waited {
        let later = match HIT.try_lock() {
            Ok(_shown) => {
                let bounds = super::tasks::stack_bounds().unwrap_or((0, 0));
                super::debugger::frame_values(follow.next, fp, bounds, &registers, &floats, None)
            }
            Err(_) => Vec::new(),
        };
        send_waited(id, &mut client, pending, Some((&follow, later)));
    }
    // A site's call is its whole length before where it returns to.
    let found = {
        // The last set first: a step goes before what was on its line.
        let set = lock();
        set.iter().rev().find_map(|logpoint| {
            let site = logpoint.sites.iter().find(|site| site.address + site.length == address)?.address;
            if logpoint.left == 0 {
                return None;
            }
            let client = logpoint.client.try_clone().ok()?;
            // A step is of its task, out of what it left.
            if logpoint.step.is_some_and(|(_, task, frame)| task != super::tasks::current_id() || fp < frame) {
                return None;
            }
            let (condition, dump) = (logpoint.condition.clone(), logpoint.dump.clone());
            Some((logpoint.id, site, client, condition, dump, logpoint.stop, logpoint.request.clone(), logpoint.step))
        })
    };
    let Some((id, site, mut client, condition, dump, stop, request, step)) = found else { return };
    let serving = || super::tasks::request_of(super::tasks::current_id());
    if request.is_some_and(|text| !serving().is_some_and(|it| it.contains(&text))) {
        return;
    }
    // Those that come while one is shown go by.
    let Ok(_shown) = HIT.try_lock() else { return };
    let bounds = super::tasks::stack_bounds().unwrap_or((0, 0));
    let conditioned = condition.is_some();
    let values = super::debugger::frame_values(site, fp, bounds, &registers, &floats, condition);
    // A condition that does not hold leaves nothing, and takes no time of
    // the limit. Without one, a line where no binding is known yet, as
    // the optimizer makes their values later, still counts, each `?`.
    if values.is_empty() && conditioned {
        return;
    }
    let last = {
        let mut set = lock();
        let Some(logpoint) = set.iter_mut().find(|logpoint| logpoint.id == id && logpoint.left > 0) else { return };
        logpoint.count += 1;
        if logpoint.hits.as_ref().is_some_and(|hits| !hits.reached(logpoint.count)) {
            return;
        }
        logpoint.left -= 1;
        logpoint.left == 0
    };
    // What this site does not know yet, the next of its block may: the hit
    // waits for it there, and one of this task in this frame that waited
    // already goes as it is, as the task came back to the line first.
    let earlier = {
        let mut set = lock();
        let logpoint = set.iter_mut().find(|logpoint| logpoint.id == id);
        logpoint.filter(|logpoint| logpoint.follows.iter().any(|follow| follow.main == site)).map(|logpoint| {
            let at = logpoint.pending.iter().position(|p| p.task == task && p.fp == fp && p.main == site);
            let earlier = at.map(|at| logpoint.pending.remove(at));
            let until = std::time::Instant::now() + WAITING;
            logpoint.pending.push(Pending { task, fp, main: site, values: values.clone(), last, until });
            earlier
        })
    };
    if let Some(earlier) = earlier {
        waiters_changed();
        if let Some(earlier) = earlier {
            send_waited(id, &mut client, earlier, None);
        }
        return;
    }
    // In a file, or with `-` in the hit itself, for a tool that reads it
    // from another machine.
    let dumped = dump.map_or(String::new(), |path| {
        let here = std::iter::once(address).chain(super::trace::own(fp, bounds)).collect();
        let text = super::diagnostics::dump_here(here, (site, fp, bounds), &registers, &floats);
        match path.as_str() {
            "-" => format!(",\"whole\":{text}"),
            _ if std::fs::write(&path, text).is_ok() => format!(",\"dump\":{}", super::diagnostics::quoted(&path)),
            _ => String::new(),
        }
    });
    // Where a task that stops is, which is what a debugger shows first.
    let stack = stop.map_or(String::new(), |seconds| {
        let here = std::iter::once(address).chain(super::trace::own(fp, bounds));
        let places = here.flat_map(super::trace::scopes_at).map(|(_, place)| super::diagnostics::quoted(&place));
        format!(",\"stopped\":{seconds},\"stack\":[{}]", places.collect::<Vec<_>>().join(","))
    });
    // A step says the breakpoint it came from.
    let (shown, stepped) = step.map_or((id, ""), |(from, ..)| (from, ",\"step\":true"));
    let line =
        format!("{{\"hit\":{shown},\"task\":{task}{stepped}{dumped}{stack},\"values\":[{}]}}\n", values.join(","));
    // What the program printed before it stops, before the tool hears of the
    // stop: with another task at work, it would show only once that ends.
    if stop.is_some() {
        super::console::flush_stdout_ready();
    }
    // Before the tool hears of it, which may answer at once with a step: a
    // step that found no task here would leave this one standing until its
    // time ended.
    if let Some(seconds) = stop {
        let code = std::iter::once(site).chain(super::trace::own(fp, bounds)).collect();
        let tool = fd_identity(std::os::fd::AsRawFd::as_raw_fd(&client));
        let holding = Holding { id: shown, seconds, task, fp, code, tool };
        *HOLDING.lock().unwrap_or_else(|e| e.into_inner()) = Some(holding);
    }
    let let_go = || {
        HOLDING.lock().unwrap_or_else(|e| e.into_inner()).take_if(|held| held.id == shown && held.task == task);
    };
    if client.write_all(line.as_bytes()).is_err() {
        let_go();
        forget(&[id]);
    } else if let Some(seconds) = stop {
        super::tasks::stalls::here(super::tasks::stalls::Point::Told);
        // It is not a step's to go on from: it is taken out next.
        if last {
            let _ = client.write_all(format!("{{\"done\":{id}}}\n").as_bytes());
            forget(&[id]);
        }
        held(shown, seconds);
        let_go();
        let _ = client.write_all(format!("{{\"went\":{shown}}}\n").as_bytes());
        return;
    }
    if last {
        let _ = client.write_all(format!("{{\"done\":{id}}}\n").as_bytes());
        forget(&[id]);
    }
}

/// The registers `tondo_rt_site` saved, by the numbers the code generator
/// gives them, as a fault keeps them and as the table of bindings says
/// where a value is; those of numbers, by theirs; where the code goes on;
/// and the frame pointer.
#[cfg(target_arch = "x86_64")]
pub(crate) unsafe fn registers_of(saved: *const usize) -> ([usize; 32], [usize; 32], usize, usize) {
    // As it pushed them, the last first: r15 to r8, rdi, rsi, rbx, rcx,
    // rdx, rax and rbp.
    const ORDER: [usize; 15] = [15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 3, 1, 2, 0, 5];
    let mut registers = [0; 32];
    for (slot, &register) in ORDER.iter().enumerate() {
        registers[register] = unsafe { *saved.add(slot) };
    }
    registers[4] = saved as usize + 16 * 8;
    let mut floats = [0; 32];
    for (number, float) in floats.iter_mut().enumerate().take(16) {
        *float = unsafe { *saved.sub(32).add(number * 2) };
    }
    (registers, floats, unsafe { *saved.add(15) }, registers[5])
}

/// The registers come out by the code generator's numbers, which the
/// table of bindings uses: rax 0, rcx 1, rdx 2, rbx 3, rsp 4, rbp 5, rsi 6,
/// rdi 7, then r8 to r15.
#[cfg(all(test, target_arch = "x86_64"))]
#[test]
fn saved_registers_go_by_the_code_generators_numbers() {
    // As `tondo_rt_site` pushes them, from the last: r15 to r8, rdi, rsi,
    // rbx, rcx, rdx, rax and rbp, then the return address; each holds
    // 100 more than its number, rbp 105.
    let mut saved = [0usize; 48];
    let pushed = [115, 114, 113, 112, 111, 110, 109, 108, 107, 106, 103, 101, 102, 100, 105];
    let at = 32;
    saved[at..at + 15].copy_from_slice(&pushed);
    saved[at + 15] = 0xc0de;
    let (registers, _, address, fp) = unsafe { registers_of(saved.as_ptr().add(at)) };
    for number in (0..16).filter(|&n| n != 4) {
        assert_eq!(registers[number], 100 + number, "register {number}");
    }
    assert_eq!((address, fp), (0xc0de, 105));
}

#[cfg(target_arch = "aarch64")]
pub(crate) unsafe fn registers_of(saved: *const usize) -> ([usize; 32], [usize; 32], usize, usize) {
    let mut registers = [0; 32];
    for (register, slot) in registers.iter_mut().enumerate().take(31) {
        *slot = unsafe { *saved.add(register) };
    }
    registers[31] = saved as usize + 768;
    let mut floats = [0; 32];
    for (number, float) in floats.iter_mut().enumerate() {
        *float = unsafe { *saved.add(32 + number * 2) };
    }
    (registers, floats, registers[30], registers[29])
}

/// The body of a function the program calls keeping every register, those
/// of numbers too, as its call says it does: it gives `callee` where they
/// are saved, as `registers_of` reads them.
#[cfg(target_arch = "x86_64")]
macro_rules! keeping_every_register {
    ($callee:path) => {
        std::arch::naked_asm!(
        "push rbp",
        "push rax",
        "push rdx",
        "push rcx",
        "push rbx",
        "push rsi",
        "push rdi",
        "push r8",
        "push r9",
        "push r10",
        "push r11",
        "push r12",
        "push r13",
        "push r14",
        "push r15",
        "mov rdi, rsp",
        "sub rsp, 256",
        "movups [rsp], xmm0",
        "movups [rsp + 16], xmm1",
        "movups [rsp + 32], xmm2",
        "movups [rsp + 48], xmm3",
        "movups [rsp + 64], xmm4",
        "movups [rsp + 80], xmm5",
        "movups [rsp + 96], xmm6",
        "movups [rsp + 112], xmm7",
        "movups [rsp + 128], xmm8",
        "movups [rsp + 144], xmm9",
        "movups [rsp + 160], xmm10",
        "movups [rsp + 176], xmm11",
        "movups [rsp + 192], xmm12",
        "movups [rsp + 208], xmm13",
        "movups [rsp + 224], xmm14",
        "movups [rsp + 240], xmm15",
        "call {callee}",
        "movups xmm0, [rsp]",
        "movups xmm1, [rsp + 16]",
        "movups xmm2, [rsp + 32]",
        "movups xmm3, [rsp + 48]",
        "movups xmm4, [rsp + 64]",
        "movups xmm5, [rsp + 80]",
        "movups xmm6, [rsp + 96]",
        "movups xmm7, [rsp + 112]",
        "movups xmm8, [rsp + 128]",
        "movups xmm9, [rsp + 144]",
        "movups xmm10, [rsp + 160]",
        "movups xmm11, [rsp + 176]",
        "movups xmm12, [rsp + 192]",
        "movups xmm13, [rsp + 208]",
        "movups xmm14, [rsp + 224]",
        "movups xmm15, [rsp + 240]",
        "add rsp, 256",
        "pop r15",
        "pop r14",
        "pop r13",
        "pop r12",
        "pop r11",
        "pop r10",
        "pop r9",
        "pop r8",
        "pop rdi",
        "pop rsi",
        "pop rbx",
        "pop rcx",
        "pop rdx",
        "pop rax",
        "pop rbp",
        "ret",
            callee = sym $callee,
        )
    };
}

#[cfg(target_arch = "aarch64")]
macro_rules! keeping_every_register {
    ($callee:path) => {
        std::arch::naked_asm!(
        "sub sp, sp, #768",
        "stp x0, x1, [sp]",
        "stp x2, x3, [sp, #16]",
        "stp x4, x5, [sp, #32]",
        "stp x6, x7, [sp, #48]",
        "stp x8, x9, [sp, #64]",
        "stp x10, x11, [sp, #80]",
        "stp x12, x13, [sp, #96]",
        "stp x14, x15, [sp, #112]",
        "stp x16, x17, [sp, #128]",
        "stp x18, x19, [sp, #144]",
        "stp x20, x21, [sp, #160]",
        "stp x22, x23, [sp, #176]",
        "stp x24, x25, [sp, #192]",
        "stp x26, x27, [sp, #208]",
        "stp x28, x29, [sp, #224]",
        "str x30, [sp, #240]",
        "stp q0, q1, [sp, #256]",
        "stp q2, q3, [sp, #288]",
        "stp q4, q5, [sp, #320]",
        "stp q6, q7, [sp, #352]",
        "stp q8, q9, [sp, #384]",
        "stp q10, q11, [sp, #416]",
        "stp q12, q13, [sp, #448]",
        "stp q14, q15, [sp, #480]",
        "stp q16, q17, [sp, #512]",
        "stp q18, q19, [sp, #544]",
        "stp q20, q21, [sp, #576]",
        "stp q22, q23, [sp, #608]",
        "stp q24, q25, [sp, #640]",
        "stp q26, q27, [sp, #672]",
        "stp q28, q29, [sp, #704]",
        "stp q30, q31, [sp, #736]",
        "mov x0, sp",
        "bl {callee}",
        "ldp q0, q1, [sp, #256]",
        "ldp q2, q3, [sp, #288]",
        "ldp q4, q5, [sp, #320]",
        "ldp q6, q7, [sp, #352]",
        "ldp q8, q9, [sp, #384]",
        "ldp q10, q11, [sp, #416]",
        "ldp q12, q13, [sp, #448]",
        "ldp q14, q15, [sp, #480]",
        "ldp q16, q17, [sp, #512]",
        "ldp q18, q19, [sp, #544]",
        "ldp q20, q21, [sp, #576]",
        "ldp q22, q23, [sp, #608]",
        "ldp q24, q25, [sp, #640]",
        "ldp q26, q27, [sp, #672]",
        "ldp q28, q29, [sp, #704]",
        "ldp q30, q31, [sp, #736]",
        "ldp x0, x1, [sp]",
        "ldp x2, x3, [sp, #16]",
        "ldp x4, x5, [sp, #32]",
        "ldp x6, x7, [sp, #48]",
        "ldp x8, x9, [sp, #64]",
        "ldp x10, x11, [sp, #80]",
        "ldp x12, x13, [sp, #96]",
        "ldp x14, x15, [sp, #112]",
        "ldp x16, x17, [sp, #128]",
        "ldp x18, x19, [sp, #144]",
        "ldp x20, x21, [sp, #160]",
        "ldp x22, x23, [sp, #176]",
        "ldp x24, x25, [sp, #192]",
        "ldp x26, x27, [sp, #208]",
        "ldp x28, x29, [sp, #224]",
        "ldr x30, [sp, #240]",
        "add sp, sp, #768",
        "ret",
            callee = sym $callee,
        )
    };
}
pub(crate) use keeping_every_register;

/// What a site's call goes to.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
#[unsafe(no_mangle)]
#[unsafe(naked)]
pub unsafe extern "C" fn tondo_rt_site() {
    keeping_every_register!(hit)
}

/// A step the program does not stop for leaves the task held: the next one
/// takes it on.
#[cfg(all(test, target_os = "linux"))]
#[test]
fn a_refused_step_leaves_the_task_held() {
    let _one = super::tasks::COPY_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    let (client, _tool) = UnixStream::pair().unwrap();
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let holding = Holding { id, seconds: 1, task: 1, fp: 0, code: Vec::new(), tool: None };
    *HOLDING.lock().unwrap() = Some(holding);
    // This thread is in Tondo code and reaches no safe point meanwhile.
    super::tasks::enter_tondo();
    let refused = step(&format!("{id} next"), &client);
    super::tasks::pause_here(super::trace::frame_pointer());
    let stood = HOLDING.lock().unwrap().as_ref().map(|held| held.id);
    let taken = step(&format!("{id} next"), &client);
    let left = HOLDING.lock().unwrap().take().is_some();
    let went = GOING.lock().unwrap().contains(&id);
    GOING.lock().unwrap().retain(|&other| other != id);
    lock().retain(|logpoint| logpoint.step.is_none_or(|(from, ..)| from != id));
    assert!(refused.contains("did not stop for the step"), "{refused}");
    assert_eq!(stood, Some(id), "the refused step let go of the task");
    assert_eq!((taken.as_str(), left, went), ("", false, true));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    /// A logpoint that ends while a thread runs on without a safe point is off
    /// at once, and whoever ended it goes on. Its place is written back once
    /// the program stops; at a library's end the thread that waits for that
    /// ends with the place as it is.
    #[test]
    fn a_logpoint_that_ends_beside_a_loop_waits_for_nothing() {
        // It says the runtime stops: alone in a process of its own.
        let alone = "logpoints::tests::a_logpoint_that_ends_beside_a_loop_waits_for_nothing";
        if !cfg!(target_os = "linux") || !crate::passes_alone(alone, None) {
            return;
        }
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
        let (flags, protection) = (libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, libc::PROT_READ | libc::PROT_WRITE);
        let code = unsafe { libc::mmap(std::ptr::null_mut(), page, protection, flags, -1, 0) };
        assert_ne!(code, libc::MAP_FAILED);
        let read = || unsafe { *(code as *const [u8; 4]) };
        let set = |id: u64| {
            unsafe { *(code as *mut [u8; 4]) = *b"call" };
            lock().push(Logpoint {
                id,
                sites: vec![Site { address: code as usize, length: 4, original: b"code".to_vec() }],
                left: 3,
                client: UnixStream::pair().unwrap().0,
                condition: None,
                dump: None,
                stop: None,
                request: None,
                step: None,
                hits: None,
                count: 0,
                follows: Vec::new(),
                followed: Vec::new(),
                pending: Vec::new(),
            });
        };
        let listed = |id: u64| lock().iter().find(|logpoint| logpoint.id == id).map(Logpoint::off);
        // A thread in a loop with no safe point, until told.
        let loops = || {
            let (inside, entered) = std::sync::mpsc::channel();
            let (told, ends) = std::sync::mpsc::channel::<()>();
            let runs = std::thread::spawn(move || {
                crate::tasks::enter_tondo();
                inside.send(()).unwrap();
                ends.recv().unwrap();
                crate::tasks::leave_tondo();
            });
            entered.recv().unwrap();
            (told, runs)
        };

        let (told, runs) = loops();
        set(1001);
        forget(&[1001]);
        assert_eq!(listed(1001), Some(true));
        assert_eq!(read(), *b"call", "written back beside a thread that runs");
        assert!(TAKING.load(Ordering::Relaxed), "a thread takes it out");
        told.send(()).unwrap();
        runs.join().unwrap();
        // The thread that takes it out ends.
        crate::tasks::join_threads();
        assert!(!TAKING.load(Ordering::Relaxed));
        assert_eq!((listed(1001), read()), (None, *b"code"));

        // A library ends while the loop runs, which stands here for what
        // keeps the program from stopping in time.
        unsafe { libc::mprotect(code, page, protection) };
        let (told, runs) = loops();
        set(1002);
        forget(&[1002]);
        crate::tasks::say_stopping(true);
        stop();
        // The thread that takes it out ends.
        crate::tasks::join_threads();
        assert!(!TAKING.load(Ordering::Relaxed));
        assert_eq!((listed(1002), read()), (Some(true), *b"call"));
        crate::tasks::say_stopping(false);
        told.send(()).unwrap();
        runs.join().unwrap();
        // The next change of the code takes it out.
        assert!(try_to_take_out());
        assert_eq!((listed(1002), read()), (None, *b"code"));

        // A library's end takes out one still in place, and refuses a step.
        unsafe { libc::mprotect(code, page, protection) };
        set(1003);
        crate::tasks::say_stopping(true);
        stop();
        assert_eq!((listed(1003), read()), (None, *b"code"));
        let holding = Holding { id: 1004, seconds: 1, task: 1, fp: 0, code: Vec::new(), tool: None };
        *HOLDING.lock().unwrap() = Some(holding);
        let refused = step("1004 next", &UnixStream::pair().unwrap().0);
        assert!(refused.contains(ENDING), "{refused}");
        assert!(lock().is_empty(), "a step set as the library ends");
        crate::tasks::say_stopping(false);
        unsafe { libc::munmap(code, page) };
    }

    /// The waits between tries grow while no tool leaves, to a minute; one
    /// that leaves starts them again.
    #[test]
    fn the_naps_grow_with_time_and_not_with_the_tools_that_leave() {
        let naps = |woken: bool| {
            let naps = std::iter::successors(Some(FIRST_NAP), |&nap| Some(nap_after(nap, woken)));
            naps.take(9).map(|nap| nap.as_secs()).collect::<Vec<_>>()
        };
        assert_eq!(naps(false), [1, 2, 4, 8, 16, 32, 60, 60, 60]);
        assert_eq!(naps(true), [1; 9]);
    }

    /// A tool that leaves during a try, before the nap, has the next try
    /// come at once too: a minute's nap that is not cut gives a minute again.
    #[test]
    fn a_tool_that_leaves_during_a_try_ends_the_nap_after_it() {
        let seen = ASKED.load(Ordering::Relaxed);
        ask(&lock());
        let (nap, now) = nap_unless_asked(lock(), LONGEST_NAP, seen);
        assert_eq!(nap, FIRST_NAP);
        assert_ne!(now, seen);
    }
}
