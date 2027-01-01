//! The server of the tools (docs/refactor.md, phase 6): the socket a program
//! listens on for them, started as it starts, and what each request asks.

use super::*;

pub(super) static STARTED: OnceLock<Instant> = OnceLock::new();
/// The program's socket, which a replay a checkpoint forked has its own of.
pub(super) static SOCKET: Mutex<Option<PathBuf>> = Mutex::new(None);

pub(super) fn socket() -> Option<PathBuf> {
    socket_by(None).flatten()
}

/// `socket`, unless its lock does not come by `until`.
pub(super) fn socket_by(until: Option<Instant>) -> Option<Option<PathBuf>> {
    Some(crate::tasks::lock_until(&SOCKET, until)?.clone())
}

/// Where the processes of this user listen: `$TMPDIR/tondo-<uid>`.
pub(super) fn directory() -> PathBuf {
    std::env::temp_dir().join(format!("tondo-{}", unsafe { libc::geteuid() }))
}

/// Listens for the tools, unless `TONDO_DIAGNOSTICS=0`. A directory that
/// is not the user's alone, or a socket that cannot be made, leaves the
/// program without diagnostics and otherwise as it was.
#[cfg_attr(not(tondo_staticlib), allow(dead_code))]
pub(crate) fn start() {
    STARTED.get_or_init(Instant::now);
    the_end_waits();
    // Linked in, for gdb and lldb to call.
    std::hint::black_box(tondo_rt_dump_to as *const ());
    std::hint::black_box(crate::debugger::tondo_rt_debug_to as *const ());
    crate::recorder::thread();
    let config = config();
    // Take the descriptor before a daemon closes inherited numbers. A program
    // it starts does not gain this session unless the debugger follows it.
    if config.diagnostics_fd.is_some() {
        let _ = capabilities();
    }
    unsafe { std::env::remove_var(CAPABILITY_FD_ENV) };
    if config.check_leaks.is_some() {
        hook_for(EXACT, "TONDO_RT_CHECK_LEAKS is set", "");
    }
    let on = crate::config::on;
    let debugged = on(&config.debug);
    crate::lockorder::start(debugged || asked_dump().is_some());
    if on(&config.race) {
        crate::race::start();
    }
    if on(&config.wakes) {
        crate::tasks::wakes::start();
    }
    let live = crate::live::on() && config.diagnostics.as_ref().is_none_or(|value| value != "0");
    // `cpu` or `instructions`: a profile of processor time or of the
    // instructions run, which counting the memory would change.
    let processor = config.trace.as_ref().is_some_and(|value| value == "cpu" || value == "instructions");
    let traced = on(&config.trace) || processor;
    if !on(&config.diagnostics) && !traced && !debugged && !live && asked_dump().is_none() {
        return;
    }
    // With no supplied descriptor, keep the socket authenticated by an
    // unshared random capability rather than falling back to its owner.
    let _ = capabilities();
    if !processor || on(&config.diagnostics) {
        crate::heap::prepare();
        let why = match () {
            _ if on(&config.diagnostics) => "TONDO_DIAGNOSTICS is set",
            _ if traced => "TONDO_TRACE is set",
            _ if debugged => "TONDO_DEBUG is set",
            _ if live => "it is a live build",
            _ => "TONDO_DUMP is set",
        };
        hook_for(WATCHED, why, "");
    }
    // Who sees a dump on disk or the socket may signal the program at once,
    // which cancels it as at any other time. Not one that waits below for the
    // tool that traces it, which a signal ends there and then, nor a
    // library, whose signals are the host's.
    if !traced && !crate::library() {
        crate::signals::start();
    }
    if !crate::replay::on() {
        schedule_dumps();
    }
    if asked_dump().is_some() {
        crate::events::start();
    }
    // `tondo debug -- program` debugs that program, not those it starts.
    if debugged {
        unsafe { std::env::remove_var("TONDO_DEBUG") };
        crate::debugger::WAIT.store(true, Ordering::Relaxed);
    }
    if let Err(why) = listen() {
        // Asked for and missing, which nothing else would tell: as in a
        // container with no directory to write in.
        if on(&config.diagnostics) || debugged {
            let said = format!("tondo runtime: the tools cannot reach this program: {why}\n");
            crate::console::tell(said.as_bytes());
        }
        return;
    }
    crate::tasks::stalls::listened();
    // `tondo trace -- program` traces from the start: the program waits
    // for it, a while, before `main`. Its own programs are not traced.
    if traced {
        unsafe { std::env::remove_var("TONDO_TRACE") };
        crate::recorder::start();
        let session = SESSION.lock().unwrap_or_else(|e| e.into_inner());
        let waited = TRACED.wait_timeout_while(session, std::time::Duration::from_secs(5), |s| s.is_none());
        drop(waited);
    }
}

