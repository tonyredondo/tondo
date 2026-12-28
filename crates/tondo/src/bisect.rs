//! `tondo test --bisect <good>` (testing 10.8): the first commit where a test
//! fails, or with `--bench` where a benchmark regressed from the good
//! commit's measures, in a worktree of its own, so that what is being edited
//! stays. The test comes from here: one written today, as `dump test` writes,
//! still says if an older commit fails. With `--bisect-with`, each commit
//! builds the `tondo` that measures it, as one looks for the change to the
//! compiler that made a benchmark slower.

use serde_json::{Value, json};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let ran = Command::new("git").args(args).current_dir(dir).output().map_err(|e| format!("cannot run git: {e}"))?;
    match ran.status.success() {
        true => Ok(String::from_utf8_lossy(&ran.stdout).trim().to_string()),
        false => Err(format!("git {}: {}", args.join(" "), String::from_utf8_lossy(&ran.stderr).trim())),
    }
}

/// How a commit went: the test passes there, fails, or cannot say, as a
/// commit that does not compile.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Verdict {
    Passes,
    Fails,
    Unknown,
}

/// The signal that asked `tondo` to end while it has a worktree.
static ENDING: AtomicI32 = AtomicI32::new(0);

/// The session of what runs in the worktree, which ends with `tondo`.
static RUNNING: AtomicI32 = AtomicI32::new(0);

extern "C" fn ending(signal: libc::c_int) {
    ENDING.store(signal, Ordering::SeqCst);
    end_running();
    // A second one ends it there and then.
    unsafe { libc::signal(signal, libc::SIG_DFL) };
}

/// Asks what runs in the worktree to end: `tondo test` ends its tests first.
fn end_running() {
    // Once: a second signal would end `tondo test` before its tests.
    let group = RUNNING.swap(0, Ordering::SeqCst);
    if group != 0 {
        unsafe { libc::kill(-group, libc::SIGTERM) };
    }
}

/// What a command of the worktree gives. A signal that ends `tondo` ends it,
/// with what it started, whoever the signal was sent to. In a session of its
/// own it has no terminal, so what asks there, as `ssh` for a password, fails:
/// in a group of this one it would stop for good.
fn run(command: &mut Command) -> Result<Output, String> {
    let session = || match unsafe { libc::setsid() } {
        -1 => Err(std::io::Error::last_os_error()),
        _ => Ok(()),
    };
    let command = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    unsafe { command.pre_exec(session) };
    let child = command.spawn().map_err(|e| e.to_string())?;
    RUNNING.store(child.id() as i32, Ordering::SeqCst);
    // One that came before there was a group to end.
    if ENDING.load(Ordering::SeqCst) != 0 {
        end_running();
    }
    let ran = child.wait_with_output();
    RUNNING.store(0, Ordering::SeqCst);
    match ENDING.load(Ordering::SeqCst) {
        0 => ran.map_err(|e| e.to_string()),
        _ => Err("a signal ended it".into()),
    }
}

/// A worktree that goes away with its value.
pub(crate) struct Worktree {
    repository: PathBuf,
    pub(crate) dir: PathBuf,
}

impl Worktree {
    /// The project at `root` as it was at `rev`: its worktree, and where
    /// the project is in it.
    pub(crate) fn at(root: &Path, rev: &str) -> Result<(Worktree, PathBuf), String> {
        let root = if root.is_dir() { root } else { root.parent().unwrap_or(Path::new(".")) };
        let top = PathBuf::from(git(root, &["rev-parse", "--show-toplevel"])?);
        let root = root.canonicalize().map_err(|e| e.to_string())?;
        let inside = root.strip_prefix(&top).unwrap_or(Path::new("")).to_path_buf();
        let dir = crate::driver::temporary("worktree");
        let shown = dir.to_string_lossy().into_owned();
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            // One that whoever started `tondo` ignores stays so, as SIGHUP
            // under `nohup`.
            unsafe {
                if libc::signal(signal, ending as *const () as libc::sighandler_t) == libc::SIG_IGN {
                    libc::signal(signal, libc::SIG_IGN);
                }
            }
        }
        // Git ends by a signal too, and what it left goes with this.
        let worktree = Worktree { repository: top, dir };
        git(&worktree.repository, &["worktree", "add", "--quiet", "--detach", &shown, rev])?;
        let project = worktree.dir.join(&inside);
        Ok((worktree, project))
    }

    /// Whether a signal asked `tondo` to end, as it does once the worktree
    /// has gone: whoever works in it stops.
    pub(crate) fn asked_to_end(&self) -> bool {
        ENDING.load(Ordering::SeqCst) != 0
    }
}

