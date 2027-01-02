//! The `tondo` command.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use tondo::cli::print_json;
use tondo::driver;
use tondo::observe::Whose;
use tondo::target::Target;

/// What a usage error ends with: `main` shows the usage of its command
/// there (`tondo::cli`).
const USAGE: &str = "\u{0}usage";

/// Exit status for usage and toolchain failures (distinct from program errors).
const TOOL_FAILURE: u8 = 3;

/// The pipe `tondo mcp` gives a run in `TONDO_RUN_STARTS`, closed once the
/// program is built: its time counts from then, not from the build.
static RUN_STARTS: std::sync::Mutex<Option<i32>> = std::sync::Mutex::new(None);

fn main() -> ExitCode {
    // Taken out before anything starts a thread, so that no program inherits it.
    if let Some(fd) = std::env::var("TONDO_RUN_STARTS").ok().and_then(|fd| fd.parse().ok()) {
        unsafe { std::env::remove_var("TONDO_RUN_STARTS") };
        *RUN_STARTS.lock().unwrap_or_else(|e| e.into_inner()) = Some(fd);
    }
    tondo::parallel::deep(command)
}

/// `eprintln!` for what is said once the work is done, whose result does not wait on it:
/// the terminal may be gone by then, as when its window was closed.
macro_rules! tell {
    ($($text:tt)*) => {{
        let _ = std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("{}\n", format_args!($($text)*)));
    }};
}

fn command() -> ExitCode {
    // A panic of `tondo` itself says so, and what to give whoever looks at it.
    let panicked = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        panicked(info);
        let arguments: Vec<String> = std::env::args().skip(1).collect();
        // Another panic here, as where nothing can be written, would abort.
        tell!(
            "tondo: this is a bug of tondo {}, not of your program: `tondo {}` failed here, and \
             RUST_BACKTRACE=1 shows how it got there",
            driver::VERSION,
            arguments.join(" ")
        );
    }));
    // Output into a closed pipe ends `tondo` quietly, as `tondo api | head`
    // expects, instead of failing to print.
    #[cfg(unix)]
    {
        unsafe extern "C" {
            fn signal(signal: i32, handler: usize) -> usize;
        }
        const SIGPIPE: i32 = 13;
        const SIG_DFL: usize = 0;
        unsafe { signal(SIGPIPE, SIG_DFL) };
        // Ignored by whoever started `tondo`, it would leave it with no status
        // of the programs it runs.
        unsafe { signal(libc::SIGCHLD, SIG_DFL) };
    }
    let _temporaries = driver::Temporaries;
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let Some(command) = args.first().and_then(|a| a.to_str()) else {
        eprintln!("{}", tondo::cli::usage());
        return ExitCode::from(2);
    };
    // `--help` asks for a command's usage, before the program's arguments.
    let asks_help = args[1..].iter().take_while(|a| *a != "--").any(|a| a == "--help" || a == "-h");
    if asks_help && let Some(help) = tondo::cli::help(command) {
        print!("{help}");
        return ExitCode::SUCCESS;
    }
    // The tools that look at a running program reach one on another
    // machine, or in a container, with `--via <command>`.
    let mut args = args.clone();
    let observing = matches!(
        command,
        "ps" | "counters" | "trace" | "profile" | "dump" | "reload" | "blocked" | "requests" | "logpoint"
    );
    if let Some(at) = args.iter().position(|a| a == "--via").filter(|_| observing) {
        let Some(via) = args.get(at + 1).map(|v| v.to_string_lossy().into_owned()) else {
            eprintln!("tondo: --via takes the command that reaches the program, as `ssh host`");
            return ExitCode::from(2);
        };
        tondo::observe::reach_via(via);
        args.drain(at..at + 2);
    }
    // Where a build's time went, said after it (toolchain 7.20); what
    // follows `--` is the program's.
    let given = args.iter().position(|a| a == "--").unwrap_or(args.len());
    let timed = matches!(command, "build" | "check" | "run" | "test");
    if let Some(at) = args[..given].iter().position(|a| a == "--timings").filter(|_| timed) {
        tondo::times::keep(if command == "check" { "check" } else { "build" });
        args.remove(at);
    }
    let result = match command {
        "run" => run_command(&args[1..]),
        "build" => build_command(&args[1..]),
        "check" => check_command(&args[1..]),
        "expand" => expand_command(&args[1..]),
        "fmt" => fmt_command(&args[1..]),
        "api" => api_command(&args[1..]),
        "guide" => guide_command(&args[1..]),
        "update" => update_command(&args[1..]),
        "bind" => bind_command(&args[1..]),
        "graph" => graph_command(&args[1..]),
        "optimizations" => optimizations_command(&args[1..]),
        "size" => size_command(&args[1..]),
        "asm" => asm_command(&args[1..]),
        "compiler" => compiler_command(&args[1..]),
        "new" | "init" => create_command(command, &args[1..]),
        "add" => add_command(&args[1..]),
        "remove" => remove_command(&args[1..]),
        "fix" => fix_command(&args[1..]),
        "explain" => explain_command(&args[1..]),
        "model" => model_command(&args[1..]),
        "clean" => clean_command(&args[1..]),
        "test" => test_command(&args[1..]),
        "doc-test" => doc_test_command(&args[1..]),
        "lsp" => tondo::lsp::serve().map(|()| ExitCode::SUCCESS),
        "mcp" => match &args[1..] {
            [] => tondo::mcp::serve(false),
            [flag] if flag == "--fetch-sources" => tondo::mcp::serve(true),
            _ => Err("usage: tondo mcp [--fetch-sources]".to_string()),
        }
        .map(|()| ExitCode::SUCCESS),
        "reload" => reload_command(&args[1..]),
        "setup" => {
            let mut args = args[1..].to_vec();
            let json = take_flag(&mut args, "--json");
            match args.as_slice() {
                [] => tondo::setup::setup(None, json).map(|()| ExitCode::SUCCESS),
                [flag, vsix] if flag == "--vsix" => {
                    tondo::setup::setup(Some(Path::new(vsix)), json).map(|()| ExitCode::SUCCESS)
                }
                _ => Err(format!("setup takes only --vsix <file> and --json\n{USAGE}")),
            }
        }
        "ps" => ps_command(&args[1..]),
        "counters" => counters_command(&args[1..]),
        "blocked" => blocked_command(&args[1..]),
        "requests" => requests_command(&args[1..]),
        "eval" => eval_command(&args[1..]),
        "values" => values_command(&args[1..]),
        "logpoint" => logpoint_command(&args[1..]),
        "source" => source_command(&args[1..]),
        "relay" => match args.get(1).and_then(|a| a.to_str()) {
            Some(name) => tondo::observe::relay(name).map(|_| ExitCode::SUCCESS),
            None => Err(format!("relay takes a running program's process ID or name\n{USAGE}")),
        },
        "trace" => trace_command(&args[1..]),
        "profile" => profile_command(&args[1..]),
        "dump" => dump_command(&args[1..]),
        "debug" => debug_command(&args[1..]),
        "target" => target_command(&args[1..]),
        "dap" => dap_command(&args[1..]),
        "version" | "--version" | "-V" => {
            if args.iter().skip(1).any(|a| a == "--json") {
                let target = Target::machine().map(Target::name);
                let features = tondo::cli::FEATURES;
                let fields = serde_json::json!({
                    "version": driver::VERSION, "backend": "cranelift", "target": target, "features": features,
                });
                print_json("version", true, fields);
            } else {
                println!("tondo {} (native, cranelift)", driver::VERSION);
            }
            Ok(ExitCode::SUCCESS)
        }
        "help" | "--help" | "-h" => match args.get(1).and_then(|a| a.to_str()) {
            None => {
                println!("{}", tondo::cli::usage());
                Ok(ExitCode::SUCCESS)
            }
            Some("--all") => {
                print!("{}", tondo::cli::all());
                Ok(ExitCode::SUCCESS)
            }
            Some(name) => match tondo::cli::group(name).or_else(|| tondo::cli::help(name)) {
                Some(help) => {
                    print!("{help}");
                    Ok(ExitCode::SUCCESS)
                }
                None => Err(format!("no group or command `{name}`\n{USAGE}")),
            },
        },
        "completions" => match args.get(1).and_then(|a| a.to_str()).and_then(tondo::cli::completions) {
            Some(script) if args.len() == 2 => {
                print!("{script}");
                Ok(ExitCode::SUCCESS)
            }
            _ => Err(format!("completions are for bash, zsh or fish\n{USAGE}")),
        },
        file if file.ends_with(".to") => run(Path::new(file), &args[1..], &BuildOptions::default()),
        other => Err(format!("unknown command `{other}`\n{USAGE}")),
    };
    if let Some(timings) = tondo::times::text() {
        eprint!("{timings}");
    }
    // With `--json`, what goes wrong is JSON too, on stdout.
    let json = args[1..].iter().take_while(|a| *a != "--").any(|a| a == "--json")
        || args.windows(2).any(|w| w[0] == "--test-format" && w[1] != "human");
    if json && let Err(message) = &result {
        let (message, usage) = match message.strip_suffix(USAGE) {
            Some(message) => (message.trim_end(), true),
            None => (message.as_str(), false),
        };
        let status = if usage { 2 } else { TOOL_FAILURE };
        let fields = serde_json::json!({ "message": message, "usage": usage, "status": status });
        print_json("error", false, fields);
        return ExitCode::from(status);
    }
    result.unwrap_or_else(|message| match message.strip_suffix(USAGE) {
        // A usage error shows its command's usage, or every command's.
        Some(message) => {
            eprintln!("tondo: {}", message.trim_end());
            match tondo::cli::help(command) {
                Some(help) => eprint!("{help}"),
                None => eprintln!("{}", tondo::cli::usage()),
            }
            ExitCode::from(2)
        }
        None => {
            eprintln!("tondo: {message}");
            ExitCode::from(TOOL_FAILURE)
        }
    })
}

/// Takes `flag` out of the arguments: whether it was there.
fn take_flag(args: &mut Vec<OsString>, flag: &str) -> bool {
    let before = args.len();
    args.retain(|a| a != flag);
    args.len() != before
}

/// How the program's diagnostics are shown on stderr: as text, or as one
/// JSON array (`--diagnostic-format`, 22.3).
#[derive(Clone, Copy, Default, PartialEq)]
enum Shown {
    #[default]
    Human,
    Json,
}

fn show(analysis: &driver::Analysis, shown: Shown) {
    eprint!("{}", shown_text(analysis, shown));
}

/// What `show` prints of the diagnostics: nothing when there are none.
fn shown_text(analysis: &driver::Analysis, shown: Shown) -> String {
    if analysis.diags.list.is_empty() {
        return String::new();
    }
    match shown {
        Shown::Human => analysis.diags.render(&analysis.sources),
        Shown::Json => format!("{}\n", analysis.diags.json(&analysis.sources, &analysis.source_id)),
    }
}

/// The files where a build in the cache keeps what its diagnostics said,
/// as people read them and as JSON.
const SAID: [&str; 2] = [".diagnostics", ".diagnostics.json"];

