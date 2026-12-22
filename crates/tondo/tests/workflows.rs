//! What runs in the workflows, and what it is given. Another repository's
//! action runs by its commit: a tag is its owner's to move, and whoever
//! takes their account has it name other code, which then runs in our jobs.
//! The version stands beside the commit in a comment, for whoever updates
//! it. The keys that sign `tondo` go to the signing alone, not to a build,
//! which runs the code of every dependency, and the token of every job reads
//! the tree and no more.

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

#[test]
fn a_function_calls_what_its_lines_name() {
    let source = "fn all(paths: u8) {\n}\n\n#[test]\nfn one() {\n    all(1);\n    all(2);\n}\n\n\
                  fn two() {\n    // all(1)\n}\n\nfn three() {\n    if x { all(3) }\n}\n";
    assert_eq!(callers(source, "all"), ["one", "three"]);
}
