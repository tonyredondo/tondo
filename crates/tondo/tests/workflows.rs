//! What runs in the workflows, and what it is given. Another repository's
//! action runs by its commit: a tag is its owner's to move, and whoever
//! takes their account has it name other code, which then runs in our jobs.
//! The version stands beside the commit in a comment, for whoever updates
//! it. The keys that sign `tondo` go to the signing alone, not to a build,
//! which runs the code of every dependency, and the token of every job reads
//! the tree and no more. And which jobs a push to main leaves out, and the
//! caches it writes for them.

mod common;

use std::path::{Path, PathBuf};

/// The files of a directory and those below it that say what a job runs.
fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        match path.is_dir() {
            true => files(&path, out),
            false if path.extension().is_some_and(|extension| extension == "yml" || extension == "yaml") => {
                out.push(path)
            }
            false => {}
        }
    }
}

/// What a line gives to `uses`, with the comment after it: in a step or a
/// job, whether the key or the value has quotes, and in a mapping written on
/// one line.
fn used(line: &str) -> Option<&str> {
    let line = line.trim_start();
    if line.starts_with('#') {
        return None;
    }
    line.match_indices("uses").find_map(|(at, key)| {
        let starts = !line[..at].ends_with(|before: char| before.is_alphanumeric() || "-_./".contains(before));
        let after = line[at + key.len()..].trim_start_matches(['"', '\'']).trim_start();
        after.strip_prefix(':').filter(|_| starts).map(str::trim)
    })
}

/// Whether it is an action of this repository, whose file this test reads
/// too, or one at a commit with its version beside it. Any other way of
/// writing it is refused, one that YAML takes too.
fn holds(used: &str) -> bool {
    if used.starts_with("./.github/") {
        return true;
    }
    let Some((action, comment)) = used.split_once(" # v") else { return false };
    let Some((name, commit)) = action.trim_end().split_once('@') else { return false };
    let version: Vec<&str> = comment.split('.').collect();
    name.contains('/')
        && !name.contains([':', '"', '\'', ' '])
        && commit.len() == 40
        && commit.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        && version.len() == 3
        && version.iter().all(|part| part.parse::<u32>().is_ok())
}

#[test]
fn the_workflows_run_actions_by_their_commit() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut read = Vec::new();
    files(&root.join(".github"), &mut read);
    let (mut pinned, mut found) = (0, Vec::new());
    for path in read {
        for (number, line) in std::fs::read_to_string(&path).unwrap().lines().enumerate() {
            match used(line) {
                Some(action) if holds(action) => pinned += usize::from(!action.starts_with("./")),
                Some(action) => {
                    let shown = path.strip_prefix(&root).unwrap_or(&path).display().to_string();
                    found.push(format!("{shown}:{}: {action}", number + 1));
                }
                None => {}
            }
        }
    }
    assert!(
        found.is_empty(),
        "these run what is not held to a commit: {found:#?}\nwrite `uses: <owner>/<repository>@<commit> # <version>`, \
         as `actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4.4.0`, with the 40 digits that `gh api \
         repos/<owner>/<repository>/commits/<version> --jq .sha` gives for the version's tag; an action of this \
         repository is in .github, as `./.github/actions/runtime`"
    );
    assert!(pinned > 0, "no workflow runs another repository's action: does this test still read them?");
}

/// What the test above takes for a use of an action, and what it refuses.
#[test]
fn only_a_commit_with_its_version_holds_an_action() {
    let commit = "11d5960a326750d5838078e36cf38b85af677262";
    for line in [
        format!("      - uses: actions/checkout@{commit} # v4.4.0"),
        format!("        uses: actions/cache/restore@{commit} # v4.3.0"),
        "      - uses: ./.github/actions/runtime".into(),
    ] {
        assert!(used(&line).is_some_and(holds), "{line}");
    }
    for line in [
        "      - uses: actions/checkout@v4".into(),
        "      - uses: actions/checkout@main # v4.4.0".into(),
        "      - uses: actions/checkout".into(),
        "      - \"uses\": \"actions/checkout@v4\"".into(),
        "      - { name: The tree, uses: actions/checkout@v4 }".into(),
        "      - uses:".into(),
        "    uses: another/repository/.github/workflows/build.yml@main".into(),
        "      - uses: docker://alpine:3".into(),
        "      - uses: ./dist/action".into(),
        format!("      - uses: actions/checkout@{commit}"),
        format!("      - uses: actions/checkout@{commit} # v4"),
        format!("      - uses: actions/checkout@{} # v4.4.0", &commit[..7]),
    ] {
        assert!(used(&line).is_some_and(|action| !holds(action)), "{line}");
    }
    for line in ["      # - uses: actions/checkout@v4", "      # What uses: this", "        run: tondo-uses: 1"] {
        assert_eq!(used(line), None, "{line}");
    }
}

/// The one step that is given secrets, by what it runs, and when it does.
const SIGNS: &str = "run: sh dist/sign-macos.sh dist/tondo-${{ matrix.target }}/bin/tondo";
const SIGNS_IF: &str = "if: github.event_name == 'push' && runner.os == 'macOS'";

/// How far a line is from the margin, or `None` for a blank or a comment.
fn depth(line: &str) -> Option<usize> {
    let text = line.trim_start();
    (!text.is_empty() && !text.starts_with('#')).then(|| line.len() - text.len())
}

/// The lines that hold a secret, outside a step that may: the one that
/// runs `SIGNS` alone, on a push. A step is a list's item, `- `, with the
/// lines further in below it.
fn leaked(text: &str) -> Vec<usize> {
    let lines: Vec<&str> = text.lines().collect();
    let mut found = Vec::new();
    for (number, line) in lines.iter().enumerate() {
        let code = line.split(" #").next().unwrap();
        if !code.to_lowercase().contains("secrets") || depth(line).is_none() {
            continue;
        }
        let mut inside = depth(line).unwrap();
        let start = lines[..=number].iter().rposition(|above| match depth(above) {
            Some(at) if at < inside || above.trim_start().starts_with("- ") && at <= inside => {
                inside = at;
                above.trim_start().starts_with("- ")
            }
            _ => false,
        });
        let step: Vec<&str> = start.map_or(Vec::new(), |start| {
            let below = lines[start + 1..].iter().take_while(|below| depth(below).is_none_or(|at| at > inside));
            std::iter::once(&lines[start]).chain(below).map(|line| line.trim_start().trim_start_matches("- ")).collect()
        });
        if !(step.contains(&SIGNS) && step.contains(&SIGNS_IF)) {
            found.push(number + 1);
        }
    }
    found
}