/// Whether the program listened for the tools, which a library that ended
/// and is called again does again.
static LISTENED: AtomicBool = AtomicBool::new(false);

/// After a library's end, at its next call: the threads of the tools that
/// its first start started.
pub(crate) fn start_again() {
    dump_again();
    if !crate::replay::on() {
        schedule_dumps();
    }
    if LISTENED.load(Ordering::Relaxed) {
        let _ = listen();
    }
}

/// The program's socket, made at `path`.
fn bound(path: &std::path::Path) -> std::io::Result<Socket<UnixListener>> {
    let _ = std::fs::remove_file(path);
    let listener = Socket::new(UnixListener::bind(path)?)?;
    listener.get()?.set_nonblocking(true)?;
    *SOCKET.lock().unwrap_or_else(|e| e.into_inner()) = Some(path.to_path_buf());
    Ok(listener)
}

/// Listens on the program's socket, from a thread of its own; or why it
/// cannot.
fn listen() -> Result<(), String> {
    let directory = directory();
    let made = crate::user_cache::make(&directory);
    if !crate::user_cache::alone(&directory) {
        return Err(match made {
            Err(error) if !directory.is_dir() => format!(
                "{} cannot be made ({error}); give TMPDIR a directory it can write, as a tmpfs of its container",
                directory.display()
            ),
            _ => format!("{} is not this user's alone; make it so with `chmod 700`", directory.display()),
        });
    }
    let path = directory.join(std::process::id().to_string());
    let listener = bound(&path).map_err(|error| format!("its socket {} cannot be made ({error})", path.display()))?;
    extern "C" fn remove(_: *mut u8) {
        // The tools' business, which a replay does again.
        let _outside = crate::replay::Outside::enter();
        answers_end();
        end_trace(&mut SESSION.lock().unwrap_or_else(|e| e.into_inner()), "exit");
        crate::debugger::exited();
        crate::tasks::stalls::here(crate::tasks::stalls::Point::Socket);
        if let Some(path) = socket() {
            let _ = std::fs::remove_file(path);
        }
    }
    crate::at_exit(remove);
    // A runtime thread, which a deadlock does not take for one of C.
    let served = crate::tasks::try_spawn_thread(Some(SERVING_STACK), move || serve(listener)).is_ok();
    LISTENED.store(served, Ordering::Relaxed);
    match served {
        true => Ok(()),
        false => Err("no thread can be started to answer them".into()),
    }
}

/// The stack of the thread that answers the tools, which shows values as deep as it
/// holds.
const SERVING_STACK: usize = 1024 * 1024;

/// How often the thread that answers the tools looks at what nothing tells it.
const PACE: std::time::Duration = std::time::Duration::from_secs(1);

/// At a library's end: the thread that answers the tools, woken, ends. With no socket at
/// the path it sees the end by itself.
pub(crate) fn stop() {
    if let Some(path) = socket() {
        let _ = std::os::unix::net::UnixStream::connect(path);
    }
}

/// Answers every tool from this one thread: each line one sends, with a
/// line of JSON.
/// The directory of the programs' sockets, also a replay's checkpoints'.
pub(crate) fn sockets() -> PathBuf {
    directory()
}

/// A replay a checkpoint forked, whose parent's threads are gone: it
/// listens for the tools at a socket of its own.
pub(crate) fn listen_again() -> bool {
    let path = directory().join(std::process::id().to_string());
    let Ok(listener) = bound(&path) else { return false };
    none_written();
    // It lives for its debugger: nothing else would ever end it.
    let _ = crate::tasks::try_spawn_thread(Some(128 * 1024), move || {
        while !crate::replay::orphaned() {
            std::thread::sleep(std::time::Duration::from_secs(5));
        }
        let _ = std::fs::remove_file(&path);
        unsafe { libc::_exit(0) };
    });
    crate::tasks::try_spawn_thread(Some(SERVING_STACK), move || serve(listener)).is_ok()
}