impl Drop for Worktree {
    fn drop(&mut self) {
        let dir = self.dir.to_string_lossy().into_owned();
        let _ = git(&self.repository, &["worktree", "remove", "--force", &dir]);
        if self.asked_to_end() {
            drop(crate::driver::Temporaries);
            let signal = ENDING.load(Ordering::SeqCst);
            unsafe {
                libc::signal(signal, libc::SIG_DFL);
                libc::raise(signal);
            }
        }
    }
}

/// The test files of the project here, to bring into each commit.
fn test_files(root: &Path) -> Result<Vec<PathBuf>, String> {
    let listed = git(root, &["ls-files", "--full-name", "--cached", "--others", "--exclude-standard"])?;
    Ok(listed.lines().filter(|file| file.ends_with("_test.to")).map(PathBuf::from).collect())
}

/// What `--bisect` looks for with `--bench`: the arguments that measure the
/// benchmarks against a baseline, as `--max-regression 5 --regression-by
/// instructions`, and where the good commit's measures are kept.
pub struct Benching {
    pub arguments: Vec<String>,
    pub baseline: PathBuf,
}

/// The `tondo` that runs the tests of the commit in `tree`: this one, or
/// the one `with` builds there and names on its last line; none when it
/// cannot.
fn tondo_for(tree: &Path, with: Option<&str>) -> Result<Option<PathBuf>, String> {
    let Some(with) = with else { return std::env::current_exe().map(Some).map_err(|e| e.to_string()) };
    let built = run(Command::new("sh").arg("-c").arg(with).current_dir(tree))?;
    let said = String::from_utf8_lossy(&built.stdout);
    let named = said.lines().rev().find(|line| !line.trim().is_empty()).map(|line| tree.join(line.trim()));
    Ok(named.filter(|path| built.status.success() && path.is_file()))
}

fn verdict(
    tree: &Path,
    project: &Path,
    selection: &[String],
    tests: &[(PathBuf, Vec<u8>)],
    benching: Option<(&Benching, bool)>,
    with: Option<&str>,
) -> Result<Verdict, String> {
    for (file, text) in tests {
        let path = tree.join(file);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(path, text).map_err(|e| e.to_string())?;
    }
    let Some(tondo) = tondo_for(tree, with)? else { return Ok(Verdict::Unknown) };
    let mut command = Command::new(tondo);
    command.arg("test").args(selection).arg("--json").current_dir(project);
    // The good commit keeps what it measured; each other compares with it.
    match benching {
        Some((benching, true)) => {
            command.arg("--bench").arg("--save-baseline").arg(&benching.baseline);
        }
        Some((benching, false)) => {
            command.arg("--bench").arg("--baseline").arg(&benching.baseline).args(&benching.arguments);
        }
        None => {}
    }
    let ran = run(&mut command)?;
    let report: Value = serde_json::from_slice(&ran.stdout).unwrap_or(Value::Null);
    let ran_any = report["summary"]["executed"].as_u64().unwrap_or(0) > 0;
    if benching.is_some() {
        let benchmarks = report["tests"].as_array().into_iter().flatten().flat_map(|test| {
            test["attempts"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|a| a["benchmarks"].as_array().into_iter().flatten())
        });
        let (mut measured, mut regressed) = (false, false);
        for benchmark in benchmarks {
            measured = true;
            regressed |= !benchmark["baseline"]["regressed"].is_null();
        }
        return Ok(match (report["compiled"] == true && measured, regressed) {
            (false, _) => Verdict::Unknown,
            (true, true) => Verdict::Fails,
            (true, false) => Verdict::Passes,
        });
    }
    Ok(match (report["compiled"] == true && ran_any, ran.status.success()) {
        (false, _) => Verdict::Unknown,
        (true, true) => Verdict::Passes,
        (true, false) => Verdict::Fails,
    })
}