/// Whether a workflow says, for all of its jobs, that their token reads and
/// no more: a block `permissions:` at the margin whose every line is `read`
/// or `none`.
fn only_reads(text: &str) -> bool {
    let mut lines = text.lines().skip_while(|line| *line != "permissions:").skip(1);
    let granted: Vec<&str> = lines
        .by_ref()
        .take_while(|line| depth(line) != Some(0))
        .filter(|line| depth(line).is_some())
        .map(|line| line.split(" #").next().unwrap().trim())
        .collect();
    !granted.is_empty() && granted.iter().all(|line| line.ends_with(": read") || line.ends_with(": none"))
}

#[test]
fn only_the_signing_has_secrets_and_a_token_only_reads() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut read = Vec::new();
    files(&root.join(".github"), &mut read);
    let (mut signs, mut wrong) = (0, Vec::new());
    for path in read {
        let text = std::fs::read_to_string(&path).unwrap();
        let shown = path.strip_prefix(&root).unwrap_or(&path).display().to_string();
        signs += text.lines().filter(|line| line.trim_start().trim_start_matches("- ") == SIGNS).count();
        for line in leaked(&text) {
            wrong.push(format!(
                "{shown}:{line}: a secret is for the step that signs alone: a step that builds or tests runs the \
                 code of every dependency, which would have it too. Give it to a step of its own that runs `{SIGNS}` \
                 with `{SIGNS_IF}`, or, for another use, propose that step to the maintainer and name it here"
            ));
        }
        if path.parent().is_some_and(|dir| dir.ends_with("workflows")) && !only_reads(&text) {
            wrong.push(format!(
                "{shown}: write `permissions:` with `contents: read` below it before `jobs:`, as without it the token \
                 of each job has what the repository's settings give; a job that needs more has `permissions:` of its \
                 own, with why"
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    assert_eq!(signs, 1, "the package's job signs in one step");
}

/// What the test above takes for a secret given to the signing alone, and
/// for a token that only reads.
#[test]
fn a_secret_elsewhere_and_a_token_that_writes_are_refused() {
    let step = |run: &str, when: &str| {
        format!(
            "permissions:\n  contents: read\n\njobs:\n  package:\n    steps:\n      - run: cargo build\n      - {when}\n        \
             {run}\n        env:\n          KEY: ${{{{ secrets.KEY }}}}\n      - run: cargo test\n"
        )
    };
    let signs = step(SIGNS, SIGNS_IF);
    assert!(leaked(&signs).is_empty() && only_reads(&signs), "{signs}");
    for (text, line) in [
        (step("run: dist/package.sh x build", SIGNS_IF), 11),
        (step(&format!("{SIGNS} && cargo build"), SIGNS_IF), 11),
        (step(SIGNS, "if: always()"), 11),
        (signs.replace("      - run: cargo test", "      - run: cargo test ${{ secrets.KEY }}"), 12),
        (
            signs.replace(
                "      - run: cargo build",
                "      - run: x\n        with: { token: \"${{ secrets['K'] }}\" }",
            ),
            8,
        ),
        (signs.replace("    steps:", "    env: { ALL: \"${{ toJSON(secrets) }}\" }\n    steps:"), 6),
        (signs.replace("    steps:", "    secrets: inherit\n    steps:"), 6),
        (format!("env:\n  KEY: ${{{{ secrets.KEY }}}}\n{signs}"), 2),
    ] {
        assert_eq!(leaked(&text), [line], "{text}");
    }
    for (from, to) in [
        ("permissions:\n  contents: read\n", ""),
        ("permissions:\n  contents: read\n", "permissions: write-all\n"),
        ("permissions:\n  contents: read\n", "permissions:\n"),
        ("contents: read", "contents: write"),
        ("contents: read", "contents: read\n  packages: write # to publish"),
    ] {
        assert!(!only_reads(&signs.replace(from, to)), "{to}");
    }
}

/// The functions of a source that call `callee`, but itself, by the lines
/// at which one starts, in order.
fn callers(source: &str, callee: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let mut within = "";
    for line in source.lines().filter(|line| !line.trim_start().starts_with("//")) {
        if let Some(signature) = line.strip_prefix("fn ") {
            within = signature.split(['(', '<']).next().unwrap();
        }
        if within != callee && line.contains(&format!("{callee}(")) && found.last().is_none_or(|last| last != within) {
            found.push(within.to_string());
        }
    }
    found
}

/// `tests.sh` runs the cases' binary as two processes, each with half of
/// the cases, and the second runs only the tests that share out what they
/// run. One that did and was not of its list would run its first half alone,
/// and nothing would say that the other never ran.
#[test]
fn the_second_half_of_the_cases_runs_every_test_that_shares() {
    let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut shares = callers(&std::fs::read_to_string(tests.join("cases.rs")).unwrap(), "run_all");
    let script = tests.join("../../../.github/scripts/tests.sh");
    let script = std::fs::read_to_string(script).unwrap();
    let list = script.lines().find_map(|line| line.strip_prefix("shared=\"")?.strip_suffix('"')).unwrap();
    let mut listed: Vec<&str> = list.split(' ').collect();
    shares.sort();
    listed.sort();
    assert_eq!(
        shares, listed,
        "the tests of cases.rs that call `run_all`, and the list `shared` of .github/scripts/tests.sh, which names them"
    );
}

/// The rows of a job's matrix, written `- { key: value, ... }`: each with
/// what it says.
fn rows<'a>(lines: &[&'a str]) -> Vec<Vec<(&'a str, &'a str)>> {
    let row = |line: &&'a str| line.trim().strip_prefix("- {")?.strip_suffix('}');
    lines
        .iter()
        .filter_map(row)
        .map(|row| row.split(',').filter_map(|pair| pair.trim().split_once(": ")).collect())
        .collect()
}

