//! Breakpoints in a running build without probes (toolchain 7.5). Such a
//! program has no debugger to attach to, so this answers in its place, to
//! `tondo debug`, the tools and the editor alike: each breakpoint is a logpoint
//! on a connection of its own, which stops only its task and brings a dump of
//! the whole program as it was there, and what the debugger is asked comes from
//! that dump. The program goes on all the while.

use crate::observe::{self, Program, Seen};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::mpsc;
use std::time::Duration;

/// For how long, in seconds, a breakpoint holds its task: a service does not
/// stay stopped because someone went away.
const HOLD: u64 = 300;
/// As many times as a breakpoint is reached.
const ALWAYS: u64 = 1 << 40;

/// A connection to the program named, on this machine or by a command.
fn reach(name: &str, via: Option<&str>) -> Result<Program, String> {
    match via {
        Some(via) => observe::via(via, name),
        None => observe::connect(name),
    }
}

/// A program to debug: the program itself in a build with probes; otherwise
/// one end of a conversation with what answers for it.
pub(crate) fn connect(name: &str, via: Option<&str>) -> Result<Program, String> {
    let mut program = reach(name, via)?;
    if program.ask("info")?["probes"] != false {
        return Ok(program);
    }
    let (pid, through) = (program.pid, program.via.clone());
    let (here, there) = observe::pair().map_err(|e| e.to_string())?;
    let (said, heard) = mpsc::channel();
    let reader = BufReader::new(there.try_clone().map_err(|e| e.to_string())?);
    let asked = said.clone();
    std::thread::spawn(move || {
        for line in reader.lines().map_while(Result::ok) {
            if asked.send(Said::Asked(line)).is_err() {
                return;
            }
        }
        let _ = asked.send(Said::Left);
    });
    let writer = program.writer.try_clone().map_err(|e| e.to_string())?;
    let _ = program.reader.get_ref().set_read_timeout(None);
    let ended = said.clone();
    std::thread::spawn(move || {
        let _ = program.reader.read_line(&mut String::new());
        let _ = ended.send(Said::Ended);
    });
    let mut standing = Standing {
        name: name.to_string(),
        via: via.map(String::from),
        out: there,
        said,
        points: HashMap::new(),
        _watching: Point { writer, text: None, deleted: false },
        held: None,
        stands: 0,
        stepping: None,
        took: None,
        seen: None,
        selected: (0, 0),
        waiting: false,
        untold: None,
    };
    std::thread::spawn(move || standing.serve(heard));
    let reader = BufReader::new(here.try_clone().map_err(|e| e.to_string())?);
    Ok(Program { pid, reader, writer: here, via: through, here: false, ended: false, patience: None })
}

enum Said {
    /// A line of who debugs.
    Asked(String),
    /// A line of the program, of a breakpoint's connection.
    Reached(Value),
    /// A breakpoint's connection ended.
    Cut(u64),
    Ended,
    Left,
}

/// A breakpoint: its connection, and the message that makes it a logpoint.
struct Point {
    writer: UnixStream,
    text: Option<String>,
    /// Deleted while it holds a task: it goes when the task does.
    deleted: bool,
}

impl Drop for Point {
    /// Closing it takes the logpoint out, and lets its task go.
    fn drop(&mut self) {
        let _ = self.writer.shutdown(Shutdown::Both);
    }
}

struct Standing {
    name: String,
    via: Option<String>,
    out: UnixStream,
    said: mpsc::Sender<Said>,
    points: HashMap<u64, Point>,
    /// The connection that says when the program ends.
    _watching: Point,
    /// The breakpoint that holds a task.
    held: Option<u64>,
    /// The task it holds.
    stands: u64,
    /// A step asked for that the program has not taken yet: its breakpoint,
    /// and the tasks as they were seen, which a refusal brings back.
    stepping: Option<(u64, Option<Seen>)>,
    /// The breakpoint of a step the program took, whose stop comes on its
    /// connection.
    took: Option<u64>,
    /// The tasks as the last stop saw them.
    seen: Option<Seen>,
    selected: (u64, usize),
    /// Who debugs waits for a stop: until it says `continue`, as it would
    /// with a debugger, a task that stops waits to be told.
    waiting: bool,
    /// The task that stopped before that, with the dump it brought.
    untold: Option<Value>,
}

