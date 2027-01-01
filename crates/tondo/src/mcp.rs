//! `tondo mcp` (toolchain 7.9): the toolchain for agents, as a Model
//! Context Protocol server over standard input and output, a message a
//! line. Its tools do what the commands of `tondo` and the language server
//! do, with structured results; the guide, the skill and the standard
//! modules' APIs are its resources. It speaks both eras of the protocol:
//! 2026-07-28's, whose requests each name their version, and the
//! `initialize` handshake of 2025-11-25 and before.

use crate::diag::Severity;
use crate::driver::{self, Analysis};
use crate::lsp::Language;
use crate::source::{SourceFile, SourceMap, Span};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const MODERN: &str = "2026-07-28";
const LEGACY: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// What the tools, resources and instructions of this `tondo` stay valid
/// for: as long as the binary does not change.
const TTL_MS: u64 = 3_600_000;

/// The most of a command's output or error stream a result carries.
const LIMIT: usize = 256 * 1024;

const INSTRUCTIONS: &str = "Tondo's toolchain. Tondo is a new language: read the guide before writing it \
(the `guide` tool, or the tondo://guide resources), and look up with `api` what you call before calling it, \
as names from other languages are often wrong: `search` finds what does a job, and a declaration, as \
std.http.Client or String, gives its methods and an example that compiles. After each edit, \
`check` the program: each diagnostic says how to repair it, and `fix` applies the compiler's safe fixes. \
`run` and `test` build and run it, and a failure comes with its code, data and stack as `panic`; \
`debug_start` debugs a build. A program that keeps running is a \
`run_start` session, whose code `reload` changes after an edit without starting it again. Paths are relative to \
the server's directory; lines and columns count from 1, columns in characters. When something goes wrong, the \
`guide` topic `runbooks` gives what to do step by step: a crash or a dump, a failure to keep out with a test, a \
hang, a change to a running program. Its topic `runbook-testing` says which tests a change needs: tests beside \
the code, a fuzz test for outside input, the tool `model` for a function that gives the next state for an event, \
and `test` with `schedules: \"all\"` for tasks that share something. A result that leads somewhere says so in \
`next`.";

/// The names of the tools, as `tools/list` gives them.
pub fn tool_names() -> impl Iterator<Item = &'static str> {
    TOOLS.iter().map(|tool| tool.name)
}

/// The names of the prompts, which a person runs from the client.
pub fn prompt_names() -> impl Iterator<Item = &'static str> {
    [RUNBOOK].into_iter()
}

/// The prompt that gives the runbooks.
const RUNBOOK: &str = "runbook";

pub fn serve(fetch_sources: bool) -> Result<(), String> {
    // A session whose debugger ended fails to write, instead of ending the
    // server.
    crate::serving();
    let mut server = Server { fetch_sources, ..Server::default() };
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(message) => server.handle(&message),
            Err(e) => Some(failure(Value::Null, -32700, &format!("not JSON: {e}"), Value::Null)),
        };
        if let Some(reply) = reply {
            let mut out = std::io::stdout().lock();
            if writeln!(out, "{reply}").and_then(|()| out.flush()).is_err() {
                break;
            }
        }
    }
    for (_, session) in server.sessions.drain() {
        session.stop();
    }
    for (_, mut run) in server.runs.drain() {
        run.stop();
    }
    Ok(())
}

fn failure(id: Value, code: i64, message: &str, data: Value) -> Value {
    let mut error = json!({ "code": code, "message": message });
    if !data.is_null() {
        error["data"] = data;
    }
    json!({ "jsonrpc": "2.0", "id": id, "error": error })
}

#[derive(Default)]
struct Server {
    /// Set only by the person starting the server.
    fetch_sources: bool,
    sessions: HashMap<String, Session>,
    runs: HashMap<String, Run>,
    started: u32,
}

impl Server {
    /// The reply to a message: none to a notification or a response.
    fn handle(&mut self, message: &Value) -> Option<Value> {
        let id = message.get("id")?.clone();
        let Some(method) = message["method"].as_str() else {
            return (message.get("result").is_none() && message.get("error").is_none())
                .then(|| failure(id, -32600, "a request names its method", Value::Null));
        };
        let params = &message["params"];
        let modern = match params["_meta"]["io.modelcontextprotocol/protocolVersion"].as_str() {
            None => method == "server/discover",
            Some(MODERN) => true,
            Some(version) if LEGACY.contains(&version) => false,
            Some(version) => {
                let data = json!({ "supported": supported(), "requested": version });
                return Some(failure(id, -32022, "Unsupported protocol version", data));
            }
        };
        let capabilities = json!({ "tools": {}, "resources": {}, "prompts": {}, "completions": {} });
        let info = json!({ "name": "tondo", "version": driver::VERSION });
        let result = match method {
            "initialize" => {
                let asked = params["protocolVersion"].as_str().unwrap_or_default();
                let version = LEGACY.iter().find(|v| **v == asked).unwrap_or(&LEGACY[0]);
                Ok(json!({ "protocolVersion": version, "capabilities": capabilities, "serverInfo": info,
                    "instructions": INSTRUCTIONS }))
            }
            "ping" => Ok(json!({})),
            "server/discover" => Ok(json!({ "supportedVersions": supported(), "capabilities": capabilities,
                "_meta": { "io.modelcontextprotocol/serverInfo": info }, "instructions": INSTRUCTIONS })),
            "tools/list" => Ok(json!({ "tools": TOOLS.iter().map(Tool::listed).collect::<Vec<_>>() })),
            "tools/call" => self.call(params),
            "resources/list" => Ok(json!({ "resources": resources() })),
            "resources/templates/list" => Ok(json!({ "resourceTemplates": [] })),
            "resources/read" => {
                let uri = params["uri"].as_str().unwrap_or_default();
                match resource(uri) {
                    Some((mime, text)) => Ok(json!({ "contents": [{ "uri": uri, "mimeType": mime, "text": text }] })),
                    None => {
                        let code = if modern { -32602 } else { -32002 };
                        let message = format!("no resource `{uri}`: resources/list names them");
                        return Some(failure(id, code, &message, json!({ "uri": uri })));
                    }
                }
            }
            "prompts/list" => Ok(json!({ "prompts": [runbook_prompt()] })),
            "prompts/get" => prompt(params),
            "completion/complete" => Ok(json!({ "completion": completion(params) })),
            _ => Err((-32601, format!("`{method}` is not a method of tondo's MCP server"))),
        };
        Some(match result {
            Ok(mut result) => {
                if modern {
                    result["resultType"] = json!("complete");
                    if matches!(
                        method,
                        "server/discover" | "tools/list" | "resources/list" | "resources/read" | "prompts/list"
                    ) {
                        result["ttlMs"] = json!(TTL_MS);
                        result["cacheScope"] = json!("public");
                    }
                }
                json!({ "jsonrpc": "2.0", "id": id, "result": result })
            }
            Err((code, message)) => failure(id, code, &message, Value::Null),
        })
    }

    fn call(&mut self, params: &Value) -> Result<Value, (i64, String)> {
        let name = params["name"].as_str().unwrap_or_default();
        if !TOOLS.iter().any(|tool| tool.name == name) {
            return Err((-32602, format!("unknown tool `{name}`: tools/list names them")));
        }
        let empty = json!({});
        let args = Args(params.get("arguments").filter(|a| a.is_object()).unwrap_or(&empty));
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.tool(name, &args)));
        let mut reply = match outcome {
            Ok(Ok(reply)) => reply,
            Ok(Err(message)) => Reply::error(message),
            Err(_) => Reply::error(format!("tondo failed inside `{name}`; its error output says where")),
        };
        if let Some(next) = next_step(name, &args, &reply) {
            // A text that is data stays so.
            reply.text = match serde_json::from_str::<Value>(&reply.text) {
                Ok(Value::Object(mut data)) => {
                    data.insert("next".to_string(), json!(next));
                    format!("{}\n", Value::Object(data))
                }
                _ => format!("{}next: {next}\n", reply.text),
            };
            reply.structured["next"] = json!(next);
        }
        Ok(json!({
            "content": [{ "type": "text", "text": reply.text }],
            "structuredContent": reply.structured,
            "isError": reply.error,
        }))
    }

    fn tool(&mut self, name: &str, args: &Args) -> Result<Reply, String> {
        match name {
            "check" => {
                if args.flag("timings") {
                    crate::times::keep("check");
                }
                crate::lints::ask_performance(args.flag("performance"));
                let analysis = analyze(args);
                crate::lints::ask_performance(false);
                let timings = crate::times::keeping().then(crate::times::json);
                crate::times::stop();
                let mut analysis = analysis?;
                crate::lints::run(&analysis.sources, &mut analysis.diags, args.flag("docs"), args.flag("performance"));
                let diagnostics = diagnostics(&analysis);
                let text = report(&analysis, &diagnostics);
                let silenced = analysis.diags.silenced_json(&analysis.sources, &analysis.source_id);
                let mut data =
                    json!({ "compiles": analysis.program.is_some(), "diagnostics": diagnostics, "silenced": silenced });
                if let Some(timings) = timings {
                    data["timings"] = timings;
                }
                Ok(Reply::new(text, data))
            }
            "fix" => fix(args),
            "graph" => {
                use crate::graph::View;
                let view = match args.text("view").as_deref().unwrap_or("modules") {
                    "modules" => View::Modules,
                    "packages" => View::Packages,
                    "files" => View::Files,
                    other => return Err(format!("no view `{other}`: modules, packages or files")),
                };
                let mut graph = crate::graph::graph(&args.path())?;
                if let Some(module) = args.text("module").or(graph.focus.clone())
                    && view != View::Packages
                {
                    graph.around(&module, args.flag("reverse"))?;
                }
                let text = match args.text("format").as_deref() {
                    None => graph.text(view),
                    Some("dot") => graph.dot(view),
                    Some("mermaid") => graph.mermaid(view),
                    Some(other) => return Err(format!("no format `{other}`: dot or mermaid")),
                };
                Ok(Reply::new(text, graph.json(view == View::Packages)))
            }
            "asm" => {
                // The uses of the runtime's thread-locals after a call that
                // may switch the task, as `asm --runtime --thread-locals`.
                if args.flag("thread_locals") {
                    let others = ["all", "reached", "tests", "clif", "rules"].into_iter().filter(|f| args.flag(f));
                    let texts = ["function", "against", "compiler"].into_iter().filter(|t| args.text(t).is_some());
                    if !args.flag("runtime") || others.chain(texts).next().is_some() {
                        return Err("`thread_locals` goes with `runtime` alone: it reads all the runtime's code".into());
                    }
                    let report = driver::runtime_thread_locals()?;
                    let data = json!({ "ok": report.ok(), "thread_locals": report.json() });
                    return Ok(Reply::new(report.text(), data));
                }
                let function = args.text("function");
                if function.is_none() && !args.flag("all") {
                    return Err("give `function`, or `all` for every function of the program".into());
                }
                let function = function.as_deref();
                let listed = |changes: &[driver::Changed]| -> Vec<Value> {
                    changes.iter().map(|(name, lines)| json!({ "function": name, "diff": lines })).collect()
                };
                // A function of the runtime, as this tondo links it.
                if args.flag("runtime") {
                    if let Some(reference) = args.text("compiler") {
                        let compared = driver::against_compiler(&reference, &args.path(), args.flag("same"))?;
                        let (compiler, executable) = (compared.revision.clone(), compared.executable.clone());
                        let (changes, same) = driver::runtime_assembly_compiler(&executable, function)?;
                        let from = format!("the runtime of the tondo of {reference}");
                        let text = driver::assembly_changes_text(&from, &changes, same);
                        return Ok(Reply::new(
                            text,
                            json!({
                                "compiler": compiler,
                                "compared": compared.json(),
                                "changes": listed(&changes),
                                "same": same,
                            }),
                        ));
                    }
                    let assemblies = match function {
                        Some(function) => driver::runtime_assembly(function)?,
                        None => driver::runtime_assembly_own()?,
                    };
                    let text = assemblies.iter().map(driver::Assembly::text).collect::<Vec<_>>().join("\n");
                    let functions: Vec<Value> = assemblies.iter().map(driver::Assembly::json).collect();
                    return Ok(Reply::new(text, json!({ "functions": functions })));
                }
                if let Some(reference) = args.text("against") {
                    let (commit, comparison) =
                        driver::assembly_against(&args.path(), &reference, function, args.flag("tests"))?;
                    let from = format!("{reference} ({})", &commit[..commit.len().min(12)]);
                    let mut data = comparison.json();
                    data["against"] = json!({ "ref": reference, "commit": commit });
                    return Ok(Reply::new(driver::comparison_text(&from, &comparison), data));
                }
                if let Some(reference) = args.text("compiler") {
                    let compared = driver::against_compiler(&reference, &args.path(), args.flag("same"))?;
                    let (compiler, executable) = (compared.revision.clone(), compared.executable.clone());
                    let comparison =
                        driver::assembly_compiler(&args.path(), &executable, function, args.flag("tests"))?;
                    let mut data = comparison.json();
                    data["compiler"] = json!(compiler);
                    data["compared"] = compared.json();
                    return Ok(Reply::new(
                        driver::comparison_text(&format!("the tondo of {reference}"), &comparison),
                        data,
                    ));
                }
                let analysis = driver::analyzed(&args.path(), args.flag("tests"))?;
                if analysis.program.is_none() {
                    let diagnostics = diagnostics(&analysis);
                    let data = json!({ "compiles": false, "diagnostics": diagnostics });
                    return Ok(Reply::new(report(&analysis, &diagnostics), data));
                }
                let reached = args.flag("reached") && function.is_none();
                let assemblies =
                    driver::assembly_with(&analysis, function, args.flag("clif"), args.flag("rules"), reached)?;
                let text = assemblies.iter().map(driver::Assembly::text).collect::<Vec<_>>().join("\n");
                let functions: Vec<Value> = assemblies.iter().map(driver::Assembly::json).collect();
                Ok(Reply::new(text, json!({ "functions": functions })))
            }
            "optimizations" => {
                let (function, kind) = (args.text("function"), args.text("kind"));
                if let Some(reference) = args.text("compiler") {
                    let compared = driver::against_compiler(&reference, &args.path(), args.flag("same"))?;
                    let (compiler, executable) = (compared.revision.clone(), compared.executable.clone());
                    let (gone, new) = driver::optimizations_compiler(
                        &args.path(),
                        &executable,
                        function.as_deref(),
                        kind.as_deref(),
                        args.flag("tests"),
                    )?;
                    let text = match gone.is_empty() && new.is_empty() {
                        true => {
                            format!("a release build makes of the code what the tondo of {reference} makes of it\n")
                        }
                        false => driver::changed_text(&format!("the tondo of {reference}"), "", &gone, &new),
                    };
                    let list =
                        |all: &[driver::Optimization]| all.iter().map(driver::Optimization::json).collect::<Vec<_>>();
                    return Ok(Reply::new(
                        text,
                        json!({ "compiler": compiler, "compared": compared.json(), "gone": list(&gone), "new": list(&new) }),
                    ));
                }
                if let Some(reference) = args.text("against") {
                    let (commit, gone, new) = driver::optimizations_against(
                        &args.path(),
                        &reference,
                        function.as_deref(),
                        kind.as_deref(),
                        args.flag("tests"),
                    )?;
                    let text = driver::changed_text(&reference, &commit, &gone, &new);
                    let list =
                        |all: &[driver::Optimization]| all.iter().map(driver::Optimization::json).collect::<Vec<_>>();
                    let against = json!({ "ref": reference, "commit": commit });
                    return Ok(Reply::new(text, json!({ "against": against, "gone": list(&gone), "new": list(&new) })));
                }
                let analysis = driver::analyzed(&args.path(), args.flag("tests"))?;
                if analysis.program.is_none() {
                    let diagnostics = diagnostics(&analysis);
                    let data = json!({ "compiles": false, "diagnostics": diagnostics });
                    return Ok(Reply::new(report(&analysis, &diagnostics), data));
                }
                let into = args.text("into");
                let found = driver::optimizations(&analysis, function.as_deref(), kind.as_deref(), into.as_deref())?;
                let text = match found.is_empty() {
                    true => "nothing to tell of the program's own code".to_string(),
                    false => found.iter().map(|o| o.line() + "\n").collect(),
                };
                let found: Vec<Value> = found.iter().map(driver::Optimization::json).collect();
                Ok(Reply::new(text, json!({ "optimizations": found })))
            }
            "definition" | "references" | "hover" | "complete" | "rename" | "refactor" | "symbols"
            | "implementations" | "calls" => language(name, args),
            "profile" => profile(args),
            "profile_show" if args.flag("asm") => {
                let read = crate::profile::read(Path::new(&args.need("file")?))?;
                let annotated =
                    crate::profile::annotate(&read, args.text("sample").as_deref(), args.text("function").as_deref())?;
                Ok(Reply::new(annotated.text(), json!({ "asm": annotated.json() })))
            }
            "explain" => {
                let code = args.need("code")?;
                let explained = crate::explain::explain(&code)
                    .ok_or(format!("there is no code `{code}`: E, W and P and four digits"))?;
                Ok(Reply::new(crate::explain::text(&explained), explained))
            }
            "new_project" => {
                let path = PathBuf::from(args.need("path")?);
                let init = args.flag("init");
                let name = match args.text("name") {
                    Some(name) => name,
                    None => {
                        let whole = if init { path.canonicalize().unwrap_or(path.clone()) } else { path.clone() };
                        whole.file_name().unwrap_or_default().to_string_lossy().replace('-', "_")
                    }
                };
                let written = crate::manage::create(&path, &name, !init)?;
                let text = format!("made the project `{name}` in {}: `run` runs it, `test` tests it", path.display());
                Ok(Reply::new(text, json!({ "project": path, "name": name, "files": written })))
            }
            "debug_start" => self.debug_start(args),
            "debug_compare" => {
                let path = |name: &str| args.text(name).map(PathBuf::from).ok_or(format!("`{name}` is missing"));
                let (first, second) = (path("first")?, path("second")?);
                let found = crate::debug::compared(&first, &second)?;
                Ok(Reply::new(crate::debug::compared_text(&found, &first, &second), found))
            }
            "debug" => self.debug(args),
            "run_start" => self.run_start(args),
            "run_output" | "run_input" | "run_stop" => {
                let id = args.need("session")?;
                let run = self.runs.get_mut(&id).ok_or_else(|| format!("no session `{id}`: `run_start` starts one"))?;
                match name {
                    "run_input" => {
                        let text = args.text("text").unwrap_or_default();
                        let stdin = run.child.stdin.as_mut().ok_or("the session's input is closed")?;
                        stdin
                            .write_all(text.as_bytes())
                            .and_then(|()| stdin.flush())
                            .map_err(|_| "the program ended")?;
                        if args.flag("close") {
                            drop(run.child.stdin.take());
                        }
                        let wait = Duration::from_secs_f64(args.number("wait").unwrap_or(0.5).clamp(0.0, 600.0));
                        Ok(run.heard(&id, wait))
                    }
                    "run_stop" => {
                        let mut run = self.runs.remove(&id).expect("a session");
                        run.stop();
                        Ok(run.heard(&id, Duration::ZERO))
                    }
                    _ => {
                        let wait = Duration::from_secs_f64(args.number("wait").unwrap_or(1.0).clamp(0.0, 600.0));
                        Ok(run.heard(&id, wait))
                    }
                }
            }
            "reload" => {
                let program = match (args.text("session"), args.text("program")) {
                    (Some(id), _) => {
                        let run =
                            self.runs.get(&id).ok_or_else(|| format!("no session `{id}`: `run_start` starts one"))?;
                        if run.watch {
                            return Err(format!("{id} watches its files and reloads itself"));
                        }
                        run.child.id().to_string()
                    }
                    (None, Some(program)) => program,
                    (None, None) => return Err("give `session`, or `program`: a running live build".into()),
                };
                // It answers nothing else meanwhile, and nobody could end it.
                let patience = Some(Duration::from_secs(60));
                match crate::live::reload_at(&program, args.text("via").as_deref(), patience) {
                    Ok(reloaded) => Ok(Reply::new(reloaded.summary(), reloaded.json())),
                    Err(refused) => {
                        let message = refused.message();
                        let begins = match message.ends_with(crate::observe::MAY_GO_IN) {
                            true => "; `run_stop` and `run_start` begin again",
                            false => "",
                        };
                        Err(message + begins)
                    }
                }
            }
            "debug_stop" => {
                let id = args.need("session")?;
                let session = self.sessions.remove(&id).ok_or_else(|| unknown(&id))?;
                let output = session.stop();
                Ok(Reply::new(format!("session {id} ended\n{output}"), json!({ "session": id, "output": output })))
            }
            _ => command(name, args, self.fetch_sources),
        }
    }

    fn run_start(&mut self, args: &Args) -> Result<Reply, String> {
        use std::os::unix::process::CommandExt;
        let mut argv = vec!["run".to_string(), args.path().display().to_string()];
        argv.push(if args.flag("watch") { "--watch" } else { "--live" }.into());
        if args.flag("tests") {
            argv.push("--tests".into());
        }
        let program_args = args.list("args");
        if !program_args.is_empty() {
            argv.push("--".into());
            argv.extend(program_args);
        }
        let mut child = Command::new(tondo()?)
            .args(&argv)
            .env("TONDO_PANIC_FORMAT", "json")
            .env("TONDO_LIVE_HOLD", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .map_err(|e| format!("cannot run tondo {}: {e}", argv.join(" ")))?;
        let gather = |stream: Box<dyn Read + Send>| {
            let buffer = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let shared = buffer.clone();
            std::thread::spawn(move || {
                let mut stream = stream;
                let mut chunk = [0u8; 8192];
                while let Ok(count) = stream.read(&mut chunk) {
                    if count == 0 {
                        break;
                    }
                    shared.lock().unwrap_or_else(|e| e.into_inner()).extend_from_slice(&chunk[..count]);
                }
            });
            buffer
        };
        let stdout = gather(Box::new(child.stdout.take().expect("piped")));
        let stderr = gather(Box::new(child.stderr.take().expect("piped")));
        if let Some(text) = args.text("stdin") {
            let stdin = child.stdin.as_mut().expect("piped");
            let _ = stdin.write_all(text.as_bytes()).and_then(|()| stdin.flush());
        }
        // It builds first: its process does not answer the tools until it runs.
        let building = std::time::Instant::now() + Duration::from_secs(600);
        while !args.flag("watch")
            && !crate::observe::serves(child.id())
            && matches!(child.try_wait(), Ok(None))
            && std::time::Instant::now() < building
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        self.started += 1;
        let id = format!("run-{}", self.started);
        let mut run = Run { child, stdout, stderr, read: (0, 0), watch: args.flag("watch"), status: None };
        let wait = Duration::from_secs_f64(args.number("wait").unwrap_or(2.0).clamp(0.0, 600.0));
        let reply = run.heard(&id, wait);
        self.runs.insert(id, run);
        Ok(reply)
    }

    fn debug_start(&mut self, args: &Args) -> Result<Reply, String> {
        let target = args.need("target")?;
        let mut argv = vec!["debug".to_string(), "--json".into()];
        // One test of the project, alone.
        if let Some(test) = args.text("test") {
            argv.extend(["--test".into(), test]);
        }
        if let Some(seed) = args.text("schedule") {
            argv.extend(["--schedule".into(), seed]);
        }
        // A recorded run, again: `target` is its directory.
        if args.flag("replay") {
            argv.push("--replay".into());
        }
        if let Some(via) = args.text("via") {
            argv.extend(["--via".into(), via]);
        }
        if args.flag("live") {
            argv.push("--live".into());
        }
        argv.push(target.clone());
        let program_args = args.list("args");
        if !program_args.is_empty() {
            argv.push("--".into());
            argv.extend(program_args);
        }
        let mut child = Command::new(tondo()?)
            .args(&argv)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot start `tondo debug`: {e}"))?;
        let (send, lines) = mpsc::channel();
        let stdout = child.stdout.take().expect("piped");
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        let errors = drain(child.stderr.take().expect("piped"));
        // A program it starts waits before main; one it attaches to answers, as every
        // one that a command reaches, also where a file here has its name.
        let started = args.text("via").is_none() && Path::new(&target).exists();
        let attached = !started;
        let mut session =
            Session { child, lines, errors: Some(errors), attached, running: false, ended: false, lost: None };
        let heard = session.hear(
            |value| {
                value.get("stopped").is_some()
                    || value.get("error").is_some()
                    || (!started && value.get("debugging").is_some())
            },
            Duration::from_secs(600),
        );
        // A command that begins no debugging says why in its envelope, as every
        // command with `--json` does.
        let envelope = || {
            let last = heard.output.lines().rev().find_map(|line| serde_json::from_str::<Value>(line).ok())?;
            last["message"].as_str().filter(|_| last["format"] == "tondo-error-0.1/1").map(String::from)
        };
        let failed = heard.said.iter().find_map(|value| value["error"].as_str().map(String::from)).or_else(envelope);
        if session.ended || failed.is_some() {
            let mut message = failed.map_or_else(String::new, |failed| failed + "\n");
            message.push_str(&session.stop());
            return Err(match message.trim().is_empty() {
                true => format!("`tondo debug {target}` ended before debugging it"),
                false => message.trim().to_string(),
            });
        }
        self.started += 1;
        let id = format!("debug-{}", self.started);
        let reply = heard.reply(&id, &session);
        self.sessions.insert(id, session);
        Ok(reply)
    }

    fn debug(&mut self, args: &Args) -> Result<Reply, String> {
        let id = args.need("session")?;
        let command = args.need("command")?.trim().to_string();
        let wait = Duration::from_secs_f64(args.number("wait").unwrap_or(10.0).clamp(0.0, 3600.0));
        let session = self.sessions.get_mut(&id).ok_or_else(|| unknown(&id))?;
        if session.ended {
            let over = session.over(&id);
            self.sessions.remove(&id).map(Session::stop);
            return Err(over);
        }
        let word = command.split_whitespace().next().unwrap_or_default();
        let event = |value: &Value| value.get("stopped").is_some() || value.get("exited").is_some();
        let heard = match (session.running, word) {
            (_, "help" | "h") => {
                return Ok(Reply::new(crate::debug::HELP.to_string(), json!({ "help": crate::debug::HELP })));
            }
            (_, "quit" | "q" | "exit") => {
                let output = self.sessions.remove(&id).map(Session::stop).unwrap_or_default();
                return Ok(Reply::new(
                    format!("session {id} ended\n{output}"),
                    json!({ "session": id, "output": output }),
                ));
            }
            // The debugger waits for the program to stop, and pauses it on
            // an interrupt, as on Ctrl-C.
            (true, "pause") => {
                unsafe { libc::kill(session.child.id() as i32, libc::SIGINT) };
                session.hear(event, wait)
            }
            (true, "wait") => session.hear(event, wait),
            (true, _) => return Err("the program runs: `pause` stops it, and `wait` waits for it to stop".into()),
            (false, "wait") => {
                return Err("the program is stopped: `continue`, `step`, `next` or `finish` runs it".into());
            }
            (false, _) => {
                let stdin = session.child.stdin.as_mut().expect("piped");
                if writeln!(stdin, "{command}").and_then(|()| stdin.flush()).is_err() {
                    // What it said as it ended, with nobody listening.
                    session.hear(|_| false, Duration::from_secs(10));
                    session.ended = true;
                    return Err(session.over(&id));
                }
                // The first message answers: a value, `running` for a
                // command that runs the program, or the stop itself, as a
                // replay's `back`, `why` or `last` answers. What a program it
                // attached to said meanwhile comes with it, and so does what a
                // logpoint says, which answers no command.
                let attached = session.attached;
                let answers = |value: &Value| !(attached && event(value) || crate::debug::aside(value));
                let mut heard = session.hear(answers, wait.max(Duration::from_secs(10)));
                if heard.said.last().is_some_and(|answer| answer["running"] == true) {
                    let more = session.hear(event, wait);
                    heard.said.extend(more.said);
                    heard.output.push_str(&more.output);
                    heard.met = more.met;
                } else {
                    heard.met = true;
                }
                heard
            }
        };
        session.running = !heard.met && !session.ended;
        Ok(heard.reply(&id, session))
    }
}