/// What each target of `rows` does not run whole, or runs twice: a word of
/// `run` is one row's, but `workspace`, which rows may share out whose
/// `part` are 1/n to n/n.
fn not_whole(rows: &[Vec<(&str, &str)>]) -> Vec<String> {
    let mut shares: std::collections::BTreeMap<(&str, &str), Vec<&str>> = Default::default();
    for row in rows {
        let get = |key: &str| row.iter().find(|pair| pair.0 == key).map(|pair| pair.1);
        let target = get("target").expect("a target");
        for word in get("run").expect("what it runs").split(' ') {
            let part = get("part").filter(|_| word == "workspace");
            shares.entry((target, word)).or_default().push(part.unwrap_or("1/1"));
        }
    }
    let mut wrong = Vec::new();
    for ((target, word), mut given) in shares {
        given.sort();
        let whole: Vec<String> = (1..=given.len()).map(|k| format!("{k}/{}", given.len())).collect();
        if given != whole {
            wrong.push(format!("{target} runs of `{word}` the shares {given:?}, not {whole:?}"));
        }
    }
    wrong
}

/// Jobs that share a platform's tests leave none out and run none twice.
#[test]
fn the_jobs_that_share_the_tests_run_all_of_them_once() {
    let workflow = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows/ci.yml");
    let workflow = std::fs::read_to_string(workflow).unwrap();
    for (job, lines) in jobs(&workflow).into_iter().filter(|(job, _)| matches!(*job, "test" | "musl")) {
        let rows = rows(&lines);
        assert_eq!(not_whole(&rows), Vec::<String>::new(), "the matrix of `{job}`");
        let targets: std::collections::BTreeSet<&str> =
            rows.iter().flatten().filter(|pair| pair.0 == "target").map(|pair| pair.1).collect();
        let tested = rows.iter().filter(|row| row.iter().any(|(key, run)| *key == "run" && run.contains("workspace")));
        let tested: std::collections::BTreeSet<&str> =
            tested.flatten().filter(|pair| pair.0 == "target").map(|pair| pair.1).collect();
        assert!(
            !targets.is_empty() && tested == targets,
            "`{job}`: the workspace's tests run on {tested:?} of {targets:?}"
        );
        // Nor does a way of running them go with its row: both architectures
        // of a Linux have the same. The Nightly runs what the Mac of Intel
        // leaves out.
        let mut ways: std::collections::BTreeMap<&str, std::collections::BTreeSet<&str>> = Default::default();
        for row in &rows {
            let get = |key: &str| row.iter().find(|pair| pair.0 == key).unwrap().1;
            ways.entry(get("target")).or_default().extend(get("run").split(' '));
        }
        for (target, run) in &ways {
            let (_, system) = target.split_once('-').unwrap();
            for (other, theirs) in ways.iter().filter(|(other, _)| system != "macos" && other.ends_with(system)) {
                assert_eq!(run, theirs, "`{job}`: what {target} runs, and {other}");
            }
        }
    }
    let given = "run: .github/scripts/tests.sh 2 ${{ matrix.part }}";
    assert!(workflow.lines().any(|line| line.trim() == given), "the job gives tests.sh its part: write `{given}`");
}

/// What the test above takes for a whole, and what it refuses.
#[test]
fn shares_that_leave_a_gap_or_overlap_are_refused() {
    let wrong = |matrix: &str| not_whole(&rows(&matrix.lines().collect::<Vec<_>>())).len();
    let intel =
        "- { os: x, target: intel, run: workspace, part: 1/2 }\n- { os: x, target: intel, run: workspace, part: 2/2 }";
    assert_eq!(rows(&[intel.lines().next().unwrap()])[0][3], ("part", "1/2"));
    assert_eq!(wrong(intel), 0);
    assert_eq!(wrong("- { target: arm, run: workspace }\n- { target: arm, run: debug live }"), 0);
    assert_eq!(wrong(&intel.replace("2/2", "1/2")), 1, "one part twice");
    assert_eq!(wrong(intel.lines().next().unwrap()), 1, "one part alone");
    assert_eq!(wrong(&intel.replace(", part: 2/2", "")), 1, "a part beside the whole");
    assert_eq!(wrong("- { target: arm, run: debug }\n- { target: arm, run: debug live }"), 1, "the same builds twice");
}

/// `tests.sh` in two parts runs what it runs whole: every binary, the ones it
/// does not name too, each half of the cases and the documentation's
/// examples, all of them once.
#[test]
fn the_parts_of_the_tests_are_the_whole() {
    // Where the tests run in a container it may be missing; CI's have it.
    if !common::command("jq").arg("--version").output().is_ok_and(|output| output.status.success()) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("parts");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("crate")).unwrap();
    let binaries =
        ["cases-0a", "testing-1b", "observe-2c", "examples-3d", "simd-4e", "tondo-5f", "simd_later-6a", "a_new_one-7b"];
    let mut built = String::new();
    for name in binaries {
        let path = dir.join(name);
        common::script(&path, "#!/bin/sh\necho \"${0##*/} ${TONDO_CASES_SHARD:-} $*\" >> \"$RAN\"\n");
        built.push_str(&format!(
            "{{\"profile\":{{\"test\":true}},\"manifest_path\":\"{}\",\"executable\":\"{}\"}}\n",
            dir.join("crate/Cargo.toml").display(),
            path.display()
        ));
    }
    std::fs::write(dir.join("built"), built).unwrap();
    common::script(
        &dir.join("cargo"),
        "#!/bin/sh\ncase \"$*\" in *--doc*) echo documentation >> \"$RAN\" ;; *) cat \"${0%/*}/built\" ;; esac\n",
    );
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/scripts/tests.sh");
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
    let run = |part: &str| {
        let ran = dir.join("ran");
        std::fs::write(&ran, "").unwrap();
        let output = common::command("sh")
            .arg(&script)
            .args(["8", part])
            .env("PATH", &path)
            .env("RAN", &ran)
            .env_remove("TONDO_CASES_SHARD")
            .output()
            .unwrap();
        let mut ran: Vec<String> = std::fs::read_to_string(&ran).unwrap().lines().map(str::to_string).collect();
        ran.sort();
        (output.status.success(), ran)
    };
    let (passed, whole) = run("");
    // The cases are two processes, and the documentation a run of cargo.
    assert!(passed && whole.len() == binaries.len() + 2, "{whole:?}");
    let ((first, mut parts), (second, rest)) = (run("1/2"), run("2/2"));
    assert!(first && second && !parts.is_empty() && !rest.is_empty(), "{parts:?} {rest:?}");
    parts.extend(rest);
    parts.sort();
    assert_eq!(parts, whole);
    assert_eq!(run("3/2"), (false, Vec::new()), "a part that is none runs nothing, and says so");
}