/// Keeps beside a build in the cache what its diagnostics say, in each
/// form, so that a build taken from there says it again: a warning shows
/// until the code that causes it changes.
fn keep_said(dir: &Path, human: String, json: String) -> Result<(), String> {
    if human.is_empty() {
        return Ok(());
    }
    for (name, text) in SAID.iter().zip([human, json]) {
        let path = dir.join(name);
        std::fs::write(&path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    }
    Ok(())
}

/// Says again what a build taken from the cache said when it was made.
fn say_again(dir: &Path, json: bool) {
    if let Ok(text) = std::fs::read_to_string(dir.join(SAID[usize::from(json)])) {
        eprint!("{text}");
    }
}

/// The program to compile, and the arguments after it.
fn source_argument(args: &[OsString]) -> (PathBuf, &[OsString]) {
    match args {
        [flag, dir, rest @ ..] if flag == "--project" => (PathBuf::from(dir), rest),
        [path, rest @ ..] if path != "--" && !path.to_string_lossy().starts_with('-') => (PathBuf::from(path), rest),
        _ => (PathBuf::from("."), args),
    }
}

/// Takes `arg` as the program's project or file when it is one, for a
/// command that reads its arguments one by one, so that its options may
/// come before the program or after it.
fn take_source(source: &mut Option<PathBuf>, arg: &OsString, rest: &mut std::slice::Iter<OsString>) -> bool {
    if source.is_some() {
        return false;
    }
    if arg == "--project" {
        *source = rest.next().map(PathBuf::from);
        return source.is_some();
    }
    if arg != "--" && !arg.to_string_lossy().starts_with('-') {
        *source = Some(PathBuf::from(arg));
        return true;
    }
    false
}

/// The name of the executable built from `path`: the file's stem, or the
/// project directory's name.
fn program_name(path: &Path) -> Result<PathBuf, String> {
    let path = if path.is_dir() { std::fs::canonicalize(path).map_err(|e| e.to_string())? } else { path.to_path_buf() };
    let name = if path.is_dir() { path.file_name() } else { path.file_stem() };
    name.map(PathBuf::from).ok_or_else(|| format!("cannot name a program after {}", path.display()))
}

/// Shows diagnostics; returns the analysis only when it has no errors.
fn analyze(path: &Path, library: bool, shown: Shown) -> Result<Option<driver::Analysis>, String> {
    let analysis = if library { driver::analyze_library(path)? } else { driver::analyze(path)? };
    show(&analysis, shown);
    Ok(analysis.program.is_some().then_some(analysis))
}

fn check_command(args: &[OsString]) -> Result<ExitCode, String> {
    let (json, library) = (args.iter().any(|a| a == "--json"), args.iter().any(|a| a == "--library"));
    let unreached = args.iter().any(|a| a == "--unreached");
    let (docs, performance) = (args.iter().any(|a| a == "--docs"), args.iter().any(|a| a == "--performance"));
    let flags = ["--json", "--library", "--unreached", "--docs", "--performance"];
    let args: Vec<OsString> = args.iter().filter(|a| !flags.iter().any(|flag| *a == flag)).cloned().collect();
    let (path, rest) = source_argument(&args);
    if !rest.is_empty() {
        return Err(format!("unexpected arguments\n{USAGE}"));
    }
    if unreached {
        return tondo::affected::report_unreached(&path, json).map(|()| ExitCode::SUCCESS);
    }
    tondo::lints::ask_performance(performance);
    let mut analysis = if library { driver::analyze_library(&path)? } else { driver::check(&path)? };
    tondo::lints::run(&analysis.sources, &mut analysis.diags, docs, performance);
    let ok = analysis.program.is_some();
    if json {
        let diagnostics = analysis.diags.json(&analysis.sources, &analysis.source_id);
        let silenced = analysis.diags.silenced_json(&analysis.sources, &analysis.source_id);
        print_json("check", ok, serde_json::json!({ "diagnostics": diagnostics, "silenced": silenced }));
    } else {
        show(&analysis, Shown::Human);
    }
    Ok(if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

/// Shows the `impl` each `derive` of the program expanded to (27.3).
fn expand_command(args: &[OsString]) -> Result<ExitCode, String> {
    let mut args = args.to_vec();
    let json = take_flag(&mut args, "--json");
    let (path, rest) = source_argument(&args);
    if !rest.is_empty() {
        return Err(format!("unexpected arguments\n{USAGE}"));
    }
    let analysis = driver::check(&path)?;
    let ok = !analysis.diags.has_errors();
    if json {
        let expansions: Vec<serde_json::Value> = analysis
            .expansions
            .iter()
            .map(|e| serde_json::json!({ "derive": e.request, "location": e.location, "source": e.source }))
            .collect();
        let diagnostics = analysis.diags.json(&analysis.sources, &analysis.source_id);
        print_json("expand", ok, serde_json::json!({ "expansions": expansions, "diagnostics": diagnostics }));
        return Ok(if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE });
    }
    for expansion in &analysis.expansions {
        println!("// {} ({})\n{}", expansion.request, expansion.location, expansion.source.trim_end());
        println!();
    }
    if !ok {
        show(&analysis, Shown::Human);
        return Ok(ExitCode::FAILURE);
    }
    Ok(ExitCode::SUCCESS)
}

/// Builds the tests of a project, runs those selected and reports them
/// (testing 10).
fn rest_json(args: &[OsString]) -> bool {
    args.iter().any(|arg| arg == "--json")
}

fn test_command(args: &[OsString]) -> Result<ExitCode, String> {
    tested(args, false)
}

/// `tondo test`, or with `only_read` what it refuses before it builds
/// anything, for the options `--series` gives to every `tondo`.
fn tested(args: &[OsString], only_read: bool) -> Result<ExitCode, String> {
    use tondo::runner::{self, Codeowners, Glob, Order, Selector};
    if args.iter().any(|arg| arg == "--series") {
        return series_command(args);
    }
    let projects = args.iter().take_while(|a| !a.to_string_lossy().starts_with('-')).count();
    if projects > 1 {
        return several_tests(&args[..projects], &args[projects..]);
    }
    let (path, rest) = match args.first() {
        Some(first) if !first.to_string_lossy().starts_with('-') => (PathBuf::from(first), &args[1..]),
        _ => source_argument(args),
    };
    // The project may also come after the options.
    let (mut path, mut path_given) = (path, rest.len() < args.len());
    let mut options = runner::Options {
        selector: Selector::All,
        shard: None,
        order: Order::Canonical,
        list: false,
        models: false,
        jobs: 1,
        timeout: std::time::Duration::from_secs(60),
        retry: 0,
        repeat: 1,
        schedules: None,
        orders: None,
        workers: None,
        record: None,
        codeowners: Codeowners::Auto,
        show_output: false,
        allow_empty: false,
        deny_skips: false,
        allow_flaky: false,
        lock_order: false,
        heap_check: false,
        checks: false,
        json: false,
        events: false,
        reports: Vec::new(),
        coverage: false,
        artifacts: None,
        update_snapshots: false,
        launcher: None,
        exec: Vec::new(),
        bench: None,
        save_baseline: None,
        baseline: None,
        since: None,
        max_regression: None,
        by_instructions: false,
        layouts: Vec::new(),
        counting_regions: None,
        profile: None,
        fuzz: None,
    };
    let mut diagnostics_json = false;
    let (mut bench, mut bench_time) = (false, 3.0);
    let mut fuzz = runner::Fuzz { time: None, timeout: std::time::Duration::from_secs(1), memory: 2048, corpus: None };
    let mut fuzzing = false;
    let (mut save, mut baseline, mut against) = (None, None, None);
    let mut compiler: Option<String> = None;
    let mut same = false;
    let mut layouts = 1u64;
    let (mut statically, mut debug, mut library, mut watch) = (false, false, false, false);
    let mut target = None;
    let usage = |message: String| format!("{message}\n{USAGE}");
    // A count written canonically: `0` or digits without a leading zero.
    let count = |text: &str, flag: &str| {
        text.parse::<u64>()
            .ok()
            .filter(|_| text == "0" || (!text.starts_with('0') && text.bytes().all(|b| b.is_ascii_digit())))
            .ok_or_else(|| usage(format!("{flag} takes a number written without sign or leading zeros")))
    };
    let (mut seed, mut random, mut seen) = (None, false, Vec::new());
    let (mut schedules, mut affected, mut bisect) = (None, None, None);
    let mut bisect_with: Option<String> = None;
    let mut rest = rest.iter();
    while let Some(arg) = rest.next() {
        let flag = arg.to_string_lossy().into_owned();
        if seen.contains(&flag) && flag != "--report" && flag != "--exact" {
            return Err(usage(format!("{flag} appears twice")));
        }
        seen.push(flag.clone());
        let mut value = || {
            rest.next().map(|v| v.to_string_lossy().into_owned()).ok_or_else(|| usage(format!("{flag} needs a value")))
        };
        match flag.as_str() {
            "--exact" if let Selector::Exact(ids) = &mut options.selector => ids.push(value()?),
            "--filter" | "--glob" | "--exact" if !matches!(options.selector, Selector::All) => {
                return Err(usage("give only one of --filter, --glob and --exact".into()));
            }
            "--affected" => affected = Some(value()?),
            "--bisect" => bisect = Some(value()?),
            "--bisect-with" => bisect_with = Some(value()?),
            "--filter" => options.selector = Selector::Filter(value()?),
            "--glob" => options.selector = Selector::Glob(Glob::parse(&value()?).map_err(usage)?),
            "--exact" => options.selector = Selector::Exact(vec![value()?]),
            "--shard" => {
                let text = value()?;
                let parts = text.split_once('/').map(|(i, n)| (count(i, "--shard"), count(n, "--shard")));
                match parts {
                    Some((Ok(index), Ok(total))) if index >= 1 && index <= total => {
                        options.shard = Some((index, total))
                    }
                    _ => return Err(usage(format!("--shard takes index/count with 1 <= index <= count, not {text}"))),
                }
            }
            "--order" => match value()?.as_str() {
                "canonical" => random = false,
                "random" => random = true,
                other => return Err(usage(format!("--order is canonical or random, not {other}"))),
            },
            "--seed" => {
                let text = value()?;
                let valid = (1..=16).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_hexdigit());
                seed = Some(
                    valid
                        .then(|| u64::from_str_radix(&text, 16).ok())
                        .flatten()
                        .ok_or_else(|| usage(format!("--seed takes one to sixteen hexadecimal digits, not {text}")))?,
                );
            }
            "--list" => options.list = true,
            "--bench" => bench = true,
            "--models" => options.models = true,
            "--fuzz" => fuzzing = true,
            "--fuzz-time" | "--fuzz-timeout" => {
                let seconds = value()?
                    .parse::<f64>()
                    .ok()
                    .filter(|s| s.is_finite() && *s > 0.0)
                    .ok_or_else(|| usage(format!("{flag} takes a positive number of seconds")))?;
                let duration = std::time::Duration::from_secs_f64(seconds);
                match flag.as_str() {
                    "--fuzz-time" => fuzz.time = Some(duration),
                    _ => fuzz.timeout = duration,
                }
            }
            "--fuzz-memory" => fuzz.memory = count(&value()?, "--fuzz-memory")?.max(1),
            "--fuzz-corpus" => fuzz.corpus = Some(PathBuf::from(value()?)),
            "--bench-time" => {
                bench_time = value()?
                    .parse::<f64>()
                    .ok()
                    .filter(|s| s.is_finite() && *s > 0.0)
                    .ok_or_else(|| usage("--bench-time takes a positive number of seconds".into()))?;
            }
            "--profile" => {
                options.profile = Some(match value()?.as_str() {
                    "cpu" => tondo::profile::Kind::Cpu,
                    "instructions" => tondo::profile::Kind::Instructions,
                    "memory" => tondo::profile::Kind::Memory,
                    other => return Err(usage(format!("--profile is cpu, instructions or memory, not {other}"))),
                });
                if let Some(Err(why)) = options.profile.map(|kind| kind.here("--profile cpu")) {
                    return Err(why);
                }
            }
            "--save-baseline" => save = Some(value()?),
            "--baseline" => baseline = Some(value()?),
            "--against" => against = Some(value()?),
            "--compiler" => compiler = Some(value()?),
            "--same" => same = true,
            "--fresh" => return Err(usage("--fresh measures a series again: it goes with --series".into())),
            "--max-regression" => {
                let percent = value()?
                    .trim_end_matches('%')
                    .parse::<f64>()
                    .ok()
                    .filter(|p| p.is_finite() && *p >= 0.0)
                    .ok_or_else(|| usage("--max-regression takes a percent, as `--max-regression 5`".into()))?;
                options.max_regression = Some(percent / 100.0);
            }
            "--layouts" => {
                layouts = value()?
                    .parse::<u64>()
                    .ok()
                    .filter(|n| (2..=16).contains(n))
                    .ok_or_else(|| usage("--layouts takes how many layouts to measure in, from 2 to 16".into()))?;
            }
            "--regression-by" => {
                options.by_instructions = match value()?.as_str() {
                    "time" => false,
                    "instructions" => true,
                    other => return Err(usage(format!("--regression-by is time or instructions, not {other}"))),
                };
            }
            "--coverage" => options.coverage = true,
            "--watch" => watch = true,
            "--jobs" => {
                options.jobs = count(&value()?, "--jobs")
                    .ok()
                    .filter(|&n| n > 0)
                    .map(|n| n as usize)
                    .ok_or_else(|| usage("--jobs takes a positive number".into()))?
            }
            "--workers" => {
                options.workers = Some(
                    count(&value()?, "--workers")
                        .ok()
                        .filter(|n| (1..=1024).contains(n))
                        .map(|n| n as u32)
                        .ok_or_else(|| usage("--workers takes a number of workers from 1 to 1024".into()))?,
                )
            }
            "--timeout" => {
                let seconds: f64 = value()?
                    .parse()
                    .ok()
                    .filter(|&s: &f64| s > 0.0 && s.is_finite())
                    .ok_or_else(|| usage("--timeout takes a positive number of seconds".into()))?;
                options.timeout = std::time::Duration::from_secs_f64(seconds);
            }
            "--retry" => options.retry = count(&value()?, "--retry")? as u32,
            "--repeat" => {
                options.repeat = count(&value()?, "--repeat")?
                    .try_into()
                    .ok()
                    .filter(|&n: &u32| n > 0)
                    .ok_or_else(|| usage("--repeat takes a positive number".into()))?
            }
            "--record" => options.record = Some(PathBuf::from(value()?)),
            "--schedules" => {
                let given = value()?;
                schedules = Some(match given.as_str() {
                    "all" => {
                        options.orders = Some(runner::Orders::All(runner::ORDERS));
                        1
                    }
                    _ if let Some(limit) = given.strip_prefix("all:") => {
                        let limit = count(limit, "--schedules all:")?;
                        options.orders = Some(runner::Orders::All(limit.max(1) as usize));
                        1
                    }
                    _ if let Some(path) = given.strip_prefix("at:") => {
                        options.orders = Some(runner::Orders::At(path.to_string()));
                        1
                    }
                    _ => count(&given, "--schedules")?
                        .try_into()
                        .ok()
                        .filter(|&n: &u32| n > 0)
                        .ok_or_else(|| usage("--schedules takes a positive number, `all` or `at:0.2.1`".into()))?,
                })
            }
            "--codeowners" => {
                options.codeowners = match value()?.as_str() {
                    "auto" => Codeowners::Auto,
                    "none" => Codeowners::None,
                    "" => return Err(usage("--codeowners takes auto, none or a path".into())),
                    path => Codeowners::Path(path.to_string()),
                }
            }
            "--show-output" => options.show_output = true,
            "--allow-empty" => options.allow_empty = true,
            "--static" => statically = true,
            "--debug" => debug = true,
            "--library" => library = true,
            "--target" => {
                let parsed = Target::parse(&value()?)?;
                driver::set_target(parsed.project());
                target = Some(parsed);
            }
            "--cpu" => driver::set_cpu(&value()?),
            "--no-logpoints" => driver::set_no_logpoints(),
            "--no-lifetimes" => driver::set_no_lifetimes(),
            "--deny-skips" => options.deny_skips = true,
            "--allow-flaky" => options.allow_flaky = true,
            "--lock-order" => options.lock_order = true,
            "--heap-check" => options.heap_check = true,
            "--checks" => options.checks = true,
            // The report as JSON, as `--test-format json` gives it.
            "--json" => options.json = true,
            "--update-snapshots" => options.update_snapshots = true,
            "--artifacts" => options.artifacts = Some(PathBuf::from(value()?)),
            "--exec" => {
                options.exec = value()?.split_whitespace().map(String::from).collect();
                if options.exec.is_empty() {
                    return Err(usage("--exec names a command, as `--exec \"perf record -g\"`".into()));
                }
            }
            "--test-format" => match value()?.as_str() {
                "human" => (options.json, options.events) = (false, false),
                "json" => (options.json, options.events) = (true, false),
                "events" => (options.json, options.events) = (true, true),
                other => return Err(usage(format!("--test-format is human, json or events, not {other}"))),
            },
            "--diagnostic-format" => match value()?.as_str() {
                "human" => diagnostics_json = false,
                "json" => diagnostics_json = true,
                other => return Err(usage(format!("--diagnostic-format is human or json, not {other}"))),
            },
            "--report" => {
                let text = value()?;
                use runner::Report;
                let kinds = [
                    ("json", Report::Json),
                    ("junit", Report::Junit),
                    ("coverage", Report::Coverage),
                    ("lcov", Report::Lcov),
                    ("markdown", Report::Markdown),
                    ("html", Report::Html),
                ];
                let report = match text.split_once('=') {
                    Some((kind, path)) if !path.is_empty() && kinds.iter().any(|(k, _)| *k == kind) => {
                        (kinds.iter().find(|(k, _)| *k == kind).unwrap().1, PathBuf::from(path))
                    }
                    _ => {
                        let message = format!(
                            "--report takes json=, junit=, coverage=, lcov=, markdown= or html= and a path, not {text}"
                        );
                        return Err(usage(message));
                    }
                };
                if options.reports.iter().any(|(_, p)| *p == report.1) {
                    return Err(usage(format!("two reports go to {}", report.1.display())));
                }
                options.reports.push(report);
            }
            // The option before it took its id; a project may come here.
            other
                if !other.starts_with('-')
                    && seen.iter().rev().nth(1).is_some_and(|flag| flag == "--exact")
                    && (path_given || !Path::new(other).exists()) =>
            {
                return Err(usage(format!("--exact takes one id: write it again for each, as `--exact {other}`")));
            }
            other if !path_given && !other.starts_with('-') => (path, path_given) = (PathBuf::from(other), true),
            other => return Err(usage(format!("unknown option {other}"))),
        }
    }
    let given = |flag: &str| seen.iter().any(|s| s == flag);
    if path.is_file() {
        return Err(test_file(&path));
    }
    if bisect.is_none() && bisect_with.is_some() {
        return Err(usage("--bisect-with says how each commit builds its tondo: it goes with --bisect".into()));
    }
    if let Some(good) = bisect {
        let selection = match &options.selector {
            Selector::Exact(ids) => ids.iter().flat_map(|id| ["--exact".to_string(), id.clone()]).collect(),
            Selector::Filter(text) => vec!["--filter".to_string(), text.clone()],
            _ => return Err(usage("--bisect takes the test to look for, with --exact or --filter".into())),
        };
        // With --bench, what regressed from the good commit's measures.
        let benching = match (bench, options.max_regression) {
            (true, Some(max)) => {
                let mut arguments = vec!["--max-regression".to_string(), format!("{}", max * 100.0)];
                if options.by_instructions {
                    arguments.extend(["--regression-by".to_string(), "instructions".to_string()]);
                }
                if given("--bench-time") {
                    arguments.extend(["--bench-time".to_string(), bench_time.to_string()]);
                }
                let baseline = tondo::driver::temporary("bisect-baseline");
                Some(tondo::bisect::Benching { arguments, baseline })
            }
            (true, None) => {
                return Err(usage(
                    "--bisect with --bench looks for where a benchmark regressed: say by how much, as --max-regression 5"
                        .into(),
                ));
            }
            (false, _) => None,
        };
        let json = rest_json(args);
        let found = tondo::bisect::bisect(&path, &good, &selection, benching.as_ref(), bisect_with.as_deref(), json);
        if let Some(benching) = &benching {
            let _ = std::fs::remove_file(&benching.baseline);
        }
        return found.map(|()| ExitCode::SUCCESS);
    }
    if let Some(rev) = affected {
        if !matches!(options.selector, Selector::All) {
            return Err(usage("--affected chooses the tests: it does not go with --filter, --glob or --exact".into()));
        }
        let ids = tondo::affected::tests(&path, &rev)?;
        if ids.is_empty() {
            println!("no test reaches what changed since {rev}");
            return Ok(ExitCode::SUCCESS);
        }
        options.selector = Selector::Exact(ids);
    }
    if seed.is_some() && !random && schedules.is_none() {
        return Err(usage("--seed goes with --order random or --schedules".into()));
    }
    let campaign = ["--repeat", "--retry", "--allow-flaky", "--list", "--update-snapshots"];
    if schedules.is_some()
        && let Some(flag) = campaign.iter().find(|f| given(f))
    {
        return Err(usage(format!("--schedules runs everything once per order; it does not go with {flag}")));
    }
    if schedules.is_some() && given("--workers") {
        return Err(usage("--schedules runs the tasks on one worker; it does not go with --workers".into()));
    }
    if given("--repeat") && (given("--retry") || given("--allow-flaky")) {
        return Err(usage("--repeat runs everything again; it does not go with --retry or --allow-flaky".into()));
    }
    let listing = ["--show-output", "--deny-skips", "--retry", "--repeat", "--allow-flaky", "--coverage"];
    if options.list
        && let Some(flag) = listing.iter().find(|f| given(f))
    {
        return Err(usage(format!("--list runs nothing, so it does not go with {flag}")));
    }
    if options.update_snapshots {
        // Snapshots are written in one known order (9.7).
        let incompatible = ["--shard", "--retry", "--repeat", "--allow-flaky", "--list"];
        if let Some(flag) = incompatible.iter().find(|f| given(f)) {
            return Err(usage(format!("--update-snapshots does not go with {flag}")));
        }
        if options.jobs != 1 || random {
            return Err(usage("--update-snapshots runs with --jobs 1 and the canonical order".into()));
        }
    }
    if options.list && given("--exec") {
        return Err(usage("--list runs nothing, so it does not go with --exec".into()));
    }
    if options.list && given("--artifacts") {
        return Err(usage("--list attaches nothing, so it does not go with --artifacts".into()));
    }
    if options.list && !options.reports.is_empty() {
        return Err(usage("--list writes no report; use --test-format json".into()));
    }
    if given("--bench-time") && !bench {
        return Err(usage("--bench-time is how long each benchmark measures for: it goes with --bench".into()));
    }
    let comparing = [
        "--save-baseline",
        "--baseline",
        "--against",
        "--compiler",
        "--max-regression",
        "--regression-by",
        "--layouts",
    ];
    if !bench && let Some(flag) = comparing.iter().find(|f| given(f)) {
        return Err(usage(format!("{flag} is about benchmarks: it goes with --bench")));
    }
    // `--compiler`'s other tondo measures its own layouts, as it is given
    // the same arguments; a revision's tests are built here, in one.
    if given("--layouts") && against.is_some() {
        return Err(usage(
            "--layouts measures this code's tests in several layouts, --against another revision's in one: compare layouts with --compiler or with --baseline".into(),
        ));
    }
    if against.is_some() && compiler.is_some() {
        return Err(usage(
            "--against compares with a revision, --compiler with another tondo: choose one, with --baseline <path> beside it if you hold the rows to a saved baseline too"
                .into(),
        ));
    }
    if given("--regression-by") && !given("--max-regression") {
        return Err(usage("--regression-by says what --max-regression judges: add --max-regression <percent>".into()));
    }
    if given("--max-regression") && baseline.is_none() && against.is_none() && compiler.is_none() {
        return Err(usage(
            "--max-regression compares with a baseline: add --baseline <name>, --against <revision> or --compiler <tondo>"
                .into(),
        ));
    }
    if options.list
        && let Some(flag) = comparing.iter().find(|f| given(f))
    {
        return Err(usage(format!("--list measures nothing, so it does not go with {flag}")));
    }
    options.save_baseline = save.map(|name| baseline_path(&path, &name)).transpose()?;
    // Beside `--against` or `--compiler`, a saved baseline is a second one
    // each row is held to, as the last table against Go (testing 10.4).
    let saved = baseline.map(|name| baseline_path(&path, &name)).transpose()?;
    match against.is_some() || compiler.is_some() {
        true => options.since = saved,
        false => options.baseline = saved.map(runner::Baseline::Saved),
    }
    // An input the run cannot read (testing 9.6), before another tondo or
    // revision measures anything.
    if let Some(since) = options.since.as_ref().filter(|since| !since.is_file()) {
        eprintln!(
            "tondo: cannot read the baseline {}: `tondo test --bench --save-baseline` writes one",
            since.display()
        );
        return Ok(ExitCode::FAILURE);
    }
    if bench {
        // Benchmarks run one at a time, in the optimized build that counts
        // nothing.
        let measuring = ["--debug", "--coverage", "--jobs", "--retry", "--repeat", "--allow-flaky", "--schedules"];
        if let Some(flag) = measuring.iter().chain(&["--update-snapshots"]).find(|f| given(f)) {
            return Err(usage(format!(
                "--bench measures each benchmark once, alone and optimized; it does not go with {flag}"
            )));
        }
        if options.counting() {
            return Err(usage(
                "--bench measures a build that counts nothing; it does not go with a report of coverage".into(),
            ));
        }
        options.bench = Some(std::time::Duration::from_secs_f64(bench_time));
        driver::set_measured();
    }
    // Recorded, the tests run in a debug build, which records its runs.
    if options.record.is_some() {
        if !cfg!(any(target_os = "linux", target_os = "macos")) {
            return Err("a run is recorded on Linux and macOS".into());
        }
        let measuring = ["--bench", "--fuzz", "--coverage", "--list", "--watch", "--target", "--profile"];
        if let Some(flag) = measuring.iter().find(|f| given(f)) {
            return Err(usage(format!("--record replays the tests that fail; it does not go with {flag}")));
        }
        debug = true;
    }
    let fuzz_flags = ["--fuzz-time", "--fuzz-timeout", "--fuzz-memory", "--fuzz-corpus"];
    if !fuzzing && let Some(flag) = fuzz_flags.iter().find(|f| given(f)) {
        return Err(usage(format!("{flag} is about the search of fuzz tests: it goes with --fuzz")));
    }
    if fuzzing {
        // The search counts what runs, and runs until it is told to stop.
        let searching = ["--list", "--bench", "--coverage", "--retry", "--repeat", "--schedules", "--watch"];
        if let Some(flag) = searching.iter().chain(&["--update-snapshots"]).find(|f| given(f)) {
            return Err(usage(format!("--fuzz searches for inputs that fail; it does not go with {flag}")));
        }
        if options.counting() {
            return Err(usage("--fuzz counts what runs for itself; it does not go with a report of coverage".into()));
        }
        options.fuzz = Some(fuzz);
    }
    let once = ["--list", "--update-snapshots", "--report"];
    if watch && let Some(flag) = once.iter().find(|f| given(f)) {
        return Err(usage(format!("--watch runs the tests again and again; it does not go with {flag}")));
    }
    // A seed chosen now is shown, so the orders can be repeated.
    let chosen = seed.is_none();
    let seed = seed.unwrap_or_else(|| {
        let entropy = format!("{:?}{}", std::time::SystemTime::now(), std::process::id());
        let digest = tondo::hash::sha256(entropy.as_bytes());
        u64::from_be_bytes(digest[..8].try_into().unwrap())
    });
    if random {
        options.order = Order::Random(seed, chosen);
    }
    options.schedules = schedules.map(|count| (count, seed, chosen));
    if only_read {
        return Ok(ExitCode::SUCCESS);
    }
    // The build is reused while nothing it reads changes; a list needs
    // only the tests' tree.
    if !options.list {
        driver::ready(target)?;
    }
    options.launcher = target.map(Target::launcher).transpose()?.flatten();
    let (list, coverage) = (options.list, options.counting() || options.fuzz.is_some());
    let fuzz = options.fuzz.is_some();
    let live = options.record.is_some();
    let build = TestBuild { library, debug, statically, target, diagnostics_json, list, coverage, fuzz, live };
    if let Some(reference) = against {
        options.baseline = Some(runner::Baseline::Revision(revision_tests(&path, &reference, &build)?));
    }
    if let Some(reference) = compiler {
        options.baseline = Some(compiler_baseline(&reference, &path, args, same, library)?);
    }
    // The same tests counting the regions their functions set up, which
    // the build that measures does not pay for; not for another tondo's
    // baseline, which says nothing of them.
    if options.bench.is_some() && !driver::regions_off() && std::env::var_os(tondo::runner::REGIONS_UNCOUNTED).is_none()
    {
        driver::set_count_regions(true);
        let built = build_tests(&path, &build);
        driver::set_count_regions(false);
        if let Some((executable, _)) = built? {
            options.counting_regions = Some(executable);
        }
    }
    // The same tests with their functions in other orders.
    for seed in 1..layouts {
        driver::set_layout_seed(Some(Some(seed)));
        let built = build_tests(&path, &build);
        driver::set_layout_seed(None);
        let Some((executable, _)) = built? else { break };
        options.layouts.push(executable);
    }
    if watch {
        return watch_tests(&path, &build, &mut options);
    }
    run_tests(&path, &build, &options)
}

/// `tondo test` of several projects: each in turn, with the same options,
/// under its name, as one command can judge every benchmark of a change;
/// it fails if one fails, and as a tool failed if one did. What writes one
/// report, baseline or stream of data takes one project at a time.
fn several_tests(projects: &[OsString], options: &[OsString]) -> Result<ExitCode, String> {
    const ONE: [&str; 6] = ["--report", "--save-baseline", "--test-format", "--json", "--watch", "--list"];
    if let Some(flag) = options.iter().find(|a| ONE.iter().any(|one| a.to_string_lossy() == *one)) {
        return Err(format!(
            "{} takes one project at a time: run `tondo test` once for each\n{USAGE}",
            flag.to_string_lossy()
        ));
    }
    let (mut failed, mut broke) = (false, false);
    for (index, project) in projects.iter().enumerate() {
        if index > 0 {
            println!();
        }
        println!("== {}", project.to_string_lossy());
        let mut args = vec![project.clone()];
        args.extend(options.iter().cloned());
        match test_command(&args) {
            Ok(code) if code == ExitCode::SUCCESS => {}
            Ok(code) if code == ExitCode::from(TOOL_FAILURE) => broke = true,
            Ok(_) => failed = true,
            Err(why) => {
                eprintln!("tondo: {}: {why}", project.to_string_lossy());
                broke = true;
            }
        }
    }
    Ok(match (broke, failed) {
        (true, _) => ExitCode::from(TOOL_FAILURE),
        (false, true) => ExitCode::FAILURE,
        (false, false) => ExitCode::SUCCESS,
    })
}

/// What to write when `tondo test` is given a file: the directory of its
/// project, the nearest that has `tondo.toml`, or else `src/main.to`, or
/// else `main.to`.
fn test_file(file: &Path) -> String {
    let whole = std::fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf());
    let project = ["tondo.toml", "src/main.to", "main.to"]
        .iter()
        .find_map(|name| whole.ancestors().skip(1).find(|dir| dir.join(name).exists()));
    let here = std::env::current_dir().ok().and_then(|dir| std::fs::canonicalize(dir).ok());
    let project = match project {
        Some(dir) if Some(dir) == here.as_deref() => ".".to_string(),
        Some(dir) => dir.display().to_string(),
        None => "<project>".to_string(),
    };
    format!(
        "{} is a file: tondo test runs the tests of a project, given its directory: `tondo test {project}`, \
         and `--filter <text>` keeps the tests whose ids hold the text",
        file.display()
    )
}