impl Standing {
    fn serve(&mut self, heard: mpsc::Receiver<Said>) {
        while let Ok(said) = heard.recv() {
            match said {
                Said::Asked(line) => {
                    let line = line.trim();
                    let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
                    let answer = self.answer(word, rest.trim());
                    self.tell(&answer);
                    match (word, self.untold.take()) {
                        // With no picture to show, it runs: the answer says why.
                        ("pause", untold) => {
                            self.untold = untold;
                            if answer["error"].is_null() {
                                self.stopped("pause");
                            }
                        }
                        ("continue", Some(hit)) => self.show(&hit),
                        (_, untold) => self.untold = untold,
                    }
                }
                Said::Reached(value) => self.reached(value),
                // Of a breakpoint deleted; or here, where the program ended, which its
                // own connection says.
                Said::Cut(id) if self.via.is_none() || !self.points.contains_key(&id) => {}
                // Its connection did, or that of a breakpoint, which nothing would stop
                // at any more, and the program may run on: who debugs says so.
                Said::Cut(_) | Said::Ended if self.via.is_some() => {
                    let _ = self.out.shutdown(Shutdown::Both);
                    return;
                }
                Said::Cut(_) | Said::Ended => self.tell(&json!({ "exited": true })),
                Said::Left => return,
            }
        }
    }

    fn tell(&mut self, value: &Value) {
        let _ = writeln!(self.out, "{value}");
    }

    /// A breakpoint was reached, or let its task go when its time ended.
    fn reached(&mut self, value: Value) {
        if let Some(error) = value["error"].as_str() {
            let told = format!("the step did not go: {error}");
            self.tell(&json!({ "logged": told }));
            self.took = None;
            // The task stands where it stood, for another step or `continue`:
            // who debugs waits for a stop, and is told of it again.
            if let Some((id, seen)) = self.stepping.take() {
                self.held = Some(id);
                self.seen = seen;
                self.waiting = false;
                self.selected = (self.stands, 0);
                self.stopped("breakpoint");
            }
            return;
        }
        if let Some(id) = value["went"].as_u64() {
            // With the step, or because its time ended before it.
            if self.stepping.take_if(|(stepping, _)| *stepping == id).is_some() {
                self.took = Some(id);
            }
            if self.held == Some(id) {
                self.held = None;
                self.untold = None;
                self.points.retain(|point, kept| *point != id || !kept.deleted);
                let told = format!("the task went on: a breakpoint holds it for {HOLD} seconds at most");
                self.tell(&json!({ "logged": told }));
            }
            return;
        }
        let Some(id) = value["hit"].as_u64() else { return };
        let Some(point) = self.points.get_mut(&id) else { return };
        if point.deleted && value["step"] != true {
            let _ = writeln!(point.writer, "go {id}");
            return;
        }
        if let Some(text) = &point.text {
            let logged = observe::logged(&value, Some(text));
            self.tell(&json!({ "logged": logged }));
            return;
        }
        self.took.take_if(|took| *took == id && value["step"] == true);
        self.held = Some(id);
        self.stands = value["task"].as_u64().unwrap_or(1);
        match self.waiting {
            true => self.show(&value),
            false => self.untold = Some(value),
        }
    }

    /// The stop a breakpoint brought.
    fn show(&mut self, hit: &Value) {
        self.waiting = false;
        self.seen = Some(observe::seen_tasks(hit["whole"].clone()));
        self.selected = (hit["task"].as_u64().unwrap_or(1), 0);
        self.stopped(if hit["step"] == true { "step" } else { "breakpoint" });
    }

