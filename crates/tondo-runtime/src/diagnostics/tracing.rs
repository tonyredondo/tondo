//! Tracing (docs/refactor.md, phase 6): the session of `tondo trace`, which
//! gets the runtime's events and the frames they name.

use super::*;
use std::time::Duration;

/// The tool that traces the program, the addresses it knows the frames of, and
/// what it has not read yet.
pub(super) struct Session {
    stream: UnixStream,
    pub(super) fd: i32,
    described: std::collections::BTreeSet<usize>,
    /// What was taken of the threads and is in no piece yet.
    taken: crate::recorder::Taken,
    /// The piece that is being written, and how much of it has gone.
    piece: Vec<u8>,
    gone: usize,
    /// When the tool was last found to take nothing of it, and for how long it
    /// has taken nothing.
    looked: Option<Instant>,
    unread: Duration,
}

/// The events of a piece of the trace, at most: about a megabyte.
const PIECE: usize = 1 << 12;
/// How long a tool may take nothing of a piece.
const PATIENCE: Duration = Duration::from_secs(1);
/// What passes between two looks at most, for that: a turn of `serve` that waits.
/// In more than that the program answered other tools, or stood, as one stopped
/// together with its tool, which then had no time to read either.
pub(super) const TURN: Duration = Duration::from_millis(100);

impl Session {
    fn new(client: &UnixStream) -> std::io::Result<Session> {
        Ok(Session {
            stream: client.try_clone()?,
            fd: client.as_raw_fd(),
            described: Default::default(),
            taken: Default::default(),
            piece: Vec::new(),
            gone: 0,
            looked: None,
            unread: Duration::ZERO,
        })
    }

    /// Whether some of a piece waits for the tool to have room for it.
    pub(super) fn waits(&self) -> bool {
        self.gone < self.piece.len()
    }

    /// Whether more was taken than the pieces made have.
    pub(super) fn has_more(&self) -> bool {
        self.taken.events.len() > 0
    }

    fn add(&mut self, line: &str) {
        self.piece.drain(..self.gone);
        self.gone = 0;
        self.piece.extend_from_slice(line.as_bytes());
        self.piece.push(b'\n');
    }

    /// Makes the next piece: of what was taken, or else of what the threads
    /// recorded since, so that no more than twice their bound is kept.
    fn next(&mut self) {
        if !self.has_more() {
            self.taken = crate::recorder::take_events();
        }
        let line = recorded(self);
        self.add(&line);
    }

    /// Writes what the tool has room for, without waiting: false when it is gone,
    /// or took nothing for as long as `PATIENCE`.
    fn write(&mut self) -> bool {
        use std::io::{ErrorKind, Write};
        let _ = self.stream.set_nonblocking(true);
        let reads = loop {
            if !self.waits() {
                break true;
            }
            match self.stream.write(&self.piece[self.gone..]) {
                Ok(0) => break false,
                Ok(count) => {
                    self.gone += count;
                    (self.looked, self.unread) = (None, Duration::ZERO);
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    let before = self.looked.replace(Instant::now());
                    self.unread += before.map_or(Duration::ZERO, |before| before.elapsed().min(TURN));
                    break self.unread < PATIENCE;
                }
                Err(_) => break false,
            }
        };
        let _ = self.stream.set_nonblocking(false);
        reads
    }

    /// Writes all of the piece, waiting for the tool: false when it is gone, or
    /// takes nothing for as long as its connection waits to write, `PATIENCE`.
    fn write_all(&mut self) -> bool {
        let written = std::io::Write::write_all(&mut self.stream, &self.piece[self.gone..]).is_ok();
        self.gone = self.piece.len();
        written
    }
}

pub(super) static SESSION: Mutex<Option<Session>> = Mutex::new(None);
pub(super) static TRACED: std::sync::Condvar = std::sync::Condvar::new();