/// The first commit after `good` where the tests of `selection` fail, or
/// with `benching` where their benchmarks regressed from `good`'s; each
/// measured by the `tondo` that `with` builds in it, when given.
pub fn bisect(
    root: &Path,
    good: &str,
    selection: &[String],
    benching: Option<&Benching>,
    with: Option<&str>,
    json: bool,
) -> Result<(), String> {
    let root = if root.is_dir() { root } else { root.parent().unwrap_or(Path::new(".")) };
    let listed = git(root, &["rev-list", "--first-parent", "--reverse", &format!("{good}..HEAD")])?;
    let commits: Vec<&str> = listed.lines().collect();
    if commits.is_empty() {
        return Err(format!("there are no commits after {good}"));
    }
    let (worktree, project) = Worktree::at(root, commits[commits.len() - 1])?;
    let tests: Vec<(PathBuf, Vec<u8>)> = test_files(root)?
        .into_iter()
        .filter_map(|file| Some((file.clone(), std::fs::read(worktree.repository.join(&file)).ok()?)))
        .collect();
    let at = |commit: &str, measuring: bool| -> Result<Verdict, String> {
        git(&worktree.dir, &["checkout", "--quiet", "--force", commit])?;
        // What the build of `with` leaves, as `target/`, stays for the next.
        git(&worktree.dir, &["clean", "--quiet", "-fd"])?;
        let benching = benching.map(|benching| (benching, measuring));
        let verdict = verdict(&worktree.dir, &project, selection, &tests, benching, with)?;
        if !json {
            eprintln!("tondo: {} {verdict:?}", &commit[..commit.len().min(10)]);
        }
        Ok(verdict)
    };
    // The good commit's measures come first, which the others compare with.
    if benching.is_some() && at(good, true)? != Verdict::Passes {
        return Err(format!("the benchmarks do not run at {good}: give a commit where they do"));
    }
    if at(commits[commits.len() - 1], false)? != Verdict::Fails {
        let what = if benching.is_some() { "regress" } else { "fail" };
        return Err(format!("it does not {what} at the last commit: there is nothing to look for"));
    }
    if benching.is_none() && at(good, false)? == Verdict::Fails {
        return Err(format!("it fails at {good} too: give a commit where it passes"));
    }
    // The first that fails is in `low..=high`; a commit that cannot say
    // gives way to the next one that can.
    let (mut low, mut high) = (0, commits.len() - 1);
    while low < high {
        let middle = (low + high) / 2;
        let mut probe = middle;
        let mut found = Verdict::Unknown;
        while probe < high {
            found = at(commits[probe], false)?;
            if found != Verdict::Unknown {
                break;
            }
            probe += 1;
        }
        match found {
            Verdict::Fails => high = probe,
            Verdict::Passes => low = probe + 1,
            // None between here and what fails can say.
            Verdict::Unknown => high = middle.max(low),
        }
        if found == Verdict::Unknown {
            break;
        }
    }
    let first = commits[high];
    let title = git(&worktree.repository, &["log", "-1", "--format=%s", first])?;
    let what = if benching.is_some() { "regresses" } else { "fails" };
    match json {
        true => crate::cli::print_json("test-bisect", true, json!({ "commit": first, "title": title })),
        false => println!("first {what} at {first}: {title}"),
    }
    Ok(())
}