    /// Tells where the selected task stands.
    fn stopped(&mut self, why: &str) {
        let (task, _) = self.selected;
        let at = self.task(task).map_or(json!(""), |task| task["stack"][0].clone());
        self.tell(&json!({ "stopped": { "why": why, "task": task, "at": at, "alone": true } }));
    }

    fn task(&self, id: u64) -> Option<&Value> {
        self.seen.as_ref()?.tasks.iter().find(|task| task["id"] == id)
    }

    /// What the selected frame does not have, with why when the last stop's
    /// values are missing.
    fn without(&self, error: &str) -> String {
        self.seen.as_ref().map_or(error.to_string(), |seen| seen.without(error.to_string()))
    }

    /// The bindings of the selected frame, or why there are none.
    fn frame(&self) -> Result<&Value, String> {
        let (task, frame) = self.selected;
        let task = self.task(task).ok_or("the program runs: a breakpoint, or `pause`, shows it")?;
        observe::frame_of_task(task, frame).ok_or_else(|| self.without("this frame has no bindings"))
    }

    fn answer(&mut self, word: &str, rest: &str) -> Value {
        let result = match word {
            "debug" => Ok(json!({ "debugging": true, "lines": 0 })),
            "sources" | "requests" => reach(&self.name, self.via.as_deref()).and_then(|mut program| program.ask(word)),
            "break" => self.set(rest),
            "delete" => self.delete(rest),
            "continue" => {
                self.seen = None;
                self.waiting = true;
                // A stop nobody has seen yet is the one it goes on to.
                if self.untold.is_none()
                    && let Some(id) = self.held.take()
                    && let Some(point) = self.points.get_mut(&id)
                {
                    let _ = writeln!(point.writer, "go {id}");
                    // And with it a step that never stopped, as one whose task
                    // ended: nobody waits for it any more.
                    self.took = None;
                    self.points.retain(|_, kept| !kept.deleted);
                }
                Ok(json!({ "running": true }))
            }
            "next" => self.stepped("next"),
            "step" => self.stepped("in"),
            "finish" => self.stepped("out"),
            "pause" => self.picture(),
            "select" => self.select(rest),
            "task" => self.select(&format!("{rest} 0")),
            "tasks" => Ok(self.tasks()),
            "stack" => self.stack(rest),
            "locals" => self.frame().map(|frame| json!({ "locals": listed(&frame["bindings"], "") })),
            "children" => self.children(rest),
            "print" => self.print(rest),
            "context" => match self.task(self.selected.0) {
                Some(task) if task["contexts"].is_null() => {
                    Err(match self.seen.as_ref().and_then(|seen| seen.contexts.as_ref()) {
                        Some(why) => format!("the tasks' contexts are not known: {why}"),
                        None => "this task's contexts were not read, as it may have run meanwhile".to_string(),
                    })
                }
                Some(task) => Ok(json!({ "contexts": task["contexts"] })),
                None => Err("the program runs: a breakpoint, or `pause`, shows it".to_string()),
            },
            "snapshot" => self.snapshot(),
            "files" => Ok(json!({ "files": [] })),
            "lines" => Ok(json!({ "lines": [] })),
            _ => Err(format!(
                "`{word}` needs a build with probes: here a breakpoint shows where a task stopped, `next` and \
                 `finish` go on line by line, and the task and the rest of the program go on with `continue`"
            )),
        };
        result.unwrap_or_else(|error| json!({ "error": error }))
    }