/// Starts tracing for a tool and tells it so, or says why not. The reply
/// goes while the session is held, so that the end of the trace, which the
/// program's exit writes from another thread, cannot reach the tool first.
pub(super) fn trace(client: &mut UnixStream) -> Result<(), String> {
    let mut session = SESSION.lock().unwrap_or_else(|e| e.into_inner());
    if session.is_some() {
        return Err("{\"error\":\"another tool traces this program\"}".into());
    }
    let Ok(started) = Session::new(client) else { return Err("{\"error\":\"cannot trace\"}".into()) };
    // By instructions, where the system lets the program count them.
    let every = crate::recorder::INSTRUCTIONS_EVERY.load(std::sync::atomic::Ordering::Relaxed);
    if every > 0 && !crate::counters::sample_instructions(every) {
        crate::counters::stop_sampling_instructions();
        return Err(
            "{\"error\":\"the system does not let the program count its instructions: profile by time with --cpu\"}"
                .into(),
        );
    }
    *session = Some(started);
    if !crate::recorder::on() {
        crate::recorder::start();
    }
    let _ = send(client, &format!("{{\"tracing\":true,\"clock\":{}}}", crate::recorder::now()));
    TRACED.notify_all();
    Ok(())
}

/// Writes a line to a tool in one write, so that no other line can come
/// between it and its end.
pub(super) fn send(stream: &mut impl std::io::Write, line: &str) -> std::io::Result<()> {
    let mut whole = String::with_capacity(line.len() + 1);
    whole.push_str(line);
    whole.push('\n');
    stream.write_all(whole.as_bytes())
}

/// Ends the trace of a tool that is gone, or does not read. Its connection ends
/// too, or the tool would wait for the rest of a line cut short, or for an end of
/// the trace that nothing sends.
pub(super) fn give_up(session: &mut Option<Session>) {
    crate::recorder::stop();
    if let Some(tracer) = session.take() {
        let _ = tracer.stream.shutdown(std::net::Shutdown::Both);
    }
    let _ = crate::recorder::take_events();
}

/// Sends the tool what it has room for of what was recorded, a piece at most, so
/// that the other tools are answered between two of them.
pub(super) fn push(session: &mut Option<Session>) {
    let Some(tracer) = session.as_mut() else { return };
    if !tracer.waits() {
        tracer.next();
    }
    if !tracer.write() {
        give_up(session);
    }
}

/// Answers the tool that traces after the piece it has some of, inside of which no
/// other line can come: false when `client` is not that one, or has all of it.
pub(super) fn answered_after(client: i32, reply: &str) -> bool {
    let mut session = SESSION.lock().unwrap_or_else(|e| e.into_inner());
    let tracer = session.as_mut().filter(|tracer| tracer.fd == client && tracer.waits());
    tracer.map(|tracer| tracer.add(reply)).is_some()
}