fn supported() -> Vec<&'static str> {
    std::iter::once(MODERN).chain(LEGACY).collect()
}

fn unknown(id: &str) -> String {
    format!("no debugging session `{id}`: it ended, or `debug_start` never gave it")
}

/// The path to this `tondo`, which the tools run as their commands.
fn tondo() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| format!("cannot find tondo itself: {e}"))
}

/// A tool's result: text for the model, and the same as data.
struct Reply {
    text: String,
    structured: Value,
    error: bool,
}

/// Where a result leads, for a model that does not know the tools yet: the
/// tool that goes on from it, and the runbook that goes through it.
fn next_step(name: &str, args: &Args, reply: &Reply) -> Option<&'static str> {
    let said = |text: &str| reply.text.contains(text);
    let report = &reply.structured["report"];
    let tests = report["tests"].as_array().map(Vec::as_slice).unwrap_or_default();
    let passed = |test: &&Value| test["status"] == "passed";
    match name {
        _ if reply.error => None,
        "run" | "test" | "run_start" | "run_output" if said("panic[P0013]") => {
            Some("every task waited for another: the stack above says where; `guide` topic `runbook-hang`")
        }
        "run_start" | "run_output" if said("waits here: save a fix") => {
            Some("the task waits: `values` shows what it held, and `reload` after a fix goes on; topic `runbook-live`")
        }
        "run" if said("a dump of the program is in") => Some(
            "`dump_read` reads the dump it left, whose path its error output gives, with `view: \"why\"` or `\"locals\"` for the values; `explain` says what the code means; `guide` topic `runbook-crash`",
        ),
        "run" | "test" if said("panic[") => {
            Some("`explain` says what the code means; a dump shows the values: `guide` topic `runbook-crash`")
        }
        // A model that holds with nothing to say.
        "test"
            if tests.iter().any(|t| {
                t["attempts"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .flat_map(|a| a["models"].as_array().into_iter().flatten())
                    .any(|m| m["vacuous"].as_array().is_some_and(|v| !v.is_empty()) || m["states"] == 1)
            }) =>
        {
            Some(
                "a model held with nothing to say: what starts a property of `vacuous` held in no state, or a model of \
one state never left it; `guide` topic `models`",
            )
        }
        // What a run that passed did not try.
        "test"
            if args.text("schedules").is_none()
                && tests.iter().filter(passed).any(|t| {
                    let last = t["attempts"].as_array().and_then(|a| a.last()).cloned().unwrap_or_default();
                    t["tasks"] == true && (last["outside"] == true || last["orders"]["complete"] == false)
                }) =>
        {
            Some(
                "tests that start tasks and reach outside the program, or have many orders, ran in only some of them: \
`schedules: \"all\"` tries all, if each test leaves the outside as it found it",
            )
        }
        "test" if report["machines"].as_array().is_some_and(|machines| !machines.is_empty()) => Some(
            "each function of `machines` gives the next state for an event, and no test checks it in every state: the tool `model` writes one",
        ),
        "dump_read" | "dump_group" if !said("\"groups\":[]") => {
            Some("`dump_test` makes a test of this failure, to fix it against; `guide` topic `runbook-regression`")
        }
        "dump_test" if said("\"bench\":true") => {
            Some("`test` with `bench` measures it; `profile` with `test` says where its time goes")
        }
        "dump_test" if said("\"reproduces\":true") => Some("`test` shows it failing: fix the code, then `test` again"),
        "dump_test" => Some("the values alone do not bring it back: `frame` tries a function further up the stack"),
        "blocked" if said("\"waits\":[{") => {
            Some("`dump` keeps this, and `dump_read` with `stacks` groups the tasks; `guide` topic `runbook-hang`")
        }
        _ => None,
    }
}

impl Reply {
    fn new(text: String, structured: Value) -> Reply {
        Reply { text, structured, error: false }
    }

    fn error(message: String) -> Reply {
        Reply { structured: json!({ "error": message }), text: message, error: true }
    }
}

/// A tool's arguments.
struct Args<'a>(&'a Value);

impl Args<'_> {
    fn text(&self, key: &str) -> Option<String> {
        match &self.0[key] {
            Value::String(text) => Some(text.clone()),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        }
    }

    fn need(&self, key: &str) -> Result<String, String> {
        self.text(key).ok_or_else(|| format!("give `{key}`: the tool's input schema says what it is"))
    }

    fn flag(&self, key: &str) -> bool {
        self.0[key].as_bool().unwrap_or(false)
    }

    fn list(&self, key: &str) -> Vec<String> {
        match &self.0[key] {
            Value::Array(items) => items.iter().filter_map(|item| Args(item).text_of()).collect(),
            Value::String(text) => vec![text.clone()],
            _ => Vec::new(),
        }
    }

    fn text_of(&self) -> Option<String> {
        match self.0 {
            Value::String(text) => Some(text.clone()),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        }
    }

    fn number(&self, key: &str) -> Option<f64> {
        match &self.0[key] {
            Value::Number(number) => number.as_f64(),
            Value::String(text) => text.parse().ok(),
            _ => None,
        }
    }

    /// A line or column, which counts from 1.
    fn count(&self, key: &str) -> Result<u64, String> {
        match self.number(key) {
            Some(n) if n >= 1.0 => Ok(n as u64),
            _ => Err(format!("give `{key}` counting from 1")),
        }
    }

    /// The program: a .to file or a project directory, this one by default.
    fn path(&self) -> PathBuf {
        PathBuf::from(self.text("path").unwrap_or_else(|| ".".into()))
    }
}

fn analyze(args: &Args) -> Result<Analysis, String> {
    match args.flag("library") {
        true => driver::analyze_library(&args.path()),
        false => driver::check(&args.path()),
    }
}

/// Where a span is: its file and its first and last line and column.
fn place(sources: &SourceMap, span: Span) -> Value {
    let file = sources.file_of(span.start);
    let (line, column) = file.line_col(span.start);
    let (end_line, end_column) = file.line_col(span.end.max(span.start));
    json!({ "file": shown(file), "line": line, "column": column, "end_line": end_line, "end_column": end_column })
}

fn shown(file: &SourceFile) -> String {
    match file.logical.starts_with('<') {
        true => file.logical.clone(),
        false => file.path.display().to_string(),
    }
}

/// The diagnostics of an analysis, with the ids `tondo check --json` gives
/// them.
fn diagnostics(analysis: &Analysis) -> Vec<Value> {
    let rendered: Vec<Value> =
        serde_json::from_str(&analysis.diags.render_json(&analysis.sources, &analysis.source_id)).unwrap_or_default();
    let sources = &analysis.sources;
    analysis
        .diags
        .list
        .iter()
        .zip(rendered)
        .map(|(diagnostic, rendered)| {
            let mut item = json!({
                "id": rendered["id"],
                "severity": if diagnostic.severity == Severity::Error { "error" } else { "warning" },
                "code": rendered["code"],
                "message": diagnostic.message,
            });
            if let Some(span) = diagnostic.span {
                item["at"] = place(sources, span);
            }
            let fixes = diagnostic.fixes.iter().map(|fix| {
                let edits = fix.edits.iter().map(|(span, replacement)| {
                    let mut edit = place(sources, *span);
                    edit["replacement"] = json!(replacement);
                    edit
                });
                json!({ "title": fix.title, "safe": fix.safe, "edits": edits.collect::<Vec<_>>() })
            });
            item["fixes"] = json!(fixes.collect::<Vec<_>>());
            item
        })
        .collect()
}

/// The diagnostics as `tondo check` prints them, and the fixes each offers
/// by the id `fix` takes.
fn report(analysis: &Analysis, diagnostics: &[Value]) -> String {
    let mut text = analysis.diags.render(&analysis.sources);
    for diagnostic in diagnostics {
        for (index, fix) in diagnostic["fixes"].as_array().into_iter().flatten().enumerate() {
            let kind = if fix["safe"] == true { "safe" } else { "needs a decision" };
            let title = fix["title"].as_str().unwrap_or_default();
            text.push_str(&format!("fix {{\"id\": {}, \"fix\": {index}}}: {title} ({kind})\n", diagnostic["id"]));
        }
    }
    match (text.is_empty(), analysis.program.is_some()) {
        (true, true) => "no diagnostics: it compiles".into(),
        (true, false) => "it does not compile".into(),
        (false, _) => text,
    }
}