pub(super) fn serve(listener: Socket<UnixListener>) {
    serve_here();
    let mut listener = Some(listener);
    let mut clients: Vec<(Tool, Vec<u8>, Authority)> = Vec::new();
    // Until it waits for a request, no copy of the program is taken.
    let mut working = crate::debugger::Working::enter();
    loop {
        // The program closed it, which is seen as a tool comes, whose connection ends: the
        // next one finds another at the same path. One that cannot be made is missed by
        // the tools alone, and none is polled at a number below zero.
        if listener.as_ref().is_none_or(|listener| listener.get().is_err()) {
            listener = socket().and_then(|path| bound(&path).ok());
        }
        let listens = listener.as_ref().map_or(-1, |listener| listener.as_raw_fd());
        // Nothing says that a listener can be made again, nor wakes this for a library's
        // end where its path is gone (`stop`), so there it looks again at a pace. On macOS
        // too, where a number that is closed leaves the poll without waking it, and no tool
        // finds the socket any more.
        let looks = listener.is_none() || crate::library() || cfg!(target_os = "macos");
        let rests = if looks { PACE.as_millis() as i32 } else { -1 };
        // While a tool traces, what was recorded goes to it ten times a second, and
        // the rest of a piece, or of what was taken, as soon as it has room for it.
        let turn = TURN.as_millis() as i32;
        let (writes, timeout) = match &*SESSION.lock().unwrap_or_else(|e| e.into_inner()) {
            Some(tracer) if tracer.waits() => (Some(tracer.fd), turn),
            Some(tracer) if tracer.has_more() => (None, 0),
            Some(_) => (None, turn),
            None => (None, rests),
        };
        let descriptors = std::iter::once(listens).chain(clients.iter().map(|(c, _, _)| c.as_raw_fd()));
        let events = |fd| if writes == Some(fd) { libc::POLLIN | libc::POLLOUT } else { libc::POLLIN };
        let mut polled: Vec<libc::pollfd> =
            descriptors.map(|fd| libc::pollfd { fd, events: events(fd), revents: 0 }).collect();
        drop(working);
        let ready = unsafe { libc::poll(polled.as_mut_ptr(), polled.len() as libc::nfds_t, timeout) };
        working = crate::debugger::Working::enter();
        // A library's end, which connects to wake it. First, as signals may interrupt each
        // wait before its time.
        if crate::tasks::stopping() {
            return;
        }
        if ready < 0 {
            continue;
        }
        let mut ready = polled[1..].iter().map(|p| p.revents & !libc::POLLOUT != 0);
        clients.retain_mut(|(client, pending, authenticated)| {
            // One whose number the program closed goes before another tool has it.
            let ready = ready.next().unwrap_or(false);
            let kept = client.is_there() && (!ready || answer(client, pending, authenticated));
            if !kept {
                let mut session = SESSION.lock().unwrap_or_else(|e| e.into_inner());
                if session.as_ref().is_some_and(|s| s.fd == client.as_raw_fd()) {
                    give_up(&mut session);
                }
                if crate::debugger::is_client(client.as_raw_fd()) {
                    crate::debugger::detach();
                }
                // First, as to take a logpoint out may wait for a task.
                crate::live::let_go(client.as_raw_fd());
                crate::logpoints::tool_gone(client);
            }
            kept
        });
        crate::recorder::sample_new_threads();
        push(&mut SESSION.lock().unwrap_or_else(|e| e.into_inner()));
        if let Some(Ok(listener)) = listener.as_ref().map(Socket::get)
            && polled[0].revents != 0
        {
            while let Ok((client, _)) = listener.accept() {
                let _ = client.set_nonblocking(false);
                let _ = client.set_write_timeout(Some(std::time::Duration::from_secs(1)));
                clients.extend(Tool::new(client).ok().map(|tool| (tool, Vec::new(), Authority::None)));
            }
        }
    }
}

/// Longer than any request: a `patch` names every function whose frames may
/// hold a value of a type that changed shape, and a program has thousands.
const LONGEST: usize = 1 << 20;

