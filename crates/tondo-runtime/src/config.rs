//! What the environment tells the runtime (docs/refactor.md, phase 3): each
//! variable it reads, read once as the program starts, before anything else
//! runs. The table of the toolchain's specification (7.17) lists them, from
//! the comments here, which a test holds together. Those a person sets come
//! first; then those `tondo` sets for the programs it runs, which speak
//! between the two. The runtime takes some of them out of the environment
//! as it starts, where it reads them now, for its children not to inherit
//! them; `TZ`, `HOME` and `XDG_CACHE_HOME` are the system's, and mean what
//! they mean to every program.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::OnceLock;

pub(crate) struct Config {
    /// `TONDO_DIAGNOSTICS`: `1` listens for the tools on a socket and counts
    /// for them; `0` does not, even in a live build.
    pub(crate) diagnostics: Option<OsString>,
    /// `TONDO_DUMP`: the directory a dump goes to, and with it a dump at
    /// `kill -QUIT` and the events a dump keeps; `off` or `0`, no dump of a
    /// crash; unset, a crash's dump in the user's cache.
    pub(crate) dump: Option<OsString>,
    /// `TONDO_DUMP_WHEN`: with `TONDO_DUMP`, when the program dumps itself
    /// and goes on, as `every=5m` or `memory=90%`.
    pub(crate) dump_when: Option<String>,
    /// `TONDO_DUMP_VALUES`: `off`, or anything but `on`, leaves the values
    /// out of a dump.
    pub(crate) dump_values: Option<OsString>,
    /// `TONDO_DUMP_COMMAND`: a command to run with each dump written, which
    /// finds it in `TONDO_DUMP_FILE`.
    pub(crate) dump_command: Option<OsString>,
    /// `TONDO_PANIC_FORMAT`: `json` reports a failure as JSON on stderr.
    pub(crate) panic_format: Option<OsString>,
    /// `TONDO_HEAP_RATE`: the bytes between two samples of the heap.
    pub(crate) heap_rate: Option<String>,
    /// `TONDO_LOCK_ORDER`: whether the program looks at the order in which
    /// tasks take locks: `fail` fails where a cycle closes, `off` does not
    /// look, anything else says it on stderr.
    pub(crate) lock_order: Option<String>,
    /// `TONDO_WAKES`: `1` keeps each task's last waits and wakes, for a dump.
    pub(crate) wakes: Option<OsString>,
    /// `TONDO_VERSIONS`: `0` runs the code of the level the program was built
    /// for, not the versions of its functions for a higher one, as a
    /// processor without that level would.
    pub(crate) versions: Option<OsString>,
    /// `TONDO_CACHE_DOMAINS`: `0` takes every core as one domain, so that
    /// the workers do not keep to the cores that share a cache; a number
    /// from 2 to 16 splits the cores in that many (`domains`).
    pub(crate) cache_domains: Option<String>,
    /// `TONDO_WORKERS`: how many workers run the program's code at once, 1
    /// to 1024, instead of one per processor.
    pub(crate) workers: Option<String>,
    /// `TONDO_ZONES`: `builtin` uses the time zones built into the program,
    /// not the system's.
    pub(crate) zones: Option<String>,
    /// `TONDO_DEBUG`, set by `tondo debug`, the editor, and a program
    /// debugged for the children it follows: `1` waits for the debugger
    /// before `main`.
    pub(crate) debug: Option<OsString>,
    /// `TONDO_TRACE`, set by `tondo trace`: `1` traces from the start, `cpu`
    /// samples the processor without counting the memory.
    pub(crate) trace: Option<OsString>,
    /// `TONDO_RACE`, set by `tondo test` and `tondo debug` of a test: `1`
    /// looks for lost updates.
    pub(crate) race: Option<OsString>,
    /// `TONDO_LIVE_HOLD`, set by `tondo run --watch` and the tools' sessions:
    /// `1` holds a panic until the code changes, or until the process that
    /// started the program ends, and then the panic ends it.
    pub(crate) live_hold: Option<OsString>,
    /// `TONDO_CHECK_LIFETIMES`: `1` makes the memory of a region that ended
    /// unreadable, never given again (`regions::checked`).
    pub(crate) check_lifetimes: Option<OsString>,
    /// `TONDO_HEAP_CHECK`: `1` gives each block of the heap pages of its
    /// own and makes them unreadable once it is freed, never given again
    /// (`heap::checked`).
    pub(crate) heap_check: Option<OsString>,
    /// `TONDO_HEAP_CHECK_BLOCKS`: how many blocks alive at once it checks.
    pub(crate) heap_check_blocks: Option<String>,
    /// `TONDO_CHECK_SCHEDULER`: `1` checks what the scheduler promises as it
    /// runs (`tasks::checker`).
    pub(crate) check_scheduler: Option<OsString>,
    /// `TONDO_RT_STALLS`, a seed: with `check_scheduler`, one thread at a
    /// time stops where it says (`tasks::stalls`).
    pub(crate) stalls: Option<OsString>,
    /// `TONDO_RT_STALLS_NOTE`, set by the toolchain's tests, a directory:
    /// with `stalls`, where the monitor leaves a file of what it did at its
    /// stop before a mark, and where a library's end notes that it waits
    /// for the pool's jobs (`tasks::stalls::note_now`).
    pub(crate) stalls_note: Option<OsString>,
    /// `TONDO_RT_STALLS_HOLD`, set by the toolchain's tests, a point's name
    /// and a pass, as `place 3`: with `stalls_note` and, but for a recorded
    /// run, `check_scheduler`, the thread that makes that pass over the point
    /// stands there until the test takes away the file it leaves
    /// (`tasks::stalls`).
    pub(crate) stalls_hold: Option<OsString>,
    /// `TONDO_RT_CHECK_LEAKS`, set by the tests of the toolchain: counts the
    /// objects alive as the program ends.
    pub(crate) check_leaks: Option<OsString>,
    /// `TONDO_RT_RECORD`, set by `tondo run --record` and `tondo test
    /// --record`: the file to record the run to.
    pub(crate) record: Option<OsString>,
    /// `TONDO_RT_RECORD_CHILDREN`: the directory of the recording of a
    /// parent, among which a child records its own.
    pub(crate) record_children: Option<OsString>,
    /// `TONDO_RT_RECORD_LAST`: the milliseconds of the run a recording keeps,
    /// the last ones.
    pub(crate) record_last: Option<String>,
    /// `TONDO_RT_RECORD_HOLD`: how long a recorded run waits for a debugger.
    pub(crate) record_hold: Option<String>,
    /// `TONDO_RT_REPLAY`, set by `tondo debug --replay`: the recording to
    /// replay.
    pub(crate) replay: Option<OsString>,
    /// `TONDO_RT_SHOWN_FROM`: the probe from which a replay shows what the
    /// program writes.
    pub(crate) shown_from: Option<String>,
    /// `TONDO_RT_SCHEDULE`, set by `tondo test --schedules`, `tondo run
    /// --record` and its replay: the seed of the order in which tasks run,
    /// in hexadecimal.
    pub(crate) schedule: Option<String>,
    /// `TONDO_RT_ORDER`, set by `tondo test --schedules all`: the choices of
    /// the run, or the memory they are in (`tasks::orders::opened`).
    pub(crate) order: Option<String>,
    /// `TONDO_RT_ORDER_OUT`: the memory where the run says what it did, for
    /// the next.
    pub(crate) order_out: Option<String>,
    /// `TONDO_TEST_PLAN`, set by `tondo test`: the file of the tests to run.
    pub(crate) test_plan: Option<OsString>,
    /// `TONDO_TEST_NONCE`: what marks the lines of the test's report.
    pub(crate) test_nonce: Option<String>,
    /// `TONDO_TEST_SNAPSHOTS`: the file of the snapshots.
    pub(crate) test_snapshots: Option<OsString>,
    /// `TONDO_TEST_UPDATE`: records the snapshots again.
    pub(crate) test_update: Option<OsString>,
    /// `TONDO_TEST_COVERAGE`: the directory the counts of coverage go to.
    pub(crate) test_coverage: Option<OsString>,
    /// `TONDO_TEST_BENCH`: the seconds each benchmark measures.
    pub(crate) test_bench: Option<String>,
    /// `TONDO_TEST_PROFILE`: `cpu:` or `memory:` and the directory of the
    /// tests' profiles.
    pub(crate) test_profile: Option<String>,
    /// `TONDO_TEST_FUZZ`: the file of the inputs the fuzz tests try.
    pub(crate) test_fuzz: Option<OsString>,
    /// `TONDO_FUZZ`, set by `tondo test --fuzz`: the fuzz test to search and
    /// its limits.
    pub(crate) fuzz: Option<String>,
    /// `TONDO_FUZZ_REPLAY`: the inputs to try as a failing one is reduced.
    pub(crate) fuzz_replay: Option<String>,
    /// `TONDO_META_STEPS`, set for a program that runs at build time: its
    /// steps.
    pub(crate) meta_steps: Option<String>,
    /// `TONDO_META_MEMORY`: its bytes.
    #[cfg_attr(not(tondo_staticlib), allow(dead_code))]
    pub(crate) meta_memory: Option<String>,
    /// `TONDO_META_REQUEST`: the file of its request.
    pub(crate) meta_request: Option<OsString>,
    /// `TONDO_META_RESPONSE`: the file of its response.
    pub(crate) meta_response: Option<OsString>,
    /// The user's cache, as `XDG_CACHE_HOME`, `HOME` or else the temporary
    /// directory say, where a crash's dump goes. Read with the rest, as the
    /// thread that faults may hold the lock of the environment.
    pub(crate) cache: PathBuf,
    /// Whether the program runs in a pod of Kubernetes, by the variable it
    /// gives them, which a dump says how to leave.
    pub(crate) in_pod: bool,
}