/// Where a baseline of benchmarks is (testing 10.4): a name, as `main`, is
/// `target/bench/main.json` in the project; a path is itself.
fn baseline_path(project: &Path, name: &str) -> Result<PathBuf, String> {
    if name.contains('/') || name.ends_with(".json") {
        return Ok(PathBuf::from(name));
    }
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)) {
        return Err(format!(
            "{name:?} cannot name a baseline: use letters, digits, `.`, `_` and `-`, as `main`, or give a path"
        ));
    }
    let root = if project.is_file() { project.parent().unwrap_or(project) } else { project };
    Ok(root.join("target/bench").join(format!("{name}.json")))
}

/// What another `tondo` measures of the same benchmarks, for `--compiler`
/// (testing 10.4): it runs them as asked, saving a baseline, which these
/// are compared with.
fn compiler_baseline(
    reference: &str,
    path: &Path,
    args: &[OsString],
    same: bool,
    library: bool,
) -> Result<tondo::runner::Baseline, String> {
    let compared = driver::against_compiler(reference, path, same)?;
    driver::tests_compile(path, library)?;
    let (name, executable) = (compared.revision.clone(), compared.executable.clone());
    let saved = driver::cache_dir().join(format!("compiler-baseline-{}.json", std::process::id()));
    // The same tests and measures, but what compares, reports or writes.
    const OURS: [&str; 9] = [
        "--compiler",
        "--baseline",
        "--against",
        "--save-baseline",
        "--max-regression",
        "--regression-by",
        "--report",
        "--test-format",
        "--profile",
    ];
    let mut forwarded = Vec::new();
    let mut given = args.iter();
    while let Some(arg) = given.next() {
        if OURS.iter().any(|flag| arg == *flag) {
            given.next();
        } else if arg != "--json" && arg != "--same" {
            forwarded.push(arg.clone());
        }
    }
    eprintln!("tondo: measuring the benchmarks with the tondo of {reference}, to compare with");
    let ran = std::process::Command::new(&executable)
        .arg("test")
        .args(&forwarded)
        .arg("--save-baseline")
        .arg(&saved)
        .env(tondo::runner::REGIONS_UNCOUNTED, "1")
        .stdout(std::process::Stdio::null())
        .status()
        .map_err(|e| format!("cannot run {}: {e}", executable.display()))?;
    if !saved.is_file() {
        if let Some(why) = driver::tests_refused(path, library, &executable) {
            // Whoever reads the errors has its diagnostics already, as that
            // `tondo` wrote them itself, unless it stopped before it read
            // the code, as at an option that it does not know.
            let refused = why.lines().next().unwrap_or_default();
            let written = ran.code() == Some(1) && !rest_json(args);
            return Err(if written { format!("{refused} its diagnostics are above") } else { why });
        }
        return Err(format!("the tondo of {reference} measured nothing (it ended with {ran}): run it to see why"));
    }
    let commit = if Path::new(reference).is_file() { String::new() } else { name };
    // Where to look beside a row that moved: the code each test reaches
    // that the other makes otherwise.
    let code = driver::changed_by_test(path, &executable).unwrap_or_else(|why| {
        eprintln!("tondo: cannot tell what code changed: {why}");
        Vec::new()
    });
    let (sha256, ours) = (compared.sha256, compared.ours);
    Ok(tondo::runner::Baseline::Compiler { name: reference.to_string(), commit, sha256, ours, saved, code })
}

/// `tondo test <projects> --bench --series <base>..<head>` (testing 10.4):
/// the options the whole alone takes are kept apart, and every other one
/// goes to each `tondo` as given.
fn series_command(args: &[OsString]) -> Result<ExitCode, String> {
    let usage = |message: &str| format!("{message}\n{USAGE}");
    let mut projects: Vec<PathBuf> =
        args.iter().take_while(|a| !a.to_string_lossy().starts_with('-')).map(PathBuf::from).collect();
    let mut rest = args[projects.len()..].iter().map(|a| a.to_string_lossy().into_owned());
    let (mut range, mut bench, mut fresh, mut json) = (None, false, false, false);
    let (mut measuring, mut whole) = (Vec::new(), Vec::new());
    while let Some(arg) = rest.next() {
        let mut value = || rest.next().ok_or_else(|| usage(&format!("{arg} needs a value")));
        match arg.as_str() {
            "--series" => range = Some(value()?),
            "--bench" => bench = true,
            "--fresh" => fresh = true,
            "--json" => json = true,
            "--layouts" | "--max-regression" | "--regression-by" | "--baseline" => {
                let given = value()?;
                whole.extend([arg, given]);
            }
            "--compiler" | "--against" | "--same" | "--save-baseline" | "--report" | "--test-format" | "--watch"
            | "--list" | "--bisect" | "--affected" | "--profile" | "--fuzz" => {
                return Err(usage(&format!(
                    "--series measures a range of tondos, each against the one before and the last against the \
                     first: it does not go with {arg}"
                )));
            }
            _ => measuring.push(arg),
        }
    }
    if !bench {
        return Err(usage("--series is about benchmarks: it goes with --bench"));
    }
    if projects.is_empty() {
        projects.push(PathBuf::from("."));
    }
    let range = range.ok_or_else(|| usage("--series needs <base>..<head>"))?;
    // What the test command refuses, before a series builds or checks its
    // compilers: each measures with these, the whole against another.
    for project in &projects {
        let given = ["--bench", "--compiler", &range].into_iter().map(OsString::from);
        let options = measuring.iter().chain(&whole).map(OsString::from);
        let args: Vec<OsString> = std::iter::once(project.into()).chain(given).chain(options).collect();
        let read = tested(&args, true)?;
        if read != ExitCode::SUCCESS {
            return Ok(read);
        }
    }
    let series = tondo::runner::series::Series { range, projects, measuring, whole, fresh, json };
    tondo::runner::series::run(&series)
}

/// The tests of the project as a git revision has it, for `--against`
/// (testing 10.4): its files, extracted once per commit into the cache,
/// and their tests built as these are.
fn revision_tests(path: &Path, reference: &str, build: &TestBuild) -> Result<tondo::runner::Revision, String> {
    let (commit, dir) = driver::revision(path, reference)?;
    eprintln!("tondo: building the tests of {reference} ({}) to compare with", &commit[..commit.len().min(12)]);
    let (executable, tree) = build_tests(&dir, build)?
        .ok_or(format!("the tests of {reference} do not compile, so there is nothing to compare with"))?;
    Ok(tondo::runner::Revision { name: reference.to_string(), commit, dir, executable, tree })
}

/// Builds the tests and runs those selected, as `tondo test` does once.
fn run_tests(path: &Path, build: &TestBuild, options: &tondo::runner::Options) -> Result<ExitCode, String> {
    use tondo::runner;
    let Some((executable, tree)) = build_tests(path, build)? else {
        // A report says it did not compile (testing 15.6).
        return Ok(match runner::uncompiled(path, options) {
            Err(runner::Failure::Output(message)) => {
                eprintln!("tondo: {message}");
                ExitCode::from(TOOL_FAILURE)
            }
            _ => ExitCode::FAILURE,
        });
    };
    match runner::test(path, &executable, &tree, options) {
        Ok(failed) => Ok(if failed { ExitCode::FAILURE } else { ExitCode::SUCCESS }),
        Err(runner::Failure::Input(message) | runner::Failure::Empty(message)) => {
            eprintln!("tondo: {message}");
            Ok(ExitCode::FAILURE)
        }
        Err(runner::Failure::Output(message)) => {
            eprintln!("tondo: {message}");
            Ok(ExitCode::from(TOOL_FAILURE))
        }
        Err(runner::Failure::Interrupted(forced)) => Ok(ExitCode::from(if forced { TOOL_FAILURE } else { 4 })),
    }
}

/// `tondo test --watch` (testing 10.2): runs the tests selected, then,
/// each time the files of the project change, those the change may affect,
/// until it is interrupted.
fn watch_tests(path: &Path, build: &TestBuild, options: &mut tondo::runner::Options) -> Result<ExitCode, String> {
    use tondo::runner::{self, Selector};
    runner::listen();
    let stamps = || -> Vec<(PathBuf, Option<std::time::SystemTime>)> {
        let inputs = driver::test_inputs(path).unwrap_or_default();
        inputs
            .into_iter()
            .map(|i| (i.path.clone(), std::fs::metadata(&i.path).and_then(|m| m.modified()).ok()))
            .collect()
    };
    let chosen = std::mem::replace(&mut options.selector, Selector::All);
    let mut seen = stamps();
    let mut changed: Option<Vec<PathBuf>> = None;
    loop {
        // The tests chosen, or those of them a change affects.
        let narrowed = match &changed {
            None => None,
            Some(changed) => {
                let names: Vec<String> =
                    changed.iter().map(|p| p.strip_prefix(path).unwrap_or(p).display().to_string()).collect();
                eprintln!("\ntondo: {} changed", names.join(", "));
                build_tests(path, build)?
                    .map(|(_, tree)| Selector::Exact(runner::affected(path, &tree, &chosen, changed)))
            }
        };
        let skip = matches!(&narrowed, Some(Selector::Exact(ids)) if ids.is_empty());
        if skip {
            eprintln!("tondo: no test chosen depends on what changed");
        } else {
            options.selector = narrowed.unwrap_or_else(|| chosen.clone());
            if run_tests(path, build, options)? == ExitCode::from(4) || runner::interrupted() {
                return Ok(ExitCode::from(4));
            }
        }
        eprintln!("tondo: watching the project's files; a change runs the tests it affects");
        // The next change.
        loop {
            std::thread::sleep(std::time::Duration::from_millis(200));
            if runner::interrupted() {
                return Ok(ExitCode::from(4));
            }
            let now = stamps();
            if now != seen {
                let now = settled(now, &stamps);
                let moved = now.iter().chain(&seen).filter(|s| !seen.contains(s) || !now.contains(s));
                changed = Some(moved.map(|(path, _)| path.clone()).collect());
                seen = now;
                break;
            }
        }
    }
}

/// The files' times once they stop changing: a file saved in several
/// writes, as one emptied and then written, is read whole.
fn settled<T: PartialEq>(mut now: T, stamps: &dyn Fn() -> T) -> T {
    loop {
        std::thread::sleep(std::time::Duration::from_millis(100));
        let again = stamps();
        if again == now {
            return now;
        }
        now = again;
    }
}

/// How a project's tests are built.
struct TestBuild {
    library: bool,
    debug: bool,
    statically: bool,
    target: Option<Target>,
    diagnostics_json: bool,
    /// Only the tree, to list the tests: analyzed, not compiled.
    list: bool,
    /// Counting what runs, for coverage (testing 10.3).
    coverage: bool,
    /// For the search of `--fuzz`, which counts dependencies too and takes
    /// values from the code (10.6).
    fuzz: bool,
    /// Recorded, so that a replay can call the program's code in a copy.
    live: bool,
}

/// The executable of a project's tests and their tree, built unless what
/// it reads is unchanged; none, after its diagnostics, when it does not
/// compile. A list gets the tree without the executable.
fn build_tests(path: &Path, build: &TestBuild) -> Result<Option<(PathBuf, tondo::runner::Tree)>, String> {
    let (coverage, fuzz) = (build.coverage, build.fuzz);
    let finding = tondo::times::part("cache");
    let dir = tondo::runner::build_dir(path, build.statically, build.debug, coverage, fuzz, build.live, build.target)?;
    let (executable, tree_file) = (dir.join("tests"), dir.join("tree"));
    drop(finding);
    let kept = |_: &tondo::runner::Tree| build.list || executable.is_file() && !driver::asks_what_compiling_writes();
    if let Some(tree) = tondo::runner::Tree::load(&tree_file).filter(kept) {
        tondo::times::cached();
        say_again(&dir, build.diagnostics_json);
        return Ok(Some((executable, tree)));
    }
    let _tidying = driver::Tidying::start();
    driver::set_debug(build.debug || build.live);
    let analysis = driver::analyze_tests(path, build.library)?;
    if build.diagnostics_json {
        eprint!("{}", analysis.diags.render_json(&analysis.sources, &analysis.source_id));
    } else if !analysis.diags.list.is_empty() {
        eprint!("{}", analysis.diags.render(&analysis.sources));
    }
    let Some(program) = &analysis.program else { return Ok(None) };
    let locations = program.tests.iter().map(|n| analysis.sources.location(n.span)).collect();
    let machines = tondo::machine::unchecked(&analysis.sources);
    let tree = tondo::runner::Tree { nodes: program.tests.clone(), locations, machines };
    driver::make_entry(&dir)?;
    let (sources, source_id) = (&analysis.sources, &analysis.source_id);
    keep_said(&dir, analysis.diags.render(sources), analysis.diags.render_json(sources, source_id))?;
    if build.list {
        tree.save(&tree_file)?;
        return Ok(Some((executable, tree)));
    }
    // Linked aside and renamed, so another run of the same tests keeps its own.
    let partial = executable.with_extension(format!("partial-{}", std::process::id()));
    let object = match build.coverage {
        true => {
            let (object, counted) = driver::object_counting(&analysis, build.debug, build.target, build.fuzz)?;
            tondo::runner::save_counted(&dir.join("counted"), &counted)?;
            // What the search takes values from: the counted code's literals.
            if build.fuzz {
                let (texts, ints) = driver::literals(&analysis);
                let dictionary = serde_json::json!({ "texts": texts, "ints": ints }).to_string();
                std::fs::write(dir.join("dictionary"), dictionary).map_err(|e| e.to_string())?;
            }
            object
        }
        false if build.live => {
            let options = tondo::live::Options {
                statically: build.statically,
                target: build.target,
                libraries: analysis.libraries.clone(),
                tests: true,
            };
            tondo::live::compile(&analysis, path, &options)?
        }
        false => driver::object(&analysis, build.debug, build.target)?,
    };
    driver::link(
        &object,
        &partial,
        &analysis.libraries,
        driver::Linking { strip: false, statically: build.statically, target: build.target, debug: build.debug },
    )?;
    std::fs::rename(&partial, &executable).map_err(|e| format!("cannot write {}: {e}", executable.display()))?;
    tree.save(&tree_file)?;
    Ok(Some((executable, tree)))
}

/// Checks the examples of a Markdown document (21.6): their records as
/// JSON on stdout, and why each failing one fails on stderr.
fn doc_test_command(args: &[OsString]) -> Result<ExitCode, String> {
    let args: Vec<String> = args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
    let usage = |message: String| format!("{message}\n{USAGE}");
    let markdown = match args.as_slice() {
        [flag, edition, markdown] if flag == "--edition" && edition == "0.1" => markdown,
        [flag, edition, _] if flag == "--edition" => {
            return Err(usage(format!("doc-test checks edition 0.1, not {edition}")));
        }
        [markdown] => markdown,
        _ => return Err(usage("doc-test takes one Markdown file".into())),
    };
    let bytes = std::fs::read(markdown).map_err(|e| format!("cannot read {markdown}: {e}"))?;
    // The file as given, in NFC with `/` between directories.
    use unicode_normalization::UnicodeNormalization;
    let file: String = markdown.replace(std::path::MAIN_SEPARATOR, "/").nfc().collect();
    match tondo::doctest::check(&file, &bytes) {
        Ok(report) => {
            println!("{}", report.records);
            for failure in &report.failures {
                eprintln!("{failure}");
            }
            Ok(if report.failures.is_empty() { ExitCode::SUCCESS } else { ExitCode::FAILURE })
        }
        Err(error) => {
            eprintln!("{file}:{}: error[{}]: {}", error.line, error.code, error.message);
            Ok(ExitCode::FAILURE)
        }
    }
}

/// Lists the running Tondo programs.
fn ps_command(args: &[OsString]) -> Result<ExitCode, String> {
    let json = match args {
        [] => false,
        [flag] if flag == "--json" => true,
        _ => return Err(format!("ps takes only --json\n{USAGE}")),
    };
    tondo::observe::ps(json).map(|()| ExitCode::SUCCESS)
}

/// Shows the counters of a running program.
fn source_command(args: &[OsString]) -> Result<ExitCode, String> {
    const USAGE: &str =
        "usage: tondo source <file> --from <dump|recording|executable> [--line <n>] [--fetch-sources] [--json]";
    let (mut file, mut from, mut line, mut json, mut fetch_sources) = (None, None, 1, false, false);
    let mut rest = args.iter().filter_map(|a| a.to_str());
    while let Some(arg) = rest.next() {
        match arg {
            "--json" => json = true,
            "--from" => from = Some(rest.next().ok_or(USAGE)?),
            "--fetch-sources" => fetch_sources = true,
            "--line" => line = rest.next().and_then(|n| n.parse().ok()).ok_or(USAGE)?,
            other if !other.starts_with('-') && file.is_none() => file = Some(other),
            _ => return Err(USAGE.to_string()),
        }
    }
    let (Some(file), Some(from)) = (file, from) else { return Err(USAGE.to_string()) };
    tondo::observe::source(file, Path::new(from), line, json, fetch_sources).map(|()| ExitCode::SUCCESS)
}

fn logpoint_command(args: &[OsString]) -> Result<ExitCode, String> {
    const USAGE: &str = "usage: tondo logpoint <pid|name> <file:line> [<text>] [--if <condition>] [--request <text>] [--dump <file>] [--stop <seconds>] [--max <n>] [--for <seconds>] [--via <command>] [--json]";
    let (mut given, mut max, mut seconds, mut json, mut condition) = (Vec::new(), None, None, false, None);
    let (mut dump, mut stop, mut request) = (None, None, None);
    let mut rest = args.iter().filter_map(|a| a.to_str());
    while let Some(arg) = rest.next() {
        match arg {
            "--json" => json = true,
            "--max" => max = Some(rest.next().and_then(|n| n.parse().ok()).ok_or(USAGE)?),
            "--for" => seconds = Some(rest.next().and_then(|n| n.parse().ok()).ok_or(USAGE)?),
            "--if" => condition = Some(rest.next().ok_or(USAGE)?.to_string()),
            "--dump" => dump = Some(PathBuf::from(rest.next().ok_or(USAGE)?)),
            "--stop" => stop = Some(rest.next().and_then(|n| n.parse().ok()).ok_or(USAGE)?),
            "--request" => request = Some(rest.next().ok_or(USAGE)?.to_string()),
            other if !other.starts_with("--") => given.push(other),
            _ => return Err(USAGE.to_string()),
        }
    }
    let [name, place, text @ ..] = given.as_slice() else { return Err(USAGE.to_string()) };
    if text.len() > 1 {
        return Err(USAGE.to_string());
    }
    let (name, place, text) = (name.to_string(), place.to_string(), text.first().map(|text| text.to_string()));
    // A dump is of one time: each would write over the last.
    let max = max.unwrap_or(if dump.is_some() || stop.is_some() { 1 } else { 100 });
    let asked = tondo::observe::Logpoint { name, place, text, condition, dump, stop, request, max, seconds };
    tondo::observe::logpoint(&asked, json).map(|()| ExitCode::SUCCESS)
}