    /// `break <file>:<line> [if <condition>] [log <message>]`.
    fn set(&mut self, rest: &str) -> Result<Value, String> {
        let (rest, text) = rest.split_once(" log ").map_or((rest, None), |(rest, text)| (rest, Some(text.to_string())));
        let (rest, hits) = rest.split_once(" hits ").unwrap_or((rest, ""));
        let (place, condition) = rest.split_once(" if ").unwrap_or((rest, ""));
        let (place, request) = place.split_once(" request ").unwrap_or((place, ""));
        let Some((_, line)) = place.rsplit_once(':').filter(|(file, _)| !file.contains(' ')) else {
            return Err("a build without probes stops at a line: `break <file>:<line>`".into());
        };
        let mut program = reach(&self.name, self.via.as_deref())?;
        let stops = match text {
            Some(_) => "\t".to_string(),
            None => format!("-\t{HOLD}"),
        };
        let answer = program.ask(&format!("logpoint {ALWAYS} {place}\t{condition}\t{stops}\t{request}\t{hits}"))?;
        if let Some(error) = answer["error"].as_str() {
            return Err(error.to_string());
        }
        let id = answer["logpoint"].as_u64().unwrap_or(0);
        let Program { writer, reader, .. } = program;
        let _ = reader.get_ref().set_read_timeout(None);
        let said = self.said.clone();
        std::thread::spawn(move || {
            let values = reader.lines().map_while(|line| serde_json::from_str::<Value>(&line.ok()?).ok());
            for value in values {
                if said.send(Said::Reached(value)).is_err() {
                    return;
                }
            }
            let _ = said.send(Said::Cut(id));
        });
        self.points.insert(id, Point { writer, text, deleted: false });
        let line = line.parse::<u64>().unwrap_or(0);
        Ok(json!({ "breakpoint": { "id": id, "at": place, "line": line } }))
    }

    fn delete(&mut self, rest: &str) -> Result<Value, String> {
        let id = rest.parse::<u64>().map_err(|_| "delete takes a breakpoint's number")?;
        // A task that stands stays until it is told to go on: changing the
        // breakpoints of a file deletes them all.
        let stepping = self.stepping.as_ref().is_some_and(|(stepping, _)| *stepping == id);
        if self.held == Some(id) || stepping || self.took == Some(id) {
            self.points.get_mut(&id).ok_or(format!("no breakpoint {id}"))?.deleted = true;
        } else {
            self.points.remove(&id).ok_or(format!("no breakpoint {id}"))?;
        }
        Ok(json!({ "deleted": id }))
    }

    /// The task that stands goes on: to a line of its function or of those
    /// that called it, of those alone, or of any of the program's.
    fn stepped(&mut self, how: &str) -> Result<Value, String> {
        let id = self.held.ok_or("no task stands here: `step` goes on from a breakpoint")?;
        let point = self.points.get_mut(&id).ok_or("its breakpoint is gone")?;
        // As `serve` tells of it next.
        let ended = if self.via.is_some() { observe::LOST } else { "the program ended" };
        writeln!(point.writer, "step {id} {how}").map_err(|_| ended)?;
        self.held = None;
        self.stepping = Some((id, self.seen.take()));
        self.waiting = true;
        Ok(json!({ "running": true }))
    }

    /// `pause` does not stop a build without probes: what it shows is a
    /// picture of it.
    fn picture(&mut self) -> Result<Value, String> {
        let mut program = reach(&self.name, self.via.as_deref())?;
        let _ = program.reader.get_ref().set_read_timeout(Some(Duration::from_secs(60)));
        let seen = observe::seen_tasks(program.ask("dump")?);
        let first = seen.tasks.iter().find(|task| task["at"].is_string()).or(seen.tasks.first());
        self.selected = (first.and_then(|task| task["id"].as_u64()).unwrap_or(1), 0);
        self.seen = Some(seen);
        self.tell(&json!({ "logged": "a picture of the program as it was: it goes on" }));
        Ok(json!({ "pausing": true }))
    }

    /// `select <task> <frame>`, or a frame of the task selected.
    fn select(&mut self, rest: &str) -> Result<Value, String> {
        let numbers: Vec<u64> = rest.split_whitespace().filter_map(|word| word.parse().ok()).collect();
        self.selected = match numbers[..] {
            [task, frame] => (task, frame as usize),
            [frame] => (self.selected.0, frame as usize),
            _ => return Err("select takes a task and a frame".into()),
        };
        Ok(json!({ "selected": { "task": self.selected.0, "frame": self.selected.1 } }))
    }