/// In a copy of the program, whose parent a tool traces: nobody does here.
pub(crate) fn untraced() {
    crate::recorder::stop();
    *SESSION.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Ends the trace: what is left goes to the tool, and then why it ended;
/// as the program exits, with its memory, which is not there to ask for
/// afterwards.
pub(super) fn end_trace(session: &mut Option<Session>, why: &str) {
    let Some(tracer) = session.as_mut() else { return };
    crate::recorder::stop();
    // What is being written, what was taken, and then what the threads have.
    let mut last = false;
    while tracer.write_all() {
        if !tracer.has_more() && std::mem::replace(&mut last, true) {
            let mut frames = Frames { described: std::mem::take(&mut tracer.described), json: String::new() };
            let memory = if why == "exit" { memory(&mut frames) } else { "null".into() };
            // What the sampling did, which says why a profile took no sample.
            let (rounds, heard, idle, taken) = crate::recorder::sampled_counts();
            let sampled = format!("{{\"rounds\":{rounds},\"heard\":{heard},\"idle\":{idle},\"taken_ns\":{taken}}}");
            tracer.add(&format!(
                "{{\"end\":\"{why}\",\"memory\":{memory},\"sampled\":{sampled},\"frames\":{{{}}}}}",
                frames.json
            ));
            if !tracer.write_all() {
                break;
            }
            *session = None;
            return;
        }
        tracer.next();
    }
    give_up(session);
}

/// The samples of the memory alive and what each stack allocated in all,
/// as JSON (toolchain 7.15).
pub(super) fn memory(frames: &mut Frames) -> String {
    let (samples, dropped) = crate::heap::alive(false);
    let (allocated, unstacked) = crate::heap::allocations(false);
    let mut out =
        format!("{{\"rate\":{},\"dropped\":{dropped},\"unstacked\":{unstacked},\"samples\":[", crate::heap::rate());
    for (index, (size, stack)) in samples.iter().enumerate() {
        let comma = if index == 0 { "" } else { "," };
        let _ = write!(out, "{comma}{{\"size\":{size},\"stack\":{}}}", frames.list(stack));
    }
    out.push_str("],\"allocated\":[");
    for (index, (objects, bytes, stack)) in allocated.iter().enumerate() {
        let comma = if index == 0 { "" } else { "," };
        let _ =
            write!(out, "{comma}{{\"objects\":{objects:.1},\"bytes\":{bytes:.0},\"stack\":{}}}", frames.list(stack));
    }
    // What regions made, apart.
    out.push_str("],\"region_allocated\":[");
    for (index, (objects, bytes, stack)) in crate::heap::allocations(true).0.iter().enumerate() {
        let comma = if index == 0 { "" } else { "," };
        let _ =
            write!(out, "{comma}{{\"objects\":{objects:.1},\"bytes\":{bytes:.0},\"stack\":{}}}", frames.list(stack));
    }
    out.push_str("]}");
    out
}

/// A line of JSON with the next events of those taken and the samples since the
/// last one, and the frames of the addresses they hold that the tool does not know.
fn recorded(session: &mut Session) -> String {
    use crate::recorder::{Event, Stop};
    let events: Vec<_> = session.taken.events.by_ref().take(PIECE).collect();
    // What was dropped came after all that was taken.
    let cut = if session.has_more() { Vec::new() } else { std::mem::take(&mut session.taken.cut) };
    let dropped = if session.has_more() { 0 } else { session.taken.dropped };
    let (samples, lost) = crate::recorder::take_samples();
    let mut frames = Frames { described: std::mem::take(&mut session.described), json: String::new() };
    let mut stack = |addresses: &[usize]| frames.list(addresses);
    let mut out = String::from("{\"events\":[");
    for (index, (at, thread, event)) in events.iter().enumerate() {
        let comma = if index == 0 { "" } else { "," };
        let _ = match event {
            Event::Run { task } => write!(out, "{comma}[\"run\",{at},{thread},{task}]"),
            Event::Stop { task, why: Stop::Done } => write!(out, "{comma}[\"stop\",{at},{thread},{task},\"done\"]"),
            Event::Stop { task, why: Stop::Yields } => {
                write!(out, "{comma}[\"stop\",{at},{thread},{task},\"yields\"]")
            }
            Event::Stop { task, why: Stop::Waits(at_stack) } => {
                let frames = stack(at_stack);
                write!(out, "{comma}[\"stop\",{at},{thread},{task},\"waits\",{frames}]")
            }
            Event::Spawn { task, parent, code, at: from } => {
                let code = stack(&[*code + 1]);
                let frames = stack(from);
                write!(out, "{comma}[\"spawn\",{at},{thread},{task},{parent},{code},{frames}]")
            }
            Event::Pause { took } => write!(out, "{comma}[\"pause\",{at},{thread},{took}]"),
            Event::Call { task, took, at: from } => {
                let frames = stack(from);
                write!(out, "{comma}[\"call\",{at},{thread},{task},{took},{frames}]")
            }
            Event::Panic { task, message } => {
                write!(out, "{comma}[\"panic\",{at},{thread},{task},{}]", quoted(message))
            }
        };
    }
    out.push_str("],\"samples\":[");
    let mut labels = Labels::default();
    for (index, (at, thread, sampled, set, cpu)) in samples.iter().enumerate() {
        let comma = if index == 0 { "" } else { "," };
        let frames = stack(sampled.frames());
        let _ = write!(out, "{comma}[{at},{thread},{frames},{},{cpu}]", labels.number(*set));
    }
    session.described = std::mem::take(&mut frames.described);
    let _ = write!(
        out,
        "],\"labels\":{{{}}},\"frames\":{{{}}},\"dropped\":{dropped},\"cut\":{cut:?},\"lost\":{lost}}}",
        labels.json, frames.json
    );
    out
}

/// What the tool shows for an address: a function of the program, with its
/// file and line where it calls another; or else the file loaded there, the
/// program's own as `""`, and how far into it the address is, which the
/// tool finds in the file's symbols.
pub(super) fn frame(address: usize) -> String {
    if let Some(described) = crate::trace::describe(address) {
        let function = quoted(described.function);
        let ty = described.ty.map_or(String::new(), |ty| format!(",\"type\":{}", quoted(ty)));
        // The calls the code was inlined at, from the innermost out.
        let outer: Vec<String> = described
            .inlined
            .map(|(function, file, line, _)| {
                format!("{{\"function\":{},\"file\":{},\"line\":{line}}}", quoted(function), quoted(file))
            })
            .collect();
        let inlined = if outer.is_empty() { String::new() } else { format!(",\"inlined\":[{}]", outer.join(",")) };
        return match described.at {
            Some((file, line)) => {
                format!("{{\"function\":{function},\"file\":{},\"line\":{line}{ty}{inlined}}}", quoted(file))
            }
            None => format!("{{\"function\":{function}}}"),
        };
    }
    // A return address names the call before it.
    match loaded(address.saturating_sub(1)) {
        Some((image, offset)) => format!("{{\"image\":{},\"offset\":{offset}}}", quoted(&image)),
        None => "{}".into(),
    }
}

/// The file loaded where `address` is, and the address's offset from where
/// it was loaded. A static executable has no loader to ask: its code is all
/// the program's, loaded where its ELF header is.
pub(super) fn loaded(address: usize) -> Option<(String, usize)> {
    let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
    if unsafe { libc::dladdr(address as *const libc::c_void, &mut info) } == 0 || info.dli_fname.is_null() {
        #[cfg(target_os = "linux")]
        {
            unsafe extern "C" {
                static __ehdr_start: u8;
            }
            return Some((String::new(), address.wrapping_sub(&raw const __ehdr_start as usize)));
        }
        #[cfg(not(target_os = "linux"))]
        return None;
    }
    let image = unsafe { std::ffi::CStr::from_ptr(info.dli_fname) }.to_string_lossy().into_owned();
    Some((image, address.wrapping_sub(info.dli_fbase as usize)))
}

/// Where the program itself was loaded: where its file's first byte is.
pub(crate) fn program_base() -> usize {
    let here = program_base as *const () as usize;
    loaded(here).map_or(0, |(_, offset)| here.wrapping_sub(offset))
}

pub(super) fn uptime_ms() -> u128 {
    STARTED.get().map_or(0, |started| started.elapsed().as_millis())
}

pub(super) fn info() -> String {
    let program = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
    let arguments: Vec<String> = crate::env::arguments().iter().skip(1).map(|a| quoted(&a.to_string_lossy())).collect();
    format!(
        "{{\"pid\":{},\"program\":{},\"base\":{},\"arguments\":[{}],\"uptime_ms\":{},\"probes\":{},\"workers\":{},\"processors\":{}}}",
        std::process::id(),
        quoted(&program),
        program_base(),
        arguments.join(","),
        uptime_ms(),
        crate::debugger::has_probes(),
        crate::config::workers(),
        std::thread::available_parallelism().map_or(1, |n| n.get()),
    )
}

pub(super) fn counters() -> String {
    format!("{{\"uptime_ms\":{},\"counters\":{}}}", uptime_ms(), counter_list(&sample(None).0))
}

/// The counters as a JSON array.
pub(super) fn counter_list(samples: &[Sample]) -> String {
    let mut out = String::from("[");
    for (index, sample) in samples.iter().enumerate() {
        let comma = if index == 0 { "" } else { "," };
        let kind = if sample.gauge { "gauge" } else { "counter" };
        let _ = write!(
            out,
            "{comma}{{\"name\":{},\"kind\":\"{kind}\",\"unit\":\"{}\",\"value\":{}}}",
            quoted(&sample.name),
            sample.unit,
            sample.value
        );
    }
    out.push(']');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    /// The end of a trace that cannot be written, as its tool does not read,
    /// ends the connection: the tool finds that, after what it had not read,
    /// though the thread that serves it holds the connection too.
    #[test]
    fn a_trace_that_cannot_be_written_ends_its_connection() {
        const PATH: &str = "diagnostics::tracing::tests::a_trace_that_cannot_be_written_ends_its_connection";
        // Of its own process, as to end a trace ends the recorder.
        if !crate::alone_in_process(PATH, |status, _, said| assert!(status.success(), "{status}: {said}")) {
            return;
        }
        let (mut client, mut tool) = UnixStream::pair().unwrap();
        client.set_nonblocking(true).unwrap();
        let mut unread = 0;
        while let Ok(count) = client.write(&[b'.'; 64]) {
            unread += count;
        }
        client.set_nonblocking(false).unwrap();
        // The time it takes to see that nobody reads.
        client.set_write_timeout(Some(Duration::from_millis(10))).unwrap();
        end_trace(&mut Some(Session::new(&client).unwrap()), "stop");
        // The cap of a tool that would wait for good.
        tool.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
        let mut read = Vec::new();
        tool.read_to_end(&mut read).expect("the end of the connection");
        assert!(read.len() >= unread, "{} of {unread}", read.len());
    }

    /// What was recorded goes in pieces, with room for the answers of other tools
    /// between them, and a tool that does not read holds up nobody: its trace waits
    /// for a second of looks, and not of the clock, on which both may have stood.
    #[test]
    fn a_trace_goes_in_pieces_that_wait_for_nobody() {
        const PATH: &str = "diagnostics::tracing::tests::a_trace_goes_in_pieces_that_wait_for_nobody";
        if !crate::alone_in_process(PATH, |status, _, said| assert!(status.success(), "{status}: {said}")) {
            return;
        }
        let (client, tool) = UnixStream::pair().unwrap();
        // Of pushes that would wait for one that never reads.
        client.set_write_timeout(Some(Duration::from_secs(60))).unwrap();
        for _ in 0..3 * PIECE {
            crate::recorder::record(crate::recorder::Event::Pause { took: 1 });
        }
        let mut session = Some(Session::new(&client).unwrap());
        push(&mut session);
        push(&mut session);
        assert!(session.as_ref().is_some_and(|tracer| tracer.waits() && tracer.has_more()));
        // Ten seconds between two looks count as a turn, and nine turns are no second.
        let long_ago = Instant::now().checked_sub(Duration::from_secs(10));
        session.as_mut().unwrap().unread = Duration::ZERO;
        for _ in 0..9 {
            session.as_mut().unwrap().looked = long_ago;
            push(&mut session);
        }
        assert!(session.is_some());
        let read = std::thread::spawn(move || {
            std::io::BufRead::lines(std::io::BufReader::new(tool)).map(Result::unwrap).collect::<Vec<_>>()
        });
        end_trace(&mut session, "stop");
        drop(client);
        let lines = read.join().unwrap();
        let events: Vec<usize> = lines.iter().map(|line| line.matches("[\"pause\"").count()).collect();
        assert_eq!(events, [PIECE, PIECE, PIECE, 0, 0], "{:.300}", lines.join("\n"));
        assert!(lines[4].starts_with("{\"end\":\"stop\""), "{}", lines[4]);
        // Ten turns are.
        let (client, _tool) = UnixStream::pair().unwrap();
        let mut session = Some(Session::new(&client).unwrap());
        for _ in 0..3 * PIECE {
            crate::recorder::record(crate::recorder::Event::Pause { took: 1 });
        }
        push(&mut session);
        push(&mut session);
        session.as_mut().unwrap().unread = Duration::ZERO;
        for _ in 0..10 {
            assert!(session.is_some());
            session.as_mut().unwrap().looked = long_ago;
            push(&mut session);
        }
        assert!(session.is_none());
    }
}