/// Applies the fixes the arguments choose, or every safe one, to the
/// program's own files, and checks it again. Mending may show what the
/// compiler could not see before, as what a literal of an unknown type
/// holds: the safe ones go on until there are none.
fn fix(args: &Args) -> Result<Reply, String> {
    let mut analysis = analyze(args)?;
    let mut applied = Vec::new();
    let mut written = HashSet::new();
    let skipped = loop {
        let round = mend(args, &analysis)?;
        // Two repairs that undo each other would go on for good.
        let new = round.files.into_iter().all(|file| written.insert(file));
        let mended = !round.applied.is_empty();
        applied.extend(round.applied);
        if mended {
            analysis = analyze(args)?;
        }
        if !mended || !new || args.0["apply"].is_array() {
            break round.skipped;
        }
    };
    let diagnostics = diagnostics(&analysis);
    let mut text = format!("fixes applied: {}", applied.len());
    for (entry, why) in skipped.iter().map(|s| (&s["fix"], &s["why"])) {
        text.push_str(&format!("; skipped {}: {}", entry["title"], why.as_str().unwrap_or_default()));
    }
    text.push_str(&format!("\n{}", report(&analysis, &diagnostics)));
    let structured = json!({ "applied": applied, "skipped": skipped, "compiles": analysis.program.is_some(),
        "diagnostics": diagnostics });
    Ok(Reply::new(text, structured))
}

/// What one turn of `fix` did: the fixes that it applied, those that it left
/// and why, and the files that it wrote.
struct Mended {
    applied: Vec<Value>,
    skipped: Vec<Value>,
    files: Vec<(PathBuf, String)>,
}

/// Applies to the files of `analysis` the fixes the arguments choose, or
/// every safe one, that go together.
fn mend(args: &Args, analysis: &Analysis) -> Result<Mended, String> {
    let ids: Vec<Value> = diagnostics(analysis).into_iter().map(|d| d["id"].clone()).collect();
    let list = &analysis.diags.list;
    let chosen: Vec<(usize, usize)> = match args.0["apply"].as_array() {
        Some(apply) => apply
            .iter()
            .map(|choice| {
                let id = choice["id"].as_str().unwrap_or_default();
                let index = ids
                    .iter()
                    .position(|known| known == id)
                    .ok_or_else(|| format!("no diagnostic has the id `{id}` now: `check` gives the current ones"))?;
                let fix = choice["fix"].as_u64().unwrap_or(0) as usize;
                match fix < list[index].fixes.len() {
                    true => Ok((index, fix)),
                    false => Err(format!("diagnostic {id} has {} fixes, counted from 0", list[index].fixes.len())),
                }
            })
            .collect::<Result<_, String>>()?,
        None => {
            list.iter().enumerate().filter_map(|(i, d)| d.fixes.iter().position(|f| f.safe).map(|f| (i, f))).collect()
        }
    };
    let root = args.path().canonicalize().map_err(|e| format!("cannot read {}: {e}", args.path().display()))?;
    let sources = &analysis.sources;
    let own = |file: &SourceFile| file.path.canonicalize().is_ok_and(|path| path.starts_with(&root));
    let (mut applied, mut skipped) = (Vec::new(), Vec::new());
    let mut edits: Vec<(Span, &str)> = Vec::new();
    // Whether another of the repairs writes a name of the import that one
    // takes out, as nothing reads it yet.
    let read = |index: usize, taken_out: Span| {
        let file = sources.file_of(taken_out.start);
        let at = (taken_out.start - file.base) as usize;
        let imports = crate::source::imports(&file.text);
        let import = imports.iter().find(|import| import.start == at).filter(|_| list[index].code == Some("W1001"));
        let written = chosen.iter().flat_map(|&(index, fix)| &list[index].fixes[fix].edits);
        let mut written = written.filter(|(place, _)| sources.file_of(place.start).base == file.base);
        let word = |c: char| c.is_alphanumeric() || c == '_';
        import.is_some_and(|import| {
            written.any(|(_, text)| {
                let mut found = text.match_indices(import.name);
                found.any(|(at, name)| {
                    !text[..at].ends_with(|c| word(c) || c == '.') && !text[at + name.len()..].starts_with(word)
                })
            })
        })
    };
    // The import that another repair writes, where it gives the name of this
    // one to something else.
    let named = |text: &str| crate::source::imports(text).first().map(|import| import.name.to_string());
    let taken = |edits: &[(Span, &str)], (span, text): &(Span, String)| {
        text.starts_with("import ")
            && edits.iter().any(|(at, other)| {
                let one_file = sources.file_of(at.start).base == sources.file_of(span.start).base;
                one_file && other.starts_with("import ") && other != text && named(other) == named(text)
            })
    };
    for &(index, fix) in &chosen {
        let fix = &list[index].fixes[fix];
        let entry = json!({ "id": ids[index], "title": fix.title });
        // Insertions may share a place, and with an edit that starts there.
        let clashes = |span: &Span| edits.iter().any(|(e, _)| e.start < span.end && span.start < e.end);
        if fix.edits.iter().all(|(span, text)| edits.contains(&(*span, text.as_str()))) {
            // The same repair, as an import that several names lack.
            applied.push(entry);
        } else if fix.edits.iter().any(|(span, _)| !own(sources.file_of(span.start))) {
            skipped.push(json!({ "fix": entry, "why": "it edits a file outside the program" }));
        } else if fix.edits.iter().any(|(span, _)| read(index, *span)) {
            skipped.push(json!({ "fix": entry, "why": "another fix writes a name of that import" }));
        } else if fix.edits.iter().any(|edit| taken(&edits, edit)) {
            skipped.push(json!({ "fix": entry, "why": "another fix imports something else by that name: `check` says what to write now" }));
        } else if fix.edits.iter().any(|(span, _)| clashes(span)) {
            skipped.push(json!({ "fix": entry, "why": "it overlaps another fix: `fix` again applies it" }));
        } else {
            // One import, for as many names as lack it.
            let mut wanted: Vec<(Span, &str)> = fix.edits.iter().map(|(span, text)| (*span, text.as_str())).collect();
            wanted.retain(|edit| !(edit.1.starts_with("import ") && edits.contains(edit)));
            edits.append(&mut wanted);
            applied.push(entry);
        }
    }
    // From the end, so that each edit leaves the places of the rest; at one
    // place, what it replaces before what it inserts, and insertions so that
    // they read in order.
    edits.sort_by(|(a, x), (b, y)| b.start.cmp(&a.start).then(b.end.cmp(&a.end)).then(y.cmp(x)));
    let mut changed: Vec<(u32, String)> = Vec::new();
    for (span, replacement) in edits {
        let file = sources.file_of(span.start);
        if changed.last().is_none_or(|(base, _)| *base != file.base) {
            changed.push((file.base, file.text.clone()));
        }
        let text = &mut changed.last_mut().expect("pushed").1;
        text.replace_range(
            (span.start - file.base) as usize..(span.end.max(span.start) - file.base) as usize,
            replacement,
        );
    }
    let mut files = Vec::new();
    for (base, text) in changed {
        let path = sources.file_of(base).path.clone();
        std::fs::write(&path, &text).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        files.push((path, text));
    }
    Ok(Mended { applied, skipped, files })
}

/// `tondo fix`: the safe repairs of a program applied to its files, as the
/// tool `fix` applies them: what it says, and its data.
pub fn fix_files(path: &Path, library: bool) -> Result<(String, Value), String> {
    let arguments = json!({ "path": path, "library": library });
    let reply = fix(&Args(&arguments))?;
    Ok((reply.text, reply.structured))
}

/// The language server's answer at a place of a file.
fn language(name: &str, args: &Args) -> Result<Reply, String> {
    let file = args.need("file")?;
    let path = Path::new(&file).canonicalize().map_err(|e| format!("cannot read {file}: {e}"))?;
    let document = json!({ "uri": crate::lsp::file_uri(&path) });
    let mut server = Language::default();
    if name == "symbols" {
        let mut symbols = server.ask("textDocument/documentSymbol", &json!({ "textDocument": document }))?;
        if let Some(query) = args.text("query") {
            // The project's, which the standard library's would follow,
            // each with its module.
            symbols = server.ask("workspace/symbol", &json!({ "query": query }))?;
            if let Some(list) = symbols.as_array_mut() {
                list.retain(|symbol| symbol["containerName"].as_str().is_none_or(|module| !module.starts_with("std.")));
            }
        }
        let symbols: Vec<Value> = symbols.as_array().into_iter().flatten().map(symbol).collect();
        let mut text = String::new();
        for symbol in &symbols {
            outline(symbol, 0, &mut text);
        }
        if text.is_empty() {
            text = "no declarations found".into();
        }
        return Ok(Reply::new(text, json!({ "symbols": symbols })));
    }
    let position = json!({ "line": args.count("line")? - 1, "character": args.count("column")? - 1 });
    let at = json!({ "textDocument": document, "position": position });
    let mut lines = Lines::default();
    match name {
        "calls" => {
            let prepared = server.ask("textDocument/prepareCallHierarchy", &at)?;
            let Some(item) = prepared.get(0).cloned() else {
                return Ok(Reply::new(
                    "no function is declared at that line and column".into(),
                    json!({ "calls": [] }),
                ));
            };
            let incoming = args.text("direction").as_deref() != Some("outgoing");
            let method = if incoming { "callHierarchy/incomingCalls" } else { "callHierarchy/outgoingCalls" };
            let answer = server.ask(method, &json!({ "item": item }))?;
            let key = if incoming { "from" } else { "to" };
            let calls: Vec<Value> = answer
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|call| {
                    let other = &call[key];
                    let place = lines.place(&json!({ "uri": other["uri"], "range": other["selectionRange"] }))?;
                    let times = call["fromRanges"].as_array().map_or(0, Vec::len);
                    Some(json!({ "function": other["name"], "place": place, "times": times }))
                })
                .collect();
            let said = if incoming { "is called by" } else { "calls" };
            let mut text = format!("{} {said}:\n", item["name"].as_str().unwrap_or_default());
            for call in &calls {
                let place = &call["place"];
                text.push_str(&format!(
                    "  {} at {}:{} ({} times)\n",
                    call["function"].as_str().unwrap_or_default(),
                    place["file"].as_str().unwrap_or_default(),
                    place["line"],
                    call["times"]
                ));
            }
            if calls.is_empty() {
                text.push_str("  nothing\n");
            }
            Ok(Reply::new(text, json!({ "calls": calls })))
        }
        "definition" | "references" | "implementations" => {
            let method = match name {
                "implementations" => "textDocument/implementation".to_string(),
                _ => format!("textDocument/{name}"),
            };
            let params =
                json!({ "textDocument": document, "position": position, "context": { "includeDeclaration": true } });
            let answer = server.ask(&method, &params)?;
            let locations = match answer {
                Value::Array(list) => list,
                Value::Null => Vec::new(),
                one => vec![one],
            };
            let places: Vec<Value> = locations.iter().filter_map(|l| lines.place(l)).collect();
            let text = match places.is_empty() {
                true => format!("no {name} found there: is a name at that line and column?"),
                false => places
                    .iter()
                    .map(|p| {
                        format!(
                            "{}:{}:{}: {}\n",
                            p["file"].as_str().unwrap_or_default(),
                            p["line"],
                            p["column"],
                            p["text"].as_str().unwrap_or_default()
                        )
                    })
                    .collect(),
            };
            Ok(Reply::new(text, json!({ "places": places })))
        }
        "refactor" => {
            let kind = args.need("kind")?;
            let names: Vec<&str> = REFACTORS.iter().map(|(name, _)| *name).collect();
            let (_, how) = REFACTORS
                .iter()
                .find(|(name, _)| *name == kind)
                .ok_or_else(|| format!("`kind` is one of {}", names.join(", ")))?;
            let answer = match how.strip_prefix("tondo.") {
                Some(_) => {
                    let mut arguments = vec![document["uri"].clone(), position.clone()];
                    arguments.extend(args.text("argument").map(Value::from));
                    server.ask("workspace/executeCommand", &json!({ "command": how, "arguments": arguments }))?
                }
                None => {
                    // What goes up to a place is a selection.
                    let end = match (args.number("end_line"), args.number("end_column")) {
                        (Some(line), Some(column)) => json!({ "line": line - 1.0, "character": column - 1.0 }),
                        _ => position.clone(),
                    };
                    let range = json!({ "start": position, "end": end });
                    let context = json!({ "diagnostics": [], "triggerKind": 1 });
                    let params = json!({ "textDocument": document, "range": range, "context": context });
                    let actions = server.ask("textDocument/codeAction", &params)?;
                    let found = actions
                        .as_array()
                        .into_iter()
                        .flatten()
                        .find(|action| action["title"].as_str().is_some_and(|title| title.starts_with(how)));
                    found.cloned().ok_or(format!("`{kind}` does not apply at that line and column"))?
                }
            };
            if let Some(error) = answer["error"].as_str() {
                return Err(error.to_string());
            }
            let changes = answer["edit"]["changes"].as_object().ok_or("that refactor changes nothing there")?;
            written(changes)
        }
        "hover" => {
            let answer = server.ask("textDocument/hover", &at)?;
            let text = answer["contents"]["value"].as_str().unwrap_or("nothing is known there").to_string();
            Ok(Reply::new(text.clone(), json!({ "text": text })))
        }
        "complete" => {
            let answer = server.ask("textDocument/completion", &at)?;
            let items: Vec<Value> = answer["items"]
                .as_array()
                .into_iter()
                .flatten()
                .take(200)
                .map(|item| json!({ "label": item["label"], "detail": item["detail"] }))
                .collect();
            let mut text: String = items
                .iter()
                .map(|i| {
                    format!(
                        "{} {}\n",
                        i["label"].as_str().unwrap_or_default(),
                        i["detail"].as_str().unwrap_or_default()
                    )
                })
                .collect();
            if text.is_empty() {
                text = "nothing to complete there".into();
            }
            Ok(Reply::new(text, json!({ "items": items })))
        }
        _ => {
            let new_name = args.need("new_name")?;
            let mut params = at;
            params["newName"] = json!(new_name);
            let answer = server.ask("textDocument/rename", &params)?;
            let Some(changes) = answer["changes"].as_object() else {
                return Err("no declaration of the program is named there".into());
            };
            written(changes)
        }
    }
}

/// Writes the edits of an answer, by file: what changed.
fn written(changes: &serde_json::Map<String, Value>) -> Result<Reply, String> {
    let mut changed = Vec::new();
    for (uri, edits) in changes {
        let path = crate::lsp::uri_path(uri).ok_or_else(|| format!("cannot edit {uri}"))?;
        let mut text = std::fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let mut spans: Vec<(usize, usize, &str)> = edits
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|edit| {
                let start = offset(&text, &edit["range"]["start"])?;
                Some((start, offset(&text, &edit["range"]["end"])?, edit["newText"].as_str()?))
            })
            .collect();
        spans.sort_by_key(|(start, _, _)| std::cmp::Reverse(*start));
        for (start, end, replacement) in &spans {
            text.replace_range(start..end, replacement);
        }
        std::fs::write(&path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        changed.push(json!({ "file": relative(&path), "edits": spans.len() }));
    }
    let text =
        changed.iter().map(|c| format!("{}: {} edits\n", c["file"].as_str().unwrap_or_default(), c["edits"])).collect();
    Ok(Reply::new(text, json!({ "changed": changed })))
}

/// The refactors of the language server, by the name the tool gives them:
/// its command, or the start of its code action's title.
const REFACTORS: [(&str, &str); 13] = [
    ("signature", "tondo.signature"),
    ("move", "tondo.moveTo"),
    ("group", "tondo.group"),
    ("trait", "tondo.trait"),
    ("to_method", "tondo.toMethod"),
    ("to_function", "tondo.toFunction"),
    ("inline_alias", "tondo.inlineAlias"),
    ("if_match", "tondo.ifMatch"),
    ("extract_variable", "Extract into a variable"),
    ("extract_function", "Extract into a function"),
    ("extract_constant", "Extract into a constant"),
    ("inline_call", "Inline this call"),
    ("delete", "Delete `"),
];

/// The lines of the files places are in, read once.
#[derive(Default)]
struct Lines(HashMap<PathBuf, String>);

impl Lines {
    /// An LSP location as the tools give places: from 1, with its line.
    fn place(&mut self, location: &Value) -> Option<Value> {
        let path = crate::lsp::uri_path(location["uri"].as_str()?)?;
        let range = &location["range"];
        let line = range["start"]["line"].as_u64()?;
        let text = self.0.entry(path.clone()).or_insert_with(|| std::fs::read_to_string(&path).unwrap_or_default());
        let source = text.lines().nth(line as usize).unwrap_or_default().trim();
        Some(json!({
            "file": relative(&path),
            "line": line + 1,
            "column": range["start"]["character"].as_u64()? + 1,
            "end_line": range["end"]["line"].as_u64()? + 1,
            "end_column": range["end"]["character"].as_u64()? + 1,
            "text": source,
        }))
    }
}

/// The byte offset of an LSP position whose column counts characters.
fn offset(text: &str, position: &Value) -> Option<usize> {
    let line = position["line"].as_u64()? as usize;
    let column = position["character"].as_u64()? as usize;
    let start = match line {
        0 => 0,
        _ => text.match_indices('\n').nth(line - 1)?.0 + 1,
    };
    let rest = &text[start..];
    let rest = &rest[..rest.find('\n').unwrap_or(rest.len())];
    Some(start + rest.char_indices().nth(column).map_or(rest.len(), |(i, _)| i))
}

/// A path as given relative to the server's directory, when it is inside.
fn relative(path: &Path) -> String {
    let here = std::env::current_dir().ok().and_then(|dir| dir.canonicalize().ok());
    match here.as_deref().and_then(|here| path.strip_prefix(here).ok()) {
        Some(inside) => inside.display().to_string(),
        None => path.display().to_string(),
    }
}