/// The settings, read the first time, as the program starts.
pub(crate) fn config() -> &'static Config {
    static CONFIG: OnceLock<Config> = OnceLock::new();
    CONFIG.get_or_init(|| Config::read(|name| std::env::var_os(name)))
}

impl Config {
    /// `TONDO_CHECKS`: `1` turns on all five checks here, so each hook
    /// still reads just its own setting. A limit on blocks still applies.
    fn read(os: impl Fn(&str) -> Option<OsString>) -> Self {
        let text = |name| os(name).and_then(|value| value.into_string().ok());
        let checks = on(&os("TONDO_CHECKS"));
        let check = |name| if checks { Some(OsString::from("1")) } else { os(name) };
        Config {
            diagnostics: os("TONDO_DIAGNOSTICS"),
            dump: os("TONDO_DUMP"),
            dump_when: text("TONDO_DUMP_WHEN"),
            dump_values: os("TONDO_DUMP_VALUES"),
            dump_command: os("TONDO_DUMP_COMMAND"),
            panic_format: os("TONDO_PANIC_FORMAT"),
            heap_rate: text("TONDO_HEAP_RATE"),
            lock_order: if checks { Some("fail".into()) } else { text("TONDO_LOCK_ORDER") },
            zones: text("TONDO_ZONES"),
            wakes: check("TONDO_WAKES"),
            versions: os("TONDO_VERSIONS"),
            cache_domains: text("TONDO_CACHE_DOMAINS"),
            workers: text("TONDO_WORKERS"),
            debug: os("TONDO_DEBUG"),
            trace: os("TONDO_TRACE"),
            race: os("TONDO_RACE"),
            live_hold: os("TONDO_LIVE_HOLD"),
            check_lifetimes: check("TONDO_CHECK_LIFETIMES"),
            heap_check: check("TONDO_HEAP_CHECK"),
            heap_check_blocks: text("TONDO_HEAP_CHECK_BLOCKS"),
            check_scheduler: check("TONDO_CHECK_SCHEDULER"),
            stalls: os("TONDO_RT_STALLS"),
            stalls_note: os("TONDO_RT_STALLS_NOTE"),
            stalls_hold: os("TONDO_RT_STALLS_HOLD"),
            check_leaks: os("TONDO_RT_CHECK_LEAKS"),
            record: os("TONDO_RT_RECORD"),
            record_children: os("TONDO_RT_RECORD_CHILDREN"),
            record_last: text("TONDO_RT_RECORD_LAST"),
            record_hold: text("TONDO_RT_RECORD_HOLD"),
            replay: os("TONDO_RT_REPLAY"),
            shown_from: text("TONDO_RT_SHOWN_FROM"),
            schedule: text("TONDO_RT_SCHEDULE"),
            order: text("TONDO_RT_ORDER"),
            order_out: text("TONDO_RT_ORDER_OUT"),
            test_plan: os("TONDO_TEST_PLAN"),
            test_nonce: text("TONDO_TEST_NONCE"),
            test_snapshots: os("TONDO_TEST_SNAPSHOTS"),
            test_update: os("TONDO_TEST_UPDATE"),
            test_coverage: os("TONDO_TEST_COVERAGE"),
            test_bench: text("TONDO_TEST_BENCH"),
            test_profile: text("TONDO_TEST_PROFILE"),
            test_fuzz: os("TONDO_TEST_FUZZ"),
            fuzz: text("TONDO_FUZZ"),
            fuzz_replay: text("TONDO_FUZZ_REPLAY"),
            meta_steps: text("TONDO_META_STEPS"),
            meta_memory: text("TONDO_META_MEMORY"),
            meta_request: os("TONDO_META_REQUEST"),
            meta_response: os("TONDO_META_RESPONSE"),
            cache: cache_home(os("XDG_CACHE_HOME"), os("HOME"), std::env::temp_dir()),
            in_pod: os("KUBERNETES_SERVICE_HOST").is_some(),
        }
    }
}