fn blocked_command(args: &[OsString]) -> Result<ExitCode, String> {
    const USAGE: &str = "usage: tondo blocked <pid|name> [--via <command>] [--json]";
    let json = args.iter().any(|a| a == "--json");
    let mut names = args.iter().filter(|a| *a != "--json").filter_map(|a| a.to_str());
    let (Some(name), None) = (names.next(), names.next()) else { return Err(USAGE.to_string()) };
    tondo::observe::blocked_in(name, json).map(|()| ExitCode::SUCCESS)
}

fn values_command(args: &[OsString]) -> Result<ExitCode, String> {
    const USAGE: &str = "usage: tondo values <pid|name> <file> [--for <seconds>] [--json]";
    let (mut given, mut seconds, mut json) = (Vec::new(), 1, false);
    let mut rest = args.iter().filter_map(|a| a.to_str());
    while let Some(arg) = rest.next() {
        match arg {
            "--json" => json = true,
            "--for" => seconds = rest.next().and_then(|n| n.parse().ok()).ok_or(USAGE)?,
            other if !other.starts_with("--") => given.push(other),
            _ => return Err(USAGE.to_string()),
        }
    }
    let [name, file] = given[..] else { return Err(USAGE.to_string()) };
    tondo::observe::values_in(name, file, seconds, json).map(|()| ExitCode::SUCCESS)
}

fn eval_command(args: &[OsString]) -> Result<ExitCode, String> {
    const USAGE: &str = "usage: tondo eval <pid|name> <expression> [--every <seconds> [--count <n>]] [--json]";
    let (mut given, mut every, mut count, mut json) = (Vec::new(), None, None, false);
    let mut rest = args.iter().filter_map(|a| a.to_str());
    while let Some(arg) = rest.next() {
        match arg {
            "--json" => json = true,
            "--every" => {
                let seconds = rest.next().and_then(|n| n.parse().ok());
                let each = seconds.and_then(|n| std::time::Duration::try_from_secs_f64(n).ok());
                every = Some(each.filter(|each| !each.is_zero()).ok_or(USAGE)?);
            }
            "--count" => count = Some(rest.next().and_then(|n| n.parse().ok()).ok_or(USAGE)?),
            other => given.push(other),
        }
    }
    let [name, expression] = given[..] else { return Err(USAGE.to_string()) };
    // Once, a failure is the command's; each so often, a line of what it gave.
    if every.is_none() {
        let value = tondo::live::eval(name, expression)?;
        match json {
            true => print_json("eval", true, serde_json::json!({ "value": value })),
            false => println!("{value}"),
        }
        return Ok(ExitCode::SUCCESS);
    }
    tondo::live::eval_each(name, expression, every, count, &mut |said| {
        let text = said.unwrap_or_else(|error| format!("error: {error}"));
        println!("{text}");
        let _ = std::io::Write::flush(&mut std::io::stdout());
    })?;
    Ok(ExitCode::SUCCESS)
}

fn requests_command(args: &[OsString]) -> Result<ExitCode, String> {
    const USAGE: &str = "usage: tondo requests <pid|name> [--via <command>] [--json]";
    let json = args.iter().any(|a| a == "--json");
    let mut names = args.iter().filter(|a| *a != "--json").filter_map(|a| a.to_str());
    let (Some(name), None) = (names.next(), names.next()) else { return Err(USAGE.to_string()) };
    tondo::observe::requests_in(name, json).map(|()| ExitCode::SUCCESS)
}

fn counters_command(args: &[OsString]) -> Result<ExitCode, String> {
    let args: Vec<String> = args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
    let usage = |message: &str| format!("{message}\n{USAGE}");
    let (mut name, mut interval, mut count, mut json) = (None, std::time::Duration::from_secs(1), None, false);
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--json" => json = true,
            "--interval" => {
                let seconds = rest.next().and_then(|s| s.parse::<f64>().ok()).filter(|s| *s >= 0.1 && *s <= 3600.0);
                let seconds =
                    seconds.ok_or_else(|| usage("--interval takes seconds, from 0.1 to 3600, as --interval 2"))?;
                interval = std::time::Duration::from_secs_f64(seconds);
            }
            "--count" => {
                let n = rest.next().and_then(|n| n.parse::<u64>().ok()).filter(|n| *n > 0);
                count =
                    Some(n.ok_or_else(|| usage("--count takes how many times to show the counters, as --count 1"))?);
            }
            other if !other.starts_with('-') && name.is_none() => name = Some(other.to_string()),
            other => return Err(usage(&format!("counters does not take `{other}`"))),
        }
    }
    let name = name
        .ok_or_else(|| usage("counters takes a running program: its process ID, or its name; `tondo ps` lists them"))?;
    tondo::observe::counters(&name, interval, count, json).map(|()| ExitCode::SUCCESS)
}

/// Debugs a program it builds or starts, or a running debug build.
fn debug_command(args: &[OsString]) -> Result<ExitCode, String> {
    // The program it debugs may end while a command is written to it.
    tondo::serving();
    let usage = |message: &str| format!("{message}\n{USAGE}");
    let (mut json, mut target, mut program_args, mut live) = (false, None, Vec::new(), false);
    let (mut test, mut via, mut schedule, mut replay, mut compare) = (None, None, None, None, None);
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.to_str().unwrap_or_default() {
            "--json" => json = true,
            "--live" => live = true,
            "--replay" => {
                let dir = rest.next().ok_or_else(|| usage("--replay takes the directory of a recording"))?;
                replay = Some(PathBuf::from(dir));
            }
            "--compare" => {
                let cannot = || usage("--compare takes the directories of two recordings of a program");
                let (first, second) = (rest.next().ok_or_else(cannot)?, rest.next().ok_or_else(cannot)?);
                compare = Some((PathBuf::from(first), PathBuf::from(second)));
            }
            "--schedule" => {
                let given = rest.next().and_then(|s| s.to_str().map(String::from));
                let order =
                    given.filter(|given| given.strip_prefix("at:").is_some() || u64::from_str_radix(given, 16).is_ok());
                schedule = Some(order.ok_or_else(|| {
                    usage("--schedule takes what `tondo test --schedules` says: a seed in hex, or `at:0.2.1`")
                })?);
            }
            "--test" => {
                test = Some(
                    rest.next()
                        .ok_or_else(|| usage("--test takes the id of a test, as `tondo test --list` gives it"))?,
                );
            }
            "--via" => {
                let command = rest
                    .next()
                    .ok_or_else(|| usage("--via takes the command that reaches the program, as `ssh host`"))?;
                via = Some(command.to_string_lossy().into_owned());
            }
            "--" => program_args = rest.by_ref().cloned().collect(),
            other if !other.starts_with('-') && target.is_none() => target = Some(arg.clone()),
            other => return Err(usage(&format!("debug does not take `{other}`"))),
        }
    }
    if schedule.is_some() && test.is_none() {
        return Err(usage("--schedule orders the tasks of a test: it goes with --test"));
    }
    // Where two recorded runs part.
    if let Some((first, second)) = compare {
        return tondo::debug::compare(&first, &second, json).map(|()| ExitCode::SUCCESS);
    }
    // A recorded run, again.
    if let Some(dir) = replay {
        let status = tondo::debug::debug(tondo::debug::Debugged::Replayed(dir), json)?;
        return Ok(ExitCode::from(status.clamp(0, 255) as u8));
    }
    // A program on another machine, or in a container, by its name there.
    if let Some(via) = via {
        let name = target.ok_or_else(|| usage("--via takes the name or process ID of the program it reaches"))?;
        let debugged = tondo::debug::Debugged::Remote(via, name.to_string_lossy().into_owned());
        let status = tondo::debug::debug(debugged, json)?;
        return Ok(ExitCode::from(status.clamp(0, 255) as u8));
    }
    // A test of a project, alone, built to be debugged.
    if let Some(test) = test {
        let project = target.map_or_else(|| PathBuf::from("."), PathBuf::from);
        let build = TestBuild {
            library: false,
            debug: true,
            statically: false,
            target: None,
            diagnostics_json: false,
            list: false,
            coverage: false,
            fuzz: false,
            live: false,
        };
        let Some((executable, tree)) = build_tests(&project, &build)? else { return Ok(ExitCode::FAILURE) };
        let test = test.to_string_lossy();
        let Some(node) = tree.nodes.iter().position(|n| n.id == test && !n.suite) else {
            return Err(format!("there is no test `{test}`: `tondo test --list` lists them"));
        };
        let root = if project.is_file() { project.parent().unwrap_or(&project).to_path_buf() } else { project.clone() };
        let environment = tondo::runner::test_environment(&root)?;
        let status =
            tondo::debug::debug(tondo::debug::Debugged::Test(executable, node as u32, environment, schedule), json)?;
        return Ok(ExitCode::from(status.clamp(0, 255) as u8));
    }
    let target = target.ok_or_else(|| {
        usage("debug takes a program: a .to file, a project, an executable, or a running one's process ID or name")
    })?;
    let path = PathBuf::from(&target);
    let debugged = if path.extension().is_some_and(|e| e == "to")
        || path.join("tondo.toml").is_file()
        || path.join("src/main.to").is_file()
    {
        let options = BuildOptions { debug: true, live, ..BuildOptions::default() };
        match cached_executable(&path, &options)? {
            Some(executable) => tondo::debug::Debugged::Started(executable, program_args, Whose::Built),
            None => return Ok(ExitCode::FAILURE),
        }
    } else if path.is_file() {
        // Where it is, as a bare name would be looked for on PATH.
        let path = std::path::absolute(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        tondo::debug::Debugged::Started(path, program_args, Whose::Named)
    } else {
        tondo::debug::Debugged::Running(target.to_string_lossy().into_owned())
    };
    let status = tondo::debug::debug(debugged, json)?;
    Ok(ExitCode::from(status.clamp(0, 255) as u8))
}

/// Patches a running live build with its program as its sources say now
/// (toolchain 7.10); it goes on with its old code when they do not compile.
fn reload_command(args: &[OsString]) -> Result<ExitCode, String> {
    let mut args = args.to_vec();
    let json = take_flag(&mut args, "--json");
    let [name] = &args[..] else {
        return Err(format!("reload takes a running live program's process ID or name\n{USAGE}"));
    };
    let reloaded = tondo::live::reload_named(&name.to_string_lossy());
    if json {
        let (ok, fields) = match reloaded {
            Ok(reloaded) => (true, reloaded.json()),
            Err(refused) if refused.of_the_files() => (false, refused.json()),
            Err(refused) => return Err(refused.reason()),
        };
        print_json("reload", ok, fields);
        return Ok(if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE });
    }
    match reloaded {
        Ok(reloaded) => {
            println!("{}", reloaded.summary());
            Ok(ExitCode::SUCCESS)
        }
        Err(tondo::live::Refused::Diagnostics(text)) => {
            eprint!("{text}");
            eprintln!("tondo: not reloaded: the program goes on as it was");
            Ok(ExitCode::FAILURE)
        }
        Err(tondo::live::Refused::Restart(message)) => {
            eprintln!("tondo: not reloaded: {message}");
            Ok(ExitCode::FAILURE)
        }
        Err(refused) => Err(refused.reason()),
    }
}

/// Dumps a running program, or reads a dump.
fn dump_command(args: &[OsString]) -> Result<ExitCode, String> {
    let args: Vec<String> = args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
    let usage = |message: &str| format!("{message}\n{USAGE}");
    let json = args.iter().any(|a| a == "--json");
    let rest: Vec<&str> = args.iter().map(String::as_str).filter(|a| *a != "--json").collect();
    match rest.as_slice() {
        ["read", file, view @ ..] => {
            let view = match view {
                [] => tondo::observe::View::Summary,
                ["tasks"] => tondo::observe::View::Tasks,
                ["why"] => tondo::observe::View::Why,
                ["stacks"] => tondo::observe::View::Stacks,
                ["requests"] => tondo::observe::View::Requests,
                ["events"] => tondo::observe::View::Events,
                ["sources"] => tondo::observe::View::Sources,
                ["find", text] => tondo::observe::View::Find(text.to_string()),
                ["heap"] => tondo::observe::View::Heap,
                ["objects"] => tondo::observe::View::Objects,
                ["object", address] => tondo::observe::View::Object(address.to_string()),
                ["task", id] => {
                    tondo::observe::View::Task(id.parse().map_err(|_| usage("task takes a task's number"))?)
                }
                ["locals", place @ ..] if place.len() < 3 => {
                    let (task, frame) = dump_place(place).ok_or(usage("locals takes a task and a frame"))?;
                    tondo::observe::View::Locals(task, frame)
                }
                ["print", path, place @ ..] if place.len() < 3 => {
                    let (task, frame) =
                        dump_place(place).ok_or(usage("print takes a task and a frame after the path"))?;
                    tondo::observe::View::Print(path.to_string(), task, frame)
                }
                _ => {
                    return Err(usage(
                        "dump read shows why, tasks, stacks, requests, events, sources, task <id>, locals, print <path>, find <text>, heap, objects or object <address>",
                    ));
                }
            };
            tondo::observe::read(Path::new(file), view, json).map(|()| ExitCode::SUCCESS)
        }
        ["diff", first, second] => {
            tondo::observe::diff(Path::new(first), Path::new(second), json).map(|()| ExitCode::SUCCESS)
        }
        ["trend", dir] => tondo::observe::trend(Path::new(dir), json).map(|()| ExitCode::SUCCESS),
        ["group", dir] => tondo::observe::group(Path::new(dir), None, json).map(|()| ExitCode::SUCCESS),
        ["group", dir, "--since", commit] => {
            tondo::observe::group(Path::new(dir), Some(commit), json).map(|()| ExitCode::SUCCESS)
        }
        ["serve", dir] => tondo::observe::serve(Path::new(dir), 0, None).map(|()| ExitCode::SUCCESS),
        ["serve", dir, "--port", port] => {
            let port = port.parse().map_err(|_| usage("--port takes a port"))?;
            tondo::observe::serve(Path::new(dir), port, None).map(|()| ExitCode::SUCCESS)
        }
        ["serve", dir, "--output", output] => {
            tondo::observe::serve(Path::new(dir), 0, Some(Path::new(output))).map(|()| ExitCode::SUCCESS)
        }
        ["issue", dir, signature] => tondo::observe::issue(Path::new(dir), signature).map(|()| ExitCode::SUCCESS),
        ["redact", file, output] => {
            tondo::observe::redact(Path::new(file), Path::new(output)).map(|()| ExitCode::SUCCESS)
        }
        ["test", file, rest @ ..] => {
            let (mut frame, mut project, mut function, mut at) = (None, None, None, None);
            let bench = rest.contains(&"--bench");
            let rest: Vec<&str> = rest.iter().copied().filter(|arg| *arg != "--bench").collect();
            for pair in rest.chunks(2) {
                match pair {
                    ["--frame", number] => {
                        frame = Some(number.parse().map_err(|_| usage("--frame takes a frame's number"))?)
                    }
                    ["--project", dir] => project = Some(Path::new(*dir)),
                    ["--function", name] => function = Some(*name),
                    ["--at", tick] => at = Some(tick.parse().map_err(|_| usage("--at takes a probe's tick"))?),
                    _ => {
                        return Err(usage(
                            "dump test takes --frame <n>, --bench, --function <name>, --at <probe> and --project <dir>",
                        ));
                    }
                }
            }
            if at.is_some() && function.is_none() {
                return Err(usage("--at goes with --function <name>, the function whose call ran at that probe"));
            }
            let call = function.map(|function| (function, at));
            tondo::observe::dump_test(Path::new(file), frame, bench, call, project, json).map(|()| ExitCode::SUCCESS)
        }
        ["core", core, rest @ ..] => {
            let (mut executable, mut output) = (None, None);
            for pair in rest.chunks(2) {
                match pair {
                    ["--executable", file] => executable = Some(Path::new(*file)),
                    ["--output", file] => output = Some(Path::new(*file)),
                    _ => return Err(usage("dump core takes --executable <file> and --output <path>")),
                }
            }
            let written = tondo::cores::convert(Path::new(core), executable, output)?;
            match json {
                true => println!("{}", serde_json::json!({ "schema": "tondo-dump-core-0.1/1", "file": written })),
                false => println!("{}", written.display()),
            }
            Ok(ExitCode::SUCCESS)
        }
        ["report", file] => tondo::observe::report(Path::new(file), None).map(|()| ExitCode::SUCCESS),
        ["report", file, "--output", output] => {
            tondo::observe::report(Path::new(file), Some(Path::new(output))).map(|()| ExitCode::SUCCESS)
        }
        ["plugin", debugger] => tondo::observe::plugin(debugger, json).map(|()| ExitCode::SUCCESS),
        [name] if !name.starts_with('-') => tondo::observe::dump(name, None, json).map(|()| ExitCode::SUCCESS),
        [name, "--output", path] => {
            tondo::observe::dump(name, Some(PathBuf::from(path)), json).map(|()| ExitCode::SUCCESS)
        }
        _ => Err(usage("dump takes a running program, its process ID or its name, or `read <file>`")),
    }
}

/// A task and a frame of a dump, as `locals` and `print` take them.
fn dump_place(place: &[&str]) -> Option<(Option<u64>, usize)> {
    let task = match place.first() {
        Some(task) => Some(task.parse().ok()?),
        None => None,
    };
    let frame = place.get(1).map_or(Some(0), |frame| frame.parse().ok())?;
    Some((task, frame))
}

/// Traces a running program, or one it starts.
fn trace_command(args: &[OsString]) -> Result<ExitCode, String> {
    let usage = |message: &str| format!("{message}\n{USAGE}");
    let (mut name, mut duration, mut output, mut program, mut json) = (None, None, None, None, false);
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.to_str().unwrap_or_default() {
            "--" => {
                program = Some(rest.by_ref().cloned().collect::<Vec<_>>());
                break;
            }
            "--json" => json = true,
            "--duration" => {
                let seconds = rest.next().and_then(|s| s.to_str()?.parse::<f64>().ok()).filter(|s| *s > 0.0);
                let seconds = seconds.ok_or_else(|| usage("--duration takes seconds, as --duration 10"))?;
                duration = Some(std::time::Duration::from_secs_f64(seconds));
            }
            "--output" => output = Some(PathBuf::from(rest.next().ok_or_else(|| usage("--output takes a path"))?)),
            other if !other.starts_with('-') && name.is_none() => name = Some(other.to_string()),
            other => return Err(usage(&format!("trace does not take `{other}`"))),
        }
    }
    let Some(target) = traced_target("trace", name, program)? else { return Ok(ExitCode::FAILURE) };
    tondo::observe::trace(target, duration, output, json).map(|()| ExitCode::SUCCESS)
}

/// What `trace` or `profile` looks at: a running program, by its process
/// ID or name, or one it starts after `--`, a Tondo program built first as
/// `tondo run` builds it; none when that does not compile.
fn traced_target(
    command: &str,
    name: Option<String>,
    program: Option<Vec<OsString>>,
) -> Result<Option<tondo::observe::Traced>, String> {
    match (name, program) {
        (Some(name), None) => Ok(Some(tondo::observe::Traced::Running(name))),
        (None, Some(program)) if !program.is_empty() => {
            let first = Path::new(&program[0]);
            let source = first.extension().is_some_and(|e| e == "to") || first.join("tondo.toml").is_file();
            let executable = match source {
                true => match cached_executable(first, &BuildOptions::default())? {
                    Some(executable) => executable,
                    None => return Ok(None),
                },
                false => first.to_path_buf(),
            };
            let whose = if source { Whose::Built } else { Whose::Named };
            Ok(Some(tondo::observe::Traced::Started(executable, program[1..].to_vec(), whose)))
        }
        _ => Err(format!(
            "{command} takes a running program, its process ID or its name, or a program to start after `--`\n{USAGE}"
        )),
    }
}