/// A binary that hangs fails with its log and where its processes stand, on
/// each system CI has, and holds up no other.
#[test]
fn a_binary_that_hangs_says_where_it_stands() {
    // Under qemu glibc says that a program that is not there started, which then
    // ends with 127. BusyBox's `setsid`, which serves, does not know `--version`.
    let has = |tool: &str| {
        common::command(tool).arg("--version").output().is_ok_and(|output| output.status.code() != Some(127))
    };
    if !has("jq") || (cfg!(target_os = "linux") && !has("setsid")) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("hangs");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("crate")).unwrap();
    // One of its processes takes seven seconds to say where it is, as a Tondo
    // program may: the script gave it five.
    let late = match has("perl") {
        true => "perl -e '$| = 1; $SIG{QUIT} = sub { sleep 7; print \"told late\\n\"; exit }; sleep 1 while 1' &\n",
        false => "echo told late\n",
    };
    let stands = format!("#!/bin/sh\necho before\nsleep 86400 &\n{late}wait\n");
    common::script(&dir.join("stands-0a"), &stands);
    common::script(&dir.join("ends-1b"), "#!/bin/sh\necho ended\n");
    // One that hangs in a wait for a program, which QUIT ends: it goes on, to a
    // good end, and was given as passed.
    let waited = "perl -e '$SIG{QUIT} = sub { sleep 2; exit }; sleep 1 while 1' &\n";
    common::script(&dir.join("waits-2c"), &format!("#!/bin/sh\n{waited}wait\necho went on\n"));
    let mut built = String::new();
    for name in ["stands-0a", "ends-1b", "waits-2c"].into_iter().filter(|&name| name != "waits-2c" || has("perl")) {
        built.push_str(&format!(
            "{{\"profile\":{{\"test\":true}},\"manifest_path\":\"{}\",\"executable\":\"{}\"}}\n",
            dir.join("crate/Cargo.toml").display(),
            dir.join(name).display()
        ));
    }
    std::fs::write(dir.join("built"), built).unwrap();
    common::script(&dir.join("cargo"), "#!/bin/sh\ncase \"$*\" in *--doc*) ;; *) cat \"${0%/*}/built\" ;; esac\n");
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/scripts/tests.sh");
    let output = common::command("sh")
        .arg(&script)
        .arg("1")
        .env("PATH", format!("{}:{}", dir.display(), std::env::var("PATH").unwrap()))
        .env("TESTS_CAP", "2")
        .env_remove("TONDO_CASES_SHARD")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&output.stdout);
    assert!(!output.status.success(), "{said}");
    let told =
        ["before", "watchdog: stands-0a", "sleep 86400", "told late\n", "failed: stands-0a (137)", "ends-1b: exit 0"];
    let went_on = ["went on\n", "failed: waits-2c (137)"].into_iter().filter(|_| has("perl"));
    for told in told.into_iter().chain(went_on) {
        assert!(said.contains(told), "{told}: {said}");
    }
    // Where each stands: a thread's wait on Linux, its stack on macOS.
    let stands = if cfg!(target_os = "macos") { "Call graph" } else { "waits in" };
    assert!(said.contains(stands), "{said}");
}

#[test]
fn a_function_calls_what_its_lines_name() {
    let source = "fn all(paths: u8) {\n}\n\n#[test]\nfn one() {\n    all(1);\n    all(2);\n}\n\n\
                  fn two() {\n    // all(1)\n}\n\nfn three() {\n    if x { all(3) }\n}\n";
    assert_eq!(callers(source, "all"), ["one", "three"]);
}

/// The jobs of a workflow, each with its lines.
fn jobs(text: &str) -> Vec<(&str, Vec<&str>)> {
    let mut found: Vec<(&str, Vec<&str>)> = Vec::new();
    for line in text.lines().skip_while(|line| *line != "jobs:").skip(1) {
        match (depth(line), line.trim().strip_suffix(':')) {
            (Some(2), Some(job)) => found.push((job, Vec::new())),
            (Some(_), _) => found.last_mut().unwrap().1.push(line),
            (None, _) => {}
        }
    }
    found
}

/// Artifacts that an installer accepts come only from this repository's
/// pushes to main. Pull requests keep differently named artifacts for CI,
/// and every installable payload carries its source commit and digest.
#[test]
fn installable_artifacts_are_only_from_canonical_pushes() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let workflow = std::fs::read_to_string(root.join(".github/workflows/ci.yml")).unwrap();
    let jobs = jobs(&workflow);
    let trusted = "github.event_name == 'push' && github.repository == 'tonyredondo/tondo' \
                   && github.ref == 'refs/heads/main'";
    for (job, untrusted) in [
        ("package", "untrusted-tondo-{0}"),
        ("package-musl", "untrusted-tondo-{0}"),
        ("vscode", "untrusted-tondo-vscode"),
    ] {
        let lines = &jobs.iter().find(|(name, _)| *name == job).unwrap().1;
        let artifact = lines.iter().find(|line| line.contains(untrusted)).unwrap();
        assert!(artifact.contains(trusted), "`{job}`: {artifact}");
        assert!(lines.iter().any(|line| line.trim().ends_with(".commit")), "`{job}` records its source commit");
        assert!(lines.iter().any(|line| line.trim().ends_with(".sha256")), "`{job}` records its digest");
    }
    let floor = &jobs.iter().find(|(name, _)| *name == "floor").unwrap().1;
    let pattern = floor.iter().find(|line| line.contains("untrusted-tondo-{0}-linux-*")).unwrap();
    assert!(pattern.contains(trusted), "`floor`: {pattern}");

    let installer = std::fs::read_to_string(root.join("dist/install.sh")).unwrap();
    for required in [
        "-f branch=main -f event=push -f status=success",
        ".head_repository.full_name == \"tonyredondo/tondo\"",
        ".status == \"completed\"",
        ".conclusion == \"success\"",
        "[ \"$recorded\" != \"$commit\" ]",
        "[ \"$actual\" = \"$expected\" ]",
    ] {
        assert!(installer.contains(required), "dist/install.sh keeps `{required}`");
    }
}