/// Where the user's caches are, as `tondo` finds it (`driver::cache_dir`): by a
/// variable that gives a whole path, as another names a directory of wherever
/// the program runs.
fn cache_home(said: Option<OsString>, home: Option<OsString>, temporary: PathBuf) -> PathBuf {
    let places = [said.map(PathBuf::from), home.map(|home| PathBuf::from(home).join(".cache")), Some(temporary)];
    places.into_iter().flatten().find(|place| place.is_absolute()).unwrap_or_else(|| PathBuf::from("/tmp"))
}

#[test]
fn the_cache_is_where_a_whole_path_says() {
    let found = |said: &str, home: &str, temporary: &str| {
        cache_home(Some(said.into()), Some(home.into()), temporary.into()).display().to_string()
    };
    assert_eq!(found("/caches", "/home/ada", "/var/tmp"), "/caches");
    for said in ["", "caches", "./caches"] {
        assert_eq!(found(said, "/home/ada", "/var/tmp"), "/home/ada/.cache");
        assert_eq!(found(said, "", "/var/tmp"), "/var/tmp");
        assert_eq!(found(said, "home", ""), "/tmp");
    }
}

#[test]
fn checks_override_the_individual_switches_and_keep_the_block_limit() {
    for value in ["0", "1", "yes"] {
        let settings = Config::read(|name| match name {
            "TONDO_CHECKS" => Some(value.into()),
            "TONDO_LOCK_ORDER" => Some("off".into()),
            "TONDO_HEAP_CHECK_BLOCKS" => Some("7".into()),
            "TONDO_HEAP_CHECK" | "TONDO_CHECK_LIFETIMES" | "TONDO_CHECK_SCHEDULER" | "TONDO_WAKES" => Some("0".into()),
            _ => None,
        });
        let enabled = value == "1";
        assert_eq!(on(&settings.heap_check), enabled);
        assert_eq!(on(&settings.check_lifetimes), enabled);
        assert_eq!(on(&settings.check_scheduler), enabled);
        assert_eq!(on(&settings.wakes), enabled);
        assert_eq!(settings.lock_order.as_deref(), Some(if enabled { "fail" } else { "off" }));
        assert_eq!(settings.heap_check_blocks.as_deref(), Some("7"));
        assert!(
            settings.stalls.is_none()
                && settings.schedule.is_none()
                && settings.record.is_none()
                && settings.replay.is_none()
        );
    }
}