/// A document or workspace symbol, as `symbols` gives it.
fn symbol(value: &Value) -> Value {
    let kind = match value["kind"].as_u64().unwrap_or(0) {
        12 => "function",
        6 => "method",
        23 => "type",
        10 => "enum",
        11 => "trait",
        14 => "const",
        8 => "field",
        22 => "variant",
        _ => "binding",
    };
    let (path, start) = match value.get("location") {
        Some(location) => {
            (crate::lsp::uri_path(location["uri"].as_str().unwrap_or_default()), &location["range"]["start"])
        }
        None => (None, &value["selectionRange"]["start"]),
    };
    let mut item = json!({
        "name": value["name"],
        "kind": kind,
        "line": start["line"].as_u64().unwrap_or(0) + 1,
        "column": start["character"].as_u64().unwrap_or(0) + 1,
    });
    if let Some(path) = path {
        item["file"] = json!(relative(&path));
    }
    if let Some(children) = value["children"].as_array().filter(|c| !c.is_empty()) {
        item["children"] = json!(children.iter().map(symbol).collect::<Vec<_>>());
    }
    item
}

fn outline(symbol: &Value, depth: usize, text: &mut String) {
    let file = symbol["file"].as_str().map(|f| format!("{f}:")).unwrap_or_default();
    text.push_str(&format!(
        "{:indent$}{} {} {file}{}:{}\n",
        "",
        symbol["kind"].as_str().unwrap_or_default(),
        symbol["name"].as_str().unwrap_or_default(),
        symbol["line"],
        symbol["column"],
        indent = depth * 2
    ));
    for child in symbol["children"].as_array().into_iter().flatten() {
        outline(child, depth + 1, text);
    }
}

/// A tool that is a command of `tondo`: its arguments, and its output as
/// the result.
fn command(name: &str, args: &Args, fetch_sources: bool) -> Result<Reply, String> {
    let mut argv: Vec<String> = Vec::new();
    let mut push = |items: &[&str]| argv.extend(items.iter().map(|s| s.to_string()));
    let option = |argv: &mut Vec<String>, flag: &str, key: &str| {
        if let Some(value) = args.text(key) {
            argv.extend([flag.to_string(), value]);
        }
    };
    let switch = |argv: &mut Vec<String>, flag: &str, key: &str| {
        if args.flag(key) {
            argv.push(flag.to_string());
        }
    };
    let building = |argv: &mut Vec<String>| {
        switch(argv, "--timings", "timings");
        switch(argv, "--static", "static");
        switch(argv, "--debug", "debug");
        option(argv, "--target", "target");
        option(argv, "--cpu", "cpu");
        switch(argv, "--no-logpoints", "no_logpoints");
        switch(argv, "--no-lifetimes", "no_lifetimes");
        for library in args.list("link") {
            argv.extend(["--link".to_string(), library]);
        }
    };
    let path = args.path().display().to_string();
    let mut timeout = None;
    // The tests' report, besides what `tondo test` prints for people, and
    // their coverage.
    let report = crate::driver::temporary("mcp-report");
    let coverage = crate::driver::temporary("mcp-coverage");
    match name {
        "format" => {
            push(&["fmt", "--json"]);
            switch(&mut argv, "--check", "check");
            switch(&mut argv, "--recursive", "recursive");
            let files = args.list("files");
            if files.is_empty() {
                return Err("give `files`: the .to files or directories to format".into());
            }
            argv.extend(files);
        }
        "compact" => {
            push(&["fmt", "--compact", &args.need("file")?]);
            switch(&mut argv, "--recursive", "recursive");
        }
        "model" => push(&["model", &path, &args.need("function")?, "--json"]),
        "expand" => push(&["expand", &path, "--json"]),
        "api" => {
            push(&["api"]);
            argv.extend(args.text("module"));
            switch(&mut argv, "--private", "private");
            switch(&mut argv, "--list", "list");
            option(&mut argv, "--search", "search");
            option(&mut argv, "--project", "project");
        }
        "guide" => {
            push(&["guide"]);
            argv.extend(args.text("topic"));
            switch(&mut argv, "--list", "list");
            switch(&mut argv, "--skill", "skill");
        }
        "build" => {
            push(&["build", "--json"]);
            switch(&mut argv, "--library", "library");
            argv.push(path);
            option(&mut argv, "--output", "output");
            switch(&mut argv, "--strip", "strip");
            switch(&mut argv, "--no-source-links", "no_source_links");
            building(&mut argv);
        }
        "run" => {
            push(&["run", &path]);
            building(&mut argv);
            // Recorded, for `debug_start` with `replay`.
            if let Some(dir) = args.text("record") {
                argv.extend(["--record".into(), dir]);
            }
            if let Some(last) = args.text("last") {
                argv.extend(["--last".into(), last]);
            }
            if let Some(hold) = args.text("hold") {
                argv.extend(["--hold".into(), hold]);
            }
            let program_args = args.list("args");
            if !program_args.is_empty() {
                argv.push("--".into());
                argv.extend(program_args);
            }
            timeout = Some(args.number("timeout").unwrap_or(60.0).clamp(0.1, 86_400.0));
        }
        "test" => {
            push(&["test", &path]);
            match args.flag("list") {
                // The list is its own report.
                true => push(&["--list", "--test-format", "json"]),
                false => push(&["--report", &format!("json={}", report.display())]),
            }
            if args.flag("coverage") {
                push(&["--coverage", "--report", &format!("coverage={}", coverage.display())]);
            }
            option(&mut argv, "--filter", "filter");
            option(&mut argv, "--glob", "glob");
            option(&mut argv, "--exact", "exact");
            option(&mut argv, "--affected", "affected");
            switch(&mut argv, "--lock-order", "lock_order");
            switch(&mut argv, "--heap-check", "heap_check");
            switch(&mut argv, "--checks", "checks");
            switch(&mut argv, "--models", "models");
            option(&mut argv, "--schedules", "schedules");
            switch(&mut argv, "--library", "library");
            switch(&mut argv, "--update-snapshots", "update_snapshots");
            // Benchmarks, measured and compared (testing 10.4).
            switch(&mut argv, "--bench", "bench");
            if let Some(seconds) = args.number("bench_time") {
                argv.extend(["--bench-time".to_string(), seconds.to_string()]);
            }
            option(&mut argv, "--save-baseline", "save_baseline");
            option(&mut argv, "--baseline", "baseline");
            option(&mut argv, "--against", "against");
            option(&mut argv, "--compiler", "compiler");
            switch(&mut argv, "--same", "same");
            if let Some(percent) = args.number("max_regression") {
                argv.extend(["--max-regression".to_string(), percent.to_string()]);
            }
            option(&mut argv, "--regression-by", "regression_by");
            if let Some(count) = args.number("layouts") {
                argv.extend(["--layouts".to_string(), count.to_string()]);
            }
            // A search for inputs that fail, for so many seconds (testing 10.6).
            if let Some(seconds) = args.number("fuzz") {
                argv.extend(["--fuzz".to_string(), "--fuzz-time".to_string(), seconds.to_string()]);
            }
            building(&mut argv);
            argv.extend(args.list("flags"));
        }
        "test_bisect" => {
            push(&["test", &path, "--bisect", &args.need("good")?, "--json"]);
            option(&mut argv, "--filter", "filter");
            option(&mut argv, "--exact", "exact");
            // Where a benchmark regressed, and with what tondo each commit
            // measures (testing 10.8).
            switch(&mut argv, "--bench", "bench");
            if let Some(percent) = args.number("max_regression") {
                argv.extend(["--max-regression".to_string(), percent.to_string()]);
            }
            option(&mut argv, "--regression-by", "regression_by");
            if let Some(seconds) = args.number("bench_time") {
                argv.extend(["--bench-time".to_string(), seconds.to_string()]);
            }
            option(&mut argv, "--bisect-with", "bisect_with");
        }
        "doc_test" => {
            push(&["doc-test"]);
            option(&mut argv, "--edition", "edition");
            argv.push(args.need("file")?);
        }
        "bind" => {
            push(&["bind", "--json"]);
            argv.extend(args.list("headers"));
            option(&mut argv, "--package", "package");
            for library in args.list("libraries") {
                argv.extend(["--library".to_string(), library]);
            }
            option(&mut argv, "--project", "project");
            option(&mut argv, "--output", "output");
            for dir in args.list("include") {
                argv.extend(["-I".to_string(), dir]);
            }
            for define in args.list("define") {
                argv.extend(["-D".to_string(), define]);
            }
            if args.flag("included") {
                argv.push("--included".to_string());
            }
            option(&mut argv, "--fails", "fails");
            for id in args.list("ids") {
                argv.extend(["--id".to_string(), id]);
            }
        }
        "update" => {
            push(&["update", "--json"]);
            argv.extend(args.text("project"));
            argv.extend(args.list("dependencies"));
        }
        "target_pack" => {
            push(&["target", "pack", "--json"]);
            argv.extend(args.text("dir"));
        }
        "clean" => {
            push(&["clean", "--json"]);
            switch(&mut argv, "--all", "all");
            switch(&mut argv, "--list", "list");
        }
        "setup" => {
            push(&["setup", "--json"]);
            option(&mut argv, "--vsix", "vsix");
        }
        "version" => push(&["version", "--json"]),
        "size" => {
            push(&["size", &path, "--json"]);
            switch(&mut argv, "--tests", "tests");
            option(&mut argv, "--function", "function");
            option(&mut argv, "--top", "top");
            option(&mut argv, "--against", "against");
            switch(&mut argv, "--strip", "strip");
            switch(&mut argv, "--static", "static");
            switch(&mut argv, "--debug", "debug");
            option(&mut argv, "--target", "target");
            option(&mut argv, "--cpu", "cpu");
            switch(&mut argv, "--no-logpoints", "no_logpoints");
            switch(&mut argv, "--no-lifetimes", "no_lifetimes");
        }
        "dump_plugin" => push(&["dump", "plugin", &args.need("debugger")?, "--json"]),
        "profile_show" => {
            push(&["profile", "show", &args.need("file")?, "--json"]);
            option(&mut argv, "--top", "top");
            switch(&mut argv, "--lines", "lines");
            option(&mut argv, "--sample", "sample");
            option(&mut argv, "--html", "html");
        }
        "ps" => {
            push(&["ps", "--json"]);
            option(&mut argv, "--via", "via");
        }
        "add_dependency" => {
            push(&["add", &args.need("alias")?, "--json"]);
            for key in ["path", "git", "tag", "branch", "rev", "url", "sha256", "project"] {
                option(&mut argv, &format!("--{key}"), key);
            }
            switch(&mut argv, "--dev", "dev");
        }
        "remove_dependency" => {
            push(&["remove", &args.need("alias")?, "--json"]);
            option(&mut argv, "--project", "project");
        }
        "counters" => {
            let count = args.number("count").unwrap_or(1.0).max(1.0).to_string();
            push(&["counters", &args.need("program")?, "--json", "--count", &count]);
            option(&mut argv, "--interval", "interval");
            option(&mut argv, "--via", "via");
        }
        "trace" => {
            push(&["trace", "--json"]);
            argv.extend(args.text("program"));
            option(&mut argv, "--via", "via");
            option(&mut argv, "--duration", "duration");
            option(&mut argv, "--output", "output");
            let started = args.list("command");
            if !started.is_empty() {
                argv.push("--".into());
                argv.extend(started);
            }
        }
        "dump" => {
            push(&["dump", &args.need("program")?, "--json"]);
            option(&mut argv, "--output", "output");
            option(&mut argv, "--via", "via");
        }
        "dump_diff" => push(&["dump", "diff", &args.need("first")?, &args.need("second")?, "--json"]),
        "dump_trend" => push(&["dump", "trend", &args.need("dir")?, "--json"]),
        "dump_group" => {
            push(&["dump", "group", &args.need("dir")?, "--json"]);
            if let Some(since) = args.text("since") {
                push(&["--since", &since]);
            }
        }
        "unreached" => push(&["check", &path, "--unreached", "--json"]),
        "api_diff" => {
            push(&["api", "--diff", &args.need("rev")?, "--project", &path, "--json"]);
        }
        "dump_serve" => push(&["dump", "serve", &args.need("dir")?, "--output", &args.need("output")?]),
        "dump_issue" => push(&["dump", "issue", &args.need("dir")?, &args.need("signature")?]),
        "dump_report" => push(&["dump", "report", &args.need("file")?, "--output", &args.need("output")?]),
        "dump_redact" => push(&["dump", "redact", &args.need("file")?, &args.need("output")?]),
        "blocked" => push(&["blocked", &args.need("program")?, "--json"]),
        "requests" => push(&["requests", &args.need("program")?, "--json"]),
        "eval" => {
            push(&["eval", &args.need("program")?, &args.need("expression")?]);
            match args.text("every") {
                // Repeated, a line each time, and never for ever.
                Some(every) => {
                    let count = args.text("count").unwrap_or("5".to_string());
                    push(&["--every", &every, "--count", &count]);
                }
                None => push(&["--json"]),
            }
        }
        "values" => {
            push(&["values", &args.need("program")?, &args.need("file")?, "--json"]);
            if let Some(seconds) = args.text("seconds") {
                push(&["--for", &seconds]);
            }
        }
        "dump_test" => {
            push(&["dump", "test", &args.need("file")?, "--json"]);
            option(&mut argv, "--frame", "frame");
            switch(&mut argv, "--bench", "bench");
            option(&mut argv, "--function", "function");
            option(&mut argv, "--at", "at");
            option(&mut argv, "--project", "project");
        }
        "dump_core" => {
            push(&["dump", "core", &args.need("core")?, "--json"]);
            if let Some(executable) = args.text("executable") {
                push(&["--executable", &executable]);
            }
            if let Some(output) = args.text("output") {
                push(&["--output", &output]);
            }
        }
        "logpoint" => {
            push(&["logpoint", &args.need("program")?, &args.need("place")?]);
            if let Some(text) = args.text("text") {
                push(&[&text]);
            }
            if let Some(condition) = args.text("if") {
                push(&["--if", &condition]);
            }
            if let Some(dump) = args.text("dump") {
                push(&["--dump", &dump]);
            }
            if let Some(stop) = args.number("stop") {
                push(&["--stop", &stop.to_string()]);
            }
            if let Some(request) = args.text("request") {
                push(&["--request", &request]);
            }
            let seconds = args.text("seconds").unwrap_or_else(|| "10".to_string());
            push(&["--max", &args.text("max").unwrap_or_else(|| "20".to_string()), "--for", &seconds, "--json"]);
        }
        "source" => {
            push(&["source", &args.need("file")?, "--from", &args.need("from")?, "--json"]);
            if args.flag("fetch_sources") {
                if !fetch_sources {
                    return Err("Git access requires starting `tondo mcp --fetch-sources` for trusted builds".into());
                }
                push(&["--fetch-sources"]);
            }
            if let Some(line) = args.text("line") {
                push(&["--line", &line]);
            }
        }
        "dump_read" => {
            push(&["dump", "read", &args.need("file")?]);
            match args.text("view").as_deref().unwrap_or("summary") {
                "summary" => {}
                "task" => push(&["task", &args.need("task")?]),
                "object" => push(&["object", &args.need("address")?]),
                "find" => push(&["find", &args.need("text")?]),
                view @ ("locals" | "print") => {
                    push(&[view]);
                    if view == "print" {
                        push(&[&args.need("path")?]);
                    }
                    if let Some(task) = args.text("task") {
                        push(&[&task]);
                        if let Some(frame) = args.text("frame") {
                            push(&[&frame]);
                        }
                    }
                }
                view @ ("why" | "tasks" | "stacks" | "requests" | "events" | "sources" | "heap" | "objects") => {
                    push(&[view])
                }
                other => {
                    return Err(format!(
                        "no view `{other}`: summary, why, tasks, stacks, requests, events, sources, task, locals, print, find, heap, objects or object"
                    ));
                }
            }
            push(&["--json"]);
        }
        _ => unreachable!("every tool has its command"),
    }
    let stdin = args.text("stdin").filter(|_| name == "run");
    let mut ran = execute(&argv, stdin, timeout.map(Duration::from_secs_f64))?;
    // A program's failure is data, and text a person reads (toolchain 7.5).
    let failure = match name == "run" {
        true => {
            let (failure, stderr) = failure_of(&ran.stderr);
            ran.stderr = stderr;
            failure
        }
        false => None,
    };
    // What the command gives as JSON is the result's data.
    let json = !matches!(name, "compact" | "api" | "guide" | "run" | "test" | "doc_test")
        && !(name == "eval" && args.text("every").is_some())
        || (name == "test" && args.flag("list"));
    // The result of a program, of its tests or of a check is what it
    // reports, not a failure of the tool.
    let reported = matches!(name, "run" | "test" | "doc_test")
        || (name == "format" && args.flag("check"))
        || (name == "api_diff" && serde_json::from_str::<Value>(&ran.stdout).is_ok_and(|diff| diff["breaks"] == true));
    let mut structured = json!({ "exit_code": ran.code, "stdout": ran.stdout, "stderr": ran.stderr });
    if ran.timed_out {
        structured["timed_out"] = json!(true);
    }
    if let Some(failure) = failure {
        structured["panic"] = failure;
    }
    if name == "test"
        && let Some(parsed) = std::fs::read(&report).ok().and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
    {
        structured["report"] = parsed;
        let _ = std::fs::remove_file(&report);
    }
    if name == "test"
        && let Some(parsed) =
            std::fs::read(&coverage).ok().and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
    {
        structured["coverage"] = parsed;
        let _ = std::fs::remove_file(&coverage);
    }
    if json {
        let parsed = serde_json::from_str::<Value>(&ran.stdout).ok().or_else(|| {
            ran.stdout.lines().map(serde_json::from_str::<Value>).collect::<Result<Vec<_>, _>>().ok().map(Value::from)
        });
        if let Some(parsed) = parsed.filter(|_| !ran.stdout.trim().is_empty()) {
            structured["report"] = parsed;
            structured.as_object_mut().expect("object").remove("stdout");
        }
    }
    let mut text = match (ran.stdout.trim().is_empty(), ran.stderr.trim().is_empty()) {
        (false, false) => format!("stdout:\n{}\nstderr:\n{}\n", ran.stdout.trim_end(), ran.stderr.trim_end()),
        (false, true) => format!("{}\n", ran.stdout.trim_end()),
        (true, false) => format!("{}\n", ran.stderr.trim_end()),
        (true, true) => "done, printing nothing\n".into(),
    };
    match (ran.timed_out, ran.code) {
        (true, _) => {
            text.push_str(&format!("timed out after {} seconds, and was ended\n", timeout.unwrap_or_default()))
        }
        (false, Some(0)) if name != "run" => {}
        (false, Some(code)) => text.push_str(&format!("exit code {code}\n")),
        (false, None) => text.push_str("ended by a signal\n"),
    }
    let error = !reported && (ran.timed_out || ran.code != Some(0));
    Ok(Reply { text, structured, error })
}