/// Run the download branch without Cargo, the network or a real install.
/// The fake gh applies the installer's actual filter to a page of runs.
/// Nothing may reach tar until both the selected commit and the digest agree.
#[test]
fn the_installer_checks_the_run_and_pack_before_unpacking() {
    // The small containers lack jq. The workflow runners have it.
    if !common::command("jq").arg("--version").output().is_ok_and(|o| o.status.success()) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("installer-run");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = std::env::var_os("PATH").unwrap();
    for tool in ["dirname", "mktemp", "rm", "cat", "jq", "sha256sum", "shasum"] {
        if let Some(file) = std::env::split_paths(&path).map(|p| p.join(tool)).find(|p| p.is_file()) {
            std::os::unix::fs::symlink(file, dir.join(tool)).unwrap();
        }
    }
    common::script(&dir.join("uname"), "#!/bin/sh\ncase $1 in -s) echo Darwin;; -m) echo arm64;; esac\n");
    common::script(&dir.join("tar"), "#!/bin/sh\necho unpack >> \"$HOME/log\"\nexit 42\n");
    common::script(
        &dir.join("gh"),
        r#"#!/bin/sh
set -eu
case "$1" in
    api)
        while [ "$1" != --jq ]; do shift; done
        jq -r "$2" "$HOME/runs" ;;
    run)
        echo "$2 $3 $4 $5 $6 $7" >> "$HOME/log"
        pack="$9/tondo-aarch64-macos.tar.gz"
        printf '%s' "$PAYLOAD" > "$pack"
        echo "$COMMIT" > "$pack.commit"
        echo e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 > "$pack.sha256" ;;
    *) exit 1 ;;
esac
"#,
    );
    let commit = "0123456789abcdef0123456789abcdef01234567";
    let good = serde_json::json!({"event":"push", "head_branch":"main", "head_repository":{"full_name":"tonyredondo/tondo"},
        "status":"completed", "conclusion":"success", "head_sha":commit, "id":42});
    let mut others = Vec::new();
    for (field, value) in [
        ("event", "pull_request"),
        ("event", "workflow_dispatch"),
        ("head_branch", "other"),
        ("status", "in_progress"),
        ("conclusion", "failure"),
        ("head_repository", "another/tondo"),
    ] {
        let mut run = good.clone();
        run["id"] = 7.into();
        if field == "head_repository" {
            run[field]["full_name"] = value.into();
        } else {
            run[field] = value.into();
        }
        others.push(run);
    }
    let run = |runs: &[serde_json::Value], recorded: &str, payload: &str| {
        std::fs::write(dir.join("runs"), serde_json::json!({"workflow_runs":runs}).to_string()).unwrap();
        std::fs::write(dir.join("log"), "").unwrap();
        let result = common::command("/bin/sh")
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../dist/install.sh"))
            .arg(dir.join("bin"))
            .env("HOME", &dir)
            .env("PATH", &dir)
            .env("TMPDIR", &dir)
            .env("COMMIT", recorded)
            .env("PAYLOAD", payload)
            .output()
            .unwrap();
        assert!(!result.status.success());
        std::fs::read_to_string(dir.join("log")).unwrap()
    };
    assert_eq!(run(&others, commit, ""), "");
    others.push(good);
    let fetched = "download 42 -R tonyredondo/tondo -n tondo-aarch64-macos\n";
    assert_eq!(run(&others, &"a".repeat(40), ""), fetched);
    assert_eq!(run(&others, commit, "changed"), fetched);
    assert_eq!(run(&others, commit, ""), format!("{fetched}unpack\n"));
}

/// A push to main leaves out the jobs that `tested.sh` says passed on its
/// branch, and those alone: each asks for its own answer, runs when there is
/// none, and no other job has a condition, or what main needs would not come.
#[test]
fn only_the_jobs_that_tested_names_are_left_out() {
    let github = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github");
    let script = std::fs::read_to_string(github.join("scripts/tested.sh")).unwrap();
    let named = script.lines().find_map(|line| line.strip_prefix("for job in ")?.strip_suffix("; do")).unwrap();
    let mut named: Vec<&str> = named.split(' ').collect();
    let workflow = std::fs::read_to_string(github.join("workflows/ci.yml")).unwrap();
    let mut left_out = Vec::new();
    for (job, lines) in jobs(&workflow) {
        let has = |text: &str| lines.contains(&text);
        let condition = lines.iter().find(|line| line.starts_with("    if:"));
        let given = format!("    if: ${{{{ !cancelled() && needs.tested.outputs.{job} != 'passed' }}}}");
        if condition.is_some_and(|condition| *condition == given) && has("    needs: tested") {
            left_out.push(job);
            continue;
        }
        // It runs no test: it builds the caches that `tested` names.
        if job == "caches" {
            assert_eq!(condition, Some(&"    if: ${{ !cancelled() && needs.tested.outputs.caches != '' }}"));
            for line in [
                "    needs: tested",
                "    continue-on-error: true",
                "        include: ${{ fromJSON(needs.tested.outputs.caches || '[]') }}",
                "    runs-on: ${{ matrix.os }}",
                "          shared-key: ${{ matrix.key }}",
                "      - run: .github/scripts/caches.sh ${{ matrix.key }}",
            ] {
                assert!(has(line), "`caches`: write `{line}`");
            }
            continue;
        }
        assert!(condition.is_none() && !has("    needs: tested"), "{job}: write `needs: tested` and `{given}`");
        if job == "tested" {
            assert!(has("    continue-on-error: true"), "a failure of `tested` is not one of the run");
            for job in named.iter().chain(&["caches"]) {
                let output = format!("      {job}: ${{{{ steps.tested.outputs.{job} }}}}");
                assert!(has(&output), "the outputs of `tested`: write `{output}`");
            }
        }
    }
    named.sort();
    left_out.sort();
    assert_eq!(left_out, named, "the jobs of ci.yml that ask `tested`, and those that tested.sh names");
}

/// The caches main keeps, as `caches.sh` lists them: each key and the system
/// it is built on.
fn kept() -> Vec<(String, String)> {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/scripts/caches.sh");
    let output = common::command("sh").arg(script).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let row = |line: &str| line.split_once(' ').map(|(key, os)| (key.to_string(), os.to_string())).unwrap();
    String::from_utf8(output.stdout).unwrap().lines().map(row).collect()
}

/// What each step that runs rust-cache is given: `shared-key` and `save-if`.
fn cached<'a>(lines: &[&'a str]) -> Vec<(Option<&'a str>, Option<&'a str>)> {
    let runs = |line: &&str| line.trim_start().starts_with("- uses: Swatinem/rust-cache@");
    let step = |at: usize| {
        let given = lines[at + 1..].iter().take_while(|line| !line.trim_start().starts_with("- "));
        let get = |key: &str| given.clone().find_map(|line| line.trim().strip_prefix(key));
        (get("shared-key: "), get("save-if: "))
    };
    lines.iter().enumerate().filter(|(_, line)| runs(line)).map(|(at, _)| step(at)).collect()
}