/// `tondo profile` (toolchain 7.15): a profile of a running program, or of
/// one it starts; `tondo profile show` reads one.
fn profile_command(args: &[OsString]) -> Result<ExitCode, String> {
    use tondo::profile::Kind;
    let usage = |message: &str| format!("{message}\n{USAGE}");
    if args.first().is_some_and(|a| a == "show") {
        return profile_show(&args[1..]);
    }
    let (mut name, mut duration, mut output, mut program, mut json) = (None, None, None, None, false);
    let mut kind = None;
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.to_str().unwrap_or_default() {
            "--" => {
                program = Some(rest.by_ref().cloned().collect::<Vec<_>>());
                break;
            }
            "--json" => json = true,
            flag @ ("--cpu" | "--instructions" | "--memory" | "--tasks") => {
                let chosen = match flag {
                    "--cpu" => Kind::Cpu,
                    "--instructions" => Kind::Instructions,
                    "--memory" => Kind::Memory,
                    _ => Kind::Tasks,
                };
                if kind.is_some_and(|k| k != chosen) {
                    return Err(usage("a profile is of one thing: --cpu, --instructions, --memory or --tasks"));
                }
                kind = Some(chosen);
            }
            "--duration" => {
                let seconds = rest.next().and_then(|s| s.to_str()?.parse::<f64>().ok()).filter(|s| *s > 0.0);
                let seconds = seconds.ok_or_else(|| usage("--duration takes seconds, as --duration 10"))?;
                duration = Some(std::time::Duration::from_secs_f64(seconds));
            }
            "--output" => output = Some(PathBuf::from(rest.next().ok_or_else(|| usage("--output takes a path"))?)),
            other if !other.starts_with('-') && name.is_none() => name = Some(other.to_string()),
            other => return Err(usage(&format!("profile does not take `{other}`"))),
        }
    }
    let Some(target) = traced_target("profile", name, program)? else { return Ok(ExitCode::FAILURE) };
    tondo::profile::profile(target, kind.unwrap_or(Kind::Cpu), duration, output, json).map(|()| ExitCode::SUCCESS)
}

/// `tondo profile show <file> [--top <n>] [--lines | --asm [<function>]]
/// [--sample <type>] [--html <file>] [--json]`.
fn profile_show(args: &[OsString]) -> Result<ExitCode, String> {
    let usage = |message: &str| format!("{message}\n{USAGE}");
    let (mut file, mut top, mut lines, mut sample, mut html, mut json) = (None, 20, false, None, None, false);
    let mut asm: Option<Option<String>> = None;
    let mut rest = args.iter().peekable();
    while let Some(arg) = rest.next() {
        match arg.to_str().unwrap_or_default() {
            "--json" => json = true,
            "--lines" => lines = true,
            // A function after it, unless it is the profile.
            "--asm" => {
                let named = rest
                    .peek()
                    .and_then(|next| next.to_str())
                    .filter(|next| !next.starts_with('-') && (file.is_some() || !Path::new(next).exists()));
                asm = Some(named.map(str::to_string));
                if asm.as_ref().is_some_and(Option::is_some) {
                    rest.next();
                }
            }
            "--top" => {
                top = rest
                    .next()
                    .and_then(|n| n.to_str()?.parse::<usize>().ok())
                    .filter(|n| *n > 0)
                    .ok_or_else(|| usage("--top takes how many, as --top 10"))?;
            }
            "--sample" => sample = Some(rest.next().ok_or_else(|| usage("--sample takes a type, as inuse_space"))?),
            "--html" => html = Some(PathBuf::from(rest.next().ok_or_else(|| usage("--html takes a path"))?)),
            other if !other.starts_with('-') && file.is_none() => file = Some(PathBuf::from(other)),
            other => return Err(usage(&format!("profile show does not take `{other}`"))),
        }
    }
    let file = file.ok_or_else(|| usage("profile show takes a profile, as `tondo profile show app.cpu.pprof`"))?;
    let sample = sample.map(|s| s.to_string_lossy().into_owned());
    if let Some(function) = asm {
        if lines || html.is_some() {
            return Err(usage("--asm shows one function's instructions; it does not go with --lines or --html"));
        }
        let profile = tondo::profile::read(&file)?;
        let annotated = tondo::profile::annotate(&profile, sample.as_deref(), function.as_deref())?;
        match json {
            true => tondo::cli::print_json("profile-show", true, serde_json::json!({ "asm": annotated.json() })),
            false => print!("{}", annotated.text()),
        }
        return Ok(ExitCode::SUCCESS);
    }
    tondo::profile::show(&file, sample.as_deref(), top, lines, html.as_deref(), json).map(|()| ExitCode::SUCCESS)
}

/// Resolves the named dependencies, or all of them, again instead of
/// using `tondo.lock`.
fn update_command(args: &[OsString]) -> Result<ExitCode, String> {
    let mut args = args.to_vec();
    let json = take_flag(&mut args, "--json");
    if let Some(flag) = args.iter().find(|a| a.to_string_lossy().starts_with('-')) {
        return Err(format!("update does not take {}\n{USAGE}", flag.display()));
    }
    // A project's directory, or a script.
    let (path, rest) = match args.first() {
        Some(first) if Path::new(first).is_dir() || Path::new(first).is_file() => (PathBuf::from(first), &args[1..]),
        _ => source_argument(&args),
    };
    let names: Vec<String> = rest.iter().map(|a| a.to_string_lossy().into_owned()).collect();
    let packages = tondo::deps::resolve(&path, Some(&names))?;
    let lock = if path.is_dir() { path.join("tondo.lock") } else { tondo::deps::script_lock(&path) };
    if json {
        let packages: Vec<serde_json::Value> = packages[1..]
            .iter()
            .map(|p| serde_json::json!({ "name": p.name, "dir": p.dir, "tests_only": p.tests_only }))
            .collect();
        print_json("update", true, serde_json::json!({ "lock": lock, "packages": packages }));
    }
    Ok(ExitCode::SUCCESS)
}