struct Ran {
    code: Option<i32>,
    stdout: String,
    stderr: String,
    timed_out: bool,
}

/// The tool `profile`: profiles a program, a running one, a test or the
/// benchmarks of a project, then reads each profile it wrote.
fn profile(args: &Args) -> Result<Reply, String> {
    let kind = args.text("kind").unwrap_or_else(|| "cpu".into());
    if !matches!(kind.as_str(), "cpu" | "instructions" | "memory" | "tasks") {
        return Err(format!("no profile of `{kind}`: cpu, instructions, memory or tasks"));
    }
    let top = args.number("top").map_or(15, |n| n.max(1.0) as usize);
    let path = args.path().display().to_string();
    let mut argv: Vec<String> = Vec::new();
    // Whether a program profiled for its tasks stood still for it.
    let mut stopped = None;
    let mut empty = None;
    let mut cut = None;
    let (profiles, base): (Vec<PathBuf>, PathBuf) = if args.text("test").is_some() || args.flag("bench") {
        if kind == "tasks" {
            return Err("tests are profiled for cpu, instructions or memory".into());
        }
        argv.extend([
            "test".into(),
            path.clone(),
            "--profile".into(),
            kind.clone(),
            "--test-format".into(),
            "json".into(),
        ]);
        if let Some(test) = args.text("test") {
            argv.extend(["--exact".into(), test]);
        }
        if args.flag("bench") {
            argv.push("--bench".into());
        }
        let limit = Duration::from_secs(600);
        let ran = execute(&argv, None, Some(limit))?;
        let report: Value = serde_json::from_str(&ran.stdout).map_err(|_| why_failed(&argv, &ran, limit))?;
        let dir = PathBuf::from(&path);
        let written = report["profiles"].as_array().cloned().unwrap_or_default();
        (written.iter().filter_map(|p| Some(dir.join(p["profile"].as_str()?))).collect(), dir)
    } else {
        let output = crate::driver::temporary(&format!("mcp-{kind}")).with_extension("pprof");
        argv.extend([
            "profile".into(),
            format!("--{kind}"),
            "--output".into(),
            output.display().to_string(),
            "--json".into(),
        ]);
        let duration = args.number("duration");
        if let Some(seconds) = duration {
            argv.extend(["--duration".into(), seconds.to_string()]);
        }
        match args.text("program") {
            Some(program) => argv.push(program),
            None => {
                argv.extend(["--".into(), path.clone()]);
                argv.extend(args.list("args"));
            }
        }
        let limit = Duration::from_secs_f64(duration.map_or(120.0, |d| d + 60.0));
        let ran = execute(&argv, None, Some(limit))?;
        if ran.code != Some(0) {
            return Err(why_failed(&argv, &ran, limit));
        }
        // A program that did not stand still for its tasks to be seen, or
        // that took no sample, and why: the profile's line of JSON, after
        // what the program wrote.
        let told: Value = ran
            .stdout
            .lines()
            .rev()
            .find_map(|line| {
                serde_json::from_str::<Value>(line).ok().filter(|told| told["format"] == "tondo-profile-0.1/1")
            })
            .unwrap_or(Value::Null);
        stopped = told["stopped"].as_bool();
        empty = told["no_samples"].as_str().map(str::to_string);
        cut = ran.stderr.lines().find(|line| line.contains(crate::profile::CUT)).map(str::to_string);
        let base = if Path::new(&path).is_dir() {
            PathBuf::from(&path)
        } else {
            Path::new(&path).parent().unwrap_or(Path::new(".")).to_path_buf()
        };
        (vec![output], base)
    };
    if profiles.is_empty() {
        return Err(
            "nothing was sampled: the program or the tests ended before the first millisecond of processor time".into(),
        );
    }
    let mut summaries = Vec::new();
    let mut text = String::new();
    if stopped == Some(false) {
        text.push_str(&format!("{}\n", crate::profile::NOT_STOPPED));
    }
    if let Some(cut) = &cut {
        text.push_str(&format!("{}\n", cut.trim_start_matches("tondo: ")));
    }
    if let Some(empty) = &empty {
        text.push_str(&format!("no sample: {empty}\n"));
    }
    for file in &profiles {
        let read = crate::profile::read(file)?;
        let hot = crate::profile::hot(&read, None)?;
        let remarks = crate::profile::remarks(&read, &base);
        let mut summary = crate::profile::summary(file, &read, &hot, top, &base, &remarks);
        if let Some(stopped) = stopped {
            summary["stopped"] = json!(stopped);
        }
        text.push_str(&format!(
            "{} of {}, {} in all\n",
            hot.kind,
            file.display(),
            crate::profile::amount(hot.total, &hot.unit)
        ));
        for (file, line, function, flat, _) in hot.lines.iter().take(top) {
            let share = *flat as f64 * 100.0 / hot.total.max(1) as f64;
            let code = summary["lines"]
                .as_array()
                .and_then(|lines| lines.iter().find(|l| l["file"] == *file && l["line"] == *line)?["source"].as_str());
            text.push_str(&format!("{share:5.1}%  {file}:{line} in {function}  {}\n", code.unwrap_or_default()));
            if let Some(said) = remarks.as_ref().ok().and_then(|remarks| remarks.get(&(file.clone(), *line))) {
                text.push_str(&crate::profile::remarks_text(said, function, "        "));
            }
        }
        if let Err(why) = &remarks {
            text.push_str(&format!("what the compiler made of each line is not shown: {why}\n"));
        }
        summaries.push(summary);
    }
    Ok(Reply::new(text, json!({ "profiles": summaries })))
}

/// The failure that a program run with `TONDO_PANIC_FORMAT=json` wrote to
/// its standard error (toolchain 7.5), the one it ended with rather than
/// one a `recover` stopped or one suppressed while unwinding, and the error
/// output with each such line as the text a person reads.
fn failure_of(stderr: &str) -> (Option<Value>, String) {
    let mut found = None;
    let mut text = String::new();
    for line in stderr.split_inclusive('\n') {
        let report = serde_json::from_str::<Value>(line.trim_end()).ok().filter(|v| v["format"] == "tondo-panic-0.1/1");
        match report {
            Some(report) => {
                text.push_str(&report_text(&report));
                if report["recovered"] != true && report["suppressed"] != true {
                    found.get_or_insert(report);
                }
            }
            None => text.push_str(line),
        }
    }
    (found, text)
}

/// A failure of `tondo-panic-0.1/1` as the program would have written it.
fn report_text(report: &Value) -> String {
    let field = |key: &str| report[key].as_str().unwrap_or_default();
    let place = |source: &Value| match (source["file"].as_str(), source["line"].as_u64(), source["column"].as_u64()) {
        (Some(file), Some(line), Some(column)) => format!("{file}:{line}:{column}"),
        _ => String::new(),
    };
    let mut text = match field("kind") {
        "error" => return format!("error: {}\n", field("message")),
        "fault" => format!("fatal: {}: {}", field("name"), field("message")),
        _ => {
            let mut text = match report["suppressed"] == true {
                true => format!("suppressed while unwinding: panic[{}]: ", field("code")),
                false => format!("panic[{}]: ", field("code")),
            };
            if let Some(name) = report["name"].as_str() {
                text.push_str(&format!("{name}: "));
            }
            text.push_str(field("message"));
            if report["name"].is_null()
                && let Some(data) = report["data"].as_object()
            {
                for (key, value) in data {
                    let shown = value.as_str().map_or_else(|| value.to_string(), str::to_string);
                    text.push_str(&format!("\n  {key}: {shown}"));
                }
            }
            text.push_str(&format!("\n --> {}", place(&report["source"])));
            text
        }
    };
    let mut task = None;
    for frame in report["stack"].as_array().into_iter().flatten() {
        let this = frame["task"].as_u64().unwrap_or(0);
        if task != Some(this) {
            text.push_str(if this == 0 { "\nstack:" } else { "\nin a task spawned at:" });
            task = Some(this);
        }
        text.push_str(&format!("\n  {}  {}", frame["function"].as_str().unwrap_or_default(), place(&frame["source"])));
        if let Some(times) = frame["times"].as_u64().filter(|&t| t > 1) {
            text.push_str(&format!("  ({times} times)"));
        }
    }
    text.push('\n');
    text
}

/// Runs `tondo` with arguments, in a process group of its own that a
/// timeout ends whole.
fn execute(argv: &[String], stdin: Option<String>, timeout: Option<Duration>) -> Result<Ran, String> {
    use std::os::unix::process::CommandExt;
    let mut command = Command::new(tondo()?);
    // A program's failure comes as data (toolchain 7.5).
    let running = argv.first().is_some_and(|command| command == "run");
    if running {
        command.env("TONDO_PANIC_FORMAT", "json");
    }
    // A program's time counts from when it is built: `tondo run` closes the
    // end of this pipe it has then, and its only reader sees the end.
    let mut ends = [-1; 2];
    let built = running && unsafe { libc::pipe(ends.as_mut_ptr()) } == 0;
    if built {
        let [read, write] = ends;
        unsafe { libc::fcntl(read, libc::F_SETFD, libc::FD_CLOEXEC) };
        unsafe { libc::fcntl(write, libc::F_SETFD, libc::FD_CLOEXEC) };
        command.env("TONDO_RUN_STARTS", write.to_string());
        // Only that child has it: what this server starts at once does not.
        unsafe {
            command.pre_exec(move || {
                libc::fcntl(write, libc::F_SETFD, 0);
                Ok(())
            })
        };
    }
    let mut child = command
        .args(argv)
        .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(|e| format!("cannot run tondo {}: {e}", argv.join(" ")))?;
    if let (Some(input), Some(mut pipe)) = (stdin, child.stdin.take()) {
        std::thread::spawn(move || pipe.write_all(input.as_bytes()));
    }
    let stdout = drain(child.stdout.take().expect("piped"));
    let stderr = drain(child.stderr.take().expect("piped"));
    let program = built.then(|| {
        unsafe { libc::close(ends[1]) };
        drain(unsafe { <std::fs::File as std::os::fd::FromRawFd>::from_raw_fd(ends[0]) })
    });
    let mut start = program.is_none().then(Instant::now);
    let (status, timed_out) = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break (status, false);
        }
        if start.is_none() && program.as_ref().is_some_and(|reading| reading.is_finished()) {
            start = Some(Instant::now());
        }
        if timeout.is_some_and(|limit| start.is_some_and(|start| start.elapsed() >= limit)) {
            unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
            break (child.wait().map_err(|e| e.to_string())?, true);
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let text = |handle: std::thread::JoinHandle<Vec<u8>>| bounded(handle.join().unwrap_or_default());
    Ok(Ran { code: status.code(), stdout: text(stdout), stderr: text(stderr), timed_out })
}

/// Why a command that failed did: the message of the error it wrote as
/// JSON, with `--json`, what it wrote to its error output, or how it ended.
fn why_failed(argv: &[String], ran: &Ran, limit: Duration) -> String {
    let envelope = ran.stdout.lines().rev().find_map(|line| serde_json::from_str::<Value>(line).ok());
    let message = envelope.as_ref().and_then(|e| e["message"].as_str()).unwrap_or_default();
    let command = format!("`tondo {}`", argv.join(" "));
    match (message.trim(), ran.stderr.trim()) {
        ("", "") if ran.timed_out => format!("{command} took more than {} s, and was ended", limit.as_secs()),
        ("", "") => match ran.code {
            Some(code) => format!("{command} ended with exit code {code}, and said nothing"),
            None => format!("{command} was ended by a signal, and said nothing"),
        },
        ("", stderr) => stderr.to_string(),
        (message, _) => message.to_string(),
    }
}

/// Reads a stream to its end on a thread of its own.
fn drain(mut stream: impl Read + Send + 'static) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stream.read_to_end(&mut bytes);
        bytes
    })
}

fn bounded(bytes: Vec<u8>) -> String {
    let text = String::from_utf8_lossy(&bytes);
    if text.len() <= LIMIT {
        return text.into_owned();
    }
    let cut = (0..=LIMIT).rev().find(|&i| text.is_char_boundary(i)).unwrap_or(0);
    format!("{}\n… {} more bytes", &text[..cut], text.len() - cut)
}

/// A program a session keeps running, live: what it printed, and how much
/// of it a tool read.
/// How long the end of a session's output may stay without a newline and
/// still be a line being written, rather than a prompt, which nothing else
/// tells apart.
const PROMPT: Duration = Duration::from_millis(100);

/// Whether what a stream holds from `from` ends in a line still written,
/// which an answer waits for, so as not to stop in its middle and the next
/// start there: its end has no newline, it changed `still` ago, less than a
/// prompt stays as it is, and the program runs.
fn unfinished(bytes: &[u8], from: usize, still: Duration, ended: bool) -> bool {
    bytes.len() > from && bytes.last() != Some(&b'\n') && still < PROMPT && !ended
}

/// Where an answer ends in what a stream holds from `from`: after its last
/// newline while a line is still written there; at its end once that end
/// stayed as it is for as long as a prompt does, or the program ended.
fn answer_end(bytes: &[u8], from: usize, still: Duration, ended: bool) -> usize {
    let from = from.min(bytes.len());
    match still < PROMPT && !ended {
        true => bytes[from..].iter().rposition(|&byte| byte == b'\n').map_or(from, |at| from + at + 1),
        false => bytes.len(),
    }
}

struct Run {
    child: Child,
    stdout: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    stderr: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    read: (usize, usize),
    watch: bool,
    status: Option<std::process::ExitStatus>,
}

impl Run {
    fn lengths(&self) -> (usize, usize) {
        let length = |buffer: &std::sync::Mutex<Vec<u8>>| buffer.lock().unwrap_or_else(|e| e.into_inner()).len();
        (length(&self.stdout), length(&self.stderr))
    }

    /// What the program printed since the last time, after waiting up to
    /// `wait` for something new, and whether it runs.
    fn heard(&mut self, id: &str, wait: Duration) -> Reply {
        let deadline = Instant::now() + wait;
        loop {
            if self.status.is_none() {
                self.status = self.child.try_wait().ok().flatten();
            }
            if self.lengths() != self.read || self.status.is_some() || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        // A line still written waits for its end (`unfinished`).
        let unfinished = |buffer: &std::sync::Mutex<Vec<u8>>, from: usize, still: Duration, ended: bool| {
            unfinished(&buffer.lock().unwrap_or_else(|e| e.into_inner()), from, still, ended)
        };
        let (cap, mut seen, mut still) = (Instant::now() + Duration::from_secs(1), self.lengths(), Instant::now());
        while (unfinished(&self.stdout, self.read.0, still.elapsed(), self.status.is_some())
            || unfinished(&self.stderr, self.read.1, still.elapsed(), self.status.is_some()))
            && Instant::now() < cap
        {
            std::thread::sleep(Duration::from_millis(10));
            self.status = self.child.try_wait().ok().flatten();
            if self.lengths() != seen {
                (seen, still) = (self.lengths(), Instant::now());
            }
        }
        let (still, ended) = (still.elapsed(), self.status.is_some());
        // A last moment for what the program wrote as it ended.
        if self.status.is_some() {
            std::thread::sleep(Duration::from_millis(50));
        }
        let take = |buffer: &std::sync::Mutex<Vec<u8>>, from: usize| {
            let bytes = buffer.lock().unwrap_or_else(|e| e.into_inner());
            let from = from.min(bytes.len());
            let end = answer_end(&bytes, from, still, ended);
            (bounded(bytes[from..end].to_vec()), end)
        };
        let (stdout, out_end) = take(&self.stdout, self.read.0);
        let (stderr, err_end) = take(&self.stderr, self.read.1);
        let (failure, stderr) = failure_of(&stderr);
        self.read = (out_end, err_end);
        let code = self.status.and_then(|status| status.code());
        let mut text = match (stdout.is_empty(), stderr.is_empty()) {
            (false, false) => format!("stdout:\n{stdout}stderr:\n{stderr}"),
            (false, true) => stdout.clone(),
            (true, false) => stderr.clone(),
            (true, true) => String::new(),
        };
        match self.status {
            None => text.push_str(&format!("{id} runs\n")),
            Some(_) => {
                text.push_str(&format!("{id} ended, exit code {}\n", code.map_or("none".into(), |c| c.to_string())))
            }
        }
        let mut structured = json!({ "session": id, "pid": self.child.id(), "stdout": stdout, "stderr": stderr,
            "running": self.status.is_none(), "exit_code": code });
        if let Some(failure) = failure {
            structured["panic"] = failure;
        }
        Reply::new(text, structured)
    }

    fn stop(&mut self) {
        if self.status.is_none() {
            unsafe { libc::kill(-(self.child.id() as i32), libc::SIGKILL) };
            self.status = self.child.wait().ok();
        }
    }
}

/// A debugging session: `tondo debug --json`, which prints the debugger's
/// answers and events as lines of JSON among the program's own output.
struct Session {
    child: Child,
    lines: mpsc::Receiver<String>,
    errors: Option<std::thread::JoinHandle<Vec<u8>>>,
    /// It ran before, and says what happens to it also while no command waits
    /// for an answer.
    attached: bool,
    /// The program runs, and the debugger waits for it to stop.
    running: bool,
    ended: bool,
    /// Why, where its connection to the program ended (`via`) and not the program.
    lost: Option<String>,
}

/// What a session said: the debugger's answers and events, and what the
/// program printed.
struct Heard {
    said: Vec<Value>,
    output: String,
    /// What was awaited came.
    met: bool,
}

impl Heard {
    fn reply(self, id: &str, session: &Session) -> Reply {
        let mut text: String = self.said.iter().map(|value| format!("{value}\n")).collect();
        if !self.output.is_empty() {
            text.push_str(&format!("the program printed:\n{}", self.output));
        }
        match (session.ended, session.running) {
            _ if session.lost.is_some() => text.push_str(&format!("{}\n", session.over(id))),
            (true, _) => text.push_str("the program ended\n"),
            (false, true) => text.push_str("the program runs: `pause` stops it, and `wait` waits for it to stop\n"),
            _ => {}
        }
        let mut structured = json!({ "session": id, "said": self.said, "output": self.output,
            "running": session.running, "ended": session.ended });
        if let Some(why) = &session.lost {
            structured["lost"] = json!(why);
        }
        Reply::new(text, structured)
    }
}

impl Session {
    /// Why the session `id` takes no more commands.
    fn over(&self, id: &str) -> String {
        match &self.lost {
            Some(why) => format!("{id} is over, as {why}: `debug_start` with `via` debugs it again"),
            None => format!("the program of {id} ended: `debug_start` debugs it again"),
        }
    }