    fn tasks(&self) -> Value {
        let held = self.held.map(|_| self.selected.0);
        let mut tasks: Vec<Value> = self
            .seen
            .iter()
            .flat_map(|seen| &seen.tasks)
            .map(|task| {
                let why = if task["id"].as_u64() == held { json!("breakpoint") } else { task["state"].clone() };
                json!({ "task": task["id"], "at": task["at"], "why": why, "request": task["request"] })
            })
            .collect();
        // The one stopped first, as the debugger's tools look for it.
        tasks.sort_by_key(|task| task["why"] != "breakpoint");
        json!({ "tasks": tasks })
    }

    fn stack(&self, rest: &str) -> Result<Value, String> {
        let id = rest.parse().unwrap_or(self.selected.0);
        let task = self.task(id).ok_or(format!("task {id} is not stopped"))?;
        Ok(json!({ "stack": task["stack"], "spawned": task["spawned"] }))
    }

    /// `children <path> [<start> <count>]`.
    fn children(&self, rest: &str) -> Result<Value, String> {
        let mut words = rest.split_whitespace();
        let path = words.next().unwrap_or_default();
        let value = observe::dumped_value(self.frame()?, path)
            .ok_or_else(|| self.without(&format!("nothing is called `{path}` here")))?;
        let start = words.next().and_then(|word| word.parse().ok()).unwrap_or(0);
        let count = words.next().and_then(|word| word.parse().ok()).unwrap_or(usize::MAX);
        let parts = value["parts"].as_array().map_or(&[][..], Vec::as_slice);
        let page = &parts[parts.len().min(start)..parts.len().min(start.saturating_add(count))];
        Ok(json!({ "children": listed(&json!(page), path) }))
    }

    fn print(&self, path: &str) -> Result<Value, String> {
        let value = observe::dumped_value(self.frame()?, path).ok_or_else(|| {
            self.without(&format!("the stop has no `{path}` here: it holds the bindings and their parts"))
        })?;
        let mut shown = listed(&json!([value]), "").remove(0);
        shown["name"] = json!(path);
        shown["path"] = json!(path);
        Ok(shown)
    }

    fn snapshot(&self) -> Result<Value, String> {
        let (id, _) = self.selected;
        let task = self.task(id).ok_or("the program runs: a breakpoint, or `pause`, shows it")?;
        let frames: Vec<Value> = (0..task["stack"].as_array().map_or(0, Vec::len))
            .map(|index| {
                let bindings = observe::frame_of_task(task, index).map_or(json!([]), |frame| frame["bindings"].clone());
                json!({ "at": task["stack"][index], "locals": listed(&bindings, "") })
            })
            .collect();
        let tasks = self.tasks()["tasks"].clone();
        let why = if self.held.is_some() { "breakpoint" } else { "pause" };
        let mut answer =
            json!({ "task": id, "why": why, "frames": frames, "spawned": task["spawned"], "tasks": tasks });
        if let Some(missing) = self.seen.as_ref().and_then(|seen| seen.missing.as_ref()) {
            answer["missing"] = json!(missing);
        }
        Ok(json!({ "snapshot": answer }))
    }
}

/// Bindings or parts as the debugger gives them, with the path of each under
/// `path`.
fn listed(values: &Value, path: &str) -> Vec<Value> {
    let values = values.as_array().map_or(&[][..], Vec::as_slice);
    let shown = |value: &Value| {
        let name = value["name"].as_str().unwrap_or_default();
        let parts = value["parts"].as_array().map_or(0, Vec::len);
        let indexed = value["parts"][0]["name"].as_str().is_some_and(|name| name.starts_with('['));
        json!({
            "name": name, "path": format!("{path}{name}"), "value": value["value"], "type": value["type"],
            "children": parts, "indexed": indexed,
        })
    };
    values.iter().map(shown).collect()
}

#[cfg(test)]
mod tests {
    use super::{Point, Said, Seen, Standing, observe};
    use serde_json::{Value, json};
    use std::collections::HashMap;
    use std::io::Read;
    use std::os::unix::net::UnixStream;

