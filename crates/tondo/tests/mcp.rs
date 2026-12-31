//! `tondo mcp` (toolchain 7.9) as an agent uses it: JSON-RPC a line, over
//! standard input and output, in both eras of the protocol.

mod common;

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};

struct Agent {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    next: u64,
}

impl Agent {
    fn start(dir: &Path) -> Agent {
        Agent::start_with(dir, &[])
    }

    /// With these variables, as a machine set up otherwise.
    fn start_with(dir: &Path, variables: &[(&str, &Path)]) -> Agent {
        let mut child = common::command(env!("CARGO_BIN_EXE_tondo"))
            .arg("mcp")
            .current_dir(dir)
            .envs(variables.iter().map(|(name, value)| (*name, *value)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        Agent { child, input, output, next: 0 }
    }

    /// The whole response to a request.
    fn send(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let message = json!({ "jsonrpc": "2.0", "id": self.next, "method": method, "params": params });
        writeln!(self.input, "{message}").unwrap();
        self.input.flush().unwrap();
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["id"], self.next);
        response
    }

    /// A modern request's result.
    fn request(&mut self, method: &str, mut params: Value) -> Value {
        params["_meta"] = json!({ "io.modelcontextprotocol/protocolVersion": "2026-07-28" });
        let response = self.send(method, params);
        assert_eq!(response["result"]["resultType"], "complete", "{response}");
        response["result"].clone()
    }

    /// A tool's structured result and its text.
    fn call(&mut self, tool: &str, arguments: Value) -> (Value, String) {
        let result = self.request("tools/call", json!({ "name": tool, "arguments": arguments }));
        assert_eq!(result["isError"], false, "{tool}: {result}");
        (result["structuredContent"].clone(), result["content"][0]["text"].as_str().unwrap().to_string())
    }

    fn stop(mut self) {
        drop(self.input);
        assert!(self.child.wait().unwrap().success());
    }
}

fn project(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (path, text) in files {
        let path = dir.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    dir.canonicalize().unwrap()
}

#[test]
fn fmt_directories_through_both_tools() {
    let dir = project("mcp_fmt_directories", &[("src/nested/one.to", "fn one(){}\n")]);
    let mut agent = Agent::start(&dir);
    let (direct, _) = agent.call("format", json!({"files": ["src"]}));
    assert_eq!(direct["report"]["files"], json!([]));
    let (checked, _) = agent.call("format", json!({"files": ["src"], "check": true, "recursive": true}));
    assert_eq!(checked["exit_code"], 1);
    assert_eq!(checked["report"]["files"], json!([{"file": "src/nested/one.to", "changed": true}]));
    let (formatted, _) = agent.call("format", json!({"files": ["src"], "recursive": true}));
    assert_eq!(formatted["report"]["files"], checked["report"]["files"]);
    let (_, compact) = agent.call("compact", json!({"file": "src", "recursive": true}));
    assert_eq!(compact, "fn one(){}\n");
    assert_eq!(std::fs::read_to_string(dir.join("src/nested/one.to")).unwrap(), "fn one() {}\n");
    agent.stop();
}

#[test]
fn both_eras_of_the_protocol() {
    let dir = project("mcp_eras", &[]);
    let mut agent = Agent::start(&dir);

    // Modern: no handshake; each request names its version.
    let discovered = agent.request("server/discover", json!({}));
    assert_eq!(discovered["supportedVersions"][0], "2026-07-28");
    assert_eq!(discovered["_meta"]["io.modelcontextprotocol/serverInfo"]["name"], "tondo");
    let tools = agent.request("tools/list", json!({}));
    assert!(tools["ttlMs"].as_u64().is_some() && tools["cacheScope"] == "public");
    let names: Vec<&str> = tools["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    for name in ["check", "fix", "run", "test", "rename", "counters", "dump_read", "debug_start", "debug"] {
        assert!(names.contains(&name), "{name}");
    }
    let unsupported =
        agent.send("tools/list", json!({ "_meta": { "io.modelcontextprotocol/protocolVersion": "1900-01-01" } }));
    assert_eq!(unsupported["error"]["code"], -32022);
    assert_eq!(unsupported["error"]["data"]["requested"], "1900-01-01");
    let skill = agent.request("resources/read", json!({ "uri": "tondo://skill" }));
    assert!(skill["contents"][0]["text"].as_str().unwrap().starts_with("---\nname: tondo"));

    // Legacy: the handshake, then requests without a version.
    let initialized = agent.send(
        "initialize",
        json!({ "protocolVersion": "2025-06-18", "capabilities": {},
        "clientInfo": { "name": "test", "version": "1" } }),
    );
    assert_eq!(initialized["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(initialized["result"]["serverInfo"]["name"], "tondo");
    assert_eq!(agent.send("ping", json!({}))["result"], json!({}));
    let guide = agent.send("tools/call", json!({ "name": "guide", "arguments": { "list": true } }));
    assert!(guide["result"]["content"][0]["text"].as_str().unwrap().contains("pitfalls"));
    assert!(guide["result"].get("resultType").is_none());
    let missing = agent.send("resources/read", json!({ "uri": "tondo://nothing" }));
    assert_eq!(missing["error"]["code"], -32002);
    agent.stop();
}

/// The prompt `runbook` gives a person every runbook of the guide, the one
/// asked for with the case, or the list to choose from.
#[test]
fn a_prompt_gives_the_runbooks() {
    let dir = project("mcp_prompts", &[]);
    let mut agent = Agent::start(&dir);
    let discovered = agent.request("server/discover", json!({}));
    assert!(discovered["capabilities"]["prompts"].is_object(), "{discovered}");
    let prompts = agent.request("prompts/list", json!({}));
    assert_eq!(prompts["prompts"].as_array().unwrap().len(), 1, "{prompts}");
    let runbook = &prompts["prompts"][0];
    assert_eq!(runbook["name"], "runbook");
    let topic = runbook["arguments"][0]["description"].as_str().unwrap();
    let runbooks: Vec<&str> =
        tondo::guide::TOPICS.iter().filter_map(|(topic, _)| topic.strip_prefix("runbook-")).collect();
    assert!(runbooks.len() >= 20, "{runbooks:?}");
    for name in &runbooks {
        assert!(topic.contains(&format!(" {name},")) || topic.contains(&format!(" {name}.")), "{name}: {topic}");
        let got = agent.request("prompts/get", json!({ "name": "runbook", "arguments": { "topic": name } }));
        let text = got["messages"][0]["content"]["text"].as_str().unwrap();
        assert!(text.ends_with(tondo::guide::topic(&format!("runbook-{name}")).unwrap()), "{name}");
    }
    let arguments = json!({ "topic": "hang", "case": "process 4123 stopped answering" });
    let got = agent.request("prompts/get", json!({ "name": "runbook", "arguments": arguments }));
    let text = got["messages"][0]["content"]["text"].as_str().unwrap();
    assert!(text.starts_with("Follow this runbook") && text.contains("The case: process 4123 stopped answering"));
    // Without a topic, the list to choose from.
    let got = agent.request("prompts/get", json!({ "name": "runbook", "arguments": { "case": "it is slow" } }));
    let text = got["messages"][0]["content"]["text"].as_str().unwrap();
    assert!(text.contains("The case: it is slow") && text.contains("| `runbook-crash` |"), "{text}");
    let wrong = agent.send("prompts/get", json!({ "name": "runbook", "arguments": { "topic": "crahs" } }));
    assert!(wrong["error"]["message"].as_str().unwrap().contains("the runbooks are crash, "), "{wrong}");
    // The topics that start with what the person wrote.
    let completed = agent.request(
        "completion/complete",
        json!({ "ref": { "type": "ref/prompt", "name": "runbook" }, "argument": { "name": "topic", "value": "cr" } }),
    );
    assert_eq!(completed["completion"]["values"], json!(["crash"]), "{completed}");
    agent.stop();
}

const BROKEN: &str = "import std.console

fn greet(name: String): String {
    return \"hello {name}\"
}

fn main() {
    let ready = true && true;
    console.println(greet(\"ada\"))
}
";

#[test]
fn checks_fixes_and_navigates() {
    let dir = project("mcp_code", &[("main.to", BROKEN)]);
    let mut agent = Agent::start(&dir);
    let (checked, text) = agent.call("check", json!({ "path": "main.to" }));
    assert_eq!(checked["compiles"], false);
    let diagnostics = checked["diagnostics"].as_array().unwrap();
    assert_eq!(
        diagnostics[0]["at"],
        json!({ "file": "main.to", "line": 8, "column": 22, "end_line": 8, "end_column": 24 })
    );
    assert_eq!(diagnostics[0]["fixes"][0]["safe"], true);
    assert!(text.contains("write `and` (safe)"), "{text}");

    let (fixed, _) = agent.call("fix", json!({ "path": "main.to" }));
    assert_eq!(fixed["applied"].as_array().unwrap().len(), 2);
    assert_eq!(fixed["compiles"], true, "{fixed}");
    let source = std::fs::read_to_string(dir.join("main.to")).unwrap();
    assert!(source.contains("let ready = true and true\n"), "{source}");

    let at = json!({ "file": "main.to", "line": 9, "column": 21 });
    let (definition, _) = agent.call("definition", at.clone());
    assert_eq!(definition["places"][0]["line"], 3);
    assert_eq!(definition["places"][0]["column"], 4);
    let (references, _) = agent.call("references", at.clone());
    assert_eq!(references["places"].as_array().unwrap().len(), 2);
    let (hover, _) = agent.call("hover", at.clone());
    assert!(hover["text"].as_str().unwrap().contains("fn greet(name: String): String"));
    let mut renamed = at;
    renamed["new_name"] = json!("welcome");
    agent.call("rename", renamed);
    let source = std::fs::read_to_string(dir.join("main.to")).unwrap();
    assert!(source.contains("fn welcome(") && source.contains("console.println(welcome(\"ada\"))"), "{source}");
    let (symbols, _) = agent.call("symbols", json!({ "file": "main.to" }));
    assert_eq!(symbols["symbols"][0]["name"], "welcome");
    // With a query, the project's alone.
    let (symbols, _) = agent.call("symbols", json!({ "file": "main.to", "query": "wel" }));
    let names: Vec<&Value> = symbols["symbols"].as_array().unwrap().iter().map(|s| &s["name"]).collect();
    assert_eq!(names, [&json!("welcome")], "{symbols}");
    // Who calls it, and what a code means.
    let (calls, text) = agent.call("calls", json!({ "file": "main.to", "line": 3, "column": 4 }));
    assert_eq!(calls["calls"][0]["function"], "main", "{text}");
    let (explained, text) = agent.call("explain", json!({ "code": "E1001" }));
    assert_eq!(explained["name"], "unknown-name");
    assert!(text.starts_with("E1001 unknown-name (error)"), "{text}");

    // A project made, and a dependency added to it and taken out.
    let (made, _) = agent.call("new_project", json!({ "path": "made" }));
    assert_eq!(made["name"], "made");
    std::fs::create_dir_all(dir.join("lib")).unwrap();
    agent.call("new_project", json!({ "path": "lib", "init": true }));
    let (added, _) = agent.call("add_dependency", json!({ "alias": "lib", "path": "../lib", "project": "made" }));
    assert_eq!(added["report"]["format"], "tondo-add-0.1/1", "{added}");
    assert!(std::fs::read_to_string(dir.join("made/tondo.toml")).unwrap().contains("lib = { path = \"../lib\" }"));
    agent.call("remove_dependency", json!({ "alias": "lib", "project": "made" }));
    assert!(!std::fs::read_to_string(dir.join("made/tondo.toml")).unwrap().contains("lib ="));
    agent.stop();
}

const ECHO: &str = "import std.console

fn twice(n: Int): Int {
    return n * 2
}

fn main() {
    let line = console.readLine() ?? \"\"
    console.println(\"{line} {twice(21)}\")
}
";

const TESTS: &str = "test doubles {
    assert(twice(2) == 4)
}

test fails {
    assert(twice(2) == 5, \"wrong\")
}
";

/// The time `run` gives a program counts from when it is built: a build
/// longer than it, as a cold one of a large project is, does not end the
/// program.
#[test]
fn a_run_times_the_program_and_not_its_build() {
    if !cfg!(unix) {
        return;
    }
    // Text of its own, so that no build of it is in the cache.
    let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let program = format!("import std.console\n\nfn main() {{\n    console.println(\"built {nonce}\")\n}}\n");
    let dir = project("mcp_run_built", &[("built.to", &program)]);
    let linker = "#!/bin/sh\nsleep 2\ncc \"$@\" && echo > \"${0%/*}/linked\"\n";
    common::script(&dir.join("slow-cc"), linker);
    // Time is what is under test: a linker that takes two seconds, longer
    // than the program's time, and gets to its end. The program itself may
    // not in that time, as macOS looks at one just built before it starts.
    let mut agent = Agent::start_with(&dir, &[("TONDO_CC", &dir.join("slow-cc"))]);
    let (ran, _) = agent.call("run", json!({ "path": "built.to", "timeout": 1 }));
    assert!(dir.join("linked").exists(), "{ran}");
    let (ran, _) = agent.call("run", json!({ "path": "built.to" }));
    assert_eq!(ran["stdout"], format!("built {nonce}\n"), "{ran}");
    // A program that runs past it is still ended.
    std::fs::write(dir.join("spins.to"), "fn main() {\n    var n = 0\n    for true {\n        n += 1\n    }\n}\n")
        .unwrap();
    let (ran, _) = agent.call("run", json!({ "path": "spins.to", "timeout": 0.5 }));
    assert_eq!(ran["timed_out"], true, "{ran}");
    agent.stop();
}

#[test]
fn checks_reach_the_test_executable() {
    let tests = "import std.env\n\ntest checked {\n    assert((env.get(\"TONDO_CHECKS\") ?? \"\") == \"1\")\n}\n";
    let dir = project("mcp_checks", &[("src/main.to", "fn main() {}\n"), ("src/main_test.to", tests)]);
    let mut agent = Agent::start_with(&dir, &[("TONDO_CHECKS", Path::new("0"))]);
    let (tested, text) = agent.call("test", json!({ "checks": true }));
    assert_eq!(tested["report"]["summary"]["passed"], 1, "{text}");
    agent.stop();
}

#[test]
fn runs_tests_and_debugs() {
    let dir = project("mcp_run", &[("src/main.to", ECHO), ("src/main_test.to", TESTS)]);
    let mut agent = Agent::start(&dir);
    let (ran, _) = agent.call("run", json!({ "stdin": "read\n" }));
    assert_eq!(ran["stdout"], "read 42\n", "{ran}");
    assert_eq!(ran["exit_code"], 0);
    // A failure is data, and the text a person reads.
    let panics = "panic(\"the index is corrupt\", code: \"cache.corrupt\", data: [\"entries\": 12])\n";
    std::fs::create_dir_all(dir.join("scripts")).unwrap();
    std::fs::write(dir.join("scripts/corrupt.to"), panics).unwrap();
    let (ran, text) = agent.call("run", json!({ "path": "scripts/corrupt.to" }));
    assert_eq!(
        (&ran["panic"]["code"], &ran["panic"]["data"]["entries"]),
        (&json!("cache.corrupt"), &json!(12)),
        "{ran}"
    );
    assert!(text.contains("panic[cache.corrupt]: the index is corrupt\n  entries: 12\n --> "), "{text}");

    let (tested, text) = agent.call("test", json!({ "coverage": true }));
    assert_eq!(tested["coverage"]["format"], "tondo-coverage-0.1/1", "{tested}");
    assert!(text.contains("coverage:\n  src/main.to"), "{text}");
    assert_eq!(tested["report"]["summary"]["passed"], 1);
    assert_eq!(tested["report"]["summary"]["failed"], 1);
    assert!(text.contains("assertion-failed: wrong"), "{text}");

    // What the program is made of, and a build, as data.
    let (graph, text) = agent.call("graph", json!({ "path": "src/main.to" }));
    assert_eq!(graph["modules"][0]["imports"][0]["module"], "std.console", "{graph}");
    assert!(text.contains("  -> std.console\n"), "{text}");
    let (built, _) = agent.call("build", json!({ "output": "built" }));
    assert_eq!(
        (&built["report"]["format"], &built["report"]["output"]),
        (&"tondo-build-0.1/1".into(), &"built".into())
    );
    assert!(dir.join("built").is_file());

    let (started, _) = agent.call("debug_start", json!({ "target": "." }));
    let session = started["session"].clone();
    assert_eq!(started["said"].as_array().unwrap().last().unwrap()["stopped"]["why"], "start");
    let debug =
        |agent: &mut Agent, command: &str| agent.call("debug", json!({ "session": session, "command": command })).0;
    assert!(debug(&mut agent, "break src/main.to:4")["said"][0]["breakpoint"].is_object());
    let stopped = debug(&mut agent, "continue");
    assert_eq!(stopped["said"][1]["stopped"]["at"], "src/main.to:4 in twice");
    let locals = debug(&mut agent, "locals");
    assert_eq!(locals["said"][0]["locals"][0], json!({ "name": "n", "type": "Int", "value": "21", "children": 0 }));
    assert_eq!(debug(&mut agent, "context")["said"][0]["contexts"], json!([]));
    debug(&mut agent, "delete 1");
    let ended = debug(&mut agent, "continue");
    assert_eq!(ended["ended"], true);
    assert_eq!(ended["output"], " 42\n");

    // A benchmark, measured.
    let bench = "import std.testing\n\ntest doubling {\n    testing.bench(\"twice\", () { twice(21) })\n}\n";
    std::fs::write(dir.join("src/bench_test.to"), bench).unwrap();
    let (measured, text) = agent.call("test", json!({ "bench": true, "bench_time": 0.1 }));
    let benchmark = &measured["report"]["tests"][0]["attempts"][0]["benchmarks"][0];
    assert_eq!(benchmark["name"], "twice", "{measured}");
    assert!(benchmark["ns_per_op"]["median"].as_f64().unwrap() > 0.0, "{benchmark}");
    assert!(text.contains("  twice "), "{text}");

    // A search for an input that fails, kept and reduced (testing 10.6),
    // which takes the value from the project's code, not by chance.
    std::fs::write(dir.join("src/codes.to"), "fn accepts(code: Int): Bool {\n    code != 4242\n}\n").unwrap();
    let fuzz = "import std.testing\n\ntest parsesCodes {\n    testing.fuzz(\"code\", [1], (n: Int) {\n        assert(accepts(n))\n    })\n}\n";
    std::fs::write(dir.join("src/fuzz_test.to"), fuzz).unwrap();
    let (searched, text) = agent.call("test", json!({ "fuzz": 300 }));
    let call = &searched["report"]["tests"][0]["attempts"][0]["fuzz"][0];
    assert_eq!(call["input"]["json"], "4242", "{searched}");
    assert!(call["input"]["file"].as_str().unwrap().starts_with("fuzz/unit/mcp_run/parsesCodes/code/"), "{call}");
    assert!(text.contains("reproduce: tondo test --exact mcp_run::unit::mcp_run::parsesCodes"), "{text}");
    agent.stop();
}

const SHOP: &str = "import std.sync

pub enum Event {
    Pay
    Ship
}

pub type Order = {
    paid: Bool
    shipped: Bool
}

pub fn apply(order: Order, event: Event): Order ! String {
    match event {
        Event.Pay => order with { paid: true }
        Event.Ship if order.paid => order with { shipped: true }
        Event.Ship => fail \"not paid\"
    }
}

pub fn add(count: sync.Mutex[Int]) {
    let now = count.get()
    count.set(now + 1)
}

fn main() {}
";

const SHOP_TESTS: &str = "import std.sync

test pays {
    assert(apply(Order { paid: false, shipped: false }, Event.Pay).isOk())
}

test adds {
    let count = sync.Mutex(0)
    let a = spawn add(count)
    let b = spawn add(count)
    a.wait()
    b.wait()
    assert(count.get() == 2)
}
";

/// A test run says what it did not try: tests of tasks in one order, and a
/// state machine with no test of it in every state; `schedules` and the
/// tool `model` try them.
#[test]
fn a_test_run_says_what_it_did_not_try() {
    let dir = project("mcp_untried", &[("src/main.to", SHOP), ("src/main_test.to", SHOP_TESTS)]);
    let mut agent = Agent::start(&dir);
    let (tested, _) = agent.call("test", json!({ "filter": "pays" }));
    assert_eq!(tested["report"]["machines"][0]["name"], "apply", "{tested}");
    assert!(tested["next"].as_str().unwrap().contains("the tool `model`"), "{tested}");
    // One run of the tasks may pass; every order finds the lost update.
    let (tested, _) = agent.call("test", json!({}));
    if tested["report"]["summary"]["failed"] == 0 {
        assert!(tested["next"].as_str().unwrap().contains("schedules"), "{tested}");
    }
    let (ordered, text) = agent.call("test", json!({ "schedules": "all" }));
    assert_eq!(ordered["report"]["summary"]["failed"], 1, "{ordered}");
    assert!(text.contains("that write is lost"), "{text}");
    // Once `model` wrote its test, nothing is left untried.
    let (modeled, _) = agent.call("model", json!({ "function": "apply" }));
    assert_eq!(modeled["report"]["written"], true, "{modeled}");
    let (tested, _) = agent.call("test", json!({ "filter": "pays" }));
    assert_eq!(tested["report"]["machines"], json!([]), "{tested}");
    assert!(tested["next"].is_null(), "{tested}");
    agent.stop();
}

/// A server runs for days: what cleans the temporary directory meanwhile takes what it
/// has there, and the next call makes it again.
#[test]
fn a_server_goes_on_where_the_temporary_directory_was_cleaned() {
    let dir = project("mcp_cleaned", &[("src/main.to", SHOP), ("src/main_test.to", SHOP_TESTS)]);
    let temporary = dir.join("temporary");
    std::fs::create_dir(&temporary).unwrap();
    let mut agent = Agent::start_with(&dir, &[("TMPDIR", &temporary)]);
    let works = || {
        let there = std::fs::read_dir(&temporary).unwrap().map(|entry| entry.unwrap());
        let works = there.filter(|entry| entry.file_name().to_string_lossy().starts_with("tondo-work-"));
        works.map(|entry| entry.path()).collect::<Vec<_>>()
    };
    for _ in 0..2 {
        let (tested, text) = agent.call("test", json!({ "filter": "pays" }));
        assert!(tested["report"]["summary"].is_object(), "{text}");
        let works = works();
        assert_eq!(works.len(), 1, "{works:?}");
        std::fs::remove_dir_all(&works[0]).unwrap();
    }
    agent.stop();
}

const PROFILED: &str = "import std.console

fn fib(n: Int): Int {
    if n < 2 {
        return n
    }
    fib(n - 1) + fib(n - 2)
}

fn main() {
    console.println(\"{fib(38)}\")
}
";

const PROFILED_TESTS: &str = "import std.testing

test slow {
    assert(fib(35) == 9227465)
}

test joining {
    testing.bench(\"join\", () { \"{[1, 2, 3]}\" })
}
";

/// An agent finds where the time goes: in the program, in a test, and in
/// what a benchmark measures.
#[test]
fn compares_two_recordings() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let program = "import std.env\nimport std.console\n\nfn main() {\n    let told = env.args()\n    if told.length() > 1 {\n        console.println(\"many\")\n    }\n    console.println(\"done\")\n}\n";
    let dir = project("mcp_compare", &[("src/main.to", program)]);
    let mut agent = Agent::start(&dir);
    agent.call("run", json!({ "record": "one", "args": ["a"] }));
    agent.call("run", json!({ "record": "two", "args": ["a", "b"] }));
    let (found, text) = agent.call("debug_compare", json!({ "first": "one", "second": "two" }));
    assert_eq!(found["parted"], true, "{found}");
    assert_eq!(found["second"]["at"], "src/main.to:7 in main", "{found}");
    assert_eq!(found["origins"][0]["at"], "src/main.to:5 in main", "{found}");
    assert!(text.contains("the runs part in task 1, after src/main.to:6 in main"), "{text}");
    agent.stop();
}

/// A program that writes before it is profiled for its tasks: the tool
/// reads the profile's line of JSON after what the program wrote, and says
/// whether the program stood still for its tasks to be seen.
#[test]
fn profiles_the_tasks_of_a_program_that_writes() {
    let program = "import std.console
import std.time

fn main() {
    console.println(\"started\")
    time.sleep(time.seconds(2))
}
";
    let dir = project("mcp_profile_writes", &[("tondo.toml", "[package]\nname = \"app\"\n"), ("src/main.to", program)]);
    let mut agent = Agent::start(&dir);
    let (profiled, _) = agent.call("profile", json!({ "kind": "tasks", "duration": 0.5 }));
    assert!(profiled["profiles"][0]["stopped"].is_boolean(), "{profiled}");
    agent.stop();
}

/// An agent is told that a profile is cut, which `tondo profile` says on its
/// error output. The program is this process, which answers the tool as one that
/// lets the trace go.
#[test]
fn tells_that_a_profile_is_cut() {
    use std::os::unix::fs::DirBuilderExt;
    let served = std::env::temp_dir().join(format!("tondo-{}", unsafe { libc::geteuid() }));
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&served).unwrap();
    let socket = served.join(std::process::id().to_string());
    let _ = std::fs::remove_file(&socket);
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming().map_while(Result::ok) {
            let mut asked = BufReader::new(&stream).lines().map_while(Result::ok);
            if asked.next().as_deref() != Some("info") {
                continue;
            }
            let _ = writeln!(&stream, r#"{{"pid":7,"program":"/far","arguments":[]}}"#);
            if asked.next().as_deref() == Some("trace") {
                let _ = writeln!(&stream, r#"{{"tracing":true,"clock":0}}"#);
                let _ = writeln!(&stream, r#"{{"events":[],"samples":[[1,1,[],0,1000000]]}}"#);
            }
        }
    });
    let dir = project("mcp_profile_cut", &[("tondo.toml", "[package]\nname = \"app\"\n")]);
    let mut agent = Agent::start(&dir);
    let program = std::process::id().to_string();
    let (_, text) = agent.call("profile", json!({ "program": program, "duration": 1 }));
    assert!(text.starts_with("this profile is cut short: the program let the trace go"), "{text}");
    agent.stop();
    std::fs::remove_file(&socket).unwrap();
}

#[test]
fn profiles_for_agents() {
    let files = [
        ("tondo.toml", "[package]\nname = \"app\"\n"),
        ("src/main.to", PROFILED),
        ("src/main_test.to", PROFILED_TESTS),
    ];
    let dir = project("mcp_profile", &files);
    let mut agent = Agent::start(&dir);
    let (profiled, text) = agent.call("profile", json!({}));
    let profile = &profiled["profiles"][0];
    assert_eq!((&profile["type"], &profile["functions"][0]["function"]), (&json!("cpu"), &json!("fib")), "{profiled}");
    // The line that recurses is in every stack, with its code.
    let line = profile["lines"].as_array().unwrap().iter().find(|l| l["line"] == 7).expect("fib's call");
    assert_eq!((&line["file"], &line["source"]), (&json!("src/main.to"), &json!("fib(n - 1) + fib(n - 2)")));
    assert!(text.contains("src/main.to:7 in fib  fib(n - 1) + fib(n - 2)"), "{text}");
    // And the instructions of the function that took the most.
    let file = dir.join(profile["profile"].as_str().unwrap());
    let (asm, text) = agent.call("profile_show", json!({ "file": file, "asm": true }));
    assert_eq!(asm["asm"]["function"], "fib", "{asm}");
    assert!(text.starts_with("fib, ") && text.contains('%'), "{text}");
    let (profiled, _) = agent.call("profile", json!({ "test": "app::unit::app::slow" }));
    assert_eq!(profiled["profiles"][0]["functions"][0]["function"], "fib", "{profiled}");
    let (profiled, _) = agent.call("profile", json!({ "bench": true, "kind": "memory" }));
    let profile = &profiled["profiles"][0];
    assert_eq!(profile["type"], "alloc_space", "{profiled}");
    // The text the benchmark makes goes in the region of its turn, which
    // the profile samples beside the heap.
    let file = dir.join(profile["profile"].as_str().unwrap());
    let (regions, _) = agent.call("profile_show", json!({ "file": file, "sample": "region_space" }));
    assert!(regions["report"]["total"].as_i64().unwrap_or(0) > 0, "{regions}");
    // What `tondo profile` says when it fails, which it writes as JSON.
    let arguments = json!({ "program": "999999999", "kind": "tasks", "duration": 1 });
    let failed = agent.request("tools/call", json!({ "name": "profile", "arguments": arguments }));
    assert_eq!(failed["isError"], true, "{failed}");
    let message = failed["structuredContent"]["error"].as_str().unwrap();
    assert!(message.starts_with("no Tondo program with process ID 999999999 answers"), "{failed}");
    agent.stop();
}

/// `tondo setup` writes the skill for Claude Code and Codex, registers
/// the server with their commands, and installs the extension in the
/// editors, here with commands that say how they were run; `gh` gives an
/// extension of CI. `PATH` has only them, so no real one runs.
#[test]
fn setup_readies_the_agents() {
    let dir = project("mcp_setup", &[]);
    let (home, commands) = (dir.join("home"), dir.join("commands"));
    let commit = "0123456789abcdef0123456789abcdef01234567";
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&commands).unwrap();
    let editors = ["code", "code-insiders", "cursor", "codium", "windsurf"];
    for command in ["claude", "codex", "gh"].iter().chain(&editors) {
        let mut script = format!("#!/bin/sh\necho \"{command} $*\" >> {}\n", dir.join("calls").display());
        if *command == "gh" {
            script += &format!(
                "case $1 in\n\
                 api) echo '42 {commit}' ;;\n\
                 run) for a; do [ \"$p\" = -D ] && dir=$a; p=$a; done\n\
                      : > \"$dir/tondo-0.1.0.vsix\"\n\
                      printf '%s\\n' '{commit}' > \"$dir/tondo-0.1.0.vsix.commit\"\n\
                      printf '%s\\n' 'e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855' \
                        > \"$dir/tondo-0.1.0.vsix.sha256\" ;;\n\
                 esac\n"
            );
        }
        common::script(&commands.join(command), &script);
    }
    let path = commands.clone();
    let setup = || {
        let output = common::command(env!("CARGO_BIN_EXE_tondo"))
            .arg("setup")
            .env("HOME", &home)
            .env("PATH", &path)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap()
    };
    let said = setup();
    assert!(said.contains("it compiles and runs a program, and its MCP server answers"), "{said}");
    assert!(said.contains("start a new session of Claude Code and Codex"), "{said}");
    for skill in [".claude/skills/tondo/SKILL.md", ".agents/skills/tondo/SKILL.md"] {
        assert_eq!(std::fs::read_to_string(home.join(skill)).unwrap(), tondo::guide::skill());
    }
    let tondo = Path::new(env!("CARGO_BIN_EXE_tondo")).canonicalize().unwrap();
    let calls = std::fs::read_to_string(dir.join("calls")).unwrap();
    assert!(calls.contains(&format!("claude mcp add --scope user tondo -- {} mcp\n", tondo.display())), "{calls}");
    assert!(calls.contains(&format!("codex mcp add tondo -- {} mcp\n", tondo.display())), "{calls}");
    assert!(
        calls.contains(
            "gh api -X GET repos/tonyredondo/tondo/actions/workflows/ci.yml/runs -f branch=main \
                        -f event=push -f status=success"
        ),
        "{calls}"
    );
    assert!(calls.contains(".head_repository.full_name == \"tonyredondo/tondo\""), "{calls}");
    assert!(calls.contains("gh run download 42 -R tonyredondo/tondo -n tondo-vscode -D "), "{calls}");
    for editor in editors {
        let installed = calls.lines().find(|line| line.starts_with(&format!("{editor} --install-extension "))).unwrap();
        assert!(installed.ends_with("/tondo-0.1.0.vsix --force"), "{calls}");
    }
    assert!(said.contains("Cursor: the Tondo extension is installed; reload its windows"), "{said}");
    // Again, it replaces what it registered; as data, it says what it did.
    // A .vsix given is the one installed.
    let vsix = dir.join("tondo.vsix");
    std::fs::write(&vsix, "").unwrap();
    let output = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["setup", "--json", "--vsix"])
        .arg(&vsix)
        .env("HOME", &home)
        .env("PATH", &path)
        .output()
        .unwrap();
    let said: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        (&said["format"], &said["ok"], &said["tondo"]),
        (&"tondo-setup-0.1/1".into(), &true.into(), &json!(tondo))
    );
    let agents: Vec<(&str, bool)> =
        said["agents"].as_array().unwrap().iter().map(|a| (a["name"].as_str().unwrap(), a["mcp"] == true)).collect();
    assert_eq!(agents, [("Claude Code", true), ("Codex", true)]);
    assert_eq!(said["agents"][0]["skill"], json!(home.join(".claude/skills/tondo/SKILL.md")));
    assert!(said["messages"][0].as_str().unwrap().contains("its MCP server answers"), "{said}");
    let calls = std::fs::read_to_string(dir.join("calls")).unwrap();
    assert_eq!(calls.matches("claude mcp remove --scope user tondo\n").count(), 2, "{calls}");
    // The tool does the same.
    let mut agent = Agent::start_with(&dir, &[("HOME", &home), ("PATH", &path)]);
    let (data, _) = agent.call("setup", json!({ "vsix": vsix }));
    assert_eq!(data["report"]["ok"], true, "{data}");
    assert_eq!(data["report"]["agents"][0]["name"], "Claude Code", "{data}");
    agent.stop();
    let calls = std::fs::read_to_string(dir.join("calls")).unwrap();
    assert_eq!(calls.matches("claude mcp remove --scope user tondo\n").count(), 3, "{calls}");
    assert!(calls.contains(&format!("windsurf --install-extension {} --force\n", vsix.display())), "{calls}");
    let readied: Vec<(&str, bool)> = said["editors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e["name"].as_str().unwrap(), e["extension"] == true))
        .collect();
    assert_eq!(
        readied,
        [("VS Code", true), ("VS Code Insiders", true), ("Cursor", true), ("VSCodium", true), ("Windsurf", true)]
    );
}

const LIVE: &str = "import std.console

fn answer(line: String): String {
    \"v1 {line}\"
}

for {
    match console.readLine() {
        some(line) => console.println(answer(line))
        none => break
    }
}
";

#[test]
fn live_sessions_reload() {
    let dir = project("mcp_live", &[("server.to", LIVE)]);
    let mut agent = Agent::start(&dir);
    let (started, _) = agent.call("run_start", json!({ "path": "server.to" }));
    assert_eq!(started["running"], true, "{started}");
    let session = started["session"].clone();
    let (heard, _) = agent.call("run_input", json!({ "session": session, "text": "a\n", "wait": 180 }));
    assert_eq!(heard["stdout"], "v1 a\n", "{heard}");
    let source = std::fs::read_to_string(dir.join("server.to")).unwrap().replace("\"v1 {line}\"", "\"v2 {line}\"");
    std::fs::write(dir.join("server.to"), source).unwrap();
    let (reloaded, _) = agent.call("reload", json!({ "session": session }));
    assert_eq!(reloaded["changed"], json!(["answer"]));
    let (heard, _) = agent.call("run_input", json!({ "session": session, "text": "b\n", "wait": 180 }));
    assert_eq!(heard["stdout"], "v2 b\n", "{heard}");
    // What the running program gives and holds, stopping nothing.
    let pid = heard["pid"].to_string();
    let (evaluated, _) = agent.call("eval", json!({ "program": pid, "expression": "1 + 2" }));
    assert_eq!(evaluated["report"]["value"], "3", "{evaluated}");
    let (lines, _) = agent.call("values", json!({ "program": pid, "file": "server.to", "seconds": 0 }));
    assert!(lines["report"]["values"].is_object(), "{lines}");
    let (stopped, _) = agent.call("run_stop", json!({ "session": session }));
    assert_eq!(stopped["running"], false);
    agent.stop();
}

const PIECES: &str = "import std.console

console.print(\"tondo: task \")
_ = console.readLine()
console.println(\"1 waits here\")
console.print(\"Name: \")
match console.readLine() {
    some(name) => console.println(\"hello {name}\")
    none => {}
}
";

/// A session's output as a program writes it: the start of a line it then
/// waits on comes as it is, as a prompt; the rest of the line, once the
/// program goes on, comes after it, whole. A program that stops in the
/// middle of a line waits for the test here, so no stall of the machine
/// changes what comes; that a line written in pieces with a moment between
/// them comes whole is `mcp`'s own test, with that moment given.
#[test]
fn session_output_comes_in_whole_lines() {
    let dir = project("mcp_lines", &[("pieces.to", PIECES)]);
    let mut agent = Agent::start(&dir);
    let (started, _) = agent.call("run_start", json!({ "path": "pieces.to" }));
    let session = started["session"].clone();
    let heard = |agent: &mut Agent, mut so_far: String, until: &str| {
        while so_far.len() < until.len() {
            let (output, _) = agent.call("run_output", json!({ "session": session, "wait": 60 }));
            assert!(output["running"] == true, "{output}");
            so_far.push_str(output["stdout"].as_str().unwrap_or_default());
        }
        so_far
    };
    let first = heard(&mut agent, started["stdout"].as_str().unwrap_or_default().to_string(), "tondo: task ");
    assert_eq!(first, "tondo: task ");
    let (went_on, _) = agent.call("run_input", json!({ "session": session, "text": "go\n", "wait": 60 }));
    let rest = heard(&mut agent, went_on["stdout"].as_str().unwrap_or_default().to_string(), "1 waits here\nName: ");
    assert_eq!(rest, "1 waits here\nName: ");
    let (answered, _) =
        agent.call("run_input", json!({ "session": session, "text": "ana\n", "close": true, "wait": 60 }));
    let mut rest = answered["stdout"].as_str().unwrap_or_default().to_string();
    let mut running = answered["running"] == true;
    while running {
        let (output, _) = agent.call("run_output", json!({ "session": session, "wait": 60 }));
        rest.push_str(output["stdout"].as_str().unwrap_or_default());
        running = output["running"] == true;
    }
    assert_eq!(rest, "hello ana\n");
    agent.stop();
}

#[test]
fn reads_dumps_sources_and_a_running_program() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let source = "import std.console\nimport std.time\n\nfn work(round: Int): Int {\n    let next = round + 1\n    next\n}\n\n\
        fn main() {\n    var round = 0\n    console.println(\"ready\")\n    let _ = console.flush()\n    for round < 3000 {\n        \
        round = work(round)\n        time.sleep(time.milliseconds(5))\n    }\n}\n";
    let falls = "fn main() {\n    panic(\"it fell\")\n}\n";
    let dir = project("mcp-dumps", &[("runs.to", source), ("falls.to", falls)]);
    let tondo = env!("CARGO_BIN_EXE_tondo");
    std::fs::create_dir_all(dir.join("dumps")).unwrap();
    for (file, output) in [("falls.to", "falls"), ("runs.to", "runs")] {
        let built =
            common::command(tondo).args(["build", file, "--output", output]).current_dir(&dir).output().unwrap();
        assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    }
    for _ in 0..3 {
        common::command(dir.join("falls")).env("TONDO_DUMP", dir.join("dumps")).output().unwrap();
    }
    let mut agent = Agent::start(&dir);
    let dumps = dir.join("dumps");
    // What a tool says, whether it could or not.
    let said = |agent: &mut Agent, tool: &str, arguments: Value| {
        let result = agent.request("tools/call", json!({ "name": tool, "arguments": arguments }));
        result["content"][0]["text"].as_str().unwrap().to_string()
    };
    let text = said(&mut agent, "dump_group", json!({ "dir": dumps }));
    let found: Value = serde_json::from_str(&text).unwrap_or_else(|_| panic!("{text}"));
    assert_eq!(found["groups"][0]["count"], 3, "{text}");
    // Those are three processes, and a trend is of one.
    let text = said(&mut agent, "dump_trend", json!({ "dir": dumps }));
    assert!(text.contains("a trend takes 3 dumps"), "{text}");
    let dump = std::fs::read_dir(&dumps).unwrap().next().unwrap().unwrap().path();
    let text = said(&mut agent, "dump_read", json!({ "file": dump, "view": "why" }));
    assert!(text.contains("it fell"), "{text}");
    // A failure to file, and a dump to show.
    let signature = found["groups"][0]["signature"].as_str().unwrap();
    let text = said(&mut agent, "dump_issue", json!({ "dir": dumps, "signature": &signature[..6] }));
    assert!(text.contains("Seen 3 times"), "{text}");
    let page = dir.join("report.html");
    said(&mut agent, "dump_report", json!({ "file": dump, "output": page }));
    assert!(std::fs::read_to_string(&page).unwrap().contains("<html"));
    let shared = dir.join("shared.dump.json");
    said(&mut agent, "dump_redact", json!({ "file": dump, "output": shared }));
    assert!(shared.exists());
    // The file is here as it was built.
    let text = said(&mut agent, "source", json!({ "file": "falls.to", "from": dump }));
    assert!(text.contains("\"state\":\"same\""), "{text}");

    // A logpoint needs Linux, and says so elsewhere.
    let mut child = common::command(dir.join("runs"))
        .env("TONDO_DIAGNOSTICS", "1")
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let pid = child.id().to_string();
    // It serves the tools from before `main`, which said it was ready.
    let arguments = json!({ "program": pid, "place": "runs.to:5", "text": "at {round}", "max": 2, "seconds": 30 });
    let logged = agent.request("tools/call", json!({ "name": "logpoint", "arguments": arguments }));
    let text = logged["content"][0]["text"].as_str().unwrap().to_string();
    let waits = said(&mut agent, "blocked", json!({ "program": pid }));
    assert!(serde_json::from_str::<Value>(&waits).is_ok(), "{waits}");
    let requests = said(&mut agent, "requests", json!({ "program": pid }));
    assert!(requests.contains("\"served\":[]"), "{requests}");
    // A breakpoint in that build, which has no probes: its task stops.
    if cfg!(target_os = "linux") {
        let (started, _) = agent.call("debug_start", json!({ "target": pid }));
        let session = started["session"].clone();
        let debug =
            |agent: &mut Agent, command: &str| agent.call("debug", json!({ "session": session, "command": command })).0;
        let set = debug(&mut agent, "break runs.to:5");
        assert!(set["said"][0]["breakpoint"].is_object(), "{set}");
        let stopped = debug(&mut agent, "continue");
        // Before the answer comes the stop that the program made meanwhile, if
        // the debugger told it as it came.
        let last = |said: &Value| said["said"].as_array().unwrap().last().unwrap().clone();
        assert_eq!(last(&stopped)["stopped"]["why"], "breakpoint", "{stopped}");
        let locals = debug(&mut agent, "locals");
        assert_eq!(locals["said"][0]["locals"][0]["name"], "round", "{locals}");
        let stepped = debug(&mut agent, "next");
        assert_eq!(stepped["said"][1]["stopped"]["why"], "step", "{stepped}");
        let refused = debug(&mut agent, "goto 3");
        assert!(refused["said"][0]["error"].as_str().unwrap().contains("needs a build with probes"), "{refused}");
        agent.call("debug_stop", json!({ "session": session }));
    }
    let _ = child.kill();
    let _ = child.wait();
    agent.stop();
    match cfg!(target_os = "linux") {
        true => {
            let hits = logged["structuredContent"]["report"]["hits"].as_array().unwrap_or_else(|| panic!("{logged}"));
            assert_eq!(hits.len(), 2, "{text}");
            assert!(hits[0]["text"].as_str().unwrap().starts_with("at "), "{text}");
        }
        false => assert!(text.contains("needs Linux"), "{text}"),
    }
}

/// `debug_start` gives why `tondo debug` could not begin: of a process that
/// serves no tools, and of a program that is not there.
#[test]
fn says_why_it_debugs_nothing() {
    let dir = project("mcp-no-debug", &[]);
    let process = common::Group::start(common::command("sleep").arg("1000"));
    let mut agent = Agent::start(&dir);
    let mut why = |target: &str| {
        let result = agent.request("tools/call", json!({ "name": "debug_start", "arguments": { "target": target } }));
        assert_eq!(result["isError"], true, "{result}");
        result["content"][0]["text"].as_str().unwrap().to_string()
    };
    let text = why(&process.id().to_string());
    assert!(text.starts_with(&format!("no Tondo program with process ID {} answers", process.id())), "{text}");
    let text = why("missing.to");
    assert!(text.starts_with("cannot read missing.to"), "{text}");
    agent.stop();
}

/// What a logpoint says between two commands comes with the next one's answer
/// and is not taken for it: each command then had the message before it.
#[test]
fn what_a_logpoint_says_is_no_answer_to_a_command() {
    let turns = "import std.console\nimport std.time\n\nfn main() {\n    console.println(\"ready\")\n    var turns = 0\n    for {\n        turns += 1\n        \
                 time.sleep(time.milliseconds(1))\n    }\n}\n";
    let dir = project("mcp-logged", &[("turns.to", turns)]);
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let built = common::command(tondo).args(["build", "--debug", "turns.to"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{built:?}");
    // Ended with the test, however it ends.
    let mut command = common::command(dir.join("turns"));
    let mut program = common::Group::start(command.env("TONDO_DIAGNOSTICS", "1").stdout(std::process::Stdio::piped()));
    // It serves the tools from before `main`, which says that it runs.
    let mut line = String::new();
    BufReader::new(program.child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let mut agent = Agent::start(&dir);
    let (started, _) = agent.call("debug_start", json!({ "target": program.child.id().to_string() }));
    let mut debug = |command: &str| -> Vec<Value> {
        let (said, _) = agent.call("debug", json!({ "session": started["session"], "command": command }));
        said["said"].as_array().unwrap().clone()
    };
    let set = debug("break turns.to:9 log at {turns}");
    assert!(set.last().unwrap()["breakpoint"].is_object(), "{set:?}");
    // Until it logged between two of them, which no command waits for.
    common::until("a message between two commands", || {
        let said = debug("tasks");
        let (answer, before) = said.split_last().unwrap();
        assert!(answer["tasks"].is_array(), "{said:?}");
        assert!(before.iter().all(|value| value["logged"].is_string()), "{said:?}");
        (!before.is_empty()).then_some(())
    });
    agent.call("debug_stop", json!({ "session": started["session"] }));
    agent.stop();
}

/// Where the command of `via` is what ended, a session says that its connection did, as
/// the debugger's word and not the program's, and does not say that the program ended.
#[test]
fn a_session_whose_connection_ended_says_so() {
    let turns = "import std.console\nimport std.time\n\nfn main() {\n    console.println(\"ready\")\n    var turns = 0\n    for {\n        turns += 1\n        \
                 time.sleep(time.milliseconds(5))\n    }\n}\n";
    let tondo = env!("CARGO_BIN_EXE_tondo");
    // It says its process ID, and is then the connection's.
    let relay = format!("cd \"$(dirname \"$0\")\"\necho $$ > new\nmv new relay\nshift\nexec '{tondo}' \"$@\"\n");
    let dir = project("mcp-connection-ended", &[("spins.to", turns), ("relay.sh", &relay)]);
    let built = common::command(tondo).args(["build", "--debug", "spins.to"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{built:?}");
    let mut command = common::command(dir.join("spins"));
    let mut program = common::Group::start(command.env("TONDO_DIAGNOSTICS", "1").stdout(std::process::Stdio::piped()));
    BufReader::new(program.child.stdout.take().unwrap()).read_line(&mut String::new()).unwrap();
    let mut agent = Agent::start(&dir);
    let via = format!("sh {}", dir.join("relay.sh").display());
    // By its name too, which a file here has.
    for (next, target) in [("continue", program.child.id().to_string()), ("tasks", "spins".to_string())] {
        let _ = std::fs::remove_file(dir.join("relay"));
        let (started, _) = agent.call("debug_start", json!({ "target": target, "via": via }));
        let relay = std::fs::read_to_string(dir.join("relay")).unwrap();
        assert_eq!(unsafe { libc::kill(relay.trim().parse().unwrap(), libc::SIGKILL) }, 0);
        // The debugger may have ended by now or not; and nothing more is asked of it.
        for command in [next, "tasks"] {
            let arguments = json!({ "session": started["session"], "command": command });
            let said = agent.request("tools/call", json!({ "name": "debug", "arguments": arguments }));
            let text = said["content"][0]["text"].as_str().unwrap();
            let lost = "is over, as the program's connection ended, and the program runs on: `debug_start` with `via`";
            assert!(text.contains(lost), "{command}: {text}");
            assert!(!text.contains("the program ended") && !text.contains("the program printed"), "{command}: {text}");
            assert!(said["isError"] == true || said["structuredContent"]["lost"].is_string(), "{said}");
        }
    }
    assert!(program.child.try_wait().unwrap().is_none());
    agent.stop();
}

#[test]
fn tests_by_what_changed_and_by_commit() {
    let main = "pub fn twice(n: Int): Int {\n    n * 2\n}\n\npub fn alone(n: Int): Int {\n    n\n}\n\nfn main() {}\n";
    let dir = project(
        "mcp-changes",
        &[("tondo.toml", "[package]\nname = \"changes\"\nversion = \"0.1.0\"\n"), ("src/main.to", main)],
    );
    let git = |args: &[&str]| {
        let run = common::command("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(run.status.success(), "{run:?}");
        String::from_utf8_lossy(&run.stdout).trim().to_string()
    };
    git(&["init", "--quiet"]);
    std::fs::write(
        dir.join("src/main_test.to"),
        "test doubles {\n    assert(twice(2) == 4)\n}\n\ntest stays {\n    assert(alone(1) == 1)\n}\n",
    )
    .unwrap();
    git(&["add", "-A"]);
    git(&["commit", "--quiet", "-m", "good"]);
    let good = git(&["rev-parse", "HEAD"]);
    std::fs::write(dir.join("src/main.to"), main.replace("n * 2", "n * 3")).unwrap();
    git(&["add", "-A"]);
    git(&["commit", "--quiet", "-m", "broke it"]);
    let bad = git(&["rev-parse", "HEAD"]);
    let mut agent = Agent::start(&dir);
    let (found, _) = agent.call("test_bisect", json!({ "good": good, "filter": "doubles" }));
    assert_eq!(found["report"]["commit"], bad.as_str(), "{found}");
    // What changed since the good commit reaches one of the two.
    let (ran, text) = agent.call("test", json!({ "affected": good }));
    assert_eq!(ran["report"]["summary"]["executed"], 1, "{ran}{text}");
    // Nothing of the API changed but what it says; `main` reaches nothing.
    let (found, _) = agent.call("api_diff", json!({ "rev": good }));
    assert_eq!(found["report"]["breaks"], false, "{found}");
    // A break is what it answers, not a failure of the tool.
    std::fs::write(dir.join("src/main.to"), main.replace("pub fn alone", "fn alone")).unwrap();
    let (found, _) = agent.call("api_diff", json!({ "rev": good }));
    assert_eq!(found["report"]["breaks"], true, "{found}");
    std::fs::write(dir.join("src/main.to"), main.replace("n * 2", "n * 3")).unwrap();
    let (found, text) = agent.call("unreached", json!({}));
    assert!(text.contains("unreached") || found.to_string().contains("unreached"), "{found}{text}");
    agent.stop();
}

#[test]
fn refactors_rewrite_the_files() {
    let main = "pub type Square = { side: Int }\n\npub fn area(square: Square): Int {\n    square.side * square.side\n}\n\n\
        fn unused(): Int {\n    1\n}\n\nfn main() {\n    _ = area(Square { side: 2 })\n}\n";
    let dir = project("mcp-refactor", &[("main.to", main)]);
    let mut agent = Agent::start(&dir);
    let file = dir.join("main.to");
    let (_, text) = agent.call("refactor", json!({ "file": file, "line": 3, "column": 8, "kind": "to_method" }));
    assert!(text.contains("main.to"), "{text}");
    let written = std::fs::read_to_string(&file).unwrap();
    assert!(written.contains("pub fn Square.area(self): Int"), "{written}");
    let line = written.lines().position(|l| l.contains("fn unused")).unwrap() + 1;
    agent.call("refactor", json!({ "file": file, "line": line, "column": 4, "kind": "delete" }));
    let written = std::fs::read_to_string(&file).unwrap();
    assert!(!written.contains("unused"), "{written}");
    agent.stop();
}

#[test]
fn reaches_what_the_command_line_does() {
    let dir = project("command-line", &[("graphed.to", "fn main() {}\n"), ("doc.md", "# A document\n")]);
    let mut client = Agent::start(&dir);
    let (data, _) = client.call("version", json!({}));
    assert_eq!(data["report"]["format"], "tondo-version-0.1/1", "{data}");
    let (_, text) = client.call("graph", json!({ "path": dir.join("graphed.to"), "format": "dot" }));
    assert!(text.contains("digraph"), "{text}");
    let (data, _) = client.call("doc_test", json!({ "file": dir.join("doc.md"), "edition": "0.1" }));
    assert_eq!(data["exit_code"], 0, "{data}");
    let (data, _) = client.call("dump_plugin", json!({ "debugger": "gdb" }));
    assert!(data["report"]["load"].as_str().unwrap_or_default().starts_with("source"), "{data}");
    // A test from a dump, for a project that is not the server's directory.
    let shop = dir.join("shop");
    std::fs::create_dir_all(shop.join("src")).unwrap();
    std::fs::create_dir_all(shop.join("dumps")).unwrap();
    std::fs::write(shop.join("tondo.toml"), "[package]\nname = \"shop\"\n").unwrap();
    let code = "import std.console\n\ntype Order = { lines: Array[Int] }\n\nfn total(order: Order): Int {\n    \
        var sum = 0\n    for at in 0..order.lines.length() + 1 {\n        sum += order.lines[at]\n    }\n    sum\n}\n\n\
        fn main() {\n    console.println(\"{total(Order { lines: [10, 20] })}\")\n}\n";
    std::fs::write(shop.join("src/main.to"), code).unwrap();
    client.call("build", json!({ "path": shop, "output": shop.join("shop") }));
    common::command(shop.join("shop")).current_dir(&shop).env("TONDO_DUMP", "dumps").output().unwrap();
    let dump = std::fs::read_dir(shop.join("dumps")).unwrap().flatten().next().unwrap().path();
    let (data, _) = client.call("dump_test", json!({ "file": dump, "project": shop }));
    assert_eq!(data["report"]["reproduces"], true, "{data}");
    let output = dir.join("no-links");
    let arguments = json!({ "path": dir.join("graphed.to"), "output": output, "no_source_links": true });
    client.call("build", arguments);
    assert!(output.exists());
    client.stop();
}

/// `optimizations` says, as `tondo optimizations --json` does, what a
/// release build makes of the code: one kind of it, one function's, and
/// the diagnostics of a program that does not compile.
#[test]
fn says_what_a_release_build_makes_of_the_code() {
    let code = "import std.console\n\nfn sum(values: Array[Int]): Int {\n    var total = 0\n    \
        for i in 0..values.length() {\n        total += values[i]\n    }\n    total\n}\n\n\
        fn main() {\n    let values = [1, 2, 3]\n    console.println(\"{sum(values)} {named(2).length()}\")\n}\n\n\
        fn named(count: Int): Array[String] {\n    var all: Array[String] = []\n    for i in 0..count {\n        \
        all.push(\"name {i}\")\n    }\n    all\n}\n";
    let dir = project("mcp_optimizations", &[("main.to", code), ("wrong.to", "fn main() {\n    nothing()\n}\n")]);
    let mut agent = Agent::start(&dir);
    let (found, text) = agent.call("optimizations", json!({ "path": "main.to" }));
    let all = found["optimizations"].as_array().unwrap();
    let bounds = all.iter().find(|o| o["source"] == "values[i]").expect("the bounds check dropped");
    assert_eq!(
        (&bounds["kind"], &bounds["line"], &bounds["functions"]),
        (&json!("unchecked"), &json!(6), &json!(["main", "sum"]))
    );
    assert!(
        text.contains("main.to:6:18: `values[i]` stays within its array: no bounds check (in main, sum)"),
        "{text}"
    );
    let (heap, _) = agent.call("optimizations", json!({ "path": "main.to", "kind": "heap" }));
    let heap = heap["optimizations"].as_array().unwrap();
    assert!(!heap.is_empty() && heap.iter().all(|o| o["kind"] == "heap"), "{heap:?}");
    // The function's own, and of its code where it went, inlined in `main`.
    let (sum, _) = agent.call("optimizations", json!({ "path": "main.to", "function": "sum" }));
    let within = |o: &Value| {
        o["line"].as_u64().is_some_and(|line| (3..=9).contains(&line))
            && o["functions"].as_array().is_some_and(|f| f.contains(&json!("sum")))
    };
    assert!(sum["optimizations"].as_array().unwrap().iter().all(within), "{sum}");
    let (wrong, text) = agent.call("optimizations", json!({ "path": "wrong.to" }));
    assert_eq!(wrong["compiles"], false, "{wrong}");
    assert!(text.contains("nothing"), "{text}");
    // What changed since a commit.
    let git = |args: &[&str]| assert!(common::command("git").args(args).current_dir(&dir).status().unwrap().success());
    git(&["init", "-q"]);
    git(&["add", "main.to"]);
    git(&["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "commit", "-qm", "one"]);
    let (same, text) = agent.call("optimizations", json!({ "path": "main.to", "against": "HEAD" }));
    assert_eq!((&same["gone"], &same["new"]), (&json!([]), &json!([])), "{same}");
    assert!(text.contains("what it made of HEAD"), "{text}");
    // And the machine code of a function, under its lines.
    let (code, text) = agent.call("asm", json!({ "path": "main.to", "function": "sum", "clif": true }));
    assert_eq!(code["functions"][0]["function"], "sum", "{code}");
    assert!(text.contains("main.to:6  total += values[i]") && text.contains("IR after:"), "{text}");
    // The runtime's thread-locals, as switches.rs holds them.
    let (checked, text) = agent.call("asm", json!({ "runtime": true, "thread_locals": true }));
    let ships = common::with_the_runtime_that_ships("mcp", "says_what_a_release_build_makes_of_the_code");
    assert!(checked["ok"] == true && checked["thread_locals"]["functions"].as_u64() > Some(1000), "{checked}{ships}");
    assert!(text.contains("no address of a thread-local outlives"), "{text}");
    for arguments in
        [json!({ "thread_locals": true }), json!({ "runtime": true, "thread_locals": true, "function": "sum" })]
    {
        let refused = agent.request("tools/call", json!({ "name": "asm", "arguments": arguments }));
        assert_eq!(refused["isError"], true, "{refused}");
        let message = refused["structuredContent"]["error"].as_str().unwrap_or_default();
        assert!(message.contains("`thread_locals` goes with `runtime` alone"), "{refused}");
    }
    agent.stop();
}

/// A replay's questions over the whole run answer as soon as the debugger
/// does, and those that move it with the stop itself: none waits out its
/// `wait`, which took ten seconds a question.
#[test]
fn a_replay_answers_at_once() {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return;
    }
    let till = "import std.console\n\nfn cents(sale: String): Int {\n    Int.parse(sale) ?? 0\n}\n\nfn main() {\n    var total = 0\n    for {\n        match console.readLine() {\n            some(sale) => {\n                let amount = cents(sale)\n                total += amount\n            }\n            none => break\n        }\n    }\n    console.println(\"total {total}\")\n}\n";
    let dir = project("mcp_replay", &[("till.to", till)]);
    let mut agent = Agent::start(&dir);
    let (ran, _) = agent.call("run", json!({ "path": "till.to", "stdin": "250\n4\n100\n", "record": "day.rec" }));
    assert_eq!(ran["stdout"], "total 354\n", "{ran}");
    let (started, _) = agent.call("debug_start", json!({ "target": "day.rec", "replay": true }));
    let session = started["session"].clone();
    let mut debug = |command: &str| {
        let asked = std::time::Instant::now();
        let (answer, _) = agent.call("debug", json!({ "session": session, "command": command, "wait": 30 }));
        assert!(asked.elapsed() < std::time::Duration::from_secs(8), "{command} took {:?}", asked.elapsed());
        answer["said"].as_array().and_then(|said| said.last()).cloned().unwrap()
    };
    assert!(debug("break till.to:13")["breakpoint"].is_object());
    assert!(debug("continue")["stopped"].is_object());
    assert!(debug("timeline amount")["timeline"].is_array());
    assert!(debug("ran till.to:13 total")["ran"].is_array());
    assert!(debug("origins total")["origins"].is_object());
    assert!(debug("why total")["stopped"].is_object());
    assert!(debug("last amount == 4")["stopped"].is_object());
    assert!(debug("back 1")["stopped"].is_object());
    agent.call("debug", json!({ "session": session, "command": "quit" }));
    agent.stop();
}