    /// Collects what the session says until a value `until` accepts, the
    /// program ends, or `wait` passes.
    fn hear(&mut self, until: impl Fn(&Value) -> bool, wait: Duration) -> Heard {
        let deadline = Instant::now() + wait;
        let mut heard = Heard { said: Vec::new(), output: String::new(), met: false };
        loop {
            match self.lines.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(line) => match self.said(&line) {
                    Some((value, last)) => {
                        let error = value["error"].as_str().unwrap_or_default();
                        if error.starts_with(crate::observe::LOST) {
                            self.lost = Some(error.to_string());
                        }
                        self.ended |= last || value.get("exited").is_some() || self.lost.is_some();
                        heard.met = until(&value);
                        heard.said.push(value);
                        if heard.met || self.ended {
                            self.running = false;
                            return heard;
                        }
                    }
                    None => {
                        heard.output.push_str(&line);
                        heard.output.push('\n');
                    }
                },
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    self.running = !heard.met;
                    return heard;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.ended = true;
                    return heard;
                }
            }
        }
    }

    /// What the debugger says in `line`, unless it is the program's, and whether it says
    /// no more: one attached to a program, whose output is elsewhere, ends with its
    /// error as every command with `--json` does.
    fn said(&self, line: &str) -> Option<(Value, bool)> {
        let value = serde_json::from_str::<Value>(line).ok()?;
        match value["message"].as_str().filter(|_| self.attached && value["format"] == "tondo-error-0.1/1") {
            Some(why) => Some((json!({ "error": why }), true)),
            None => Some((value, false)).filter(|(value, _)| debugger(value)),
        }
    }

    /// Ends the session: `quit` ends the program it started. Gives what
    /// was left to read and what the debugger said on its error stream.
    fn stop(mut self) -> String {
        if let Some(stdin) = self.child.stdin.as_mut() {
            let _ = writeln!(stdin, "quit");
        }
        drop(self.child.stdin.take());
        let start = Instant::now();
        while self.child.try_wait().ok().flatten().is_none() {
            if start.elapsed() > Duration::from_secs(5) {
                let _ = self.child.kill();
                let _ = self.child.wait();
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let mut left: String = self.lines.try_iter().map(|line| format!("{line}\n")).collect();
        if let Some(errors) = self.errors.take() {
            left.push_str(&bounded(errors.join().unwrap_or_default()));
        }
        left
    }
}

/// A line the debugger wrote, rather than the program.
fn debugger(value: &Value) -> bool {
    const KEYS: [&str; 36] = [
        "debugging",
        "running",
        "pausing",
        "stopped",
        "exited",
        "breakpoint",
        "locals",
        "contexts",
        "value",
        "children",
        "stack",
        "selected",
        "tasks",
        "catch",
        "logged",
        "watch",
        "unwatched",
        "steps",
        "recording",
        "snapshot",
        "frozen",
        "retainers",
        "memory",
        "disassembly",
        "captured",
        "deleted",
        "reloaded",
        "error",
        // A replay's answers over the whole run.
        "timeline",
        "ran",
        "origins",
        "diff",
        "checkpoints",
        "tick",
        "parted",
        "blocked",
    ];
    value.as_object().is_some_and(|object| KEYS.iter().any(|key| object.contains_key(*key)))
}

fn resources() -> Vec<Value> {
    let mut list =
        vec![json!({ "uri": "tondo://skill", "name": "skill", "title": "Tondo, as an agent skill (SKILL.md)",
        "mimeType": "text/markdown" })];
    for (topic, _) in crate::guide::TOPICS {
        list.push(json!({ "uri": format!("tondo://guide/{topic}"), "name": format!("guide/{topic}"),
            "title": format!("The guide to Tondo: {topic}"), "mimeType": "text/markdown" }));
    }
    for module in crate::api::standard_modules() {
        list.push(json!({ "uri": format!("tondo://api/{module}"), "name": format!("api/{module}"),
            "title": format!("The API of {module}"), "mimeType": "text/plain" }));
    }
    list
}

fn resource(uri: &str) -> Option<(&'static str, String)> {
    if uri == "tondo://skill" {
        return Some(("text/markdown", crate::guide::skill()));
    }
    if let Some(topic) = uri.strip_prefix("tondo://guide/") {
        return crate::guide::topic(topic).map(|text| ("text/markdown", text.to_string()));
    }
    crate::api::shown(uri.strip_prefix("tondo://api/")?).map(|text| ("text/plain", text))
}

/// The runbooks, by the names the prompt takes: the topics of the guide
/// after `runbook-`.
fn runbooks() -> impl Iterator<Item = &'static str> {
    crate::guide::TOPICS.iter().filter_map(|(topic, _)| topic.strip_prefix("runbook-"))
}

/// The prompt that gives a person the runbooks: what an agent follows, step
/// by step, from what they have.
fn runbook_prompt() -> Value {
    let topics = runbooks().collect::<Vec<_>>().join(", ");
    json!({
        "name": RUNBOOK,
        "title": "Follow a runbook of Tondo",
        "description": "What to do, step by step with tondo's tools, when something goes wrong: a crash, a \
    hang, a slow program, a test that fails now and then.",
        "arguments": [
            { "name": "topic", "description": format!("The runbook: {topics}. Without it, the list to choose from."),
              "required": false },
            { "name": "case", "description": "What there is to start from: a dump, a process id, a test, an \
    error or what happens.", "required": false },
        ],
    })
}

/// The runbook asked for, as a message to the agent, with the case; or,
/// without a topic, the list of runbooks to choose from.
fn prompt(params: &Value) -> Result<Value, (i64, String)> {
    let name = params["name"].as_str().unwrap_or_default();
    if name != RUNBOOK {
        return Err((-32602, format!("no prompt `{name}`: prompts/list names them")));
    }
    let given = |key: &str| params["arguments"][key].as_str().map(str::trim).filter(|text| !text.is_empty());
    let case = given("case").map_or(String::new(), |case| format!(" The case: {case}"));
    let text = match given("topic") {
        Some(topic) => {
            let topic = topic.strip_prefix("runbook-").unwrap_or(topic);
            let Some(runbook) = crate::guide::topic(&format!("runbook-{topic}")) else {
                let topics = runbooks().collect::<Vec<_>>().join(", ");
                return Err((-32602, format!("no runbook `{topic}`: the runbooks are {topics}")));
            };
            format!("Follow this runbook of Tondo, with the tools of tondo's MCP server.{case}\n\n{}", runbook)
        }
        None => format!(
            "Choose the runbook of Tondo that fits, read it with the tool `guide` and its topic, and follow it with \
the tools of tondo's MCP server.{case}\n\n{}",
            crate::guide::topic("runbooks").unwrap_or_default()
        ),
    };
    Ok(json!({
        "description": "A runbook of Tondo",
        "messages": [{ "role": "user", "content": { "type": "text", "text": text } }],
    }))
}

/// The runbooks whose names start with what the person wrote, for the
/// prompt's topic.
fn completion(params: &Value) -> Value {
    let asked = params["ref"]["name"] == RUNBOOK && params["argument"]["name"] == "topic";
    let start = params["argument"]["value"].as_str().unwrap_or_default();
    let values: Vec<&str> = runbooks().filter(|topic| asked && topic.starts_with(start)).collect();
    json!({ "values": values, "total": values.len(), "hasMore": false })
}

/// How a tool acts on the world, as its annotations say.
#[derive(Clone, Copy)]
enum Kind {
    /// Reads only.
    Reads,
    /// Writes files of the project, which it can do again.
    Edits,
    /// Runs programs, which can do anything.
    Runs,
}

struct Tool {
    name: &'static str,
    description: &'static str,
    kind: Kind,
    /// Each parameter: its name, its type and what it is. A type ending in
    /// `!` is required; `strings` is an array of strings.
    params: &'static [(&'static str, &'static str, &'static str)],
}

const PATH: (&str, &str, &str) =
    ("path", "string", "A .to file or a project directory; the server's directory by default.");
const LIBRARY: (&str, &str, &str) = ("library", "boolean", "As a library for C, without main (`--library`).");
const FILE: (&str, &str, &str) = ("file", "string!", "The .to file.");
const RECURSIVE: (&str, &str, &str) = (
    "recursive",
    "boolean",
    "Include subdirectories, skipping hidden entries, symbolic links, target/ and vendor/ (`--recursive`).",
);
const LINE: (&str, &str, &str) = ("line", "integer!", "The line, from 1.");
const COLUMN: (&str, &str, &str) = ("column", "integer!", "The column, from 1, in characters.");
const STATIC: (&str, &str, &str) = ("static", "boolean", "A static executable, with musl on Linux (`--static`).");
const DEBUG: (&str, &str, &str) = ("debug", "boolean", "A debug build, which `debug_start` can debug (`--debug`).");
const TARGET: (&str, &str, &str) =
    ("target", "string", "Build for another machine: x86_64-linux or aarch64-linux, static (`--target`).");
const CPU: (&str, &str, &str) = (
    "cpu",
    "string",
    "The level of processor to build for: baseline (the default), x86-64-v3, x86-64-v4 or native (`--cpu`).",
);
const NO_LOGPOINTS: (&str, &str, &str) = (
    "no_logpoints",
    "boolean",
    "Build without the place at each line where a logpoint goes, a `nop` each time the line runs: a few percent \
faster in code that does little but call, and no `logpoint` or Release breakpoint in it (`--no-logpoints`).",
);
const NO_REGIONS: (&str, &str, &str) = (
    "no_lifetimes",
    "boolean",
    "A release build that puts nothing in a region: what the program makes and lets go goes on the heap, to go on \
with a program a region gives a wrong result in, or to compare (`--no-lifetimes`).",
);
const LINK: (&str, &str, &str) = ("link", "strings", "Native libraries to link, by name (-l) or file (`--link`).");
const TIMINGS: (&str, &str, &str) = (
    "timings",
    "boolean",
    "Where the build's time went: each phase, and the files and functions the code generator took longest on (`--timings`).",
);
const PROGRAM: (&str, &str, &str) =
    ("program", "string!", "A running program's process ID or name, as `ps` lists them.");
const VIA: (&str, &str, &str) = (
    "via",
    "string",
    "The command that reaches a program on another machine or in a container, as `ssh host` or `docker exec -i \
box`, where `tondo relay` joins it to this one.",
);