    /// What came on a socket so far, which nothing else writes meanwhile.
    fn read(socket: &mut UnixStream) -> String {
        socket.set_nonblocking(true).unwrap();
        let mut said = String::new();
        let _ = socket.read_to_string(&mut said);
        said
    }

    /// One that debugs a program whose breakpoint 1 has task 3 stopped, with
    /// what it tells and what it asks of the breakpoint.
    fn stopped_at_one() -> (Standing, UnixStream, UnixStream) {
        let (out, told) = UnixStream::pair().unwrap();
        let (writer, asked) = UnixStream::pair().unwrap();
        let watching = Point { writer: UnixStream::pair().unwrap().0, text: None, deleted: false };
        let (said, _) = std::sync::mpsc::channel::<Said>();
        let mut standing = Standing {
            name: String::new(),
            via: None,
            out,
            said,
            points: HashMap::from([(1, Point { writer, text: None, deleted: false })]),
            _watching: watching,
            held: None,
            stands: 0,
            stepping: None,
            took: None,
            seen: None,
            selected: (0, 0),
            waiting: true,
            untold: None,
        };
        standing.reached(json!({ "hit": 1, "task": 3, "whole": {} }));
        // As the dump of a program shows them.
        let task = |id: u64, at: &str| json!({ "id": id, "at": at, "stack": [at] });
        let tasks = vec![task(3, "a.to:7 in f"), task(9, "a.to:2 in g")];
        standing.seen = Some(Seen { tasks, ..Seen::default() });
        (standing, told, asked)
    }

    /// A step the program refuses leaves the task where it stood, whatever
    /// was looked at meanwhile, and says so: another step goes, as does
    /// `continue`.
    #[test]
    fn a_refused_step_leaves_the_task_to_step_or_go_on() {
        let (mut standing, mut told, mut asked) = stopped_at_one();
        for how in ["next", "step", "finish"] {
            read(&mut told);
            standing.answer("select", "9 0");
            assert_eq!(standing.answer(how, "")["running"], true, "{how}");
            standing.reached(json!({ "error": "try again" }));
            let told: Vec<Value> = read(&mut told).lines().map(|line| serde_json::from_str(line).unwrap()).collect();
            assert_eq!(told[0]["logged"], "the step did not go: try again", "{how}");
            assert_eq!((&told[1]["stopped"]["task"], &told[1]["stopped"]["at"]), (&json!(3), &json!("a.to:7 in f")));
        }
        assert_eq!(standing.answer("continue", "")["running"], true);
        assert_eq!(read(&mut asked), "step 1 next\nstep 1 in\nstep 1 out\ngo 1\n");
    }

    /// A step where the breakpoint's connection closed says what ended, and not what
    /// the system says of the write.
    #[test]
    fn a_step_that_finds_the_connection_closed_says_why() {
        for (via, why) in [(Some("false"), "the program's connection ended"), (None, "the program ended")] {
            let (mut standing, _told, _asked) = stopped_at_one();
            standing.via = via.map(String::from);
            observe::close(&standing.points[&1].writer);
            assert_eq!(standing.answer("next", ""), json!({ "error": why }));
        }
    }

    /// Contexts that a stop does not have are not told as none: those of one
    /// task that may have run, or of every task, with why.
    #[test]
    fn a_stop_without_contexts_says_why() {
        let (mut standing, _told, _asked) = stopped_at_one();
        assert_eq!(
            standing.answer("context", ""),
            json!({ "error": "this task's contexts were not read, as it may have run meanwhile" })
        );
        let task = json!({ "id": 3, "stack": [], "locks": [] });
        standing.seen = Some(observe::seen_tasks(json!({ "tasks": [task], "contexts_missing": "why", "frames": {} })));
        assert_eq!(standing.answer("context", ""), json!({ "error": "the tasks' contexts are not known: why" }));
    }

