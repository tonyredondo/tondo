//! The tests wait for what says that something happened: a line the
//! program prints, an answer, or, for what only asking can see,
//! `common::until`. A test sleeps only where time is what is under test,
//! as that nothing happens meanwhile, and the comment above the sleep
//! starts by saying so. The tests of the compiler's and the runtime's code,
//! what `#[cfg(test)]` marks in their sources, are held to it too.

mod common;

use std::path::{Path, PathBuf};

/// What a comment above a sleep starts with.
const UNDER_TEST: &str = "// Time is what is under test";

/// What a comment of a case starts with whose database waits for the disk.
const SURVIVES: &str = "// What survives is under test";

/// What a comment above the open of a connection that writes nothing starts
/// with. Told not to sync, it would first wait for whoever writes the file.
const READS: &str = "// It only reads";

/// The files of Rust of a directory and those below it.
fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    files_of(dir, "rs", out);
}

/// The files of a directory and those below it that end in `.{kind}`.
fn files_of(dir: &Path, kind: &str, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        match path.is_dir() {
            true => files_of(&path, kind, out),
            false if path.extension().is_some_and(|extension| extension == kind) => out.push(path),
            false => {}
        }
    }
}

/// The lines of the items `#[cfg(test)]` marks, to the brace that closes
/// each, or to the `;` that ends one without braces, as a static or a
/// statement: the code after it is not the tests'.
fn tested(lines: &[&str]) -> Vec<usize> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < lines.len() {
        if lines[at] == "#[cfg(test)]" {
            let (mut depth, mut opened) = (0i64, false);
            at += 1;
            while at < lines.len() {
                depth += lines[at].matches('{').count() as i64 - lines[at].matches('}').count() as i64;
                opened |= lines[at].contains('{');
                out.push(at);
                if (opened && depth <= 0) || (!opened && lines[at].ends_with(';')) {
                    break;
                }
                at += 1;
            }
        }
        at += 1;
    }
    out
}

/// What `tested` reads: an item without braces ends at its `;`, so that
/// the production code after a static or a statement the tests set is
/// not read as theirs; an item with braces ends at the one that closes it.
#[test]
fn an_item_tests_mark_ends_where_it_does() {
    let lines = ["#[cfg(test)]", "static HELD: u8 = 0;", "fn wait() {", "pause();", "}"];
    assert_eq!(tested(&lines), [1]);
    let lines = ["#[cfg(test)]", "HELD.store(1,", "Ordering::SeqCst);", "pause();"];
    assert_eq!(tested(&lines), [1, 2]);
    let lines = ["#[cfg(test)]", "fn held() {", "pause();", "}", "fn wait() {", "pause();", "}"];
    assert_eq!(tested(&lines), [1, 2, 3]);
}

#[test]
fn the_tests_sleep_only_where_time_is_under_test() {
    // Spelled in two, so that this line is not one of them.
    let sleep = concat!("thread::", "sleep(");
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut checked: Vec<(PathBuf, bool)> = Vec::new();
    for entry in std::fs::read_dir(root.join("tests")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|extension| extension == "rs") {
            checked.push((path, true));
        }
    }
    let mut sources = Vec::new();
    files(&root.join("src"), &mut sources);
    files(&root.join("../tondo-runtime/src"), &mut sources);
    checked.extend(sources.into_iter().map(|path| (path, false)));
    let mut found = Vec::new();
    for (path, whole) in checked {
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().map(str::trim_start).collect();
        let read = match whole {
            true => (0..lines.len()).collect(),
            false => tested(&lines),
        };
        for at in read {
            let line = lines[at];
            if !line.contains(sleep) || line.starts_with("//") {
                continue;
            }
            // The first line of the comment right above it.
            let said = lines[..at].iter().rev().take_while(|line| line.starts_with("//")).last();
            if !said.is_some_and(|said| said.starts_with(UNDER_TEST)) {
                let shown = path.strip_prefix(root).unwrap_or(&path).display().to_string();
                found.push(format!("{shown}:{}", at + 1));
            }
        }
    }
    assert!(
        found.is_empty(),
        "a test sleeps at {found:?}: wait for what says it happened, a line the program prints, an answer, or \
         `common::until` for what only asking can see; where time is what is under test, the comment above the \
         sleep starts with {UNDER_TEST:?}"
    );
}