const TOOLS: &[Tool] = &[
    Tool {
        name: "check",
        description: "Check a program without building it: its diagnostics, each with an id and the fixes the compiler \
suggests. Check after every edit.",
        kind: Kind::Reads,
        params: &[
            PATH,
            LIBRARY,
            ("docs", "boolean", "Also what is public and has no `///`, as a library wants (W1010)."),
            (
                "performance",
                "boolean",
                "Also what a loop costs that the compiler cannot take away: a copy on every turn (W1009), removeAt(0) \
                 (W1024), a pattern compiled each time its code runs (W1025).",
            ),
            TIMINGS,
        ],
    },
    Tool {
        name: "fix",
        description: "Apply the compiler's fixes to the program's own files, then check it again: every safe fix, with \
those that a repair brings, until none is left; or those `apply` chooses by the ids `check` gives (a fix that needs a decision applies only when chosen).",
        kind: Kind::Edits,
        params: &[
            PATH,
            LIBRARY,
            ("apply", "fixes", "The fixes to apply: a diagnostic's id and the index of its fix, 0 by default."),
        ],
    },
    Tool {
        name: "format",
        description: "Format .to files canonically. With `check`, only report which need formatting.",
        kind: Kind::Edits,
        params: &[
            ("files", "strings!", "The .to files or directories to format."),
            ("check", "boolean", "Change nothing (`--check`)."),
            RECURSIVE,
        ],
    },
    Tool {
        name: "compact",
        description: "Show the code in fewer tokens without changing the files.",
        kind: Kind::Reads,
        params: &[("file", "string!", "A .to file or a directory of them."), RECURSIVE],
    },
    Tool {
        name: "expand",
        description: "What each `derive` of a program expands to.",
        kind: Kind::Reads,
        params: &[PATH],
    },
    Tool {
        name: "api",
        description: "What to call, before calling it: one declaration and what belongs to it, as std.http.Client, \
String or Option, with an example that compiles, which every standard type has; or all the declarations of a \
module, a standard one (std.console), one of the project, or a .to file. `search` finds declarations by their \
names and documentation; `list` names the modules.",
        kind: Kind::Reads,
        params: &[
            (
                "module",
                "string",
                "The module (std.<name>, prelude, a module of the project, a .to file) or a declaration of one (std.http.Client, String).",
            ),
            (
                "search",
                "string",
                "Words to find in the names and documentation of the declarations of std, the project and its dependencies.",
            ),
            ("private", "boolean", "Its private declarations too."),
            ("list", "boolean", "Name the modules instead."),
            ("project", "string", "The project whose modules to show; the server's directory by default."),
        ],
    },
    Tool {
        name: "guide",
        description: "The guide to Tondo, a topic at a time: without a topic, the overview, which names the others. \
Read it before writing Tondo.",
        kind: Kind::Reads,
        params: &[
            ("topic", "string", "The topic, such as syntax, types, errors, tasks, testing, pitfalls or runbooks."),
            ("list", "boolean", "Name the topics."),
            ("skill", "boolean", "The overview as an agent skill (SKILL.md)."),
        ],
    },
    Tool {
        name: "graph",
        description: "What a program is made of: its packages, its modules with their files, and what each module \
imports. Given a directory or file inside a project, its project, and the module it belongs to.",
        kind: Kind::Reads,
        params: &[
            ("path", "string", "A project, or a directory or .to file in one; the server's directory by default."),
            ("view", "string", "modules (the default), packages, or files."),
            ("module", "string", "Only what this module imports, directly or not."),
            ("reverse", "boolean", "With `module`, only what imports it, directly or not."),
            ("format", "string", "The text as dot or mermaid, to draw it; the data stays the same."),
        ],
    },
    Tool {
        name: "optimizations",
        description: "What a release build makes of the program's own code, place by place, without building it: \
the calls it inlines and those it keeps, with why; the texts and closures it makes in the frame, and what keeps the \
others on the heap; where what each place allocates goes, in a region or on the heap, and why; the bounds and \
overflow checks it drops, and those a loop keeps. To see why code allocates or \
checks more than it should, before measuring it.",
        kind: Kind::Reads,
        params: &[
            ("path", "string", "A project or a .to file; the server's directory by default."),
            ("function", "string", "Only the functions whose names hold this."),
            (
                "kind",
                "string",
                "Only one kind: inlined, call, frame, heap, unchecked, checked, arithmetic, unrolled, looped, reserved, \
grown, lent, counted, given, retained, hoisted, reloaded, or region.",
            ),
            ("tests", "boolean", "The code of the tests and benchmarks, as `test` with `bench` builds it."),
            (
                "into",
                "string",
                "A function of the standard library or a dependency, as `json.decode`: its own code told place by \
place, as the program's is, where a call of it that stays a call sums what its places make.",
            ),
            ("against", "string", "A git revision, as main: only what changed since it, what it had and what is new."),
            (
                "compiler",
                "string",
                "Another tondo, or a revision of tondo's repository, built once: what it makes differently.",
            ),
            (
                "same",
                "boolean",
                "With `compiler`: compare even when the other tondo is this one, byte for byte, which compares nothing \
unless the two revisions differ only outside crates/, vendor/ and Cargo.*.",
            ),
        ],
    },
    Tool {
        name: "size",
        description: "What an executable of a build weighs: by part, the program's code, the standard library's, \
dependencies', what the compiler adds, the runtime, the data, the tables that traces, dumps and debuggers read, and \
the symbols' names; then the functions that weigh the most, each with its file or the runtime's module. With \
against, what changed since a git revision.",
        kind: Kind::Reads,
        params: &[
            PATH,
            ("tests", "boolean", "The executable of the tests and benchmarks instead."),
            ("function", "string", "Only the functions whose names hold this."),
            ("top", "number", "How many functions to give: 20 by default."),
            ("against", "string", "A git revision, as main: what each part and function gained or lost since it."),
            ("strip", "boolean", "Without the symbols' names, as `build` with `strip` makes it."),
            STATIC,
            DEBUG,
            TARGET,
            CPU,
            NO_LOGPOINTS,
            NO_REGIONS,
        ],
    },
    Tool {
        name: "asm",
        description: "The machine code a release build makes of a function, under the lines of the program it is \
at, with what the passes did there and what each call calls; with clif, Cranelift's IR before and after it \
optimizes the function; with against, only what changed since a git revision. With all and against or \
compiler, also what changed in the standard library's and the dependencies' instances the program reaches and in \
the glue made for its types, named by its type, counted by module with their instructions before and after; \
reached lists them with all. To see what a loop costs, instruction by instruction.",
        kind: Kind::Reads,
        params: &[
            ("path", "string", "A project or a .to file; the server's directory by default."),
            ("function", "string", "The function, by its name, or a part of the names of several."),
            (
                "all",
                "boolean",
                "Every function of the program's own code instead of one; with `runtime`, every one of the runtime's own.",
            ),
            (
                "reached",
                "boolean",
                "With all, also the standard library's and the dependencies' instances the program reaches, and the \
glue made for its types.",
            ),
            ("tests", "boolean", "The code of the tests and benchmarks, as `test` with `bench` builds it."),
            (
                "runtime",
                "boolean",
                "A function of the runtime this tondo links into programs, as tondo_rt_array_push; with compiler too.",
            ),
            (
                "thread_locals",
                "boolean",
                "With runtime, instead of its code: each use of a thread-local's address after a call that may switch \
the task to another thread, with the call's path to the switch; ok is false when one is not allowed.",
            ),
            ("clif", "boolean", "Cranelift's IR of it too, before and after Cranelift optimizes it."),
            (
                "rules",
                "boolean",
                "The ISLE rules Cranelift applied to it, Tondo's marked; in a tondo built with its feature `rules`.",
            ),
            ("against", "string", "A git revision, as main: what changed in the code since it."),
            (
                "compiler",
                "string",
                "Another tondo, or a revision of tondo's repository, built once: what changed from the code it makes.",
            ),
            (
                "same",
                "boolean",
                "With `compiler`: compare even when the other tondo is this one, byte for byte, which compares nothing \
unless the two revisions differ only outside crates/, vendor/ and Cargo.*.",
            ),
        ],
    },
    Tool {
        name: "definition",
        description: "Where the name at a place is declared.",
        kind: Kind::Reads,
        params: &[FILE, LINE, COLUMN],
    },
    Tool {
        name: "references",
        description: "Every place that names the declaration at a place, the declaration included.",
        kind: Kind::Reads,
        params: &[FILE, LINE, COLUMN],
    },
    Tool {
        name: "hover",
        description: "The type and documentation of what is at a place.",
        kind: Kind::Reads,
        params: &[FILE, LINE, COLUMN],
    },
    Tool {
        name: "complete",
        description: "What can be written at a place: names, members and keywords.",
        kind: Kind::Reads,
        params: &[FILE, LINE, COLUMN],
    },
    Tool {
        name: "rename",
        description: "Rename the program's declaration at a place, and every reference to it, rewriting the files.",
        kind: Kind::Edits,
        params: &[FILE, LINE, COLUMN, ("new_name", "string!", "The new name.")],
    },
    Tool {
        name: "refactor",
        description: "A refactor at a place, rewriting the files, refused if the program would not check: `signature` \
with the new parameters, `move` with a module, `group` with `Point: x, y`, `trait` with `Shape: area, name`, \
`to_method`, `to_function`, `if_match`, `inline_alias`, `inline_call`, `delete`, and with `end_line` and \
`end_column` the selection of `extract_variable`, `extract_function` or `extract_constant`.",
        kind: Kind::Edits,
        params: &[
            FILE,
            LINE,
            COLUMN,
            ("kind", "string!", "Which refactor."),
            ("argument", "string", "What it takes, for `signature`, `move`, `group` and `trait`."),
            ("end_line", "integer", "Where a selection ends: its line, from 1."),
            ("end_column", "integer", "Where a selection ends: its column, from 1."),
        ],
    },
    Tool {
        name: "implementations",
        description: "The `impl`s of the trait or type at a place, or the methods that implement the trait's method there.",
        kind: Kind::Reads,
        params: &[FILE, LINE, COLUMN],
    },
    Tool {
        name: "calls",
        description: "The functions that call the function at a place, or with `direction: outgoing`, those it calls.",
        kind: Kind::Reads,
        params: &[FILE, LINE, COLUMN, ("direction", "string", "incoming, the default, or outgoing.")],
    },
    Tool {
        name: "profile",
        description: "Where a program spends its time, what it allocates, or where its tasks wait: the functions and \
the program's own lines that take the most, each line with its code and what a release build made of it. Profiles `path`, a .to file or a project, run \
with `args` until it ends or `duration` passes; or a running `program`; or with `test`, that test of the project, and \
with `bench`, the benchmarks of `test` or of all, what they measure.",
        kind: Kind::Runs,
        params: &[
            ("path", "string", "The program, a .to file or a project directory; the server's directory by default."),
            ("program", "string", "A running program's process ID or name, instead of `path`."),
            (
                "kind",
                "string",
                "cpu (the default), instructions (Linux: by the instructions run, which a busy machine does not move), memory or tasks.",
            ),
            ("args", "strings", "The program's arguments."),
            (
                "duration",
                "number",
                "Seconds to profile for, instead of until the program ends. Without it the tasks of a running program are seen at once, and a program started for its tasks needs it.",
            ),
            ("test", "string", "The id of a test of the project to profile, as `tondo test --list` gives it."),
            ("bench", "boolean", "Profile what the benchmarks measure."),
            ("top", "number", "How many functions and lines to give: 15 by default."),
        ],
    },
    Tool {
        name: "profile_show",
        description: "Read a profile that is already written, in pprof's format: the functions, and with `lines` \
the lines, that take the most, each line with what a release build made of it.",
        kind: Kind::Reads,
        params: &[
            ("file", "string!", "The profile."),
            ("top", "number", "How many to give: 15 by default."),
            ("lines", "boolean", "By line, instead of by function."),
            (
                "asm",
                "boolean",
                "The instructions of one function, each with what it took: the one whose own code took the most, \
or `function`. A sample often falls on the instruction after the slow one, which waits for it.",
            ),
            ("function", "string", "With asm: the function, by its name or a part of it."),
            ("sample", "string", "Which of the profile's samples to read, as `alloc_space`."),
            ("html", "string", "Also write it as a page here."),
        ],
    },
    Tool {
        name: "model",
        description: "Check a state machine of the program with no model to write: given a function \
`fn(state: S, event: E): S` (or `S ! X`), with `E` an enum, write the test that goes through every state it reaches \
with every event, starting from a state built from its type, run it, and say what broke, step by step, with each \
state, and which events no state takes. Then add properties to the test it wrote: `tondo guide models`.",
        kind: Kind::Edits,
        params: &[
            ("path", "string", "The project: the current directory by default."),
            ("function", "string!", "The function that gives the next state for an event."),
        ],
    },
    Tool {
        name: "explain",
        description: "What the code of an error, a warning or a panic means (E1102, W1002, P0007), with the guide's examples of it.",
        kind: Kind::Reads,
        params: &[("code", "string!", "The code, as a diagnostic or a panic gives it.")],
    },
    Tool {
        name: "new_project",
        description: "Make a Tondo project, tondo.toml, src/main.to and a test, in a new directory, or with `init` in one that exists.",
        kind: Kind::Edits,
        params: &[
            ("path", "string!", "The project's directory."),
            ("name", "string", "The package's name: the directory's by default."),
            ("init", "boolean", "Make a project of a directory that exists."),
        ],
    },
    Tool {
        name: "add_dependency",
        description: "Add a dependency to a project's tondo.toml and fetch it: a directory, a git repository or an archive.",
        kind: Kind::Edits,
        params: &[
            ("alias", "string!", "The name the program imports it by."),
            ("path", "string", "A directory of the dependency."),
            ("git", "string", "A git repository's URL."),
            ("tag", "string", "With git: a tag."),
            ("branch", "string", "With git: a branch."),
            ("rev", "string", "With git: a commit."),
            ("url", "string", "An archive's URL."),
            ("sha256", "string", "With url: the archive's SHA-256."),
            ("dev", "boolean", "Only for the tests ([dev-dependencies])."),
            ("project", "string", "The project; the server's directory by default."),
        ],
    },
    Tool {
        name: "remove_dependency",
        description: "Take a dependency out of a project's tondo.toml.",
        kind: Kind::Edits,
        params: &[
            ("alias", "string!", "The name the program imports it by."),
            ("project", "string", "The project; the server's directory by default."),
        ],
    },
    Tool {
        name: "symbols",
        description: "The declarations of a file; with `query`, those of its whole project whose names contain it.",
        kind: Kind::Reads,
        params: &[FILE, ("query", "string", "Part of the names to find in the project.")],
    },
    Tool {
        name: "build",
        description: "Build a native executable; with `library`, a library for C: lib<name>.so (.dylib), lib<name>.a \
and the header <name>.h.",
        kind: Kind::Edits,
        params: &[
            PATH,
            ("output", "string", "The executable's path, or the library's directory."),
            LIBRARY,
            STATIC,
            ("no_source_links", "boolean", "Leave out the links to the source that dumps and debuggers follow."),
            ("strip", "boolean", "Without its symbol table (`--strip`)."),
            DEBUG,
            TARGET,
            CPU,
            NO_LOGPOINTS,
            NO_REGIONS,
            LINK,
            TIMINGS,
        ],
    },
    Tool {
        name: "run",
        description: "Build and run a program, with its arguments and standard input: its exit code and output. A \
program that runs past `timeout` is ended. One that panics, crashes or fails in `main` gives `panic`: its code, \
message, data, source and stack, as data.",
        kind: Kind::Runs,
        params: &[
            PATH,
            ("args", "strings", "The program's arguments."),
            ("stdin", "string", "What the program reads on its standard input."),
            ("timeout", "number", "Seconds before it is ended; 60 by default."),
            (
                "record",
                "string",
                "A directory to record the run to: what each call to the system gave the program, which \
`debug_start` with `replay` runs again, the same, to debug a failure that happened once.",
            ),
            (
                "last",
                "string",
                "With `record`, keep only the end of the run, as 5m: a run that fails is held in memory for an hour, on this machine, and one that goes well keeps nothing.",
            ),
            ("hold", "string", "With `last`, how long the end of a failed run waits, as 2h; an hour by default."),
            STATIC,
            DEBUG,
            TARGET,
            CPU,
            NO_LOGPOINTS,
            NO_REGIONS,
            LINK,
            TIMINGS,
        ],
    },
    Tool {
        name: "test",
        description: "Run a project's tests: what failed and why, and the report of each test as data. `filter`, \
`glob` or `exact` selects them, `list` only lists them, `schedules: \"all\"` runs a test whose tasks share \
something in every order of them that differs (one run proves little: the order is the machine's), `models` runs \
the tests that check a model of `std.model`, `bench` measures the benchmarks (tests that call `testing.bench`) and \
compares them with `baseline` or `against` a git revision, `fuzz` searches for inputs that fail the tests that \
call `testing.fuzz`, and `flags` takes the other options of `tondo test`: on Linux, [\"--record\", \"dir\"] keeps \
the runs of the tests that fail, which `debug_start` with `replay` debugs again, the same. The `guide` topic \
`runbook-testing` says which tests a change needs.",
        kind: Kind::Runs,
        params: &[
            ("path", "string", "The project directory; the server's directory by default."),
            ("filter", "string", "The tests whose ids contain this."),
            ("glob", "string", "The tests whose ids match this pattern."),
            ("exact", "string", "The test with this id."),
            ("affected", "string", "Only the tests that reach what changed since this commit."),
            ("lock_order", "boolean", "Fail a test that takes locks in orders that can deadlock."),
            (
                "checks",
                "boolean",
                "Check the heap, region lifetimes, scheduler and lock order, and keep each task's waits and wakes.",
            ),
            (
                "heap_check",
                "boolean",
                "Run the tests under the heap's check: the first touch of memory freed ends the test, with the stack \
that touched it and the one that freed it.",
            ),
            (
                "schedules",
                "string",
                "The orders of each test's tasks to run it in: `all`, every order that differs, which a failure gives \
as `orders.failed_at`; a number, so many orders by chance; or `at:<choices>`, one order again.",
            ),
            ("models", "boolean", "Only the tests that check a model of `std.model`."),
            ("list", "boolean", "List the tests instead of running them."),
            ("coverage", "boolean", "Also say which lines, functions and ways of branches of the project's code ran."),
            LIBRARY,
            ("update_snapshots", "boolean", "Record the snapshots instead of checking them."),
            ("bench", "boolean", "Measure the benchmarks alone: time, spread and allocations of a run."),
            (
                "fuzz",
                "number",
                "Search for this many seconds for inputs that fail the tests that call `testing.fuzz`: each failure \
is reduced and kept in the project's `fuzz/` store, which every run of the tests tries from then on.",
            ),
            ("bench_time", "number", "With `bench`: the seconds each benchmark measures for, 3 by default."),
            ("save_baseline", "string", "With `bench`: keep the measures under this name, as `main`."),
            ("baseline", "string", "With `bench`: compare with the measures kept under this name."),
            ("against", "string", "With `bench`: compare with this git revision, built and run alongside."),
            (
                "compiler",
                "string",
                "With `bench`: compare with what another tondo, or a revision of tondo's repository, measures.",
            ),
            (
                "same",
                "boolean",
                "With `compiler`: compare even when the other tondo is this one, byte for byte, which compares nothing \
unless the two revisions differ only outside crates/, vendor/ and Cargo.*.",
            ),
            (
                "max_regression",
                "number",
                "With a baseline: fail when a benchmark is this percent slower, or allocates more.",
            ),
            (
                "layouts",
                "number",
                "With bench: measure in this many layouts of the code, from 2 to 16, to tell how much of a time is where the code lies.",
            ),
            (
                "regression_by",
                "string",
                "What max_regression judges: time (the default), or instructions a run, which where code lies does not move.",
            ),
            STATIC,
            DEBUG,
            TARGET,
            CPU,
            NO_LOGPOINTS,
            NO_REGIONS,
            TIMINGS,
            ("flags", "strings", "Other options, as `tondo test` takes them: --seed, --timeout, --repeat..."),
        ],
    },
    Tool {
        name: "doc_test",
        description: "Check the Tondo examples of a Markdown document.",
        kind: Kind::Runs,
        params: &[
            ("file", "string!", "The Markdown document."),
            ("edition", "string", "The edition its examples are written in: 0.1, the only one yet."),
        ],
    },
    Tool {
        name: "bind",
        description: "Write a module of extern declarations for C headers.",
        kind: Kind::Edits,
        params: &[
            ("headers", "strings", "The headers; those of the project's [native] section by default."),
            ("package", "string", "A pkg-config package for the headers and flags."),
            ("libraries", "strings", "The libraries the declarations link."),
            ("project", "string", "The project; the server's directory by default."),
            ("output", "string", "The .to file to write."),
            ("include", "strings", "Directories of headers (-I)."),
            ("define", "strings", "Macros, as name or name=value (-D)."),
            ("included", "boolean", "Bind the headers the named ones include, too (`--included`)."),
            ("fails", "string", "A file naming the functions that fail with the system's error number (`--fails`)."),
            (
                "ids",
                "strings",
                "The IIDs of interfaces of C the headers do not give, as `ICorProfilerCallback=176fbed1-...` (`--id`).",
            ),
        ],
    },
    Tool {
        name: "update",
        description: "Fetch a project's dependencies again and rewrite tondo.lock: all, or those named.",
        kind: Kind::Edits,
        params: &[
            ("project", "string", "The project; the server's directory by default."),
            ("dependencies", "strings", "The dependencies to update."),
        ],
    },
    Tool {
        name: "target_pack",
        description: "Write this machine's target pack, which a tondo elsewhere builds for it with when \
TONDO_TARGETS names the directory.",
        kind: Kind::Edits,
        params: &[("dir", "string", "The directory of packs.")],
    },
    Tool {
        name: "clean",
        description: "Empty the cache of builds, which the next build fills again; with `all`, the fetched \
dependencies too; with `list`, say what each part of the cache holds and the limit on the builds, emptying nothing.",
        kind: Kind::Edits,
        params: &[
            ("all", "boolean", "The fetched dependencies too."),
            ("list", "boolean", "Say what the cache holds, by part, and empty nothing."),
        ],
    },
    Tool {
        name: "setup",
        description: "Set up this tondo for agents and editors again: the skill, `tondo mcp` for Claude Code and \
Codex, and the extension of VS Code and its kin, for those installed. Says what it did, and what is missing.",
        kind: Kind::Edits,
        params: &[("vsix", "string", "The extension to install, instead of the latest build's.")],
    },
    Tool { name: "version", description: "This tondo's version, target and backend.", kind: Kind::Reads, params: &[] },
    Tool {
        name: "ps",
        description: "The running Tondo programs that can be observed: those started with TONDO_DIAGNOSTICS=1, and \
debug builds; with `via`, those of another machine or a container.",
        kind: Kind::Reads,
        params: &[VIA],
    },
    Tool {
        name: "counters",
        description: "A running program's counters, the runtime's and its own (std.diagnostics).",
        kind: Kind::Reads,
        params: &[
            PROGRAM,
            VIA,
            ("count", "integer", "How many readings; 1 by default."),
            ("interval", "number", "Seconds between readings."),
        ],
    },
    Tool {
        name: "trace",
        description: "Record what a program's tasks do, for Perfetto, and a profile of where it spends its time: of \
a running program, or of `command`, which it starts.",
        kind: Kind::Edits,
        params: &[
            ("program", "string", "A running program's process ID or name."),
            VIA,
            ("command", "strings", "An executable to start and trace, and its arguments."),
            ("duration", "number", "Seconds to record."),
            ("output", "string", "The trace file to write."),
        ],
    },
    Tool {
        name: "dump",
        description: "Write a dump of a running program: its tasks and where they are, its counters, its live memory.",
        kind: Kind::Edits,
        params: &[PROGRAM, VIA, ("output", "string", "The dump file to write.")],
    },
    Tool {
        name: "dump_diff",
        description: "What changed from one dump of a program to a later one: its memory by where it was made, \
its tasks, the bindings of the frames both have, and its counters. A binding with `past` changed after the start \
that a dump keeps of a long value, and one with `unknown` may have, as one too deep to be written whole.",
        kind: Kind::Reads,
        params: &[("first", "string!", "The earlier dump."), ("second", "string!", "The later dump.")],
    },
    Tool {
        name: "source",
        description: "Find a file of a build here or in the verified cache. Gives its path and link.",
        kind: Kind::Reads,
        params: &[
            ("file", "string!", "The file, as a stack names it: src/main.to, or greet/src/greet.to of a dependency."),
            ("from", "string!", "The dump, recording or executable that says where it came from."),
            ("line", "integer", "The line of its page at the provider."),
            (
                "fetch_sources",
                "boolean",
                "Allow Git to use local credentials for this trusted build. Requires starting tondo mcp with --fetch-sources.",
            ),
        ],
    },
    Tool {
        name: "logpoint",
        description: "What a line of a running program holds each time it goes by, without stopping it, in a build \
without probes too, as in production: Linux, with TONDO_DIAGNOSTICS=1. It ends after `max` times or `seconds`.",
        kind: Kind::Reads,
        params: &[
            ("program", "string!", "The running program: its process ID or name."),
            ("place", "string!", "The line, as src/main.to:12."),
            ("text", "string", "What to say of each time, as `order {order.id}`; by default, every binding."),
            ("if", "string", "What must hold for a time to count, as `order.total > 100`."),
            ("request", "string", "Only in a task working for a request with this text, as `/orders`."),
            ("dump", "string", "A file for a dump of the whole program as it was the time it counted."),
            (
                "stop",
                "integer",
                "Hold the task that gets there for so many seconds, with where it is, as a breakpoint of that task alone; the others go on.",
            ),
            ("max", "integer", "How many times, 20 by default."),
            ("seconds", "integer", "For how long, 10 by default."),
        ],
    },
    Tool {
        name: "dump_group",
        description: "The dumps of a directory by the failure they are, the most frequent first: 500 crashes that \
are 3 bugs are 3 lines.",
        kind: Kind::Reads,
        params: &[
            ("dir", "string!", "The directory of the dumps."),
            ("since", "string", "Only the failures first seen after this commit, in the repository here."),
        ],
    },
    Tool {
        name: "test_bisect",
        description: "The first commit after `good` where a test fails, in a worktree of its own, with the tests as they \
are here, so one written today finds when a bug came. A commit that does not compile says nothing.",
        kind: Kind::Runs,
        params: &[
            ("path", "string", "The project directory; the server's directory by default."),
            ("good", "string!", "A commit where the test passes."),
            ("filter", "string", "The tests whose ids contain this."),
            ("exact", "string", "The test with this id."),
            ("bench", "boolean", "Where its benchmarks regressed from good's measures, with max_regression."),
            ("max_regression", "number", "With bench: by how many percent a benchmark regressed."),
            ("regression_by", "string", "With bench: time, or instructions, which where code lies does not move."),
            ("bench_time", "number", "With bench: the seconds each benchmark measures for."),
            (
                "bisect_with",
                "string",
                "A shell command that builds, in each commit, the tondo that measures it, and names it on its last line.",
            ),
        ],
    },
    Tool {
        name: "blocked",
        description: "What the tasks of a running program wait for, and who holds them up.",
        kind: Kind::Reads,
        params: &[("program", "string!", "The running program: its process ID or name.")],
    },
    Tool {
        name: "values",
        description: "What each line of a file left in a running live build, by line, with nothing stopped: its \
bindings as the next line found them, the last time it ran, and `held`: the tasks a panic holds. Shows what a change does \
as it runs.",
        kind: Kind::Reads,
        params: &[
            ("program", "string!", "The running live program: its process ID or name."),
            ("file", "string!", "The file, as the program names it, as `app.to`."),
            ("seconds", "number", "For how long to look; 1 by default."),
        ],
    },
    Tool {
        name: "eval",
        description: "What an expression gives in a running live build, without stopping it: the program's functions, \
types and constants as its files say now, as in `total(Order { id: 1 })`; with a task a panic holds, the bindings of its \
frame too. Tries a change at once, with no rebuild. A panic there comes back as an error and the program goes on.",
        kind: Kind::Runs,
        params: &[
            ("program", "string!", "The running live program: its process ID or name."),
            ("expression", "string!", "The expression."),
            ("every", "number", "Seconds between one value and the next, to watch it change: compiled once."),
            ("count", "number", "With `every`, how many values: 5 by default."),
        ],
    },
    Tool {
        name: "requests",
        description: "The HTTP and gRPC requests of a running program, in flight and answered last, each with its \
timeline: which tasks it went through, what each started and waited for, where, and how long. `dump_read` with the \
view `requests` gives the same of a dump.",
        kind: Kind::Reads,
        params: &[("program", "string!", "The running program: its process ID or name.")],
    },
    Tool {
        name: "unreached",
        description: "The code of a project neither `main` nor a test reaches, by what it names.",
        kind: Kind::Reads,
        params: &[("path", "string", "The project directory; the server's directory by default.")],
    },
    Tool {
        name: "api_diff",
        description: "What a project's public API lost, changed or gained since a commit, and which changes break who \
uses it: `breaks`, of each and of all, with `why` for each that changed, and for \
an added `impl` that makes a call ambiguous. A change that only some of the package's targets have names them in \
`targets`.",
        kind: Kind::Reads,
        params: &[
            ("rev", "string!", "The commit to compare with."),
            ("path", "string", "The project directory; the server's directory by default."),
        ],
    },
    Tool {
        name: "dump_serve",
        description: "The failures of a directory of dumps as one page, written to a file: `tondo dump serve` keeps it \
up to date in a browser.",
        kind: Kind::Edits,
        params: &[("dir", "string!", "The directory of the dumps."), ("output", "string!", "Where to write the page.")],
    },
    Tool {
        name: "dump_issue",
        description: "A failure of a directory of dumps as an issue to file, in Markdown.",
        kind: Kind::Reads,
        params: &[
            ("dir", "string!", "The directory of the dumps."),
            ("signature", "string!", "The failure, or the start of its signature, as `dump_group` gives it."),
        ],
    },
    Tool {
        name: "dump_report",
        description: "All a dump says as one page of HTML, to read or attach.",
        kind: Kind::Edits,
        params: &[("file", "string!", "The dump."), ("output", "string!", "Where to write the page.")],
    },
    Tool {
        name: "dump_redact",
        description: "A dump to share, with where each task was and nothing the program held.",
        kind: Kind::Edits,
        params: &[("file", "string!", "The dump."), ("output", "string!", "Where to write the redacted dump.")],
    },
    Tool {
        name: "dump_test",
        description: "Writes a test that calls the function that failed with what the dump says it had, in the module's \
test file, and says whether it fails as the dump did; with `bench`, a benchmark of that call instead, for a dump of a \
slow moment. Run it where the program's sources are.",
        kind: Kind::Edits,
        params: &[
            ("file", "string!", "The dump."),
            ("frame", "integer", "The frame to call, as `dump_read` numbers them; by default the innermost it can."),
            ("bench", "boolean", "A benchmark of the call, `testing.bench` with the dump's values, instead of a test."),
            (
                "function",
                "string",
                "With a recording as `file`: the function whose call to take, the one that ran the most lines.",
            ),
            ("at", "integer", "With `function`: the call that ran at this probe, as `ran` or `timeline` names it."),
            ("project", "string", "The project of the program, when the server's directory is not it."),
        ],
    },
    Tool {
        name: "dump_core",
        description: "Writes a core of the system as a dump, which `dump_read` and the other tools read: the signal, and \
where each task and thread was, and the values it held. Linux and macOS.",
        kind: Kind::Edits,
        params: &[
            ("core", "string!", "The core file, decompressed."),
            ("executable", "string", "The program, when it is not where the core says."),
            ("output", "string", "Where to write the dump; by default the core's path and `.dump.json`."),
        ],
    },
    Tool {
        name: "dump_plugin",
        description: "Write the `tondo` command for lldb or gdb, which shows a stopped program as `dump_read` does.",
        kind: Kind::Edits,
        params: &[("debugger", "string!", "lldb or gdb.")],
    },
    Tool {
        name: "dump_trend",
        description: "What keeps growing over the dumps of a program in a directory, as TONDO_DUMP_WHEN leaves them: \
the memory by where it was made, and its tasks.",
        kind: Kind::Reads,
        params: &[("dir", "string!", "The directory of the dumps.")],
    },
    Tool {
        name: "dump_read",
        description: "Read a dump, as `dump` writes or a crash leaves, in ~/.cache/tondo/dumps or TONDO_DUMP=<dir>, the path its error output gives.",
        kind: Kind::Reads,
        params: &[
            ("file", "string!", "The dump."),
            (
                "view",
                "string",
                "summary (by default), why (who waits for whom, the longest wait, where the memory is), tasks, stacks \
(the tasks by the stack they share), requests (the HTTP and gRPC requests in flight), events (what it did last), sources (where its files came from), task, locals, print, find, heap, objects or object.",
            ),
            ("task", "integer", "The task the task, locals and print views show."),
            ("frame", "integer", "The frame of that task the locals and print views show: 0 by default."),
            ("path", "string", "What the print view shows: a binding or a part of one, as user.name or items[2]."),
            ("address", "string", "The object the object view shows."),
            ("text", "string", "What the find view looks for, in values, stacks, contexts and memory sites."),
        ],
    },
    Tool {
        name: "debug_start",
        description: "Debug a program: a .to file or a project (built with --debug), a debug executable, or a running \
build's process ID or name. In a running Release build, with TONDO_DIAGNOSTICS=1, `break` and `continue` stop one task \
with its values while the program goes on; `next`, `step` and `finish` go on line by line. A program it starts waits before main for breakpoints. Gives the session that \
`debug` takes; a session lasts until `debug_stop`, or the program ends.",
        kind: Kind::Runs,
        params: &[
            ("target", "string!", "The program to debug."),
            ("args", "strings", "The arguments of a program it starts."),
            ("live", "boolean", "Build it live (`--live`), so that `reload` changes its code while it is debugged."),
            (
                "test",
                "string",
                "The id of a test of the project `target` names, as `test` lists it: the session debugs that test \
alone, and says how it ended.",
            ),
            (
                "replay",
                "boolean",
                "`target` is the directory of a run `run` recorded with `record`: the session replays it, the \
same each time, with what the world gave it then, and never touches the world.",
            ),
            (
                "schedule",
                "string",
                "With `test`, the order of its tasks a failure of `test` names, a seed in hex from `--schedules 50` \
or `orders.failed_at` from `--schedules all`: the test runs in that order again.",
            ),
            (
                "via",
                "string",
                "The command that reaches a running program on another machine or in a container, \
as `ssh host` or `docker exec -i box`, where `tondo relay` joins it to this session.",
            ),
        ],
    },
    Tool {
        name: "debug",
        description: "A command of a debugging session: break <file>:<line> [request <text>] [if <condition>] [log <message with \
{expressions}>] (in a live build the condition is compiled, and may call the program's functions), break fn <name>, watch <expression> [if <condition>] [hits <n>] (stops after the line that \
changes it; a std.sync cell's value, in any task), delete <id>, \
catch panic [<code or name>...] error [<type>...] | none (stop where a panic, or an error, starts), break <place> [if <condition>] [hits <n>] capture (the stack and bindings there, without stopping), \
break on spawn|send|receive|wait <ms> (a task starts, uses a channel, or waited that long), freeze <task> \
and thaw <task> (it stays held while the others go on), retainers <path> (what keeps a value alive), disassemble [<frame>] (the instructions around where a frame is), memory \
(the objects by where they were made, and how that grew since the last memory), snapshot (in one answer: why it stopped, every frame with its bindings, where the task was spawned, the other \
tasks and the last lines run), continue, until <line>, step, step into <name> (that call of the line), next, finish (a step says \
what a function returned), steps all|program (into the standard library's code or over it), pause, locals \
(what the code there can use: its bindings, a closure's captures, and those of the functions it is written in, \
as a test's suites), record [<lines>|off] (keep each line run, with its bindings), back [<n>], forward [<n>], \
reverse, back until <condition> (move through that history; locals, print and stack show it), why <expression> \
(back to the line that gave it its value, with `causes`: where each binding that line reads got its own), \
timeline <expression> (each value it took, from which line), ran <file>:<line> [<expression>] (each time a task \
started that line, with the value then) (in a session of `replay`, seek <probe> goes to a probe they give, origins [<expression>] gives where a value came from, \
line by line back to what the program read, without moving it, diff <probe> [<probe>] gives what changed between two \
probes, first <condition> and last <condition> go to the line \
after which a condition held, the first or last time in the whole run, and back, reverse and why go back to the whole \
program as it was, why to the line of whichever function or task changed the value), context (the task's contexts, and the `with` that set each field), print <expression> \
(bindings, their parts as user.name or items[i + 1], literals, arithmetic, comparisons, and, or, not, and \
length(), isEmpty(), isSome(), contains(), which read and never run the program's code), children <path> \
[<start> <count>], set <target> <expression> (a binding or a part, as user.age or items[i]), stack, frame <n>, \
tasks, goto <line> (live: the stopped frame goes on at that line, from where a statement starts), \
call <expression> (live: one that calls the program's code, run by the stopped task), reload (a program started with `live`: \
its code as its files are now, even while it is stopped), restart (live: the stopped function returns and is \
called again with the same arguments, from its start, as its code is now; only where a statement starts); and wait, \
which waits for a running program to stop. Gives the debugger's answers and events, and what the program printed.",
        kind: Kind::Runs,
        params: &[
            ("session", "string!", "The session `debug_start` gave."),
            ("command", "string!", "The command."),
            ("wait", "number", "Seconds to wait for a running program to stop; 10 by default."),
        ],
    },
    Tool {
        name: "debug_compare",
        description: "Where two recorded runs of a program part, as one that passed and one that failed: the first \
line a task of one ran that the same task of the other did not, what differs there, and where that came from, by the \
values that differ, back to what the program read. Both must be runs of the same build, recorded with `record`.",
        kind: Kind::Runs,
        params: &[
            ("first", "string!", "The directory of a recording."),
            ("second", "string!", "The directory of the other, whose origins it follows."),
        ],
    },
    Tool {
        name: "debug_stop",
        description: "End a debugging session, and the program it started.",
        kind: Kind::Runs,
        params: &[("session", "string!", "The session `debug_start` gave.")],
    },
    Tool {
        name: "run_start",
        description: "Start a program and keep it running, as a live build: `reload` changes its code while it \
runs, and with `watch` it reloads itself when its files change, running again when a change needs it. Gives the \
session that run_output, run_input, run_stop and reload take; its output so far, and whether it runs.",
        kind: Kind::Runs,
        params: &[
            PATH,
            ("args", "strings", "The program's arguments."),
            ("stdin", "string", "What to write to its standard input first."),
            ("watch", "boolean", "Reload when its files change (`--watch`)."),
            (
                "tests",
                "boolean",
                "With `watch`, also run the tests that reach what changed; `run_output` gives what they say.",
            ),
            ("wait", "number", "Seconds to wait for its first output; 2 by default."),
        ],
    },
    Tool {
        name: "run_output",
        description: "What a session's program printed since the last time, in whole lines, waiting up to \
`wait` seconds for something; and whether it still runs. A line still written waits for its end, unless it \
stays as it is, as a prompt does.",
        kind: Kind::Reads,
        params: &[
            ("session", "string!", "The session `run_start` gave."),
            ("wait", "number", "Seconds to wait for output; 1 by default."),
        ],
    },
    Tool {
        name: "run_input",
        description: "Write to a session's standard input, and give what the program printed then.",
        kind: Kind::Runs,
        params: &[
            ("session", "string!", "The session `run_start` gave."),
            ("text", "string!", "What to write; a line ends with \\n."),
            ("close", "boolean", "End the input after it."),
            ("wait", "number", "Seconds to wait for output; 0.5 by default."),
        ],
    },
    Tool {
        name: "run_stop",
        description: "End a session's program, and give what it printed last.",
        kind: Kind::Runs,
        params: &[("session", "string!", "The session `run_start` gave.")],
    },
    Tool {
        name: "reload",
        description: "Change a running live build's code to what its files say now, while it runs: a session's \
program, or one started with `tondo run --live` by its process ID or name. Says which functions changed and \
which it added; frames already running finish with the old code. A change it cannot make in place, as a type \
with other fields, says to start the program again; files that do not compile leave it as it was.",
        kind: Kind::Runs,
        params: &[
            ("session", "string", "The session `run_start` gave."),
            ("program", "string", "A running live build's process ID or name."),
            VIA,
        ],
    },
];