/// The level `tondo` is optimized at for its tests is set after the cache of
/// cargo's builds, whose key takes every variable of cargo that it finds: set
/// before, the job would read a cache of its own, which none keeps.
#[test]
fn the_level_of_the_tests_leaves_the_keys_of_the_caches() {
    let github = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows");
    let mut set = Vec::new();
    for file in ["ci.yml", "nightly.yml"] {
        let text = std::fs::read_to_string(github.join(file)).unwrap();
        for (job, lines) in jobs(&text) {
            let Some(level) = lines.iter().position(|line| line.contains("CARGO_PROFILE_DEV_OPT_LEVEL")) else {
                continue;
            };
            let cache = lines.iter().position(|line| line.contains("uses: Swatinem/rust-cache@"));
            assert!(cache.is_none_or(|cache| cache < level), "{file}, `{job}`: set the level after rust-cache");
            set.push(job.to_string());
        }
        let before = text.split("\njobs:\n").next().unwrap();
        assert!(!before.contains("CARGO_PROFILE_DEV"), "{file}: set the level in the jobs it helps, after rust-cache");
    }
    assert_eq!(set, ["test", "musl", "one-core", "emulated-build", "sweep", "heap", "intel"]);
}

/// The caches `tested.sh` may name are those the jobs it leaves out keep, on
/// the same systems, and the job `caches` builds for each what its job does.
/// Any other job reads one of them and keeps none, as what a run keeps
/// pushes main's out of GitHub's 10 GB.
#[test]
fn the_caches_of_the_jobs_left_out_are_built_without_them() {
    let github = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github");
    let read = |file: &str| std::fs::read_to_string(github.join(file)).unwrap();
    let (ci, nightly) = (read("workflows/ci.yml"), read("workflows/nightly.yml"));
    let (listed, mut keeps) = (kept(), Vec::new());
    let mut clippy = Vec::new();
    for (job, lines) in jobs(&ci).into_iter().chain(jobs(&nightly)) {
        for (key, save) in cached(&lines) {
            let key = key.unwrap_or_else(|| panic!("`{job}`: write the `shared-key` of rust-cache, one of {listed:?}"));
            match (job, save) {
                ("test" | "musl", Some(save)) => {
                    assert_eq!(key, format!("{job}-${{{{ matrix.target }}}}"));
                    let last = " && matrix.part != '1/2'";
                    let last = if job == "test" { last } else { "" };
                    assert_eq!(save, format!("${{{{ contains(matrix.run, 'workspace'){last} }}}}"), "`{job}`");
                    for row in rows(&lines) {
                        let get = |key: &str| row.iter().find(|pair| pair.0 == key).map(|pair| pair.1);
                        let (target, run) = (get("target").unwrap(), get("run").unwrap());
                        let key = format!("{job}-{target}");
                        if run.contains("clippy") {
                            clippy.push(key.clone());
                        }
                        if run.contains("workspace") && get("part") != Some("1/2") {
                            keeps.push((key, get("os").unwrap().to_string()));
                        }
                    }
                }
                ("one-core", None) => {
                    let os = lines.iter().find_map(|line| line.strip_prefix("    runs-on: ")).unwrap();
                    keeps.push((key.to_string(), os.to_string()));
                }
                ("caches", None) => assert_eq!(key, "${{ matrix.key }}"),
                (_, Some("false")) => {
                    let key = key.replace("${{ matrix.arch }}", "x86_64");
                    assert!(listed.iter().any(|(kept, _)| *kept == key), "`{job}` reads `{key}`, which no job keeps");
                }
                _ => panic!("`{job}`: write `save-if: false`, or name its cache in caches.sh"),
            }
        }
    }
    let sorted = |mut rows: Vec<(String, String)>| {
        rows.sort();
        rows
    };
    assert_eq!(sorted(keeps), sorted(listed.clone()), "what the jobs keep, and what .github/scripts/caches.sh lists");

    // What it runs for each, with a cargo and a docker that only say so.
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("caches");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["cargo", "docker", "sudo"] {
        common::script(&dir.join(name), "#!/bin/sh\necho \"${0##*/} $*\" >> \"$RAN\"\n");
    }
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
    let build = |key: &str| {
        let ran = dir.join("ran");
        std::fs::write(&ran, "").unwrap();
        let output = common::command("sh")
            .arg(github.join("scripts/caches.sh"))
            .arg(key)
            .current_dir(&dir)
            .env("PATH", &path)
            .env("HOME", &dir)
            .env("RAN", &ran)
            .output()
            .unwrap();
        (output.status.success(), std::fs::read_to_string(&ran).unwrap())
    };
    let ci = jobs(&ci);
    let job = |name: &str| ci.iter().find(|(job, _)| *job == name).unwrap().1.join("\n");
    let whole = "cargo test --workspace --no-run";
    let lint = "cargo clippy --workspace --all-targets -- -D warnings";
    for (key, _) in &listed {
        let (built, ran) = build(key);
        assert!(built, "{key}: {ran}");
        let (runs, needs) = match key.split('-').next().unwrap() {
            "test" => (job("test"), if clippy.contains(key) { vec![lint, whole] } else { vec![whole] }),
            "musl" => {
                let image = "rust:alpine sh -c";
                assert!(ran.contains(image) && ran.contains(whole) && ran.contains("\nsudo chown -R "), "{ran}");
                // What the job runs there, by tests.sh, and the packages it has.
                assert!(job("musl").contains(image) && read("scripts/tests.sh").contains(whole));
                let packages = "apk add --no-cache musl-dev zlib-dev zlib-static git curl tar ";
                assert!(ran.contains(packages) && job("musl").contains(packages), "{ran}");
                continue;
            }
            _ => (job(key), vec!["cargo test -p tondo --test observe --test mcp --test live --test runbooks --no-run"]),
        };
        assert_eq!(ran.lines().collect::<Vec<_>>(), needs, "{key}");
        for command in needs {
            assert!(runs.contains(&format!(" {command}")), "{key}: its job builds by `{command}`");
        }
    }
    assert_eq!(build("vscode"), (false, String::new()), "a cache nobody keeps");
}