/// Whether a variable read as it started was `1`.
pub(crate) fn on(value: &Option<OsString>) -> bool {
    value.as_ref().is_some_and(|value| value == "1")
}

/// How many workers run the program's code at once: `TONDO_WORKERS`, or one
/// per processor it may use. A worker held in a long call of C is replaced
/// and does not count. A value that is no such number is said once, with
/// what is used instead.
pub(crate) fn workers() -> usize {
    static WORKERS: OnceLock<usize> = OnceLock::new();
    *WORKERS.get_or_init(|| {
        let processors = std::thread::available_parallelism().map_or(1, |n| n.get());
        let Some(asked) = config().workers.as_deref() else { return processors };
        match asked.trim().parse::<usize>() {
            Ok(count @ 1..=1024) => count,
            _ => {
                let said = format!(
                    "tondo runtime: TONDO_WORKERS={asked} is not a number of workers from 1 to 1024; the program runs with {processors}, its processors\n"
                );
                let _ = std::io::Write::write_all(&mut std::io::stderr(), said.as_bytes());
                processors
            }
        }
    })
}

/// Whether `TONDO_WORKERS` set how many workers run, rather than the
/// processors.
pub(crate) fn workers_asked() -> bool {
    config().workers.as_deref().is_some_and(|asked| matches!(asked.trim().parse::<usize>(), Ok(1..=1024)))
}