/// Writes a module of `extern fn`, `extern type`, aliases and constants
/// for C headers, and adds the library to `[native] libraries`.
fn bind_command(args: &[OsString]) -> Result<ExitCode, String> {
    let (mut headers, mut libraries, mut arguments) = (Vec::new(), Vec::new(), Vec::new());
    let (mut project, mut output, mut package, mut json) = (PathBuf::from("."), None, None, false);
    let (mut included, mut fails, mut ids) = (false, Vec::new(), Vec::new());
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let text = arg.to_string_lossy();
        let mut value = |what: &str| args.next().cloned().ok_or_else(|| format!("{what} needs a value\n{USAGE}"));
        match text.as_ref() {
            "--library" | "--link" => libraries.push(value("--library")?.to_string_lossy().into_owned()),
            "--project" => project = PathBuf::from(value("--project")?),
            "--package" => package = Some(value("--package")?.to_string_lossy().into_owned()),
            "--output" | "-o" => output = Some(PathBuf::from(value("--output")?)),
            "--json" => json = true,
            "--included" => included = true,
            "--fails" => {
                let list = PathBuf::from(value("--fails")?);
                let text =
                    std::fs::read_to_string(&list).map_err(|e| format!("cannot read {}: {e}", list.display()))?;
                let names = text.lines().map(|line| line.split('#').next().unwrap_or_default().trim());
                fails.extend(names.filter(|name| !name.is_empty()).map(String::from));
            }
            "--id" => {
                let given = value("--id")?.to_string_lossy().into_owned();
                let parsed =
                    given.split_once('=').and_then(|(name, id)| Some((name.to_string(), tondo::bind::guid(id)?)));
                let Some(parsed) = parsed else {
                    return Err(format!(
                        "--id takes an interface and its IID, as `--id ICorProfilerCallback=176fbed1-a55c-4796-98ca-a9da0ef883e7`, not `{given}`"
                    ));
                };
                ids.push(parsed);
            }
            "-I" | "-D" => arguments.push(format!("{text}{}", value(&text)?.to_string_lossy())),
            flag if flag.starts_with("-I") || flag.starts_with("-D") => arguments.push(flag.to_string()),
            flag if flag.starts_with('-') => return Err(format!("unknown option {flag}\n{USAGE}")),
            _ => headers.push(PathBuf::from(arg)),
        }
    }
    if project.is_file() {
        return Err(format!(
            "`tondo bind` writes a module of a project, and a script is one file, with no native libraries: one that calls C is {}",
            tondo::manage::SCRIPT_AS_PROJECT
        ));
    }
    let command = std::iter::once("tondo bind".to_string())
        .chain(std::env::args().skip(2).map(|a| if a.contains(' ') { format!("{a:?}") } else { a }))
        .collect::<Vec<_>>()
        .join(" ");
    // Without headers: those of a package, or a library's debug information.
    let mut library_file = None;
    let mut name = headers.first().cloned();
    if headers.is_empty() {
        if let Some(package) = &package {
            let found = tondo::bind::find_package(package)?;
            headers = found.headers;
            arguments.extend(found.arguments);
            libraries.extend(found.libraries);
            library_file = found.library_file;
            name = Some(PathBuf::from(format!("{package}.h")));
        } else if let Some(library) = libraries.first().map(PathBuf::from).filter(|l| l.is_file()) {
            let stem = library.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let stem = stem.strip_prefix("lib").unwrap_or(&stem).split('.').next().unwrap_or_default().to_string();
            name = Some(PathBuf::from(format!("{stem}.h")));
            library_file = Some(library);
        } else {
            return Err(format!("expected a C header, a --package, or a --library file to read\n{USAGE}"));
        }
    }
    let module = match &library_file {
        Some(library) if headers.is_empty() => tondo::bind::generate_from_library(library, &command)?,
        _ => tondo::bind::generate(&headers, &arguments, &command, included, &fails, &ids)?,
    };
    let mut sources = tondo::source::SourceMap::default();
    let index = sources.add(Path::new("bound.to"), module.clone());
    let mut diags = tondo::diag::Diagnostics::default();
    // The canonical format, or the text as generated if the formatter rejects it.
    let module = tondo::fmt::format(sources.file(index), &mut diags).unwrap_or(module);
    let (name, path) = match output {
        Some(path) => (path.file_stem().unwrap_or_default().to_string_lossy().into_owned(), path),
        None => tondo::bind::module_path(&project, name.as_deref().unwrap_or(Path::new("native.h"))),
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    std::fs::write(&path, module).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    if !json {
        eprintln!("wrote {}: import it as a module of the project, `import <package>.{name}`", path.display());
    }
    // Only a project's manifest takes the libraries.
    let is_project = ["tondo.toml", "src/main.to", "main.to"].iter().any(|f| project.join(f).is_file());
    let mut added = Vec::new();
    for library in &libraries {
        if !is_project {
            if !json {
                eprintln!("link {library:?}: add it to [native] libraries in the project's tondo.toml");
            }
        } else if tondo::bind::add_library(&project, library)? {
            if !json {
                eprintln!("added {library:?} to [native] libraries in tondo.toml");
            }
            added.push(library);
        }
    }
    if json {
        print_json(
            "bind",
            true,
            serde_json::json!({ "file": path, "module": name, "libraries": libraries, "added": added }),
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// `tondo new <name>` and `tondo init [<dir>]` (7.14): a project, with a
/// program and a test.
fn create_command(command: &str, args: &[OsString]) -> Result<ExitCode, String> {
    let mut args = args.to_vec();
    let json = take_flag(&mut args, "--json");
    let mut name = None;
    if let Some(at) = args.iter().position(|a| a == "--name") {
        args.remove(at);
        let given =
            (at < args.len()).then(|| args.remove(at)).ok_or(format!("--name takes the package's name\n{USAGE}"))?;
        name = Some(given.to_string_lossy().into_owned());
    }
    let (dir, name) = match (command, args.as_slice()) {
        ("new", [given]) => {
            let given = PathBuf::from(given);
            let name = name.unwrap_or_else(|| given.file_name().unwrap_or_default().to_string_lossy().into_owned());
            (given, name)
        }
        ("new", _) => return Err(format!("new takes the name of the project to make\n{USAGE}")),
        ("init", [] | [_]) => {
            let dir = args.first().map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
            let whole = dir.canonicalize().map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
            let name =
                name.unwrap_or_else(|| whole.file_name().unwrap_or_default().to_string_lossy().replace('-', "_"));
            (dir, name)
        }
        _ => return Err(format!("init takes the directory to make a project of, the current one by default\n{USAGE}")),
    };
    let written = tondo::manage::create(&dir, &name, command == "new")?;
    if json {
        print_json(command, true, serde_json::json!({ "project": dir, "name": name, "files": written }));
    } else {
        println!(
            "made the project `{name}` in {}: `tondo run {}` runs it, `tondo test {}` tests it",
            dir.display(),
            dir.display(),
            dir.display()
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// `tondo add` (7.14): a dependency in tondo.toml, fetched.
fn add_command(args: &[OsString]) -> Result<ExitCode, String> {
    use tondo::manage::Source;
    let (mut alias, mut source, mut reference, mut sha256) = (None, None, None, None);
    let (mut dev, mut json, mut project) = (false, false, PathBuf::from("."));
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        let flag = arg.to_string_lossy().into_owned();
        let mut value =
            || rest.next().map(|v| v.to_string_lossy().into_owned()).ok_or(format!("{flag} needs a value\n{USAGE}"));
        match flag.as_str() {
            "--path" => source = Some(Source::Path(value()?)),
            "--git" => source = Some(Source::Git { url: value()?, reference: None }),
            "--url" => source = Some(Source::Archive { url: value()?, sha256: None }),
            "--tag" => reference = Some(("tag", value()?)),
            "--branch" => reference = Some(("branch", value()?)),
            "--rev" => reference = Some(("rev", value()?)),
            "--sha256" => sha256 = Some(value()?),
            "--project" => project = PathBuf::from(value()?),
            "--dev" => dev = true,
            "--json" => json = true,
            other if !other.starts_with('-') && alias.is_none() => alias = Some(other.to_string()),
            other => return Err(format!("add does not take {other}\n{USAGE}")),
        }
    }
    let alias = alias.ok_or(format!("add takes the name the program imports the dependency by\n{USAGE}"))?;
    let source = match (source, reference, sha256) {
        (Some(Source::Git { url, .. }), reference, None) => Source::Git { url, reference },
        (Some(Source::Archive { url, .. }), None, sha256) => Source::Archive { url, sha256 },
        (Some(path @ Source::Path(_)), None, None) => path,
        (None, ..) => return Err(format!("add takes where the dependency is: --path, --git or --url\n{USAGE}")),
        _ => return Err(format!("--tag, --branch and --rev go with --git, and --sha256 with --url\n{USAGE}")),
    };
    tondo::manage::add(&project, &alias, &source, dev)?;
    let table = if dev { "dev-dependencies" } else { "dependencies" };
    if json {
        print_json("add", true, serde_json::json!({ "alias": alias, "table": table }));
    } else {
        let place = if project.is_dir() { format!("[{table}]") } else { "the script's header".to_string() };
        println!("added `{alias}` to {place}: `import {alias}` uses it");
    }
    Ok(ExitCode::SUCCESS)
}

/// `tondo remove` (7.14): a dependency out of tondo.toml.
fn remove_command(args: &[OsString]) -> Result<ExitCode, String> {
    let mut args = args.to_vec();
    let json = take_flag(&mut args, "--json");
    let mut project = PathBuf::from(".");
    if let Some(at) = args.iter().position(|a| a == "--project") {
        args.remove(at);
        project = (at < args.len())
            .then(|| PathBuf::from(args.remove(at)))
            .ok_or(format!("--project names a directory\n{USAGE}"))?;
    }
    let [alias] = args.as_slice() else { return Err(format!("remove takes the dependency's name\n{USAGE}")) };
    let alias = alias.to_string_lossy().into_owned();
    tondo::manage::remove(&project, &alias)?;
    if json {
        print_json("remove", true, serde_json::json!({ "alias": alias }));
    } else {
        println!("removed `{alias}`");
    }
    Ok(ExitCode::SUCCESS)
}

/// `tondo dap`: debugs for an editor, building what it is given to debug.
fn dap_command(args: &[OsString]) -> Result<ExitCode, String> {
    let mut fetch_sources = false;
    // What a program needs to be built, as `run` takes it.
    let (mut libraries, mut statically) = (Vec::new(), false);
    let mut given = args.iter().filter_map(|a| a.to_str());
    while let Some(arg) = given.next() {
        match (arg, arg == "--link") {
            (_, true) => libraries.extend(given.next().map(String::from)),
            ("--static", _) => statically = true,
            ("--fetch-sources", _) => fetch_sources = true,
            _ => return Err(format!("dap takes --link <library>, --static and --fetch-sources, not `{arg}`")),
        }
    }
    let program = |path: &Path, live| {
        let (libraries, debug) = (libraries.clone(), true);
        cached_executable(path, &BuildOptions { debug, live, libraries, statically, ..BuildOptions::default() })
    };
    let tests = |path: &Path| {
        let build = TestBuild {
            library: false,
            debug: true,
            statically,
            target: None,
            diagnostics_json: false,
            list: false,
            coverage: false,
            fuzz: false,
            live: false,
        };
        let built = build_tests(path, &build)?;
        Ok(built.map(|(executable, tree)| (executable, tree.nodes.into_iter().map(|n| n.id).collect())))
    };
    tondo::dap::serve(tondo::dap::Builds { program: &program, tests: &tests, fetch_sources })
        .map(|()| ExitCode::SUCCESS)
}

/// `tondo fix` (7.14): the compiler's safe repairs, applied.
fn fix_command(args: &[OsString]) -> Result<ExitCode, String> {
    let mut args = args.to_vec();
    let json = take_flag(&mut args, "--json");
    let library = take_flag(&mut args, "--library");
    let (path, rest) = source_argument(&args);
    if !rest.is_empty() {
        return Err(format!("unexpected arguments\n{USAGE}"));
    }
    let (text, data) = tondo::mcp::fix_files(&path, library)?;
    let compiles = data["compiles"] == true;
    match json {
        true => print_json("fix", compiles, data),
        false => print!("{}", if text.ends_with('\n') { text } else { format!("{text}\n") }),
    }
    Ok(if compiles { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

/// `tondo explain` (7.13): what a code means, or every code.
fn explain_command(args: &[OsString]) -> Result<ExitCode, String> {
    let mut args = args.to_vec();
    let json = take_flag(&mut args, "--json");
    match args.as_slice() {
        [] => {
            let codes: Vec<serde_json::Value> = tondo::explain::CODES
                .iter()
                .map(|(code, name, summary)| serde_json::json!({ "code": code, "name": name, "summary": summary }))
                .collect();
            match json {
                true => print_json("explain", true, serde_json::json!({ "codes": codes })),
                false => tondo::explain::CODES.iter().for_each(|(code, name, _)| println!("{code} {name}")),
            }
        }
        [code] => {
            let code = code.to_string_lossy();
            let Some(explained) = tondo::explain::explain(&code) else {
                return Err(format!("there is no code `{code}`: `tondo explain` lists them"));
            };
            match json {
                true => print_json("explain", true, explained),
                false => print!("{}", tondo::explain::text(&explained)),
            }
        }
        _ => return Err(format!("explain takes one code, as `tondo explain E1102`\n{USAGE}")),
    }
    Ok(ExitCode::SUCCESS)
}

/// `tondo model` (7.16): the test of a state machine of the program,
/// written next to it and run, with no model to write.
fn model_command(args: &[OsString]) -> Result<ExitCode, String> {
    let mut args = args.to_vec();
    let json = take_flag(&mut args, "--json");
    let (project, function) = match args.as_slice() {
        [function] => (PathBuf::from("."), function.to_string_lossy().to_string()),
        [project, function] => (PathBuf::from(project), function.to_string_lossy().to_string()),
        _ => return Err(format!("model takes a function, as `tondo model apply`\n{USAGE}")),
    };
    let analysis = tondo::driver::analyze(&project)?;
    let scaffold = tondo::machine::scaffold(&analysis.sources, &function)?;
    if !scaffold.existed {
        std::fs::write(&scaffold.file, &scaffold.text)
            .map_err(|e| format!("cannot write {}: {e}", scaffold.file.display()))?;
    }
    let tondo = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut run = std::process::Command::new(tondo);
    run.args(["test", "--filter", &scaffold.test]).current_dir(&project);
    if !json {
        let did = if scaffold.existed { "runs" } else { "wrote" };
        println!("{did} `test {}` in {}", scaffold.test, scaffold.file.display());
        let status = run.status().map_err(|e| e.to_string())?;
        return Ok(if status.success() { ExitCode::SUCCESS } else { ExitCode::FAILURE });
    }
    let ran = run.args(["--test-format", "json"]).output().map_err(|e| e.to_string())?;
    let report: serde_json::Value = serde_json::from_slice(&ran.stdout).unwrap_or(serde_json::Value::Null);
    let test = report["tests"].as_array().and_then(|tests| tests.iter().find(|t| t["model"] == true)).cloned();
    let attempt = test.as_ref().map(|t| t["attempts"][0].clone()).unwrap_or_default();
    let data = serde_json::json!({
        "file": scaffold.file,
        "written": !scaffold.existed,
        "test": test.as_ref().map(|t| t["id"].clone()),
        "status": test.as_ref().map(|t| t["status"].clone()),
        "models": attempt["models"],
        "panic": attempt["panic"],
    });
    print_json("model", ran.status.success(), data);
    Ok(if ran.status.success() { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

/// `tondo clean` (7.14): the cache of builds emptied.
fn clean_command(args: &[OsString]) -> Result<ExitCode, String> {
    let mut args = args.to_vec();
    let json = take_flag(&mut args, "--json");
    let all = take_flag(&mut args, "--all");
    let list = take_flag(&mut args, "--list");
    if !args.is_empty() || (list && all) {
        return Err(format!("clean takes --all or --list, and --json\n{USAGE}"));
    }
    // What it holds, emptying nothing.
    if list {
        let listed = tondo::manage::listed()?;
        match json {
            true => print_json("clean", true, listed),
            false => print!("{}", tondo::manage::listed_text(&listed)),
        }
        return Ok(ExitCode::SUCCESS);
    }
    let cleaned = tondo::manage::clean(all)?;
    match json {
        true => {
            print_json("clean", true, serde_json::json!({ "freed": cleaned.freed, "all": all, "left": cleaned.left }))
        }
        false => print!("{}", tondo::manage::cleaned_text(&cleaned)),
    }
    Ok(ExitCode::SUCCESS)
}

/// Shows what a program is made of (7.11): its packages, its modules with
/// their files, and what each imports.
fn graph_command(args: &[OsString]) -> Result<ExitCode, String> {
    use tondo::graph::View;
    let (mut path, mut view, mut module, mut reverse, mut output) = (None, View::Modules, None, false, "text");
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--packages") => view = View::Packages,
            Some("--files") => view = View::Files,
            Some("--reverse") => reverse = true,
            Some("--module") => {
                module = Some(args.next().and_then(|m| m.to_str()).ok_or(format!("--module names a module\n{USAGE}"))?)
            }
            Some(format @ ("--json" | "--dot" | "--mermaid")) => output = &format[2..],
            Some(flag) if flag.starts_with('-') => return Err(format!("graph does not take {flag}\n{USAGE}")),
            _ if path.is_none() => path = Some(PathBuf::from(arg)),
            _ => return Err(format!("graph takes one project, directory or file\n{USAGE}")),
        }
    }
    if reverse && module.is_none() {
        return Err(format!("--reverse goes with --module <module>\n{USAGE}"));
    }
    let mut graph = tondo::graph::graph(&path.unwrap_or_else(|| PathBuf::from(".")))?;
    // A directory or file inside a project shows its module.
    if view != View::Packages
        && let Some(module) = module.map(str::to_string).or(graph.focus.clone())
    {
        graph.around(&module, reverse)?;
    }
    match output {
        "json" => print_json("graph", true, graph.json(view == View::Packages)),
        "dot" => print!("{}", graph.dot(view)),
        "mermaid" => print!("{}", graph.mermaid(view)),
        _ => print!("{}", graph.text(view)),
    }
    Ok(ExitCode::SUCCESS)
}

/// Says what a release build makes of the program's own code (toolchain
/// 7.18): each place, the functions it is in, its code and what was done.
fn optimizations_command(args: &[OsString]) -> Result<ExitCode, String> {
    let mut args = args.to_vec();
    let (json, tests) = (take_flag(&mut args, "--json"), take_flag(&mut args, "--tests"));
    let same = take_flag(&mut args, "--same");
    let mut valued = |flag: &str| -> Result<Option<String>, String> {
        let Some(at) = args.iter().position(|a| a == flag) else { return Ok(None) };
        let value = args.get(at + 1).and_then(|v| v.to_str()).filter(|v| !v.starts_with('-')).map(str::to_string);
        let value = value.ok_or(format!("{flag} takes a value\n{USAGE}"))?;
        args.drain(at..at + 2);
        Ok(Some(value))
    };
    let (function, kind, against) = (valued("--function")?, valued("--kind")?, valued("--against")?);
    let (compiler, into) = (valued("--compiler")?, valued("--into")?);
    if let Some(level) = valued("--cpu")? {
        driver::set_cpu(&level);
    }
    if against.is_some() && compiler.is_some() {
        return Err(format!("--against compares with a revision, --compiler with another tondo: choose one\n{USAGE}"));
    }
    if into.is_some() && (against.is_some() || compiler.is_some()) {
        return Err(format!(
            "--into opens one function of the code as it is: leave out --against and --compiler\n{USAGE}"
        ));
    }
    if let Some(flag) = args.iter().find(|a| a.to_string_lossy().starts_with('-') && *a != "--project") {
        return Err(format!("optimizations does not take {}\n{USAGE}", flag.display()));
    }
    let (path, rest) = source_argument(&args);
    if !rest.is_empty() {
        return Err(format!("optimizations takes one project or file\n{USAGE}"));
    }
    if let Some(reference) = compiler {
        let compared = driver::against_compiler(&reference, &path, same)?;
        let (compiler, executable) = (compared.revision.clone(), compared.executable.clone());
        let (gone, new) =
            driver::optimizations_compiler(&path, &executable, function.as_deref(), kind.as_deref(), tests)?;
        if json {
            let list = |all: &[driver::Optimization]| all.iter().map(driver::Optimization::json).collect::<Vec<_>>();
            print_json(
                "optimizations",
                true,
                serde_json::json!({
                    "compiler": compiler,
                    "compared": compared.json(),
                    "gone": list(&gone),
                    "new": list(&new),
                }),
            );
            return Ok(ExitCode::SUCCESS);
        }
        let commit = if Path::new(&reference).is_file() { String::new() } else { compiler };
        match gone.is_empty() && new.is_empty() {
            true => println!("a release build makes of the code what the tondo of {reference} makes of it"),
            false => print!("{}", driver::changed_text(&format!("the tondo of {reference}"), &commit, &gone, &new)),
        }
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(reference) = against {
        let (commit, gone, new) =
            driver::optimizations_against(&path, &reference, function.as_deref(), kind.as_deref(), tests)?;
        if json {
            let list = |all: &[driver::Optimization]| all.iter().map(driver::Optimization::json).collect::<Vec<_>>();
            let against = serde_json::json!({ "ref": reference, "commit": commit });
            print_json(
                "optimizations",
                true,
                serde_json::json!({ "against": against, "gone": list(&gone), "new": list(&new) }),
            );
            return Ok(ExitCode::SUCCESS);
        }
        print!("{}", driver::changed_text(&reference, &commit, &gone, &new));
        return Ok(ExitCode::SUCCESS);
    }
    let analysis = driver::analyzed(&path, tests)?;
    if analysis.program.is_none() {
        if json {
            let diagnostics = analysis.diags.json(&analysis.sources, &analysis.source_id);
            print_json("optimizations", false, serde_json::json!({ "diagnostics": diagnostics }));
        } else {
            show(&analysis, Shown::Human);
        }
        return Ok(ExitCode::FAILURE);
    }
    let found = driver::optimizations(&analysis, function.as_deref(), kind.as_deref(), into.as_deref())?;
    if json {
        let found: Vec<serde_json::Value> = found.iter().map(driver::Optimization::json).collect();
        print_json("optimizations", true, serde_json::json!({ "optimizations": found }));
        return Ok(ExitCode::SUCCESS);
    }
    for optimization in &found {
        println!("{}", optimization.line());
    }
    if found.is_empty() {
        println!("nothing to tell of the program's own code");
    }
    Ok(ExitCode::SUCCESS)
}

/// `tondo size` (toolchain 7.21): what an executable of a build weighs, by
/// part and by function, or what changed from a revision's.
fn size_command(args: &[OsString]) -> Result<ExitCode, String> {
    let mut args = args.to_vec();
    let (json, tests) = (take_flag(&mut args, "--json"), take_flag(&mut args, "--tests"));
    let (statically, strip, debug) =
        (take_flag(&mut args, "--static"), take_flag(&mut args, "--strip"), take_flag(&mut args, "--debug"));
    if take_flag(&mut args, "--no-logpoints") {
        driver::set_no_logpoints();
    }
    if take_flag(&mut args, "--no-lifetimes") {
        driver::set_no_lifetimes();
    }
    let mut valued = |flag: &str| -> Result<Option<String>, String> {
        let Some(at) = args.iter().position(|a| a == flag) else { return Ok(None) };
        let value = args.get(at + 1).and_then(|v| v.to_str()).filter(|v| !v.starts_with('-')).map(str::to_string);
        let value = value.ok_or(format!("{flag} takes a value\n{USAGE}"))?;
        args.drain(at..at + 2);
        Ok(Some(value))
    };
    let (function, top, against) = (valued("--function")?, valued("--top")?, valued("--against")?);
    let target = valued("--target")?.map(|name| Target::parse(&name)).transpose()?;
    if let Some(level) = valued("--cpu")? {
        driver::set_cpu(&level);
    }
    let top = match top {
        Some(top) => top.parse::<usize>().map_err(|_| format!("--top takes a number\n{USAGE}"))?,
        None => 20,
    };
    if let Some(flag) = args.iter().find(|a| a.to_string_lossy().starts_with('-') && *a != "--project") {
        return Err(format!("size does not take {}\n{USAGE}", flag.display()));
    }
    let (path, rest) = source_argument(&args);
    if !rest.is_empty() {
        return Err(format!("size takes one project or file\n{USAGE}"));
    }
    let options = tondo::size::Options { tests, statically, strip, debug, target };
    let now = tondo::size::weigh(&path, options)?;
    if let Some(reference) = against {
        let (commit, dir) = driver::revision(&path, &reference)?;
        let before = tondo::size::weigh(&dir, options)
            .map_err(|e| format!("the code of {reference} does not build, so there is nothing to compare with: {e}"))?;
        let changes = tondo::size::changes(&before, &now, function.as_deref(), top);
        match json {
            true => print_json(
                "size",
                true,
                serde_json::json!({ "against": { "ref": reference, "commit": commit }, "changes": changes }),
            ),
            false => print!("{}", tondo::size::changes_text(&changes, &reference)),
        }
        return Ok(ExitCode::SUCCESS);
    }
    match json {
        true => print_json("size", true, tondo::size::json(&now, function.as_deref(), top)),
        false => print!("{}", tondo::size::text(&now, function.as_deref(), top)),
    }
    Ok(ExitCode::SUCCESS)
}

/// `tondo compiler <revision|tondo>` (toolchain 7.19): where the `tondo`
/// of a revision of tondo's repository is, built once, as the commands
/// that take `--compiler` use it, for a script to use too.
fn compiler_command(args: &[OsString]) -> Result<ExitCode, String> {
    let mut args = args.to_vec();
    let json = take_flag(&mut args, "--json");
    let [reference] = &args[..] else {
        return Err(format!("compiler takes a revision of tondo's repository, or a tondo\n{USAGE}"));
    };
    let reference = reference.to_string_lossy();
    let (name, executable) = driver::compiler(&reference, Path::new("."))?;
    match json {
        true => print_json("compiler", true, serde_json::json!({ "compiler": name, "path": executable })),
        false => println!("{}", executable.display()),
    }
    Ok(ExitCode::SUCCESS)
}

/// `tondo asm --runtime <function>` (toolchain 7.19): the machine code of a
/// function of the runtime this `tondo` links into programs, or what
/// changed in it from another's with `--compiler`.
fn runtime_asm(
    args: &[OsString],
    compiler: Option<String>,
    same: bool,
    json: bool,
    all: bool,
    other: bool,
) -> Result<ExitCode, String> {
    let function = match (args, all) {
        ([function], false) => Some(function.to_string_lossy().to_string()),
        ([], true) => None,
        _ => {
            return Err(format!(
                "asm --runtime takes a function of the runtime, as `tondo_rt_array_push`, or --all\n{USAGE}"
            ));
        }
    };
    if other {
        return Err(format!(
            "--runtime goes with --all, --compiler and --json alone: the runtime is not the program's\n{USAGE}"
        ));
    }
    if let Some(reference) = compiler {
        let compared = driver::against_compiler(&reference, Path::new("."), same)?;
        let (compiler, executable) = (compared.revision.clone(), compared.executable.clone());
        let (changes, same) = driver::runtime_assembly_compiler(&executable, function.as_deref())?;
        if json {
            let changes: Vec<serde_json::Value> =
                changes.iter().map(|(name, lines)| serde_json::json!({ "function": name, "diff": lines })).collect();
            let compared = compared.json();
            print_json(
                "asm",
                true,
                serde_json::json!({ "compiler": compiler, "compared": compared, "changes": changes, "same": same }),
            );
        } else {
            print!(
                "{}",
                driver::assembly_changes_text(&format!("the runtime of the tondo of {reference}"), &changes, same)
            );
        }
        return Ok(ExitCode::SUCCESS);
    }
    let assemblies = match &function {
        Some(function) => driver::runtime_assembly(function)?,
        None => driver::runtime_assembly_own()?,
    };
    if json {
        let functions: Vec<serde_json::Value> = assemblies.iter().map(driver::Assembly::json).collect();
        print_json("asm", true, serde_json::json!({ "functions": functions }));
    } else {
        let texts: Vec<String> = assemblies.iter().map(driver::Assembly::text).collect();
        print!("{}", texts.join("\n"));
    }
    Ok(ExitCode::SUCCESS)
}

/// `tondo asm --runtime --thread-locals` (toolchain 7.19, decision 393):
/// the uses of a thread-local's address, in the runtime this `tondo` links,
/// after a call that may switch the task to another thread; it fails on one
/// the runtime's state does not allow.
fn thread_locals_asm(json: bool) -> Result<ExitCode, String> {
    let report = driver::runtime_thread_locals()?;
    match json {
        true => print_json("asm", report.ok(), serde_json::json!({ "thread_locals": report.json() })),
        false => print!("{}", report.text()),
    }
    Ok(if report.ok() { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

/// Writes the machine code a release build makes of a function (toolchain
/// 7.19), with the lines of the program it is at and what the passes said
/// of them; its IR with `--clif`; what changed since a revision with
/// `--against`.
fn asm_command(args: &[OsString]) -> Result<ExitCode, String> {
    let mut args = args.to_vec();
    let (json, ir, all) =
        (take_flag(&mut args, "--json"), take_flag(&mut args, "--clif"), take_flag(&mut args, "--all"));
    let (rules, tests) = (take_flag(&mut args, "--rules"), take_flag(&mut args, "--tests"));
    let runtime = take_flag(&mut args, "--runtime");
    let thread_locals = take_flag(&mut args, "--thread-locals");
    let reached = take_flag(&mut args, "--reached");
    let same = take_flag(&mut args, "--same");
    let (no_logpoints, no_lifetimes) = (take_flag(&mut args, "--no-logpoints"), take_flag(&mut args, "--no-lifetimes"));
    if no_logpoints {
        driver::set_no_logpoints();
    }
    if no_lifetimes {
        driver::set_no_lifetimes();
    }
    let mut valued = |flag: &str| -> Result<Option<String>, String> {
        let Some(at) = args.iter().position(|a| a == flag) else { return Ok(None) };
        let value = args.get(at + 1).and_then(|v| v.to_str()).filter(|v| !v.starts_with('-')).map(str::to_string);
        let value = value.ok_or(format!("{flag} takes a value\n{USAGE}"))?;
        args.drain(at..at + 2);
        Ok(Some(value))
    };
    let (against, compiler) = (valued("--against")?, valued("--compiler")?);
    let cpu = valued("--cpu")?;
    if let Some(level) = &cpu {
        driver::set_cpu(level);
    }
    if let Some(flag) = args.iter().find(|a| a.to_string_lossy().starts_with('-')) {
        return Err(format!("asm does not take {}\n{USAGE}", flag.display()));
    }
    if against.is_some() && compiler.is_some() {
        return Err(format!("--against compares with a revision, --compiler with another tondo: choose one\n{USAGE}"));
    }
    if reached && (!all || runtime) {
        return Err(format!("--reached goes with --all, of the program's code\n{USAGE}"));
    }
    if thread_locals {
        let alone = runtime && args.is_empty() && !all && compiler.is_none() && !same && !reached;
        let building = no_logpoints || no_lifetimes || cpu.is_some();
        if !alone || building || ir || rules || tests || against.is_some() {
            return Err(format!(
                "--thread-locals goes with --runtime and --json alone: it reads all the runtime's code\n{USAGE}"
            ));
        }
        return thread_locals_asm(json);
    }
    if runtime {
        return runtime_asm(&args, compiler, same, json, all, ir || rules || tests || against.is_some());
    }
    let (path, function) = match (args.as_slice(), all) {
        ([], true) => (PathBuf::from("."), None),
        ([path], true) => (PathBuf::from(path), None),
        ([function], false) => (PathBuf::from("."), Some(function.to_string_lossy().to_string())),
        ([path, function], false) => (PathBuf::from(path), Some(function.to_string_lossy().to_string())),
        _ => {
            return Err(format!(
                "asm takes a function or --all, as `tondo asm main` or `tondo asm app.to --all`\n{USAGE}"
            ));
        }
    };
    if let Some(reference) = against {
        let (commit, comparison) = driver::assembly_against(&path, &reference, function.as_deref(), tests)?;
        if json {
            let mut data = comparison.json();
            data["against"] = serde_json::json!({ "ref": reference, "commit": commit });
            print_json("asm", true, data);
        } else {
            let from = format!("{reference} ({})", &commit[..commit.len().min(12)]);
            print!("{}", driver::comparison_text(&from, &comparison));
        }
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(reference) = compiler {
        let compared = driver::against_compiler(&reference, &path, same)?;
        let (compiler, executable) = (compared.revision.clone(), compared.executable.clone());
        let comparison = driver::assembly_compiler(&path, &executable, function.as_deref(), tests)?;
        if json {
            let mut data = comparison.json();
            data["compiler"] = serde_json::json!(compiler);
            data["compared"] = compared.json();
            print_json("asm", true, data);
        } else {
            print!("{}", driver::comparison_text(&format!("the tondo at {compiler}"), &comparison));
        }
        return Ok(ExitCode::SUCCESS);
    }
    let analysis = driver::analyzed(&path, tests)?;
    if analysis.program.is_none() {
        if json {
            let diagnostics = analysis.diags.json(&analysis.sources, &analysis.source_id);
            print_json("asm", false, serde_json::json!({ "diagnostics": diagnostics }));
        } else {
            show(&analysis, Shown::Human);
        }
        return Ok(ExitCode::FAILURE);
    }
    let assemblies = driver::assembly_with(&analysis, function.as_deref(), ir, rules, reached)?;
    if json {
        let functions: Vec<serde_json::Value> = assemblies.iter().map(driver::Assembly::json).collect();
        print_json("asm", true, serde_json::json!({ "functions": functions }));
    } else {
        let texts: Vec<String> = assemblies.iter().map(driver::Assembly::text).collect();
        print!("{}", texts.join("\n"));
    }
    Ok(ExitCode::SUCCESS)
}

/// Rewrites files in the canonical format (21), or with `--check` reports
/// those that are not.
fn fmt_command(args: &[OsString]) -> Result<ExitCode, String> {
    let mut args = args.to_vec();
    let json = take_flag(&mut args, "--json");
    // Take both spellings even when both were given.
    let check = take_flag(&mut args, "--check") | take_flag(&mut args, "-c");
    let recursive = take_flag(&mut args, "--recursive") | take_flag(&mut args, "-r");
    let compact = take_flag(&mut args, "--compact");
    if let Some(flag) = args.iter().find(|a| a.to_string_lossy().starts_with('-')) {
        return Err(format!("fmt does not take {}\n{USAGE}", flag.display()));
    }
    if args.is_empty() {
        return Err(format!("expected a source file or directory\n{USAGE}"));
    }
    let mut files = Vec::new();
    for path in args.into_iter().map(PathBuf::from) {
        if path.is_dir() {
            files.extend(tondo::project::format_files(&path, recursive)?);
        } else {
            files.push(path);
        }
    }
    // A directory can yield a name JSON cannot encode. Check before writing any file.
    if json && let Some(path) = files.iter().find(|path| path.to_str().is_none()) {
        return Err(format!("cannot report {path:?} in JSON: rename it to a UTF-8 path or omit --json"));
    }
    let mut status = ExitCode::SUCCESS;
    // With `--json`: each file, whether it changed (or would, with
    // `--check`), its compact form, or why it is not Tondo.
    let mut reported: Vec<serde_json::Value> = Vec::new();
    // Each file formatted on every core, then said and written in the order
    // of the arguments, as one after another were.
    let done = tondo::parallel::map(&files, 1, |path| {
        let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let mut sources = tondo::source::SourceMap::default();
        let index = sources.add(path, text);
        let mut diags = tondo::diag::Diagnostics::default();
        let output = match compact {
            true => tondo::compact::compact(sources.file(index), &mut diags),
            false => tondo::fmt::format(sources.file(index), &mut diags),
        };
        Ok::<_, String>((sources, diags, output))
    });
    for (path, done) in files.iter().zip(done) {
        let (sources, diags, output) = done?;
        let source_id = format!("root:{}", path.display());
        if compact {
            match output {
                Some(text) if json => reported.push(serde_json::json!({ "file": path, "compact": text })),
                Some(text) => print!("{text}"),
                None => {
                    match json {
                        true => reported
                            .push(serde_json::json!({ "file": path, "diagnostics": diags.json(&sources, &source_id) })),
                        false => eprint!("{}", diags.render(&sources)),
                    }
                    status = ExitCode::FAILURE;
                }
            }
            continue;
        }
        let Some(formatted) = output else {
            match json {
                true => {
                    reported.push(serde_json::json!({ "file": path, "diagnostics": diags.json(&sources, &source_id) }))
                }
                false => eprint!("{}", diags.render(&sources)),
            }
            status = ExitCode::FAILURE;
            continue;
        };
        let changed = formatted != sources.file(0).text;
        if json {
            reported.push(serde_json::json!({ "file": path, "changed": changed }));
        }
        if !changed {
            continue;
        }
        if check {
            if !json {
                eprintln!("{} is not formatted", path.display());
            }
            status = ExitCode::FAILURE;
        } else {
            std::fs::write(path, formatted).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
            // What it changed; a file already formatted goes unsaid.
            if !json {
                println!("formatted {}", path.display());
            }
        }
    }
    if json {
        print_json("fmt", status == ExitCode::SUCCESS, serde_json::json!({ "files": reported }));
    }
    Ok(status)
}

/// `tondo guide`: the overview, a topic, the topics' names, or the
/// overview as an agent skill.
fn guide_command(args: &[OsString]) -> Result<ExitCode, String> {
    let mut args: Vec<&str> = args.iter().filter_map(|a| a.to_str()).collect();
    let json = args.contains(&"--json");
    args.retain(|a| *a != "--json");
    if json {
        let fields = match args.as_slice() {
            [] => serde_json::json!({ "topic": tondo::guide::TOPICS[0].0, "text": tondo::guide::TOPICS[0].1 }),
            ["--list"] => {
                serde_json::json!({ "topics": tondo::guide::TOPICS.iter().map(|(name, _)| *name).collect::<Vec<_>>() })
            }
            ["--skill"] => serde_json::json!({ "skill": tondo::guide::skill() }),
            [name] => match tondo::guide::topic(name) {
                Some(text) => serde_json::json!({ "topic": name, "text": text }),
                None => return Err(format!("there is no topic `{name}`; `tondo guide --list` shows them")),
            },
            _ => return Err(format!("expected one topic\n{USAGE}")),
        };
        print_json("guide", true, fields);
        return Ok(ExitCode::SUCCESS);
    }
    match args.as_slice() {
        [] => print!("{}", tondo::guide::TOPICS[0].1),
        ["--list"] => {
            for (name, _) in tondo::guide::TOPICS {
                println!("{name}");
            }
        }
        ["--skill"] => print!("{}", tondo::guide::skill()),
        [name] => match tondo::guide::topic(name) {
            Some(text) => print!("{text}"),
            None => return Err(format!("there is no topic `{name}`; `tondo guide --list` shows them")),
        },
        _ => return Err(format!("expected one topic\n{USAGE}")),
    }
    Ok(ExitCode::SUCCESS)
}

/// `tondo api`: the declarations of a standard module, a module of the
/// project or its dependencies, or a file; the whole package without one.
fn api_command(args: &[OsString]) -> Result<ExitCode, String> {
    use tondo::project::ProjectFile;
    type Module = (String, Vec<ProjectFile>, bool);
    let (mut private, mut list, mut json, mut project, mut target) = (false, false, false, PathBuf::from("."), None);
    let (mut search, mut diff) = (None, None);
    let mut rest = args.iter().peekable();
    while let Some(arg) = rest.next() {
        match arg.to_str() {
            Some("--private") => private = true,
            Some("--list") => list = true,
            Some("--json") => json = true,
            // Its words, quoted together or not, up to the next option.
            Some("--search") => {
                let mut words = Vec::new();
                while let Some(word) = rest.next_if(|a| !a.to_string_lossy().starts_with('-')) {
                    words.push(word.to_string_lossy().into_owned());
                }
                if words.is_empty() {
                    return Err(format!("--search takes words\n{USAGE}"));
                }
                search = Some(words.join(" "));
            }
            Some("--diff") => {
                diff = Some(rest.next().and_then(|a| a.to_str()).ok_or("--diff takes a commit")?.to_string());
            }
            Some("--project") => {
                project = rest.next().map(PathBuf::from).ok_or(format!("--project names a directory\n{USAGE}"))?
            }
            Some(name) if !name.starts_with('-') && target.is_none() => target = Some(name.to_string()),
            _ => return Err(format!("unexpected argument `{}`\n{USAGE}", arg.to_string_lossy())),
        }
    }
    if let Some(rev) = diff {
        let breaks = tondo::apidiff::diff(&project, &rev, json)?;
        return Ok(if breaks { ExitCode::FAILURE } else { ExitCode::SUCCESS });
    }
    // The modules of the project and of its dependencies, by name.
    let modules = || -> Result<Vec<Module>, String> {
        let packages = tondo::deps::resolve(&project, None)?;
        let mut modules: Vec<Module> = Vec::new();
        for (index, package) in packages.iter().enumerate() {
            let (files, _) = package.sources(Some(tondo::driver::target()))?;
            let visible = |file: &tondo::project::ProjectFile| {
                index == 0 || !file.module[1..].iter().any(|part| part == "internal")
            };
            for file in files.into_iter().filter(visible) {
                let name = file.module.join(".");
                match modules.iter_mut().find(|(n, _, _)| *n == name) {
                    Some((_, paths, _)) => paths.push(file),
                    None => modules.push((name, vec![file], index == 0)),
                }
            }
        }
        Ok(modules)
    };
    // A file named is shown with the project it is of.
    let files = tondo::api::Files::of(match &target {
        Some(file) if file.ends_with(".to") => Path::new(file),
        _ => &project,
    });
    let render = |paths: &[ProjectFile]| -> Result<String, String> {
        let mut out = String::new();
        for file in paths {
            let path = &file.path;
            // A `.proto` file shows as the Tondo a build makes of it.
            let text = match path.extension().is_some_and(|e| e == "proto") {
                true => tondo::driver::proto_tondo(path).unwrap_or_default(),
                false => files.text(file)?,
            };
            out.push_str(&tondo::api::render(&text, private));
        }
        Ok(out)
    };
    // A standard module as the compiler and its errors write it, `http` or
    // `http.Response`, is `std.http`'s, unless the project has one so named.
    let target = target.map(|name| {
        let module = name.split('.').next().unwrap_or_default();
        let standard = format!("std.{module}");
        let own = || modules().unwrap_or_default().iter().any(|(n, _, _)| n.split('.').next() == Some(module));
        match !name.starts_with("std.") && tondo::api::standard(&standard).is_some() && !own() {
            true => format!("std.{name}"),
            false => name,
        }
    });
    if let Some(query) = search {
        // The standard modules, and the project's and its dependencies'
        // when there is a project.
        let mut apis: Vec<(String, String)> = tondo::api::standard_modules()
            .into_iter()
            .filter_map(|m| Some((m.clone(), tondo::api::standard(&m)?)))
            .collect();
        for (name, paths, _) in modules().unwrap_or_default() {
            apis.push((name, render(&paths)?));
        }
        let tondo::api::Searched { found, partial } =
            tondo::api::search(&query, apis.iter().map(|(name, api)| (name.clone(), api.as_str())));
        if json {
            let matches: Vec<serde_json::Value> = found
                .iter()
                .map(|f| serde_json::json!({ "module": f.module, "name": f.name, "declaration": f.declaration, "doc": f.about }))
                .collect();
            let mut data = serde_json::json!({ "search": query, "matches": matches });
            if let Some(partial) = partial {
                // The matches from here on have only some of the words.
                data["partial"] = partial.into();
            }
            print_json("api", true, data);
        } else if found.is_empty() {
            println!("nothing is named or documented with `{query}`; `tondo api --list` shows the modules");
        } else {
            for (index, found) in found.iter().enumerate() {
                if partial == Some(index) {
                    match index {
                        0 => println!("nothing has every word of `{query}`; these have the most of them:"),
                        _ => println!("these have some of the words:"),
                    }
                }
                let qualified = format!("{}.{}", found.module, found.name);
                println!("{qualified}\n    {}", found.declaration);
                if !found.about.is_empty() {
                    println!("    {}", found.about);
                }
            }
            println!(
                "`tondo api <name>` shows one, with its methods and an example, as `tondo api {}.{}`",
                found[0].module,
                found[0].name.split('.').next().unwrap_or_default()
            );
        }
        return Ok(ExitCode::SUCCESS);
    }
    if list {
        let mut names: Vec<String> = tondo::api::standard_modules().iter().map(|name| name.to_string()).collect();
        if let Ok(modules) = modules() {
            names.extend(modules.into_iter().map(|(name, _, _)| name));
        }
        if json {
            print_json("api", true, serde_json::json!({ "modules": names }));
        } else {
            names.iter().for_each(|name| println!("{name}"));
        }
        return Ok(ExitCode::SUCCESS);
    }
    // What is shown: the module or file named, or each module of the
    // project.
    let (key, shown) = match target {
        Some(name) if let Some(text) = tondo::api::shown(&name) => ("module", vec![(name, text)]),
        Some(file) if file.ends_with(".to") => {
            ("file", vec![(file.clone(), render(&[ProjectFile::direct(PathBuf::from(file), Vec::new())])?)])
        }
        Some(name) => {
            let modules = modules().unwrap_or_default();
            match modules.iter().find(|(n, _, _)| *n == name) {
                Some((_, paths, _)) => ("module", vec![(name, render(paths)?)]),
                // A declaration of a module, as `std.http.Client`, or of
                // the prelude, as `String`.
                None => {
                    let api = |module: &str| -> Option<String> {
                        match module == "prelude" || module.starts_with("std.") {
                            true => tondo::api::standard(module),
                            false => modules.iter().find(|(n, _, _)| n == module).and_then(|(_, p, _)| render(p).ok()),
                        }
                    };
                    let segments: Vec<&str> = name.split('.').collect();
                    let found = (0..segments.len()).rev().find_map(|split| {
                        let (module, declared) = match split {
                            0 => ("prelude".to_string(), name.clone()),
                            _ => (segments[..split].join("."), segments[split..].join(".")),
                        };
                        let text = tondo::api::declared(&api(&module)?, &declared)?;
                        Some((format!("{module}.{declared}"), text))
                    });
                    match found {
                        Some(found) => ("declaration", vec![found]),
                        None => {
                            return Err(format!(
                                "there is no module or declaration `{name}`; `tondo api --list` shows the modules, and `tondo api --search <words>` finds declarations"
                            ));
                        }
                    }
                }
            }
        }
        None => {
            let mut shown = Vec::new();
            for (name, paths, own) in modules()? {
                let declarations = render(&paths)?;
                if own && !declarations.is_empty() {
                    shown.push((name, declarations));
                }
            }
            ("modules", shown)
        }
    };
    if !files.whole() {
        eprintln!("{}", tondo::api::PARTIAL);
    }
    if json {
        let entries: Vec<serde_json::Value> = shown
            .iter()
            .map(|(name, text)| {
                let field = match key {
                    "file" => "file",
                    "declaration" => "declaration",
                    _ => "module",
                };
                let mut entry = serde_json::json!({ field: name, "declarations": tondo::api::declarations(text) });
                if let Some(summary) = tondo::api::summary(name) {
                    entry["summary"] = serde_json::json!(summary);
                    entry["example"] = serde_json::json!(tondo::api::example(name));
                }
                entry
            })
            .collect();
        let fields = match (key, entries.as_slice()) {
            ("modules", _) => serde_json::json!({ "modules": entries }),
            (_, [entry]) => entry.clone(),
            _ => unreachable!(),
        };
        print_json("api", true, fields);
    } else if key == "modules" {
        for (index, (name, declarations)) in shown.iter().enumerate() {
            print!("{}// module {name}\n\n{declarations}", if index == 0 { "" } else { "\n" });
        }
    } else {
        shown.iter().for_each(|(_, text)| print!("{text}"));
    }
    Ok(ExitCode::SUCCESS)
}

/// The `--link <library>` options before `--`, and the other arguments.
/// The native libraries `--link` adds, whether `--static` asks for a
/// static executable, and the other arguments.
/// How a program builds: its extra libraries, whether static, whether a
/// debug build (toolchain 7.6) or a live one (7.10), and for which target
/// (7.8).
#[derive(Default)]
struct BuildOptions {
    libraries: Vec<String>,
    statically: bool,
    debug: bool,
    live: bool,
    /// `run --watch`: reloads the program when its files change.
    watch: bool,
    /// `run --watch --tests`: and runs the tests the change reaches.
    tests: bool,
    target: Option<Target>,
    /// How diagnostics are shown.
    shown: Shown,
}

/// The object of a program; a live build's keeps its manifest.
fn object(analysis: &driver::Analysis, path: &Path, options: &BuildOptions) -> Result<Vec<u8>, String> {
    if !options.live {
        return driver::object(analysis, options.debug, options.target);
    }
    let live = tondo::live::Options {
        statically: options.statically,
        target: options.target,
        libraries: options.libraries.clone(),
        tests: false,
    };
    tondo::live::compile(analysis, path, &live)
}

fn link_options(args: &[OsString]) -> Result<(BuildOptions, Vec<OsString>), String> {
    let (mut libraries, mut statically, mut debug, mut rest) = (Vec::new(), false, false, Vec::new());
    let (mut target, mut live, mut watch, mut tests) = (None, false, false, false);
    let mut shown = Shown::Human;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--diagnostic-format" {
            shown = match args.next().and_then(|v| v.to_str()) {
                Some("human") => Shown::Human,
                Some("json") => Shown::Json,
                _ => return Err(format!("--diagnostic-format is human or json\n{USAGE}")),
            };
        } else if arg == "--target" && target.is_none() {
            let name = args
                .next()
                .ok_or_else(|| format!("--target needs a target: x86_64-linux or aarch64-linux\n{USAGE}"))?;
            let parsed = Target::parse(&name.to_string_lossy())?;
            driver::set_target(parsed.project());
            target = Some(parsed);
        } else if arg == "--cpu" {
            let name = args.next().ok_or_else(|| format!("--cpu needs a level of processor, as baseline\n{USAGE}"))?;
            driver::set_cpu(&name.to_string_lossy());
        } else if arg == "--no-logpoints" {
            driver::set_no_logpoints();
        } else if arg == "--no-lifetimes" {
            driver::set_no_lifetimes();
        } else if arg == "--static" && !statically {
            statically = true;
        } else if arg == "--debug" && !debug {
            debug = true;
        } else if arg == "--live" && !live {
            (live, debug) = (true, true);
        } else if arg == "--watch" && !watch {
            (watch, live, debug) = (true, true, true);
        } else if arg == "--tests" && !tests {
            tests = true;
        } else if arg == "--" {
            rest.push(arg.clone());
            rest.extend(args.by_ref().cloned());
        } else if arg == "--link" {
            let library = args.next().ok_or_else(|| format!("--link needs a library\n{USAGE}"))?;
            let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
            libraries.push(tondo::deps::library_entry(&library.to_string_lossy(), &cwd));
        } else {
            rest.push(arg.clone());
        }
    }
    driver::ready(target)?;
    Ok((BuildOptions { libraries, statically, debug, live, watch, tests, target, shown }, rest))
}

fn build_command(args: &[OsString]) -> Result<ExitCode, String> {
    if let Some(at) = args.iter().position(|a| a == "--library") {
        let args = [&args[..at], &args[at + 1..]].concat();
        return library_command(&args);
    }
    let mut args = args.to_vec();
    let json = take_flag(&mut args, "--json");
    let (options, rest) = link_options(&args)?;
    let (mut source, mut output) = (None, None);
    let mut strip = false;
    let mut links = true;
    let mut rest = rest.iter();
    while let Some(arg) = rest.next() {
        if take_source(&mut source, arg, &mut rest) {
            continue;
        }
        match arg.to_str() {
            Some("--output" | "-o") if output.is_none() => match rest.next() {
                Some(path) => output = Some(PathBuf::from(path)),
                None => return Err(format!("--output needs a path\n{USAGE}")),
            },
            Some("--strip") if !strip => strip = true,
            Some("--no-source-links") if links => links = false,
            _ => return Err(format!("unexpected arguments\n{USAGE}")),
        }
    }
    let path = source.unwrap_or_else(|| PathBuf::from("."));
    let output = match output {
        Some(output) => output,
        None => program_name(&path)?,
    };
    driver::set_debug(options.debug || options.live);
    let mut analysis = driver::analyze(&path)?;
    if !links {
        analysis.project = None;
    }
    let diagnostics = analysis.diags.json(&analysis.sources, &analysis.source_id);
    if !json {
        show(&analysis, options.shown);
    }
    if analysis.program.is_none() {
        if json {
            print_json("build", false, serde_json::json!({ "output": null, "diagnostics": diagnostics }));
        }
        return Ok(ExitCode::FAILURE);
    }
    let object = match std::env::var_os("TONDO_COVERAGE_STD") {
        // Internal, to measure what of the standard library the toolchain's
        // tests run (docs/refactor.md, 0.1): the build counts the lines it
        // runs and keeps what each counter counts in the file named.
        Some(table) if !options.live => {
            let (object, counted) = driver::object_counting(&analysis, options.debug, options.target, false)?;
            tondo::runner::save_counted(Path::new(&table), &counted)?;
            object
        }
        _ => object(&analysis, &path, &options)?,
    };
    let libraries = [analysis.libraries.clone(), options.libraries].concat();
    let linking =
        driver::Linking { strip, statically: options.statically, target: options.target, debug: options.debug };
    driver::link(&object, &output, &libraries, linking)?;
    if json {
        print_json("build", true, serde_json::json!({ "output": output, "diagnostics": diagnostics }));
    }
    Ok(ExitCode::SUCCESS)
}

/// `tondo build --library`: a library for C (toolchain 7).
fn library_command(args: &[OsString]) -> Result<ExitCode, String> {
    let mut args = args.to_vec();
    let json = take_flag(&mut args, "--json");
    let (mut source, mut output, mut debug) = (None, None, false);
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if take_source(&mut source, arg, &mut rest) {
            continue;
        }
        match arg.to_str() {
            Some("--output" | "-o") if output.is_none() => match rest.next() {
                Some(dir) => output = Some(PathBuf::from(dir)),
                None => return Err(format!("--output needs a directory\n{USAGE}")),
            },
            Some("--debug") if !debug => debug = true,
            Some("--cpu") => match rest.next() {
                Some(level) => driver::set_cpu(&level.to_string_lossy()),
                None => return Err(format!("--cpu needs a level of processor, as baseline\n{USAGE}")),
            },
            Some("--no-logpoints") => driver::set_no_logpoints(),
            Some("--no-lifetimes") => driver::set_no_lifetimes(),
            Some("--static") => {
                return Err("--static builds executables; a library is linked into its host, as the host is".into());
            }
            Some("--link" | "--strip") => {
                return Err(format!(
                    "{} builds executables: a library lists its C libraries for its host",
                    arg.display()
                ));
            }
            _ => return Err(format!("unexpected arguments\n{USAGE}")),
        }
    }
    let path = source.unwrap_or_else(|| PathBuf::from("."));
    // A library is named after its package, or its file.
    let name = driver::library_name(&path)?;
    driver::set_debug(debug);
    let analysis = driver::analyze_library(&path)?;
    let diagnostics = analysis.diags.json(&analysis.sources, &analysis.source_id);
    if !json {
        show(&analysis, Shown::Human);
    }
    if analysis.program.is_none() {
        if json {
            print_json("build", false, serde_json::json!({ "files": [], "diagnostics": diagnostics }));
        }
        return Ok(ExitCode::FAILURE);
    }
    let object = driver::object(&analysis, debug, None)?;
    let dir = output.unwrap_or_else(|| PathBuf::from("."));
    let linking = driver::library(&analysis, &object, &dir, &name)?;
    let shared = format!("lib{name}.{}", if cfg!(target_os = "macos") { "dylib" } else { "so" });
    let wrote = [shared, format!("lib{name}.a"), format!("{name}.h")].map(|f| dir.join(f).display().to_string());
    if json {
        let fields = serde_json::json!({ "files": wrote, "linking": linking, "diagnostics": diagnostics });
        print_json("build", true, fields);
        return Ok(ExitCode::SUCCESS);
    }
    println!("wrote {}, {} and {}", wrote[0], wrote[1], wrote[2]);
    println!("{linking}");
    Ok(ExitCode::SUCCESS)
}

/// `tondo target pack [<dir>]`: writes the pack of this machine's target,
/// which a `tondo` elsewhere builds for it with (toolchain 7.8).
fn target_command(args: &[OsString]) -> Result<ExitCode, String> {
    let mut args = args.to_vec();
    let json = take_flag(&mut args, "--json");
    let dir = match &args[..] {
        [pack] if pack == "pack" => PathBuf::from("."),
        [pack, dir] if pack == "pack" => PathBuf::from(dir),
        _ => return Err(format!("unexpected arguments\n{USAGE}")),
    };
    let wrote = driver::pack(&dir)?;
    if json {
        print_json("target-pack", true, serde_json::json!({ "pack": wrote, "targets": dir }));
        return Ok(ExitCode::SUCCESS);
    }
    println!("wrote {}: set TONDO_TARGETS to {} where a tondo builds for it", wrote.display(), dir.display());
    Ok(ExitCode::SUCCESS)
}

fn run_command(args: &[OsString]) -> Result<ExitCode, String> {
    // `--record <dir>`, before the program's arguments.
    let mut args = args.to_vec();
    let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
    let record = match args[..end].iter().position(|a| a == "--record") {
        Some(at) if at + 1 < end => {
            let dir = args.remove(at + 1);
            args.remove(at);
            Some(PathBuf::from(dir))
        }
        Some(_) => return Err(format!("--record takes the directory the recording goes to\n{USAGE}")),
        None => None,
    };
    // `--last <duration>`, of a recording: how much of its end it keeps;
    // and `--hold <duration>`, how long it waits for a debugger.
    let mut duration = |flag: &str| -> Result<Option<(u64, String)>, String> {
        let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
        match args[..end].iter().position(|a| a == flag) {
            Some(at) if at + 1 < end && record.is_some() => {
                let text = args.remove(at + 1).to_string_lossy().into_owned();
                args.remove(at);
                let ms = milliseconds(&text);
                let ms = ms.ok_or(format!("{flag} takes a duration, as 5m, 30s or 500ms, not `{text}`"))?;
                Ok(Some((ms, text)))
            }
            Some(_) => Err(format!("{flag} goes with --record, and takes a duration\n{USAGE}")),
            None => Ok(None),
        }
    };
    let last = duration("--last")?.map(|(ms, _)| ms);
    let hold = duration("--hold")?;
    if hold.is_some() && last.is_none() {
        return Err(format!("--hold says how long the end of a run waits: it goes with --last\n{USAGE}"));
    }
    // The options go before the program or after it.
    let (options, rest) = link_options(&args)?;
    let (path, rest) = source_argument(&rest);
    let program_args = match rest {
        [] => &[][..],
        [separator, rest @ ..] if separator == "--" => rest,
        _ => return Err(format!("program arguments go after `--`\n{USAGE}")),
    };
    if let Some(dir) = record {
        return record_run(&path, program_args, options, &dir, last, hold);
    }
    if options.watch {
        return watch(&path, program_args, &options);
    }
    run(&path, program_args, &options)
}

/// A duration as `--last` takes it, in milliseconds.
fn milliseconds(text: &str) -> Option<u64> {
    let digits = text.find(|c: char| !c.is_ascii_digit())?;
    let count: u64 = text[..digits].parse().ok()?;
    let unit = match &text[digits..] {
        "ms" => 1,
        "s" => 1000,
        "m" => 60_000,
        "h" => 3_600_000,
        _ => return None,
    };
    count.checked_mul(unit).filter(|&ms| ms > 0)
}

/// `tondo run --record <dir>` (toolchain 7.6): a debug build of the
/// program runs with its tasks on one thread, in the order of a seed, and
/// the runtime writes what each call of the C library gave it to the
/// recording, with the program and how it ran it, which `tondo debug
/// --replay <dir>` runs again.
fn record_run(
    path: &Path,
    program_args: &[OsString],
    mut options: BuildOptions,
    dir: &Path,
    last: Option<u64>,
    hold: Option<(u64, String)>,
) -> Result<ExitCode, String> {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return Err("a run is recorded on Linux and macOS".into());
    }
    if options.watch || options.live || options.target.is_some() {
        return Err("--record goes with none of --watch, --live and --target".into());
    }
    options.debug = true;
    // Live, so that a replay can call the program's code, in a copy.
    options.live = true;
    let Some(executable) = cached_executable(path, &options)? else { return Ok(ExitCode::FAILURE) };
    let cannot = |e: std::io::Error| format!("cannot write the recording in {}: {e}", dir.display());
    tondo::debug::make_recording(dir).map_err(cannot)?;
    tondo::debug::forget_run(dir).map_err(cannot)?;
    tondo::debug::keep_program(&executable, dir).map_err(cannot)?;
    let program = dir.join("program");
    tondo::debug::keep_sources(&program, dir);
    let seed = match std::env::var("TONDO_RT_SCHEDULE") {
        Ok(seed) => {
            u64::from_str_radix(&seed, 16).map_err(|_| format!("TONDO_RT_SCHEDULE is not a seed in hex: {seed}"))?
        }
        Err(_) => {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
            now.as_nanos() as u64 ^ u64::from(std::process::id())
        }
    };
    let environment: serde_json::Map<String, serde_json::Value> =
        std::env::vars_os().map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into())).collect();
    let run = serde_json::json!({
        "source": path,
        "arguments": program_args.iter().map(|a| a.to_string_lossy()).collect::<Vec<_>>(),
        "environment": environment,
        "directory": std::env::current_dir().unwrap_or_default(),
        "seed": format!("{seed:x}"),
        "tondo": driver::VERSION,
    });
    tondo::debug::write_run(dir, &run).map_err(cannot)?;
    catch_endings();
    let mut child = std::process::Command::new(&program)
        .args(program_args)
        .env("TONDO_RT_RECORD", dir.join("calls"))
        .env("TONDO_RT_SCHEDULE", format!("{seed:x}"))
        .envs(last.map(|ms| ("TONDO_RT_RECORD_LAST", ms.to_string())))
        .envs(hold.as_ref().map(|(ms, _)| ("TONDO_RT_RECORD_HOLD", ms.to_string())))
        .spawn()
        .map_err(|e| format!("cannot start {}: {e}", program.display()))?;
    // Ctrl-C and Ctrl-\ are the program's to handle; the recording ends with
    // it, and with SIGTERM or SIGHUP of `tondo`, which reach the program too.
    // An error output whose reader has gone, as `head`, leaves the status and
    // the report as they are.
    for signal in [libc::SIGINT, libc::SIGQUIT, libc::SIGPIPE] {
        unsafe { libc::signal(signal, libc::SIG_IGN) };
    }
    pass_endings_on(&child);
    let others = children_busy();
    let status = child.wait().map_err(|e| e.to_string())?;
    let total = children_busy().saturating_sub(others);
    RUNNING.store(0, std::sync::atomic::Ordering::SeqCst);
    tondo::debug::keep_children(dir);
    use tondo::debug::Kept;
    let shown = dir.display();
    match last.map_or(Kept::Whole, |_| tondo::debug::end_held(dir, status.success())) {
        Kept::Copies => tell!(
            "tondo: the end of the run is held in {shown} for {}, on this machine: `tondo debug --replay {shown}` runs it again",
            hold.map_or("an hour".to_string(), |(_, text)| text)
        ),
        Kept::Whole => tell!("tondo: the run is recorded in {shown}: `tondo debug --replay {shown}` runs it again"),
        Kept::Nothing => tell!("tondo: the run went well, and nothing of its end is kept"),
    }
    // What it can tell lasts longer than the copies: on disk, for CI.
    // It replays all that was recorded, which is long for a run that took no
    // more copies of itself: that is left to whoever asks for it.
    if let (Some(last), false) = (last, status.success()) {
        let repeated = tondo::debug::to_repeat(dir, total);
        if repeated > std::time::Duration::from_millis(last.saturating_mul(2)).max(std::time::Duration::from_secs(10)) {
            tell!(
                "tondo: no report of the end of the run, as what is kept of it took {} s of processor, more than twice what --last says: `tondo debug --replay {shown}` runs it again",
                repeated.as_secs()
            );
        } else {
            match tondo::debug::write_report(dir) {
                Ok(report) => tell!("tondo: what the end of the run held is in {}", report.display()),
                Err(message) => tell!("tondo: no report of the end of the run: {message}"),
            }
        }
    }
    // A program a signal ended, as a shell says it.
    use std::os::unix::process::ExitStatusExt;
    let code = status.code().or_else(|| status.signal().map(|signal| 128 + signal)).unwrap_or(1);
    Ok(ExitCode::from(code.clamp(0, 255) as u8))
}

/// The processor time of the processes that this one started and waited for.
fn children_busy() -> std::time::Duration {
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_CHILDREN, &mut usage) };
    let time = |t: libc::timeval| std::time::Duration::new(t.tv_sec as u64, t.tv_usec as u32 * 1000);
    time(usage.ru_utime) + time(usage.ru_stime)
}

/// The program `tondo` runs and waits for, and the signal that asked
/// `tondo` to end, as a script, an editor's task or an agent sends one to
/// the pid it knows: the program ends with it, rather than run on alone.
static RUNNING: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
static ENDING: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

extern "C" fn pass_on(signal: libc::c_int) {
    ENDING.store(signal, std::sync::atomic::Ordering::SeqCst);
    let running = RUNNING.load(std::sync::atomic::Ordering::SeqCst);
    if running > 0 {
        unsafe { libc::kill(running, signal) };
    }
}

/// Handles SIGTERM and SIGHUP from now on, before the program starts: one
/// that came while it started reaches it too, rather than end `tondo` and
/// leave it running.
fn catch_endings() {
    for signal in [libc::SIGTERM, libc::SIGHUP] {
        unsafe { libc::signal(signal, pass_on as *const () as libc::sighandler_t) };
    }
}

/// SIGTERM and SIGHUP of `tondo` reach the program it runs, `child`, and
/// one that came before it was known reaches it now.
fn pass_endings_on(child: &std::process::Child) {
    RUNNING.store(child.id() as i32, std::sync::atomic::Ordering::SeqCst);
    let ending = ENDING.load(std::sync::atomic::Ordering::SeqCst);
    if ending != 0 {
        unsafe { libc::kill(child.id() as i32, ending) };
    }
}

/// `tondo run --watch` (toolchain 7.10): runs a live build of the program
/// and, when its files change, reloads it; it runs the program again when
/// it had ended or the change needs it, and goes on with the old code when
/// the files do not compile. A change that what passes kept out, as another
/// tool's patch, it brings again by itself, and one that the program ended before
/// it took runs it again. Ended by SIGTERM or SIGHUP, it ends the program first.
fn watch(path: &Path, program_args: &[OsString], options: &BuildOptions) -> Result<ExitCode, String> {
    // The program it runs again may end while a change is written to it.
    tondo::serving();
    let stamps = || -> Vec<(PathBuf, Option<std::time::SystemTime>)> {
        let inputs = driver::inputs(path).unwrap_or_default();
        inputs
            .into_iter()
            .map(|i| (i.path.clone(), std::fs::metadata(&i.path).and_then(|m| m.modified()).ok()))
            .collect()
    };
    let start = || -> Result<Option<std::process::Child>, String> {
        let Some(executable) = cached_executable(path, options)? else { return Ok(None) };
        let launcher = options.target.map(Target::launcher).transpose()?.flatten();
        let mut command = match &launcher {
            Some(launcher) => {
                let mut command = std::process::Command::new(launcher);
                command.arg(&executable);
                command
            }
            None => std::process::Command::new(&executable),
        };
        // A panic waits for a fix: this is what saves it.
        command.env("TONDO_LIVE_HOLD", "1");
        let child =
            command.args(program_args).spawn().map_err(|e| format!("cannot start {}: {e}", executable.display()))?;
        pass_endings_on(&child);
        Ok(Some(child))
    };
    catch_endings();
    // Read first: a change while it starts is a change.
    let mut seen = stamps();
    let mut child = start()?;
    // Whether the last change waits for what passes, which it said, or for the
    // program to run again.
    let mut waits = false;
    // Its socket closes a moment before it is seen to end.
    let ended = |running: &mut std::process::Child| {
        (0..50).any(|_| {
            let over = !matches!(running.try_wait(), Ok(None));
            if !over {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            over
        })
    };
    loop {
        std::thread::sleep(std::time::Duration::from_millis(200));
        // Asked to end: the program, which the signal reached, ends first,
        // even one that started as it came.
        let signal = ENDING.load(std::sync::atomic::Ordering::SeqCst);
        if signal != 0 {
            if let Some(mut running) = child.take() {
                unsafe { libc::kill(running.id() as i32, signal) };
                let _ = running.wait();
            }
            return Ok(ExitCode::from(128 + signal as u8));
        }
        if let Some(status) = child.as_mut().and_then(|c| c.try_wait().ok().flatten()) {
            let then = if waits { "running it again with what changed" } else { "a change to its files runs it again" };
            eprintln!("tondo: the program ended ({status}); {then}");
            // Its pid may be another process's now.
            RUNNING.store(0, std::sync::atomic::Ordering::SeqCst);
            child = None;
        }
        let now = stamps();
        if now != seen {
            seen = settled(now, &stamps);
        } else if !waits {
            continue;
        }
        let waited = std::mem::take(&mut waits);
        let Some(running) = child.as_mut() else {
            child = start()?;
            if options.tests {
                reached_tests(path);
            }
            continue;
        };
        match tondo::live::reload_named(&running.id().to_string()) {
            Ok(reloaded) => eprintln!("tondo: {}", reloaded.summary()),
            Err(tondo::live::Refused::Restart(message)) => {
                // Stopped before it says so, so that what comes next goes
                // to the program run again.
                RUNNING.store(0, std::sync::atomic::Ordering::SeqCst);
                let _ = running.kill();
                let _ = running.wait();
                eprintln!("tondo: not reloaded: {message}; running it again");
                child = start()?;
            }
            Err(tondo::live::Refused::Passes(message)) => {
                waits = true;
                if !waited {
                    let why = message.strip_suffix(tondo::live::AGAIN).unwrap_or(&message);
                    eprintln!("tondo: not reloaded yet: {why}");
                }
                continue;
            }
            Err(tondo::live::Refused::Gone(_)) if ended(running) => {
                waits = true;
                continue;
            }
            Err(refused) => eprintln!("tondo: {}", refused.message()),
        }
        if options.tests {
            reached_tests(path);
        }
    }
}

/// The tests that reach what changed since the last commit, while the
/// program goes on.
fn reached_tests(path: &Path) {
    let tondo = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("tondo"));
    let ran = std::process::Command::new(tondo).arg("test").arg(path).args(["--affected", "HEAD"]).output();
    match ran {
        Ok(ran) => {
            let said = String::from_utf8_lossy(&ran.stdout);
            let last = said.lines().rfind(|line| !line.trim().is_empty()).unwrap_or_default();
            eprintln!("tondo: tests: {last}");
            if !ran.status.success() {
                eprint!("{said}{}", String::from_utf8_lossy(&ran.stderr));
            }
        }
        Err(e) => eprintln!("tondo: cannot run the tests: {e}"),
    }
}

/// Compiles (or reuses a cached build of) `path` and executes it, under
/// emulation when it is for another machine.
fn run(path: &Path, program_args: &[OsString], options: &BuildOptions) -> Result<ExitCode, String> {
    let launcher = options.target.map(Target::launcher).transpose()?.flatten();
    let built = cached_executable(path, options)?;
    // Said before the program takes the process.
    if let Some(timings) = tondo::times::text() {
        eprint!("{timings}");
    }
    match built {
        Some(executable) => match launcher {
            Some(launcher) => exec(&launcher, &[&[executable.into_os_string()][..], program_args].concat()),
            None => exec(&executable, program_args),
        },
        None => Ok(ExitCode::FAILURE),
    }
}

/// The executable of `path` in the cache, built if it is not there; none
/// when the program does not compile, whose diagnostics are printed.
fn cached_executable(path: &Path, options: &BuildOptions) -> Result<Option<PathBuf>, String> {
    let BuildOptions { libraries, statically, debug, live, target, .. } = options;
    let identity = driver::compiler_identity();
    let linking = format!(
        "{}{}{}{}{}",
        if *statically { "static" } else { "" },
        if *debug { "debug" } else { "" },
        if *live { "live" } else { "" },
        target.map_or("", Target::name),
        driver::asked_cpu(),
    );
    let finding = tondo::times::part("cache");
    let mut parts = vec![identity.into_bytes(), libraries.join("\n").into_bytes(), linking.into_bytes()];
    // A live build is of the files where they are: its manifest says where
    // a reload reads them.
    if *live {
        parts.push(std::env::current_dir().map_err(|e| e.to_string())?.into_os_string().into_encoded_bytes());
    }
    for input in driver::inputs(path)? {
        parts.push(input.path.as_os_str().as_encoded_bytes().to_vec());
        parts.push(input.bytes().map_err(|e| format!("cannot read {}: {e}", input.path.display()))?);
    }
    let key = driver::fingerprint(&parts.iter().map(Vec::as_slice).collect::<Vec<_>>());
    let program = std::path::absolute(path).map_err(|e| e.to_string())?;
    let dir = driver::build_entry("run", &[program.as_os_str().as_encoded_bytes(), parts[2].as_slice()], &key);
    let executable = dir.join(program_name(path)?);
    drop(finding);
    if executable.exists() && !driver::asks_what_compiling_writes() {
        tondo::times::cached();
        say_again(&dir, options.shown == Shown::Json);
    } else {
        let _tidying = driver::Tidying::start();
        driver::set_debug(options.debug || options.live);
        let Some(analysis) = analyze(path, false, options.shown)? else {
            return Ok(None);
        };
        let object = object(&analysis, path, options)?;
        driver::make_entry(&dir)?;
        keep_said(&dir, shown_text(&analysis, Shown::Human), shown_text(&analysis, Shown::Json))?;
        let partial = dir.join(format!(".partial-{}", std::process::id()));
        let libraries = [analysis.libraries.clone(), libraries.to_vec()].concat();
        let linking = driver::Linking { strip: false, statically: *statically, target: *target, debug: *debug };
        driver::link(&object, &partial, &libraries, linking)?;
        std::fs::rename(&partial, &executable).map_err(|e| e.to_string())?;
    }
    #[cfg(unix)]
    if let Some(fd) = RUN_STARTS.lock().unwrap_or_else(|e| e.into_inner()).take() {
        unsafe { libc::close(fd) };
    }
    Ok(Some(executable))
}

#[cfg(unix)]
fn exec(executable: &Path, args: &[OsString]) -> Result<ExitCode, String> {
    use std::os::unix::process::CommandExt;
    // Nothing of this process ends by itself then.
    drop(driver::Temporaries);
    let error = std::process::Command::new(executable).args(args).exec();
    Err(format!("cannot execute {}: {error}", executable.display()))
}

#[cfg(not(unix))]
fn exec(executable: &Path, args: &[OsString]) -> Result<ExitCode, String> {
    let status = std::process::Command::new(executable).args(args).status().map_err(|e| e.to_string())?;
    Ok(ExitCode::from(status.code().unwrap_or(1) as u8))
}