/// What runs an image from a registry, in the workflows and what they call,
/// takes it from this machine, where image.sh put it: `docker run` would ask
/// for it once, and a registry that refuses then fails the job.
#[test]
fn no_container_asks_a_registry_by_itself() {
    let github = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github");
    let mut runs = 0;
    let mut files = std::fs::read_dir(github.join("scripts")).unwrap().map(|entry| entry.unwrap().path()).collect();
    self::files(&github, &mut files);
    // local.sh runs by hand, on a machine that keeps its images.
    for file in files.iter().filter(|file| !file.ends_with("local.sh")) {
        let text = std::fs::read_to_string(file).unwrap();
        for (at, line) in text.lines().enumerate() {
            let own = line.contains("tondo-scenario");
            if line.trim_start().starts_with('#') || !line.contains("docker run ") || own {
                continue;
            }
            runs += 1;
            let place = format!("{}:{}", file.display(), at + 1);
            assert!(
                line.contains(" --pull never "),
                "{place}: get the image with image.sh and run it with --pull never"
            );
            assert!(text.contains("image.sh"), "{place}: nothing gets the image");
        }
    }
    assert!(runs > 10, "{runs} containers were found");
}

/// image.sh against a docker that gives an image only where it is told to: it
/// asks again and then a mirror too, for a time with a bound.
#[test]
fn an_image_is_asked_for_again_and_elsewhere() {
    let scripts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/scripts");
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("image");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // `GIVES` is what it gives, and after how many refusals.
    let docker = "#!/bin/sh\ncase \"$1 $2\" in\n\
        'version --format') echo linux/amd64 ;;\n\
        'image inspect') [ -z \"$HERE\" ] || echo \"$HERE\" ;;\n\
        'pull --quiet')\n    echo \"$4 $5\" >> \"$RAN\"\n    \
        [ \"$5 $(grep -c \"^$4 $5\\$\" \"$RAN\")\" = \"$GIVES\" ] || { echo 'unauthorized: authentication required' >&2; exit 1; } ;;\n\
        *) echo \"$*\" >> \"$RAN\" ;;\nesac\n";
    common::script(&dir.join("docker"), docker);
    common::script(&dir.join("sleep"), "#!/bin/sh\necho \"sleep $1\" >> \"$RAN\"\n");
    // A Mac has none.
    common::script(&dir.join("timeout"), "#!/bin/sh\nshift\nexec \"$@\"\n");
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
    let get = |args: &[&str], here: &str, gives: &str| {
        let ran = dir.join("ran");
        std::fs::write(&ran, "").unwrap();
        let output = common::command("sh")
            .arg(scripts.join("image.sh"))
            .args(args)
            .env("PATH", &path)
            .env("RAN", &ran)
            .env("HERE", here)
            .env("GIVES", gives)
            .output()
            .unwrap();
        let ran = std::fs::read_to_string(&ran).unwrap();
        let ran = ran.lines().filter(|line| *line != "sleep 0").map(String::from).collect::<Vec<_>>();
        (output.status.success(), ran, String::from_utf8(output.stderr).unwrap())
    };

    let (got, ran, _) = get(&["rust:alpine"], "linux/amd64", "");
    assert!(got && ran.is_empty(), "one that is here: {ran:?}");
    let (got, ran, _) = get(&["--platform", "linux/arm64", "alpine"], "linux/amd64", "alpine 1");
    assert_eq!((got, ran), (true, vec!["linux/arm64 alpine".into()]), "one that is here for another platform");

    // Refused once: the mirror is asked only after the registry refused again.
    let (got, ran, _) = get(&["alpine"], "", "alpine 2");
    assert_eq!((got, ran), (true, ["linux/amd64 alpine", "sleep 10", "linux/amd64 alpine"].map(String::from).into()));
    let (got, ran, _) = get(&["debian:stable-slim"], "", "mirror.gcr.io/library/debian:stable-slim 1");
    let asked = [
        "linux/amd64 debian:stable-slim",
        "sleep 10",
        "linux/amd64 debian:stable-slim",
        "linux/amd64 mirror.gcr.io/library/debian:stable-slim",
        "tag mirror.gcr.io/library/debian:stable-slim debian:stable-slim",
    ];
    assert_eq!((got, ran), (true, asked.map(String::from).into()));

    // Refused every time, each of its own registry only, and what comes after
    // it is not asked for.
    for (image, mirrored) in [("postgres:18", true), ("ghcr.io/letsencrypt/pebble", false)] {
        let (got, ran, said) = get(&[image, "alpine"], "", "");
        let waited = ran.iter().filter_map(|line| line.strip_prefix("sleep ")?.parse::<u32>().ok()).sum::<u32>();
        assert_eq!((got, waited), (false, 120), "{ran:?}");
        assert_eq!(ran.iter().filter(|line| **line == format!("linux/amd64 {image}")).count(), 5, "{ran:?}");
        assert_eq!(ran.iter().filter(|line| line.contains("mirror.gcr.io")).count(), if mirrored { 4 } else { 0 });
        assert!(!ran.contains(&"linux/amd64 alpine".to_string()), "{ran:?}");
        let last = said.lines().last().unwrap();
        assert!(last.starts_with(&format!("image.sh: no image {image} for linux/amd64: ")), "{said}");
        assert_eq!(last.contains("mirror.gcr.io"), mirrored, "{said}");
    }
}