    /// A stop whose values could not be read says so where they are asked for.
    #[test]
    fn a_frame_with_no_bindings_says_why() {
        let (mut standing, _told, _asked) = stopped_at_one();
        let mut said = |word: &str| standing.answer(word, "order")["error"].as_str().unwrap().to_string();
        assert_eq!(said("locals"), "this frame has no bindings");
        let whole = json!({ "tasks": [{ "id": 3, "stack": ["0x1"] }], "values_cut": "the copy had not ended",
            "frames": { "0x1": { "function": "f", "file": "a.to", "line": 7 } } });
        standing.waiting = true;
        standing.reached(json!({ "hit": 1, "task": 3, "whole": whole }));
        let mut said = |word: &str| standing.answer(word, "order")["error"].as_str().unwrap().to_string();
        for word in ["locals", "print", "children"] {
            assert_eq!(said(word), "this frame has no bindings; no values: the copy had not ended", "{word}");
        }
        assert_eq!(standing.answer("snapshot", "")["snapshot"]["missing"], "no values: the copy had not ended");
    }

    /// One refused because the task's time had ended brings nothing back:
    /// it went on.
    #[test]
    fn a_step_too_late_leaves_nothing_standing() {
        let (mut standing, mut told, mut asked) = stopped_at_one();
        standing.answer("next", "");
        read(&mut told);
        standing.reached(json!({ "went": 1 }));
        standing.reached(json!({ "error": "no task stands" }));
        assert_eq!(read(&mut told), "{\"logged\":\"the step did not go: no task stands\"}\n");
        assert!(standing.answer("next", "")["error"].is_string());
        assert_eq!(read(&mut asked), "step 1 next\n");
    }

    /// Its breakpoint deleted while the step is on its way goes once the task
    /// does, as when the task stands.
    #[test]
    fn a_breakpoint_deleted_under_a_step_stays_until_its_task_goes() {
        let (mut standing, _told, mut asked) = stopped_at_one();
        standing.answer("next", "");
        assert_eq!(standing.answer("delete", "1")["deleted"], 1);
        standing.reached(json!({ "error": "try again" }));
        standing.answer("continue", "");
        assert_eq!(read(&mut asked), "step 1 next\ngo 1\n");
        assert!(standing.points.is_empty());
    }

    /// Nor does one deleted once the program took the step close the
    /// connection that the step's stop comes on.
    #[test]
    fn a_breakpoint_deleted_under_a_step_that_went_stays_until_its_stop() {
        let (mut standing, mut told, mut asked) = stopped_at_one();
        standing.answer("next", "");
        standing.reached(json!({ "went": 1 }));
        assert_eq!(standing.answer("delete", "1")["deleted"], 1);
        // Another task at the line is no stop of it any more.
        standing.reached(json!({ "hit": 1, "task": 9, "whole": {} }));
        read(&mut told);
        standing.reached(json!({ "hit": 1, "task": 3, "step": true, "whole": {} }));
        let stop: Value = serde_json::from_str(read(&mut told).trim()).unwrap();
        assert_eq!((&stop["stopped"]["why"], &stop["stopped"]["task"]), (&json!("step"), &json!(3)));
        standing.answer("continue", "");
        assert_eq!(read(&mut asked), "step 1 next\ngo 1\ngo 1\n");
        assert!(standing.points.is_empty());
    }

    /// A `pause` whose picture of the program fails says why, and tells of no
    /// stop: the program runs.
    #[test]
    fn a_pause_that_fails_tells_no_stop() {
        let (mut standing, mut told, _asked) = stopped_at_one();
        read(&mut told);
        let (says, heard) = std::sync::mpsc::channel();
        says.send(Said::Asked("pause".into())).unwrap();
        says.send(Said::Left).unwrap();
        standing.name = "no-such-program".into();
        standing.serve(heard);
        let told: Vec<Value> = read(&mut told).lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        assert!(told.len() == 1 && told[0]["error"].is_string(), "{told:?}");
    }
}