/// Every program a test starts, `tondo`, a program it built or a tool of
/// the system, starts through `common::command`, which keeps its files in
/// the tests' own cache: a crash's dump in the user's would prune the
/// newest of theirs, which the runtime keeps.
#[test]
fn the_tests_start_programs_only_through_common() {
    // Spelled in two, so that this line is not one of them.
    let started = concat!("Command::", "new(");
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut found = Vec::new();
    for entry in std::fs::read_dir(&root).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|extension| extension != "rs") {
            continue;
        }
        for (number, line) in std::fs::read_to_string(&path).unwrap().lines().enumerate() {
            if line.contains(started) {
                found.push(format!("{}:{}", path.display(), number + 1));
            }
        }
    }
    assert!(found.is_empty(), "start these through `common::command`: {found:#?}");
}

/// How many connections of a case may wait for the disk: a database of
/// SQLite in a file syncs it some four times for each commit, unless the
/// connection says that it does not or only reads.
fn synced(case: &str) -> usize {
    let lines: Vec<&str> = case.lines().map(str::trim_start).collect();
    let code = || lines.iter().filter(|line| !line.starts_with("//"));
    let in_memory = |place: &str| place.contains(":memory:") || place.contains("mode=memory");
    let in_file = |line: &&str| {
        line.match_indices("sqlite:").any(|(at, _)| {
            let place = line[at + "sqlite:".len()..].split('"').next().unwrap();
            !place.is_empty() && !in_memory(place)
        })
    };
    if !code().any(in_file) || lines.iter().any(|line| line.starts_with(SURVIVES)) {
        return 0;
    }
    let count = |text: &str| code().filter(|line| line.contains(text)).count();
    let reads = lines.windows(2).filter(|two| two[0].starts_with(READS) && two[1].contains("sql.open(")).count();
    let opened = code().filter(|line| line.contains("sql.open(") && !in_memory(line)).count();
    opened.saturating_sub(reads + count("PRAGMA synchronous = OFF"))
}

#[test]
fn a_connection_to_a_file_is_told_not_to_sync() {
    let open = "    let db = sql.open(\"sqlite:{dir}/a.db\")?\n";
    let off = "    _ = db.execute(\"PRAGMA synchronous = OFF\")?\n";
    assert_eq!(synced(open), 1);
    assert_eq!(synced(&[open, off].concat()), 0);
    assert_eq!(synced(&[open, off, open].concat()), 1);
    assert_eq!(synced(&format!("{open}{off}    {READS}.\n{open}")), 0);
    assert_eq!(synced(&format!("    {SURVIVES}: a commit.\n{open}")), 0);
    for memory in ["sqlite::memory:", "sqlite:file::memory:?cache=private", "sqlite:file:db?mode=memory"] {
        let memory = open.replace("sqlite:{dir}/a.db", memory);
        assert_eq!(synced(&memory), 0, "{memory}");
        assert_eq!(synced(&[&memory, open, off].concat()), 0, "{memory}");
        assert_eq!(synced(&[&memory, open].concat()), 1, "{memory}");
    }
}

/// No case waits for the disk: one sync takes seconds where other programs
/// write much, and a case with 16 of them ran past its minute there.
#[test]
fn no_case_waits_for_the_disk() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests");
    let mut cases = Vec::new();
    files_of(&root, "to", &mut cases);
    let mut found = Vec::new();
    for path in cases {
        let count = synced(&std::fs::read_to_string(&path).unwrap());
        if count > 0 {
            found.push(format!("{}: {count}", path.strip_prefix(&root).unwrap().display()));
        }
    }
    assert!(
        found.is_empty(),
        "these cases open a database of SQLite in a file whose commits wait for the disk, with how many such \
         connections: {found:?}. After each `sql.open` write `_ = db.execute(\"PRAGMA synchronous = OFF\")?`, with \
         `connections: 1`, as each connection of a pool has its own. One that writes nothing has {READS:?} above its \
         `sql.open` instead. A case of what outlives a crash of the system has a comment that starts with \
         {SURVIVES:?} and says why"
    );
}

/// A program the tests start leaves no core, however it ends.
#[test]
fn the_tests_programs_leave_no_core() {
    let limit = common::command("sh").args(["-c", "ulimit -c"]).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&limit.stdout), "0\n");
}