impl Tool {
    fn listed(&self) -> Value {
        let mut properties = serde_json::Map::new();
        let mut required = Vec::new();
        for (name, kind, description) in self.params {
            let kind = match kind.strip_suffix('!') {
                Some(kind) => {
                    required.push(*name);
                    kind
                }
                None => kind,
            };
            let schema = match kind {
                "strings" => json!({ "type": "array", "items": { "type": "string" }, "description": description }),
                "fixes" => json!({ "type": "array", "description": description, "items": { "type": "object",
                    "properties": { "id": { "type": "string" }, "fix": { "type": "integer", "minimum": 0 } },
                    "required": ["id"] } }),
                _ => json!({ "type": kind, "description": description }),
            };
            properties.insert(name.to_string(), schema);
        }
        let annotations = match self.kind {
            Kind::Reads => json!({ "readOnlyHint": true, "openWorldHint": self.name == "source" }),
            Kind::Edits => json!({ "readOnlyHint": false, "destructiveHint": false }),
            Kind::Runs => json!({ "readOnlyHint": false }),
        };
        json!({
            "name": self.name,
            "description": self.description,
            "inputSchema": { "type": "object", "properties": properties, "required": required },
            "annotations": annotations,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A line written in pieces comes whole: its first piece waits while
    /// its end is still to come, a prompt comes as it is once it stayed so,
    /// a whole line comes at once, and what a program left as it ended
    /// comes as it is. Time is given, as how long the end stayed as it is.
    #[test]
    fn an_answer_ends_at_a_whole_line_or_a_prompt() {
        let (soon, later) = (PROMPT / 10, PROMPT);
        let piece = b"ready\ntondo: task ";
        assert!(unfinished(piece, 0, soon, false));
        assert_eq!(answer_end(piece, 0, soon, false), 6);
        assert!(!unfinished(piece, 0, later, false));
        assert_eq!(answer_end(piece, 0, later, false), piece.len());
        assert!(!unfinished(piece, 0, soon, true));
        assert_eq!(answer_end(piece, 0, soon, true), piece.len());
        let whole = b"tondo: task 1 waits here\n";
        assert!(!unfinished(whole, 0, Duration::ZERO, false));
        assert_eq!(answer_end(whole, 0, Duration::ZERO, false), whole.len());
        // From where the last answer ended: nothing new is nothing to wait for.
        assert!(!unfinished(piece, piece.len(), soon, false));
        assert_eq!(answer_end(piece, 6, soon, false), 6);
    }
}