/// Reads what a tool sent and answers its whole lines; false once it is
/// gone, or sends a line as long as `LONGEST`.
///
/// It runs on a thread with no task: what it shows and changes runs the
/// program's code, as a value's `Display`, which with no task to switch
/// stays on this thread, as the thread-local check takes it to (`ALLOWED`).
pub(super) fn answer(client: &mut Tool, pending: &mut Vec<u8>, authority: &mut Authority) -> bool {
    assert!(crate::tasks::current().is_null(), "the thread that serves the tools runs a task");
    let mut buffer = [0; 1024];
    let count = match client.read(&mut buffer) {
        Ok(0) | Err(_) => return false,
        Ok(count) => count,
    };
    pending.extend_from_slice(&buffer[..count]);
    while let Some(end) = pending.iter().position(|&b| b == b'\n') {
        let line: Vec<u8> = pending.drain(..=end).collect();
        let line = String::from_utf8_lossy(&line).trim().to_string();
        if *authority == Authority::None {
            let Some(accepted) = super::authority(&line) else {
                let _ = send(client, "{\"error\":\"diagnostics authentication failed\"}");
                return false;
            };
            if send(client, "{\"authenticated\":true}").is_err() {
                return false;
            }
            *authority = accepted;
            continue;
        }
        if *authority == Authority::Observe && !matches!(line.as_str(), "info" | "counters") {
            let _ = send(client, "{\"error\":\"diagnostics capability does not authorize this command\"}");
            return false;
        }
        // The end of the program waits for the answer: what a reload put in is
        // in, also when it is what ends `main`. Once that end has begun nothing
        // is done for a tool, which finds the program gone.
        let Some(_answering) = Writing::answer() else { return true };
        let reply = match line.as_str() {
            _ if crate::debugger::is_client(client.as_raw_fd())
                && let Some(reply) = crate::debugger::command(&line) =>
            {
                reply
            }
            "debug" => crate::debugger::attach(client),
            "info" => info(),
            "sources" => format!("{{\"sources\":{}}}", quoted(&roots())),
            "requests" => {
                let mut frames = Frames::default();
                let flights = flights_json(&mut frames);
                format!("{{\"dump\":1{flights},\"frames\":{{{}}}}}", frames.json)
            }
            "live" => crate::live::describe(),
            "barrier" => crate::live::hold(client.as_raw_fd()),
            "held" => format!("{{\"held\":{}}}", crate::live::held_json()),
            "running" => crate::live::running(),
            "release" => crate::live::let_go(client.as_raw_fd()),
            _ if line.starts_with("again ") => crate::live::again(&line["again ".len()..]),
            _ if line.starts_with("patch ") => crate::live::patch(&line["patch ".len()..], client.as_raw_fd()),
            _ if line.starts_with("go ") => crate::logpoints::go(&line["go ".len()..]),
            _ if line.starts_with("values ") => crate::debugger::line_values_asked(&line["values ".len()..]),
            _ if line.starts_with("step ") => crate::logpoints::step(&line["step ".len()..], client),
            _ if line.starts_with("eval ") => crate::live::eval(&line["eval ".len()..], client),
            _ if line.starts_with("logpoint ") => crate::logpoints::set(&line["logpoint ".len()..], client),
            "counters" => counters(),
            "memory" => {
                let mut frames = Frames::default();
                let memory = memory(&mut frames);
                format!("{{\"memory\":{memory},\"frames\":{{{}}}}}", frames.json)
            }
            "trace" | "trace instructions" => {
                // Sampled by the instructions each thread runs, or by time.
                let every = if line == "trace" { 0 } else { crate::recorder::INSTRUCTIONS_PERIOD };
                crate::recorder::INSTRUCTIONS_EVERY.store(every, Ordering::Relaxed);
                match trace(client) {
                    Ok(()) => continue,
                    Err(reply) => reply,
                }
            }
            "dump" => dump("request", "", None, Some(std::time::Duration::from_millis(250))),
            "stop" => {
                let mut session = SESSION.lock().unwrap_or_else(|e| e.into_inner());
                if session.as_ref().is_some_and(|s| s.fd == client.as_raw_fd()) {
                    end_trace(&mut session, "stop");
                    continue;
                }
                "{\"error\":\"this tool does not trace the program\"}".to_string()
            }
            other => format!("{{\"error\":{}}}", quoted(&format!("unknown request `{other}`"))),
        };
        if line == "dump" || line.starts_with("patch ") {
            crate::tasks::stalls::here(crate::tasks::stalls::Point::Answer);
        }
        // A logpoint answers by itself. The debugger's answers go between
        // the events the program tells it, never inside one.
        let sending = crate::debugger::is_client(client.as_raw_fd()).then(crate::debugger::sending);
        if !reply.is_empty() && !answered_after(client.as_raw_fd(), &reply) && send(client, &reply).is_err() {
            return false;
        }
        drop(sending);
        crate::debugger::answered();
    }
    pending.len() < LONGEST
}