/// A native whose interrupted wait would give a counted value starts the
/// unwinding itself. The check for a result the frame does not yet own
/// only asks whether it started (11.15). Count only calls *after* the
/// wait, since a check on the way in cannot cover a cancellation in it.
#[test]
fn a_wait_for_another_task_accounts_for_its_interruption() {
    // The few waits that use Wait::block directly: the host, a clock,
    // a live build, the wrapper for all waits on other tasks, the tests of
    // why a task stops and of a wait that begins as the program ends, which
    // read what ended their wait, and that of a timer set for another's.
    let mut direct = vec![
        ("http.rs", "on_task"),
        ("io.rs", "host_cancellable"),
        ("io.rs", "host_stopped"),
        ("io.rs", "wait_in"),
        ("clock.rs", "wait_for"),
        ("live.rs", "wait_for_patch"),
        // A SQLite file lock is I/O, even when a task of this program
        // might have it. Its busy handler returns to on_host below.
        ("tasks/patience.rs", "blocks_until"),
        ("tasks/waits.rs", "tondo_rt_sleep"),
        ("tasks/waits.rs", "block_on_task"),
        ("tasks/stops/table.rs", "today"),
        ("tasks/waits.rs", "waits_as_the_program_ends"),
        ("tasks/timers.rs", "goes_on_and_computes"),
    ];
    // These results have no count. The plain check after the call takes
    // the deadline or alarm itself: send gives Unit, offer an integer
    // and a barrier a Bool.
    let mut plain = vec!["tondo_rt_channel_send", "tondo_rt_channel_offer", "tondo_rt_barrier_wait"];
    // Helpers return the interruption to these callers. A join's
    // finish(join, true) waits even when cancelled.
    let mut callers = vec![
        ("tondo_rt_join_wait", "finish(join, false)"),
        ("tondo_rt_group_next", "group_block(g, GROUP_NEXT)"),
        ("tondo_rt_group_settle", "group_block(g, GROUP)"),
        ("tondo_rt_spawn", "take_places()"),
        // The busy handler in orders::runs and with_pauses can both
        // give up. Unwind after either, once SQLite has returned.
        ("on_host", "with_pauses(&stop.runs, run)"),
    ];
    let mut helpers = vec!["finish", "group_block", "taken"];
    let mut checked = vec![
        "waited",
        "tondo_rt_sync_await",
        "tondo_rt_semaphore_acquire",
        // `sync::TaskLock`'s.
        "wait",
        "value",
        "tondo_rt_channel_receive",
        "select",
    ];
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tondo-runtime/src");
    let mut sources = Vec::new();
    files(&root, &mut sources);
    for path in sources {
        let file = path.strip_prefix(&root).unwrap().to_str().unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<_> = text.lines().map(|line| line.split("//").next().unwrap()).collect();
        let mut found = 0;
        for (i, line) in lines.iter().enumerate() {
            let Some((before, signature)) = line.split_once("fn ") else { continue };
            let name = signature.split(['(', '<']).next().unwrap();
            let indent = before.len() - before.trim_start().len();
            let closes = |line: &&str| line.len() == indent + 1 && line.trim() == "}";
            let body: String = lines[i + 1..].iter().copied().take_while(|line| !closes(line)).collect();
            for _ in body.match_indices(".block()") {
                found += 1;
                let Some(at) = direct.iter().position(|&entry| entry == (file, name)) else {
                    panic!("{file} {name}: use block_on_task for a wait on another task");
                };
                direct.remove(at);
            }
            if body.contains(".block_on_task()") {
                found += 1;
                if let Some(at) = plain.iter().position(|&f| f == name) {
                    plain.remove(at);
                    continue;
                }
                if let Some(at) = helpers.iter().position(|&f| f == name) {
                    helpers.remove(at);
                    continue;
                }
                let Some(at) = checked.iter().position(|&f| f == name) else {
                    panic!("{file} {name}: account for the interrupted wait on another task");
                };
                checked.remove(at);
            }
            let wait = match callers.iter().position(|&(f, _)| f == name) {
                Some(at) => callers.remove(at).1,
                None if body.contains(".block_on_task()") => ".block_on_task()",
                None => continue,
            };
            assert!(
                body.rsplit_once(wait).is_some_and(|(_, after)| after.contains("panics::start_noted()")),
                "{file} {name}: start the unwinding after {wait} or say why the plain check follows it"
            );
        }
        let all: String = lines.concat();
        assert_eq!(found, all.matches(".block()").count() + all.matches(".block_on_task()").count(), "{file}");
    }
    assert!(checked.is_empty(), "stale waits on tasks: {checked:?}");
    assert!(direct.is_empty(), "stale waits: {direct:?}");
    assert!(plain.is_empty(), "stale plain checks: {plain:?}");
    assert!(helpers.is_empty() && callers.is_empty(), "stale helpers: {helpers:?} {callers:?}");
}