/// `tested.sh` against a `gh` that gives what the API would: a job is left
/// out only when the last run of the commit on its branch passed whole at its
/// first attempt, and then the caches main lacks are named.
#[test]
fn a_push_leaves_out_only_what_passed_on_its_branch() {
    // Where the tests run in a container it may be missing; CI's have it.
    if !common::command("jq").arg("--version").output().is_ok_and(|output| output.status.success()) {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("tested");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // An answer that is not there is one the API refused.
    common::script(
        &dir.join("gh"),
        "#!/bin/sh\ncd \"$(dirname \"$0\")\" || exit 1\ncase \"$*\" in\n\
         *workflows/ci.yml/runs*event=workflow_dispatch*head_sha=abc*) cat runs ;;\n\
         *runs/7/attempts/1/jobs*) cat jobs ;;\n\
         *caches*ref=refs/heads/main*key=v0-rust-*) cat main ;;\n\
         *caches*ref=refs/heads/stab/x*key=v0-rust-*) cat branch ;;\n\
         *) exit 1 ;;\nesac\n",
    );
    let run = |id: u32, conclusion: &str, attempt: u32| {
        format!(
            "{{\"id\":{id},\"head_sha\":\"abc\",\"head_branch\":\"stab/x\",\"event\":\"workflow_dispatch\",\
             \"head_repository\":{{\"full_name\":\"o/r\"}},\"status\":\"completed\",\
             \"conclusion\":\"{conclusion}\",\"run_attempt\":{attempt}}}"
        )
    };
    let runs = |runs: &[String]| format!("{{\"workflow_runs\":[{}]}}", runs.join(","));
    let jobs = |total: usize, jobs: &[(&str, &str)]| {
        let each: Vec<String> =
            jobs.iter().map(|(name, c)| format!("{{\"name\":\"{name}\",\"conclusion\":\"{c}\"}}")).collect();
        format!("{{\"total_count\":{total},\"jobs\":[{}]}}", each.join(","))
    };
    let caches = |keys: &[String]| {
        let each: Vec<String> = keys.iter().map(|key| format!("{{\"key\":\"{key}\"}}")).collect();
        format!("{{\"total_count\":{},\"actions_caches\":[{}]}}", keys.len(), each.join(","))
    };
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/scripts/tested.sh");
    let left_out = |event: &str, answers: [&str; 4]| {
        for (name, answer) in ["runs", "jobs", "branch", "main"].iter().zip(answers) {
            let _ = std::fs::remove_file(dir.join(name));
            if !answer.is_empty() {
                std::fs::write(dir.join(name), answer).unwrap();
            }
        }
        std::fs::write(dir.join("output"), "").unwrap();
        let output = common::command("sh")
            .arg(&script)
            .env("PATH", &path)
            .env("GITHUB_EVENT_NAME", event)
            .env("GITHUB_SHA", "abc")
            .env("GITHUB_REPOSITORY", "o/r")
            .env("GITHUB_SERVER_URL", "https://github.com")
            .env("GITHUB_OUTPUT", dir.join("output"))
            .env_remove("GITHUB_STEP_SUMMARY")
            .output()
            .unwrap();
        // It ends well, or the push would be red for it.
        assert!(output.status.success(), "{output:?}");
        std::fs::read_to_string(dir.join("output")).unwrap()
    };
    let passed = "test=passed\nmusl=passed\none-core=passed\n";
    let rows = kept();
    let named = |keys: &[&str]| {
        let row = |(key, os): &(String, String)| format!("{{\"key\":\"{key}\",\"os\":\"{os}\"}}");
        let rows: Vec<String> = rows.iter().filter(|(key, _)| keys.contains(&key.as_str())).map(row).collect();
        format!("{passed}caches=[{}]\n", rows.join(","))
    };
    let every: Vec<&str> = rows.iter().map(|(key, _)| key.as_str()).collect();
    let (test, passes) = (("test (x86_64-linux-gnu, workspace)", "success"), ("vscode", "success"));
    let (green, whole) = (runs(&[run(7, "success", 1)]), jobs(2, &[test, passes]));
    let none = caches(&[]);
    let full: Vec<String> = every.iter().map(|key| format!("v0-rust-{key}-Linux-x64-a-b")).collect();
    let main = caches(&full);
    // The branch read main's caches, or wrote what main has too by now.
    assert_eq!(left_out("push", [&green, &whole, &none, &main]), passed);
    assert_eq!(left_out("push", [&green, &whole, &main, &main]), passed);
    // The branch had to write one, as main's is of another `Cargo.lock`.
    let wrote = caches(&["v0-rust-musl-x86_64-linux-musl-Linux-x64-a-c".into()]);
    assert_eq!(left_out("push", [&green, &whole, &wrote, &main]), named(&["musl-x86_64-linux-musl"]));
    // GitHub let go of one that the branch had read, and of all.
    let but_last = caches(&full[..full.len() - 1]);
    assert_eq!(left_out("push", [&green, &whole, &none, &but_last]), named(&every[every.len() - 1..]));
    assert_eq!(left_out("push", [&green, &whole, &main, &none]), named(&every));
    // The tests passed whatever is known of the caches, and all are built.
    for unknown in ["", "<html>", &main.replace(&format!(":{},", full.len()), ":101,")] {
        assert_eq!(left_out("push", [&green, &whole, &none, unknown]), named(&every), "{unknown}");
        assert_eq!(left_out("push", [&green, &whole, unknown, &main]), named(&every), "{unknown}");
    }
    // `caches` is skipped in every run of a branch, by either name.
    for name in ["caches", "caches (${{ matrix.key }})"] {
        assert_eq!(left_out("push", [&green, &jobs(2, &[test, (name, "skipped")]), &none, &main]), passed, "{name}");
    }
    for (why, event, given, listed) in [
        ("a pull request", "pull_request", green.clone(), whole.clone()),
        ("no run", "push", runs(&[]), whole.clone()),
        ("a red run", "push", runs(&[run(7, "failure", 1)]), whole.clone()),
        ("green at its second attempt", "push", runs(&[run(7, "success", 2)]), whole.clone()),
        ("a later run that was red", "push", runs(&[run(7, "success", 1), run(8, "failure", 1)]), whole.clone()),
        ("another commit", "push", green.replace("abc", "abd"), whole.clone()),
        ("another repository", "push", green.replace("o/r", "p/r"), whole.clone()),
        ("a run that goes on", "push", green.replace("completed", "in_progress"), whole.clone()),
        ("a job skipped", "push", green.clone(), jobs(2, &[passes, (test.0, "skipped")])),
        (
            "a job skipped that only begins as `caches`",
            "push",
            green.clone(),
            jobs(2, &[test, ("caches-x", "skipped")]),
        ),
        ("a job that failed", "push", green.clone(), jobs(2, &[test, ("caches (one-core)", "failure")])),
        ("a list that is not whole", "push", green.clone(), jobs(3, &[test, passes])),
        ("no job", "push", green.clone(), jobs(0, &[])),
        ("no answer on the runs", "push", String::new(), whole.clone()),
        ("no answer on the jobs", "push", green.clone(), String::new()),
        ("an answer that is not JSON", "push", "<html>".into(), whole.clone()),
    ] {
        assert_eq!(left_out(event, [&given, &listed, &none, &main]), "", "{why}: every job runs");
        assert_eq!(left_out(event, [&given, &listed, &none, ""]), "", "{why}, and no answer on the caches");
    }
}
