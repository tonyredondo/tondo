//! The workflows run another repository's action by its commit. A tag is its
//! owner's to move, and whoever takes their account has it name other code,
//! which then runs in our jobs: the package's holds the keys that sign
//! `tondo`. The version stands beside the commit in a comment, for whoever
//! updates it.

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
